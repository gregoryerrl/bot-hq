//! The delegated application-control facade. Caller scope is authenticated;
//! target scope is explicit. Human-word records are never fabricated here.
use super::refused_accounts::Picked;
use super::*;
use crate::storage::{ControlActor, HistoryRequest};
use anyhow::Context;
use serde::Deserialize;
use serde_json::{json, Value};

fn machine_brief_by_default() -> bool { true }

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AppControlRequest {
    Help { topic: Option<String> },
    Admin { why: Option<String>, request: super::application_admin::AdminRequest },
    ChangeParticipant { why: Option<String>, session_id: String, request_id: String, revision: i64, request: crate::storage::ParticipantChangeRequest },
    CancelParticipantChange { session_id: String, request_id: String },
    Create {
        why: Option<String>,
        session_id: String,
        title: String,
        repo_path: Option<String>,
        project: Option<String>,
        participants: Vec<crate::tauri_cmd::sessions::ParticipantPick>,
        use_worktree: Option<bool>,
    },
    Start { why: Option<String>, session_id: String },
    Resume { why: Option<String>, session_id: String },
    Pause { why: Option<String>, session_id: String },
    /// Keep a session the caller directs at rest under the caller's own halt
    /// (`bridge::control_hold`).
    Hold { why: Option<String>, session_id: String, reason: String },
    /// `delete_ignored_files`: the controller's word that the files git ignores
    /// go with the session's worktree (`core::worktree_close`).
    Close { why: Option<String>, session_id: String, #[serde(default)] archive: bool, #[serde(default)] delete_ignored_files: bool },
    Reopen { why: Option<String>, session_id: String },
    Send {
        why: Option<String>,
        session_id: String,
        request_id: String,
        text: String,
        /// `now`: start or resume the target for it
        /// (`bridge::control_deliver`).
        deliver: Option<super::control_deliver::Deliver>,
    },
    MessageStatus {
        session_id: String,
        message_id: i64,
    },
    Answer {
        choice_id: String,
        picked: String,
        why: Option<String>,
        expected_choice_sha256: String,
        #[serde(default)]
        confirm_stale: bool,
    },
    /// The caller's read on another session's card, for the user beside it;
    /// it answers nothing (`bridge::card_note`).
    Note {
        why: Option<String>,
        choice_id: String,
        pick: Option<String>,
        text: String,
    },
    Sessions {
        before_id: Option<String>,
        #[serde(default)]
        include_closed: bool,
    },
    /// `brief`: its state, halt, phase and open cards, without the roster.
    Session {
        session_id: String,
        #[serde(default)]
        brief: bool,
    },
    /// One halt's own words, whole, in pages (`bridge::control_halt`): the
    /// halt `halt_id`, or the session's newest.
    Halt {
        session_id: String,
        halt_id: Option<String>,
        #[serde(default)]
        offset_bytes: usize,
    },
    /// Stage B (d): the FOR YOU (`user_action`) documents of every open
    /// session, newest first, paged by document id.
    ActionItems {
        before_id: Option<i64>,
    },
    SettleDocument { session_id: String, slug: String, updated_at: String, why: String },
    History {
        session_id: String,
        #[serde(default)]
        query: HistoryRequest,
    },
    Tray {
        session_id: String,
        before_id: Option<i64>,
    },
    Choice {
        choice_id: String,
        #[serde(default)]
        offset_bytes: usize,
    },
    Document {
        session_id: String,
        slug: String,
        #[serde(default)]
        offset_bytes: usize,
        /// A part in place of a page, as `session_doc_read` gives it.
        heading: Option<String>,
        lines: Option<String>,
        grep: Option<String>,
    },
    Audit {
        session_id: Option<String>,
        before_id: Option<i64>,
    },
    /// Plan 5c-1: a forward page of the control-event journal. A pure read —
    /// no cursor moves (a watch acknowledges explicitly, in 5c-2), nothing is
    /// delivered.
    Events {
        #[serde(default)]
        since_id: i64,
        sessions: Option<Vec<String>>,
        kinds: Option<Vec<String>>,
        limit: Option<usize>,
    },
    /// Plan 5c-2: a standing subscription over the journal, optionally waking
    /// the controller (`bridge::control_watches`).
    Watch {
        request_id: String,
        sessions: Option<Vec<String>>,
        kinds: Option<Vec<String>>,
        /// Absent: false for an event watch, true for a condition watch.
        wake: Option<bool>,
        /// Stage B item 3: a condition the host checks itself, in place of
        /// `sessions`/`kinds` (`bridge::control_conditions`).
        condition: Option<super::control_conditions::Condition>,
        deadline: Option<String>,
        every_secs: Option<u64>,
    },
    /// The explicit, per-watch, monotonic acknowledgement — the only thing
    /// that moves a watch's cursor and re-arms its wake. One watch
    /// (`request_id`, `up_to`) or several (`marks`, as `inbox` gives them).
    Ack {
        request_id: Option<String>,
        up_to: Option<i64>,
        marks: Option<std::collections::BTreeMap<String, i64>>,
    },
    Unwatch {
        request_id: String,
    },
    Watches,
    /// Stage B item 3 (B3.3): one read of what changed in a session (or
    /// `native:<project>`) since a mark, at most 4096 bytes
    /// (`bridge::control_since`).
    Since {
        session_id: String,
        since_id: Option<i64>,
        since_at: Option<String>,
    },
    /// What the caller's watches hold unacknowledged and the cards still
    /// open, in one read of at most 4096 bytes (`bridge::control_inbox`).
    Inbox {
        sessions: Option<Vec<String>>,
        #[serde(default)]
        whole: bool,
        #[serde(default)]
        ack: bool,
    },
    /// `brief`: at most 4096 bytes (`bridge::machine_state::brief`).
    MachineState {
        #[serde(default = "machine_brief_by_default")]
        brief: bool,
        #[serde(default)]
        whole: bool,
    },
    /// The native planner (`bridge::native_control`): `request` is
    /// `{operation, project, …}`, read by that operation itself.
    Native { why: Option<String>, request: Value },
    Restart(crate::restart::Options),
    RestartStatus {restart_id: Option<String>, before_step: Option<usize>},
    RestartCancel {restart_id: String},
}

impl AppControlRequest {
    /// The MCP schema offers why on every action. Discard it only for
    /// actions with no reason field, leaving typed payloads and every
    /// other field to the same strict decoder.
    pub(crate) fn from_arguments(mut args: Value) -> serde_json::Result<Self> {
        if let Value::Object(fields) = &mut args {
            if matches!(fields.get("action").and_then(Value::as_str),
                Some("help" | "machine_state" | "sessions" | "session" | "action_items" | "history"
                    | "document" | "halt" | "tray" | "choice" | "audit" | "message_status"
                    | "cancel_participant_change" | "events" | "watch" | "watches" | "unwatch"
                    | "inbox" | "ack" | "since" | "restart_status" | "restart_cancel"))
                && fields.get("why").is_some_and(Value::is_string)
            {
                fields.remove("why");
            }
        }
        serde_json::from_value(args)
    }

    /// The target and excerpt come only from fields appropriate to the
    /// operation. In particular, terminal input never goes in a log.
    fn reason(&self) -> Option<(&str, &str, &str)> {
        let (why, scope, text) = match self {
            Self::Create { why, title, .. } => (why, "", title.as_str()),
            Self::Send { why, text, .. } | Self::Note { why, text, .. } => (why, "", text.as_str()),
            Self::Hold { why, reason, .. } => (why, "", reason.as_str()),
            Self::Start { why, .. } | Self::Resume { why, .. } | Self::Pause { why, .. }
            | Self::Close { why, .. } | Self::Reopen { why, .. } | Self::ChangeParticipant { why, .. } => (why, "", ""),
            Self::Restart(o) if !o.dry_run => (&o.why, "host", o.branch.as_str()),
            // The audit identifies the resource. Never excerpt configuration values.
            Self::Admin { why, request } if request.identity().2 => (why, "configuration", ""),
            Self::Native { why, request } if super::native_control::changes(request) => {
                let text = match request["operation"].as_str() {
                    Some("task_follow_up") => request["text"].as_str(),
                    Some("task_write") => request["title"].as_str(),
                    _ => None,
                };
                (why, request["project"].as_str().unwrap_or("planner"), text.unwrap_or_default())
            }
            _ => return None,
        };
        why.as_deref().map(|why| (why, scope, text))
    }

    fn identity(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Help { .. } => ("help", None),
            Self::Admin { request, .. } => { let (op, target, _) = request.identity(); (op, target) },
            Self::ChangeParticipant { session_id, .. } => ("change_participant", Some(session_id)),
            Self::CancelParticipantChange { session_id, .. } => ("cancel_participant_change", Some(session_id)),
            Self::Create { session_id, .. } => ("create", Some(session_id)),
            Self::Start { session_id, .. } => ("start", Some(session_id)),
            Self::Resume { session_id, .. } => ("resume", Some(session_id)),
            Self::Pause { session_id, .. } => ("pause", Some(session_id)),
            Self::Hold { session_id, .. } => ("hold", Some(session_id)),
            Self::Close { session_id, .. } => ("close", Some(session_id)),
            Self::Reopen { session_id, .. } => ("reopen", Some(session_id)),
            Self::Send { session_id, .. } => ("send", Some(session_id)),
            Self::MessageStatus { session_id, .. } => ("message_status", Some(session_id)),
            Self::Answer { .. } => ("answer", None),
            Self::Note { .. } => (crate::storage::CARD_NOTE, None),
            Self::Sessions { .. } => ("sessions", None),
            Self::ActionItems { .. } => ("action_items", None),
            Self::SettleDocument { session_id, .. } => ("settle_document", Some(session_id)),
            Self::Session { session_id, .. } => ("session", Some(session_id)),
            Self::Halt { session_id, .. } => ("halt", Some(session_id)),
            Self::History { session_id, .. } => ("history", Some(session_id)),
            Self::Tray { session_id, .. } => ("tray", Some(session_id)),
            Self::Choice { .. } => ("choice", None),
            Self::Document { session_id, .. } => ("document", Some(session_id)),
            Self::Audit { session_id, .. } => ("audit", session_id.as_deref()),
            Self::Events { .. } => ("events", None),
            Self::Watch { .. } => ("watch", None),
            Self::Ack { .. } => ("ack", None),
            Self::Unwatch { .. } => ("unwatch", None),
            Self::Watches => ("watches", None),
            Self::Since { session_id, .. } => ("since", Some(session_id)),
            Self::Inbox { .. } => ("inbox", None),
            Self::MachineState { .. } => ("machine_state", None),
            Self::Native { request, .. } => (super::native_control::audit_name(request), None),
            Self::Restart(_) => ("restart",None),
            Self::RestartStatus {..} => ("restart_status",None),
            Self::RestartCancel {..} => ("restart_cancel",None),
        }
    }
}

/// The enabled participants a host message calls, by id: the ones it names
/// (`@slug`), else the first active one. Empty when there is nobody to call.
pub(super) async fn called_by_message(storage: &Storage, session: &str, text: &str) -> Result<Vec<i64>> {
    let mut called = Vec::new();
    for slug in crate::core::mentions::parse_mention_slugs(text) {
        if let Some(p) = storage.participant_by_mention(session, &slug).await?.filter(|p| p.enabled) {
            if !called.contains(&p.id) {
                called.push(p.id);
            }
        }
    }
    if called.is_empty() {
        let first = storage.participants_for_session(session).await?.into_iter().find(|p| p.enabled && p.participation_mode == "active");
        called.extend(first.map(|p| p.id));
    }
    Ok(called)
}

/// Those of `called` the row `id` has not been delivered to.
pub(super) async fn unread_by(storage: &Storage, id: i64, called: &[i64]) -> Result<Vec<i64>> {
    let mut unread = Vec::new();
    for participant in called {
        let read: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM participant_deliveries WHERE participant_id = ? AND message_id = ? AND delivered_at IS NOT NULL AND withheld_reason IS NULL)")
            .bind(participant).bind(id).fetch_one(storage.pool()).await?;
        if !read {
            unread.push(*participant);
        }
    }
    Ok(unread)
}

/// One FOR YOU row as `action_items` shows it (Relay's Day shows the same
/// fields through `tauri_cmd::day`).
fn action_item_json(r: &crate::storage::UserActionDoc) -> Value {
    json!({"id": r.id, "session_id": r.session_id, "title": r.title, "slug": r.slug,
        "updated_at": r.updated_at, "done": r.done, "first_line": r.first_line()})
}

/// Whether a journal row may be shown to `actor`: every row but a
/// condition's end, which only its owner sees.
pub(crate) fn condition_row_visible(event: &crate::storage::ControlEvent, actor: &ControlActor) -> bool {
    !event.session_id.starts_with(crate::storage::CONDITION_EVENT_PREFIX)
        || (crate::storage::condition_event_owner(event.ref_id.as_deref()) == Some(actor.participant_id)
            && event.source_session.as_deref() == Some(actor.session_id.as_str()))
}

/// How many bytes the rows and markers of an `events` page may take, of the
/// 48,000 a control reply has.
const EVENTS_ROOM_BYTES: usize = 44_000;

/// A journal row as `events` shows it, and what it takes in the reply, masked
/// or not, whichever is more. A halt's words are cut (`halt` reads them), and
/// so is a text that would take half the page by itself. The text is masked
/// before it is cut: of an address across the cut a half would stay that no
/// mask knows. `detail_bytes` is the masked text's size, as `halt` pages it.
fn event_shown(e: &crate::storage::ControlEvent, mask: &super::account_mask::AccountMask) -> (Value, usize) {
    let mut e = e.clone();
    if let Some(masked) = e.detail.as_deref().and_then(|detail| mask.string(detail)) {
        e.detail = Some(masked);
    }
    let whole = e.detail.as_deref().map_or(0, str::len);
    let shown_with = |detail: Option<&str>| {
        let mut shown = json!(e);
        if let Some(cut) = detail.filter(|cut| cut.len() < whole) {
            shown["detail"] = json!(cut);
            shown["detail_bytes"] = json!(whole);
        }
        let bytes = shown.to_string().len();
        let mut masked = shown.clone();
        mask.value(&mut masked);
        (shown, bytes.max(masked.to_string().len()))
    };
    let (shown, bytes) = shown_with(e.detail_shown());
    if bytes <= EVENTS_ROOM_BYTES / 2 {
        return (shown, bytes);
    }
    shown_with(e.detail.as_deref().map(|d| &d[..crate::text::floor_char_boundary(d, crate::storage::EVENT_DETAIL_BYTES)]))
}

