//! Session lifecycle commands.

use crate::core::session::{resolve_existing_session_project, ProjectProvenance};
use crate::core::AppState as CoreAppState;
use crate::signaling::SignalingBridge;
use crate::storage::{Session, SessionWithPreview, Storage};
use crate::tauri_cmd::error::AppError;
use crate::tauri_events::types::AgentMessage;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub working_repo_path: Option<String>,
    /// Set when the session runs in an isolated git worktree —
    /// `working_repo_path` is then the worktree and this is the repo it was
    /// carved from. None = direct mode.
    pub base_repo_path: Option<String>,
    pub archived: bool,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub slot0_model_at_spawn: Option<String>,
    pub slot1_model_at_spawn: Option<String>,
    /// False = this session runs a single participant. **Derived from the
    /// roster**, not read from a column — `sessions.rain_enabled` was a cached
    /// count of `session_participants` and went with the D10 retirement (0060).
    pub multi_participant: bool,
    /// First line preview of the latest text message + its author and when it
    /// was posted, for the dashboard Quickview and Relay. None on the
    /// closed-session and plugin-API paths — only the dashboard
    /// `list_sessions` command populates them (via
    /// `list_active_sessions_with_preview`).
    pub last_message: Option<String>,
    pub last_author: Option<String>,
    pub last_message_at: Option<String>,
    pub driver_of: Option<String>,
}

impl From<Session> for SessionInfo {
    fn from(s: Session) -> Self {
        Self {
            id: s.id,
            driver_of: s.driver_of,
            title: s.title,
            working_repo_path: s.working_repo_path,
            base_repo_path: s.base_repo_path,
            archived: s.archived != 0,
            created_at: s.created_at,
            closed_at: s.closed_at,
            slot0_model_at_spawn: s.slot0_model_at_spawn,
            slot1_model_at_spawn: s.slot1_model_at_spawn,
            multi_participant: s.multi_participant,
            last_message: None,
            last_author: None,
            last_message_at: None,
        }
    }
}

impl From<SessionWithPreview> for SessionInfo {
    fn from(s: SessionWithPreview) -> Self {
        let mut info = SessionInfo::from(s.session);
        info.last_message = s.last_message;
        info.last_author = s.last_author;
        info.last_message_at = s.last_message_at;
        info
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct SessionProjectInfo {
    /// Resolved project name, or None for a repo-less session.
    pub project: Option<String>,
    /// How `project` was derived — drives the gear-tab policy-origin badge.
    pub provenance: ProjectProvenance,
}

/// Resolve a session's project + how it was derived, so the gear tab can show
/// WHY the session inherited its policy (registered repo vs path basename vs
/// no project → general). A project Driver's recorded association takes
/// precedence over its repository paths.
#[tauri::command]
#[specta::specta]
pub async fn get_session_project_info(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<SessionProjectInfo, AppError> {
    let session = storage
        .get_session(&session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
        .ok_or_else(|| AppError::NotFound(format!("session {session_id}")))?;
    let (project, provenance) = resolve_existing_session_project(&storage, &session).await?;
    Ok(SessionProjectInfo { project, provenance })
}

/// One open session that holds application control — a project's Driver as
/// Relay shows it — and the slugs of its participants whose invite-time
/// snapshot grants `control_bot_hq`.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ControllerSessionView {
    pub session_id: String,
    pub slugs: Vec<String>,
    /// The last line of their own: their newest text, at most
    /// [`LAST_LINE_CHARS`] of it, and the halts declared since (each call with
    /// its result), as the channel has them. Empty when they said nothing.
    pub last: Vec<AgentMessage>,
}

/// How much of a Driver's last text its station is given: it shows two lines.
const LAST_LINE_CHARS: usize = 1_000;

/// Group `(session, slug)` rows, already ordered by session, into one view
/// per session, its last line still to be read.
fn group_controllers(rows: Vec<(String, String)>) -> Vec<ControllerSessionView> {
    let mut out: Vec<ControllerSessionView> = Vec::new();
    for (session_id, slug) in rows {
        match out.last_mut() {
            Some(last) if last.session_id == session_id => last.slugs.push(slug),
            _ => out.push(ControllerSessionView { session_id, slugs: vec![slug], last: Vec::new() }),
        }
    }
    out
}

async fn controller_sessions(storage: &Storage) -> anyhow::Result<Vec<ControllerSessionView>> {
    let mut views = group_controllers(storage.controller_participants_open().await?);
    for view in &mut views {
        let of = storage.controller_participants_of(&view.session_id).await?;
        let ids: Vec<i64> = of.into_iter().map(|(id, _)| id).collect();
        view.last = storage.last_own_line(&ids).await?.into_iter().map(AgentMessage::from).collect();
        for m in view.last.iter_mut().filter(|m| m.kind == "text") {
            if let Some((at, _)) = m.content.char_indices().nth(LAST_LINE_CHARS) {
                m.content.truncate(at);
            }
        }
    }
    Ok(views)
}

/// The open sessions whose roster holds the application-control grant (the
/// participant's snapshot, enabled participants only), with their slugs. Read
/// only: the same record the control-events journal uses to tell controllers
/// from the sessions they watch.
#[tauri::command]
#[specta::specta]
pub async fn list_controller_sessions(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Vec<ControllerSessionView>, AppError> {
    controller_sessions(&storage).await.map_err(|e| AppError::DbError(e.to_string()))
}

/// One open session and the open Driver session that last instructed it.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct SessionDriverView {
    pub session_id: String,
    /// The Driver's session.
    pub driver: String,
    /// The first line of the last message that Driver wrote into the session,
    /// at most 200 bytes; `None` when it wrote none.
    pub said: Option<String>,
    pub said_at: Option<String>,
}

/// Which Driver each open session stands under in Relay's radio, where one
/// that is still open instructed it (`Storage::session_drivers_open`). A
/// session that is not listed stands under its project's Driver. Read only.
#[tauri::command]
#[specta::specta]
pub async fn list_session_drivers(storage: tauri::State<'_, Arc<Storage>>) -> Result<Vec<SessionDriverView>, AppError> {
    let rows = storage.session_drivers_open().await.map_err(|e| AppError::DbError(e.to_string()))?;
    let view = |r: crate::storage::DrivenSession| {
        let said = r.said().map(str::to_owned);
        SessionDriverView { session_id: r.session_id, driver: r.driver, said, said_at: r.said_at }
    };
    Ok(rows.into_iter().map(view).collect())
}

/// One planner task and the open Driver session that last directed it.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct TaskDriverView {
    pub project: String,
    /// The planner's id (`TaskView.id`).
    pub task: i64,
    /// The Driver's session.
    pub driver: String,
}

/// Which Driver each planner task stands under in Relay's radio, by the
/// sessions' rule: the last to direct it, while that one is still open and
/// holds control. A task that is not listed stands under its project's
/// Driver. Read only, from the control audit's newest rows.
#[tauri::command]
#[specta::specta]
pub async fn list_task_drivers(storage: tauri::State<'_, Arc<Storage>>) -> Result<Vec<TaskDriverView>, AppError> {
    let rows = crate::signaling::task_drivers(&storage).await.map_err(|e| AppError::DbError(e.to_string()))?;
    Ok(rows.into_iter().map(|(project, task, driver)| TaskDriverView { project, task, driver }).collect())
}

/// Plan Batch 6: whether this session, while it holds an application
/// controller, accepts attributed peer relay (`send_session_message`). A
/// session without a controller accepts by default and the flag is inert.
#[tauri::command]
#[specta::specta]
pub async fn get_session_accepts_relay(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<bool, AppError> {
    storage
        .get_session(&session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
        .ok_or_else(|| AppError::NotFound(format!("session {session_id}")))?;
    storage
        .session_accepts_relay(&session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))
}

#[tauri::command]
#[specta::specta]
pub async fn set_session_accepts_relay(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
    accepts: bool,
) -> Result<(), AppError> {
    let changed = storage
        .set_session_accepts_relay(&session_id, accepts)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?;
    if !changed {
        return Err(AppError::NotFound(format!("session {session_id}")));
    }
    Ok(())
}

/// Per-session create-dialog picks beyond the positional args. Bundled into
/// one struct because `create_session` sits at tauri-specta's 10-arg command
/// limit; every field is `None` = inherit the configured default.
/// (Renamed from `SessionEffortChoices` when `use_worktree` joined.)
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionCreateOptions {
    pub slot0_effort: Option<String>,
    pub slot1_effort: Option<String>,
    pub slot0_ultracode: Option<bool>,
    pub slot1_ultracode: Option<bool>,
    /// Run the session in an isolated git worktree (None → the
    /// `worktree_default` app setting, which defaults ON for repo-backed
    /// sessions).
    pub use_worktree: Option<bool>,
    /// rc3: the participants the New Session dialog chose, in turn order.
    ///
    /// `None` is the pre-rc3 path and behaves EXACTLY as before — no roster is
    /// written at create and `ensure_session_roster` seeds the default pair at
    /// spawn. Every non-dialog caller (the plugin proxy; the external driver's
    /// `open_session` until 2026-08-17) is on that path and is untouched.
    pub participants: Option<Vec<ParticipantPick>>,
}

/// One row of the dialog's participant list: a role, optionally a model that
/// overrides the role's default (rc3 **D8**), and that row's own spawn knobs
/// (rc3 **D12**).
///
/// **There is no name field, and that is rc3 D10.** The slug and the display
/// name are derived from the role by `Storage::seed_session_roster`.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParticipantPick {
    pub role_id: i64,
    pub model_id: Option<String>,
    /// `None` = the dialog's Default choice: spawn resolves the role's
    /// configured default, else the `DEFAULT_EFFORT` floor (no-inherit,
    /// 2026-08-25). Per participant since rc3 D12; the dialog used to carry
    /// one effort select per AGENT, in two fixed blocks.
    pub effort: Option<String>,
    pub ultracode: Option<bool>,
    /// The palette entry the user picked for this row, by NAME ("Cyan"), or
    /// `None` to take the rotation (rc3 **D20**).
    pub color: Option<String>,
    /// The name the user typed for this row, or `None`/blank to take the
    /// ordinal (rc3 **D20**, migration 0053).
    pub label: Option<String>,
}

/// How many participants a session can be created with.
///
/// **Not the runtime limit any more.** This used to be 2 because
/// `spawn_session_handle` spawned two literally-named agents, so a third row
/// would be scheduled by the ring, never woken, and the consensus halt would
/// wait forever on a vote nobody could cast. rc3 D10 made spawn iterate the
/// roster, so the cap is now only a sanity bound on what one session can
/// usefully run — every participant is a claude-code subprocess with its own
/// context window and its own bill.
///
/// **Re-exported from `storage`, not declared here** (round-2 audit B3). It sat
/// in this module and was enforced in `resolve_participant_picks` alone — the
/// path the create DIALOG takes. The other two creation paths seed a roster
/// instead of picking one (`Storage::ensure_session_roster`), and that function
/// had no ceiling at all: a plugin's `duo:true` (or, until 2026-08-17, a
/// driver's `solo:false`) took every active non-`on_mention` role, however many
/// that was. A cap enforced on
/// one of three paths is a cap on none of them, so it now lives beside the
/// invariant it protects.
pub use crate::storage::MAX_SESSION_PARTICIPANTS;

/// What a resolved participant list means beyond the roster rows themselves.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedRoster {
    pub drafts: Vec<crate::storage::ParticipantDraft>,
    /// Whether this roster runs more than one participant. Carried so the
    /// caller need not re-count; nothing persists it (0060 dropped the column
    /// it used to feed).
    pub multi_participant: bool,
}

/// Turn the dialog's picks into a roster, refusing the ones that cannot run.
///
/// Split out of the command body because a `#[tauri::command]` takes
/// `tauri::State`, which cannot be constructed in a unit test — the convention
/// `roles.rs::load_roles` already follows.
pub(crate) async fn resolve_participant_picks(
    storage: &Storage,
    picks: &[ParticipantPick],
    options: &SessionCreateOptions,
) -> Result<ResolvedRoster, AppError> {
    if picks.is_empty() {
        return Err(AppError::Validation(
            "a session needs at least one participant".into(),
        ));
    }
    if picks.len() > MAX_SESSION_PARTICIPANTS {
        return Err(AppError::Validation(format!(
            "a session can run at most {MAX_SESSION_PARTICIPANTS} participants, not {}",
            picks.len()
        )));
    }
    let mut drafts = Vec::with_capacity(picks.len());
    let mut any_active = false;
    for (slot, pick) in picks.iter().enumerate() {
        let role = storage
            .role_by_id(pick.role_id)
            .await
            .map_err(|e| AppError::DbError(e.to_string()))?
            .ok_or_else(|| AppError::Validation(format!("role {} does not exist", pick.role_id)))?;
        if role.archived {
            // The picker lists live roles only, so this is a stale dialog —
            // the role was archived between the list read and Create.
            return Err(AppError::Validation(format!(
                "role {} is archived",
                role.display_name
            )));
        }
        if let Some(model) = &pick.model_id {
            if storage.get_model(model).await.map_err(|e| AppError::DbError(e.to_string()))?.is_none() {
                return Err(AppError::Validation(format!("model {model} does not exist; refresh the model choices")));
            }
        }
        // An `on_mention` role is a legal invite as of rc3 D17: it is spawned,
        // sits out the rotation, and takes a turn when the user names it. It
        // does not count towards `any_active` — a roster of nothing but
        // summonable participants has an empty ring, which is the check below.
        any_active |= role.participation_mode == "active";
        // rc3 D12: the knobs come off the participant's own row. The two
        // legacy per-agent fields on `SessionCreateOptions` still apply to
        // slots 0 and 1 when the pick leaves them unset, so a caller that has
        // not been updated to the per-row form keeps working unchanged.
        let legacy = match slot {
            0 => (options.slot0_effort.clone(), options.slot0_ultracode),
            1 => (options.slot1_effort.clone(), options.slot1_ultracode),
            _ => (None, None),
        };
        drafts.push(crate::storage::ParticipantDraft {
            role_id: role.id,
            // D8's fallback is applied again inside `seed_session_roster`;
            // resolving it here too keeps the value the dialog SAW and the value
            // stored identical when the role's default changes between the two.
            model_id: pick.model_id.clone().or_else(|| role.default_model_id.clone()),
            effort: pick.effort.clone().or(legacy.0),
            ultracode: pick.ultracode.or(legacy.1),
            color: pick.color.clone(),
            label: pick.label.clone(),
        });
    }
    if !any_active {
        // A roster with nobody in the rotation is a session that can never take
        // a turn: the ring is empty, so `all_active_voted_done` is vacuously
        // true and the session is "finished" before it starts.
        //
        // **Live again as of rc3 D17**, which lifted the blanket refusal of
        // `on_mention` picks. An all-summonable roster is the reachable way to
        // build one — every participant waiting to be named, nobody to name them
        // into a conversation that has not started.
        return Err(AppError::Validation(
            "at least one participant has to be in the turn rotation".into(),
        ));
    }
    Ok(ResolvedRoster {
        multi_participant: picks.len() >= 2,
        drafts,
    })
}

/// One participant of a session, as the UI names it (rc3 **D10**).
///
/// The two display halves are returned SEPARATELY, and the join is the display
/// rule — `role_display_name · model_display_name`, falling back to the model
/// alone and then to the slug. Returning them apart lets the UI style them
/// differently; `storage::participant_display_name` is the backend's
/// implementation of the same rule for the prompt.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ParticipantView {
    pub id: i64,
    /// The internal key — the `@mention` handle and the `messages.author`
    /// string. **Never displayed.** It is the tiebreaker between two
    /// participants of one role on one model, whose display names are identical
    /// by construction.
    pub slug: String,
    /// `null` when the role row is gone.
    pub role_display_name: Option<String>,
    /// `null` when the participant has no model, or the model row is gone.
    pub model_display_name: Option<String>,
    pub turn_position: i64,
    /// `active` | `on_mention` (which create refuses today — see rc3 D17).
    pub participation_mode: String,
    pub enabled: bool,
    /// The user's colour pick, by palette NAME ("Cyan"), or `null` to take the
    /// rotation the UI assigns by roster position (rc3 **D20**).
    pub color: Option<String>,
    /// The user's name for this participant, or `null` to take the ordinal
    /// (rc3 **D20**, migration 0053). `participant_display_name` is what joins
    /// this with the role and the model; the frontend must not re-derive it.
    pub label: Option<String>,
    /// This participant's effort pick (rc3 D12), or `null` for the dialog's
    /// Default choice (the role's configured default, else the floor).
    ///
    /// The New Session dialog writes both this and `ultracode` per row and
    /// nothing could read them back, so the session view had no way to show
    /// what a running participant was actually spawned with. Read off the
    /// participant row, where spawn reads them from.
    pub effort: Option<String>,
    /// This participant's ultracode pick (rc3 D12), or `null` for Default.
    pub ultracode: Option<bool>,
    /// Latest confirmed pair (initially migration 0061's spawn record, then
    /// updated after live effort readback) — the
    /// pair left standing after the precedence chain and its exclusion rule.
    ///
    /// **This is the field that answers the doc above `effort`.** That one is
    /// the user's CHOICE, and a choice of Default says nothing about what it
    /// resolved to: the chain runs per-run pick → the role's
    /// `per_role[slug]` entry → the `DEFAULT_EFFORT` floor (no-inherit,
    /// 2026-08-25 — `_all` and the settings.json knob are out of it), and
    /// `effort=max` + `ultracode` are mutually exclusive so the reconciliation
    /// can flip either. The frontend cannot compute this —
    /// `claude-overrides.json` keys by ROLE SLUG, which this view does not
    /// carry — and re-resolving it here would answer "what it WOULD be spawned
    /// with now", which diverges the moment the role's default is edited
    /// mid-session.
    pub effort_at_spawn: Option<String>,
    pub ultracode_at_spawn: Option<bool>,
    /// Whether the two above are confirmed. Unconfirmed live changes clear it.
    /// Every post-floor spawn
    /// records a concrete effort (no-inherit, 2026-08-25), so a null pair now
    /// means a pre-floor row — and without this flag that would be
    /// indistinguishable from a row nothing ever spawned, and a badge would
    /// have to guess which. `false` means say nothing.
    pub spawn_knobs_recorded: bool,
    /// The Claude config dir this participant was spawned into (migration
    /// 0090): `""` = the default `~/.claude`; `null` = not spawned since
    /// 0090. From the SPAWN SNAPSHOT, never the model row — the two differ
    /// once the row's dir is edited, and the row is not what the participant
    /// resumes in.
    pub account_dir_at_spawn: Option<String>,
    /// The account signed in to that dir when the participant spawned, as the
    /// CLI reported it — the only thing that tells two participants on the
    /// same model id apart by what they bill. `null` for a gateway
    /// participant or when the CLI could not say.
    pub account_email_at_spawn: Option<String>,
}

