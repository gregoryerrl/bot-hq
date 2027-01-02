//! The control-event journal (Plan 5c-1): ONE task subscribed to the bridge's
//! own `SignalingEvent` broadcast — the stream the desktop UI already consumes
//! — appends a `control_events` row per event a controller may care about, so
//! `app_control events` can page them forward by id (`storage::control_events`).
//! A single join point, no emit scattered through the writers.
//!
//! What it keeps: a message row (tool rows excluded; a delegated message
//! carries the controller that sent it as its source), a decision parked or
//! resolved, a halt declared or cleared, a session closed, a participant's
//! health, an activity transition (a repeated state once), an urgent gate, a
//! phase vote, a document or findings change, a roster change. What it does
//! not: configuration, context meters, attention toggles, staging plumbing.
//!
//! Durability is the broadcast's, which starts AFTER the source row exists and
//! is fire-and-forget (eyes-2, Plan 5c review): a process that dies between
//! the source write and the journal insert loses the event, and a new receiver
//! after a restart knows nothing of it. So the task writes a `journal_restart`
//! marker when it starts and RECONCILES the two durable attention states —
//! EVERY pending decision and standing halt of every open session, deduped by
//! a stable identity (the choice id; the halt's declared-at stamp, carried as
//! `ref_id`) against what the journal already holds — and a lagged receiver
//! writes a `journal_gap` row with the count it dropped. No time cutoff: the
//! newest journal row proves nothing about what was covered (a crash halfway
//! through a catch-up, or an older source event beside a newer unrelated row,
//! would otherwise be skipped for good). The same identity check keeps a
//! `PendingChoice` buffered during the catch-up from landing twice. A reader
//! sees the discontinuity instead of a smooth story; everything else (a
//! message, an activity flip) may be missing across a crash, and the contract
//! says so.
//!
//! Cost without a controller: the chatty kinds (`message`, `activity`) are
//! journaled only while some enabled participant of an open session holds the
//! application-control grant (re-read every 30 s and on roster changes); the
//! attention kinds are rare and always kept, which is what reconciliation
//! rebuilds anyway.

use super::*;
use super::control_halt::halt_detail;
use crate::storage::{AttentionRow, NewControlEvent, EVENT_DETAIL_BYTES, CONTROL_EVENT_MAX_ROWS, CONTROL_EVENT_RETENTION_DAYS, JOURNAL_SESSION};
use anyhow::Context as _;
use std::sync::atomic::AtomicU32;
/// How often the retention sweep runs, in inserts.
const SWEEP_EVERY: u32 = 200;
/// How long the controller-presence answer is trusted.
const PRESENCE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// The journal's live state — the task's and, in tests, the caller's.
pub struct ControlEventJournal {
    bridge: Weak<SignalingBridge>,
    last_activity: Mutex<HashMap<String, String>>,
    presence: Mutex<Option<(bool, std::time::Instant)>>,
    inserts: AtomicU32,
    /// The watches and their wake (Plan 5c-2): every row written goes to it.
    watches: super::control_watches::WatchEngine,
}

/// Detail text is cut here: a reader wanting the whole thing reads the row
/// it came from. A halt's has none once released: [`halt_detail`].
fn cut(text: &str) -> String {
    let redacted = crate::policy::secret_scan::redact(text);
    let end = crate::text::floor_char_boundary(&redacted, EVENT_DETAIL_BYTES.min(redacted.len()));
    redacted[..end].to_string()
}

/// A write the journal task answers ([`SignalingBridge::journal_native_turn_end`]).
pub(crate) enum JournalRequest {
    TurnEnd(crate::native::area::TurnEndSeen, tokio::sync::oneshot::Sender<anyhow::Result<i64>>),
    RunLost(crate::native::area::RunLostSeen, tokio::sync::oneshot::Sender<anyhow::Result<i64>>),
    ReviewDone(crate::native::review::life::DoneSeen, tokio::sync::oneshot::Sender<anyhow::Result<i64>>),
}

/// What a `native_turn_end` row says the run did: one turn end, or every
/// one it covers (those a saying left out are named by the next one).
fn turn_ends_said(from: i64, count: i64) -> String {
    if from < count {
        format!("has ended turns (its turn ends {from}–{count})")
    } else {
        format!("has ended a turn (its turn end {count})")
    }
}

impl ControlEventJournal {
    fn new(bridge: &Arc<SignalingBridge>) -> Arc<Self> {
        Arc::new(Self {
            bridge: Arc::downgrade(bridge),
            last_activity: Mutex::new(HashMap::new()),
            presence: Mutex::new(None),
            inserts: AtomicU32::new(0),
            watches: super::control_watches::WatchEngine::new(),
        })
    }

    async fn storage(&self) -> Option<Storage> {
        self.bridge.upgrade()?.storage_handle().await
    }

    /// The restart marker, then every pending decision and standing halt the
    /// journal has no row for yet — the attention state the previous process
    /// may not have journaled, whatever its last row's time says.
    pub async fn start(&self) {
        let Some(storage) = self.storage().await else { return };
        let _ = storage
            .insert_control_event(&NewControlEvent {
                session_id: JOURNAL_SESSION.into(),
                kind: "journal_restart".into(),
                detail: Some(format!(
                    "journal restarted{}; events before this row may be missing; pending decisions and standing halts not yet journaled are re-listed below",
                    if crate::restart::launched_by().is_some() { crate::storage::PLANNED_RESTART } else { "" }
                )),
                ..Default::default()
            })
            .await;
        self.reconcile_attention(&storage).await;
        // Plan 5c-2: every wake watch, from its own cursor — a row that
        // committed before the engine saw it, or that a late start missed, is
        // found here; a pending one is retried.
        if let Some(bridge) = self.bridge.upgrade() {
            self.watches.rearm_all(&bridge, &storage).await;
        }
    }

    /// The reconciliation alone (the start's second half), for a live gap.
    async fn reconcile_attention(&self, storage: &Storage) {
        let attention = |rows: Vec<AttentionRow>, kind: &str, kept: fn(&str) -> String| {
            rows.into_iter()
                .map(|r| NewControlEvent {
                    session_id: r.session_id,
                    kind: kind.into(),
                    agent: Some(r.agent),
                    ref_id: r.ref_id,
                    detail: Some(kept(&r.detail)),
                    ..Default::default()
                })
                .collect::<Vec<_>>()
        };
        let mut rows = Vec::new();
        match storage.pending_decisions_open().await {
            Ok(decisions) => rows.extend(attention(decisions, "decision_pending", cut)),
            Err(e) => tracing::warn!(?e, "control-event journal could not list pending decisions"),
        }
        match storage.standing_halts_open().await {
            Ok(halts) => rows.extend(attention(halts, "halt_declared", halt_detail)),
            Err(e) => tracing::warn!(?e, "control-event journal could not list standing halts"),
        }
        for row in rows {
            self.insert_once(&storage, row).await;
        }
    }

    /// Insert an attention row unless the journal already holds that
    /// identity (kind, session, `ref_id`). A row with no identity is inserted.
    async fn insert_once(&self, storage: &Storage, mut row: NewControlEvent) {
        // A hold is its controller's own act: it does not wake that controller.
        if let Some((session, slug)) = row.agent.as_deref().filter(|_| row.source_session.is_none()).and_then(crate::storage::held_by) {
            let source = (session.to_string(), slug.to_string());
            (row.source_session, row.source_slug) = (Some(source.0), Some(source.1));
        }
        if let Some(ref_id) = row.ref_id.as_deref() {
            match storage.control_event_exists(&row.kind, &row.session_id, ref_id).await {
                Ok(true) => return,
                Ok(false) => {}
                // Unsure is not "already there": a duplicate beats a lost row.
                Err(e) => tracing::warn!(?e, kind = %row.kind, "control-event journal identity check failed"),
            }
        }
        self.insert(storage, row).await;
    }

    /// The broadcast dropped `n` events before the task read them: the gap
    /// row, then the durable attention state the drop may have hidden is
    /// reconciled (deduped by identity) and every wake watch re-armed, so a
    /// default watcher asleep on a dropped `PendingChoice` or `AwaitingUser`
    /// still wakes without a restart (eyes-2, 5c-2 review).
    pub async fn gap(&self, n: u64) {
        let Some(storage) = self.storage().await else { return };
        self.insert(&storage, NewControlEvent {
            session_id: JOURNAL_SESSION.into(),
            kind: "journal_gap".into(),
            detail: Some(format!("{n} bridge events were dropped before the journal read them; pending decisions and standing halts not yet journaled are re-listed below")),
            ..Default::default()
        })
        .await;
        self.reconcile_attention(&storage).await;
        if let Some(bridge) = self.bridge.upgrade() {
            self.watches.rearm_all(&bridge, &storage).await;
        }
    }

