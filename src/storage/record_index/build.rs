//! The indexer: one background task that makes the index and then follows the
//! record.
//!
//! Work is done in batches of at most [`BATCH_ROWS`] rows or [`BATCH_BYTES`]
//! bytes. A batch reads from the record in statements of their own (no read
//! transaction stays open, so the record's write-ahead log can always be
//! checkpointed), masks off the async threads, and writes the rows together
//! with the mark that says how far it came. So a stop at any point leaves an
//! index that is right as far as its mark, and the next start goes on there.

use super::parts::{self, CardRow};
use super::query::Kind;
use super::*;
use sqlx::{FromRow, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

const BATCH_ROWS: usize = 500;
const BATCH_BYTES: i64 = 1_000_000;
/// How often the record is looked at for something new.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// A sweep over documents, cards and files waits this many times as long as the
/// last one took: under 1 % of one core.
const SWEEP_REST: u32 = 100;
/// Between deleting the file and making it again. bot-hq waits for its own
/// connections to close; one that failed while it was opened is closed by
/// sqlx on a thread of its own, a moment later.
const REMAKE_REST: Duration = Duration::from_secs(1);
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_LAST: Duration = Duration::from_secs(600);

/// The kinds of messages that are searched. Tool calls and their results are
/// not, nor boot and phase rows.
pub(super) const KINDS: &str = "('text', 'system_notice', 'system_prompt')";

/// `sql` (a time as the record writes it) in milliseconds.
pub(super) fn millis(sql: &str) -> String {
    format!("CAST(ROUND(COALESCE(unixepoch({sql}, 'subsec'), 0) * 1000) AS INTEGER)")
}

/// One row for the index.
struct Entry {
    row: i64,
    /// Its session; for a file of the Library its project. The kind of the row
    /// says which, never this text.
    session: String,
    at: i64,
    who: Who,
    /// The document's, card's or file's own id; none for a message.
    source: Option<i64>,
    part: i64,
    text: String,
}

/// A document as the index was made from it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DocState {
    slug: String,
    updated_at: String,
    bytes: i64,
}

/// A file of the Library as the index was made from it: where its sections stand
/// in the Library's own index, and what tells another state of it. They are
/// written in one transaction, so their numbers follow each other. A file that
/// changed has another time; the last one's numbers can be given again.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct FileState {
    pub first: i64,
    pub last: i64,
    pub sections: i64,
    pub bytes: i64,
    pub changed: String,
}

/// The sections of one file, in their order. None when they are not `state` any
/// more.
pub(super) async fn sections_of<'e>(
    record: impl sqlx::Executor<'e, Database = Sqlite>,
    project: &str,
    path: &str,
    state: &FileState,
) -> sqlx::Result<Option<Vec<(String, String)>>> {
    let read: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT heading_path, body, COALESCE(mtime, '') FROM cl_atoms WHERE rowid >= ? AND rowid <= ? AND project_id = ? AND file_path = ? ORDER BY rowid",
    )
    .bind(state.first)
    .bind(state.last)
    .bind(project)
    .bind(path)
    .fetch_all(record)
    .await?;
    let bytes: usize = read.iter().map(|(_, body, _)| body.len()).sum();
    let same = read.len() as i64 == state.sections && bytes as i64 == state.bytes && read.iter().all(|(.., changed)| *changed == state.changed);
    Ok(same.then(|| read.into_iter().map(|(heading, body, _)| (heading, body)).collect()))
}

#[derive(sqlx::FromRow)]
struct MessageRow {
    id: i64,
    session_id: String,
    origin: Option<String>,
    author: String,
    content: String,
    at: i64,
}

/// What was indexed, for the log: counts only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub messages: u64,
    pub documents: u64,
    pub parts: u64,
    pub cards: u64,
    pub files: u64,
    pub text_bytes: u64,
}

/// The indexer's own state and its two connections.
pub struct Indexer {
    record: SqliteConnection,
    index: SqliteConnection,
    mask: Mask,
    /// The last message indexed, and the last entry of the user's own words
    /// applied. Stored with the rows.
    message: i64,
    words: i64,
    /// The row number the next part of a document gets, and of a file, stored
    /// too: none is given twice, for the window can still hold the numbers of an
    /// earlier answer.
    next_part: i64,
    next_file_part: i64,
    pub complete: bool,
    /// The messages that hold exactly what the user typed, by the record of
    /// his own words; how far that record is read; its first message.
    typed: HashSet<i64>,
    words_read: i64,
    first_words: Option<i64>,
    /// Messages indexed before their entry in that record was there.
    late: Vec<i64>,
    /// The messages that are a Driver's directions, and how far they are read.
    directions: HashSet<i64>,
    directions_read: i64,
    sessions: HashMap<String, i64>,
    documents: HashMap<i64, DocState>,
    cards: BTreeMap<i64, i64>,
    /// The last card the sweep that runs has passed, and the last one there was
    /// when it began; none between two sweeps.
    card: Option<(i64, i64)>,
    /// The Library's files by project and path, with the index's number of each.
    files: HashMap<(String, String), (i64, FileState)>,
    pub counts: Counts,
}

