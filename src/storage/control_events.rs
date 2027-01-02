//! `control_events` — the durable journal a controller reads with
//! `app_control events` (Plan 5c). One row per journaled bridge event, `id`
//! the cursor. The bridge's journal task is the only writer
//! (`signaling::bridge::control_events`); this module is the rows, the
//! forward page, the retention sweep, and the reconciliation queries the task
//! runs at start.

use super::Storage;
use super::application_control::CONTROLLER_PARTICIPANTS;
use crate::storage::time::now_utc;
use anyhow::{Context, Result};
use serde::Serialize;

/// Rows older than this are swept on insert.
pub const CONTROL_EVENT_RETENTION_DAYS: i64 = 7;
const ATTENTION_ORIGIN_PREFIX: &str = "internal.control_attention_origin:";
const MAX_ATTENTION_ORIGINS: i64 = 4096;
const STANDING_ATTENTION: &str = "
    SELECT 'halt_declared' AS kind, id AS session_id, halt_id AS ref_id
    FROM sessions WHERE closed_at IS NULL AND halt_declared_by IS NOT NULL AND halt_id IS NOT NULL
    UNION ALL
    SELECT 'decision_pending', t.session_id, t.choice_id
    FROM session_tray t JOIN sessions s ON s.id = t.session_id
    WHERE s.closed_at IS NULL AND t.status = 'pending'";
/// And rows past this count, oldest first.
pub const CONTROL_EVENT_MAX_ROWS: i64 = 50_000;
/// The most a page returns or scans.
pub const CONTROL_EVENT_PAGE_MAX: usize = 100;
/// The most rows one page goes over in search of its matches.
pub const CONTROL_EVENT_SCAN_MAX: usize = 20_000;

#[derive(Debug, Clone, Serialize, sqlx::FromRow, PartialEq)]
pub struct ControlEvent {
    pub id: i64,
    pub at: String,
    pub session_id: String,
    pub kind: String,
    pub agent: Option<String>,
    pub ref_id: Option<String>,
    pub detail: Option<String>,
    pub source_session: Option<String>,
    pub source_slug: Option<String>,
}

/// An event's own text is shown to this length: the journal keeps that much
/// of most kinds, and a halt's whole reason (`app_control halt` reads it).
pub const EVENT_DETAIL_BYTES: usize = 200;

/// A line a participant wrote for the Driver that directs its session
/// (`tell_driver`). `ref_id` is that Driver's session.
pub const FOR_DRIVER_KIND: &str = "for_driver";
/// The most such a line may have.
pub const FOR_DRIVER_BYTES: usize = 1000;
/// One a minute, and ten in any hour, for a session with all in it.
const FOR_DRIVER_GAP: chrono::Duration = chrono::Duration::seconds(60);
const FOR_DRIVER_AN_HOUR: usize = 10;

/// What became of a line for the Driver.
#[derive(Debug)]
pub enum Told {
    Written(ControlEvent),
    /// The session has said its share; the next is taken from this time on.
    MinuteLimit(String),
    HourLimit(String),
    /// No open session that holds control has instructed this one.
    NoDriver,
}

impl ControlEvent {
    /// The row's text for a list of events: whole but for a halt's.
    pub fn detail_shown(&self) -> Option<&str> {
        let detail = self.detail.as_deref()?;
        let whole = self.kind != "halt_declared" || detail.len() <= EVENT_DETAIL_BYTES;
        Some(if whole { detail } else { &detail[..crate::text::floor_char_boundary(detail, EVENT_DETAIL_BYTES)] })
    }
}

/// What the journal writes; `at` is stamped here.
#[derive(Debug, Clone, Default)]
pub struct NewControlEvent {
    pub session_id: String,
    pub kind: String,
    pub agent: Option<String>,
    pub ref_id: Option<String>,
    pub detail: Option<String>,
    pub source_session: Option<String>,
    pub source_slug: Option<String>,
}

/// A page keeps both endpoint times by id, even across a clock correction.
#[derive(Debug, Serialize)]
pub struct JournalSpan {
    pub count: i64,
    pub first_id: i64,
    pub first_at: String,
    pub last_id: i64,
    pub last_at: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(transparent)]
pub struct JournalMarkers(pub std::collections::BTreeMap<String, JournalSpan>);

impl JournalMarkers {
    pub fn record(&mut self, row: &ControlEvent) {
        self.0.entry(row.kind.clone()).and_modify(|span| {
            span.count += 1;
            span.last_id = row.id;
            span.last_at.clone_from(&row.at);
        }).or_insert_with(|| JournalSpan {
            count: 1, first_id: row.id, first_at: row.at.clone(), last_id: row.id, last_at: row.at.clone(),
        });
    }
}

/// One forward page: the rows that passed the filters among the `scanned`
/// rows gone over after `since_id`; `next_since_id` is the LAST ID GONE OVER
/// (so a page without a match still progresses), or `since_id` when there was
/// none; `more` says rows after it remain; `truncated` says rows between `since_id` and the
/// oldest retained row were swept; `markers` are the journal's own
/// `journal_restart` / `journal_gap` rows among the scanned ones, listed
/// WHATEVER the filters (eyes-2 `5c-1`: a filtered page must not consume the
/// only evidence that events were lost) — a reader must not take the page
/// for the whole story.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ControlEventPage {
    pub events: Vec<ControlEvent>,
    pub scanned: usize,
    pub next_since_id: i64,
    pub more: bool,
    pub truncated: bool,
    pub markers: Vec<ControlEvent>,
}

/// What a row takes in the reader's reply, in bytes; `None`: not the reader's
/// to see, so it takes no place on the page either.
pub type EventCost<'a> = &'a (dyn Fn(&ControlEvent) -> Option<usize> + Send + Sync);

/// The journal's own rows use this in place of a session.
pub const JOURNAL_SESSION: &str = "*";

