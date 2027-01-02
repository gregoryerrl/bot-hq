//! Session document (IPAV tabs) commands, the git diff a plugin may read
//! (`compute_apply_diff` in the plugin catalog) and the model probe.

use crate::core::AppState as CoreAppState;
use crate::signaling::SignalingBridge;
use crate::storage::{AgentConfig, ProjectDocumentRow, SessionDocument, Storage};
use crate::tauri_cmd::error::AppError;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct SessionDocumentView {
    pub id: i64,
    pub session_id: String,
    pub slug: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub phase: Option<String>,
    /// `user_action` for one of the user's action items (feedback #89): the
    /// doc's tab says FOR YOU. Null for an ordinary doc.
    pub kind: Option<String>,
}

impl From<SessionDocument> for SessionDocumentView {
    fn from(d: SessionDocument) -> Self {
        Self {
            id: d.id,
            session_id: d.session_id,
            slug: d.slug,
            body: d.body,
            created_at: d.created_at,
            updated_at: d.updated_at,
            phase: d.phase,
            kind: d.kind,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ProjectDocumentsCursor {
    pub updated_at: String,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ProjectDocumentsPage {
    pub items: Vec<ProjectDocumentRow>,
    pub next: Option<ProjectDocumentsCursor>,
    /// All project documents, including older versions.
    pub total: i64,
    /// Pending FOR YOU documents, excluding older versions and closed or
    /// archived sessions. A closed session's row can still be marked FOR YOU.
    pub open_for_you: i64,
}

/// All session documents of a project, newest first, including closed sessions
/// and older revisions. A rewrite can move a row up while paging; refresh the
/// first page on a document change. Read bodies separately by document id.
#[tauri::command]
#[specta::specta]
pub async fn list_project_documents(
    storage: tauri::State<'_, Arc<Storage>>,
    project: String,
    before: Option<ProjectDocumentsCursor>,
    limit: Option<u32>,
) -> Result<ProjectDocumentsPage, AppError> {
    Ok(project_documents(&storage, &project, before.as_ref(), limit).await?)
}

async fn project_documents(
    storage: &Storage,
    project: &str,
    before: Option<&ProjectDocumentsCursor>,
    limit: Option<u32>,
) -> anyhow::Result<ProjectDocumentsPage> {
    let limit = limit.unwrap_or(50).clamp(1, 200) as usize;
    let members = super::find::session_ids_in_project(storage, project).await?;
    let (mut items, total, open_for_you) = storage.project_document_rows(
        &members, before.map(|cursor| (cursor.updated_at.as_str(), cursor.id)), limit as i64 + 1,
    ).await?;
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|row| ProjectDocumentsCursor { updated_at: row.updated_at.clone(), id: row.id })
    } else {
        None
    };
    Ok(ProjectDocumentsPage { items, next, total, open_for_you })
}

/// One document by its stable row id, including closed sessions and versions.
#[tauri::command]
#[specta::specta]
pub async fn read_project_document(
    storage: tauri::State<'_, Arc<Storage>>,
    id: i64,
) -> Result<Option<SessionDocumentView>, AppError> {
    Ok(storage.project_document_body(id).await?.map(Into::into))
}

#[tauri::command]
#[specta::specta]
pub async fn session_doc_list(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
) -> Result<Vec<crate::storage::SessionDocumentSummary>, AppError> {
    Ok(bridge.session_doc_list(&session_id).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn session_doc_read(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
    slug: String,
) -> Result<Option<SessionDocumentView>, AppError> {
    read_document(&bridge, &session_id, &slug).await
}

async fn read_document(
    bridge: &SignalingBridge,
    session: &str,
    slug: &str,
) -> Result<Option<SessionDocumentView>, AppError> {
    Ok(bridge.session_doc_read(session, slug).await?.map(Into::into))
}

#[tauri::command]
#[specta::specta]
pub async fn session_doc_search(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
    query: Option<String>,
    phase: Option<String>,
) -> Result<Vec<SessionDocumentView>, AppError> {
    let docs = bridge
        .session_doc_search(&session_id, query.as_deref(), phase.as_deref())
        .await?;
    Ok(docs.into_iter().map(Into::into).collect())
}

/// The user's save of a CUSTOM session document (round 12 — `ideas.md`):
/// create or edit the untagged doc `slug` in this session. Phase documents and
/// the reserved names are refused by the bridge; the pane shows the error.
#[tauri::command]
#[specta::specta]
pub async fn session_doc_save(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
    slug: String,
    body: String,
    opened: Option<(i64, String, String)>,
) -> Result<Option<(String, Option<String>, String)>, AppError> {
    Ok(bridge.save_custom_from(&session_id, &slug, &body, opened).await?)
}

/// Delete the custom document shown when the user pressed Delete.
/// A changed document is refused. A missing one returns false.
#[tauri::command]
#[specta::specta]
pub async fn session_doc_delete(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
    slug: String,
    opened: (i64, String, String),
) -> Result<bool, AppError> {
    delete_document(&bridge, &session_id, &slug, opened).await
}

async fn delete_document(
    bridge: &SignalingBridge, session_id: &str, slug: &str, opened: (i64, String, String),
) -> Result<bool, AppError> {
    Ok(bridge.session_doc_delete_custom(session_id, slug, opened).await?)
}

/// One classified line of a unified `git diff`. `kind` is one of
/// `"add" | "remove" | "hunk" | "file" | "context"` — order-sensitive
/// classification per [`parse_diff_lines`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiffLine {
    pub kind: String,
    pub text: String,
}

/// Classify each line of a unified `git diff` (the plugin capability's lines).
/// Order-sensitive: `--- ` / `+++ ` (file headers, trailing space) must be
/// checked BEFORE the single-char `+` / `-` to avoid misclassifying file
/// markers as add/remove lines.
pub fn parse_diff_lines(diff: &str) -> Vec<DiffLine> {
    diff.lines()
        .map(|line| {
            let kind = if line.starts_with("diff --git ")
                || line.starts_with("index ")
                || line.starts_with("--- ")
                || line.starts_with("+++ ")
                || line.starts_with("new file mode ")
                || line.starts_with("deleted file mode ")
                || line.starts_with("similarity index ")
                || line.starts_with("rename from ")
                || line.starts_with("rename to ")
            {
                "file"
            } else if line.starts_with("@@ ") {
                "hunk"
            } else if line.starts_with('+') {
                "add"
            } else if line.starts_with('-') {
                "remove"
            } else {
                "context"
            };
            DiffLine {
                kind: kind.to_string(),
                text: line.to_string(),
            }
        })
        .collect()
}

/// Add-only diff for each untracked, non-ignored file in `repo`, so brand-new
/// files — invisible to plain `git diff`, which is tracked-only — are still in
/// the diff a plugin reads. Side-effect free: the diff is synthesized in-process
/// from the file bytes (no `git add -N`, no index mutation). One `git ls-files`
/// subprocess total — the old shape spawned a `git diff --no-index` PER FILE,
/// on what was the Apply tab's worktree-change hot path.
fn untracked_diff(repo: &std::path::Path) -> String {
    // NUL-separated list of untracked paths, honoring .gitignore via
    // --exclude-standard (so target/, node_modules/, etc. stay out).
    let listing = match crate::core::git::hardened(repo)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return String::new(),
    };
    let mut acc = String::new();
    for raw in listing.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw);
        acc.push_str(&synthetic_new_file_diff(repo, &path));
    }
    acc
}

