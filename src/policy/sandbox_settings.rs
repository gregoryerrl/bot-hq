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
    /// The common git folder (objects, refs, the shared `config`).
    pub common_dir: PathBuf,
    /// This worktree's own git folder (`<common>/worktrees/<name>` for a
    /// linked worktree, the common folder otherwise).
    pub git_dir: PathBuf,
    /// Where git reads hooks from: `<common>/hooks`, or `core.hooksPath`.
    pub hooks_dir: PathBuf,
}

/// Ask git where `working_dir`'s folders are. None outside a repository or
/// when git cannot answer; the caller then denies nothing of a repository it
/// does not know.
pub fn git_places(working_dir: &Path) -> Option<GitPlaces> {
    // Plain git, as `hooks::resolve_hooks_dir`: `rev-parse` runs no
    // config-named program.
    let out = crate::process::command("git")
        .arg("-C")
        .arg(working_dir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir", "--git-dir", "--git-path", "hooks"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from);
    let (common_dir, git_dir, hooks_dir) = (lines.next()?, lines.next()?, lines.next()?);
    (common_dir.is_absolute() && git_dir.is_absolute() && hooks_dir.is_absolute())
        .then_some(GitPlaces { common_dir, git_dir, hooks_dir })
}

/// What the block is built from.
#[derive(Debug, Clone)]
pub struct SandboxInputs<'a> {
    pub data_dir: &'a Path,
    pub working_dir: Option<&'a Path>,
    pub git: Option<GitPlaces>,
    /// Private variable names (`boundary::private_env_names`).
    pub private_env: Vec<String>,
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
pub fn deny_beside(root: &Path, keep: &[&Path]) -> Vec<PathBuf> {
    let under: Vec<&Path> = keep.iter().copied().filter(|k| k.starts_with(root)).collect();
    if under.contains(&root) {
        return Vec::new();
    }
    if under.is_empty() {
        return vec![root.to_path_buf()];
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        // Unreadable: deny nothing beneath a folder that holds a kept path;
        // the explicit anchors still apply.
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut names: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    names.sort();
    for entry in names {
        if under.iter().any(|k| k.starts_with(&entry)) {
            out.extend(deny_beside(&entry, &under));
        } else {
            out.push(entry);
        }
    }
    out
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
    ]
    .iter()
    .map(|name| local.join(name))
    .collect();
    out.push(crate::policy::hook_trust::probe_path(data_dir));
    out.push(crate::policy::hook_trust::verify_key_path(data_dir));
    out.push(crate::policy::hook_trust::signing_key_dir(data_dir));
    out.push(data_dir.join("config"));
    out.push(data_dir.join("library"));
    out
}

/// The `filesystem.denyWrite` list, sorted and without repeats.
pub fn deny_writes(inputs: &SandboxInputs<'_>) -> Vec<String> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(git) = &inputs.git {
        paths.push(git.hooks_dir.clone());
        paths.push(git.common_dir.join("hooks"));
        paths.push(git.common_dir.join("config"));
        paths.push(git.git_dir.join("config.worktree"));
        // Every linked worktree's own config, by name: a write list takes no
        // wildcard in the middle on Linux.
        if let Ok(entries) = std::fs::read_dir(git.common_dir.join("worktrees")) {
            paths.extend(entries.filter_map(|e| e.ok()).map(|e| e.path().join("config.worktree")));
        }
    }
    if let Some(wd) = inputs.working_dir {
        // What redirects or extends a program run here by someone else,
        // outside the sandbox: a linked worktree's `.git` file (it names the
        // git folder, so its config and hooks), Claude Code's project
        // settings (hooks) and MCP servers.
        if wd.join(".git").is_file() {
            paths.push(wd.join(".git"));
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
    paths.extend(deny_beside(inputs.data_dir, &keep));
    paths.extend(data_anchors(inputs.data_dir));
    // A kept place is never denied whole by an anchor (the working folder
    // itself inside the data folder stays writable).
    let mut out: Vec<String> = paths
        .into_iter()
        .filter(|p| !keep.iter().any(|k| k.starts_with(p)))
        .filter_map(|p| sandbox_path(&p))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `filesystem.denyRead` list: each C2a anywhere-pattern under the
/// working folder and under home, the forms Linux applies.
pub fn deny_reads(inputs: &SandboxInputs<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let roots: Vec<String> =
        inputs.working_dir.and_then(sandbox_path).into_iter().chain(std::iter::once("~".to_string())).collect();
    for root in &roots {
        for p in crate::policy::boundary::PRIVATE_ANYWHERE {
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
pub fn sandbox_block(inputs: &SandboxInputs<'_>) -> Value {
    let mut names: Vec<&str> = inputs.private_env.iter().map(String::as_str).filter(|n| env_name_ok(n)).collect();
    names.sort_unstable();
    names.dedup();
    json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "network": { "allowLocalBinding": true },
        "filesystem": {
            "allowWrite": CACHE_WRITES,
            "denyWrite": deny_writes(inputs),
            "denyRead": deny_reads(inputs),
        },
        "credentials": {
            "envVars": names.iter().map(|n| json!({ "name": n, "mode": "deny" })).collect::<Vec<_>>(),
        },
    })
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
/// `envVars` entries in `deny` mode, and `network.allowedDomains` and
/// `deniedDomains` (the network is not limited by this block). Everything
/// else of theirs — `excludedCommands`, the `enableWeaker…` switches,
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
    for key in ["allowedDomains", "deniedDomains"] {
        let list = strings_at(&theirs, "network", key);
        if !list.is_empty() {
            block["network"][key] = json!(list);
        }
    }
    // Name what was dropped.
    for (key, value) in map {
        match key.as_str() {
            "filesystem" | "credentials" | "network" => {
                let kept: &[&str] = match key.as_str() {
                    "filesystem" => &["denyRead", "denyWrite"],
                    "credentials" => &["files", "envVars"],
                    _ => &["allowedDomains", "deniedDomains", "allowLocalBinding"],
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

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs<'a>(data: &'a Path, wd: Option<&'a Path>, git: Option<GitPlaces>) -> SandboxInputs<'a> {
        SandboxInputs { data_dir: data, working_dir: wd, git, private_env: vec![] }
    }

    fn s(p: &Path) -> String {
        sandbox_path(p).unwrap()
    }

    /// The fixed part of the block, and its plain path forms.
    #[test]
    fn the_block_turns_the_sandbox_on_and_forbids_the_unsandboxed_retry() {
        let data = tempfile::tempdir().unwrap();
        let mut i = inputs(data.path(), None, None);
        i.private_env = vec!["GITHUB_TOKEN".into(), "BAD-NAME".into(), "9X".into(), "DB_PASSWORD".into(), "GITHUB_TOKEN".into()];
        let b = sandbox_block(&i);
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

    /// Outside the data folder: the whole data folder is denied, with its
    /// anchors; the repository's hooks, config and config.worktree too.
    #[test]
    fn the_trust_anchors_are_denied_for_writes() {
        let data = tempfile::tempdir().unwrap();
        let wd = tempfile::tempdir().unwrap();
        let common = wd.path().join("main/.git");
        let git = GitPlaces {
            common_dir: common.clone(),
            git_dir: common.join("worktrees/w1"),
            hooks_dir: wd.path().join("custom-hooks"),
        };
        let w = deny_writes(&inputs(data.path(), Some(&wd.path().join("w1")), Some(git)));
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
        let w = deny_writes(&inputs(data.path(), Some(&mine), None));
        for p in [local.join("worktrees/s-b"), local.join("worktrees/s-a/note"), local.join("bot-hq.db"), local.join("session-policies"), data.path().join("library"), data.path().join("config")] {
            assert!(w.contains(&s(&p)), "{} in {w:?}", p.display());
        }
        for p in [data.path().to_path_buf(), local.clone(), local.join("worktrees"), local.join("worktrees/s-a"), mine.clone()] {
            assert!(!w.contains(&s(&p)), "{} must stay writable: {w:?}", p.display());
        }
        assert!(w.iter().all(|p| !mine.starts_with(p)), "no denied ancestor of the working folder: {w:?}");
    }

    /// The Linux forms: a root before each `**`, never a leading wildcard.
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
    #[test]
    fn a_participants_own_block_keeps_only_what_narrows() {
        let data = tempfile::tempdir().unwrap();
        let mut i = inputs(data.path(), None, None);
        i.private_env = vec!["GITHUB_TOKEN".into()];
        let ours = sandbox_block(&i);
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
                "network": { "allowedDomains": ["github.com"], "allowAllUnixSockets": true },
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
        assert_eq!(b["network"], json!({ "allowLocalBinding": true, "allowedDomains": ["github.com"] }));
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
                "network.allowAllUnixSockets"
            ]
        );
    }

    /// No block of theirs: ours as built.
    #[test]
    fn without_their_block_ours_goes_in_as_built() {
        let data = tempfile::tempdir().unwrap();
        let ours = sandbox_block(&inputs(data.path(), None, None));
        let mut settings = Map::new();
        assert!(merge_into(&mut settings, ours.clone()).is_empty());
        assert_eq!(settings["sandbox"], ours);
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
        let places = git_places(&wt).expect("a repository");
        let canon = |p: &Path| p.canonicalize().unwrap();
        assert_eq!(canon(&places.common_dir), canon(&main.join(".git")));
        assert_eq!(canon(&places.git_dir), canon(&main.join(".git/worktrees/wt")));
        assert_eq!(places.hooks_dir.file_name().unwrap(), "hooks");
        assert!(git_places(dir.path()).is_none(), "not a repository");

        // What a sandboxed command in the worktree may not write: the `.git`
        // file, each worktree's config, the project's Claude Code settings.
        let data = tempfile::tempdir().unwrap();
        let w = deny_writes(&inputs(data.path(), Some(&wt), Some(places.clone())));
        for p in [
            wt.join(".git"),
            places.common_dir.join("worktrees/wt/config.worktree"),
            wt.join(".claude/settings.json"),
            wt.join(".claude/settings.local.json"),
            wt.join(".mcp.json"),
        ] {
            assert!(w.contains(&s(&p)), "{} in {w:?}", p.display());
        }
        let main_w = deny_writes(&inputs(data.path(), Some(&main), git_places(&main)));
        assert!(!main_w.contains(&s(&main.join(".git"))), "a main checkout's .git folder stays writable: {main_w:?}");
    }
}