/// A pending decision or a declared halt the journal may have missed — what
/// the task reconciles at start.
#[derive(Debug, Clone, PartialEq)]
pub struct AttentionRow {
    pub session_id: String,
    pub agent: String,
    pub ref_id: Option<String>,
    pub detail: String,
    pub at: String,
}

/// What [`Storage::insert_control_event_under_receipt`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipted {
    /// The event was already in the journal (a row under its key, or a
    /// receipt that covers it): nothing was written, and this is the id of
    /// the row that holds it.
    Covered(i64),
    /// The row was written (with the receipt, when one was to be moved).
    Inserted(i64),
}

/// What the caller of [`Storage::insert_control_event_under_receipt`] makes
/// of the receipt held (none, or its JSON).
pub enum ReceiptDecision {
    /// It covers the event: this row holds it.
    Covered(i64),
    /// Write the row, and then the receipt this makes of the new row's id
    /// (in the same transaction).
    Insert(Box<dyn FnOnce(i64) -> serde_json::Value + Send>),
}

impl Storage {
    /// Journal `event` unless it is already in the journal, in ONE
    /// transaction: a row under its key (kind, session, `ref_id`) answers
    /// with that row; else the delivery receipt `receipt_key` (an
    /// `app_settings` row of JSON) is read and `decide` says whether it
    /// covers the event or the row is to be written, with the receipt moved
    /// or not. A receipt that cannot be read, or that `decide` refuses,
    /// answers an error with nothing written. Unlike the row, the receipt
    /// outlives the retention sweep.
    pub async fn insert_control_event_under_receipt(
        &self,
        event: &NewControlEvent,
        receipt_key: &str,
        decide: impl FnOnce(Option<&serde_json::Value>) -> Result<ReceiptDecision>,
    ) -> Result<Receipted> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.context("beginning a receipted journal write")?;
        if let Some(ref_id) = event.ref_id.as_deref() {
            let held: Option<i64> = sqlx::query_scalar("SELECT id FROM control_events WHERE kind = ? AND session_id = ? AND ref_id = ? ORDER BY id LIMIT 1")
                .bind(&event.kind)
                .bind(&event.session_id)
                .bind(ref_id)
                .fetch_optional(&mut *tx)
                .await
                .context("looking for the event's row")?;
            if let Some(id) = held {
                return Ok(Receipted::Covered(id));
            }
        }
        let held: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
            .bind(receipt_key)
            .fetch_optional(&mut *tx)
            .await
            .with_context(|| format!("reading the delivery receipt {receipt_key}"))?;
        let held: Option<serde_json::Value> = match held {
            None => None,
            Some(held) => Some(serde_json::from_str(&held).with_context(|| format!("the delivery receipt {receipt_key} is unreadable"))?),
        };
        let mark = match decide(held.as_ref()).with_context(|| format!("the delivery receipt {receipt_key} is refused"))? {
            ReceiptDecision::Covered(id) => return Ok(Receipted::Covered(id)),
            ReceiptDecision::Insert(mark) => mark,
        };
        let id = sqlx::query(
            "INSERT INTO control_events (at, session_id, kind, agent, ref_id, detail, source_session, source_slug) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(now_utc())
        .bind(&event.session_id)
        .bind(&event.kind)
        .bind(&event.agent)
        .bind(&event.ref_id)
        .bind(&event.detail)
        .bind(&event.source_session)
        .bind(&event.source_slug)
        .execute(&mut *tx)
        .await
        .context("journaling a control event")?
        .last_insert_rowid();
        Self::set_setting_on(&mut tx, receipt_key, &mark(id).to_string()).await?;
        tx.commit().await.context("committing a receipted journal write")?;
        Ok(Receipted::Inserted(id))
    }

