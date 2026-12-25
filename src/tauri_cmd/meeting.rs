//! Session meeting commands (the voice meeting, slice 1).
//!
//! Thin wrappers over `meeting::MeetingRegistry` (the per-session serialized
//! owner) and `AppState::set_work_hold`, which writes the hold to disk before
//! it tells the activity tracker and the ring.

use crate::core::AppState as CoreAppState;
use crate::meeting::HoldView;
use crate::tauri_cmd::error::AppError;
use serde::Serialize;
use specta::Type;
use std::sync::Arc;

/// What the session view needs to draw the hold banner.
#[derive(Debug, Clone, Serialize, Type)]
pub struct MeetingHoldView {
    pub hold: HoldView,
    /// Participants still finishing a turn: a hold is "requested" until this
    /// empties, then "held".
    pub busy: Vec<String>,
    /// An approved gated command is still running (a hold cannot stop it).
    pub running_gate: bool,
    /// Set on a change the live session did not acknowledge in time: the
    /// hold state applies regardless (the tracker is authoritative), but a
    /// release's wake may not have arrived.
    pub warning: Option<String>,
}

async fn hold_view(core: &CoreAppState, session_id: &str) -> Result<MeetingHoldView, AppError> {
    let hold = core.meetings.hold_view(session_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))?;
    let busy = core.bridge.busy_participants(session_id).await;
    let running_gate = core.bridge.has_running_gate(session_id);
    Ok(MeetingHoldView { hold, busy, running_gate, warning: None })
}

/// The session's work hold, with what is still in flight.
#[tauri::command]
#[specta::specta]
pub async fn meeting_hold_get(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<MeetingHoldView, AppError> {
    hold_view(&core, &session_id).await
}

/// Hold or resume the session's work. `on = false` is the ONLY release: the
/// Resume work button calls it, and nothing else does.
#[tauri::command]
#[specta::specta]
pub async fn meeting_hold_set(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    on: bool,
) -> Result<MeetingHoldView, AppError> {
    let (_, delivery) = core
        .set_work_hold(&session_id, on)
        .await
        .map_err(|e| AppError::Internal(format!("the work hold could not be saved: {e:#}")))?;
    let mut view = hold_view(&core, &session_id).await?;
    view.warning = delivery_warning(on, delivery);
    Ok(view)
}

/// What the user should know when the live session did not take the change.
fn delivery_warning(on: bool, delivery: crate::signaling::WorkHoldDelivery) -> Option<String> {
    use crate::signaling::WorkHoldDelivery as D;
    match (delivery, on) {
        (D::Delivered | D::NoRing | D::Closed, _) => None,
        (D::TimedOut, false) => Some(
            "Work resumed, but the session did not take the wake in time; send a message to continue.".into(),
        ),
        (D::TimedOut, true) => Some(
            "Hold saved and in force, but the session did not acknowledge it in time.".into(),
        ),
    }
}

/// A Codex model row the meeting's researcher can run on (it needs a signed-in
/// Codex home: realtime voice uses that home's ChatGPT login).
#[derive(Debug, Clone, Serialize, Type)]
pub struct MeetingModelView {
    pub id: String,
    pub display_name: String,
    pub model_name: String,
}

/// The Codex rows with a home, favorites first then by name.
#[tauri::command]
#[specta::specta]
pub async fn meeting_models(core: tauri::State<'_, Arc<CoreAppState>>) -> Result<Vec<MeetingModelView>, AppError> {
    let mut models: Vec<_> = core.storage.list_models().await.map_err(|e| AppError::DbError(format!("{e:#}")))?
        .into_iter()
        .filter(|m| m.runtime() == crate::agents::runtime::Runtime::Codex
            && m.claude_config_dir.as_deref().is_some_and(|d| !d.trim().is_empty()))
        .collect();
    models.sort_by(|a, b| b.favorite.cmp(&a.favorite).then_with(|| a.display_name.cmp(&b.display_name)));
    Ok(models.into_iter().map(|m| MeetingModelView { id: m.id, display_name: m.display_name, model_name: m.model_name }).collect())
}

/// What the dialog paints first: the hold, the live run and the transcript.
#[derive(Debug, Clone, Serialize, Type)]
pub struct MeetingView {
    pub hold: MeetingHoldView,
    pub run_id: Option<u64>,
    pub phase: Option<crate::meeting::runtime::RunPhase>,
    /// The run's epoch: Resume and End-while-paused name the state they saw.
    pub epoch: Option<u64>,
    pub model_id: Option<String>,
    pub transcript: Vec<crate::meeting::store::TranscriptRow>,
    /// The meeting-notes draft waiting for the user's Save (slice 1b G).
    pub notes_draft: Option<crate::meeting::notes::NotesDraft>,
}

#[tauri::command]
#[specta::specta]
pub async fn meeting_get(core: tauri::State<'_, Arc<CoreAppState>>, session_id: String) -> Result<MeetingView, AppError> {
    let hold = hold_view(&core, &session_id).await?;
    let run = core.meetings.run_view(&session_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))?;
    let model_id = match crate::meeting::store::load(core.meetings.data_dir(), &session_id) {
        crate::meeting::store::Loaded::Valid(state) => state.model_id,
        _ => None,
    };
    let (transcript, _) = crate::meeting::store::read_transcript(core.meetings.data_dir(), &session_id, 400)
        .map_err(|e| AppError::Internal(format!("{e:#}")))?;
    let notes_draft = crate::meeting::notes::load_draft(core.meetings.data_dir(), &session_id)
        .map_err(|e| AppError::Internal(format!("{e:#}")))?;
    Ok(MeetingView { hold, run_id: run.map(|r| r.0), phase: run.map(|r| r.1), epoch: run.map(|r| r.2), model_id, transcript, notes_draft })
}