/// Audit rows as `actor` reads them: a condition watch's reads and
/// diagnostics are its owner's alone — another controller sees that the row
/// exists, not its detail (B3.1) — and so is a note on a card from the
/// session that asked.
pub(crate) fn audit_rows_shown(rows: Vec<crate::storage::ControlAudit>, actor: &ControlActor) -> Vec<Value> {
    rows.into_iter()
        .map(|row| {
            // An acknowledged condition may already be gone. Its name and
            // cursors in the receipt still belong to the watch owner.
            let withheld = if row.operation == "inbox" && row.outcome == "ok" && row.detail.is_some()
                && row.source_participant != actor.participant_id
            {
                Some("inbox marks are their owner's alone")
            } else if row.source_participant != actor.participant_id && audit_detail_is_conditional(&row) {
                Some("a condition watch's reads are its owner's alone")
            } else if row.operation == crate::storage::CARD_NOTE && row.target_session.as_deref().is_some_and(|asking| !super::card_note::shown_to(actor, asking)) {
                Some("a note on your session's card is for the user who decides it")
            } else {
                None
            };
            let mut shown = serde_json::to_value(&row).unwrap_or(Value::Null);
            if let Some(why) = withheld {
                shown["detail"] = Value::Null;
                shown["detail_withheld"] = json!(why);
            } else if row.source_participant != actor.participant_id || row.source_session != actor.session_id {
                // Other controllers can audit the operation, including its
                // ordinary receipt. Never deliver the caller's private fields
                // through an audit on the recipient's session.
                if let Some(detail) = row.detail.as_deref().filter(|d| d.contains("\"driver_reason\"")) {
                    shown["detail"] = match serde_json::from_str::<Value>(detail) {
                        Ok(Value::Object(mut fields)) => {
                            fields.remove("driver_reason");
                            fields.remove("driver_outcome");
                            if fields.is_empty() { Value::Null }
                            else if fields.len() == 1 && fields.contains_key("record") { fields.remove("record").unwrap() }
                            else { Value::String(Value::Object(fields).to_string()) }
                        }
                        _ => Value::Null,
                    };
                }
            }
            shown
        })
        .collect()
}

/// Whether an audit row carries a condition watch's reads: its ending's row,
/// or the `watch` call that registered one.
fn audit_detail_is_conditional(row: &crate::storage::ControlAudit) -> bool {
    row.operation.starts_with("condition_")
        || (row.operation == "watch"
            && row
                .detail
                .as_deref()
                .and_then(|d| serde_json::from_str::<Value>(d).ok())
                .is_some_and(|d| d.get("condition").is_some()))
}

impl SignalingBridge {
    pub(crate) async fn controller_authority(
        &self,
        session: &str,
        slug: &str,
    ) -> Result<ControlActor> {
        self.granted_authority(session, slug, crate::storage::CONTROL_GRANT).await
    }

    /// The caller's standing to act under `grant` right now: snapshot and live
    /// role carry it, and its session is not paused or cancelling.
    pub(crate) async fn granted_authority(
        &self,
        session: &str,
        slug: &str,
        grant: &str,
    ) -> Result<ControlActor> {
        let storage = self
            .storage_handle()
            .await
            .context("storage is unavailable")?;
        let actor = storage.granted_actor(session, slug, grant).await?;
        // A retired/paused caller must not issue new work.
        // An ordinary awaiting-user recap is not a human Pause.
        if self
            .session_activity
            .lock()
            .await
            .get(session)
            .and_then(Weak::upgrade)
            .is_some_and(|a| a.holds_wakes())
        {
            anyhow::bail!("caller session is paused or cancelling");
        }
        Ok(actor)
    }

    /// The whole facade; the accounts' addresses are masked in what it
    /// answers, a refusal included ([`super::account_mask`]).
    pub(crate) async fn app_control(
        &self,
        source_session: &str,
        source_slug: &str,
        request: AppControlRequest,
        proof: Option<&McpTokenProof>,
    ) -> Result<Value> {
        let reading = match &request {
            AppControlRequest::Inbox { .. } | AppControlRequest::Events { .. } | AppControlRequest::Ack { .. }
            | AppControlRequest::Watch { .. } | AppControlRequest::Unwatch { .. } =>
                self.reading_news(source_session, source_slug).await,
            _ => None,
        };
        let result = Box::pin(self.control_reply(source_session, source_slug, request, proof)).await;
        if let (Some(reading), Ok(reply)) = (&reading, &result) {
            reading.shown(reply);
        }
        result
    }

    async fn control_reply(
        &self, source_session: &str, source_slug: &str, request: AppControlRequest, proof: Option<&McpTokenProof>,
    ) -> Result<Value> {
        // The tool grant was checked in call_tool. Static help never reads
        // or acts on a session and needs neither an address list nor an audit.
        if let AppControlRequest::Help { topic } = &request {
            return crate::signaling::control_help::help(topic.as_deref());
        }
        // Read first: while it can't be read, nothing is begun whose answer
        // could not be shown.
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        let before = super::account_mask::AccountMask::read(&storage).await?;
        // Whose pages are cut from a text masked whole.
        let paged = match request {
            AppControlRequest::Inbox { whole: true, .. } => Some("inbox"),
            AppControlRequest::Choice { .. } => Some("card"),
            AppControlRequest::History { .. } => Some("history"),
            AppControlRequest::Document { .. } => Some("document"),
            AppControlRequest::Events { .. } => Some("page of events"),
            AppControlRequest::Audit { .. } => Some("page of audit rows"),
            _ => None,
        };
        let review = matches!(&request, AppControlRequest::Native { request, .. } if super::native_control::answers_a_review(request));
        // Boxed: a request's futures stay out of this frame.
        let acknowledging = matches!(request, AppControlRequest::Inbox { ack: true, .. });
        let result = Box::pin(self.app_control_unmasked(source_session, source_slug, request, proof, &before)).await;
        // An acknowledging inbox masks and sizes the complete reply BEFORE
        // committing. Do not withhold it on a second, post-commit mask read.
        if acknowledging && (result.is_ok() || result.as_ref().is_err_and(|e| e.is::<super::control_inbox::UnreadInboxMask>())) {
            return result;
        }
        // And again: a start in between may have read an address and named it.
        let after = super::account_mask::AccountMask::read(&storage).await;
        if let Some(of) = paged {
            return super::account_mask::masked_pages(result, &before, after, of);
        }
        if review {
            return super::account_mask::masked_review(result, &before, after);
        }
        super::account_mask::masked(result, after)
    }

