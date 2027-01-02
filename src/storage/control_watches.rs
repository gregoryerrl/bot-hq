//! `control_watches` — a controller's standing subscriptions over the
//! control-event journal (Plan 5c-2). The rows, their one-shot wake claim,
//! the explicit acknowledgement, and the queries the wake engine and the boot
//! respawn need. Matching an event to a watch is Rust in
//! `signaling::bridge::control_events`; this module never decides a match.

use super::Storage;
use super::application_control::CONTROLLER_PARTICIPANTS;
use crate::storage::time::now_utc;
use anyhow::{Context, Result};
use serde::Serialize;

/// The kinds a watch wakes on when it names none: the states that need a
/// controller, not the running commentary. `health` is in the list for its
/// terminal state and ten minutes without visible work — see [`default_kind_matches`].
pub const ATTENTION_KINDS: &[&str] = &["decision_pending", "halt_declared", "gate_urgent", "health", "session_closed", "paused_usage", "provider_limit"];

/// An answered card. A watch that names no kinds takes one only when its own
/// controller held the session at the answer (`answer_parts`): in
/// a held session an answer gives nobody a turn.
pub const ANSWERED_KIND: &str = "decision_resolved";

/// The health detail a DEFAULT watch wakes for: the runtime is gone and the
/// supervisor is not bringing it back. `running`/`stalled` flip on the stall
/// watchdog's 90-second rule (a reasoning model crosses it without a tool
/// event) and `retrying` is the supervisor's own recovery; none of them needs
/// a controller's turn (feedback #144).
pub const DEFAULT_HEALTH_WAKE_DETAIL: &str = "dead";
pub const QUIET_TURN: &str = "no text and no tool call for 10 minutes";

/// The detail journaled instead when a restart's stop ended the runtime: it
/// did not fail. A default watch wakes for it all the same, because the
/// session is left with no runtime.
pub const ENDED_BY_RESTART: &str = "dead:restart";

/// What a `journal_restart` row says besides when a planned restart started
/// this process (`restart_status` has its record).
pub const PLANNED_RESTART: &str = " by a planned restart";

/// Does an event of `kind` with `detail` match a watch that names NO kinds?
/// The attention kinds, with `health` limited to a death or ten quiet minutes.
/// A watch that names `health` explicitly is matched by kind alone (every
/// transition) — that is the caller's comparison, not this one.
pub fn default_kind_matches(kind: &str, detail: Option<&str>) -> bool {
    if !ATTENTION_KINDS.contains(&kind) {
        return false;
    }
    kind != "health" || detail.is_some_and(|d| matches!(d, DEFAULT_HEALTH_WAKE_DETAIL | ENDED_BY_RESTART | QUIET_TURN))
}
/// Every kind the journal writes that a watch may name.
pub const WATCHABLE_KINDS: &[&str] = &[
    "message", "decision_pending", "decision_resolved", "halt_declared", "halt_cleared", "session_closed", "health",
    "activity", "gate_urgent", "participant_changed", "doc_changed", "findings_changed", "phase_vote",
    "journal_restart", "journal_gap", "watch_dropped", "native_turn_end", "native_api_answers", "native_run_lost", "native_review_done", "ring_recovered", "user_action",
    "paused_usage", "provider_limit", super::FOR_DRIVER_KIND,
];

/// The prefix of the pseudo-session a native project's events are journaled
/// under (`native:<project>`): what a watch's `sessions` may name beside
/// real sessions.
pub const NATIVE_EVENT_PREFIX: &str = "native:";

/// The session id a native project's events carry in the journal.
pub fn native_event_session(project: &str) -> String {
    format!("{NATIVE_EVENT_PREFIX}{project}")
}
/// How many watches one controller may hold.
pub const MAX_WATCHES_PER_CONTROLLER: usize = 8;

/// The kinds a condition watch's end is journaled as (B3.1). Never nameable
/// in a watch's `kinds`: only the condition watch that wrote one matches it.
pub const CONDITION_KINDS: &[&str] = &["condition_met", "condition_expired", "condition_failed"];

/// The prefix of the pseudo-session a condition's end is journaled under
/// (`condition:<request_id>`).
pub const CONDITION_EVENT_PREFIX: &str = "condition:";

/// The session id a condition watch's ending event carries.
pub fn condition_event_session(request_id: &str) -> String {
    format!("{CONDITION_EVENT_PREFIX}{request_id}")
}

/// A condition event's `ref_id`: the watch's row id and its owner's
/// participant id — the owner stays known after the row is gone.
pub fn condition_event_ref(watch_id: i64, participant_id: i64) -> String {
    format!("{watch_id}:{participant_id}")
}

/// The owner participant a condition event's `ref_id` names.
pub fn condition_event_owner(ref_id: Option<&str>) -> Option<i64> {
    ref_id?.split_once(':')?.1.parse().ok()
}