/// Unified add-only diff for one untracked file, mirroring the shape
/// `git diff --no-index <null> <file>` used to produce: `new file mode`
/// (100755 for executables), git's binary heuristic (NUL byte in the first
/// 8 KiB), no body for an empty file, and the `\ No newline at end of file`
/// marker. A vanished/unreadable file yields nothing, like the old skip.
fn synthetic_new_file_diff(repo: &std::path::Path, rel: &str) -> String {
    let abs = repo.join(rel);
    let Ok(bytes) = std::fs::read(&abs) else {
        return String::new();
    };
    let mut out = format!(
        "diff --git a/{rel} b/{rel}\nnew file mode {}\n",
        new_file_mode(&abs)
    );
    if bytes[..bytes.len().min(8000)].contains(&0) {
        out.push_str(&format!("Binary files /dev/null and b/{rel} differ\n"));
        return out;
    }
    if bytes.is_empty() {
        // Git shows a 0-byte new file as headers only — no ---/+++, no hunk.
        return out;
    }
    out.push_str(&format!("--- /dev/null\n+++ b/{rel}\n"));
    let text = String::from_utf8_lossy(&bytes);
    let ends_with_newline = text.ends_with('\n');
    // split('\n') (not `lines()`) so a `\r` in CRLF files stays in the line
    // bytes, as git emits it. A trailing newline leaves one empty tail entry.
    let mut lines: Vec<&str> = text.split('\n').collect();
    if ends_with_newline {
        lines.pop();
    }
    if lines.len() == 1 {
        out.push_str("@@ -0,0 +1 @@\n");
    } else {
        out.push_str(&format!("@@ -0,0 +1,{} @@\n", lines.len()));
    }
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if !ends_with_newline {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

/// Git file mode for a new file: `100755` when any execute bit is set (unix),
/// else `100644`.
#[cfg(unix)]
fn new_file_mode(path: &std::path::Path) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) if m.permissions().mode() & 0o111 != 0 => "100755",
        _ => "100644",
    }
}

#[cfg(not(unix))]
fn new_file_mode(_path: &std::path::Path) -> &'static str {
    "100644"
}

/// What the plugin capability `compute_apply_diff` returns: the classified
/// diff lines plus an optional human-readable note (e.g., the session-start
/// anchor was lost and we fell back to `git diff HEAD`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComputeApplyDiffResult {
    pub lines: Vec<DiffLine>,
    pub note: Option<String>,
}

