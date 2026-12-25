//! What a participant itself said, read apart from its tool traffic: its own
//! text and the halts it declared, whose reasons are its closing words. A
//! working Driver writes hundreds of tool rows between two lines, so a page of
//! the channel's newest rows ([`Storage::messages_tail`]) can hold neither.

use super::*;
use std::collections::BTreeMap;

/// How many of a participant's newest tool calls are looked through for halts.
pub const HALT_CALLS_LOOKED_THROUGH: i64 = 20_000;
/// How many of a participant's rows after a halt's call are looked through for
/// its result, which stands right behind it. An interrupted call has none.
const RESULT_WITHIN: i64 = 50;

/// The columns of a [`Message`], and the index both reads seek by
/// (`idx_messages_participant_kind_id`, migration 0066).
const COLUMNS: &str = "id, session_id, author, kind, content, created_at";

/// What the participants said, oldest first.
#[derive(Debug, Clone, Default)]
pub struct OwnLines {
    /// Their text rows, and each halt's call with its result: a refused halt
    /// is told by its result, as in the channel.
    pub rows: Vec<Message>,
    /// Older lines were left out: nothing before the first row was read.
    pub more: bool,
}

/// How far back [`Storage::own_lines`] reads.
#[derive(Debug, Clone, Copy)]
pub struct OwnLinesPage {
    pub texts: i64,
    pub halts: i64,
    /// [`HALT_CALLS_LOOKED_THROUGH`], but for a test.
    pub calls: i64,
}

impl Storage {
    /// The newest lines of `participants` (one session's): their text but for a
    /// pass, which says nothing, and the halts among it. Where the text is
    /// whole the halts count from the session's start. One edge for both: what
    /// is older than the first row that was read of either is left out.
    pub async fn own_lines(&self, participants: &[i64], page: OwnLinesPage) -> Result<OwnLines> {
        let mut texts = self.own_texts(participants, page.texts + 1).await?;
        // The oldest row that was read is the edge: `edge` is the first id in.
        let mut edge = 0;
        if texts.len() as i64 > page.texts {
            texts.truncate(page.texts as usize);
            edge = texts.last().map_or(0, |m| m.id);
        }

        let mut halts: Vec<(i64, Message)> = Vec::new();
        for id in participants {
            let last_looked_at: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM messages WHERE participant_id = ? AND kind = 'tool_use' AND id > ? \
                 ORDER BY id DESC LIMIT 1 OFFSET ?",
            )
            .bind(id)
            .bind(edge)
            .bind(page.calls)
            .fetch_optional(&self.pool)
            .await?;
            edge = edge.max(last_looked_at.map_or(0, |id| id + 1));
            let calls = sqlx::query_as::<_, Message>(&format!(
                "SELECT {COLUMNS} FROM messages WHERE participant_id = ? AND kind = 'tool_use' AND id >= ? \
                 AND (instr(content, 'halt\"') > 0 OR instr(content, 'mark_awaiting_user\"') > 0) ORDER BY id DESC"
            ))
            .bind(id)
            .bind(edge)
            .fetch_all(&self.pool)
            .await?;
            // The words can stand in any call's arguments.
            halts.extend(calls.into_iter().filter(|m| halt_call(&m.content).is_some()).map(|m| (*id, m)));
        }
        halts.sort_by_key(|(_, m)| std::cmp::Reverse(m.id));
        if halts.len() as i64 > page.halts {
            halts.truncate(page.halts as usize);
            edge = edge.max(halts.last().map_or(0, |(_, m)| m.id));
        }

