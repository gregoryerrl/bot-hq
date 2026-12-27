//! Bounded, non-delivering reads of a session's saved history. The caller
//! supplies authenticated scope; a request cannot select another session.
use super::*;
use serde::{Deserialize, Serialize};

pub const HISTORY_REPLY_BYTES: usize = 48_000;

/// The most that one read takes of the bodies it changes for its reader, all
/// its records together: such a body is read whole.
pub const HISTORY_CHANGED_BYTES: i64 = 8 * 1024 * 1024;

/// What a body says to the reader, where that is not what is stored.
pub type HistoryReading<'a> = &'a (dyn Fn(&str) -> Option<String> + Send + Sync);

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    #[default]
    Channel,
    /// The channel without tool calls and their results.
    Said,
    HumanWords,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryRequest {
    pub source: HistorySource,
    /// Source-record ID (channel message ID, or human-ledger entry ID).
    pub record_id: Option<i64>,
    /// Channel ID; the human ledger may have more than one entry for it.
    pub message_id: Option<i64>,
    pub before_id: Option<i64>,
    pub offset_bytes: u64,
    pub limit: Option<u32>,
}

impl HistoryRequest {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.record_id
                .into_iter()
                .chain(self.message_id)
                .chain(self.before_id)
                .all(|id| id > 0),
            "history IDs must be positive"
        );
        anyhow::ensure!(
            !(self.record_id.is_some() && (self.before_id.is_some() || self.message_id.is_some())),
            "record_id cannot be combined with message_id or before_id"
        );
        anyhow::ensure!(
            self.offset_bytes == 0 || self.record_id.is_some(),
            "offset_bytes requires record_id"
        );
        anyhow::ensure!(
            self.offset_bytes < i64::MAX as u64,
            "offset_bytes is too large"
        );
        anyhow::ensure!(
            self.limit.is_none_or(|n| (1..=10).contains(&n)),
            "limit must be between 1 and 10"
        );
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct HistoryRecord {
    pub id: i64,
    pub message_id: i64,
    pub origin: String,
    pub author: String,
    pub kind: String,
    pub created_at: String,
    pub metadata_truncated: bool,
    pub body: String,
    pub offset_bytes: u64,
    pub next_offset_bytes: Option<u64>,
    pub total_bytes: u64,
    /// Why `body` is empty although the record has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_left_out: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct HistoryPage {
    pub source: HistorySource,
    pub records: Vec<HistoryRecord>,
    pub next_before_id: Option<i64>,
    pub note: &'static str,
}

#[derive(sqlx::FromRow)]
struct RawRecord {
    id: i64,
    message_id: i64,
    origin: String,
    author: String,
    kind: String,
    created_at: String,
    total_bytes: i64,
    chunk: Vec<u8>,
}

fn metadata(value: String, clipped: &mut bool) -> String {
    if value.len() <= 128 {
        return value;
    }
    *clipped = true;
    format!(
        "{}…",
        &value[..crate::text::floor_char_boundary(&value, 125)]
    )
}

fn record(raw: RawRecord, offset: u64, encoded_budget: usize) -> Result<HistoryRecord> {
    // SQLite byte slices keep NULs and do not allocate an entire huge body.
    // An incomplete last codepoint is held for the next chunk; a caller's
    // mid-codepoint offset is refused instead of silently dropping bytes.
    let valid = match std::str::from_utf8(&raw.chunk) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&raw.chunk[..e.valid_up_to()])?,
        Err(_) => anyhow::bail!("offset_bytes must be a UTF-8 boundary from the previous reply"),
    };
    let mut clipped = false;
    let mut out = HistoryRecord {
        id: raw.id,
        message_id: raw.message_id,
        origin: metadata(raw.origin, &mut clipped),
        author: metadata(raw.author, &mut clipped),
        kind: metadata(raw.kind, &mut clipped),
        created_at: metadata(raw.created_at, &mut clipped),
        metadata_truncated: clipped,
        body: String::new(),
        offset_bytes: offset,
        next_offset_bytes: None,
        total_bytes: raw.total_bytes.max(0) as u64,
        body_left_out: None,
    };
    let (mut low, mut high, mut kept) = (0, valid.len(), None);
    while low <= high {
        let middle = low + (high - low) / 2;
        let end = crate::text::floor_char_boundary(valid, middle);
        out.body = valid[..end].to_string();
        let next = offset + end as u64;
        out.next_offset_bytes = (next < out.total_bytes).then_some(next);
        if serde_json::to_vec(&out)?.len() <= encoded_budget {
            kept = Some(end);
            low = middle + 1;
        } else if middle == 0 {
            break;
        } else {
            high = middle - 1;
        }
    }
    let end = kept.context("history metadata exceeds the reply budget")?;
    anyhow::ensure!(
        end > 0 || offset >= out.total_bytes,
        "history chunk could not make progress"
    );
    out.body = valid[..end].to_string();
    let next = offset + end as u64;
    out.next_offset_bytes = (next < out.total_bytes).then_some(next);
    Ok(out)
}