/// The plugin capability `compute_apply_diff` (the plugin proxy's catalog
/// arm, tauri_cmd/plugin_api.rs; the Apply tab's own diff was removed
/// 2026-12): run `git diff --no-color <session_start_sha>` (falling back to
/// `git diff HEAD` if the anchor was never captured) inside the session's
/// `working_repo_path`, then classify each line via [`parse_diff_lines`].
///
/// Returns an empty `lines` Vec with a note if the diff is empty, the
/// session isn't running, or the session has no working repo. Errors only
/// when the git invocation itself can't be spawned.
pub(crate) async fn compute_apply_diff_inner(
    core: &CoreAppState,
    session_id: String,
) -> Result<ComputeApplyDiffResult, AppError> {
    let Some(repo) = core.working_repo_path(&session_id).await else {
        return Ok(ComputeApplyDiffResult {
            lines: Vec::new(),
            note: Some("(no working repo for this session)".to_string()),
        });
    };
    let start_sha = core.session_start_sha(&session_id).await;

    let result = tokio::task::spawn_blocking(
        move || -> std::io::Result<(String, Option<String>)> {
            let mut cmd = crate::core::git::hardened(&repo);
            cmd.arg("diff").arg("--no-color").args(crate::core::git::DIFF_HARDENING_ARGS);
            let note = if let Some(ref sha) = start_sha {
                cmd.arg(sha);
                None
            } else {
                cmd.arg("HEAD");
                Some(
                    "(session-start anchor lost \u{2014} showing working-tree diff only)"
                        .to_string(),
                )
            };
            let out = cmd.output()?;
            if !out.status.success() {
                return Ok((String::new(), Some("git diff failed".to_string())));
            }
            let mut diff = String::from_utf8_lossy(&out.stdout).into_owned();
            // Append add-only diffs for untracked/new files — the `git diff`
            // above is tracked-only, so without this a brand-new file (`??` in
            // `git status`) is missing from the diff the plugin reads.
            diff.push_str(&untracked_diff(&repo));
            Ok((diff, note))
        },
    )
    .await
    .map_err(|e| AppError::Internal(format!("spawn_blocking join: {e}")))?
    .map_err(|e| AppError::Internal(format!("git diff io: {e}")))?;

    let (diff, note) = result;
    if diff.trim().is_empty() {
        return Ok(ComputeApplyDiffResult {
            lines: Vec::new(),
            note: note.or_else(|| Some("(no changes)".to_string())),
        });
    }
    Ok(ComputeApplyDiffResult {
        lines: parse_diff_lines(&diff),
        note,
    })
}

/// Build a one-shot, tool-free headless `claude -p` command carrying the
/// resolved model's env (model id + token + gateway via the normalizing proxy,
/// exactly as live-agent spawn does — see `agents::spawn::build_command`).
/// Used by the model pre-flight probe (B5).
fn headless_claude_cmd(cfg: &AgentConfig, prompt: &str) -> tokio::process::Command {
    let mut cmd = crate::process::tokio_command("claude");
    // The same two scrubs live spawn runs FIRST (`agents::spawn::build_command`):
    // the AppImage payload's library paths, then the account — inherited
    // auth/billing variables out and the model row's config dir in — before
    // the model's own token below, which must survive (0090).
    crate::appimage_env::scrub_tokio(&mut cmd);
    crate::agents::spawn::apply_account_env(&mut cmd, cfg.claude_config_dir.as_deref());
    // The boundary's environment step (#217 C2a), as a participant's spawn
    // runs it: private variables of the app out, before the model's own
    // token below.
    crate::agents::spawn::remove_private_env(&mut cmd, std::env::vars_os());
    cmd.arg("-p")
        .arg(prompt)
        .args(["--output-format", "text"])
        .args(["--max-turns", "1"])
        .arg("--strict-mcp-config")
        // No built-in tool at all (EYES, #217 C2a): `--strict-mcp-config`
        // removes MCP servers only. Measured on 2.1.347: `--tools ""` gives an
        // init with `tools: []` and the ping still answers.
        .args(["--tools", ""])
        .env("ANTHROPIC_MODEL", &cfg.model_name)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // The registry window, as live spawn passes it (see `build_command`): the
    // CLI's window for a model id it does not recognise as Claude's own.
    if let Some(window) = cfg.context_window.filter(|w| *w > 0) {
        cmd.env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", window.to_string());
    }
    if let Some(token) = cfg.auth_token.as_deref().filter(|t| !t.is_empty()) {
        cmd.env("ANTHROPIC_AUTH_TOKEN", token);
    }
    if let Some(base) = crate::agents::llm_proxy::proxied_base_url(
        cfg.base_url.as_deref(),
        crate::agents::llm_proxy::proxy_addr(),
    ) {
        cmd.env("ANTHROPIC_BASE_URL", base);
    }
    cmd
}

/// Outcome of a pre-flight model probe (B5).
#[derive(Debug, Clone, Serialize, Type)]
pub struct ValidateResult {
    pub ok: bool,
    pub message: String,
}

/// Pre-flight check a saved model before a session uses it (B5): a one-shot,
/// headless `claude -p` ping through the model's resolved env (token + gateway,
/// via the same normalizing proxy live agents use). Surfaces a bad token, wrong
/// model id, or unreachable gateway at configure-time instead of as a silent
/// mid-session API error. Bounded by a 30s timeout; the child is killed on drop.
#[tauri::command]
#[specta::specta]
pub async fn validate_model(
    storage: tauri::State<'_, Arc<Storage>>,
    model_id: String,
) -> Result<ValidateResult, AppError> {
    // A one-shot probe of a MODEL, not of any participant — an explicit
    // `model_id` is always supplied, so the name is only the config's label.
    let cfg =
        crate::core::session::resolve_spawn_config(&storage, "model-probe", Some(&model_id)).await;
    // The Codex connector's check: the home's sign-in and the model's
    // availability, from one short app-server (no model call).
    if cfg.runtime() == crate::agents::runtime::Runtime::Codex {
        let home = crate::storage::normalize_config_dir(cfg.claude_config_dir.as_deref());
        let Some(home) = home else {
            return Ok(ValidateResult { ok: false, message: "This Codex row names no Codex home — give it one (never ~/.codex) and save first.".into() });
        };
        let req = crate::agents::codex::probe::CodexProbeRequest { bin: None, home: home.clone(), cwd: None };
        let probe = crate::agents::codex::probe::probe_home(&req).await;
        return Ok(codex_probe_verdict(&probe, &home, &cfg.model_name));
    }
    Ok(
        match tokio::time::timeout(Duration::from_secs(30), probe_model(cfg)).await {
            Ok(result) => result,
            Err(_) => ValidateResult {
                ok: false,
                message: "Timed out after 30s — the gateway is unreachable or too slow.".into(),
            },
        },
    )
}

