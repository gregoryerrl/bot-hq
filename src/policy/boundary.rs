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

/// Private files wherever they are, by their name: environment files (listed
/// one by one — a deny rule has no exception, and `.env.example` stays
/// readable) and SSH private keys (`*.pub` outside a denied folder stays
/// readable). Key files named by their extension are [`PRIVATE_KEY_FILES`].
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
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];

/// Key files by their extension, private under the places a user's keys
/// live ([`key_file_roots`]: the home folder, bot-hq's data folder, the
/// working folder and the shared temporary folder), not everywhere (feedback
/// #236): the system's public certificate bundles carry the same names
/// (`/etc/ssl/cert.pem` on macOS and Alpine, `/etc/pki/tls/cert.pem` and
/// `tls-ca-bundle.pem` on Fedora, `/usr/lib/ssl/cert.pem`), and Claude Code's
/// sandbox enforces a `Read(…)` deny rule as an OS read denial, so a
/// `Read(//**/*.pem)` left no HTTPS certificate verifiable inside it.
pub const PRIVATE_KEY_FILES: &[&str] = &["*.pem", "*.key", "*.p12", "*.pfx"];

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
/// stay readable: a participant works in one. Also the hooks' boundary probe
/// and the folder of the app's signing key, whole, so the temporary file a
/// key is written through is denied too (C2b-2, `policy::hook_trust`): a sandbox that
/// applies this list denies the probe, which is how a hook inside it knows
/// where it runs. The probe's public partner, `hook-verify.pub`, stays
/// readable on purpose.
pub const PRIVATE_IN_DATA: &[&str] = &[
    "*.db",
    "*.db-*",
    "*.db.*",
    "hook-token",
    "boundary-probe",
    "hook-keys/**",
    "native/*.db",
    "native/*.db-*",
    "backups/**",
    "legacy/**",
    "restarts/**",
    "session-policies/**",
];

/// A path as Claude Code's rules read an absolute one: `//` then the path in
/// POSIX form (`C:\Users\a` is `//c/Users/a`, per its documentation).
///
/// A backslash is a separator only in a Windows path (on Windows, or a path
/// written with a drive letter); in a Unix path it is part of a name and is
/// kept, for [`pattern_literal`] to escape (EYES `081bda7f`: turned into `/`
/// it named another folder).
pub(crate) fn absolute_rule_path(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let raw_bytes = raw.as_bytes();
    let drive = raw_bytes.len() >= 2 && raw_bytes[1] == b':' && raw_bytes[0].is_ascii_alphabetic();
    let text = if cfg!(windows) || drive { raw.replace('\\', "/") } else { raw.to_string() };
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let rest = text[2..].trim_start_matches('/');
        return Some(format!("//{}/{rest}", (bytes[0] as char).to_ascii_lowercase()));
    }
    text.starts_with('/').then(|| format!("/{text}"))
}

/// The `Read(…)` deny rules for `permissions.deny`: the private names
/// everywhere, the key files under [`key_file_roots`] (`working_dir`: the
/// folder the participant is started in, when the caller knows it), the home
/// folder's credential places, and the data folder's private places when the
/// folder is known and absolute.
pub fn read_deny_rules(data_dir: Option<&Path>, working_dir: Option<&Path>) -> Vec<String> {
    read_deny_rules_in(data_dir, working_dir, crate::paths::home_dir().ok().as_deref())
}

fn read_deny_rules_in(data_dir: Option<&Path>, working_dir: Option<&Path>, home: Option<&Path>) -> Vec<String> {
    let mut rules: Vec<String> = PRIVATE_ANYWHERE.iter().map(|p| format!("Read(//**/{p})")).collect();
    for root in key_file_roots(data_dir, working_dir, home) {
        rules.extend(PRIVATE_KEY_FILES.iter().map(|p| format!("Read({root}/**/{p})")));
    }
    rules.extend(PRIVATE_IN_HOME.iter().map(|p| format!("Read(~/{p})")));
    if let Some(local) = data_dir.and_then(|d| absolute_rule_path(&d.join(".local"))) {
        let local = pattern_literal(local.trim_end_matches('/'));
        rules.extend(PRIVATE_IN_DATA.iter().map(|p| format!("Read({local}/{p})")));
    }
    rules
}

/// A path as literal text inside a Claude Code path pattern, which follows
/// the gitignore rules: `*`, `?`, `[`, `]` and `\` are escaped with a
/// backslash, so a folder named `a[b]` is that folder and not the class that
/// matches `ab` (EYES `c9317eae`). `/` is left alone. A path in Claude Code's
/// rule form never holds a backslash as a separator ([`absolute_rule_path`]
/// writes `/`).
pub(crate) fn pattern_literal(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The roots under which [`PRIVATE_KEY_FILES`] are denied, as Claude Code's
/// rules name them, each once: `~`; the data folder and the working folder
/// when absolute and not inside the home folder (which `~` covers already)
/// nor a filesystem's root; and, on Unix, `//tmp` and `//private/tmp` (where
/// macOS's `/tmp` leads).
pub fn key_file_roots(data_dir: Option<&Path>, working_dir: Option<&Path>, home: Option<&Path>) -> Vec<String> {
    let mut roots = vec!["~".to_string()];
    for dir in [data_dir, working_dir].into_iter().flatten() {
        if dir.parent().is_none() || home.is_some_and(|h| dir.starts_with(h)) {
            continue;
        }
        if let Some(root) = absolute_rule_path(dir) {
            roots.push(pattern_literal(root.trim_end_matches('/')));
        }
    }
    if cfg!(unix) {
        roots.extend(["//tmp".to_string(), "//private/tmp".to_string()]);
    }
    let mut seen = std::collections::HashSet::new();
    roots.retain(|r| seen.insert(r.clone()));
    roots
}

/// The places [`PRIVATE_KEY_FILES`] are private under, as paths, for a check
/// on a command's text (`policy::private_path`): the same places as
/// [`key_file_roots`], with `root` the folder the participant was started in.
pub fn key_file_places(home: Option<&Path>, data_dir: Option<&Path>, root: Option<&Path>) -> Vec<std::path::PathBuf> {
    let mut places: Vec<std::path::PathBuf> = [home, data_dir, root].into_iter().flatten().map(Path::to_path_buf).collect();
    if cfg!(unix) {
        places.extend([std::path::PathBuf::from("/tmp"), std::path::PathBuf::from("/private/tmp")]);
    }
    places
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
/// per line, from `vars` (the command's own environment). With `sandboxed`
/// (the line of a participant bot-hq started in Claude Code's sandbox, its
/// `--sandboxed` flag) less the sandbox runtime's own proxy
/// ([`private_env_names_in_command`]); without it, every private name
/// ([`private_env_names`]), whatever the environment says.
pub fn private_env_names_output<I, K, V>(vars: I, sandboxed: bool) -> String
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let names = if sandboxed { private_env_names_in_command(vars) } else { private_env_names(vars) };
    names.into_iter().filter(|n| is_shell_name(n)).map(|n| n + "\n").collect()
}

/// The private variables of a command's own environment, as the
/// `$CLAUDE_ENV_FILE` line unsets them: [`private_env_names`], less the proxy
/// Claude Code's sandbox runtime hands each command (feedback #235). Inside
/// the sandbox DNS is closed and every connection goes through the runtime's
/// authenticated proxy on loopback (`http://<user>:<password>@localhost:<port>`,
/// `CLOUDSDK_PROXY_*`); unsetting those, as any password-bearing URL is,
/// left a command no network at all, the listed hosts included. A variable
/// is kept only by [`is_runtime_proxy`]. Used only for a participant bot-hq
/// started in the sandbox (EYES `fa805012`: a project with the sandbox off
/// keeps today's scrub, whatever its environment holds). The spawn's own
/// stripping ([`private_env_names`]) is not changed: the app's environment
/// holds no runtime proxy.
pub fn private_env_names_in_command<I, K, V>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let vars: Vec<(String, String)> = vars
        .into_iter()
        .filter_map(|(name, value)| Some((name.as_ref().to_str()?.to_string(), value.as_ref().to_string_lossy().into_owned())))
        .collect();
    let env: std::collections::HashMap<&str, &str> = vars.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    let mut names: Vec<String> = vars
        .iter()
        .filter(|(name, value)| is_private_env(name, value) && !is_runtime_proxy(name, value, &env))
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The proxy variables Claude Code's sandbox runtime writes into a command's
/// environment that can carry its password (2.1.347; its own pattern is
/// `(https?|ftp|all)_proxy`, `npm_config_(https?_)?proxy`,
/// `(yarn|global_agent|docker)_https?_proxy`, `cloudsdk_proxy_*`), and
/// `grpc_proxy`. Case-insensitive.
const RUNTIME_PROXY_NAMES: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "ftp_proxy",
    "all_proxy",
    "grpc_proxy",
    "npm_config_proxy",
    "npm_config_http_proxy",
    "npm_config_https_proxy",
    "yarn_http_proxy",
    "yarn_https_proxy",
    "global_agent_http_proxy",
    "global_agent_https_proxy",
    "docker_http_proxy",
    "docker_https_proxy",
    "cloudsdk_proxy_password",
];

