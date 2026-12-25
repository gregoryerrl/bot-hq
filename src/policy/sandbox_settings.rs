//! The `sandbox` block of a Claude Code participant's `--settings` when its
//! project turned Claude Code's sandbox on (#217 C2b-3).
//!
//! What the block holds:
//! - `enabled`, `failIfUnavailable` (no sandbox, no start) and
//!   `allowUnsandboxedCommands: false` (in bypass mode an unsandboxed retry
//!   would otherwise run with no prompt);
//! - `network.allowLocalBinding`, so a git hook inside the sandbox reaches the
//!   app on loopback (macOS);
//! - `filesystem.allowWrite`: the build caches measured to be needed;
//! - `filesystem.denyWrite`: the trust anchors — the repository's hooks
//!   folder (wherever `core.hooksPath` puts it), its common `config`, the
//!   worktree's `config.worktree`, and the data folder except the path down to
//!   the participant's own working folder and git folders;
//! - `filesystem.denyRead`: the C2a anywhere-patterns in the forms Linux
//!   applies (one entry per root; Claude Code already turns C2a's `Read`
//!   rules into macOS denies);
//! - `credentials.envVars`: a `deny` for each private variable name.
//!
//! A `sandbox` block the participant's role or model row brings is merged
//! into it keeping only what narrows (`merge_into`).
//!
//! Sandbox paths are plain: `/abs`, `~/home-relative`. They are not the
//! `//abs` form of `Read(…)` rules.
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The build caches a sandboxed build writes to, each measured as needed.
pub const CACHE_WRITES: &[&str] = &["~/.cargo/registry", "~/.cargo/git", "~/.npm"];

/// The repository's git folders a participant's work needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPlaces {
    /// The checkout's top folder (where its `.claude` project settings are).
    pub top: PathBuf,
    /// The common git folder (objects, refs, the shared `config`).
    pub common_dir: PathBuf,
    /// This worktree's own git folder (`<common>/worktrees/<name>` for a
    /// linked worktree, the common folder otherwise).
    pub git_dir: PathBuf,
    /// Where git reads hooks from: `<common>/hooks`, or `core.hooksPath`.
    pub hooks_dir: PathBuf,
}

/// Ask git where `working_dir`'s folders are, with bot-hq's own environment.
/// `Ok(None)`: no `.git` in the working folder or any folder above it — not a
/// checkout, nothing of a repository to protect. `Err`: a checkout whose
/// places git cannot establish; the spawn is refused.
pub fn git_places(working_dir: &Path) -> Result<Option<GitPlaces>, String> {
    git_places_in(working_dir, std::env::vars_os())
}

/// [`git_places`] with the environment the command would inherit given. Every
/// `GIT_*` variable is left out (`GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_COMMON_DIR`, `GIT_CONFIG_*`, `GIT_CEILING_DIRECTORIES`, …): what is
/// asked is the checkout at `working_dir` itself, not the one bot-hq's
/// environment would select.
pub fn git_places_in(
    working_dir: &Path,
    inherited: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<Option<GitPlaces>, String> {
    // A `.git` that cannot be looked at counts as one: only "not found"
    // everywhere above makes this "not a checkout".
    let checkout = working_dir.ancestors().any(|dir| present(&dir.join(".git")).unwrap_or(true));
    let fail = |why: String| {
        if checkout {
            Err(format!("the git folders of {} could not be established ({why})", working_dir.display()))
        } else {
            Ok(None)
        }
    };
    // Plain git, as `hooks::resolve_hooks_dir`: `rev-parse` runs no
    // config-named program, and the hardened form's `core.hooksPath` would
    // answer `--git-path hooks` with its own decoy.
    let mut cmd = crate::process::command("git");
    cmd.env_clear()
        .envs(inherited.into_iter().filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_")))
        .arg("-C")
        .arg(working_dir)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--git-dir",
            "--git-path",
            "hooks",
        ]);
    let out = match cmd.output() {
        Ok(out) => out,
        Err(err) => return fail(format!("git did not run: {err}")),
    };
    if !out.status.success() {
        return fail(format!("git rev-parse: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return fail("git's answer is not UTF-8".into());
    };
    let lines: Vec<PathBuf> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect();
    let Ok([top, common_dir, git_dir, hooks_dir]) = <[PathBuf; 4]>::try_from(lines) else {
        return fail("git gave an unexpected answer".into());
    };
    // The checkout git answered for is the one the participant works in.
    let canon = |p: &Path| p.canonicalize().ok();
    let (Some(top_c), Some(wd_c)) = (canon(&top), canon(working_dir)) else {
        return fail("the checkout's folder cannot be resolved".into());
    };
    if !wd_c.starts_with(&top_c) {
        return fail(format!("git answered for {}", top.display()));
    }
    if ![&common_dir, &git_dir, &hooks_dir].iter().all(|p| p.is_absolute()) || !common_dir.is_dir() || !git_dir.is_dir() {
        return fail("git named folders that are not there".into());
    }
    Ok(Some(GitPlaces { top, common_dir, git_dir, hooks_dir }))
}

/// What the block is built from.
#[derive(Debug, Clone)]
pub struct SandboxInputs<'a> {
    pub data_dir: &'a Path,
    pub working_dir: Option<&'a Path>,
    pub git: Option<GitPlaces>,
    /// Private variable names (`boundary::private_env_names`).
    pub private_env: Vec<String>,
    /// The hosts the project's policy lists (`sandbox_network`).
    pub network: Vec<String>,
}

/// A path as a sandbox list reads it: absolute, `/`-separated. None for a
/// path that is not absolute or not UTF-8.
fn sandbox_path(path: &Path) -> Option<String> {
    let text = path.to_str()?.replace('\\', "/");
    text.starts_with('/').then(|| text.trim_end_matches('/').to_string()).filter(|t| !t.is_empty())
}

/// Everything under `root` except the paths down to each of `keep`: when no
/// `keep` lies under `root`, `root` itself; otherwise, at each level, every
/// existing entry that is neither a kept path nor on the way to one. A kept
/// path is left whole. Entries created after this runs are not listed.
pub fn deny_beside(root: &Path, keep: &[&Path]) -> Result<Vec<PathBuf>, String> {
    let under: Vec<&Path> = keep.iter().copied().filter(|k| k.starts_with(root)).collect();
    if under.contains(&root) {
        return Ok(Vec::new());
    }
    if under.is_empty() {
        return Ok(vec![root.to_path_buf()]);
    }
    let mut out = Vec::new();
    for entry in entries(root)? {
        if under.iter().any(|k| k.starts_with(&entry)) {
            out.extend(deny_beside(&entry, &under)?);
        } else {
            out.push(entry);
        }
    }
    Ok(out)
}

/// Whether `path` exists. Only "not found" is absence; any other failure to
/// look is an error, so an unverified place never passes as missing.
pub fn present(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("{} cannot be checked ({err})", path.display())),
    }
}

/// The entries of `dir`, sorted. Empty only when `dir` is not found; a
/// folder that cannot be listed, or an entry that cannot be read, is an error.
pub fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let listed = match std::fs::read_dir(dir) {
        Ok(listed) => listed,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("{} cannot be listed ({err})", dir.display())),
    };
    let mut out = listed
        .map(|entry| entry.map(|e| e.path()).map_err(|err| format!("{} cannot be listed ({err})", dir.display())))
        .collect::<Result<Vec<_>, _>>()?;
    out.sort();
    Ok(out)
}

/// The folder, under the data folder's `.local`, that a sandboxed
/// participant's `gh` reads as its configuration (`GH_CONFIG_DIR`): empty,
/// so `gh` starts with no stored sign-in, and write-denied, so nothing can
/// be stored there. The user's own `gh` configuration stays denied whole.
pub const GH_CONFIG_FOLDER: &str = "sandbox-gh";

/// [`GH_CONFIG_FOLDER`] made ready before a spawn: created when absent, its
/// mode 700, and refused when it is not a plain folder or holds anything
/// (bot-hq keeps it empty; whatever is there was put there by someone else).
pub fn gh_config_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = data_dir.join(".local").join(GH_CONFIG_FOLDER);
    if !present(&dir)? {
        std::fs::create_dir_all(&dir).map_err(|err| format!("{} cannot be made ({err})", dir.display()))?;
    }
    let meta = dir.symlink_metadata().map_err(|err| format!("{} cannot be checked ({err})", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder; bot-hq gives it to a sandboxed `gh` as an empty one", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("{} cannot be made private ({err})", dir.display()))?;
    }
    if let Some(entry) = entries(&dir)?.first() {
        return Err(format!(
            "{} holds {}; bot-hq gives that folder to a sandboxed `gh` as an empty one, so remove what is in it",
            dir.display(),
            entry.display()
        ));
    }
    Ok(dir)
}

/// The data folder's places a sandboxed command must never write, whether or
/// not they exist yet (Linux binds only what exists; macOS matches by path).
fn data_anchors(data_dir: &Path) -> Vec<PathBuf> {
    let local = data_dir.join(".local");
    let mut out: Vec<PathBuf> = [
        "boundary-probe",
        "hook-verify-key",
        "hook-keys",
        "hook-token",
        "signaling-addr",
        "session-policies",
        "bot-hq.db",
        "bot-hq.db-wal",
        "bot-hq.db-shm",
        GH_CONFIG_FOLDER,
    ]
    .iter()
    .map(|name| local.join(name))
    .collect();
    // The index of Find in record: as private as the database it is made from.
    out.extend(["", "-wal", "-shm"].map(|end| local.join(format!("{}{end}", crate::storage::record_index::FILE_NAME))));
    out.push(crate::policy::hook_trust::probe_path(data_dir));
    out.push(crate::policy::hook_trust::verify_key_path(data_dir));
    out.push(crate::policy::hook_trust::signing_key_dir(data_dir));
    out.push(data_dir.join("config"));
    out.push(data_dir.join("library"));
    out
}