/// How much of a stored body one record takes at most.
fn chunk_bytes(request: &HistoryRequest) -> usize {
    if request.record_id.is_some() { 32_000 } else { 4_096 }
}

/// The rows of a page and one more, with the table and the column their
/// bodies are in. Of a body that is `changed` for its reader: the size alone.
fn page_query<'a>(session: &'a str, request: &HistoryRequest, limit: u32, changed: bool) -> (sqlx::QueryBuilder<'a, sqlx::Sqlite>, &'static str, &'static str) {
    let (table, message_id, body, fields) = match request.source {
        HistorySource::Channel | HistorySource::Said => (
            "messages",
            "id",
            "content",
            "COALESCE(origin, 'unknown') AS origin, author, kind, created_at",
        ),
        HistorySource::HumanWords => (
            "session_user_words",
            "message_id",
            "text",
            "'human' AS origin, 'user' AS author, 'human_words' AS kind, created_at",
        ),
    };
    let chunk_bytes = chunk_bytes(request);
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(format!("SELECT id, {message_id} AS message_id, {fields}, "));
    if !changed {
        query
            .push(format!("length(CAST({body} AS BLOB)) AS total_bytes, substr(CAST({body} AS BLOB), "))
            .push_bind(request.offset_bytes as i64 + 1)
            .push(", ")
            .push_bind(chunk_bytes as i64)
            .push(") AS chunk");
    } else {
        // The size alone, which reads no body.
        query.push(format!("octet_length({body}) AS total_bytes, x'' AS chunk"));
    }
    query.push(format!(" FROM {table} WHERE session_id = ")).push_bind(session);
    if matches!(request.source, HistorySource::Said) {
        query.push(" AND kind NOT IN ('tool_use', 'tool_result')");
    }
    if let Some(id) = request.record_id {
        query.push(" AND id = ").push_bind(id);
    }
    if let Some(id) = request.message_id {
        query.push(format!(" AND {message_id} = ")).push_bind(id);
    }
    if let Some(id) = request.before_id {
        query.push(" AND id < ").push_bind(id);
    }
    query
        .push(" ORDER BY id DESC LIMIT ")
        .push_bind(i64::from(limit) + 1);
    (query, table, body)
}

impl Storage {
    pub async fn read_session_history(
        &self,
        session: &str,
        request: &HistoryRequest,
    ) -> Result<HistoryPage> {
        self.session_history_page(session, request, None).await
    }

    /// The same for a reader to whom a body says what `reading` makes of it.
    /// That is made of the whole body and cut then: the offsets and the total
    /// are those of the changed text, so its pages put together are that text.
    pub async fn read_session_history_as(
        &self,
        session: &str,
        request: &HistoryRequest,
        reading: HistoryReading<'_>,
    ) -> Result<HistoryPage> {
        self.session_history_page(session, request, Some(reading)).await
    }

