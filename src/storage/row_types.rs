//! Row types for the storage layer.

use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// What kind of payload a message holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// Plain prose. `content` is the text.
    Text,
    /// Agent invoked a tool. `content` is JSON: `{ "name": "...", "args": {...}, "tool_use_id": "..." }`.
    ToolUse,
    /// Tool returned. `content` is JSON: `{ "tool_use_id": "...", "output": "..." }`.
    ToolResult,
    /// IPAV phase advance, persisted as synthetic `author=user` message so the chat reads coherently.
    PhaseChange,
    /// Host-emitted notice (e.g. the idle-unflagged watchdog nudging HANDS).
    /// Persisted as synthetic `author=user` like `PhaseChange` — the CHECK
    /// constraint on `messages.author` has no host author, and the chat should
    /// attribute host actions to neither agent.
    SystemNotice,
    /// Host instruction that restarts the rotation, such as close-out.
    /// Rendered as a host row, but unlike a passive notice it separates the
    /// UI's turn age and tool indicators from the preceding run.
    SystemPrompt,
    /// Orientation, from the BOOT phase before the ring starts (rc3 **D21**):
    /// the primer the host hands every participant, and whatever each says while
    /// reading it.
    ///
    /// **Persisted and shown to the USER, but never delivered to a peer.** D21:
    /// *"Three near-identical 'CL loaded for cognotify' rows are exactly the
    /// noise the channel does not need, and a peer reading them learns
    /// nothing."* The exclusion is one entry in `channel_page`'s existing
    /// `kind NOT IN (…)` filter (rc3 D19a), which applies only to a peer's
    /// backlog read — the UI reads the whole channel and sees these.
    ///
    /// Needs no migration: `messages.kind` carries no CHECK constraint, unlike
    /// `messages.author`.
    Boot,
}

impl MessageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            MessageKind::Text => "text",
            MessageKind::ToolUse => "tool_use",
            MessageKind::ToolResult => "tool_result",
            MessageKind::PhaseChange => "phase_change",
            MessageKind::SystemNotice => "system_notice",
            MessageKind::SystemPrompt => "system_prompt",
            MessageKind::Boot => "boot",
        }
    }

    /// The inverse of [`as_str`](Self::as_str); `None` for a string that
    /// names no kind. Read through the derived `Deserialize`, so a variant
    /// added later parses without anyone remembering to list it here.
    pub fn parse(s: &str) -> Option<Self> {
        use serde::de::IntoDeserializer;
        let de: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
            s.into_deserializer();
        Self::deserialize(de).ok()
    }
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub working_repo_path: Option<String>,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub archived: i64,
    /// The model each SPAWN SLOT ran with, frozen at spawn so the chat header
    /// shows what the session actually started on. Slot-indexed, and only two
    /// of them: a third participant's spawn model is recorded nowhere, which is
    /// a real limit of this shape rather than an oversight — see
    /// `spawn_model_slots_round_trip_and_slot_two_is_a_silent_no_op`.
    pub slot0_model_at_spawn: Option<String>,
    pub slot1_model_at_spawn: Option<String>,
    /// Does this session run more than one participant?
    ///
    /// **Computed in SQL from `session_participants`, not stored.** It used to
    /// be a `rain_enabled` column written from `seeded > 1` at one site — a
    /// cached count of the roster, and therefore a second source of truth free
    /// to disagree with the rows it summarised. That is the shape behind round
    /// 2's B3, where a boolean that could not carry a count made rosters of 2,
    /// 3 and 8 produce identical sessions. Derived, the roster is the only
    /// place the answer lives.
    pub multi_participant: bool,
    /// The user's main repo when this session runs in an isolated git
    /// worktree (then `working_repo_path` is the worktree). NULL = session
    /// runs directly in `working_repo_path`.
    pub base_repo_path: Option<String>,
    /// The plugin that created this session via the `plugin_sessions`
    /// capability, or NULL for user/agent/driver-created sessions. The
    /// ownership anchor: a plugin may drive ONLY sessions whose
    /// `created_by_plugin` equals its own id (see `require_owned_session`).
    pub created_by_plugin: Option<String>,
    /// When the session was last REOPENED from closed (0081), RFC3339-Z; NULL
    /// until the first reopen. The bound an agent's close approval must
    /// postdate: an Approve given before a reopen is void, as the REOPENED
    /// notice has always said and two agents ignored.
    #[serde(default)]
    #[sqlx(default)]
    pub reopened_at: Option<String>,
    /// The project this session currently serves as its built-in Driver.
    #[serde(default)]
    #[sqlx(default)]
    pub driver_of: Option<String>,
}