    async fn app_control_unmasked(
        &self,
        source_session: &str,
        source_slug: &str,
        request: AppControlRequest,
        proof: Option<&McpTokenProof>,
        before: &super::account_mask::AccountMask,
    ) -> Result<Value> {
        let actor = self
            .controller_authority(source_session, source_slug)
            .await?;
        let storage = self
            .storage_handle()
            .await
            .context("storage is unavailable")?;
        let (operation, target) = request.identity();
        let target = match &request {
            AppControlRequest::Choice { choice_id, .. }
            | AppControlRequest::Note { choice_id, .. }
            | AppControlRequest::Answer { choice_id, .. } => storage
                .get_tray_entry(choice_id)
                .await?
                .map(|r| r.session_id),
            _ => target.map(str::to_owned),
        };
        // Capture the runtime/Pause ticket before even the audit INSERT can
        // queue behind another writer. A later Resume cannot renew this call.
        let mut claim = match &request {
            AppControlRequest::Restart(o) if !o.dry_run => Some(self.control_message_ticket(actor.clone(), proof, source_session.to_owned()).await?),
            AppControlRequest::RestartCancel {..} => Some(self.control_message_ticket(actor.clone(), proof, source_session.to_owned()).await?),
            AppControlRequest::ChangeParticipant { session_id, .. } | AppControlRequest::CancelParticipantChange { session_id, .. } => Some(self.control_message_ticket(actor.clone(), proof, session_id.clone()).await?),
            AppControlRequest::Admin { request, .. } if request.identity().2 => Some(self.control_message_ticket(actor.clone(), proof, request.identity().1.unwrap_or(source_session).to_string()).await?),
            AppControlRequest::Pause { session_id, .. } | AppControlRequest::Close { session_id, .. } | AppControlRequest::Reopen { session_id, .. } => Some(self.control_message_ticket(actor.clone(), proof, session_id.clone()).await?),
            AppControlRequest::Create { session_id, .. } => Some(self.control_message_ticket(actor.clone(), proof, session_id.clone()).await?),
            AppControlRequest::SettleDocument { session_id, .. } |
            AppControlRequest::Start { session_id, .. } | AppControlRequest::Resume { session_id, .. } | AppControlRequest::Hold { session_id, .. } => Some(self.control_message_ticket(actor.clone(), proof, session_id.clone()).await?),
            AppControlRequest::Send { session_id, .. } => Some(
                self.control_message_ticket(actor.clone(), proof, session_id.clone())
                    .await?,
            ),
            // A watch and a note are the controller's own: the ticket names its own session.
            AppControlRequest::Inbox { ack: true, .. } |
            AppControlRequest::Watch { .. } | AppControlRequest::Ack { .. } | AppControlRequest::Unwatch { .. } | AppControlRequest::Note { .. } => Some(
                self.control_message_ticket(actor.clone(), proof, source_session.to_string()).await?,
            ),
            // The planner is no session: a native change's ticket names the controller's own,
            // so that its Pause, its replacement and a revoked grant stop the change.
            AppControlRequest::Native { request, .. } if super::native_control::changes(request) => Some(
                self.control_message_ticket(actor.clone(), proof, source_session.to_string()).await?,
            ),
            AppControlRequest::Answer {
                expected_choice_sha256,
                ..
            } => Some(
                self.control_claim(
                    actor.clone(),
                    proof,
                    target.clone().context("choice does not exist")?,
                    expected_choice_sha256.clone(),
                )
                .await?,
            ),
            _ => None,
        };
        // A delete and recreation under the same slug while the audit waits
        // must not substitute a different document, even at the same time.
        let document_id = if let AppControlRequest::SettleDocument { session_id, slug, .. } = &request {
            sqlx::query_scalar::<_, i64>("SELECT id FROM session_documents WHERE session_id = ? AND slug = ?")
                .bind(session_id).bind(slug).fetch_optional(storage.pool()).await?
        } else { None };
        let reason = request.reason();
        let audit = storage
            .start_control_audit(&actor, target.as_deref(), operation)
            .await?;
        // Answer owns its log line inside the decision transaction. All
        // other operations report their result before attempting the line.
        let why = match &request {
            AppControlRequest::Answer { why, .. } => why.as_deref(),
            _ => reason.map(|(why, _, _)| why),
        };
        let mut record = None;
        if let Some(why) = why {
            match super::driver_log::DriverLog::new(before.clone(), audit, why) {
                Ok(log) => {
                    let log = Arc::new(log);
                    claim.as_mut().context("a logged act needs a ticket")?.log = Some(log.clone());
                    record = reason.map(|(_, scope, text)| (log, target.as_deref().unwrap_or(scope).to_owned(), text.to_owned()));
                }
                Err(e) => {
                    storage.finish_control_audit(audit, Some(&e.to_string())).await?;
                    return Err(e);
                }
            }
        }
        let _admission = match &request {
            AppControlRequest::Inbox { ack: true, .. } |
            AppControlRequest::SettleDocument { .. } |
            AppControlRequest::Create {..} | AppControlRequest::Reopen {..} | AppControlRequest::Start {..} | AppControlRequest::Resume {..} | AppControlRequest::Hold {..} |
            AppControlRequest::Answer {..} | AppControlRequest::Send {..} | AppControlRequest::ChangeParticipant {..} | AppControlRequest::CancelParticipantChange {..} => {
                match self.restart_barrier.admit() {
                    Ok(lease) => Some(lease),
                    Err(e) => { storage.finish_control_audit(audit,Some(&e.to_string())).await?; return Err(e); }
                }
            }
            _ => None,
        };
        if let AppControlRequest::Inbox { sessions, whole, ack: true } = &request {
            let reply = Box::pin(self.ack_inbox(&storage, claim.as_ref().unwrap(), audit, sessions.as_deref(), *whole, before)).await;
            if let Err(error) = &reply {
                storage.finish_control_audit(audit, Some(&error.to_string())).await?;
            }
            return reply;
        }
        let noting = matches!(request, AppControlRequest::Note { .. });
        let mut result = match request {
            AppControlRequest::Note { choice_id, pick, text, .. } => {
                self.control_note(&choice_id, pick.as_deref(), &text, claim.as_ref().unwrap(), audit).await
            }
            AppControlRequest::Restart(o) => self.control_restart(&storage,&actor,o,claim.as_ref(),audit).await,
            AppControlRequest::RestartCancel {restart_id} => self.restart_cancel(&storage,&restart_id,claim.as_ref().unwrap(),audit).await,
            op @ (AppControlRequest::ChangeParticipant { .. } | AppControlRequest::CancelParticipantChange { .. }) => self.control_participants(op, claim.as_ref().unwrap()).await,
            AppControlRequest::Admin { request, .. } => self.control_admin(&storage, request, claim.as_ref(), audit).await,
            op @ (AppControlRequest::Pause { .. } | AppControlRequest::Close { .. } | AppControlRequest::Reopen { .. }) => self.control_lifecycle(&storage, op, claim.as_ref().unwrap(), audit).await,
            AppControlRequest::Create { session_id, title, repo_path, project, participants, use_worktree, .. } => {
                let created = self.control_create(crate::tauri_cmd::sessions::SessionCreateInput {
                    id: session_id.clone(), title, repo_path, project, multi_participant: None,
                    slot0_model_id: None, slot1_model_id: None,
                    options: crate::tauri_cmd::sessions::SessionCreateOptions {
                        participants: Some(participants), use_worktree, ..Default::default()
                    },
                }, claim.as_ref().unwrap()).await;
                match created {
                    Ok(answer) => Ok(self.with_refusal_warning(&storage, Picked::Session(&session_id), answer).await),
                    Err(e) => Err(e),
                }
            }
            AppControlRequest::Start { session_id, .. } => match self.control_start(&session_id, claim.as_ref().unwrap()).await {
                Ok(answer) => Ok(self.with_refusal_warning(&storage, Picked::Session(&session_id), answer).await),
                Err(e) => Err(e),
            },
            AppControlRequest::Resume { session_id, .. } => {
                let core = self.app_state.get().and_then(Weak::upgrade);
                match core {
                    Some(core) => core.resume_session_controlled(&session_id, claim.as_ref().unwrap()).await.map(|_|json!({"status":"resume_requested", "session_id":session_id})),
                    None => Err(anyhow::anyhow!("application control is not connected to the runtime")),
                }
            }
            AppControlRequest::Hold { session_id, reason, .. } => self.control_hold(&session_id, reason, claim.as_ref().unwrap()).await,
            AppControlRequest::SettleDocument { slug, updated_at, why, .. } =>
                self.control_settle_document(claim.as_ref().unwrap(), audit, document_id, &slug, &updated_at, &why).await,
            // A start's futures stay out of the stack frame of every RPC.
            AppControlRequest::Send { session_id, request_id, text, deliver: Some(super::control_deliver::Deliver::Now), .. } => {
                Box::pin(self.control_send_now(&storage, &session_id, &request_id, &text, claim.as_ref().unwrap(), audit)).await
            }
            AppControlRequest::Send {
                session_id,
                request_id,
                text,
                deliver,
                ..
            } => {
                Box::pin(self.control_send(
                    &storage,
                    &session_id,
                    &request_id,
                    &text,
                    claim.as_ref().unwrap(),
                    audit,
                    deliver.is_some(),
                ))
                .await
            }
            AppControlRequest::Answer {
                choice_id,
                picked,
                confirm_stale,
                ..
            } => {
                self.control_answer(&choice_id, picked, confirm_stale, claim.as_ref().unwrap())
                    .await
            }
            // No `?` in these arms: a refusal must still reach the audit finish below.
            AppControlRequest::Watch { request_id, condition: Some(condition), sessions, kinds, wake, deadline, every_secs } => match claim.as_ref().unwrap().check(self) {
                Err(e) => Err(e),
                Ok(()) if sessions.is_some() || kinds.is_some() => Err(anyhow::anyhow!("a condition watch takes no sessions or kinds: it wakes on its own condition's end")),
                Ok(()) => {
                    let before = storage.control_watch(actor.participant_id, &request_id).await.ok().flatten();
                    self.control_condition_watch_upsert(&storage, &actor, &request_id, condition, deadline, every_secs, wake.unwrap_or(true), claim.as_ref(), Some(audit))
                        .await
                        .map(|watch| Self::watch_reply(before.as_ref(), &watch, "The host checks the condition every every_secs until the deadline and ends the watch with ONE event under condition:<request_id>: condition_met, condition_expired (the deadline passed without it) or condition_failed (three probe errors in a row that do not pass by themselves, or a CI run that ended without the job). With wake (the default here) that event wakes you as any watch does; ack it with ack {request_id, up_to: <its id>}, which also removes the watch. next_check_at says when the host looks next."))
                }
            },
            AppControlRequest::Watch { request_id, sessions, kinds, wake, deadline, every_secs, condition: None } => match claim.as_ref().unwrap().check(self) {
                Err(e) => Err(e),
                Ok(()) if deadline.is_some() || every_secs.is_some() => Err(anyhow::anyhow!("deadline and every_secs belong to a condition watch; name a condition, or omit them")),
                Ok(()) => {
                    let before = storage.control_watch(actor.participant_id, &request_id).await.ok().flatten();
                    self.control_watch_upsert(&storage, &actor, &request_id, sessions, kinds, wake.unwrap_or(false))
                        .await
                        .map(|watch| Self::watch_reply(before.as_ref(), &watch, "cursor is the last acknowledged journal id; pending_since the first unacknowledged matching event, recorded with or without wake (the wake, if asked, fires once for it when you are idle, unpaused, ungated and still granted); a retry or a wake change keeps it and its receipts, a filter change re-derives it; ack {request_id, up_to} moves the cursor forward and re-arms. sessions omitted = the other sessions of your project and sessions you created or last instructed if you're its Driver, otherwise every other session without a controller; named sessions are explicit; kinds omitted = decision_pending, halt_declared, gate_urgent, session_closed, paused_usage, provider_limit, for_driver for a line addressed to you, decision_resolved for another's answer in a session you hold, and health when a runtime is dead or its turn has no text and no tool call for 10 minutes (name health in kinds to receive every transition: running, stalled, retrying, dead). A wake is for what still stands: not for a halt that ends by its own countdown, nor for a card gone within five seconds; inbox lists both."))
                }
            },
            AppControlRequest::Ack { request_id, up_to, marks } => match claim.as_ref().unwrap().check(self) {
                Err(e) => Err(e),
                Ok(()) => self.control_ack(&storage, &actor, request_id, up_to, marks).await,
            },
            AppControlRequest::Unwatch { request_id } => match claim.as_ref().unwrap().check(self) {
                Err(e) => Err(e),
                Ok(()) => self
                    .control_watch_remove(&storage, &actor, &request_id)
                    .await
                    .map(|removed| json!({"status": if removed {"removed"} else {"absent"}, "request_id": request_id})),
            },
            // Keep the planner's nested lifecycle futures out of the stack frame of every RPC.
            AppControlRequest::Native { request, .. } => Box::pin(self.control_native(&storage, &actor, request, claim.as_ref(), audit)).await,
            AppControlRequest::Watches => storage
                .control_watches_for(actor.participant_id)
                .await
                .map(|watches| json!({"watches": watches})),
            read => self.control_read(&storage, read, &actor, proof).await,
        }
        .and_then(|value| {
            // `now`: every reply carries the host's time, so an agent dates
            // what it read instead of guessing.
            let reply = json!({"audit_id": audit, "now": crate::storage::now_utc(), "actor": actor, "result": value});
            anyhow::ensure!(
                serde_json::to_vec(&reply)?.len() <= 49_152,
                "control reply exceeds 48 KiB; use narrower pages or document chunks"
            );
            Ok(reply)
        });
        storage
            .finish_control_audit(
                audit,
                result.as_ref().err().map(|e| e.to_string()).as_deref(),
            )
            .await?;
        if let (true, Ok(_), Some(session)) = (noting, &result, &target) {
            self.card_noted(session);
        }
        if let Some((log, scope, text)) = record {
            if log.record(&storage, &actor, &scope, operation, &text, &mut result).await {
                self.notify_doc_changed(&actor.session_id, Some("driver-log"));
            }
        }
        result
    }

    async fn control_participants(&self, request: AppControlRequest, claim: &crate::signaling::ControlClaim) -> Result<Value> {
        let core = self.app_state.get().and_then(Weak::upgrade).context("application control is not connected to the runtime")?;
        match request {
            AppControlRequest::ChangeParticipant { session_id, request_id, revision, request, .. } => {
                let row = core.change_participant_controlled(&session_id, &request_id, revision, request.clone(), claim.clone()).await?;
                let answer = serde_json::to_value(crate::tauri_cmd::participant_changes::ParticipantChangeView::try_from(row)?)?;
                match Picked::by_change(&request) {
                    Some(picked) => Ok(self.with_refusal_warning(&core.storage, picked, answer).await),
                    None => Ok(answer),
                }
            }
            AppControlRequest::CancelParticipantChange { session_id, request_id } => Ok(json!({"cancelled":core.cancel_participant_change_controlled(&session_id, &request_id, claim).await?})),
            _ => anyhow::bail!("not a participant operation"),
        }
    }

    async fn control_lifecycle(&self, storage: &Storage, request: AppControlRequest, claim: &crate::signaling::ControlClaim, audit: i64) -> Result<Value> {
        let core = self.app_state.get().and_then(Weak::upgrade)
            .context("application control is not connected to the runtime")?;
        match request {
            AppControlRequest::Pause { session_id, .. } => {
                anyhow::ensure!(storage.get_session(&session_id).await?.is_some(), "target session does not exist");
                let paused = core.pause_session_controlled(&session_id, claim, audit).await?;
                Ok(json!({"session_id":session_id, "status":if paused {"pause_requested"} else {"not_running"}}))
            }
            AppControlRequest::Close { session_id, archive, delete_ignored_files, .. } => {
                let worktree = core.close_session_controlled(&session_id, archive, delete_ignored_files, claim, audit).await?;
                let row = storage.get_session(&session_id).await?.context("target session no longer exists")?;
                Ok(json!({"session_id":session_id,"status":if row.closed_at.is_some() {"closed"} else {"close_requested"},"closed_at":row.closed_at,"archived":row.archived != 0,"worktree":worktree.json()}))
            }
            AppControlRequest::Reopen { session_id, .. } => {
                let (moved, startup_error) = core.reopen_session_controlled(&session_id, claim).await?;
                Ok(json!({"session_id":session_id,"status":if moved {"reopened"} else {"already_open"},
                    "startup": {"status":if !moved {"unchanged"} else if startup_error.is_some() {"failed"} else {"started"},
                    "error":startup_error.map(crate::policy::secret_scan::redact_string)}}))
            }
            _ => anyhow::bail!("not a lifecycle operation"),
        }
    }

    async fn control_create(
        &self,
        input: crate::tauri_cmd::sessions::SessionCreateInput,
        claim: &crate::signaling::ControlClaim,
    ) -> Result<Value> {
        let core = self.app_state.get().and_then(Weak::upgrade)
            .context("application control is not connected to the runtime")?;
        let session = crate::tauri_cmd::sessions::create_session_record(&core, input, Some(claim), false).await?;
        let startup = match self.control_start(&session.id, claim).await {
            Ok(result) => result,
            Err(error) => json!({"status":"failed", "error":crate::policy::secret_scan::redact_string(error.to_string())}),
        };
        // Creation succeeded even if startup failed. Never invite a duplicate
        // create retry when the right action is `start` on the existing row.
        core.notify_session_created(&session.id);
        Ok(json!({"status":"created", "session":session, "startup":startup}))
    }

    /// Diagnose only. The startup sweep, not this read, owns reconciliation.
    async fn with_overdue_gates(&self, storage: &Storage, session: &str, mut read: Value) -> Result<Value> {
        use futures::TryStreamExt;
        let mut rows = sqlx::query_as::<_, crate::storage::SessionTrayEntry>(
            "SELECT * FROM session_tray WHERE session_id = ? AND run_started_at IS NOT NULL \
             AND result_row_id IS NULL AND run_refusal IS NULL AND exit_code IS NULL AND ran_ms IS NULL ORDER BY id DESC",
        ).bind(session).fetch(storage.pool());
        let mut runs = Vec::new();
        let mut more = 0usize;
        while let Some(row) = rows.try_next().await? {
            if let Some(overdue) = self.overdue_gate(&row) {
                if runs.len() < 5 {
                    runs.push(overdue);
                } else {
                    more += 1;
                }
            }
        }
        if !runs.is_empty() {
            read["overdue_gates"] = json!(runs);
            read["overdue_more"] = json!(more);
            read["overdue_note"] = json!("No result is recorded. Elapsed time is from the run guard when held, otherwise from the recorded claim. Process state and outcome are unknown. Do not re-run these commands.");
        }
        Ok(read)
    }

