//! `app_control since` (Stage B item 3, B3.3): ONE read of what changed in a
//! session — or a native project's pseudo-session `native:<project>` — since
//! a mark, in at most [`SINCE_MAX_BYTES`]. A pure read: no cursor moves.
//!
//! **One frontier.** The journal's newest id `F` is read once, first; every
//! part derived from the journal covers `(mark, F]` and `next_since_id` is
//! `F`, so a row journaled during the read is in the next one, never lost
//! between two. Messages come from the journal's `message` rows (their
//! `ref_id` is the message id), so a message persisted before the mark but
//! journaled after it is in. So with a document: it is listed when a
//! `doc_changed` row in range names it (its `ref_id` is the slug; feedback
//! #278), and also when its own time is the mark's or later, for a row that
//! names none (an older build's) or was lost in a journal gap. Findings use
//! the same union by id, separately for filings and later operations (#279).
//! The journal counts are exact. Open findings reflect current state.
//! What was written in the mark's own millisecond may stand on either side of
//! it, and nothing says which: it is told, so it can be told twice, and is
//! not left out for that (feedback #276).
use super::*;
use crate::storage::{ControlActor, ControlEvent, FOR_DRIVER_KIND};
use anyhow::Context;
use serde_json::{json, Map, Value};

/// The most a `since` result takes, serialized.
pub const SINCE_MAX_BYTES: usize = 4096;
/// The default mark when the caller has no watch on the session: before
/// the session's last this-many journal rows.
const LAST_ROWS: i64 = 100;
const MESSAGES: i64 = 20;
const MESSAGE_BYTES: usize = 120;
const DOCUMENTS: i64 = 10;
const DECISIONS: i64 = 10;
const DECISION_BYTES: usize = 120;
pub(super) const HALT_REASON_BYTES: usize = 200;
/// What a halt's whole text may push out: older messages and documents.
const HALT_PUSHES_BYTES: usize = 2048;
/// Lines for a Driver, and how many bytes of them are shown whole.
const LINES: i64 = 4;
const LINES_BYTES: usize = 1500;
const TASKS: usize = 5;
const LAST_SAID_BYTES: usize = 300;

/// Where a `since` read starts, as asked.
pub(crate) enum SinceFrom {
    Id(i64),
    At(String),
    Default,
}

/// `text` on one line, cut to `bytes` at a character boundary (`…` when cut).
pub(super) fn line(text: &str, bytes: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.len() <= bytes {
        return flat;
    }
    format!("{}…", &flat[..crate::text::floor_char_boundary(&flat, bytes)])
}

/// The first non-empty line of `text`, cut to `bytes`.
fn first_line(text: &str, bytes: usize) -> String {
    line(text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), bytes)
}

/// The task id a native journal row names: its writers say `(task id N, run R)`.
pub(crate) fn native_task_of(detail: &str) -> Option<i64> {
    let rest = &detail[detail.find("(task id ")? + "(task id ".len()..];
    rest[..rest.find(',')?].trim().parse().ok()
}

impl SignalingBridge {
    /// The `since` read, against the journal's newest id now.
    pub(crate) async fn control_since(&self, storage: &Storage, actor: &ControlActor, session_id: &str, from: SinceFrom) -> Result<Value> {
        let frontier: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM control_events").fetch_one(storage.pool()).await?;
        self.since_upto(storage, actor, session_id, from, frontier).await
    }

    /// [`Self::control_since`] up to a frontier read before (a test stands a
    /// row journaled after it, "during the read", there).
    pub(crate) async fn since_upto(&self, storage: &Storage, actor: &ControlActor, session_id: &str, from: SinceFrom, frontier: i64) -> Result<Value> {
        anyhow::ensure!(
            !session_id.starts_with(crate::storage::CONDITION_EVENT_PREFIX),
            "a condition's end is read with events (its owner's alone), not since"
        );
        anyhow::ensure!(
            !session_id.starts_with(crate::core::provider_limits::ACCOUNT_EVENT_PREFIX),
            "an account's rows are read with events, not since"
        );
        let native = session_id.strip_prefix(crate::storage::NATIVE_EVENT_PREFIX);
        if native.is_none() {
            storage.get_session(session_id).await?.context("session does not exist")?;
        }
        let (mark, mark_at, source) = self.since_mark(storage, actor, session_id, from, frontier).await?;
        let oldest: Option<i64> = sqlx::query_scalar("SELECT MIN(id) FROM control_events").fetch_one(storage.pool()).await?;
        let counts: Vec<(String, i64)> = sqlx::query_as(
            "SELECT kind, COUNT(*) FROM control_events WHERE session_id = ? AND id > ? AND id <= ? GROUP BY kind ORDER BY kind",
        )
        .bind(session_id)
        .bind(mark)
        .bind(frontier)
        .fetch_all(storage.pool())
        .await?;
        let markers: Vec<(String, i64, i64, String, i64, String)> = sqlx::query_as(
            "WITH spans AS (SELECT kind, COUNT(*) AS n, MIN(id) AS lo, MAX(id) AS hi \
             FROM control_events WHERE session_id = ? AND id > ? AND id <= ? GROUP BY kind) \
             SELECT spans.kind, n, lo, first.at, hi, last.at FROM spans \
             JOIN control_events first ON first.id = lo JOIN control_events last ON last.id = hi",
        )
        .bind(crate::storage::JOURNAL_SESSION)
        .bind(mark)
        .bind(frontier)
        .fetch_all(storage.pool())
        .await?;
        let mut reply = json!({
            "session_id": session_id,
            "mark": {"since_id": mark, "at": mark_at, "source": source},
            "next_since_id": frontier,
            "truncated": oldest.is_some_and(|oldest| mark.saturating_add(1) < oldest),
            "markers": crate::storage::JournalMarkers(markers.into_iter().map(|(kind, count, first_id, first_at, last_id, last_at)| {
                (kind, crate::storage::JournalSpan { count, first_id, first_at, last_id, last_at })
            }).collect()),
            "events": counts.into_iter().map(|(kind, count)| (kind, json!(count))).collect::<Map<_, _>>(),
        });
        let halt = match native {
            Some(project) => {
                self.since_native(storage, actor, project, mark, frontier, &mut reply).await?;
                None
            }
            None => self.since_session(storage, session_id, mark, mark_at.as_deref(), frontier, &mut reply).await?,
        };
        // A line that is not shown is said to be there: the next read begins
        // behind it.
        reply["cut"] = json!(reply.get("for_driver_more").is_some());
        fit(&mut reply);
        if let Some(halt) = halt {
            halt.widen(&mut reply);
        }
        let bytes = serde_json::to_vec(&reply)?.len();
        anyhow::ensure!(bytes <= SINCE_MAX_BYTES, "the since read came to {bytes} bytes after every list was cut; read events instead");
        Ok(reply)
    }