    async fn session_history_page(
        &self,
        session: &str,
        request: &HistoryRequest,
        reading: Option<HistoryReading<'_>>,
    ) -> Result<HistoryPage> {
        request.validate()?;
        let single = request.record_id.is_some();
        let limit = if single {
            1
        } else {
            request.limit.unwrap_or(10)
        };
        let (mut query, table, body) = page_query(session, request, limit, reading.is_some());
        // One view of the database for the sizes and the bodies.
        let mut tx = self.pool().begin().await?;
        let rows: Vec<RawRecord> = query.build_query_as().fetch_all(&mut *tx).await?;
        let more = rows.len() > limit as usize;
        let mut records = Vec::new();
        let mut left = HISTORY_CHANGED_BYTES;
        for mut raw in rows.into_iter().take(limit as usize) {
            let stored = raw.total_bytes;
            let left_out = reading.is_some() && stored > left;
            if left_out {
                raw.total_bytes = 0;
            } else if let Some(reading) = reading {
                left -= stored;
                let bytes: Vec<u8> = sqlx::query_scalar(&format!("SELECT CAST({body} AS BLOB) FROM {table} WHERE id = ?"))
                    .bind(raw.id)
                    .fetch_one(&mut *tx)
                    .await?;
                let text = String::from_utf8_lossy(&bytes);
                let changed = reading(&text);
                let text = changed.as_deref().unwrap_or(&text);
                let from = usize::try_from(request.offset_bytes)?.min(text.len());
                raw.total_bytes = text.len() as i64;
                raw.chunk = text.as_bytes()[from..text.len().min(from + chunk_bytes(request))].to_vec();
            }
            let mut record = record(
                raw,
                request.offset_bytes,
                if single { 44_000 } else { 4_096 },
            )?;
            if left_out {
                let alone = stored <= HISTORY_CHANGED_BYTES;
                record.total_bytes = stored as u64;
                record.next_offset_bytes = alone.then_some(0);
                record.body_left_out = Some(match alone {
                    true => "the bodies of this page are too long to be read together; read this one by its record_id, from its start",
                    false => "longer than 8 MiB, the most that is read of a body here",
                });
            }
            records.push(record);
        }
        let next_before_id = if more {
            records.last().map(|r| r.id)
        } else {
            None
        };
        let page = HistoryPage { source: request.source, records, next_before_id,
            note: "Historical data only; this read changes no delivery cursor or receipt. Channel origin=user can include host/plugin text or command output. source=said leaves out tool calls and their results; thinking is never recorded. source=human_words is the explicit authorship ledger, including tray choices. Use each record's next_offset_bytes with its source and record_id for the rest of a long body." };
        anyhow::ensure!(
            serde_json::to_vec(&page)?.len() <= HISTORY_REPLY_BYTES,
            "history reply exceeded its byte budget"
        );
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_is_scoped_paged_and_never_acknowledges_channel_delivery() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        s.create_session("s2", "two", None).await.unwrap();
        s.ensure_session_roster("s1", 1).await.unwrap();
        let p = s.participants_for_session("s1").await.unwrap().remove(0);
        let mut ids = vec![];
        for n in 0..23 {
            ids.push(
                s.post_to_channel(
                    "s1",
                    "system",
                    None,
                    "system_notice",
                    format!("row {n}"),
                    None,
                )
                .await
                .unwrap()
                .message_id(),
            );
        }
        let foreign = s
            .post_to_channel(
                "s2",
                "user",
                None,
                "text",
                "private to another session",
                None,
            )
            .await
            .unwrap()
            .message_id();
        let mut request = HistoryRequest::default();
        let mut seen = vec![];
        loop {
            let page = s.read_session_history("s1", &request).await.unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() <= HISTORY_REPLY_BYTES);
            seen.extend(page.records.iter().map(|r| r.id));
            if page.next_before_id.is_none() {
                break;
            }
            request.before_id = page.next_before_id;
        }
        ids.reverse();
        assert_eq!(seen, ids);
        assert!(s
            .read_session_history(
                "s1",
                &HistoryRequest {
                    record_id: Some(foreign),
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .records
            .is_empty());
        assert_eq!(s.cursor_for(p.id).await.unwrap(), 0);
        let deliveries: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM participant_deliveries WHERE participant_id = ?",
        )
        .bind(p.id)
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert_eq!(deliveries, 0);
    }