    /// Journal one bridge event, or nothing.
    pub async fn record(&self, event: &SignalingEvent) {
        let Some(storage) = self.storage().await else { return };
        let row = match event {
            SignalingEvent::RingRecovered { session_id, slug, notice_id, reason } => NewControlEvent {
                session_id: session_id.clone(), kind: "ring_recovered".into(),
                agent: Some(slug.clone()), ref_id: notice_id.map(|id| id.to_string()),
                detail: Some(cut(reason)), ..Default::default()
            },
            SignalingEvent::MessagePersisted { session_id, message_id } => {
                if !self.controller_present(&storage).await {
                    return;
                }
                let (origin, kind, slug) = match storage.message_journal_facts(*message_id).await {
                    Ok(Some(facts)) => facts,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!(?error, %session_id, message_id, "could not read channel row for the journal");
                        return;
                    }
                };
                if matches!(kind.as_str(), "tool_use" | "tool_result") {
                    return;
                }
                // A participant's row names it; the human's names "user"; a
                // host row names nobody.
                let agent = match origin.as_str() {
                    "participant" => slug,
                    "user" => Some("user".to_string()),
                    _ => None,
                };
                // A watch wake's notice is journaled as `watch_wake`, never as
                // a message: a wake must never arm another watch.
                let (source_session, source_slug, wake_notice) = match storage.delegated_message_source(*message_id).await {
                    Ok(Some((session, slug, request_id))) => (Some(session), Some(slug), request_id.starts_with("watch:")),
                    _ => (None, None, false),
                };
                NewControlEvent {
                    session_id: session_id.to_string(),
                    kind: if wake_notice { "watch_wake".into() } else { "message".into() },
                    agent,
                    ref_id: Some(message_id.to_string()),
                    detail: Some(kind),
                    source_session,
                    source_slug,
                }
            }
            SignalingEvent::PendingChoice(p) => {
                return self
                    .insert_once(&storage, NewControlEvent {
                        session_id: p.session_id.clone(),
                        kind: "decision_pending".into(),
                        agent: Some(p.agent.clone()),
                        ref_id: Some(p.choice_id.clone()),
                        detail: Some(cut(&p.question)),
                        ..Default::default()
                    })
                    .await;
            }
            SignalingEvent::ChoiceResolved { choice_id, picked, end } => {
                // A withdrawn or replaced card was answered by nobody. For an
                // answer the row keeps who gave it, when that is a controller,
                // and who held the session then: a watch looks at the row more
                // than once, and the hold may be gone by then. The user's cancel
                // of a scheduled run is not the approver's doing.
                let (answered, halted_by) = match end {
                    ChoiceEnd::Answered { halted_by } => (true, halted_by.as_deref()),
                    ChoiceEnd::Cancelled { halted_by } => (false, halted_by.as_deref()),
                    ChoiceEnd::Retired => (false, None),
                    ChoiceEnd::Unanswered => return,
                };
                let Ok(Some(row)) = storage.get_tray_entry(choice_id).await else { return };
                let by: Option<serde_json::Value> = row.decision_actor_json.as_deref().filter(|_| answered).and_then(|a| serde_json::from_str(a).ok());
                let of = |field: &str| by.as_ref().and_then(|a| a.get(field)?.as_str().map(str::to_string));
                NewControlEvent {
                    source_session: of("session_id"),
                    source_slug: of("slug"),
                    session_id: row.session_id,
                    kind: "decision_resolved".into(),
                    agent: Some(row.agent),
                    ref_id: Some(choice_id.clone()),
                    detail: Some(crate::storage::answer_detail(&cut(picked), halted_by)),
                }
            }
            SignalingEvent::AwaitingUser { session_id, agent, reason, halt_id } => {
                // The halt's identity is the id the EVENT carries, minted by
                // its declaration — never the slot's current value, which a
                // delayed event would borrow from a newer halt and then
                // suppress it (eyes-2 `d73ff458`), and never the millisecond
                // stamp two declarations can share (`04babed4`). An event
                // without one (the slot write failed) has no identity and is
                // kept as it came.
                return self
                    .insert_once(&storage, NewControlEvent {
                        session_id: session_id.clone(),
                        kind: "halt_declared".into(),
                        agent: Some(agent.clone()),
                        ref_id: halt_id.clone(),
                        detail: Some(halt_detail(reason)),
                        ..Default::default()
                    })
                    .await;
            }
            // One row for each turn end of a run, however often its count is said: the run and
            // the count are its identity. The session id is the project's own pseudo-session, which
            // a watch may name; no real session has a colon in its id's first six characters.
            SignalingEvent::NativeTurnEnd { project, task, number, run, count, from, failed, first_check } => {
                return self.insert_once(&storage, Self::turn_end_row(project, *task, *number, *run, *count, *from, failed.as_deref(), first_check.as_deref(), None)).await;
            }
            // One row for each failure of a run: the run and the failure's time are its identity.
            SignalingEvent::NativeApiAnswers { project, task, number, run, failed_at, checked_at, model: _, because } => {
                let checked = chrono::DateTime::parse_from_rfc3339(checked_at).map(|at| format!("{} UTC", at.with_timezone(&chrono::Utc).format("%H:%M:%S"))).unwrap_or_else(|_| checked_at.clone());
                return self
                    .insert_once(&storage, NewControlEvent {
                        session_id: crate::storage::native_event_session(project),
                        kind: "native_api_answers".into(),
                        ref_id: Some(format!("run-{run}-failed-{failed_at}")),
                        detail: Some(cut(&format!(
                            "task {number} (task id {task}, run {run}) of `{project}`: the API answers again (checked at {checked}), and bot-hq did not deliver by itself: task_read says why. Deliver now delivers. {because}"
                        ))),
                        ..Default::default()
                    })
                    .await;
            }
            SignalingEvent::HaltsCleared { session_id } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "halt_cleared".into(),
                ..Default::default()
            },
            SignalingEvent::SessionClosed { session_id } => {
                self.forget_presence().await;
                NewControlEvent { session_id: session_id.clone(), kind: "session_closed".into(), ..Default::default() }
            }
            SignalingEvent::QuietTurn { session_id, agent } => NewControlEvent {
                session_id: session_id.clone(), kind: "health".into(), agent: Some(agent.clone()),
                detail: Some(crate::storage::QUIET_TURN.into()), ..Default::default()
            },
            SignalingEvent::AgentHealth { session_id, agent, health } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "health".into(),
                agent: Some(agent.clone()),
                detail: Some(match health.as_str() {
                    // Nothing is dealt any more: a restart's stop is ending
                    // the runtimes, and none of them failed.
                    "dead" if self.bridge.upgrade().is_some_and(|b| b.restart_barrier.deals_parked()) => {
                        crate::storage::ENDED_BY_RESTART.into()
                    }
                    health => health.into(),
                }),
                ..Default::default()
            },
            SignalingEvent::SessionActivity { session_id, state, pause_detail, .. } => {
                if !self.controller_present(&storage).await {
                    return;
                }
                // A paused session that is not at rest says how (#216 A4):
                // `paused:turn_in_flight`, `paused:exit_unconfirmed`. At rest
                // it reads `paused`, as before.
                let state = &match pause_detail.as_deref() {
                    Some(detail) if state == "paused" && detail != crate::core::activity::PAUSE_AT_REST => format!("paused:{detail}"),
                    _ => state.clone(),
                };
                let mut last = self.last_activity.lock().await;
                let previous = match last.get(session_id) {
                    Some(previous) => Some(previous.clone()),
                    None => storage.last_journaled_activity(session_id).await.ok().flatten(),
                };
                if previous.as_deref() == Some(state.as_str()) {
                    return;
                }
                last.insert(session_id.clone(), state.clone());
                NewControlEvent {
                    session_id: session_id.clone(),
                    kind: "activity".into(),
                    detail: Some(state.clone()),
                    ..Default::default()
                }
            }
            SignalingEvent::PausedUsage { session_id, agent, at, source } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "paused_usage".into(),
                agent: Some(agent.clone()),
                detail: Some(format!("{at} ({source})")),
                ..Default::default()
            },
            // The account's, not a session's: every default watch takes it,
            // the watch of a controller that runs on the account included.
            SignalingEvent::ProviderMeter { account, detail } => NewControlEvent {
                session_id: account.event_session(),
                kind: "provider_limit".into(),
                detail: Some(cut(&format!("{account}: {detail}"))),
                ..Default::default()
            },
            // A default watch skips a session that holds a controller, so a
            // stopped controller's rows go under its account, with itself as
            // their source: its own watch does not take them.
            SignalingEvent::ProviderLimit { session_id, agent, account, detail } => {
                let controllers = self.watches.controller_sessions(&storage).await;
                let row = NewControlEvent {
                    session_id: session_id.clone(),
                    kind: "provider_limit".into(),
                    agent: Some(agent.clone()),
                    detail: Some(cut(&format!("{account}: {detail}"))),
                    ..Default::default()
                };
                if controllers.contains(session_id) {
                    NewControlEvent {
                        session_id: account.event_session(),
                        source_session: Some(session_id.clone()),
                        source_slug: Some(agent.clone()),
                        ..row
                    }
                } else {
                    row
                }
            }
            SignalingEvent::GateUrgent { session_id, choice_id, agent, reason, .. } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "gate_urgent".into(),
                agent: Some(agent.clone()),
                ref_id: Some(choice_id.clone()),
                detail: Some(cut(reason)),
                ..Default::default()
            },
            SignalingEvent::ParticipantChanged { session_id, agent, .. } => {
                self.forget_presence().await;
                NewControlEvent {
                    session_id: session_id.clone(),
                    kind: "participant_changed".into(),
                    agent: Some(agent.clone()),
                    ..Default::default()
                }
            }
            SignalingEvent::UserActionChanged { session_id, slug, by, change: super::UserActionChange::Settled { source, why } } => {
                // Already masked in the settlement. Keep all 300 characters,
                // including where the explanation exceeds the usual byte cut.
                NewControlEvent {
                    session_id: session_id.clone(), kind: "user_action".into(),
                    agent: Some(by.clone()), ref_id: Some(slug.clone()),
                    source_session: Some(source.clone()), source_slug: Some(by.clone()),
                    detail: Some(format!("Taken off by {by} of {source}: {why}")),
                }
            }
            SignalingEvent::UserActionChanged { session_id, slug, by, change } => {
                use super::UserActionChange::*;
                let what = match change {
                    Written => format!("was written by {by}"),
                    Retired => format!("was taken off the user's list by {by}"),
                    Done => format!("was marked done by {by}"),
                    NotDone => format!("was marked not done by {by}"),
                    Restored => format!("was put back by {by}"),
                    Settled { .. } => unreachable!(),
                };
                NewControlEvent {
                    session_id: session_id.clone(),
                    kind: "user_action".into(),
                    agent: Some(by.clone()),
                    ref_id: Some(slug.clone()),
                    detail: Some(cut(&format!(
                        "session {session_id}: the FOR YOU document `{slug}` {what}. app_control \
                         document {{session_id, slug}} reads it; action_items lists every open one."
                    ))),
                    ..Default::default()
                }
            }
            // The slug as stored: `since` finds the document by it (#278).
            SignalingEvent::DocChanged { session_id, slug } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "doc_changed".into(),
                ref_id: slug.clone(),
                ..Default::default()
            },
            SignalingEvent::FindingsChanged { session_id, finding_uid, operation } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "findings_changed".into(),
                ref_id: Some(finding_uid.clone()),
                detail: Some((*operation).into()),
                ..Default::default()
            },
            SignalingEvent::AgentAdvancePhase { session_id, agent, target } => NewControlEvent {
                session_id: session_id.clone(),
                kind: "phase_vote".into(),
                agent: Some(agent.clone()),
                detail: Some(target.clone()),
                ..Default::default()
            },
            SignalingEvent::ConfigurationChanged => {
                self.forget_presence().await;
                return;
            }
            SignalingEvent::AgentContext { .. }
            | SignalingEvent::SessionAttention { .. }
            | SignalingEvent::StageDelivered { .. }
            | SignalingEvent::StageMerged { .. }
            | SignalingEvent::StagedDeliveryDue { .. }
            | SignalingEvent::HaltAcked { .. }
            | SignalingEvent::StrayTurn { .. }
            // The window's re-read of who took a Pause; the Pause itself is
            // journalled by its activity change.
            | SignalingEvent::PauseStored { .. }
            // The user's alone: a controller in the asking session reads the
            // journal too.
            | SignalingEvent::CardNoted { .. }
            | SignalingEvent::SessionCloseRequest { .. } => return,
        };
        self.insert(&storage, row).await;
    }

    /// The `native_turn_end` row of a native task's turn ends `from` to
    /// `count`, under the key `run-<run>-turn-<count>`.
    fn turn_end_row(project: &str, task: i64, number: i64, run: i64, count: i64, from: i64, failed: Option<&str>, first_check: Option<&str>, note: Option<&str>) -> NewControlEvent {
        let how = match failed {
            Some(error) => format!("; the run's last turn was ended by an API error ({error})"),
            None => String::new(),
        };
        let how = match first_check.and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()) {
            Some(at) => format!("{how}; bot-hq checks whether the API answers again at {} UTC", at.with_timezone(&chrono::Utc).format("%H:%M:%S")),
            None => how,
        };
        let how = match note {
            Some(note) => format!("{how}; {note}"),
            None => how,
        };
        NewControlEvent {
            session_id: crate::storage::native_event_session(project),
            kind: "native_turn_end".into(),
            ref_id: Some(format!("run-{run}-turn-{count}")),
            detail: Some(cut(&format!(
                "task {number} (task id {task}, run {run}) of `{project}` {}{how}. app_control native task_read shows what it last said.",
                turn_ends_said(from, count)
            ))),
            ..Default::default()
        }
    }

    /// Journal a Codex run's counted turn ends `from` to `count` strictly,
    /// for the planner's outbox: answered with the id of a journal row once
    /// the turn ends are durably in the journal, or an error with nothing
    /// written ([`Storage::insert_control_event_under_receipt`], one
    /// transaction). A row under the same key answers. Beside it, the run's
    /// delivery receipt `app_settings['native_turn_end_receipt:<project>:<run>']
    /// = {"base": B, "count": N, "journal_id": J, "beyond": {"<count>": row}}`
    /// says every turn end of the run from B to N is in the journal (B: where
    /// the first event journaled here began), and so is each event named
    /// beyond that range, by its count. It answers such an event without a
    /// row, so a key swept away by the retention is not journaled again. The
    /// range is moved only by an event that leaves no gap (`B <= from <= N +
    /// 1`; what it then takes in is dropped from `beyond`); any other event
    /// is journaled under its key and named in `beyond`, the range left as
    /// it was: a turn end never covered is never answered as delivered. A
    /// receipt without its numbers refuses. Claude runs do not come here:
    /// their broadcast keeps the row-key lookup ([`Self::record`]).
    pub async fn codex_turn_end(&self, storage: &Storage, seen: &crate::native::area::TurnEndSeen) -> anyhow::Result<i64> {
        use crate::storage::ReceiptDecision;
        let (count, from) = (seen.count, seen.from);
        let row = Self::turn_end_row(&seen.project, seen.task, seen.number, seen.run, count, from, seen.failed.as_deref(), seen.first_check.as_deref(), seen.note.as_deref());
        let receipt = format!("native_turn_end_receipt:{}:{}", seen.project, seen.run);
        let decide = |held: Option<&serde_json::Value>| -> anyhow::Result<ReceiptDecision> {
            let Some(held) = held else {
                return Ok(ReceiptDecision::Insert(Box::new(move |id| serde_json::json!({"base": from, "count": count, "journal_id": id, "beyond": {}}))));
            };
            let number = |field: &str| held.get(field).and_then(serde_json::Value::as_i64).with_context(|| format!("the delivery receipt names no {field}"));
            let (base, said, id) = (number("base")?, number("count")?, number("journal_id")?);
            let beyond = held.get("beyond").and_then(serde_json::Value::as_object).context("the delivery receipt names no events beyond its range")?;
            let mut kept = serde_json::Map::new();
            for (key, row) in beyond {
                let (Ok(at), Some(row)) = (key.parse::<i64>(), row.as_i64()) else { anyhow::bail!("the delivery receipt names an event beyond its range unreadably ({key})") };
                kept.insert(at.to_string(), serde_json::json!(row));
            }
            if let Some(row) = kept.get(&count.to_string()).and_then(serde_json::Value::as_i64) {
                return Ok(ReceiptDecision::Covered(row));
            }
            Ok(if base <= from && count <= said {
                ReceiptDecision::Covered(id)
            } else if base <= from && from <= said + 1 {
                // The range moves up to this count; what lay beyond it and is now inside is covered by the range.
                kept.retain(|key, _| key.parse::<i64>().is_ok_and(|at| at < base || at > count));
                ReceiptDecision::Insert(Box::new(move |row| serde_json::json!({"base": base, "count": count, "journal_id": row, "beyond": kept})))
            } else {
                ReceiptDecision::Insert(Box::new(move |row| {
                    kept.insert(count.to_string(), serde_json::json!(row));
                    serde_json::json!({"base": base, "count": said, "journal_id": id, "beyond": kept})
                }))
            })
        };
        match storage.insert_control_event_under_receipt(&row, &receipt, decide).await? {
            crate::storage::Receipted::Covered(id) => Ok(id),
            crate::storage::Receipted::Inserted(id) => {
                self.inserted(storage, id, row).await;
                Ok(id)
            }
        }
    }

    /// Journal the loss of a Codex run's daemon strictly, as
    /// [`Self::codex_turn_end`] does a turn end: `native_run_lost` under the
    /// key `run-<run>-lost-<lost_at>`, answered with the id of the row that
    /// holds it. The run's receipt `app_settings['native_run_lost_receipt:
    /// <project>:<run>'] = {"losses": {"<lost_at>": J, …}}` names every loss
    /// of the run journaled, by its time, and answers each once its row is
    /// swept (a later loss adds to it, never replaces it); a receipt without
    /// its map, or with a loss unreadable, refuses.
    pub async fn codex_run_lost(&self, storage: &Storage, seen: &crate::native::area::RunLostSeen) -> anyhow::Result<i64> {
        use crate::storage::ReceiptDecision;
        let row = NewControlEvent {
            session_id: crate::storage::native_event_session(&seen.project),
            kind: "native_run_lost".into(),
            ref_id: Some(format!("run-{}-lost-{}", seen.run, seen.lost_at)),
            detail: Some(cut(&format!(
                "task {} (task id {}, run {}) of `{}`: its worker daemon was found gone at {} ({}). app_control native task_read shows daemon_lost with the census.",
                seen.number, seen.task, seen.run, seen.project, seen.lost_at, seen.because
            ))),
            ..Default::default()
        };
        let receipt = format!("native_run_lost_receipt:{}:{}", seen.project, seen.run);
        let lost_at = seen.lost_at.clone();
        let decide = move |held: Option<&serde_json::Value>| -> anyhow::Result<ReceiptDecision> {
            let mut losses = serde_json::Map::new();
            if let Some(held) = held {
                let named = held.get("losses").and_then(serde_json::Value::as_object).context("the loss receipt names no losses")?;
                for (at, row) in named {
                    let row = row.as_i64().with_context(|| format!("the loss receipt names the loss of {at} unreadably"))?;
                    if *at == lost_at {
                        return Ok(ReceiptDecision::Covered(row));
                    }
                    losses.insert(at.clone(), serde_json::json!(row));
                }
            }
            Ok(ReceiptDecision::Insert(Box::new(move |id| {
                losses.insert(lost_at, serde_json::json!(id));
                serde_json::json!({"losses": losses})
            })))
        };
        match storage.insert_control_event_under_receipt(&row, &receipt, decide).await? {
            crate::storage::Receipted::Covered(id) => Ok(id),
            crate::storage::Receipted::Inserted(id) => {
                self.inserted(storage, id, row).await;
                Ok(id)
            }
        }
    }

    /// Journal a review's end strictly: `native_review_done` under the key
    /// `review-<id>`, answered with the id of the row that holds it. The
    /// review's receipt `app_settings['native_review_done_receipt:<project>:
    /// <id>'] = {"journal_id": J}` answers it again once its row is swept;
    /// a receipt without its id refuses.
    pub async fn review_done(&self, storage: &Storage, seen: &crate::native::review::life::DoneSeen) -> anyhow::Result<i64> {
        use crate::storage::ReceiptDecision;
        let found = match (seen.state.as_str(), seen.findings) {
            ("completed", Some(n)) => format!("completed with {n} finding(s)"),
            (state, _) => format!("ended {state}{}", seen.because.as_deref().map(|b| format!(" ({b})")).unwrap_or_default()),
        };
        let row = NewControlEvent {
            session_id: crate::storage::native_event_session(&seen.project),
            kind: "native_review_done".into(),
            ref_id: Some(format!("review-{}", seen.review)),
            detail: Some(cut(&format!(
                "review {} of `{}` (request {}) {found}. app_control native review_read shows it; review_deliver hands a completed one's findings to a run.",
                seen.review, seen.project, seen.request_id
            ))),
            ..Default::default()
        };
        let receipt = format!("native_review_done_receipt:{}:{}", seen.project, seen.review);
        let decide = move |held: Option<&serde_json::Value>| -> anyhow::Result<ReceiptDecision> {
            if let Some(held) = held {
                return Ok(ReceiptDecision::Covered(held.get("journal_id").and_then(serde_json::Value::as_i64).context("the review's receipt names no journal row")?));
            }
            Ok(ReceiptDecision::Insert(Box::new(|id| serde_json::json!({"journal_id": id}))))
        };
        match storage.insert_control_event_under_receipt(&row, &receipt, decide).await? {
            crate::storage::Receipted::Covered(id) => Ok(id),
            crate::storage::Receipted::Inserted(id) => {
                self.inserted(storage, id, row).await;
                Ok(id)
            }
        }
    }

    async fn insert(&self, storage: &Storage, row: NewControlEvent) {
        let id = match storage.insert_control_event(&row).await {
            Ok(id) => id,
            Err(e) if e.is::<crate::storage::WriteContentionExhausted>() => return,
            Err(e) => {
                tracing::warn!(?e, kind = %row.kind, session_id = %row.session_id, "control-event journal insert failed");
                return;
            }
        };
        self.inserted(storage, id, row).await;
    }

    /// What follows a row's insert: the retention sweep now and then, and
    /// the watches.
    async fn inserted(&self, storage: &Storage, id: i64, row: NewControlEvent) {
        if self.inserts.fetch_add(1, Ordering::Relaxed) % SWEEP_EVERY == SWEEP_EVERY - 1 {
            self.sweep(storage).await;
        }
        let event = crate::storage::ControlEvent {
            id,
            at: String::new(),
            session_id: row.session_id,
            kind: row.kind,
            agent: row.agent,
            ref_id: row.ref_id,
            detail: row.detail,
            source_session: row.source_session,
            source_slug: row.source_slug,
        };
        if let Some(bridge) = self.bridge.upgrade() {
            self.watches.on_event(&bridge, storage, &event).await;
        }
    }

    /// Answer one strict request of the journal task.
    pub(crate) async fn answer(&self, request: JournalRequest) {
        match request {
            JournalRequest::TurnEnd(seen, answer) => {
                let written = match self.storage().await {
                    None => Err(anyhow::anyhow!("the journal has no storage")),
                    Some(storage) => self.codex_turn_end(&storage, &seen).await,
                };
                let _ = answer.send(written);
            }
            JournalRequest::RunLost(seen, answer) => {
                let written = match self.storage().await {
                    None => Err(anyhow::anyhow!("the journal has no storage")),
                    Some(storage) => self.codex_run_lost(&storage, &seen).await,
                };
                let _ = answer.send(written);
            }
            JournalRequest::ReviewDone(seen, answer) => {
                let written = match self.storage().await {
                    None => Err(anyhow::anyhow!("the journal has no storage")),
                    Some(storage) => self.review_done(&storage, &seen).await,
                };
                let _ = answer.send(written);
            }
        }
    }

    /// The wake engine, for tests.
    #[cfg(test)]
    pub fn watches(&self) -> &super::control_watches::WatchEngine {
        &self.watches
    }

    /// The retention sweep: rows older than [`CONTROL_EVENT_RETENTION_DAYS`]
    /// or past [`CONTROL_EVENT_MAX_ROWS`].
    pub async fn sweep(&self, storage: &Storage) {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(CONTROL_EVENT_RETENTION_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if let Err(e) = storage.purge_control_events(&cutoff, CONTROL_EVENT_MAX_ROWS).await {
            tracing::warn!(?e, "control-event journal sweep failed");
        }
    }

    async fn controller_present(&self, storage: &Storage) -> bool {
        let mut cached = self.presence.lock().await;
        if let Some((present, at)) = *cached {
            if at.elapsed() < PRESENCE_TTL {
                return present;
            }
        }
        // A read that fails keeps journaling: losing rows is the worse error.
        let present = storage.any_controller_present().await.unwrap_or(true);
        *cached = Some((present, std::time::Instant::now()));
        present
    }

    async fn forget_presence(&self) {
        *self.presence.lock().await = None;
        self.watches.forget_controller_sessions().await;
    }
}