        // By id, each once.
        let mut rows: BTreeMap<i64, Message> = texts.into_iter().map(|m| (m.id, m)).collect();
        for (id, call) in halts {
            if call.id >= edge {
                let of = halt_call(&call.content).unwrap_or_default();
                if let Some(result) = self.result_of(id, call.id, &of).await? {
                    rows.insert(result.id, result);
                }
                rows.insert(call.id, call);
            }
        }
        rows.retain(|id, _| *id >= edge);
        Ok(OwnLines { rows: rows.into_values().collect(), more: edge > 0 })
    }

    /// The last line of `participants`, as [`Self::own_lines`] gives it: their
    /// newest text and the halts since, any of which can have been refused.
    pub async fn last_own_line(&self, participants: &[i64]) -> Result<Vec<Message>> {
        let page = OwnLinesPage { texts: 1, halts: 8, calls: HALT_CALLS_LOOKED_THROUGH };
        let rows = self.own_lines(participants, page).await?.rows;
        // So long at work that the edge has passed it: it is the last all the same.
        if rows.is_empty() {
            return self.own_texts(participants, 1).await;
        }
        Ok(rows)
    }

    /// The newest `limit` texts of `participants` that are no pass, newest first.
    async fn own_texts(&self, participants: &[i64], limit: i64) -> Result<Vec<Message>> {
        let mut texts: Vec<Message> = Vec::new();
        for id in participants {
            texts.extend(
                sqlx::query_as::<_, Message>(&format!(
                    "SELECT {COLUMNS} FROM messages WHERE participant_id = ? AND kind = 'text' AND content <> ? \
                     ORDER BY id DESC LIMIT ?"
                ))
                .bind(id)
                .bind(crate::core::pump::PASS_NOTICE)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
            );
        }
        texts.sort_by_key(|m| std::cmp::Reverse(m.id));
        texts.truncate(limit as usize);
        Ok(texts)
    }

    /// The result of a call, when it stands among the rows right behind it.
    async fn result_of(&self, participant: i64, call: i64, tool_use_id: &str) -> Result<Option<Message>> {
        if tool_use_id.is_empty() {
            return Ok(None);
        }
        Ok(sqlx::query_as::<_, Message>(&format!(
            "SELECT * FROM (SELECT {COLUMNS} FROM messages WHERE participant_id = ? AND kind = 'tool_result' AND id > ? \
             ORDER BY id LIMIT ?) WHERE instr(content, ?) > 0 ORDER BY id LIMIT 1"
        ))
        .bind(participant)
        .bind(call)
        .bind(RESULT_WITHIN)
        .bind(tool_use_id)
        .fetch_optional(&self.pool)
        .await?)
    }
}

