//! `messages` table: append-only per-session turn log.

use super::*;

/// Column list for a `Message` row — shared across the `messages_for_session`
/// query branches so the projection can't drift between them.
const MESSAGE_COLUMNS: &str = "id, session_id, author, kind, content, created_at";

/// The watermark read (`messages_for_session`) — one statement for both the
/// "everything" and the "since id" shapes. NOT the `?2 IS NULL OR id > ?2`
/// idiom `channel_page` uses for its optional filter: SQLite cannot push a
/// disjunction into an index range, so that form dropped the `id > ?` seek and
/// walked the session's whole history on every emitter flush (review, round
/// 8). `COALESCE(?2, -1)` keeps the seek — `-1` is below every id (`INTEGER
/// PRIMARY KEY`, positive). A test EXPLAINs this exact string.
fn messages_since_sql() -> String {
    format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages \
         WHERE session_id = ?1 AND id > COALESCE(?2, -1) ORDER BY id ASC"
    )
}

/// The chat's tail page (`messages_tail`): newest first from the
/// `(session_id, id)` index, `id < COALESCE(?2, ?3)` for the same reason
/// `messages_since_sql` COALESCEs — an optional bound must not become a
/// disjunction and lose the seek. `?3` is `i64::MAX`. A test EXPLAINs this
/// exact string (round 9: it was inline and unpinned on the hotter path).
pub fn messages_tail_sql() -> String {
    format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages \
         WHERE session_id = ?1 AND id < COALESCE(?2, ?3) ORDER BY id DESC LIMIT ?4"
    )
}

/// The count of a session's user messages (`count_user_messages`). `author` is
/// in no index, so asking for it by session alone read every row of the
/// session, a second and more on a long one at each spawn (feedback #271). A
/// row the user wrote has no participant: the count walks the text rows
/// without one between the session's first and last row, keeps the session's
/// own, both from an index alone, and reads only those rows for their author
/// (an agent's row whose slug the roster did not know has no participant
/// either). `CROSS JOIN` and `INDEXED BY` hold SQLite to that order: with no
/// statistics to go by it takes the session's rows first, which was the
/// defect. A migration that drops that index makes this statement fail: the
/// tests below fail with it, and a spawn would warn "seeding the user-message
/// count failed" and seed zero. A test EXPLAINs this exact string.
fn count_user_messages_sql() -> &'static str {
    "SELECT count(*) FROM messages AS spoken \
     CROSS JOIN messages AS own INDEXED BY idx_messages_session_id \
     CROSS JOIN messages AS line \
     WHERE spoken.participant_id IS NULL AND spoken.kind = 'text' \
     AND spoken.id BETWEEN (SELECT MIN(id) FROM messages WHERE session_id = ?1) \
     AND (SELECT MAX(id) FROM messages WHERE session_id = ?1) \
     AND own.session_id = ?1 AND own.id = spoken.id \
     AND line.id = own.id AND line.author = 'user'"
}

/// The spin-detection read (`participant_text_since`): a participant's newest
/// prose rows after a watermark, served by `idx_messages_participant_kind_id`
/// (migration 0066). `pub` so `tests/storage_test.rs` EXPLAINs the production
/// string rather than a hand-copied one.
pub fn participant_text_since_sql() -> &'static str {
    "SELECT id, content FROM messages \
     WHERE participant_id = ? AND kind = 'text' AND id > ? \
     ORDER BY id DESC LIMIT ?"
}