/// The researcher's reach for this session: its repository and its project's
/// Context Library, each refusing credential-class paths (and, for the CL,
/// the files hidden from agents).
async fn tool_context(core: &CoreAppState, app: &tauri::AppHandle, session_id: &str) -> Result<crate::meeting::tools::ToolContext, AppError> {
    use crate::agents::helper_reads::RepoReads;
    use crate::meeting::{github, history, tools, web};
    let session = core.storage.get_session(session_id).await.map_err(|e| AppError::DbError(format!("{e:#}")))?
        .ok_or_else(|| AppError::NotFound(format!("session {session_id}")))?;
    let repo = session.working_repo_path.as_deref()
        .filter(|p| std::path::Path::new(p).is_dir())
        .map(|p| RepoReads::new(std::path::Path::new(p)).map(|r| r.with_exclusion(tools::repo_exclusion())))
        .transpose()
        .map_err(|e| AppError::Internal(format!("the session repository cannot be read: {e:#}")))?;
    let project = core.bridge.project_for_session(session_id).await;
    let cl = match project.clone() {
        Some(project) => {
            let root = core.paths.cl_dir.join("projects").join(&project);
            if root.is_dir() {
                let hidden = core.storage.cl_agent_invisible_paths(&project).await
                    .map_err(|e| AppError::DbError(format!("{e:#}")))?
                    .into_iter().map(std::path::PathBuf::from).collect();
                Some(RepoReads::new(&root).map(|r| r.with_exclusion(tools::cl_exclusion(hidden)))
                    .map_err(|e| AppError::Internal(format!("the Context Library cannot be read: {e:#}")))?)
            } else {
                None
            }
        }
        None => None,
    };
    // Slice 1b H: the repository's history and its GitHub repository (the
    // host resolves which, from `origin`), and the web — the app's search and
    // the public page reader.
    let repo_dir = session.working_repo_path.as_deref().map(std::path::Path::new).filter(|p| p.is_dir());
    let github = match repo_dir {
        Some(dir) => github::resolve(dir).await,
        None => None,
    };
    let history = match repo_dir {
        Some(dir) if history::is_work_tree(dir).await => Some(history::History {
            repo: dir.to_path_buf(),
            web: github.as_ref().map(|g| format!("https://github.com/{}", g.slug())),
        }),
        _ => None,
    };
    let search_app = app.clone();
    let search: web::SearchFn = Arc::new(move |query, limit| {
        let app = search_app.clone();
        Box::pin(async move { crate::signaling::web_search::run_search(app, &query, Some(limit), None).await })
    });
    let web = match web::Fetcher::public() {
        Ok(fetcher) => Some(web::WebTools::new(Some(search), fetcher)),
        Err(e) => {
            tracing::warn!(target: "meeting", session_id, error = %e, "the meeting's web reader could not be built");
            None
        }
    };
    Ok(tools::ToolContext {
        session_id: session_id.to_string(),
        storage: core.storage.clone(),
        handle: tokio::runtime::Handle::current(),
        data_dir: core.meetings.data_dir().to_path_buf(),
        repo,
        cl,
        project,
        notes_lock: core.meetings.notes_lock(session_id).map_err(|e| AppError::Validation(format!("{e:#}")))?,
        meeting_no: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        history,
        github,
        web,
        ended: tokio::sync::watch::Sender::new(false),
    })
}

fn event_sink(app: tauri::AppHandle) -> crate::meeting::runtime::EventSink {
    Arc::new(move |event| {
        use tauri::Emitter;
        let _ = app.emit(crate::tauri_events::types::MEETING_EVENT, event);
    })
}

