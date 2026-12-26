//! Asking the index: what was typed becomes a [`Question`], a search gives the
//! numbers of the rows that match, and a page of them is read back from the
//! record with the matches marked.
//!
//! Nothing typed is ever syntax: every word is handed to SQLite as a quoted
//! string. A hit is shown only while its source still is what was indexed.

use super::build::{millis, off_thread, sections_of, FileState};
use super::parts::{self, CardRow, Field};
use super::*;
use sqlx::{FromRow, QueryBuilder, Row};
use std::collections::HashMap;
use std::ops::Range;

/// The most hits "best first" lists.
pub const BEST: usize = 1_000;
/// The most hits one page holds, and the most text it reads.
pub const PAGE: usize = 50;
const PAGE_BYTES: usize = 2_000_000;
/// The most that is read of what was typed.
const TYPED_MAX: usize = 500;
const WORDS_MAX: usize = 32;
/// About how much text a hit shows.
const SNIPPET: usize = 260;

/// What was typed, as the index is asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    /// The words as typed; the last one, unfinished, stands for its beginnings.
    exact: String,
    /// The same, with the other forms of each word.
    wide: String,
}

struct Word {
    exact: String,
    others: Vec<String>,
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

impl Words {
    /// `None` when nothing typed can be found: no letter and no digit.
    pub fn parse(typed: &str) -> Option<Words> {
        let end = (0..=TYPED_MAX.min(typed.len())).rev().find(|n| typed.is_char_boundary(*n)).unwrap_or(0);
        // A control character is no word, and SQLite reads a string to a NUL.
        let typed: String = typed[..end].chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let mut words: Vec<Word> = Vec::new();
        for (n, piece) in typed.split('"').enumerate() {
            if n % 2 == 1 {
                if piece.contains(char::is_alphanumeric) {
                    words.push(Word { exact: quoted(piece), others: Vec::new() });
                }
                continue;
            }
            // The very last word, with nothing after it, is still being typed.
            let open = typed.split('"').count() == n + 1 && !piece.ends_with(char::is_whitespace);
            let chunks: Vec<&str> = piece.split_whitespace().filter(|c| c.contains(char::is_alphanumeric)).collect();
            for (at, chunk) in chunks.iter().enumerate() {
                words.push(word(chunk, open && at + 1 == chunks.len()));
            }
        }
        words.truncate(WORDS_MAX);
        if words.is_empty() {
            return None;
        }
        let all = |wide: bool| {
            let one = |w: &Word| match wide && !w.others.is_empty() {
                true => format!("({} OR {})", w.exact, w.others.join(" OR ")),
                false => w.exact.clone(),
            };
            words.iter().map(one).collect::<Vec<_>>().join(" AND ")
        };
        Some(Words { exact: all(false), wide: all(true) })
    }
}

fn word(chunk: &str, open: bool) -> Word {
    let bare = chunk.trim_matches(|c: char| !c.is_alphanumeric());
    let plain = bare.chars().all(char::is_alphanumeric);
    // A commit id is found by its short form and by any longer one.
    let hex = plain && bare.len() >= 7 && bare.bytes().all(|b| b.is_ascii_hexdigit()) && bare.bytes().any(|b| b.is_ascii_digit()) && bare.bytes().any(|b| b.is_ascii_alphabetic());
    if hex {
        let short = if bare.len() > 7 { format!(" OR {}", quoted(&bare[..7])) } else { String::new() };
        return Word { exact: format!("({}*{short})", quoted(bare)), others: Vec::new() };
    }
    // A number is whole as it stands: `157` is not `1578`.
    let last = bare.rsplit(|c: char| !c.is_alphanumeric()).next().unwrap_or_default();
    let beginning = open && last.chars().count() >= 3 && last.contains(char::is_alphabetic) && chunk.ends_with(char::is_alphanumeric);
    let others = if plain { forms(bare).iter().map(|f| quoted(f)).collect() } else { Vec::new() };
    Word { exact: format!("{}{}", quoted(bare), if beginning { "*" } else { "" }), others }
}

/// The other forms of an English word, by its endings. Some are no words at
/// all; they are found nowhere.
fn forms(word: &str) -> Vec<String> {
    let word = word.to_lowercase();
    if word.len() < 4 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return Vec::new();
    }
    let vowel = |b: u8| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u');
    let doubled = |w: &str| w.len() >= 3 && w.as_bytes()[w.len() - 1] == w.as_bytes()[w.len() - 2] && !vowel(w.as_bytes()[w.len() - 1]);
    let mut stems = vec![word.clone()];
    let mut ended = false;
    for ending in ["ing", "ed"] {
        if let Some(stem) = word.strip_suffix(ending).filter(|s| s.len() >= 3 && s.bytes().any(vowel)) {
            ended = true;
            stems.push(stem.to_string());
            stems.push(format!("{stem}e"));
            if doubled(stem) {
                stems.push(stem[..stem.len() - 1].to_string());
            }
            if let Some(stem) = stem.strip_suffix('i') {
                stems.push(format!("{stem}y"));
            }
        }
    }
    if let Some(stem) = word.strip_suffix("ies").filter(|s| s.len() >= 2) {
        stems.push(format!("{stem}y"));
    } else if let Some(stem) = word.strip_suffix("es").filter(|s| ["s", "x", "z", "ch", "sh"].iter().any(|e| s.ends_with(e))) {
        stems.push(stem.to_string());
    } else if let Some(stem) = word.strip_suffix('s').filter(|s| !["s", "u", "i"].iter().any(|e| s.ends_with(e))) {
        stems.push(stem.to_string());
    }
    let mut out: Vec<String> = Vec::new();
    for (n, stem) in stems.iter().enumerate() {
        // The word as typed gets endings only when it has none itself.
        if n == 0 && (ended || stems.len() > 1) {
            continue;
        }
        let last = stem.as_bytes()[stem.len() - 1];
        out.push(stem.clone());
        match last {
            b'e' => out.extend([format!("{stem}s"), format!("{stem}d"), format!("{}ing", &stem[..stem.len() - 1])]),
            b'y' if !vowel(stem.as_bytes()[stem.len() - 2]) => {
                let short = &stem[..stem.len() - 1];
                out.extend([format!("{short}ies"), format!("{short}ied"), format!("{stem}ing")]);
            }
            _ => {
                out.extend([format!("{stem}s"), format!("{stem}es"), format!("{stem}ed"), format!("{stem}ing")]);
                if !vowel(last) && !matches!(last, b'w' | b'x' | b'y') && stem.len() >= 3 && vowel(stem.as_bytes()[stem.len() - 2]) {
                    let last = last as char;
                    out.extend([format!("{stem}{last}ed"), format!("{stem}{last}ing")]);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out.retain(|f| *f != word);
    out
}

/// What a hit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Message,
    Document,
    Card,
    /// A file of the Context Library.
    Library,
}

impl Kind {
    pub fn of(row: i64) -> Kind {
        match row {
            FIRST_LIBRARY.. => Kind::Library,
            FIRST_CARD.. => Kind::Card,
            FIRST_PART.. => Kind::Document,
            _ => Kind::Message,
        }
    }

    fn rows(self) -> Range<i64> {
        match self {
            Kind::Message => i64::MIN..FIRST_PART,
            Kind::Document => FIRST_PART..FIRST_CARD,
            Kind::Card => FIRST_CARD..FIRST_LIBRARY,
            Kind::Library => FIRST_LIBRARY..i64::MAX,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Best,
    Newest,
}

/// One question. Empty `kinds` or `who`, and no `among`, leave that open.
#[derive(Debug, Clone)]
pub struct Question {
    pub words: Words,
    pub kinds: Vec<Kind>,
    pub who: Vec<Who>,
    pub among: Option<Among>,
    /// In ms: from this moment on, and before that one.
    pub from: Option<i64>,
    pub before: Option<i64>,
    pub order: Order,
}

/// Only what stands in one of `sessions`, and the Library's files of `library`,
/// a project. The two are asked apart: a session may be named like a project.
#[derive(Debug, Clone, Default)]
pub struct Among {
    pub sessions: Vec<String>,
    pub library: Option<String>,
}

/// Where the next page of "newest first" goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Older {
    /// The last message shown, and the last of the other kinds with its time.
    pub message: i64,
    pub other: (i64, i64),
}

/// After every row and every time, and still a number the window hands back
/// exactly: it counts in doubles.
const END: i64 = (1 << 53) - 1;

impl Default for Older {
    fn default() -> Self {
        Older { message: END, other: (END, END) }
    }
}

/// The rows that match, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub rows: Vec<i64>,
    /// How many match in all; only "best first" counts them.
    pub total: Option<i64>,
    /// "Newest first" goes on here; none at the end.
    pub older: Option<Older>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Found(Found),
    /// A newer question took its place.
    Replaced,
    /// The index is not open yet.
    NotYet,
}

/// One place in a text that matched, in UTF-16 units, as the window counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub from: u32,
    pub to: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    pub marks: Vec<Mark>,
}

/// Where a hit stands, by kind. A document's name and a file's path are masked,
/// so they are shown and name nothing: `document` is its number in the record,
/// and `file` the file's in the Library's own list, when it stands there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Message,
    Document { document: i64, slug: String, part: i64, parts: i64, heading: Option<String> },
    Card { status: String, picked: Option<String>, actor: Option<String> },
    Library { file: Option<i64>, project: String, path: String, part: i64, parts: i64, heading: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub row: i64,
    /// Its session; for a file of the Library its project.
    pub session: String,
    pub at: i64,
    pub who: Who,
    pub place: Place,
    pub snippet: Shown,
}

/// A hit whole: a message or a card, or the part of a document or a file, or
/// all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Whole {
    pub row: i64,
    pub session: String,
    pub at: i64,
    pub who: Who,
    pub place: Place,
    /// One section with no field, or a card's by field.
    pub sections: Vec<(Option<Field>, Shown)>,
}

/// A source read back and masked, with the text its matches are found in.
struct Source {
    row: i64,
    session: String,
    at: i64,
    who: Who,
    place: Place,
    /// What the index was made from, and what of it is the source's own text.
    text: String,
    sections: Vec<(Option<Field>, Range<usize>)>,
}

/// What one page has read: a document or a file once, however many of its parts
/// are hits.
#[derive(Default)]
struct Pile {
    documents: HashMap<(Kind, i64), Arc<(String, Vec<parts::Part>)>>,
    /// The number in the Library's own list of each file in `documents`.
    files: HashMap<i64, Option<i64>>,
    /// The text that was read and masked.
    bytes: usize,
}

/// Between them stands a match. Neither stands in a text that is marked.
const OPEN: char = '\u{2}';
const CLOSE: char = '\u{3}';

impl RecordIndex {
    /// The number of a question that is asked now, before anything is read for
    /// it: the order of the numbers is the order of the questions.
    pub fn number(&self) -> u64 {
        self.newest.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Ask under the number the question took. A newer one stops it.
    pub async fn ask(&self, mine: u64, question: &Question, older: Older) -> Result<Asked, Trouble> {
        let readers = self.readers.read().await;
        if self.newest.load(Ordering::Relaxed) != mine {
            return Ok(Asked::Replaced);
        }
        let Some(readers) = readers.as_ref() else { return Ok(Asked::NotYet) };
        let mut search = readers.search.lock().await;
        if self.newest.load(Ordering::Relaxed) != mine {
            return Ok(Asked::Replaced);
        }
        self.running.store(mine, Ordering::Relaxed);
        let found = match question.order {
            Order::Best => best(&mut search, question).await,
            Order::Newest => newest(&mut search, question, older).await,
        };
        match found {
            Ok(found) => Ok(Asked::Found(found)),
            Err(_) if self.newest.load(Ordering::Relaxed) != mine => Ok(Asked::Replaced),
            Err(e) => Err(self.trouble("searching the index", &e)),
        }
    }

    fn trouble(&self, step: &'static str, error: &sqlx::Error) -> Trouble {
        let trouble = Trouble::of(step, error, true);
        if trouble.remake {
            self.damaged.store(true, Ordering::Relaxed);
        }
        trouble
    }

    /// The hits of `rows`, in their order, and how many of the rows were read:
    /// a page ends early when its texts are large. A row whose source is not
    /// what was indexed any more is left out.
    pub async fn hits(&self, record: &sqlx::SqlitePool, words: &Words, rows: &[i64]) -> Result<(Vec<Hit>, usize), Trouble> {
        let readers = self.readers.read().await;
        let Some(readers) = readers.as_ref() else { return Ok((Vec::new(), 0)) };
        let (mut sources, mut pile, mut read) = (Vec::new(), Pile::default(), 0);
        for row in rows.iter().take(PAGE) {
            if pile.bytes > PAGE_BYTES {
                break;
            }
            read += 1;
            sources.extend(self.source(readers, record, *row, false, &mut pile).await?);
        }
        let texts: Vec<&str> = sources.iter().map(|s| s.text.as_str()).collect();
        let marks = marked(readers, words, &texts).await?;
        let hit = |(source, marks): (Source, Vec<Range<usize>>)| {
            // What is not the source's own text, a document's name before its
            // first part, is searched and not shown.
            let own = source.sections.first().map_or(0, |(_, r)| r.start);
            let marks: Vec<Range<usize>> = marks.into_iter().filter(|m| m.start >= own).map(|m| m.start - own..m.end - own).collect();
            let snippet = snippet(&source.text[own..], &marks);
            Hit { row: source.row, session: source.session, at: source.at, who: source.who, place: source.place, snippet }
        };
        // A row in which nothing matches is another one under a number of an
        // earlier answer: the index was made again meanwhile.
        Ok((sources.into_iter().zip(marks).filter(|(_, marks)| !marks.is_empty()).map(hit).collect(), read))
    }

    /// One hit whole; for a document or a file its part, or all of it. None when its
    /// source is not what was indexed any more.
    pub async fn whole(&self, record: &sqlx::SqlitePool, words: &Words, row: i64, all: bool) -> Result<Option<Whole>, Trouble> {
        let readers = self.readers.read().await;
        let Some(readers) = readers.as_ref() else { return Ok(None) };
        let Some(source) = self.source(readers, record, row, all, &mut Pile::default()).await? else { return Ok(None) };
        let marks = marked(readers, words, &[source.text.as_str()]).await?.pop().unwrap_or_default();
        let section = |(field, range): &(Option<Field>, Range<usize>)| {
            let text = &source.text[range.clone()];
            let inside = marks.iter().filter(|m| m.start < range.end && m.end > range.start);
            let own: Vec<Range<usize>> = inside.map(|m| m.start.max(range.start) - range.start..m.end.min(range.end) - range.start).collect();
            (*field, Shown { marks: in_utf16(text, &own), text: text.to_string() })
        };
        let sections = source.sections.iter().map(section).collect();
        Ok(Some(Whole { row, session: source.session, at: source.at, who: source.who, place: source.place, sections }))
    }

    async fn source(&self, readers: &Readers, record: &sqlx::SqlitePool, row: i64, all: bool, pile: &mut Pile) -> Result<Option<Source>, Trouble> {
        let (reading, mask) = ("reading a hit", self.mask);
        // The hit and what the index knows of its source are of ONE moment: a
        // file's number is given again once the file with the highest one goes.
        let mut hits = readers.hits.lock().await;
        let mut index = hits.begin().await.map_err(|e| self.trouble(reading, &e))?;
        let item: Option<(i64, i64, Option<i64>, i64)> = sqlx::query_as("SELECT at, who, source, part FROM item WHERE id = ?")
            .bind(row)
            .fetch_optional(&mut *index)
            .await
            .map_err(|e| self.trouble(reading, &e))?;
        let Some((at, who, source, part)) = item else { return Ok(None) };
        let who = Who::from_stored(who);
        match (Kind::of(row), source) {
            (Kind::Message, _) => {
                let sql = "SELECT m.session_id, m.content, EXISTS (SELECT 1 FROM session_user_words w \
                               WHERE w.session_id = m.session_id AND w.message_id = m.id AND w.text = m.content) \
                           FROM messages m WHERE m.id = ?";
                let read: Option<(String, String, bool)> = sqlx::query_as(sql).bind(row).fetch_optional(record).await.record(reading)?;
                let Some((session, content, typed)) = read else { return Ok(None) };
                let text = if typed { content } else { off_thread(move || mask(&content).into_owned()).await? };
                pile.bytes += text.len();
                let sections = vec![(None, 0..text.len())];
                Ok(Some(Source { row, session, at, who, place: Place::Message, text, sections }))
            }
            (Kind::Document, Some(id)) => {
                let known: Option<(String, String, i64)> = sqlx::query_as("SELECT slug, updated_at, bytes FROM doc WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *index)
                    .await
                    .map_err(|e| self.trouble(reading, &e))?;
                let Some((slug, updated_at, bytes)) = known else { return Ok(None) };
                // The text itself only when this page has not read it yet.
                let known = pile.documents.get(&(Kind::Document, id)).cloned();
                let sql = "SELECT session_id, CASE WHEN ? THEN '' ELSE body END FROM session_documents \
                           WHERE id = ? AND slug = ? AND updated_at = ? AND octet_length(body) = ?";
                let read: Option<(String, String)> = sqlx::query_as(sql)
                    .bind(known.is_some())
                    .bind(id)
                    .bind(&slug)
                    .bind(updated_at)
                    .bind(bytes)
                    .fetch_optional(record)
                    .await
                    .record(reading)?;
                let Some((session, body)) = read else { return Ok(None) };
                let made = match known {
                    Some(made) => made,
                    None => {
                        let made = Arc::new(off_thread(move || parts::document(&body, mask)).await?);
                        pile.bytes += made.0.len();
                        pile.documents.insert((Kind::Document, id), Arc::clone(&made));
                        made
                    }
                };
                let (body, cut) = &*made;
                let Some((n, heading)) = usize::try_from(part).ok().and_then(|n| Some((n, cut.get(n)?.heading.clone()))) else { return Ok(None) };
                let (own, text) = if all { parts::named(&slug, body, mask) } else { parts::searched(&slug, body, cut, n, mask) };
                let place = Place::Document { document: id, slug: mask(&slug).into_owned(), part, parts: cut.len() as i64, heading };
                Ok(Some(Source { row, session, at, who, place, sections: vec![(None, own..text.len())], text }))
            }
            (Kind::Library, Some(id)) => {
                let known = sqlx::query("SELECT project, path, first, last, sections, bytes, changed FROM file WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *index)
                    .await
                    .map_err(|e| self.trouble(reading, &e))?;
                let Some(known) = known else { return Ok(None) };
                let (project, path): (String, String) = (known.get("project"), known.get("path"));
                let state = FileState::from_row(&known).map_err(|e| self.trouble(reading, &e))?;
                let made = match pile.documents.get(&(Kind::Library, id)).cloned() {
                    Some(made) => made,
                    None => {
                        // Its text and its number are of ONE moment: another
                        // file can take its place under the same path.
                        let mut moment = record.begin().await.record(reading)?;
                        let Some(sections) = sections_of(&mut *moment, &project, &path, &state).await.record(reading)? else { return Ok(None) };
                        let file: Option<i64> = sqlx::query_scalar("SELECT id FROM cl_index WHERE project_id = ? AND file_path = ?")
                            .bind(&project)
                            .bind(&path)
                            .fetch_optional(&mut *moment)
                            .await
                            .record(reading)?;
                        moment.rollback().await.record(reading)?;
                        pile.files.insert(id, file);
                        let made = Arc::new(off_thread(move || parts::document(&parts::library(&sections), mask)).await?);
                        pile.bytes += made.0.len();
                        pile.documents.insert((Kind::Library, id), Arc::clone(&made));
                        made
                    }
                };
                let (body, cut) = &*made;
                let Some((n, heading)) = usize::try_from(part).ok().and_then(|n| Some((n, cut.get(n)?.heading.clone()))) else { return Ok(None) };
                let (own, text) = if all { parts::named(&path, body, mask) } else { parts::searched(&path, body, cut, n, mask) };
                let file = pile.files.get(&id).copied().flatten();
                let place = Place::Library { file, project: project.clone(), path: mask(&path).into_owned(), part, parts: cut.len() as i64, heading };
                Ok(Some(Source { row, session: project, at, who, place, sections: vec![(None, own..text.len())], text }))
            }
            (Kind::Card, Some(id)) => {
                let known: Option<i64> = sqlx::query_scalar("SELECT state FROM card WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *index)
                    .await
                    .map_err(|e| self.trouble(reading, &e))?;
                let sql = format!("SELECT {} FROM session_tray WHERE id = ?", CardRow::columns());
                let read: Option<CardRow> = sqlx::query_as(&sql).bind(id).fetch_optional(record).await.record(reading)?;
                let Some(card) = read.filter(|c| Some(c.state()) == known) else { return Ok(None) };
                let source = off_thread(move || {
                    let (text, places) = parts::card(&card, mask);
                    let picked = places.iter().find(|(f, _)| *f == Field::Pick).map(|(_, r)| text[r.clone()].to_string());
                    let sections = places.into_iter().map(|(f, r)| (Some(f), r)).collect();
                    let place = Place::Card { status: card.status, picked, actor: card.decision_actor_json };
                    Source { row, session: card.session_id, at, who, place, text, sections }
                })
                .await?;
                pile.bytes += source.text.len();
                Ok(Some(source))
            }
            _ => Ok(None),
        }
    }
}

/// The condition every search has after `MATCH`; `f` is the index, `i` the item.
fn narrow<'q>(sql: &mut QueryBuilder<'q, Sqlite>, question: &'q Question, kinds: &[Kind]) {
    if !kinds.is_empty() {
        sql.push(" AND (");
        for (n, kind) in kinds.iter().enumerate() {
            let rows = kind.rows();
            sql.push(if n > 0 { " OR " } else { "" }).push(format!("(f.rowid >= {} AND f.rowid < {})", rows.start, rows.end));
        }
        sql.push(")");
    }
    if !question.who.is_empty() {
        let who: Vec<String> = question.who.iter().map(|w| (*w as i64).to_string()).collect();
        sql.push(format!(" AND i.who IN ({})", who.join(",")));
    }
    if let Some(Among { sessions, library }) = &question.among {
        sql.push(format!(" AND ((f.rowid < {FIRST_LIBRARY} AND i.sess IN (SELECT n FROM sess WHERE id IN (SELECT value FROM json_each("))
            .push_bind(serde_json::to_string(sessions).expect("strings"))
            .push(format!(")))) OR (f.rowid >= {FIRST_LIBRARY} AND i.sess = (SELECT n FROM sess WHERE id = "))
            .push_bind(library)
            .push(")))");
    }
    if let Some(from) = question.from {
        sql.push(" AND i.at >= ").push_bind(from);
    }
    if let Some(before) = question.before {
        sql.push(" AND i.at < ").push_bind(before);
    }
}

const JOINED: &str = " FROM fts f CROSS JOIN item i ON i.id = f.rowid WHERE f.fts MATCH ";

/// The best first: every row with the words as typed, then those that hold only
/// another form of one. bot-hq's own rows count half: they are short, and the
/// same few come again and again.
async fn best(search: &mut SqliteConnection, question: &Question) -> sqlx::Result<Found> {
    let Words { exact, wide } = &question.words;
    let mut rows: Vec<i64> = Vec::new();
    let mut asked = vec![exact.clone()];
    if wide != exact {
        asked.push(format!("({wide}) NOT ({exact})"));
    }
    for words in asked {
        if rows.len() < BEST {
            let mut sql = QueryBuilder::new("SELECT f.rowid");
            sql.push(JOINED).push_bind(words);
            narrow(&mut sql, question, &question.kinds);
            sql.push(format!(" ORDER BY bm25(fts) * (CASE i.who WHEN {} THEN 0.5 ELSE 1 END), f.rowid DESC LIMIT {}", Who::Host as i64, BEST - rows.len()));
            rows.extend(sql.build_query_scalar::<i64>().fetch_all(&mut *search).await?);
        }
    }
    let mut total = rows.len() as i64;
    if rows.len() == BEST {
        let mut sql = QueryBuilder::new("SELECT COUNT(*)");
        sql.push(JOINED).push_bind(wide.clone());
        narrow(&mut sql, question, &question.kinds);
        total = sql.build_query_scalar::<i64>().fetch_one(&mut *search).await?;
    }
    Ok(Found { rows, total: Some(total), older: None })
}

/// The newest first. Messages come in the order of their numbers, so they are
/// read from the end and no further than a page; the other kinds are few and are
/// sorted by their time.
async fn newest(search: &mut SqliteConnection, question: &Question, older: Older) -> sqlx::Result<Found> {
    let wanted = |kind: Kind| question.kinds.is_empty() || question.kinds.contains(&kind);
    let mut found: Vec<(i64, i64)> = Vec::new();
    if wanted(Kind::Message) {
        let mut sql = QueryBuilder::new("SELECT i.at, f.rowid");
        sql.push(JOINED).push_bind(question.words.wide.clone());
        narrow(&mut sql, question, &[Kind::Message]);
        sql.push(" AND f.rowid < ").push_bind(older.message).push(format!(" ORDER BY f.rowid DESC LIMIT {}", PAGE + 1));
        found.extend(sql.build_query_as::<(i64, i64)>().fetch_all(&mut *search).await?);
    }
    let others: Vec<Kind> = [Kind::Document, Kind::Card, Kind::Library].into_iter().filter(|k| wanted(*k)).collect();
    if !others.is_empty() {
        let mut sql = QueryBuilder::new("SELECT i.at, f.rowid");
        sql.push(JOINED).push_bind(question.words.wide.clone());
        narrow(&mut sql, question, &others);
        sql.push(" AND (i.at, f.rowid) < (").push_bind(older.other.0).push(", ").push_bind(older.other.1);
        sql.push(format!(") ORDER BY i.at DESC, f.rowid DESC LIMIT {}", PAGE + 1));
        found.extend(sql.build_query_as::<(i64, i64)>().fetch_all(&mut *search).await?);
    }
    // Messages stay in the order of their numbers even where two clocks
    // disagree: a page then ends between two numbers, and none is skipped.
    let (mut messages, mut others): (Vec<_>, Vec<_>) = found.into_iter().partition(|(_, row)| Kind::of(*row) == Kind::Message);
    messages.reverse();
    others.reverse();
    let (mut rows, mut next) = (Vec::new(), older);
    while rows.len() < PAGE {
        let message_first = match (messages.last(), others.last()) {
            (None, None) => break,
            (Some(m), Some(o)) => m.0 >= o.0,
            (m, _) => m.is_some(),
        };
        let (at, row) = if message_first { messages.pop() } else { others.pop() }.expect("looked at above");
        if message_first {
            next.message = row;
        } else {
            next.other = (at, row);
        }
        rows.push(row);
    }
    let more = !messages.is_empty() || !others.is_empty();
    Ok(Found { rows, total: None, older: more.then_some(next) })
}

/// Where the words stand in each text, by the index's own rules: SQLite marks
/// them in a table of the same shape, in memory.
async fn marked(readers: &Readers, words: &Words, texts: &[&str]) -> Result<Vec<Vec<Range<usize>>>, Trouble> {
    let step = "marking the matches";
    let mut marks = readers.marks.lock().await;
    let mut tx = marks.begin().await.record(step)?;
    let mut out = Vec::new();
    for (n, text) in texts.iter().enumerate() {
        // One character for one of the same length: places stay the same.
        let text = text.replace([OPEN, CLOSE, '\0'], " ");
        sqlx::query("INSERT INTO t (rowid, text) VALUES (?, ?)").bind(n as i64).bind(text).execute(&mut *tx).await.record(step)?;
        out.push(Vec::new());
    }
    let sql = format!("SELECT rowid, highlight(t, 0, char({}), char({})) FROM t WHERE t MATCH ?", OPEN as u32, CLOSE as u32);
    let found: Vec<(i64, String)> = sqlx::query_as(&sql).bind(&words.wide).fetch_all(&mut *tx).await.record(step)?;
    // The texts do not stay.
    tx.rollback().await.record(step)?;
    for (n, text) in found {
        if let Some(ranges) = usize::try_from(n).ok().and_then(|n| out.get_mut(n)) {
            *ranges = places(&text);
        }
    }
    Ok(out)
}

/// The marked places of `text`, as they stand without the marks.
fn places(text: &str) -> Vec<Range<usize>> {
    let (mut out, mut from) = (Vec::new(), None);
    for (seen, (at, c)) in text.char_indices().filter(|(_, c)| matches!(*c, OPEN | CLOSE)).enumerate() {
        // `seen` marks of one byte each stand before this one.
        let at = at - seen;
        if c == OPEN {
            from = Some(at);
        } else if let Some(from) = from.take() {
            out.push(from..at);
        }
    }
    out
}

/// Byte ranges, in order, as UTF-16 units.
fn in_utf16(text: &str, ranges: &[Range<usize>]) -> Vec<Mark> {
    let (mut at, mut units) = (0, 0u32);
    let mut to = |byte: usize| {
        units += text.get(at..byte).unwrap_or_default().encode_utf16().count() as u32;
        at = byte;
        units
    };
    ranges.iter().map(|r| Mark { from: to(r.start), to: to(r.end) }).collect()
}

/// The stretch of `text` that holds the most matches, on one line.
fn snippet(text: &str, marks: &[Range<usize>]) -> Shown {
    let within = |from: usize| marks.iter().filter(|m| m.start >= from && m.end <= from + SNIPPET).count();
    // The first of the best, so the earliest stands.
    let (first, end) = marks.iter().take(200).rev().max_by_key(|m| within(m.start)).map_or((0, 0), |m| (m.start, m.end));
    let floor = |mut at: usize| {
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let mut from = floor(first.saturating_sub(60));
    if from > 0 {
        // From a word's beginning, when one comes before the match.
        from += text[from..first].find(char::is_whitespace).map_or(0, |n| n + 1);
        from = floor(from);
    }
    let mut to = floor((from + SNIPPET).min(text.len()));
    if to < text.len() {
        // At a word's end, but never before the match's.
        to = text[from..to].rfind(char::is_whitespace).map(|n| from + n).filter(|n| *n >= end).unwrap_or(to);
    }
    let mut out = String::new();
    let mut own = Vec::new();
    let mut open = None;
    let inside: Vec<Range<usize>> = marks.iter().filter(|m| m.start >= from && m.start < to).map(|m| m.start..m.end.min(to)).collect();
    if from > 0 {
        out.push('…');
    }
    // Runs of white space become one space, and the marks move with them.
    for (n, c) in text[from..to].char_indices() {
        let at = from + n;
        if let Some(m) = open.take_if(|m: &mut (usize, usize)| m.1 <= at) {
            own.push(m.0..out.len());
        }
        if c.is_whitespace() {
            if !out.is_empty() && !out.ends_with([' ', '…']) {
                out.push(' ');
            }
            continue;
        }
        if let Some(m) = inside.iter().find(|m| m.start == at) {
            open = Some((out.len(), m.end));
        }
        out.push(c);
    }
    if let Some(m) = open {
        own.push(m.0..out.len());
    }
    if to < text.len() {
        out.push('…');
    }
    Shown { marks: in_utf16(&out, &own), text: out }
}

/// A time as the record writes it, in ms: the same reckoning as the index's.
pub fn time_sql(column: &str) -> String {
    millis(column)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(typed: &str) -> String {
        Words::parse(typed).unwrap().exact
    }

    /// "Newest first" hands its place to the window and gets it back, also
    /// while no message or no card was shown yet.
    #[test]
    fn a_page_place_survives_the_window() {
        let Older { message, other: (at, row) } = Older::default();
        for n in [message, at, row] {
            assert!(n > FIRST_LIBRARY && n as f64 as i64 == n && (n + 1) as f64 as i64 == n + 1, "{n}");
        }
    }

    #[test]
    fn nothing_typed_is_syntax() {
        assert_eq!(Words::parse("  \u{0} \" ( * - "), None);
        assert_eq!(exact("NOT a* OR (b) "), r#""NOT" AND "a" AND "OR" AND "b""#);
        assert_eq!(exact("text:halt "), r#""text:halt""#);
        assert_eq!(exact("a\u{0}b "), r#""a" AND "b""#);
        assert_eq!(exact(r#""the  exact words" then "#), r#""the  exact words" AND "then""#);
        // A quote that is not closed yet still is a phrase.
        assert_eq!(exact(r#"say "not clo"#), r#""say" AND "not clo""#);
    }

    #[test]
    fn the_last_word_is_a_beginning_until_something_follows_it() {
        assert_eq!(exact("find migrati"), r#""find" AND "migrati"*"#);
        assert_eq!(exact("find migrati "), r#""find" AND "migrati""#);
        assert_eq!(exact("find mi"), r#""find" AND "mi""#);
        // A number is whole, with or without its sign.
        assert_eq!(exact("#1578"), r#""1578""#);
        assert_eq!(exact("1578"), r#""1578""#);
        assert_eq!(exact("frontend/keys.ts"), r#""frontend/keys.ts""#);
        assert_eq!(exact("list_closed"), r#""list_closed"*"#);
    }

    #[test]
    fn a_commit_id_is_found_short_and_long() {
        assert_eq!(exact("09a7fb6 "), r#"("09a7fb6"*)"#);
        assert_eq!(exact("09a7fb6ed98b"), r#"("09a7fb6ed98b"* OR "09a7fb6")"#);
        assert_eq!(exact("defaced "), r#""defaced""#);
        assert_eq!(exact("20261225 "), r#""20261225""#);
    }

    #[test]
    fn a_word_brings_its_other_forms() {
        for (typed, wanted) in [
            ("install", vec!["installs", "installed", "installing"]),
            ("installed", vec!["install", "installs", "installing"]),
            ("stopped", vec!["stop", "stops", "stopping"]),
            ("stop", vec!["stops", "stopped", "stopping"]),
            ("queries", vec!["query", "querying", "queried"]),
            ("used", vec!["user"]),
            ("branches", vec!["branch", "branched"]),
            ("making", vec!["make", "makes"]),
        ] {
            let forms = forms(typed);
            for form in wanted {
                assert_eq!(forms.contains(&form.to_string()), form != "user", "{typed}: {form} in {forms:?}");
            }
            assert!(!forms.contains(&typed.to_string()));
        }
        for typed in ["the", "process", "status", "bring", "é́cole", "abc1"] {
            let forms = forms(typed);
            assert!(!forms.iter().any(|f| f.len() < 4 && typed != "the"), "{typed}: {forms:?}");
        }
        assert!(forms("the").is_empty());
    }

    #[test]
    fn marks_are_counted_as_the_window_counts() {
        // Four UTF-8 bytes and two units; two bytes and one unit.
        let text = "🔔 é halt";
        assert_eq!(in_utf16(text, &[8..12]), vec![Mark { from: 5, to: 9 }]);
        let marked = format!("🔔 {OPEN}é{CLOSE} {OPEN}halt{CLOSE}");
        assert_eq!(places(&marked), vec![5..7, 8..12]);
    }

    #[test]
    fn a_snippet_shows_the_match_on_one_line() {
        let text = format!("{} the wanted\n\n  word {}", "é ".repeat(300), "tail ".repeat(200));
        let from = text.find("wanted").unwrap();
        let shown = snippet(&text, &[from..from + 6, from + 10..from + 14]);
        assert!(shown.text.starts_with('…') && shown.text.ends_with('…'), "{}", shown.text);
        assert!(shown.text.contains("the wanted word tail"), "{}", shown.text);
        let units: Vec<u16> = shown.text.encode_utf16().collect();
        let marked: Vec<String> = shown.marks.iter().map(|m| String::from_utf16(&units[m.from as usize..m.to as usize]).unwrap()).collect();
        assert_eq!(marked, ["wanted", "word"]);
        // No match and no text are no trouble.
        assert_eq!(snippet("", &[]).text, "");
        assert_eq!(snippet("short", &[]).text, "short");
        // One long word without a space.
        let long = "x".repeat(2_000);
        assert!(snippet(&long, &[0..2_000]).text.len() <= SNIPPET + 6);
        // The match is shown also where no white space follows it for long.
        for path in ["/a-long-path".repeat(60), "é".repeat(400)] {
            let text = format!("it stands before needle{path} and after");
            let from = text.find("needle").unwrap();
            let shown = snippet(&text, &[from..from + 6]);
            assert_eq!(shown.marks, [Mark { from: 17, to: 23 }], "{shown:?}");
            assert!(shown.text.len() <= SNIPPET + 6);
        }
        // A match longer than the sentence is marked as far as it is shown.
        let shown = snippet(&long, &[0..2_000]);
        assert!(shown.marks.len() == 1 && shown.marks[0].from == 0 && shown.marks[0].to > 100, "{shown:?}");
    }
}