/// `Session` plus a cheap latest-text-message preview, for the dashboard
/// session list (Quickview). Built only by
/// `list_active_sessions_with_preview`; the plain `Session` row type stays
/// unchanged so the other `query_as::<_, Session>` sites (`get_session`,
/// `list_closed_sessions`) keep compiling without a preview column.
#[derive(Debug, Clone, FromRow)]
pub struct SessionWithPreview {
    #[sqlx(flatten)]
    pub session: Session,
    /// First 200 chars of the most recent `kind='text'` message, or None when
    /// the session has no text messages yet.
    pub last_message: Option<String>,
    /// Author of that latest text message: `'user'` or a participant slug
    /// (`'hands'`, `'eyes'`, `'eyes-2'`, …). Was `'user' | 'brian' | 'rain'`
    /// when a two-party `Author` enum bounded it.
    pub last_author: Option<String>,
    /// When that message was posted.
    pub last_message_at: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub session_id: String,
    pub author: String,
    pub kind: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct AgentConfig {
    pub agent_name: String,
    pub provider: String,
    pub model_name: String,
    pub base_url: Option<String>,
    pub auth_token: Option<String>,
    pub updated_at: String,
    /// Context window in tokens, when the user has told us. `None` = unknown.
    /// Set from the chosen [`Model`]; persisted on `agent_configs` since 0038.
    ///
    /// **Nothing reads this today.** Its only consumer was the native loop's own
    /// context accounting, deleted with that runtime (rc3 D9) — on claude-code
    /// the meter comes from the CLI's own `contextWindow` report
    /// (`agents::events`), not from here. Kept because the column is still
    /// written and this phase writes no migration.
    #[serde(default)]
    #[sqlx(default)]
    pub context_window: Option<i64>,
    /// claude-code settings to merge into `--settings` at spawn, copied from
    /// the chosen [`Model`]. `agent_configs` has no such column, so a row read
    /// from that table always carries `None` — the per-agent fallback path
    /// predates the registry and gets no injection.
    #[serde(default)]
    #[sqlx(default)]
    pub cli_settings: Option<String>,
    /// The Claude config dir this model's subscription is signed in under
    /// (`CLAUDE_CONFIG_DIR`), copied from the chosen [`Model`]; `None`/blank =
    /// the CLI's default `~/.claude`. The `agent_configs` fallback tier has no
    /// such column and always carries `None`.
    #[serde(default)]
    #[sqlx(default)]
    pub claude_config_dir: Option<String>,
    /// The connector, copied from the chosen [`Model`] (`claude_code` |
    /// `codex`, 0102). `agent_configs` has no such column, so a row from that
    /// tier carries `""`, which [`AgentConfig::runtime`] reads as claude-code —
    /// the only connector that tier has ever spawned.
    #[serde(default)]
    #[sqlx(default)]
    pub runtime: String,
}

/// A saved model in the user-managed registry (`models` table). Bundles the
/// provider + model id + optional gateway (`base_url`) and credential
/// (`auth_token`) an agent spawns with. Referenced by id from session-create.
///
/// **`models.native` is deliberately absent.** The column still exists (0036)
/// and still carries whatever the user last ticked, but rc3 D9 deleted the
/// runtime it selected, so nothing reads it and this struct does not project it.
/// Dropping the column would need a migration; the user is starting the database
/// over, so it is left in place and unread rather than migrated away.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Model {
    /// Picker preference; ordinary model saves and spawn fingerprints ignore it.
    #[serde(default)]
    #[sqlx(default)]
    pub favorite: bool,
    pub id: String,
    pub display_name: String,
    pub provider: String,
    pub model_name: String,
    pub base_url: Option<String>,
    pub auth_token: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Context window in tokens. `None` = unknown — never guessed.
    ///
    /// Read by one thing: the pump compares it with the window the CLI
    /// reports and posts a notice when they disagree (a model the CLI's
    /// catalog does not know silently gets 200k). Never a meter denominator.
    #[serde(default)]
    pub context_window: Option<i64>,
    /// claude-code settings merged into the `--settings` JSON at spawn — a JSON
    /// object, or `None`. First use: `modelOverrides`, so a model id newer
    /// than the installed CLI's catalog keeps its real window (0079).
    #[serde(default)]
    #[sqlx(default)]
    pub cli_settings: Option<String>,
    /// The Claude config dir (`CLAUDE_CONFIG_DIR`) a participant on this row
    /// is spawned with — the account it bills, when the row has no gateway
    /// credential. `None`/blank = the CLI's default `~/.claude`. An absolute
    /// path, stored as typed (minus a trailing slash): the string IS the
    /// account's credential slot, so it is never canonicalized (0090).
    #[serde(default)]
    #[sqlx(default)]
    pub claude_config_dir: Option<String>,
    /// The connector a participant on this row runs through — a
    /// `agents::runtime::Runtime` column value (`claude_code` | `codex`),
    /// `NOT NULL DEFAULT 'claude_code'` since 0102. Kept as the raw string
    /// here (the row is the wire shape); `Model::runtime()` parses it, with
    /// blank or unknown reading as claude-code. For a `codex` row
    /// `claude_config_dir` is the Codex home (`CODEX_HOME`).
    #[serde(default)]
    #[sqlx(default)]
    pub runtime: String,
}

