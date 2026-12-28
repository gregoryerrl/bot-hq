//! `plugin_invoke_proxy` — the single enforcement + dispatch point for
//! plugin-iframe RPC (plugin runtime v1).
//!
//! Plugin iframes postMessage the host shell (`frontend/src/lib/
//! pluginBridge.ts`), which forwards every call HERE. The frontend's
//! origin/nonce checks are transport hygiene only — this command re-checks
//! (enabled ∧ granted ∧ catalog-listed) in Rust and dispatches through an
//! explicit match, so a compromised or buggy shell listener never exposes
//! the broader Tauri command surface.
//!
//! The args/return contract is JSON-in-a-String on both sides. That keeps
//! the specta/TS surface trivially stable (`(pluginId, command, argsJson?)
//! -> string`) while each catalog arm owns its own arg schema — versioned
//! by `api_version` in the manifest, documented in docs/PLUGINS.md.

use crate::core::AppState as CoreAppState;
use crate::plugins::{catalog, PluginRegistry};
use crate::signaling::SignalingBridge;
use crate::storage::Storage;
use crate::tauri_cmd::error::AppError;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

/// Caps: plugin args are untrusted input arriving through the shell.
const MAX_ARGS_BYTES: usize = 65_536; // 64 KB of JSON args
const MAX_KV_KEY_BYTES: usize = 256;
const MAX_KV_VALUE_BYTES: usize = 262_144; // 256 KB per value
/// `cl_retrieve` budget: same default as the MCP tool, hard-capped so a
/// plugin can't vacuum the whole atom store in one call.
const DEFAULT_RETRIEVE_BUDGET: i64 = 3_000;
const MAX_RETRIEVE_BUDGET: i64 = 20_000;

#[tauri::command]
#[specta::specta]
pub async fn plugin_invoke_proxy(
    storage: tauri::State<'_, Arc<Storage>>,
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    registry: tauri::State<'_, Arc<PluginRegistry>>,
    plugin_id: String,
    command: String,
    args_json: Option<String>,
) -> Result<String, AppError> {
    check_plugin_grant(&registry, &plugin_id, &command)?;
    let args = parse_args(args_json.as_deref())?;
    tracing::debug!(plugin_id = %plugin_id, command = %command, "plugin_invoke_proxy");
    dispatch(&storage, &bridge, Some(&core), &plugin_id, &command, &args).await
}

/// The gate: catalog membership, enabled cache, and the CONSENT-FROZEN
/// grant cache (seeded from the DB-stored manifest the user approved at
/// install/re-approve — never a manifest on disk, so editing a linked
/// repo's manifest.json cannot widen grants without the re-approval flow).
fn check_plugin_grant(
    registry: &PluginRegistry,
    plugin_id: &str,
    command: &str,
) -> Result<(), AppError> {
    if !catalog::is_dispatchable(command) {
        return Err(AppError::Validation(format!(
            "unknown plugin command {command:?} (not in the api_version-1 catalog)"
        )));
    }
    if !registry.is_enabled(plugin_id) {
        return Err(AppError::Validation(format!(
            "plugin {plugin_id:?} is not installed+enabled"
        )));
    }
    // A bundled sub-command (e.g. `plugin_session_send`) is gated by its
    // bundling capability (`plugin_sessions`); every 1:1 command maps to
    // itself, so this is identical to matching `command` for them.
    let required = catalog::required_capability(command);
    match registry.granted_caps_for(plugin_id) {
        Some(caps) if caps.iter().any(|c| c == required) => Ok(()),
        Some(_) => Err(AppError::Validation(format!(
            "capability {required:?} was not granted to plugin {plugin_id:?}"
        ))),
        None => Err(AppError::Validation(format!(
            "plugin {plugin_id:?} has no recorded capability grants"
        ))),
    }
}

/// Parse the JSON args envelope. Absent/empty = `{}`; anything else must be
/// a JSON object within the size cap.
fn parse_args(args_json: Option<&str>) -> Result<Value, AppError> {
    let Some(raw) = args_json else {
        return Ok(Value::Object(Default::default()));
    };
    if raw.len() > MAX_ARGS_BYTES {
        return Err(AppError::Validation(format!(
            "args too large ({} bytes, max {MAX_ARGS_BYTES})",
            raw.len()
        )));
    }
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| AppError::Validation(format!("args must be JSON: {e}")))?;
    match v {
        Value::Object(_) | Value::Null => Ok(v),
        _ => Err(AppError::Validation("args must be a JSON object".into())),
    }
}

fn need_str(args: &Value, key: &str) -> Result<String, AppError> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::Validation(format!("missing required string arg {key:?}")))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// A text argument a PLUGIN supplies for bot-hq to store — a session's first
/// message, a message sent into it. **F10: a plugin's text is not the user
/// typing**, so it is redacted here, at the boundary, before it reaches
/// `core.broadcast` — whose row takes the verbatim door kept for what the user
/// types in the composer (the user's pick `7e3308f1`).
fn plugin_text(args: &Value, key: &str) -> Result<String, AppError> {
    need_str(args, key).map(crate::policy::secret_scan::redact_string)
}

/// [`plugin_text`] for an optional argument (a session title).
fn opt_plugin_text(args: &Value, key: &str) -> Option<String> {
    opt_str(args, key).map(crate::policy::secret_scan::redact_string)
}

fn opt_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|v| v.as_i64())
}

/// How many participants a `plugin_session_create` call asked for.
///
/// `None` = the caller said nothing, so the host's default (one) applies.
///
/// **`participants` is the number, `duo` its legacy alias** (round-2 audit B3).
/// The wire only had `duo: bool`, which cannot express rc3's roster — and
/// `duo:true` seeded EVERY active non-`on_mention` role, so a plugin consented
/// to a pair and got however many roles the user had configured. `duo` is not
/// removed, because dropping a wire key breaks installed plugins; it maps to 2,
/// and `participants` wins when both arrive.
///
/// Clamped here as well as in the seeder: a plugin sending `participants: 500`
/// should not depend on a storage-layer clamp to avoid asking for 500
/// subprocesses, and the two clamps agree because both read the same constant.
fn requested_participants(args: &Value) -> Option<usize> {
    args.get("participants")
        .and_then(Value::as_u64)
        .map(|n| n.clamp(1, crate::storage::MAX_SESSION_PARTICIPANTS as u64) as usize)
        .or_else(|| {
            args.get("duo")
                .and_then(Value::as_bool)
                .map(|d| if d { 2 } else { 1 })
        })
}