/// The `filesystem.denyWrite` list, sorted and without repeats. An error
/// when a place it must list cannot be looked at or written as a path.
pub fn deny_writes(inputs: &SandboxInputs<'_>) -> Result<Vec<String>, String> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(git) = &inputs.git {
        paths.push(git.hooks_dir.clone());
        paths.push(git.common_dir.join("hooks"));
        paths.push(git.common_dir.join("config"));
        paths.push(git.git_dir.join("config.worktree"));
        // Every linked worktree's own config, by name: a write list takes no
        // wildcard in the middle on Linux.
        paths.extend(entries(&git.common_dir.join("worktrees"))?.into_iter().map(|e| e.join("config.worktree")));
    }
    if let Some(wd) = inputs.working_dir {
        // What redirects or extends a program run here by someone else,
        // outside the sandbox: a linked worktree's `.git` file (it names the
        // git folder, so its config and hooks), Claude Code's project
        // settings (hooks) and MCP servers. A `.git` that is not a folder is
        // denied whatever it is, and so is one not there yet (a native run's
        // worktree is made after this is written); a main checkout's `.git`
        // folder is its own git folder, kept.
        let dot_git = wd.join(".git");
        if !(present(&dot_git)? && dot_git.is_dir()) {
            paths.push(dot_git);
        }
        for name in [".claude/settings.json", ".claude/settings.local.json", ".mcp.json"] {
            paths.push(wd.join(name));
        }
    }
    let mut keep: Vec<&Path> = Vec::new();
    if let Some(wd) = inputs.working_dir {
        keep.push(wd);
    }
    if let Some(git) = &inputs.git {
        keep.push(&git.common_dir);
        keep.push(&git.git_dir);
    }
    paths.extend(deny_beside(inputs.data_dir, &keep)?);
    paths.extend(data_anchors(inputs.data_dir));
    // A kept place is never denied whole by an anchor (the working folder
    // itself inside the data folder stays writable).
    let mut out: Vec<String> = paths
        .into_iter()
        .filter(|p| !keep.iter().any(|k| k.starts_with(p)))
        .map(|p| sandbox_path(&p).ok_or_else(|| format!("{} cannot be named in the sandbox's settings", p.display())))
        .collect::<Result<_, _>>()?;
    out.sort();
    out.dedup();
    Ok(out)
}

/// The `filesystem.denyRead` list: each C2a anywhere-pattern under the
/// working folder and under home, the forms Linux applies.
pub fn deny_reads(inputs: &SandboxInputs<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let roots: Vec<String> =
        inputs.working_dir.and_then(sandbox_path).into_iter().chain(std::iter::once("~".to_string())).collect();
    for root in &roots {
        for p in crate::policy::boundary::PRIVATE_ANYWHERE.iter().chain(crate::policy::boundary::PRIVATE_KEY_FILES) {
            out.push(format!("{root}/**/{p}"));
        }
    }
    out
}

/// A name the sandbox accepts in `credentials.envVars`: a letter or `_`
/// first, then letters, digits and `_`. Another name could make Claude Code
/// refuse the whole settings argument, so it is left out.
fn env_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Our block, before a role's or model row's own is merged in.
pub fn sandbox_block(inputs: &SandboxInputs<'_>) -> Result<Value, String> {
    let mut names: Vec<&str> = inputs.private_env.iter().map(String::as_str).filter(|n| env_name_ok(n)).collect();
    names.sort_unstable();
    names.dedup();
    // The project's hosts, and with them a deterministic refusal of every
    // other host instead of a prompt. No list: the network block is what it
    // was before the list existed.
    let mut network = json!({ "allowLocalBinding": true });
    if !inputs.network.is_empty() {
        network["allowedDomains"] = json!(inputs.network);
        network["strictAllowlist"] = json!(true);
    }
    Ok(json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "network": network,
        "filesystem": {
            "allowWrite": CACHE_WRITES,
            "denyWrite": deny_writes(inputs)?,
            "denyRead": deny_reads(inputs),
        },
        "credentials": {
            "envVars": names.iter().map(|n| json!({ "name": n, "mode": "deny" })).collect::<Vec<_>>(),
        },
    }))
}

/// The strings of `value[a][b]`, when it is an array of strings.
fn strings_at(value: &Value, a: &str, b: &str) -> Vec<String> {
    value
        .get(a)
        .and_then(|v| v.get(b))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The `deny` entries of `value.credentials[key]` whose `field` passes `ok`.
fn deny_entries(value: &Value, key: &str, field: &str, ok: impl Fn(&str) -> bool) -> Vec<Value> {
    value
        .get("credentials")
        .and_then(|c| c.get(key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|e| e.get("mode").and_then(Value::as_str) == Some("deny"))
                .filter(|e| e.get(field).and_then(Value::as_str).is_some_and(&ok))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn append_strings(block: &mut Value, a: &str, b: &str, extra: Vec<String>) {
    let mut have = strings_at(block, a, b);
    for s in extra {
        if !have.contains(&s) {
            have.push(s);
        }
    }
    block[a][b] = json!(have);
}

/// Put `ours` into `settings["sandbox"]`, merging the `sandbox` block a role
/// override or the model row already put there. Of theirs only what narrows
/// is kept: `filesystem.denyRead` and `denyWrite`, `credentials.files` and
/// `envVars` entries in `deny` mode, `network.deniedDomains`, and
/// `network.strictAllowlist` when it is `true`. Their `allowedDomains` is
/// dropped: the hosts a sandboxed command reaches come from the project's
/// policy (`sandbox_network`) alone, so bot-hq never widens the network on a
/// role's or model row's word. Everything else of theirs — `excludedCommands`, the `enableWeaker…` switches,
/// `allowRead`, `filesystem.disabled`, Unix-socket allowances, program paths
/// — is dropped. Returns the dropped keys, for the caller to log.
pub fn merge_into(settings: &mut Map<String, Value>, ours: Value) -> Vec<String> {
    let theirs = settings.remove("sandbox");
    let mut block = ours;
    let mut dropped = Vec::new();
    let Some(theirs) = theirs else {
        settings.insert("sandbox".into(), block);
        return dropped;
    };
    let Some(map) = theirs.as_object() else {
        settings.insert("sandbox".into(), block);
        return vec!["sandbox (not an object)".into()];
    };
    append_strings(&mut block, "filesystem", "denyRead", strings_at(&theirs, "filesystem", "denyRead"));
    append_strings(&mut block, "filesystem", "denyWrite", strings_at(&theirs, "filesystem", "denyWrite"));
    let files = deny_entries(&theirs, "files", "path", |_| true);
    if !files.is_empty() {
        block["credentials"]["files"] = json!(files);
    }
    let mut env = block["credentials"]["envVars"].as_array().cloned().unwrap_or_default();
    for entry in deny_entries(&theirs, "envVars", "name", env_name_ok) {
        if !env.iter().any(|e| e.get("name") == entry.get("name")) {
            env.push(json!({ "name": entry["name"], "mode": "deny" }));
        }
    }
    block["credentials"]["envVars"] = json!(env);
    append_strings(&mut block, "network", "deniedDomains", strings_at(&theirs, "network", "deniedDomains"));
    if strings_at(&block, "network", "deniedDomains").is_empty() {
        if let Some(network) = block["network"].as_object_mut() {
            network.remove("deniedDomains");
        }
    }
    if theirs.get("network").and_then(|n| n.get("strictAllowlist")) == Some(&Value::Bool(true)) {
        block["network"]["strictAllowlist"] = json!(true);
    }
    // Name what was dropped.
    for (key, value) in map {
        match key.as_str() {
            "filesystem" | "credentials" | "network" => {
                let kept: &[&str] = match key.as_str() {
                    "filesystem" => &["denyRead", "denyWrite"],
                    "credentials" => &["files", "envVars"],
                    _ => &["deniedDomains", "allowLocalBinding", "strictAllowlist"],
                };
                if let Some(inner) = value.as_object() {
                    dropped.extend(inner.keys().filter(|k| !kept.contains(&k.as_str())).map(|k| format!("{key}.{k}")));
                }
            }
            "enabled" | "failIfUnavailable" | "allowUnsandboxedCommands" => {
                if Some(value) != block.get(key) {
                    dropped.push(key.clone());
                }
            }
            _ => dropped.push(key.clone()),
        }
    }
    settings.insert("sandbox".into(), block);
    dropped
}

/// The `Edit(…)` deny rules that keep Claude Code's file tools — they run
/// outside the sandbox — off every place `denyWrite` protects, and off the
/// settings files that decide the sandbox: the account's own
/// `settings.json` and the project's (Claude Code reloads a changed settings
/// file in a running session). A rule for the path itself and one for what
/// lies under it.
pub fn edit_deny_rules(inputs: &SandboxInputs<'_>, config_dir: Option<&Path>) -> Result<Vec<String>, String> {
    let mut paths: Vec<PathBuf> = deny_writes(inputs)?.into_iter().map(PathBuf::from).collect();
    if let Some(dir) = config_dir {
        paths.push(dir.join("settings.json"));
    }
    let mut rules = Vec::new();
    for path in paths {
        let rule = crate::policy::boundary::absolute_rule_path(&path)
            .ok_or_else(|| format!("{} cannot be named in a permission rule", path.display()))?;
        // Literal pattern text, as the boundary's rules are (EYES `c9317eae`).
        let rule = crate::policy::boundary::pattern_literal(rule.trim_end_matches('/'));
        rules.push(format!("Edit({rule})"));
        rules.push(format!("Edit({rule}/**)"));
    }
    rules.sort();
    rules.dedup();
    Ok(rules)
}

/// The managed settings Claude Code reads above every other layer, this
/// one included.
#[cfg(target_os = "macos")]
const MANAGED_ROOTS: &[&str] = &["/Library/Application Support/ClaudeCode"];
#[cfg(not(target_os = "macos"))]
const MANAGED_ROOTS: &[&str] = &["/etc/claude-code"];

/// Managed preferences bot-hq cannot read (a macOS configuration profile).
/// Present, the spawn is refused: what it sets cannot be checked.
const MANAGED_UNREADABLE: &[&str] = &["/Library/Managed Preferences/com.anthropic.claudecode.plist"];

/// The settings files of the other layers a participant's Claude Code loads
/// beside its `--settings`: the managed ones (with each file of a
/// `managed-settings.d` folder), the account's `settings.json`, and each
/// project folder's `.claude/settings.json` and `settings.local.json`. An
/// error when a `managed-settings.d` folder exists and cannot be listed.
pub fn settings_layers(config_dir: &Path, project_dirs: &[&Path]) -> Result<Vec<PathBuf>, String> {
    let roots: Vec<&Path> = MANAGED_ROOTS.iter().map(Path::new).collect();
    settings_layers_at(&roots, config_dir, project_dirs)
}

fn settings_layers_at(managed_roots: &[&Path], config_dir: &Path, project_dirs: &[&Path]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for root in managed_roots {
        out.push(root.join("managed-settings.json"));
        out.extend(entries(&root.join("managed-settings.d"))?);
    }
    out.push(config_dir.join("settings.json"));
    for dir in project_dirs {
        out.push(dir.join(".claude/settings.json"));
        out.push(dir.join(".claude/settings.local.json"));
    }
    out.dedup();
    Ok(out)
}

/// What a `sandbox` block of another layer says that this block does not
/// allow: anything but the narrowing lists `merge_into` keeps, credentials
/// entries (deny and mask both hide), and the three switches at our values.
/// Arrays from every layer merge, so `excludedCommands` anywhere runs a
/// command unsandboxed, `allowRead` re-opens a denied read, `allowWrite` can
/// re-open a credential folder.
pub fn widening_keys(sandbox: &Value) -> Vec<String> {
    let Some(map) = sandbox.as_object() else {
        return vec!["sandbox (not an object)".into()];
    };
    let mut out = Vec::new();
    for (key, value) in map {
        let inner_ok: Option<&[&str]> = match key.as_str() {
            "filesystem" => Some(&["denyRead", "denyWrite"]),
            "credentials" => Some(&["files", "envVars"]),
            "network" => Some(&["allowedDomains", "deniedDomains", "allowLocalBinding", "strictAllowlist"]),
            _ => None,
        };
        match (key.as_str(), inner_ok) {
            (_, Some(ok)) => match value.as_object() {
                Some(inner) => out.extend(inner.keys().filter(|k| !ok.contains(&k.as_str())).map(|k| format!("{key}.{k}"))),
                None => out.push(key.clone()),
            },
            ("enabled" | "failIfUnavailable", None) if value == &Value::Bool(true) => {}
            ("allowUnsandboxedCommands", None) if value == &Value::Bool(false) => {}
            _ => out.push(key.clone()),
        }
    }
    out.sort();
    out
}

/// Check every other settings layer before a sandboxed spawn: a file that
/// exists and cannot be read or parsed, or that says anything under
/// `sandbox` that [`widening_keys`] names, refuses it. So does a managed
/// preference bot-hq cannot read. Absent files are fine.
pub fn attest_layers(files: &[PathBuf]) -> Result<(), String> {
    let markers: Vec<&Path> = MANAGED_UNREADABLE.iter().map(Path::new).collect();
    attest_markers(&markers)?;
    attest_files(files)
}

/// A marker that exists refuses; so does one that cannot be looked at.
fn attest_markers(markers: &[&Path]) -> Result<(), String> {
    for marker in markers {
        if present(marker)? {
            return Err(format!("{} holds managed Claude Code settings bot-hq cannot read", marker.display()));
        }
    }
    Ok(())
}

fn attest_files(files: &[PathBuf]) -> Result<(), String> {
    for file in files {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("{} cannot be read ({err})", file.display())),
        };
        attest_text(&file.display().to_string(), &text)?;
    }
    Ok(())
}

/// A settings layer's text, as [`attest_files`] checks a file's: valid JSON,
/// and nothing under `sandbox` that [`widening_keys`] names. `what` names it
/// in the refusal.
pub fn attest_text(what: &str, text: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(text).map_err(|err| format!("{what} is not valid JSON ({err})"))?;
    attest_value(what, &value)
}

/// A settings layer already parsed (a native run's copy of the user's local
/// settings): nothing under `sandbox` that [`widening_keys`] names.
pub fn attest_value(what: &str, value: &Value) -> Result<(), String> {
    if let Some(sandbox) = value.get("sandbox") {
        let wide = widening_keys(sandbox);
        if !wide.is_empty() {
            return Err(format!("{what} sets sandbox {}, which can widen the sandbox or run a command outside it", wide.join(", ")));
        }
    }
    Ok(())
}

/// What a sandboxed participant's commands can reach on the network, as the
/// spawn verifies it: the hosts the project's policy lists (bot-hq writes
/// those and nothing else), the hosts other settings layers name (Claude
/// Code merges a layer's `sandbox.network.allowedDomains` and may honour a
/// `WebFetch(domain:…)` grant; bot-hq does not write them, and names them),
/// and the host of the checkout's `origin`, for a notice that asks nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetworkReport {
    pub listed: Vec<String>,
    /// `(host, the layer that names it)`, sorted, without repeats.
    pub elsewhere: Vec<(String, String)>,
    pub remote_host: Option<String>,
}

