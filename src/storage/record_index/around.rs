//! A session's chat around one place, for the page a message's hit opens on:
//! read from the record, masked like a hit. It needs no index.

use super::build::{millis, off_thread};
use super::*;

/// The most rows one read takes on a side, and about how much text.
pub const SIDE: usize = 50;
const SIDE_BYTES: i64 = 1_000_000;

/// Where to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    /// Around this message, with it.
    Message(i64),
    /// Around a moment, as the record writes times.
    Moment(String),
    /// The rows before this message, or after it.
    Before(i64),
    After(i64),
}

/// One row of the chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub id: i64,
    pub author: String,
    pub kind: String,
    pub content: String,
    pub created_at: String,
}

/// Rows in the order of the chat, and whether there are more on each side that
/// was read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lines {
    pub lines: Vec<Line>,
    pub older: bool,
    pub newer: bool,
}

type Row = (i64, String, String, String, String, bool);

/// The rows on one side of `id`, the nearest first, and whether more follow.
/// The nearest row is read however large it is.
async fn side(record: &sqlx::SqlitePool, session: &str, id: i64, older: bool) -> Result<(Vec<Row>, bool), Trouble> {
    let (is, order) = if older { ("<=", "DESC") } else { (">", "ASC") };
    let sql = format!(
        "WITH near AS (SELECT id, octet_length(content) AS bytes FROM messages \
                       WHERE session_id = ?1 AND id {is} ?2 ORDER BY id {order} LIMIT ?3), \
              sized AS (SELECT id, SUM(bytes) OVER (ORDER BY id {order}) - bytes AS nearer FROM near) \
         SELECT m.id, m.author, m.kind, m.content, m.created_at, \
                EXISTS (SELECT 1 FROM session_user_words w \
                        WHERE w.session_id = m.session_id AND w.message_id = m.id AND w.text = m.content), \
                (SELECT COUNT(*) FROM near) \
         FROM sized JOIN messages m ON m.id = sized.id WHERE sized.nearer < ?4 ORDER BY m.id {order}"
    );
    let read: Vec<(i64, String, String, String, String, bool, i64)> = sqlx::query_as(&sql)
        .bind(session)
        .bind(id)
        .bind(SIDE as i64 + 1)
        .bind(SIDE_BYTES)
        .fetch_all(record)
        .await
        .record("reading the chat around a hit")?;
    // One row more than is shown was looked at: it says whether more follow.
    let more = read.first().is_some_and(|r| r.6 as usize > SIDE.min(read.len()));
    let rows = read.into_iter().take(SIDE).map(|(id, author, kind, content, at, typed, _)| (id, author, kind, content, at, typed));
    Ok((rows.collect(), more))
}

impl RecordIndex {
    /// The chat of `session` at `spot`. What the user typed stands as he typed
    /// it; everything else is masked, for a row can be older than bot-hq's
    /// masking of what it stores.
    pub async fn around(&self, record: &sqlx::SqlitePool, session: &str, spot: Spot) -> Result<Lines, Trouble> {
        // The last row of the older side: the message itself stands on it.
        let last = match &spot {
            Spot::Message(id) | Spot::After(id) => *id,
            Spot::Before(id) => *id - 1,
            Spot::Moment(at) => {
                // As times: a row can be written in another form than the moment.
                let (written, asked) = (millis("created_at"), millis("?"));
                let sql = format!("SELECT id FROM messages WHERE session_id = ? AND {written} >= {asked} ORDER BY {written}, id LIMIT 1");
                let first: Option<i64> = sqlx::query_scalar(&sql)
                    .bind(session)
                    .bind(at)
                    .fetch_optional(record)
                    .await
                    .record("reading the chat around a hit")?;
                first.unwrap_or(i64::MAX)
            }
        };
        let (mut rows, older) = match spot {
            Spot::After(_) => (Vec::new(), false),
            _ => side(record, session, last, true).await?,
        };
        rows.reverse();
        let mut newer = false;
        if !matches!(spot, Spot::Before(_)) {
            let (after, more) = side(record, session, last, false).await?;
            rows.extend(after);
            newer = more;
        }
        let mask = self.mask;
        let line = move |(id, author, kind, content, created_at, typed): Row| {
            let content = if typed { content } else { mask(&content).into_owned() };
            Line { id, author, kind, content, created_at }
        };
        let lines = off_thread(move || rows.into_iter().map(line).collect()).await?;
        Ok(Lines { lines, older, newer })
    }
}