impl Model {
    /// The connector this row spawns through (blank / unknown = claude-code).
    pub fn runtime(&self) -> crate::agents::runtime::Runtime {
        crate::agents::runtime::Runtime::from_column(&self.runtime)
    }
}

impl AgentConfig {
    /// The connector this config spawns through (blank / unknown = claude-code).
    pub fn runtime(&self) -> crate::agents::runtime::Runtime {
        crate::agents::runtime::Runtime::from_column(&self.runtime)
    }
}

/// Surface type of a question parked for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// `ask_user_choice` — has a fixed set of options.
    Choice,
    /// A GATE — a parked `action_gate` command, a push gate, a reviewer-down
    /// override request, an agent's `request_approval`: policy-initiated
    /// (an approval context at insert), answered on the spot in the gate slot
    /// rather than the tray, and the marker that LATCHES the ring (D35) and
    /// lifts it again. Any menu: the host's gates carry the canonical
    /// `["Approve","Reject"]` (one-click buttons; only that literal `Approve`
    /// runs a parked command); an agent's `request_approval` may carry its own
    /// labels, which the gate slot renders as-is (round 11 — the marker used to
    /// require the canonical menu while the latch did not, so a custom-labelled
    /// approval latched a gate nothing could lift). Written at insert since
    /// round 8; rows parked before that carry `choice` with the gate menu, which
    /// is why every reader goes through
    /// [`is_gate_row`](crate::storage::is_gate_row) (kind, or the legacy
    /// `choice` + menu shape), not the kind alone.
    Approval,
    /// An agent's `request_approval` (round 12 — the user's split: "request_approval
    /// is tray parkable, approval_gates are session blockers"): an approval
    /// CONTEXT at insert (so the pick is audited in violations.jsonl) but a
    /// TRAY item — any menu, the agent's own labels, answered in the Tray tab
    /// like a question, latching nothing. Distinct from [`Self::Approval`] by
    /// ORIGIN: the host's gates (a Tool-Gate park, the push hook, the
    /// reviewer-down override) block the session; an agent's request does not.
    Request,
    /// An AGENT's close of the session, parked for the user's word (0081): a
    /// GATE like [`Self::Approval`] — canonical `["Approve","Reject"]`, the
    /// gate slot, latches the ring — whose Approve closes the session instead
    /// of running a command. Its own kind so the resolve path can tell it from
    /// a command gate durably (a `command_text` sentinel would be executed as a
    /// shell command by the post-restart path). Only answering this card can
    /// request a close; its old answer never authorizes another tool call.
    Close,
    // Round 11 removed two variants nothing produced or consumed: `OpenAsk`
    // (`"open_ask"` — never written), and `Halt` (`"halt"` — a
    // `mark_awaiting_user` row until rc3 D35 moved the halt to the session
    // slot). This enum is WRITE-side only — `SessionTrayEntry.kind` is a plain
    // `String` and readers compare literals — so legacy `"halt"` rows in the
    // archive still read fine: the frontend's `isTrayItem` and every reader
    // treat that literal as "not a tray item", and the boot GC retires them.
}

