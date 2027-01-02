//! Context Library commands. Wrap the bridge's CL helpers so the frontend
//! Context-Library tab + plugin manager + audit views all hit one surface.

use crate::core::AppState as CoreAppState;
use crate::signaling::SignalingBridge;
use crate::storage::{ClFolder, ClIndexEntry, Project, RetrievalStats, Storage};
use crate::tauri_cmd::error::AppError;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use tauri::Emitter;

/// Set the description (and optionally tags) on a CL index entry. Used by
/// the ContextLibrary UI's inline edit flow. Underlying call is the same
/// idempotent `upsert_cl_index` the backfill scan uses, so calling on an
/// entry that doesn't exist yet is fine — it creates the row.
#[tauri::command]
#[specta::specta]
pub async fn cl_set_description(
    storage: tauri::State<'_, Arc<Storage>>,
    project: String,
    file_path: String,
    description: String,
    tags: Option<String>,
) -> Result<(), AppError> {
    storage
        .upsert_cl_index(&project, &file_path, &description, tags.as_deref())
        .await?;
    Ok(())
}

/// Flip a CL file's agent visibility (user-only ↔ agent-visible). DB-only —
/// no disk change, so the fs watcher can't announce it; emit `cl:changed`
/// ourselves for UI freshness. Errors when the row doesn't exist (the toggle
/// only renders on indexed files).
#[tauri::command]
#[specta::specta]
pub async fn cl_set_agent_visibility(
    app: tauri::AppHandle,
    storage: tauri::State<'_, Arc<Storage>>,
    project: String,
    file_path: String,
    visible: bool,
) -> Result<(), AppError> {
    let flipped = storage
        .set_cl_agent_visibility(&project, &file_path, visible)
        .await?;
    if !flipped {
        return Err(AppError::NotFound(format!(
            "no CL index row for {project}/{file_path}"
        )));
    }
    emit_cl_changed(&app, Some(&project));
    Ok(())
}

/// Project as exposed to the frontend. Drives the project-filter dropdown
/// in ContextLibrary and (eventually) the New-Session repo picker.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ProjectView {
    pub name: String,
    pub display_name: String,
    pub working_repo_path: Option<String>,
    pub description: Option<String>,
    /// Custom CL root. NULL/None = default convention
    /// `<data_dir>/projects/<name>/`. Lets the folder-view show whether a
    /// project was registered at an arbitrary on-disk location.
    pub cl_path: Option<String>,
    pub registered: bool,
    pub driver_session_id: Option<String>,
    pub driver_worked: bool,
}

impl From<Project> for ProjectView {
    fn from(p: Project) -> Self {
        Self {
            name: p.name,
            display_name: p.display_name,
            working_repo_path: p.working_repo_path,
            description: p.description,
            cl_path: p.cl_path,
            registered: p.registered,
            driver_session_id: p.driver_session_id,
            driver_worked: p.driver_worked,
        }
    }
}