impl NetworkReport {
    /// The one notice row a spawn posts: the hosts its commands can reach.
    pub fn notice(&self, agent: &str) -> String {
        let quoted = |hosts: &[String]| hosts.iter().map(|h| format!("`{h}`")).collect::<Vec<_>>().join(", ");
        let mut text = if self.listed.is_empty() {
            let remote = self.remote_host.as_ref().map(|h| format!("; the project's remote is on `{h}`")).unwrap_or_default();
            format!("🌐 [bot-hq] {agent} runs in Claude Code's sandbox with no host listed for its commands (the project's `sandbox_network` is empty{remote}).")
        } else {
            let only = if self.elsewhere.is_empty() { ", and no other host" } else { "" };
            let mut text = format!(
                "🌐 [bot-hq] {agent} runs in Claude Code's sandbox; its commands can reach {} (the project's `sandbox_network`){only}.",
                quoted(&self.listed)
            );
            if let Some(h) = self.remote_host.as_ref().filter(|h| !self.listed.iter().any(|l| host_covers(l, h))) {
                text.push_str(&format!(" The project's remote is on `{h}`, which the list does not name."));
            }
            text
        };
        if !self.elsewhere.is_empty() {
            let named: Vec<String> = self.elsewhere.iter().map(|(host, layer)| format!("`{host}` ({layer})")).collect();
            text.push_str(&format!(" Other settings also name hosts, which Claude Code may let through: {}.", named.join(", ")));
        }
        text
    }
}

/// Whether a listed entry (`host`, `*.domain`, either with `:port`) covers
/// `host` on some port.
fn host_covers(entry: &str, host: &str) -> bool {
    let name = entry.split(':').next().unwrap_or(entry).to_ascii_lowercase();
    match name.strip_prefix("*.") {
        Some(domain) => host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.') && rest.len() > 1),
        None => name == host,
    }
}

/// The hosts a settings layer names for the network: its
/// `sandbox.network.allowedDomains` and its `permissions.allow` grants of
/// the form `WebFetch(domain:<host>)`.
pub fn network_grants(value: &Value) -> Vec<String> {
    let mut out = strings_at(value.get("sandbox").unwrap_or(&Value::Null), "network", "allowedDomains");
    out.extend(
        strings_at(value, "permissions", "allow")
            .iter()
            .filter_map(|rule| rule.strip_prefix("WebFetch(domain:").and_then(|r| r.strip_suffix(')')))
            .map(str::to_string),
    );
    out
}

/// [`network_grants`] of each settings file that exists and parses (the
/// attestation has already refused one that cannot be read or parsed).
fn layer_grants(files: &[PathBuf]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        out.extend(network_grants(&value).into_iter().map(|host| (host, file.display().to_string())));
    }
    out
}

/// The host of a git remote URL — `https://[user[:pw]@]host[:port]/…`,
/// `ssh://[user@]host[:port]/…`, `[user@]host:path` — and nothing else of
/// it (a URL can carry a credential).
pub fn url_host(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.split('/').next()?,
        None if !url.starts_with('/') && url.contains(':') => url.split(':').next()?,
        None => return None,
    };
    let host = rest.rsplit('@').next()?;
    let host = match url.contains("://") {
        true => host.split(':').next()?,
        false => host,
    };
    crate::policy::is_sandbox_host(host).then(|| host.to_ascii_lowercase())
}

/// The host of the checkout's `origin`, asked with bot-hq's environment less
/// every `GIT_*` variable. `None` when there is none or git does not say.
fn remote_host(working_dir: &Path) -> Option<String> {
    let mut cmd = crate::process::command("git");
    cmd.env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_")))
        .arg("-C")
        .arg(working_dir)
        .args(["config", "--get", "remote.origin.url"]);
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    url_host(String::from_utf8(out.stdout).ok()?.trim())
}

/// The report for a spawn: the listed hosts, the other layers' grants, the
/// checkout's remote host. With a list, Claude Code's allowlist is the list
/// plus every honoured layer's grants, so a grant the list does not cover
/// would widen it: the spawn is refused, naming the grant and its layer (a
/// repository's own grants, which Claude Code ignores under
/// `strictAllowlist`, are counted too — refusing is the safe reading). With
/// no list the grants are named, as before.
fn network_report(network: &[String], elsewhere: Vec<(String, String)>, working_dir: &Path) -> Result<NetworkReport, String> {
    let mut elsewhere = elsewhere;
    elsewhere.retain(|(host, _)| !grant_covered(network, host));
    elsewhere.sort();
    elsewhere.dedup();
    if !network.is_empty() {
        if let Some((host, layer)) = elsewhere.first() {
            return Err(format!(
                "{layer} lets sandboxed commands reach `{host}`, which the project's `sandbox_network` does not list; \
                 list the host there or remove that grant"
            ));
        }
    }
    Ok(NetworkReport { listed: network.to_vec(), elsewhere, remote_host: remote_host(working_dir) })
}

/// `entry` split into its host (lowercased) and its port, if any.
fn host_and_port(entry: &str) -> (String, Option<&str>) {
    match entry.rsplit_once(':') {
        Some((host, port)) => (host.to_ascii_lowercase(), Some(port)),
        None => (entry.to_ascii_lowercase(), None),
    }
}

/// Whether a grant (a host, `*.domain`, either with `:port`, or anything
/// else a settings file holds) reaches nothing the list does not: an entry
/// names it exactly, or is a `*.domain` it lies under, on the same port or
/// on every port. Anything else — a broader wildcard, another port, a string
/// that is not a host — is not covered.
fn grant_covered(list: &[String], grant: &str) -> bool {
    let (host, port) = host_and_port(grant);
    list.iter().any(|entry| {
        let (name, entry_port) = host_and_port(entry);
        let port_ok = entry_port.is_none() || entry_port == port;
        let host_ok = name == host
            || name.strip_prefix("*.").is_some_and(|domain| {
                host.trim_start_matches("*.").strip_suffix(domain).is_some_and(|rest| rest.ends_with('.') && rest.len() > 1)
            });
        port_ok && host_ok
    })
}

/// What a sandboxed Claude Code participant's `--settings` gets, prepared
/// before the spawn (where a failure can refuse it) and applied by
/// `agents::spawn::build_command`.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxSettings {
    /// [`sandbox_block`], before a role's or model row's own is merged in.
    pub block: Value,
    /// [`edit_deny_rules`], for `permissions.deny`.
    pub edit_denies: Vec<String>,
    /// What its commands can reach on the network, for the spawn's notice.
    pub network: NetworkReport,
    /// [`gh_config_dir`], given to the participant as `GH_CONFIG_DIR`
    /// (`None` only in tests that build the settings by hand).
    pub gh_config_dir: Option<PathBuf>,
}