    /// The hash is of the complete stored row. The body and explanation
    /// must come from that same row, including when the inbox supplied it.
    pub(super) async fn choice_page(
        &self, storage: &Storage, actor: &ControlActor, row: &crate::storage::SessionTrayEntry,
        mask: &super::account_mask::AccountMask, offset_bytes: usize, limit: usize,
    ) -> Result<Value> {
        use sha2::{Digest, Sha256};
        let sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(row)?));
        let mut shown = serde_json::to_value(row)?;
        shown.as_object_mut().context("a card is an object")?.retain(|_, value| !value.is_null());
        let body = mask.in_json(&shown.to_string());
        anyhow::ensure!(
            offset_bytes <= body.len() && body.is_char_boundary(offset_bytes),
            "offset_bytes must be a UTF-8 boundary in this choice"
        );
        let end = crate::text::floor_char_boundary(&body, offset_bytes.saturating_add(limit).min(body.len()));
        let mut reply = json!({"choice_id":row.choice_id,"session_id":row.session_id,"sha256":sha256,
            "total_bytes":body.len(),"offset_bytes":offset_bytes,"body":&body[offset_bytes..end],"next_offset_bytes":(end<body.len()).then_some(end),
            "explained": self.explain_tray_row(row).await});
        // Only the explanation is decorated. The complete row, its paged
        // body and the hash accepted by answer are independent of delivery.
        if row.plain_question() && (row.ended_question() || row.supersedes_id.is_some()) {
            let decision = &mut reply["explained"]["decision"];
            for (choice, id, at, picked) in storage.late_answers(&row.session_id, &[row.id], true).await? {
                if choice == row.choice_id {
                    decision["late_answer"] = late_answer(mask, id, at, picked, 4096);
                    decision["note"] = json!("The asking session received this late pick as the user's own words after the question ended, and the card itself decided nothing.");
                } else {
                    let earlier = late_answer(mask, id, at, picked, 240);
                    let note = decision["note"].as_str().unwrap_or_default();
                    decision["note"] = json!(format!("{note}\nThe user later picked {} on replaced question {}. That pick did not decide this card.",
                        earlier["picked"], json!(choice)));
                    break;
                }
            }
        }
        if super::card_note::shown_to(actor, &row.session_id) {
            reply["notes"] = json!(storage.card_notes_on(&row.choice_id).await?);
        }
        Ok(reply)
    }

    async fn control_read(&self, storage: &Storage, request: AppControlRequest, actor: &ControlActor, proof: Option<&McpTokenProof>) -> Result<Value> {
        use AppControlRequest::*;
        let value = match request {
            Help { .. } => anyhow::bail!("help is served before session reads"),
            MachineState { brief, whole } => {
                let result = if brief && !whole {
                    self.machine_state_brief(storage, &actor.session_id).await?
                } else {
                    self.machine_state(storage, &actor.session_id).await
                };
                let current = self.controller_authority(&actor.session_id, &actor.slug).await?;
                anyhow::ensure!(&current == actor && proof.is_none_or(|p| self.token_proof_is_current(&actor.session_id, &actor.slug, p)), "caller changed during state read");
                result
            }
            RestartStatus {restart_id,before_step} => self.restart_report(restart_id,before_step).await?,
            Restart(_) | RestartCancel {..} => anyhow::bail!("restart requests use the restart coordinator"),
            ChangeParticipant { .. } | CancelParticipantChange { .. } => anyhow::bail!("participant changes are write operations"),
            Admin { .. } => anyhow::bail!("admin requests use the configuration facade"),
            Create { .. } => anyhow::bail!("creation is a write operation"),
            Start { .. } | Resume { .. } | Hold { .. } | Pause { .. } | Close { .. } | Reopen { .. } => anyhow::bail!("lifecycle is a write operation"),
            Send { .. } => anyhow::bail!("send is a write operation"),
            MessageStatus {
                session_id,
                message_id,
            } => self.control_message_status(storage, &session_id, message_id).await?,
            Answer { .. } => anyhow::bail!("answer is a write operation"),
            Note { .. } => anyhow::bail!("note is a write operation"),
            SettleDocument { .. } => anyhow::bail!("settle_document is a write operation"),
            Sessions {
                before_id,
                include_closed,
            } => {
                let rows: Vec<(String, String, Option<String>, bool, Option<String>)> = sqlx::query_as(
                    "SELECT s.id, s.title, s.closed_at, s.archived <> 0, d.project FROM sessions s
                     LEFT JOIN project_drivers d ON d.session_id = s.id AND d.ended_at IS NULL
                     WHERE (? OR (s.closed_at IS NULL AND s.archived = 0)) AND (? IS NULL OR s.id < ?)
                     ORDER BY s.id DESC LIMIT 20",
                )
                .bind(include_closed)
                .bind(&before_id)
                .bind(&before_id)
                .fetch_all(storage.pool())
                .await?;
                let next = (rows.len() == 20).then(|| rows.last().unwrap().0.clone());
                let sessions = rows.into_iter().map(|(id, title, closed_at, archived, driver_of)| {
                    let mut row = json!({"id": id, "title": title, "closed_at": closed_at, "archived": archived});
                    if let Some(project) = driver_of { row["driver_of"] = json!(project); }
                    row
                }).collect::<Vec<_>>();
                json!({"sessions": sessions, "next_before_id": next})
            }
            ActionItems { before_id } => {
                const PAGE: usize = 20;
                let rows = storage.user_action_docs_page(crate::storage::UserActionPage::ById(before_id), None, PAGE as i64 + 1).await?;
                let more = rows.len() > PAGE;
                let rows: Vec<_> = rows.into_iter().take(PAGE).collect();
                let next = more.then(|| rows.last().map(|r| r.id)).flatten();
                let items: Vec<Value> = rows
                    .into_iter()
                    .filter(|r| !super::session_docs::is_archive_slug(&r.slug))
                    .map(|r| action_item_json(&r))
                    .collect();
                json!({"action_items": items, "next_before_id": next, "settled_count": storage.settled_documents().await?.len()})
            }
            Halt { session_id, halt_id, offset_bytes } => self.control_halt(storage, &session_id, halt_id.as_deref(), offset_bytes).await?,
            Session { session_id, brief } => {
                let session = storage
                    .get_session(&session_id)
                    .await?
                    .context("session does not exist")?;
                let core = self.app_state.get().and_then(Weak::upgrade);
                let activity = self.session_activity.lock().await.get(&session_id).and_then(Weak::upgrade);
                let progress = match (&core, &activity) {
                    (Some(core), Some(activity)) => core.session_progress(&session_id, activity).await,
                    _ => None,
                };
                let runtime = activity.map(|a| {
                    // #216 A4: how the Pause stands (pause, paused_at,
                    // turn_in_flight, usage_after_pause) beside the rest.
                    let mut runtime = a.pause_reading();
                    runtime["activity"] = json!(a.current().as_str());
                    runtime["work_held"] = json!(a.is_work_held());
                    runtime["progress"] = json!(progress);
                    runtime
                });
                // #199: who paused it and whether it outlived a relaunch; a
                // session paused with no runtime reads as paused, at rest.
                let runtime = match (runtime, storage.pause_of(&session_id).await?) {
                    (Some(mut live), Some(row)) => {
                        let paused = live["paused"] == json!(true);
                        crate::core::pause_record::add_stored_pause(&mut live, &row, Some(paused));
                        Some(live)
                    }
                    (None, Some(row)) => {
                        let mut dormant = json!({"activity": "paused", "work_held": false});
                        crate::core::pause_record::add_stored_pause(&mut dormant, &row, None);
                        Some(dormant)
                    }
                    (live, None) => live,
                };
                if brief {
                    let read = self.session_brief(storage, &session, runtime).await?;
                    return self.with_overdue_gates(storage, &session_id, read).await;
                }
                let mut participants = json!(crate::tauri_cmd::sessions::participant_views(storage, &session_id).await?);
                for participant in participants.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
                    // The account's folder says which account it is.
                    participant.remove("account_email_at_spawn");
                }
                let controls = crate::tauri_cmd::participant_changes::controls_with_runtime(storage, &session_id, core.as_deref()).await?;
                let halt = storage.session_halt(&session_id).await?;
                let held_by = halt.as_ref().and_then(|(by, ..)| crate::storage::held_by(by)).map(|(session, slug)| json!({"session": session, "slug": slug}));
                let read = json!({"session": crate::tauri_cmd::sessions::SessionInfo::from(session), "participants": participants, "runtime":runtime,
                    "halt": halt, "held_by": held_by, "controls": controls,
                    "accepts_relay": storage.session_accepts_relay(&session_id).await?});
                self.with_overdue_gates(storage, &session_id, read).await?
            }
            History { session_id, query } => {
                let mask = super::account_mask::AccountMask::read(storage).await?;
                serde_json::to_value(storage.read_session_history_as(&session_id, &query, &|body| mask.string(body)).await?)?
            }
            Tray {
                session_id,
                before_id,
            } => {
                let rows: Vec<crate::storage::SessionTrayEntry> = sqlx::query_as(
                    "SELECT * FROM session_tray WHERE session_id = ? AND (? IS NULL OR id < ?) ORDER BY id DESC LIMIT 10"
                ).bind(&session_id).bind(before_id).bind(before_id).fetch_all(storage.pool()).await?;
                let next = (rows.len() == 10).then(|| rows.last().unwrap().id);
                let ids = rows.iter().filter(|r| r.ended_question()).map(|r| r.id).collect::<Vec<_>>();
                let late = storage.late_answers(&session_id, &ids, false).await?;
                let mask = super::account_mask::AccountMask::read(storage).await?;
                let mut shown = Vec::new();
                for r in rows {
                    let mut item = json!({"id":r.id,"choice_id":r.choice_id,"session_id":r.session_id,"agent":r.agent,"kind":r.kind,"status":r.status,"asked_at":r.asked_at,
                        "prompt_preview": &r.prompt[..crate::text::floor_char_boundary(&r.prompt, 400)], "prompt_bytes":r.prompt.len()});
                    if let Some((_, id, at, picked)) = late.iter().find(|(choice, ..)| choice == &r.choice_id) {
                        item["late_answer"] = late_answer(&mask, *id, at.clone(), picked.clone(), 240);
                    }
                    shown.push(item);
                }
                json!({"rows": shown, "next_before_id": next})
            }
            Choice {
                choice_id,
                offset_bytes,
            } => {
                let row = storage
                    .get_tray_entry(&choice_id)
                    .await?
                    .context("choice does not exist")?;
                let mask = super::account_mask::AccountMask::read(storage).await?;
                let mut page = self.choice_page(storage, actor, &row, &mask, offset_bytes, 5000).await?;
                if row.status == "pending" && row.session_id == actor.session_id && row.agent == actor.slug {
                    if let Some(core) = self.app_state.get().and_then(Weak::upgrade) {
                        if let Some(since) = core.answer_staged_since(&row.session_id, Some(&row.choice_id)).await {
                            page["answer_staged_since"] = json!(since);
                            page["answer_staged"] = json!("The user's answer is staged and lands at the end of the turn.");
                        }
                    }
                }
                page
            }
            Document {
                session_id,
                slug,
                offset_bytes,
                heading,
                lines,
                grep,
            } => {
                let doc = storage
                    .document_for_read(&session_id, &slug)
                    .await?
                    .context("document does not exist")?;
                // Before it is cut or searched: a part never holds half an
                // address, and a search never finds one.
                let body = super::account_mask::without_addresses(storage, doc.body).await?;
                let part = super::DocPart { heading: heading.as_deref(), lines: lines.as_deref(), grep: grep.as_deref() };
                if heading.is_some() || lines.is_some() || grep.is_some() {
                    anyhow::ensure!(offset_bytes == 0, "offset_bytes pages the whole body: leave it out with heading, lines or grep");
                    let mut shown = super::doc_part(&doc.slug, &body, part, super::DocRoom::CONTROLLER)?;
                    part.add_slug(&mut shown, &doc.slug);
                    shown["updated_at"] = json!(doc.updated_at);
                    shown["total_bytes"] = json!(body.len());
                    return Ok(shown);
                }
                anyhow::ensure!(
                    offset_bytes <= body.len() && body.is_char_boundary(offset_bytes),
                    "offset_bytes must be a UTF-8 boundary in this document"
                );
                let end = crate::text::floor_char_boundary(
                    &body,
                    offset_bytes.saturating_add(5000).min(body.len()),
                );
                json!({"slug":doc.slug,"updated_at":doc.updated_at,"total_bytes":body.len(),"offset_bytes":offset_bytes,"body":&body[offset_bytes..end],"next_offset_bytes": (end < body.len()).then_some(end)})
            }
            Audit {
                session_id,
                before_id,
            } => {
                let rows = storage
                    .control_audit_page(session_id.as_deref(), before_id)
                    .await?;
                let mask = super::account_mask::AccountMask::read(storage).await?;
                let mut more = rows.len() == 20;
                let mut page = Vec::new();
                // Keep receipts whole and leave room for the outer reply.
                // Advance only through the last row actually returned.
                let mut remaining = 46_000;
                for mut row in audit_rows_shown(rows, actor) {
                    mask.value(&mut row);
                    let size = row.to_string().len() + 1;
                    if size > remaining {
                        if page.is_empty() {
                            row["detail"] = Value::Null;
                            row["detail_withheld"] = json!("This row alone exceeds the audit page budget");
                            page.push(row);
                        }
                        more = true;
                        break;
                    }
                    remaining -= size;
                    page.push(row);
                }
                let next = page.last().filter(|_| more).and_then(|row| row["id"].as_i64());
                json!({"rows":page,"next_before_id":next})
            }
            Watch { .. } | Ack { .. } | Unwatch { .. } | Watches => anyhow::bail!("watch operations are routed by the facade"),
            Since { session_id, since_id, since_at } => {
                let from = match (since_id, since_at) {
                    (Some(_), Some(_)) => anyhow::bail!("since_id and since_at are one or the other"),
                    (Some(id), None) => super::control_since::SinceFrom::Id(id),
                    (None, Some(at)) => super::control_since::SinceFrom::At(at),
                    (None, None) => super::control_since::SinceFrom::Default,
                };
                self.control_since(storage, actor, &session_id, from).await?
            }
            Inbox { sessions, whole, ack: false } => self.control_inbox(storage, actor, sessions.as_deref(), whole).await?,
            Inbox { ack: true, .. } => anyhow::bail!("acknowledging the inbox is a write operation"),
            Native { .. } => anyhow::bail!("native operations are routed by the facade"),
            Events { since_id, sessions, kinds, limit } => {
                anyhow::ensure!(since_id >= 0, "since_id must be 0 or a journal id");
                let mask = super::account_mask::AccountMask::read(storage).await?;
                // A condition's end is its owner's alone (B3.1).
                let cost = |e: &crate::storage::ControlEvent| condition_row_visible(e, actor).then(|| event_shown(e, &mask).1);
                let mut markers = crate::storage::JournalMarkers::default();
                let page = storage
                    .scan_control_events(since_id, sessions.as_deref(), kinds.as_deref(), limit.unwrap_or(50), (EVENTS_ROOM_BYTES - 512, &cost), Some(&mut markers))
                    .await?;
                let events: Vec<Value> = page.events.iter().map(|e| event_shown(e, &mask).0).collect();
                json!({"events": events, "scanned": page.scanned, "next_since_id": page.next_since_id, "more": page.more, "truncated": page.truncated, "markers": markers,
                    "note": "A read: no cursor moved, nothing delivered. The page holds up to limit rows that pass the filters; next_since_id is the last journal id gone over to find them (at most 20000 in a call), so a page without a match still progresses, and more says that rows after it remain. truncated means rows between since_id and the oldest retained row were swept; markers summarizes scanned journal_restart / journal_gap rows unless shown whole (name the kind and include * if filtering sessions) — events before a restart marker, or counted by a gap row, may be missing, and the pending decisions / standing halts re-listed after a restart repeat earlier rows: (kind, session_id, ref_id) identifies a decision or a halt."})
            }
        };
        anyhow::ensure!(
            serde_json::to_vec(&value)?.len() <= 48_000,
            "control reply exceeds 48 KB; read individual history records or document chunks"
        );
        Ok(value)
    }

    async fn control_send(
        &self,
        storage: &Storage,
        session: &str,
        request_id: &str,
        text: &str,
        claim: &super::control_claim::ControlClaim,
        audit: i64,
        pressing: bool,
    ) -> Result<Value> {
        let turn = if pressing { self.line_turn(session).await } else { None };
        let super::control_claim::Sent { id, called, line } = self
            .persist_controlled_message(storage, claim, audit, request_id, text, pressing)
            .await?;
        self.notify_message_persisted(Arc::from(session), id);
        if let Some((at, body)) = line {
            self.offer_line(storage, claim, turn, id, &called, &at, &body).await;
        }
        let wake_requested = self.summon(storage, session, id, &called).await?;
        if pressing {
            let receipt = self.line_status(session, id).await;
            let rides = receipt.as_ref().is_some_and(|v| v["state"] == "offered");
            let why = receipt.as_ref().and_then(|v| v["why"].as_str()).or_else(|| {
                (!rides).then_some("This message was already sent. Read message_status for its receipts.")
            });
            return Ok(json!({"status":"queued", "message_id":id, "wake_requested":wake_requested,
                "rides":rides, "why":why, "next_tool":receipt}));
        }
        Ok(
            json!({"status":"queued", "message_id":id, "wake_requested":wake_requested,
            "note":"Delivery waits behind active turns, gates, Pause and declared halts; dormant sessions must be started. Read message_status for actual receipts."}),
        )
    }

    /// Announce a persisted host row and summon its readers: the `@mentioned`
    /// participants, else the first active one. A Summon queues behind the
    /// live turn, gates, Pause and declared halts; it never replaces the
    /// human's staged text or sends an interrupt. Returns whether any summon
    /// was requested (a dormant session has no ring to ask).
    pub(super) async fn summon_for_message(
        &self,
        storage: &Storage,
        session: &str,
        id: i64,
        text: &str,
    ) -> Result<bool> {
        self.notify_message_persisted(Arc::from(session), id);
        let called = called_by_message(storage, session, text).await?;
        self.summon(storage, session, id, &called).await
    }

    /// The summons of [`summon_for_message`](Self::summon_for_message), for
    /// those of `called` that have not read the row.
    pub(super) async fn summon(&self, storage: &Storage, session: &str, id: i64, called: &[i64]) -> Result<bool> {
        let mut wake_requested = false;
        if let Some(ring) = self.session_ring(session).await {
            for participant_id in unread_by(storage, id, called).await? {
                wake_requested |= ring
                    .try_send(crate::core::sequencer::SequencerCommand::Summon { participant_id })
                    .is_ok();
            }
        }
        Ok(wake_requested)
    }

    async fn control_start(&self, session_id: &str, claim: &super::control_claim::ControlClaim) -> Result<Value> {
        let core = self.app_state.get().and_then(Weak::upgrade).context("application control is not connected to the runtime")?;
        self.start_step(&core, session_id, claim).await?;
        Ok(json!({"status":"started", "session_id":session_id,
            "note":"Agents are available or orienting. Send after start (retry the same message request_id if it was queued while dormant). Resume explicitly to release Pause or a declared halt."}))
    }

    /// The finding that withdrew this gate, as the line in the channel says it,
    /// and the blocking findings that name the gate. Those alone do not tell
    /// which one did it: one may have been answered before the reviewer's turn
    /// ended, and one that names no gate withdraws every gate.
    async fn findings_behind_a_withdrawal(&self, row: &crate::storage::SessionTrayEntry) -> (Option<crate::storage::Finding>, Vec<crate::storage::Finding>) {
        let Some(storage) = self.storage_handle().await else { return (None, Vec::new()) };
        let read = async {
            anyhow::Ok((storage.withdrawal_line(&row.session_id, &row.choice_id).await?, storage.findings_for_session(&row.session_id).await?))
        };
        let (line, findings) = read.await.unwrap_or_else(|e| {
            tracing::warn!(gate = %row.choice_id, error = %e, "what withdrew a card could not be read");
            (None, Vec::new())
        });
        let blocking = || findings.iter().filter(|f| f.severity == "blocking");
        let id = line.as_deref().and_then(|line| super::action_gate::finding_that_withdrew(line, &row.choice_id));
        let mut named = blocking().filter(|f| id.is_some_and(|id| f.finding_uid.starts_with(id)));
        let did_it = match (named.next(), named.next()) {
            (Some(one), None) => Some(one.clone()),
            _ => None,
        };
        (did_it, blocking().filter(|f| f.gate_id.as_deref() == Some(row.choice_id.as_str())).cloned().collect())
    }

    /// The tray row in plain words, for a controller reading a card (feedback
    /// #143): the reviewer's read as recorded (or why there is none), whether
    /// the body files the review covered still match, and the decision. A
    /// read, never a check that authorizes anything — the approval re-hashes
    /// the files itself and refuses a changed or missing one.
    pub(crate) async fn explain_tray_row(&self, row: &crate::storage::SessionTrayEntry) -> Value {
        use crate::storage::{review_state, ReviewState};
        let command = row.command_text.as_deref();
        let state = review_state(row);
        let (status, note) = match state {
            ReviewState::Reviewed if row.reviewed_by.is_none() => ("reviewed", "the queued body was read and nothing blocking was filed, at `at`; who read it was not recorded (a read from before readers were recorded) — the session's current reviewer is not assumed"),
            ReviewState::Reviewed => ("reviewed", "the reviewer read the queued body and filed nothing blocking; the card was parked for the user after that read"),
            ReviewState::Skipped => ("skipped", "the card reached the user WITHOUT a reviewer's read; the prompt says why"),
            ReviewState::QueuedForReview => ("queued_for_review", "waiting for the reviewer's read; it parks for the user (or runs under auto_allow) once they have read it"),
            ReviewState::NotApplicable if row.command_text.is_some() => ("not_applicable", "a push gate has no reviewer step: the pre-push hook parks it for the user directly; whether the pushed commits were reviewed is a matter of the session's review record, not of this card"),
            ReviewState::NotApplicable => ("not_applicable", "a question or request is answered, not reviewed"),
            ReviewState::Unrecorded => ("unrecorded", "no structured review provenance on this row (a card older than the column, or one that never went through the review queue); this is not evidence that it was unreviewed — read the prompt"),
        };
        let mut review = json!({"status": status, "by": row.reviewed_by, "at": row.reviewed_at, "note": note});
        // The gate had its place in the queue, and a reviewer's finding ended it
        // there: no read is recorded, and "filed nothing blocking" is not so.
        let withdrawn_by_a_finding =
            row.status == "withdrawn" && row.picked_option.as_deref() == Some(crate::storage::FINDING_WITHDRAWAL_REASON);
        if withdrawn_by_a_finding {
            let (did_it, related) = self.findings_behind_a_withdrawal(row).await;
            review["note"] = json!(match did_it {
                Some(_) => "a reviewer's blocking finding withdrew this card, so it never reached the user; `finding` is the one",
                None => "a reviewer's blocking finding withdrew this card, so it never reached the user; which one is not known, and `related_findings` are those that name this card",
            });
            let shown = |f: &crate::storage::Finding| json!({"id": f.finding_uid, "by": f.agent, "at": f.created_at, "status": f.status});
            match did_it {
                Some(f) => review["finding"] = shown(&f),
                None => review["related_findings"] = related.iter().map(shown).collect(),
            }
        }
        let unrecorded = state == ReviewState::Unrecorded && !withdrawn_by_a_finding;
        if unrecorded {
            // Which of the two it is, by the row's date.
            let old = match self.storage_handle().await {
                Some(storage) => storage.asked_before_reviews_were_recorded(&row.choice_id).await.unwrap_or_else(|e| {
                    tracing::warn!(?e, "a card's age could not be read");
                    None
                }),
                None => None,
            };
            match old {
                Some(true) => review["note"] = json!("this card is older than bot-hq's record of reviewers' reads, so whether it was read is not known; read the prompt"),
                Some(false) => review["note"] = json!("this card was parked without going through the review queue, so no reviewer was asked to read it as queued; read the prompt and the session's chat"),
                None => {}
            }
        }
        // Feedback #256: this command as an earlier gate, and that gate's read.
        if unrecorded {
            if let Some(storage) = self.storage_handle().await {
                match storage.earlier_read(&row.choice_id).await {
                    Ok(Some(read)) => {
                        let what = if read.changed {
                            "the same command, read then; a file it publishes or the live text it replaces changed since, so what stands now was not read"
                        } else if read.live_uncompared {
                            "the same command and body, read then; whether the live text it replaces changed since is not known"
                        } else {
                            "identical, read then; this gate itself has no read of its own"
                        };
                        review["earlier_read"] = json!({"gate_id": read.gate_id, "by": read.by, "at": read.at, "changed": read.changed, "live_uncompared": read.live_uncompared, "note": what});
                    }
                    Ok(None) => {}
                    Err(e) => review["earlier_read"] = json!({"unknown": e.to_string()}),
                }
            }
        }
        let body_files = match command {
            None => json!({"pinned": false, "paths": [], "current": "none", "note": "no command"}),
            Some(command) => match self.body_files_snapshot(&row.session_id, command).await {
                None => json!({"pinned": false, "paths": [], "current": "none", "note": "the command reads no body file"}),
                Some(Err(path)) => json!({"pinned": row.body_sha256.is_some(), "paths": [path.clone()], "current": format!("missing {path}"),
                    "note": "a body file the command reads does not exist now; an approval would refuse the run"}),
                Some(Ok((now, files))) => {
                    let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
                    let current = match row.body_sha256.as_deref() {
                        None => "not_pinned",
                        Some(then) if then == now => "unchanged",
                        Some(_) => "changed",
                    };
                    json!({"pinned": row.body_sha256.is_some(), "paths": paths, "current": current,
                        "digest": "body_sha256 is one sha256 over every body file's path and bytes in command order — not a plain file hash, so it will not match shasum; compare `current` instead",
                        "note": match current {
                            "unchanged" => "the body files are byte-identical to what was pinned when this parked (what the reviewer read, if there was a read)",
                            "changed" => "a body file changed after it was pinned: an approval re-hashes and REFUSES the run (nothing is published); the agent must re-issue the command, which is re-read by the reviewer",
                            "not_pinned" => "no body hash was recorded when this parked (it predates the check); the files are not re-checked at approval",
                            _ => "",
                        }})
                }
            },
        };
        let live_body = json!({"pinned": row.live_body_sha256.is_some(),
            "note": if row.live_body_sha256.is_some() {
                "live_body_sha256 is the remote body this edit replaces, as it was when this edit was asked for; it is re-read at approval and the edit is refused if it changed"
            } else { "not an edit of a live body, or none was recorded" }});
        // The decision's actor rides a column the row projection leaves out
        // (`decision_actor_json`, written by the delegated-answer claim). The
        // read's failure is kept: an unread actor is not a NULL one.
        let actor = match self.storage_handle().await {
            Some(storage) => sqlx::query_scalar::<_, Option<String>>("SELECT decision_actor_json FROM session_tray WHERE choice_id = ?")
                .bind(&row.choice_id)
                .fetch_optional(storage.pool())
                .await
                .map_err(|e| e.to_string()),
            None => Err("storage is not connected".to_string()),
        };
        let mut decision = decision_explained(&row.status, row.picked_option.as_deref(), row.answered_at.as_deref(), actor);
        if row.status == "answered" {
            if let Some(command) = row.command_text.as_deref() {
                decision["run"] = command_outcome(self, row, command);
            }
        }
        if let Some(receipt) = row.withdrawal() {
            decision["withdrawal"] = json!(receipt);
        }
        if let Some(receipt) = row.replacement() {
            decision["replacement"] = json!(receipt);
        }
        json!({"review": review, "body_files": body_files, "live_body": live_body, "decision": decision})
    }

}