impl Storage {
    /// The user-row write path — a `MessageKind` + content shape — expressed as
    /// a thin wrapper over
    /// [`Storage::post_to_channel`]. It owns no SQL of its own, so there is
    /// exactly ONE insert into `messages` and exactly one place a
    /// [`PersistedMessage`] can be minted.
    ///
    /// **Why the two paths converged (B5 Task 1b).** They were coherent while
    /// this recorded an agent's *output* and delivery was a separate act: an
    /// output row needed no receipt. B5 collapses that — an agent's output row
    /// IS the row its peer reads through its cursor, one row, and delivery is
    /// receipt-gated. A second receipt-less insert would have forced the send
    /// path to either write a *second* row for one logical message (two rows in
    /// the channel for one utterance) or re-read the row to synthesise a
    /// receipt — a SELECT per chunk, and forgery-by-reconstruction back on the
    /// table.
    ///
    /// **It writes `origin = "user"` unconditionally, and that is the whole
    /// contract now — which is why the name says USER.** Two host rows (the
    /// idle watchdog's chat notice, every phase-change notice) once came
    /// through here under the old name `insert_message` and reached every
    /// participant tagged `[user]`; host rows go through
    /// `core::post_system_notice`, and this writer is for text the user typed
    /// (or answered — the out-of-band tray replay is the user's own words).
    ///
    /// **No production caller today, on purpose** — the user's typed rows and
    /// the tray replay both go through `post_to_channel` directly because they
    /// carry an envelope. It stays as the NAMED user-row writer so a host row
    /// cannot borrow it by picking the obvious-looking helper (which is exactly
    /// how the two rows above went wrong); a dead-code sweep that reads
    /// "zero production callers" as "delete" would remove the rail, not the
    /// dead weight. It used to take an `Author` and map it to
    /// `(origin, participant_slug)`; every production caller passed
    /// `Author::User`, so the participant arm was reachable only from tests, and
    /// the enum could not name a single participant this app creates. Deleted in
    /// the D10 retirement. Participant rows go through
    /// [`Storage::post_to_channel`] with their own slug — which is what the
    /// production paths already did.
    ///
    /// **What changed and what did not.** `author`, `origin` and the RFC3339-Z
    /// timestamp are written with the same values as before. `participant_id`
    /// is written with the same values but by a DIFFERENT SHAPE, and the shape
    /// changed for every user row, not just a hypothetical one: the old SQL ran
    /// its subquery unconditionally, so an `Author::User` row looked up
    /// `slug = 'user'` on every insert and got NULL back because no such row
    /// existed. The new form does not look at all — `origin = 'user'` fails the
    /// CASE guard. The two therefore agree on every database reachable today,
    /// and would disagree only if some `session_participants` row carried
    /// `slug = 'user'`: the old form would attribute the user's own message to
    /// it, the new form still writes NULL. Nothing creates such a row and no
    /// CHECK forbids one, so this is a real if currently unreachable
    /// difference, and the new behaviour is the defensible one.
    ///
    /// `every_legacy_message_query_still_works_after_0044` and
    /// `the_legacy_write_path_now_populates_the_new_columns` are the pins.
    ///
    /// `content` and `session_id` mirror [`Storage::post_to_channel`]'s own
    /// generics rather than narrowing them: this fires per chunk, the layer
    /// below can take ownership, and a narrower wrapper would force a body copy
    /// and a session-id allocation at a boundary where both sides could move.
    pub async fn insert_user_message(
        &self,
        session_id: impl Into<std::sync::Arc<str>>,
        kind: MessageKind,
        content: impl Into<String>,
    ) -> Result<PersistedMessage> {
        self.post_to_channel(session_id, "user", None, kind.as_str(), content, None)
            .await
    }