impl QuestionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            QuestionKind::Choice => "choice",
            QuestionKind::Approval => "approval",
            QuestionKind::Request => "request",
            QuestionKind::Close => "close",
        }
    }
}

/// A row from the `session_tray` table. Mirrors a tray item the agent has
/// surfaced to the user — a question, an approval, an action_gate gated
/// command — via the per-session tray. (`kind = "halt"` rows are legacy data
/// from before rc3 D35 moved the halt to the session slot; nothing writes them.)
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct SessionTrayEntry {
    pub id: i64,
    pub session_id: String,
    pub choice_id: String,
    pub agent: String,
    pub kind: String,
    pub prompt: String,
    /// JSON-encoded `Vec<String>` for kind=choice / approval; NULL on legacy `halt` rows.
    pub options_json: Option<String>,
    pub status: String,
    pub picked_option: Option<String>,
    pub asked_at: String,
    pub answered_at: Option<String>,
    pub supersedes_id: Option<i64>,
    /// The command to run on approve, for an action_gate (ToolBlocklist)
    /// approval. Persisted so the command executes at resolve time even after
    /// the in-memory oneshot is gone (client timeout / restart). NULL for any
    /// non-executing tray item.
    #[serde(default)]
    pub command_text: Option<String>,
    /// For a QUEUED outward publish (0080): the `messages.id` of the body row
    /// bot-hq posted for the reviewer. Settlement flips the row to `pending`
    /// once the reviewer's cursor is at or past it. NULL on every other row.
    #[serde(default)]
    #[sqlx(default)]
    pub body_row_id: Option<i64>,
    /// SHA-256 over an outward command's body FILES when it parked or queued
    /// (0084): the content the review covered. Approve re-hashes and refuses
    /// on any change. NULL on non-outward rows and on pre-0084 rows.
    #[serde(default)]
    #[sqlx(default)]
    pub body_sha256: Option<String>,
    /// Set when an APPROVED gate was refused at run time (0085 — its body file
    /// changed or vanished after review): what `gate_status` must report
    /// instead of "executed". NULL on every row that ran or was rejected.
    #[serde(default)]
    #[sqlx(default)]
    pub run_refusal: Option<String>,
    /// The `messages.id` of the delivery row carrying an approved gate's
    /// output (0087). `gate_status` reads the output from that row — already
    /// redacted — rather than from a copy. NULL until the gate has run, and on
    /// gates that ran before 0087.
    #[serde(default)]
    #[sqlx(default)]
    pub result_row_id: Option<i64>,
    /// The approved command's exit code (0087); 124 when bot-hq timed it out.
    #[serde(default)]
    #[sqlx(default)]
    pub exit_code: Option<i64>,
    /// How long the approved command ran, in milliseconds (0087).
    #[serde(default)]
    #[sqlx(default)]
    pub ran_ms: Option<i64>,
    /// SHA-256 of an edit's LIVE body when its reviewer's diff was made
    /// (0088): approval re-reads the live body and refuses the edit on any
    /// change. NULL on every other row.
    #[serde(default)]
    #[sqlx(default)]
    pub live_body_sha256: Option<String>,
    /// How an approved gate runs (0089): `prod_read`, set only by that
    /// handler, lets approval pass the database password in the child's
    /// environment. NULL on every other row.
    #[serde(default)]
    #[sqlx(default)]
    pub exec_kind: Option<String>,
    /// The bound the approved command runs under, in seconds, when the agent
    /// asked for one (0093, `action_gate(timeout_secs)`, at most 600). NULL
    /// means the default bound.
    #[serde(default)]
    #[sqlx(default)]
    pub run_timeout_secs: Option<i64>,
    /// The scripts the command runs that were readable when the gate parked,
    /// as a JSON object `{"<path as written>": "<sha256>"}` (0096, feedback
    /// #55); re-hashed at approval. NULL when none were, or before the column.
    #[serde(default)]
    #[sqlx(default)]
    pub pinned_scripts: Option<String>,
    /// Why the parking agent marked this gate URGENT (0097, feedback #52):
    /// the user is notified at once and again every ten minutes until they
    /// answer, and the session's tile turns red. NULL for an ordinary gate.
    #[serde(default)]
    #[sqlx(default)]
    pub urgent_reason: Option<String>,
    /// Why only the user in person may answer this card (0121, #151), in the
    /// asker's one line: a controller's answer is refused. NULL for a card a
    /// controller may answer.
    #[serde(default)]
    #[sqlx(default)]
    pub user_only_reason: Option<String>,
    /// The run window (0098, feedback #66a): an Approve before `run_not_before`
    /// schedules the run for then; after `run_not_after` the command is
    /// refused. RFC3339-Z; NULL = runs at approval.
    #[serde(default)]
    #[sqlx(default)]
    pub run_not_before: Option<String>,
    #[serde(default)]
    #[sqlx(default)]
    pub run_not_after: Option<String>,
    /// When bot-hq claimed the run of this approved command (0100): the one
    /// atomic stamp both run paths take before executing, so a windowed gate
    /// approved inside its window cannot also be run by the scheduler, and a
    /// run the app was cut off in is reported at boot instead of re-run.
    #[serde(default)]
    #[sqlx(default)]
    pub run_started_at: Option<String>,
    /// Whether execution needs a human gate answer (0104). False is reserved
    /// for outward publishes authorized by auto_allow after content review.
    /// Old serialized rows remain approval-required, never implicitly auto.
    #[serde(default = "approval_required_by_default")]
    pub approval_required: bool,
    /// When the reviewer's read of the current body completed (0104): on an
    /// `approval_required = 0` row it is the automatic run's authority; on a
    /// promoted user card it is provenance for the card (0117, feedback #143).
    /// Reposting a revised body clears it.
    #[serde(default)]
    pub reviewed_at: Option<String>,
    /// Who completed that read (0117), set and cleared with `reviewed_at`.
    /// NULL for a skipped read and for rows older than the column — those are
    /// not called unreviewed, their provenance is simply unrecorded.
    #[serde(default)]
    #[sqlx(default)]
    pub reviewed_by: Option<String>,
    /// The close card's approved intent (0105); retries cannot change it.
    #[serde(default)]
    #[sqlx(default)]
    pub close_archive: bool,
    /// A delegated controller's answer (0109): the actor record the claim
    /// wrote, as JSON. NULL when the user answered through the UI. On
    /// non-answers only, a tagged withdrawal or replacement can stand here.
    /// Read by [`super::tray::tray_decider`]; kept off the
    /// serialized row so events and replies carry what they carried before.
    #[serde(default, skip_serializing)]
    #[sqlx(default)]
    pub decision_actor_json: Option<String>,
}