/// Account masking precedes the cut, including on replacement notes.
fn late_answer(mask: &super::account_mask::AccountMask, message_id: i64, at: String, picked: String, limit: usize) -> Value {
    let picked = mask.string(&picked).unwrap_or(picked);
    let mut receipt = json!({"at":at,"picked":super::control_halt::cut_to(&picked,limit),"message_id":message_id});
    if picked.len() > limit {
        receipt["cut"] = json!(true);
        receipt["picked_bytes"] = json!(picked.len());
    }
    receipt
}

/// A tray row's decision as the record shows it (feedback #143, EYES
/// `36985429`). Only an ANSWERED row has a decider. The human UI's resolve
/// is the one answer path that writes no actor, so a successful read of a
/// NULL `decision_actor_json` is the user; a parsed actor is the delegated
/// controller it names. An actor that could not be read (`actor` is `Err`),
/// a row that vanished (`Ok(None)`) or a record without its slug and session
/// leaves the decider UNKNOWN, with the reason — never "the user". A
/// withdrawal (a reviewer's blocking finding, the session's close, a body or
/// recap that could not be posted) answered nothing: its `picked_option` is
/// the host's reason and is reported as that.
fn decision_explained(status: &str, picked: Option<&str>, answered_at: Option<&str>, actor: Result<Option<Option<String>>, String>) -> Value {
    let note = "only the exact text `Approve` approves an Approve/Reject gate; `Reject — <reason>` carries the reason to the executor";
    match status {
        "answered" => {
            // The shared derivation (`storage::tray_decider`): the UI's tray
            // rows name the decider through the same function.
            let decider = crate::storage::tray_decider(status, actor).expect("an answered row has a decider or a reason");
            match decider {
                Ok(by) => json!({"status": status, "picked": picked, "decided_by": by, "answered_at": answered_at, "note": note}),
                Err(why) => json!({"status": status, "picked": picked, "decided_by": null, "decided_by_unknown": why, "answered_at": answered_at, "note": note}),
            }
        }
        "withdrawn" => json!({"status": status, "picked": null, "decided_by": null, "withdrawn_reason": picked,
            "note": "Nobody answered this card. The withdrawal names when, by whom and why where recorded."}),
        _ => json!({"status": status, "picked": null, "decided_by": null, "answered_at": answered_at, "note": note}),
    }
}