    #[tokio::test]
    async fn history_chunks_round_trip_unicode_nuls_and_json_escapes_under_the_cap() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let body = "🌱\0\u{0001}\"\\\n".repeat(18_000);
        let id = s
            .post_to_channel("s1", "user", None, "text", &body, None)
            .await
            .unwrap()
            .message_id();
        let mut request = HistoryRequest {
            record_id: Some(id),
            ..Default::default()
        };
        let mut rebuilt = String::new();
        loop {
            let page = s.read_session_history("s1", &request).await.unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() <= HISTORY_REPLY_BYTES);
            let record = &page.records[0];
            assert_eq!(record.total_bytes as usize, body.len());
            rebuilt.push_str(&record.body);
            match record.next_offset_bytes {
                Some(next) => {
                    assert!(next > request.offset_bytes);
                    request.offset_bytes = next;
                }
                None => break,
            }
        }
        assert_eq!(rebuilt, body);
        request.offset_bytes = 1;
        assert!(s
            .read_session_history("s1", &request)
            .await
            .unwrap_err()
            .to_string()
            .contains("UTF-8 boundary"));
    }

    /// `said` pages past the tool traffic: two lines forty tool rows apart
    /// come together, a long one is still read in parts, and a tool row has no
    /// record there. The filter keeps the seek by session.
    #[tokio::test]
    async fn said_is_the_channel_without_the_tool_traffic() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let post = |kind: &'static str, text: String| {
            let s = &s;
            async move { s.post_to_channel("s1", "participant", Some("hands"), kind, text, None).await.unwrap().message_id() }
        };
        let long = "é\n".repeat(17_000);
        let first = post("text", long.clone()).await;
        let mut tool = 0;
        for n in 0..20 {
            tool = post("tool_use", format!("{{\"n\":{n}}}")).await;
            post("tool_result", "done".into()).await;
        }
        let notice = post("system_notice", "a notice".into()).await;
        let last = post("text", "found it".into()).await;
        let said = |request: HistoryRequest| HistoryRequest { source: HistorySource::Said, ..request };
        let page = s.read_session_history("s1", &said(HistoryRequest::default())).await.unwrap();
        assert_eq!((page.records.iter().map(|r| r.id).collect::<Vec<_>>(), page.next_before_id), (vec![last, notice, first], None));
        let page = s.read_session_history("s1", &HistoryRequest::default()).await.unwrap();
        assert_eq!(page.records.iter().filter(|r| r.kind.starts_with("tool_")).count(), 8, "the channel shows them");
        let page = s.read_session_history("s1", &said(HistoryRequest { limit: Some(1), before_id: Some(last), ..Default::default() })).await.unwrap();
        assert_eq!((page.records[0].id, page.next_before_id), (notice, Some(notice)));

        let (mut rebuilt, mut at) = (String::new(), Some(0));
        while let Some(offset_bytes) = at {
            let page = s.read_session_history("s1", &said(HistoryRequest { record_id: Some(first), offset_bytes, ..Default::default() })).await.unwrap();
            rebuilt += &page.records[0].body;
            at = page.records[0].next_offset_bytes;
        }
        assert!(rebuilt == long);
        let page = s.read_session_history("s1", &said(HistoryRequest { record_id: Some(tool), ..Default::default() })).await.unwrap();
        assert!(page.records.is_empty());

        for changed in [false, true] {
            let request = said(HistoryRequest { before_id: Some(last), ..Default::default() });
            let (query, ..) = page_query("s1", &request, 10, changed);
            let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&format!("EXPLAIN QUERY PLAN {}", query.sql())).fetch_all(s.pool()).await.unwrap();
            let plan: Vec<&str> = plan.iter().map(|(.., step)| step.as_str()).collect();
            assert!(plan.len() == 1 && plan[0].contains("idx_messages_session_id"), "{plan:?}");
        }
    }

    /// A body that reads otherwise to its reader is changed whole and cut
    /// then: put together, the pages are the changed text.
    #[tokio::test]
    async fn a_changed_body_is_changed_before_it_is_cut() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let reading = |text: &str| text.contains("private").then(|| text.replace("private", "[left out] 🌱"));
        // In a page of ten and in a page of one the word stands across the cut.
        let body = format!("{}private{}private{}", "a".repeat(4_093), "b".repeat(27_892), "\"\n".repeat(30_000));
        let id = s.post_to_channel("s1", "user", None, "text", &body, None).await.unwrap().message_id();
        let changed = reading(&body).unwrap();
        for first in [HistoryRequest::default(), HistoryRequest { record_id: Some(id), ..Default::default() }] {
            let mut page = s.read_session_history_as("s1", &first, &reading).await.unwrap();
            let mut rebuilt = String::new();
            loop {
                assert!(serde_json::to_vec(&page).unwrap().len() <= HISTORY_REPLY_BYTES);
                let record = &page.records[0];
                assert_eq!((record.total_bytes as usize, record.offset_bytes as usize, record.body_left_out), (changed.len(), rebuilt.len(), None));
                rebuilt.push_str(&record.body);
                let Some(offset_bytes) = record.next_offset_bytes else { break };
                let next = HistoryRequest { record_id: Some(id), offset_bytes, ..Default::default() };
                page = s.read_session_history_as("s1", &next, &reading).await.unwrap();
            }
            assert!(rebuilt == changed);
        }
        let inside = HistoryRequest { record_id: Some(id), offset_bytes: changed.find('🌱').unwrap() as u64 + 1, ..Default::default() };
        assert!(s.read_session_history_as("s1", &inside, &reading).await.unwrap_err().to_string().contains("UTF-8 boundary"));
        // Whoever reads it as it is stored is shown what is stored.
        assert_eq!(s.read_session_history("s1", &HistoryRequest::default()).await.unwrap().records[0].total_bytes as usize, body.len());
    }

    /// The bodies of one read are bounded together. One that is left out is
    /// told from an empty one, and read alone when it is not too long itself.
    #[tokio::test]
    async fn a_body_too_long_to_change_is_left_out_by_name() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let most = HISTORY_CHANGED_BYTES as usize;
        let mut ids = Vec::new();
        for bytes in [0, most - 1_000, most + 1, 2_000] {
            ids.push(s.post_to_channel("s1", "user", None, "text", "x".repeat(bytes), None).await.unwrap().message_id());
        }
        let read = std::sync::Mutex::new(Vec::new());
        let reading = |text: &str| {
            read.lock().unwrap().push(text.len());
            None
        };
        let page = s.read_session_history_as("s1", &HistoryRequest::default(), &reading).await.unwrap();
        let shown: Vec<_> = page.records.iter().map(|r| (r.id, r.total_bytes as usize, r.body.is_empty(), r.next_offset_bytes, r.body_left_out.is_some())).collect();
        assert_eq!(
            shown,
            [
                (ids[3], 2_000, false, None, false),
                (ids[2], most + 1, true, None, true),
                (ids[1], most - 1_000, true, Some(0), true),
                (ids[0], 0, true, None, false),
            ]
        );
        assert_eq!(*read.lock().unwrap(), [2_000, 0], "no other body was read");
        let alone = |id| HistoryRequest { record_id: Some(id), ..Default::default() };
        let long = s.read_session_history_as("s1", &alone(ids[1]), &reading).await.unwrap().records.remove(0);
        assert!(!long.body.is_empty() && long.body_left_out.is_none() && long.next_offset_bytes.is_some());
        assert!(s.read_session_history_as("s1", &alone(ids[2]), &reading).await.unwrap().records[0].body_left_out.is_some());
    }

    #[tokio::test]
    async fn human_words_are_explicit_and_do_not_relabel_a_raw_wrapper() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let id = s
            .post_to_channel(
                "s1",
                "user",
                None,
                "text",
                "HOST WRAPPER AND COMMAND OUTPUT",
                None,
            )
            .await
            .unwrap()
            .message_id();
        s.record_user_words("s1", id, "human chose keep working")
            .await
            .unwrap();
        s.record_user_words("s1", id, "additional recorded human words")
            .await
            .unwrap();
        let raw = s
            .read_session_history(
                "s1",
                &HistoryRequest {
                    message_id: Some(id),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(raw.records[0].body, "HOST WRAPPER AND COMMAND OUTPUT");
        assert_eq!(raw.records[0].origin, "user");
        let words = s
            .read_session_history(
                "s1",
                &HistoryRequest {
                    source: HistorySource::HumanWords,
                    message_id: Some(id),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(words.records.len(), 2);
        assert!(words
            .records
            .iter()
            .all(|r| r.origin == "human" && !r.body.contains("WRAPPER")));
        assert_ne!(words.records[0].id, words.records[1].id);
    }

    #[tokio::test]
    async fn metadata_cannot_overflow_the_page_and_empty_records_terminate() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        for _ in 0..12 {
            s.post_to_channel("s1", "system", None, "text", "payload", None)
                .await
                .unwrap();
        }
        let long = "\u{0001}".repeat(2_000);
        sqlx::query("UPDATE messages SET origin = ?, author = ?, kind = ?, created_at = ? WHERE session_id = 's1'")
            .bind(&long).bind(&long).bind(&long).bind(&long).execute(s.pool()).await.unwrap();
        let page = s
            .read_session_history("s1", &HistoryRequest::default())
            .await
            .unwrap();
        assert_eq!(page.records.len(), 10);
        assert!(page.next_before_id.is_some());
        assert!(serde_json::to_vec(&page).unwrap().len() <= HISTORY_REPLY_BYTES);
        assert!(page
            .records
            .iter()
            .all(|r| r.metadata_truncated && r.body == "payload"));
        let empty = s
            .post_to_channel("s1", "user", None, "text", "", None)
            .await
            .unwrap()
            .message_id();
        let page = s
            .read_session_history(
                "s1",
                &HistoryRequest {
                    record_id: Some(empty),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.records[0].body, "");
        assert_eq!(page.records[0].next_offset_bytes, None);
        assert_eq!(page.records[0].total_bytes, 0);
    }
}
