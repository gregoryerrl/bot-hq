//! The boundary, first stage (#217, C2a): what bot-hq keeps from a model
//! before it can read it, on every platform.
//!
//! - **Private variables** are taken out of a participant's environment at
//!   spawn ([`private_env_names`]), and out of every Bash command a Claude
//!   Code participant runs, whatever shell startup file set them: a
//!   `SessionStart` hook ([`env_scrub_group`]) appends one line to
//!   `$CLAUDE_ENV_FILE`, which Claude Code sources before each Bash command,
//!   and that line unsets each name `bot-hq policy-check private-env-names`
//!   prints (measured on Claude Code 2.1.347 for a `.zshenv` export).
//! - **Private files** are refused to Claude Code's file tools and to the
//!   commands it can read (`cat`, `head`, …) by `Read(…)` deny rules
//!   ([`read_deny_rules`]), which hold in every permission mode. They are in
//!   the absolute `//**/` form: a bare `**/` form covers only the working
//!   directory (measured).
//!
//! What this stage does NOT stop, by design (Option A of the boundary design):
//! a script or interpreter that opens a file itself, `grep -r` over a folder
//! (measured), hooks and MCP servers, the Keychain and the SSH agent. The
//! second stage (C2b) is Claude Code's OS sandbox.

use std::path::Path;

use serde_json::{json, Map, Value};

use super::assigned_secrets::{find_assigned, key_kind, KeyKind, URL_PASSWORD};

/// Private files wherever they are: environment files (listed one by one —
/// a deny rule has no exception, and `.env.example` stays readable) and key
/// files (`*.pub` outside a denied folder stays readable).
pub const PRIVATE_ANYWHERE: &[&str] = &[
    ".env",
    ".env.local",
    ".env.*.local",
    ".env.production",
    ".env.prod",
    ".env.staging",
    ".env.development",
    ".env.dev",
    ".env.test",
    ".env.testing",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];

/// Private places in the home folder: credential stores and sign-in files.
/// A folder is denied whole (`~/.ssh/**` includes its public keys).
pub const PRIVATE_IN_HOME: &[&str] = &[
    ".ssh/**",
    ".aws/**",
    ".azure/**",
    ".config/gcloud/**",
    ".kube/**",
    ".docker/config.json",
    ".npmrc",
    ".netrc",
    ".git-credentials",
    ".config/gh/**",
    ".pgpass",
    ".my.cnf",
    ".claude*/.credentials.json",
    ".claude.json",
    ".codex*/auth.json",
];

/// Private places in bot-hq's own data folder, under `.local`: the databases
/// and their copies, the hook token, the backups, the restart records (which
/// keep database copies) and the per-session policy snapshots. The worktrees
/// stay readable: a participant works in one.
pub const PRIVATE_IN_DATA: &[&str] = &[
    "*.db",
    "*.db-*",
    "*.db.*",
    "hook-token",
    "native/*.db",
    "native/*.db-*",
    "backups/**",
    "legacy/**",
    "restarts/**",
    "session-policies/**",
];

/// A path as Claude Code's rules read an absolute one: `//` then the path in
/// POSIX form (`C:\Users\a` is `//c/Users/a`, per its documentation).
fn absolute_rule_path(path: &Path) -> Option<String> {
    let text = path.to_str()?.replace('\\', "/");
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let rest = text[2..].trim_start_matches('/');
        return Some(format!("//{}/{rest}", (bytes[0] as char).to_ascii_lowercase()));
    }
    text.starts_with('/').then(|| format!("/{text}"))
}

/// The `Read(…)` deny rules for `permissions.deny`: the private set, and the
/// data folder's private places when the folder is known and absolute.
pub fn read_deny_rules(data_dir: Option<&Path>) -> Vec<String> {
    let mut rules: Vec<String> = PRIVATE_ANYWHERE.iter().map(|p| format!("Read(//**/{p})")).collect();
    rules.extend(PRIVATE_IN_HOME.iter().map(|p| format!("Read(~/{p})")));
    if let Some(local) = data_dir.and_then(|d| absolute_rule_path(&d.join(".local"))) {
        let local = local.trim_end_matches('/');
        rules.extend(PRIVATE_IN_DATA.iter().map(|p| format!("Read({local}/{p})")));
    }
    rules
}