/// The same stored row as the card body and hash. A refusal can carry
/// timing from preparation, and only an interruption retains the start.
fn command_outcome(bridge: &SignalingBridge, row: &crate::storage::SessionTrayEntry, command: &str) -> Value {
    if let Some(reason) = &row.run_refusal {
        let status = if row.run_started_at.is_some() { "interrupted" } else { "refused" };
        let mut run = json!({"status":status,"reason":reason,"run_started_at":row.run_started_at});
        if let Some(id) = row.result_row_id {
            run["message_id"] = json!(id);
        }
        run
    } else if row.ran_ms.is_some() || row.result_row_id.is_some() || row.exit_code.is_some() {
        json!({"status":"finished","exit_code":row.exit_code,"ran_ms":row.ran_ms,"message_id":row.result_row_id})
    } else if let Some(start) = &row.run_started_at {
        let bound = super::tray::gate_run_plan(command, Some(row)).1;
        // The claim can precede the guard, or outlive it if result linking failed.
        if bridge.is_gate_running(&row.session_id, &row.choice_id) {
            json!({"status":"running","run_started_at":start,"bound_secs":bound.as_secs()})
        } else {
            json!({"status":"unknown","run_started_at":start,"bound_secs":bound.as_secs(),
                "note":"No result is recorded. Process state and outcome are unknown. Do not re-run it. Read choice again for updates."})
        }
    } else if !matches!(super::util::gate_verdict(row.picked_option.as_deref().unwrap_or("")), crate::policy::ViolationOutcome::Approved) {
        json!({"status":"rejected","reason":"The answer did not approve the command."})
    } else if super::tray::is_scheduled(row) {
        json!({"status":"scheduled","run_not_before":row.run_not_before,"run_not_after":row.run_not_after})
    } else {
        json!({"status":"unclaimed","note":"No host run is recorded. A waiting hook can receive the decision directly."})
    }
}

const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