#[tauri::command]
#[specta::specta]
pub async fn list_projects(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Vec<ProjectView>, AppError> {
    let rows = storage.list_projects().await?;
    Ok(rows.into_iter().map(ProjectView::from).collect())
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ClIndexEntryView {
    pub id: i64,
    pub project_id: String,
    pub file_path: String,
    pub description: String,
    pub tags: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub agent_visible: bool,
    /// The RESOLVED on-disk location (project root + file_path), mirroring the
    /// MCP tool's field: consumers must never construct a path from
    /// `project_id` + `file_path` themselves — root-level `_globals` files live
    /// directly under the library root, so the naive join does not exist.
    /// `None` when the project root cannot be resolved.
    pub abs_path: Option<String>,
}

impl From<ClIndexEntry> for ClIndexEntryView {
    fn from(e: ClIndexEntry) -> Self {
        Self {
            id: e.id,
            project_id: e.project_id,
            file_path: e.file_path,
            description: e.description,
            tags: e.tags,
            created_at: e.created_at,
            updated_at: e.updated_at,
            agent_visible: e.agent_visible,
            // Resolved by the command, which holds the bridge; a bare row
            // conversion cannot know the project root.
            abs_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ClFolderView {
    pub id: i64,
    pub project_id: String,
    pub folder_path: String,
    pub description: String,
    pub tags: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ClFolder> for ClFolderView {
    fn from(f: ClFolder) -> Self {
        Self {
            id: f.id,
            project_id: f.project_id,
            folder_path: f.folder_path,
            description: f.description,
            tags: f.tags,
            created_at: f.created_at,
            updated_at: f.updated_at,
        }
    }
}

/// Aggregated `cl_retrieve` telemetry for the Context Library measurement card
/// (Stage 4b). Mirrors [`crate::storage::RetrievalStats`]; the ratios are the
/// "is the CL helping" signals — avg tokens/session is the tokens-per-task
/// proxy, stale-hit + empty-return rates should trend toward 0.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct RetrievalStatsView {
    pub event_count: i64,
    pub distinct_sessions: i64,
    pub total_tokens: i64,
    pub total_atoms: i64,
    pub stale_hits: i64,
    pub empty_returns: i64,
    pub avg_tokens_per_event: f64,
    pub avg_tokens_per_session: f64,
    pub stale_hit_rate: f64,
    pub empty_return_rate: f64,
}

impl From<RetrievalStats> for RetrievalStatsView {
    fn from(s: RetrievalStats) -> Self {
        Self {
            event_count: s.event_count,
            distinct_sessions: s.distinct_sessions,
            total_tokens: s.total_tokens,
            total_atoms: s.total_atoms,
            stale_hits: s.stale_hits,
            empty_returns: s.empty_returns,
            avg_tokens_per_event: s.avg_tokens_per_event,
            avg_tokens_per_session: s.avg_tokens_per_session,
            stale_hit_rate: s.stale_hit_rate,
            empty_return_rate: s.empty_return_rate,
        }
    }
}

/// Read-side telemetry for the Library measurement card. `project` scopes to one
/// CL project (None = all); `since` is an RFC3339 lower bound on `created_at`
/// (None = all time).
#[tauri::command]
#[specta::specta]
pub async fn cl_retrieval_stats(
    storage: tauri::State<'_, Arc<Storage>>,
    project: Option<String>,
    since: Option<String>,
) -> Result<RetrievalStatsView, AppError> {
    let stats = storage
        .retrieval_stats(project.as_deref(), since.as_deref())
        .await?;
    Ok(stats.into())
}

#[tauri::command]
#[specta::specta]
pub async fn cl_index_search(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: Option<String>,
    query: Option<String>,
) -> Result<Vec<ClIndexEntryView>, AppError> {
    let rows = bridge
        .cl_index_search(project.as_deref(), query.as_deref())
        .await?;
    // Resolve each row's on-disk location the way the agent-side MCP tool does
    // (`jsonrpc.rs` cl_index_search): per-project root, joined with file_path.
    let mut roots: std::collections::HashMap<String, Option<std::path::PathBuf>> =
        std::collections::HashMap::new();
    let mut views = Vec::with_capacity(rows.len());
    for r in rows {
        if !roots.contains_key(&r.project_id) {
            let root = bridge.cl_project_root(&r.project_id).await;
            roots.insert(r.project_id.clone(), root);
        }
        let abs_path = roots
            .get(&r.project_id)
            .and_then(|root| root.as_ref())
            .map(|root| root.join(&r.file_path).display().to_string());
        let mut view: ClIndexEntryView = r.into();
        view.abs_path = abs_path;
        views.push(view);
    }
    Ok(views)
}

#[tauri::command]
#[specta::specta]
pub async fn cl_folder_search(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: Option<String>,
    query: Option<String>,
) -> Result<Vec<ClFolderView>, AppError> {
    let rows = bridge
        .cl_folder_search(project.as_deref(), query.as_deref())
        .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ClRescanReportView {
    pub added: Vec<String>,
    pub touched: Vec<String>,
    pub orphaned: Vec<String>,
}

#[tauri::command]
#[specta::specta]
pub async fn cl_rescan(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
) -> Result<ClRescanReportView, AppError> {
    let report = bridge.cl_rescan(&project).await?;
    Ok(ClRescanReportView {
        added: report.added,
        touched: report.touched,
        orphaned: report.orphaned,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ClFileContentView {
    pub project: String,
    pub file_path: String,
    pub content: String,
    /// Byte size of the file as it lives on disk. The `content` field is
    /// the full text — included as a sanity check for the frontend.
    pub size_bytes: u64,
    /// True when the file was truncated because it exceeded the read cap.
    /// Frontend can show a "showing first 1 MB" notice and offer to open
    /// in $EDITOR (deferred).
    pub truncated: bool,
    /// True when the on-disk bytes were NOT valid UTF-8, so `content` is a
    /// lossy decode (`from_utf8_lossy` had to allocate replacement chars).
    /// The editor must refuse to save such a file — writing the lossy
    /// content back would corrupt the original bytes.
    pub binary: bool,
}

/// Resolve `file_path` inside an already-canonicalized project root. Rejects
/// path traversal (the resolved file must stay within the root) and
/// non-regular files. Shared by [`cl_read_file`] + [`cl_write_file`] so both
/// honor the exact same guard. Returns the canonicalized absolute path.
fn resolve_existing_cl_file(
    project_root_real: &std::path::Path,
    file_path: &str,
) -> Result<std::path::PathBuf, AppError> {
    let candidate_real = project_root_real
        .join(file_path)
        .canonicalize()
        .map_err(|e| AppError::NotFound(format!("file '{file_path}' not found: {e}")))?;
    if !candidate_real.starts_with(project_root_real) {
        return Err(AppError::Internal(
            "path traversal rejected — file resolves outside project root".into(),
        ));
    }
    let meta = std::fs::metadata(&candidate_real)
        .map_err(|e| AppError::Internal(format!("metadata: {e}")))?;
    if !meta.is_file() {
        return Err(AppError::Internal("not a regular file".into()));
    }
    Ok(candidate_real)
}

/// Resolve an existing path (file OR directory) inside the canonicalized root.
/// Used by rename-source + delete, which operate on both files and folders.
fn resolve_within_root(
    project_root_real: &std::path::Path,
    rel_path: &str,
) -> Result<std::path::PathBuf, AppError> {
    let real = project_root_real
        .join(rel_path)
        .canonicalize()
        .map_err(|e| AppError::NotFound(format!("path '{rel_path}' not found: {e}")))?;
    if !real.starts_with(project_root_real) {
        return Err(AppError::Internal(
            "path traversal rejected — resolves outside project root".into(),
        ));
    }
    Ok(real)
}

/// Resolve a NOT-yet-existing path for create / mkdir / rename-destination: the
/// PARENT directory must already exist inside the root and the leaf must not
/// exist yet. Traversal is guarded via the canonicalized parent (the leaf can't
/// be canonicalized since it doesn't exist).
fn resolve_new_cl_path(
    project_root_real: &std::path::Path,
    rel_path: &str,
) -> Result<std::path::PathBuf, AppError> {
    let joined = project_root_real.join(rel_path);
    let parent = joined
        .parent()
        .ok_or_else(|| AppError::Internal("invalid path: no parent".into()))?;
    let file_name = joined
        .file_name()
        .ok_or_else(|| AppError::Internal("invalid path: no final segment".into()))?;
    let parent_real = parent
        .canonicalize()
        .map_err(|e| AppError::NotFound(format!("parent directory not found: {e}")))?;
    if !parent_real.starts_with(project_root_real) {
        return Err(AppError::Internal(
            "path traversal rejected — resolves outside project root".into(),
        ));
    }
    let target = parent_real.join(file_name);
    if target.exists() {
        return Err(AppError::Internal(format!("'{rel_path}' already exists")));
    }
    Ok(target)
}

/// Read a single CL file's contents, resolved as
/// `<data_dir>/projects/<project>/<file_path>`. Hard cap on read size so a
/// very large file can't pin the IPC. Path-traversal guarded by
/// canonicalizing both the project root and the resolved file and
/// rejecting any read that escapes.
#[tauri::command]
#[specta::specta]
pub async fn cl_read_file(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    file_path: String,
) -> Result<ClFileContentView, AppError> {
    cl_read_file_inner(&bridge, project, file_path).await
}

/// Shared logic behind the `cl_read_file` command and the plugin proxy's
/// `cl_read_file` catalog arm (tauri_cmd/plugin_api.rs).
pub(crate) async fn cl_read_file_inner(
    bridge: &SignalingBridge,
    project: String,
    file_path: String,
) -> Result<ClFileContentView, AppError> {
    const MAX_READ_BYTES: u64 = 1_048_576; // 1 MB

    // Resolve via the bridge helper so `_globals` maps to data_dir and
    // projects with a custom `cl_path` row are honored. Falls back to
    // `<data_dir>/projects/<name>` for the common case.
    let project_root = bridge
        .cl_project_root(&project)
        .await
        .ok_or_else(|| AppError::Internal("bridge data_dir not configured".into()))?;

    // Path resolution (canonicalize + traversal guard) and the read are blocking
    // syscalls — run them on a blocking thread so they don't stall an async
    // worker. `project`/`file_path` are cloned for the closure since the result
    // view needs them afterward.
    let project_label = project.clone();
    let fp = file_path.clone();
    let (content, size_bytes, truncated, binary) =
        tokio::task::spawn_blocking(move || -> Result<(String, u64, bool, bool), AppError> {
            // Canonicalize the project root first. If it doesn't exist (typo or
            // project removed), refuse rather than letting a relative file path
            // escape the data_dir.
            let project_root_real = project_root.canonicalize().map_err(|e| {
                AppError::NotFound(format!("project '{project_label}' not found: {e}"))
            })?;
            let candidate_real = resolve_existing_cl_file(&project_root_real, &fp)?;
            let size_bytes = std::fs::metadata(&candidate_real)
                .map_err(|e| AppError::Internal(format!("metadata: {e}")))?
                .len();
            let (content, truncated, binary) = if size_bytes > MAX_READ_BYTES {
                use std::io::Read;
                let mut buf = vec![0u8; MAX_READ_BYTES as usize];
                let mut f = std::fs::File::open(&candidate_real)
                    .map_err(|e| AppError::Internal(format!("open: {e}")))?;
                let n = f
                    .read(&mut buf)
                    .map_err(|e| AppError::Internal(format!("read: {e}")))?;
                buf.truncate(n);
                let cow = String::from_utf8_lossy(&buf);
                let binary = matches!(cow, std::borrow::Cow::Owned(_));
                (cow.into_owned(), true, binary)
            } else {
                let bytes = std::fs::read(&candidate_real)
                    .map_err(|e| AppError::Internal(format!("read: {e}")))?;
                let cow = String::from_utf8_lossy(&bytes);
                let binary = matches!(cow, std::borrow::Cow::Owned(_));
                (cow.into_owned(), false, binary)
            };
            Ok((content, size_bytes, truncated, binary))
        })
        .await
        .map_err(|e| AppError::Internal(format!("cl_read_file task panicked: {e}")))??;

    Ok(ClFileContentView {
        project,
        file_path,
        content,
        size_bytes,
        truncated,
        binary,
    })
}

/// Overwrite an existing CL file's contents, resolved exactly like
/// [`cl_read_file`] (same `cl_project_root` + path-traversal guard via
/// [`resolve_existing_cl_file`]). Edits existing regular files only —
/// creating new files / directories are separate commands. `content` is
/// written as UTF-8 bytes; the editor is responsible for not saving a file
/// it flagged `binary` or `truncated` (either would lose data).
#[tauri::command]
#[specta::specta]
pub async fn cl_write_file(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    file_path: String,
    content: String,
) -> Result<(), AppError> {
    cl_write_file_inner(Arc::clone(bridge.inner()), project, file_path, content).await
}

async fn cl_write_file_inner(
    bridge: Arc<SignalingBridge>,
    project: String,
    file_path: String,
    content: String,
) -> Result<(), AppError> {
    let project_root = bridge
        .cl_project_root(&project)
        .await
        .ok_or_else(|| AppError::Internal("bridge data_dir not configured".into()))?;
    let writer = bridge.clone();
    let saved_project = project.clone();
    let saved_file_path = file_path.clone();
    tokio::task::spawn_blocking(move || {
        let project_root_real = project_root
            .canonicalize()
            .map_err(|e| AppError::NotFound(format!("project '{project}' not found: {e}")))?;
        let candidate_real = resolve_existing_cl_file(&project_root_real, &file_path)?;
        // Atomic (a sibling temp in the SAME directory, then a rename — a
        // crash mid-write can't leave the file half-written), under the
        // library lock, and snapshotted as the user's own edit (feedback #65):
        // before, a save waited for the next agent write to sweep it into
        // that agent's snapshot, and could land between an agent's snapshot
        // and its write.
        writer
            .cl_save_user_edit_blocking(&candidate_real, &content)
            .map_err(|e| AppError::Internal(format!("saving '{file_path}': {e}")))?;
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("cl_write_file task panicked: {e}")))??;
    bridge.cl_rescan_patiently(&saved_project).await.map_err(|e| AppError::Internal(format!(
        "written but NOT indexed: '{saved_file_path}' was saved. Indexing failed: {e}. Run cl_rescan for project {saved_project:?}; do not repeat the save to repair the index."
    )))?;
    Ok(())
}

/// Upsert a folder's description + tags (`cl_folders`). Used by the Context
/// Library folder-view editor. Routes through the bridge helper so the project
/// row is ensured to exist first (same path as the agent-facing
/// `cl_register_folder_description` MCP tool). `folder_path = ""` is the
/// project-root folder's description.
#[tauri::command]
#[specta::specta]
pub async fn cl_set_folder_description(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    folder_path: String,
    description: String,
    tags: Option<String>,
) -> Result<(), AppError> {
    bridge
        .cl_register_folder_description(&project, &folder_path, &description, tags.as_deref())
        .await?;
    Ok(())
}

/// Delete a folder's description row. The folder itself stays in the tree
/// (it's still on disk); only the CL annotation is removed.
#[tauri::command]
#[specta::specta]
pub async fn cl_delete_folder_description(
    storage: tauri::State<'_, Arc<Storage>>,
    project: String,
    folder_path: String,
) -> Result<(), AppError> {
    storage
        .delete_folder_description(&project, &folder_path)
        .await?;
    Ok(())
}

/// Register a project, or update an existing one. Used by the Context Library
/// to promote an arbitrary on-disk folder to a project (`cl_path` = that
/// folder) and to edit an existing project's working-repo from the folder-view.
/// `upsert_project` COALESCEs `None` fields, so passing only the values you
/// want to change preserves the rest. When `cl_path` is supplied it must point
/// at a real directory (guards against registering a typo'd path).
#[tauri::command]
#[specta::specta]
pub async fn cl_register_project(
    storage: tauri::State<'_, Arc<Storage>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    app: tauri::AppHandle,
    name: String,
    display_name: Option<String>,
    working_repo_path: Option<String>,
    cl_path: Option<String>,
    description: Option<String>,
) -> Result<(), AppError> {
    // Same name guard create/rename use — this is also a frontend entry point
    // (Promote-to-project, Advanced index-a-folder), so the backend must reject
    // reserved / malformed names rather than trusting the UI. Safe on the
    // working-repo-edit path too: an already-registered name is already valid.
    validate_project_name(&name)?;
    if let Some(p) = cl_path.as_deref() {
        if !p.is_empty() {
            let real = std::path::Path::new(p)
                .canonicalize()
                .map_err(|e| AppError::NotFound(format!("cl_path '{p}' not found: {e}")))?;
            if !real.is_dir() {
                return Err(AppError::Internal(format!(
                    "cl_path '{p}' is not a directory"
                )));
            }
        }
    }
    let display = display_name.unwrap_or_else(|| name.clone());
    let _guard = core.project_driver_gate.lock().await;
    storage
        .upsert_project(
            &name,
            &display,
            working_repo_path.as_deref(),
            description.as_deref(),
            cl_path.as_deref(),
        )
        .await?;
    storage.mark_project_registered(&name).await?;
    core.reconcile_project_drivers_locked().await;
    emit_project_and_cl_changed(&app, &name);
    Ok(())
}

/// Soft-unregister a project: clears `cl_path` + `working_repo_path` but KEEPS
/// the row and all child CL rows (index, folders, reads). The project stops
/// being a usable session target; its descriptions survive for re-registration.
#[tauri::command]
#[specta::specta]
pub async fn cl_unregister_project(
    storage: tauri::State<'_, Arc<Storage>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    app: tauri::AppHandle,
    name: String,
) -> Result<(), AppError> {
    let _guard = core.project_driver_gate.lock().await;
    storage.unregister_project(&name).await?;
    core.reconcile_project_drivers_locked().await;
    emit_project_and_cl_changed(&app, &name);
    Ok(())
}

/// Emit both the project-registry nudge (`list_projects`) and the CL-tree nudge
/// (`cl_index_search`/`cl_folder_search`). A DB-only project mutation fires no
/// filesystem-watcher event, so create/delete/rename emit `cl:changed`
/// themselves or the tree would stay stale until the next disk touch.
pub(crate) fn emit_project_and_cl_changed(app: &tauri::AppHandle, project: &str) {
    use crate::tauri_events::types::PROJECT_CHANGED;
    let _ = app.emit(PROJECT_CHANGED, ());
    emit_cl_changed(app, Some(project));
}

pub(crate) fn emit_project_driver_changed(app: &tauri::AppHandle) {
    use crate::tauri_events::types::{PROJECT_CHANGED, SESSION_LIST_CHANGED};
    let _ = app.emit(PROJECT_CHANGED, ());
    let _ = app.emit(SESSION_LIST_CHANGED, ());
}

fn emit_cl_changed(app: &tauri::AppHandle, project: Option<&str>) {
    use crate::tauri_events::types::ClChangedEvent;
    let _ = app.emit(
        ClChangedEvent::EVENT_NAME,
        ClChangedEvent {
            project: project.map(str::to_string),
        },
    );
}

/// Validate a user-supplied project name. Mirrors the guards in the frontend
/// "Register as project" path (ContextLibrary.tsx) so both entry points reject
/// the same reserved / malformed names. `_globals` + `projects` are reserved
/// (the CL root layout owns them); names can't contain a path separator or
/// start with `.` (would collide with hidden-file handling).
fn validate_project_name(name: &str) -> Result<(), AppError> {
    let n = name.trim();
    if n.is_empty() {
        return Err(AppError::Validation("project name is required".into()));
    }
    if n == Project::GLOBALS || n == "projects" {
        return Err(AppError::Validation(format!("'{n}' is a reserved name")));
    }
    if n.contains('/') || n.contains('\\') || n.starts_with('.') {
        return Err(AppError::Validation(format!("'{n}' is not a valid project name")));
    }
    Ok(())
}

/// Create a NEW Context Library project at the default managed location
/// (`<data_dir>/library/projects/<name>/`). Unlike [`cl_register_project`] this
/// NEVER sets `cl_path` and NEVER indexes an external folder — it makes the
/// convention dir, seeds starter `conventions.md` + `notes.md` +
/// `decisions.md` (each only if absent), and
/// rescans just that dir. `working_repo_path` only binds the repo sessions run
/// in; it is NOT scanned. This is the common "add a project" flow.
#[tauri::command]
#[specta::specta]
pub async fn cl_create_project(
    storage: tauri::State<'_, Arc<Storage>>,
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    app: tauri::AppHandle,
    name: String,
    working_repo_path: Option<String>,
    description: Option<String>,
) -> Result<(), AppError> {
    let name = name.trim().to_string();
    let _guard = core.project_driver_gate.lock().await;
    let created = create_project(&storage, &bridge, &name, working_repo_path.as_deref(), description.as_deref()).await;
    core.reconcile_project_drivers_locked().await;
    created?;
    emit_project_and_cl_changed(&app, &name);
    Ok(())
}

/// What [`cl_create_project`] does, without the window: for whoever else
/// registers a project (a delegated controller, `app_control` action
/// `native`, operation `project_register`). `name` is taken as it is given.
pub(crate) async fn create_project(
    storage: &Storage,
    bridge: &SignalingBridge,
    name: &str,
    working_repo_path: Option<&str>,
    description: Option<&str>,
) -> Result<(), AppError> {
    let name = name.to_string();
    validate_project_name(&name)?;
    // Row first so the cl_index FK (project_id -> projects.name) holds when the
    // rescan inserts the seeded files. cl_path stays NULL => convention root.
    // The row is CLAIMED, never upserted: of two registrations of one name
    // exactly one makes it, and the other leaves its repository as it is
    // (a check for absence followed by an upsert let the later one overwrite
    // the earlier one's binding — EYES-2 cb696892).
    let working = working_repo_path.filter(|s| !s.trim().is_empty());
    if !storage.claim_project(&name, working, description).await? {
        return Err(AppError::Validation(format!(
            "a project named '{name}' already exists"
        )));
    }
    seed_project(bridge, &name).await
}

/// The library folder of a project that has its row: made, seeded with the
/// starter files that are not there yet, and scanned. Safe to run again: it
/// is how a registration that broke off after its row is finished.
pub(crate) async fn seed_project(bridge: &SignalingBridge, name: &str) -> Result<(), AppError> {
    let name = name.to_string();
    let root = bridge
        .cl_project_root(&name)
        .await
        .ok_or_else(|| AppError::Internal("bridge data_dir not configured".into()))?;
    // Create the managed dir + seed starters on a blocking thread — fs syscalls
    // belong off the async runtime, like every other cl.rs file op. Seeds are
    // best-effort: a failed write is logged, not fatal (the project row + dir
    // already exist), so the user gets a signal instead of a silent empty project.
    let seed_name = name.clone();
    tokio::task::spawn_blocking(move || seed_project_starters(&root, &seed_name))
        .await
        .map_err(|e| AppError::Internal(format!("seed project task panicked: {e}")))??;

    bridge.cl_rescan(&name).await?;
    Ok(())
}

/// The starter files a NEW managed project is born with. Split from
/// [`cl_create_project`] so a unit test can pin the set — the command itself
/// takes `tauri::State` and is unreachable from tests.
fn seed_project_starters(root: &std::path::Path, seed_name: &str) -> Result<(), AppError> {
    {
        std::fs::create_dir_all(root)
            .map_err(|e| AppError::Internal(format!("create project dir: {e}")))?;
        // Structured stubs (1.0.1): headings prompt useful filling — agents
        // and the user both orient faster from a section skeleton than from a
        // one-line "edit me". decisions.md joins the seed because the agent
        // prompts name it as a conventional per-project file; without a seed,
        // fresh installs are told about a file that doesn't exist.
        let conventions = root.join("conventions.md");
        if !conventions.exists() {
            if let Err(e) = std::fs::write(
                &conventions,
                format!(
                    "# {seed_name} — conventions\n\n\
                     ## Repo & stack\n\n_(Where the code lives, language, framework.)_\n\n\
                     ## Commands & gates\n\n_(Build, test, lint — what must pass before a commit.)_\n\n\
                     ## House rules\n\n_(Commit style, branch naming, anything agents must follow.)_\n"
                ),
            ) {
                tracing::warn!(?e, project = %seed_name, "failed to seed conventions.md");
            }
        }
        let notes = root.join("notes.md");
        if !notes.exists() {
            if let Err(e) = std::fs::write(
                &notes,
                format!(
                    "# {seed_name} — notes\n\n\
                     ## Gotchas\n\n_(Non-obvious behavior that costs time to rediscover.)_\n\n\
                     ## Where things live\n\n_(Feature → the 2-3 files that implement it.)_\n"
                ),
            ) {
                tracing::warn!(?e, project = %seed_name, "failed to seed notes.md");
            }
        }
        let decisions = root.join("decisions.md");
        if !decisions.exists() {
            if let Err(e) = std::fs::write(
                &decisions,
                format!(
                    "# {seed_name} — decisions log\n\n\
                     _(Append-only: date + what was decided + why. Never rewrite history.)_\n"
                ),
            ) {
                tracing::warn!(?e, project = %seed_name, "failed to seed decisions.md");
            }
        }
        Ok(())
    }
}

/// Hard-delete a project: purges the `projects` row + all child CL rows
/// (`cl_index`/`cl_folders`/`cl_reads` cascade). When `delete_cl_dir` is set AND
/// the project uses the default managed location (no custom `cl_path`), its
/// on-disk dir under `library/projects/` is removed too. A custom `cl_path`
/// (an external folder / repo) is NEVER touched — the flag is ignored for it.
#[tauri::command]
#[specta::specta]
pub async fn cl_delete_project(
    storage: tauri::State<'_, Arc<Storage>>,
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    app: tauri::AppHandle,
    name: String,
    delete_cl_dir: bool,
) -> Result<(), AppError> {
    if name == Project::GLOBALS || name == "projects" {
        return Err(AppError::Validation(format!("'{name}' cannot be deleted")));
    }
    let _guard = core.project_driver_gate.lock().await;
    let Some(proj) = storage.get_project(&name).await? else {
        return Ok(()); // already gone — idempotent
    };
    let driver = storage.current_project_driver(&name).await?;
    refuse_while_sessions_run(&bridge, &name, "deleted", driver.as_deref()).await?;

    let deleted = delete_project_after_guard(&storage, &bridge, &proj, delete_cl_dir, async {
        if let Some(driver) = &driver {
            core.close_driver_for_project_removal(driver).await?;
        }
        Ok(())
    }).await;
    core.reconcile_project_drivers_locked().await;
    deleted?;
    emit_project_and_cl_changed(&app, &name);
    Ok(())
}

async fn delete_project_after_guard(
    storage: &Storage, bridge: &SignalingBridge, project: &Project, delete_cl_dir: bool,
    close_driver: impl std::future::Future<Output = anyhow::Result<()>>,
) -> Result<(), AppError> {
    // Keep the registry and CL intact if the Driver cannot be stopped.
    close_driver.await?;
    let managed = project.cl_path.as_deref().unwrap_or("").trim().is_empty();
    if delete_cl_dir && managed {
        if let Some(root) = bridge.cl_project_root(&project.name).await {
            tokio::task::spawn_blocking(move || {
                if root.is_dir() {
                    let _ = std::fs::remove_dir_all(&root);
                }
            }).await.map_err(|error| AppError::Internal(format!("delete project dir task panicked: {error}")))?;
        }
    }
    storage.delete_project(&project.name).await?;
    Ok(())
}

/// Rename a project: repoint the row + all child CL rows from `name` to
/// `new_name`, and (for a managed default-convention project) rename its on-disk
/// dir `library/projects/<name>/` -> `<new_name>/`. A custom `cl_path` keeps
/// pointing at the same external folder (only the project identifier changes).
#[tauri::command]
#[specta::specta]
pub async fn cl_rename_project(
    storage: tauri::State<'_, Arc<Storage>>,
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    core: tauri::State<'_, Arc<CoreAppState>>,
    app: tauri::AppHandle,
    name: String,
    new_name: String,
) -> Result<(), AppError> {
    let new_name = new_name.trim().to_string();
    if name == Project::GLOBALS || name == "projects" {
        return Err(AppError::Validation(format!("'{name}' cannot be renamed")));
    }
    validate_project_name(&new_name)?;
    if new_name == name {
        return Ok(());
    }
    let _guard = core.project_driver_gate.lock().await;
    let Some(proj) = storage.get_project(&name).await? else {
        return Err(AppError::NotFound(format!("project '{name}' not found")));
    };
    if storage.get_project(&new_name).await?.is_some() {
        return Err(AppError::Validation(format!(
            "a project named '{new_name}' already exists"
        )));
    }
    let driver = storage.current_project_driver(&name).await?;
    refuse_while_sessions_run(&bridge, &name, "renamed", driver.as_deref()).await?;
    let lifecycle = driver.as_deref().map(|id| core.lifecycle_lock(id));
    let driver_guard = match &lifecycle {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    let restart = match driver.as_deref() {
        Some(id) => core.quiesce_driver_for_rename(id).await?,
        None => false,
    };
    let renamed = rename_project_storage(&storage, &bridge, &proj, &new_name).await;
    if let Some(id) = &driver {
        if restart || bridge.project_for_session(id).await.is_some() {
            let project = if renamed.is_ok() { &new_name } else { &name };
            bridge.register_session(id.clone(), Some(project.clone())).await;
        }
    }
    drop(driver_guard);
    if let Some(id) = driver.filter(|_| restart) {
        let core = Arc::clone(core.inner());
        tokio::spawn(async move {
            if let Err(error) = core.ensure_project_driver_started_quietly(&id).await {
                tracing::warn!(%error, session_id = %id, "restarting a renamed project Driver failed");
            }
        });
    }
    renamed?;
    core.reconcile_project_drivers_locked().await;
    if proj.driver_session_id.is_some() {
        emit_project_driver_changed(&app);
        emit_cl_changed(&app, Some(&new_name));
    } else {
        emit_project_and_cl_changed(&app, &new_name);
    }
    Ok(())
}

async fn rename_project_storage(
    storage: &Storage, bridge: &SignalingBridge, proj: &Project, new_name: &str,
) -> Result<(), AppError> {
    let name = &proj.name;
    // Managed dir move (default convention only). Done BEFORE the DB repoint so
    // a disk failure aborts without leaving the row pointing at a missing dir;
    // on a later DB failure we roll the dir back.
    let managed = proj.cl_path.as_deref().unwrap_or("").trim().is_empty();
    let mut moved: Option<(std::path::PathBuf, std::path::PathBuf)> = None;
    if managed {
        let old_root = bridge.cl_project_root(name).await;
        let new_root = bridge.cl_project_root(new_name).await;
        if let (Some(old_root), Some(new_root)) = (old_root, new_root) {
            // Move the managed dir on the blocking pool, BEFORE the DB repoint so
            // a disk failure aborts without leaving the row pointing at a missing
            // dir; on a later DB failure we roll the dir back (also off-runtime).
            let (or, nr) = (old_root.clone(), new_root.clone());
            let did_move = tokio::task::spawn_blocking(move || -> Result<bool, AppError> {
                if or.is_dir() {
                    std::fs::rename(&or, &nr)
                        .map_err(|e| AppError::Internal(format!("rename project dir: {e}")))?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })
            .await
            .map_err(|e| AppError::Internal(format!("rename project dir task panicked: {e}")))??;
            if did_move {
                moved = Some((old_root, new_root));
            }
        }
    }

    if let Err(e) = storage.rename_project(name, new_name, new_name).await {
        if let Some((old_root, new_root)) = moved {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::fs::rename(&new_root, &old_root); // best-effort rollback
            })
            .await;
        }
        return Err(e.into());
    }

    Ok(())
}

/// A project with a live session is neither renamed nor deleted (feedback
/// #49): the session's project binding, its CL root and its working folder
/// would all point at a name that no longer exists, mid-turn. The refusal
/// names the sessions to close first.
async fn refuse_while_sessions_run(bridge: &SignalingBridge, name: &str, verb: &str, driver: Option<&str>) -> Result<(), AppError> {
    let mut live = bridge.live_sessions_of_project(name).await;
    live.retain(|id| Some(id.as_str()) != driver);
    if live.is_empty() {
        return Ok(());
    }
    Err(AppError::Validation(format!(
        "'{name}' cannot be {verb} while {} session{} of it {} open ({}): close {} first",
        live.len(),
        if live.len() == 1 { "" } else { "s" },
        if live.len() == 1 { "is" } else { "are" },
        live.join(", "),
        if live.len() == 1 { "it" } else { "them" },
    )))
}

/// Resolve + canonicalize a project's CL root for the disk-op commands below.
/// The canonicalize is a stat chain, so it runs off the reactor with the rest
/// of each command's disk work (round 10 — it used to run on the 2-worker
/// reactor while only the cheap half was blocking-spawned).
async fn canonical_cl_root(
    bridge: &SignalingBridge,
    project: &str,
) -> Result<std::path::PathBuf, AppError> {
    let root = bridge
        .cl_project_root(project)
        .await
        .ok_or_else(|| AppError::Internal("bridge data_dir not configured".into()))?;
    let project = project.to_string();
    tokio::task::spawn_blocking(move || {
        root.canonicalize()
            .map_err(|e| AppError::NotFound(format!("project '{project}' not found: {e}")))
    })
    .await
    .map_err(|e| AppError::Internal(format!("canonical_cl_root task panicked: {e}")))?
}

/// `_globals` paths that bot-hq itself owns: custom-instructions.md,
/// custom-general-rules.md, and the legacy agents/ subtree (pre-consolidation
/// installs). Session spawn resolves these exact paths, so rename/delete
/// would silently break agent startup — they are read+update only. Mirrors
/// `isInternalGlobalsPath` in frontend contextLibraryShared.tsx (keep in
/// sync); the UI hides the menu items and this is the enforcement behind
/// them. Compares CANONICALIZED paths so case-insensitive filesystems can't
/// sidestep the check.
fn assert_not_protected_globals_path(
    project: &str,
    root_real: &std::path::Path,
    candidate_real: &std::path::Path,
) -> Result<(), AppError> {
    if project != crate::storage::Project::GLOBALS {
        return Ok(());
    }
    let agents = root_real.join("agents");
    let rules = root_real.join("custom-general-rules.md");
    let instructions = root_real.join("custom-instructions.md");
    if candidate_real == rules
        || candidate_real == instructions
        || candidate_real == agents
        || candidate_real.starts_with(&agents)
    {
        return Err(AppError::Validation(
            "protected bot-hq path — custom-instructions.md and \
             custom-general-rules.md can be edited but not renamed, moved, or deleted"
                .into(),
        ));
    }
    Ok(())
}

/// Create a new empty file. Parent dir must exist; the file must not. The
/// frontend follows with `cl_rescan` to index it.
#[tauri::command]
#[specta::specta]
pub async fn cl_create_file(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    file_path: String,
) -> Result<(), AppError> {
    let root = canonical_cl_root(&bridge, &project).await?;
    tokio::task::spawn_blocking(move || {
        let target = resolve_new_cl_path(&root, &file_path)?;
        std::fs::write(&target, b"").map_err(|e| AppError::Internal(format!("create file: {e}")))?;
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("cl_create_file task panicked: {e}")))?
}

/// Create a new directory. Parent dir must exist; the directory must not.
#[tauri::command]
#[specta::specta]
pub async fn cl_mkdir(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    folder_path: String,
) -> Result<(), AppError> {
    let root = canonical_cl_root(&bridge, &project).await?;
    tokio::task::spawn_blocking(move || {
        let target = resolve_new_cl_path(&root, &folder_path)?;
        std::fs::create_dir(&target).map_err(|e| AppError::Internal(format!("mkdir: {e}")))?;
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("cl_mkdir task panicked: {e}")))?
}

/// Rename / move a file or folder within the project's CL root. Source must
/// exist; destination's parent must exist and the destination must not.
#[tauri::command]
#[specta::specta]
pub async fn cl_rename(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    from_path: String,
    to_path: String,
) -> Result<(), AppError> {
    let root = canonical_cl_root(&bridge, &project).await?;
    tokio::task::spawn_blocking(move || {
        let from_real = resolve_within_root(&root, &from_path)?;
        assert_not_protected_globals_path(&project, &root, &from_real)?;
        let to_target = resolve_new_cl_path(&root, &to_path)?;
        // Also guard the destination — renaming INTO agents/ would shadow a
        // bot-hq-owned path.
        assert_not_protected_globals_path(&project, &root, &to_target)?;
        std::fs::rename(&from_real, &to_target)
            .map_err(|e| AppError::Internal(format!("rename: {e}")))?;
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("cl_rename task panicked: {e}")))?
}

/// Delete a file, or a folder and everything under it. Must exist + resolve
/// inside the project root. Destructive — the frontend gates this behind a
/// confirmation dialog. Does NOT reconcile the index itself: the caller must
/// follow with `cl_rescan` to drop the now-orphaned `cl_index`/`cl_folders`
/// rows (the frontend does at ContextLibrary.tsx). A future agent/driver path
/// that deletes without rescanning would leave orphan rows until the next one.
#[tauri::command]
#[specta::specta]
pub async fn cl_delete_path(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    project: String,
    path: String,
) -> Result<(), AppError> {
    let root = canonical_cl_root(&bridge, &project).await?;
    tokio::task::spawn_blocking(move || {
        let target = resolve_within_root(&root, &path)?;
        assert_not_protected_globals_path(&project, &root, &target)?;
        if target.is_dir() {
            std::fs::remove_dir_all(&target)
                .map_err(|e| AppError::Internal(format!("delete folder: {e}")))?;
        } else {
            std::fs::remove_file(&target)
                .map_err(|e| AppError::Internal(format!("delete file: {e}")))?;
        }
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("cl_delete_path task panicked: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_project_name_rejects_reserved_and_malformed() {
        // Valid names pass (and leading/trailing space is trimmed, not rejected).
        assert!(validate_project_name("my-proj").is_ok());
        assert!(validate_project_name("  spaced  ").is_ok());
        // Empty / whitespace-only.
        assert!(validate_project_name("").is_err());
        assert!(validate_project_name("   ").is_err());
        // Reserved (the CL root layout owns these).
        assert!(validate_project_name("_globals").is_err());
        assert!(validate_project_name("projects").is_err());
        // Path separators + hidden-file prefix.
        assert!(validate_project_name("a/b").is_err());
        assert!(validate_project_name("a\\b").is_err());
        assert!(validate_project_name(".hidden").is_err());
    }

    /// Feedback #49: a project with a live session is neither renamed nor
    /// deleted; the refusal names the sessions to close first, and a closed
    /// (unregistered) session frees it.
    #[tokio::test]
    async fn a_project_with_a_live_session_is_not_renamed_or_deleted() {
        let bridge = SignalingBridge::new();
        bridge.register_session("s-aaaa".to_string(), Some("linear-lode".to_string())).await;
        bridge.register_session("s-bbbb".to_string(), Some("linear-lode".to_string())).await;
        bridge.register_session("s-cccc".to_string(), Some("other".to_string())).await;
        let err = refuse_while_sessions_run(&bridge, "linear-lode", "renamed", None).await.unwrap_err();
        assert!(
            err.to_string().ends_with(
                "'linear-lode' cannot be renamed while 2 sessions of it are open (s-aaaa, s-bbbb): close them first"
            ),
            "{err}"
        );
        let err = refuse_while_sessions_run(&bridge, "linear-lode", "deleted", Some("s-bbbb")).await.unwrap_err();
        assert!(err.to_string().contains("(s-aaaa)"), "{err}");
        bridge.unregister_session("s-aaaa").await;
        refuse_while_sessions_run(&bridge, "linear-lode", "renamed", Some("s-bbbb")).await.unwrap();
        let err = refuse_while_sessions_run(&bridge, "linear-lode", "deleted", None).await.unwrap_err();
        assert!(err.to_string().contains("while 1 session of it is open (s-bbbb): close it first"), "{err}");
        bridge.unregister_session("s-bbbb").await;
        refuse_while_sessions_run(&bridge, "linear-lode", "deleted", None).await.unwrap();
        refuse_while_sessions_run(&bridge, "nobody", "renamed", None).await.unwrap();
    }

    #[tokio::test]
    async fn project_delete_keeps_the_folder_and_row_when_the_driver_cannot_stop() {
        let temp = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::with_policy(crate::policy::ViolationsLog::new(temp.path()), temp.path().to_path_buf());
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.upsert_project("alpha", "Alpha", None, None, None).await.unwrap();
        let project = storage.get_project("alpha").await.unwrap().unwrap();
        let folder = bridge.cl_project_root("alpha").await.unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("notes.md");
        std::fs::write(&file, "saved").unwrap();
        let error = delete_project_after_guard(&storage, &bridge, &project, true, async {
            anyhow::bail!("shutdown was unconfirmed")
        }).await.unwrap_err();
        assert!(error.to_string().contains("shutdown was unconfirmed"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved");
        assert!(storage.get_project("alpha").await.unwrap().unwrap().registered);
        delete_project_after_guard(&storage, &bridge, &project, true, async {
            assert!(file.exists(), "the library disappears only after the close succeeds");
            Ok(())
        }).await.unwrap();
        assert!(!folder.exists());
        assert!(storage.get_project("alpha").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cl_index_search_empty_when_bridge_has_no_storage() {
        let bridge = SignalingBridge::new();
        let res = bridge.cl_index_search(None, None).await.unwrap();
        assert!(res.is_empty());
    }

    #[test]
    fn protected_globals_paths_block_rename_and_delete() {
        use std::fs;
        let base = std::env::temp_dir().join(format!("bot-hq-clprot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("agents/brian")).unwrap();
        fs::write(base.join("agents/brian/custom-instruction.md"), b"x").unwrap();
        fs::write(base.join("custom-general-rules.md"), b"x").unwrap();
        fs::write(base.join("custom-instructions.md"), b"x").unwrap();
        fs::write(base.join("scratch.md"), b"x").unwrap();
        fs::create_dir_all(base.join("projects")).unwrap();
        fs::create_dir_all(base.join("notes")).unwrap();
        let root = base.canonicalize().unwrap();

        let check = |rel: &str| {
            let real = resolve_within_root(&root, rel).unwrap();
            assert_not_protected_globals_path("_globals", &root, &real)
        };
        // bot-hq-owned paths are blocked… (agents/ = legacy pre-consolidation
        // installs; still protected so stragglers can't be renamed away)
        assert!(check("agents").is_err());
        assert!(check("agents/brian").is_err());
        assert!(check("agents/brian/custom-instruction.md").is_err());
        assert!(check("custom-general-rules.md").is_err());
        assert!(check("custom-instructions.md").is_err());
        // …loose cross-project content is not.
        assert!(check("scratch.md").is_ok());
        assert!(check("notes").is_ok());

        // The register-from-Global move target (projects/<name>) is allowed…
        let to = resolve_new_cl_path(&root, "projects/notes").unwrap();
        assert!(assert_not_protected_globals_path("_globals", &root, &to).is_ok());
        // …but renaming INTO agents/ is blocked.
        let into = resolve_new_cl_path(&root, "agents/sneaky.md").unwrap();
        assert!(assert_not_protected_globals_path("_globals", &root, &into).is_err());

        // Non-_globals projects never match, even with identical layouts.
        let real = resolve_within_root(&root, "agents").unwrap();
        assert!(assert_not_protected_globals_path("some-project", &root, &real).is_ok());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_existing_cl_file_allows_files_and_blocks_escapes() {
        use std::fs;
        let base = std::env::temp_dir().join(format!("bot-hq-clguard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("a.md"), b"hello").unwrap();
        fs::write(base.join("sub/b.md"), b"world").unwrap();
        // macOS temp_dir is a /var -> /private/var symlink; the guard expects a
        // canonicalized root, so canonicalize here too before comparing.
        let root = base.canonicalize().unwrap();

        assert!(resolve_existing_cl_file(&root, "a.md").is_ok());
        assert!(resolve_existing_cl_file(&root, "sub/b.md").is_ok());
        // a directory is not a regular file
        assert!(resolve_existing_cl_file(&root, "sub").is_err());
        // missing file
        assert!(resolve_existing_cl_file(&root, "nope.md").is_err());
        // `..` escapes the root → traversal rejected
        assert!(resolve_existing_cl_file(&root, "..").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_through_guard_roundtrips_and_blocks_traversal() {
        use std::fs;
        let base = std::env::temp_dir().join(format!("bot-hq-clwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("note.md"), b"old").unwrap();
        let root = base.canonicalize().unwrap();

        // Resolve-then-write is exactly what cl_write_file does after the
        // (untestable here) bridge root lookup.
        let path = resolve_existing_cl_file(&root, "note.md").unwrap();
        fs::write(&path, b"new content").unwrap();
        assert_eq!(fs::read_to_string(root.join("note.md")).unwrap(), "new content");

        // A traversal target never resolves to a writable path.
        assert!(resolve_existing_cl_file(&root, "../escape.md").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn user_cl_save_indexes_an_orphan_and_reports_a_saved_but_unindexed_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library/projects/new-project"); std::fs::create_dir_all(&root).unwrap();
        let file = root.join("notes.md"); std::fs::write(&file, "old").unwrap();
        let bridge = SignalingBridge::new_with(None, Some(tmp.path().into()));
        let storage = Storage::memory().await.unwrap(); bridge.set_storage(storage.clone()).await;
        cl_write_file_inner(bridge.clone(), "new-project".into(), "notes.md".into(), "# User notes\n\nOrchid saved.\n".into()).await.unwrap();
        assert!(storage.get_cl_index("new-project", "notes.md").await.unwrap().is_some());
        sqlx::query("UPDATE cl_index SET updated_at = '2000-01-01T00:00:00Z'").execute(storage.pool()).await.unwrap();
        sqlx::query("CREATE TRIGGER reject_user_index BEFORE UPDATE ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END")
            .execute(storage.pool()).await.unwrap();
        let body = "# Changed user title\n\nKept exactly as typed.\n";
        let error = cl_write_file_inner(bridge, "new-project".into(), "notes.md".into(), body.into()).await.unwrap_err().to_string();
        assert!(error.contains("written but NOT indexed") && error.contains("cl_rescan"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), body);
    }

    #[test]
    fn resolve_within_root_allows_files_and_dirs_blocks_escape() {
        use std::fs;
        let base =
            std::env::temp_dir().join(format!("bot-hq-b3within-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("f.md"), b"x").unwrap();
        let root = base.canonicalize().unwrap();

        assert!(resolve_within_root(&root, "f.md").is_ok());
        assert!(resolve_within_root(&root, "sub").is_ok()); // dirs allowed
        assert!(resolve_within_root(&root, "missing").is_err());
        assert!(resolve_within_root(&root, "..").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_new_cl_path_requires_existing_parent_and_absent_leaf() {
        use std::fs;
        let base =
            std::env::temp_dir().join(format!("bot-hq-b3new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("exists.md"), b"x").unwrap();
        let root = base.canonicalize().unwrap();

        assert!(resolve_new_cl_path(&root, "sub/new.md").is_ok());
        assert!(resolve_new_cl_path(&root, "new-at-root.md").is_ok());
        assert!(resolve_new_cl_path(&root, "exists.md").is_err()); // leaf exists
        assert!(resolve_new_cl_path(&root, "nope/child.md").is_err()); // parent missing
        assert!(resolve_new_cl_path(&root, "../escape.md").is_err()); // traversal

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn create_rename_delete_through_guards() {
        use std::fs;
        let base =
            std::env::temp_dir().join(format!("bot-hq-b3ops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let root = base.canonicalize().unwrap();

        let created = resolve_new_cl_path(&root, "note.md").unwrap();
        fs::write(&created, b"").unwrap();
        assert!(root.join("note.md").is_file());

        let from = resolve_within_root(&root, "note.md").unwrap();
        let to = resolve_new_cl_path(&root, "renamed.md").unwrap();
        fs::rename(&from, &to).unwrap();
        assert!(!root.join("note.md").exists());
        assert!(root.join("renamed.md").is_file());

        let target = resolve_within_root(&root, "renamed.md").unwrap();
        fs::remove_file(&target).unwrap();
        assert!(!root.join("renamed.md").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_new_project_is_born_with_three_structured_starters() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects/demo");
        seed_project_starters(&root, "demo").unwrap();
        for f in ["conventions.md", "notes.md", "decisions.md"] {
            assert!(root.join(f).exists(), "{f} must be seeded");
        }
        // Structure, not just existence — the headings are what prompt
        // useful filling.
        let conv = std::fs::read_to_string(root.join("conventions.md")).unwrap();
        assert!(conv.contains("## Commands & gates"));
        let notes = std::fs::read_to_string(root.join("notes.md")).unwrap();
        assert!(notes.contains("## Where things live"));
        let dec = std::fs::read_to_string(root.join("decisions.md")).unwrap();
        assert!(dec.contains("Append-only"));

        // If-absent: a user's existing file survives a re-seed byte-identical.
        std::fs::write(root.join("notes.md"), "mine").unwrap();
        seed_project_starters(&root, "demo").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("notes.md")).unwrap(),
            "mine",
            "an existing file must never be re-seeded"
        );
    }
}