fn opt_str_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect()
    })
}

fn to_json<T: Serialize>(value: &T) -> Result<String, AppError> {
    serde_json::to_string(value)
        .map_err(|e| AppError::Internal(format!("serializing plugin result: {e}")))
}

/// Ownership fence for the `plugin_sessions` capability: the session must
/// exist AND carry `created_by_plugin == plugin_id`. Called before any core
/// access in every non-create `plugin_session_*` arm, so a plugin can never
/// send to, read, or close a session it did not create — not the user's own
/// sessions, not another plugin's. Fails CLOSED: an absent session and a
/// session owned by someone else return the SAME error, so a plugin can't
/// probe which session ids exist.
async fn require_owned_session(
    storage: &Storage,
    plugin_id: &str,
    session_id: &str,
) -> Result<(), AppError> {
    let row = storage
        .get_session(session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?;
    match row {
        Some(s) if s.created_by_plugin.as_deref() == Some(plugin_id) => Ok(()),
        _ => Err(AppError::Validation(format!(
            "session {session_id:?} was not created by plugin {plugin_id:?}"
        ))),
    }
}

/// [`require_owned_session`], plus: the session is still OPEN. For the arms
/// that talk to a live session (send, wait). A closed session has no live
/// handle, so the core answered "no live session {id}", which a plugin cannot
/// tell from a transient failure. The Cognotify tutor's reconnect regex looks
/// for "closed" and retried forever (finding `179ed84b`). Reading a closed
/// session's history stays allowed; only these arms refuse it.
async fn require_open_owned_session(
    storage: &Storage,
    plugin_id: &str,
    session_id: &str,
) -> Result<(), AppError> {
    require_owned_session(storage, plugin_id, session_id).await?;
    let closed = storage
        .get_session(session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
        .is_some_and(|s| s.closed_at.is_some());
    if closed {
        return Err(AppError::Validation(format!(
            "session {session_id:?} is closed; start a new session"
        )));
    }
    Ok(())
}

/// What plugins see for a retrieved CL atom. Local (not the storage
/// `RetrievedAtom`) so the plugin contract can't drift when storage grows
/// fields. `stale` is reserved: the storage path always reports `false`
/// (drift-recompute lives in the bridge MCP wrapper, deliberately not
/// invoked here so plugin reads don't pollute agent retrieval telemetry).
#[derive(Debug, Serialize)]
struct PluginAtomView {
    /// Owning project — with the `_globals` union a project query can return
    /// cross-scope atoms; additive field, existing consumers unaffected.
    project: String,
    file_path: String,
    heading_path: String,
    body: String,
    stale: bool,
}

/// Agent-aligned CL index row for plugins — the SAME trimmed shape the
/// agent MCP tool returns (signaling/jsonrpc.rs `cl_index_search`), incl.
/// the `project_id`→`project` rename, so plugin authors and agent docs
/// describe one contract. Deliberately NOT the UI's `ClIndexEntryView`
/// (which carries id/project_id/created_at and may grow fields freely).
#[derive(Debug, Serialize)]
struct PluginClIndexEntryView {
    project: String,
    file_path: String,
    description: String,
    tags: Option<String>,
    updated_at: String,
}

/// Agent-aligned CL folder row for plugins — mirrors the agent MCP
/// `cl_folder_search` trim, same rationale as [`PluginClIndexEntryView`].
#[derive(Debug, Serialize)]
struct PluginClFolderView {
    project: String,
    folder_path: String,
    description: String,
    tags: Option<String>,
    updated_at: String,
}

/// Catalog dispatch. `core` is `Option` ONLY so unit tests can exercise the
/// storage/bridge arms without booting a full `CoreAppState` (which needs a
/// live signaling server); the production shim always passes `Some`.
///
/// It is the `Arc`, not a plain ref, because `close_session` takes
/// `self: &Arc<Self>` — rc3 D15's close epilogue detaches a task that outlives
/// the call. Every arm that only reads gets `&CoreAppState` by deref for free.
pub(crate) async fn dispatch(
    storage: &Storage,
    bridge: &SignalingBridge,
    core: Option<&Arc<CoreAppState>>,
    plugin_id: &str,
    command: &str,
    args: &Value,
) -> Result<String, AppError> {
    match command {
        "list_sessions" => {
            let rows = storage
                .list_active_sessions_with_preview()
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?;
            let out: Vec<crate::tauri_cmd::sessions::SessionInfo> =
                rows.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "get_session" => {
            let session_id = need_str(args, "session_id")?;
            let out: Option<crate::tauri_cmd::sessions::SessionInfo> = storage
                .get_session(&session_id)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?
                .map(Into::into);
            to_json(&out)
        }
        "list_messages" => {
            let session_id = need_str(args, "session_id")?;
            let since_id = opt_i64(args, "since_id");
            let before_id = opt_i64(args, "before_id");
            let limit = opt_i64(args, "limit");
            // Same read shapes as the UI's `get_session_messages` (round 11):
            // `since_id` = the delta since a cursor, else a `limit`-sized tail
            // (`before_id` pages older), else the whole channel — a plugin
            // reading a 3,000-row session no longer has only the last shape.
            let msgs = crate::tauri_cmd::messages::select_messages(
                storage, &session_id, since_id, before_id, limit,
            )
            .await
            .map_err(|e| AppError::DbError(e.to_string()))?;
            let out: Vec<crate::tauri_events::types::AgentMessage> =
                msgs.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "session_doc_search" => {
            let session_id = need_str(args, "session_id")?;
            let query = opt_str(args, "query");
            let phase = opt_str(args, "phase");
            let docs = bridge
                .session_doc_search(&session_id, query.as_deref(), phase.as_deref())
                .await?;
            let out: Vec<crate::tauri_cmd::docs::SessionDocumentView> =
                docs.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "cl_index_search" => {
            let project = opt_str(args, "project");
            let query = opt_str(args, "query");
            // Agent-aligned surface: user-hidden files stay hidden here too.
            let rows = bridge
                .cl_index_search_agent(project.as_deref(), query.as_deref())
                .await?;
            let out: Vec<PluginClIndexEntryView> = rows
                .into_iter()
                .map(|r| PluginClIndexEntryView {
                    project: r.project_id,
                    file_path: r.file_path,
                    description: r.description,
                    tags: r.tags,
                    updated_at: r.updated_at,
                })
                .collect();
            to_json(&out)
        }
        "cl_folder_search" => {
            let project = opt_str(args, "project");
            let query = opt_str(args, "query");
            let rows = bridge
                .cl_folder_search(project.as_deref(), query.as_deref())
                .await?;
            let out: Vec<PluginClFolderView> = rows
                .into_iter()
                .map(|r| PluginClFolderView {
                    project: r.project_id,
                    folder_path: r.folder_path,
                    description: r.description,
                    tags: r.tags,
                    updated_at: r.updated_at,
                })
                .collect();
            to_json(&out)
        }
        "cl_retrieve" => {
            let project = need_str(args, "project")?;
            let query = need_str(args, "query")?;
            let paths = opt_str_vec(args, "paths");
            let budget = opt_i64(args, "budget_tokens")
                .unwrap_or(DEFAULT_RETRIEVE_BUDGET)
                .clamp(1, MAX_RETRIEVE_BUDGET);
            // Plugins get the same `_globals`-union contract as agents. Note:
            // storage-direct, so no bridge stale-flagging here (pre-existing).
            let atoms = storage
                .cl_retrieve(&project, &query, paths.as_deref(), budget, true)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?;
            let out: Vec<PluginAtomView> = atoms
                .into_iter()
                .map(|a| PluginAtomView {
                    project: a.project_id,
                    file_path: a.file_path,
                    heading_path: a.heading_path,
                    body: a.body,
                    stale: a.stale,
                })
                .collect();
            to_json(&out)
        }
        "cl_read_file" => {
            let project = need_str(args, "project")?;
            let file_path = need_str(args, "file_path")?;
            let out = crate::tauri_cmd::cl::cl_read_file_inner(bridge, project, file_path).await?;
            to_json(&out)
        }
        "list_projects" => {
            let rows = storage.list_projects().await?;
            let out: Vec<crate::tauri_cmd::cl::ProjectView> =
                rows.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "compute_apply_diff" => {
            let session_id = need_str(args, "session_id")?;
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for compute_apply_diff".into())
            })?;
            let out = crate::tauri_cmd::docs::compute_apply_diff_inner(core, session_id).await?;
            to_json(&out)
        }
        "spawn_session" => {
            // Session CREATION only — double-consented (install-time grant,
            // checked by check_plugin_grant like every command, PLUS the
            // shell's per-spawn confirm dialog before this call is even
            // made). The arm mints a fresh id; there is no path from here
            // to any existing session.
            let prompt = plugin_text(args, "prompt")?;
            if prompt.trim().is_empty() {
                return Err(AppError::Validation(
                    "spawn_session: prompt must not be empty".into(),
                ));
            }
            let project = opt_str(args, "project");
            if let Some(p) = &project {
                if storage.get_project(p).await?.is_none() {
                    return Err(AppError::Validation(format!(
                        "spawn_session: unknown project {p:?}"
                    )));
                }
            }
            let title = opt_plugin_text(args, "title")
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("{plugin_id} session"));
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for spawn_session".into())
            })?;
            // Same id shape the host UI mints (s-<uuid4 first 8>).
            let id = format!("s-{}", &uuid::Uuid::new_v4().to_string()[..8]);
            let info = crate::tauri_cmd::sessions::dispatch_session_inner(
                core, storage, bridge, id, title, project, None, prompt, None,
            )
            .await?;
            // Narrow contract: the id and nothing else (the session-read
            // commands are separate grants).
            to_json(&serde_json::json!({ "session_id": info.id }))
        }
        // ── plugin_sessions: a plugin creating AND driving its OWN sessions.
        // The create arm stamps ownership; every other arm is gated by
        // `require_owned_session` BEFORE any core access, so a plugin reaches
        // only sessions it created — never the user's own or another plugin's.
        "plugin_session_create" => {
            let first_message = plugin_text(args, "first_message")?;
            if first_message.trim().is_empty() {
                return Err(AppError::Validation(
                    "plugin_session_create: first_message must not be empty".into(),
                ));
            }
            let project = opt_str(args, "project");
            if let Some(p) = &project {
                if storage.get_project(p).await?.is_none() {
                    return Err(AppError::Validation(format!(
                        "plugin_session_create: unknown project {p:?}"
                    )));
                }
            }
            let title = opt_plugin_text(args, "title")
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("{plugin_id} session"));
            // Solo by default — cheap, predictable, and an honest "one agent"
            // consent, since every participant is a claude-code subprocess with
            // its own bill.
            //
            // **`participants` is the number; `duo` is its legacy alias**
            // (round-2 audit B3). The wire only had `duo: bool`, which cannot
            // express rc3's roster: `duo:true` seeded EVERY active
            // non-`on_mention` role, so a plugin consented to two and got
            // however many roles the user happened to have. The seeder is capped
            // now (`MAX_SESSION_PARTICIPANTS`), but a boolean still cannot say
            // "three", so the wire gains a count.
            //
            // `duo` is NOT removed: renaming or dropping a wire key breaks
            // installed plugins, and a plugin that sends `duo:true` still means
            // "more than one". It maps to the roster this host seeds by default
            // for a multi-participant session, and `participants` wins when both
            // are sent.
            let requested = requested_participants(args);
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for plugin_session_create".into())
            })?;
            // Same id shape the host UI mints (s-<uuid4 first 8>).
            let id = format!("s-{}", &uuid::Uuid::new_v4().to_string()[..8]);
            let info = crate::tauri_cmd::sessions::dispatch_session_inner(
                core,
                storage,
                bridge,
                id,
                title,
                project,
                None,
                first_message,
                requested,
            )
            .await?;
            // Stamp ownership immediately — before the plugin learns the id
            // (returned below), so there is no window in which it could name a
            // session it does not yet own.
            storage
                .set_session_created_by(&info.id, plugin_id)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?;
            to_json(&serde_json::json!({ "session_id": info.id }))
        }
        "plugin_session_send" => {
            let session_id = need_str(args, "session_id")?;
            let text = plugin_text(args, "text")?;
            if text.trim().is_empty() {
                return Err(AppError::Validation(
                    "plugin_session_send: text must not be empty".into(),
                ));
            }
            require_open_owned_session(storage, plugin_id, &session_id).await?;
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for plugin_session_send".into())
            })?;
            // A plugin's text, not the user's words (B1d).
            core.broadcast(&session_id, &text, crate::core::Authored::ByPlugin)
                .await
                .map_err(|e| AppError::Internal(format!("plugin_session_send: {e}")))?;
            to_json(&true)
        }
        "plugin_session_wait" => {
            let session_id = need_str(args, "session_id")?;
            let since_id = opt_i64(args, "since_id");
            // Long server-side await is safe over the invoke tier (no bridge
            // timeout); default 25s, hard-clamped so a plugin can't pin a
            // connection open indefinitely.
            let timeout_ms = opt_i64(args, "timeout_ms").unwrap_or(25_000).clamp(100, 60_000) as u64;
            require_open_owned_session(storage, plugin_id, &session_id).await?;
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for plugin_session_wait".into())
            })?;
            let msgs = wait_for_change(
                core,
                &session_id,
                since_id,
                timeout_ms,
            )
            .await
            .map_err(|e| AppError::Internal(format!("plugin_session_wait: {e}")))?;
            let out: Vec<crate::tauri_events::types::AgentMessage> =
                msgs.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "plugin_session_messages" => {
            let session_id = need_str(args, "session_id")?;
            let since_id = opt_i64(args, "since_id");
            let before_id = opt_i64(args, "before_id");
            let limit = opt_i64(args, "limit");
            require_owned_session(storage, plugin_id, &session_id).await?;
            let msgs = crate::tauri_cmd::messages::select_messages(
                storage, &session_id, since_id, before_id, limit,
            )
            .await
            .map_err(|e| AppError::DbError(e.to_string()))?;
            let out: Vec<crate::tauri_events::types::AgentMessage> =
                msgs.into_iter().map(Into::into).collect();
            to_json(&out)
        }
        "plugin_session_close" => {
            let session_id = need_str(args, "session_id")?;
            require_owned_session(storage, plugin_id, &session_id).await?;
            let core = core.ok_or_else(|| {
                AppError::Internal("core state unavailable for plugin_session_close".into())
            })?;
            // Archive (recoverable), never hard-delete.
            core.close_session(&session_id, true, crate::core::close_learnings::ClosePath::User)
                .await
                .map_err(|e| AppError::Internal(format!("plugin_session_close: {e}")))?;
            to_json(&true)
        }
        "plugin_kv_get" => {
            let key = need_str(args, "key")?;
            if key.len() > MAX_KV_KEY_BYTES {
                return Err(AppError::Validation(format!(
                    "kv key too long (max {MAX_KV_KEY_BYTES} bytes)"
                )));
            }
            let out = storage
                .plugin_kv_get(plugin_id, &key)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?;
            to_json(&out)
        }
        "plugin_kv_set" => {
            let key = need_str(args, "key")?;
            let value = need_str(args, "value")?;
            if key.len() > MAX_KV_KEY_BYTES {
                return Err(AppError::Validation(format!(
                    "kv key too long (max {MAX_KV_KEY_BYTES} bytes)"
                )));
            }
            if value.len() > MAX_KV_VALUE_BYTES {
                return Err(AppError::Validation(format!(
                    "kv value too large (max {MAX_KV_VALUE_BYTES} bytes)"
                )));
            }
            storage
                .plugin_kv_set(plugin_id, &key, &value)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?;
            to_json(&true)
        }
        // check_plugin_grant runs first, so reaching here means the catalog
        // lists a command this match doesn't — a bug, not plugin input.
        other => Err(AppError::Internal(format!(
            "catalog command {other:?} has no dispatch arm"
        ))),
    }
}