/// Prepare a sandboxed participant's settings, or say why it cannot start:
/// on Windows (Claude Code has no sandbox there); without a working folder;
/// when a folder cannot be resolved; when git cannot establish a checkout's
/// places ([`git_places`]); when another settings layer widens the sandbox or
/// cannot be read ([`attest_layers`]); when a place cannot be looked at.
/// `account_dir` is the participant's `CLAUDE_CONFIG_DIR` (`None`: the
/// default `~/.claude`); `private_env` the private names of the app's
/// environment.
pub fn prepare(
    data_dir: &Path,
    working_dir: Option<&Path>,
    account_dir: Option<&Path>,
    private_env: Vec<String>,
    network: Vec<String>,
) -> Result<SandboxSettings, String> {
    prepare_with(data_dir, working_dir, account_dir, private_env, network, &[])
}

/// [`prepare`], with more folders whose `.claude/settings*.json` are
/// attested (a native run's checkout, which its launch starts from).
pub fn prepare_with(
    data_dir: &Path,
    working_dir: Option<&Path>,
    account_dir: Option<&Path>,
    private_env: Vec<String>,
    network: Vec<String>,
    more_projects: &[&Path],
) -> Result<SandboxSettings, String> {
    if cfg!(windows) {
        return Err("the project asks for Claude Code's sandbox, which Claude Code does not offer on Windows".into());
    }
    let working_dir = working_dir.ok_or("the project asks for Claude Code's sandbox and the participant has no working folder")?;
    let (data_dir, working_dir) = (resolved(data_dir)?, resolved(working_dir)?);
    let config_dir = config_dir_of(account_dir)?;
    let git = git_places(&working_dir)?;
    // The project settings Claude Code reads: the working folder's, and each
    // folder up to the checkout's top.
    let mut projects: Vec<&Path> = vec![&working_dir];
    if let Some(git) = &git {
        let top = git.top.canonicalize().unwrap_or_else(|_| git.top.clone());
        projects.extend(working_dir.ancestors().skip(1).take_while(|dir| dir.starts_with(&top)));
    }
    projects.extend_from_slice(more_projects);
    let layers = settings_layers(&config_dir, &projects)?;
    attest_layers(&layers)?;
    let report = network_report(&network, layer_grants(&layers), &working_dir)?;
    let gh = gh_config_dir(&data_dir)?;
    let inputs = SandboxInputs { data_dir: &data_dir, working_dir: Some(&working_dir), git, private_env, network };
    Ok(SandboxSettings { block: sandbox_block(&inputs)?, edit_denies: edit_deny_rules(&inputs, Some(&config_dir))?, network: report, gh_config_dir: Some(gh) })
}

fn resolved(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize().map_err(|err| format!("{} cannot be resolved ({err})", path.display()))
}

/// The participant's Claude Code config folder: its account folder, or the
/// default `~/.claude`; resolved when it exists, so its rule names the path
/// the file tools see.
fn config_dir_of(account_dir: Option<&Path>) -> Result<PathBuf, String> {
    let dir = match account_dir {
        Some(dir) => dir.to_path_buf(),
        None => crate::paths::home_dir().map_err(|err| format!("the home folder is not known ({err})"))?.join(".claude"),
    };
    Ok(dir.canonicalize().unwrap_or(dir))
}

/// A native run's sandbox at its START, before Claude Code has made its
/// worktree at `<checkout>/.claude/worktrees/<name>` (#217 C2b-4).
///
/// Only on macOS: elsewhere the protections of a worktree that does not exist
/// yet cannot be verified (Linux binds only paths that exist), so the start
/// is refused; a wake, on the made worktree, goes through [`prepare_with`].
///
/// The git places are the checkout's (its common folder and its hooks folder)
/// with the worktree's own predicted at `<common>/worktrees/<name>`. The
/// layers attested: the managed ones, the account's, the checkout's
/// `.claude/settings*.json`, the worktree's `.claude/settings.json` and
/// `settings.local.json` as the base commit's tree tracks them
/// ([`tracked_settings`]: an entry the tree does not list is absent, any
/// failed read refuses), and the user's local settings the run's file carries
/// (`local`).
#[allow(clippy::too_many_arguments)]
pub fn prepare_for_run(
    data_dir: &Path,
    checkout: &Path,
    name: &str,
    base_commit: &str,
    account_dir: Option<&Path>,
    private_env: Vec<String>,
    network: Vec<String>,
    local: Option<&Value>,
) -> Result<SandboxSettings, String> {
    if !cfg!(target_os = "macos") {
        return Err("the project asks for Claude Code's sandbox, and the protections of a task's first worktree cannot be verified on this system".into());
    }
    let ok_name = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok_name {
        return Err(format!("{name:?} is not a run name the sandbox's paths can be built from"));
    }
    let (data_dir, checkout) = (resolved(data_dir)?, resolved(checkout)?);
    let config_dir = config_dir_of(account_dir)?;
    let places = git_places(&checkout)?.ok_or_else(|| format!("{} is not a git checkout", checkout.display()))?;
    let wd = checkout.join(".claude").join("worktrees").join(name);
    let mut elsewhere = Vec::new();
    if let Some(local) = local {
        attest_value("the project's .claude/settings.local.json", local)?;
        elsewhere.extend(network_grants(local).into_iter().map(|h| (h, "the project's .claude/settings.local.json".to_string())));
    }
    let layers = settings_layers(&config_dir, &[&checkout])?;
    attest_layers(&layers)?;
    elsewhere.extend(layer_grants(&layers));
    for (path, text) in tracked_settings(&checkout, base_commit)? {
        attest_text(&format!("{path} at {base_commit}"), &text)?;
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            elsewhere.extend(network_grants(&value).into_iter().map(|h| (h, format!("{path} at {base_commit}"))));
        }
    }
    let report = network_report(&network, elsewhere, &checkout)?;
    let gh = gh_config_dir(&data_dir)?;
    let git = GitPlaces { top: wd.clone(), git_dir: places.common_dir.join("worktrees").join(name), ..places };
    let inputs = SandboxInputs { data_dir: &data_dir, working_dir: Some(&wd), git: Some(git), private_env, network };
    Ok(SandboxSettings { block: sandbox_block(&inputs)?, edit_denies: edit_deny_rules(&inputs, Some(&config_dir))?, network: report, gh_config_dir: Some(gh) })
}

/// The Claude Code settings files a new worktree holds as tracked files.
pub const TRACKED_SETTINGS: &[&str] = &[".claude/settings.json", ".claude/settings.local.json"];

/// [`TRACKED_SETTINGS`] as `commit`'s tree holds them, read through
/// `checkout`: each `(path, text)` the tree has. The tree is listed first
/// (`ls-tree`, which fails for a commit that is not there): a path it does not
/// list is absent; one it lists is read by its object id, and a read that
/// fails is an error, never an absence. A listed path that is not a regular
/// file (a link, a folder, a submodule) is an error too: Claude Code would
/// read what it points to.
fn tracked_settings(checkout: &Path, commit: &str) -> Result<Vec<(String, String)>, String> {
    let hex = commit.len() >= 7 && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex {
        return Err(format!("{commit:?} is not a commit id"));
    }
    // Hardened (no config-named program), and without any inherited `GIT_*`
    // variable, as `git_places_in`: the checkout itself is asked.
    let git = |args: &[&str]| {
        let mut cmd = crate::core::git::hardened(checkout);
        cmd.env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_")))
            .args(args)
            .output()
            .map_err(|err| format!("git did not run: {err}"))
    };
    let tree = format!("{commit}^{{tree}}");
    let mut args = vec!["ls-tree", "-z", "--full-tree", "--end-of-options", tree.as_str(), "--"];
    args.extend_from_slice(TRACKED_SETTINGS);
    let listed = git(&args)?;
    if !listed.status.success() {
        return Err(format!("the base commit {commit} cannot be listed in {}: {}", checkout.display(), String::from_utf8_lossy(&listed.stderr).trim()));
    }
    let mut out = Vec::new();
    for entry in listed.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry).map_err(|_| "git listed a path that is not UTF-8".to_string())?;
        let (meta, path) = entry.split_once('\t').ok_or_else(|| format!("git listed {entry:?}"))?;
        let mut meta = meta.split(' ');
        let (mode, kind, oid) = (meta.next().unwrap_or(""), meta.next().unwrap_or(""), meta.next().unwrap_or(""));
        if !TRACKED_SETTINGS.contains(&path) {
            return Err(format!("git listed {path:?}, which was not asked for"));
        }
        if kind != "blob" || !(mode == "100644" || mode == "100755") {
            return Err(format!("{path} at {commit} is not a regular file (mode {mode}, {kind})"));
        }
        let blob = git(&["cat-file", "blob", "--end-of-options", oid])?;
        if !blob.status.success() {
            return Err(format!("{path} at {commit} cannot be read: {}", String::from_utf8_lossy(&blob.stderr).trim()));
        }
        let text = String::from_utf8(blob.stdout).map_err(|_| format!("{path} at {commit} is not UTF-8"))?;
        out.push((path.to_string(), text));
    }
    Ok(out)
}

/// Under a strict allowlist, Claude Code adds the hosts of the settings'
/// own `WebFetch(domain:…)` allow rules to it. A role's or model row's rule
/// whose host the list does not cover is taken out of `permissions.allow`
/// (and named), so the participant's own settings widen nothing. An Err when
/// `permissions.allow` is not a list.
fn drop_wider_fetch_grants(settings: &mut Map<String, Value>) -> Result<Vec<String>, String> {
    let network = settings.get("sandbox").and_then(|s| s.get("network"));
    if network.and_then(|n| n.get("strictAllowlist")) != Some(&Value::Bool(true)) {
        return Ok(Vec::new());
    }
    let list = strings_at(&settings["sandbox"], "network", "allowedDomains");
    let Some(allow) = settings.get_mut("permissions").and_then(|p| p.get_mut("allow")) else {
        return Ok(Vec::new());
    };
    let rules = allow.as_array_mut().ok_or("permissions.allow is not a list")?;
    let mut dropped = Vec::new();
    rules.retain(|rule| {
        let host = rule.as_str().and_then(|r| r.strip_prefix("WebFetch(domain:")).and_then(|r| r.strip_suffix(')'));
        match host {
            Some(host) if !grant_covered(&list, host) => {
                dropped.push(format!("permissions.allow {}", rule.as_str().unwrap_or_default()));
                false
            }
            _ => true,
        }
    });
    Ok(dropped)
}