impl SignalingBridge {
    /// Start the journal task: the restart marker and reconciliation, then
    /// every broadcast event until the bridge goes away. Started once by
    /// `main.rs` after storage is wired, like the scheduled-gate runner.
    /// Returns a receiver that resolves once the start — the marker, the
    /// reconciliation and the watch re-arm — has run, so the boot respawn can
    /// read the watches' pending state after it, not beside it.
    pub fn spawn_control_event_journal(self: &Arc<Self>) -> tokio::sync::oneshot::Receiver<()> {
        self.spawn_control_event_journal_after(None)
    }

    pub fn spawn_control_event_journal_after(
        self: &Arc<Self>, driver_links: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> tokio::sync::oneshot::Receiver<()> {
        let journal = ControlEventJournal::new(self);
        let mut broadcast = self.subscribe();
        // Keep draining while the single writer is stalled, including during
        // startup. A bounded buffer preserves the existing gap path under
        // overload and owns no strong reference to the bridge.
        let (intake, mut events) = tokio::sync::mpsc::channel(4096);
        tokio::spawn(async move {
            loop {
                let event = broadcast.recv().await;
                if matches!(event, Err(broadcast::error::RecvError::Closed)) || intake.send(event).await.is_err() {
                    break;
                }
            }
        });
        // The strict requests come into this same task: every journal insert stays one at a time.
        let (requests_tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let _ = self.journal_requests.set(requests_tx);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Some(links) = driver_links {
                if !matches!(tokio::time::timeout(std::time::Duration::from_secs(15), links).await, Ok(Ok(()))) {
                    tracing::warn!("boot: starting the journal without a completed project Driver pass");
                }
            }
            journal.start().await;
            let _ = ready_tx.send(());
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Some(Ok(event)) => journal.record(&event).await,
                        Some(Err(broadcast::error::RecvError::Lagged(n))) => journal.gap(n).await,
                        Some(Err(broadcast::error::RecvError::Closed)) | None => break,
                    },
                    Some(request) = requests.recv() => journal.answer(request).await,
                }
                if journal.bridge.upgrade().is_none() {
                    break;
                }
            }
        });
        ready_rx
    }

    /// Journal a Codex run's counted turn ends and answer only once they are
    /// (or the delivery receipt that already covers it) is durable: the id
    /// of the journal row that holds the event. Through the journal task
    /// ([`ControlEventJournal::codex_turn_end`]); an error when the task is
    /// not running or the write failed, with nothing written.
    pub async fn journal_native_turn_end(&self, seen: crate::native::area::TurnEndSeen) -> anyhow::Result<i64> {
        self.journal_codex(crate::native::area::Said::TurnEnd(seen)).await
    }

    /// Journal what a Codex run's outbox says ([`crate::native::area::Said`]):
    /// a turn end ([`Self::journal_native_turn_end`]) or the loss of its
    /// daemon ([`ControlEventJournal::codex_run_lost`]), answered as durable.
    pub async fn journal_codex(&self, said: crate::native::area::Said) -> anyhow::Result<i64> {
        let requests = self.journal_requests.get().context("the control-event journal is not running")?;
        let (answer, answered) = tokio::sync::oneshot::channel();
        let request = match said {
            crate::native::area::Said::TurnEnd(seen) => JournalRequest::TurnEnd(seen, answer),
            crate::native::area::Said::RunLost(seen) => JournalRequest::RunLost(seen, answer),
            crate::native::area::Said::ReviewDone(seen) => JournalRequest::ReviewDone(seen, answer),
        };
        requests.send(request).map_err(|_| anyhow::anyhow!("the control-event journal has stopped"))?;
        answered.await.context("the control-event journal stopped before it answered")?
    }

    /// A journal handle driven by the test instead of the task.
    #[cfg(test)]
    pub fn control_event_journal_for_tests(self: &Arc<Self>) -> Arc<ControlEventJournal> {
        ControlEventJournal::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn journal_write_contention_drains_the_broadcast_in_order() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open_waiting(&dir.path().join("classic.db"), Duration::from_millis(15))
            .await
            .unwrap()
            .with_write_retry_window(Duration::from_secs(2));
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let first = storage.pool().acquire().await.unwrap();
        let second = storage.pool().acquire().await.unwrap();
        drop((first, second));

        let writer = storage.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let ready = bridge.spawn_control_event_journal();
        const EVENTS: usize = 1100;
        for index in 0..EVENTS {
            bridge.notify_quiet_turn("test", &format!("agent-{index}"));
            // Give the receiver a chance to take each event. Startup is
            // still waiting to append the restart marker.
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        writer.rollback().await.unwrap();
        ready.await.unwrap();

        async fn kinds(storage: &Storage) -> Vec<(String, Option<String>)> {
            sqlx::query_as("SELECT kind, agent FROM control_events ORDER BY id")
                .fetch_all(storage.pool())
                .await
                .unwrap()
        }
        let rows = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let rows = kinds(&storage).await;
                if rows.last().is_some_and(|(_, agent)| agent.as_deref() == Some("agent-1099")) {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the journal must process the last event");
        assert_eq!(rows[0], ("journal_restart".to_string(), None));
        assert_eq!(rows.len(), EVENTS + 1);
        for (index, (kind, agent)) in rows.into_iter().skip(1).enumerate() {
            assert_eq!(kind, "health");
            assert_eq!(agent, Some(format!("agent-{index}")));
        }
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 0);
    }

    async fn fixture() -> (Arc<SignalingBridge>, Storage, Arc<ControlEventJournal>) {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("t", "target", None).await.unwrap();
        storage.ensure_session_roster("t", 2).await.unwrap();
        storage.create_session("c", "controller", None).await.unwrap();
        storage.ensure_session_roster("c", 2).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'c' AND slug = 'hands'")
            .execute(storage.pool()).await.unwrap();
        let journal = bridge.control_event_journal_for_tests();
        (bridge, storage, journal)
    }

    async fn rows(storage: &Storage) -> Vec<crate::storage::ControlEvent> {
        storage.control_events_page(0, None, None, 100).await.unwrap().events
    }

    #[tokio::test]
    async fn a_duplicate_answer_that_takes_the_park_is_not_journaled_twice() {
        let (bridge, storage, journal) = fixture().await;
        let mut events = bridge.subscribe();
        bridge.park_question_as("q".into(), "t", "hands", "Next?".into(), vec!["Yes".into(), "No".into()]).await.unwrap();
        // The second caller can take the park after the first one has flipped
        // the durable row but before it looks for the park. Give the winner
        // the stored-row path and the loser the parked path deterministically.
        let park = bridge.pending.lock().await.remove("q").unwrap();
        bridge.resolve_choice("q", "Yes".into()).await.unwrap();
        bridge.pending.lock().await.insert("q".into(), park);
        bridge.resolve_choice("q", "No".into()).await.unwrap();
        while let Ok(event) = events.try_recv() {
            journal.record(&event).await;
        }
        let rows = rows(&storage).await;
        let answers: Vec<_> = rows.iter().filter(|r| r.kind == "decision_resolved" && r.ref_id.as_deref() == Some("q"))
            .map(|r| crate::storage::answer_parts(r.detail.as_deref().unwrap()).0).collect();
        assert_eq!(answers, ["Yes"]);
    }

    /// The journal reads an answer some time after it was given. The row names
    /// who held the session at the answer, not who does then; an answer to a
    /// card that is settled already is no second one.
    #[tokio::test]
    async fn an_answer_names_who_held_the_session_when_it_was_given() {
        let (bridge, storage, journal) = fixture().await;
        let (ours, theirs) = (crate::storage::hold_owner("c", "hands"), crate::storage::hold_owner("c", "eyes"));
        let hold = |by: Option<String>| {
            let storage = storage.clone();
            async move {
                storage.clear_session_halt("t").await.unwrap();
                if let Some(by) = by {
                    storage.declare_session_halt("t", &by, "at rest").await.unwrap();
                }
            }
        };
        let menu = ["Approve".to_string(), "Reject".to_string()];
        let cases = [
            ("released", Some(ours.clone()), None),
            ("held-after", None, Some(theirs.clone())),
            ("held-by-another", Some(ours.clone()), Some(theirs.clone())),
        ];
        for waits in [false, true] {
            for (case, before, after) in &cases {
                let mut events = bridge.subscribe();
                // A card with nobody waiting on it, and one a caller waits on.
                let asker = waits.then(|| {
                    let (bridge, menu, question) = (bridge.clone(), menu.to_vec(), format!("Push {case}?"));
                    let ctx = crate::signaling::bridge::ApprovalContext { kind: crate::policy::ViolationKind::PushGate, action: question.clone(), detail: None, command: None };
                    tokio::spawn(async move { bridge.request_gate_decision("t".into(), "hands".into(), question, menu, ctx).await })
                });
                let card = match waits {
                    true => loop {
                        if let Some(card) = storage.pending_gate_ids("t").await.unwrap().pop() {
                            if bridge.has_pending_choice(&card).await {
                                break card;
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    },
                    false => {
                        storage.insert_tray_entry("t", case, "hands", crate::storage::QuestionKind::Choice, "Go on?", Some(&menu), None, None).await.unwrap();
                        case.to_string()
                    }
                };
                hold(before.clone()).await;
                bridge.resolve_choice(&card, "Approve".into()).await.unwrap();
                if let Some(asker) = asker {
                    assert_eq!(asker.await.unwrap().unwrap().picked, "Approve");
                }
                hold(after.clone()).await;
                bridge.resolve_choice(&card, "Reject".into()).await.unwrap();
                while let Ok(event) = events.try_recv() {
                    journal.record(&event).await;
                }
                let rows = rows(&storage).await;
                let said: Vec<_> = rows.iter().filter(|r| r.kind == "decision_resolved" && r.ref_id.as_deref() == Some(card.as_str()))
                    .map(|r| crate::storage::answer_parts(r.detail.as_deref().unwrap())).collect();
                assert_eq!(said, [("Approve", before.as_deref().and_then(crate::storage::held_by))], "{case}, waited on: {waits}");
            }
        }
    }

    /// A native task's turn end is one row for each count of its run, however
    /// often the count is said, under the project's own pseudo-session; a
    /// watch that names the kind (and, if it names sessions, that one) takes
    /// it as pending, and a watch that names no kinds does not: a turn end
    /// is no state that needs a controller by itself.
    #[tokio::test]
    async fn a_native_turn_end_is_one_row_for_each_count_and_only_a_watch_that_names_it_takes_it() {
        let (bridge, storage, journal) = fixture().await;
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        let actor = storage.controller_actor("c", "hands").await.unwrap();
        let named = bridge.control_watch_upsert(&storage, &actor, "turns", Some(vec!["native:pilot".into()]), Some(vec!["native_turn_end".into()]), false).await.unwrap();
        let every = bridge.control_watch_upsert(&storage, &actor, "every", None, Some(vec!["native_turn_end".into()]), false).await.unwrap();
        let default = bridge.control_watch_upsert(&storage, &actor, "default", None, None, false).await.unwrap();
        let other = bridge.control_watch_upsert(&storage, &actor, "other", Some(vec!["native:elsewhere".into()]), Some(vec!["native_turn_end".into()]), false).await.unwrap();
        for bad in ["native:", "native: ", "nativex"] {
            let refused = bridge.control_watch_upsert(&storage, &actor, "bad", Some(vec![bad.into()]), None, false).await.unwrap_err().to_string();
            assert!(refused.contains("does not exist"), "{bad}: {refused}");
        }
        let ended = |count: i64, failed: Option<&str>| SignalingEvent::NativeTurnEnd { project: "pilot".into(), task: 31, number: 11, run: 33, count, from: count, failed: failed.map(str::to_string), first_check: None };
        let checked = SignalingEvent::NativeTurnEnd {
            project: "pilot".into(),
            task: 31,
            number: 11,
            run: 33,
            count: 6,
            from: 5,
            failed: Some("overloaded".into()),
            first_check: Some("2026-11-24T12:03:27Z".into()),
        };
        for event in [ended(4, None), ended(4, None), ended(5, Some("server_error")), checked] {
            journal.record(&event).await;
        }
        let rows = rows(&storage).await;
        assert_eq!(
            rows.iter().map(|r| (r.session_id.as_str(), r.kind.as_str(), r.ref_id.as_deref())).collect::<Vec<_>>(),
            [("native:pilot", "native_turn_end", Some("run-33-turn-4")), ("native:pilot", "native_turn_end", Some("run-33-turn-5")), ("native:pilot", "native_turn_end", Some("run-33-turn-6"))]
        );
        let (first, second, third) = (rows[0].detail.as_deref().unwrap(), rows[1].detail.as_deref().unwrap(), rows[2].detail.as_deref().unwrap());
        assert!(first.starts_with("task 11 (task id 31, run 33) of `pilot` has ended a turn (its turn end 4).") && !first.contains("API error"), "{first}");
        assert!(second.contains("was ended by an API error (server_error)") && !second.contains("checks"), "{second}");
        // A saying that covers turn ends an earlier one left out names them all.
        assert!(third.starts_with("task 11 (task id 31, run 33) of `pilot` has ended turns (its turn ends 5–6); the run's last turn"), "{third}");
        assert!(third.contains("(overloaded); bot-hq checks whether the API answers again at 12:03:27 UTC."), "{third}");
        let page = storage.control_events_page(0, Some(&["native:pilot".to_string()]), Some(&["native_turn_end".to_string()]), 10).await.unwrap();
        assert_eq!(page.events.len(), 3);
        let pending = |watch: &crate::storage::ControlWatch| {
            let (storage, id) = (storage.clone(), watch.request_id.clone());
            async move { storage.control_watch(actor.participant_id, &id).await.unwrap().unwrap().pending_since }
        };
        assert_eq!((pending(&named).await, pending(&every).await), (Some(rows[0].id), Some(rows[0].id)));
        assert_eq!((pending(&default).await, pending(&other).await), (None, None));
    }

    /// #189: a pass of the check of whether the API answers again that
    /// bot-hq may not act on is journaled as `native_api_answers`, once for a
    /// failure, and wakes only a watch that names the kind.
    #[tokio::test]
    async fn an_api_answers_again_is_one_row_for_each_failure_and_only_a_watch_that_names_it_takes_it() {
        let (bridge, storage, journal) = fixture().await;
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        let actor = storage.controller_actor("c", "hands").await.unwrap();
        let named = bridge.control_watch_upsert(&storage, &actor, "answers", Some(vec!["native:pilot".into()]), Some(vec!["native_api_answers".into()]), false).await.unwrap();
        let turns = bridge.control_watch_upsert(&storage, &actor, "turns", None, Some(vec!["native_turn_end".into()]), false).await.unwrap();
        let default = bridge.control_watch_upsert(&storage, &actor, "default", None, None, false).await.unwrap();
        let answers = |failed_at: &str| SignalingEvent::NativeApiAnswers {
            project: "pilot".into(),
            task: 31,
            number: 11,
            run: 33,
            failed_at: failed_at.into(),
            checked_at: "2026-11-24T12:04:28Z".into(),
            model: "on opus, as its start asked".into(),
            because: "whether the failed turn used a tool is not known: the failed turn holds a tool's call or result".into(),
        };
        for event in [answers("2026-11-24T12:02:27.164Z"), answers("2026-11-24T12:02:27.164Z"), answers("2026-11-24T13:00:00.000Z")] {
            journal.record(&event).await;
        }
        let rows = rows(&storage).await;
        assert_eq!(
            rows.iter().map(|r| (r.session_id.as_str(), r.kind.as_str(), r.ref_id.as_deref())).collect::<Vec<_>>(),
            [("native:pilot", "native_api_answers", Some("run-33-failed-2026-11-24T12:02:27.164Z")), ("native:pilot", "native_api_answers", Some("run-33-failed-2026-11-24T13:00:00.000Z"))]
        );
        let detail = rows[0].detail.as_deref().unwrap();
        // What the controller needs first; the reason last, where the journal's cut may shorten it (task_read has it whole).
        assert!(
            detail.starts_with("task 11 (task id 31, run 33) of `pilot`: the API answers again (checked at 12:04:28 UTC), and bot-hq did not deliver by itself: task_read says why. Deliver now delivers. whether"),
            "{detail}"
        );
        let pending = |watch: &crate::storage::ControlWatch| {
            let (storage, id) = (storage.clone(), watch.request_id.clone());
            async move { storage.control_watch(actor.participant_id, &id).await.unwrap().unwrap().pending_since }
        };
        assert_eq!((pending(&named).await, pending(&turns).await, pending(&default).await), (Some(rows[0].id), None, None));
    }

    /// Stage B (d): a FOR YOU document's write is journaled as `user_action`
    /// (writer as agent, slug as ref_id, both named in the detail) and wakes
    /// only a watch that names the kind, never a default one.
    #[tokio::test]
    async fn a_for_you_write_is_journaled_and_only_a_watch_that_names_it_takes_it() {
        let (bridge, storage, journal) = fixture().await;
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        let actor = storage.controller_actor("c", "hands").await.unwrap();
        let named = bridge.control_watch_upsert(&storage, &actor, "fyi", None, Some(vec!["user_action".into()]), false).await.unwrap();
        let default = bridge.control_watch_upsert(&storage, &actor, "default", None, None, false).await.unwrap();
        use crate::signaling::bridge::UserActionChange;
        let changed = |by: &str, change| SignalingEvent::UserActionChanged { session_id: "t".into(), slug: "rule-block".into(), by: by.into(), change };
        journal.record(&changed("hands", UserActionChange::Written)).await;
        journal.record(&changed("user", UserActionChange::Done)).await;
        journal.record(&changed("user", UserActionChange::NotDone)).await;
        journal.record(&changed("hands", UserActionChange::Retired)).await;
        let rows = rows(&storage).await;
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|r| r.kind == "user_action" && r.ref_id.as_deref() == Some("rule-block")));
        for (row, agent, what) in [
            (&rows[1], "user", "was marked done by user"),
            (&rows[2], "user", "was marked not done by user"),
            (&rows[3], "hands", "was taken off the user's list by hands"),
        ] {
            assert_eq!(row.agent.as_deref(), Some(agent));
            assert!(row.detail.as_deref().unwrap().contains(what), "{:?}", row.detail);
        }
        assert_eq!((rows[0].session_id.as_str(), rows[0].kind.as_str(), rows[0].agent.as_deref(), rows[0].ref_id.as_deref()), ("t", "user_action", Some("hands"), Some("rule-block")));
        let detail = rows[0].detail.as_deref().unwrap();
        assert!(detail.starts_with("session t: the FOR YOU document `rule-block` was written by hands."), "{detail}");
        let pending = |id: &str| {
            let (storage, id) = (storage.clone(), id.to_string());
            async move { storage.control_watch(actor.participant_id, &id).await.unwrap().unwrap().pending_since }
        };
        assert_eq!(pending(&named.request_id).await, Some(rows[0].id));
        assert_eq!(pending(&default.request_id).await, None);
    }

    /// Feedback #278: every write and delete of a document journals one row
    /// with the slug it is stored under, whatever slug the caller gave. A
    /// FOR YOU mark that changes journals one that names nothing: its
    /// `user_action` row does.
    #[tokio::test]
    async fn a_doc_changed_row_names_the_document_as_stored() {
        let (bridge, storage, journal) = fixture().await;
        let mut sub = bridge.subscribe();
        let id = bridge.session_doc_write_as("t", "hands", "my draft", "one", Some("plan"), false).await.unwrap().0;
        assert_eq!(storage.session_document_by_slug("t", "plan").await.unwrap().map(|d| d.id), Some(id));
        bridge.session_doc_write_eyes("t", "plan", "notes", "eyes", false).await.unwrap();
        bridge.session_doc_save_custom("t", "list", "his words").await.unwrap();
        bridge.session_doc_edit("t", "hands", "list", "words", "lines", 1).await.unwrap();
        let doc = bridge.session_doc_read("t", "list").await.unwrap().unwrap();
        let opened = (doc.id, doc.updated_at, doc.body);
        bridge.session_doc_delete_custom("t", "list", opened.clone()).await.unwrap();
        bridge.session_doc_delete_custom("t", "list", opened).await.unwrap();
        // The marks of a FOR YOU document.
        let (todo, _) = bridge.session_doc_write_as("t", "hands", "todo", "run this", None, false).await.unwrap();
        storage.set_session_document_kind("t", "todo", Some(crate::storage::DOC_KIND_USER_ACTION)).await.unwrap();
        let read = storage.session_document_by_slug("t", "todo").await.unwrap().unwrap().updated_at;
        bridge.set_user_action_done(todo, true, Some(&read)).await.unwrap();
        bridge.set_user_action_done(todo, false, None).await.unwrap();
        bridge.retire_user_action("t", "hands", "todo").await.unwrap();
        while let Ok(event) = sub.try_recv() {
            journal.record(&event).await;
        }
        let rows = rows(&storage).await;
        let named: Vec<_> = rows.iter().filter(|r| r.kind == "doc_changed").map(|r| r.ref_id.as_deref()).collect();
        assert_eq!(named, [Some("plan"), Some("plan-eyes"), Some("list"), Some("list"), Some("list"), Some("todo"), None, None, None]);
    }

    /// #216 A4: a model call while paused is journaled as `paused_usage` and
    /// wakes a DEFAULT watch (it needs a controller); a paused session that
    /// is not at rest journals its activity as `paused:<detail>`, at rest as
    /// plain `paused`.
    #[tokio::test]
    async fn a_paused_usage_wakes_a_default_watch_and_a_busy_pause_says_how() {
        let (bridge, storage, journal) = fixture().await;
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        let actor = storage.controller_actor("c", "hands").await.unwrap();
        let default = bridge.control_watch_upsert(&storage, &actor, "default", None, None, false).await.unwrap();
        let activity = |detail: Option<&str>| SignalingEvent::SessionActivity {
            session_id: "t".into(), state: "paused".into(), slot0_busy: false, slot1_busy: false, busy_slots: vec![],
            busy_turns: vec![], pause_detail: detail.map(str::to_string),
        };
        journal.record(&activity(Some("at_rest"))).await;
        journal.record(&activity(Some("turn_in_flight"))).await;
        journal.record(&SignalingEvent::PausedUsage {
            session_id: "t".into(), agent: "hands".into(), at: "2026-12-15T12:00:00Z".into(), source: "arrival".into(),
        }).await;
        journal.record(&activity(Some("exit_unconfirmed"))).await;
        journal.record(&activity(Some("at_rest"))).await;
        let rows = rows(&storage).await;
        let seen: Vec<(&str, Option<&str>)> = rows.iter().map(|r| (r.kind.as_str(), r.detail.as_deref())).collect();
        assert_eq!(seen, [
            ("activity", Some("paused")),
            ("activity", Some("paused:turn_in_flight")),
            ("paused_usage", Some("2026-12-15T12:00:00Z (arrival)")),
            ("activity", Some("paused:exit_unconfirmed")),
            ("activity", Some("paused")),
        ]);
        assert_eq!(rows[2].agent.as_deref(), Some("hands"));
        let pending = storage.control_watch(actor.participant_id, &default.request_id).await.unwrap().unwrap().pending_since;
        assert_eq!(pending, Some(rows[2].id), "the default watch takes the paused usage, not the activity");
    }

    /// A stop at a provider's limit is journaled as `provider_limit` and
    /// wakes a DEFAULT watch. A stopped CONTROLLER's row goes under its
    /// account, which a default watch covers though it skips the session; the
    /// stopped one's own watch does not take it.
    #[tokio::test]
    async fn a_provider_limit_wakes_a_default_watch_and_a_controllers_goes_under_its_account() {
        use crate::core::provider_limits::ProviderAccount;
        let (bridge, storage, journal) = fixture().await;
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        storage.create_session("d", "another controller", None).await.unwrap();
        storage.ensure_session_roster("d", 2).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'd' AND slug = 'hands'")
            .execute(storage.pool()).await.unwrap();
        let stopped = |session: &str| SignalingEvent::ProviderLimit {
            session_id: session.into(), agent: "hands".into(),
            account: ProviderAccount { provider: "claude", label: "~/.claude-work".into() },
            detail: "stopped; resets 2026-12-24T12:50:00Z".into(),
        };
        let mut watches = Vec::new();
        for session in ["c", "d"] {
            let actor = storage.controller_actor(session, "hands").await.unwrap();
            let watch = bridge.control_watch_upsert(&storage, &actor, "default", None, None, false).await.unwrap();
            watches.push((actor, watch.request_id));
        }
        let pending = |n: usize| {
            let (storage, (actor, request)) = (storage.clone(), &watches[n]);
            let (id, request) = (actor.participant_id, request.clone());
            async move { storage.control_watch(id, &request).await.unwrap().unwrap().pending_since }
        };
        journal.record(&stopped("c")).await;
        let first = rows(&storage).await.pop().unwrap();
        assert_eq!((first.kind.as_str(), first.session_id.as_str()), ("provider_limit", "account:~/.claude-work"));
        assert_eq!(first.detail.as_deref(), Some("claude ~/.claude-work: stopped; resets 2026-12-24T12:50:00Z"));
        assert_eq!((first.agent.as_deref(), first.source_session.as_deref(), first.source_slug.as_deref()), (Some("hands"), Some("c"), Some("hands")));
        assert_eq!((pending(0).await, pending(1).await), (None, Some(first.id)), "the other controller hears, not the stopped one");
        journal.record(&stopped("t")).await;
        let second = rows(&storage).await.pop().unwrap();
        assert_eq!((second.session_id.as_str(), second.source_session.as_deref()), ("t", None));
        assert_eq!(pending(0).await, Some(second.id), "a worker's stop is every controller's");
        // A crossed meter is told to the controller on that account too.
        journal.record(&SignalingEvent::ProviderMeter {
            account: ProviderAccount { provider: "claude", label: "~/.claude-work".into() },
            detail: "seven_day is at 91 %; no reset given".into(),
        }).await;
        let meter = rows(&storage).await.pop().unwrap();
        assert_eq!((meter.kind.as_str(), meter.session_id.as_str(), meter.agent, meter.source_session), ("provider_limit", "account:~/.claude-work", None, None));
        assert_eq!(meter.detail.as_deref(), Some("claude ~/.claude-work: seven_day is at 91 %; no reset given"));
        // An account can be named in a watch like a native project.
        let (actor, _) = &watches[0];
        bridge.control_watch_upsert(&storage, actor, "account", Some(vec!["account:~/.claude-work".into()]), None, false).await.unwrap();
        assert!(bridge.control_since(&storage, actor, "account:~/.claude-work", super::super::control_since::SinceFrom::Default).await.unwrap_err().to_string().contains("read with events"));
    }

    /// Every journaled variant lands as its kind with the fields a controller
    /// filters on; tool rows and the plumbing variants land nowhere; a
    /// delegated message names the controller that sent it; secrets in a
    /// detail are redacted and the detail is cut.
    #[tokio::test]
    async fn each_bridge_event_becomes_one_row_or_none() {
        let (_bridge, storage, journal) = fixture().await;
        let text = storage.post_to_channel("t", "participant", Some("hands"), "text", "pushed", None).await.unwrap().message_id();
        let tool = storage.post_to_channel("t", "participant", Some("hands"), "tool_use", "{}", None).await.unwrap().message_id();
        let result = storage.post_to_channel("t", "participant", Some("hands"), "tool_result", "{}", None).await.unwrap().message_id();
        let notice = storage.post_to_channel("t", "system", None, "system_notice", "[System: hi]", None).await.unwrap().message_id();
        let delegated = storage.post_to_channel("t", "system", None, "system_notice", "Delegated message from hands of c: go", None).await.unwrap().message_id();
        let controller_id: i64 = sqlx::query_scalar("SELECT id FROM session_participants WHERE session_id = 'c' AND slug = 'hands'").fetch_one(storage.pool()).await.unwrap();
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('c', ?, 'r1', 't', 'x', ?)")
            .bind(controller_id).bind(delegated).execute(storage.pool()).await.unwrap();
        for id in [text, tool, result, notice, delegated] {
            journal.record(&SignalingEvent::MessagePersisted { session_id: Arc::from("t"), message_id: id }).await;
        }
        let yes_no = ["yes".to_string(), "no".to_string()];
        storage.insert_tray_entry("t", "q1", "hands", crate::storage::QuestionKind::Choice, "Deploy the token ghp_abcdefghijklmnopqrstuvwxyz0123456789 now?", Some(&yes_no), None, None).await.unwrap();
        journal.record(&SignalingEvent::PendingChoice(PendingChoice { choice_id: "q1".into(), session_id: "t".into(), agent: "hands".into(), question: format!("Deploy {}?", "x".repeat(400)), options: yes_no.to_vec(), approval: None })).await;
        journal.record(&SignalingEvent::ChoiceResolved { choice_id: "q1".into(), picked: "yes".into(), end: ChoiceEnd::Answered { halted_by: None } }).await;
        journal.record(&SignalingEvent::ChoiceResolved { choice_id: "absent".into(), picked: "yes".into(), end: ChoiceEnd::Answered { halted_by: None } }).await;
        journal.record(&SignalingEvent::AwaitingUser { session_id: "t".into(), agent: "eyes".into(), reason: "CI".into(), halt_id: Some("2026-10-26T00:00:00.000Z".into()) }).await;
        journal.record(&SignalingEvent::HaltsCleared { session_id: "t".into() }).await;
        journal.record(&SignalingEvent::AgentHealth { session_id: "t".into(), agent: "hands".into(), health: "stalled".into() }).await;
        journal.record(&SignalingEvent::GateUrgent { session_id: "t".into(), choice_id: "g1".into(), agent: "hands".into(), reason: "prod".into(), command: "rm".into(), under_review: false }).await;
        journal.record(&SignalingEvent::ParticipantChanged { session_id: "t".into(), agent: "eyes".into(), context_reset: true }).await;
        journal.record(&SignalingEvent::DocChanged { session_id: "t".into(), slug: Some("plan".into()) }).await;
        journal.record(&SignalingEvent::FindingsChanged { session_id: "t".into(), finding_uid: "f".into(), operation: "filed" }).await;
        journal.record(&SignalingEvent::AgentAdvancePhase { session_id: "t".into(), agent: "hands".into(), target: "Verify".into() }).await;
        journal.record(&SignalingEvent::SessionClosed { session_id: "t".into() }).await;
        for quiet in [
            SignalingEvent::ConfigurationChanged,
            SignalingEvent::AgentContext { session_id: "t".into(), agent: "hands".into(), used_tokens: 1, context_window: 2, compacts_at: None },
            SignalingEvent::SessionAttention { session_id: "t".into(), state: None },
            SignalingEvent::StageDelivered { session_id: "t".into(), id: "first".into(), choice_ids: vec![] },
            SignalingEvent::StageMerged { session_id: "t".into() },
            SignalingEvent::PauseStored { session_id: "t".into() },
            SignalingEvent::CardNoted { session_id: "t".into() },
            SignalingEvent::StagedDeliveryDue { session_id: "t".into(), finished: Default::default() },
            SignalingEvent::HaltAcked { session_id: "t".into(), agent: "hands".into(), incarnation: None, own: true, temporary: false },
            SignalingEvent::SessionCloseRequest { session_id: "t".into(), agent: "hands".into(), archive: false },
        ] {
            journal.record(&quiet).await;
        }
        let rows_now = rows(&storage).await;
        let rows = &rows_now;
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(kinds, [
            "message", "message", "message", "decision_pending", "decision_resolved", "halt_declared", "halt_cleared",
            "health", "gate_urgent", "participant_changed", "doc_changed", "findings_changed", "phase_vote", "session_closed",
        ], "{rows:#?}");
        assert_eq!((rows[0].agent.as_deref(), rows[0].ref_id.as_deref(), rows[0].detail.as_deref()), (Some("hands"), Some(text.to_string().as_str()), Some("text")));
        assert_eq!((rows[1].agent.as_deref(), rows[1].detail.as_deref(), rows[1].source_session.as_deref()), (None, Some("system_notice"), None), "a host row names nobody");
        assert_eq!((rows[2].source_session.as_deref(), rows[2].source_slug.as_deref()), (Some("c"), Some("hands")), "a delegated message names its controller");
        assert!(rows.iter().all(|r| r.session_id == "t"));
        let pending = &rows[3];
        assert_eq!((pending.agent.as_deref(), pending.ref_id.as_deref()), (Some("hands"), Some("q1")));
        assert_eq!(pending.detail.as_ref().unwrap().len(), EVENT_DETAIL_BYTES, "detail is cut");
        assert_eq!((rows[4].ref_id.as_deref(), rows[4].detail.as_deref(), rows[4].agent.as_deref()), (Some("q1"), Some("yes"), Some("hands")));
        assert_eq!((rows[5].agent.as_deref(), rows[5].detail.as_deref()), (Some("eyes"), Some("CI")));
        assert_eq!(rows[7].detail.as_deref(), Some("stalled"));
        assert_eq!((rows[8].ref_id.as_deref(), rows[8].detail.as_deref()), (Some("g1"), Some("prod")));
        assert_eq!(rows[12].detail.as_deref(), Some("Verify"));
        // A redacted detail never carries the secret.
        journal.record(&SignalingEvent::AwaitingUser { session_id: "t".into(), agent: "hands".into(), reason: "token ghp_abcdefghijklmnopqrstuvwxyz0123456789 leaked".into(), halt_id: None }).await;
        let last = super::tests::rows(&storage).await.pop().unwrap();
        assert!(!last.detail.as_deref().unwrap().contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"), "{last:?}");
    }

    /// A repeated activity state is journaled once — across the task's own
    /// memory and across a restart, through the table.
    #[tokio::test]
    async fn activity_is_journaled_on_change_only() {
        let (bridge, storage, journal) = fixture().await;
        for state in ["idle", "idle", "working", "working", "idle"] {
            journal.record(&SignalingEvent::SessionActivity { session_id: "t".into(), state: state.into(), slot0_busy: false, slot1_busy: false, busy_slots: vec![], busy_turns: vec![], pause_detail: None }).await;
        }
        let journaled = rows(&storage).await;
        let states: Vec<Option<&str>> = journaled.iter().map(|r| r.detail.as_deref()).collect();
        assert_eq!(states, [Some("idle"), Some("working"), Some("idle")]);
        // A fresh journal (a restart) reads the last state from the table.
        let fresh = bridge.control_event_journal_for_tests();
        fresh.record(&SignalingEvent::SessionActivity { session_id: "t".into(), state: "idle".into(), slot0_busy: false, slot1_busy: false, busy_slots: vec![], busy_turns: vec![], pause_detail: None }).await;
        fresh.record(&SignalingEvent::SessionActivity { session_id: "t".into(), state: "working".into(), slot0_busy: true, slot1_busy: false, busy_slots: vec![0], busy_turns: vec![], pause_detail: None }).await;
        assert_eq!(rows(&storage).await.len(), 4);
        // Another session's states are their own sequence.
        fresh.record(&SignalingEvent::SessionActivity { session_id: "c".into(), state: "idle".into(), slot0_busy: false, slot1_busy: false, busy_slots: vec![], busy_turns: vec![], pause_detail: None }).await;
        assert_eq!(rows(&storage).await.len(), 5);
    }

    /// Without a controller anywhere, the chatty kinds are not journaled and
    /// the attention kinds still are; the presence answer is cached and
    /// forgotten on a roster change.
    #[tokio::test]
    async fn chatty_kinds_wait_for_a_controller_to_exist() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("t", "target", None).await.unwrap();
        storage.ensure_session_roster("t", 2).await.unwrap();
        let journal = bridge.control_event_journal_for_tests();
        let text = storage.post_to_channel("t", "participant", Some("hands"), "text", "pushed", None).await.unwrap().message_id();
        journal.record(&SignalingEvent::MessagePersisted { session_id: Arc::from("t"), message_id: text }).await;
        journal.record(&SignalingEvent::SessionActivity { session_id: "t".into(), state: "idle".into(), slot0_busy: false, slot1_busy: false, busy_slots: vec![], busy_turns: vec![], pause_detail: None }).await;
        journal.record(&SignalingEvent::AwaitingUser { session_id: "t".into(), agent: "hands".into(), reason: "CI".into(), halt_id: None }).await;
        assert_eq!(rows(&storage).await.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["halt_declared"]);
        // A controller appears: the cached answer stands until the roster
        // change that announces it, then messages are journaled.
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 't' AND slug = 'eyes'").execute(storage.pool()).await.unwrap();
        journal.record(&SignalingEvent::MessagePersisted { session_id: Arc::from("t"), message_id: text }).await;
        assert_eq!(rows(&storage).await.len(), 1, "cached: not yet");
        journal.record(&SignalingEvent::ParticipantChanged { session_id: "t".into(), agent: "eyes".into(), context_reset: true }).await;
        journal.record(&SignalingEvent::MessagePersisted { session_id: Arc::from("t"), message_id: text }).await;
        assert_eq!(rows(&storage).await.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["halt_declared", "participant_changed", "message"]);
    }

    /// A restart's stop ends every runtime: its rows say so, and a runtime
    /// that dies at any other time still reads `dead`, also once a restart
    /// that did not stop the app has given the deals back.
    #[tokio::test]
    async fn a_runtime_a_restart_ends_is_not_journaled_as_one_that_failed() {
        let (bridge, storage, journal) = fixture().await;
        let dead = || SignalingEvent::AgentHealth { session_id: "t".into(), agent: "hands".into(), health: "dead".into() };
        journal.record(&dead()).await;
        assert!(bridge.restart_barrier.try_close("r-one").unwrap());
        bridge.restart_barrier.park_deals("r-one").unwrap();
        journal.record(&dead()).await;
        journal.record(&SignalingEvent::AgentHealth { session_id: "t".into(), agent: "hands".into(), health: "stalled".into() }).await;
        assert!(bridge.restart_barrier.open("r-one"));
        journal.record(&dead()).await;
        let said: Vec<_> = rows(&storage).await.into_iter().filter(|r| r.kind == "health").filter_map(|r| r.detail).collect();
        assert_eq!(said, ["dead", crate::storage::ENDED_BY_RESTART, "stalled", "dead"]);
    }

    /// The start of the task: a restart marker, then every pending decision
    /// and standing halt the journal has no row for — deduped by identity,
    /// never by the newest row's time (eyes-2 `5c-1`): a catch-up the previous
    /// process died halfway through, or an older decision beside a newer
    /// unrelated row, is still reconciled; a decision whose `PendingChoice`
    /// was buffered during the catch-up lands once. A lagged receiver leaves a
    /// gap row with the count.
    #[tokio::test]
    async fn start_marks_the_restart_and_reconciles_attention_state_by_identity() {
        let (_bridge, storage, journal) = fixture().await;
        let yes_no = ["yes".to_string(), "no".to_string()];
        storage.insert_tray_entry("t", "q1", "hands", crate::storage::QuestionKind::Choice, "Deploy?", Some(&yes_no), None, None).await.unwrap();
        let declared_at = storage.declare_session_halt_stamped("c", "hands", "waiting for events").await.unwrap().unwrap();
        journal.start().await;
        let rows1 = rows(&storage).await;
        assert_eq!(rows1.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["journal_restart", "decision_pending", "halt_declared"], "{rows1:#?}");
        assert_eq!(rows1[0].session_id, JOURNAL_SESSION);
        assert!(rows1[0].detail.as_deref().unwrap().contains("may be missing"));
        assert_eq!((rows1[1].session_id.as_str(), rows1[1].ref_id.as_deref(), rows1[1].detail.as_deref()), ("t", Some("q1"), Some("Deploy?")));
        assert_eq!((rows1[2].session_id.as_str(), rows1[2].agent.as_deref(), rows1[2].ref_id.as_deref(), rows1[2].detail.as_deref()), ("c", Some("hands"), Some(declared_at.as_str()), Some("waiting for events")));
        // An interrupted catch-up: the previous process wrote its marker and
        // a newer unrelated row, then died before reaching q2 — which is older
        // than that row. A time cutoff would skip q2 for good; identity does not.
        storage.insert_tray_entry("t", "q2", "eyes", crate::storage::QuestionKind::Choice, "Merge?", Some(&yes_no), None, None).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage.insert_control_event(&NewControlEvent { session_id: JOURNAL_SESSION.into(), kind: "journal_restart".into(), ..Default::default() }).await.unwrap();
        journal.record(&SignalingEvent::AgentHealth { session_id: "t".into(), agent: "hands".into(), health: "running".into() }).await;
        journal.start().await;
        let rows2 = rows(&storage).await;
        assert_eq!(rows2[3..].iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["journal_restart", "health", "journal_restart", "decision_pending"], "{rows2:#?}");
        assert_eq!(rows2[6].ref_id.as_deref(), Some("q2"), "the missed older decision is reconciled; q1 and the halt are not repeated");
        // A buffered PendingChoice for a decision the catch-up already wrote
        // lands once; a new decision lands as usual; an answered decision is
        // not re-listed by a later start.
        journal.record(&SignalingEvent::PendingChoice(PendingChoice { choice_id: "q2".into(), session_id: "t".into(), agent: "eyes".into(), question: "Merge?".into(), options: yes_no.to_vec(), approval: None })).await;
        assert_eq!(rows(&storage).await.len(), 7, "no duplicate");
        storage.insert_tray_entry("t", "q3", "hands", crate::storage::QuestionKind::Choice, "Tag?", Some(&yes_no), None, None).await.unwrap();
        journal.record(&SignalingEvent::PendingChoice(PendingChoice { choice_id: "q3".into(), session_id: "t".into(), agent: "hands".into(), question: "Tag?".into(), options: yes_no.to_vec(), approval: None })).await;
        sqlx::query("UPDATE session_tray SET status = 'answered' WHERE choice_id = 'q1'").execute(storage.pool()).await.unwrap();
        journal.start().await;
        let rows3 = rows(&storage).await;
        assert_eq!(rows3[7..].iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["decision_pending", "journal_restart"], "{rows3:#?}");
        // The live event for the standing halt carries the id its declaration
        // minted and dedupes against the reconciled row; a newer halt is a new
        // identity even in the same millisecond (eyes-2 `04babed4`: no sleep
        // here). A DELAYED event for the old halt, arriving after the newer
        // one replaced the slot, keeps its own identity and reason — it never
        // borrows the newer one (`d73ff458`), so the newer halt's own event is
        // not suppressed and its row is right.
        journal.record(&SignalingEvent::AwaitingUser { session_id: "c".into(), agent: "hands".into(), reason: "waiting for events".into(), halt_id: Some(declared_at.clone()) }).await;
        assert_eq!(rows(&storage).await.len(), 9, "the standing halt is already journaled");
        let newer = storage.declare_session_halt_stamped("c", "hands", "waiting again").await.unwrap().unwrap();
        assert_ne!(newer, declared_at);
        // The old halt's event arrives late, after the slot moved on.
        journal.record(&SignalingEvent::AwaitingUser { session_id: "c".into(), agent: "hands".into(), reason: "waiting for events".into(), halt_id: Some(declared_at.clone()) }).await;
        assert_eq!(rows(&storage).await.len(), 9, "the delayed old event is the already-journaled old halt");
        journal.record(&SignalingEvent::AwaitingUser { session_id: "c".into(), agent: "hands".into(), reason: "waiting again".into(), halt_id: Some(newer.clone()) }).await;
        let last = rows(&storage).await.pop().unwrap();
        assert_eq!((last.kind.as_str(), last.detail.as_deref(), last.ref_id.as_deref()), ("halt_declared", Some("waiting again"), Some(newer.as_str())));
        // An event whose slot write failed has no identity: kept as it came, twice if it comes twice.
        journal.record(&SignalingEvent::AwaitingUser { session_id: "c".into(), agent: "hands".into(), reason: "unrecorded".into(), halt_id: None }).await;
        journal.record(&SignalingEvent::AwaitingUser { session_id: "c".into(), agent: "hands".into(), reason: "unrecorded".into(), halt_id: None }).await;
        assert_eq!(rows(&storage).await.len(), 12);
        journal.gap(17).await;
        let last = rows(&storage).await.pop().unwrap();
        assert_eq!((last.kind.as_str(), last.session_id.as_str()), ("journal_gap", JOURNAL_SESSION));
        assert!(last.detail.as_deref().unwrap().starts_with("17 bridge events were dropped"));
    }

    #[tokio::test]
    async fn restart_sweep_and_relist_preserve_the_original_attention_id() {
        let (_bridge, storage, journal) = fixture().await;
        let first_id = storage.declare_session_halt_stamped("t", "hands", "standing").await.unwrap().unwrap();
        let original = storage.insert_control_event(&NewControlEvent {
            kind: "halt_declared".into(), session_id: "t".into(), ref_id: Some(first_id.clone()), ..Default::default()
        }).await.unwrap();
        sqlx::query("UPDATE control_events SET at = '2000-01-01T00:00:00Z' WHERE id = ?")
            .bind(original).execute(storage.pool()).await.unwrap();
        // The catch-up visits decisions before halts. This new card trips the
        // sweep, removing the halt row just before the same start re-lists it.
        storage.insert_tray_entry("c", "new", "hands", crate::storage::QuestionKind::Choice,
            "Continue?", Some(&["yes".into(), "no".into()]), None, None).await.unwrap();
        journal.inserts.store(SWEEP_EVERY - 1, Ordering::Relaxed);
        journal.start().await;
        assert!(storage.control_event_by_id(original).await.unwrap().is_none());
        let echo = rows(&storage).await.into_iter().find(|row| row.ref_id.as_deref() == Some(first_id.as_str())).unwrap();
        assert!(echo.id > original);
        assert_eq!(storage.control_attention_origins(std::slice::from_ref(&echo)).await.unwrap().get(&echo.id),
            Some(&original));
    }

    /// The spawned task consumes the bridge's broadcast: a notify on the bridge
    /// becomes a row without any call from the test.
    #[tokio::test]
    async fn the_task_journals_what_the_bridge_broadcasts() {
        let (bridge, storage, _journal) = fixture().await;
        let ready = bridge.spawn_control_event_journal();
        ready.await.expect("the start ran");
        bridge.notify_agent_health("t".to_string(), "hands", "stalled");
        let mut seen = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            if rows(&storage).await.iter().any(|r| r.kind == "health" && r.detail.as_deref() == Some("stalled")) {
                seen = true;
                break;
            }
        }
        assert!(seen, "the task journals the broadcast");
        assert_eq!(rows(&storage).await[0].kind, "journal_restart", "the task started with its marker");
    }

    fn turn_end_of(run: i64, count: i64, from: i64) -> crate::native::area::TurnEndSeen {
        crate::native::area::TurnEndSeen { project: "pilot".into(), task: 31, number: 11, run, count, from, failed: None, first_check: None, note: None }
    }

    /// The loss of a Codex run's daemon is journaled once under its
    /// receipt: said again, its row (or, once swept, the receipt) answers
    /// with no new row; a later loss of the run is a row of its own; a
    /// receipt without its fields refuses. A watch must name the kind.
    #[tokio::test]
    async fn a_codex_run_lost_is_journaled_once_under_its_receipt() {
        let (_bridge, storage, journal) = fixture().await;
        let lost = |lost_at: &str| crate::native::area::RunLostSeen {
            project: "pilot".into(),
            task: 31,
            number: 11,
            run: 33,
            lost_at: lost_at.into(),
            because: "its process 100 is gone (daemon 100@boot/1.0)".into(),
        };
        let said = |seen: crate::native::area::RunLostSeen| {
            let (journal, storage) = (journal.clone(), storage.clone());
            async move { journal.codex_run_lost(&storage, &seen).await }
        };
        let first = said(lost("2026-12-07T03:00:00.000Z")).await.unwrap();
        let only = rows(&storage).await;
        assert_eq!(only.len(), 1);
        assert_eq!((only[0].kind.as_str(), only[0].ref_id.as_deref()), ("native_run_lost", Some("run-33-lost-2026-12-07T03:00:00.000Z")));
        assert!(only[0].detail.as_deref().unwrap().contains("its worker daemon was found gone at 2026-12-07T03:00:00.000Z"), "{only:?}");
        assert_eq!(said(lost("2026-12-07T03:00:00.000Z")).await.unwrap(), first);
        storage.purge_control_events("9999-01-01T00:00:00Z", 0).await.unwrap();
        assert_eq!(said(lost("2026-12-07T03:00:00.000Z")).await.unwrap(), first);
        assert!(rows(&storage).await.is_empty(), "a swept loss was journaled again");
        let second = said(lost("2026-12-07T04:00:00.000Z")).await.unwrap();
        assert!(second > first);
        assert_eq!(rows(&storage).await.len(), 1);
        // A later loss never takes the earlier one's place: both swept, each is answered by its own.
        storage.purge_control_events("9999-01-01T00:00:00Z", 0).await.unwrap();
        assert_eq!(said(lost("2026-12-07T03:00:00.000Z")).await.unwrap(), first);
        assert_eq!(said(lost("2026-12-07T04:00:00.000Z")).await.unwrap(), second);
        assert!(rows(&storage).await.is_empty(), "a swept loss was journaled again");
        let receipt: serde_json::Value = serde_json::from_str(&storage.get_setting("native_run_lost_receipt:pilot:33").await.unwrap().unwrap()).unwrap();
        assert_eq!(receipt, serde_json::json!({"losses": {"2026-12-07T03:00:00.000Z": first, "2026-12-07T04:00:00.000Z": second}}));
        storage.set_setting("native_run_lost_receipt:pilot:33", "{\"journal_id\": 5}").await.unwrap();
        assert!(said(lost("2026-12-07T05:00:00.000Z")).await.is_err());
        assert!(rows(&storage).await.is_empty(), "a refused loss wrote a row");
        assert!(crate::storage::WATCHABLE_KINDS.contains(&"native_run_lost"));
        assert!(!crate::storage::default_kind_matches("native_run_lost", None), "a watch that does not name it is woken");
    }

    /// A review's end is journaled once under its receipt, swept or not; a
    /// watch must name the kind.
    #[tokio::test]
    async fn a_review_done_is_journaled_once_under_its_receipt() {
        let (_bridge, storage, journal) = fixture().await;
        let seen = crate::native::review::life::DoneSeen { project: "pilot".into(), review: 4, request_id: "q1".into(), state: "completed".into(), because: None, findings: Some(2) };
        let first = journal.review_done(&storage, &seen).await.unwrap();
        let only = rows(&storage).await;
        assert_eq!((only.len(), only[0].kind.as_str(), only[0].ref_id.as_deref()), (1, "native_review_done", Some("review-4")));
        assert!(only[0].detail.as_deref().unwrap().contains("completed with 2 finding(s)"), "{only:?}");
        assert_eq!(journal.review_done(&storage, &seen).await.unwrap(), first);
        storage.purge_control_events("9999-01-01T00:00:00Z", 0).await.unwrap();
        assert_eq!(journal.review_done(&storage, &seen).await.unwrap(), first);
        assert!(rows(&storage).await.is_empty(), "a swept review end was journaled again");
        storage.set_setting("native_review_done_receipt:pilot:4", "{}").await.unwrap();
        assert!(journal.review_done(&storage, &seen).await.is_err());
        assert!(crate::storage::WATCHABLE_KINDS.contains(&"native_review_done"));
        assert!(!crate::storage::default_kind_matches("native_review_done", None));
    }

    /// The strict path for a Codex run: the row and the run's delivery
    /// receipt in one transaction. An event inside the receipt's range (said
    /// again, or a lower count an earlier event covered) is answered with a
    /// row and writes nothing, even after both retention sweeps took every
    /// row; a lower count below the receipt's base, or an event past a gap,
    /// is journaled under its own key and moves the receipt only when it
    /// leaves no gap; a receipt that is not JSON, or JSON without its
    /// numbers, writes nothing and answers an error.
    #[tokio::test]
    async fn a_codex_turn_end_is_journaled_once_under_its_runs_delivery_receipt() {
        let (_bridge, storage, journal) = fixture().await;
        let said = |seen: crate::native::area::TurnEndSeen| {
            let (journal, storage) = (journal.clone(), storage.clone());
            async move { journal.codex_turn_end(&storage, &seen).await }
        };
        let receipt = |run: i64| {
            let storage = storage.clone();
            async move { serde_json::from_str::<serde_json::Value>(&storage.get_setting(&format!("native_turn_end_receipt:pilot:{run}")).await.unwrap().unwrap()).unwrap() }
        };
        let keys = || async { rows(&storage).await.into_iter().filter_map(|r| r.ref_id).collect::<Vec<_>>() };
        let first = said(turn_end_of(33, 5, 4)).await.unwrap();
        assert_eq!(receipt(33).await, serde_json::json!({"base": 4, "count": 5, "journal_id": first, "beyond": {}}));
        let only = rows(&storage).await;
        assert_eq!(keys().await, ["run-33-turn-5"]);
        assert!(only[0].detail.as_deref().unwrap().contains("has ended turns (its turn ends 4–5)"), "{only:?}");
        // Said again: its row answers. A covered lower count: the receipt answers. No row either way.
        assert_eq!(said(turn_end_of(33, 5, 5)).await.unwrap(), first);
        assert_eq!(said(turn_end_of(33, 4, 4)).await.unwrap(), first);
        assert_eq!(rows(&storage).await.len(), 1);
        // Both sweeps take every row: the receipt still covers the count.
        storage.purge_control_events("9999-01-01T00:00:00Z", 0).await.unwrap();
        assert!(rows(&storage).await.is_empty());
        assert_eq!(said(turn_end_of(33, 5, 5)).await.unwrap(), first);
        assert!(rows(&storage).await.is_empty(), "a swept turn end was journaled again");
        // A lower count the receipt never covered (below its base): journaled, named beyond the range.
        let lower = said(turn_end_of(33, 3, 1)).await.unwrap();
        assert!(lower > first);
        assert_eq!(keys().await, ["run-33-turn-3"]);
        assert_eq!(receipt(33).await, serde_json::json!({"base": 4, "count": 5, "journal_id": first, "beyond": {"3": lower}}));
        // Past a gap (6 not said): journaled, named beyond the range.
        let past = said(turn_end_of(33, 8, 7)).await.unwrap();
        assert_eq!(receipt(33).await, serde_json::json!({"base": 4, "count": 5, "journal_id": first, "beyond": {"3": lower, "8": past}}));
        // Their rows swept, and their answers lost: said again, each is answered by the receipt, with no row.
        storage.purge_control_events("9999-01-01T00:00:00Z", 0).await.unwrap();
        assert_eq!(said(turn_end_of(33, 3, 1)).await.unwrap(), lower);
        assert_eq!(said(turn_end_of(33, 8, 7)).await.unwrap(), past);
        assert!(rows(&storage).await.is_empty(), "a swept turn end beyond the range was journaled again");
        // The event that fills the gap moves the range; what lies beyond it stays named.
        let filled = said(turn_end_of(33, 6, 6)).await.unwrap();
        assert!(filled > past && past > lower);
        assert_eq!(receipt(33).await, serde_json::json!({"base": 4, "count": 6, "journal_id": filled, "beyond": {"3": lower, "8": past}}));
        // And one that takes a named event into the range drops it from beyond.
        let joined = said(turn_end_of(33, 9, 7)).await.unwrap();
        assert_eq!(receipt(33).await, serde_json::json!({"base": 4, "count": 9, "journal_id": joined, "beyond": {"3": lower}}));
        assert_eq!(keys().await, ["run-33-turn-6", "run-33-turn-9"]);
        // Another run: its own receipt.
        said(turn_end_of(34, 1, 1)).await.unwrap();
        assert_eq!(receipt(34).await["count"], 1);
        // A receipt that is not JSON, or JSON without its numbers: an error, and nothing written.
        for (run, bad) in [
            (35, "not a receipt"),
            (36, r#"{"journal_id": 1}"#),
            (37, r#"{"base": 1, "count": "5", "journal_id": 1, "beyond": {}}"#),
            (38, r#"{"base": 1, "count": 5, "journal_id": 1}"#),
            (39, r#"{"base": 1, "count": 5, "journal_id": 1, "beyond": {"x": 2}}"#),
        ] {
            storage.set_setting(&format!("native_turn_end_receipt:pilot:{run}"), bad).await.unwrap();
            assert!(said(turn_end_of(run, 1, 1)).await.is_err(), "{bad}");
        }
        assert_eq!(rows(&storage).await.len(), 3);
    }

    /// A Claude run's broadcast keeps the lookup by its row's key, with no
    /// receipt: a lower count said after a higher one is journaled, and a
    /// key already in the journal is not written twice.
    #[tokio::test]
    async fn a_claude_turn_end_broadcast_is_kept_by_its_rows_key_alone() {
        let (_bridge, storage, journal) = fixture().await;
        let ended = |count: i64, from: i64| SignalingEvent::NativeTurnEnd { project: "pilot".into(), task: 31, number: 11, run: 50, count, from, failed: None, first_check: None };
        for event in [ended(5, 5), ended(3, 3), ended(5, 5)] {
            journal.record(&event).await;
        }
        let keys: Vec<_> = rows(&storage).await.into_iter().filter_map(|r| r.ref_id).collect();
        assert_eq!(keys, ["run-50-turn-5", "run-50-turn-3"]);
        assert_eq!(storage.get_setting("native_turn_end_receipt:pilot:50").await.unwrap(), None);
    }

    /// Through the journal's own task: the answer comes once the row is
    /// durable, and the same turn end broadcast after it is not written
    /// twice. With no task running, the answer is an error.
    #[tokio::test]
    async fn the_journal_task_answers_a_strict_turn_end_once_it_is_durable() {
        let (bridge, storage, _journal) = fixture().await;
        assert!(bridge.journal_native_turn_end(turn_end_of(40, 1, 1)).await.is_err(), "answered with no journal task");
        bridge.spawn_control_event_journal().await.expect("the start ran");
        let id = bridge.journal_native_turn_end(turn_end_of(40, 2, 1)).await.unwrap();
        let held = rows(&storage).await;
        assert!(held.iter().any(|r| r.id == id && r.ref_id.as_deref() == Some("run-40-turn-2")), "{held:?}");
        bridge.native_turn_end(turn_end_of(40, 2, 2));
        assert_eq!(bridge.journal_native_turn_end(turn_end_of(40, 2, 2)).await.unwrap(), id, "the broadcast and the request are one task's, in order");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(rows(&storage).await.iter().filter(|r| r.kind == "native_turn_end").count(), 1);
    }
}