    pub async fn insert_control_event(&self, event: &NewControlEvent) -> Result<i64> {
        let at = now_utc();
        let res = self.retry_write("control_events", &event.kind, &event.session_id, || {
            sqlx::query(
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
        })
        .await
        .context("journaling a control event")?;
        Ok(res.last_insert_rowid())
    }

    /// Journal a session's line for its Driver, unless it has none or has said
    /// its share. Counted from the rows, so a restart changes nothing. Who the
    /// Driver is, the count and the row are one transaction: two at once are
    /// not both the last allowed, and a Driver that has just taken the session
    /// over is the one the line is for. The row's `ref_id` is set here.
    pub async fn insert_line_for_driver(&self, row: &NewControlEvent, now: chrono::DateTime<chrono::Utc>) -> Result<Told> {
        let stamp = |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let hour = chrono::Duration::hours(1);
        let mut tx = self.fenced_writer().await?;
        let Some(led) = Self::session_drivers_open_on(&mut tx).await?.into_iter().find(|led| led.session_id == row.session_id) else {
            return Ok(Told::NoDriver);
        };
        let said: Vec<String> = sqlx::query_scalar("SELECT at FROM control_events WHERE session_id = ? AND kind = ? AND at > ? ORDER BY id DESC LIMIT ?")
            .bind(&row.session_id)
            .bind(FOR_DRIVER_KIND)
            .bind(stamp(now - hour))
            .bind(FOR_DRIVER_AN_HOUR as i64)
            .fetch_all(&mut *tx)
            .await
            .context("counting the lines this session said to its Driver")?;
        let after = |nth: usize, wait: chrono::Duration| -> Result<Option<chrono::DateTime<chrono::Utc>>> {
            let Some(at) = said.get(nth) else { return Ok(None) };
            Ok(Some(chrono::DateTime::parse_from_rfc3339(at).context("a journal row's time cannot be read")?.with_timezone(&chrono::Utc) + wait))
        };
        let minute_opens = after(0, FOR_DRIVER_GAP)?;
        let hour_opens = after(FOR_DRIVER_AN_HOUR - 1, hour)?;
        // Report the limit that sets the retry time. The hour wins a tie.
        if let Some(at) = minute_opens.max(hour_opens).filter(|at| *at > now) {
            return Ok(if hour_opens == Some(at) { Told::HourLimit(stamp(at)) } else { Told::MinuteLimit(stamp(at)) });
        }
        let written: ControlEvent = sqlx::query_as(
            "INSERT INTO control_events (at, session_id, kind, agent, ref_id, detail) VALUES (?, ?, ?, ?, ?, ?) \
             RETURNING id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug",
        )
        .bind(stamp(now))
        .bind(&row.session_id)
        .bind(FOR_DRIVER_KIND)
        .bind(&row.agent)
        .bind(&led.driver)
        .bind(&row.detail)
        .fetch_one(&mut *tx)
        .await
        .context("journaling a line for the Driver")?;
        tx.commit().await?;
        Ok(Told::Written(written))
    }

    /// The forward page described on [`ControlEventPage`]: up to `limit` rows
    /// that pass `sessions` and `kinds`, for a reader of everything.
    pub async fn control_events_page(
        &self,
        since_id: i64,
        sessions: Option<&[String]>,
        kinds: Option<&[String]>,
        limit: usize,
    ) -> Result<ControlEventPage> {
        self.control_events_page_for(since_id, sessions, kinds, limit, usize::MAX, &|_| Some(0)).await
    }

    /// The same for a reply with `room` bytes for its rows, each at its
    /// `cost`. The page ends at the `limit`-th match (1 to
    /// [`CONTROL_EVENT_PAGE_MAX`]), before the row that no longer fits, after
    /// [`CONTROL_EVENT_SCAN_MAX`] rows or at the journal's end. Every row it
    /// went over is on it or passed no filter; the next one is `more`.
    pub async fn control_events_page_for(
        &self,
        since_id: i64,
        sessions: Option<&[String]>,
        kinds: Option<&[String]>,
        limit: usize,
        room: usize,
        cost: EventCost<'_>,
    ) -> Result<ControlEventPage> {
        self.scan_control_events(since_id, sessions, kinds, limit, (room, cost), None).await
    }

    /// With a summary, implicit markers take neither a match slot nor row
    /// space. Explicit marker kinds use one normal slot and are shown once.
    pub(crate) async fn scan_control_events(
        &self,
        since_id: i64,
        sessions: Option<&[String]>,
        kinds: Option<&[String]>,
        limit: usize,
        (room, cost): (usize, EventCost<'_>),
        mut summary: Option<&mut JournalMarkers>,
    ) -> Result<ControlEventPage> {
        const CHUNK: usize = 1_000;
        let limit = limit.clamp(1, CONTROL_EVENT_PAGE_MAX);
        let mut page = ControlEventPage { events: Vec::new(), scanned: 0, next_since_id: since_id, more: false, truncated: false, markers: Vec::new() };
        let mut used = 0usize;
        // One view of the journal for all the chunks.
        let mut tx = self.pool.begin().await?;
        // A page that needs no search reads its own rows only.
        let mut chunk = limit;
        'journal: while page.scanned < CONTROL_EVENT_SCAN_MAX {
            let asked = chunk.min(CONTROL_EVENT_SCAN_MAX - page.scanned);
            let rows: Vec<ControlEvent> = sqlx::query_as(
                "SELECT id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug \
                 FROM control_events WHERE id > ? ORDER BY id ASC LIMIT ?",
            )
            .bind(page.next_since_id)
            .bind(asked as i64)
            .fetch_all(&mut *tx)
            .await?;
            let end = rows.len() < asked;
            for row in rows {
                let journal = row.session_id == JOURNAL_SESSION;
                let marker = journal && summary.is_none();
                let matched = sessions.is_none_or(|s| s.contains(&row.session_id)) && kinds.is_none_or(|k| k.contains(&row.kind));
                if let Some(markers) = summary.as_deref_mut().filter(|_| journal && !(matched && kinds.is_some())) {
                    markers.record(&row);
                    page.scanned += 1;
                    page.next_since_id = row.id;
                    continue;
                }
                let shown = if marker || matched { cost(&row) } else { None };
                if let Some(bytes) = shown {
                    let bytes = bytes.saturating_mul(usize::from(marker) + usize::from(matched));
                    // The first one is taken whatever it costs: a page always gets further.
                    let first = page.events.is_empty() && page.markers.is_empty();
                    if !first && used.saturating_add(bytes) > room {
                        break 'journal;
                    }
                    used = used.saturating_add(bytes);
                }
                page.scanned += 1;
                page.next_since_id = row.id;
                if shown.is_none() {
                    continue;
                }
                if marker {
                    page.markers.push(row.clone());
                }
                if matched {
                    page.events.push(row);
                    if page.events.len() == limit {
                        break 'journal;
                    }
                }
            }
            if end {
                break;
            }
            chunk = CHUNK;
        }
        page.more = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control_events WHERE id > ?)").bind(page.next_since_id).fetch_one(&mut *tx).await?;
        let oldest: Option<i64> = sqlx::query_scalar("SELECT MIN(id) FROM control_events").fetch_one(&mut *tx).await?;
        page.truncated = oldest.is_some_and(|oldest| since_id.saturating_add(1) < oldest);
        Ok(page)
    }