/// A session's roster in turn order — the read side of rc3 D10.
///
/// This is what replaces every `brian_*` / `rain_*` pair the session view read:
/// there is no fixed number of participants any more, so the UI has to ask.
#[tauri::command]
#[specta::specta]
pub async fn list_session_participants(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<Vec<ParticipantView>, AppError> {
    participant_views(&storage, &session_id).await
}

/// One row of the starvation-visibility chip (WS1c, 2026-08-27): how far
/// behind the ring's deliveries this participant is running. The session view
/// polls it and renders a chip only past the summons threshold, so a healthy
/// roster shows nothing.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ParticipantBacklogView {
    pub participant_id: i64,
    pub slug: String,
    /// RFC3339; `None` when this participant has never been dealt a turn.
    pub last_delivered_at: Option<String>,
    /// Peer `text` rows past this participant's cursor — the metric the
    /// 2026-08-27 starvation measurement was made in.
    pub undelivered_peer_texts: i64,
    /// Computed HERE from the scheduler's own
    /// `STARVATION_SUMMONS_MIN_PEER_TEXTS` (EYES A6): the chip renders on this
    /// flag and carries no threshold of its own, so what the user sees and
    /// what the ring acts on are one constant, not two literals that can
    /// drift.
    pub starving: bool,
}

/// Per-participant delivery lag for a session — the visibility half of the
/// anti-starvation work: 137 events across 38 sessions went undiagnosed
/// because a starved reviewer was indistinguishable from a quiet one in the
/// UI.
#[tauri::command]
#[specta::specta]
pub async fn session_participant_backlogs(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<Vec<ParticipantBacklogView>, AppError> {
    let rows = storage.participant_backlogs(&session_id).await?;
    Ok(rows
        .into_iter()
        .map(
            |(participant_id, slug, last_delivered_at, undelivered_peer_texts)| {
                ParticipantBacklogView {
                    participant_id,
                    slug,
                    last_delivered_at,
                    undelivered_peer_texts,
                    starving: undelivered_peer_texts
                        >= crate::core::sequencer::STARVATION_SUMMONS_MIN_PEER_TEXTS,
                }
            },
        )
        .collect())
}

/// One participant's composed system prompt — the ~48 KB of standing
/// instruction bot-hq assembled for it at spawn (rc3 **P1**).
///
/// Exactly one of `content` / `unavailable` is set. `unavailable` exists so the
/// view never renders an empty pane and calls it a prompt: a session that has
/// ended, a participant that was never spawned, and a file that would not read
/// are three different facts, and each says which one it is.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ParticipantSystemPrompt {
    /// The participant this prompt was composed for. The caller supplies it and
    /// it is echoed back, so a late response cannot be attributed to whichever
    /// chip the user clicked most recently.
    pub slug: String,
    /// The bytes `--append-system-prompt-file` handed the CLI, or `null`.
    ///
    /// **bot-hq's portion only.** The flag APPENDS: claude-code's own system
    /// prompt is still in front of this and is not ours to show.
    pub content: Option<String>,
    /// Length of `content` in bytes; 0 when there is none.
    pub bytes: u32,
    /// Why there is nothing to show, in the user's terms. `null` when `content`
    /// is set.
    pub unavailable: Option<String>,
}

/// Where [`prompt_view`] should read a participant's prompt from — or why it
/// cannot.
///
/// An enum rather than an `Option<&Path>` because the two empty cases are not
/// the same news: a closed session's prompt file is gone by design (it lives in
/// the session's `TempDir`), while a participant with no live agent was never
/// spawned at all — a disabled or `on_mention` row, which is a roster fact the
/// user may not expect.
pub(crate) enum PromptSource<'a> {
    /// No live handle for this session — closed, or not started since the app
    /// last launched.
    SessionNotLive,
    /// The session is live, but nothing in it spawned under this slug.
    NotSpawned,
    /// The file the spawn wrote and the CLI read.
    File(&'a Path),
}

/// Read one participant's composed prompt, or explain the absence.
///
/// Split from the command for the usual reason — a `#[tauri::command]` takes
/// `tauri::State`, which no unit test can build — and because the three empty
/// cases are the part worth pinning.
pub(crate) fn prompt_view(source: PromptSource<'_>, slug: &str) -> ParticipantSystemPrompt {
    let unavailable = |reason: String| ParticipantSystemPrompt {
        slug: slug.to_string(),
        content: None,
        bytes: 0,
        unavailable: Some(reason),
    };
    match source {
        PromptSource::SessionNotLive => unavailable(
            "This session has no live agents. The composed prompt is written to a temp file \
             at spawn and removed when the session ends, so there is nothing left to show."
                .to_string(),
        ),
        PromptSource::NotSpawned => unavailable(format!(
            "No agent is running as `{slug}` in this session — a participant that is \
             disabled, or waiting to be called on, never had a prompt composed for it."
        )),
        PromptSource::File(path) => match std::fs::read_to_string(path) {
            Ok(content) => ParticipantSystemPrompt {
                slug: slug.to_string(),
                bytes: content.len() as u32,
                content: Some(content),
                unavailable: None,
            },
            Err(e) => unavailable(format!(
                "Couldn't read the prompt file this participant spawned with ({}): {e}",
                path.display()
            )),
        },
    }
}