/// Whether `host` is loopback, exactly as the runtime writes it.
fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Whether a private variable of a command's environment is the sandbox
/// runtime's own proxy, and so kept: `SANDBOX_RUNTIME` is set (the runtime
/// sets it; bot-hq never passes it, and the env-file line runs first in each
/// command); the runtime's identity is there — `CLOUDSDK_PROXY_USERNAME`,
/// `CLOUDSDK_PROXY_PASSWORD` and `CLOUDSDK_PROXY_PORT` non-empty,
/// `CLOUDSDK_PROXY_ADDRESS` loopback; the name is one of
/// [`RUNTIME_PROXY_NAMES`]; and for a URL: it parses, its scheme is `http`,
/// `https`, `socks5` or `socks5h`, its host is loopback, it has no path,
/// query or fragment, its user and password are the identity's, and (for an
/// `http`/`https` URL) its port is the identity's.
///
/// These are readings of the environment, not proof of where it came from: a
/// shell startup file that exports the same names with a matching loopback
/// proxy would be kept too.
fn is_runtime_proxy(name: &str, value: &str, env: &std::collections::HashMap<&str, &str>) -> bool {
    if env.get("SANDBOX_RUNTIME").is_none_or(|v| v.is_empty()) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if !RUNTIME_PROXY_NAMES.contains(&lower.as_str()) {
        return false;
    }
    let cloudsdk = |key: &str| env.get(key).copied().filter(|v| !v.is_empty());
    let (Some(user), Some(password), Some(port), Some(address)) = (
        cloudsdk("CLOUDSDK_PROXY_USERNAME"),
        cloudsdk("CLOUDSDK_PROXY_PASSWORD"),
        cloudsdk("CLOUDSDK_PROXY_PORT"),
        cloudsdk("CLOUDSDK_PROXY_ADDRESS"),
    ) else {
        return false;
    };
    if !is_loopback_host(address) {
        return false;
    }
    if lower == "cloudsdk_proxy_password" {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    let scheme_ok = matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h");
    let shape_ok = matches!(url.path(), "" | "/") && url.query().is_none() && url.fragment().is_none();
    let host_ok = url.host_str().is_some_and(is_loopback_host);
    let identity_ok = url.username() == user && url.password() == Some(password);
    let port_ok = match url.scheme() {
        "http" | "https" => url.port_or_known_default().is_some_and(|p| p.to_string() == port),
        _ => true,
    };
    scheme_ok && shape_ok && host_ok && identity_ok && port_ok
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
/// unset. `sandboxed` adds `--sandboxed` to the question
/// ([`private_env_names_output`]): only the step [`env_scrub_group`] built
/// for a sandboxed participant writes it.
pub fn env_file_line(exe: &Path, data_dir: &Path, sandboxed: bool) -> String {
    format!(
        "for __bhq_private in $({} policy-check private-env-names --data-dir {}{} 2>/dev/null); do unset \"$__bhq_private\"; done; unset __bhq_private\n",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&data_dir.to_string_lossy()),
        if sandboxed { SANDBOXED_FLAG } else { "" },
    )
}

/// The flag of the scrub's two commands for a participant bot-hq started in
/// Claude Code's sandbox (feedback #235, EYES `fa805012`).
const SANDBOXED_FLAG: &str = " --sandboxed";

/// The `SessionStart` hook group (no matcher: startup, resume, clear and
/// compact) that appends [`env_file_line`] to `$CLAUDE_ENV_FILE`. Both paths
/// are single-quoted words (EYES `ba566b12`): inside double quotes a `$`, a
/// backquote or a `"` in a path would be expanded or end the word, and the
/// step would run another program, or none, with nothing said. The native
/// task's turn-end hook is quoted the same way (`native::launch`).
///
/// `sandboxed`: the participant is started in Claude Code's sandbox (the
/// spawn's or the run's own prepared sandbox, decided where the settings are
/// built), and its step carries `--sandboxed`, so the line it arms keeps the
/// sandbox runtime's own proxy ([`private_env_names_in_command`], #235). Set
/// here, on the step bot-hq builds, never by rewriting settings afterwards
/// (EYES `4872bc03`: a hook of the user's is never touched).
pub fn env_scrub_group(exe: &Path, data_dir: &Path, sandboxed: bool) -> Value {
    let command = format!(
        "{} policy-check private-env-file --data-dir {}{}",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&data_dir.to_string_lossy()),
        if sandboxed { SANDBOXED_FLAG } else { "" },
    );
    json!({ "hooks": [{ "type": "command", "command": command }] })
}

/// The `PreToolUse` `Bash` hook group of a native Claude task (#217, the
/// private-path check; `policy::private_path`). Quoted as
/// [`env_scrub_group`] is.
pub fn private_path_group(exe: &Path, data_dir: &Path) -> Value {
    let command = format!(
        "{} policy-check private-path --data-dir {}",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&data_dir.to_string_lossy())
    );
    json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": command }] })
}