/// The variables a sandboxed `gh` reads, in the settings' `env` (Claude
/// Code sets them for the commands it runs; a classic participant's and a
/// native run's settings alike): its configuration folder, the empty one,
/// and no update check (it would write a state file and reach the network).
/// Their `env` keeps its other variables; one that is not a map is replaced.
fn add_gh_env(settings: &mut Map<String, Value>, dir: &Path) {
    let env = settings.entry("env").or_insert_with(|| json!({}));
    if !env.is_object() {
        *env = json!({});
    }
    env["GH_CONFIG_DIR"] = json!(dir.display().to_string());
    env["GH_NO_UPDATE_NOTIFIER"] = json!("1");
}

/// Put prepared sandbox settings into a participant's `--settings`: the block
/// merged with any `sandbox` already there ([`merge_into`], whose dropped keys
/// are returned), the edit rules added to `permissions.deny`. An Err when
/// `permissions` has a shape the rules cannot join; the caller then does not
/// start the participant without them.
pub fn apply(settings: &mut Map<String, Value>, prepared: &SandboxSettings) -> Result<Vec<String>, String> {
    let mut dropped = merge_into(settings, prepared.block.clone());
    // Before anything that can fail: on an Err the caller replaces only
    // `permissions`, and the participant still starts with these.
    if let Some(dir) = &prepared.gh_config_dir {
        add_gh_env(settings, dir);
    }
    dropped.extend(drop_wider_fetch_grants(settings)?);
    crate::policy::boundary::merge_into(settings, &prepared.edit_denies, None)?;
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The block's lists name POSIX paths: Claude Code's sandbox exists on
    // macOS and Linux only, and on Windows [`prepare_with`] refuses before
    // any list is built. The tests of the lists' contents are therefore
    // `#[cfg(unix)]`; what the builder does with a Windows path (it refuses
    // it, it never writes one half-converted) is
    // `on_windows_the_lists_refuse_a_path_they_cannot_name`.

    fn inputs<'a>(data: &'a Path, wd: Option<&'a Path>, git: Option<GitPlaces>) -> SandboxInputs<'a> {
        SandboxInputs { data_dir: data, working_dir: wd, git, private_env: vec![], network: vec![] }
    }

    fn s(p: &Path) -> String {
        sandbox_path(p).unwrap()
    }

    /// The fixed part of the block, and its plain path forms.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_block_turns_the_sandbox_on_and_forbids_the_unsandboxed_retry() {
        let data = tempfile::tempdir().unwrap();
        let mut i = inputs(data.path(), None, None);
        i.private_env = vec!["GITHUB_TOKEN".into(), "BAD-NAME".into(), "9X".into(), "DB_PASSWORD".into(), "GITHUB_TOKEN".into()];
        let b = sandbox_block(&i).unwrap();
        assert_eq!(b["enabled"], true);
        assert_eq!(b["failIfUnavailable"], true);
        assert_eq!(b["allowUnsandboxedCommands"], false);
        assert_eq!(b["network"], json!({ "allowLocalBinding": true }));
        assert_eq!(b["filesystem"]["allowWrite"], json!(CACHE_WRITES));
        assert_eq!(
            b["credentials"]["envVars"],
            json!([{ "name": "DB_PASSWORD", "mode": "deny" }, { "name": "GITHUB_TOKEN", "mode": "deny" }]),
            "deny entries for valid names only, once each"
        );
        for list in ["denyWrite", "denyRead"] {
            for p in b["filesystem"][list].as_array().unwrap() {
                let p = p.as_str().unwrap();
                assert!(!p.starts_with("//"), "{list}: a sandbox path is plain: {p}");
                assert!(p.starts_with('/') || p.starts_with("~/"), "{list}: {p}");
            }
        }
    }

    /// The project's hosts go in with a strict refusal of every other host;
    /// no list leaves the network block as it was before the list existed.
    /// A role's own hosts are dropped and named, never added.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_projects_hosts_go_in_with_a_strict_allowlist_and_only_then() {
        let data = tempfile::tempdir().unwrap();
        let mut i = inputs(data.path(), None, None);
        i.network = vec!["github.com".into(), "*.githubusercontent.com".into()];
        let b = sandbox_block(&i).unwrap();
        assert_eq!(
            b["network"],
            json!({ "allowLocalBinding": true, "allowedDomains": ["github.com", "*.githubusercontent.com"], "strictAllowlist": true })
        );
        let mut settings = Map::new();
        settings.insert("sandbox".into(), json!({ "network": { "allowedDomains": ["other.example"] } }));
        assert_eq!(merge_into(&mut settings, b), ["network.allowedDomains"]);
        assert_eq!(settings["sandbox"]["network"]["allowedDomains"], json!(["github.com", "*.githubusercontent.com"]));
        // Another layer's strictness or denials narrow: accepted.
        assert!(widening_keys(&json!({ "network": { "strictAllowlist": true, "deniedDomains": ["x.example"] } })).is_empty());
    }

    /// What a settings layer names for the network, and the host of a remote
    /// URL (never its user or password).
    #[test]
    fn the_hosts_a_layer_names_and_the_host_of_a_remote() {
        let layer = json!({
            "sandbox": { "network": { "allowedDomains": ["a.example"] } },
            "permissions": { "allow": ["WebFetch(domain:b.example)", "Bash(ls)", "WebFetch"] }
        });
        assert_eq!(network_grants(&layer), ["a.example", "b.example"]);
        assert!(network_grants(&json!({ "permissions": {} })).is_empty());
        for (url, host) in [
            ("https://github.com/o/r.git", Some("github.com")),
            ("https://user:pw@GitHub.com:443/o/r", Some("github.com")),
            ("ssh://git@github.com:22/o/r.git", Some("github.com")),
            ("git@github.com:o/r.git", Some("github.com")),
            ("/srv/repos/r.git", None),
            ("file:///srv/repos/r.git", None),
            ("../r.git", None),
        ] {
            assert_eq!(url_host(url).as_deref(), host, "{url}");
        }
        assert!(host_covers("github.com", "github.com") && host_covers("github.com:443", "github.com"));
        assert!(host_covers("*.github.com", "api.github.com") && !host_covers("*.github.com", "github.com"));
        assert!(!host_covers("*.github.com", "evilgithub.com") && !host_covers("hub.com", "github.com"));
    }

    /// `gh`'s folder: made private and empty, write-denied, refused when it
    /// is not a plain empty folder; its variables reach the settings' `env`
    /// beside the participant's own.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn a_sandboxed_gh_gets_an_empty_private_folder_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let dir = gh_config_dir(data.path()).unwrap();
        assert_eq!(dir, data.path().join(".local").join(GH_CONFIG_FOLDER));
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(entries(&dir).unwrap().is_empty());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(gh_config_dir(data.path()).unwrap(), dir, "made again, the same folder");
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700, "and private again");
        let deny = deny_writes(&inputs(data.path(), None, None)).unwrap();
        assert!(deny.iter().any(|d| dir.starts_with(d)), "write-denied: {deny:?}");

        std::fs::write(dir.join("hosts.yml"), "synthetic\n").unwrap();
        let err = gh_config_dir(data.path()).unwrap_err();
        assert!(err.contains("hosts.yml") && err.contains("remove"), "{err}");
        std::fs::remove_file(dir.join("hosts.yml")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        std::os::unix::fs::symlink(data.path(), &dir).unwrap();
        assert!(gh_config_dir(data.path()).unwrap_err().contains("not a folder"));
        std::fs::remove_file(&dir).unwrap();

        let prepared = SandboxSettings {
            block: sandbox_block(&inputs(data.path(), None, None)).unwrap(),
            edit_denies: vec![],
            network: NetworkReport::default(),
            gh_config_dir: Some(dir.clone()),
        };
        let mut settings = Map::new();
        settings.insert("env".into(), json!({ "FOO": "bar", "GH_CONFIG_DIR": "/elsewhere" }));
        apply(&mut settings, &prepared).unwrap();
        assert_eq!(
            settings["env"],
            json!({ "FOO": "bar", "GH_CONFIG_DIR": dir.display().to_string(), "GH_NO_UPDATE_NOTIFIER": "1" })
        );
        let mut settings = Map::new();
        settings.insert("env".into(), json!("not a map"));
        apply(&mut settings, &prepared).unwrap();
        assert_eq!(settings["env"]["GH_NO_UPDATE_NOTIFIER"], "1");
    }

    /// A grant is covered only when the list reaches at least as far.
    #[test]
    fn a_grant_is_covered_only_by_an_entry_that_reaches_as_far() {
        let list: Vec<String> = ["github.com", "*.example.com", "db.test:5432"].map(String::from).to_vec();
        for grant in ["github.com", "GitHub.com", "github.com:443", "api.example.com", "*.a.example.com", "db.test:5432", "*.example.com"] {
            assert!(grant_covered(&list, grant), "{grant}");
        }
        for grant in ["api.github.com", "*.github.com", "example.com", "evilexample.com", "db.test", "db.test:5433", "*", "example.*", "*.com"] {
            assert!(!grant_covered(&list, grant), "{grant}");
        }
        assert!(!grant_covered(&[], "github.com"));
    }

    /// Under the list, a role's or model row's own `WebFetch(domain:…)` grant
    /// the list does not cover leaves the settings, and is named; other rules
    /// stay. Without the list, the rules stay as they are.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn under_the_list_a_wider_fetch_grant_of_the_participants_is_dropped() {
        let data = tempfile::tempdir().unwrap();
        let with_rules = || {
            let mut settings = Map::new();
            settings.insert(
                "permissions".into(),
                json!({ "allow": ["Bash(ls)", "WebFetch(domain:github.com)", "WebFetch(domain:other.example)", "WebFetch"], "deny": [] }),
            );
            settings
        };
        let mut i = inputs(data.path(), None, None);
        i.network = vec!["github.com".into()];
        let prepared = SandboxSettings { block: sandbox_block(&i).unwrap(), edit_denies: vec![], network: NetworkReport::default(), gh_config_dir: None };
        let mut settings = with_rules();
        assert_eq!(apply(&mut settings, &prepared).unwrap(), ["permissions.allow WebFetch(domain:other.example)"]);
        assert_eq!(settings["permissions"]["allow"], json!(["Bash(ls)", "WebFetch(domain:github.com)", "WebFetch"]));

        let prepared = SandboxSettings { block: sandbox_block(&inputs(data.path(), None, None)).unwrap(), edit_denies: vec![], network: NetworkReport::default(), gh_config_dir: None };
        let mut settings = with_rules();
        assert!(apply(&mut settings, &prepared).unwrap().is_empty());
        assert_eq!(settings["permissions"]["allow"].as_array().unwrap().len(), 4, "no list: nothing taken out");

        let mut odd = Map::new();
        odd.insert("permissions".into(), json!({ "allow": "WebFetch(domain:x.example)" }));
        let mut i = inputs(data.path(), None, None);
        i.network = vec!["github.com".into()];
        let prepared = SandboxSettings {
            block: sandbox_block(&i).unwrap(),
            edit_denies: vec![],
            network: NetworkReport::default(),
            gh_config_dir: Some(PathBuf::from("/tmp/data/.local/sandbox-gh")),
        };
        assert!(apply(&mut odd, &prepared).is_err(), "a shape the check cannot read refuses");
        // What the caller keeps when it replaces `permissions` is already in.
        assert_eq!(odd["sandbox"]["network"]["strictAllowlist"], true);
        assert_eq!(odd["env"]["GH_CONFIG_DIR"], "/tmp/data/.local/sandbox-gh");
    }

    /// The one notice row: what the commands can reach, what else names hosts,
    /// and a remote the list does not cover.
    #[test]
    fn the_network_notice_names_what_the_commands_can_reach() {
        let mut r = NetworkReport { listed: vec!["github.com".into(), "api.github.com".into()], elsewhere: vec![], remote_host: Some("github.com".into()) };
        assert_eq!(
            r.notice("HANDS"),
            "🌐 [bot-hq] HANDS runs in Claude Code's sandbox; its commands can reach `github.com`, `api.github.com` (the project's `sandbox_network`), and no other host."
        );
        r.listed = vec!["registry.npmjs.org".into()];
        r.elsewhere = vec![("b.example".into(), "acct/settings.json".into())];
        assert_eq!(
            r.notice("HANDS"),
            "🌐 [bot-hq] HANDS runs in Claude Code's sandbox; its commands can reach `registry.npmjs.org` (the project's `sandbox_network`). \
             The project's remote is on `github.com`, which the list does not name. \
             Other settings also name hosts, which Claude Code may let through: `b.example` (acct/settings.json)."
        );
        r.listed.clear();
        r.elsewhere.clear();
        assert_eq!(
            r.notice("HANDS"),
            "🌐 [bot-hq] HANDS runs in Claude Code's sandbox with no host listed for its commands (the project's `sandbox_network` is empty; the project's remote is on `github.com`)."
        );
    }

    /// Outside the data folder: the whole data folder is denied, with its
    /// anchors; the repository's hooks, config and config.worktree too.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_trust_anchors_are_denied_for_writes() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let common = wd.path().join("main/.git");
        let git = GitPlaces {
            top: wd.path().join("w1"),
            common_dir: common.clone(),
            git_dir: common.join("worktrees/w1"),
            hooks_dir: wd.path().join("custom-hooks"),
        };
        let w = deny_writes(&inputs(data.path(), Some(&wd.path().join("w1")), Some(git))).unwrap();
        for p in [
            data.path().to_path_buf(),
            wd.path().join("custom-hooks"),
            common.join("hooks"),
            common.join("config"),
            common.join("worktrees/w1/config.worktree"),
            crate::policy::hook_trust::probe_path(data.path()),
            crate::policy::hook_trust::verify_key_path(data.path()),
        ] {
            assert!(w.contains(&s(&p)), "{} in {w:?}", p.display());
        }
        assert!(!w.contains(&s(&common)), "the common folder itself stays writable (objects, refs)");
        assert!(!w.contains(&s(&wd.path().join("w1"))));
    }

    /// Inside the data folder: everything beside the path down to the working
    /// folder is denied — other sessions' worktrees, the database, the probe —
    /// and the path itself and the working folder are not.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn a_working_folder_inside_the_data_folder_stays_writable_and_nothing_beside_it() {
        let data = tempfile::tempdir().unwrap();
        let local = data.path().join(".local");
        let mine = local.join("worktrees/s-a/repo");
        let other = local.join("worktrees/s-b/repo");
        for d in [&mine, &other, &local.join("session-policies"), &data.path().join("library")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(local.join("bot-hq.db"), "").unwrap();
        std::fs::write(local.join("worktrees/s-a/note"), "").unwrap();
        let w = deny_writes(&inputs(data.path(), Some(&mine), None)).unwrap();
        for p in [local.join("worktrees/s-b"), local.join("worktrees/s-a/note"), local.join("bot-hq.db"), local.join("session-policies"), data.path().join("library"), data.path().join("config")] {
            assert!(w.contains(&s(&p)), "{} in {w:?}", p.display());
        }
        for p in [data.path().to_path_buf(), local.clone(), local.join("worktrees"), local.join("worktrees/s-a"), mine.clone()] {
            assert!(!w.contains(&s(&p)), "{} must stay writable: {w:?}", p.display());
        }
        assert!(w.iter().all(|p| !mine.starts_with(p)), "no denied ancestor of the working folder: {w:?}");
    }

    /// The index of Find in record holds the words of the record: a sandboxed
    /// command writes neither it nor SQLite's two files beside it, as with
    /// `bot-hq.db`. The path is the one the index itself is made at.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_records_index_is_denied_beside_the_database() {
        let data = tempfile::tempdir().unwrap();
        let database = crate::paths::Paths::for_data_dir(data.path().to_path_buf()).db_path;
        let index = crate::storage::record_index::RecordIndex::new(&database, crate::policy::secret_scan::redact, |_| None);
        let w = deny_writes(&inputs(data.path(), None, None)).unwrap();
        for file in [&database, index.file()] {
            for end in ["", "-wal", "-shm"] {
                let path = format!("{}{end}", s(file));
                assert!(w.contains(&path), "{path} in {w:?}");
            }
        }
    }

    /// The Linux forms: a root before each `**`, never a leading wildcard.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_read_denies_name_a_root_before_any_wildcard() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let r = deny_reads(&inputs(data.path(), Some(wd.path()), None));
        assert!(r.contains(&format!("{}/**/.env", s(wd.path()))));
        assert!(r.contains(&"~/**/.env".to_string()));
        assert!(r.contains(&"~/**/*.pem".to_string()));
        assert!(r.iter().all(|p| !p.starts_with("/**") && !p.starts_with("**")), "{r:?}");
    }

    /// A role's or model row's own block: only what narrows is kept.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn a_participants_own_block_keeps_only_what_narrows() {
        let data = tempfile::tempdir().unwrap();
        let mut i = inputs(data.path(), None, None);
        i.private_env = vec!["GITHUB_TOKEN".into()];
        let ours = sandbox_block(&i).unwrap();
        let mut settings = Map::new();
        settings.insert(
            "sandbox".into(),
            json!({
                "enabled": false,
                "allowUnsandboxedCommands": true,
                "excludedCommands": ["cat *"],
                "enableWeakerNestedSandbox": true,
                "ignoreViolations": { "*": ["/"] },
                "filesystem": { "denyRead": ["~/.pgpass"], "allowRead": ["~/.ssh"], "allowWrite": ["/"], "disabled": true },
                "network": { "allowedDomains": ["github.com"], "allowAllUnixSockets": true, "deniedDomains": ["ads.example"], "strictAllowlist": true },
                "credentials": {
                    "files": [{ "path": "~/.kube", "mode": "deny" }, { "path": "~/.x", "mode": "mask" }],
                    "envVars": [{ "name": "GITHUB_TOKEN", "mode": "mask" }, { "name": "NPM_TOKEN", "mode": "deny" }],
                    "preset": "none"
                }
            }),
        );
        let mut dropped = merge_into(&mut settings, ours);
        dropped.sort();
        let b = &settings["sandbox"];
        assert_eq!((b["enabled"].clone(), b["allowUnsandboxedCommands"].clone()), (json!(true), json!(false)));
        assert!(b.get("excludedCommands").is_none() && b.get("enableWeakerNestedSandbox").is_none() && b.get("ignoreViolations").is_none());
        assert!(b["filesystem"].get("allowRead").is_none() && b["filesystem"].get("disabled").is_none());
        assert_eq!(b["filesystem"]["allowWrite"], json!(CACHE_WRITES), "theirs widens no write");
        assert!(b["filesystem"]["denyRead"].as_array().unwrap().contains(&json!("~/.pgpass")));
        assert_eq!(
            b["network"],
            json!({ "allowLocalBinding": true, "deniedDomains": ["ads.example"], "strictAllowlist": true }),
            "their hosts widen nothing; their denials and strictness narrow"
        );
        assert_eq!(b["credentials"]["files"], json!([{ "path": "~/.kube", "mode": "deny" }]));
        assert_eq!(
            b["credentials"]["envVars"],
            json!([{ "name": "GITHUB_TOKEN", "mode": "deny" }, { "name": "NPM_TOKEN", "mode": "deny" }]),
            "our deny holds over their mask; their deny is added"
        );
        assert!(b["credentials"].get("preset").is_none());
        assert_eq!(
            dropped,
            [
                "allowUnsandboxedCommands",
                "credentials.preset",
                "enableWeakerNestedSandbox",
                "enabled",
                "excludedCommands",
                "filesystem.allowRead",
                "filesystem.allowWrite",
                "filesystem.disabled",
                "ignoreViolations",
                "network.allowAllUnixSockets",
                "network.allowedDomains"
            ]
        );
    }

    /// No block of theirs: ours as built.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn without_their_block_ours_goes_in_as_built() {
        let data = tempfile::tempdir().unwrap();
        let ours = sandbox_block(&inputs(data.path(), None, None)).unwrap();
        let mut settings = Map::new();
        assert!(merge_into(&mut settings, ours.clone()).is_empty());
        assert_eq!(settings["sandbox"], ours);
    }

    /// Another layer's `sandbox`: narrowing passes; `excludedCommands`,
    /// `allowRead`, a switch against ours, or an unreadable file refuses.
    #[test]
    fn another_settings_layer_that_widens_the_sandbox_refuses_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("acct");
        let project = dir.path().join("proj");
        std::fs::create_dir_all(config.clone()).unwrap();
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        let layers = settings_layers(&config, &[&project]).unwrap();
        for p in [config.join("settings.json"), project.join(".claude/settings.json"), project.join(".claude/settings.local.json")] {
            assert!(layers.contains(&p), "{} in {layers:?}", p.display());
        }
        assert!(layers.iter().any(|p| p.ends_with("managed-settings.json")));
        assert_eq!(attest_files(&layers), Ok(()), "absent layers are fine");

        let user = config.join("settings.json");
        let local = project.join(".claude/settings.local.json");
        std::fs::write(&user, r#"{"model":"x","sandbox":{"enabled":true,"filesystem":{"denyRead":["~/.pgpass"]},"credentials":{"envVars":[{"name":"A_KEY","mode":"mask"}]}}}"#).unwrap();
        assert_eq!(attest_files(&layers), Ok(()), "narrowing only");

        for (body, key) in [
            (r#"{"sandbox":{"excludedCommands":["git *"]}}"#, "excludedCommands"),
            (r#"{"sandbox":{"filesystem":{"allowRead":["~/.ssh"]}}}"#, "filesystem.allowRead"),
            (r#"{"sandbox":{"filesystem":{"allowWrite":["~/.aws"]}}}"#, "filesystem.allowWrite"),
            (r#"{"sandbox":{"allowUnsandboxedCommands":true}}"#, "allowUnsandboxedCommands"),
            (r#"{"sandbox":{"enabled":false}}"#, "enabled"),
            (r#"{"sandbox":{"network":{"allowAllUnixSockets":true}}}"#, "network.allowAllUnixSockets"),
            (r#"{"sandbox":{"credentials":{"preset":"none"}}}"#, "credentials.preset"),
            (r#"{"sandbox":"off"}"#, "not an object"),
        ] {
            std::fs::write(&local, body).unwrap();
            let err = attest_files(&layers).unwrap_err();
            assert!(err.contains(&local.display().to_string()) && err.contains(key), "{body}: {err}");
        }
        std::fs::write(&local, "{ not json").unwrap();
        assert!(attest_files(&layers).unwrap_err().contains("not valid JSON"));
        std::fs::remove_file(&local).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        assert!(attest_files(&layers).unwrap_err().contains("cannot be read"), "a folder where the file goes");
    }

    /// Only "not found" is absence. A managed folder, a marker's folder or the
    /// data folder that exists and cannot be listed or looked into refuses.
    #[cfg(unix)]
    #[test]
    fn a_place_that_exists_and_cannot_be_looked_at_is_never_absent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = |p: &Path| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let open = |p: &Path| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Missing managed root: no files from it, no error.
        let managed = dir.path().join("managed");
        let config = dir.path().join("acct");
        let layers = settings_layers_at(&[&managed], &config, &[]).unwrap();
        assert_eq!(layers, vec![managed.join("managed-settings.json"), config.join("settings.json")]);

        // Its drop-in folder present but unlistable.
        let drop_in = managed.join("managed-settings.d");
        std::fs::create_dir_all(&drop_in).unwrap();
        std::fs::write(drop_in.join("10-x.json"), r#"{"sandbox":{"excludedCommands":["*"]}}"#).unwrap();
        assert!(settings_layers_at(&[&managed], &config, &[]).unwrap().contains(&drop_in.join("10-x.json")));
        locked(&drop_in);
        if std::fs::read_dir(&drop_in).is_ok() {
            open(&drop_in);
            return; // permissions are not enforced for this user (root)
        }
        let err = settings_layers_at(&[&managed], &config, &[]).unwrap_err();
        assert!(err.contains("cannot be listed"), "{err}");

        // A marker whose folder cannot be looked into.
        let marker_dir = dir.path().join("prefs");
        std::fs::create_dir_all(&marker_dir).unwrap();
        locked(&marker_dir);
        let err = attest_markers(&[&marker_dir.join("x.plist")]).unwrap_err();
        assert!(err.contains("cannot be checked"), "{err}");
        assert_eq!(attest_markers(&[&dir.path().join("nothing/x.plist")]), Ok(()));

        // The data folder holding the working folder, unlistable.
        let data = dir.path().join("data");
        let mine = data.join(".local/worktrees/s-a/repo");
        std::fs::create_dir_all(&mine).unwrap();
        let worktrees = data.join(".local/worktrees");
        locked(&worktrees);
        let err = deny_writes(&inputs(&data, Some(&mine), None)).unwrap_err();
        assert!(err.contains(&worktrees.display().to_string()), "{err}");
        // Without the `.git` probe in the way, the listing itself refuses.
        let err = deny_beside(&data, &[&mine]).unwrap_err();
        assert!(err.contains("cannot be listed"), "{err}");
        assert!(sandbox_block(&inputs(&data, Some(&mine), None)).is_err());
        assert!(edit_deny_rules(&inputs(&data, Some(&mine), None), None).is_err());

        for p in [&drop_in, &marker_dir, &worktrees] {
            open(p);
        }
    }

    /// `prepare`: a working folder and a clean account give the block and the
    /// edit rules; no working folder, or an account layer that widens the
    /// sandbox, refuses.
    #[test]
    fn prepare_refuses_what_it_cannot_establish() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let account = tempfile::tempdir().unwrap();
        if cfg!(windows) {
            assert!(prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], vec![]).unwrap_err().contains("Windows"));
            return;
        }
        let ok = prepare(data.path(), Some(wd.path()), Some(account.path()), vec!["CANARY_TOKEN".into()], vec![]).unwrap();
        assert_eq!(ok.block["enabled"], true);
        assert_eq!(ok.block["credentials"]["envVars"], json!([{ "name": "CANARY_TOKEN", "mode": "deny" }]));
        let edit = crate::policy::boundary::absolute_rule_path(&account.path().canonicalize().unwrap().join("settings.json")).unwrap();
        assert!(ok.edit_denies.contains(&format!("Edit({edit})")), "{:?}", ok.edit_denies);
        // `gh`'s folder exists before the spawn, so its lists carry it.
        let gh = data.path().canonicalize().unwrap().join(".local").join(GH_CONFIG_FOLDER);
        assert_eq!(ok.gh_config_dir.as_deref(), Some(gh.as_path()));
        let deny: Vec<&str> = ok.block["filesystem"]["denyWrite"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(deny.iter().any(|d| gh.starts_with(d)), "{deny:?}");
        let gh_rule = crate::policy::boundary::absolute_rule_path(&gh).unwrap();
        assert!(ok.edit_denies.iter().any(|r| gh_rule.starts_with(r.trim_start_matches("Edit(").trim_end_matches(')').trim_end_matches("/**"))), "{:?}", ok.edit_denies);

        assert!(prepare(data.path(), None, Some(account.path()), vec![], vec![]).unwrap_err().contains("no working folder"));
        std::fs::write(account.path().join("settings.json"), r#"{"sandbox":{"excludedCommands":["*"]}}"#).unwrap();
        let err = prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], vec![]).unwrap_err();
        assert!(err.contains("excludedCommands"), "{err}");
        std::fs::remove_file(account.path().join("settings.json")).unwrap();
        std::fs::create_dir_all(wd.path().join(".claude")).unwrap();
        std::fs::write(wd.path().join(".claude/settings.local.json"), r#"{"sandbox":{"filesystem":{"allowRead":["/"]}}}"#).unwrap();
        assert!(prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], vec![]).unwrap_err().contains("allowRead"));
    }

    /// The spawn's report: the listed hosts and the checkout's remote host.
    /// With a list, another layer's grant the list does not cover refuses the
    /// spawn (Claude Code would add it to the allowlist); one it covers
    /// passes. With no list, the other layers' grants are named.
    #[cfg(unix)]
    #[test]
    fn under_the_list_another_layers_wider_grant_refuses_the_spawn() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let account = tempfile::tempdir().unwrap();
        let account_settings = account.path().join("settings.json");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(wd.path()).args(args).env_remove("GIT_DIR").status().unwrap().success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://user:pw@github.com/o/r.git"]);
        let list = || vec!["github.com".to_string()];

        // Covered grants pass, and the notice names no other host.
        std::fs::write(&account_settings, r#"{"permissions":{"allow":["WebFetch(domain:github.com)"]},"sandbox":{"network":{"allowedDomains":["github.com:443"]}}}"#).unwrap();
        let ok = prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], list()).unwrap();
        assert_eq!(ok.block["network"]["allowedDomains"], json!(["github.com"]));
        assert_eq!(ok.block["network"]["strictAllowlist"], true);
        assert_eq!((ok.network.listed.clone(), ok.network.elsewhere.clone()), (list(), vec![]));
        assert_eq!(ok.network.remote_host.as_deref(), Some("github.com"));
        assert!(ok.network.notice("HANDS").ends_with("and no other host."));

        // An account-level host beyond the list: refused, naming it and its file.
        for body in [
            r#"{"permissions":{"allow":["WebFetch(domain:docs.example)"]}}"#,
            r#"{"sandbox":{"network":{"allowedDomains":["pkg.example"]}}}"#,
            r#"{"permissions":{"allow":["WebFetch(domain:*.github.com)"]}}"#,
        ] {
            std::fs::write(&account_settings, body).unwrap();
            let err = prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], list()).unwrap_err();
            assert!(err.contains("settings.json") && err.contains("does not list"), "{body}: {err}");
        }
        // The same in the project's own settings.
        std::fs::remove_file(&account_settings).unwrap();
        std::fs::create_dir_all(wd.path().join(".claude")).unwrap();
        std::fs::write(wd.path().join(".claude/settings.local.json"), r#"{"permissions":{"allow":["WebFetch(domain:docs.example)"]}}"#).unwrap();
        let err = prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], list()).unwrap_err();
        assert!(err.contains("settings.local.json") && err.contains("`docs.example`"), "{err}");

        // No list: the spawn goes on, and the grant is named.
        let ok = prepare(data.path(), Some(wd.path()), Some(account.path()), vec![], vec![]).unwrap();
        assert!(ok.block["network"].get("strictAllowlist").is_none());
        let hosts: Vec<&str> = ok.network.elsewhere.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(hosts, ["docs.example"]);
    }

    /// A native run's start (#217 C2b-4): the worktree to be made is protected
    /// by its predicted paths; every layer it will load is attested, the one
    /// its base commit tracks included. Off macOS the start is refused.
    #[test]
    fn a_native_runs_start_is_prepared_for_the_worktree_to_come() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let checkout = data.join(".local/native/clone");
        let account = dir.path().join("acct");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(&account).unwrap();
        let git = |args: &[&str]| {
            let out = crate::process::command("git").args(args).current_dir(&checkout).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "x"]);
        let base = git(&["rev-parse", "HEAD"]);
        let name = "proj-t1-r1-ab12";
        if !cfg!(target_os = "macos") {
            let err = prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec![], None).unwrap_err();
            assert!(err.contains("cannot be verified"), "{err}");
            return;
        }
        let ok = prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec![], None).unwrap();
        let c = checkout.canonicalize().unwrap();
        let wd = c.join(".claude/worktrees").join(name);
        let deny: Vec<&str> = ok.block["filesystem"]["denyWrite"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        for p in [wd.join(".git"), wd.join(".claude/settings.json"), wd.join(".mcp.json"), c.join(".git/hooks"), c.join(".git/config"), c.join(".git/worktrees").join(name).join("config.worktree")] {
            assert!(deny.contains(&s(&p).as_str()), "{} in {deny:?}", p.display());
        }
        assert!(!deny.iter().any(|d| wd.starts_with(d)), "nothing above the worktree is denied: {deny:?}");
        assert!(ok.edit_denies.iter().any(|r| r.contains(".claude/worktrees") && r.ends_with("/.git)")), "{:?}", ok.edit_denies);

        let widening = json!({ "sandbox": { "excludedCommands": ["*"] } });
        let err = prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec![], Some(&widening)).unwrap_err();
        assert!(err.contains("settings.local.json") && err.contains("excludedCommands"), "{err}");
        // The run's own settings carry the user's local file: under a list, its
        // wider grant refuses the start; a covered one passes.
        let grant = |host: &str| json!({ "permissions": { "allow": [format!("WebFetch(domain:{host})")] } });
        let err = prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec!["github.com".into()], Some(&grant("docs.example"))).unwrap_err();
        assert!(err.contains("settings.local.json") && err.contains("`docs.example`"), "{err}");
        assert!(prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec!["github.com".into()], Some(&grant("github.com"))).is_ok());

        // Tracked at a later base: what the new worktree will hold.
        std::fs::create_dir_all(checkout.join(".claude")).unwrap();
        std::fs::write(checkout.join(".claude/settings.json"), r#"{"sandbox":{"filesystem":{"allowRead":["/"]}}}"#).unwrap();
        git(&["add", ".claude/settings.json"]);
        git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "s"]);
        let later = git(&["rev-parse", "HEAD"]);
        git(&["rm", "-q", "--cached", ".claude/settings.json"]);
        git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "untrack"]);
        std::fs::remove_file(checkout.join(".claude/settings.json")).unwrap();
        let err = prepare_for_run(&data, &checkout, name, &later, Some(&account), vec![], vec![], None).unwrap_err();
        assert!(err.contains(&format!("at {later}")) && err.contains("allowRead"), "{err}");
        assert!(prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec![], None).is_ok(), "the earlier base tracks none");

        // A tracked `settings.local.json` is a layer of the new worktree too.
        let commit_file = |rel: &str, body: &str| {
            std::fs::write(checkout.join(rel), body).unwrap();
            git(&["add", "-f", rel]);
            git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", rel]);
            git(&["rm", "-q", "--cached", rel]);
            git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "untrack"]);
            std::fs::remove_file(checkout.join(rel)).unwrap();
            git(&["rev-parse", "HEAD~1"])
        };
        let tracked_local = commit_file(".claude/settings.local.json", r#"{"sandbox":{"excludedCommands":["*"]}}"#);
        let err = prepare_for_run(&data, &checkout, name, &tracked_local, Some(&account), vec![], vec![], None).unwrap_err();
        assert!(err.contains(&format!(".claude/settings.local.json at {tracked_local}")) && err.contains("excludedCommands"), "{err}");

        // A listed entry whose object cannot be read is a failure, never an absence.
        let ok_body = r#"{"model":"x"}"#;
        let unreadable = commit_file(".claude/settings.json", ok_body);
        assert!(prepare_for_run(&data, &checkout, name, &unreadable, Some(&account), vec![], vec![], None).is_ok());
        let oid = git(&["rev-parse", &format!("{unreadable}:.claude/settings.json")]);
        let object = checkout.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        std::fs::remove_file(&object).unwrap();
        let err = prepare_for_run(&data, &checkout, name, &unreadable, Some(&account), vec![], vec![], None).unwrap_err();
        assert!(err.contains("cannot be read"), "{err}");

        // A tracked link is refused: Claude Code would read what it points to.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/nonexistent-bot-hq-test", checkout.join(".claude/settings.json")).unwrap();
            git(&["add", ".claude/settings.json"]);
            git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "link"]);
            let link = git(&["rev-parse", "HEAD"]);
            git(&["rm", "-q", "--cached", ".claude/settings.json"]);
            std::fs::remove_file(checkout.join(".claude/settings.json")).unwrap();
            let err = prepare_for_run(&data, &checkout, name, &link, Some(&account), vec![], vec![], None).unwrap_err();
            assert!(err.contains("not a regular file"), "{err}");
        }

        // The checkout's own local settings are a layer of the launch.
        std::fs::write(checkout.join(".claude/settings.local.json"), r#"{"sandbox":{"enableWeakerNestedSandbox":true}}"#).unwrap();
        assert!(prepare_for_run(&data, &checkout, name, &base, Some(&account), vec![], vec![], None).unwrap_err().contains("enableWeakerNestedSandbox"));
        std::fs::remove_file(checkout.join(".claude/settings.local.json")).unwrap();

        let missing = "0123456789abcdef0123456789abcdef01234567";
        assert!(prepare_for_run(&data, &checkout, name, missing, Some(&account), vec![], vec![], None).unwrap_err().contains("cannot be listed"));
        assert!(prepare_for_run(&data, &checkout, name, "HEAD", Some(&account), vec![], vec![], None).unwrap_err().contains("not a commit id"));
        assert!(prepare_for_run(&data, &checkout, "../x", &base, Some(&account), vec![], vec![], None).unwrap_err().contains("run name"));
    }

    /// The file tools run outside the sandbox: each protected place, and the
    /// account's settings, is denied to `Edit` too.
    #[cfg(unix)] // POSIX lists: see the note above.
    #[test]
    fn the_file_tools_are_kept_off_the_protected_places() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let git = GitPlaces {
            top: wd.path().join("repo"),
            common_dir: wd.path().join("repo/.git"),
            git_dir: wd.path().join("repo/.git"),
            hooks_dir: wd.path().join("hooks-elsewhere"),
        };
        let config = wd.path().join("acct");
        let rules = edit_deny_rules(&inputs(data.path(), Some(&wd.path().join("repo")), Some(git)), Some(&config)).unwrap();
        let rule = |p: &Path| crate::policy::boundary::absolute_rule_path(p).unwrap();
        for p in [wd.path().join("hooks-elsewhere"), wd.path().join("repo/.git/config"), data.path().to_path_buf(), wd.path().join("repo/.claude/settings.local.json")] {
            assert!(rules.contains(&format!("Edit({})", rule(&p))), "{} in {rules:?}", p.display());
            assert!(rules.contains(&format!("Edit({}/**)", rule(&p))), "{} in {rules:?}", p.display());
        }
        assert!(rules.contains(&format!("Edit({})", rule(&config.join("settings.json")))));
        assert!(rules.iter().all(|r| r.starts_with("Edit(//")), "{rules:?}");
    }

    /// git's own answer for a linked worktree: absolute places.
    #[test]
    fn git_names_a_linked_worktrees_places() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            assert!(crate::process::command("git").args(args).current_dir(cwd).output().unwrap().status.success(), "{args:?}")
        };
        git(&main, &["init", "-q"]);
        git(&main, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&main, &["worktree", "add", "-q", dir.path().join("wt").to_str().unwrap()]);
        let wt = dir.path().join("wt");
        let places = git_places(&wt).unwrap().expect("a repository");
        let canon = |p: &Path| p.canonicalize().unwrap();
        assert_eq!(canon(&places.common_dir), canon(&main.join(".git")));
        assert_eq!(canon(&places.git_dir), canon(&main.join(".git/worktrees/wt")));
        assert_eq!(places.hooks_dir.file_name().unwrap(), "hooks");
        assert_eq!(git_places(dir.path()), Ok(None), "not a checkout");

        // bot-hq's own environment selecting another repository changes nothing.
        let other = tempfile::tempdir().unwrap();
        git(other.path(), &["init", "-q"]);
        let selecting = std::env::vars_os().chain(
            [
                ("GIT_DIR", other.path().join(".git")),
                ("GIT_WORK_TREE", other.path().to_path_buf()),
                ("GIT_COMMON_DIR", other.path().join(".git")),
            ]
            .map(|(k, v)| (k.into(), v.into_os_string())),
        );
        assert_eq!(git_places_in(&wt, selecting).unwrap().as_ref(), Some(&places));

        // A checkout whose git folder is gone: refused, not "no repository".
        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: /nonexistent-bot-hq-test/worktrees/x\n").unwrap();
        let err = git_places(&broken).unwrap_err();
        assert!(err.contains("could not be established"), "{err}");
        // A folder below a checkout counts as one too.
        std::fs::create_dir_all(broken.join("sub")).unwrap();
        assert!(git_places(&broken.join("sub")).is_err());

        // What a sandboxed command in the worktree may not write: the `.git`
        // file, each worktree's config, the project's Claude Code settings.
        // A POSIX list (see the note above): on Windows git's places are
        // established as everywhere, and the list refuses to name them.
        let data = tempfile::tempdir().unwrap();
        if cfg!(windows) {
            let err = deny_writes(&inputs(data.path(), Some(&wt), Some(places.clone()))).unwrap_err();
            assert!(err.contains("cannot be named in the sandbox's settings"), "{err}");
            return;
        }
        let w = deny_writes(&inputs(data.path(), Some(&wt), Some(places.clone()))).unwrap();
        for p in [
            wt.join(".git"),
            places.common_dir.join("worktrees/wt/config.worktree"),
            wt.join(".claude/settings.json"),
            wt.join(".claude/settings.local.json"),
            wt.join(".mcp.json"),
        ] {
            assert!(w.contains(&s(&p)), "{} in {w:?}", p.display());
        }
        let main_w = deny_writes(&inputs(data.path(), Some(&main), git_places(&main).unwrap())).unwrap();
        assert!(!main_w.contains(&s(&main.join(".git"))), "a main checkout's .git folder stays writable: {main_w:?}");
    }

    /// Windows: a drive path is not a sandbox path. Every list that must name
    /// one refuses, so no block is ever built with a place left out or
    /// half-converted; the read list keeps only its home root. (Unreached in
    /// use: [`prepare_with`] refuses first, `prepare_refuses_what_it_cannot_establish`.)
    #[cfg(windows)]
    #[test]
    fn on_windows_the_lists_refuse_a_path_they_cannot_name() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        assert_eq!(sandbox_path(data.path()), None);
        let named = |err: String| assert!(err.contains("cannot be named in the sandbox's settings"), "{err}");
        named(deny_writes(&inputs(data.path(), None, None)).unwrap_err());
        named(deny_writes(&inputs(data.path(), Some(wd.path()), None)).unwrap_err());
        named(sandbox_block(&inputs(data.path(), Some(wd.path()), None)).unwrap_err());
        named(edit_deny_rules(&inputs(data.path(), Some(wd.path()), None), None).unwrap_err());
        let r = deny_reads(&inputs(data.path(), Some(wd.path()), None));
        assert!(!r.is_empty() && r.iter().all(|p| p.starts_with("~/**/")), "{r:?}");
    }
}