    /// The newest rows first: at most `limit` rows after `mark`, below
    /// `before_id` when one is given, with whether older ones remain after
    /// `mark` and whether rows after it were swept — what a reader who wants
    /// today first pages back through (Relay's Day and Records).
    pub async fn control_events_back(
        &self,
        mark: i64,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<(Vec<ControlEvent>, bool, bool)> {
        let limit = limit.clamp(1, CONTROL_EVENT_PAGE_MAX);
        let mut rows: Vec<ControlEvent> = sqlx::query_as(
            "SELECT id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug \
             FROM control_events WHERE id > ? AND id < ? ORDER BY id DESC LIMIT ?",
        )
        .bind(mark)
        .bind(before_id.unwrap_or(i64::MAX))
        .bind(limit as i64 + 1)
        .fetch_all(&self.pool)
        .await?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let oldest: Option<i64> = sqlx::query_scalar("SELECT MIN(id) FROM control_events")
            .fetch_one(&self.pool)
            .await?;
        Ok((rows, more, oldest.is_some_and(|oldest| mark.saturating_add(1) < oldest)))
    }

    /// The last journal id at or below `frontier` stamped before `at` (an
    /// RFC 3339 instant in the journal's own format), or 0: the mark a
    /// `since_at` read starts after (`app_control since`, Relay's Day).
    pub async fn control_event_mark_before(&self, at: &str, frontier: i64) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM control_events WHERE id <= ? AND at < ?")
            .bind(frontier)
            .bind(at)
            .fetch_one(&self.pool)
            .await?)
    }

    /// The newest journal row's id and stamp (`None` on an empty journal).
    pub async fn last_control_event(&self) -> Result<Option<(i64, String)>> {
        Ok(sqlx::query_as("SELECT id, at FROM control_events ORDER BY id DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await?)
    }

    /// The last `activity` state the journal holds for a session — so a
    /// repeated state is journaled once across restarts too.
    pub async fn last_journaled_activity(&self, session_id: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT detail FROM control_events WHERE session_id = ? AND kind = 'activity' ORDER BY id DESC LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten())
    }

    /// The retention sweep: rows older than `cutoff` (RFC3339-Z) and rows past
    /// the cap, oldest first. Returns how many went.
    pub async fn purge_control_events(&self, cutoff: &str, max_rows: i64) -> Result<u64> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let origin_keys = format!("{ATTENTION_ORIGIN_PREFIX}*");
        Self::prune_control_attention_origins_on(&mut tx, None).await?;
        sqlx::query(&format!(
            "WITH standing AS ({STANDING_ATTENTION}), known AS (
                 SELECT ?1 || json_array(s.kind, s.session_id, s.ref_id) AS key, MIN(e.id) AS original
                 FROM standing s JOIN control_events e
                   ON e.kind = s.kind AND e.session_id = s.session_id AND e.ref_id = s.ref_id
                 GROUP BY s.kind, s.session_id, s.ref_id
             )
             INSERT OR IGNORE INTO app_settings (key, value)
             SELECT k.key, CAST(k.original AS TEXT) FROM known k
             WHERE NOT EXISTS (SELECT 1 FROM app_settings a WHERE a.key = k.key)
             ORDER BY k.original
             LIMIT MAX(0, ?2 - (SELECT COUNT(*) FROM app_settings WHERE key GLOB ?3))",
        )).bind(ATTENTION_ORIGIN_PREFIX).bind(MAX_ATTENTION_ORIGINS).bind(&origin_keys)
            .execute(&mut *tx).await?;
        let aged = sqlx::query("DELETE FROM control_events WHERE at < ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let over = sqlx::query(
            "DELETE FROM control_events WHERE id <= COALESCE(\
                 (SELECT id FROM control_events ORDER BY id DESC LIMIT 1 OFFSET ?), 0)",
        )
        .bind(max_rows)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        Self::prune_control_attention_origins_on(&mut tx, None).await?;
        tx.commit().await?;
        Ok(aged + over)
    }

    /// Keep exact evidence while the action stands or a re-list is still
    /// readable. The original row alone does not qualify as a re-list.
    pub(super) async fn prune_control_attention_origins_on(
        conn: &mut sqlx::SqliteConnection, session_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query(&format!(
            "WITH standing AS ({STANDING_ATTENTION}),
                  receipts AS (
                      SELECT key, value, CAST(value AS INTEGER) AS original,
                             CASE WHEN json_valid(substr(key, length(?2) + 1))
                                  THEN substr(key, length(?2) + 1) ELSE '[]' END AS identity
                      FROM app_settings WHERE key GLOB ?1
                  ),
                  decoded AS (
                      SELECT key, value, original, json_extract(identity, '$[0]') AS kind,
                             json_extract(identity, '$[1]') AS session_id,
                             json_extract(identity, '$[2]') AS ref_id
                      FROM receipts
                  )
             DELETE FROM app_settings WHERE key IN (
                 SELECT r.key FROM decoded r WHERE (?3 IS NULL OR r.session_id = ?3)
                 AND (r.original <= 0 OR CAST(r.original AS TEXT) <> r.value OR (
                     NOT EXISTS (SELECT 1 FROM standing s
                         WHERE s.session_id = r.session_id AND s.kind = r.kind AND s.ref_id = r.ref_id)
                     AND NOT EXISTS (SELECT 1 FROM control_events e
                         WHERE e.session_id = r.session_id AND e.id > r.original
                           AND e.kind = r.kind AND e.ref_id = r.ref_id)
                 ))
             )",
        )).bind(format!("{ATTENTION_ORIGIN_PREFIX}*")).bind(ATTENTION_ORIGIN_PREFIX).bind(session_id)
            .execute(conn).await?;
        Ok(())
    }

    /// Exact earlier IDs for re-listed attention, not a filter on journal
    /// visibility. An invalid or missing receipt proves nothing.
    pub(crate) async fn control_attention_origins(
        &self, events: &[ControlEvent],
    ) -> Result<std::collections::HashMap<i64, i64>> {
        let identities: Vec<_> = events.iter().filter_map(|event| {
            let reference = event.ref_id.as_deref()?;
            matches!(event.kind.as_str(), "halt_declared" | "decision_pending")
                .then_some((event.id, event.kind.as_str(), event.session_id.as_str(), reference))
        }).collect();
        if identities.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT json_extract(e.value, '$[0]'), a.value FROM json_each(?2) e JOIN app_settings a
               ON a.key = ?1 || json_array(json_extract(e.value, '$[1]'),
                                          json_extract(e.value, '$[2]'),
                                          json_extract(e.value, '$[3]'))",
        ).bind(ATTENTION_ORIGIN_PREFIX).bind(serde_json::to_string(&identities)?).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().filter_map(|(event, receipt)| {
            let original = receipt.parse::<i64>().ok()?;
            (original > 0 && original < event && original.to_string() == receipt).then_some((event, original))
        }).collect())
    }

    /// Whether the journal already holds a row of `kind` for this identity —
    /// a decision's choice id, a halt's declared-at stamp — so reconciliation
    /// and a buffered broadcast never write the same attention state twice.
    pub async fn control_event_exists(&self, kind: &str, session_id: &str, ref_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM control_events WHERE kind = ? AND session_id = ? AND ref_id = ?)",
        )
        .bind(kind)
        .bind(session_id)
        .bind(ref_id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Every pending decision of every open session — what the journal
    /// reconciles at start (deduped by choice id), since a `PendingChoice`
    /// broadcast the previous process never journaled is otherwise lost. No
    /// time cutoff: the newest journal row proves nothing about coverage
    /// (eyes-2 `5c-1`).
    pub async fn pending_decisions_open(&self) -> Result<Vec<AttentionRow>> {
        let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT t.session_id, t.agent, t.choice_id, t.prompt, t.asked_at FROM session_tray t \
             JOIN sessions s ON s.id = t.session_id \
             WHERE t.status = 'pending' AND s.closed_at IS NULL \
             ORDER BY t.id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(session_id, agent, choice_id, prompt, at)| AttentionRow {
                session_id,
                agent,
                ref_id: Some(choice_id),
                detail: prompt,
                at,
            })
            .collect())
    }

    /// Every standing halt of every open session — the other durable
    /// attention state a restart may have lost; `ref_id` is the slot's
    /// `halt_id`, the identity the declaration minted (`None` for a halt
    /// declared by a build before the column existed).
    pub async fn standing_halts_open(&self) -> Result<Vec<AttentionRow>> {
        let rows: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, halt_declared_by, halt_reason, COALESCE(halt_declared_at, ''), halt_id FROM sessions \
             WHERE halt_declared_by IS NOT NULL AND closed_at IS NULL \
             ORDER BY halt_declared_at ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(session_id, agent, reason, at, halt_id)| AttentionRow { session_id, agent, ref_id: halt_id, detail: reason, at })
            .collect())
    }

    /// The journal's row of the halt `halt_id`, or of the session's newest,
    /// among the rows up to `upto`.
    pub async fn halt_event(&self, session_id: &str, halt_id: Option<&str>, upto: i64) -> Result<Option<ControlEvent>> {
        Ok(sqlx::query_as(
            "SELECT id, at, session_id, kind, agent, ref_id, detail, source_session, source_slug FROM control_events \
             WHERE session_id = ? AND kind = 'halt_declared' AND (? IS NULL OR ref_id = ?) AND id <= ? ORDER BY id DESC LIMIT 1",
        )
        .bind(session_id)
        .bind(halt_id)
        .bind(halt_id)
        .bind(upto)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The slot's current `halt_id`, for tests and callers correlating a halt.
    pub async fn session_halt_id(&self, session_id: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT halt_id FROM sessions WHERE id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?
            .flatten())
    }

    /// Whether any enabled participant of an open session holds the
    /// application-control grant in its snapshot — the journal's reason to
    /// exist; without one it journals only its own markers.
    pub async fn any_controller_present(&self) -> Result<bool> {
        Ok(sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM {CONTROLLER_PARTICIPANTS})"))
        .fetch_one(&self.pool)
        .await?)
    }

    /// The controller that caused a delegated message row, and its request
    /// id, if `message_id` is one — a `send`, or a watch wake's notice
    /// (request id `watch:<watch id>:<event id>`).
    pub async fn delegated_message_source(&self, message_id: i64) -> Result<Option<(String, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT d.source_session, p.slug, d.request_id FROM delegated_messages d \
             JOIN session_participants p ON p.id = d.source_participant WHERE d.message_id = ?",
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Origin, kind and participant slug of one message row, for the journal.
    pub async fn message_journal_facts(&self, message_id: i64) -> Result<Option<(String, String, Option<String>)>> {
        Ok(sqlx::query_as(
            "SELECT m.origin, m.kind, p.slug FROM messages m \
             LEFT JOIN session_participants p ON p.id = m.participant_id WHERE m.id = ?",
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(session: &str, kind: &str) -> NewControlEvent {
        NewControlEvent { session_id: session.into(), kind: kind.into(), ..Default::default() }
    }

    /// The page contract: forward by id, the limit counts what passes the
    /// filters, the cursor is the last id gone over, a cursor older than
    /// retention reads as truncated.
    #[tokio::test]
    async fn the_page_scans_forward_and_names_its_cursor_and_gaps() {
        let s = Storage::memory().await.unwrap();
        let mut ids = Vec::new();
        for (session, kind) in [("a", "message"), ("b", "decision_pending"), ("a", "halt_declared"), ("b", "message"), ("a", "message")] {
            ids.push(s.insert_control_event(&ev(session, kind)).await.unwrap());
        }
        assert!(ids.windows(2).all(|w| w[1] > w[0]), "monotonic ids: {ids:?}");
        let page = s.control_events_page(0, None, None, 3).await.unwrap();
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), ids[..3]);
        assert_eq!((page.scanned, page.next_since_id, page.truncated), (3, ids[2], false));
        let page = s.control_events_page(page.next_since_id, None, None, 10).await.unwrap();
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), ids[3..]);
        assert_eq!(page.next_since_id, ids[4]);
        // Filters: returned rows shrink, the scan does not.
        let page = s.control_events_page(0, Some(&["b".to_string()]), None, 10).await.unwrap();
        assert_eq!(page.events.iter().map(|e| e.session_id.as_str()).collect::<Vec<_>>(), ["b", "b"]);
        assert_eq!((page.scanned, page.next_since_id), (5, ids[4]));
        let page = s.control_events_page(0, None, Some(&["decision_pending".to_string()]), 1).await.unwrap();
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), [ids[1]], "the message before it takes no place");
        assert_eq!((page.scanned, page.next_since_id, page.more), (2, ids[1], true), "and is gone over");
        let page = s.control_events_page(ids[1], None, Some(&["decision_pending".to_string()]), 1).await.unwrap();
        assert!(page.events.is_empty());
        assert_eq!((page.next_since_id, page.more), (ids[4], false), "a page without a match still progresses");
        // Past the end: nothing scanned, the cursor stays put.
        let page = s.control_events_page(ids[4], None, None, 10).await.unwrap();
        assert_eq!((page.scanned, page.next_since_id), (0, ids[4]));
        // The largest cursor neither panics nor reads as a gap.
        let page = s.control_events_page(i64::MAX, None, None, 10).await.unwrap();
        assert_eq!((page.scanned, page.next_since_id, page.truncated), (0, i64::MAX, false));
        // Limit is clamped, never zero.
        assert_eq!(s.control_events_page(0, None, None, 0).await.unwrap().scanned, 1);
        assert_eq!(s.control_events_page(0, None, None, 10_000).await.unwrap().scanned, 5);
        // Retention gap: once the first two rows are gone, a cursor before
        // them is told so; a cursor at the oldest row is not.
        s.purge_control_events("2000-01-01T00:00:00.000Z", 3).await.unwrap();
        let page = s.control_events_page(0, None, None, 10).await.unwrap();
        assert!(page.truncated);
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), ids[2..]);
        assert!(!s.control_events_page(ids[2] - 1, None, None, 10).await.unwrap().truncated);
        assert!(!Storage::memory().await.unwrap().control_events_page(0, None, None, 10).await.unwrap().truncated, "an empty journal has no gap");
        // The journal's own markers ride every page whatever the filters.
        let marker = s.insert_control_event(&ev(JOURNAL_SESSION, "journal_gap")).await.unwrap();
        s.insert_control_event(&ev("b", "message")).await.unwrap();
        let page = s.control_events_page(ids[4], Some(&["a".to_string()]), Some(&["decision_pending".to_string()]), 10).await.unwrap();
        assert!(page.events.is_empty());
        assert_eq!(page.markers.iter().map(|m| m.id).collect::<Vec<_>>(), [marker], "{page:?}");
        assert_eq!(s.control_events_page(0, None, None, 100).await.unwrap().markers.len(), 1);
        assert!(s.control_events_page(marker, None, None, 100).await.unwrap().markers.is_empty(), "a marker before the cursor is not re-listed");
    }

    /// Rare matches far apart come on one page, each once; the search is
    /// bounded and goes on from where it stopped; a marker comes with the rows
    /// gone over, not with those behind the page's end.
    #[tokio::test]
    async fn a_filtered_page_goes_on_until_it_is_full() {
        let s = Storage::memory().await.unwrap();
        let mut rare = Vec::new();
        for n in 0..303 {
            let session = if n % 101 == 50 { "b" } else { "a" };
            let id = s.insert_control_event(&ev(session, "message")).await.unwrap();
            if session == "b" {
                rare.push(id);
            }
        }
        let only_b = ["b".to_string()];
        let ids = |page: &ControlEventPage| page.events.iter().map(|e| e.id).collect::<Vec<_>>();
        let page = s.control_events_page(0, Some(&only_b), None, 100).await.unwrap();
        assert_eq!((ids(&page), page.scanned, page.more), (rare.clone(), 303, false));
        let (mut at, mut walked) = (0, Vec::new());
        for _ in 0..3 {
            let page = s.control_events_page(at, Some(&only_b), None, 1).await.unwrap();
            assert_eq!((page.events.len(), page.next_since_id, page.more), (1, page.events[0].id, true));
            at = page.next_since_id;
            walked.extend(ids(&page));
        }
        assert_eq!(walked, rare);
        assert!(s.control_events_page(at, Some(&only_b), None, 1).await.unwrap().events.is_empty());

        // Two matches with a marker between them, and one behind the second.
        let first = s.insert_control_event(&ev("c", "message")).await.unwrap();
        let between = s.insert_control_event(&ev(JOURNAL_SESSION, "journal_gap")).await.unwrap();
        let second = s.insert_control_event(&ev("c", "message")).await.unwrap();
        let behind = s.insert_control_event(&ev(JOURNAL_SESSION, "journal_gap")).await.unwrap();
        let only_c = ["c".to_string()];
        let page = s.control_events_page(0, Some(&only_c), None, 2).await.unwrap();
        assert_eq!((ids(&page), page.markers.iter().map(|m| m.id).collect::<Vec<_>>()), (vec![first, second], vec![between]));
        let page = s.control_events_page(page.next_since_id, Some(&only_c), None, 2).await.unwrap();
        assert_eq!((page.events.len(), page.markers[0].id, page.next_since_id), (0, behind, behind));

        // Twenty thousand rows without a match, and one more.
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20001) INSERT INTO control_events (at, session_id, kind) SELECT '2026-12-27T00:00:00.000Z', 'a', 'message' FROM n")
            .execute(s.pool())
            .await
            .unwrap();
        let page = s.control_events_page(behind, Some(&only_b), None, 1).await.unwrap();
        assert_eq!((page.events.len(), page.scanned, page.next_since_id, page.more), (0, CONTROL_EVENT_SCAN_MAX, behind + 20_000, true));
        let page = s.control_events_page(page.next_since_id, Some(&only_b), None, 1).await.unwrap();
        assert_eq!((page.scanned, page.more), (1, false));
    }

    /// What does not fit the reader's reply is behind the cursor, a marker
    /// that is a match too counts twice, a row that is not the reader's takes
    /// no place, and one row is taken whatever it costs.
    #[tokio::test]
    async fn a_page_ends_before_the_row_that_does_not_fit() {
        let s = Storage::memory().await.unwrap();
        let mut ids = Vec::new();
        for session in ["a", "hidden", "a", JOURNAL_SESSION, "a"] {
            ids.push(s.insert_control_event(&ev(session, "message")).await.unwrap());
        }
        let ten: EventCost<'_> = &|e| (e.session_id != "hidden").then_some(10);
        let read = |since: i64, limit: usize, room: usize| {
            let s = &s;
            async move {
                let page = s.control_events_page_for(since, None, None, limit, room, ten).await.unwrap();
                (page.events.iter().map(|e| e.id).collect::<Vec<_>>(), page.markers.len(), page.scanned, page.next_since_id)
            }
        };
        assert_eq!(read(0, 10, 39).await, (vec![ids[0], ids[2]], 0, 3, ids[2]), "the marker would take 20");
        assert_eq!(read(0, 10, 40).await, (vec![ids[0], ids[2], ids[3]], 1, 4, ids[3]));
        assert_eq!(read(ids[2], 10, 5).await, (vec![ids[3]], 1, 1, ids[3]), "more than the room, and still taken");
        assert_eq!(read(ids[0], 1, 100).await, (vec![ids[2]], 0, 2, ids[2]), "the hidden row took no place");
    }

    /// The sweep by age and by count, the newest-row read, and the last
    /// journaled activity per session.
    #[tokio::test]
    async fn retention_sweeps_by_age_and_count() {
        let s = Storage::memory().await.unwrap();
        for i in 0..6 {
            s.insert_control_event(&NewControlEvent { detail: Some(format!("st{i}")), ..ev("a", "activity") }).await.unwrap();
        }
        assert_eq!(s.last_journaled_activity("a").await.unwrap().as_deref(), Some("st5"));
        assert_eq!(s.last_journaled_activity("b").await.unwrap(), None);
        let (last, at) = s.last_control_event().await.unwrap().unwrap();
        assert!(at.ends_with('Z'));
        assert_eq!(s.purge_control_events("2000-01-01T00:00:00.000Z", 4).await.unwrap(), 2, "two over the cap");
        let page = s.control_events_page(0, None, None, 10).await.unwrap();
        assert_eq!(page.events.len(), 4);
        assert_eq!(page.events.last().unwrap().id, last);
        let future = "2999-01-01T00:00:00.000Z";
        assert_eq!(s.purge_control_events(future, 100).await.unwrap(), 4, "all aged out");
        assert_eq!(s.last_control_event().await.unwrap(), None);
        assert_eq!(Storage::memory().await.unwrap().purge_control_events(future, 10).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn attention_receipts_disappear_when_actions_settle_or_close() {
        let s = Storage::memory().await.unwrap();
        for id in ["halt", "card"] {
            s.create_session(id, id, None).await.unwrap();
        }
        let halt_id = s.declare_session_halt_stamped("halt", "hands", "waiting").await.unwrap().unwrap();
        s.insert_tray_entry("card", "claim", "hands", crate::storage::QuestionKind::Choice,
            "Continue?", Some(&["yes".into(), "no".into()]), None, None).await.unwrap();
        for (kind, id, key) in [("halt_declared", "halt", halt_id.as_str()), ("decision_pending", "card", "claim")] {
            s.insert_control_event(&NewControlEvent {
                kind: kind.into(), session_id: id.into(), ref_id: Some(key.into()), ..Default::default()
            }).await.unwrap();
        }
        s.purge_control_events("2000-01-01", 0).await.unwrap();
        let key = |kind: &str, session: &str, id: &str| format!("{ATTENTION_ORIGIN_PREFIX}{}", serde_json::json!([kind, session, id]));
        let halt_key = key("halt_declared", "halt", &halt_id);
        let card_key = key("decision_pending", "card", "claim");
        assert!(s.get_setting(&halt_key).await.unwrap().is_some());
        assert!(s.get_setting(&card_key).await.unwrap().is_some());
        s.clear_session_halt("halt").await.unwrap();
        s.purge_control_events("2000-01-01", 0).await.unwrap();
        assert!(s.get_setting(&halt_key).await.unwrap().is_none());
        assert!(s.get_setting(&card_key).await.unwrap().is_some());
        s.close_session("card", true).await.unwrap();
        assert!(s.get_setting(&card_key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_sweep_without_standing_state_leaves_rows_and_receipts_intact() {
        let s = Storage::memory().await.unwrap();
        let key = format!("{ATTENTION_ORIGIN_PREFIX}[\"halt_declared\",\"t\",\"fixture\"]");
        s.set_setting(&key, "1").await.unwrap();
        let row = s.insert_control_event(&ev("t", "message")).await.unwrap();
        sqlx::query("ALTER TABLE session_tray RENAME COLUMN status TO fixture_status")
            .execute(s.pool()).await.unwrap();
        assert!(s.purge_control_events("2999-01-01", 0).await.is_err());
        assert!(s.control_event_by_id(row).await.unwrap().is_some());
        assert_eq!(s.get_setting(&key).await.unwrap().as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn a_sweep_removes_an_invalid_origin_key_without_erasing_a_valid_one() {
        let s = Storage::memory().await.unwrap();
        s.create_session("t", "Target", None).await.unwrap();
        let id = s.declare_session_halt_stamped("t", "hands", "Waiting").await.unwrap().unwrap();
        let valid = format!("{ATTENTION_ORIGIN_PREFIX}{}", serde_json::json!(["halt_declared", "t", id]));
        let invalid = format!("{ATTENTION_ORIGIN_PREFIX}[invalid JSON");
        s.set_setting(&valid, "1").await.unwrap();
        s.set_setting(&invalid, "2").await.unwrap();
        s.purge_control_events("2999-01-01", 0).await.unwrap();
        assert_eq!(s.get_setting(&invalid).await.unwrap(), None);
        assert_eq!(s.get_setting(&valid).await.unwrap().as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn supplied_echo_identity_resolves_after_its_journal_row_is_swept() {
        let s = Storage::memory().await.unwrap();
        s.create_session("t", "Target", None).await.unwrap();
        s.declare_session_halt_stamped("t", "hands", "Waiting").await.unwrap();
        let identity = "quote\" backslash\\ café";
        sqlx::query("UPDATE sessions SET halt_id = ? WHERE id = 't'")
            .bind(identity).execute(s.pool()).await.unwrap();
        let row = NewControlEvent { ref_id: Some(identity.into()), ..ev("t", "halt_declared") };
        let original = s.insert_control_event(&row).await.unwrap();
        s.purge_control_events("2999-01-01", 0).await.unwrap();
        let echo_id = s.insert_control_event(&row).await.unwrap();
        let page = s.control_events_after(original, 5).await.unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, echo_id);
        s.purge_control_events("2999-01-01", 0).await.unwrap();
        assert!(s.control_event_by_id(echo_id).await.unwrap().is_none());
        assert_eq!(s.control_attention_origins(&page).await.unwrap().get(&echo_id), Some(&original),
            "the captured row's exact identity must resolve without rereading the journal");
    }

    /// The reconciliation queries: pending decisions and standing halts
    /// declared after a stamp, open sessions only; the controller-presence
    /// and delegated-source lookups.
    #[tokio::test]
    async fn reconciliation_and_presence_queries_read_the_durable_state() {
        let s = Storage::memory().await.unwrap();
        s.create_session("open", "t", None).await.unwrap();
        s.ensure_session_roster("open", 2).await.unwrap();
        s.create_session("closed", "t", None).await.unwrap();
        s.ensure_session_roster("closed", 2).await.unwrap();
        assert!(!s.any_controller_present().await.unwrap());
        let stamp = now_utc();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let yes_no = ["yes".to_string(), "no".to_string()];
        s.insert_tray_entry("open", "q1", "hands", crate::storage::QuestionKind::Choice, "Deploy?", Some(&yes_no), None, None).await.unwrap();
        s.insert_tray_entry("closed", "q2", "hands", crate::storage::QuestionKind::Choice, "Other?", Some(&yes_no), None, None).await.unwrap();
        s.declare_session_halt("open", "eyes", "waiting on CI").await.unwrap();
        s.declare_session_halt("closed", "hands", "gone").await.unwrap();
        sqlx::query("UPDATE sessions SET closed_at = '2026-01-01T00:00:00.000Z' WHERE id = 'closed'").execute(s.pool()).await.unwrap();
        let decisions = s.pending_decisions_open().await.unwrap();
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        assert_eq!((decisions[0].session_id.as_str(), decisions[0].agent.as_str(), decisions[0].ref_id.as_deref(), decisions[0].detail.as_str()), ("open", "hands", Some("q1"), "Deploy?"));
        assert!(decisions[0].at > stamp);
        let halts = s.standing_halts_open().await.unwrap();
        assert_eq!(halts.len(), 1);
        assert_eq!((halts[0].session_id.as_str(), halts[0].agent.as_str(), halts[0].detail.as_str()), ("open", "eyes", "waiting on CI"));
        let halt_id = s.session_halt_id("open").await.unwrap().expect("the declare minted an id");
        assert_eq!(halts[0].ref_id.as_deref(), Some(halt_id.as_str()), "a halt's identity is the id its declaration minted");
        assert!(halts[0].at.ends_with('Z'));
        // Two declarations in the same instant are two identities.
        let a = s.declare_session_halt_stamped("open", "eyes", "one").await.unwrap().unwrap();
        let b = s.declare_session_halt_stamped("open", "eyes", "two").await.unwrap().unwrap();
        assert_ne!(a, b);
        assert_eq!(s.session_halt_id("open").await.unwrap().as_deref(), Some(b.as_str()));
        assert!(s.clear_session_halt("open").await.unwrap());
        assert_eq!(s.session_halt_id("open").await.unwrap(), None, "cleared with the slot");
        // Identity check for the dedupe.
        assert!(!s.control_event_exists("decision_pending", "open", "q1").await.unwrap());
        s.insert_control_event(&NewControlEvent { ref_id: Some("q1".into()), ..ev("open", "decision_pending") }).await.unwrap();
        assert!(s.control_event_exists("decision_pending", "open", "q1").await.unwrap());
        assert!(!s.control_event_exists("decision_pending", "other", "q1").await.unwrap());
        assert!(!s.control_event_exists("halt_declared", "open", "q1").await.unwrap());
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'open' AND slug = 'hands'").execute(s.pool()).await.unwrap();
        assert!(s.any_controller_present().await.unwrap());
        sqlx::query("UPDATE session_participants SET enabled = 0 WHERE session_id = 'open' AND slug = 'hands'").execute(s.pool()).await.unwrap();
        assert!(!s.any_controller_present().await.unwrap(), "a removed controller does not count");
        let m = s.post_to_channel("open", "participant", Some("eyes"), "text", "hello", None).await.unwrap().message_id();
        assert_eq!(s.message_journal_facts(m).await.unwrap(), Some(("participant".into(), "text".into(), Some("eyes".into()))));
        assert_eq!(s.delegated_message_source(m).await.unwrap(), None);
        assert_eq!(s.message_journal_facts(m + 1000).await.unwrap(), None);
    }
}