impl SignalingBridge {
    async fn control_answer(
        &self,
        choice_id: &str,
        picked: String,
        confirm_stale: bool,
        claim: &super::control_claim::ControlClaim,
    ) -> Result<Value> {
        anyhow::ensure!(
            !picked.trim().is_empty() && picked.len() <= 64_000,
            "answer must be non-empty and at most 64 KB"
        );
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("application control is not connected to the runtime")?;
        // Own admission before spawning. The caller can disappear before the
        // task's first poll or while the ring is being released after the run.
        let admission = self.restart_barrier.admit()?;
        let id = choice_id.to_owned();
        let mut ticket = claim.clone();
        let committed = Arc::new(AtomicBool::new(false));
        ticket.answer_committed = Some(committed.clone());
        let task = tokio::spawn(async move {
            let _admission = admission;
            // The caller may have left. The error itself can contain private text.
            core.resolve_controlled_choice(&id, picked, confirm_stale, &ticket).await.inspect_err(|_| {
                tracing::warn!(choice_id = %id, "delegated answer task failed");
            })
        });
        // A dropped JoinHandle detaches the task. Never time out the operation
        // itself, or wait on another database read to establish progress.
        let outcome = match tokio::time::timeout(ANSWER_WAIT, task).await {
            Ok(joined) => joined.context("answer task stopped")??,
            Err(_) => {
                let session_id = claim.target();
                if committed.load(Ordering::Acquire) {
                    if let Some(run) = self.gate_run_info(session_id, choice_id) {
                        return Ok(json!({"status":"running","choice_id":choice_id,"session_id":session_id,
                            "run_started_at":run.started_at,"bound_secs":run.limit.as_secs(),
                            "note":"The command is still running. Ending your turn does not stop it. Read choice or the session record for its result. The asker gets its turn then, subject to existing holds."}));
                    }
                }
                // A slow decision, a closed session or final delivery can all
                // lack a run guard. Never attribute another answer's run to us.
                return Ok(json!({"status":"resolving","choice_id":choice_id,"session_id":session_id,
                    "note":"The answer is still being processed. Read choice for the decision and any command result before acting."}));
            }
        };
        Ok(match outcome {
            ResolveOutcome::Delivered => json!({"status":"delivered", "choice_id":choice_id}),
            ResolveOutcome::DeliveredOutOfBand {
                session_id,
                receipt,
                ..
            } => {
                json!({"status":"recorded", "choice_id":choice_id, "session_id":session_id, "message_id":receipt.map(|r|r.message_id())})
            }
            ResolveOutcome::StaleGateNeedsConfirm { command, asked_at } => {
                json!({"status":"stale_gate_needs_confirmation", "choice_id":choice_id, "command":command, "asked_at":asked_at})
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_record_a_native_or_restart_reason() {
        for (mut args, field, change) in [
            (json!({"action":"native","request":{"operation":"tasks_list","project":"bench"},"why":"ready"}), "/request/operation", json!("task_start")),
            (json!({"action":"restart","commit":"abc","branch":"candidate","review":"ok","dry_run":true,"why":"ready"}), "/dry_run", json!(false)),
        ] {
            let read: AppControlRequest = serde_json::from_value(args.clone()).unwrap();
            assert!(read.reason().is_none());
            *args.pointer_mut(field).unwrap() = change;
            let write: AppControlRequest = serde_json::from_value(args).unwrap();
            assert_eq!(write.reason().unwrap().0, "ready");
        }
    }

    /// EYES `36985429`: every way the actor record can be missing or bad
    /// keeps the decider unknown; only a NULL actor read back from an
    /// answered row is the user; a withdrawal and an open row have no decider.
    #[test]
    fn a_decider_is_named_only_from_a_read_record_of_an_answer() {
        let answered = |actor| decision_explained("answered", Some("Reject — wait"), Some("2026-10-28T22:00:00.000Z"), actor);
        let d = answered(Ok(Some(None)));
        assert_eq!(d["decided_by"], "the user", "{d}");
        let d = answered(Ok(Some(Some(r#"{"slug":"driver","session_id":"s-91409754","participant_id":3}"#.into()))));
        assert_eq!(d["decided_by"], "driver of s-91409754 (delegated controller)", "{d}");
        for (actor, why) in [
            (Err("database is locked".to_string()), "database is locked"),
            (Ok(None), "could not be read again"),
            (Ok(Some(Some("not json".into()))), "malformed"),
            (Ok(Some(Some(r#"{"session_id":"s1"}"#.into()))), "malformed"),
        ] {
            let d = answered(actor);
            assert!(d["decided_by"].is_null(), "{d}");
            assert!(d["decided_by_unknown"].as_str().is_some_and(|w| w.contains(why)), "{why}: {d}");
            assert_eq!(d["picked"], "Reject — wait");
        }
        let d = decision_explained("withdrawn", Some("withdrawn: the reviewer filed a blocking finding"), None, Ok(Some(None)));
        assert!(d["decided_by"].is_null() && d["picked"].is_null(), "{d}");
        assert_eq!(d["withdrawn_reason"], "withdrawn: the reviewer filed a blocking finding");
        let d = decision_explained("withdrawn", None, None, Ok(Some(None)));
        assert!(d["decided_by"].is_null() && d["withdrawn_reason"].is_null(), "an agent's own withdrawal records no reason: {d}");
        for status in ["pending", "queued", "superseded", "auto_running", "auto_resolved"] {
            let d = decision_explained(status, None, None, Ok(Some(None)));
            assert!(d["decided_by"].is_null(), "{status}: no answer, no decider: {d}");
        }
    }

    #[tokio::test]
    async fn late_pick_is_delivered_once_and_follows_the_nearest_replaced_question_without_changing_the_hash() {
        use crate::storage::QuestionKind::Choice;
        let r = super::super::control_conditions::tests::rig().await;
        let s = &r.storage;
        let add = |id, prior| s.insert_tray_entry("t", id, "hands", Choice, "Same question?", None, prior, None);
        let read = |id: &str| asked(&r, json!({"action":"choice","choice_id":id}));
        let first = add("first", None).await.unwrap();
        s.supersede_tray_entry("first").await.unwrap();
        let second = add("second", Some(first)).await.unwrap();
        s.supersede_tray_entry("second").await.unwrap();
        add("third", Some(second)).await.unwrap();
        let pending = read("third").await.unwrap();
        let old = read("first").await.unwrap();
        let claim = r.bridge.control_claim(r.actor.clone(), r.proof.as_ref(), "t".into(), old["sha256"].as_str().unwrap().into()).await.unwrap();
        let refused = r.bridge.claim_delegated_answer(s, "first", "forged", &claim).await.unwrap_err();
        assert!(refused.to_string().contains("replaced"), "{refused}");
        let before = s.messages_for_session("t", None).await.unwrap().len();
        r.bridge.resolve_choice("first","the original pick".into()).await.unwrap();
        let messages = s.messages_for_session("t", None).await.unwrap();
        assert_eq!(messages.len(),before + 1);
        let words = s.user_words_rows("t", 10).await.unwrap();
        assert_eq!(words.len(),1);
        let (message_id, at): (i64,String) = sqlx::query_as("SELECT id, created_at FROM messages WHERE session_id='t' AND origin='user' ORDER BY id DESC LIMIT 1")
            .fetch_one(s.pool()).await.unwrap();
        assert_eq!(words[0].0, message_id);
        assert!(words[0].2.contains("the original pick"));
        let decision = &read("first").await.unwrap()["explained"]["decision"];
        assert_eq!(decision["late_answer"],json!({"at":at,"picked":"the original pick","message_id":message_id}));
        assert_eq!(decision["status"], "superseded");
        assert!(decision["picked"].is_null() && decision["decided_by"].is_null());
        assert!(decision["note"].as_str().unwrap().contains("decided nothing"));
        let next = read("third").await.unwrap();
        assert_eq!(next["sha256"],pending["sha256"]);
        let note = next["explained"]["decision"]["note"].as_str().unwrap();
        assert!(note.contains("first") && note.contains("the original pick"),"{note}");
        r.bridge.resolve_choice("second","closer pick".into()).await.unwrap();
        let next = read("third").await.unwrap();
        let note = next["explained"]["decision"]["note"].as_str().unwrap();
        assert!(note.contains("second") && note.contains("closer pick") && !note.contains("original pick"),"{note}");
        assert_eq!(next["sha256"],pending["sha256"]);
        assert_eq!(next["body"],pending["body"]);
        let claim = r.bridge.control_claim(r.actor.clone(), r.proof.as_ref(), "t".into(), pending["sha256"].as_str().unwrap().into()).await.unwrap();
        assert!(r.bridge.claim_delegated_answer(s, "third", "ok", &claim).await.unwrap().is_some());
        let page = asked(&r, json!({"action":"tray","session_id":"t"})).await.unwrap();
        assert_eq!(page["rows"][2]["late_answer"],decision["late_answer"]);
        assert!(page["rows"][0].get("late_answer").is_none());
    }

    #[tokio::test]
    async fn late_pick_uses_the_delivery_mask_and_the_latest_human_message_only() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED, CANARY_VALUE};
        use crate::storage::QuestionKind::Choice;
        let r = super::super::control_conditions::tests::rig().await;
        let s = &r.storage;
        s.note_account_address("reader@example.com").await.unwrap();
        let id = s.insert_tray_entry("t","ended","hands",Choice,"Question",None,None,None).await.unwrap();
        // A listed option on an old, unmasked row is agent text.
        sqlx::query("UPDATE session_tray SET options_json=? WHERE id=?").bind(json!([CANARY_ASSIGNMENT]).to_string()).bind(id).execute(s.pool()).await.unwrap();
        s.withdraw_tray_entry("ended").await.unwrap();
        let read = || asked(&r,json!({"action":"choice","choice_id":"ended"}));
        r.bridge.resolve_choice("ended", CANARY_ASSIGNMENT.into()).await.unwrap();
        let listed = read().await.unwrap();
        let decision = &listed["explained"]["decision"];
        assert_eq!(decision["late_answer"]["picked"],CANARY_REDACTED);
        assert!(!decision.to_string().contains(CANARY_VALUE));
        assert_eq!(decision["status"],"withdrawn");
        assert!(decision["picked"].is_null());
        let typed = format!("my own text {CANARY_ASSIGNMENT} reader@example.com");
        r.bridge.resolve_choice("ended",typed).await.unwrap();
        let latest = read().await.unwrap();
        let pick = latest["explained"]["decision"]["late_answer"]["picked"].as_str().unwrap();
        assert!(pick.contains(CANARY_VALUE) && !pick.contains("reader@example.com"),"{pick}");
        r.bridge.resolve_choice("ended",format!("{}reader@example.com","界".repeat(24000))).await.unwrap();
        let long = read().await.unwrap();
        assert!(long["explained"]["decision"]["late_answer"]["message_id"].is_number());
        let tray = asked(&r,json!({"action":"tray","session_id":"t"})).await.unwrap();
        assert!(tray["rows"][0]["late_answer"]["picked"].as_str().unwrap().len() <= 256);
    }

    #[tokio::test]
    async fn late_pick_never_turns_a_gate_request_close_command_or_chat_text_into_a_decision() {
        use crate::storage::QuestionKind::*;
        let r = super::super::control_conditions::tests::rig().await;
        let s = &r.storage;
        let menu = ["Approve".to_owned(),"Reject".to_owned()];
        for (id,kind,command) in [("gate",Approval,None),("request",Request,None),("close",Close,None),
            ("command",Choice,Some("false")),("legacy",Choice,None),("plain",Choice,None)] {
            let options = (id == "legacy").then_some(menu.as_slice());
            s.insert_tray_entry("t",id,"hands",kind,"Same",options,None,command).await.unwrap();
            s.withdraw_tray_entry(id).await.unwrap();
            r.bridge.resolve_choice(id,"Approve".into()).await.unwrap();
        }
        let prior = s.get_tray_entry("plain").await.unwrap().unwrap().id;
        for (session,id,agent) in [("t","copy","hands"),("t","peer","eyes"),("d","foreign","hands")] {
            s.insert_tray_entry(session,id,agent,Choice,"Same",None,Some(prior),None).await.unwrap();
        }
        s.insert_tray_entry("t","spoof","hands",Choice,"Same",None,None,None).await.unwrap();
        s.withdraw_tray_entry("spoof").await.unwrap();
        let fake = r#"{"late_pick":{"choice_id":"spoof","picked":"Approve"}}"#;
        s.post_to_channel("t","user",None,"text",fake,None).await.unwrap();
        for id in ["gate","request","close","command","legacy","peer","foreign","spoof"] {
            let page = asked(&r,json!({"action":"choice","choice_id":id})).await.unwrap();
            let decision = &page["explained"]["decision"];
            assert!(decision.get("late_answer").is_none() && decision["picked"].is_null(),"{id} {decision}");
            assert!(!decision["note"].as_str().unwrap().contains("plain"),"{decision}");
        }
        let page = asked(&r,json!({"action":"tray","session_id":"t"})).await.unwrap();
        let late: Vec<_> = page["rows"].as_array().unwrap().iter().filter(|row| row.get("late_answer").is_some()).map(|row| row["choice_id"].as_str().unwrap()).collect();
        assert_eq!(late, ["plain"]);
    }

    async fn asked(r: &super::super::control_conditions::tests::Rig, request: Value) -> Result<Value> {
        let request: AppControlRequest = serde_json::from_value(request).unwrap();
        r.bridge.app_control("c", "hands", request, r.proof.as_ref()).await.map(|reply| reply["result"].clone())
    }

    #[cfg(unix)]
    mod answer_tests {
        use super::*;
        use crate::core::sequencer::SequencerCommand;
        use crate::signaling::bridge::control_conditions::tests::{rig, Rig};
        use tokio::time::{sleep, timeout, Duration};

        struct Gate {
            r: Rig,
            dir: tempfile::TempDir,
            core: Arc<crate::core::AppState>,
            rx: tokio::sync::mpsc::Receiver<SequencerCommand>,
            answer: Value,
        }

        impl Gate {
            async fn new(command: Option<&str>) -> Self {
                let r = rig().await;
                let dir = tempfile::tempdir().unwrap();
                let server = crate::signaling::start_signaling_server(r.bridge.clone()).await.unwrap();
                let core = crate::core::AppState::new_shared(
                    crate::paths::Paths::for_data_dir(dir.path().to_owned()), r.storage.clone(), server,
                ).await;
                sqlx::query("UPDATE sessions SET working_repo_path = ? WHERE id = 't'")
                    .bind(dir.path().to_str().unwrap()).execute(r.storage.pool()).await.unwrap();
                let (tx, rx) = tokio::sync::mpsc::channel(16);
                r.bridge.register_session_sequencer("t".into(), tx).await;
                r.storage.insert_tray_entry("t", "gate", "hands", crate::storage::QuestionKind::Approval,
                    "Run?", Some(&["Approve".into(), "Reject".into()]), None, command).await.unwrap();
                r.storage.set_tray_run_timeout_secs("gate", 90).await.unwrap();
                let card = asked(&r, json!({"action":"choice","choice_id":"gate"})).await.unwrap();
                let answer = json!({"action":"answer","choice_id":"gate","picked":"Approve","confirm_stale":true,
                    "expected_choice_sha256":card["sha256"],"why":"run the test"});
                Self { r, dir, core, rx, answer }
            }

            async fn launched(&self) {
                timeout(Duration::from_secs(10), async {
                    while !self.dir.path().join("starts").exists() {
                        sleep(Duration::from_millis(10)).await;
                    }
                }).await.expect("command never signalled readiness");
            }

            async fn finish(&mut self) {
                self.finish_after(None).await;
            }

            async fn finish_after(&mut self, click: Option<i64>) {
                assert!(!self.r.bridge.restart_barrier.try_close("probe").unwrap());
                let quiet = json!(self.r.bridge.restart_quiet(&self.r.storage).await.unwrap());
                assert_eq!(quiet["running_gates"], 1);
                assert_eq!(quiet["active_commands"], 1);
                // Hold finish_choice_resolution after the bridge has sent the
                // wake and dropped its own inputs. The task still owns one.
                let sessions = self.core.sessions.lock().await;
                std::fs::write(self.dir.path().join("release"), []).unwrap();
                timeout(Duration::from_secs(10), async {
                    while self.rx.is_empty() {
                        sleep(Duration::from_millis(10)).await;
                    }
                }).await.unwrap();
                assert!(!self.r.bridge.restart_barrier.try_close("probe").unwrap());
                drop(sessions);
                timeout(Duration::from_secs(10), async {
                    while !self.r.bridge.restart_barrier.try_close("probe").unwrap() {
                        sleep(Duration::from_millis(10)).await;
                    }
                }).await.unwrap();
                assert!(self.r.bridge.restart_barrier.open("probe"));
                let row = self.r.storage.get_tray_entry("gate").await.unwrap().unwrap();
                let messages = self.r.storage.messages_for_session("t", click).await.unwrap();
                let mut wakes = 0;
                while let Ok(cmd) = self.rx.try_recv() {
                    match cmd {
                        SequencerCommand::GateResolved { resume: true, .. } => wakes += 1,
                        SequencerCommand::UserMessage { .. } => panic!("duplicate release"),
                        _ => {}
                    }
                }
                assert!(row.run_started_at.is_some());
                assert_eq!((row.exit_code, row.result_row_id.is_some(), messages.len(), wakes),
                    (Some(7), true, 1, 1), "approved command lost its exit, result message or wake");
                let message = self.r.storage.message_content(row.result_row_id.unwrap()).await.unwrap().unwrap();
                assert!(message.contains("Output:"), "{message}");
                assert_eq!(std::fs::read_to_string(self.dir.path().join("starts")).unwrap(), "x");
                assert!(!self.r.bridge.is_gate_running("t", "gate"));
            }
        }

        const WAIT: &str = "printf x >> starts; while [ ! -f release ]; do sleep 0.02; done; exit 7";

        #[tokio::test]
        async fn dropped_answer_preserves_command_result_and_wake() {
            let mut gate = Gate::new(Some(WAIT)).await;
            tokio::select! {
                reply = asked(&gate.r, gate.answer.clone()) => panic!("premature reply {reply:?}"),
                _ = gate.launched() => {}
            }
            gate.finish().await;
            gate.audit("started").await;
        }

        impl Gate {
            async fn run(&self) -> Value {
                asked(&self.r, json!({"action":"choice","choice_id":"gate"})).await.unwrap()
                    ["explained"]["decision"]["run"].clone()
            }

            async fn audit(&self, expected: &str) {
                let outcome: String = sqlx::query_scalar("SELECT outcome FROM application_control_audit WHERE operation='answer' ORDER BY id LIMIT 1")
                    .fetch_one(self.r.storage.pool()).await.unwrap();
                assert_eq!(outcome, expected);
                let log: String = sqlx::query_scalar("SELECT body FROM session_documents WHERE session_id='c' AND slug='driver-log'")
                    .fetch_one(self.r.storage.pool()).await.unwrap();
                assert_eq!(log.matches("run the test").count(), 1);
            }
        }

        #[tokio::test]
        async fn answer_wait_expires_before_the_command() {
            let mut gate = Gate::new(Some(WAIT)).await;
            wait_for_running(&gate).await;
            let run = gate.run().await;
            assert_eq!(run["status"], "running");
            assert_eq!(run["bound_secs"], 90);
            assert!(run["run_started_at"].is_string());
            assert!(asked(&gate.r, gate.answer.clone()).await.unwrap_err().to_string().contains("answered"));
            gate.finish().await;
            let done = gate.run().await;
            assert_eq!(done["status"], "finished");
            assert_eq!(done["exit_code"], 7);
            assert!(done["ran_ms"].is_number() && done["message_id"].is_number());
            assert!(asked(&gate.r, gate.answer.clone()).await.unwrap_err().to_string().contains("answered"));
            gate.core.resolve_choice("gate", "Approve".into(), true).await.unwrap();
            assert_eq!(gate.run().await, done);
            assert_eq!(std::fs::read_to_string(gate.dir.path().join("starts")).unwrap(), "x");
            gate.audit("ok").await;
        }

        #[tokio::test]
        async fn answer_without_why_survives_a_second_approve_click_during_the_run() {
            let mut gate = Gate::new(Some(WAIT)).await;
            gate.answer.as_object_mut().unwrap().remove("why");
            wait_for_running(&gate).await;
            let run = gate.run().await;
            gate.core.resolve_choice("gate", "Approve".into(), true).await.unwrap();
            assert_eq!(gate.run().await, run);
            assert!(gate.rx.is_empty());
            // A late click records the user's words. It delivers no output.
            let clicks = gate.r.storage.messages_for_session("t", None).await.unwrap();
            assert_eq!(clicks.len(), 1);
            assert!(!clicks[0].content.contains("Output:"));
            gate.finish_after(Some(clicks[0].id)).await;
        }

        async fn wait_for_running(gate: &Gate) {
            let mut answer = Box::pin(asked(&gate.r, gate.answer.clone()));
            tokio::select! {
                reply = &mut answer => panic!("premature reply {reply:?}"),
                _ = gate.launched() => {}
            }
            // Advance the wait clock only after the child signalled. The
            // command's own 90 s bound remains well ahead of the deadline.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(31)).await;
            tokio::time::resume();
            let reply = timeout(Duration::from_secs(3), answer).await.expect("answer held the turn").unwrap();
            assert_eq!(reply["status"], "running", "{reply}");
            assert_eq!(reply["choice_id"], "gate");
            assert_eq!(reply["session_id"], "t");
            assert!(reply["run_started_at"].is_string());
            assert_eq!(reply["bound_secs"], 90);
        }

        #[tokio::test]
        async fn short_answer_rejection_and_choice_without_command() {
            let gate = Gate::new(Some("exit 0")).await;
            let reply = asked(&gate.r, gate.answer.clone()).await.unwrap();
            assert_eq!(reply["status"], "recorded");
            let run = gate.run().await;
            assert_eq!(run["exit_code"], 0);
            assert_eq!(run["message_id"], reply["message_id"]);

            let mut gate = Gate::new(Some("touch unwanted")).await;
            gate.answer["picked"] = json!("Reject — wait");
            let reply = asked(&gate.r, gate.answer.clone()).await.unwrap();
            assert_eq!(reply["status"], "recorded");
            assert_eq!(gate.run().await["status"], "rejected");
            assert!(!gate.dir.path().join("unwanted").exists());

            let gate = Gate::new(None).await;
            assert_eq!(asked(&gate.r, gate.answer.clone()).await.unwrap()["status"], "recorded");
            let card = asked(&gate.r, json!({"action":"choice","choice_id":"gate"})).await.unwrap();
            assert!(card["explained"]["decision"].get("run").is_none());
        }

        #[tokio::test]
        async fn choice_claim_needs_a_live_guard_to_report_running() {
            let gate = Gate::new(Some("true")).await;
            let s = &gate.r.storage;
            s.answer_tray_entry("gate", "Approve").await.unwrap();
            assert!(s.claim_gate_run("gate").await.unwrap());
            let row = s.get_tray_entry("gate").await.unwrap().unwrap();
            let read = || asked(&gate.r, json!({"action":"choice","choice_id":"gate"}));
            let before = read().await.unwrap();
            let guard = gate.r.bridge.note_gate_running("t", "gate", Duration::from_secs(90));
            let during = read().await.unwrap();
            drop(guard); // No result linked, just as after a failed write.
            let after = read().await.unwrap();
            assert_eq!(during["explained"]["decision"]["run"]["status"], "running");
            for card in [before, after] {
                assert_eq!(card["sha256"], during["sha256"]);
                let run = &card["explained"]["decision"]["run"];
                assert_eq!(run["status"], "unknown");
                assert_eq!(run["run_started_at"], json!(row.run_started_at));
                assert_eq!(run["bound_secs"], 90);
                let note = run["note"].as_str().unwrap();
                assert!(note.contains("No result is recorded") && note.contains("Process state and outcome are unknown")
                    && note.contains("Do not re-run"), "{note}");
            }
        }

        #[tokio::test]
        async fn choice_links_the_scheduled_refusal_message() {
            let gate = Gate::new(Some("true")).await;
            let s = &gate.r.storage;
            assert!(s.set_tray_run_window("gate", "2000-01-01T00:00:00Z", "2000-01-01T00:01:00Z").await.unwrap());
            s.answer_tray_entry("gate", "Approve").await.unwrap();
            let row = s.get_tray_entry("gate").await.unwrap().unwrap();
            assert_eq!(gate.r.bridge.run_scheduled_gate(s, &row, None).await, Some(false));
            let id = s.get_tray_entry("gate").await.unwrap().unwrap().result_row_id.unwrap();
            assert!(s.message_content(id).await.unwrap().unwrap().contains("run window closed"));
            let run = gate.run().await;
            assert_eq!(run["status"], "refused");
            assert_eq!(run["message_id"], id);
        }

        #[tokio::test]
        async fn choice_distinguishes_refusal_and_interruption() {
            for interrupted in [false, true] {
                let gate = Gate::new(Some("true")).await;
                let s = &gate.r.storage;
                s.answer_tray_entry("gate", "Approve").await.unwrap();
                assert!(s.claim_gate_run("gate").await.unwrap());
                if interrupted {
                    s.set_tray_run_interrupted("gate", "cut off").await.unwrap();
                } else {
                    s.set_tray_run_refusal("gate", "expired").await.unwrap();
                    s.set_tray_run_result("gate", None, None, 10).await.unwrap();
                }
                let run = gate.run().await;
                assert_eq!(run["status"], if interrupted { "interrupted" } else { "refused" });
                assert_eq!(run["reason"], if interrupted { "cut off" } else { "expired" });
            }
        }
    }

    /// Another controller's condition is not in the reply, and it takes no
    /// place on a page of one.
    #[tokio::test]
    async fn an_events_page_is_full_of_rows_its_reader_may_see() {
        use crate::storage::{condition_event_ref, condition_event_session, NewControlEvent};
        let r = super::super::control_conditions::tests::rig().await;
        let theirs = NewControlEvent {
            session_id: condition_event_session("secret-plan"),
            kind: "condition_met".into(),
            ref_id: Some(condition_event_ref(7, 70)),
            detail: Some("their file is there".into()),
            source_session: Some("d".into()),
            source_slug: Some("hands".into()),
            ..Default::default()
        };
        r.storage.insert_control_event(&theirs).await.unwrap();
        let mine = r.storage.insert_control_event(&NewControlEvent { session_id: "t".into(), kind: "message".into(), ..Default::default() }).await.unwrap();
        let page = asked(&r, json!({"action": "events", "since_id": 0, "limit": 1})).await.unwrap();
        assert_eq!((page["events"].as_array().unwrap().len(), &page["events"][0]["id"], &page["scanned"], &page["more"]), (1, &json!(mine), &json!(2), &json!(false)));
        assert!(!page.to_string().contains("secret-plan") && !page.to_string().contains("their file"), "{page}");
    }

    /// A text cut to its start is masked first: whichever part of an address
    /// the cut would leave, none of it is in the reply, of a halt or of a text
    /// too long for the page.
    #[tokio::test]
    async fn an_address_across_the_cut_of_an_event_leaves_no_half() {
        use crate::storage::{NewControlEvent, EVENT_DETAIL_BYTES};
        let r = super::super::control_conditions::tests::rig().await;
        r.storage.note_account_address("quizzical.owl@example.com").await.unwrap();
        for before in [1, 5, 9, 13, 14, 15, 20, 24, 25] {
            for (kind, after) in [("halt_declared", 500), ("message", 30_000)] {
                let detail = format!("{} quizzical.owl@example.com {}", "x".repeat(EVENT_DETAIL_BYTES - before - 1), "y".repeat(after));
                let row = NewControlEvent { session_id: "t".into(), kind: kind.into(), detail: Some(detail), ..Default::default() };
                let id = r.storage.insert_control_event(&row).await.unwrap();
                let page = asked(&r, json!({"action": "events", "since_id": id - 1, "limit": 1})).await.unwrap();
                let shown = &page["events"][0];
                assert!(shown["detail_bytes"].is_u64() && shown["detail"].as_str().unwrap().len() <= EVENT_DETAIL_BYTES, "{shown}");
                let text = shown["detail"].as_str().unwrap().trim_start_matches('x').trim_end_matches('y').trim();
                assert!("[address]".starts_with(text), "{kind}, {before} bytes before the cut: {text}");
            }
        }
    }

    /// The start of a text that is JSON is shown as the mask of the whole left
    /// it: by its letters, `\n` and another's address would read as a known one
    /// and the escape would be gone.
    #[tokio::test]
    async fn the_start_of_an_events_json_text_keeps_its_escapes() {
        use crate::storage::{NewControlEvent, EVENT_DETAIL_BYTES};
        let r = super::super::control_conditions::tests::rig().await;
        r.storage.note_account_address("name@example.com").await.unwrap();
        for (kind, rest) in [("halt_declared", 500), ("message", 30_000)] {
            let detail = json!({"a": "asked\name@example.com, then name@example.com", "z": "y".repeat(rest)}).to_string();
            let row = NewControlEvent { session_id: "t".into(), kind: kind.into(), detail: Some(detail.clone()), ..Default::default() };
            let id = r.storage.insert_control_event(&row).await.unwrap();
            let page = asked(&r, json!({"action": "events", "since_id": id - 1, "limit": 1})).await.unwrap();
            let expected = detail.replace("then name@example.com", "then [address]");
            assert_eq!(page["events"][0]["detail"], expected[..EVENT_DETAIL_BYTES], "{kind}");
        }
    }

    /// What was said is masked for a controller like the whole channel.
    #[tokio::test]
    async fn what_was_said_comes_without_the_tool_traffic_and_masked() {
        let r = super::super::control_conditions::tests::rig().await;
        r.storage.note_account_address("me@example.com").await.unwrap();
        r.storage.post_to_channel("t", "participant", Some("hands"), "text", "billed to me@example.com", None).await.unwrap();
        for _ in 0..12 {
            r.storage.post_to_channel("t", "participant", Some("hands"), "tool_use", "{}", None).await.unwrap();
        }
        let page = asked(&r, json!({"action": "history", "session_id": "t", "query": {"source": "said"}})).await.unwrap();
        assert_eq!((page["records"].as_array().unwrap().len(), &page["records"][0]["body"]), (1, &json!("billed to [address]")));
        assert!(page["next_before_id"].is_null() && page["note"].as_str().unwrap().contains("thinking is never recorded"), "{page}");
    }

    /// The same part as the session's own participant gets, of the masked text:
    /// an address in it can't be searched for, and a line too long names the
    /// place its pages start at in that text.
    #[tokio::test]
    async fn a_part_of_a_document_is_cut_from_the_masked_text() {
        let r = super::super::control_conditions::tests::rig().await;
        r.storage.note_account_address("me@example.com").await.unwrap();
        let line = format!("{}The bill of me@example.com; {}", "x".repeat(900), "y".repeat(900));
        let control_chars = "\u{1}".repeat(9_000);
        let body = format!("# Plan\nme@example.com wrote\n## Costs\n{line}\nshort bill\n## Raw\n{control_chars}\nend");
        r.storage.upsert_session_document("t", "plan", &body, Some("plan")).await.unwrap();
        let read = |part: Value| {
            let mut request = json!({"action": "document", "session_id": "t", "slug": "plan"});
            request.as_object_mut().unwrap().extend(part.as_object().unwrap().clone());
            asked(&r, request)
        };
        let shown = read(json!({"grep": "bill"})).await.unwrap();
        assert_eq!((shown["matches"].as_array().unwrap().len(), &shown["matches"][0]["line"], &shown["matches"][1]["text"]), (2, &json!(4), &json!("short bill")));
        let text = shown["matches"][0]["text"].as_str().unwrap();
        assert!(text.contains("The bill of [address]; yyy") && text.len() < 700, "{text}");
        assert_eq!(read(json!({"grep": "me@example"})).await.unwrap()["matches"], json!([]));
        let shown = read(json!({"heading": "costs", "grep": "short"})).await.unwrap();
        assert_eq!((&shown["heading"], &shown["matches"]), (&json!("Costs"), &json!([{"line": 5, "text": "short bill"}])));
        let masked = body.replace("me@example.com", "[address]");
        let own = super::super::doc_part("plan", &masked, super::super::DocPart { heading: Some("costs"), ..Default::default() }, super::super::DocRoom::OWN).unwrap();
        let shown = read(json!({"heading": "costs"})).await.unwrap();
        assert_eq!((&shown["body"], &shown["lines"], &shown["total_bytes"]), (&own["body"], &own["lines"], &json!(masked.len())));

        let refused = read(json!({"lines": "7"})).await.unwrap_err().to_string();
        let at: usize = refused.rsplit(' ').next().unwrap().parse().unwrap();
        assert_eq!(at, masked.find('\u{1}').unwrap(), "{refused}");
        let (mut rest, mut offset) = (String::new(), json!(at));
        while !offset.is_null() {
            let page = read(json!({"offset_bytes": offset})).await.unwrap();
            rest += page["body"].as_str().unwrap();
            offset = page["next_offset_bytes"].clone();
        }
        assert_eq!(rest, masked[at..]);
        let refused = read(json!({"lines": "1", "offset_bytes": 4})).await.unwrap_err().to_string();
        assert!(refused.contains("offset_bytes pages the whole body"), "{refused}");

        let rows = (1..=80).map(|i| format!("hit {i} {}", "面\"".repeat(i))).collect::<Vec<_>>();
        let body = format!("hit outside\n# Here\n{}\n# Next\nhit outside", rows.join("\n"));
        r.storage.upsert_session_document("t", "plan", &body, Some("plan")).await.unwrap();
        let mut query = json!({"heading":"Here","grep":"hit"});
        let mut end = 82;
        loop {
            let page = read(query).await.unwrap();
            assert!(page.to_string().len() <= 8192);
            let hits = page["matches"].as_array().unwrap();
            assert!(!hits.is_empty());
            for hit in hits.iter().rev() {
                assert_eq!(hit["line"], end);
                end -= 1;
            }
            if end == 2 { break; }
            assert_eq!(page["left_out"], end - 2);
            assert_eq!(page["next_lines"], format!("2-{end}"));
            query = json!({"lines":page["next_lines"], "grep":"hit"});
        }
        let slug = "\"".repeat(5000);
        r.storage.upsert_session_document("t", &slug, "found", None).await.unwrap();
        for (pattern, count) in [("absent", 0), ("found", 1)] {
            let page = read(json!({"slug":slug,"grep":pattern})).await.unwrap();
            assert!(page.to_string().len() <= 8192);
            assert_eq!(page["slug_cut"], true);
            assert_eq!(page["matches"].as_array().unwrap().len(), count);
        }
    }

    #[tokio::test]
    async fn events_fold_markers_except_the_requested_kind() {
        use crate::storage::{NewControlEvent, JOURNAL_SESSION};
        let r = super::super::control_conditions::tests::rig().await;
        let mut ids = Vec::new();
        for kind in ["journal_gap", "journal_restart", "journal_gap", "message", "journal_restart"] {
            let session = if kind == "message" { "t" } else { JOURNAL_SESSION };
            ids.push(r.storage.insert_control_event(&NewControlEvent {
                session_id: session.into(), kind: kind.into(), detail: Some("whole".into()), ..Default::default()
            }).await.unwrap());
        }
        // The times belong to the endpoint ids even if the clock moved back.
        for (i, at) in [(0, "2099-01-02T00:00:00Z"), (2, "2099-01-01T00:00:00Z")] {
            sqlx::query("UPDATE control_events SET at = ? WHERE id = ?").bind(at).bind(ids[i]).execute(r.storage.pool()).await.unwrap();
        }
        let page = asked(&r, json!({"action":"events","limit":1})).await.unwrap();
        assert_eq!(page["events"][0]["id"], ids[3]);
        assert_eq!(page["next_since_id"], ids[3]);
        assert_eq!(page["markers"]["journal_gap"], json!({"count":2, "first_id":ids[0], "last_id":ids[2],
            "first_at":"2099-01-02T00:00:00Z", "last_at":"2099-01-01T00:00:00Z"}));
        assert_eq!(page["markers"]["journal_restart"]["count"], 1);
        let tail = asked(&r, json!({"action":"events","since_id":ids[3],"limit":1})).await.unwrap();
        assert_eq!(tail["events"], json!([]));
        assert_eq!(tail["markers"]["journal_restart"]["first_id"], ids[4]);
        assert_eq!(tail["next_since_id"], ids[4]);
        let first = asked(&r, json!({"action":"events","sessions":["t","*"],"kinds":["message","journal_restart"],"limit":1})).await.unwrap();
        assert_eq!(first["events"][0]["id"], ids[1]);
        assert_eq!(first["events"][0]["detail"], "whole");
        assert_eq!(first["markers"]["journal_gap"]["count"], 1);
        assert!(first["markers"].get("journal_restart").is_none());
        let next = asked(&r, json!({"action":"events","kinds":["journal_restart"],"since_id":ids[1],"limit":1})).await.unwrap();
        assert_eq!(next["events"][0]["id"], ids[4]);
        assert_eq!(next["markers"]["journal_gap"]["first_id"], ids[2]);
    }

    /// A page of long texts stays inside a reply, its markers with it; the row
    /// left out opens the next page, and one far too long is cut.
    #[tokio::test]
    async fn an_events_page_stays_inside_the_reply() {
        use crate::storage::{NewControlEvent, JOURNAL_SESSION};
        let r = super::super::control_conditions::tests::rig().await;
        let row = |session: &str, detail: String| NewControlEvent { session_id: session.into(), kind: if session == JOURNAL_SESSION { "journal_gap" } else { "message" }.into(), detail: Some(detail), ..Default::default() };
        let mut ids = Vec::new();
        for n in 0..100 {
            let session = if n % 10 == 9 { JOURNAL_SESSION } else { "t" };
            let id = r.storage.insert_control_event(&row(session, "\"é\u{1}\n ".repeat(140))).await.unwrap();
            if session != JOURNAL_SESSION { ids.push(id); }
        }
        let long = r.storage.insert_control_event(&row("t", "\u{1}".repeat(60_000))).await.unwrap();
        ids.push(long);
        ids.push(r.storage.insert_control_event(&row("t", "after".into())).await.unwrap());
        let (mut at, mut walked, mut markers) = (0, Vec::new(), 0);
        loop {
            let page = asked(&r, json!({"action": "events", "since_id": at, "limit": 100})).await.unwrap();
            assert!(page.to_string().len() < 47_500, "{} bytes", page.to_string().len());
            let shown = page["events"].as_array().unwrap();
            assert!(!shown.is_empty(), "every call gets further");
            if let Some(cut) = shown.iter().find(|e| e["id"] == json!(long)) {
                assert_eq!((cut["detail"].as_str().unwrap().len(), &cut["detail_bytes"]), (200, &json!(60_000)));
            }
            walked.extend(shown.iter().map(|e| e["id"].as_i64().unwrap()));
            markers += page["markers"]["journal_gap"]["count"].as_i64().unwrap_or_default();
            assert!(page["next_since_id"].as_i64().unwrap() > at);
            at = page["next_since_id"].as_i64().unwrap();
            if page["more"] == json!(false) {
                break;
            }
        }
        assert_eq!((walked, markers), (ids, 10));
    }
}