/// Test connection for a Codex row: signed in as a ChatGPT account, and the
/// model id is one the account can run. Names the email and plan on a pass,
/// the sign-in command when the home is logged out, the available ids when
/// the model is not among them.
pub(crate) fn codex_probe_verdict(
    probe: &crate::agents::codex::probe::CodexProbe,
    home: &str,
    model_name: &str,
) -> ValidateResult {
    use crate::agents::account_setup::{codex_login_command, Shell};
    use crate::agents::spawn::AuthProbe;
    match &probe.auth {
        AuthProbe::Unreadable(why) => ValidateResult { ok: false, message: format!("Couldn't ask Codex: {why}") },
        AuthProbe::LoggedOut => ValidateResult {
            ok: false,
            message: format!(
                "{home} is not signed in to a ChatGPT account. Run this in {}, then test again: {}",
                Shell::host().terminal(),
                codex_login_command(Shell::host(), home)
            ),
        },
        AuthProbe::LoggedIn { auth_method, email, subscription_type, .. } => {
            let who = email.as_deref().unwrap_or("an account");
            if auth_method.as_deref() != Some(crate::agents::codex::probe::SUBSCRIPTION_ACCOUNT_TYPE) {
                return ValidateResult {
                    ok: false,
                    message: format!(
                        "{home} is signed in with `{}`, which bills API usage, not the ChatGPT subscription. Sign the ChatGPT account in: {}",
                        auth_method.as_deref().unwrap_or("?"),
                        codex_login_command(Shell::host(), home)
                    ),
                };
            }
            if !probe.models.is_empty() && !probe.models.iter().any(|m| m == model_name) {
                return ValidateResult {
                    ok: false,
                    message: format!(
                        "Signed in as {who}, but `{model_name}` is not a model this account offers. Available: {}.",
                        probe.models.join(", ")
                    ),
                };
            }
            ValidateResult {
                ok: true,
                message: format!(
                    "Connected — signed in as {who}{} (Codex {}){}.",
                    subscription_type.as_deref().map(|p| format!(", plan {p}")).unwrap_or_default(),
                    if probe.version.is_empty() { "?" } else { probe.version.as_str() },
                    if probe.models.is_empty() { "; the model list could not be read" } else { "" }
                ),
            }
        }
    }
}