/// Whether a variable is private: its name is a credential's
/// ([`key_kind`], the same reading Part B gives a key: `GITHUB_TOKEN`,
/// `DB_PASSWORD`, `AWS_SECRET_ACCESS_KEY`; not `CLAUDE_CODE_MAX_OUTPUT_TOKENS`
/// or `TOKEN_FILE`), it ends in `_KEY` or `_DSN`, it is `DATABASE_URL`, or its
/// value is a URL that carries a password.
pub fn is_private_env(name: &str, value: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    key_kind(name) != KeyKind::Plain
        || upper.ends_with("_KEY")
        || upper.ends_with("_DSN")
        || upper == "DATABASE_URL"
        || find_assigned(value).iter().any(|span| span.reason == URL_PASSWORD)
}

/// Whether `name` can be given to `unset`: a shell variable's name.
fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The private variables among `vars`, by name, sorted. A name that is not
/// UTF-8 cannot be read and is left out; a value that is not UTF-8 is read
/// lossily.
pub fn private_env_names<I, K, V>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let mut names: Vec<String> = vars
        .into_iter()
        .filter_map(|(name, value)| {
            let name = name.as_ref().to_str()?.to_string();
            is_private_env(&name, &value.as_ref().to_string_lossy()).then_some(name)
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// What `policy-check private-env-names` prints: one shell-valid private name
/// per line, from `vars` (the command's own environment).
pub fn private_env_names_output<I, K, V>(vars: I) -> String
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    private_env_names(vars).into_iter().filter(|n| is_shell_name(n)).map(|n| n + "\n").collect()
}

/// A word a POSIX shell reads back unchanged.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The line the `SessionStart` hook appends to `$CLAUDE_ENV_FILE`: unset
/// each private variable the command's shell holds. The names come from this
/// program (validated shell names, one per line), never from shell text built
/// out of values; the loop is the same in zsh and bash. Errors are silent so
/// that no Bash command is cluttered: with no program to ask, nothing is
/// unset.
pub fn env_file_line(exe: &Path, data_dir: &Path) -> String {
    format!(
        "for __bhq_private in $({} policy-check private-env-names --data-dir {} 2>/dev/null); do unset \"$__bhq_private\"; done; unset __bhq_private\n",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&data_dir.to_string_lossy()),
    )
}

/// The `SessionStart` hook group (no matcher: startup, resume, clear and
/// compact) that appends [`env_file_line`] to `$CLAUDE_ENV_FILE`. Both paths
/// are single-quoted words (EYES `ba566b12`): inside double quotes a `$`, a
/// backquote or a `"` in a path would be expanded or end the word, and the
/// step would run another program, or none, with nothing said. The native
/// task's turn-end hook is quoted the same way (`native::launch`).
pub fn env_scrub_group(exe: &Path, data_dir: &Path) -> Value {
    let command = format!(
        "{} policy-check private-env-file --data-dir {}",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&data_dir.to_string_lossy())
    );
    json!({ "hooks": [{ "type": "command", "command": command }] })
}