/// Append `group` to `hooks.PreToolUse`, after any group already there. A
/// shape Claude Code does not document is refused, never replaced.
pub fn add_pre_tool_use(settings: &mut Map<String, Value>, group: Value) -> Result<(), String> {
    let Some(hooks) = settings.entry("hooks").or_insert_with(|| json!({})).as_object_mut() else {
        return Err("`hooks` is not an object, so the private-path check cannot be added".into());
    };
    let Some(pre) = hooks.entry("PreToolUse").or_insert_with(|| json!([])).as_array_mut() else {
        return Err("`hooks.PreToolUse` is not a list, so the private-path check cannot be added".into());
    };
    pre.push(group);
    Ok(())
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

/// The shortest value the known-value finder replaces: a shorter one is too
/// likely to stand in ordinary output, and outside its guarantee.
pub const KNOWN_VALUE_MIN: usize = 8;
/// The most of an environment file read for known values. Past it, only the
/// complete lines before the cap are used: a cut line never yields a value.
pub const ENV_FILE_MOST_BYTES: usize = 64 * 1024;
/// What a known private value is replaced with in a host-run command's output.
pub const KNOWN_VALUE_MARKER: &str = "[redacted: a private value]";

/// Whether a file name at a repository's root is a private environment file
/// ([`PRIVATE_ANYWHERE`]'s environment entries; `.env.*.local` by its shape).
pub fn is_private_env_file_name(name: &str) -> bool {
    PRIVATE_ANYWHERE.iter().filter(|p| p.starts_with(".env") && !p.contains('*')).any(|p| *p == name)
        || (name.starts_with(".env.") && name.ends_with(".local") && name.len() > ".env..local".len())
}

/// A file read whole, if it is a regular file reached with no link followed,
/// at most [`ENV_FILE_MOST_BYTES`]; past that, its complete lines before the
/// cap. On Unix the regular-file check is made on the opened descriptor
/// (opened with no link followed and without blocking, so a pipe or a device
/// put at the name is never waited on); elsewhere on the path's own metadata.
fn read_private_file(path: &Path) -> Option<String> {
    use std::io::Read;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        file
    };
    #[cfg(not(unix))]
    let file = {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        std::fs::File::open(path).ok()?
    };
    let mut bytes = Vec::new();
    file.take(ENV_FILE_MOST_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > ENV_FILE_MOST_BYTES {
        bytes.truncate(ENV_FILE_MOST_BYTES);
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        bytes.truncate(whole);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The private environment files at the root of `repo` (the session's own
/// repository, the command's working folder), read as [`read_private_file`]
/// reads them, in name order. Nothing below the root: those are the files a
/// command run there is given by its tools' own conventions.
pub fn private_env_files(repo: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(repo) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| is_private_env_file_name(name))
        .collect();
    names.sort();
    names.into_iter().filter_map(|name| read_private_file(&repo.join(name))).collect()
}

/// A value as an environment file writes it: `export ` before the key,
/// matching quotes around the value, and an unquoted value's ` #` comment.
fn env_file_pair(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let value = value.trim();
    // A quoted value runs to its closing quote — a double quote escaped by a
    // backslash does not close it — whatever follows (` # a comment`,
    // EYES `ead1bf6e`); an unquoted one ends at ` #`. An unclosed quote is
    // the whole rest, as written.
    let unquoted = match value.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let body = &value[1..];
            let mut escaped = false;
            let close = body.char_indices().find_map(|(at, c)| {
                if quote == '"' && escaped {
                    escaped = false;
                    return None;
                }
                if quote == '"' && c == '\\' {
                    escaped = true;
                    return None;
                }
                (c == quote).then_some(at)
            });
            close.map_or(value, |at| &body[..at])
        }
        _ => value.split(" #").next().unwrap_or(value).trim_end(),
    };
    Some((key.trim(), unquoted))
}

/// Push `value`, and any URL password in it, when long enough.
fn push_known(value: &str, private: bool, out: &mut Vec<String>) {
    if private && value.len() >= KNOWN_VALUE_MIN {
        out.push(value.to_string());
    }
    for span in find_assigned(value).into_iter().filter(|s| s.reason == URL_PASSWORD) {
        let password = &value[span.start..span.end];
        if password.len() >= KNOWN_VALUE_MIN {
            out.push(password.to_string());
        }
    }
}

/// The values a host-run command was given that bot-hq knows to be private
/// (#217 C2a, the first of its three finders): the values of the private
/// variables of `env` (the command's environment) and of the private keys in
/// `files` (the private environment files of its repository), and any URL
/// password in either — each of [`KNOWN_VALUE_MIN`] bytes or more, longest
/// first, without repeats.
pub fn known_values<I, K, V>(env: I, files: &[String]) -> Vec<String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let mut out = Vec::new();
    for (name, value) in env {
        let (name, value) = (name.as_ref().to_string_lossy(), value.as_ref().to_string_lossy());
        push_known(&value, is_private_env(&name, &value), &mut out);
    }
    for text in files {
        for (key, value) in text.lines().filter_map(env_file_pair) {
            push_known(value, is_private_env(key, value), &mut out);
            // A double-quoted value with an escaped quote also as a shell
            // that loads the file would print it.
            if value.contains("\\\"") {
                let loaded = value.replace("\\\"", "\"");
                push_known(&loaded, is_private_env(key, &loaded), &mut out);
            }
        }
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    out.dedup();
    out
}

/// Two lists of [`known_values`] as one, longest first, without repeats — the
/// values a host-run command's repository held before it ran and after
/// (EYES `a876c89c`: a command can print a value and then change or remove
/// the file that held it).
pub fn join_known(mut first: Vec<String>, second: Vec<String>) -> Vec<String> {
    first.extend(second);
    first.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    first.dedup();
    first
}

/// `text` with every occurrence of each of `values` replaced by
/// [`KNOWN_VALUE_MARKER`]: all spans found in the text as given, overlapping
/// ones joined, then replaced once — so a value never matches inside another
/// value's marker. Borrowed when nothing was found. It sees a value only in
/// its original form: transformed (base64, hex) or divided across writes, it
/// passes.
pub fn redact_known<'a>(text: &'a str, values: &[String]) -> std::borrow::Cow<'a, str> {
    let mut spans: Vec<(usize, usize)> = values
        .iter()
        .filter(|v| !v.is_empty())
        .flat_map(|v| text.match_indices(v.as_str()).map(move |(at, _)| (at, at + v.len())))
        .collect();
    if spans.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    spans.sort();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    for (start, end) in merged {
        out.push_str(&text[done..start]);
        out.push_str(KNOWN_VALUE_MARKER);
        done = end;
    }
    out.push_str(&text[done..]);
    std::borrow::Cow::Owned(out)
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
        for sandboxed in [false, true] {
            assert_eq!(private_env_names_output(vars.clone(), sandboxed), "A_PASSWORD\nB_TOKEN\nLINK\n");
            // A value with a newline in it is one value: the name is read from the pair, never from text.
            assert_eq!(private_env_names_output([("NOTE", "x\nFAKE_TOKEN=y")], sandboxed), "");
        }
    }

    #[test]
    fn the_rules_are_absolute_for_files_anywhere_and_rooted_for_home_and_data() {
        let data = if cfg!(windows) { PathBuf::from(r"C:\Users\u\.bot-hq") } else { PathBuf::from("/Users/u/.bot-hq") };
        let home = if cfg!(windows) { PathBuf::from(r"C:\Users\u") } else { PathBuf::from("/Users/u") };
        let rules = read_deny_rules_in(Some(&data), None, Some(&home));
        assert!(rules.contains(&"Read(//**/.env)".to_string()));
        assert!(rules.contains(&"Read(//**/.env.local)".to_string()));
        assert!(rules.contains(&"Read(//**/id_rsa)".to_string()));
        assert!(rules.contains(&"Read(~/**/*.pem)".to_string()));
        assert!(!rules.iter().any(|r| r.starts_with("Read(//**/*.")), "no key-file rule everywhere: {rules:?}");
        assert!(rules.contains(&"Read(~/.ssh/**)".to_string()));
        assert!(rules.contains(&"Read(~/.codex*/auth.json)".to_string()));
        let local = if cfg!(windows) { "//c/Users/u/.bot-hq/.local" } else { "//Users/u/.bot-hq/.local" };
        assert!(rules.contains(&format!("Read({local}/*.db)")), "{rules:?}");
        assert!(rules.contains(&format!("Read({local}/restarts/**)")), "{rules:?}");
        // Never a rule for the readable examples, the Context Library or the worktrees.
        assert!(!rules.iter().any(|r| r.contains(".env.example") || r.contains("library") || r.contains("worktrees")), "{rules:?}");
        assert!(rules.iter().all(|r| r.starts_with("Read(//") || r.starts_with("Read(~/")), "{rules:?}");
        // No data folder, no data rules: the names, the key files under `~`
        // (and the temporary folder on Unix), the home places.
        let roots = if cfg!(unix) { 3 } else { 1 };
        assert_eq!(read_deny_rules_in(None, None, Some(&home)).len(), PRIVATE_ANYWHERE.len() + roots * PRIVATE_KEY_FILES.len() + PRIVATE_IN_HOME.len());
    }

    /// #236: key files are denied under the home folder, the data folder, the
    /// working folder and the temporary folder, each once; a folder inside
    /// home is covered by `~`; a filesystem's root is never a root.
    #[cfg(unix)]
    #[test]
    fn key_files_are_denied_under_their_roots_only() {
        let home = Path::new("/Users/u");
        assert_eq!(key_file_roots(None, None, Some(home)), ["~", "//tmp", "//private/tmp"]);
        assert_eq!(
            key_file_roots(Some(Path::new("/Users/u/.bot-hq")), Some(Path::new("/Users/u/Projects/app")), Some(home)),
            ["~", "//tmp", "//private/tmp"],
            "folders inside home are covered by ~"
        );
        assert_eq!(
            key_file_roots(Some(Path::new("/srv/bot-hq")), Some(Path::new("/Volumes/dev/app")), Some(home)),
            ["~", "//srv/bot-hq", "//Volumes/dev/app", "//tmp", "//private/tmp"]
        );
        assert_eq!(key_file_roots(Some(Path::new("/srv/x")), Some(Path::new("/srv/x/")), Some(home)), ["~", "//srv/x", "//tmp", "//private/tmp"], "once");
        assert_eq!(key_file_roots(None, Some(Path::new("/")), Some(home)), ["~", "//tmp", "//private/tmp"], "never the root");
        assert_eq!(key_file_roots(None, Some(Path::new("/tmp")), None), ["~", "//tmp", "//private/tmp"]);
        let rules = read_deny_rules_in(Some(Path::new("/srv/bot-hq")), Some(Path::new("/Volumes/dev/app")), Some(home));
        for p in PRIVATE_KEY_FILES {
            for root in ["~", "//srv/bot-hq", "//Volumes/dev/app", "//tmp", "//private/tmp"] {
                assert!(rules.contains(&format!("Read({root}/**/{p})")), "{root} {p}: {rules:?}");
            }
        }
    }

    /// #236 on Windows: a drive-rooted folder outside home is a root in its
    /// rule form, one inside home is covered by `~`, and there is no
    /// temporary-folder root.
    #[cfg(windows)]
    #[test]
    fn on_windows_key_files_are_denied_under_drive_rooted_roots() {
        let home = Path::new(r"C:\Users\u");
        assert_eq!(key_file_roots(None, None, Some(home)), ["~"]);
        assert_eq!(key_file_roots(Some(Path::new(r"C:\Users\u\.bot-hq")), Some(Path::new(r"D:\dev\app")), Some(home)), ["~", "//d/dev/app"]);
        let rules = read_deny_rules_in(None, Some(Path::new(r"D:\dev\app")), Some(home));
        assert!(rules.contains(&"Read(//d/dev/app/**/*.pem)".to_string()), "{rules:?}");
        assert!(rules.contains(&"Read(~/**/*.key)".to_string()), "{rules:?}");
        assert!(!rules.iter().any(|r| r.contains("tmp")), "{rules:?}");
    }

    /// EYES `c9317eae`: a folder name with pattern characters is written as
    /// literal text, so the rule covers that folder and not a sibling the
    /// unescaped class would match.
    #[test]
    fn pattern_characters_in_a_root_are_escaped() {
        assert_eq!(pattern_literal("//srv/a[b]/c*d?e\\f"), "//srv/a\\[b\\]/c\\*d\\?e\\\\f");
        assert_eq!(pattern_literal("//srv/plain.dir/x"), "//srv/plain.dir/x");
        let home = if cfg!(windows) { PathBuf::from(r"C:\Users\u") } else { PathBuf::from("/Users/u") };
        let (data, work) = if cfg!(windows) {
            (PathBuf::from(r"D:\data[1]"), PathBuf::from(r"D:\work\app[x]"))
        } else {
            (PathBuf::from("/srv/data[1]"), PathBuf::from("/work/app[x]"))
        };
        let rules = read_deny_rules_in(Some(&data), Some(&work), Some(&home));
        let (d, w) = if cfg!(windows) { ("//d/data\\[1\\]", "//d/work/app\\[x\\]") } else { ("//srv/data\\[1\\]", "//work/app\\[x\\]") };
        assert!(rules.contains(&format!("Read({d}/**/*.pem)")), "{rules:?}");
        assert!(rules.contains(&format!("Read({w}/**/*.key)")), "{rules:?}");
        assert!(rules.contains(&format!("Read({d}/.local/*.db)")), "{rules:?}");
        #[cfg(unix)]
        {
            assert!(test_glob::covered(&rules, "/Users/u", "/work/app[x]/certs/k.key"));
            assert!(!test_glob::covered(&rules, "/Users/u", "/work/appx/certs/k.key"), "the sibling the class would match");
            assert!(test_glob::covered(&rules, "/Users/u", "/srv/data[1]/a.pem"));
            assert!(!test_glob::covered(&rules, "/Users/u", "/srv/data1/a.pem"));
            // The matcher itself reads an unescaped class as a class.
            assert!(test_glob::glob("/work/appx/k.key", "work/app[x]/**/*.key"));
            assert!(!test_glob::glob("/work/app[x]/k.key", "work/app[x]/**/*.key"));
        }
    }

    /// EYES `081bda7f`: the whole renderer, both spellings. A Unix folder
    /// whose name holds a backslash keeps it, escaped, and the rule covers
    /// that folder, not the one the backslash read as a separator would
    /// name; a Windows path's backslashes are separators.
    #[test]
    fn a_backslash_is_a_separator_only_in_a_windows_path() {
        assert_eq!(absolute_rule_path(Path::new(r"D:\data\bot-hq")).as_deref(), Some("//d/data/bot-hq"));
        let home = if cfg!(windows) { PathBuf::from(r"C:\Users\u") } else { PathBuf::from("/Users/u") };
        let rules = read_deny_rules_in(Some(Path::new(r"D:\data\x")), None, Some(&home));
        assert!(rules.contains(&"Read(//d/data/x/**/*.pem)".to_string()), "{rules:?}");
        assert!(rules.contains(&"Read(//d/data/x/.local/*.db)".to_string()), "{rules:?}");
        #[cfg(unix)]
        {
            assert_eq!(absolute_rule_path(Path::new(r"/srv/a\b")).as_deref(), Some(r"//srv/a\b"));
            let rules = read_deny_rules_in(Some(Path::new(r"/srv/a\b")), Some(Path::new(r"/work/c\d")), Some(&home));
            assert!(rules.contains(&r"Read(//srv/a\\b/**/*.pem)".to_string()), "{rules:?}");
            assert!(rules.contains(&r"Read(//work/c\\d/**/*.key)".to_string()), "{rules:?}");
            assert!(rules.contains(&r"Read(//srv/a\\b/.local/*.db)".to_string()), "{rules:?}");
            assert!(!rules.iter().any(|r| r.contains("//srv/a/b") || r.contains("//work/c/d")), "{rules:?}");
            assert!(test_glob::covered(&rules, "/Users/u", r"/srv/a\b/k.pem"));
            assert!(test_glob::covered(&rules, "/Users/u", r"/work/c\d/x/k.key"));
            assert!(!test_glob::covered(&rules, "/Users/u", "/srv/a/b/k.pem"));
            assert!(!test_glob::covered(&rules, "/Users/u", "/srv/ab/k.pem"));
        }
    }

    /// A reading of Claude Code's path patterns (gitignore rules: `**` any
    /// folders, `*` and `?` within one name, `[…]` a class, `\` escapes the
    /// next character), for the tests of what the literal rules cover.
    #[cfg(unix)]
    mod test_glob {
        fn seg(t: &[char], p: &[char]) -> bool {
            match p.split_first() {
                None => t.is_empty(),
                Some(('\\', rest)) => match rest.split_first() {
                    Some((c, rest)) => t.split_first().is_some_and(|(h, tail)| h == c && seg(tail, rest)),
                    None => false,
                },
                Some(('*', rest)) => (0..=t.len()).any(|k| seg(&t[k..], rest)),
                Some(('?', rest)) => t.split_first().is_some_and(|(_, tail)| seg(tail, rest)),
                Some(('[', rest)) => match rest.iter().position(|&c| c == ']') {
                    Some(end) => t.split_first().is_some_and(|(h, tail)| rest[..end].contains(h) && seg(tail, &rest[end + 1..])),
                    None => t.split_first().is_some_and(|(h, tail)| *h == '[' && seg(tail, rest)),
                },
                Some((c, rest)) => t.split_first().is_some_and(|(h, tail)| h == c && seg(tail, rest)),
            }
        }
        fn walk(t: &[&str], p: &[&str]) -> bool {
            match p.split_first() {
                None => t.is_empty(),
                Some((&"**", rest)) => (0..=t.len()).any(|k| walk(&t[k..], rest)),
                Some((first, rest)) => t.split_first().is_some_and(|(h, tail)| {
                    seg(&h.chars().collect::<Vec<_>>(), &first.chars().collect::<Vec<_>>()) && walk(tail, rest)
                }),
            }
        }
        /// Whether `path` matches the pattern (written without its leading `/`s).
        pub fn glob(path: &str, pattern: &str) -> bool {
            let t: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            let p: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
            walk(&t, &p)
        }
        /// Whether any of the `Read(…)` rules covers `path`, `~` being `home`.
        pub fn covered(rules: &[String], home: &str, path: &str) -> bool {
            rules
                .iter()
                .map(|r| r.trim_start_matches("Read(").trim_end_matches(')').to_string())
                .map(|p| match p.strip_prefix("~/") {
                    Some(rest) => format!("{home}/{rest}"),
                    None => p.trim_start_matches('/').to_string(),
                })
                .any(|p| glob(path, &p))
        }
    }

    /// #236: the literal rules a participant is given, read as Claude Code
    /// reads a path pattern (gitignore-style, `**` any folders, `*` within
    /// one name), cover no public certificate bundle, macOS's or Linux's,
    /// and still cover a key in the home folder, the data folder, the working
    /// folder and the temporary folder.
    #[cfg(unix)]
    #[test]
    fn no_rule_covers_a_public_certificate_bundle() {
        let home = "/Users/u";
        let rules = read_deny_rules_in(Some(Path::new("/srv/bot-hq")), Some(Path::new("/Volumes/dev/app")), Some(Path::new(home)));
        let patterns = &rules;
        let covered = |path: &str| test_glob::covered(&rules, home, path);
        for bundle in [
            "/etc/ssl/cert.pem",
            "/private/etc/ssl/cert.pem",
            "/etc/pki/tls/cert.pem",
            "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/ssl/certs/ISRG_Root_X1.pem",
            "/usr/lib/ssl/cert.pem",
            "/opt/homebrew/etc/openssl@3/cert.pem",
            "/usr/local/etc/openssl@3/cert.pem",
        ] {
            assert!(!covered(bundle), "{bundle} is denied: {patterns:?}");
        }
        for key in [
            "/Users/u/x.pem",
            "/Users/u/keys/deploy.key",
            "/srv/bot-hq/a.p12",
            "/Volumes/dev/app/certs/server.pfx",
            "/tmp/k.pem",
            "/private/tmp/sub/k.key",
            "/anywhere/.env",
            "/anywhere/id_rsa",
        ] {
            assert!(covered(key), "{key} is not denied: {patterns:?}");
        }
    }

    /// The index of Find in record holds the words of the record: the rules a
    /// participant is started with cover it and SQLite's files beside it as
    /// they cover `bot-hq.db`. The path is the one the index is made at.
    #[cfg(unix)]
    #[test]
    fn the_records_index_is_covered_as_the_database_is() {
        let home = "/Users/u";
        let data = Path::new("/srv/bot-hq");
        let database = crate::paths::Paths::for_data_dir(data.to_path_buf()).db_path;
        let index = crate::storage::record_index::RecordIndex::new(&database, crate::policy::secret_scan::redact, |_| None);
        let rules = read_deny_rules_in(Some(data), None, Some(Path::new(home)));
        for file in [&database, index.file()] {
            for end in ["", "-wal", "-shm"] {
                let path = format!("{}{end}", file.display());
                assert!(test_glob::covered(&rules, home, &path), "{path} is not denied: {rules:?}");
            }
        }
        assert!(!test_glob::covered(&rules, home, "/srv/bot-hq/.local/logs/a.log"));
    }

    #[test]
    fn a_windows_path_is_written_in_its_posix_form() {
        assert_eq!(absolute_rule_path(Path::new(r"D:\data\bot-hq")).as_deref(), Some("//d/data/bot-hq"));
        assert_eq!(absolute_rule_path(Path::new("/srv/bot-hq")).as_deref(), Some("//srv/bot-hq"));
        assert_eq!(absolute_rule_path(Path::new("relative/dir")), None);
    }

    #[test]
    fn the_env_file_line_asks_the_program_and_unsets_only_what_it_prints() {
        let line = env_file_line(Path::new("/Apps/it's bot-hq"), Path::new("/Users/u/.bot-hq"), false);
        assert_eq!(
            line,
            "for __bhq_private in $('/Apps/it'\\''s bot-hq' policy-check private-env-names --data-dir '/Users/u/.bot-hq' 2>/dev/null); do unset \"$__bhq_private\"; done; unset __bhq_private\n"
        );
        assert_eq!(
            env_file_line(Path::new("/Apps/bot-hq"), Path::new("/Users/u/.bot-hq"), true),
            "for __bhq_private in $('/Apps/bot-hq' policy-check private-env-names --data-dir '/Users/u/.bot-hq' --sandboxed 2>/dev/null); do unset \"$__bhq_private\"; done; unset __bhq_private\n"
        );
        let group = env_scrub_group(Path::new("/Apps/bot-hq"), Path::new("/Users/u/.bot-hq"), false);
        assert!(group.get("matcher").is_none(), "every source: startup, resume, clear, compact");
        assert_eq!(group["hooks"][0]["command"], "'/Apps/bot-hq' policy-check private-env-file --data-dir '/Users/u/.bot-hq'");
    }

    /// A synthetic environment shaped as Claude Code's sandbox runtime
    /// writes it (2.1.347), with one credential of the user's beside it.
    /// Every value is a canary.
    fn runtime_env() -> Vec<(String, String)> {
        let http = "http://srt-canary:ticket-canary-0301@localhost:53111";
        let socks = "socks5h://srt-canary:ticket-canary-0301@localhost:53112";
        [
            ("SANDBOX_RUNTIME", "1"),
            ("http_proxy", http),
            ("HTTP_PROXY", http),
            ("https_proxy", http),
            ("HTTPS_PROXY", http),
            ("all_proxy", socks),
            ("ALL_PROXY", socks),
            ("FTP_PROXY", socks),
            ("grpc_proxy", socks),
            ("DOCKER_HTTPS_PROXY", http),
            ("NPM_CONFIG_HTTPS_PROXY", http),
            ("GLOBAL_AGENT_HTTP_PROXY", http),
            ("CLOUDSDK_PROXY_TYPE", "http"),
            ("CLOUDSDK_PROXY_ADDRESS", "localhost"),
            ("CLOUDSDK_PROXY_PORT", "53111"),
            ("CLOUDSDK_PROXY_USERNAME", "srt-canary"),
            ("CLOUDSDK_PROXY_PASSWORD", "ticket-canary-0301"),
            ("no_proxy", "localhost,127.0.0.1,::1"),
            ("GITHUB_TOKEN", "canary-value-0302"),
        ]
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
    }

    fn with(env: &[(String, String)], name: &str, value: Option<&str>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = env.iter().filter(|(n, _)| n != name).cloned().collect();
        if let Some(value) = value {
            out.push((name.to_string(), value.to_string()));
        }
        out
    }

    /// #235: inside the sandbox runtime, a sandboxed participant's line keeps
    /// the runtime's own loopback proxy and not a credential of the user's;
    /// outside it, nothing changes; the spawn's stripping is unchanged; and
    /// the line of a participant NOT started in the sandbox (no
    /// `--sandboxed`) removes the same runtime-shaped proxy, `SANDBOX_RUNTIME`
    /// and all (EYES `fa805012`).
    #[test]
    fn the_sandbox_runtimes_own_proxy_is_kept_and_nothing_else() {
        let env = runtime_env();
        let every = [
            "ALL_PROXY", "CLOUDSDK_PROXY_PASSWORD", "DOCKER_HTTPS_PROXY", "FTP_PROXY", "GITHUB_TOKEN", "GLOBAL_AGENT_HTTP_PROXY",
            "HTTPS_PROXY", "HTTP_PROXY", "NPM_CONFIG_HTTPS_PROXY", "all_proxy", "grpc_proxy", "http_proxy", "https_proxy",
        ];
        assert_eq!(private_env_names_in_command(env.clone()), ["GITHUB_TOKEN"], "the runtime's proxy stays");
        assert_eq!(private_env_names_output(env.clone(), true), "GITHUB_TOKEN\n");
        // Opted out: every password-bearing value, the runtime's shape or not.
        assert_eq!(private_env_names_output(env.clone(), false), every.map(|n| format!("{n}\n")).concat());
        // The spawn's own stripping: unchanged, every password-bearing value.
        assert_eq!(private_env_names(env.clone()), every);
        // No runtime: today's behaviour, byte for byte.
        let outside = with(&env, "SANDBOX_RUNTIME", None);
        assert_eq!(private_env_names_in_command(outside.clone()), private_env_names(outside.clone()));
        assert_eq!(private_env_names_in_command(with(&env, "SANDBOX_RUNTIME", Some(""))), private_env_names(outside));

        // Each mismatch puts the variable back on the list.
        let removed = |env: Vec<(String, String)>, name: &str| private_env_names_in_command(env).contains(&name.to_string());
        for (value, why) in [
            ("http://srt-canary:ticket-canary-0301@proxy.example:53111", "another host"),
            ("http://srt-canary:ticket-canary-0301@localhost.example:53111", "a host that only begins as loopback"),
            ("http://srt-canary:ticket-canary-0301@127.0.0.2:53111", "another loopback address"),
            ("http://other:ticket-canary-0301@localhost:53111", "another user"),
            ("http://srt-canary:other-0303@localhost:53111", "another password"),
            ("http://srt-canary:ticket-canary-0301@localhost:9999", "another port"),
            ("http://srt-canary:ticket-canary-0301@localhost:53111/x", "a path"),
            ("http://srt-canary:ticket-canary-0301@localhost:53111/?q=1", "a query"),
            ("ftp://srt-canary:ticket-canary-0301@localhost:53111", "another scheme"),
        ] {
            assert!(removed(with(&env, "https_proxy", Some(value)), "https_proxy"), "{why}: {value}");
        }
        // A loopback URL under a name the runtime does not write.
        assert!(removed(with(&env, "MY_PROXY_URL", Some("http://srt-canary:ticket-canary-0301@localhost:53111")), "MY_PROXY_URL"));
        // The runtime's identity must be whole: without any one of its four
        // `CLOUDSDK_PROXY_*`, or with a non-loopback address, nothing is kept.
        for (name, value) in [
            ("CLOUDSDK_PROXY_ADDRESS", None),
            ("CLOUDSDK_PROXY_ADDRESS", Some("proxy.example")),
            ("CLOUDSDK_PROXY_USERNAME", None),
            ("CLOUDSDK_PROXY_USERNAME", Some("")),
            ("CLOUDSDK_PROXY_PASSWORD", None),
            ("CLOUDSDK_PROXY_PORT", None),
        ] {
            let names = private_env_names_in_command(with(&env, name, value));
            for proxy in ["https_proxy", "ALL_PROXY", "grpc_proxy"] {
                assert!(names.contains(&proxy.to_string()), "{name}={value:?}: {proxy} kept: {names:?}");
            }
            if name != "CLOUDSDK_PROXY_PASSWORD" {
                assert!(names.contains(&"CLOUDSDK_PROXY_PASSWORD".to_string()), "{name}={value:?}: {names:?}");
            }
        }
        // A loopback proxy URL of the right shape and name, with no runtime
        // identity beside it, is removed.
        let bare: Vec<(String, String)> =
            [("SANDBOX_RUNTIME", "1"), ("https_proxy", "http://u:p-canary@127.0.0.1:8080"), ("all_proxy", "socks5h://u:p-canary@[::1]:1080")]
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect();
        assert_eq!(private_env_names_in_command(bare), ["all_proxy", "https_proxy"]);
    }

    /// #235: what bot-hq stores of a command's output — the runtime's proxy
    /// URL and an assignment of its password are redacted; the password
    /// printed bare, with neither shape, is not (a documented limit: the
    /// value is the runtime's per-command ticket to its loopback proxy).
    #[test]
    fn a_printed_proxy_ticket_is_redacted_in_its_url_and_assigned_forms() {
        let printed = "https_proxy=http://srt-canary:ticket-canary-0301@localhost:53111\n\
                       ALL_PROXY=socks5h://srt-canary:ticket-canary-0301@localhost:53112\n\
                       CLOUDSDK_PROXY_PASSWORD=ticket-canary-0301\n";
        let stored = crate::policy::secret_scan::redact(printed);
        assert!(!stored.contains("ticket-canary-0301"), "{stored}");
        assert!(stored.contains("srt-canary") || stored.contains("[redacted"), "{stored}");
        let bare = crate::policy::secret_scan::redact("ticket-canary-0301\n");
        assert_eq!(bare, "ticket-canary-0301\n", "a bare value has no shape to find");
    }

    /// Makes `program` a script with this text. Another process writes it: a
    /// child started by a test beside this one could hold a file open that we
    /// wrote, and Linux runs no program that is open for writing.
    #[cfg(unix)]
    fn write_program(program: &Path, text: &str) {
        let source = program.with_extension("txt");
        std::fs::write(&source, text).unwrap();
        let made = std::process::Command::new("/bin/sh")
            .args(["-c", "cp \"$1\" \"$2\" && chmod 755 \"$2\"", "sh"])
            .args([source.as_path(), program])
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// #235, in a real shell: the line keeps the runtime's proxy and still
    /// unsets the user's credential (the names printed are the program's own
    /// answer for this environment).
    #[cfg(unix)]
    #[test]
    fn in_a_real_shell_the_runtimes_proxy_survives_the_env_file_line() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bot-hq");
        let env = runtime_env();
        // The stand-in answers as the program does for this environment,
        // with the flag or without it.
        write_program(
            &fake,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n  *--sandboxed*) printf '%s' '{}' ;;\n  *) printf '%s' '{}' ;;\nesac\n",
                private_env_names_output(env.clone(), true),
                private_env_names_output(env.clone(), false),
            ),
        );
        for (sandboxed, expected) in [(true, "http://srt-canary:ticket-canary-0301@localhost:53111|ticket-canary-0301|gone"), (false, "gone|gone|gone")] {
        let line = env_file_line(&fake, dir.path(), sandboxed);
        for shell in ["/bin/sh", "/bin/zsh", "/bin/bash"] {
            if !Path::new(shell).exists() {
                continue;
            }
            let out = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!("{line}printf '%s|%s|%s' \"${{https_proxy-gone}}\" \"${{CLOUDSDK_PROXY_PASSWORD-gone}}\" \"${{GITHUB_TOKEN-gone}}\""))
                .env_clear()
                .envs(env.iter().map(|(n, v)| (n.as_str(), v.as_str())))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{shell}, sandboxed {sandboxed}: {}", String::from_utf8_lossy(&out.stderr));
        }
        }
    }

    /// EYES `fa805012`, `4872bc03`: the scrub step bot-hq builds carries
    /// `--sandboxed` only when it is built for a sandboxed participant; a
    /// hook of the user's that merely holds the same words is kept as it is.
    #[test]
    fn only_the_step_built_for_a_sandboxed_participant_asks_for_the_sandboxed_names() {
        let (exe, data) = (Path::new("/Apps/bot-hq"), Path::new("/Users/u/.bot-hq"));
        let step = |g: &Value| g["hooks"][0]["command"].as_str().unwrap().to_string();
        assert_eq!(step(&env_scrub_group(exe, data, false)), "'/Apps/bot-hq' policy-check private-env-file --data-dir '/Users/u/.bot-hq'");
        assert_eq!(step(&env_scrub_group(exe, data, true)), "'/Apps/bot-hq' policy-check private-env-file --data-dir '/Users/u/.bot-hq' --sandboxed");
        let own = json!({ "hooks": [{ "type": "command", "command": "'/Apps/bot-hq' policy-check private-env-file --data-dir '/Users/u/.bot-hq'; echo mine" }] });
        let mut settings = Map::new();
        settings.insert("hooks".into(), json!({ "SessionStart": [own.clone()] }));
        merge_into(&mut settings, &[], Some(env_scrub_group(exe, data, true))).unwrap();
        assert_eq!(settings["hooks"]["SessionStart"][0], own, "the user's hook is untouched");
        assert!(step(&settings["hooks"]["SessionStart"][1]).ends_with(" --sandboxed"));
    }

    /// The line, sourced by a real shell, unsets what the program prints and
    /// nothing else, in sh and in zsh (whose unquoted `$(…)` is split too).
    #[cfg(unix)]
    #[test]
    fn the_env_file_line_unsets_the_printed_names_in_a_real_shell() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake bot-hq");
        write_program(&fake, "#!/bin/sh\nprintf 'CANARY_A_TOKEN\\nCANARY_B_PASSWORD\\n'\n");
        let line = env_file_line(&fake, dir.path(), false);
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
        let line = env_file_line(&dir.path().join("missing"), dir.path(), false);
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
        let root = tempfile::tempdir().unwrap();
        let odd = "a $HOME `echo x` \"q\" 'it' ; | & * ? ~ (b)";
        let place = root.path().join(odd);
        std::fs::create_dir_all(&place).unwrap();
        let exe = place.join("bot-hq");
        let data = place.join("data $USER");
        let record = root.path().join("calls");
        // The stand-in records each call's arguments, one per line; asked for
        // the names it prints one; asked to arm, it appends the real line.
        let armed = env_file_line(&exe, &data, false);
        write_program(
            &exe,
            &format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> {rec}; done; printf -- '--\\n' >> {rec}\ncase \"$2\" in\n  private-env-names) printf 'CANARY_C_TOKEN\\n' ;;\n  private-env-file) printf '%s' {line} >> \"$CLAUDE_ENV_FILE\" ;;\nesac\n",
                rec = sh_quote(&record.to_string_lossy()),
                line = sh_quote(&armed),
            ),
        );
        let env_file = root.path().join("env file.sh");
        let group = env_scrub_group(&exe, &data, false);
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
    fn known_values_come_from_private_names_private_keys_and_url_passwords() {
        let env = [
            ("CANARY_API_TOKEN", "canary-value-0501"),
            ("CANARY_PLAIN", "plain-value-not-secret"),
            ("SHORT_TOKEN", "abc"),
            ("LINK", "postgres://u:canary-value-0502@db.invalid/app"),
        ];
        let file = "# comment\nexport CANARY_DB_PASSWORD='canary-value-0503'\nDB_HOST=localhost.invalid\nAPI_SECRET=\"canary-value-0504\"\nSESSION_KEY=canary-value-0505 # a comment\nCANARY_API_TOKEN=canary-value-0501\nQUOTED_TOKEN=\"canary-value-0506\" # a note\nSINGLE_TOKEN='canary-value-0507'   # a note\nESCAPED_TOKEN=\"canary-\\\"value-0508\" #x\n".to_string();
        let known = known_values(env, &[file]);
        for v in ["canary-value-0501", "canary-value-0502", "canary-value-0503", "canary-value-0504", "canary-value-0505", "canary-value-0506", "canary-value-0507", "canary-\\\"value-0508", "canary-\"value-0508", "postgres://u:canary-value-0502@db.invalid/app"] {
            assert!(known.contains(&v.to_string()), "{v}: {known:?}");
        }
        assert!(!known.iter().any(|v| v == "abc" || v.contains("plain-value") || v.contains("localhost")), "{known:?}");
        assert!(!known.iter().any(|v| v.contains('#') || v.starts_with('"') || v.starts_with('\'')), "no comment or quote kept: {known:?}");
        assert_eq!(known.iter().filter(|v| *v == "canary-value-0501").count(), 1, "no repeats: {known:?}");
        assert!(known.windows(2).all(|w| w[0].len() >= w[1].len()), "longest first: {known:?}");
    }

    #[test]
    fn known_values_are_replaced_bare_quoted_and_assigned_but_not_when_transformed() {
        let known = vec!["canary-value-0601".to_string(), "redacted".to_string()];
        let text = "bare canary-value-0601 and \"canary-value-0601\" and X=canary-value-0601;\nsplit canary-val\nue-0601 and Y2FuYXJ5LXZhbHVlLTA2MDE= stays";
        let shown = redact_known(text, &known);
        assert_eq!(
            shown,
            "bare [redacted: a private value] and \"[redacted: a private value]\" and X=[redacted: a private value];\nsplit canary-val\nue-0601 and Y2FuYXJ5LXZhbHVlLTA2MDE= stays"
        );
        // A value that is part of the marker's own words is replaced only where it stood in the text.
        assert_eq!(redact_known("was redacted here", &known), "was [redacted: a private value] here");
        assert!(matches!(redact_known("nothing here", &known), std::borrow::Cow::Borrowed(_)));
        // Overlapping values are one span.
        let overlapping = vec!["abcdefghij".to_string(), "efghijklmn".to_string()];
        assert_eq!(redact_known("xxabcdefghijklmnxx", &overlapping), "xx[redacted: a private value]xx");
    }

    #[test]
    fn only_regular_private_env_files_at_the_root_are_read_and_a_cut_line_is_dropped() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        std::fs::write(root.join(".env"), "CANARY_DB_PASSWORD=canary-value-0701\n").unwrap();
        std::fs::write(root.join(".env.example"), "CANARY_DB_PASSWORD=example-only-0702\n").unwrap();
        std::fs::write(root.join(".env.staging.local"), "STAGING_TOKEN=canary-value-0703\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/.env"), "DEEP_TOKEN=canary-value-0704\n").unwrap();
        // Long: the last line is cut by the cap and must not yield a value.
        let mut long = "FILLER=x\n".repeat(ENV_FILE_MOST_BYTES / 9);
        long.truncate(ENV_FILE_MOST_BYTES - 30);
        long.push_str("\nCUT_TOKEN=canary-value-0705-and-it-goes-on-past-the-cap\n");
        std::fs::write(root.join(".env.production"), &long).unwrap();
        let texts = private_env_files(root);
        let known = known_values(Vec::<(String, String)>::new(), &texts);
        assert!(known.contains(&"canary-value-0701".to_string()) && known.contains(&"canary-value-0703".to_string()), "{known:?}");
        assert!(!known.iter().any(|v| v.contains("0702") || v.contains("0704") || v.contains("0705")), "{known:?}");
        assert!(texts.iter().all(|t| t.len() <= ENV_FILE_MOST_BYTES && (t.is_empty() || t.ends_with('\n'))));
        for name in [".env", ".env.local", ".env.production", ".env.dev.local"] {
            assert!(is_private_env_file_name(name), "{name}");
        }
        for name in [".env.example", ".env.sample", ".env..local", ".envrc", "env"] {
            assert!(!is_private_env_file_name(name), "{name}");
        }
    }

    /// A link or a pipe at an environment file's name is never read or
    /// waited on (EYES: the check is made on the opened descriptor).
    #[cfg(unix)]
    #[test]
    fn a_link_or_a_pipe_at_an_env_files_name_is_not_read() {
        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("real"), "LINKED_TOKEN=canary-value-0801\n").unwrap();
        std::os::unix::fs::symlink(outside.path().join("real"), repo.path().join(".env")).unwrap();
        let fifo = repo.path().join(".env.local");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        let started = std::time::Instant::now();
        assert!(private_env_files(repo.path()).is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "the pipe was waited on");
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