    /// The mark: `since_id`; else the last journal id before `since_at`; else
    /// the lowest cursor of the caller's event watches covering the session;
    /// else before the session's last [`LAST_ROWS`] journal rows. Returns
    /// `(id, its time, its source)`.
    async fn since_mark(&self, storage: &Storage, actor: &ControlActor, session_id: &str, from: SinceFrom, frontier: i64) -> Result<(i64, Option<String>, String)> {
        let (mark, source, at) = match from {
            SinceFrom::Id(id) => {
                anyhow::ensure!((0..=frontier).contains(&id), "since_id must be 0 to {frontier}, the journal's newest id");
                (id, "since_id".to_string(), None)
            }
            SinceFrom::At(text) => {
                let at = chrono::DateTime::parse_from_rfc3339(&text)
                    .context("since_at must be an RFC 3339 instant such as 2026-12-06T01:30:00Z")?
                    .with_timezone(&chrono::Utc)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let id = storage.control_event_mark_before(&at, frontier).await?;
                (id, "since_at".to_string(), Some(at))
            }
            SinceFrom::Default => {
                // A watch's cursor marks the session only when that watch
                // covers it, by the predicate its matching uses: a wildcard
                // watch skips sessions holding a controller.
                let watches = storage.control_watches_for(actor.participant_id).await?;
                let scope = super::control_watches::WatchScope::read(
                    storage, &watches, storage.controller_sessions_open().await?, Some(&[session_id]),
                ).await?;
                let watch = watches.into_iter().filter(|watch| scope.covers(watch, session_id))
                    .min_by_key(|w| w.cursor);
                match watch {
                    Some(w) => (w.cursor.min(frontier), format!("watch:{}", w.request_id), None),
                    None => {
                        let nth: Option<i64> = sqlx::query_scalar("SELECT id FROM control_events WHERE session_id = ? AND id <= ? ORDER BY id DESC LIMIT 1 OFFSET ?")
                            .bind(session_id)
                            .bind(frontier)
                            .bind(LAST_ROWS - 1)
                            .fetch_optional(storage.pool())
                            .await?;
                        (nth.map_or(0, |id| id - 1), format!("last_{LAST_ROWS}"), None)
                    }
                }
            }
        };
        let at = match at {
            Some(at) => Some(at),
            None => sqlx::query_scalar("SELECT at FROM control_events WHERE id <= ? ORDER BY id DESC LIMIT 1")
                .bind(mark)
                .fetch_optional(storage.pool())
                .await?,
        };
        Ok((mark, at, source))
    }