const SCHEMA: &[&str] = &[
    "CREATE TABLE mark (one INTEGER PRIMARY KEY CHECK (one = 1), derivation INTEGER NOT NULL, record_schema INTEGER NOT NULL, \
     message INTEGER NOT NULL, message_print TEXT, words INTEGER NOT NULL, next_part INTEGER NOT NULL, next_file_part INTEGER NOT NULL, complete INTEGER NOT NULL)",
    // Sessions, and the projects of the Library's files: one number can stand for
    // both, and the kind of the row that holds it says which is meant.
    "CREATE TABLE sess (n INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE)",
    "CREATE TABLE item (id INTEGER PRIMARY KEY, sess INTEGER NOT NULL, at INTEGER NOT NULL, who INTEGER NOT NULL, source INTEGER, part INTEGER NOT NULL)",
    "CREATE INDEX item_source ON item(source) WHERE source IS NOT NULL",
    "CREATE TABLE doc (id INTEGER PRIMARY KEY, slug TEXT NOT NULL, updated_at TEXT NOT NULL, bytes INTEGER NOT NULL)",
    "CREATE TABLE card (id INTEGER PRIMARY KEY, state INTEGER NOT NULL)",
    "CREATE TABLE file (id INTEGER PRIMARY KEY, project TEXT NOT NULL, path TEXT NOT NULL, first INTEGER NOT NULL, last INTEGER NOT NULL, \
     sections INTEGER NOT NULL, bytes INTEGER NOT NULL, changed TEXT NOT NULL, UNIQUE (project, path))",
];

/// What identifies the message a mark names: a copy of the record put back
/// from another day has another one there, or none.
const PRINT: &str = "SELECT created_at || '|' || kind || '|' || octet_length(content) || '|' || substr(content, 1, 1000) FROM messages WHERE id = ?";