/// Block until the session has at least one message past `since_id`, or
/// `timeout_ms` elapses (then an empty Vec).
///
/// Lived in the deleted `signaling/external_jsonrpc.rs` until the external driver was
/// removed (demoted to a future plugin). It has exactly one caller — the plugin
/// proxy below — so it moved here rather than to a shared module: its inputs are
/// `CoreAppState`'s storage and bridge, which this file already holds.
///
/// The ordering is the load-bearing part and survives the move intact:
/// subscribe BEFORE the post-subscribe re-check, so an event that fires between
/// the initial query and the subscribe cannot be missed. Broadcast lag is
/// treated as a signal rather than an error, because a dropped event is
/// indistinguishable from one that never fired if the poll is skipped.
/// Block server-side until the session has at least one new message past
/// `since_id`, or `timeout_ms` elapses. On timeout returns an empty Vec.
async fn wait_for_change(
    core: &CoreAppState,
    session_id: &str,
    since_id: Option<i64>,
    timeout_ms: u64,
) -> anyhow::Result<Vec<crate::storage::Message>> {
    // Fast path: storage might already have new messages past since_id.
    let initial = core
        .storage
        .messages_for_session(session_id, since_id)
        .await?;
    if !initial.is_empty() {
        return Ok(initial);
    }
    // Subscribe BEFORE the post-subscribe re-check so we don't miss an event
    // that fires between the initial query and the subscribe call.
    let mut rx = core.bridge.subscribe();
    let recheck = core
        .storage
        .messages_for_session(session_id, since_id)
        .await?;
    if !recheck.is_empty() {
        return Ok(recheck);
    }
    let deadline = tokio::time::sleep(std::time::Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => return Ok(Vec::new()),
            ev = rx.recv() => {
                match ev {
                    Ok(crate::signaling::SignalingEvent::MessagePersisted { session_id: sid, .. }) if sid.as_ref() == session_id => {
                        let msgs = core.storage.messages_for_session(session_id, since_id).await?;
                        if !msgs.is_empty() {
                            return Ok(msgs);
                        }
                    }
                    // Receiver lag (broadcast channel full) is also a possible signal —
                    // poll once to be safe.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let msgs = core.storage.messages_for_session(session_id, since_id).await?;
                        if !msgs.is_empty() {
                            return Ok(msgs);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Ok(Vec::new());
                    }
                    _ => {} // other event types — ignore, keep waiting
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::PluginRegistry;
    use tempfile::TempDir;

    /// **`participants` is the roster size; `duo` is its legacy alias**
    /// (round-2 audit B3).
    ///
    /// The wire had only `duo: bool`, and `true` meant "every active role" — a
    /// plugin consented to a pair and got however many the user had configured.
    /// Both keys stay accepted; a plugin that ships against `duo` keeps working.
    #[test]
    fn the_plugin_wire_reads_a_participant_count() {
        let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        // Silence means silence — the host applies its own default (one), and
        // this must NOT read as a request for one, or a later default change
        // would silently not reach plugins.
        assert_eq!(requested_participants(&v("{}")), None);
        assert_eq!(requested_participants(&v(r#"{"participants":3}"#)), Some(3));
        assert_eq!(requested_participants(&v(r#"{"participants":1}"#)), Some(1));
        // The legacy alias, both ways.
        assert_eq!(requested_participants(&v(r#"{"duo":true}"#)), Some(2));
        assert_eq!(requested_participants(&v(r#"{"duo":false}"#)), Some(1));
        // Explicit beats legacy when a plugin sends both.
        assert_eq!(
            requested_participants(&v(r#"{"participants":4,"duo":true}"#)),
            Some(4)
        );
        // Clamped here, not only in storage: a plugin asking for 500 must not
        // depend on a storage-layer clamp to avoid 500 subprocesses.
        assert_eq!(
            requested_participants(&v(r#"{"participants":500}"#)),
            Some(crate::storage::MAX_SESSION_PARTICIPANTS)
        );
        assert_eq!(requested_participants(&v(r#"{"participants":0}"#)), Some(1));
        // Junk is not a request.
        assert_eq!(requested_participants(&v(r#"{"participants":"two"}"#)), None);
    }

    /// Registry with one plugin granting `caps` (seeded into the
    /// consent-frozen grant cache, the way boot/install do), enabled per
    /// flag.
    fn registry_with(tmp: &TempDir, id: &str, caps: &[&str], enabled: bool) -> PluginRegistry {
        let reg = PluginRegistry::new(tmp.path().to_path_buf());
        reg.set_granted_caps(id, Some(caps.iter().map(|c| c.to_string()).collect()));
        reg.set_enabled(id, enabled);
        reg
    }

    async fn test_bridge(tmp: &TempDir, storage: &Storage) -> Arc<SignalingBridge> {
        let bridge = SignalingBridge::with_policy(
            crate::policy::ViolationsLog::new(tmp.path()),
            tmp.path().to_path_buf(),
        );
        bridge.set_storage(storage.clone()).await;
        bridge
    }

    #[test]
    fn grant_check_rejects_unknown_command_disabled_and_ungranted() {
        let tmp = TempDir::new().unwrap();
        let reg = registry_with(&tmp, "deck", &["list_sessions"], true);

        // Catalog miss — even for an enabled plugin that requested it.
        assert!(check_plugin_grant(&reg, "deck", "create_session").is_err());
        // Granted + enabled + in catalog = ok.
        assert!(check_plugin_grant(&reg, "deck", "list_sessions").is_ok());
        // In catalog but not granted.
        assert!(check_plugin_grant(&reg, "deck", "cl_index_search").is_err());
        // Unknown plugin id.
        assert!(check_plugin_grant(&reg, "ghost", "list_sessions").is_err());

        // Disabled plugin: same manifest, cache off.
        reg.set_enabled("deck", false);
        assert!(check_plugin_grant(&reg, "deck", "list_sessions").is_err());
    }

    /// spawn_session sits behind the SAME Rust gate as every command: in the
    /// catalog, grantable, and refused for plugins that didn't request it or
    /// are disabled — all BEFORE any dialog or dispatch.
    #[test]
    fn grant_check_gates_spawn_session_like_any_command() {
        let tmp = TempDir::new().unwrap();
        let reg = registry_with(&tmp, "deck", &["spawn_session"], true);
        assert!(check_plugin_grant(&reg, "deck", "spawn_session").is_ok());

        let tmp2 = TempDir::new().unwrap();
        let ungranted = registry_with(&tmp2, "deck", &["list_sessions"], true);
        assert!(check_plugin_grant(&ungranted, "deck", "spawn_session").is_err());

        reg.set_enabled("deck", false);
        assert!(check_plugin_grant(&reg, "deck", "spawn_session").is_err());
    }

    #[tokio::test]
    async fn dispatch_spawn_session_validates_args_before_touching_core() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;

        // Missing prompt.
        let err = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "spawn_session",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");

        // Whitespace-only prompt.
        let args = serde_json::json!({ "prompt": "   " });
        let err = dispatch(&storage, &bridge, None, "deck", "spawn_session", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");

        // Unknown project.
        let args = serde_json::json!({ "prompt": "do things", "project": "ghost" });
        let err = dispatch(&storage, &bridge, None, "deck", "spawn_session", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");

        // Valid args but no core (unit-test path) → Internal, proving arg
        // validation happens first and nothing was created.
        let args = serde_json::json!({ "prompt": "do things" });
        let err = dispatch(&storage, &bridge, None, "deck", "spawn_session", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Internal(_)), "got {err:?}");
        assert!(storage.list_active_sessions_with_preview().await.unwrap().is_empty());
    }

    #[test]
    fn parse_args_accepts_object_rejects_rest() {
        assert!(parse_args(None).unwrap().is_object());
        assert!(parse_args(Some(r#"{"a":1}"#)).unwrap().is_object());
        assert!(parse_args(Some("null")).unwrap().is_null());
        assert!(parse_args(Some("[1,2]")).is_err());
        assert!(parse_args(Some("\"str\"")).is_err());
        assert!(parse_args(Some("not json")).is_err());
        let big = format!(r#"{{"k":"{}"}}"#, "x".repeat(MAX_ARGS_BYTES));
        assert!(parse_args(Some(&big)).is_err());
    }

    #[tokio::test]
    async fn dispatch_document_search_keeps_full_rows_and_archives() {
        let tmp = TempDir::new().unwrap();
        let db = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &db).await;
        let session = "sample";
        db.create_session(session, "test", None).await.unwrap();
        let text = "whole document\n".repeat(4096);
        db.upsert_session_document(session, "draft@1", &text, None).await.unwrap();
        db.upsert_session_document(session, "draft", "replacement", None).await.unwrap();
        db.upsert_session_document(session, "plan", "whole plan", Some("plan")).await.unwrap();
        for (query, phase, count) in [
            (None, None, 3), (Some("WHOLE"), None, 2), (None, Some("plan"), 1),
            (Some("replacement"), Some("plan"), 0),
        ] {
            let args = serde_json::json!({"session_id": session, "query": query, "phase": phase});
            let out = dispatch(&db, &bridge, None, "deck", "session_doc_search", &args).await.unwrap();
            let rows = db.session_documents_for(session, query, phase).await.unwrap();
            assert_eq!(rows.len(), count);
            let expected: Vec<_> = rows.iter().map(|d| serde_json::json!({
                "id": d.id, "session_id": session, "slug": d.slug, "body": d.body,
                "created_at": d.created_at, "updated_at": d.updated_at, "phase": d.phase, "kind": d.kind
            })).collect();
            let actual: Vec<Value> = serde_json::from_str(&out).unwrap();
            assert_eq!(actual.len(), count);
            assert!(actual == expected, "plugin fields, text or order changed");
        }
    }

    #[tokio::test]
    async fn dispatch_list_sessions_returns_json_array() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        let out = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "list_sessions",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap();
        assert_eq!(out, "[]");
    }

    #[tokio::test]
    async fn dispatch_kv_roundtrip_is_plugin_namespaced() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        storage.insert_plugin("deck", "D", "0.1", "{}", "/x", None, None, false).await.unwrap();
        storage.insert_plugin("other", "O", "0.1", "{}", "/y", None, None, false).await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;

        let set_args: Value = serde_json::from_str(r#"{"key":"lens","value":"graph"}"#).unwrap();
        dispatch(&storage, &bridge, None, "deck", "plugin_kv_set", &set_args)
            .await
            .unwrap();

        let get_args: Value = serde_json::from_str(r#"{"key":"lens"}"#).unwrap();
        let got = dispatch(&storage, &bridge, None, "deck", "plugin_kv_get", &get_args)
            .await
            .unwrap();
        assert_eq!(got, "\"graph\"");
        // The OTHER plugin sees nothing under the same key — plugin_id is
        // stamped by the proxy, not passed by the plugin.
        let other = dispatch(&storage, &bridge, None, "other", "plugin_kv_get", &get_args)
            .await
            .unwrap();
        assert_eq!(other, "null");
    }

    #[tokio::test]
    async fn dispatch_kv_set_enforces_size_caps() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        storage.insert_plugin("deck", "D", "0.1", "{}", "/x", None, None, false).await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;

        let long_key = "k".repeat(MAX_KV_KEY_BYTES + 1);
        let args = serde_json::json!({ "key": long_key, "value": "v" });
        assert!(dispatch(&storage, &bridge, None, "deck", "plugin_kv_set", &args)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn dispatch_missing_required_arg_is_validation_error() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        let err = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "get_session",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn dispatch_cl_retrieve_empty_store_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        let args = serde_json::json!({ "project": "p", "query": "anything" });
        let out = dispatch(&storage, &bridge, None, "deck", "cl_retrieve", &args)
            .await
            .unwrap();
        assert_eq!(out, "[]");
    }

    /// End to end over the REAL example plugin (`examples/hello-plugin`,
    /// which doubles as the fixture): install through the real install
    /// path, then exercise the gate, the dispatch arms it was granted, and
    /// the serve-layer resolution of its actual bundle files.
    #[tokio::test]
    async fn full_flow_example_plugin_install_then_proxy() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let registry = PluginRegistry::new(tmp.path().to_path_buf());
        let bridge = test_bridge(&tmp, &storage).await;

        let example = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/hello-plugin");
        crate::tauri_cmd::plugins::install_plugin_inner(&storage, &registry, example, false, false)
            .await
            .unwrap();

        // Granted command flows install → gate → dispatch.
        check_plugin_grant(&registry, "hello-plugin", "list_sessions").unwrap();
        let out = dispatch(
            &storage,
            &bridge,
            None,
            "hello-plugin",
            "list_sessions",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap();
        assert_eq!(out, "[]");

        // KV roundtrip under the real granted set.
        let set = serde_json::json!({ "key": "opens", "value": "1" });
        dispatch(&storage, &bridge, None, "hello-plugin", "plugin_kv_set", &set)
            .await
            .unwrap();
        let get = serde_json::json!({ "key": "opens" });
        assert_eq!(
            dispatch(&storage, &bridge, None, "hello-plugin", "plugin_kv_get", &get)
                .await
                .unwrap(),
            "\"1\""
        );

        // Catalog command the manifest did NOT request is refused.
        assert!(check_plugin_grant(&registry, "hello-plugin", "compute_apply_diff").is_err());

        // The serve layer resolves the example's real bundle files through
        // the PRODUCTION path: install seeded the serve-root cache, the
        // handler resolves against it.
        let root = registry.serve_root_for("hello-plugin");
        assert_eq!(
            root.as_deref(),
            Some(registry.data_dir.join("plugins").join("hello-plugin").as_path())
        );
        let (path, mime) = crate::plugins::serve::resolve_with_root(
            root.as_deref(),
            registry.is_enabled("hello-plugin"),
            "hello-plugin",
            "index.html",
        )
        .unwrap();
        assert!(path.is_file());
        assert_eq!(mime, "text/html; charset=utf-8");
        let (_, sdk_mime) = crate::plugins::serve::resolve_with_root(
            root.as_deref(),
            registry.is_enabled("hello-plugin"),
            "hello-plugin",
            "bhq-sdk.js",
        )
        .unwrap();
        assert_eq!(sdk_mime, "text/javascript; charset=utf-8");

        // Install seeded the consent-frozen grant cache too.
        assert!(registry
            .granted_caps_for("hello-plugin")
            .unwrap()
            .contains(&"list_sessions".to_string()));
    }

    /// The plugin CL views must keep the AGENT field names — `project`, not
    /// the storage/UI `project_id`, and no id/created_at. This is the
    /// contract test for the 2026-07-05 breaking alignment (PLUGINS.md).
    #[test]
    fn plugin_cl_views_use_agent_aligned_field_names() {
        let entry = serde_json::to_value(PluginClIndexEntryView {
            project: "p".into(),
            file_path: "notes.md".into(),
            description: "d".into(),
            tags: None,
            updated_at: "t".into(),
        })
        .unwrap();
        // serde_json's default Map is a BTreeMap → keys arrive sorted.
        let keys: Vec<&str> = entry.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        assert_eq!(keys, ["description", "file_path", "project", "tags", "updated_at"]);
        assert!(entry.get("project_id").is_none());
        assert!(entry.get("id").is_none());
        assert!(entry.get("created_at").is_none());

        let folder = serde_json::to_value(PluginClFolderView {
            project: "p".into(),
            folder_path: "plans".into(),
            description: "d".into(),
            tags: None,
            updated_at: "t".into(),
        })
        .unwrap();
        assert!(folder.get("project").is_some());
        assert!(folder.get("folder_path").is_some());
        assert!(folder.get("project_id").is_none());
        assert!(folder.get("id").is_none());
    }

    #[tokio::test]
    async fn dispatch_cl_index_search_via_bridge_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        let out = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "cl_index_search",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap();
        assert_eq!(out, "[]");
    }

    /// The bundled `plugin_sessions` grant gates all five `plugin_session_*`
    /// sub-commands; a plugin without it can dispatch none of them; and the
    /// raw host-like names stay non-dispatchable even for a bundle holder.
    #[test]
    fn grant_check_gates_plugin_sessions_bundle() {
        let tmp = TempDir::new().unwrap();
        let reg = registry_with(&tmp, "deck", &["plugin_sessions"], true);
        for sub in [
            "plugin_session_create",
            "plugin_session_send",
            "plugin_session_wait",
            "plugin_session_messages",
            "plugin_session_close",
        ] {
            assert!(check_plugin_grant(&reg, "deck", sub).is_ok(), "{sub} should pass");
        }
        // Raw host-like names never dispatch, even with the bundle granted.
        for raw in ["close_session", "broadcast_message", "create_session"] {
            assert!(check_plugin_grant(&reg, "deck", raw).is_err(), "{raw} must be refused");
        }
        // A plugin without the grant can dispatch none of the sub-commands.
        let tmp2 = TempDir::new().unwrap();
        let ungranted = registry_with(&tmp2, "deck", &["list_sessions"], true);
        assert!(check_plugin_grant(&ungranted, "deck", "plugin_session_send").is_err());
        assert!(check_plugin_grant(&ungranted, "deck", "plugin_session_create").is_err());
    }

    /// Ownership fence: a plugin may act only on sessions IT created. Foreign
    /// and absent sessions fail identically (no existence leak).
    #[tokio::test]
    async fn require_owned_session_fences_by_creator_plugin() {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s-owned", "t", None).await.unwrap();
        storage.set_session_created_by("s-owned", "deck").await.unwrap();
        storage.create_session("s-user", "t", None).await.unwrap(); // no plugin owner

        assert!(require_owned_session(&storage, "deck", "s-owned").await.is_ok());
        // Another plugin cannot claim it.
        assert!(require_owned_session(&storage, "other", "s-owned").await.is_err());
        // The user's own session is owned by no plugin.
        assert!(require_owned_session(&storage, "deck", "s-user").await.is_err());
        // Absent session — same closed failure.
        assert!(require_owned_session(&storage, "deck", "s-ghost").await.is_err());
    }

    /// Every non-create `plugin_session_*` arm checks ownership BEFORE it needs
    /// core: a foreign session fails Validation (fence) even with core absent;
    /// an owned session reaches the core requirement (Internal), proving the
    /// fence ran first. `messages` needs no core, so an owned read succeeds.
    /// Finding `179ed84b`: a send to, or a wait on, a session the plugin owns
    /// but that is CLOSED fails with a Validation error that says "closed" —
    /// before any core access — instead of the core's "no live session {id}",
    /// which the Cognotify tutor's reconnect regex cannot recognise and so
    /// retried forever. Reading the closed session's history still works.
    #[tokio::test]
    async fn a_closed_plugin_session_says_closed_to_send_and_wait() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        storage.create_session("s-done", "t", None).await.unwrap();
        storage.set_session_created_by("s-done", "deck").await.unwrap();
        storage.close_session("s-done", false).await.unwrap();
        for (cmd, args) in [
            ("plugin_session_send", serde_json::json!({"session_id":"s-done","text":"hi"})),
            ("plugin_session_wait", serde_json::json!({"session_id":"s-done"})),
        ] {
            let err = dispatch(&storage, &bridge, None, "deck", cmd, &args).await.unwrap_err();
            assert!(
                matches!(&err, AppError::Validation(m) if m.contains("closed")),
                "{cmd}: got {err:?}"
            );
        }
        let read = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "plugin_session_messages",
            &serde_json::json!({"session_id":"s-done"}),
        )
        .await;
        assert!(read.is_ok(), "history stays readable: {read:?}");
    }

    #[tokio::test]
    async fn plugin_session_arms_fence_ownership_before_core() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;
        storage.create_session("s-owned", "t", None).await.unwrap();
        storage.set_session_created_by("s-owned", "deck").await.unwrap();
        storage.create_session("s-foreign", "t", None).await.unwrap();
        storage.set_session_created_by("s-foreign", "other").await.unwrap();

        // Foreign session → Validation (fence); core=None never consulted.
        for (cmd, args) in [
            ("plugin_session_send", serde_json::json!({"session_id":"s-foreign","text":"hi"})),
            ("plugin_session_wait", serde_json::json!({"session_id":"s-foreign"})),
            ("plugin_session_messages", serde_json::json!({"session_id":"s-foreign"})),
            ("plugin_session_close", serde_json::json!({"session_id":"s-foreign"})),
        ] {
            let err = dispatch(&storage, &bridge, None, "deck", cmd, &args).await.unwrap_err();
            assert!(matches!(err, AppError::Validation(_)), "{cmd} foreign: got {err:?}");
        }

        // Owned session: fence passes, arm reaches the core requirement →
        // Internal on the unit-test path, proving ownership was checked first.
        for (cmd, args) in [
            ("plugin_session_send", serde_json::json!({"session_id":"s-owned","text":"hi"})),
            ("plugin_session_wait", serde_json::json!({"session_id":"s-owned"})),
            ("plugin_session_close", serde_json::json!({"session_id":"s-owned"})),
        ] {
            let err = dispatch(&storage, &bridge, None, "deck", cmd, &args).await.unwrap_err();
            assert!(matches!(err, AppError::Internal(_)), "{cmd} owned: got {err:?}");
        }
        // messages() reads storage, not core — an owned read returns empty.
        let out = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "plugin_session_messages",
            &serde_json::json!({"session_id":"s-owned"}),
        )
        .await
        .unwrap();
        assert_eq!(out, "[]");
    }

    /// create validates first_message + project before core, and mints nothing
    /// on the unit-test (core=None) path.
    #[tokio::test]
    async fn plugin_session_create_validates_before_core() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::memory().await.unwrap();
        let bridge = test_bridge(&tmp, &storage).await;

        // Missing first_message.
        let err = dispatch(
            &storage,
            &bridge,
            None,
            "deck",
            "plugin_session_create",
            &Value::Object(Default::default()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");
        // Whitespace-only first_message.
        let args = serde_json::json!({ "first_message": "   " });
        let err = dispatch(&storage, &bridge, None, "deck", "plugin_session_create", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");
        // Unknown project.
        let args = serde_json::json!({ "first_message": "hi", "project": "ghost" });
        let err = dispatch(&storage, &bridge, None, "deck", "plugin_session_create", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "got {err:?}");
        // Valid args but no core → Internal, and nothing was created.
        let args = serde_json::json!({ "first_message": "hi" });
        let err = dispatch(&storage, &bridge, None, "deck", "plugin_session_create", &args)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Internal(_)), "got {err:?}");
        assert!(storage.list_active_sessions_with_preview().await.unwrap().is_empty());
    }

    /// F10 (plan C4f): the text a plugin hands bot-hq to store is redacted at
    /// the boundary — a plugin is not the user typing, and its text reaches the
    /// same `core.broadcast` door as the composer.
    #[test]
    fn plugin_text_is_redacted_at_the_boundary() {
        let token = format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF");
        // B4: an assignment canary too, found by its key alone.
        let canary = crate::policy::secret_scan::CANARY_ASSIGNMENT;
        let args = serde_json::json!({ "text": format!("deploy with {token} {canary}"), "title": format!("{token} run {canary}") });
        assert_eq!(
            plugin_text(&args, "text").unwrap(),
            format!("deploy with [redacted: a GitHub access token] {}", crate::policy::secret_scan::CANARY_REDACTED)
        );
        assert_eq!(
            opt_plugin_text(&args, "title").as_deref(),
            Some(format!("[redacted: a GitHub access token] run {}", crate::policy::secret_scan::CANARY_REDACTED).as_str())
        );
        assert!(plugin_text(&args, "missing").is_err());
        assert_eq!(opt_plugin_text(&args, "missing"), None);
    }

    /// The wire half of the above: every plugin arm that stores text reads it
    /// through the redacting helpers — a raw `need_str` / `opt_str` for these
    /// keys would hand `core.broadcast` or `dispatch_session_inner` the
    /// plugin's text unredacted (neither arm can run in a test: both need the
    /// core state).
    #[test]
    fn every_plugin_arm_that_stores_text_reads_it_redacted() {
        let src = include_str!("plugin_api.rs");
        let prod = &src[..src.find("\n#[cfg(test)]\nmod tests").expect("the test module")];
        for raw in [
            r#"need_str(args, "prompt")"#,
            r#"need_str(args, "first_message")"#,
            r#"need_str(args, "text")"#,
            r#"opt_str(args, "title")"#,
        ] {
            assert!(!prod.contains(raw), "a plugin's text is read raw: {raw}");
        }
        for (redacted, times) in [
            (r#"plugin_text(args, "prompt")"#, 1),
            (r#"plugin_text(args, "first_message")"#, 1),
            (r#"plugin_text(args, "text")"#, 1),
            (r#"opt_plugin_text(args, "title")"#, 2),
        ] {
            assert_eq!(prod.matches(redacted).count(), times, "{redacted}");
        }
    }
}