    async fn since_session(&self, storage: &Storage, session_id: &str, mark: i64, mark_at: Option<&str>, frontier: i64, reply: &mut Value) -> Result<Option<HaltText>> {
        let runtime = self.session_activity.lock().await.get(session_id).and_then(Weak::upgrade);
        reply["activity"] = json!(runtime.as_ref().map(|a| a.current().as_str()));
        reply["paused"] = json!(runtime.as_ref().is_some_and(|a| a.is_paused()));
        // #216 A4: how the Pause stands, when there is one.
        if let Some(reading) = runtime.as_ref().map(|a| a.pause_reading()).filter(|r| r["paused"] == json!(true)) {
            for field in ["pause", "paused_at", "turn_in_flight", "usage_after_pause"] {
                reply[field] = reading[field].clone();
            }
        }
        // #199: a stored Pause says who took it and whether it outlived a
        // relaunch; with no runtime, the row is the Pause.
        if let Some(row) = storage.pause_of(session_id).await? {
            crate::core::pause_record::add_stored_pause(reply, &row, runtime.as_ref().map(|a| a.is_paused()));
        }
        let mut whole = None;
        reply["halt"] = match storage.session_halt_snapshot(session_id).await? {
            None => Value::Null,
            Some(halt) => {
                let mut shown = self.standing_halt(storage, session_id, &halt).await?;
                whole = Some(HaltText::cut_into(&mut shown, "halt", halt.halt_id.as_deref(), &halt.reason));
                shown
            }
        };
        if whole.is_none() {
            // The last one said something too, and nothing else here has it.
            if let Some(row) = storage.halt_event(session_id, None, frontier).await?.filter(|row| row.id > mark) {
                let mut shown = json!({"by": row.agent, "at": row.at});
                whole = Some(HaltText::cut_into(&mut shown, "last_halt", row.ref_id.as_deref(), row.detail.as_deref().unwrap_or("")));
                reply["last_halt"] = shown;
            }
        }
        // What its participants wrote for their Driver, the newest first: whole
        // for as long as the list stays small, then the start of each.
        let lines: Vec<ControlEvent> = sqlx::query_as("SELECT * FROM control_events WHERE session_id = ? AND kind = ? AND id > ? AND id <= ? ORDER BY id DESC LIMIT ?")
            .bind(session_id)
            .bind(FOR_DRIVER_KIND)
            .bind(mark)
            .bind(frontier)
            .bind(LINES)
            .fetch_all(storage.pool())
            .await?;
        if !lines.is_empty() {
            let said: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM control_events WHERE session_id = ? AND kind = ? AND id > ? AND id <= ?")
                .bind(session_id)
                .bind(FOR_DRIVER_KIND)
                .bind(mark)
                .bind(frontier)
                .fetch_one(storage.pool())
                .await?;
            let more = said - lines.len() as i64;
            if more > 0 {
                reply["for_driver_more"] = json!(more);
            }
            let mut whole = LINES_BYTES;
            reply["for_driver"] = json!(lines
                .iter()
                .map(|said| {
                    let text = crate::policy::secret_scan::redact(said.detail.as_deref().unwrap_or(""));
                    let mut shown = json!({"id": said.id, "at": said.at, "by": said.agent, "for": said.ref_id});
                    if text.len() <= whole {
                        whole -= text.len();
                        shown["text"] = json!(text);
                    } else {
                        shown["text"] = json!(line(&text, MESSAGE_BYTES));
                        shown["text_bytes"] = json!(text.len());
                    }
                    shown
                })
                .collect::<Vec<_>>());
        }
        let decisions: Vec<(String, String, String)> =
            sqlx::query_as("SELECT choice_id, kind, prompt FROM session_tray WHERE session_id = ? AND status = 'pending' ORDER BY id DESC LIMIT ?")
                .bind(session_id)
                .bind(DECISIONS)
                .fetch_all(storage.pool())
                .await?;
        reply["decisions"] = json!(decisions
            .into_iter()
            .map(|(id, kind, prompt)| json!({"choice_id": id, "kind": kind, "first_line": first_line(&prompt, DECISION_BYTES)}))
            .collect::<Vec<_>>());
        let messages: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT m.id, m.author, m.created_at, m.content FROM control_events e JOIN messages m ON m.id = CAST(e.ref_id AS INTEGER) \
             WHERE e.session_id = ? AND e.kind = 'message' AND e.id > ? AND e.id <= ? ORDER BY e.id DESC LIMIT ?",
        )
        .bind(session_id)
        .bind(mark)
        .bind(frontier)
        .bind(MESSAGES)
        .fetch_all(storage.pool())
        .await?;
        reply["messages"] = json!(messages
            .into_iter()
            .map(|(id, author, at, text)| json!({"id": id, "author": author, "at": at, "text": line(&text, MESSAGE_BYTES)}))
            .collect::<Vec<_>>());
        // An archived version is a row of the same table: it is neither
        // listed nor counted (`is_archive_slug`, said in SQL).
        let documents: Vec<(String, i64, Option<String>, String, i64)> = sqlx::query_as(
            "WITH named AS (SELECT ref_id AS slug, MAX(id) AS event FROM control_events \
               WHERE session_id = ?1 AND kind = 'doc_changed' AND id > ?3 AND id <= ?4 AND ref_id IS NOT NULL GROUP BY ref_id), \
             told AS (SELECT d.id, n.event, COUNT(*) OVER () AS told FROM session_documents d LEFT JOIN named n ON n.slug = d.slug \
               WHERE d.session_id = ?1 AND (?2 IS NULL OR d.updated_at >= ?2 OR n.event IS NOT NULL) \
               AND NOT (d.slug GLOB '*[0-9]' AND rtrim(d.slug, '0123456789') GLOB '*@') \
               ORDER BY n.event DESC, d.updated_at DESC, d.id DESC LIMIT ?5) \
             SELECT d.slug, length(CAST(d.body AS BLOB)), d.last_writer, d.updated_at, t.told FROM told t JOIN session_documents d ON d.id = t.id \
             ORDER BY t.event DESC, d.updated_at DESC, d.id DESC",
        )
        .bind(session_id)
        .bind(mark_at)
        .bind(mark)
        .bind(frontier)
        .bind(DOCUMENTS)
        .fetch_all(storage.pool())
        .await?;
        let more = documents.first().map_or(0, |d| d.4 - documents.len() as i64);
        reply["documents"] = json!(documents
            .into_iter()
            .map(|(slug, bytes, by, at, _)| json!({"slug": slug, "bytes": bytes, "by": by, "at": at}))
            .collect::<Vec<_>>());
        if more > 0 {
            reply["documents_more"] = json!(more);
        }
        reply["documents_by"] = json!("doc_changed, then updated_at");
        // One filed in the mark's millisecond counts as opened, and as changed
        // too once anything was done to it: its filing may have been told
        // before, and its change must not go untold for that.
        let (opened, changed, open): (i64, i64, i64) = sqlx::query_as(
            "WITH named AS (SELECT ref_id, MAX(detail = 'filed') AS filed, \
               MAX(detail IN ('raised', 'approved', 'fixed', 'rebutted')) AS changed \
               FROM control_events WHERE session_id = ?2 AND kind = 'findings_changed' \
               AND id > ?3 AND id <= ?4 AND ref_id IS NOT NULL GROUP BY ref_id) \
             SELECT COALESCE(SUM(n.filed OR ?1 IS NULL OR created_at >= ?1), 0), \
             COALESCE(SUM(n.changed OR (?1 IS NOT NULL AND created_at <= ?1 AND updated_at >= ?1 \
               AND (updated_at > created_at OR status <> 'open' OR raise_count > 1 OR reviewer_approved <> 0))), 0), \
             COALESCE(SUM(status = 'open'), 0) FROM findings LEFT JOIN named n ON n.ref_id = finding_uid WHERE session_id = ?2",
        )
        .bind(mark_at)
        .bind(session_id)
        .bind(mark)
        .bind(frontier)
        .fetch_one(storage.pool())
        .await?;
        reply["findings"] = json!({"opened": opened, "changed": changed, "open": open});
        let epoch = storage.phase_epoch(session_id).await?;
        let fingerprint = storage.phase_artifact_fingerprint(session_id).await?;
        let votes: Vec<(String, String)> = sqlx::query_as(
            "SELECT p.slug, v.target_phase FROM phase_votes v JOIN session_participants p ON p.id = v.participant_id \
             WHERE v.session_id = ? AND v.phase_epoch = ? AND v.artifact_fingerprint = ? AND v.retracted_at IS NULL ORDER BY v.created_at",
        )
        .bind(session_id)
        .bind(epoch)
        .bind(&fingerprint)
        .fetch_all(storage.pool())
        .await?;
        reply["phase"] = json!({
            "current": storage.persisted_ipav_phase(session_id).await?,
            "votes": votes.into_iter().map(|(agent, target)| json!({"agent": agent, "target": target})).collect::<Vec<_>>(),
        });
        Ok(whole)
    }

    /// A native project: the tasks its journal rows since the mark name
    /// (newest first, at most [`TASKS`]), each as the planner's own
    /// `task_read` shows it, read-only.
    async fn since_native(&self, storage: &Storage, actor: &ControlActor, project: &str, mark: i64, frontier: i64, reply: &mut Value) -> Result<()> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT detail FROM control_events WHERE session_id = ? AND id > ? AND id <= ? AND detail IS NOT NULL ORDER BY id DESC",
        )
        .bind(crate::storage::native_event_session(project))
        .bind(mark)
        .bind(frontier)
        .fetch_all(storage.pool())
        .await?;
        let mut named: Vec<i64> = Vec::new();
        for (detail,) in rows {
            if let Some(task) = native_task_of(&detail).filter(|t| !named.contains(t)) {
                named.push(task);
                if named.len() == TASKS {
                    break;
                }
            }
        }
        if named.is_empty() {
            reply["tasks"] = json!([]);
            return Ok(());
        }
        if let Err(e) = self.native_owner() {
            reply["tasks"] = Value::Null;
            reply["tasks_unavailable"] = json!(line(&e.to_string(), 200));
            return Ok(());
        }
        let mut tasks = Vec::new();
        for task in named {
            tasks.push(match self.native_task_for_since(actor, project, task).await {
                Err(e) => json!({"task": task, "error": line(&format!("{e:#}"), 200)}),
                Ok(read) if read["did"] != json!(true) => json!({"task": task, "error": line(&read["answer"].to_string(), 200)}),
                Ok(read) => {
                    let (answer, run) = (&read["answer"], &read["answer"]["run"]);
                    let mut shown = json!({"task": task, "status": answer["status"]});
                    if run.is_object() {
                        shown["run"] = run["run"].clone();
                        shown["sight"] = run["sight"].clone();
                        if let Some(said) = run["last_said"].as_str() {
                            shown["last_said"] = json!(line(said, LAST_SAID_BYTES));
                        }
                        let report = &run["report"];
                        if report.is_object() {
                            shown["report"] = json!({"state": report["state"], "revision": report["revision"], "bytes": report["bytes"]});
                        }
                        shown["messages_waiting"] = json!(run["messages_waiting"].as_i64().unwrap_or(0));
                    }
                    shown
                }
            });
        }
        reply["tasks"] = json!(tasks);
        Ok(())
    }
}

/// A halt's whole text, whose short form stands in the reply under `field`.
struct HaltText {
    field: &'static str,
    halt_id: Option<String>,
    text: String,
}

impl HaltText {
    /// Put the short form into `shown`, and keep the whole.
    fn cut_into(shown: &mut Value, field: &'static str, halt_id: Option<&str>, reason: &str) -> Self {
        let text = crate::policy::secret_scan::redact(reason).trim().to_string();
        shown["reason"] = json!(line(&text, HALT_REASON_BYTES));
        Self { field, halt_id: halt_id.map(str::to_string), text }
    }