fn printed(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

impl Indexer {
    /// Open the record and the index, and make the index's tables if the file
    /// is new. A file of another version or another record is refused with
    /// `remake`, both connections closed.
    pub async fn open(record: &Path, file: &Path, mask: Mask) -> Result<Self, Trouble> {
        let record = read_options(record).connect().await.record("opening the record")?;
        let index = match index_options(file).create_if_missing(true).connect().await.index("opening the index") {
            Ok(index) => index,
            Err(trouble) => {
                let _ = record.close().await;
                return Err(trouble);
            }
        };
        let mut indexer = Self {
            record,
            index,
            mask,
            message: 0,
            words: 0,
            next_part: FIRST_PART,
            next_file_part: FIRST_LIBRARY,
            complete: false,
            typed: HashSet::new(),
            words_read: 0,
            first_words: None,
            late: Vec::new(),
            directions: HashSet::new(),
            directions_read: 0,
            sessions: HashMap::new(),
            documents: HashMap::new(),
            cards: BTreeMap::new(),
            card: None,
            files: HashMap::new(),
            counts: Counts::default(),
        };
        match indexer.take_up().await {
            Ok(()) => Ok(indexer),
            Err(trouble) => {
                indexer.close().await;
                Err(trouble)
            }
        }
    }

    /// Close both connections and wait for it. One that is only dropped is
    /// closed later, and the last to close deletes the log's files by name:
    /// by then they can be the next index's.
    pub async fn close(self) {
        let _ = self.index.close().await;
        let _ = self.record.close().await;
    }

    /// Go on where the file stands, or begin it.
    async fn take_up(&mut self) -> Result<(), Trouble> {
        let (record, index) = (&mut self.record, &mut self.index);
        let record_schema: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations")
            .fetch_one(&mut *record)
            .await
            .record("reading the record's version")?;
        let step = "reading the index's mark";
        let format: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&mut *index).await.index(step)?;
        let tables: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master").fetch_one(&mut *index).await.index(step)?;
        if tables == 0 {
            let step = "making the index's tables";
            let mut tx = index.begin().await.index(step)?;
            let words = format!("CREATE VIRTUAL TABLE fts USING fts5(text, content = '', contentless_delete = 1, tokenize = \"{TOKENIZE}\")");
            for sql in SCHEMA.iter().copied().chain([words.as_str()]) {
                sqlx::query(sql).execute(&mut *tx).await.index(step)?;
            }
            sqlx::query("INSERT INTO mark VALUES (1, ?, ?, 0, NULL, 0, ?, ?, 0)")
                .bind(parts::DERIVATION)
                .bind(record_schema)
                .bind(FIRST_PART)
                .bind(FIRST_LIBRARY)
                .execute(&mut *tx)
                .await
                .index(step)?;
            sqlx::query(&format!("PRAGMA user_version = {FORMAT}")).execute(&mut *tx).await.index(step)?;
            tx.commit().await.index(step)?;
        } else if format != FORMAT {
            return Err(Trouble::remake("the index is of another version"));
        }
        let mark = sqlx::query("SELECT derivation, record_schema, message, message_print, words, next_part, next_file_part, complete FROM mark")
            .fetch_optional(&mut *index)
            .await
            .index(step)?
            .ok_or_else(|| Trouble::remake(step))?;
        // A migration can rewrite stored text, and new rules of masking or
        // cutting make other words and parts: both start over.
        if mark.get::<i64, _>("derivation") != parts::DERIVATION || mark.get::<i64, _>("record_schema") != record_schema {
            return Err(Trouble::remake("the record or the rules changed"));
        }
        let message: i64 = mark.get("message");
        if message > 0 {
            let there: Option<String> = sqlx::query_scalar(PRINT).bind(message).fetch_optional(&mut *record).await.record("comparing the mark")?;
            if there.as_deref().map(printed) != mark.get::<Option<String>, _>("message_print") {
                return Err(Trouble::remake("the index is of another record"));
            }
        }
        let sessions: Vec<(String, i64)> = sqlx::query_as("SELECT id, n FROM sess").fetch_all(&mut *index).await.index(step)?;
        let documents: Vec<(i64, String, String, i64)> =
            sqlx::query_as("SELECT id, slug, updated_at, bytes FROM doc").fetch_all(&mut *index).await.index(step)?;
        let cards: Vec<(i64, i64)> = sqlx::query_as("SELECT id, state FROM card").fetch_all(&mut *index).await.index(step)?;
        let files = sqlx::query("SELECT id, project, path, first, last, sections, bytes, changed FROM file").fetch_all(&mut *index).await.index(step)?;
        self.message = message;
        self.words = mark.get("words");
        self.next_part = mark.get("next_part");
        self.next_file_part = mark.get("next_file_part");
        self.complete = mark.get::<i64, _>("complete") != 0;
        self.sessions = sessions.into_iter().collect();
        self.documents = documents.into_iter().map(|(id, slug, updated_at, bytes)| (id, DocState { slug, updated_at, bytes })).collect();
        self.cards = cards.into_iter().collect();
        for file in &files {
            let state = FileState::from_row(file).index(step)?;
            self.files.insert((file.get("project"), file.get("path")), (file.get("id"), state));
        }
        Ok(())
    }

    /// How far the messages are, and the newest one there is.
    pub async fn progress(&mut self) -> Result<State, Trouble> {
        let last: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM messages")
            .fetch_one(&mut self.record)
            .await
            .record("reading the newest message")?;
        Ok(State::Building { done: self.message, last })
    }

    /// Changes when another connection wrote to the record. Only comparable on
    /// one connection, so it is this one's own.
    async fn version(&mut self) -> Result<i64, Trouble> {
        sqlx::query_scalar("PRAGMA data_version").fetch_one(&mut self.record).await.record("looking for something new")
    }

    /// The records that say whose words a message holds, as far as they are
    /// there. Read AFTER the messages: a direction is written with its message,
    /// so it is never missed, while the user's own words are recorded just after
    /// theirs. A message that was indexed before that is indexed again.
    async fn read_whose(&mut self) -> Result<(), Trouble> {
        let step = "reading whose words they are";
        let words: Vec<(i64, i64, bool)> = sqlx::query_as(
            "SELECT w.id, w.message_id, m.content IS NOT NULL AND w.text = m.content AND w.session_id = m.session_id \
             FROM session_user_words w LEFT JOIN messages m ON m.id = w.message_id WHERE w.id > ? ORDER BY w.id",
        )
        .bind(self.words_read)
        .fetch_all(&mut self.record)
        .await
        .record(step)?;
        for (id, message, typed) in words {
            self.first_words.get_or_insert(message);
            self.words_read = id;
            if typed {
                self.typed.insert(message);
                if id > self.words && message <= self.message {
                    self.late.push(message);
                }
            }
        }
        // As `session_direction.rs` reads them: a request id with a colon is a
        // watch's wake or a relayed peer message, not a direction.
        let directions: Vec<(i64, i64, bool)> =
            sqlx::query_as("SELECT rowid, message_id, instr(request_id, ':') = 0 FROM delegated_messages WHERE rowid > ? ORDER BY rowid")
                .bind(self.directions_read)
                .fetch_all(&mut self.record)
                .await
                .record(step)?;
        for (row, message, direction) in directions {
            self.directions_read = row;
            if direction {
                self.directions.insert(message);
            }
        }
        Ok(())
    }

    /// Whose a message is, and whether it stands as he typed it.
    fn whose(&self, row: &MessageRow) -> (Who, bool) {
        if self.typed.contains(&row.id) {
            return (Who::User, true);
        }
        if self.directions.contains(&row.id) {
            return (Who::Driver, false);
        }
        match row.origin.as_deref().unwrap_or(if row.author == "user" { "user" } else { "participant" }) {
            "participant" => (Who::Agent, false),
            // From before his own words were recorded: his as far as anyone
            // can tell, and masked, because nothing proves it.
            "user" if self.first_words.is_none_or(|first| row.id < first) => (Who::User, false),
            _ => (Who::Host, false),
        }
    }

    async fn messages(&mut self, which: String) -> Result<Vec<MessageRow>, Trouble> {
        let sql = format!(
            "SELECT id, session_id, origin, author, content, {} AS at FROM messages WHERE {which} AND kind IN {KINDS} ORDER BY id",
            millis("created_at")
        );
        sqlx::query_as(&sql).persistent(false).fetch_all(&mut self.record).await.record("reading messages")
    }

    /// Index the next batch of messages. False when there was nothing to do.
    pub async fn step(&mut self) -> Result<bool, Trouble> {
        // The rows' sizes first, so that one batch never holds much text.
        let sizes = format!(
            "SELECT id, CASE WHEN kind IN {KINDS} THEN octet_length(content) ELSE 0 END FROM messages WHERE id > ? ORDER BY id LIMIT {BATCH_ROWS}"
        );
        let ahead: Vec<(i64, i64)> = sqlx::query_as(&sizes).bind(self.message).fetch_all(&mut self.record).await.record("reading messages")?;
        let (mut last, mut bytes) = (self.message, 0);
        for (id, size) in ahead {
            if bytes > 0 && bytes + size > BATCH_BYTES {
                break;
            }
            (last, bytes) = (id, bytes + size);
        }
        let mut rows = if last > self.message { self.messages(format!("id > {} AND id <= {last}", self.message)).await? } else { Vec::new() };
        self.read_whose().await?;
        let again = std::mem::take(&mut self.late);
        if last == self.message && again.is_empty() {
            return Ok(false);
        }
        let fresh = rows.len();
        if !again.is_empty() {
            rows.extend(self.messages(format!("id IN ({})", list(&again))).await?);
        }
        let print: Option<String> = sqlx::query_scalar(PRINT).bind(last).fetch_optional(&mut self.record).await.record("reading messages")?;
        let whose: Vec<(Who, bool)> = rows.iter().map(|r| self.whose(r)).collect();
        let mask = self.mask;
        let entries = off_thread(move || {
            let entry = |(row, (who, typed)): (MessageRow, (Who, bool))| Entry {
                row: row.id,
                session: row.session_id,
                at: row.at,
                who,
                source: None,
                part: 0,
                text: if typed { row.content } else { mask(&row.content).into_owned() },
            };
            rows.into_iter().zip(whose).map(entry).collect::<Vec<_>>()
        })
        .await?;
        let step = "writing messages";
        let mut tx = self.index.begin().await.index(step)?;
        for id in &again {
            remove(&mut tx, *id).await.index(step)?;
        }
        write(&mut tx, &mut self.sessions, &entries).await.index(step)?;
        sqlx::query("UPDATE mark SET message = ?, message_print = ?, words = ?")
            .bind(last)
            .bind(print.map(|p| printed(&p)))
            .bind(self.words_read)
            .execute(&mut *tx)
            .await
            .index(step)?;
        tx.commit().await.index(step)?;
        self.counts.messages += fresh as u64;
        self.counts.text_bytes += entries.iter().take(fresh).map(|e| e.text.len() as u64).sum::<u64>();
        (self.message, self.words) = (last, self.words_read);
        Ok(true)
    }

    /// Bring up to date the documents that changed: at most one batch. False
    /// when nothing is left.
    pub async fn sweep_documents(&mut self) -> Result<bool, Trouble> {
        let step = "reading documents";
        let listed: Vec<(i64, String, String, i64)> = sqlx::query_as("SELECT id, slug, updated_at, octet_length(body) FROM session_documents")
            .fetch_all(&mut self.record)
            .await
            .record(step)?;
        let mut there = HashSet::with_capacity(listed.len());
        let (mut changed, mut bytes) = (Vec::new(), 0);
        for (id, slug, updated_at, size) in listed {
            if parts::is_archive(&slug) {
                continue;
            }
            there.insert(id);
            let state = DocState { slug, updated_at, bytes: size };
            if self.documents.get(&id) != Some(&state) && changed.len() < 100 && (bytes == 0 || bytes + size <= BATCH_BYTES) {
                changed.push(id);
                bytes += size.max(1);
            }
        }
        let gone: Vec<i64> = self.documents.keys().filter(|id| !there.contains(id)).copied().collect();
        if changed.is_empty() && gone.is_empty() {
            return Ok(false);
        }
        // State and text in ONE statement: what is kept is the state of the
        // text that was indexed, whatever was written since the list.
        type Row = (i64, String, String, String, i64, i64, String);
        let sql = format!(
            "SELECT id, session_id, slug, updated_at, octet_length(body), {}, body FROM session_documents WHERE id IN ({})",
            millis("updated_at"),
            list(&changed)
        );
        let rows: Vec<Row> = sqlx::query_as(&sql).persistent(false).fetch_all(&mut self.record).await.record(step)?;
        let mask = self.mask;
        let made = off_thread(move || {
            let mut out = Vec::new();
            for (id, session, slug, updated_at, bytes, at, body) in rows {
                if parts::is_archive(&slug) {
                    continue;
                }
                let (text, cut) = parts::document(&body, mask);
                let entry = |n: usize| Entry {
                    row: 0,
                    session: session.clone(),
                    at,
                    who: Who::Agent,
                    source: Some(id),
                    part: n as i64,
                    text: parts::searched(&slug, &text, &cut, n, mask).1,
                };
                let entries: Vec<Entry> = (0..cut.len()).map(entry).collect();
                out.push((id, DocState { slug, updated_at, bytes }, entries));
            }
            out
        })
        .await?;
        let step = "writing documents";
        let mut tx = self.index.begin().await.index(step)?;
        for id in gone.iter().chain(&changed) {
            remove_parts(&mut tx, *id, FIRST_PART..FIRST_CARD).await.index(step)?;
            sqlx::query("DELETE FROM doc WHERE id = ?").bind(id).execute(&mut *tx).await.index(step)?;
        }
        let mut next = self.next_part;
        let mut states = Vec::with_capacity(made.len());
        for (id, state, mut entries) in made {
            for entry in &mut entries {
                entry.row = next;
                next += 1;
            }
            write(&mut tx, &mut self.sessions, &entries).await.index(step)?;
            sqlx::query("INSERT INTO doc VALUES (?, ?, ?, ?)")
                .bind(id)
                .bind(&state.slug)
                .bind(&state.updated_at)
                .bind(state.bytes)
                .execute(&mut *tx)
                .await
                .index(step)?;
            self.counts.documents += 1;
            self.counts.parts += entries.len() as u64;
            self.counts.text_bytes += entries.iter().map(|e| e.text.len() as u64).sum::<u64>();
            states.push((id, state));
        }
        sqlx::query("UPDATE mark SET next_part = ?").bind(next).execute(&mut *tx).await.index(step)?;
        tx.commit().await.index(step)?;
        self.next_part = next;
        for id in gone.iter().chain(&changed) {
            self.documents.remove(id);
        }
        self.documents.extend(states);
        Ok(true)
    }

    /// Bring up to date the next cards, in the order of their numbers: one
    /// batch is read, whether they changed or not, for the table has nothing
    /// that tells, and at most a batch of those that went is taken out. False
    /// behind the last one there was at the first call; the next call begins
    /// again, and has what came meanwhile.
    pub async fn sweep_cards(&mut self) -> Result<bool, Trouble> {
        let step = "reading cards";
        let (card, until) = match self.card {
            Some(place) => place,
            None => (0, sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM session_tray").fetch_one(&mut self.record).await.record(step)?),
        };
        // Measured and read in ONE statement: a card can grow between two.
        let sql = format!(
            "WITH ahead AS (SELECT id, {} AS bytes FROM session_tray WHERE id > ? AND id <= ? ORDER BY id LIMIT {BATCH_ROWS}), \
                 sums AS (SELECT id, ROW_NUMBER() OVER (ORDER BY id) AS place, SUM(bytes) OVER (ORDER BY id) AS upto FROM ahead) \
             SELECT {} FROM session_tray WHERE id IN (SELECT id FROM sums WHERE place = 1 OR upto <= {BATCH_BYTES}) ORDER BY id",
            CardRow::BYTES,
            CardRow::columns()
        );
        let rows: Vec<CardRow> = sqlx::query_as(&sql).bind(card).bind(until).fetch_all(&mut self.record).await.record(step)?;
        // Behind the last card there is none that is known.
        let last = rows.last().map_or(until, |r| r.id);
        let ended = last == until;
        let there: HashSet<i64> = rows.iter().map(|r| r.id).collect();
        let passed = self.cards.range(card + 1..=if ended { i64::MAX } else { last }).map(|(id, _)| *id);
        let mut gone: Vec<i64> = passed.filter(|id| !there.contains(id)).take(BATCH_ROWS + 1).collect();
        // More than a batch of them went: the next call reads the same cards
        // again and takes out the next ones.
        let left = gone.len() > BATCH_ROWS;
        gone.truncate(BATCH_ROWS);
        let next = if left {
            Some((card, until))
        } else if ended {
            None
        } else {
            Some((last, until))
        };
        let known: Vec<Option<i64>> = rows.iter().map(|r| self.cards.get(&r.id).copied()).collect();
        let mask = self.mask;
        let made = off_thread(move || {
            let mut made: Vec<(i64, i64, Entry)> = Vec::new();
            for (row, known) in rows.into_iter().zip(known) {
                let state = row.state();
                if known == Some(state) {
                    continue;
                }
                let (text, _) = parts::card(&row, mask);
                let entry = Entry { row: FIRST_CARD + row.id, who: row.who(), source: Some(row.id), part: 0, at: row.at, text, session: row.session_id };
                made.push((row.id, state, entry));
            }
            made
        })
        .await?;
        if made.is_empty() && gone.is_empty() {
            self.card = next;
            return Ok(next.is_some());
        }
        let step = "writing cards";
        let mut tx = self.index.begin().await.index(step)?;
        for id in gone.iter().chain(made.iter().map(|(id, ..)| id)) {
            if self.cards.contains_key(id) {
                remove(&mut tx, FIRST_CARD + id).await.index(step)?;
                sqlx::query("DELETE FROM card WHERE id = ?").bind(id).execute(&mut *tx).await.index(step)?;
            }
        }
        let mut states = Vec::with_capacity(made.len());
        for (id, state, entry) in made {
            self.counts.text_bytes += entry.text.len() as u64;
            write(&mut tx, &mut self.sessions, &[entry]).await.index(step)?;
            sqlx::query("INSERT INTO card VALUES (?, ?)").bind(id).bind(state).execute(&mut *tx).await.index(step)?;
            states.push((id, state));
        }
        tx.commit().await.index(step)?;
        self.counts.cards += states.len() as u64;
        for id in &gone {
            self.cards.remove(id);
        }
        self.cards.extend(states);
        self.card = next;
        Ok(next.is_some())
    }

    /// Bring up to date the Library's files that changed, as the Library's own
    /// index has them: at most one batch. False when nothing is left.
    pub async fn sweep_library(&mut self) -> Result<bool, Trouble> {
        let step = "reading the Library";
        let sql = "SELECT project_id, file_path, MIN(rowid) AS first, MAX(rowid) AS last, COUNT(*) AS sections, \
                       SUM(octet_length(body)) AS bytes, COALESCE(MAX(mtime), '') AS changed FROM cl_atoms GROUP BY project_id, file_path";
        let listed = sqlx::query(sql).fetch_all(&mut self.record).await.record(step)?;
        let mut there = HashSet::with_capacity(listed.len());
        let (mut changed, mut bytes) = (Vec::new(), 0);
        for row in &listed {
            let key: (String, String) = (row.get(0), row.get(1));
            let state = FileState::from_row(row).record(step)?;
            if self.files.get(&key).map(|(_, known)| known) != Some(&state) && changed.len() < 100 && (bytes == 0 || bytes + state.bytes <= BATCH_BYTES) {
                bytes += state.bytes.max(1);
                changed.push((key.clone(), state));
            }
            there.insert(key);
        }
        let gone: Vec<(String, String)> = self.files.keys().filter(|key| !there.contains(*key)).cloned().collect();
        if changed.is_empty() && gone.is_empty() {
            return Ok(false);
        }
        let mut read = Vec::with_capacity(changed.len());
        for (key, state) in changed {
            // Written again since the list: the record changed with it, and the
            // next look finds it.
            if let Some(sections) = sections_of(&mut self.record, &key.0, &key.1, &state).await.record(step)? {
                let at: i64 = sqlx::query_scalar(&format!("SELECT {}", millis("?"))).bind(&state.changed).fetch_one(&mut self.record).await.record(step)?;
                read.push((key, state, at, sections));
            }
        }
        let mask = self.mask;
        let made = off_thread(move || {
            let file = |(key, state, at, sections): ((String, String), FileState, i64, Vec<(String, String)>)| {
                let (text, cut) = parts::document(&parts::library(&sections), mask);
                let entry = |n: usize| Entry {
                    row: 0,
                    session: key.0.clone(),
                    at,
                    who: Who::Agent,
                    source: None,
                    part: n as i64,
                    text: parts::searched(&key.1, &text, &cut, n, mask).1,
                };
                let entries: Vec<Entry> = (0..cut.len()).map(entry).collect();
                (key, state, entries)
            };
            read.into_iter().map(file).collect::<Vec<_>>()
        })
        .await?;
        if made.is_empty() && gone.is_empty() {
            return Ok(false);
        }
        let step = "writing the Library";
        let mut tx = self.index.begin().await.index(step)?;
        for key in gone.iter().chain(made.iter().map(|(key, ..)| key)) {
            if let Some((id, _)) = self.files.get(key) {
                remove_parts(&mut tx, *id, FIRST_LIBRARY..i64::MAX).await.index(step)?;
                sqlx::query("DELETE FROM file WHERE id = ?").bind(id).execute(&mut *tx).await.index(step)?;
            }
        }
        let mut next = self.next_file_part;
        let mut states = Vec::with_capacity(made.len());
        for (key, state, mut entries) in made {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO file (project, path, first, last, sections, bytes, changed) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
            )
            .bind(&key.0)
            .bind(&key.1)
            .bind(state.first)
            .bind(state.last)
            .bind(state.sections)
            .bind(state.bytes)
            .bind(&state.changed)
            .fetch_one(&mut *tx)
            .await
            .index(step)?;
            for entry in &mut entries {
                (entry.row, entry.source) = (next, Some(id));
                next += 1;
            }
            write(&mut tx, &mut self.sessions, &entries).await.index(step)?;
            self.counts.files += 1;
            self.counts.parts += entries.len() as u64;
            self.counts.text_bytes += entries.iter().map(|e| e.text.len() as u64).sum::<u64>();
            states.push((key, (id, state)));
        }
        sqlx::query("UPDATE mark SET next_file_part = ?").bind(next).execute(&mut *tx).await.index(step)?;
        tx.commit().await.index(step)?;
        self.next_file_part = next;
        for key in &gone {
            self.files.remove(key);
        }
        self.files.extend(states);
        Ok(true)
    }

    /// The first build is done: put the index's pieces together and say so.
    pub async fn finish(&mut self) -> Result<(), Trouble> {
        let step = "finishing the index";
        sqlx::query("INSERT INTO fts(fts) VALUES ('optimize')").execute(&mut self.index).await.index(step)?;
        sqlx::query("UPDATE mark SET complete = 1").execute(&mut self.index).await.index(step)?;
        self.complete = true;
        Ok(())
    }
}