fn approval_required_by_default() -> bool { true }

impl SessionTrayEntry {
    /// Decode `options_json` into a Vec<String>. Returns None for non-choice
    /// kinds or when the column is null/empty.
    pub fn options(&self) -> Option<Vec<String>> {
        let raw = self.options_json.as_deref()?;
        serde_json::from_str(raw).ok()
    }
}

/// Severity of an EYES finding. Only `Blocking` gates a commit; `Advisory`
/// (nits) never blocks — over-gating would train HANDS to ignore the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Blocking,
    Advisory,
}

impl FindingSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            FindingSeverity::Blocking => "blocking",
            FindingSeverity::Advisory => "advisory",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "blocking" => FindingSeverity::Blocking,
            "advisory" => FindingSeverity::Advisory,
            _ => return None,
        })
    }
}

/// Lifecycle status of an EYES finding. `Open` gates (when blocking);
/// `Fixed`/`Rebutted` are HANDS dispositions (both carry a reason and surface
/// to the user).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    Open,
    Fixed,
    Rebutted,
}

impl FindingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            FindingStatus::Open => "open",
            FindingStatus::Fixed => "fixed",
            FindingStatus::Rebutted => "rebutted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "open" => FindingStatus::Open,
            "fixed" => FindingStatus::Fixed,
            "rebutted" => FindingStatus::Rebutted,
            _ => return None,
        })
    }
}