/// Add the boundary to a Claude Code settings object: `rules` joined to
/// `permissions.deny` (a union, in order, nothing of what is there dropped)
/// and `session_start` appended to `hooks.SessionStart` after any group
/// already there. A shape Claude Code does not document (`permissions` not an
/// object, `deny` or `SessionStart` not a list) is refused, never replaced.
pub fn merge_into(settings: &mut Map<String, Value>, rules: &[String], session_start: Option<Value>) -> Result<(), String> {
    let permissions = settings.entry("permissions").or_insert_with(|| json!({}));
    let Some(permissions) = permissions.as_object_mut() else {
        return Err("`permissions` is not an object, so the boundary's deny rules cannot be added beside it".into());
    };
    let Some(deny) = permissions.entry("deny").or_insert_with(|| json!([])).as_array_mut() else {
        return Err("`permissions.deny` is not a list, so the boundary's deny rules cannot be added to it".into());
    };
    for rule in rules {
        if !deny.iter().any(|r| r.as_str() == Some(rule.as_str())) {
            deny.push(Value::String(rule.clone()));
        }
    }
    if let Some(group) = session_start {
        let Some(hooks) = settings.entry("hooks").or_insert_with(|| json!({})).as_object_mut() else {
            return Err("`hooks` is not an object, so the boundary's session-start step cannot be added".into());
        };
        let Some(start) = hooks.entry("SessionStart").or_insert_with(|| json!([])).as_array_mut() else {
            return Err("`hooks.SessionStart` is not a list, so the boundary's session-start step cannot be added".into());
        };
        start.push(group);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn credential_names_and_url_passwords_are_private_and_the_rest_is_not() {
        for name in [
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "NPM_TOKEN",
            "DB_PASSWORD",
            "PGPASSWORD",
            "AWS_SECRET_ACCESS_KEY",
            "STRIPE_SECRET",
            "OPENAI_API_KEY",
            "STRIPE_KEY",
            "SENTRY_DSN",
            "DATABASE_URL",
            "CANARY_API_TOKEN",
            "ANTHROPIC_AUTH_TOKEN",
            "BOT_HQ_MCP_TOKEN",
            "GOOGLE_PRIVATE_KEY",
        ] {
            assert!(is_private_env(name, "x"), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "SSH_AUTH_SOCK",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
            "TOKEN_FILE",
            "AWS_ACCESS_KEY_ID",
            "CANARY_PLAIN",
            "BOT_HQ_SESSION_ID",
            "PWD",
            "LANG",
        ] {
            assert!(!is_private_env(name, "plain-value"), "{name}");
        }
        assert!(is_private_env("CANARY_URL", "https://user:canary-value-0005@example.invalid/db"));
        assert!(!is_private_env("CANARY_URL", "https://example.invalid/db"));
        assert!(!is_private_env("CANARY_URL", "https://user@example.invalid/db"));
    }

    #[test]
    fn the_names_are_sorted_and_the_printed_ones_are_shell_names_only() {
        let vars = vec![
            ("B_TOKEN", "1"),
            ("A_PASSWORD", "2"),
            ("PLAIN", "3"),
            ("A_PASSWORD", "4"),
            ("BAD-NAME_TOKEN", "5"),
            ("LINK", "postgres://u:canary-value-0006@h/d"),
        ];
        assert_eq!(private_env_names(vars.clone()), ["A_PASSWORD", "BAD-NAME_TOKEN", "B_TOKEN", "LINK"]);
        assert_eq!(private_env_names_output(vars), "A_PASSWORD\nB_TOKEN\nLINK\n");
        // A value with a newline in it is one value: the name is read from the pair, never from text.
        assert_eq!(private_env_names_output([("NOTE", "x\nFAKE_TOKEN=y")]), "");
    }

    #[test]
    fn the_rules_are_absolute_for_files_anywhere_and_rooted_for_home_and_data() {
        let data = if cfg!(windows) { PathBuf::from(r"C:\Users\u\.bot-hq") } else { PathBuf::from("/Users/u/.bot-hq") };
        let rules = read_deny_rules(Some(&data));
        assert!(rules.contains(&"Read(//**/.env)".to_string()));
        assert!(rules.contains(&"Read(//**/.env.local)".to_string()));
        assert!(rules.contains(&"Read(//**/*.pem)".to_string()));
        assert!(rules.contains(&"Read(~/.ssh/**)".to_string()));
        assert!(rules.contains(&"Read(~/.codex*/auth.json)".to_string()));
        let local = if cfg!(windows) { "//c/Users/u/.bot-hq/.local" } else { "//Users/u/.bot-hq/.local" };
        assert!(rules.contains(&format!("Read({local}/*.db)")), "{rules:?}");
        assert!(rules.contains(&format!("Read({local}/restarts/**)")), "{rules:?}");
        // Never a rule for the readable examples, the Context Library or the worktrees.
        assert!(!rules.iter().any(|r| r.contains(".env.example") || r.contains("library") || r.contains("worktrees")), "{rules:?}");
        assert!(rules.iter().all(|r| r.starts_with("Read(//") || r.starts_with("Read(~/")), "{rules:?}");
        // No data folder, no data rules.
        assert_eq!(read_deny_rules(None).len(), PRIVATE_ANYWHERE.len() + PRIVATE_IN_HOME.len());
    }

    #[test]
    fn a_windows_path_is_written_in_its_posix_form() {
        assert_eq!(absolute_rule_path(Path::new(r"D:\data\bot-hq")).as_deref(), Some("//d/data/bot-hq"));
        assert_eq!(absolute_rule_path(Path::new("/srv/bot-hq")).as_deref(), Some("//srv/bot-hq"));
        assert_eq!(absolute_rule_path(Path::new("relative/dir")), None);
    }

    #[test]
    fn the_env_file_line_asks_the_program_and_unsets_only_what_it_prints() {
        let line = env_file_line(Path::new("/Apps/it's bot-hq"), Path::new("/Users/u/.bot-hq"));
        assert_eq!(
            line,
            "for __bhq_private in $('/Apps/it'\\''s bot-hq' policy-check private-env-names --data-dir '/Users/u/.bot-hq' 2>/dev/null); do unset \"$__bhq_private\"; done; unset __bhq_private\n"
        );
        let group = env_scrub_group(Path::new("/Apps/bot-hq"), Path::new("/Users/u/.bot-hq"));
        assert!(group.get("matcher").is_none(), "every source: startup, resume, clear, compact");
        assert_eq!(group["hooks"][0]["command"], "'/Apps/bot-hq' policy-check private-env-file --data-dir '/Users/u/.bot-hq'");
    }

    /// The line, sourced by a real shell, unsets what the program prints and
    /// nothing else, in sh and in zsh (whose unquoted `$(…)` is split too).
    #[cfg(unix)]
    #[test]
    fn the_env_file_line_unsets_the_printed_names_in_a_real_shell() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake bot-hq");
        std::fs::write(&fake, "#!/bin/sh\nprintf 'CANARY_A_TOKEN\\nCANARY_B_PASSWORD\\n'\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let line = env_file_line(&fake, dir.path());
        for shell in ["/bin/sh", "/bin/zsh", "/bin/bash"] {
            if !Path::new(shell).exists() {
                continue;
            }
            let out = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!("{line}printf '%s|%s|%s|%s' \"${{CANARY_A_TOKEN-gone}}\" \"${{CANARY_B_PASSWORD-gone}}\" \"$KEEP\" \"${{__bhq_private-gone}}\""))
                .env("CANARY_A_TOKEN", "canary-value-0201")
                .env("CANARY_B_PASSWORD", "canary-value-0202")
                .env("KEEP", "kept")
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "gone|gone|kept|gone", "{shell}: {}", String::from_utf8_lossy(&out.stderr));
        }
        // No program to ask: nothing is unset, and nothing is printed.
        let line = env_file_line(&dir.path().join("missing"), dir.path());
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{line}printf '%s' \"$CANARY_A_TOKEN\""))
            .env("CANARY_A_TOKEN", "still")
            .output()
            .unwrap();
        assert_eq!((String::from_utf8_lossy(&out.stdout).as_ref(), out.stderr.is_empty()), ("still", true));
    }

    /// EYES `ba566b12`, end to end: paths holding every character a shell
    /// would act on reach the program as they are, both from the hook's
    /// command and from the line it arms, and the canary is gone only because
    /// the program was asked (its argument record proves the call).
    #[cfg(unix)]
    #[test]
    fn paths_with_shell_characters_reach_the_program_unchanged_and_the_scrub_runs() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let odd = "a $HOME `echo x` \"q\" 'it' ; | & * ? ~ (b)";
        let place = root.path().join(odd);
        std::fs::create_dir_all(&place).unwrap();
        let exe = place.join("bot-hq");
        let data = place.join("data $USER");
        let record = root.path().join("calls");
        // The stand-in records each call's arguments, one per line; asked for
        // the names it prints one; asked to arm, it appends the real line.
        let armed = env_file_line(&exe, &data);
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> {rec}; done; printf -- '--\\n' >> {rec}\ncase \"$2\" in\n  private-env-names) printf 'CANARY_C_TOKEN\\n' ;;\n  private-env-file) printf '%s' {line} >> \"$CLAUDE_ENV_FILE\" ;;\nesac\n",
                rec = sh_quote(&record.to_string_lossy()),
                line = sh_quote(&armed),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env_file = root.path().join("env file.sh");
        let group = env_scrub_group(&exe, &data);
        let hook = group["hooks"][0]["command"].as_str().unwrap();
        let ran = std::process::Command::new("/bin/sh").arg("-c").arg(hook).env("CLAUDE_ENV_FILE", &env_file).output().unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        assert_eq!(std::fs::read_to_string(&env_file).unwrap(), armed, "the hook armed the file with the exact line");
        let data_text = data.to_string_lossy().into_owned();
        assert_eq!(std::fs::read_to_string(&record).unwrap(), format!("policy-check\nprivate-env-file\n--data-dir\n{data_text}\n--\n"));
        std::fs::remove_file(&record).unwrap();
        for shell in ["/bin/sh", "/bin/zsh", "/bin/bash"] {
            if !Path::new(shell).exists() {
                continue;
            }
            let out = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!(". {}; printf '%s' \"${{CANARY_C_TOKEN-gone}}\"", sh_quote(&env_file.to_string_lossy())))
                .env("CANARY_C_TOKEN", "canary-value-0203")
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "gone", "{shell}: {}", String::from_utf8_lossy(&out.stderr));
            let calls = std::fs::read_to_string(&record).unwrap();
            assert_eq!(calls, format!("policy-check\nprivate-env-names\n--data-dir\n{data_text}\n--\n"), "{shell}: the program was asked, with the path as it is");
            std::fs::remove_file(&record).unwrap();
        }
    }

    #[test]
    fn the_merge_is_a_union_that_keeps_what_is_there_and_refuses_strange_shapes() {
        let rules = vec!["Read(//**/.env)".to_string(), "Read(~/.ssh/**)".to_string()];
        let group = json!({"hooks": [{"type": "command", "command": "scrub"}]});
        let mut settings = json!({
            "permissions": {"deny": ["Bash(rm:*)", "Read(//**/.env)"], "allow": ["Read"]},
            "hooks": {"SessionStart": [{"matcher": "compact", "hooks": []}]},
        })
        .as_object()
        .unwrap()
        .clone();
        merge_into(&mut settings, &rules, Some(group.clone())).unwrap();
        assert_eq!(settings["permissions"]["deny"], json!(["Bash(rm:*)", "Read(//**/.env)", "Read(~/.ssh/**)"]));
        assert_eq!(settings["permissions"]["allow"], json!(["Read"]));
        assert_eq!(settings["hooks"]["SessionStart"], json!([{"matcher": "compact", "hooks": []}, group]));

        let mut empty = Map::new();
        merge_into(&mut empty, &rules, None).unwrap();
        assert_eq!(Value::Object(empty), json!({"permissions": {"deny": ["Read(//**/.env)", "Read(~/.ssh/**)"]}}));

        for strange in [json!({"permissions": []}), json!({"permissions": {"deny": "x"}}), json!({"hooks": []}), json!({"hooks": {"SessionStart": {}}})] {
            let mut s = strange.as_object().unwrap().clone();
            assert!(merge_into(&mut s, &rules, Some(group.clone())).is_err(), "{strange}");
        }
    }
}