/// The prompt one participant is actually running under (rc3 **P1**).
///
/// The defect this closes: ~48 KB of standing instruction, assembled from six
/// layers and APPENDED to claude-code's own system prompt, that nobody — user
/// or agent — could see. Every "the prompt asserts an enforcement that is not
/// wired" defect was invisible by construction, and the Roles tab let the user
/// edit role prose with no way to view the result in context.
///
/// It reads the file the spawn WROTE, off the live agent
/// ([`SessionAgent::system_prompt_path`](crate::core::session::SessionAgent)),
/// rather than recomposing the prompt or rebuilding the filename here. A
/// recomposition would show what a spawn TODAY would produce — which is a
/// different claim, and would go quietly wrong the moment a role row or a CL
/// file changed after the agent started.
#[tauri::command]
#[specta::specta]
pub async fn get_participant_system_prompt(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    slug: String,
) -> Result<ParticipantSystemPrompt, AppError> {
    // Resolve the path under the lock, read the file (~48 KB) off it and off
    // the reactor (round 9: the read ran on the 2-worker reactor while holding
    // `sessions`).
    let path = {
        let sessions = core.sessions.lock().await;
        match sessions.get(&session_id) {
            None => return Ok(prompt_view(PromptSource::SessionNotLive, &slug)),
            Some(handle) => match handle.by_slug(&slug) {
                None => return Ok(prompt_view(PromptSource::NotSpawned, &slug)),
                Some(agent) => agent.system_prompt_path.clone(),
            },
        }
    };
    tokio::task::spawn_blocking(move || prompt_view(PromptSource::File(&path), &slug))
        .await
        .map_err(|e| AppError::Internal(format!("prompt read task failed: {e}")))
}

/// How many readings the history view asks for. The tail is what a
/// post-mortem wants — "what was it doing before it died" — and a long session
/// can hold thousands.
const CONTEXT_HISTORY_LIMIT: i64 = 200;

/// One participant's recorded context readings, oldest first (rc3 **P7**).
///
/// Reads the `context_readings` rows, so it answers for a CLOSED session too —
/// which is the whole point. The live meter is forwarded to a UI that may not
/// be open, is overwritten by the next turn, and dies with the session; that is
/// why the 2026-08-12 `Prompt is too long` death left nothing to diagnose.
///
/// Unusable readings are returned alongside usable ones, unaltered. A row whose
/// `reported_window` is null means the provider sent no window and the meter
/// could not have warned anyone — the distinction the caller most needs, and
/// the reason nothing here substitutes the model's configured
/// `context_window`.
#[tauri::command]
#[specta::specta]
pub async fn list_participant_context_readings(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
    slug: String,
) -> Result<Vec<ContextReadingView>, AppError> {
    context_reading_views(&storage, &session_id, &slug).await
}

/// Testable body of [`list_participant_context_readings`].
pub(crate) async fn context_reading_views(
    storage: &Storage,
    session_id: &str,
    slug: &str,
) -> Result<Vec<ContextReadingView>, AppError> {
    let db = |e: anyhow::Error| AppError::DbError(e.to_string());
    let rows = storage
        .context_readings_for_participant(session_id, slug, CONTEXT_HISTORY_LIMIT)
        .await
        .map_err(db)?;
    let roster = storage.participants_for_session(session_id).await.map_err(db)?;
    let config = match roster.iter().find(|p| p.slug == slug) {
        Some(p) => Some(crate::core::session::resolve_participant_config(storage, p).await),
        None => None,
    };
    // Only a reading of the model the row names now: an earlier model's was
    // compacted at a point of its own.
    let compacts_at = |r: &crate::storage::ContextReading| {
        use crate::agents::compact_window::{same_model, AutoCompactWindow};
        let config = config.as_ref().filter(|c| r.model.as_deref().is_some_and(|m| same_model(m, &c.model_name)))?;
        let window = u64::try_from(r.reported_window?).ok()?;
        let auto = AutoCompactWindow::of(config).tokens();
        let at = crate::core::pump::meter_point(config.runtime(), window, auto)?;
        i64::try_from(at).ok()
    };
    Ok(rows
        .into_iter()
        .map(|r| ContextReadingView { compacts_at: compacts_at(&r), ..r.into() })
        .collect())
}

/// One recorded reading, as the UI reads it. A view type rather than the
/// storage row because no storage struct carries UI traits here.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ContextReadingView {
    /// `modelUsage` key the operands came from; `null` when none was usable.
    pub model: Option<String>,
    /// Point-in-time prompt size. `null` when the turn reported no usage.
    pub used_tokens: Option<i64>,
    /// The window EXACTLY as the provider reported it — `null` when it
    /// reported none, which is the case in which no meter was ever possible.
    pub reported_window: Option<i64>,
    /// Where a context in that window is compacted, by the participant's model
    /// row as it is NOW: a reckoning for the meter, no part of the record.
    /// `null` for a reading of another model than the row's.
    pub compacts_at: Option<i64>,
    /// `usable` | `no_window` | `no_usage` | `implausible_window`.
    pub verdict: String,
    pub created_at: String,
}

impl From<crate::storage::ContextReading> for ContextReadingView {
    fn from(r: crate::storage::ContextReading) -> Self {
        Self {
            model: r.model,
            used_tokens: r.used_tokens,
            reported_window: r.reported_window,
            compacts_at: None,
            verdict: r.verdict,
            created_at: r.created_at,
        }
    }
}

/// Testable body of [`list_session_participants`] — the command is a thin
/// `State`-unwrapping shim, matching `dispatch_session_inner`.
pub(crate) async fn participant_views(
    storage: &Storage,
    session_id: &str,
) -> Result<Vec<ParticipantView>, AppError> {
    let roster = storage
        .participants_for_session(session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?;
    let mut out = Vec::with_capacity(roster.len());
    for p in roster {
        // Both halves are read LIVE rather than off the row's frozen
        // `display_name`, so renaming a role or swapping a model shows up
        // without waiting for a respawn. Each failure is `None` on its own — a
        // deleted model must not also hide the role.
        let role_display_name = match p.role_id {
            Some(id) => storage
                .role_by_id(id)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?
                .map(|r| r.display_name),
            None => None,
        };
        let model_display_name = match p.model_id.as_deref().filter(|m| !m.is_empty()) {
            Some(id) => storage
                .get_model(id)
                .await
                .map_err(|e| AppError::DbError(e.to_string()))?
                .map(|m| m.display_name),
            None => None,
        };
        out.push(ParticipantView {
            id: p.id,
            slug: p.slug,
            role_display_name,
            model_display_name,
            turn_position: p.turn_position,
            participation_mode: p.participation_mode,
            enabled: p.enabled,
            color: p.color,
            label: p.label,
            effort_at_spawn: p.effort_at_spawn,
            ultracode_at_spawn: p.ultracode_at_spawn,
            spawn_knobs_recorded: p.spawn_knobs_recorded,
            effort: p.effort,
            ultracode: p.ultracode,
            account_dir_at_spawn: p.account_dir_at_spawn,
            account_email_at_spawn: p.account_email_at_spawn,
        });
    }
    Ok(out)
}

/// Where a new session runs: `(working_repo_path, base_repo_path)`.
///
/// Worktree mode (the default for repo-backed sessions) places the session at
/// `<data_dir>/.local/worktrees/<sid>/<repo-basename>` and remembers the base
/// repo; the worktree itself is materialized lazily at spawn
/// (`spawn_session_handle`), so this only decides paths. Direct mode — and
/// every repo-less or non-git path — runs in the repo itself. Blank paths
/// normalize to None (matching `Storage::create_session`).
async fn resolve_session_placement(
    storage: &Storage,
    data_dir: &std::path::Path,
    session_id: &str,
    repo_path: Option<String>,
    use_worktree: Option<bool>,
) -> (Option<String>, Option<String>) {
    let repo = match repo_path.filter(|p| !p.trim().is_empty()) {
        Some(r) => r,
        None => return (None, None),
    };
    let enabled = match use_worktree {
        Some(b) => b,
        None => storage.default_worktree_enabled().await,
    };
    // A path with no `.git` can't host a worktree (hooks skip it too) —
    // direct mode rather than a guaranteed spawn-time fallback.
    if !enabled || !std::path::Path::new(&repo).join(".git").exists() {
        return (Some(repo), None);
    }
    match crate::core::worktree::session_worktree_path(
        data_dir,
        session_id,
        std::path::Path::new(&repo),
    ) {
        Some(wt) => (Some(wt.to_string_lossy().into_owned()), Some(repo)),
        None => (Some(repo), None),
    }
}

#[tauri::command]
#[specta::specta]
// Param count is inflated by Tauri-injected `State` handles, not real fan-out.
#[allow(clippy::too_many_arguments)]
pub async fn create_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    id: String,
    title: String,
    repo_path: Option<String>,
    project: Option<String>,
    // Create-dialog choices, all optional. A caller that omits them gets the
    // default roster at the roles' own default models.
    //
    // This comment used to say the defaults "keep spawning Rain with
    // agent-config models" — false twice over as of the D10 retirement: no
    // participant is called Rain, and 0060 carries no rows into `agent_configs`,
    // so `get_agent_config` misses and `default_agent_config` always answers.
    // It survived the edit one line below it because a parameter change does not
    // prompt a re-read of the comment above it (round 3, the third instance).
    multi_participant: Option<bool>,
    slot0_model_id: Option<String>,
    slot1_model_id: Option<String>,
    // Effort/ultracode/worktree picks (bundled — see SessionCreateOptions).
    options: SessionCreateOptions,
) -> Result<SessionInfo, AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    let session = create_session_record(&core, SessionCreateInput {
        id: id.clone(), title, repo_path, project, multi_participant,
        slot0_model_id, slot1_model_id, options,
    }, None, false).await?;
    // Spawn the roster in the background so the session primes (boot,
    // orientation) without the user having to open it. Not awaited: worktree
    // materialization can take seconds and the create dialog shouldn't block
    // on it. `ensure_session_started` is idempotent + spawn-gate-serialized,
    // so the SessionView mount's `respawn_session` stays a harmless no-op and
    // doubles as the retry path if this background spawn fails.
    let core_bg = Arc::clone(core.inner());
    let spawn_id = id.clone();
    tokio::spawn(async move {
        if let Err(e) = core_bg.ensure_session_started(&spawn_id).await {
            tracing::warn!(session_id = %spawn_id, error = ?e, "post-create background spawn failed");
        }
        // The row is committed and the handle (if the spawn succeeded) is
        // registered: tell the frontend and, through it, plugins holding
        // `list_sessions`. The dialog already invalidates its own list; this
        // is for everything that was never told (round 7 — the event had no
        // live emitter).
        core_bg.notify_session_created(&spawn_id);
    });
    Ok(session.into())
}

/// Shared dialog/controller creation; startup is a separate, retryable step.
pub(crate) struct SessionCreateInput {
    pub id: String,
    pub title: String,
    pub repo_path: Option<String>,
    pub project: Option<String>,
    pub multi_participant: Option<bool>,
    pub slot0_model_id: Option<String>,
    pub slot1_model_id: Option<String>,
    pub options: SessionCreateOptions,
}