/// A row from the `activity_events` table — one session-activity transition
/// (the derived state across the whole roster, however many participants).
///
/// `state` is the DERIVED session activity, which collapses both agents and is
/// outranked by `awaiting`/`paused`; the per-agent flags are what answer "was
/// anyone actually working at that moment?". See the migration.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub id: i64,
    pub session_id: String,
    pub recorded_at: String,
    /// `idle` | `busy` | `awaiting_user` | `cancelling` | `paused`.
    pub state: String,
    pub slot0_busy: i64,
    pub slot1_busy: i64,
}

/// A row from the `cancel_events` table — one Stop, with everything needed to
/// tell the candidate failure paths apart after the fact. See the migration for
/// why each field is here.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct CancelEvent {
    pub id: i64,
    pub session_id: String,
    pub pressed_at: String,
    pub settled_at: String,
    pub deferred_ms: i64,
    pub deferral_capped: i64,
    /// 1 = queued, 0 = dropped (full/closed channel), None = no such agent.
    pub slot0_interrupt_queued: Option<i64>,
    pub slot1_interrupt_queued: Option<i64>,
    /// Idle AT SETTLE — after the escalation window and any kill completed —
    /// NOT idle at the moment Stop was pressed (Batch 9 T15, dissect #24: all
    /// six rows of a session read `both_idle=1` and were called a telemetry
    /// lie against activity rows stamped at press time; both were true — this
    /// bool is simply the later instant). `1` on a hard cancel means the kill
    /// settled and every pump went idle, which is the escalation working.
    pub both_idle: i64,
    pub cancel_superseded: i64,
    pub idled_since_cancel: i64,
    /// `honored` | `superseded` | `sigkill`.
    pub outcome: String,
    /// What the turn was doing AT THE PRESS (migration 0086, feedback #44(2));
    /// all NULL on older rows and when no participant was mid-turn.
    pub holder: Option<String>,
    pub turn_age_ms: Option<i64>,
    pub tools_in_flight: Option<i64>,
    pub last_tool: Option<String>,
    pub last_tool_age_ms: Option<i64>,
    pub last_event_age_ms: Option<i64>,
}