/// Start a meeting for the dialog's request `attempt`: claim it as the
/// session's newest request first (so requests start in the order they
/// arrived), hold the work when asked (the user's default), then start the
/// read-only researcher. The hold stays even if the start fails.
#[tauri::command]
#[specta::specta]
pub async fn meeting_start(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    model_id: String,
    hold_work: bool,
    attempt: String,
) -> Result<crate::meeting::runtime::StartedView, AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.meetings.claim_start(&session_id, &attempt).map_err(|e| AppError::Validation(format!("{e:#}")))?;
    if hold_work {
        core.set_work_hold(&session_id, true).await
            .map_err(|e| AppError::Internal(format!("the work hold could not be saved: {e:#}")))?;
    }
    let model = core.storage.get_model(&model_id).await.map_err(|e| AppError::DbError(format!("{e:#}")))?
        .ok_or_else(|| AppError::NotFound(format!("model {model_id}")))?;
    if model.runtime() != crate::agents::runtime::Runtime::Codex {
        return Err(AppError::Validation("the meeting needs a Codex model row (realtime voice runs through Codex)".into()));
    }
    let home = model.claude_config_dir.clone().filter(|d| !d.trim().is_empty())
        .ok_or_else(|| AppError::Validation("that Codex model row has no Codex home".into()))?;
    let ctx = tool_context(&core, &app, &session_id).await?;
    let req = crate::meeting::runtime::StartRequest {
        session_id: session_id.clone(),
        codex_bin: "codex".into(),
        model_id: model.id.clone(),
        model_name: model.model_name.clone(),
        codex_home: std::path::PathBuf::from(home),
        context_window: model.context_window,
    };
    core.meetings.start_run(req, &attempt, ctx, event_sink(app)).await.map_err(|e| AppError::Internal(format!("{e:#}")))
}

/// The typed facts the voice's developer item carries — no stored text.
async fn machine_facts(core: &CoreAppState, session_id: &str) -> Result<crate::meeting::prompts::MachineFacts, AppError> {
    let db = |e: anyhow::Error| AppError::DbError(format!("{e:#}"));
    let phase = core.storage.persisted_ipav_phase(session_id).await.map_err(db)?
        .and_then(|p| crate::core::ipav::IpavPhase::parse(&p));
    let hold = core.meetings.hold_view(session_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))?;
    let participants = core.storage.participants_for_session(session_id).await.map_err(db)?
        .iter().filter(|p| p.enabled).count();
    let documents = core.storage.session_documents_for(session_id, None, None).await.map_err(db)?
        .iter().filter(|d| !d.slug.contains('@')).count();
    let (rows, _) = crate::meeting::store::read_transcript(core.meetings.data_dir(), session_id, 5000)
        .map_err(|e| AppError::Internal(format!("{e:#}")))?;
    let current = match crate::meeting::store::load(core.meetings.data_dir(), session_id) {
        crate::meeting::store::Loaded::Valid(s) => s.meeting_no,
        _ => 0,
    };
    let latest_meeting_at = rows.iter().rev().find(|r| r.meeting_no < current)
        .and_then(|r| r.at.parse::<chrono::DateTime<chrono::Utc>>().ok());
    Ok(crate::meeting::prompts::MachineFacts {
        phase,
        work_held: hold.active,
        hold_since: hold.since.as_deref().and_then(|s| s.parse().ok()),
        now: chrono::Utc::now(),
        participants,
        documents,
        earlier_meetings: current.saturating_sub(1),
        latest_meeting_at,
        // Set by `connect_run` from the run's actual research tools.
        reach: crate::meeting::tools::Reach::default(),
    })
}

/// Connect the dialog's WebRTC offer as a new voice connection; returns the
/// voice service's answer SDP and the connection's number. Only the request
/// that started the run may connect it.
#[tauri::command]
#[specta::specta]
pub async fn meeting_connect(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    offer_sdp: String,
) -> Result<crate::meeting::runtime::ConnectView, AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    let facts = machine_facts(&core, &session_id).await?;
    core.meetings.connect_run(&session_id, run_id, &attempt, &offer_sdp, facts).await.map_err(|e| AppError::Internal(format!("{e:#}")))
}

#[tauri::command]
#[specta::specta]
pub async fn meeting_send_text(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    text: String,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.meetings.send_text(&session_id, run_id, &attempt, &text, &event_sink(app)).await.map_err(|e| AppError::Internal(format!("{e:#}")))
}

/// Pause the request's meeting (the dialog closed, or the user left the
/// session): its voice call stops, the meeting stays resumable; the work
/// hold is untouched.
#[tauri::command]
#[specta::specta]
pub async fn meeting_pause(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
) -> Result<crate::meeting::runtime::PauseView, AppError> {
    core.meetings.pause_run(&session_id, run_id, &attempt).await.map_err(|e| AppError::Internal(format!("{e:#}")))
}