    /// The whole text in place of the short form, over older messages and
    /// documents up to [`HALT_PUSHES_BYTES`] and never over a decision. One
    /// that still does not fit takes the room there is, with its length and
    /// the id that `halt` reads it whole by.
    fn widen(self, reply: &mut Value) {
        if self.text.len() <= HALT_REASON_BYTES {
            return;
        }
        let size = |value: &Value| serde_json::to_vec(value).map_or(usize::MAX, |b| b.len());
        let short = reply[self.field].clone();
        let mut pushed = 0;
        loop {
            reply[self.field] = short.clone();
            reply[self.field]["reason"] = json!(self.text);
            if size(reply) <= SINCE_MAX_BYTES {
                return;
            }
            reply[self.field] = short.clone();
            let oldest = ["messages", "documents"].into_iter().find(|list| reply[*list].as_array().is_some_and(|items| !items.is_empty()));
            let Some(item) = oldest.filter(|_| pushed < HALT_PUSHES_BYTES).and_then(|list| drop_last(reply, list)) else { break };
            pushed += size(&item) + 1;
            reply["cut"] = json!(true);
        }
        reply[self.field]["reason"] = json!("");
        reply[self.field]["reason_bytes"] = json!(self.text.len());
        reply[self.field]["halt_id"] = json!(self.halt_id);
        let room = SINCE_MAX_BYTES.saturating_sub(size(reply));
        match longest(&self.text, room, |text| size(&json!(text)) - 2) {
            Some(text) => reply[self.field]["reason"] = json!(text),
            None => {
                // The short form, and that it is one, unless even that is too much.
                reply[self.field]["reason"] = short["reason"].clone();
                if size(reply) > SINCE_MAX_BYTES {
                    reply[self.field] = short;
                }
            }
        }
    }
}

/// `text` cut so that `cost` of it is at most `room`; `None` when that leaves
/// less than the short form shows.
pub(super) fn longest(text: &str, room: usize, cost: impl Fn(&str) -> usize) -> Option<String> {
    let mut bytes = room.min(text.len());
    loop {
        if bytes < HALT_REASON_BYTES {
            return None;
        }
        let cut = super::control_halt::cut_to(text, bytes);
        let over = cost(&cut).saturating_sub(room);
        if over == 0 {
            return Some(cut);
        }
        bytes = bytes.saturating_sub(over.max(1));
    }
}

/// Take a list's last entry off. A document or a line for the Driver taken off
/// is counted with those left out before.
fn drop_last(reply: &mut Value, list: &str) -> Option<Value> {
    let item = reply.get_mut(list)?.as_array_mut()?.pop()?;
    let counted = match list {
        "documents" => Some("documents_more"),
        "for_driver" => Some("for_driver_more"),
        _ => None,
    };
    if let Some(more) = counted {
        reply[more] = json!(reply[more].as_i64().unwrap_or(0) + 1);
    }
    Some(item)
}