/// A row from the `agent_feedback` table — an agent's issue or idea about
/// bot-hq ITSELF, filed from whatever project it happened to be working on.
/// `session_id`/`project` are provenance: they say where the friction was hit,
/// not what the feedback is about (that is always bot-hq).
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct AgentFeedback {
    pub id: i64,
    pub session_id: String,
    pub project: Option<String>,
    pub agent: String,
    /// `issue` (something is broken/annoying) | `idea` (something could be better).
    pub kind: String,
    pub title: String,
    pub body: String,
    /// `open` | `done` | `dismissed`.
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    /// How the row was closed, in words (0101): the commit or the decision.
    /// `None` while open, and for a row closed from the Settings Feedback tab
    /// (removed 2026-12).
    pub resolution: Option<String>,
    /// Who closed it with a reason: `<participant slug> · <session id>`.
    pub resolved_by: Option<String>,
}

/// A row from the `findings` table — an EYES review finding on a session.
/// `severity`/`status` are stored as text; use [`FindingSeverity`]/
/// [`FindingStatus`] `::parse` to type them. `finding_uid` is the public
/// handle agents pass to `disposition_finding`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Finding {
    pub id: i64,
    pub session_id: String,
    pub finding_uid: String,
    pub agent: String,
    pub severity: String,
    pub summary: String,
    pub code_ref: Option<String>,
    pub status: String,
    pub disposition_reason: Option<String>,
    pub disposed_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// How many times EYES has raised this finding (re-raise dedup). `>= 2` =
    /// "escalated" — the frontend banner emphasizes it. Default 1.
    pub raise_count: i64,
    /// `1` once EYES confirmed the resolution via `approve_finding` (clears the
    /// escalation signal); `0` otherwise. Orthogonal to `status`.
    pub reviewer_approved: i64,
    /// The queued outward publish this finding is about (0083): a gate's full
    /// choice_id, the literal `"none"` (about no queued publish), or `None` —
    /// which withdraws every publish queued before it (the fail-closed default).
    pub gate_id: Option<String>,
}

/// Aggregated `retrieval_events` telemetry (Stage 4b measurement). Raw counts
/// come from SQL; the ratios are derived in Rust to dodge SQL float/NULL edge
/// cases. See [`Storage::retrieval_stats`](crate::storage::Storage::retrieval_stats).
#[derive(Debug, Clone, Serialize)]
pub struct RetrievalStats {
    /// Number of `cl_retrieve` calls logged in scope.
    pub event_count: i64,
    /// Distinct sessions that issued a retrieval.
    pub distinct_sessions: i64,
    /// Total atom-body tokens handed back across all events.
    pub total_tokens: i64,
    /// Total atoms handed back across all events.
    pub total_atoms: i64,
    /// Atoms returned with the ⚠ drift flag set.
    pub stale_hits: i64,
    /// Events that returned zero atoms (a retrieval miss).
    pub empty_returns: i64,
    /// `total_tokens / event_count` (0.0 when no events).
    pub avg_tokens_per_event: f64,
    /// `total_tokens / distinct_sessions` — the tokens-per-task proxy.
    pub avg_tokens_per_session: f64,
    /// `stale_hits / total_atoms` — should trend toward 0.
    pub stale_hit_rate: f64,
    /// `empty_returns / event_count` — retrieval-miss rate.
    pub empty_return_rate: f64,
}

/// A registered project. The special name `_globals` is the bot-hq root
/// bucket (general-rules.md, etc.) and has NULL working_repo_path.
///
/// `cl_path` overrides the default CL root convention
/// `<data_dir>/projects/<name>/`. NULL means use the convention.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub display_name: String,
    pub working_repo_path: Option<String>,
    pub description: Option<String>,
    pub created_at: String,
    pub cl_path: Option<String>,
    pub registered: bool,
    pub driver_session_id: Option<String>,
    pub driver_worked: bool,
}

impl Project {
    pub const GLOBALS: &'static str = "_globals";
}