/// Resume a paused meeting for a reopened dialog's request `attempt`, at the
/// `epoch` the dialog saw: claim the request, hold the work when asked, then
/// take the meeting over. The dialog connects next.
#[tauri::command]
#[specta::specta]
pub async fn meeting_resume(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    epoch: u64,
    hold_work: bool,
    attempt: String,
) -> Result<crate::meeting::runtime::StartedView, AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.meetings.claim_start(&session_id, &attempt).map_err(|e| AppError::Validation(format!("{e:#}")))?;
    if hold_work {
        core.set_work_hold(&session_id, true).await
            .map_err(|e| AppError::Internal(format!("the work hold could not be saved: {e:#}")))?;
    }
    core.meetings.resume_run(&session_id, run_id, epoch, &attempt).await.map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// End a paused meeting from a reopened dialog (which does not own it), only
/// while it is still paused at the `epoch` the dialog saw.
#[tauri::command]
#[specta::specta]
pub async fn meeting_end_paused(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    epoch: u64,
) -> Result<(), AppError> {
    core.meetings.end_paused(&session_id, run_id, epoch).await.map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// The dialog's Prepare notes button (slice 1b G).
#[tauri::command]
#[specta::specta]
pub async fn meeting_prepare_notes(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
) -> Result<(), AppError> {
    core.meetings.prepare_notes(&session_id, run_id, &attempt, &event_sink(app)).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// The user's Save of a meeting-notes draft (slice 1b G): exactly `body`,
/// to this session's `meeting-<n>-notes`, only over the version the draft saw.
#[tauri::command]
#[specta::specta]
pub async fn meeting_notes_save(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    draft_id: String,
    body: String,
) -> Result<crate::meeting::notes::SaveOutcome, AppError> {
    let saved = core.meetings.save_notes(&core.storage, &session_id, &draft_id, &body).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))?;
    core.bridge.notify_doc_changed(&session_id, Some(&saved.slug));
    Ok(saved)
}

/// The user's Discard of a meeting-notes draft (nothing is written).
#[tauri::command]
#[specta::specta]
pub async fn meeting_notes_discard(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    draft_id: String,
) -> Result<(), AppError> {
    core.meetings.discard_notes(&session_id, &draft_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// Orient the meeting's researcher before the voice connects (slice 1b F1):
/// a new meeting reads the session and its project first; a resumed one
/// returns at once. The dialog shows "Orienting…" meanwhile.
#[tauri::command]
#[specta::specta]
pub async fn meeting_orient(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
) -> Result<crate::meeting::runtime::OrientView, AppError> {
    core.meetings.orient_run(&session_id, run_id, &attempt, &event_sink(app)).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// The user pressed Stop: the dialog silenced the voice. The Stop is saved in
/// the transcript, then a live call's voice is told it was cut off; a note
/// the meeting does not take in time ends the meeting instead.
#[tauri::command]
#[specta::specta]
pub async fn meeting_stop_talking(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    conn: u64,
) -> Result<(), AppError> {
    core.meetings.stop_talking(&session_id, run_id, &attempt, conn, &event_sink(app)).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// Quick or Deep answers for the rest of this meeting (build 1): Deep gives
/// each question the host's fixed DEEP note and a longer limit.
#[tauri::command]
#[specta::specta]
pub async fn meeting_set_depth(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    deep: bool,
) -> Result<(), AppError> {
    core.meetings.set_depth(&session_id, run_id, &attempt, deep).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// The user's Cancel of one lookup, named by its turn (build 1): `true` when
/// it was stopped, `false` — touching nothing — when that lookup is no longer
/// the one running.
#[tauri::command]
#[specta::specta]
pub async fn meeting_cancel_research(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    turn: String,
) -> Result<bool, AppError> {
    core.meetings.cancel_research(&session_id, run_id, &attempt, &turn, &event_sink(app)).await
        .map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// One diagnostics sample from the dialog (every 2 s while connected): typed
/// metadata only, owner- and connection-checked, logged to the bot-hq log
/// under the `meeting` target. A sample with an unknown field never reaches
/// this function — deserialization refuses it.
#[tauri::command]
#[specta::specta]
pub async fn meeting_diag(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: u64,
    attempt: String,
    conn: u64,
    sample: crate::meeting::diag::MeetingDiagSample,
) -> Result<(), AppError> {
    core.meetings.diag(&session_id, run_id, &attempt, conn, &sample).await.map_err(|e| AppError::Validation(format!("{e:#}")))
}

/// End the request's meeting (the dialog's End, close or session switch, or a
/// cancelled Start's late reply). `run_id` is null while the Start has not
/// answered: the request is then withdrawn and its start stops. Another
/// request's run is never touched. The work hold is untouched.
#[tauri::command]
#[specta::specta]
pub async fn meeting_end(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    run_id: Option<u64>,
    attempt: String,
) -> Result<(), AppError> {
    core.meetings.end_run(&session_id, run_id, &attempt).await.map_err(|e| AppError::Internal(format!("{e:#}")))
}