/// A new condition watch, as the bridge prepared it.
pub struct NewConditionWatch<'a> {
    pub session_id: &'a str,
    pub participant_id: i64,
    pub slug: &'a str,
    pub request_id: &'a str,
    pub condition: &'a serde_json::Value,
    pub base: &'a serde_json::Value,
    pub every_secs: i64,
    pub deadline: &'a str,
    pub next_check_at: &'a str,
    pub wake: bool,
    pub initial_cursor: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ControlWatch {
    pub id: i64,
    pub session_id: String,
    pub participant_id: i64,
    pub slug: String,
    pub request_id: String,
    pub targets: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub wake: bool,
    pub cursor: i64,
    pub pending_since: Option<i64>,
    pub pending_kind: Option<String>,
    pub woke_for: Option<i64>,
    pub woke_at: Option<String>,
    pub wake_attempt_at: Option<String>,
    pub wake_delivered_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// A condition watch's normalized condition (`{"kind": …}`); `None` for
    /// an event watch.
    pub condition: Option<serde_json::Value>,
    /// What the host read at registration: a ref's commit, a path's stat, a
    /// process's start time.
    pub condition_base: Option<serde_json::Value>,
    pub every_secs: Option<i64>,
    pub deadline: Option<String>,
    pub next_check_at: Option<String>,
    pub probe_errors: i64,
    /// `met`, `expired` or `failed` once the condition's one event is written.
    pub ended: Option<String>,
    pub ended_event: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct WatchRow {
    id: i64,
    session_id: String,
    participant_id: i64,
    slug: String,
    request_id: String,
    targets: Option<String>,
    kinds: Option<String>,
    wake: i64,
    cursor: i64,
    pending_since: Option<i64>,
    pending_kind: Option<String>,
    woke_for: Option<i64>,
    woke_at: Option<String>,
    wake_attempt_at: Option<String>,
    wake_delivered_at: Option<String>,
    created_at: String,
    updated_at: String,
    condition: Option<String>,
    condition_base: Option<String>,
    every_secs: Option<i64>,
    deadline: Option<String>,
    next_check_at: Option<String>,
    probe_errors: i64,
    ended: Option<String>,
    ended_event: Option<i64>,
}

impl TryFrom<WatchRow> for ControlWatch {
    type Error = anyhow::Error;
    fn try_from(r: WatchRow) -> Result<Self> {
        let list = |text: Option<String>| -> Result<Option<Vec<String>>> {
            text.map(|t| serde_json::from_str::<Vec<String>>(&t).context("a watch's list is not JSON")).transpose()
        };
        Ok(ControlWatch {
            id: r.id,
            session_id: r.session_id,
            participant_id: r.participant_id,
            slug: r.slug,
            request_id: r.request_id,
            targets: list(r.targets)?,
            kinds: list(r.kinds)?,
            wake: r.wake != 0,
            cursor: r.cursor,
            pending_since: r.pending_since,
            pending_kind: r.pending_kind,
            woke_for: r.woke_for,
            woke_at: r.woke_at,
            wake_attempt_at: r.wake_attempt_at,
            wake_delivered_at: r.wake_delivered_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
            condition: r.condition.map(|t| serde_json::from_str(&t).context("a watch's condition is not JSON")).transpose()?,
            condition_base: r.condition_base.map(|t| serde_json::from_str(&t).context("a watch's baseline is not JSON")).transpose()?,
            every_secs: r.every_secs,
            deadline: r.deadline,
            next_check_at: r.next_check_at,
            probe_errors: r.probe_errors,
            ended: r.ended,
            ended_event: r.ended_event,
        })
    }
}

const COLS: &str = "id, session_id, participant_id, slug, request_id, targets, kinds, wake, cursor, pending_since, pending_kind, woke_for, woke_at, wake_attempt_at, wake_delivered_at, created_at, updated_at, \
    condition, condition_base, every_secs, deadline, next_check_at, probe_errors, ended, ended_event";

// Bind the watch:<row id>:* prefix. Counting receipts instead of claims
// ignores retries and survives an ack or a process restart.
const WAKE_RECEIPTS: &str = "FROM delegated_messages d JOIN participant_deliveries r \
    ON r.participant_id = d.source_participant AND r.message_id = d.message_id \
    WHERE d.source_session = control_watches.session_id AND d.source_participant = control_watches.participant_id \
    AND d.request_id GLOB ?1 AND r.withheld_reason IS NULL";

/// How long one delivery attempt owns the wake before another may resume it.
pub const WAKE_ATTEMPT_LEASE_SECS: i64 = 60;

impl Storage {
    /// Create the watch, or update an existing one's filters and wake flag.
    /// An update never touches the cursor or the pending marker: an identical
    /// retry returns the watch as it stands (eyes-2, Plan 5c review). A new
    /// watch starts at `initial_cursor` — the journal's current end, so no
    /// history wakes it.
    ///
    /// The cap ([`MAX_WATCHES_PER_CONTROLLER`], event and condition watches
    /// counted together) and the rule that an id names one kind of watch are
    /// the statements' own: an existing event watch is updated without the
    /// cap, a new one is inserted only while the controller holds fewer, and
    /// an id a condition watch holds is refused.
    pub async fn upsert_control_watch(
        &self,
        session_id: &str,
        participant_id: i64,
        slug: &str,
        request_id: &str,
        targets: Option<&[String]>,
        kinds: Option<&[String]>,
        wake: bool,
        initial_cursor: i64,
    ) -> Result<ControlWatch> {
        let targets_json = targets.map(serde_json::to_string).transpose()?;
        let kinds_json = kinds.map(serde_json::to_string).transpose()?;
        let now = now_utc();
        let update = || {
            sqlx::query(
                "UPDATE control_watches SET targets = ?, kinds = ?, wake = ?, updated_at = ? \
                 WHERE participant_id = ? AND request_id = ? AND condition IS NULL",
            )
            .bind(&targets_json)
            .bind(&kinds_json)
            .bind(wake as i64)
            .bind(&now)
            .bind(participant_id)
            .bind(request_id)
        };
        if update().execute(&self.pool).await.context("saving a control watch")?.rows_affected() == 0 {
            let inserted = sqlx::query(
                "INSERT INTO control_watches (session_id, participant_id, slug, request_id, targets, kinds, wake, cursor, created_at, updated_at) \
                 SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ? \
                 WHERE (SELECT COUNT(*) FROM control_watches WHERE participant_id = ?) < ? \
                 AND NOT EXISTS (SELECT 1 FROM control_watches WHERE participant_id = ? AND request_id = ?)",
            )
            .bind(session_id)
            .bind(participant_id)
            .bind(slug)
            .bind(request_id)
            .bind(&targets_json)
            .bind(&kinds_json)
            .bind(wake as i64)
            .bind(initial_cursor)
            .bind(&now)
            .bind(&now)
            .bind(participant_id)
            .bind(MAX_WATCHES_PER_CONTROLLER as i64)
            .bind(participant_id)
            .bind(request_id)
            .execute(&self.pool)
            .await
            .context("saving a control watch")?
            .rows_affected();
            if inserted == 0 {
                match self.control_watch(participant_id, request_id).await? {
                    None => anyhow::bail!("a controller holds at most {MAX_WATCHES_PER_CONTROLLER} watches, event and condition watches together; unwatch one first"),
                    Some(w) if w.condition.is_some() => anyhow::bail!(
                        "watch {request_id} is a condition watch: an id names one watch; unwatch it first to use the id for an event watch"
                    ),
                    // Created by a concurrent call under the same id: this call is its retry.
                    Some(_) => {
                        update().execute(&self.pool).await.context("saving a control watch")?;
                    }
                }
            }
        }
        self.control_watch(participant_id, request_id).await?.context("the watch just saved is missing")
    }

    /// Create a condition watch, or answer a retry of one (B3.1). An existing
    /// row under the id is a retry only when its condition, check interval and
    /// deadline are the ones asked and it has not ended; its `wake` follows the
    /// retry. Anything else under the id — an event watch, another
    /// condition, an ended one — is refused: unwatch first. The cap counts
    /// both kinds and binds new rows only.
    pub async fn upsert_condition_watch(&self, w: &NewConditionWatch<'_>) -> Result<ControlWatch> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let watch = Self::upsert_condition_watch_on(&mut tx, w).await?;
        tx.commit().await?;
        Ok(watch)
    }

    /// [`Self::upsert_condition_watch`] on a connection the caller holds —
    /// the registration's `BEGIN IMMEDIATE` transaction, in which the
    /// controller's grant was just reverified (B3.1).
    pub async fn upsert_condition_watch_on(conn: &mut sqlx::SqliteConnection, w: &NewConditionWatch<'_>) -> Result<ControlWatch> {
        let condition = serde_json::to_string(w.condition)?;
        let base = serde_json::to_string(w.base)?;
        let now = now_utc();
        if retry_condition_on(&mut *conn, w, &condition, &now).await? == 0 {
            let inserted = sqlx::query(
                "INSERT INTO control_watches (session_id, participant_id, slug, request_id, targets, kinds, wake, cursor, created_at, updated_at, \
                 condition, condition_base, every_secs, deadline, next_check_at) \
                 SELECT ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ? \
                 WHERE (SELECT COUNT(*) FROM control_watches WHERE participant_id = ?) < ? \
                 AND NOT EXISTS (SELECT 1 FROM control_watches WHERE participant_id = ? AND request_id = ?)",
            )
            .bind(w.session_id)
            .bind(w.participant_id)
            .bind(w.slug)
            .bind(w.request_id)
            .bind(w.wake as i64)
            .bind(w.initial_cursor)
            .bind(&now)
            .bind(&now)
            .bind(&condition)
            .bind(&base)
            .bind(w.every_secs)
            .bind(w.deadline)
            .bind(w.next_check_at)
            .bind(w.participant_id)
            .bind(MAX_WATCHES_PER_CONTROLLER as i64)
            .bind(w.participant_id)
            .bind(w.request_id)
            .execute(&mut *conn)
            .await
            .context("saving a condition watch")?
            .rows_affected();
            if inserted == 0 {
                match read_watch_on(&mut *conn, w.participant_id, w.request_id).await? {
                    None => anyhow::bail!("a controller holds at most {MAX_WATCHES_PER_CONTROLLER} watches, event and condition watches together; unwatch one first"),
                    Some(existing) => {
                        let what = match (&existing.condition, &existing.ended) {
                            (None, _) => "an event watch".to_string(),
                            (Some(_), Some(ended)) => format!("a condition watch that has ended ({ended})"),
                            (Some(_), None) => "a condition watch with another condition, interval or deadline".to_string(),
                        };
                        anyhow::bail!("watch {} is {what}: an id names one watch; unwatch it first", w.request_id);
                    }
                }
            }
        }
        read_watch_on(&mut *conn, w.participant_id, w.request_id).await?.context("the watch just saved is missing")
    }

    /// The newest journal id, read on the caller's connection.
    pub async fn max_control_event_id_on(conn: &mut sqlx::SqliteConnection) -> Result<i64> {
        Ok(sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(id) FROM control_events").fetch_one(&mut *conn).await?.unwrap_or(0))
    }

    /// The condition watches due for a check at `now`, `time` ones first (no
    /// subprocess: a short time watch never waits behind another
    /// controller's `gh`), then by controller and due time.
    pub async fn due_condition_watches(&self, now: &str) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> = sqlx::query_as(&format!(
            "SELECT {COLS} FROM control_watches WHERE condition IS NOT NULL AND ended IS NULL AND next_check_at <= ? \
             ORDER BY (json_extract(condition, '$.kind') = 'time') DESC, participant_id, next_check_at, id"
        ))
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    /// A check that did not end the watch: when to look next, and the
    /// consecutive probe errors so far (0 after a probe that answered).
    /// `base`: the baseline with what the check saw, when its kind keeps that.
    pub async fn reschedule_condition_watch(&self, id: i64, next_check_at: &str, probe_errors: i64, base: Option<&str>) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET next_check_at = ?, probe_errors = ?, condition_base = COALESCE(?, condition_base), updated_at = ? \
             WHERE id = ? AND ended IS NULL AND condition IS NOT NULL",
        )
        .bind(next_check_at)
        .bind(probe_errors)
        .bind(base)
        .bind(now_utc())
        .bind(id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// End a condition watch: its ONE control event and the watch's `ended`
    /// mark in one transaction, the mark guarded by `ended IS NULL` — so two
    /// passes, or a crash between them, write one event. `None` when the
    /// watch had already ended or is gone (nothing written).
    pub async fn end_condition_watch(&self, id: i64, outcome: &str, event: &super::NewControlEvent) -> Result<Option<super::ControlEvent>> {
        let at = now_utc();
        let mut tx = self.pool.begin().await?;
        let event_id = sqlx::query(
            "INSERT INTO control_events (at, session_id, kind, agent, ref_id, detail, source_session, source_slug) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&at)
        .bind(&event.session_id)
        .bind(&event.kind)
        .bind(&event.agent)
        .bind(&event.ref_id)
        .bind(&event.detail)
        .bind(&event.source_session)
        .bind(&event.source_slug)
        .execute(&mut *tx)
        .await
        .context("journaling a condition's end")?
        .last_insert_rowid();
        let marked = sqlx::query(
            "UPDATE control_watches SET ended = ?, ended_event = ?, next_check_at = NULL, updated_at = ? \
             WHERE id = ? AND ended IS NULL AND condition IS NOT NULL",
        )
        .bind(outcome)
        .bind(event_id)
        .bind(&at)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if marked == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(super::ControlEvent {
            id: event_id,
            at,
            session_id: event.session_id.clone(),
            kind: event.kind.clone(),
            agent: event.agent.clone(),
            ref_id: event.ref_id.clone(),
            detail: event.detail.clone(),
            source_session: event.source_session.clone(),
            source_slug: event.source_slug.clone(),
        }))
    }

    /// Waking condition watches that have ended and whose wake is not
    /// delivered — the controllers a tick starts when they have no ring.
    pub async fn ended_undelivered_condition_watches(&self) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> = sqlx::query_as(&format!(
            "SELECT w.{} FROM control_watches w JOIN sessions s ON s.id = w.session_id \
             WHERE w.condition IS NOT NULL AND w.ended IS NOT NULL AND w.wake <> 0 AND w.pending_since IS NOT NULL \
             AND (w.woke_for IS NULL OR w.woke_for <> w.pending_since OR w.wake_delivered_at IS NULL) \
             AND s.closed_at IS NULL AND s.archived = 0 ORDER BY w.id",
            COLS.replace(", ", ", w.")
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    /// One-shot removal: a condition watch whose ending event the cursor
    /// covers is deleted (the journal row stays).
    pub async fn remove_acknowledged_condition_watch(&self, id: i64) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::remove_acknowledged_condition_on(&mut conn, id).await
    }

    pub(crate) async fn remove_acknowledged_condition_on(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM control_watches WHERE id = ? AND ended_event IS NOT NULL AND cursor >= ended_event")
            .bind(id)
            .execute(conn)
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn control_watch(&self, participant_id: i64, request_id: &str) -> Result<Option<ControlWatch>> {
        let row: Option<WatchRow> =
            sqlx::query_as(&format!("SELECT {COLS} FROM control_watches WHERE participant_id = ? AND request_id = ?"))
                .bind(participant_id)
                .bind(request_id)
                .fetch_optional(&self.pool)
                .await?;
        row.map(ControlWatch::try_from).transpose()
    }

    pub async fn control_watch_by_id(&self, id: i64) -> Result<Option<ControlWatch>> {
        let mut conn = self.pool.acquire().await?;
        Self::control_watch_on(&mut conn, id).await
    }

    pub(crate) async fn control_watch_on(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<Option<ControlWatch>> {
        let row: Option<WatchRow> = sqlx::query_as(&format!("SELECT {COLS} FROM control_watches WHERE id = ?"))
            .bind(id)
            .fetch_optional(conn)
            .await?;
        row.map(ControlWatch::try_from).transpose()
    }

    pub async fn control_watches_for(&self, participant_id: i64) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> =
            sqlx::query_as(&format!("SELECT {COLS} FROM control_watches WHERE participant_id = ? ORDER BY id"))
                .bind(participant_id)
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    /// Every watch, waking or passive — what the journal arms (feedback #135:
    /// a `wake: false` watch still tracks its first unacknowledged match).
    pub async fn all_control_watches(&self) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> = sqlx::query_as(&format!("SELECT {COLS} FROM control_watches ORDER BY id"))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    /// Every watch that asked to wake its controller.
    pub async fn armed_control_watches(&self) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> = sqlx::query_as(&format!("SELECT {COLS} FROM control_watches WHERE wake <> 0 ORDER BY id"))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    /// The watches of one controller session that hold a pending event — what
    /// a change in that session (a halt declared, the ring coming up) retries.
    pub async fn pending_control_watches_for_session(&self, session_id: &str) -> Result<Vec<ControlWatch>> {
        let rows: Vec<WatchRow> = sqlx::query_as(&format!(
            "SELECT {COLS} FROM control_watches WHERE session_id = ? AND wake <> 0 AND pending_since IS NOT NULL ORDER BY id"
        ))
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(ControlWatch::try_from).collect()
    }

    pub async fn delete_control_watch(&self, participant_id: i64, request_id: &str) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM control_watches WHERE participant_id = ? AND request_id = ?")
            .bind(participant_id)
            .bind(request_id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn delete_control_watch_by_id(&self, id: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM control_watches WHERE id = ?").bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Arm the watch with the first unacknowledged matching event: set once,
    /// never moved while pending (an older pending event stays the one the
    /// wake is for). The event's kind rides along for the boot query.
    pub async fn arm_control_watch(&self, id: i64, event_id: i64, kind: &str) -> Result<bool> {
        self.arm_control_watch_with_origin(id, event_id, kind, None).await
    }

    pub(crate) async fn arm_control_watch_with_origin(
        &self, id: i64, event_id: i64, kind: &str, original: Option<i64>,
    ) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET pending_since = ?, pending_kind = ?, updated_at = ? \
             WHERE id = ? AND pending_since IS NULL AND cursor < ? AND (? IS NULL OR cursor < ?)",
        )
        .bind(event_id)
        .bind(kind)
        .bind(now_utc())
        .bind(id)
        .bind(event_id)
        .bind(original)
        .bind(original)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// Retire a replay already consumed by an older build while preserving
    /// its actual delivery time for the normal per-watch wake rate limit.
    pub(crate) async fn clear_delivered_attention_echo(
        &self, watch: i64, event: i64, original: i64,
    ) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET pending_since = NULL, pending_kind = NULL, wake_attempt_at = NULL, updated_at = ?1
             WHERE id = ?2 AND pending_since = ?3 AND woke_for = ?3
               AND wake_delivered_at IS NOT NULL AND cursor >= ?4",
        ).bind(now_utc()).bind(watch).bind(event).bind(original)
            .execute(&self.pool).await?.rows_affected() != 0)
    }

    /// Drop a pending event the watch's CURRENT filter no longer matches —
    /// a `health: stalled` row a build that matched every health transition
    /// left armed (feedback #144) — so the re-arm can look again from the
    /// cursor. Only an UNCLAIMED pending (`woke_for` not this event): a claim
    /// is retired by [`Self::retire_stale_wake_claim`], under its lease. The
    /// cursor is untouched: it moves on the controller's explicit `ack` and
    /// nothing else.
    pub async fn disarm_control_watch(&self, id: i64, pending_since: i64) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET pending_since = NULL, pending_kind = NULL, wake_attempt_at = NULL, updated_at = ? \
             WHERE id = ? AND pending_since = ? AND (woke_for IS NULL OR woke_for <> ?)",
        )
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .bind(pending_since)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// Retire a CLAIMED, undelivered wake whose pending event the watch's
    /// current filter no longer matches — a default watch's `health: stalled`
    /// wake an earlier build claimed and never delivered (EYES `0d2d8ae5`,
    /// feedback #144). Fenced as a resume is: only when no live attempt holds
    /// the claim's lease (`wake_attempt_at` unset or older than
    /// `lease_cutoff`) and nothing marked it delivered — the caller has
    /// already found no delivery receipt. The claim and the pending marker
    /// clear in one statement, so the ring's `HostWake` check finds the wake
    /// stale. Restore the last actual delivery for the gap, since the new
    /// claim may have arrived inside it. The cursor is untouched.
    pub async fn retire_stale_wake_claim(&self, id: i64, pending_since: i64, lease_cutoff: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE control_watches SET pending_since = NULL, pending_kind = NULL, woke_for = NULL, \
             wake_attempt_at = NULL, wake_delivered_at = NULL, updated_at = ?1 \
             WHERE id = ?2 AND pending_since = ?3 AND woke_for = ?3 AND wake_delivered_at IS NULL \
             AND (wake_attempt_at IS NULL OR wake_attempt_at < ?4)",
        )
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .bind(lease_cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected() > 0;
        Self::finish_wake_release(tx, id, changed).await
    }

    /// The wake was decided but is being withheld (a newer halt, a Pause, a
    /// revocation seen at the release boundary): give the claim back so a
    /// later retry may fire for the same pending event. Fenced by the
    /// attempt's lease stamp when the caller has one, so a stale attempt's
    /// outcome cannot undo a successor's claim.
    pub async fn unclaim_control_watch_wake(&self, id: i64, pending_since: i64, attempt: Option<&str>) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE control_watches SET woke_for = NULL, wake_attempt_at = NULL, wake_delivered_at = NULL, updated_at = ?1 \
             WHERE id = ?2 AND pending_since = ?3 AND woke_for = ?3 AND wake_delivered_at IS NULL \
             AND (?4 IS NULL OR wake_attempt_at = ?4)",
        )
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .bind(attempt)
        .execute(&mut *tx)
        .await?
        .rows_affected() > 0;
        Self::finish_wake_release(tx, id, changed).await
    }

    /// Keep the claim time as a conservative gap if receipt history cannot
    /// be read. In particular, an unreadable receipt can itself be the reason
    /// for withholding. It must not prevent the guarded release above.
    async fn finish_wake_release(mut tx: sqlx::Transaction<'_, sqlx::Sqlite>, id: i64, changed: bool) -> Result<bool> {
        if changed {
            if let Err(error) = sqlx::query(&format!(
                "UPDATE control_watches SET woke_at = (SELECT MAX(r.delivered_at) {WAKE_RECEIPTS}) WHERE id = ?2"
            ))
            .bind(format!("watch:{id}:*"))
            .bind(id)
            .execute(&mut *tx)
            .await {
                tracing::warn!(watch = id, %error, "retaining the wake gap without receipt history");
            }
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Whether the wake's notice was DELIVERED to the controller in a dealt
    /// turn — the ring's own durable receipt (`participant_deliveries`), which
    /// outlives a crash between the deal and the delivery marker and so
    /// dedupes a wake no marker recorded.
    pub async fn wake_notice_delivered(&self, participant_id: i64, notice_message_id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM participant_deliveries WHERE participant_id = ? AND message_id = ? \
             AND delivered_at IS NOT NULL AND withheld_reason IS NULL)",
        )
        .bind(participant_id)
        .bind(notice_message_id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Clear a halt declared by a build before `halt_id` existed, only if the
    /// WHOLE observed slot still stands — a newer halt (always with an id now,
    /// and other fields) never matches (eyes-2 `8c22ab52`).
    pub async fn clear_session_halt_if_legacy(&self, session_id: &str, declared_by: &str, reason: &str, declared_at: &str) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE sessions SET halt_declared_by = NULL, halt_reason = NULL, halt_declared_at = NULL, \
             halt_wake_at = NULL, halt_id = NULL \
             WHERE id = ? AND halt_id IS NULL AND halt_declared_by = ? AND halt_reason = ? AND COALESCE(halt_declared_at, '') = ?",
        )
        .bind(session_id)
        .bind(declared_by)
        .bind(reason)
        .bind(declared_at)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// The notice is written and the ring released: the claim is delivered.
    pub async fn mark_control_watch_delivered(&self, id: i64, pending_since: i64) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET wake_delivered_at = ?, updated_at = ? WHERE id = ? AND woke_for = ? AND wake_delivered_at IS NULL",
        )
        .bind(now_utc())
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// One journal row by id — `None` when retention swept it.
    pub async fn control_event_by_id(&self, id: i64) -> Result<Option<super::ControlEvent>> {
        Ok(sqlx::query_as(
            "SELECT id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug FROM control_events WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The message a watch's wake notice was written as, if it was.
    pub async fn wake_notice_message_id(&self, watch: &ControlWatch, pending_since: i64) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT message_id FROM delegated_messages WHERE source_session = ? AND source_participant = ? AND request_id = ?",
        )
        .bind(&watch.session_id)
        .bind(watch.participant_id)
        .bind(format!("watch:{}:{pending_since}", watch.id))
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The explicit acknowledgement: the cursor moves forward only, never past
    /// the journal's end (`max_event_id`), and the pending marker clears only
    /// when the acknowledged range covers it — a newer pending event stays
    /// (eyes-2: ack must not lose an event that arrived after the page).
    /// Returns the watch as it stands.
    pub async fn ack_control_watch(&self, id: i64, up_to: i64, max_event_id: i64) -> Result<Option<ControlWatch>> {
        let mut conn = self.pool.acquire().await?;
        Self::ack_control_watch_on(&mut conn, id, up_to, max_event_id).await?;
        Self::control_watch_on(&mut conn, id).await
    }

    pub(crate) async fn ack_control_watch_on(conn: &mut sqlx::SqliteConnection, id: i64, up_to: i64, max_event_id: i64) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET cursor = MIN(MAX(cursor, ?), ?), \
             pending_kind = CASE WHEN pending_since IS NOT NULL AND pending_since <= MIN(MAX(cursor, ?), ?) THEN NULL ELSE pending_kind END, \
             pending_since = CASE WHEN pending_since IS NOT NULL AND pending_since <= MIN(MAX(cursor, ?), ?) THEN NULL ELSE pending_since END, \
             updated_at = ? WHERE id = ?",
        )
        .bind(up_to)
        .bind(max_event_id)
        .bind(up_to)
        .bind(max_event_id)
        .bind(up_to)
        .bind(max_event_id)
        .bind(now_utc())
        .bind(id)
        .execute(conn)
        .await?.rows_affected() == 1)
    }

    /// The one-shot wake claim: succeeds once per pending event, so two
    /// triggers racing to wake the controller fire one notice. A claim is
    /// INTENT: `mark_control_watch_delivered` says it happened, and an
    /// undelivered claim is resumed, not repeated.
    pub async fn claim_control_watch_wake(&self, id: i64, pending_since: i64) -> Result<bool> {
        self.claim_watch(id, pending_since, None).await
    }

    /// For a claim inside the normal gap, require both a fresh controller
    /// check and room in the watch's ten-minute budget in the claim itself.
    /// A notice counts only on the ring's actual delivery receipt, even
    /// across restarts and acknowledgements. A withheld attempt costs none.
    pub(crate) async fn claim_watch(&self, id: i64, pending: i64, early_target: Option<&str>) -> Result<bool> {
        let now = chrono::Utc::now();
        let cutoff = (now - chrono::Duration::minutes(10)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        Ok(sqlx::query(&format!(
            "UPDATE control_watches SET woke_for = ?2, woke_at = ?3, wake_attempt_at = ?3, wake_delivered_at = NULL, updated_at = ?3 \
             WHERE id = ?4 AND pending_since = ?2 AND (woke_for IS NULL OR woke_for <> ?2) \
             AND (?5 IS NULL OR ( \
                 NOT EXISTS (SELECT 1 FROM {CONTROLLER_PARTICIPANTS} AND p.session_id = ?5) \
                 AND NOT EXISTS (SELECT 1 {WAKE_RECEIPTS} AND r.delivered_at > ?6 LIMIT 1 OFFSET 9)))"
        ))
        .bind(format!("watch:{id}:*"))
        .bind(pending)
        .bind(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .bind(id)
        .bind(early_target)
        .bind(cutoff)
        .execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Take the delivery-attempt lease of an undelivered claim: only when no
    /// attempt holds it or the holder's lease (`WAKE_ATTEMPT_LEASE_SECS`) has
    /// lapsed — so the journal task, the scheduler tick and an API re-arm
    /// racing to resume the same wake make one attempt (eyes-2 `9912471a`).
    pub async fn take_wake_attempt(&self, id: i64, pending_since: i64, lease_cutoff: &str) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET wake_attempt_at = ?, updated_at = ? \
             WHERE id = ? AND pending_since = ? AND woke_for = ? AND wake_delivered_at IS NULL \
             AND (wake_attempt_at IS NULL OR wake_attempt_at < ?)",
        )
        .bind(now_utc())
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .bind(pending_since)
        .bind(lease_cutoff)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// An attempt ended without delivering (the ring did not take the wake):
    /// drop its lease so the next retry need not wait it out; the claim stands.
    pub async fn release_wake_attempt(&self, id: i64, pending_since: i64) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE control_watches SET wake_attempt_at = NULL, updated_at = ? \
             WHERE id = ? AND woke_for = ? AND wake_delivered_at IS NULL",
        )
        .bind(now_utc())
        .bind(id)
        .bind(pending_since)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    /// The wake's notice and its link, in ONE transaction, so a losing
    /// attempt leaves no orphan notice: the link's primary key refuses a
    /// second notice for the same wake and the notice rolls back with it.
    /// `Ok(None)` is that refusal.
    pub async fn post_wake_notice(&self, session_id: &str, participant_id: i64, request_id: &str, text: &str) -> Result<Option<i64>> {
        use sha2::{Digest, Sha256};
        let text = crate::policy::secret_scan::redact(text);
        let mut tx = self.pool.begin().await?;
        let message_id = sqlx::query(
            "INSERT INTO messages (session_id, participant_id, origin, kind, content, envelope, author, created_at) \
             VALUES (?, NULL, 'system', 'system_notice', ?, NULL, 'user', ?)",
        )
        .bind(session_id)
        .bind(text.as_ref())
        .bind(now_utc())
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        let linked = sqlx::query(
            "INSERT OR IGNORE INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(session_id)
        .bind(participant_id)
        .bind(request_id)
        .bind(session_id)
        .bind(format!("{:x}", Sha256::digest(text.as_bytes())))
        .bind(message_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if linked == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(message_id))
    }

    /// Journal rows after `cursor`, oldest first, for the re-arm scan.
    pub async fn control_events_after(&self, cursor: i64, limit: usize) -> Result<Vec<super::ControlEvent>> {
        Ok(sqlx::query_as(
            "SELECT id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug \
             FROM control_events WHERE id > ? ORDER BY id ASC LIMIT ?",
        )
        .bind(cursor)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn max_control_event_id(&self) -> Result<i64> {
        Ok(sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(id) FROM control_events")
            .fetch_one(&self.pool)
            .await?
            .unwrap_or(0))
    }

    /// The open sessions holding an enabled participant whose snapshot grants
    /// application control — excluded from "every other session".
    pub async fn controller_sessions_open(&self) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(&format!(
            "SELECT DISTINCT p.session_id FROM {CONTROLLER_PARTICIPANTS} ORDER BY p.session_id"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// The same controllers as [`Self::controller_sessions_open`], with the
    /// slug of each enabled participant whose invite-time snapshot grants
    /// application control — the frontend's one read of "which session is a
    /// project's Driver" (Relay slice 1). Ordered by session, then slug.
    pub async fn controller_participants_open(&self) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(&format!(
            "SELECT DISTINCT p.session_id, p.slug FROM {CONTROLLER_PARTICIPANTS} ORDER BY p.session_id, p.slug"
        ))
        .fetch_all(&self.pool)
        .await?)
    }

    /// The participants of ONE open session that hold application control,
    /// by the same snapshot rule as [`Self::controller_participants_open`]:
    /// `(participant_id, slug)`, ordered by slug — whose watches Relay's
    /// radio lists (slice 4).
    pub async fn controller_participants_of(&self, session_id: &str) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as(&format!(
            "SELECT DISTINCT p.id, p.slug FROM {CONTROLLER_PARTICIPANTS} AND p.session_id = ? ORDER BY p.slug"
        ))
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Open, dormant-or-not sessions whose armed watch holds a pending event
    /// of an attention kind whose wake was not delivered — the controllers a
    /// boot respawns so their wake can fire, as it respawns temporary halts
    /// (EYES: a message-level watch must not start sessions at every
    /// relaunch). Reads the kind kept on the watch, so a pending row retention
    /// swept still counts.
    pub async fn sessions_with_pending_attention_watch(&self) -> Result<Vec<String>> {
        Ok(self.sessions_owed_a_boot_start().await?.into_iter().map(|(id, _)| id).collect())
    }

    /// [`Self::sessions_with_pending_attention_watch`] in ONE read, each
    /// session with whether an event watch's attention owes it (`true`: it
    /// starts at boot as it always did) or only conditions' endings
    /// (`false`: it starts rechecked). One read, so the two can never be
    /// told apart by a second query that failed.
    pub async fn sessions_owed_a_boot_start(&self) -> Result<Vec<(String, bool)>> {
        let all: Vec<&str> = ATTENTION_KINDS.iter().chain(CONDITION_KINDS).copied().collect();
        let marks = |n: usize| (0..n).map(|_| "?").collect::<Vec<_>>().join(", ");
        // An answer a default watch took is its holder's to act on, and a line
        // any watch took was written for its session.
        let answer = format!("((w.kinds IS NULL AND w.pending_kind = '{ANSWERED_KIND}') OR w.pending_kind = '{}')", super::FOR_DRIVER_KIND);
        let sql = format!(
            "SELECT w.session_id, MAX(CASE WHEN w.pending_kind IN ({}) OR {answer} THEN 1 ELSE 0 END) FROM control_watches w \
             JOIN sessions s ON s.id = w.session_id \
             WHERE w.wake <> 0 AND w.pending_since IS NOT NULL \
             AND (w.woke_for IS NULL OR w.woke_for <> w.pending_since OR w.wake_delivered_at IS NULL) \
             AND s.closed_at IS NULL AND (w.pending_kind IN ({}) OR {answer}) GROUP BY w.session_id ORDER BY w.session_id",
            marks(ATTENTION_KINDS.len()),
            marks(all.len()),
        );
        let mut query = sqlx::query_as::<_, (String, i64)>(&sql);
        for kind in ATTENTION_KINDS.iter().chain(all.iter()) {
            query = query.bind(*kind);
        }
        Ok(query.fetch_all(&self.pool).await?.into_iter().map(|(id, events)| (id, events != 0)).collect())
    }

    /// Clear the session's halt only if it is still the one observed
    /// (`halt_id`): a wake decided against an older halt must not clear a
    /// newer one (eyes-2, Plan 5c review).
    pub async fn clear_session_halt_if_id(&self, session_id: &str, halt_id: &str) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE sessions SET halt_declared_by = NULL, halt_reason = NULL, halt_declared_at = NULL, \
             halt_wake_at = NULL, halt_id = NULL WHERE id = ? AND halt_id = ?",
        )
        .bind(session_id)
        .bind(halt_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{NewControlEvent, FOR_DRIVER_KIND};

    async fn fixture() -> (Storage, i64) {
        let s = Storage::memory().await.unwrap();
        s.create_session("c", "controller", None).await.unwrap();
        s.ensure_session_roster("c", 2).await.unwrap();
        let pid: i64 = sqlx::query_scalar("SELECT id FROM session_participants WHERE session_id = 'c' AND slug = 'hands'")
            .fetch_one(s.pool())
            .await
            .unwrap();
        (s, pid)
    }

    async fn event(s: &Storage, session: &str, kind: &str) -> i64 {
        s.insert_control_event(&NewControlEvent { session_id: session.into(), kind: kind.into(), ..Default::default() }).await.unwrap()
    }

    #[tokio::test]
    async fn unreadable_receipts_keep_the_gap_but_do_not_strand_a_claim() {
        let (s, pid) = fixture().await;
        let mut claims = Vec::new();
        for name in ["withheld", "stale"] {
            let w = s.upsert_control_watch("c", pid, "hands", name, None, None, true, 0).await.unwrap();
            let pending = event(&s, "t", "health").await;
            assert!(s.arm_control_watch(w.id, pending, "health").await.unwrap());
            assert!(s.claim_control_watch_wake(w.id, pending).await.unwrap());
            claims.push((s.control_watch_by_id(w.id).await.unwrap().unwrap(), pending));
        }
        sqlx::query("DROP TABLE participant_deliveries").execute(s.pool()).await.unwrap();
        for (claim, pending) in claims {
            let id = claim.id;
            let retire = claim.request_id == "stale";
            if retire {
                assert!(!s.retire_stale_wake_claim(id, pending, "2000-01-01").await.unwrap());
                assert!(s.retire_stale_wake_claim(id, pending, "2100-01-01").await.unwrap());
            } else {
                assert!(!s.unclaim_control_watch_wake(id, pending, Some("older")).await.unwrap());
                assert!(s.unclaim_control_watch_wake(id, pending, claim.wake_attempt_at.as_deref()).await.unwrap());
            }
            let after = s.control_watch_by_id(id).await.unwrap().unwrap();
            assert_eq!((after.woke_for, after.wake_attempt_at), (None, None));
            assert_eq!(after.pending_since, (!retire).then_some(pending));
            assert!(claim.woke_at.is_some());
            assert_eq!(after.woke_at, claim.woke_at, "retain the gap on unknown history");
        }
    }

    /// Upsert keeps the cursor on a retry, the one-shot claim fires once per
    /// pending event, and the acknowledgement is monotonic, bounded by the
    /// journal's end and clears the pending marker only when it covers it.
    #[tokio::test]
    async fn a_watch_is_armed_once_claimed_once_and_acknowledged_forward_only() {
        let (s, pid) = fixture().await;
        let e1 = event(&s, "t", "decision_pending").await;
        let w = s.upsert_control_watch("c", pid, "hands", "w1", Some(&["t".to_string()]), None, true, e1).await.unwrap();
        assert_eq!((w.cursor, w.pending_since, w.wake, w.targets.as_deref()), (e1, None, true, Some(&["t".to_string()][..])));
        // A retry with other filters updates them and leaves the cursor.
        let w = s.upsert_control_watch("c", pid, "hands", "w1", None, Some(&["message".to_string()]), false, 999).await.unwrap();
        assert_eq!((w.id, w.cursor, w.targets, w.kinds.as_deref(), w.wake), (w.id, e1, None, Some(&["message".to_string()][..]), false));
        assert_eq!(s.control_watches_for(pid).await.unwrap().len(), 1);
        assert!(s.armed_control_watches().await.unwrap().is_empty(), "wake off");
        let w = s.upsert_control_watch("c", pid, "hands", "w1", None, None, true, 999).await.unwrap();
        assert_eq!(s.armed_control_watches().await.unwrap().len(), 1);
        // Arm: once, and never for an event at or before the cursor.
        assert!(!s.arm_control_watch(w.id, e1, "decision_pending").await.unwrap(), "at the cursor is already acknowledged");
        let e2 = event(&s, "t", "halt_declared").await;
        let e3 = event(&s, "t", "health").await;
        assert!(s.arm_control_watch(w.id, e2, "halt_declared").await.unwrap());
        assert!(!s.arm_control_watch(w.id, e3, "health").await.unwrap(), "an older pending event stays the one");
        assert_eq!(s.control_watch_by_id(w.id).await.unwrap().unwrap().pending_since, Some(e2));
        assert_eq!(s.pending_control_watches_for_session("c").await.unwrap().len(), 1);
        assert!(s.pending_control_watches_for_session("t").await.unwrap().is_empty());
        // Claim: once per pending event.
        assert!(s.claim_control_watch_wake(w.id, e2).await.unwrap());
        assert!(!s.claim_control_watch_wake(w.id, e2).await.unwrap(), "a second trigger does not fire again");
        assert!(!s.claim_control_watch_wake(w.id, e3).await.unwrap(), "not the pending event");
        let w = s.control_watch_by_id(w.id).await.unwrap().unwrap();
        assert_eq!(w.woke_for, Some(e2));
        assert!(w.woke_at.is_some());
        // Ack below the pending event: cursor moves, pending stays.
        let max = s.max_control_event_id().await.unwrap();
        let w = s.ack_control_watch(w.id, e1, max).await.unwrap().unwrap();
        assert_eq!((w.cursor, w.pending_since), (e1, Some(e2)));
        // Ack backwards: no-op on the cursor.
        let w = s.ack_control_watch(w.id, 0, max).await.unwrap().unwrap();
        assert_eq!(w.cursor, e1);
        // Ack covering the pending event clears it; beyond the journal's end is clamped.
        let w = s.ack_control_watch(w.id, 1_000_000, max).await.unwrap().unwrap();
        assert_eq!((w.cursor, w.pending_since), (e3, None));
        // Re-arm after the ack only for a newer event.
        assert!(!s.arm_control_watch(w.id, e3, "health").await.unwrap());
        let e4 = event(&s, "t", "gate_urgent").await;
        assert!(s.arm_control_watch(w.id, e4, "gate_urgent").await.unwrap());
        assert!(s.claim_control_watch_wake(w.id, e4).await.unwrap(), "a new pending event is a new wake");
        assert_eq!(s.control_events_after(e2, 10).await.unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [e3, e4]);
        assert!(s.delete_control_watch(pid, "w1").await.unwrap());
        assert!(!s.delete_control_watch(pid, "w1").await.unwrap());
        assert!(s.control_watch(pid, "w1").await.unwrap().is_none());
    }

    /// Relay's read of the Drivers: the participant's own snapshot decides,
    /// a disabled participant, a closed or an archived session drops out, and
    /// the slugs are named.
    #[tokio::test]
    async fn the_controller_participants_are_read_from_the_snapshot() {
        let (s, pid) = fixture().await;
        assert!(s.controller_participants_open().await.unwrap().is_empty(), "the role is not the test; the snapshot is");
        sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE id = ?").bind(pid).execute(s.pool()).await.unwrap();
        assert_eq!(s.controller_participants_open().await.unwrap(), [("c".to_string(), "hands".to_string())]);
        sqlx::query("UPDATE session_participants SET enabled = 0 WHERE id = ?").bind(pid).execute(s.pool()).await.unwrap();
        assert!(s.controller_participants_open().await.unwrap().is_empty(), "a disabled participant holds nothing");
        sqlx::query("UPDATE session_participants SET enabled = 1 WHERE id = ?").bind(pid).execute(s.pool()).await.unwrap();
        sqlx::query("UPDATE sessions SET archived = 1 WHERE id = 'c'").execute(s.pool()).await.unwrap();
        assert!(s.controller_participants_open().await.unwrap().is_empty(), "an archived session is no Driver");
        sqlx::query("UPDATE sessions SET archived = 0, closed_at = '2026-12-21T00:00:00.000Z' WHERE id = 'c'").execute(s.pool()).await.unwrap();
        assert!(s.controller_participants_open().await.unwrap().is_empty(), "a closed session is no Driver");
    }

    /// The boot query lists a controller session only for a pending event of
    /// an attention kind that has not fired yet; controller sessions are the
    /// ones whose roster holds the grant; the conditional halt clear keys on
    /// the halt id.
    #[tokio::test]
    async fn boot_and_exclusion_queries_read_the_durable_state() {
        let (s, pid) = fixture().await;
        assert!(s.controller_sessions_open().await.unwrap().is_empty());
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE id = ?").bind(pid).execute(s.pool()).await.unwrap();
        assert_eq!(s.controller_sessions_open().await.unwrap(), ["c"]);
        let msg = event(&s, "t", "message").await;
        let w = s.upsert_control_watch("c", pid, "hands", "w1", None, Some(&["message".to_string()]), true, 0).await.unwrap();
        assert!(s.arm_control_watch(w.id, msg, "message").await.unwrap());
        assert!(s.sessions_with_pending_attention_watch().await.unwrap().is_empty(), "a message-level pending event does not start sessions at boot");
        // An answer starts the holder, whose default watch took it; not a
        // controller that only asked to hear of answers.
        for (id, kinds, owed) in [("named", Some(vec![ANSWERED_KIND.to_string()]), false), ("default", None, true)] {
            let w = s.upsert_control_watch("c", pid, "hands", id, None, kinds.as_deref(), true, 0).await.unwrap();
            let answer = event(&s, "t", ANSWERED_KIND).await;
            assert!(s.arm_control_watch(w.id, answer, ANSWERED_KIND).await.unwrap());
            assert_eq!(s.sessions_owed_a_boot_start().await.unwrap(), if owed { vec![("c".to_string(), true)] } else { vec![] }, "{id}");
            assert!(s.delete_control_watch(pid, id).await.unwrap());
        }
        // A line for the Driver starts it whichever watch took it.
        for (id, kinds) in [("named", Some(vec![FOR_DRIVER_KIND.to_string()])), ("default", None)] {
            let w = s.upsert_control_watch("c", pid, "hands", id, None, kinds.as_deref(), true, 0).await.unwrap();
            let line = event(&s, "t", FOR_DRIVER_KIND).await;
            assert!(s.arm_control_watch(w.id, line, FOR_DRIVER_KIND).await.unwrap());
            assert_eq!(s.sessions_owed_a_boot_start().await.unwrap(), [("c".to_string(), true)], "{id}");
            assert!(s.delete_control_watch(pid, id).await.unwrap());
        }
        let w2= s.upsert_control_watch("c", pid, "hands", "w2", None, None, true, 0).await.unwrap();
        let decision = event(&s, "t", "decision_pending").await;
        assert!(s.arm_control_watch(w2.id, decision, "decision_pending").await.unwrap());
        assert_eq!(s.sessions_with_pending_attention_watch().await.unwrap(), ["c"]);
        assert_eq!(s.sessions_owed_a_boot_start().await.unwrap(), [("c".to_string(), true)], "an event watch's attention: started as always");
        assert!(s.claim_control_watch_wake(w2.id, decision).await.unwrap());
        assert_eq!(s.sessions_with_pending_attention_watch().await.unwrap(), ["c"], "a claim is intent, not delivery: a crash here still respawns");
        assert!(s.mark_control_watch_delivered(w2.id, decision).await.unwrap());
        assert!(s.sessions_with_pending_attention_watch().await.unwrap().is_empty(), "delivered");
        assert!(!s.mark_control_watch_delivered(w2.id, decision).await.unwrap(), "once");
        // A pending row retention swept still counts, by the kind kept on the watch.
        sqlx::query("DELETE FROM control_events WHERE id = ?").bind(decision).execute(s.pool()).await.unwrap();
        sqlx::query("UPDATE control_watches SET wake_delivered_at = NULL WHERE id = ?").bind(w2.id).execute(s.pool()).await.unwrap();
        assert_eq!(s.sessions_with_pending_attention_watch().await.unwrap(), ["c"]);
        assert!(s.control_event_by_id(decision).await.unwrap().is_none());
        // Handing a claim back: only an undelivered one, only for its event.
        assert!(s.unclaim_control_watch_wake(w2.id, decision, None).await.unwrap());
        assert_eq!(s.control_watch_by_id(w2.id).await.unwrap().unwrap().woke_for, None);
        assert!(!s.unclaim_control_watch_wake(w2.id, decision, None).await.unwrap());
        // The conditional halt clear.
        let first = s.declare_session_halt_stamped("c", "hands", "one").await.unwrap().unwrap();
        let second = s.declare_session_halt_stamped("c", "hands", "two").await.unwrap().unwrap();
        assert!(!s.clear_session_halt_if_id("c", &first).await.unwrap(), "an older halt's id clears nothing");
        assert!(s.session_halt("c").await.unwrap().is_some());
        assert!(s.clear_session_halt_if_id("c", &second).await.unwrap());
        assert!(s.session_halt("c").await.unwrap().is_none());
        assert!(ATTENTION_KINDS.iter().all(|k| WATCHABLE_KINDS.contains(k)));
    }
}

/// One watch by its owner and id, on the caller's connection.
async fn read_watch_on(conn: &mut sqlx::SqliteConnection, participant_id: i64, request_id: &str) -> Result<Option<ControlWatch>> {
    let row: Option<WatchRow> = sqlx::query_as(&format!("SELECT {COLS} FROM control_watches WHERE participant_id = ? AND request_id = ?"))
        .bind(participant_id)
        .bind(request_id)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(ControlWatch::try_from).transpose()
}

/// A condition watch's registration asked again unchanged: only `wake`
/// follows it. The rows it touched (0: not a retry).
async fn retry_condition_on(conn: &mut sqlx::SqliteConnection, w: &NewConditionWatch<'_>, condition: &str, now: &str) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE control_watches SET wake = ?, updated_at = ? \
         WHERE participant_id = ? AND request_id = ? AND condition = ? AND every_secs = ? AND deadline = ? AND ended IS NULL",
    )
    .bind(w.wake as i64)
    .bind(now)
    .bind(w.participant_id)
    .bind(w.request_id)
    .bind(condition)
    .bind(w.every_secs)
    .bind(w.deadline)
    .execute(&mut *conn)
    .await
    .context("saving a condition watch")?
    .rows_affected())
}