/// Masking and cutting take processor time: not on an async thread.
pub(super) async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Trouble> {
    tokio::task::spawn_blocking(work).await.map_err(|_| Trouble { step: "masking text", code: None, remake: false })
}

/// Every part of one document or file: `rows` is the range of its kind.
async fn remove_parts(tx: &mut SqliteConnection, source: i64, rows: std::ops::Range<i64>) -> sqlx::Result<()> {
    let old: Vec<i64> = sqlx::query_scalar("SELECT id FROM item WHERE source = ? AND id >= ? AND id < ?")
        .bind(source)
        .bind(rows.start)
        .bind(rows.end)
        .fetch_all(&mut *tx)
        .await?;
    for row in old {
        remove(tx, row).await?;
    }
    Ok(())
}

async fn remove(tx: &mut SqliteConnection, row: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM fts WHERE rowid = ?").bind(row).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM item WHERE id = ?").bind(row).execute(&mut *tx).await?;
    Ok(())
}

async fn write(tx: &mut SqliteConnection, sessions: &mut HashMap<String, i64>, entries: &[Entry]) -> sqlx::Result<()> {
    for entry in entries {
        let session = match sessions.get(&entry.session) {
            Some(n) => *n,
            None => {
                let n: i64 = sqlx::query_scalar("INSERT INTO sess (id) VALUES (?) RETURNING n").bind(&entry.session).fetch_one(&mut *tx).await?;
                sessions.insert(entry.session.clone(), n);
                n
            }
        };
        sqlx::query("INSERT INTO fts (rowid, text) VALUES (?, ?)").bind(entry.row).bind(&entry.text).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO item VALUES (?, ?, ?, ?, ?, ?)")
            .bind(entry.row)
            .bind(session)
            .bind(entry.at)
            .bind(entry.who as i64)
            .bind(entry.source)
            .bind(entry.part)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

impl RecordIndex {
    /// Make the index and follow the record for as long as the app runs. Only
    /// the app's own window process may start this, after it holds the instance
    /// lock: there is one writer.
    pub async fn run(self: Arc<Self>) {
        let mut pause = RETRY_FIRST;
        let mut remade = false;
        loop {
            let Err(trouble) = self.follow(&mut pause).await;
            if trouble.remake {
                tracing::info!(why = %trouble, "find in record: the index is made again");
                self.set_state(State::Building { done: 0, last: 0 });
                match self.discard().await {
                    // Soon the first time; a file that is refused again
                    // waits like any other failure.
                    Ok(()) if !std::mem::replace(&mut remade, true) => {
                        tokio::time::sleep(REMAKE_REST).await;
                        continue;
                    }
                    Ok(()) => {}
                    Err(e) => tracing::warn!(kind = ?e.kind(), "find in record: the index's file could not be deleted"),
                }
            } else {
                tracing::warn!(at = %trouble, retry_in = ?pause, "find in record: the index stands still");
            }
            self.set_state(State::Failed { step: trouble.step, code: trouble.code });
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(RETRY_LAST);
        }
    }

    /// Build what is missing, then follow. Ends only with trouble.
    async fn follow(&self, pause: &mut Duration) -> Result<std::convert::Infallible, Trouble> {
        // A file that is there is opened whatever is free, to be searched.
        if !self.file.exists() {
            self.room(0).await;
        }
        let mut indexer = Indexer::open(&self.record, &self.file, self.mask).await?;
        let ended = self.follow_with(&mut indexer, pause).await;
        indexer.close().await;
        ended
    }

    async fn follow_with(&self, indexer: &mut Indexer, pause: &mut Duration) -> Result<std::convert::Infallible, Trouble> {
        let started = Instant::now();
        self.open_readers().await?;
        // A finished index is asked from here on; what came while the app was
        // closed is in it a moment later.
        self.set_state(if indexer.complete { State::Complete } else { indexer.progress().await? });
        let mut seen = indexer.version().await?;
        self.catch_up(indexer).await?;
        self.sweep(indexer).await?;
        if !indexer.complete {
            // One statement writes the whole index anew, through its log.
            self.room(2 * std::fs::metadata(&self.file).map_or(0, |m| m.len())).await;
            indexer.finish().await?;
            let counts = indexer.counts;
            tracing::info!(
                seconds = started.elapsed().as_secs(),
                messages = counts.messages,
                documents = counts.documents,
                parts = counts.parts,
                cards = counts.cards,
                files = counts.files,
                text_bytes = counts.text_bytes,
                file_bytes = std::fs::metadata(&self.file).map_or(0, |m| m.len()),
                "find in record: the index is complete"
            );
        }
        self.set_state(State::Complete);
        *pause = RETRY_FIRST;
        let (mut due, mut rest, mut swept) = (false, Duration::ZERO, Instant::now());
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            if self.damaged.load(Ordering::Relaxed) {
                return Err(Trouble::remake("a search found the index damaged"));
            }
            // Read before the rows: what is written from here on is seen as new
            // at the next look.
            let version = indexer.version().await?;
            if version != seen {
                seen = version;
                due = true;
                self.catch_up(indexer).await?;
            }
            if due && swept.elapsed() >= rest {
                due = false;
                rest = self.sweep(indexer).await? * SWEEP_REST;
                swept = Instant::now();
            }
        }
    }

    /// Wait until the volume has [`LEAST_FREE`] left, and `more` beside it for
    /// what is about to be written. What is indexed stays open to questions.
    async fn room(&self, more: u64) {
        let needed = LEAST_FREE + more;
        let mut before = None;
        while let Some(free) = (self.free)(self.folder()).filter(|free| *free < needed) {
            if before.is_none() {
                before = Some(self.state());
                tracing::warn!(free, needed, "find in record: the index waits for free disk space");
            }
            self.set_state(State::LowDisk { free, needed });
            tokio::time::sleep(LOOK_EVERY).await;
        }
        if let Some(state) = before {
            tracing::info!("find in record: the disk has room again");
            self.set_state(state);
        }
    }

    /// Every message there is, resting after each batch for as long as it took.
    async fn catch_up(&self, indexer: &mut Indexer) -> Result<(), Trouble> {
        loop {
            self.room(0).await;
            let began = Instant::now();
            if !indexer.step().await? {
                return Ok(());
            }
            if !indexer.complete {
                self.set_state(indexer.progress().await?);
            }
            tokio::time::sleep(began.elapsed()).await;
        }
    }

    /// Every document, card and file of the Library that changed. Says how long
    /// the work took, without the rests.
    async fn sweep(&self, indexer: &mut Indexer) -> Result<Duration, Trouble> {
        let mut worked = Duration::ZERO;
        for kind in [Kind::Document, Kind::Card, Kind::Library] {
            loop {
                self.room(0).await;
                let began = Instant::now();
                let more = match kind {
                    Kind::Card => indexer.sweep_cards().await?,
                    Kind::Library => indexer.sweep_library().await?,
                    _ => indexer.sweep_documents().await?,
                };
                let took = began.elapsed();
                worked += took;
                if !more {
                    break;
                }
                tokio::time::sleep(took).await;
            }
        }
        Ok(worked)
    }
}