/// Shrink the lists, oldest entries first, until the result fits:
/// messages, documents, the lines for a Driver, decisions, then the tasks'
/// `last_said` and the tasks themselves. `cut` says something was left out.
fn fit(reply: &mut Value) {
    let size = |reply: &Value| serde_json::to_vec(reply).map_or(usize::MAX, |b| b.len());
    while size(reply) > SINCE_MAX_BYTES {
        reply["cut"] = json!(true);
        let mut shrunk = false;
        for list in ["messages", "documents", "for_driver", "decisions"] {
            if drop_last(reply, list).is_some() {
                shrunk = true;
                break;
            }
        }
        if !shrunk {
            if let Some(tasks) = reply.get_mut("tasks").and_then(Value::as_array_mut) {
                match tasks.iter_mut().rev().find(|t| t.get("last_said").is_some()) {
                    Some(task) => {
                        task.as_object_mut().map(|t| t.remove("last_said"));
                        shrunk = true;
                    }
                    None => shrunk = tasks.pop().is_some(),
                }
            }
        }
        if !shrunk {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::control_conditions::tests::rig;
    use super::*;
    use crate::storage::NewControlEvent;

    async fn since(r: &super::super::control_conditions::tests::Rig, session: &str, from: SinceFrom) -> Value {
        r.bridge.control_since(&r.storage, &r.actor, session, from).await.unwrap()
    }

    async fn journal(r: &super::super::control_conditions::tests::Rig, session: &str, kind: &str, ref_id: Option<String>) -> i64 {
        r.storage
            .insert_control_event(&NewControlEvent { session_id: session.into(), kind: kind.into(), ref_id, ..Default::default() })
            .await
            .unwrap()
    }

    async fn message(r: &super::super::control_conditions::tests::Rig, session: &str, author: &str, text: &str) -> i64 {
        sqlx::query("INSERT INTO messages (session_id, participant_id, origin, kind, content, author, created_at) VALUES (?, NULL, 'participant', 'text', ?, ?, ?)")
            .bind(session)
            .bind(text)
            .bind(author)
            .bind(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .execute(r.storage.pool())
            .await
            .unwrap()
            .last_insert_rowid()
    }

    /// The classic digest: the mark (default, id, instant), counts by kind,
    /// the halt with its hold, pending decisions, messages (newest first,
    /// one line each), documents by whom, findings, the phase; and
    /// `next_since_id` the frontier.
    #[tokio::test]
    async fn the_classic_digest_reads_what_changed_since_the_mark() {
        let r = rig().await;
        // Nothing journaled: the default mark is 0, from the last 100.
        let empty = since(&r, "t", SinceFrom::Default).await;
        assert_eq!((empty["mark"]["since_id"].clone(), empty["mark"]["source"].clone(), empty["next_since_id"].clone()), (json!(0), json!("last_100"), json!(0)));
        let before = journal(&r, "t", "activity", None).await;
        let m1 = message(&r, "t", "eyes", "First finding\nsecond line").await;
        journal(&r, "t", "message", Some(m1.to_string())).await;
        let m2 = message(&r, "t", "user", "Go").await;
        journal(&r, "t", "message", Some(m2.to_string())).await;
        r.storage.insert_tray_entry("t", "q1", "hands", crate::storage::QuestionKind::Choice, "Deploy now?\nmore", Some(&["yes".to_string(), "no".to_string()]), None, None).await.unwrap();
        journal(&r, "t", "decision_pending", Some("q1".into())).await;
        r.storage.write_session_document("t", "plan", "body!", Some("plan"), Some("hands")).await.unwrap();
        journal(&r, "t", "doc_changed", None).await;
        r.storage.declare_session_halt("t", "hands", "waiting on\nthe user").await.unwrap();
        let read = since(&r, "t", SinceFrom::Id(before)).await;
        assert_eq!(read["mark"], json!({"since_id": before, "at": read["mark"]["at"], "source": "since_id"}));
        assert_eq!(read["events"], json!({"decision_pending": 1, "doc_changed": 1, "message": 2}));
        assert_eq!(read["messages"].as_array().unwrap().iter().map(|m| (m["author"].clone(), m["text"].clone())).collect::<Vec<_>>(), [
            (json!("user"), json!("Go")),
            (json!("eyes"), json!("First finding second line")),
        ]);
        assert_eq!(read["decisions"], json!([{"choice_id": "q1", "kind": "choice", "first_line": "Deploy now?"}]));
        assert_eq!((read["documents"][0]["slug"].clone(), read["documents"][0]["bytes"].clone(), read["documents"][0]["by"].clone()), (json!("plan"), json!(5), json!("hands")));
        assert_eq!((read["halt"]["by"].clone(), read["halt"]["reason"].clone()), (json!("hands"), json!("waiting on the user")));
        assert_eq!(read["next_since_id"], json!(r.storage.last_control_event().await.unwrap().unwrap().0));
        assert_eq!((read["truncated"].clone(), read["cut"].clone()), (json!(false), json!(false)));
        // From the frontier: nothing new.
        let again = since(&r, "t", SinceFrom::Id(read["next_since_id"].as_i64().unwrap())).await;
        assert_eq!((again["events"].clone(), again["messages"].clone()), (json!({}), json!([])));
        // An instant: the last journal id before it.
        let at = r.storage.control_event_by_id(before + 1).await.unwrap().unwrap().at;
        sqlx::query("UPDATE control_events SET at = '2000-01-01T00:00:00.000Z' WHERE id <= ?").bind(before).execute(r.storage.pool()).await.unwrap();
        let by_time = since(&r, "t", SinceFrom::At("2001-01-01T00:00:00Z".into())).await;
        assert_eq!((by_time["mark"]["since_id"].clone(), by_time["mark"]["source"].clone()), (json!(before), json!("since_at")));
        assert!(at.as_str() > "2001", "{at}");
        // A watch of the caller's on the session: its cursor is the default mark.
        let w = r.bridge.control_watch_upsert(&r.storage, &r.actor, "w", Some(vec!["t".into()]), None, false).await.unwrap();
        journal(&r, "t", "activity", None).await;
        let by_watch = since(&r, "t", SinceFrom::Default).await;
        assert_eq!((by_watch["mark"]["since_id"].clone(), by_watch["mark"]["source"].clone()), (json!(w.cursor), json!("watch:w")));
        assert_eq!(by_watch["events"], json!({"activity": 1}), "what came after its cursor");
        // A held halt says what holds it.
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "w", Some(vec!["t".into()]), None, true).await.unwrap();
        let held = r.bridge.halt_for_watch("c", "hands", "CI".into(), "w", None).await;
        assert!(held.is_ok(), "{held:?}");
        assert_eq!(since(&r, "c", SinceFrom::Id(0)).await["halt"]["held_for"], json!("w"));
        // Refusals.
        assert!(r.bridge.control_since(&r.storage, &r.actor, "nope", SinceFrom::Default).await.unwrap_err().to_string().contains("does not exist"));
        assert!(r.bridge.control_since(&r.storage, &r.actor, "t", SinceFrom::Id(1 << 40)).await.unwrap_err().to_string().contains("since_id must be"));
        assert!(r.bridge.control_since(&r.storage, &r.actor, "condition:x", SinceFrom::Default).await.unwrap_err().to_string().contains("read with events"));
    }

    #[tokio::test]
    async fn late_finding_events_count_each_finding_once_per_operation_group() {
        use crate::storage::{FindingSeverity, FindingStatus};
        let r = rig().await;
        let mut events = r.bridge.subscribe();
        let uid = r.bridge.eyes_flag("t".into(), "eyes".into(), FindingSeverity::Advisory, "private detail".into(), None).await.unwrap();
        for _ in 0..2 {
            r.bridge.disposition_finding("t".into(), uid.clone(), FindingStatus::Fixed, "done".into(), "hands".into()).await.unwrap();
        }
        r.bridge.approve_finding("t".into(), uid.clone()).await.unwrap();
        // All writes predate the mark. Their broadcasts reach the journal later.
        sqlx::query("UPDATE findings SET created_at = '2000-01-01', updated_at = '2000-01-02' WHERE finding_uid = ?")
            .bind(&uid).execute(r.storage.pool()).await.unwrap();
        let mark = journal(&r, "t", "activity", None).await;
        let log = r.bridge.control_event_journal_for_tests();
        while let Ok(event) = events.try_recv() {
            if matches!(event, SignalingEvent::FindingsChanged { .. }) {
                log.record(&event).await;
            }
        }
        let rows = r.storage.control_events_after(mark, 10).await.unwrap();
        assert_eq!(rows.iter().map(|e| e.detail.as_deref()).collect::<Vec<_>>(),
                   [Some("filed"), Some("fixed"), Some("approved")], "no event for a no-op");
        assert!(rows.iter().all(|e| e.ref_id.as_deref() == Some(uid.as_str())));
        let first = r.bridge.since_upto(&r.storage, &r.actor, "t", SinceFrom::Id(mark), rows[0].id).await.unwrap();
        assert_eq!(first["findings"], json!({"opened":1,"changed":0,"open":0}));
        for op in ["raised", "raised"] {
            r.storage.insert_control_event(&NewControlEvent {
                session_id: "t".into(), kind: "findings_changed".into(), ref_id: Some(uid.clone()),
                detail: Some(op.into()), ..Default::default()
            }).await.unwrap();
        }
        let all = since(&r, "t", SinceFrom::Id(mark)).await;
        assert_eq!(all["events"]["findings_changed"], 5);
        assert_eq!(all["findings"], json!({"opened":1,"changed":1,"open":0}));
        let later = since(&r, "t", SinceFrom::Id(rows[2].id)).await;
        assert_eq!(later["findings"], json!({"opened":0,"changed":1,"open":0}));
    }

    /// Feedback #276: what was written in the mark's own millisecond is told.
    /// A document is listed; a finding filed in it counts as opened, and as
    /// changed only when something was done to it. A millisecond before the
    /// mark, neither is told.
    #[tokio::test]
    async fn what_shares_the_marks_millisecond_is_told() {
        use crate::storage::{FindingSeverity, FindingStatus};
        const BEFORE: &str = "2026-01-02T03:04:05.677Z";
        const TIE: &str = "2026-01-02T03:04:05.678Z";
        const AFTER: &str = "2026-01-02T03:04:05.679Z";
        let r = rig().await;
        let mark = journal(&r, "t", "activity", None).await;
        sqlx::query("UPDATE control_events SET at = ? WHERE id = ?").bind(TIE).bind(mark).execute(r.storage.pool()).await.unwrap();
        for (slug, at) in [("before", BEFORE), ("tie", TIE), ("after", AFTER)] {
            r.storage.upsert_session_document("t", slug, "b", None).await.unwrap();
            sqlx::query("UPDATE session_documents SET updated_at = ? WHERE session_id = 't' AND slug = ?").bind(at).bind(slug).execute(r.storage.pool()).await.unwrap();
        }
        let read = since(&r, "t", SinceFrom::Id(mark)).await;
        assert_eq!(slugs(&read), ["after", "tie"]);
        // The same for an instant.
        assert_eq!(slugs(&since(&r, "t", SinceFrom::At(TIE.into())).await), ["after", "tie"]);

        // Each finding alone: when it was filed, when last touched, whether
        // it was settled, and what it adds to (opened, changed).
        for (created, updated, settled, told) in [
            (BEFORE, BEFORE, true, (0, 0)),
            (BEFORE, TIE, true, (0, 1)),
            (BEFORE, AFTER, true, (0, 1)),
            (TIE, TIE, false, (1, 0)),
            (TIE, TIE, true, (1, 1)),
            (TIE, AFTER, true, (1, 1)),
            (AFTER, AFTER, false, (1, 0)),
            (AFTER, AFTER, true, (1, 0)),
        ] {
            r.storage.insert_finding("t", "f", "eyes", FindingSeverity::Advisory, "a nit", None).await.unwrap();
            if settled {
                r.storage.disposition_finding("t", "f", FindingStatus::Fixed, Some("done"), "hands").await.unwrap();
            }
            sqlx::query("UPDATE findings SET created_at = ?, updated_at = ? WHERE finding_uid = 'f'").bind(created).bind(updated).execute(r.storage.pool()).await.unwrap();
            let read = since(&r, "t", SinceFrom::Id(mark)).await;
            assert_eq!(read["findings"], json!({"opened": told.0, "changed": told.1, "open": i64::from(!settled)}), "filed {created}, touched {updated}, settled: {settled}");
            sqlx::query("DELETE FROM findings").execute(r.storage.pool()).await.unwrap();
        }
        // In the mark's millisecond the other two marks of a change count too.
        for change in ["raise_count = 2", "reviewer_approved = 1"] {
            r.storage.insert_finding("t", "f", "eyes", FindingSeverity::Advisory, "a nit", None).await.unwrap();
            sqlx::query(&format!("UPDATE findings SET created_at = ?1, updated_at = ?1, {change}")).bind(TIE).execute(r.storage.pool()).await.unwrap();
            let read = since(&r, "t", SinceFrom::Id(mark)).await;
            assert_eq!(read["findings"], json!({"opened": 1, "changed": 1, "open": 1}), "{change}");
            sqlx::query("DELETE FROM findings").execute(r.storage.pool()).await.unwrap();
        }
    }

    fn slugs(read: &Value) -> Vec<String> {
        read["documents"].as_array().unwrap().iter().map(|d| d["slug"].as_str().unwrap().to_string()).collect()
    }

    /// Feedback #278: a document saved before the mark, its row journaled
    /// after it, is listed. The row that names it decides, and one after the
    /// frontier is the next read's.
    #[tokio::test]
    async fn a_document_saved_before_the_mark_and_journaled_after_it_is_told() {
        let r = rig().await;
        for (slug, at) in [("late", "2026-01-02T03:04:05.677Z"), ("told before", "2026-01-02T03:04:05.676Z"), ("by its time", "2026-01-02T03:04:05.679Z")] {
            r.storage.upsert_session_document("t", slug, "b", None).await.unwrap();
            sqlx::query("UPDATE session_documents SET updated_at = ? WHERE slug = ?").bind(at).bind(slug).execute(r.storage.pool()).await.unwrap();
        }
        journal(&r, "t", "doc_changed", Some("told before".into())).await;
        let mark = journal(&r, "t", "activity", None).await;
        sqlx::query("UPDATE control_events SET at = '2026-01-02T03:04:05.678Z' WHERE id = ?").bind(mark).execute(r.storage.pool()).await.unwrap();
        assert_eq!(slugs(&since(&r, "t", SinceFrom::Id(mark)).await), ["by its time"], "no row names it yet");
        let row = journal(&r, "t", "doc_changed", Some("late".into())).await;
        // A document that is gone, one of another session, and a kind that names no document.
        journal(&r, "t", "doc_changed", Some("deleted".into())).await;
        journal(&r, "c", "doc_changed", Some("told before".into())).await;
        journal(&r, "t", "activity", Some("told before".into())).await;
        let read = since(&r, "t", SinceFrom::Id(mark)).await;
        assert_eq!(slugs(&read), ["late", "by its time"], "a named one comes first");
        assert_eq!(read["documents_by"], json!("doc_changed, then updated_at"));
        assert!(read.get("documents_more").is_none(), "{read}");
        let upto = r.bridge.since_upto(&r.storage, &r.actor, "t", SinceFrom::Id(mark), row - 1).await.unwrap();
        assert_eq!(slugs(&upto), ["by its time"]);
    }

    /// Ten documents are listed, the one the newest row names first, and the
    /// rest is a number. An archived version is neither listed nor counted.
    #[tokio::test]
    async fn the_documents_left_out_are_counted_and_an_archived_version_is_none() {
        let r = rig().await;
        let mark = journal(&r, "t", "activity", None).await;
        for n in 0..10 {
            r.storage.upsert_session_document("t", &format!("doc-{n}"), "b", None).await.unwrap();
        }
        for n in 0..45 {
            r.bridge.session_doc_write("t", "apply", &format!("version {n}"), Some("apply"), false).await.unwrap();
        }
        let archived: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_documents WHERE slug LIKE 'apply@%'").fetch_one(r.storage.pool()).await.unwrap();
        assert_eq!(archived, 44);
        journal(&r, "t", "doc_changed", Some("doc-0".into())).await;
        journal(&r, "t", "doc_changed", Some("doc-3".into())).await;
        let read = since(&r, "t", SinceFrom::Id(mark)).await;
        let listed = slugs(&read);
        assert_eq!((listed.len(), &listed[0], &listed[1], &read["documents_more"]), (10, &"doc-3".to_string(), &"doc-0".to_string(), &json!(1)), "{read}");
        assert!(listed.contains(&"apply".to_string()), "{listed:?}");

        // The query leaves out what `is_archive_slug` names, and no more.
        sqlx::query("DELETE FROM session_documents").execute(r.storage.pool()).await.unwrap();
        let names = ["a@3", "a@1@2", "@3", "a@", "a@b3", "a@3x", "3", "a3"];
        for slug in names {
            r.storage.upsert_session_document("t", slug, "b", None).await.unwrap();
        }
        let mut listed = slugs(&since(&r, "t", SinceFrom::Id(mark)).await);
        let mut kept: Vec<_> = names.iter().filter(|s| !super::super::session_docs::is_archive_slug(s)).map(|s| s.to_string()).collect();
        listed.sort();
        kept.sort();
        assert_eq!((listed, kept.len()), (kept, 5));
    }

    /// The frontier: a message persisted before the mark but journaled after
    /// it is in; rows of one clock tick split by id; a row journaled after
    /// the frontier (during the read) is in the next read, not this one.
    #[tokio::test]
    async fn one_frontier_bounds_every_part_and_the_next_read_has_the_rest() {
        let r = rig().await;
        let early = message(&r, "t", "eyes", "persisted early").await;
        let mark = journal(&r, "t", "activity", None).await;
        let delayed = journal(&r, "t", "message", Some(early.to_string())).await;
        let tick = r.storage.control_event_by_id(delayed).await.unwrap().unwrap().at;
        let same = journal(&r, "t", "activity", None).await;
        sqlx::query("UPDATE control_events SET at = ? WHERE id IN (?, ?)").bind(&tick).bind(mark).bind(same).execute(r.storage.pool()).await.unwrap();
        let frontier = same;
        let late = message(&r, "t", "eyes", "journaled during the read").await;
        journal(&r, "t", "message", Some(late.to_string())).await;
        let read = r.bridge.since_upto(&r.storage, &r.actor, "t", SinceFrom::Id(mark), frontier).await.unwrap();
        assert_eq!(read["events"], json!({"activity": 1, "message": 1}), "by id, not by time: the row of the mark's own tick after it counts");
        assert_eq!(read["messages"].as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect::<Vec<_>>(), [early], "the delayed journal write is in");
        assert_eq!(read["next_since_id"], json!(frontier));
        let next = since(&r, "t", SinceFrom::Id(frontier)).await;
        assert_eq!(next["messages"].as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect::<Vec<_>>(), [late], "the next read has it");
    }

    /// The last halt is the last one of the range: one journaled during the
    /// read is in the next, and hides none.
    #[tokio::test]
    async fn a_halt_journaled_during_the_read_hides_no_earlier_one() {
        let r = rig().await;
        let halted = |id: &str| NewControlEvent { session_id: "t".into(), kind: "halt_declared".into(), agent: Some("hands".into()), ref_id: Some(id.into()), detail: Some(format!("{id} is READY")), ..Default::default() };
        let mark = journal(&r, "t", "activity", None).await;
        let frontier = r.storage.insert_control_event(&halted("first")).await.unwrap();
        r.storage.insert_control_event(&halted("second")).await.unwrap();
        let read = r.bridge.since_upto(&r.storage, &r.actor, "t", SinceFrom::Id(mark), frontier).await.unwrap();
        assert_eq!(read["last_halt"]["reason"], json!("first is READY"), "{read}");
        let next = since(&r, "t", SinceFrom::Id(frontier)).await;
        assert_eq!(next["last_halt"]["reason"], json!("second is READY"));
        assert!(since(&r, "t", SinceFrom::Id(next["next_since_id"].as_i64().unwrap())).await.get("last_halt").is_none());
    }

    /// A document taken out to make room is counted with those left out before,
    /// also when none was.
    #[test]
    fn a_document_cut_for_room_is_counted() {
        for left_out in [None, Some(20)] {
            let mut reply = json!({"messages": [], "documents": vec![json!({"slug": "x".repeat(600)}); 10]});
            if let Some(more) = left_out {
                reply["documents_more"] = json!(more);
            }
            fit(&mut reply);
            let listed = reply["documents"].as_array().unwrap().len() as i64;
            assert!((1..10).contains(&listed), "{listed} are left");
            assert_eq!((listed + reply["documents_more"].as_i64().unwrap_or(0), &reply["cut"]), (10 + left_out.unwrap_or(0), &json!(true)));
        }
    }

    /// More lines for the Driver than are shown are counted and the reply says
    /// it is cut, also when the room is what leaves them out.
    #[tokio::test]
    async fn lines_for_the_driver_that_are_not_shown_are_counted() {
        let r = rig().await;
        let line = |n: i64| NewControlEvent { session_id: "t".into(), kind: FOR_DRIVER_KIND.into(), ref_id: Some("c".into()), detail: Some(format!("line {n}")), ..Default::default() };
        for n in 1..=LINES {
            r.storage.insert_control_event(&line(n)).await.unwrap();
        }
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!((read["for_driver"].as_array().unwrap().len() as i64, read.get("for_driver_more"), &read["cut"]), (LINES, None, &json!(false)));
        r.storage.insert_control_event(&line(LINES + 1)).await.unwrap();
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!((read["for_driver"].as_array().unwrap().len() as i64, &read["for_driver_more"], &read["cut"]), (LINES, &json!(1), &json!(true)));
        assert_eq!(read["for_driver"][0]["text"], json!(format!("line {}", LINES + 1)), "the newest are the ones shown");

        let mut reply = json!({"messages": [], "documents": [], "for_driver": vec![json!({"text": "x".repeat(1200)}); 4], "for_driver_more": 1});
        fit(&mut reply);
        let shown = reply["for_driver"].as_array().unwrap().len() as i64;
        assert_eq!((shown + reply["for_driver_more"].as_i64().unwrap(), &reply["cut"]), (5, &json!(true)));
        assert!(shown < 4);
    }

    /// The bound: two hundred long multibyte, JSON-escaped messages and many
    /// documents fit 4096 serialized bytes with `cut`; a range of nothing but
    /// hundreds of journal gap rows is summarized and fits too.
    #[tokio::test]
    async fn the_result_fits_four_kilobytes_whatever_the_range_holds() {
        let r = rig().await;
        for n in 0..200 {
            let id = message(&r, "t", "eyes", &format!("{n} é—\"quoted\"\\ \u{1F600} {}", "ü".repeat(200))).await;
            journal(&r, "t", "message", Some(id.to_string())).await;
        }
        for n in 0..30 {
            r.storage.upsert_session_document("t", &format!("doc-{n}-{}", "x".repeat(60)), "b", None).await.unwrap();
        }
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        let bytes = serde_json::to_vec(&read).unwrap().len();
        assert!(bytes <= SINCE_MAX_BYTES, "{bytes}");
        assert_eq!(read["cut"], json!(true));
        assert_eq!(read["documents"].as_array().unwrap().len() as i64 + read["documents_more"].as_i64().unwrap(), 30, "each document is listed or counted");
        assert!(!read["messages"].as_array().unwrap().is_empty(), "the newest messages are kept");
        assert_eq!(read["events"]["message"], json!(200), "the counts are whole");
        for m in read["messages"].as_array().unwrap() {
            assert!(m["text"].as_str().unwrap().len() <= MESSAGE_BYTES + '…'.len_utf8());
        }
        // Nothing but markers.
        let mark = r.storage.last_control_event().await.unwrap().unwrap().0;
        for _ in 0..400 {
            r.storage.insert_control_event(&NewControlEvent { session_id: crate::storage::JOURNAL_SESSION.into(), kind: "journal_gap".into(), detail: Some("x".repeat(200)), ..Default::default() }).await.unwrap();
        }
        r.storage.insert_control_event(&NewControlEvent { session_id: crate::storage::JOURNAL_SESSION.into(), kind: "journal_restart".into(), ..Default::default() }).await.unwrap();
        let read = since(&r, "t", SinceFrom::Id(mark)).await;
        assert!(serde_json::to_vec(&read).unwrap().len() <= SINCE_MAX_BYTES);
        assert_eq!(read["markers"]["journal_gap"]["count"], json!(400));
        assert!(read["markers"]["journal_gap"]["first_at"].is_string());
        assert!(read["markers"]["journal_gap"]["last_at"].is_string());
        assert_eq!(read["markers"]["journal_restart"]["count"], json!(1));
        assert_eq!(read["cut"], json!(false));
    }

    /// #216 A4: a paused session's digest says how the Pause stands — at
    /// rest or not, since when, and the model call it saw — and an unpaused
    /// one carries none of it.
    #[tokio::test]
    async fn a_paused_digest_says_how_the_pause_stands() {
        let r = rig().await;
        let tracker = crate::core::ActivityTracker::new(
            "t", std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), r.bridge.clone(), vec!["hands".into()],
        );
        r.bridge.register_session_activity("t".into(), std::sync::Arc::downgrade(&tracker)).await;
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!(read["paused"], json!(false));
        for field in ["pause", "paused_at", "turn_in_flight", "usage_after_pause"] {
            assert!(read.get(field).is_none(), "{field}: {read}");
        }
        tracker.set_paused(true);
        tracker.stray_started("hands", 1);
        assert!(tracker.note_usage("hands", "2026-12-15T12:00:00Z".into(), "arrival"));
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!((read["paused"].clone(), read["pause"].clone(), read["turn_in_flight"].clone()), (json!(true), json!("turn_in_flight"), json!(true)));
        assert!(read["paused_at"].is_string(), "{read}");
        assert_eq!(read["usage_after_pause"], json!({"slug": "hands", "at": "2026-12-15T12:00:00Z", "source": "arrival"}));
        tracker.stray_ended("hands", 1);
        assert_eq!(since(&r, "t", SinceFrom::Id(0)).await["pause"], json!("at_rest"));
        // A Pause whose process stop is still owed, no turn tracked: not at
        // rest (EYES 9fb38dcc).
        tracker.begin_pause_stop();
        tracker.set_busy_slug("hands", true);
        tracker.set_cancelling(true);
        tracker.latch_pause();
        tracker.set_busy_slug("hands", false);
        assert_eq!(since(&r, "t", SinceFrom::Id(0)).await["pause"], json!("stopping"));
    }

    /// The native task id is read from the journal's own native rows, as its
    /// writers word them.
    #[test]
    fn the_task_id_is_read_as_the_native_writers_say_it() {
        assert_eq!(native_task_of("task 3 (task id 41, run 7) of `pilot` has ended a turn (its turn end 2)."), Some(41));
        assert_eq!(native_task_of("task 3 (task id 41, run 7) of `pilot`: the API answers again"), Some(41));
        assert_eq!(native_task_of("no task here"), None);
    }

    /// Without the planner a native read says why its tasks are missing.
    #[tokio::test]
    async fn a_native_read_without_the_planner_says_so() {
        let r = rig().await;
        r.storage
            .insert_control_event(&NewControlEvent {
                session_id: crate::storage::native_event_session("pilot"),
                kind: "native_turn_end".into(),
                detail: Some("task 1 (task id 9, run 2) of `pilot` has ended a turn (its turn end 1).".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let read = since(&r, "native:pilot", SinceFrom::Id(0)).await;
        assert_eq!(read["events"], json!({"native_turn_end": 1}));
        assert_eq!(read["tasks"], Value::Null);
        assert!(read["tasks_unavailable"].as_str().unwrap().contains("not part of this run"));
    }

    /// With no room for more of it, a cut halt still says that it is cut and
    /// how to read the rest; only a reply that is full to the byte does not.
    #[test]
    fn a_halt_cut_short_says_so_while_that_fits() {
        let text = "a word ".repeat(400);
        for room in 0..400 {
            let mut reply = json!({"cut": false, "halt": {"by": "hands"}, "kept": ""});
            let halt = HaltText::cut_into(&mut reply["halt"], "halt", Some("00000000-0000-0000-0000-000000000000"), &text);
            let left = SINCE_MAX_BYTES - room - reply.to_string().len();
            reply["kept"] = json!("k".repeat(left));
            halt.widen(&mut reply);
            assert!(reply.to_string().len() <= SINCE_MAX_BYTES, "{room}");
            assert!(reply["halt"]["reason"].as_str().unwrap().starts_with("a word a word"), "{room}");
            assert_eq!(reply["halt"]["halt_id"].is_string(), reply["halt"]["reason_bytes"].is_number());
            assert!(room < 80 || reply["halt"]["halt_id"].is_string(), "{room}: {}", reply["halt"]);
        }
    }

    /// A document that a halt's words push out is counted with those left out
    /// before, also when none was.
    #[test]
    fn a_document_pushed_out_by_a_halts_words_is_counted() {
        let text = "a word ".repeat(285);
        for left_out in [None, Some(20)] {
            let mut reply = json!({"cut": false, "halt": {"by": "hands"}, "messages": [], "documents": vec![json!({"slug": "x".repeat(300)}); 10]});
            if let Some(more) = left_out {
                reply["documents_more"] = json!(more);
            }
            let halt = HaltText::cut_into(&mut reply["halt"], "halt", None, &text);
            assert!(reply.to_string().len() <= SINCE_MAX_BYTES, "it fits before the halt's words are whole");
            halt.widen(&mut reply);
            assert_eq!(reply["halt"]["reason"], json!(text.trim()), "the words are whole");
            let listed = reply["documents"].as_array().unwrap().len() as i64;
            assert!((1..10).contains(&listed), "{listed} are left");
            assert_eq!((listed + reply["documents_more"].as_i64().unwrap_or(0), &reply["cut"]), (10 + left_out.unwrap_or(0), &json!(true)));
        }
    }

    /// A halt is read whole, over older messages and documents and never over
    /// a decision; the last one stays readable once it is released.
    #[tokio::test]
    async fn a_halts_words_are_whole_and_the_last_one_stays() {
        let r = rig().await;
        for n in 0..20 {
            let id = message(&r, "t", "eyes", &format!("{n} {}", "x".repeat(120))).await;
            journal(&r, "t", "message", Some(id.to_string())).await;
        }
        for n in 0..5 {
            let options = ["yes".to_string(), "no".to_string()];
            r.storage.insert_tray_entry("t", &format!("q{n}"), "hands", crate::storage::QuestionKind::Choice, "Which?", Some(&options), None, None).await.unwrap();
        }
        let reason = |bytes: usize| format!("READY\n{}end", "the head; the limits; ".repeat(bytes / 22));
        let halt = |reason: String| {
            let r = &r;
            async move {
                let id = r.storage.declare_session_halt_stamped("t", "hands", &reason).await.unwrap().unwrap();
                let row = NewControlEvent { session_id: "t".into(), kind: "halt_declared".into(), agent: Some("hands".into()), ref_id: Some(id.clone()), detail: Some(reason), ..Default::default() };
                r.storage.insert_control_event(&row).await.unwrap();
                id
            }
        };
        let kept = since(&r, "t", SinceFrom::Id(0)).await["messages"].as_array().unwrap().len();
        halt(reason(1500)).await;
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!(read["halt"]["reason"], json!(reason(1500)));
        assert!(read["halt"].get("reason_bytes").is_none() && read.get("last_halt").is_none());
        let messages = read["messages"].as_array().unwrap().len();
        assert!(messages < kept && messages > 0, "{messages} of {kept}");
        assert_eq!((read["decisions"].as_array().unwrap().len(), &read["cut"]), (5, &json!(true)));

        // Longer than what it may push out: cut, with the way to the rest.
        let id = halt(reason(9000)).await;
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        let shown = &read["halt"];
        assert!(shown["reason"].as_str().unwrap().len() > 1500, "{read}");
        assert_eq!((&shown["reason_bytes"], &shown["halt_id"]), (&json!(reason(9000).len()), &json!(id)));
        assert_eq!(read["decisions"].as_array().unwrap().len(), 5);

        r.storage.clear_session_halt("t").await.unwrap();
        let read = since(&r, "t", SinceFrom::Id(0)).await;
        assert_eq!((&read["halt"], &read["last_halt"]["halt_id"], &read["last_halt"]["by"]), (&Value::Null, &json!(id), &json!("hands")));
        let after = since(&r, "t", SinceFrom::Id(r.storage.last_control_event().await.unwrap().unwrap().0)).await;
        assert!(after.get("last_halt").is_none(), "one before the mark was read already");
    }
}