pub(crate) async fn create_session_record(
    core: &CoreAppState,
    input: SessionCreateInput,
    claim: Option<&crate::signaling::ControlClaim>,
    project_driver: bool,
) -> Result<SessionInfo, AppError> {
    let SessionCreateInput { id, title, repo_path, project, multi_participant,
        slot0_model_id, slot1_model_id, options } = input;
    if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(AppError::Validation("session id must contain 1–128 letters, digits, hyphens or underscores".into()));
    }
    if title.trim().is_empty() || title.len() > 1000 {
        return Err(AppError::Validation("session title must be non-empty and at most 1000 bytes".into()));
    }
    // Viewing the new row cannot start a default roster halfway through setup.
    let lifecycle = core.lifecycle_lock(&id);
    let _guard = lifecycle.lock().await;
    let storage = &core.storage;
    // rc3: resolve the picked roster BEFORE the session row exists, so a
    // refused pick (an archived role, an on-demand one, too many rows) leaves
    // nothing behind to clean up.
    let roster = match options.participants.as_deref() {
        Some(picks) => Some(resolve_participant_picks(storage, picks, &options).await?),
        None => None,
    };
    if project_driver {
        let project = project.as_deref().ok_or_else(|| AppError::Validation("a Driver needs a project".into()))?;
        let draft = match roster.as_ref().map(|r| r.drafts.as_slice()) {
            Some([draft]) => draft,
            _ => return Err(AppError::Validation("a project Driver needs exactly one participant".into())),
        };
        let working_repo = repo_path.as_deref().filter(|path| !path.trim().is_empty());
        storage.create_project_driver_record(project, &id, &title, working_repo, draft).await?;
        let session = storage.get_session(&id).await?
            .ok_or_else(|| AppError::DbError("Driver vanished after create".into()))?;
        return Ok(session.into());
    }
    // With a roster, the solo/multi flag is DERIVED from it. The two model
    // arguments now reach the participant ROWS (spawn reads those), so they are
    // only written to `sessions` on the legacy path, where they are the caller's
    // only way to say which model a slot runs — and `ensure_session_roster`'s
    // seed is what carries them there.
    let (multi_participant, slot0_model_id, slot1_model_id) = match &roster {
        Some(r) => (r.multi_participant, None, None),
        None => (multi_participant.unwrap_or(true), slot0_model_id, slot1_model_id),
    };
    let (working, base) = resolve_session_placement(
        storage,
        &core.paths.data_dir,
        &id,
        repo_path,
        options.use_worktree,
    )
    .await;
    if let Some(claim) = claim {
        core.bridge.create_controlled_session_row(claim, &id, &title, working.as_deref())
            .await.map_err(|e| AppError::Validation(e.to_string()))?;
    } else {
        storage.create_session(&id, &title, working.as_deref())
            .await.map_err(|e| AppError::DbError(e.to_string()))?;
    }
    if base.is_some() {
        storage
            .set_session_base_repo(&id, base.as_deref())
            .await
            .map_err(|e| AppError::DbError(e.to_string()))?;
    }
    // Nothing about the roster is written to `sessions` any more: the picks
    // below go onto the PARTICIPANT rows, which is where spawn reads them
    // (round 3, F7), and `multi_participant` is derived from those same rows.
    // The picked roster, written before the background spawn below reaches
    // `ensure_session_roster` — which seeds the default only into a session
    // that has none, so the two never both fire.
    match &roster {
        Some(roster) => storage
            .seed_session_roster(&id, &roster.drafts)
            .await
            .map(|_| ())
            .map_err(|e| AppError::DbError(format!("{e:#}")))?,
        // The pre-rc3 path: no participant list, so the default roster takes the
        // caller's per-slot model + effort picks. Spawn reads them off the
        // participant rows now, so writing them only to `sessions` above would
        // be a picker that changes nothing.
        None => {
            crate::core::session::seed_default_roster(
                storage,
                &id,
                !multi_participant,
                &[slot0_model_id.clone(), slot1_model_id.clone()],
                &[
                    (options.slot0_effort.clone(), options.slot0_ultracode),
                    (options.slot1_effort.clone(), options.slot1_ultracode),
                ],
            )
            .await
        }
    }
    core.bridge.register_session(id.clone(), project).await;
    // Re-fetch so the returned SessionInfo reflects the persisted config.
    let session = storage
        .get_session(&id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
        .ok_or_else(|| AppError::DbError("session vanished after create".into()))?;
    Ok(session.into())
}

/// Dispatch a session pre-loaded with a first prompt: create the row, register
/// the project, spawn the roster, and broadcast `prompt` to their stdin — all
/// in one call so delivery is deterministic. A fresh session spawns blank
/// (`resume_session_id = None`) and bot-hq does NOT replay storage to stdin, so
/// the prompt has to be broadcast to a LIVE session — which means spawning
/// first. `ensure_session_started` inserts the handle before returning, so the
/// subsequent `broadcast` always finds it; it's idempotent, so the SessionView
/// mount's `respawn_session` is a harmless no-op.
///
/// Generic on purpose — the caller supplies the prompt. **There is no Tauri
/// command over this any more (rc3 D15).** The Context Library's "Maintain CL"
/// button was its only UI caller, and D15 deleted it: library-wide maintenance
/// is a session the user starts and instructs through the New Session dialog,
/// not a bespoke dialog-less create path with a hardcoded prompt. The plugin
/// proxy (`plugin_api.rs`, the `spawn_session` and `plugin_session_create`
/// arms) is what keeps this reachable — which is why it takes plain refs, not
/// `tauri::State`.
/// Seed the roster for a dialog-less create, at the size the caller asked for.
///
/// Split out of [`dispatch_session_inner`] so a test can drive it: that function
/// needs a `CoreAppState`, whose constructor binds a `SignalingServer` port, so
/// nothing in the suite builds one. This takes `&Storage` and the caller's
/// count, which is the join the round-2 B3 finding was actually about — the
/// first fix let the count reach only a `wanted > 1` boolean, and replacing it
/// with a hardcoded `2` left the whole suite green.
///
/// **Residue, stated:** the single call site inside `dispatch_session_inner` is
/// still deletable with the suite green. Extraction fixes the assertion;
/// threading fixes the wire, and threading here means an integration test that
/// binds a port. Pinning the two halves and naming the one-line gap is the
/// honest maximum without it.
pub(crate) async fn seed_dispatch_roster(
    storage: &Storage,
    id: &str,
    participants: Option<usize>,
) -> Result<usize, AppError> {
    // rc3 D13: the product default is ONE participant, so an absent count is 1,
    // not "the whole roster". `ensure_session_roster` clamps the upper end.
    let wanted = participants.unwrap_or(1).max(1);
    storage
        .ensure_session_roster(id, wanted)
        .await
        .map(|n| n as usize)
        .map_err(|e| AppError::DbError(format!("{e:#}")))
}

