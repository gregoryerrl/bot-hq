//! Find in record: the window's questions to the index
//! ([`crate::storage::record_index`]).
//!
//! For the window only: no MCP tool, no `app_control` action and no plugin
//! capability names these commands (a test checks it). Nothing here answers,
//! sends or changes anything, and no error repeats what was typed.

use crate::core::session::resolve_session_project;
use crate::storage::record_index::around::{Lines, Spot};
use crate::storage::record_index::parts::Field;
use crate::storage::record_index::query::{Among, Asked, Hit, Kind, Older, Order, Place, Question, Shown, Whole, Words};
use crate::storage::record_index::{RecordIndex, State, Trouble, Who};
use crate::storage::{tray_decider, Storage};
use crate::tauri_cmd::error::AppError;
use crate::tauri_events::AgentMessage;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

impl From<Trouble> for AppError {
    fn from(trouble: Trouble) -> Self {
        AppError::DbError(trouble.to_string())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindKind {
    Message,
    Document,
    Card,
    /// A file of the Context Library.
    Library,
}

/// Who said it: the user, a Driver, a participant of the session, or bot-hq.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindWho {
    User,
    Driver,
    Agent,
    Host,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindOrder {
    Best,
    Newest,
}

/// What the page asks. An empty list and a null leave that open.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FindQuestion {
    pub typed: String,
    pub kinds: Vec<FindKind>,
    pub who: Vec<FindWho>,
    pub project: Option<String>,
    /// Open sessions only, or closed ones only: a file of the Library is in
    /// neither, nor in the session `session_id` names.
    pub open: Option<bool>,
    pub session_id: Option<String>,
    /// In ms: from this moment on, and before that one.
    pub from: Option<i64>,
    pub before: Option<i64>,
    pub order: FindOrder,
}

/// Where the next page of "newest first" goes on; handed back as it came.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
pub struct FindOlder {
    pub message: i64,
    pub other_at: i64,
    pub other: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FindAnswer {
    /// Nothing that can be searched was typed.
    Nothing,
    /// The index is not open yet, or it is made again.
    NotYet,
    /// A newer question took this one's place.
    Replaced,
    /// The numbers of the rows that match, in order: up to a thousand of
    /// `total` for "best first", a page for "newest first". `find_page` reads
    /// them.
    Found { rows: Vec<i64>, total: Option<i64>, older: Option<FindOlder> },
}

/// A place that matched, in UTF-16 units of the text beside it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct FindMark {
    pub from: u32,
    pub to: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct FindText {
    pub text: String,
    pub marks: Vec<FindMark>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FindPlace {
    Message,
    /// Part `part` of `parts`, counted from 0, and the heading it stands under.
    /// `document` is its number, which opens it: `slug` is masked.
    Document { document: i64, slug: String, part: i64, parts: i64, heading: Option<String> },
    /// `decided_by` as the tray shows it; `decided_by_unknown` says why nobody
    /// can tell.
    Card { status: String, picked: Option<String>, decided_by: Option<String>, decided_by_unknown: Option<String> },
    /// A file of the Library of the source's project; its parts are counted as
    /// a document's. `file` is its number in the Library's list, which opens it:
    /// `path` is masked. Null when it does not stand there.
    Library { file: Option<i64>, path: String, part: i64, parts: i64, heading: Option<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct FindSession {
    pub id: String,
    pub title: String,
    pub open: bool,
}

/// Where a hit stands: what both the list and the reader show above it.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct FindSource {
    pub row: i64,
    /// Null for a file of the Library.
    pub session: Option<FindSession>,
    pub project: Option<String>,
    pub at: i64,
    pub who: FindWho,
    pub place: FindPlace,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FindHit {
    pub source: FindSource,
    pub snippet: FindText,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FindPage {
    pub hits: Vec<FindHit>,
    /// How many of the rows asked for were read; the next page starts there.
    pub read: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindField {
    Question,
    Option,
    Command,
    Pick,
    Urgent,
    Refusal,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FindSection {
    /// Which field of a card; null for the other kinds.
    pub field: Option<FindField>,
    pub body: FindText,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FoundText {
    pub source: FindSource,
    pub sections: Vec<FindSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FindState {
    /// The app has just started and has not opened the index yet.
    Starting,
    /// Every message up to `done` is in, of `last`: numbers of messages, which
    /// say how far it is and count nothing.
    Building { done: i64, last: i64 },
    Complete,
    /// It waits: the disk has `free` bytes left, and nothing is written to the
    /// index before `needed` are free.
    LowDisk { free: i64, needed: i64 },
    /// It stands still at `step` and is tried again.
    Failed { step: String, code: Option<String> },
}

/// Where a session's chat is read, as a view of the record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordSpot {
    /// Around a message, with it.
    Message { id: i64 },
    /// Around a moment, in ms.
    Moment { at: i64 },
    /// The rows before a message, or after it.
    Before { id: i64 },
    After { id: i64 },
}

/// Rows in the order of the chat, and whether more stand on each side that was
/// read.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecordLines {
    pub lines: Vec<AgentMessage>,
    pub older: bool,
    pub newer: bool,
}

fn who(who: Who) -> FindWho {
    match who {
        Who::User => FindWho::User,
        Who::Driver => FindWho::Driver,
        Who::Agent => FindWho::Agent,
        Who::Host => FindWho::Host,
    }
}

fn text(shown: Shown) -> FindText {
    FindText { text: shown.text, marks: shown.marks.into_iter().map(|m| FindMark { from: m.from, to: m.to }).collect() }
}

fn place(place: Place) -> FindPlace {
    match place {
        Place::Message => FindPlace::Message,
        Place::Document { document, slug, part, parts, heading } => FindPlace::Document { document, slug, part, parts, heading },
        Place::Card { status, picked, actor } => {
            let picked = picked.filter(|_| status == "answered");
            let (decided_by, decided_by_unknown) = match tray_decider(&status, Ok(Some(actor))) {
                None => (None, None),
                Some(Ok(by)) => (Some(by), None),
                Some(Err(why)) => (None, Some(why)),
            };
            FindPlace::Card { status, picked, decided_by, decided_by_unknown }
        }
        Place::Library { file, path, part, parts, heading, .. } => FindPlace::Library { file, path, part, parts, heading },
    }
}

struct SessionFacts {
    title: String,
    open: bool,
    project: Option<String>,
}

/// Title, open or closed, and project of each session, or of those in `only`.
/// The project is the one every other page names.
async fn session_facts(storage: &Storage, only: Option<&[&str]>) -> anyhow::Result<HashMap<String, SessionFacts>> {
    type Row = (String, String, bool, Option<String>, Option<String>, Option<String>);
    let sql = format!(
        "SELECT s.id, s.title, s.closed_at IS NULL AND s.archived = 0, s.base_repo_path, s.working_repo_path, d.project
         FROM sessions s LEFT JOIN project_drivers d ON d.session_id = s.id {}",
        if only.is_some() { "WHERE id IN (SELECT value FROM json_each(?))" } else { "" }
    );
    let mut read = sqlx::query_as::<_, Row>(&sql);
    if let Some(only) = only {
        read = read.bind(serde_json::to_string(only)?);
    }
    let mut projects: HashMap<(Option<String>, Option<String>), Option<String>> = HashMap::new();
    let mut out = HashMap::new();
    for (id, title, open, base, working, driver_project) in read.fetch_all(storage.pool()).await? {
        // Of a worktree's session only the base folder counts.
        let folders = (base.clone(), working.filter(|_| base.is_none()));
        let project = if driver_project.is_some() {
            driver_project
        } else {
            match projects.get(&folders) {
                Some(project) => project.clone(),
                None => {
                    let (project, _) = resolve_session_project(storage, folders.0.as_deref(), folders.1.as_deref().map(Path::new)).await;
                    projects.insert(folders, project.clone());
                    project
                }
            }
        };
        out.insert(id, SessionFacts { title, open, project });
    }
    Ok(out)
}

pub(crate) async fn session_ids_in_project(storage: &Storage, project: &str) -> anyhow::Result<Vec<String>> {
    Ok(session_facts(storage, None)
        .await?
        .into_iter()
        .filter_map(|(id, facts)| (facts.project.as_deref() == Some(project)).then_some(id))
        .collect())
}

pub(crate) async fn session_project_membership(
    storage: &Storage, only: Option<&[&str]>,
) -> anyhow::Result<HashMap<String, String>> {
    Ok(session_facts(storage, only).await?.into_iter()
        .filter_map(|(id, facts)| facts.project.map(|project| (id, project))).collect())
}

fn source(row: i64, session: String, at: i64, by: Who, stands: Place, facts: &HashMap<String, SessionFacts>) -> Option<FindSource> {
    let (session, project) = match &stands {
        Place::Library { project, .. } => (None, Some(project.clone())),
        _ => {
            let facts = facts.get(&session)?;
            (Some(FindSession { title: facts.title.clone(), open: facts.open, id: session }), facts.project.clone())
        }
    };
    Some(FindSource { row, session, project, at, who: who(by), place: place(stands) })
}

async fn asked(storage: &Storage, index: &RecordIndex, question: FindQuestion, older: Option<FindOlder>) -> Result<FindAnswer, AppError> {
    let Some(words) = Words::parse(&question.typed) else { return Ok(FindAnswer::Nothing) };
    // Taken before the first wait: a newer question has a higher one, however
    // long this one reads which sessions it is about.
    let number = index.number();
    let among = if question.project.is_some() || question.open.is_some() {
        let mut facts = session_facts(storage, None).await?;
        facts.retain(|id, s| {
            question.project.as_ref().is_none_or(|p| s.project.as_ref() == Some(p))
                && question.open.is_none_or(|open| s.open == open)
                && question.session_id.as_ref().is_none_or(|wanted| wanted == id)
        });
        // A file of the Library is in no session, neither an open nor a closed one.
        let library = question.project.filter(|_| question.open.is_none() && question.session_id.is_none());
        Some(Among { sessions: facts.into_keys().collect(), library })
    } else {
        question.session_id.map(|id| Among { sessions: vec![id], library: None })
    };
    let kind = |k: &FindKind| match k {
        FindKind::Message => Kind::Message,
        FindKind::Document => Kind::Document,
        FindKind::Card => Kind::Card,
        FindKind::Library => Kind::Library,
    };
    let by = |w: &FindWho| match w {
        FindWho::User => Who::User,
        FindWho::Driver => Who::Driver,
        FindWho::Agent => Who::Agent,
        FindWho::Host => Who::Host,
    };
    let question = Question {
        words,
        kinds: question.kinds.iter().map(kind).collect(),
        who: question.who.iter().map(by).collect(),
        among,
        from: question.from,
        before: question.before,
        order: match question.order {
            FindOrder::Best => Order::Best,
            FindOrder::Newest => Order::Newest,
        },
    };
    let older = older.map_or(Older::default(), |o| Older { message: o.message, other: (o.other_at, o.other) });
    Ok(match index.ask(number, &question, older).await? {
        Asked::NotYet => FindAnswer::NotYet,
        Asked::Replaced => FindAnswer::Replaced,
        Asked::Found(found) => FindAnswer::Found {
            rows: found.rows,
            total: found.total,
            older: found.older.map(|o| FindOlder { message: o.message, other_at: o.other.0, other: o.other.1 }),
        },
    })
}

async fn page(storage: &Storage, index: &RecordIndex, typed: &str, rows: &[i64]) -> Result<FindPage, AppError> {
    let Some(words) = Words::parse(typed) else { return Ok(FindPage { hits: Vec::new(), read: 0 }) };
    let (hits, read) = index.hits(storage.pool(), &words, rows).await?;
    let sessions: Vec<&str> = hits.iter().map(|h| h.session.as_str()).collect();
    let facts = session_facts(storage, Some(&sessions)).await?;
    let hit = |h: Hit| Some(FindHit { source: source(h.row, h.session, h.at, h.who, h.place, &facts)?, snippet: text(h.snippet) });
    Ok(FindPage { hits: hits.into_iter().filter_map(hit).collect(), read })
}

async fn whole(storage: &Storage, index: &RecordIndex, typed: &str, row: i64, all: bool) -> Result<Option<FoundText>, AppError> {
    let Some(words) = Words::parse(typed) else { return Ok(None) };
    let Some(Whole { row, session, at, who, place, sections }) = index.whole(storage.pool(), &words, row, all).await? else { return Ok(None) };
    let facts = session_facts(storage, Some(&[&session])).await?;
    let field = |f: Field| match f {
        Field::Question => FindField::Question,
        Field::Option => FindField::Option,
        Field::Command => FindField::Command,
        Field::Pick => FindField::Pick,
        Field::Urgent => FindField::Urgent,
        Field::Refusal => FindField::Refusal,
    };
    let sections = sections.into_iter().map(|(f, shown)| FindSection { field: f.map(field), body: text(shown) }).collect();
    Ok(source(row, session, at, who, place, &facts).map(|source| FoundText { source, sections }))
}

async fn around(storage: &Storage, index: &RecordIndex, session_id: String, spot: RecordSpot) -> Result<RecordLines, AppError> {
    let spot = match spot {
        RecordSpot::Message { id } => Spot::Message(id),
        RecordSpot::Before { id } => Spot::Before(id),
        RecordSpot::After { id } => Spot::After(id),
        RecordSpot::Moment { at } => {
            let at = chrono::DateTime::from_timestamp_millis(at).ok_or_else(|| AppError::Validation("no such moment".into()))?;
            Spot::Moment(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        }
    };
    let Lines { lines, older, newer } = index.around(storage.pool(), &session_id, spot).await?;
    let lines = lines
        .into_iter()
        .map(|l| AgentMessage { id: l.id, session_id: session_id.clone(), author: l.author, kind: l.kind, content: l.content, created_at: l.created_at })
        .collect();
    Ok(RecordLines { lines, older, newer })
}

/// Ask the index. A question asked while another one runs takes its place.
#[tauri::command]
#[specta::specta]
pub async fn find_in_record(
    storage: tauri::State<'_, Arc<Storage>>,
    index: tauri::State<'_, Arc<RecordIndex>>,
    question: FindQuestion,
    older: Option<FindOlder>,
) -> Result<FindAnswer, AppError> {
    asked(&storage, &index, question, older).await
}

/// The hits of `rows`, in their order: at most fifty, and fewer when their
/// texts are large. A row whose source changed since it was indexed is left
/// out.
#[tauri::command]
#[specta::specta]
pub async fn find_page(
    storage: tauri::State<'_, Arc<Storage>>,
    index: tauri::State<'_, Arc<RecordIndex>>,
    typed: String,
    rows: Vec<i64>,
) -> Result<FindPage, AppError> {
    page(&storage, &index, &typed, &rows).await
}

/// One hit whole: a message, a card by its fields, or the part of a document or
/// a file of the Library (`all` for all of it). Null when its source changed since it was indexed.
#[tauri::command]
#[specta::specta]
pub async fn read_found(
    storage: tauri::State<'_, Arc<Storage>>,
    index: tauri::State<'_, Arc<RecordIndex>>,
    typed: String,
    row: i64,
    all: bool,
) -> Result<Option<FoundText>, AppError> {
    whole(&storage, &index, &typed, row, all).await
}

/// A session's chat at the place of a hit: a view of the record, masked as a
/// hit is, for the page that shows it and does nothing else.
#[tauri::command]
#[specta::specta]
pub async fn read_record_around(
    storage: tauri::State<'_, Arc<Storage>>,
    index: tauri::State<'_, Arc<RecordIndex>>,
    session_id: String,
    spot: RecordSpot,
) -> Result<RecordLines, AppError> {
    around(&storage, &index, session_id, spot).await
}

/// How far the index is.
#[tauri::command]
#[specta::specta]
pub fn find_state(index: tauri::State<'_, Arc<RecordIndex>>) -> FindState {
    match index.state() {
        State::Starting => FindState::Starting,
        State::Building { done, last } => FindState::Building { done, last },
        State::Complete => FindState::Complete,
        State::LowDisk { free, needed } => FindState::LowDisk { free: free as i64, needed: needed as i64 },
        State::Failed { step, code } => FindState::Failed { step: step.to_string(), code },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn typed(typed: &str) -> FindQuestion {
        FindQuestion {
            typed: typed.into(),
            kinds: Vec::new(),
            who: Vec::new(),
            project: None,
            open: None,
            session_id: None,
            from: None,
            before: None,
            order: FindOrder::Best,
        }
    }

    async fn rows(storage: &Storage, index: &RecordIndex, question: FindQuestion) -> Vec<i64> {
        match asked(storage, index, question, None).await.unwrap() {
            FindAnswer::Found { rows, .. } => rows,
            other => panic!("{other:?}"),
        }
    }

    /// From what is typed to a card's fields, with the project, the session and
    /// the decider every other page names.
    #[tokio::test]
    async fn a_question_its_page_and_a_hit_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot-hq.db");
        let storage = Storage::open(&path).await.unwrap();
        storage.upsert_project("alpha", "alpha", Some("/repos/alpha-web"), None, None).await.unwrap();
        storage.create_session("s1", "one", Some("/repos/alpha-web")).await.unwrap();
        storage.create_session("s2", "two", Some("/repos/beta")).await.unwrap();
        storage.post_to_channel("s2", "participant", Some("hands"), "text", "a zebra in two", None).await.unwrap();
        let options = ["yes".to_string(), "no".to_string()];
        storage
            .insert_tray_entry("s1", "c-1", "hands", crate::storage::QuestionKind::Choice, "zebra?", Some(&options), None, None)
            .await
            .unwrap();
        sqlx::query("UPDATE session_tray SET status = 'answered', picked_option = 'yes', answered_at = '2026-12-25T00:00:00.000Z'")
            .execute(storage.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET closed_at = '2026-12-25T00:00:00.000Z' WHERE id = 's2'").execute(storage.pool()).await.unwrap();
        let atom = |body: &str| crate::storage::Atom { heading_path: "Beasts".into(), body: body.into(), code_hash: None };
        storage.replace_atoms_for_file("alpha", "notes.md", &[atom("a lion")], "2026-12-25T00:00:00+00:00").await.unwrap();
        let index = RecordIndex::new(&path, crate::policy::secret_scan::redact, |_| None);
        assert!(matches!(asked(&storage, &index, typed("zebra"), None).await.unwrap(), FindAnswer::NotYet));
        assert!(matches!(asked(&storage, &index, typed(" ?! "), None).await.unwrap(), FindAnswer::Nothing));
        let task = tokio::spawn(Arc::clone(&index).run());
        for _ in 0..400 {
            if index.state() == State::Complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(index.state(), State::Complete);

        let all = rows(&storage, &index, typed("zebra")).await;
        assert_eq!(all.len(), 2);
        let found = page(&storage, &index, "zebra", &all).await.unwrap();
        let in_session = |source: &FindSource, id: &str| source.session.as_ref().is_some_and(|s| s.id == id);
        let card = found.hits.iter().find(|h| in_session(&h.source, "s1")).unwrap();
        let one = FindSession { id: "s1".into(), title: "one".into(), open: true };
        assert_eq!((card.source.project.as_deref(), card.source.session.as_ref()), (Some("alpha"), Some(&one)));
        assert_eq!(card.source.who, FindWho::User);
        let decided = FindPlace::Card { status: "answered".into(), picked: Some("yes".into()), decided_by: Some("the user".into()), decided_by_unknown: None };
        assert_eq!(card.source.place, decided);
        assert_eq!(card.snippet.marks, [FindMark { from: 0, to: 5 }]);
        let read = whole(&storage, &index, "zebra", card.source.row, false).await.unwrap().unwrap();
        assert_eq!(read.sections.iter().map(|s| s.field.unwrap()).collect::<Vec<_>>(), [FindField::Question, FindField::Option, FindField::Option, FindField::Pick]);
        assert_eq!(read.source, card.source);
        let message = found.hits.iter().find(|h| in_session(&h.source, "s2")).unwrap().source.clone();
        // An unregistered folder names the project by itself, as elsewhere.
        assert_eq!((message.project.as_deref(), message.session.as_ref().unwrap().open), (Some("beta"), false));

        let only = |change: fn(&mut FindQuestion)| {
            let mut question = typed("zebra");
            change(&mut question);
            question
        };
        assert_eq!(rows(&storage, &index, only(|q| q.project = Some("alpha".into()))).await, [card.source.row]);
        assert_eq!(rows(&storage, &index, only(|q| q.open = Some(false))).await, [message.row]);
        assert_eq!(rows(&storage, &index, only(|q| q.session_id = Some("s2".into()))).await, [message.row]);
        assert_eq!(rows(&storage, &index, only(|q| (q.session_id, q.open) = (Some("s2".into()), Some(true)))).await, Vec::<i64>::new());
        assert_eq!(rows(&storage, &index, only(|q| q.kinds = vec![FindKind::Card])).await, [card.source.row]);
        assert_eq!(rows(&storage, &index, only(|q| q.who = vec![FindWho::Agent])).await, [message.row]);

        // A file of the Library: in its project, and in no session.
        let lion = |change: fn(&mut FindQuestion)| {
            let mut question = typed("lion");
            change(&mut question);
            question
        };
        let file = rows(&storage, &index, lion(|q| q.project = Some("alpha".into()))).await;
        assert_eq!((file.len(), &file), (1, &rows(&storage, &index, lion(|q| q.kinds = vec![FindKind::Library])).await));
        assert_eq!(rows(&storage, &index, lion(|q| q.project = Some("beta".into()))).await, Vec::<i64>::new());
        assert_eq!(rows(&storage, &index, lion(|q| q.open = Some(true))).await, Vec::<i64>::new());
        assert_eq!(rows(&storage, &index, lion(|q| q.session_id = Some("s1".into()))).await, Vec::<i64>::new());
        let read = whole(&storage, &index, "lion", file[0], true).await.unwrap().unwrap();
        assert_eq!((read.source.project.as_deref(), read.source.session), (Some("alpha"), None));
        assert_eq!(read.source.place, FindPlace::Library { file: None, path: "notes.md".into(), part: 0, parts: 1, heading: Some("Beasts".into()) });
        assert_eq!(read.sections[0].body.text, "# Beasts\n\na lion\n\n");
        task.abort();

        let RecordLines { lines, older, newer } = around(&storage, &index, "s2".into(), RecordSpot::Message { id: message.row }).await.unwrap();
        assert_eq!((lines.iter().map(|l| l.content.as_str()).collect::<Vec<_>>(), older, newer), (vec!["a zebra in two"], false, false));
        let then = around(&storage, &index, "s2".into(), RecordSpot::Moment { at: message.at }).await.unwrap();
        assert_eq!(then.lines[0].id, message.row);
        assert!(around(&storage, &index, "s2".into(), RecordSpot::Moment { at: i64::MAX }).await.is_err());
    }

    /// The index over what `storage` holds, once it is complete.
    async fn complete(path: &Path) -> (Arc<RecordIndex>, tokio::task::JoinHandle<()>) {
        let index = RecordIndex::new(path, crate::policy::secret_scan::redact, |_| None);
        let task = tokio::spawn(Arc::clone(&index).run());
        for _ in 0..400 {
            if index.state() == State::Complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(index.state(), State::Complete);
        (index, task)
    }

    /// Asks about the open sessions and stops where it has to read which those
    /// are: every connection is taken, so no answer can be there however fast
    /// one would come. They are free again when this returns.
    async fn stopped_at_the_sessions<'a>(
        storage: &'a Storage,
        index: &'a RecordIndex,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<FindAnswer, AppError>> + use<'a>>> {
        let mut taken = Vec::new();
        for _ in 0..storage.pool().options().get_max_connections() {
            taken.push(storage.pool().acquire().await.unwrap());
        }
        let mut question = Box::pin(asked(storage, index, FindQuestion { open: Some(true), ..typed("zebra") }, None));
        assert!(futures::poll!(&mut question).is_pending());
        question
    }

    /// Questions stand in the order they were asked: one that first reads which
    /// sessions it is about does not take the place of a later one.
    #[tokio::test]
    async fn an_older_question_never_replaces_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot-hq.db");
        let storage = Storage::open(&path).await.unwrap();
        storage.create_session("s1", "one", None).await.unwrap();
        storage.post_to_channel("s1", "participant", Some("hands"), "text", "a zebra", None).await.unwrap();
        let (index, task) = complete(&path).await;
        let older = stopped_at_the_sessions(&storage, &index).await;
        assert_eq!(rows(&storage, &index, typed("zebra")).await.len(), 1);
        assert!(matches!(older.await.unwrap(), FindAnswer::Replaced));
        // Asked alone it is answered.
        assert_eq!(rows(&storage, &index, FindQuestion { open: Some(true), ..typed("zebra") }).await.len(), 1);
        task.abort();
    }

    /// And so before the index is open.
    #[tokio::test]
    async fn an_older_question_never_replaces_a_newer_one_before_the_index_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot-hq.db");
        let storage = Storage::open(&path).await.unwrap();
        let index = RecordIndex::new(&path, crate::policy::secret_scan::redact, |_| None);
        let older = stopped_at_the_sessions(&storage, &index).await;
        assert!(matches!(asked(&storage, &index, typed("zebra"), None).await.unwrap(), FindAnswer::NotYet));
        assert!(matches!(older.await.unwrap(), FindAnswer::Replaced));
    }

    /// A hit names its document or its file by number: the name it shows is
    /// masked, and opens nothing where a value was masked in it.
    #[tokio::test]
    async fn a_hit_names_its_document_and_its_file_by_number() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot-hq.db");
        let storage = Storage::open(&path).await.unwrap();
        storage.upsert_project("alpha", "alpha", Some("/repos/alpha-web"), None, None).await.unwrap();
        storage.create_session("s1", "one", Some("/repos/alpha-web")).await.unwrap();
        // Of a credential's shape, made here: it was never one.
        let made = format!("gh{}_{}", "p", "A1b2C3d4E5f6".repeat(3));
        storage.upsert_session_document("s1", "first", "a lion", None).await.unwrap();
        let document = storage.upsert_session_document("s1", &format!("about-{made}"), "a zebra", None).await.unwrap();
        storage.upsert_cl_index("alpha", "first.md", "", None).await.unwrap();
        let name = format!("notes/{made}.md");
        let file = storage.upsert_cl_index("alpha", &name, "", None).await.unwrap();
        let atom = |body: &str| crate::storage::Atom { heading_path: "Beasts".into(), body: body.into(), code_hash: None };
        storage.replace_atoms_for_file("alpha", &name, &[atom("a zebra")], "2026-12-25T00:00:00+00:00").await.unwrap();
        // A file the Library's own list does not name.
        storage.replace_atoms_for_file("alpha", "unlisted.md", &[atom("a tiger")], "2026-12-25T00:00:00+00:00").await.unwrap();
        let (index, task) = complete(&path).await;
        let place = async |typed_words: &str, kind: FindKind| {
            let rows = rows(&storage, &index, FindQuestion { kinds: vec![kind], ..typed(typed_words) }).await;
            let hits = page(&storage, &index, typed_words, &rows).await.unwrap().hits;
            assert_eq!(hits.len(), 1, "{typed_words}");
            assert!(!format!("{hits:?}").contains(&made));
            let whole = whole(&storage, &index, typed_words, rows[0], true).await.unwrap().unwrap();
            assert_eq!(whole.source, hits[0].source);
            serde_json::to_value(&hits[0].source.place).unwrap()
        };
        assert_eq!(place("zebra", FindKind::Document).await["document"], serde_json::json!(document));
        assert_eq!(place("zebra", FindKind::Library).await["file"], serde_json::json!(file));
        let unlisted = place("tiger", FindKind::Library).await;
        assert_eq!(unlisted.get("file"), Some(&serde_json::Value::Null), "it says that there is no number: {unlisted}");
        task.abort();
    }

    /// Neither an agent nor a plugin reaches the search: the commands are named
    /// in the window's own list and nowhere else in what ships.
    #[test]
    fn only_the_window_can_search() {
        let commands = ["find_in_record", "find_page", "read_found", "read_record_around", "find_state"];
        let mut named = Vec::new();
        let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    if commands.iter().any(|c| source.contains(c)) || source.contains("RecordIndex") {
                        named.push(path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap().components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"));
                    }
                }
            }
        }
        named.sort();
        assert_eq!(
            named,
            [
                "src/main.rs",
                // The boundary: its tests take the file's path from the index.
                "src/policy/boundary.rs",
                "src/policy/private_path.rs",
                "src/policy/sandbox_settings.rs",
                "src/storage/record_index/around.rs",
                "src/storage/record_index/build.rs",
                "src/storage/record_index/mod.rs",
                "src/storage/record_index/query.rs",
                "src/storage/record_index/tests.rs",
                "src/tauri_cmd/find.rs",
                "src/tauri_specta_gen.rs"
            ]
        );
    }
}