    /// True if any participant OTHER than `author` posted in `session_id` after
    /// `since` (an RFC3339-Z timestamp).
    ///
    /// The stored content of ONE message row, or `None` when there is no such
    /// row. For `gate_status`, which returns a finished gate's output from its
    /// delivery row (0087) instead of from a second copy: the row was redacted
    /// when it was written, and it is the caller's own session's row — the id
    /// comes off that session's tray entry.
    pub async fn message_content(&self, id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT content FROM messages WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("reading message {id}"))?;
        Ok(row.map(|r| r.0))
    }

    /// When ONE message row was written, or `None` for no such row — the
    /// reviewer's turn digest takes its window from the row its cursor rests on
    /// when nothing in memory says where the last digest ended (feedback #76).
    pub async fn message_created_at(&self, id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT created_at FROM messages WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("reading the time of message {id}"))?;
        Ok(row.map(|r| r.0))
    }

    /// What the findings re-raise guard asks: a reviewer only escalates once its peer
    /// has actually had a turn since the last raise. Scoped to
    /// `origin = 'participant'` so a host `system_notice` or the user's own reply
    /// cannot stand in for a peer turn.
    pub async fn has_message_from_other_participant_since(
        &self,
        session_id: &str,
        author: &str,
        since: &str,
    ) -> Result<bool> {
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messages \
             WHERE session_id = ? AND origin = 'participant' AND author <> ? \
               AND created_at > ?)",
        )
        .bind(session_id)
        .bind(author)
        .bind(since)
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("checking non-{author} participant messages since {since}"))?;
        Ok(exists != 0)
    }

    /// Count of user-authored TEXT rows for a session. Seeds the in-memory
    /// `SessionHandle.user_broadcasts` counter at spawn, so an app restart
    /// mid-task doesn't disarm the idle-unflagged watchdog until the next
    /// typed message (found by the d61d277 live smoke). Text-only on purpose:
    /// `phase_change` / `system_notice` rows are persisted as synthetic
    /// `author=user` and are host artifacts, not user engagement. A participant
    /// whose role has the slug `user` is not the user, and is not counted.
    pub async fn count_user_messages(&self, session_id: &str) -> Result<u64> {
        let n: i64 = sqlx::query_scalar(count_user_messages_sql())
            .bind(session_id)
            .fetch_one(&self.pool)
            .await
            .with_context(|| format!("counting user messages for {session_id}"))?;
        Ok(n as u64)
    }

    /// The newest row id of a session, `0` when it has none. Captured when a
    /// booting spawn begins, it is the boot WATERMARK (feedback #10): a user
    /// row above it was posted after the spawn started — a plugin's first
    /// prompt, a Send before or during boot — and waits for boot to end.
    pub async fn latest_message_id(&self, session_id: &str) -> Result<i64> {
        let id: Option<i64> =
            sqlx::query_scalar("SELECT MAX(id) FROM messages WHERE session_id = ?")
                .bind(session_id)
                .fetch_one(&self.pool)
                .await
                .with_context(|| format!("reading the newest message id for {session_id}"))?;
        Ok(id.unwrap_or(0))
    }

    /// Whether the user wrote a TEXT row in this session after `after_id` —
    /// the predicate [`count_user_messages`](Self::count_user_messages) uses,
    /// so a host artifact persisted as `author=user` never counts.
    pub async fn user_wrote_after(&self, session_id: &str, after_id: i64) -> Result<bool> {
        let hit: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM messages \
             WHERE session_id = ? AND id > ? AND author = 'user' AND kind = 'text' LIMIT 1",
        )
        .bind(session_id)
        .bind(after_id)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("checking for user rows in {session_id} after {after_id}"))?;
        Ok(hit.is_some())
    }

    /// Whether a TASK arrived for this session's participants after
    /// `after_id`: the user's own typed text ([`user_wrote_after`]), or a
    /// delegated controller's message — a system notice the controller sent
    /// through application control, identified by its `delegated_messages`
    /// row, never by its author column. READY's wording reads this (feedback
    /// #138: a controller's send during boot left READY saying "nobody takes
    /// a turn until you do" while the task sat queued).
    ///
    /// [`user_wrote_after`]: Self::user_wrote_after
    pub async fn task_message_after(&self, session_id: &str, after_id: i64) -> Result<bool> {
        if self.user_wrote_after(session_id, after_id).await? {
            return Ok(true);
        }
        let hit: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM messages m \
             WHERE m.session_id = ? AND m.id > ? \
               AND EXISTS (SELECT 1 FROM delegated_messages d WHERE d.message_id = m.id) \
             LIMIT 1",
        )
        .bind(session_id)
        .bind(after_id)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("checking for delegated rows in {session_id} after {after_id}"))?;
        Ok(hit.is_some())
    }

    /// The NEWEST `limit` rows of a session, oldest-first, optionally those
    /// before `before_id` (exclusive) — the chat's mount read and its "load
    /// older" page (round 8, N2). `messages_for_session(sid, None)` has no
    /// bound and the largest session held 3,412 rows / 6.5 MB, all of it
    /// pulled into one Vec and across the IPC boundary on every mount; the
    /// chat only ever renders the tail. `limit` is clamped to at least 1. A
    /// caller learns "there may be more" from a full page (`len == limit`).
    pub async fn messages_tail(
        &self,
        session_id: &str,
        before_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let limit = limit.max(1);
        // Newest first from the (session_id, id) index, then reversed in
        // memory so callers get chronological order. `COALESCE` keeps the
        // seek (see `messages_since_sql`); i64::MAX is above every id.
        let mut rows = sqlx::query_as::<_, Message>(&messages_tail_sql())
        .bind(session_id)
        .bind(before_id)
        .bind(i64::MAX)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.reverse();
        Ok(rows)
    }

    /// If `since_id` is provided, returns only messages with id > since_id.
    pub async fn messages_for_session(
        &self,
        session_id: &str,
        since_id: Option<i64>,
    ) -> Result<Vec<Message>> {
        let rows = sqlx::query_as::<_, Message>(&messages_since_sql())
        .bind(session_id)
        .bind(since_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// The prose one participant wrote after `since_id`, joined oldest-first,
    /// with the id of the newest row read.
    ///
    /// Written for spin detection (B5 task 11), which needs "what did this
    /// participant just say" and gets no text on
    /// [`SequencerCommand::TurnComplete`](crate::core::sequencer::SequencerCommand).
    ///
    /// **`kind = 'text'` is the load-bearing filter, not a tidy-up.** A
    /// participant's turn also writes `tool_use` and `tool_result` rows — on the
    /// live database they outnumber its prose four to one — and those are
    /// near-identical across rounds *by construction*: the same tool called
    /// twice differs only in its arguments, so a token-set similarity over them
    /// reads as repetition on a participant that is working normally. The
    /// router's breaker compared forwarded prose; this is that same material.
    ///
    /// **Newest-capped, returned oldest-first.** `insert_user_message` fires per
    /// chunk, so one turn is many rows and an unbounded read would grow with the
    /// session. Taking the newest `limit` rather than the oldest keeps the
    /// returned id the participant's true high-water mark, so a turn longer than
    /// the cap cannot smear its remainder into the next comparison — the cost is
    /// that only the tail of such a turn is compared, which is the part a
    /// repeating participant repeats.
    ///
    /// `Ok(None)` means the participant has written no prose since `since_id`.
    /// That is not the same as "wrote something empty", and the caller leans on
    /// the difference: a turn that produced no text must leave a repetition
    /// streak standing rather than reset it (router inventory #13).
    pub async fn participant_text_since(
        &self,
        participant_id: i64,
        since_id: i64,
        limit: i64,
    ) -> Result<Option<(String, i64)>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(participant_text_since_sql())
        .bind(participant_id)
        .bind(since_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("reading prose for participant {participant_id}"))?;

        let Some(&(newest, _)) = rows.first() else {
            return Ok(None);
        };
        let joined = rows
            .iter()
            .rev()
            .map(|(_, c)| c.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Some((joined, newest)))
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::{MessageKind, Storage};

    /// The chat's page read: newest N, chronological, and a page before an id
    /// (round 8, N2). Kill-tested: drop the `.reverse()` and the order flips.
    #[tokio::test]
    async fn messages_tail_pages_newest_first_but_returns_chronological() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        let mut ids = Vec::new();
        for body in ["a", "b", "c", "d", "e"] {
            let m = s
                .post_to_channel("s1", "participant", Some("hands"), MessageKind::Text.as_str(), body, None)
                .await
                .unwrap();
            ids.push(m.message_id());
        }
        let tail = s.messages_tail("s1", None, 2).await.unwrap();
        assert_eq!(tail.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), vec!["d", "e"]);
        let older = s.messages_tail("s1", Some(tail[0].id), 2).await.unwrap();
        assert_eq!(older.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), vec!["b", "c"]);
        let oldest = s.messages_tail("s1", Some(older[0].id), 2).await.unwrap();
        assert_eq!(oldest.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert!(s.messages_tail("s1", Some(ids[0]), 2).await.unwrap().is_empty());
        assert_eq!(s.messages_tail("s1", None, 0).await.unwrap().len(), 1, "limit clamps to 1");
    }

    /// Feedback #138: READY's "a message is waiting" check counts a delegated
    /// controller's message posted during boot — persisted as a system notice
    /// under `author = user` with a `delegated_messages` row — beside the
    /// user's own typed text; an ordinary host notice counts as nothing.
    #[tokio::test]
    async fn a_delegated_message_counts_as_a_task_waiting_after_the_watermark() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        let watermark = s
            .post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(), "[System: BOOT]", None)
            .await
            .unwrap()
            .message_id();
        assert!(!s.task_message_after("s1", watermark).await.unwrap(), "nothing yet");
        s.post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(), "an ordinary host notice", None)
            .await
            .unwrap();
        assert!(!s.task_message_after("s1", watermark).await.unwrap(), "a host notice is not a task");
        // The shape `persist_controlled_message` writes.
        let delegated: i64 = sqlx::query("INSERT INTO messages (session_id, participant_id, origin, kind, content, envelope, author, created_at) VALUES ('s1', NULL, 'system', 'system_notice', 'Delegated message from driver of s-drv:\nthe task', NULL, 'user', ?)")
            .bind(crate::storage::now_utc()).execute(s.pool()).await.unwrap().last_insert_rowid();
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('s-drv', 7, 'r1', 's1', 'sha', ?)")
            .bind(delegated).execute(s.pool()).await.unwrap();
        assert!(s.task_message_after("s1", watermark).await.unwrap(), "a delegated message is a task waiting");
        assert!(!s.task_message_after("s1", delegated).await.unwrap(), "…only after the watermark");
        assert!(!s.user_wrote_after("s1", watermark).await.unwrap(), "the user did not write it");
        // The user's own typed text still counts, as before.
        s.post_to_channel("s1", "user", None, MessageKind::Text.as_str(), "typed during boot", None).await.unwrap();
        assert!(s.task_message_after("s1", delegated).await.unwrap());
    }

    /// **The watermark read SEEKS** (round 8, review). `messages_for_session`
    /// is the emitter's per-flush read (50 ms / N=20 cadence) and the plugin
    /// polling read; a refactor to `(?2 IS NULL OR id > ?2)` kept one query
    /// string and silently dropped the `id > ?` range from the index seek —
    /// SQLite cannot push a disjunction into a range — so every flush walked
    /// the session's whole history. This pins the PLAN, not the rows: the
    /// query must use the session index with BOTH the equality and the range.
    #[tokio::test]
    async fn the_watermark_read_seeks_past_the_watermark() {
        let s = Storage::memory().await.unwrap();
        // The production string itself, not a copy of it.
        let sql = format!("EXPLAIN QUERY PLAN {}", super::messages_since_sql());
        let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(&sql)
            .bind("s1")
            .bind(Some(10_i64))
            .fetch_all(s.pool())
            .await
            .unwrap();
        let plan = rows.iter().map(|r| r.3.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(
            plan.contains("session_id=?") && plan.contains("id>?"),
            "the read must seek on (session_id, id), got: {plan}"
        );
    }

    /// The tail page seeks too (round 9): same COALESCE idiom, same index,
    /// pinned over the production string like the watermark read — this is the
    /// mount read and every "load older" click, the hotter of the two.
    #[tokio::test]
    async fn the_tail_page_seeks_below_its_bound() {
        let s = Storage::memory().await.unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", super::messages_tail_sql());
        let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(&sql)
            .bind("s1")
            .bind(Some(10_i64))
            .bind(i64::MAX)
            .bind(300_i64)
            .fetch_all(s.pool())
            .await
            .unwrap();
        let plan = rows.iter().map(|r| r.3.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(
            plan.contains("session_id=?") && plan.contains("id<?"),
            "the tail read must seek on (session_id, id), got: {plan}"
        );
    }

    /// Pins the three decisions in [`Storage::participant_text_since`] that the
    /// sequencer's own spin tests cannot fail: the `kind` filter, the watermark
    /// being the newest PROSE row, and the cap taking the newest rows rather
    /// than the oldest. Both callers there post only prose, so deleting the
    /// filter leaves them green — measured, not assumed.
    ///
    /// Tool traffic is what the filter excludes, and on the live database it
    /// outnumbers participant prose four to one. `tool_use` and `tool_result`
    /// rows repeat almost exactly across rounds by construction — the same tool
    /// called twice differs only in its arguments — so a similarity test fed
    /// them reads as repetition on a participant that is working normally, and
    /// spin detection would halt the healthiest cycles first.
    #[tokio::test]
    async fn participant_text_since_reads_prose_and_ignores_tool_traffic() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "S", None).await.unwrap();
        // `create_session` seeds no roster — 0044 backfilled the sessions that
        // already existed, and every one created since is seeded here, pre-spawn.
        s.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        let pid = s
            .participant_by_slug("s1", "hands")
            .await
            .unwrap()
            .expect("ensure_session_roster seeds hands")
            .id;

        let post = |kind: MessageKind, body: &'static str| {
            let s = &s;
            async move {
                s.post_to_channel("s1", "participant", Some("hands"), kind.as_str(), body, None)
                    .await
                    .unwrap();
            }
        };

        post(MessageKind::ToolUse, r#"{"name":"read","args":{}}"#).await;
        post(MessageKind::Text, "found the breaker").await;
        post(MessageKind::ToolResult, r#"{"output":"ok"}"#).await;
        post(MessageKind::Text, "and it keys off a token set").await;
        // AFTER the last prose row, so the watermark below cannot simply be
        // "the newest row this participant wrote".
        post(MessageKind::ToolUse, r#"{"name":"read","args":{}}"#).await;

        let (text, newest) = s
            .participant_text_since(pid, 0, 64)
            .await
            .unwrap()
            .expect("the participant wrote prose");
        assert_eq!(
            text, "found the breaker\nand it keys off a token set",
            "prose only, joined oldest-first"
        );

        assert!(
            s.participant_text_since(pid, newest, 64).await.unwrap().is_none(),
            "the watermark is the newest PROSE row — the tool call past it is not new prose"
        );

        let (tail, _) = s
            .participant_text_since(pid, 0, 1)
            .await
            .unwrap()
            .expect("capped, not empty");
        assert_eq!(
            tail, "and it keys off a token set",
            "the cap keeps the NEWEST rows: taking the oldest instead would leave a long \
             turn's remainder to smear into the next comparison"
        );
    }

    #[tokio::test]
    async fn count_user_messages_counts_text_only_and_per_session() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s-1", "S", None).await.unwrap();
        s.create_session("s-2", "Other", None).await.unwrap();

        // Two real user prompts (incl. an OOB answer, stored the same way)…
        s.insert_user_message("s-1", MessageKind::Text, "task")
            .await
            .unwrap();
        s.insert_user_message("s-1", MessageKind::Text, "oob answer")
            .await
            .unwrap();
        // …plus host rows (`origin = "system"`, kind phase_change /
        // system_notice) that must NOT count…
        s.post_to_channel("s-1", "system", None, MessageKind::PhaseChange.as_str(), "Plan", None)
            .await
            .unwrap();
        s.post_to_channel("s-1", "system", None, MessageKind::SystemNotice.as_str(), "nudged", None)
            .await
            .unwrap();
        // …plus agent text and another session's user text (both excluded).
        s.post_to_channel("s-1", "participant", Some("hands"), MessageKind::Text.as_str(), "ack", None)
            .await
            .unwrap();
        s.insert_user_message("s-2", MessageKind::Text, "elsewhere")
            .await
            .unwrap();

        assert_eq!(s.count_user_messages("s-1").await.unwrap(), 2);
        assert_eq!(s.count_user_messages("s-2").await.unwrap(), 1);
        assert_eq!(s.count_user_messages("s-none").await.unwrap(), 0);
    }

    /// The count reads the rows it counts, not the session's whole history
    /// (feedback #271). Pins the PLAN over the production string: the text
    /// rows without a participant within the session's span, then the
    /// session's own among them, both from an index alone, then those rows.
    #[tokio::test]
    async fn the_user_message_count_does_not_walk_the_session() {
        let s = Storage::memory().await.unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", super::count_user_messages_sql());
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&sql).bind("s1").fetch_all(s.pool()).await.unwrap();
        let steps: Vec<&str> = rows.iter().map(|r| r.3.as_str()).collect();
        let at = |table: &str, how: &str| {
            steps
                .iter()
                .position(|step| step.contains(table) && step.contains(how))
                .unwrap_or_else(|| panic!("no step `{table} … {how}` in: {steps:?}"))
        };
        let spoken = at(
            "spoken",
            "COVERING INDEX idx_messages_participant_kind_id (participant_id=? AND kind=? AND id>? AND id<?)",
        );
        let own = at("own", "COVERING INDEX idx_messages_session_id (session_id=? AND id=?");
        let line = at("line", "INTEGER PRIMARY KEY (rowid=?)");
        assert!(spoken < own && own < line, "the order is the point, got: {steps:?}");
        assert!(steps.iter().all(|step| !step.contains("SCAN")), "a whole table is read: {steps:?}");
    }

    /// It counts what the plain query counts, whatever stands between a
    /// session's rows: other sessions, host rows, agents' lines with and
    /// without a participant, a session whose few rows span all the others.
    /// One difference is meant: an agent whose slug is `user` is not the user.
    #[tokio::test]
    async fn the_user_message_count_is_the_plain_one_in_a_mixed_channel() {
        let s = Storage::memory().await.unwrap();
        for id in ["wide", "a", "b", "silent"] {
            s.create_session(id, id, None).await.unwrap();
        }
        s.ensure_session_roster("a", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        s.insert_user_message("wide", MessageKind::Text, "first").await.unwrap();
        for round in 0..5 {
            for id in ["a", "b"] {
                s.insert_user_message(id, MessageKind::Text, "typed").await.unwrap();
                // Mapped to a participant in "a", to none in "b".
                for kind in [MessageKind::Text, MessageKind::ToolUse] {
                    s.post_to_channel(id, "participant", Some("hands"), kind.as_str(), "said", None).await.unwrap();
                }
                s.post_to_channel(id, "system", None, MessageKind::SystemNotice.as_str(), "nudged", None).await.unwrap();
            }
            if round == 2 {
                s.insert_user_message("b", MessageKind::Text, "once more").await.unwrap();
            }
        }
        s.post_to_channel("silent", "participant", Some("hands"), MessageKind::Text.as_str(), "alone", None).await.unwrap();
        // A host row of kind text is written as the user's, and both count it.
        s.post_to_channel("b", "system", None, MessageKind::Text.as_str(), "from the host", None).await.unwrap();
        s.insert_user_message("wide", MessageKind::Text, "last").await.unwrap();
        let without: Vec<(String, i64)> = sqlx::query_as(
            "SELECT session_id, count(*) FROM messages WHERE author = 'hands' AND participant_id IS NULL GROUP BY session_id ORDER BY session_id",
        ).fetch_all(s.pool()).await.unwrap();
        assert_eq!(without, [("b".to_string(), 10), ("silent".to_string(), 1)], "the mix is not what this test is about");

        for (id, expected) in [("wide", 2), ("a", 5), ("b", 7), ("silent", 0), ("unknown", 0)] {
            let plain: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE session_id = ? AND author = 'user' AND kind = 'text'")
                .bind(id).fetch_one(s.pool()).await.unwrap();
            assert_eq!((plain, s.count_user_messages(id).await.unwrap()), (expected, expected as u64), "session {id}");
        }

        // An agent's row under the slug `user` names its participant.
        sqlx::query("UPDATE messages SET author = 'user' WHERE session_id = 'a' AND author = 'hands'").execute(s.pool()).await.unwrap();
        assert_eq!(s.count_user_messages("a").await.unwrap(), 5);
    }

    #[tokio::test]
    async fn insert_message_still_writes_an_rfc3339_z_timestamp() {
        // Delegating to `post_to_channel` moved where `created_at` comes from,
        // and that method wrote SQLite's `datetime('now')` — a ZONE-LESS
        // `2026-08-06 11:22:33`. The regression would have been silent in both
        // directions: the frontend parses a zone-less string as LOCAL time (the
        // staleness hallucination `storage::time` exists to prevent), and
        // `has_message_from_other_participant_since` is a STRING compare
        // against an RFC3339-Z bound, so it would have gone permanently false
        // for a same-day bound and quietly disarmed the findings re-raise
        // turn-evidence guard.
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "S", None).await.unwrap();
        s.post_to_channel("s1", "participant", Some("hands"), MessageKind::Text.as_str(), "work", None)
            .await
            .unwrap();

        let rows = s.messages_for_session("s1", None).await.unwrap();
        let ts = rows[0].created_at.clone();
        assert!(ts.contains('T') && ts.ends_with('Z'), "expected RFC3339-Z, got {ts}");
        chrono::DateTime::parse_from_rfc3339(&ts).expect("created_at must parse as RFC3339");

        // The comparison that actually breaks, derived from the row itself so
        // it needs no wall clock: midnight of the row's own day. ' ' (0x20)
        // sorts BEFORE 'T' (0x54), so a zone-less `created_at` reads as EARLIER
        // than midnight of the same day and this goes false.
        let midnight = format!("{}T00:00:00.000Z", &ts[..10]);
        assert!(
            s.has_message_from_other_participant_since("s1", "eyes", &midnight)
                .await
                .unwrap(),
            "a row written today must read as after today's midnight ({ts} vs {midnight})"
        );
    }

    #[tokio::test]
    async fn insert_message_returns_a_receipt_for_the_row_it_wrote() {
        // The point of the convergence: the participant pump's per-chunk write is now
        // receipt-bearing, so B5's receipt-gated send needs neither a second
        // row nor a re-read of the row to obtain one. Asserted against the
        // PERSISTED row rather than the arguments — a receipt that can diverge
        // from its row is exactly the lie the type exists to rule out.
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "S", None).await.unwrap();
        let pm = s
            .post_to_channel("s1", "participant", Some("hands"), MessageKind::Text.as_str(), "work", None)
            .await
            .unwrap();

        let rows = s.messages_for_session("s1", None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(pm.message_id(), rows[0].id);
        assert_eq!(pm.session_id(), rows[0].session_id);
        assert_eq!(pm.body(), rows[0].content);
        assert_eq!(pm.envelope(), None, "the legacy shape carries no envelope");

        // A user row is the only arm now — `insert_user_message` writes
        // `origin = "user"` unconditionally — and it still returns
        // a receipt for its own row — there is no receipt-less variant to fall
        // through to, which is the point of deleting the id-only shim: it took
        // the same argument list, so swapping it in would have compiled
        // silently and dropped the receipt with no diagnostic.
        let user = s
            .insert_user_message("s1", MessageKind::Text, "reply")
            .await
            .unwrap();
        let rows = s.messages_for_session("s1", None).await.unwrap();
        assert_eq!(rows[1].id, user.message_id());
        assert_eq!(rows[1].author, "user");
        assert_eq!(user.body(), "reply");
    }
}