// Kept ON this function rather than above the helper before it: inserting
// `seed_dispatch_roster` between the attribute and its target moved the allow
// onto a three-argument function and left this nine-argument one warning. That
// is round-2 finding A1 — an attribute bound to the item after it rather than
// the one it was written for — reproduced by the hand that fixed it, and caught
// only because clippy's count moved from 10 to 11.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_session_inner(
    core: &CoreAppState,
    storage: &Storage,
    bridge: &SignalingBridge,
    id: String,
    title: String,
    project: Option<String>,
    repo_path: Option<String>,
    prompt: String,
    participants: Option<usize>,
) -> Result<SessionInfo, AppError> {
    // No create dialog on this path → placement comes from the configured
    // default (worktree_default), and the roster size from `participants` when
    // the caller pins it (the `plugin_sessions` create arm; the external driver
    // did too until its removal on 2026-08-17) or from the product default
    // below.
    //
    // **This was `eyes_override: Option<bool>`** (round-2 audit B3). A boolean
    // cannot express rc3's roster, and `true` meant "seed every active role" —
    // so both non-dialog creation paths asked for a pair and got whatever
    // number of roles existed. Callers name a count now; the value is clamped
    // to [`MAX_SESSION_PARTICIPANTS`] by the seeder regardless.
    let (working, base) = resolve_session_placement(
        storage,
        &core.paths.data_dir,
        &id,
        repo_path,
        None,
    )
    .await;
    // The row is NOT bound here (findings `07e1353d`/`0e5b3774`): bound before
    // any participant exists, its `multi_participant` is necessarily false, and
    // a binding in scope let the re-read below be deleted with everything still
    // compiling. The re-read is the only `session` this function has.
    storage
        .create_session(&id, &title, working.as_deref())
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?;
    if base.is_some() {
        storage
            .set_session_base_repo(&id, base.as_deref())
            .await
            .map_err(|e| AppError::DbError(e.to_string()))?;
    }
    // **rc3 D13: no setting behind this any more — the product default is ONE
    // participant.** The `rain_disabled_default` toggle this used to read is
    // deleted ("there is no 'disable the reviewer by default'; just don't add
    // the role to your session creation"), and design §1 puts the default at one
    // agent. A caller that wants more names a count; the seed itself is
    // `Storage::ensure_session_roster`, which documents the same rule.
    // Models stay NULL = role/agent defaults, as the dialog's "(agent default)".
    // **Seed the roster FIRST, with the count** (round-2 audit B3, second half).
    //
    // The first attempt let `wanted` reach only `multi_participant = wanted > 1`,
    // and the reviewer measured what that was worth: replacing the caller's
    // count with a hardcoded `2` left the whole suite green, because the
    // carrier between create and spawn is that one boolean column and spawn's
    // `ensure_session_roster` re-derived a roster from it. `participants: 3`,
    // `: 2` and `: 8` were the same session. A wire that reads honest over
    // unchanged behaviour is worse than the vague one it replaced — a plugin
    // author gets a specific expectation the host does not keep.
    //
    // Seeding eagerly is what carries the number, and it MATCHES THE DIALOG,
    // which has always written its picked roster at create (`seed_session_roster`
    // above) precisely so the background spawn finds one. That is why this beats
    // persisting a count: the roster rows are the truth, a count column would be
    // a second number free to disagree with them, and it would need a migration.
    // `ensure_session_roster` returns early when a roster exists, so spawn's
    // call becomes the no-op it already documents itself as.
    let seeded = seed_dispatch_roster(storage, &id, participants).await?;
    // **Re-read, rather than recomputing the flag here.** `session` was bound
    // from `create_session` above, BEFORE any participant existed, so its
    // SQL-derived `multi_participant` is necessarily false on this path; the
    // line that used to sit here corrected it with `seeded > 1`.
    //
    // That correction was the same liability 0060 item 2 claims to have removed,
    // moved from a column into a struct field: a second computation of "how many
    // participants are there", free to disagree with the rows. `create_session`
    // eliminated it by re-fetching after the seed; this path now matches, so the
    // SQL derivation is authoritative in both. Found by the reviewer, whose
    // comment here said the value already read the rows while the line below it
    // hand-computed exactly that value.
    let _ = seeded;
    let session = storage
        .get_session(&id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
        .ok_or_else(|| AppError::DbError("session row vanished after seeding".into()))?;
    // Register the project mapping BEFORE spawn so the agents' system prompt
    // picks up project-scoped CL conventions.
    bridge.register_session(id.clone(), project).await;
    let started = core.ensure_session_started(&id).await;
    // Emitted AFTER the spawn attempt, so an invalidate cannot race the insert
    // — and regardless of the attempt's outcome, because the row exists either
    // way (a plugin holding `list_sessions` is told `sessions_changed`).
    core.notify_session_created(&id);
    started?;
    // Reached only from the plugin proxy's create arms (`plugin_api.rs`): a
    // plugin's prompt, not the user's words (B1d; EYES bc24ddea).
    core.broadcast(&id, &prompt, crate::core::Authored::ByPlugin).await?;
    Ok(session.into())
}

#[tauri::command]
#[specta::specta]
pub async fn get_session(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<Option<SessionInfo>, AppError> {
    storage
        .get_session(&session_id)
        .await
        .map(|opt| opt.map(Into::into))
        .map_err(|e| AppError::DbError(e.to_string()))
}

/// Current runtime state (derived activity + per-agent health) for every LIVE
/// session — a snapshot the frontend BACKFILLS its event-driven activity/health
/// stores from on mount. Those stores are seeded only by `session:activity` /
/// `session:agent_health` events, which fire on transitions and can be missed
/// during the respawn window before the React listeners mount (Bug C: footer /
/// tiles / input-indicator left stale until the next transition). snake_case
/// return (mirrors `SessionInfo`); React reads `session_id`/`activity`/
/// `slot0_health`/`slot1_health`.
#[derive(Debug, Clone, Serialize, Type)]
pub struct SessionRuntime {
    pub session_id: String,
    pub activity: String,
    /// Per-slot busy flags (the derived `activity` collapses them) so the chat
    /// input can label who is working after a backfill, not just guess.
    ///
    /// **The field NAMES are TURN SLOTS, not agents**: `slot0_*` is the
    /// participant at turn position 0 and `slot1_*` the one at position 1. A
    /// session with one participant leaves the second pair at its empty value,
    /// and a session with three does not report the rest here —
    /// `list_session_participants` is the roster-shaped read.
    ///
    /// They were `brian_*` / `rain_*` until the D10 hard retirement (migration
    /// 0060), which is what the names had always meant.
    pub slot0_busy: bool,
    pub slot1_busy: bool,
    /// Every busy turn slot (round 12): the pair above stops at slot 1, and
    /// this seed is what the UI reads on mount/refetch — so a participant at
    /// slot 2 or 3 read idle until its next transition. Same shape as the
    /// live `session:activity` payload.
    pub busy_slots: Vec<u32>,
    /// The turns in flight with the time each was handed out, as the live
    /// event carries them.
    pub busy_turns: Vec<crate::core::activity::BusyTurn>,
    /// How a paused session stands (#216 A4): `at_rest`, `turn_in_flight`,
    /// `stopping` or `exit_unconfirmed`; `None` in any other state. The same
    /// value the live `session:activity` event carries, so a mount or a
    /// refetch cannot read a Pause as more at rest than it is.
    pub pause_detail: Option<String>,
    pub slot0_health: Option<String>,
    pub slot1_health: Option<String>,
    /// The health heard of every participant after those two, in turn order.
    pub rest_health: Vec<String>,
    /// Idle-unflagged attention state ("idle_unflagged" or None = clear).
    /// Seeds the "needs direction" chip on mount; live updates arrive via
    /// `session:attention`.
    pub attention: Option<String>,
    // From the same watchdog decision as the controller’s health event.
    pub no_visible_work_ms: Option<u64>,
    /// The participants whose turns fail, in turn order: from the halt that
    /// says it until a turn works, or until their runtime is replaced or gone.
    pub failing: Vec<crate::signaling::TurnsFailing>,
}

#[tauri::command]
#[specta::specta]
pub async fn get_session_runtime(
    core: tauri::State<'_, Arc<CoreAppState>>,
) -> Result<Vec<SessionRuntime>, AppError> {
    Ok(session_runtimes(&core).await?)
}

/// The runtime rows, live sessions first. A session paused with no runtime
/// (#199: its Pause outlived a relaunch) gets a row too — `paused`, with its
/// stored state — so the tile and the Paused bar show it before it starts.
/// The stored Pauses are read before the sessions lock (no database wait
/// under it).
pub(crate) async fn session_runtimes(core: &CoreAppState) -> anyhow::Result<Vec<SessionRuntime>> {
    let stored = core.storage.paused_sessions().await?;
    let sessions = core.sessions.lock().await;
    let mut out = Vec::with_capacity(sessions.len() + stored.len());
    for (id, handle) in sessions.iter() {
        // Slot lookup off the LIVE handle, whose `participants` are already in
        // turn order — the slugs are role-derived now, so `"brian"` / `"rain"`
        // would match nothing and every backfill would report both agents idle
        // and healthless.
        let slot = |i: usize| handle.participants.get(i).map(|a| a.slug.as_str());
        let busy_slots: Vec<u32> = handle
            .participants
            .iter()
            .enumerate()
            .filter(|(_, a)| handle.activity.is_busy_slug(&a.slug))
            .map(|(i, _)| i as u32)
            .collect();
        // One read for the state and its Pause detail, as the live event
        // carries them (#216 A4, EYES 9fb38dcc).
        let (activity, pause_detail) = handle.activity.current_with_detail();
        out.push(SessionRuntime {
            session_id: id.clone(),
            activity: activity.as_str().to_string(),
            pause_detail: pause_detail.map(str::to_string),
            slot0_busy: slot(0).is_some_and(|s| handle.activity.is_busy_slug(s)),
            slot1_busy: slot(1).is_some_and(|s| handle.activity.is_busy_slug(s)),
            busy_slots,
            busy_turns: handle.activity.busy_turns(),
            slot0_health: slot(0).and_then(|s| core.bridge.current_agent_health(id, s)),
            slot1_health: slot(1).and_then(|s| core.bridge.current_agent_health(id, s)),
            rest_health: handle.participants.iter().skip(2).filter_map(|a| core.bridge.current_agent_health(id, &a.slug)).collect(),
            attention: core.bridge.current_session_attention(id),
            no_visible_work_ms: handle.activity.no_visible_work_ms(),
            failing: handle.participants.iter().filter_map(|a| core.bridge.turns_failing(id, &a.slug)).collect(),
        });
    }
    for row in stored.iter().filter(|p| !sessions.contains_key(&p.session_id)) {
        out.push(SessionRuntime {
            session_id: row.session_id.clone(),
            activity: crate::core::SessionActivity::Paused.as_str().to_string(),
            pause_detail: Some(row.state.clone()),
            slot0_busy: false,
            slot1_busy: false,
            busy_slots: Vec::new(),
            busy_turns: Vec::new(),
            slot0_health: None,
            slot1_health: None,
            rest_health: Vec::new(),
            attention: core.bridge.current_session_attention(&row.session_id),
            no_visible_work_ms: None,
            failing: Vec::new(),
        });
    }
    Ok(out)
}

/// The stored Pause of a session (#199), or `None`: who paused it, when, and
/// whether it outlived a relaunch. The Paused bar reads it.
#[tauri::command]
#[specta::specta]
pub async fn get_session_pause(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<Option<crate::storage::SessionPause>, AppError> {
    Ok(core.storage.pause_of(&session_id).await?)
}

/// What a close would do with the session's working tree, for the close-confirm
/// dialogs: how many entries `git status --porcelain` reports there, and — for
/// a session in a worktree of its own — which files git ignores stay or go
/// (`core::worktree_close::preview`). `has_repo` is false for a repo-less
/// session. Best-effort — never an error path that could block closing. Return
/// struct uses snake_case (mirrors `SessionInfo`).
#[derive(Debug, Clone, Default, Serialize, Type)]
pub struct SessionDirty {
    pub has_repo: bool,
    pub dirty_count: u32,
    /// `None`: no worktree of its own, so a close deletes nothing.
    pub worktree: Option<crate::core::worktree_close::WorktreePreview>,
}

#[tauri::command]
#[specta::specta]
pub async fn check_session_dirty(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<SessionDirty, AppError> {
    session_dirty(&storage, &session_id).await
}

async fn session_dirty(storage: &Storage, session_id: &str) -> Result<SessionDirty, AppError> {
    let session = storage.get_session(session_id).await.map_err(|e| AppError::DbError(e.to_string()))?;
    let Some((path, base)) =
        session.and_then(|s| Some((s.working_repo_path.filter(|p| !p.is_empty())?, s.base_repo_path)))
    else {
        return Ok(SessionDirty::default());
    };
    // Sync git calls off the async executor (worktree.rs convention).
    Ok(tokio::task::spawn_blocking(move || {
        let path = Path::new(&path);
        SessionDirty {
            has_repo: true,
            dirty_count: crate::core::worktree::working_tree_dirty_count(path),
            worktree: base.and_then(|base| crate::core::worktree_close::preview(Path::new(&base), path)),
        }
    })
    .await
    .unwrap_or_else(|_| SessionDirty { has_repo: true, ..Default::default() }))
}

/// C1: the kept-worktree path for a closed worktree-session, if its isolated
/// worktree still exists on disk. `close_session` keeps (never force-removes) a
/// dirty worktree, so its presence after close ⇒ uncommitted work was left
/// there. `None` for a direct-mode session or a clean worktree that was removed.
/// Lets the Archive surface "work was kept here" for recovery.
#[tauri::command]
#[specta::specta]
pub async fn session_worktree_kept(
    core: tauri::State<'_, Arc<CoreAppState>>,
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<Option<String>, AppError> {
    let Some(session) = storage
        .get_session(&session_id)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))?
    else {
        return Ok(None);
    };
    let Some(base_repo) = session.base_repo_path else {
        return Ok(None); // direct-mode session — no worktree
    };
    let kept = crate::core::worktree::session_worktree_path(
        &core.paths.data_dir,
        &session_id,
        std::path::Path::new(&base_repo),
    )
    .filter(|p| p.exists())
    .map(|p| p.to_string_lossy().into_owned());
    Ok(kept)
}

#[tauri::command]
#[specta::specta]
pub async fn list_sessions(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Vec<SessionInfo>, AppError> {
    storage
        .list_active_sessions_with_preview()
        .await
        .map(|v| v.into_iter().map(Into::into).collect())
        .map_err(|e| AppError::DbError(e.to_string()))
}

/// All closed sessions (just-closed + archived), most-recently-closed first.
/// Backs the Settings → Archive tab.
#[tauri::command]
#[specta::specta]
pub async fn list_closed_sessions(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Vec<SessionInfo>, AppError> {
    storage
        .list_closed_sessions()
        .await
        .map(|v| v.into_iter().map(Into::into).collect())
        .map_err(|e| AppError::DbError(e.to_string()))
}

/// Spawn (or re-spawn) the agent subprocesses for an existing session row.
/// Idempotent — `core::AppState::ensure_session_started` is a no-op if the
/// session is already live. Mirrors the click-to-respawn flow:
/// frontend SessionView calls this on mount so a reopened bot-hq window
/// brings the roster back via `claude --resume <uuid>`.
#[tauri::command]
#[specta::specta]
pub async fn respawn_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.ensure_session_started_for_view(&session_id).await?;
    Ok(())
}

/// **Reopen a closed session** (round 10, B4 — the user's pick: "a Reopen
/// button for closed sessions"). Clears `closed_at` / `archived` / the halt
/// slot, respawns the roster via `--resume`, and fires `session:created` so
/// the dashboard lists it again (the bar refetches `get_session` itself so
/// the live composer replaces it — round 11). The SessionView's mount respawn
/// no longer touches a closed row (`ensure_session_started` refuses one), so
/// this button is the ONLY way an archived session's participants come back.
/// Idempotent: an already-open row is a success no-op, so a double click is
/// harmless.
#[tauri::command]
#[specta::specta]
pub async fn reopen_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.reopen_session(&session_id).await?;
    Ok(())
}

/// SWAP two dashboard tiles — the user's drag (1.0.0 Batch 3, tray c38a216b:
/// a literal two-slot exchange, nothing else shifts). Returns whether anything
/// moved; the Dashboard refetches on true and leaves the grid alone on false
/// (unknown id / self-drop).
#[tauri::command]
#[specta::specta]
pub async fn swap_session_order(
    core: tauri::State<'_, Arc<CoreAppState>>,
    a: String,
    b: String,
) -> Result<bool, AppError> {
    Ok(core.storage.swap_session_order(&a, &b).await?)
}

/// Move a session's IPAV phase — **the user's own hand on the chip**.
///
/// ## Why this did not exist until round 4
///
/// It did not, and the harness said it did. `rg 'advance_phase|set_phase|ipav'
/// src/tauri_cmd/` returned nothing: no Tauri command wrote the phase, and
/// `SessionPhaseChip` was a bare `<span>`. Meanwhile `bridge/tray.rs` documented
/// `request_phase_advance`'s first response path as *"Click the phase chip →
/// `AppState::advance_phase`"*, and `signaling/protocol.rs`'s tool description
/// shipped the same claim **to every agent**: *"the ring stops until the user
/// advances the chip OR replies in chat."*
///
/// So an agent could ask for acknowledgment before an irreversible Apply, and
/// the only reachable answer was the implicit decline. The tool's stated purpose
/// was unreachable, and the participants were told otherwise — the audit's F2
/// class (a claim the code contradicts) landing in the one surface agents are
/// handed as authoritative.
///
/// ## What it does, and what it deliberately does not
///
/// A plain advance, identical to the agent-side `advance_phase`: same
/// `AppState` entry point, so the phase has exactly one production writer
/// (`core/state.rs`) and the user's path cannot drift from the agents'. It
/// clears the awaiting flag and answers a pending halt row for free, which is
/// what makes it a real answer to `request_phase_advance` rather than a second
/// way to set a chip.
///
/// Since the phase-advance vote landed (D37) it is also the D36 escape valve: a
/// user pick here goes through the same `AppState::advance_phase`, which
/// clears the stuck votes with the transition — no separate force flag.
#[tauri::command]
#[specta::specta]
pub async fn advance_session_phase(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    target: String,
) -> Result<(), AppError> {
    let phase = crate::core::ipav::IpavPhase::parse(&target)
        .ok_or_else(|| AppError::Internal(format!("unknown phase {target:?}")))?;
    core.advance_phase(&session_id, phase, crate::core::state::PhaseAdvanceSource::User)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Pause a session's in-flight turn — the **Pause** button, the one interrupt
/// in the product (rc3 D33). Sends a `control_request` interrupt to abort the
/// turn while KEEPING the process alive (warm cache, no `--resume` respawn); an
/// agent that does not honor it within ~2s is SIGKILLed as a fallback. The
/// session lands in `Paused` (the input unlocks; Resume / a steer / Close
/// release it). If an edit-capable participant is mid an atomic op (`git
/// commit` / `git push` / migration) the interrupt is DEFERRED until the op
/// completes (≤ `ATOMIC_OP_DEFERRAL_CAP`) so the working tree is not left
/// half-written. Returns immediately; a detached task drives the escalation.
/// No-op if the session is not live. A thin wrapper (round 11): the deferral
/// policy lives in `AppState::cancel_and_escalate`, where a test can reach it.
#[tauri::command]
#[specta::specta]
pub async fn cancel_session_turn(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<(), AppError> {
    // Stamped at the top so `cancel_events.pressed_at` is when the USER acted,
    // not when the escalation finished.
    let pressed_at = crate::storage::now_utc();
    core.inner().cancel_and_escalate(&session_id, pressed_at).await?;
    Ok(())
}

/// Resume a paused session (the Paused bar's Resume button). Releases the pause
/// latch by broadcasting a host-authored resume notice; held peer-forwards and
/// OOB answer wakes flush in behind it, and the post-Stop reconcile directive
/// rides the same message. No-op if the session isn't live or isn't paused.
#[tauri::command]
#[specta::specta]
pub async fn resume_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.resume_session(&session_id).await?;
    Ok(())
}

/// Force-restart a live session's agents so they pick up a Claude-config change
/// (overrides + inherited settings are read at spawn). Unlike `respawn_session`
/// this is NOT a no-op on a healthy session — it evicts and re-spawns. Agents
/// resume their prior conversation via `--resume`.
#[tauri::command]
#[specta::specta]
pub async fn restart_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.restart_session(&session_id).await?;
    Ok(())
}

/// Rename a session (inline edit in the SessionView header). Blank titles are
/// rejected — an empty header is indistinguishable from a render bug.
#[tauri::command]
#[specta::specta]
pub async fn rename_session(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
    title: String,
) -> Result<(), AppError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(AppError::Validation("title cannot be empty".into()));
    }
    storage
        .rename_session(&session_id, title)
        .await
        .map_err(|e| AppError::DbError(e.to_string()))
}

/// Read the current IPAV phase for a session. Returns one of "investigate" /
/// "plan" / "apply" / "verify", or `None` if the session isn't live — this
/// reads the live-handle map (`AppState::current_phase`), not storage, so a
/// closed session has no phase to report even though `sessions.ipav_phase`
/// still holds its last one. Frontend SessionView header uses this for the
/// initial phase chip; subsequent updates come from the `session:phase_changed`
/// Tauri event.
#[tauri::command]
#[specta::specta]
pub async fn get_session_phase(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<Option<String>, AppError> {
    Ok(core
        .current_phase(&session_id)
        .await
        .map(|p| p.name().to_ascii_lowercase()))
}

/// Close a session from the UI. Delegates to `core.close_session`, which is
/// the single source of truth for closing: it removes the live handle, KILLS
/// the participants' subprocesses, and marks the row closed/archived in storage.
/// The previous version called `storage.close_session` directly, so it set
/// `closed_at` but left the subprocesses running — a session that "closed" in
/// the DB yet kept taking turns. Routing through core fixes that.
/// `delete_shown` is the dialogs' "Close and delete these too": the digest of
/// the list the dialog showed (`WorktreePreview::digest`). Absent, the files
/// git ignores that are no build output stay in the kept worktree. An answer
/// means that nothing was closed and nothing deleted, because another list is
/// there by now: this one.
#[tauri::command]
#[specta::specta]
pub async fn close_session(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    archive: bool,
    delete_shown: Option<String>,
) -> Result<Option<SessionDirty>, AppError> {
    match core.close_session_by_user(&session_id, archive, delete_shown).await? {
        Some(_) => Ok(None),
        None => session_dirty(&core.storage, &session_id).await.map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relay's Driver read groups the ordered `(session, slug)` rows: one view
    /// per session, every slug kept, in order.
    #[test]
    fn controller_rows_group_by_session() {
        let rows = vec![("a".to_string(), "driver".to_string()), ("a".to_string(), "second".to_string()), ("b".to_string(), "hands".to_string())];
        assert_eq!(group_controllers(rows), vec![
            ControllerSessionView { session_id: "a".into(), slugs: vec!["driver".into(), "second".into()], last: vec![] },
            ControllerSessionView { session_id: "b".into(), slugs: vec!["hands".into()], last: vec![] },
        ]);
        assert!(group_controllers(Vec::new()).is_empty());
    }

    /// A station's line is the Driver's own: the user's answer that came after
    /// it, and another participant's text, are not it (the seventh look's F3).
    #[tokio::test]
    async fn a_drivers_last_line_is_its_own_and_is_cut() {
        let (s, _) = setup().await;
        s.create_session("d", "a Driver", None).await.unwrap();
        s.ensure_session_roster("d", 2).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE slug = 'hands'")
            .execute(s.pool()).await.unwrap();
        assert_eq!(controller_sessions(&s).await.unwrap()[0].last, vec![], "it said nothing yet");
        let post = |origin: &'static str, slug: Option<&'static str>, text: String| {
            let s = s.clone();
            async move { s.post_to_channel("d", origin, slug, "text", text, None).await.unwrap() }
        };
        post("participant", Some("hands"), "é".repeat(1_200)).await;
        post("participant", Some("eyes"), "Read and clear.".into()).await;
        post("user", None, "Tray answer: yes".into()).await;
        let last = controller_sessions(&s).await.unwrap().remove(0).last;
        assert_eq!(last.iter().map(|m| (m.author.as_str(), m.content.chars().count())).collect::<Vec<_>>(), [("hands", LAST_LINE_CHARS)]);
    }

    async fn setup() -> (Arc<Storage>, Arc<SignalingBridge>) {
        let s = Arc::new(Storage::memory().await.unwrap());
        let b = SignalingBridge::new();
        (s, b)
    }

    /// The close dialogs' read: a session in a worktree of its own names the
    /// ignored files, one in the user's checkout names none, and changes in
    /// the worktree keep it whole.
    #[tokio::test]
    async fn the_close_dialog_reads_what_stays_and_what_goes() {
        let (s, _) = setup().await;
        let dir = tempfile::tempdir().unwrap();
        let (base, wt) = crate::core::worktree_close::worktree_with_a_report(dir.path(), "own");
        s.create_session("own", "t", Some(wt.to_str().unwrap())).await.unwrap();
        s.set_session_base_repo("own", Some(base.to_str().unwrap())).await.unwrap();
        s.create_session("direct", "t", Some(base.to_str().unwrap())).await.unwrap();
        s.create_session("bare", "t", None).await.unwrap();

        let own = session_dirty(&s, "own").await.unwrap();
        assert_eq!((own.has_repo, own.dirty_count), (true, 0));
        let seen = own.worktree.unwrap();
        assert_eq!((seen.files[0].name.as_str(), seen.build[0].name.as_str()), ("REPORT.md", "target/"));
        assert!(!seen.digest.is_empty(), "the word to delete names this list");
        assert!(session_dirty(&s, "direct").await.unwrap().worktree.is_none());
        let bare = session_dirty(&s, "bare").await.unwrap();
        assert!(!bare.has_repo && bare.worktree.is_none());

        std::fs::write(wt.join("wip.rs"), "").unwrap();
        let own = session_dirty(&s, "own").await.unwrap();
        assert_eq!(own.dirty_count, 1);
        assert_eq!(own.worktree.unwrap().kept_whole.as_deref(), Some("1 uncommitted change"));
    }

    /// Findings `07e1353d` / `0e5b3774`: both create paths return the session
    /// row RE-READ after the roster is seeded — the only place its
    /// `multi_participant` can be true. Bound before the seed, the row always
    /// says false. The dispatch path no longer binds the pre-seed row at all,
    /// so deleting the re-read does not compile; this pins the other half, the
    /// ORDER: a re-read moved above the seed compiles and would report every
    /// multi-participant session as solo.
    #[test]
    fn both_create_paths_re_read_the_session_after_seeding_it() {
        let code = include_str!("sessions.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let body_of = |name: &str| {
            let at = code
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} must exist"));
            let rest = &code[at..];
            // The NEAREST boundary: the next command, the next crate-private
            // async fn, or the test module — whichever comes first.
            let end = ["\n#[tauri::command]", "\npub(crate) async fn ", "\n#[cfg(test)]"]
                .iter()
                .filter_map(|b| rest[1..].find(b))
                .min()
                .map_or(rest.len(), |n| n + 1);
            rest[..end].to_string()
        };
        for (name, seeds) in [
            ("create_session_record", &["seed_session_roster(", "seed_default_roster("][..]),
            ("dispatch_session_inner", &["seed_dispatch_roster("][..]),
        ] {
            let body = body_of(name);
            let body = if name == "create_session_record" {
                let (driver, ordinary) = body.split_once("return Ok(session.into());")
                    .expect("Driver creation returns after reading its atomic record");
                let seed = driver.find("create_project_driver_record(").unwrap();
                let re_read = driver.find(".get_session(&id)").unwrap();
                assert!(seed < re_read, "the Driver re-read must follow its atomic record creation");
                ordinary
            } else {
                body.as_str()
            };
            let last_seed = seeds
                .iter()
                .filter_map(|s| body.rfind(s))
                .max()
                .unwrap_or_else(|| panic!("{name} must seed its roster"));
            let re_read = body
                .find(".get_session(&id)")
                .unwrap_or_else(|| panic!("{name} must re-read the session"));
            assert!(last_seed < re_read, "{name}: the re-read must follow the seed");
            assert_eq!(
                body.matches("let session =").count() + body.matches("let mut session =").count(),
                1,
                "{name}: the re-read is the only `session` binding"
            );
        }
    }

    /// `session:created` had exactly one emitter — `AppState::open_session`,
    /// the external driver's entry point — and that had had no caller since
    /// the driver was removed, so the event was never emitted in production
    /// while `Providers.tsx` and `PluginHost.tsx` (which relays it to plugins
    /// holding `list_sessions` as `sessions_changed`) waited for it. Nothing in
    /// this crate can build a `CoreAppState` (its constructor binds a port),
    /// so this pins the source: BOTH create paths call the emitter after the
    /// spawn attempt. Delete either call and this goes red.
    #[test]
    fn both_create_paths_announce_the_session() {
        let code = include_str!("sessions.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let body_of = |name: &str| {
            let at = code
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} must exist"));
            let rest = &code[at..];
            // The NEAREST boundary. Taking the first ALTERNATIVE that matched
            // ran `create_session`'s body on into `dispatch_session_inner`, so
            // deleting create_session's own call still found dispatch's.
            let end = ["\n#[tauri::command]", "\npub(crate) async fn ", "\n#[cfg(test)]"]
                .iter()
                .filter_map(|b| rest[1..].find(b))
                .min()
                .map_or(rest.len(), |n| n + 1);
            rest[..end].to_string()
        };
        for name in ["create_session", "dispatch_session_inner"] {
            let body = body_of(name);
            let emit = body.find("notify_session_created(").unwrap_or_else(|| {
                panic!("{name} must announce the session it created")
            });
            let spawn = body
                .find("ensure_session_started(")
                .unwrap_or_else(|| panic!("{name} must spawn"));
            assert!(
                spawn < emit,
                "{name}: the announcement must follow the spawn attempt, so an \
                 invalidate cannot race the handle registration"
            );
        }
    }

    /// **`SessionInfo.multi_participant` tracks the ROSTER, and distinguishes
    /// counts** — the property `sessions.rain_enabled` failed to hold.
    ///
    /// Filed by the reviewer (`07e1353d`, extended `0e5b3774`) after cutting the
    /// wire on both create paths: forcing the value false in `create_session`
    /// and deleting the correction in `dispatch_session_inner` each left the
    /// suite **fully green, 1239 passed**. The storage derivation was pinned and
    /// the view was pinned; the join between them was pinned by nothing — the
    /// "pin the wire, not the halves" shape the CL says has shipped here five
    /// times.
    ///
    /// It matters because this is the field that replaced `rain_enabled`, and
    /// `rain_enabled`'s defect (round-2 B3) was exactly a value that could not
    /// distinguish roster sizes: 2, 3 and 8 produced indistinguishable sessions.
    /// **Hence the one-participant row** — without it a hardcoded `true` passes.
    ///
    /// **Residue, stated** (same honesty as `seed_dispatch_roster`'s doc, and the
    /// same cause): neither command can be driven from the suite, because
    /// `CoreAppState`'s constructor binds a `SignalingServer` port. So what is
    /// pinned here is the derivation reaching the view. What is NOT pinned is
    /// each command re-reading the session AFTER seeding its roster — the
    /// ordering clippy's `unused mut` caught by accident. Closing that needs an
    /// integration test that binds a port.
    #[tokio::test]
    async fn the_session_view_reports_the_roster_it_actually_has() {
        let (s, _b) = setup().await;

        // Two participants: the seeded default roster.
        s.create_session("s-duo", "t", None).await.unwrap();
        let seeded = s
            .ensure_session_roster("s-duo", crate::storage::MAX_SESSION_PARTICIPANTS)
            .await
            .unwrap();
        assert!(seeded >= 2, "fixture needs a multi-participant roster, got {seeded}");
        let view: SessionInfo = s.get_session("s-duo").await.unwrap().unwrap().into();
        assert!(
            view.multi_participant,
            "a session with {seeded} participants must not report as solo"
        );

        // One participant: the same query, the opposite answer. A constant fails.
        s.create_session("s-solo", "t", None).await.unwrap();
        assert_eq!(s.ensure_session_roster("s-solo", 1).await.unwrap(), 1);
        let view: SessionInfo = s.get_session("s-solo").await.unwrap().unwrap().into();
        assert!(
            !view.multi_participant,
            "a one-participant session must report as solo"
        );

        // And a roster that GROWS flips it, so the value cannot be cached at
        // create time — which is exactly what the dropped column did.
        //
        // Grown by INSERT rather than by `ensure_session_roster`, because that
        // method is idempotent and early-returns on a session that already has
        // a roster; asking it for more does not add any. (Learned by writing
        // this the obvious way first and watching it fail.)
        s.create_session("s-grow", "t", None).await.unwrap();
        s.ensure_session_roster("s-grow", 1).await.unwrap();
        let before: SessionInfo = s.get_session("s-grow").await.unwrap().unwrap().into();
        assert!(!before.multi_participant, "starts solo");
        sqlx::query(
            "INSERT INTO session_participants \
             (session_id, slug, display_name, turn_position, enabled) \
             VALUES ('s-grow', 'eyes', 'EYES', 1, 1)",
        )
        .execute(s.pool())
        .await
        .unwrap();
        let after: SessionInfo = s.get_session("s-grow").await.unwrap().unwrap().into();
        assert!(
            after.multi_participant,
            "the same session must re-answer once its roster grew — a value \
             cached at create time could not"
        );
    }

    /// **The dialog-less create seeds the size it was asked for** (round-2 B3).
    ///
    /// The first fix threaded a count into `dispatch_session_inner` and let it
    /// reach only `multi_participant = wanted > 1`; the reviewer replaced the count
    /// with a hardcoded `2` and the whole suite stayed green, because nothing
    /// distinguished 2 from 3 from 8. This is the join that cut exercised.
    #[tokio::test]
    async fn a_dialog_less_create_seeds_the_count_it_was_given() {
        let (s, _b) = setup().await;
        for i in 0..4 {
            s.create_role(&crate::storage::RoleDraft {
                display_name: format!("EXTRA{i}"),
                capabilities: "[\"read_channel\"]".into(),
                participation_mode: "active".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        // Distinct sizes, because one size cannot tell "honours the count" from
        // "seeds whatever exists".
        // Indexed, not keyed by `expect` — `None` and `Some(1)` share an
        // expectation and would collide on the session id.
        for (i, (wanted, expect)) in [(None, 1usize), (Some(1), 1), (Some(2), 2), (Some(4), 4)]
            .into_iter()
            .enumerate()
        {
            let id = format!("s-case-{i}");
            s.create_session(&id, "t", None).await.unwrap();
            let seeded = seed_dispatch_roster(&s, &id, wanted).await.unwrap();
            assert_eq!(seeded, expect, "asked for {wanted:?}");
            assert_eq!(
                s.participants_for_session(&id).await.unwrap().len(),
                expect,
                "roster rows for {wanted:?}"
            );
        }

        // Absent means the product default of ONE, not "the whole roster" —
        // the rc3 D13 rule this path is the last caller of.
        s.create_session("s-default", "t", None).await.unwrap();
        assert_eq!(seed_dispatch_roster(&s, "s-default", None).await.unwrap(), 1);
    }

    /// rc3 **P1**: the three ways a prompt can be absent are three different
    /// sentences, and none of them is an empty pane.
    ///
    /// The failure this guards is the one the task doc names: a viewer that
    /// renders blank when the file is gone teaches the user that the prompt is
    /// empty, which is the opposite of what P1 exists to show. Asserted through
    /// `prompt_view` for the usual reason — the command takes `tauri::State`.
    #[test]
    fn an_absent_prompt_says_which_absence_it_is() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("hands-system-prompt.txt");
        std::fs::write(&path, "ROLE PROSE\n\n## Context Library\n").unwrap();

        let present = prompt_view(PromptSource::File(&path), "hands");
        assert_eq!(present.slug, "hands");
        assert_eq!(
            present.content.as_deref(),
            Some("ROLE PROSE\n\n## Context Library\n")
        );
        assert_eq!(present.bytes, 31);
        assert!(present.unavailable.is_none());

        // Each empty case names its own cause, and none of them carries content.
        let dead = prompt_view(PromptSource::SessionNotLive, "hands");
        let unspawned = prompt_view(PromptSource::NotSpawned, "eyes");
        let unreadable = prompt_view(PromptSource::File(&dir.path().join("gone.txt")), "hands");
        for view in [&dead, &unspawned, &unreadable] {
            assert!(view.content.is_none(), "an unavailable prompt carried content");
            assert_eq!(view.bytes, 0);
            assert!(
                view.unavailable.as_deref().is_some_and(|r| !r.trim().is_empty()),
                "an unavailable prompt gave no reason"
            );
        }
        assert_ne!(
            dead.unavailable, unspawned.unavailable,
            "a closed session and a participant that never spawned read the same"
        );
        assert!(
            unspawned.unavailable.as_deref().unwrap().contains("eyes"),
            "the reason must name the participant it is about"
        );
        assert!(
            unreadable.unavailable.as_deref().unwrap().contains("gone.txt"),
            "a read failure must name the file it could not read"
        );
    }

    /// A stored reading carries the point a context of its window is compacted
    /// at, by the participant's model row. One that reported no window carries
    /// none, nor does one whose participant is not in the roster or on Codex.
    #[tokio::test]
    async fn a_stored_reading_says_where_its_context_is_compacted() {
        use crate::agents::spawn::{ContextReport, ContextVerdict};
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        for (id, model, runtime) in [("a", "claude-opus-5-6", "claude_code"), ("b", "vendor/model", "claude_code"), ("c", "gpt", "codex")] {
            sqlx::query("INSERT INTO models (id, display_name, provider, model_name, runtime) VALUES (?, ?, 'p', ?, ?)")
                .bind(id)
                .bind(id)
                .bind(model)
                .bind(runtime)
                .execute(storage.pool())
                .await
                .unwrap();
        }
        let role_id = storage.role_by_slug("eyes").await.unwrap().unwrap().id;
        let draft = |id: &str| crate::storage::ParticipantDraft { role_id, model_id: Some(id.into()), ..Default::default() };
        storage.seed_session_roster("s1", &[draft("a"), draft("b"), draft("c")]).await.unwrap();
        let usable = |model: &str| ContextReport {
            model: Some(model.into()),
            used_tokens: Some(300_000),
            reported_window: Some(1_000_000),
            verdict: ContextVerdict::Usable,
        };
        for (slug, model, at) in [
            ("eyes", "claude-opus-5-6[1m]", Some(367_000)),
            ("eyes-2", "vendor/model", Some(967_000)),
            ("eyes-3", "gpt", None),
            ("gone", "claude-opus-5-6", None),
        ] {
            // An earlier model's reading is not reckoned by today's row.
            storage.record_context_reading("s1", slug, &usable("claude-sonnet-4-6")).await.unwrap();
            storage.record_context_reading("s1", slug, &usable(model)).await.unwrap();
            storage.record_context_reading("s1", slug, &ContextReport::none(ContextVerdict::NoWindow)).await.unwrap();
            let views = context_reading_views(&storage, "s1", slug).await.unwrap();
            assert_eq!(views.iter().map(|v| v.compacts_at).collect::<Vec<_>>(), [None, at, None], "{slug}");
        }
    }

    /// The read side of the rc3 contract, on real rows.
    ///
    /// Asserted through the same body the command runs (`participant_views`),
    /// because a `#[tauri::command]` takes `tauri::State`, which cannot be built
    /// in a unit test — the convention `resolve_participant_picks` already
    /// follows.
    #[tokio::test]
    async fn participant_views_are_turn_ordered_and_name_no_agent() {
        let (storage, _b) = setup().await;
        storage.create_session("s1", "t", None).await.unwrap();
        sqlx::query(
            "INSERT INTO models (id, display_name, provider, model_name) \
             VALUES ('m-opus', 'Claude Opus 5', 'anthropic', 'claude-opus-5')",
        )
        .execute(storage.pool())
        .await
        .unwrap();
        let hands = storage.role_by_slug("hands").await.unwrap().unwrap();
        let eyes = storage.role_by_slug("eyes").await.unwrap().unwrap();
        storage
            .seed_session_roster(
                "s1",
                &[
                    crate::storage::ParticipantDraft {
                        role_id: hands.id,
                        model_id: Some("m-opus".into()),
                        ..Default::default()
                    },
                    crate::storage::ParticipantDraft { role_id: eyes.id, ..Default::default() },
                ],
            )
            .await
            .unwrap();

        let views = participant_views(&storage, "s1").await.unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].turn_position, 0);
        assert_eq!(views[0].slug, "hands");
        assert_eq!(views[0].role_display_name.as_deref(), Some("HANDS"));
        assert_eq!(views[0].model_display_name.as_deref(), Some("Claude Opus 5"));
        assert_eq!(views[0].participation_mode, "active");
        assert!(views[0].enabled);
        // The second row picked no model, and its role has no default either, so
        // the model half is genuinely absent — `null`, not an invented string.
        assert_eq!(views[1].slug, "eyes");
        assert_eq!(views[1].role_display_name.as_deref(), Some("EYES"));
        assert_eq!(views[1].model_display_name, None);

        // The display rule, over exactly the halves this command returns. The
        // frontend joins them the same way (`frontend/src/lib/participants.ts`
        // `participantLabel`); this is the shared implementation.
        //
        // **`label` is asserted as a DIFFERENCE between the two rows, not as a
        // constant** (round-4 F1, and the same argument
        // `participant_views_carry_the_rows_effort_and_ultracode` makes below).
        // Every row here passed `label: None` until round 4, so the assertion
        // could not separate "the label was honoured" from "the label was
        // ignored" — and the frontend half had no label branch at all for as
        // long as this test was green. One labelled row and one unlabelled is
        // what makes the claim above checkable.
        sqlx::query("UPDATE session_participants SET label = 'Driver' WHERE slug = 'hands'")
            .execute(storage.pool())
            .await
            .unwrap();
        let views = participant_views(&storage, "s1").await.unwrap();
        assert_eq!(views[0].label.as_deref(), Some("Driver"), "the row's label reaches the view");
        assert_eq!(views[1].label, None, "the unlabelled row stays unlabelled");
        assert_eq!(
            crate::storage::participant_display_name(
                views[0].role_display_name.as_deref(),
                views[0].model_display_name.as_deref(),
                &views[0].slug,
                views[0].label.as_deref(),
            ),
            "Driver · Claude Opus 5",
            "the label replaces the role half and the model suffix survives"
        );
        sqlx::query("UPDATE session_participants SET label = NULL WHERE slug = 'hands'")
            .execute(storage.pool())
            .await
            .unwrap();
        let views = participant_views(&storage, "s1").await.unwrap();
        assert_eq!(
            crate::storage::participant_display_name(
                views[0].role_display_name.as_deref(),
                views[0].model_display_name.as_deref(),
                &views[0].slug,
                views[0].label.as_deref(),
            ),
            "HANDS · Claude Opus 5"
        );
        assert_eq!(
            crate::storage::participant_display_name(
                views[1].role_display_name.as_deref(),
                views[1].model_display_name.as_deref(),
                &views[1].slug,
                views[1].label.as_deref(),
            ),
            "EYES",
            "no model means the role alone, never a placeholder"
        );

        // A participant with no role is `null` rather than an error — the row is
        // still real and still has a handle to render. `role_id` is nullable and
        // FK-constrained, so this (not a dangling id) is how "no role" occurs.
        sqlx::query("UPDATE session_participants SET role_id = NULL WHERE slug = 'eyes'")
            .execute(storage.pool())
            .await
            .unwrap();
        let views = participant_views(&storage, "s1").await.unwrap();
        assert_eq!(views[1].role_display_name, None);
        assert_eq!(
            crate::storage::participant_display_name(None, None, &views[1].slug, None),
            "eyes",
            "with both halves gone the slug is the last resort"
        );

        // rc3 D10's line, on the payload the UI actually renders.
        for v in &views {
            for banned in ["Brian", "Rain"] {
                assert!(!v.slug.contains(banned));
                assert!(!v.role_display_name.as_deref().unwrap_or_default().contains(banned));
                assert!(!v.model_display_name.as_deref().unwrap_or_default().contains(banned));
            }
        }
    }

    /// **The dialog's per-participant effort + ultracode become readable.**
    ///
    /// The New Session dialog writes both onto the participant row (rc3 D12)
    /// and spawn reads them from there, but nothing could read them BACK — so
    /// the session view could not show what a running participant was actually
    /// spawned with. Two nullable fields on the row the view already returns;
    /// the columns predate this (0044).
    #[tokio::test]
    async fn participant_views_carry_the_rows_effort_and_ultracode() {
        let (storage, _b) = setup().await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", MAX_SESSION_PARTICIPANTS).await.unwrap();
        let roster = storage.participants_for_session("s1").await.unwrap();

        // Only the first row is given knobs, so the assertion is a DIFFERENCE
        // between rows rather than a constant the view could invent.
        storage
            .set_participant_spawn_knobs(roster[0].id, Some("xhigh"), Some(true))
            .await
            .unwrap();

        let views = participant_views(&storage, "s1").await.unwrap();
        assert_eq!(views[0].effort.as_deref(), Some("xhigh"));
        assert_eq!(views[0].ultracode, Some(true));
        assert_eq!(
            views[1].effort, None,
            "a row that chose nothing inherits — null, not a guessed default"
        );
        assert_eq!(views[1].ultracode, None);
    }

    #[tokio::test]
    async fn placement_repo_less_and_blank_are_direct_none() {
        let (storage, _b) = setup().await;
        let dd = std::path::Path::new("/dd");
        assert_eq!(
            resolve_session_placement(&storage, dd, "s-1", None, None).await,
            (None, None)
        );
        assert_eq!(
            resolve_session_placement(&storage, dd, "s-1", Some("  ".into()), None).await,
            (None, None)
        );
    }

    #[tokio::test]
    async fn placement_non_git_dir_is_direct() {
        let (storage, _b) = setup().await;
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("plain");
        std::fs::create_dir(&repo).unwrap();
        let got = resolve_session_placement(
            &storage,
            std::path::Path::new("/dd"),
            "s-1",
            Some(repo.to_string_lossy().into_owned()),
            None,
        )
        .await;
        assert_eq!(got.0.as_deref(), repo.to_str());
        assert_eq!(got.1, None);
    }

    #[tokio::test]
    async fn placement_git_repo_defaults_to_worktree_and_honors_optout() {
        let (storage, _b) = setup().await;
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("myproj");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let repo_s = repo.to_string_lossy().into_owned();
        let dd = std::path::Path::new("/dd");

        // Default (setting unset) → worktree placement, basename preserved.
        let (working, base) =
            resolve_session_placement(&storage, dd, "s-wt", Some(repo_s.clone()), None).await;
        assert_eq!(base.as_deref(), Some(repo_s.as_str()));
        // The worktree path is a native filesystem path (`\` on Windows);
        // normalize separators for the cross-platform substring assertion.
        let w = working.unwrap().replace('\\', "/");
        assert!(w.contains(".local/worktrees/s-wt"), "got {w}");
        assert!(w.ends_with("myproj"), "got {w}");

        // Explicit per-session opt-out wins.
        let got =
            resolve_session_placement(&storage, dd, "s-d", Some(repo_s.clone()), Some(false))
                .await;
        assert_eq!(got, (Some(repo_s.clone()), None));

        // worktree_default = "0" flips the unset default to direct.
        storage
            .set_setting(crate::storage::WORKTREE_DEFAULT_KEY, "0")
            .await
            .unwrap();
        let got = resolve_session_placement(&storage, dd, "s-e", Some(repo_s.clone()), None).await;
        assert_eq!(got, (Some(repo_s.clone()), None));
        // …and an explicit opt-IN overrides the "0" setting.
        let (_, base) =
            resolve_session_placement(&storage, dd, "s-f", Some(repo_s.clone()), Some(true)).await;
        assert_eq!(base.as_deref(), Some(repo_s.as_str()));
    }

    #[tokio::test]
    async fn create_and_get_session_roundtrip() {
        let (storage, bridge) = setup().await;
        storage
            .create_session("s1", "Hello", Some("/tmp/repo"))
            .await
            .unwrap();
        bridge
            .register_session("s1".to_string(), Some("bot-hq".to_string()))
            .await;
        let fetched = storage.get_session("s1").await.unwrap().unwrap();
        let info: SessionInfo = fetched.into();
        assert_eq!(info.id, "s1");
        assert_eq!(info.title, "Hello");
        assert_eq!(info.working_repo_path.as_deref(), Some("/tmp/repo"));
        assert!(!info.archived);
    }

    #[tokio::test]
    async fn list_sessions_returns_active_only() {
        let (storage, _bridge) = setup().await;
        storage.create_session("s1", "A", None).await.unwrap();
        storage.create_session("s2", "B", None).await.unwrap();
        storage.close_session("s2", true).await.unwrap();

        let list = storage.list_active_sessions().await.unwrap();
        let ids: Vec<String> = list.into_iter().map(|s| s.id).collect();
        assert!(ids.contains(&"s1".to_string()));
    }

    // ---- rc3: the New Session dialog picks participants ------------------

    fn pick(role_id: i64, model_id: Option<&str>) -> ParticipantPick {
        ParticipantPick {
            role_id,
            model_id: model_id.map(str::to_string),
            effort: None,
            ultracode: None,
            color: None,
            label: None,
        }
    }

    async fn role_with_mode(storage: &Storage, name: &str, mode: &str) -> i64 {
        storage
            .create_role(&crate::storage::RoleDraft {
                display_name: name.into(),
                capabilities: "[\"read_channel\"]".into(),
                participation_mode: mode.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn picks_carry_a_model_and_per_participant_spawn_knobs() {
        // rc3 D12: the dialog's effort section was two fixed blocks keyed on an
        // agent name; it is one select per participant ROW now, and the value
        // has to reach that row or the select changes nothing.
        let (storage, _b) = setup().await;
        sqlx::query("INSERT OR IGNORE INTO models (id, display_name, provider, model_name) VALUES ('opus', 'Opus', 'anthropic', 'opus'), ('sonnet', 'Sonnet', 'anthropic', 'sonnet')")
            .execute(storage.pool()).await.unwrap();
        let hands = storage.role_by_slug("hands").await.unwrap().unwrap();
        let eyes = storage.role_by_slug("eyes").await.unwrap().unwrap();

        let mut picks = vec![pick(hands.id, Some("opus")), pick(eyes.id, Some("sonnet"))];
        picks[0].effort = Some("max".into());
        picks[0].ultracode = Some(true);
        picks[1].effort = Some("low".into());
        let roster = resolve_participant_picks(&storage, &picks, &Default::default())
            .await
            .unwrap();
        assert!(roster.multi_participant, "two participants is not a solo session");
        assert_eq!(roster.drafts.len(), 2);
        assert_eq!(roster.drafts[0].model_id.as_deref(), Some("opus"));
        assert_eq!(roster.drafts[0].effort.as_deref(), Some("max"));
        assert_eq!(roster.drafts[0].ultracode, Some(true));
        assert_eq!(roster.drafts[1].model_id.as_deref(), Some("sonnet"));
        assert_eq!(roster.drafts[1].effort.as_deref(), Some("low"));
        assert_eq!(roster.drafts[1].ultracode, None, "an unset knob inherits");

        // The pre-D12 per-agent fields still land on slots 0 and 1 when the row
        // says nothing, so a caller that has not been updated keeps working.
        let legacy = SessionCreateOptions {
            slot0_effort: Some("high".into()),
            slot1_effort: Some("none".into()),
            slot0_ultracode: Some(false),
            ..Default::default()
        };
        let inherited = resolve_participant_picks(
            &storage,
            &[pick(hands.id, None), pick(eyes.id, None)],
            &legacy,
        )
        .await
        .unwrap();
        assert_eq!(inherited.drafts[0].effort.as_deref(), Some("high"));
        assert_eq!(inherited.drafts[0].ultracode, Some(false));
        assert_eq!(inherited.drafts[1].effort.as_deref(), Some("none"));

        let solo = resolve_participant_picks(&storage, &[pick(hands.id, None)], &Default::default())
            .await
            .unwrap();
        assert!(!solo.multi_participant, "one participant is a solo session");
    }

    #[tokio::test]
    async fn a_pick_without_a_model_takes_the_roles_default() {
        // D8's fallback has to be applied HERE and not only in storage: the
        // session column spawn reads is written from this value, so leaving it
        // NULL would silently spawn the agent-config model instead of the one
        // the Roles tab names.
        let (storage, _b) = setup().await;
        sqlx::query("INSERT OR IGNORE INTO models (id, display_name, provider, model_name) VALUES ('chosen', 'Chosen', 'anthropic', 'chosen')")
            .execute(storage.pool()).await.unwrap();
        let role = storage
            .create_role(&crate::storage::RoleDraft {
                display_name: "Reviewer".into(),
                capabilities: "[\"read_channel\"]".into(),
                participation_mode: "active".into(),
                default_model_id: Some("role-default".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let inherited =
            resolve_participant_picks(&storage, &[pick(role.id, None)], &Default::default())
                .await
                .unwrap();
        assert_eq!(inherited.drafts[0].model_id.as_deref(), Some("role-default"));

        let overridden =
            resolve_participant_picks(&storage, &[pick(role.id, Some("chosen"))], &Default::default())
                .await
                .unwrap();
        assert_eq!(overridden.drafts[0].model_id.as_deref(), Some("chosen"));
    }

    #[tokio::test]
    async fn a_roster_the_runtime_cannot_run_is_refused() {
        let (storage, _b) = setup().await;
        let hands = storage.role_by_slug("hands").await.unwrap().unwrap();
        let opts = SessionCreateOptions::default();

        assert!(
            resolve_participant_picks(&storage, &[], &opts).await.is_err(),
            "a session with nobody in it"
        );
        // THREE is now fine — rc3 D10 made spawn iterate the roster instead of
        // naming two rows — so the refusal has to be tested at the actual cap.
        let three = vec![pick(hands.id, None), pick(hands.id, None), pick(hands.id, None)];
        assert!(
            resolve_participant_picks(&storage, &three, &opts).await.is_ok(),
            "three participants is a session the runtime can now spawn"
        );
        let too_many: Vec<ParticipantPick> = (0..MAX_SESSION_PARTICIPANTS + 1)
            .map(|_| pick(hands.id, None))
            .collect();
        assert!(
            resolve_participant_picks(&storage, &too_many, &opts).await.is_err(),
            "more participants than the cap allows"
        );
        assert!(
            resolve_participant_picks(&storage, &[pick(9999, None)], &opts).await.is_err(),
            "a role id that names nothing"
        );

        // rc3 D17: an `on_mention` participant is a legal invite — spawned,
        // skipped by the ring, handed a turn when the user names it.
        let summonable = role_with_mode(&storage, "Specialist", "on_mention").await;
        assert!(
            resolve_participant_picks(
                &storage,
                &[pick(hands.id, None), pick(summonable, None)],
                &opts
            )
            .await
            .is_ok(),
            "a summonable participant alongside an active one is a legal roster"
        );
        // …but it is not IN the rotation, so it cannot be the only member. A
        // roster of nothing but summonable participants has an empty ring, which
        // `all_active_voted_done` reports as vacuously done: a session finished
        // before it starts, with nobody to name anyone into it.
        let refused = resolve_participant_picks(&storage, &[pick(summonable, None)], &opts)
            .await
            .expect_err("an all-summonable roster has nobody in the turn rotation");
        assert!(
            refused.to_string().contains("turn rotation"),
            "refused for the wrong reason: {refused}"
        );

        // The picker lists live roles only, so an archived pick means the
        // dialog was open while the Roles tab archived it.
        let archived = role_with_mode(&storage, "Retired", "active").await;
        storage.set_role_archived(archived, true).await.unwrap();
        assert!(
            resolve_participant_picks(&storage, &[pick(archived, None)], &opts).await.is_err(),
            "a role the user removed"
        );
    }
}