/// The `tool_use_id` of a call that declares a halt (empty without one), under
/// whatever server name the harness gave the tool; `None` for any other call.
fn halt_call(content: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Call {
        name: String,
        #[serde(default)]
        tool_use_id: String,
    }
    let call: Call = serde_json::from_str(content).ok()?;
    matches!(call.name.rsplit("__").next(), Some("halt" | "mark_awaiting_user")).then_some(call.tool_use_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::pump::PASS_NOTICE;

    const PAGE: OwnLinesPage = OwnLinesPage { texts: 200, halts: 200, calls: HALT_CALLS_LOOKED_THROUGH };

    async fn fixture() -> (Storage, i64) {
        let s = Storage::memory().await.unwrap();
        s.create_session("d", "a Driver", None).await.unwrap();
        s.ensure_session_roster("d", 2).await.unwrap();
        let driver = sqlx::query_scalar("SELECT id FROM session_participants WHERE session_id = 'd' AND slug = 'hands'")
            .fetch_one(s.pool())
            .await
            .unwrap();
        (s, driver)
    }

    async fn post(s: &Storage, by: &str, kind: &str, content: &str) -> i64 {
        s.post_to_channel("d", "participant", Some(by), kind, content, None).await.unwrap().message_id()
    }
    async fn call(s: &Storage, name: &str, id: &str, reason: &str) -> i64 {
        let row = serde_json::json!({"input": {"reason": reason}, "name": name, "tool_use_id": id});
        post(s, "hands", "tool_use", &row.to_string()).await
    }
    async fn result(s: &Storage, id: &str, is_error: bool) -> i64 {
        let row = serde_json::json!({"content": "x", "is_error": is_error, "tool_use_id": id});
        post(s, "hands", "tool_result", &row.to_string()).await
    }
    fn ids(rows: &[Message]) -> Vec<i64> {
        rows.iter().map(|m| m.id).collect()
    }
    const HALT: &str = "mcp__bot-hq-signaling__halt";
    const AWAITING: &str = "mcp__bot-hq-signaling__mark_awaiting_user";

    /// The defect (the seventh look's F1): after a few hundred tool rows a page
    /// of the channel's newest rows held nothing the Driver had said.
    #[tokio::test]
    async fn five_hundred_tool_rows_push_out_neither_a_line_nor_a_halt() {
        let (s, driver) = fixture().await;
        let said = post(&s, "hands", "text", "On it.").await;
        post(&s, "hands", "text", PASS_NOTICE).await;
        post(&s, "eyes", "text", "Another participant's line.").await;
        let halt = call(&s, AWAITING, "h1", "Waiting on CI.").await;
        let done = result(&s, "h1", false).await;
        for i in 0..250 {
            call(&s, "Bash", &format!("b{i}"), "rg 'halt\"' and mark_awaiting_user\"").await;
            result(&s, &format!("b{i}"), false).await;
        }
        let lines = s.own_lines(&[driver], PAGE).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![said, halt, done], false));
        assert_eq!(ids(&s.last_own_line(&[driver]).await.unwrap()), [said, halt, done]);
        assert!(s.own_lines(&[], PAGE).await.unwrap().rows.is_empty());
    }

    /// Where the text is whole, the halts before it count as well: a Driver
    /// that only ever halted has said something.
    #[tokio::test]
    async fn a_halt_with_no_text_is_a_line_and_comes_with_its_refusal() {
        let (s, driver) = fixture().await;
        let first = call(&s, HALT, "h1", "Done.").await;
        let lines = s.own_lines(&[driver], PAGE).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![first], false), "a call without a result yet");
        let ok = result(&s, "h1", false).await;
        let refused = call(&s, HALT, "h2", "Waiting for a peer.").await;
        let refusal = result(&s, "h2", true).await;
        let text = post(&s, "hands", "text", "Then this.").await;
        let lines = s.own_lines(&[driver], PAGE).await.unwrap();
        assert_eq!(ids(&lines.rows), [first, ok, refused, refusal, text]);
    }

    /// One edge for text and halts, whichever read was cut, and it is said.
    #[tokio::test]
    async fn what_is_older_than_the_edge_is_left_out_and_said_to_exist() {
        let (s, driver) = fixture().await;
        call(&s, HALT, "h0", "Before.").await;
        let one = post(&s, "hands", "text", "one").await;
        let two = post(&s, "hands", "text", "two").await;
        let halt = call(&s, HALT, "h1", "Between.").await;
        let three = post(&s, "hands", "text", "three").await;
        // The texts are cut: no halt older than the oldest of them.
        let lines = s.own_lines(&[driver], OwnLinesPage { texts: 2, ..PAGE }).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![two, halt, three], true));
        // The search for halts ends: no text from before the last call it read.
        for i in 0..3 {
            call(&s, "Bash", &format!("b{i}"), "ls").await;
        }
        let lines = s.own_lines(&[driver], OwnLinesPage { calls: 4, ..PAGE }).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![one, two, halt, three], true));
        let lines = s.own_lines(&[driver], OwnLinesPage { calls: 3, ..PAGE }).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![three], true));
        // Every call was looked through: nothing is missing.
        let lines = s.own_lines(&[driver], OwnLinesPage { calls: 5, ..PAGE }).await.unwrap();
        assert_eq!((lines.rows.len(), lines.more), (5, false));
        // More halts than asked for.
        let lines = s.own_lines(&[driver], OwnLinesPage { halts: 1, ..PAGE }).await.unwrap();
        assert_eq!((ids(&lines.rows), lines.more), (vec![halt, three], true));
        // Two of a session's participants are one list.
        let eyes: i64 = sqlx::query_scalar("SELECT id FROM session_participants WHERE slug = 'eyes'").fetch_one(s.pool()).await.unwrap();
        let theirs = post(&s, "eyes", "text", "four").await;
        let lines = s.own_lines(&[driver, eyes], OwnLinesPage { texts: 2, ..PAGE }).await.unwrap();
        assert_eq!(ids(&lines.rows), [three, theirs]);
    }

    /// Both reads seek by the participant's index; neither walks a session.
    #[tokio::test]
    async fn the_reads_use_the_participants_index() {
        let (s, driver) = fixture().await;
        for sql in [
            format!("SELECT {COLUMNS} FROM messages WHERE participant_id = {driver} AND kind = 'text' AND content <> 'x' ORDER BY id DESC LIMIT 9"),
            format!("SELECT id FROM messages WHERE participant_id = {driver} AND kind = 'tool_use' AND id > 0 ORDER BY id DESC LIMIT 1 OFFSET 9"),
        ] {
            let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&format!("EXPLAIN QUERY PLAN {sql}")).fetch_all(s.pool()).await.unwrap();
            let plan: String = plan.into_iter().map(|r| r.3).collect::<Vec<_>>().join("; ");
            assert!(plan.contains("idx_messages_participant_kind_id") && !plan.contains("TEMP B-TREE"), "{plan}");
        }
    }
}