/// A bot-hq plugin row. The plugin runtime is scaffolded in `src/plugin/`;
/// the registry persists installed plugins so they survive restart.
///
/// `manifest_json` is the raw JSON content of `bot-hq-plugin.json` from the
/// plugin's directory at install time; `dir_path` is the absolute path where
/// the plugin's files live on disk. `enabled` toggles whether the runtime
/// loads it on startup (the row is preserved either way).
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub manifest_json: String,
    pub dir_path: String,
    /// Consent-frozen CSP grant (serialized `CspExtraOrigins` approved at
    /// install). `None` = strict default CSP — including every install made
    /// by a pre-CSP host, which stored the manifest but never consented.
    pub csp_json: Option<String>,
    /// Dev-mode install: `dir_path` is the user's SOURCE directory, served
    /// directly (no copy) and NEVER deleted by uninstall.
    pub linked: bool,
    /// Copy-mode only: where the copy came from (local dir or manifest
    /// URL), for "Update from source" + Reinstall pre-fill. `None` for
    /// linked rows (dir_path IS the source) and pre-0032 installs.
    pub source_path: Option<String>,
    pub installed_at: String,
}

/// Per-folder description (parallel to ClIndexEntry but for directories).
/// `folder_path` is relative to the project's CL root; `''` is the project
/// root itself.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ClFolder {
    pub id: i64,
    pub project_id: String,
    pub folder_path: String,
    pub description: String,
    pub tags: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A row in the CL index. Agents query this BEFORE reading files to decide
/// what's relevant from descriptions alone.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ClIndexEntry {
    pub id: i64,
    pub project_id: String,
    pub file_path: String,
    pub description: String,
    pub tags: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// false = user-only (hidden from agent-facing search/retrieval and
    /// refused by agent cl_write_file); the Library UI always sees the file.
    pub agent_visible: bool,
}

/// One audit row recorded each time an agent reads a CL file.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ClRead {
    pub id: i64,
    pub cl_index_id: i64,
    pub session_id: Option<String>,
    pub agent: String,
    pub read_at: String,
}

/// A live tab or link in the window. Only opening one needs its text.
#[derive(Debug, Clone, FromRow, Serialize, specta::Type)]
pub struct SessionDocumentSummary {
    pub id: i64,
    pub session_id: String,
    pub slug: String,
    pub phase: Option<String>,
    pub kind: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub last_writer: Option<String>,
    pub bytes: i64,
}

/// Per-session free-form document. Agents use this for plans, investigation
/// findings, and scratch notes that should NOT pollute the CL. Isolated per
/// session; archived with the session row on close. `slug` is the agent-
/// One changed session document without its body — what the reviewer's turn
/// digest lists (feedback #76): `Storage::session_documents_changed_since`.
#[derive(Debug, Clone, FromRow, PartialEq, Eq)]
pub struct SessionDocumentChange {
    pub slug: String,
    pub phase: Option<String>,
    pub last_writer: Option<String>,
    pub updated_at: String,
    /// The body's size in bytes.
    pub bytes: i64,
}

/// chosen identifier; UNIQUE per (session_id, slug) so writes are idempotent.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct SessionDocument {
    pub id: i64,
    pub session_id: String,
    pub slug: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub phase: Option<String>,
    /// Who last changed it (0094): a participant's slug, `user` for a save in
    /// the doc's tab, `None` for a row written before the column existed.
    #[serde(default)]
    #[sqlx(default)]
    pub last_writer: Option<String>,
    /// Where `cl_write_file(session_doc:)` copied it in the Context Library
    /// (`<project>/<file path>`) and when (0095); `None` = never promoted.
    #[serde(default)]
    #[sqlx(default)]
    pub promoted_to: Option<String>,
    #[serde(default)]
    #[sqlx(default)]
    pub promoted_at: Option<String>,
    /// `user_action` for a doc the user must act on under their own name
    /// (0099, feedback #89): its tab says FOR YOU. `None` for an ordinary doc.
    #[serde(default)]
    #[sqlx(default)]
    pub kind: Option<String>,
}