/// One-shot model ping. Non-empty output on a clean exit ⇒ reachable; a non-zero
/// exit or empty output ⇒ failure with the captured detail (the API error
/// usually lands on stderr — e.g. a 401 for a bad token).
async fn probe_model(cfg: AgentConfig) -> ValidateResult {
    // One connector, so one probe (rc3 D9). This used to fork on the model's
    // `native` flag and ping the gateway over HTTP instead — the fork existed
    // because a native model never spawned claude-code, so `claude -p` tested
    // something unrelated. With the native loop deleted, `claude -p` through the
    // model's own env IS the runtime that will spawn, which is the only property
    // a pre-flight has to have. A gateway the CLI cannot talk to fails here,
    // named, at configure time.
    if let Err(e) = crate::agents::spawn::ensure_claude_runnable("claude") {
        return ValidateResult {
            ok: false,
            message: e.to_string(),
        };
    }
    let out = match headless_claude_cmd(&cfg, "Reply with exactly the word: ok")
        .output()
        .await
    {
        Ok(o) => o,
        Err(e) => {
            return ValidateResult {
                ok: false,
                message: format!("Couldn't launch claude: {e}"),
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && !stdout.trim().is_empty() {
        return ValidateResult {
            ok: true,
            message: "Connected — the model responded.".into(),
        };
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        "no output"
    };
    let detail: String = detail.chars().take(300).collect();
    ValidateResult {
        ok: false,
        message: format!("Check failed: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test connection on a Codex row reads the probe, not `claude -p`: a
    /// ChatGPT sign-in with the model listed passes and names the account; a
    /// logged-out home says the sign-in command; an API-key sign-in and an
    /// unlisted model fail with the thing to fix.
    #[test]
    fn a_codex_rows_test_connection_reads_the_probe() {
        use crate::agents::codex::probe::CodexProbe;
        use crate::agents::spawn::AuthProbe;
        let chatgpt = |models: Vec<&str>| CodexProbe {
            auth: AuthProbe::LoggedIn { auth_method: Some("chatgpt".into()), email: Some("me@example.com".into()), org_id: Some("acct".into()), subscription_type: Some("pro".into()) },
            hooks: Vec::new(),
            version: "0.163.0".into(),
            models: models.into_iter().map(str::to_string).collect(),
        };
        let ok = codex_probe_verdict(&chatgpt(vec!["gpt-6.1-sol", "gpt-6-astra"]), "/h", "gpt-6-astra");
        assert!(ok.ok, "{}", ok.message);
        assert!(ok.message.contains("me@example.com") && ok.message.contains("pro") && ok.message.contains("0.163.0"), "{}", ok.message);
        let missing = codex_probe_verdict(&chatgpt(vec!["gpt-6.1-sol"]), "/h", "gpt-6-astra");
        assert!(!missing.ok && missing.message.contains("gpt-6.1-sol"), "{}", missing.message);
        let unlisted = codex_probe_verdict(&chatgpt(vec![]), "/h", "gpt-6-astra");
        assert!(unlisted.ok && unlisted.message.contains("could not be read"), "{}", unlisted.message);
        let out = codex_probe_verdict(&CodexProbe { auth: AuthProbe::LoggedOut, hooks: Vec::new(), version: String::new(), models: Vec::new() }, "/h", "gpt-6-astra");
        assert!(!out.ok && out.message.contains("codex login") && out.message.contains("/h"), "{}", out.message);
        let api = codex_probe_verdict(&CodexProbe { auth: AuthProbe::LoggedIn { auth_method: Some("apiKey".into()), email: None, org_id: None, subscription_type: None }, hooks: Vec::new(), version: String::new(), models: Vec::new() }, "/h", "x");
        assert!(!api.ok && api.message.contains("API usage"), "{}", api.message);
        let dead = codex_probe_verdict(&CodexProbe { auth: AuthProbe::Unreadable("no codex".into()), hooks: Vec::new(), version: String::new(), models: Vec::new() }, "/h", "x");
        assert!(!dead.ok && dead.message.contains("no codex"), "{}", dead.message);
    }

    #[tokio::test]
    async fn named_document_read_returns_one_whole_snapshot_or_a_citation_error() {
        let bridge = SignalingBridge::new();
        let db = Storage::memory().await.unwrap();
        bridge.set_storage(db.clone()).await;
        let session = "sample";
        db.create_session(session, "test", None).await.unwrap();
        db.create_session("other", "test", None).await.unwrap();
        let text = "a long line\n".repeat(32 * 1024);
        let id = db.upsert_session_document(session, "draft", &text, None).await.unwrap();
        db.upsert_session_document(session, "draft@2", "kept", None).await.unwrap();
        let doc = read_document(&bridge, session, "draft").await.unwrap().unwrap();
        assert_eq!(doc.id, id);
        assert_eq!(doc.body.len(), text.len());
        assert_eq!(doc.body, text);
        assert!(read_document(&bridge, "other", "draft").await.unwrap().is_none());
        assert_eq!(read_document(&bridge, session, "draft@2").await.unwrap().unwrap().body, "kept");
        assert!(read_document(&bridge, session, "draft@3").await.unwrap().is_none());
        let error = read_document(&bridge, session, "draft@1").await.unwrap_err();
        assert!(error.to_string().contains("oldest kept is draft@2"));
    }

    #[tokio::test]
    async fn project_inventory_paginates_metadata_across_session_states() {
        let db = Storage::memory().await.unwrap();
        for name in ["alpha", "beta"] {
            db.upsert_project(name, name, Some("/projects/shared"), None, None).await.unwrap();
        }
        for (id, repo) in [
            ("driver", Some("/projects/shared")), ("ordinary", Some("/projects/shared")),
            ("closed", Some("/work/alpha")), ("open", Some("/work/alpha")),
        ] {
            db.create_session(id, id, repo).await.unwrap();
        }
        db.link_project_driver("alpha", "driver").await.unwrap();
        let archive = db.upsert_session_document("driver", "plan@1", "é", Some("plan")).await.unwrap();
        let settled = db.upsert_session_document("closed", "settled", "resolved", None).await.unwrap();
        let done = db.upsert_session_document("open", "done", "read", None).await.unwrap();
        let todo = db.upsert_session_document("open", "todo", "read", None).await.unwrap();
        db.upsert_session_document("ordinary", "other", "outside alpha", None).await.unwrap();
        sqlx::query("UPDATE session_documents SET updated_at = '2026-12-01T00:00:00Z'")
            .execute(db.pool()).await.unwrap();
        for (id, kind) in [(settled, "settled:1"), (done, "user_action"), (todo, "user_action")] {
            sqlx::query("UPDATE session_documents SET kind = ? WHERE id = ?")
                .bind(kind).bind(id).execute(db.pool()).await.unwrap();
        }
        db.set_user_action_done(done, true, Some("2026-12-01T00:00:00Z")).await.unwrap();
        db.close_session("driver", true).await.unwrap();
        db.close_session("closed", false).await.unwrap();
        let driver = db.get_session("driver").await.unwrap().unwrap();
        let (project, _) = crate::core::session::resolve_existing_session_project(&db, &driver).await.unwrap();
        assert_eq!(project.as_deref(), Some("alpha"));
        assert_eq!(driver.driver_of, None);

        let first = project_documents(&db, "alpha", None, Some(2)).await.unwrap();
        assert_eq!((first.total, first.open_for_you), (4, 1));
        assert_eq!(first.items.iter().map(|row| row.id).collect::<Vec<_>>(), [todo, done]);
        assert!(first.items.iter().all(|row| row.for_you && !row.session_closed));
        assert!(!first.items[0].done && first.items[1].done);

        let second = project_documents(&db, "alpha", first.next.as_ref(), Some(2)).await.unwrap();
        assert_eq!((second.total, second.open_for_you), (4, 1));
        assert_eq!(second.next, None);
        assert_eq!(second.items.iter().map(|row| row.id).collect::<Vec<_>>(), [settled, archive]);
        assert!(second.items.iter().all(|row| row.session_closed));
        assert!(!second.items[0].session_archived && second.items[1].session_archived);
        assert!(second.items[0].settled && !second.items[0].for_you);
        assert!(second.items[1].archived_version);
        assert_eq!(second.items[1].bytes, 2);
        assert_eq!(second.items[1].phase.as_deref(), Some("plan"));
        assert!(serde_json::to_value(&second.items[1]).unwrap().get("body").is_none());
        assert_eq!(db.project_document_body(archive).await.unwrap().unwrap().body, "é");
    }

    #[tokio::test]
    async fn project_inventory_caps_pages_at_two_hundred() {
        let db = Storage::memory().await.unwrap();
        db.create_session("bulk", "Bulk", Some("/work/alpha")).await.unwrap();
        sqlx::query(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i + 1 FROM n WHERE i < 201)
             INSERT INTO session_documents (session_id, slug, body, created_at, updated_at)
             SELECT 'bulk', 'doc-' || i, 'text', 'now', 'now' FROM n",
        ).execute(db.pool()).await.unwrap();
        let first = project_documents(&db, "alpha", None, Some(u32::MAX)).await.unwrap();
        assert_eq!((first.total, first.items.len()), (201, 200));
        let second = project_documents(&db, "alpha", first.next.as_ref(), Some(u32::MAX)).await.unwrap();
        assert_eq!((second.total, second.items.len()), (201, 1));
        assert_eq!(second.next, None);
    }

    #[tokio::test]
    async fn named_document_save_preserves_an_equal_stamp_and_size_edit() {
        let bridge = SignalingBridge::new();
        let db = Storage::memory().await.unwrap();
        bridge.set_storage(db.clone()).await;
        let session = "sample";
        db.create_session(session, "test", None).await.unwrap();
        db.write_session_document(session, "draft", "seen", None, Some("writer")).await.unwrap();
        let opened = read_document(&bridge, session, "draft").await.unwrap().unwrap();
        // Simulate a second write within the very same millisecond.
        sqlx::query("UPDATE session_documents SET body = 'next' WHERE id = ?")
            .bind(opened.id).execute(db.pool()).await.unwrap();
        let current = bridge.session_doc_list(session).await.unwrap().pop().unwrap();
        assert_eq!((current.id, current.updated_at, current.bytes),
            (opened.id, opened.updated_at.clone(), opened.body.len() as i64));
        let base = (opened.id, opened.updated_at.clone(), opened.body);
        let kept = bridge.save_custom_from(session, "draft", "mine", Some(base)).await.unwrap();
        assert_eq!(kept, Some(("draft@1".into(), Some("writer".into()), opened.updated_at)));
        assert_eq!(read_document(&bridge, session, "draft@1").await.unwrap().unwrap().body, "next");
        assert_eq!(read_document(&bridge, session, "draft").await.unwrap().unwrap().body, "mine");
    }

    #[tokio::test]
    async fn delete_command_uses_the_row_opened_before_confirmation() {
        let bridge = SignalingBridge::new();
        let db = Storage::memory().await.unwrap();
        bridge.set_storage(db.clone()).await;
        let session = "sample";
        db.create_session(session, "test", None).await.unwrap();
        db.upsert_session_document(session, "note", "first", None).await.unwrap();
        let first = read_document(&bridge, session, "note").await.unwrap().unwrap();
        let opened = (first.id, first.updated_at, first.body);
        let mut events = bridge.subscribe();
        assert!(delete_document(&bridge, session, "note", opened.clone()).await.unwrap());
        assert!(events.try_recv().is_ok());
        assert!(!delete_document(&bridge, session, "note", opened.clone()).await.unwrap());
        db.upsert_session_document(session, "note", "second", None).await.unwrap();
        let err = delete_document(&bridge, session, "note", opened).await.unwrap_err();
        assert!(err.to_string().contains("Reopen"));
        assert!(events.try_recv().is_err());
        assert_eq!(read_document(&bridge, session, "note").await.unwrap().unwrap().body, "second");
    }

    #[tokio::test]
    async fn session_doc_search_empty_when_storage_absent() {
        let bridge = SignalingBridge::new();
        let res = bridge.session_doc_search("sx", None, None).await.unwrap();
        assert!(res.is_empty());
    }

    #[test]
    fn parse_diff_lines_classifies_each_kind() {
        let diff = "\
diff --git a/foo b/foo
index 0000..1111 100644
--- a/foo
+++ b/foo
@@ -1,2 +1,2 @@
 context line
-removed line
+added line";
        let lines = parse_diff_lines(diff);
        let kinds: Vec<&str> = lines.iter().map(|l| l.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["file", "file", "file", "file", "hunk", "context", "remove", "add"]
        );
    }

    #[test]
    fn parse_diff_lines_handles_file_rename_markers() {
        let diff = "\
diff --git a/old b/new
similarity index 100%
rename from old
rename to new";
        let lines = parse_diff_lines(diff);
        assert!(lines.iter().all(|l| l.kind == "file"));
    }

    #[test]
    fn parse_diff_lines_empty_input_returns_empty() {
        assert!(parse_diff_lines("").is_empty());
    }

    /// **The pre-flight has to carry the model's OWN gateway and credential**,
    /// or it tests something other than the model under test.
    ///
    /// This became load-bearing with rc3 D9. `probe_model` used to fork: a
    /// `native` model was pinged over HTTP through the loop's own machinery, and
    /// only a CLI model reached `claude -p`. The fork is gone, so this one
    /// command is now the only runtime check any saved model gets — including
    /// the two rows that carried `native = 1` because of their gateway, which
    /// nothing distinguishes any more. If the env did not follow the config,
    /// every model would test green against whatever ambient auth the host has
    /// and fail at spawn instead, which is the exact failure a pre-flight exists
    /// to prevent.
    ///
    /// Asserts on the built `Command` rather than running it: the subprocess is
    /// the part that needs a real `claude` and a real network, and the part
    /// worth pinning is what it would be handed.
    #[test]
    fn the_preflight_command_carries_the_models_own_gateway_and_credential() {
        let cfg = AgentConfig {
            agent_name: "hands".into(),
            provider: "deepseek".into(),
            model_name: "deepseek-v4-pro".into(),
            base_url: Some("https://api.deepseek.com/anthropic".into()),
            auth_token: Some("ds-token".into()),
            updated_at: String::new(),
            context_window: Some(1_000_000),
            cli_settings: None,
            claude_config_dir: None,
            runtime: String::new(),
        };
        let cmd = headless_claude_cmd(&cfg, "ping");
        let env: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
            })
            .collect();

        assert_eq!(env.get("ANTHROPIC_MODEL").map(String::as_str), Some("deepseek-v4-pro"));
        assert_eq!(env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str), Some("ds-token"));
        // The registry window rides along exactly as live spawn passes it, so
        // the probe and the agent see the same window for a non-Claude id.
        assert_eq!(
            env.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").map(String::as_str),
            Some("1000000")
        );
        // Routed through the same `proxied_base_url` the live spawn uses, so
        // the probe meets the gateway the same way the agent will. The
        // proxy is not running under test, which is exactly the fall-through
        // that function documents — so the raw base_url is what lands.
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://api.deepseek.com/anthropic")
        );
    }

    /// A row with no window, or a zero, hands the probe's CLI nothing — the
    /// same rule as live spawn, so the probe never reports a window the agent
    /// would not get.
    #[test]
    fn the_preflight_sets_no_max_context_env_without_a_window() {
        for window in [None, Some(0)] {
            let cfg = AgentConfig {
                agent_name: "hands".into(),
                provider: "OpenRouter".into(),
                model_name: "xiaomi/mimo-v2.6-pro".into(),
                base_url: Some("https://openrouter.ai/api".into()),
                auth_token: Some("or-token".into()),
                updated_at: String::new(),
                context_window: window,
                cli_settings: None,
                claude_config_dir: None,
                runtime: String::new(),
            };
            let cmd = headless_claude_cmd(&cfg, "ping");
            let set = cmd
                .as_std()
                .get_envs()
                .any(|(k, _)| k.to_string_lossy() == "CLAUDE_CODE_MAX_CONTEXT_TOKENS");
            assert!(!set, "{window:?} must not reach the CLI");
        }
    }

    /// 0090: the pre-flight runs in the model row's own config dir — so Test
    /// connection on a `· acct 2` row checks THAT account's login, not the
    /// default dir's — and the inherited auth variables are removed before
    /// the row's own token is set, which therefore survives (the ordering pin
    /// the live-spawn test makes for `build_command`).
    #[test]
    fn the_preflight_runs_in_the_models_config_dir() {
        let cfg = AgentConfig {
            agent_name: "model-probe".into(),
            provider: "anthropic".into(),
            model_name: "claude-fable-5-1".into(),
            base_url: None,
            auth_token: None,
            updated_at: String::new(),
            context_window: None,
            cli_settings: None,
            claude_config_dir: Some("/Users/me/.claude-acct-2".into()),
            runtime: String::new(),
        };
        let cmd = headless_claude_cmd(&cfg, "ping");
        let argv: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(argv.windows(2).any(|w| w[0] == "--tools" && w[1].is_empty()), "no built-in tool: {argv:?}");
        let ops: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let last_of = |name: &str| ops.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        assert_eq!(last_of("CLAUDE_CONFIG_DIR"), Some(Some("/Users/me/.claude-acct-2".into())));
        // `Command`'s env is a map, so the dir's own removal is replaced by the
        // set above; every other name in the list stays a removal.
        for name in crate::agents::spawn::AUTH_ENV_SCRUB.iter().filter(|n| **n != "CLAUDE_CONFIG_DIR") {
            assert!(
                ops.iter().any(|(k, v)| k == name && v.is_none()),
                "{name} must be removed: {ops:?}"
            );
        }
        assert_eq!(last_of("ANTHROPIC_AUTH_TOKEN"), Some(None), "no token was invented");

        let mut gateway = cfg;
        gateway.auth_token = Some("ds-token".into());
        gateway.base_url = Some("https://api.deepseek.com/anthropic".into());
        let cmd = headless_claude_cmd(&gateway, "ping");
        let last = cmd
            .as_std()
            .get_envs()
            .filter(|(k, _)| k.to_string_lossy() == "ANTHROPIC_AUTH_TOKEN")
            .last()
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        assert_eq!(last.as_deref(), Some("ds-token"), "the row's token survives the scrub");
    }

    /// The other half: a model with no explicit credential must NOT have one
    /// invented for it. `ANTHROPIC_AUTH_TOKEN` unset is what lets a first-party
    /// Anthropic model fall through to claude-code's ambient auth — the case
    /// every seeded model row is in.
    #[test]
    fn the_preflight_sets_no_token_when_the_model_carries_none() {
        // A whitespace-only token is deliberately NOT in this list: the filter is
        // `!is_empty()`, so `"   "` IS passed and the gateway answers 401 — a
        // legible failure, and not one this test claims otherwise about.
        for token in [None, Some("")] {
            let cfg = AgentConfig {
                agent_name: "hands".into(),
                provider: "anthropic".into(),
                model_name: "claude-opus-5".into(),
                base_url: None,
                auth_token: token.map(str::to_string),
                updated_at: String::new(),
                context_window: None,
                cli_settings: None,
                claude_config_dir: None,
                runtime: String::new(),
            };
            let cmd = headless_claude_cmd(&cfg, "ping");
            let names: Vec<String> = cmd
                .as_std()
                .get_envs()
                .filter(|(_, v)| v.is_some())
                .map(|(k, _)| k.to_string_lossy().into_owned())
                .collect();
            assert!(
                !names.iter().any(|n| n == "ANTHROPIC_AUTH_TOKEN"),
                "an empty token was passed through as a credential: {names:?}"
            );
            assert!(
                !names.iter().any(|n| n == "ANTHROPIC_BASE_URL"),
                "a model with no gateway was given one: {names:?}"
            );
        }
    }

    #[test]
    fn parse_diff_lines_distinguishes_minus_minus_minus_from_remove() {
        // `--- a/file` is a file header, not a remove line.
        let diff = "--- a/file\n-removed";
        let lines = parse_diff_lines(diff);
        assert_eq!(lines[0].kind, "file");
        assert_eq!(lines[1].kind, "remove");
    }

    #[test]
    fn untracked_diff_includes_new_files_and_respects_gitignore() {
        use std::fs;
        use std::process::Command;
        let dir = std::env::temp_dir()
            .join(format!("bothq_untracked_diff_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .expect("git available")
        };
        assert!(git(&["init"]).status.success());
        // `.gitignore` is read from the working tree — no commit needed.
        fs::write(dir.join(".gitignore"), "secret.txt\n").unwrap();
        fs::write(dir.join("new.txt"), "BRAND_NEW_LINE\n").unwrap();
        fs::write(dir.join("secret.txt"), "SHOULD_NOT_APPEAR\n").unwrap();

        let out = untracked_diff(&dir);
        let _ = fs::remove_dir_all(&dir);

        assert!(out.contains("new.txt"), "new file path missing:\n{out}");
        assert!(
            out.contains("BRAND_NEW_LINE"),
            "new file content missing:\n{out}"
        );
        assert!(
            !out.contains("SHOULD_NOT_APPEAR"),
            "gitignored file leaked into the diff:\n{out}"
        );
    }

    /// Scratch dir for the synthetic-diff tests — no git repo needed, the
    /// synthesizer reads the filesystem directly.
    fn synth_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bothq_synth_diff_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn synthetic_diff_text_file_matches_git_shape() {
        let dir = synth_dir("text");
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let out = synthetic_new_file_diff(&dir, "a.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            out,
            "diff --git a/a.txt b/a.txt\nnew file mode 100644\n\
             --- /dev/null\n+++ b/a.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n"
        );
    }

    #[test]
    fn synthetic_diff_single_line_hunk_omits_count() {
        let dir = synth_dir("single");
        std::fs::write(dir.join("a.txt"), "only\n").unwrap();
        let out = synthetic_new_file_diff(&dir, "a.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.contains("@@ -0,0 +1 @@\n+only\n"), "got:\n{out}");
    }

    #[test]
    fn synthetic_diff_marks_missing_trailing_newline() {
        let dir = synth_dir("nonl");
        std::fs::write(dir.join("a.txt"), "no newline").unwrap();
        let out = synthetic_new_file_diff(&dir, "a.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.ends_with("+no newline\n\\ No newline at end of file\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn synthetic_diff_binary_file_has_no_content() {
        let dir = synth_dir("bin");
        std::fs::write(dir.join("b.bin"), b"\x00\x01\x02SECRET").unwrap();
        let out = synthetic_new_file_diff(&dir, "b.bin");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.contains("Binary files /dev/null and b/b.bin differ"),
            "got:\n{out}"
        );
        assert!(!out.contains("SECRET"), "binary bytes leaked:\n{out}");
        assert!(!out.contains("@@"), "binary diff must have no hunk:\n{out}");
    }

    #[test]
    fn synthetic_diff_empty_file_is_headers_only() {
        let dir = synth_dir("empty");
        std::fs::write(dir.join("e.txt"), "").unwrap();
        let out = synthetic_new_file_diff(&dir, "e.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            out,
            "diff --git a/e.txt b/e.txt\nnew file mode 100644\n"
        );
    }

    #[test]
    fn synthetic_diff_missing_file_yields_nothing() {
        let dir = synth_dir("missing");
        let out = synthetic_new_file_diff(&dir, "ghost.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn synthetic_diff_executable_gets_755_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = synth_dir("exec");
        let p = dir.join("run.sh");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = synthetic_new_file_diff(&dir, "run.sh");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.contains("new file mode 100755"), "got:\n{out}");
    }
}
