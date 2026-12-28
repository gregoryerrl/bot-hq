//! The index against the app's own record: a file database in a folder of its
//! own, written through `Storage` where it has the door.

use super::around::{Spot, SIDE};
use super::build::Indexer;
use super::query::*;
use super::*;
use crate::policy::secret_scan::redact;
use crate::storage::{Atom, QuestionKind, Storage};

/// A value of a credential's shape, made here: it was never one.
fn made_secret() -> String {
    format!("gh{}_{}", "p", "A1b2C3d4E5f6".repeat(3))
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    db: Storage,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bot-hq.db");
    let db = Storage::open(&path).await.unwrap();
    db.create_session("s1", "one", None).await.unwrap();
    db.create_session("s2", "two", None).await.unwrap();
    Fixture { _dir: dir, path, db }
}

impl Fixture {
    async fn row(&self, session: &str, origin: &str, kind: &str, text: &str) -> i64 {
        let author = if origin == "participant" { "hands" } else { "user" };
        sqlx::query_scalar("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING id")
            .bind(session)
            .bind(origin)
            .bind(kind)
            .bind(text)
            .bind(author)
            .bind(crate::storage::now_utc())
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    async fn sent(&self, request: &str, message: i64) {
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('s2', 1, ?, 's1', 'x', ?)")
            .bind(request)
            .bind(message)
            .execute(self.db.pool())
            .await
            .unwrap();
    }

    async fn doc(&self, session: &str, slug: &str, body: &str) {
        sqlx::query(
            "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4) \
             ON CONFLICT(session_id, slug) DO UPDATE SET body = ?3, updated_at = ?4",
        )
        .bind(session)
        .bind(slug)
        .bind(body)
        .bind(crate::storage::now_utc())
        .execute(self.db.pool())
        .await
        .unwrap();
    }

    async fn card(&self, choice: &str, prompt: &str, options: &[&str]) {
        let options: Vec<String> = options.iter().map(|o| o.to_string()).collect();
        self.db.insert_tray_entry("s1", choice, "hands", QuestionKind::Choice, prompt, Some(&options), None, None).await.unwrap();
    }

    async fn answer(&self, choice: &str, picked: &str, actor: Option<&str>) {
        sqlx::query("UPDATE session_tray SET status = 'answered', picked_option = ?, decision_actor_json = ?, answered_at = ? WHERE choice_id = ?")
            .bind(picked)
            .bind(actor)
            .bind(crate::storage::now_utc())
            .bind(choice)
            .execute(self.db.pool())
            .await
            .unwrap();
    }

    /// A file as the Library's scan writes its sections, changed at `minute`.
    async fn file(&self, minute: usize, project: &str, path: &str, sections: &[(&str, &str)]) {
        let atom = |(heading, body): &(&str, &str)| Atom { heading_path: heading.to_string(), body: body.to_string(), code_hash: None };
        let sections: Vec<Atom> = sections.iter().map(atom).collect();
        self.db.replace_atoms_for_file(project, path, &sections, &format!("2026-12-25T01:{minute:02}:03.456789+00:00")).await.unwrap();
    }

    fn index(&self) -> Arc<RecordIndex> {
        RecordIndex::new(&self.path, redact, |_| None)
    }

    async fn indexer(&self) -> Result<Indexer, Trouble> {
        Indexer::open(&self.path, &self.path.with_file_name(FILE_NAME), redact).await
    }

    /// Asked before the file is deleted: Windows deletes no file that is still
    /// open. The last connection to close takes the log with it, so a log that
    /// stands tells of an open one on every system.
    fn nothing_holds_the_index(&self) {
        assert!(!self.path.with_file_name(format!("{FILE_NAME}-wal")).exists(), "a connection to the index is still open");
    }

    /// Everything there is, indexed; and the index open for questions.
    async fn indexed(&self) -> (Arc<RecordIndex>, Indexer) {
        let mut indexer = self.indexer().await.unwrap();
        all(&mut indexer).await;
        let index = self.index();
        index.open_readers().await.unwrap();
        (index, indexer)
    }
}

async fn all(indexer: &mut Indexer) {
    while indexer.step().await.unwrap() {}
    while indexer.sweep_documents().await.unwrap() {}
    while indexer.sweep_cards().await.unwrap() {}
    while indexer.sweep_library().await.unwrap() {}
}

fn question(typed: &str) -> Question {
    Question {
        words: Words::parse(typed).unwrap(),
        kinds: Vec::new(),
        who: Vec::new(),
        among: None,
        from: None,
        before: None,
        order: Order::Best,
    }
}

async fn ask(index: &RecordIndex, question: &Question) -> Vec<i64> {
    match index.ask(index.number(),question, Older::default()).await.unwrap() {
        Asked::Found(found) => found.rows,
        other => panic!("{other:?}"),
    }
}

async fn hits(f: &Fixture, index: &RecordIndex, typed: &str) -> Vec<Hit> {
    let question = question(typed);
    let rows = ask(index, &question).await;
    index.hits(f.db.pool(), &question.words, &rows).await.unwrap().0
}

fn marked_words(shown: &Shown) -> Vec<String> {
    let units: Vec<u16> = shown.text.encode_utf16().collect();
    shown.marks.iter().map(|m| String::from_utf16(&units[m.from as usize..m.to as usize]).unwrap()).collect()
}

#[tokio::test]
async fn whose_words_a_message_holds() {
    let f = fixture().await;
    let old = f.row("s1", "user", "text", "zebra from before the ledger").await;
    let typed = f.row("s1", "user", "text", "zebra as typed").await;
    f.db.record_user_words("s1", typed, "zebra as typed").await.unwrap();
    // A card's answer: his words are recorded, and the row is bot-hq's.
    let answer = f.row("s1", "user", "text", "zebra answered, and a command's output").await;
    f.db.record_user_words("s1", answer, "Q: zebra? → Picked: yes").await.unwrap();
    let wrapped = f.row("s1", "user", "text", "zebra of a plugin").await;
    let direction = f.row("s1", "system", "system_notice", "zebra of a Driver").await;
    f.sent("brief-1", direction).await;
    let wake = f.row("s1", "system", "system_notice", "zebra of a watch").await;
    f.sent("watch:1:2", wake).await;
    let relay = f.row("s1", "system", "system_notice", "zebra of a peer").await;
    f.sent("relay:7", relay).await;
    let agent = f.row("s1", "participant", "text", "zebra of an agent").await;
    let (index, _) = f.indexed().await;
    let mut who: Vec<(i64, Who)> = hits(&f, &index, "zebra").await.into_iter().map(|h| (h.row, h.who)).collect();
    who.sort_by_key(|(row, _)| *row);
    assert_eq!(
        who,
        [
            (old, Who::User),
            (typed, Who::User),
            (answer, Who::Host),
            (wrapped, Who::Host),
            (direction, Who::Driver),
            (wake, Who::Host),
            (relay, Who::Host),
            (agent, Who::Agent)
        ]
    );
    let mut mine = question("zebra");
    mine.who = vec![Who::User, Who::Driver];
    let mut mine = ask(&index, &mine).await;
    mine.sort();
    assert_eq!(mine, [old, typed, direction]);
}

/// His words are recorded just after their message: indexed in between, the
/// message is his from the next look on.
#[tokio::test]
async fn a_message_read_before_its_words_were_recorded_is_his_at_the_next_look() {
    let f = fixture().await;
    let secret = made_secret();
    let first = f.row("s1", "user", "text", "the first").await;
    f.db.record_user_words("s1", first, "the first").await.unwrap();
    let text = format!("zebra {secret}");
    let late = f.row("s1", "user", "text", &text).await;
    let (index, mut indexer) = f.indexed().await;
    assert_eq!(hits(&f, &index, "zebra").await[0].who, Who::Host);
    assert!(Words::parse(&secret).is_some() && hits(&f, &index, &format!("{secret} ")).await.is_empty());
    f.db.record_user_words("s1", late, &text).await.unwrap();
    // The same with a stop in between.
    drop(indexer);
    indexer = f.indexer().await.unwrap();
    all(&mut indexer).await;
    let found = hits(&f, &index, &format!("{secret} ")).await;
    assert_eq!((found.len(), found[0].row, found[0].who), (1, late, Who::User));
    assert!(!indexer.step().await.unwrap(), "once is enough");
}

/// What the user typed stands as typed. Everything else is masked in the index
/// and where it is shown, rows from before bot-hq masked them included.
#[tokio::test]
async fn only_what_he_typed_is_indexed_and_shown_unmasked() {
    let f = fixture().await;
    let secret = made_secret();
    let text = format!("zebra {secret} end");
    f.row("s1", "user", "text", &text).await;
    let typed = f.row("s1", "user", "text", &text).await;
    f.db.record_user_words("s1", typed, &text).await.unwrap();
    f.row("s1", "participant", "text", &text).await;
    f.row("s1", "system", "system_notice", &text).await;
    f.doc("s1", "plan", &format!("# zebra\n\n{secret}")).await;
    f.card("c-1", "zebra?", &["yes", "no"]).await;
    sqlx::query("UPDATE session_tray SET prompt = ?, options_json = ?, command_text = ?")
        .bind(format!("zebra? {secret}"))
        .bind(serde_json::json!([format!("a {secret}"), "b"]).to_string())
        .bind(format!("echo {secret}"))
        .execute(f.db.pool())
        .await
        .unwrap();
    // A listed pick is an agent's text; a controller's free text is not his.
    f.answer("c-1", &format!("a {secret}"), None).await;
    f.card("c-2", "zebra two", &["yes"]).await;
    f.answer("c-2", &format!("controller {secret}"), Some(r#"{"slug":"driver","session_id":"s2"}"#)).await;
    f.card("c-3", "zebra three", &["yes"]).await;
    f.answer("c-3", &format!("typed {secret}"), None).await;
    let (index, _) = f.indexed().await;
    let found = hits(&f, &index, "zebra").await;
    assert_eq!(found.len(), 8);
    for hit in &found {
        let whole = index.whole(f.db.pool(), &question("zebra").words, hit.row, true).await.unwrap().unwrap();
        let all: String = whole.sections.iter().map(|(_, s)| s.text.as_str()).collect();
        let his = hit.row == typed || all.contains("three");
        assert_eq!(all.contains(&secret), his, "{all}");
        let place = format!("{:?}", hit.place);
        assert!(his || (!hit.snippet.text.contains(&secret) && !place.contains(&secret)), "{hit:?}");
    }
    let raw = hits(&f, &index, &format!("{secret} ")).await;
    assert_eq!(raw.len(), 2, "{raw:?}");
    // The file itself holds the value's words from those two places only.
    let mine = hits(&f, &index, &format!("typed {secret}")).await;
    assert_eq!(marked_words(&mine[0].snippet), ["typed", secret.as_str()]);
}

#[tokio::test]
async fn which_messages_are_searched() {
    let f = fixture().await;
    let mut searched = Vec::new();
    for kind in ["text", "system_notice", "system_prompt", "tool_use", "tool_result", "phase_change", "boot"] {
        let id = f.row("s1", "system", kind, "zebra").await;
        if build::KINDS.contains(&format!("'{kind}'")) {
            searched.push(id);
        }
    }
    assert_eq!(searched.len(), 3);
    let (index, _) = f.indexed().await;
    let mut rows = ask(&index, &question("zebra")).await;
    rows.sort();
    assert_eq!(rows, searched);
}

#[tokio::test]
async fn a_document_follows_its_rewrites_and_archives_are_left_out() {
    let f = fixture().await;
    f.doc("s1", "plan", "# One\n\nzebra").await;
    f.doc("s1", "plan@1", "zebra archived").await;
    let (index, mut indexer) = f.indexed().await;
    let before = hits(&f, &index, "zebra").await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].place, Place::Document { document: 1, slug: "plan".into(), part: 0, parts: 1, heading: Some("One".into()) });
    // By its name as well, which is not shown as if it stood in the text.
    let named = hits(&f, &index, "plan").await;
    assert_eq!((named.len(), named[0].snippet.marks.len()), (1, 0));
    assert!(!named[0].snippet.text.contains("plan"));

    // Rewritten and not swept yet: the old hit is not shown, whatever stands
    // there now.
    f.doc("s1", "plan", "é").await;
    assert!(hits(&f, &index, "zebra").await.is_empty());
    let words = question("zebra").words;
    assert!(index.whole(f.db.pool(), &words, before[0].row, true).await.unwrap().is_none());
    all(&mut indexer).await;
    assert!(ask(&index, &question("zebra")).await.is_empty());

    // Turned into an archive, then deleted.
    f.doc("s1", "notes", "zebra notes").await;
    all(&mut indexer).await;
    assert_eq!(hits(&f, &index, "zebra").await.len(), 1);
    sqlx::query("UPDATE session_documents SET slug = 'notes@1' WHERE slug = 'notes'").execute(f.db.pool()).await.unwrap();
    assert!(hits(&f, &index, "zebra").await.is_empty(), "renamed: not the document that was indexed");
    all(&mut indexer).await;
    assert!(ask(&index, &question("zebra")).await.is_empty());
    f.doc("s1", "gone", "zebra gone").await;
    all(&mut indexer).await;
    sqlx::query("DELETE FROM session_documents WHERE slug = 'gone'").execute(f.db.pool()).await.unwrap();
    all(&mut indexer).await;
    assert!(ask(&index, &question("zebra")).await.is_empty());
}

#[tokio::test]
async fn a_card_follows_its_answer_and_goes_with_it() {
    let f = fixture().await;
    f.card("c-1", "zebra or lion?", &["zebra", "lion"]).await;
    let (index, mut indexer) = f.indexed().await;
    let asked = hits(&f, &index, "zebra").await;
    assert_eq!((asked.len(), asked[0].who), (1, Who::Agent));
    f.answer("c-1", "lion", None).await;
    assert!(hits(&f, &index, "zebra").await.is_empty(), "not what was indexed");
    all(&mut indexer).await;
    let answered = hits(&f, &index, "zebra").await;
    assert_eq!((answered.len(), answered[0].who), (1, Who::User));
    assert_eq!(answered[0].place, Place::Card { status: "answered".into(), picked: Some("lion".into()), actor: None });
    let whole = index.whole(f.db.pool(), &question("lion").words, answered[0].row, false).await.unwrap().unwrap();
    let fields: Vec<_> = whole.sections.iter().map(|(f, s)| (f.unwrap(), s.text.as_str(), s.marks.len())).collect();
    use super::parts::Field::*;
    assert_eq!(fields, [(Question, "zebra or lion?", 1), (Option, "zebra", 0), (Option, "lion", 1), (Pick, "lion", 1)]);
    sqlx::query("DELETE FROM session_tray").execute(f.db.pool()).await.unwrap();
    assert!(hits(&f, &index, "zebra").await.is_empty());
    all(&mut indexer).await;
    assert!(ask(&index, &question("zebra")).await.is_empty());
}

/// One call reads one batch of the cards, however much they hold together.
#[tokio::test]
async fn the_cards_are_read_a_batch_at_a_time() {
    let f = fixture().await;
    for n in 0..10 {
        f.card(&format!("c-{n}"), &format!("zebra {n} {}", "word ".repeat(60_000)), &["yes"]).await;
    }
    let mut indexer = f.indexer().await.unwrap();
    assert!(indexer.sweep_cards().await.unwrap());
    assert!((1..=4).contains(&indexer.counts.cards), "one call took {} cards", indexer.counts.cards);
    all(&mut indexer).await;
    assert_eq!(indexer.counts.cards, 10);
    all(&mut indexer).await;
    assert_eq!(indexer.counts.cards, 10, "once is enough");
}

/// What a batch holds is measured at the moment it is read: cards that grow
/// meanwhile do not make it larger. The reading is stopped at each of its waits
/// in turn and the cards grow there.
#[tokio::test]
async fn cards_that_grow_while_they_are_read_stay_a_batch() {
    let mut stopped = 0;
    for waits in 1..60 {
        let f = fixture().await;
        for n in 0..10 {
            f.card(&format!("c-{n}"), "zebra?", &["yes"]).await;
        }
        let mut indexer = f.indexer().await.unwrap();
        let ended = {
            let mut sweep = Box::pin(indexer.sweep_cards());
            let mut ended = false;
            for _ in 0..waits {
                if let std::task::Poll::Ready(more) = futures::poll!(&mut sweep) {
                    more.unwrap();
                    ended = true;
                    break;
                }
                // What it waits for is there when it goes on.
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            sqlx::query("UPDATE session_tray SET prompt = ?").bind("word ".repeat(60_000)).execute(f.db.pool()).await.unwrap();
            if !ended {
                sweep.await.unwrap();
            }
            ended
        };
        assert!(indexer.counts.text_bytes < 1_100_000, "stopped at wait {waits}, one batch held {} bytes", indexer.counts.text_bytes);
        // An answer can be there before it is waited for, so a round can end
        // early: the last one comes after enough were stopped.
        if !ended {
            stopped += 1;
        } else if stopped >= 2 {
            return;
        }
    }
    panic!("it never came to an end, or only {stopped} rounds were stopped");
}

/// A sweep ends at the last card there was when it began, however fast others
/// arrive; the next one has those.
#[tokio::test]
async fn a_sweep_of_the_cards_ends_while_others_arrive() {
    let f = fixture().await;
    // Two of them are more than a batch, so each call takes one.
    let long = format!("zebra {}", "word ".repeat(120_000));
    for n in 0..3 {
        f.card(&format!("c-{n}"), &long, &["yes"]).await;
    }
    let mut indexer = f.indexer().await.unwrap();
    let mut calls = 1;
    while indexer.sweep_cards().await.unwrap() {
        f.card(&format!("later-{calls}"), &long, &["yes"]).await;
        calls += 1;
        assert!(calls < 8, "it does not end");
    }
    assert_eq!((calls, indexer.counts.cards), (3, 3));
    while indexer.sweep_cards().await.unwrap() {}
    assert_eq!(indexer.counts.cards, 5, "what came meanwhile");
}

/// One call takes out one batch of the cards that went, however many did.
#[tokio::test]
async fn the_cards_that_went_are_taken_out_a_batch_at_a_time() {
    let f = fixture().await;
    for n in 0..1_100 {
        f.card(&format!("c-{n}"), "zebra?", &["yes"]).await;
    }
    let (_, mut indexer) = f.indexed().await;
    let mut read = read_options(&f.path.with_file_name(FILE_NAME)).connect().await.unwrap();
    let mut held = async || -> i64 { sqlx::query_scalar("SELECT COUNT(*) FROM card").fetch_one(&mut read).await.unwrap() };
    // The first cards stay: some went between two that are there, some behind.
    for (gone, left) in [("id BETWEEN 3 AND 1000", 102), ("1 = 1", 0)] {
        sqlx::query(&format!("DELETE FROM session_tray WHERE {gone}")).execute(f.db.pool()).await.unwrap();
        let mut before = held().await;
        loop {
            let more = indexer.sweep_cards().await.unwrap();
            let now = held().await;
            assert!(before - now <= 500, "one call took out {}", before - now);
            before = now;
            if !more {
                break;
            }
        }
        assert_eq!(before, left, "{gone}");
    }
}

/// The cards of several batches follow the record: one that changed behind a
/// batch in which nothing did, and those that went, wherever they stood.
#[tokio::test]
async fn the_cards_of_several_batches_are_followed() {
    let f = fixture().await;
    for n in 0..1_100 {
        f.card(&format!("c-{n}"), "zebra?", &["yes"]).await;
    }
    let (index, mut indexer) = f.indexed().await;
    let mut read = read_options(&f.path.with_file_name(FILE_NAME)).connect().await.unwrap();
    let mut both = async |indexer: &mut Indexer| {
        all(indexer).await;
        let there: Vec<i64> = sqlx::query_scalar("SELECT id FROM session_tray ORDER BY id").fetch_all(f.db.pool()).await.unwrap();
        let held: Vec<i64> = sqlx::query_scalar("SELECT id - ?1 FROM item WHERE id >= ?1 AND id < ?2 ORDER BY id")
            .bind(FIRST_CARD)
            .bind(FIRST_LIBRARY)
            .fetch_all(&mut read)
            .await
            .unwrap();
        assert_eq!(held, there);
        there.len()
    };
    assert_eq!(both(&mut indexer).await, 1_100);
    f.answer("c-1099", "a lion", None).await;
    assert_eq!(both(&mut indexer).await, 1_100);
    assert_eq!(hits(&f, &index, "lion").await.len(), 1);
    for (gone, left) in [
        ("choice_id = 'c-0'", 1_099),
        ("choice_id = 'c-1099'", 1_098),
        ("id % 7 = 0", 941),
        ("id BETWEEN 300 AND 900", 426),
        ("id > 1000", 342),
        ("1 = 1", 0),
    ] {
        sqlx::query(&format!("DELETE FROM session_tray WHERE {gone}")).execute(f.db.pool()).await.unwrap();
        assert_eq!(both(&mut indexer).await, left, "{gone}");
    }
}

/// What is typed can match by the name of a document or of a file. All of it
/// then shows the same matches as its first part.
#[tokio::test]
async fn all_of_a_hit_marks_what_its_first_part_marks() {
    let f = fixture().await;
    f.doc("s1", "plan", "# One\n\nzebra").await;
    f.file(2, "alpha", "keys.md", &[("Doors", "lion")]).await;
    let (index, _) = f.indexed().await;
    for (typed, marks) in [("plan zebra", "zebra"), ("\"plan one\"", "# One"), ("keys lion", "lion")] {
        let found = hits(&f, &index, typed).await;
        assert_eq!(found.len(), 1, "{typed}");
        for all in [false, true] {
            let whole = index.whole(f.db.pool(), &question(typed).words, found[0].row, all).await.unwrap().unwrap();
            let shown = &whole.sections[0].1;
            assert_eq!(marked_words(shown), [marks], "{typed}, all of it: {all}");
            assert!(shown.text.starts_with("# "), "the name is no part of the text: {}", shown.text);
        }
    }
}

/// The indexer can write a file anew between any two looks of a reader. Its hit
/// is then left out, and nothing fails: the reading is stopped at each of its
/// waits in turn, the file written anew there, and the reading ended.
#[tokio::test]
async fn a_file_written_anew_while_it_is_read_is_no_trouble() {
    let f = fixture().await;
    f.file(0, "alpha", "a.md", &[("A", "zebra")]).await;
    let (index, mut indexer) = f.indexed().await;
    let zebra = question("zebra");
    let mut stopped = 0;
    for waits in 1..60 {
        // The newest file's number is given again when it goes, so another one
        // is written after it: then its number is gone with it.
        f.file(waits, "alpha", "b.md", &[("B", "lion")]).await;
        while indexer.sweep_library().await.unwrap() {}
        let row = ask(&index, &zebra).await[0];
        let mut reading = Box::pin(index.whole(f.db.pool(), &zebra.words, row, true));
        let mut read = None;
        for _ in 0..waits {
            if let std::task::Poll::Ready(whole) = futures::poll!(&mut reading) {
                read = Some(whole);
                break;
            }
            // What it waits for is there when it goes on.
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        f.file(waits, "alpha", "a.md", &[("A", "zebra")]).await;
        while indexer.sweep_library().await.unwrap() {}
        let ended = read.is_some();
        match read {
            Some(whole) => assert!(whole.unwrap().is_some(), "{waits}"),
            None => assert!(reading.await.is_ok(), "stopped at wait {waits}"),
        }
        // An answer can be there before it is waited for, so a round can end
        // early: the last one comes after enough were stopped.
        if !ended {
            stopped += 1;
        } else if stopped >= 4 {
            return;
        }
    }
    panic!("it never came to an end, or only {stopped} rounds were stopped");
}

/// The number that opens a file is of the same moment as the text that is shown:
/// a file that takes its place under the same path never gives a hit its own.
#[tokio::test]
async fn a_hit_never_gets_the_number_of_the_file_that_took_its_place() {
    let f = fixture().await;
    f.db.upsert_project("alpha", "alpha", None, None, None).await.unwrap();
    let (index, mut indexer) = f.indexed().await;
    let zebra = question("zebra");
    let mut listed = f.db.upsert_cl_index("alpha", "a.md", "", None).await.unwrap();
    let mut stopped = 0;
    for waits in 1..60 {
        f.file(waits, "alpha", "a.md", &[("A", "zebra")]).await;
        while indexer.sweep_library().await.unwrap() {}
        let row = ask(&index, &zebra).await[0];
        let mut reading = Box::pin(index.whole(f.db.pool(), &zebra.words, row, true));
        let mut read = None;
        for _ in 0..waits {
            if let std::task::Poll::Ready(whole) = futures::poll!(&mut reading) {
                read = Some(whole);
                break;
            }
            // What it waits for is there when it goes on.
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        f.db.delete_cl_index("alpha", "a.md").await.unwrap();
        f.file(0, "alpha", "a.md", &[("A", "a lion")]).await;
        let next = f.db.upsert_cl_index("alpha", "a.md", "", None).await.unwrap();
        assert_ne!(next, listed);
        let ended = read.is_some();
        let whole = match read {
            Some(whole) => whole,
            None => reading.await,
        };
        if let Some(whole) = whole.unwrap() {
            let Place::Library { file, .. } = whole.place else { panic!("{:?}", whole.place) };
            assert_eq!(file, Some(listed), "stopped at wait {waits}");
        }
        // An answer can be there before it is waited for, so a round can end
        // early: the last one comes after enough were stopped.
        if !ended {
            stopped += 1;
        } else if stopped >= 4 {
            return;
        }
        listed = next;
    }
    panic!("it never came to an end, or only {stopped} rounds were stopped");
}

/// The index gives a file's number again once the file with the highest one is
/// gone. A hit of that file is then left out, never read as the next file's:
/// the reading is stopped at each of its waits in turn and the files change there.
#[tokio::test]
async fn a_hit_is_never_read_from_the_file_that_got_its_files_number() {
    let f = fixture().await;
    let (index, mut indexer) = f.indexed().await;
    let zebra = question("zebra");
    let mut numbers = read_options(&f.path.with_file_name(FILE_NAME)).connect().await.unwrap();
    let mut number = async || -> i64 { sqlx::query_scalar("SELECT id FROM file").fetch_one(&mut numbers).await.unwrap() };
    let mut stopped = 0;
    for waits in 1..60 {
        f.file(0, "alpha", "b.md", &[]).await;
        f.file(waits, "alpha", "a.md", &[("A", "zebra")]).await;
        while indexer.sweep_library().await.unwrap() {}
        let (row, before) = (ask(&index, &zebra).await[0], number().await);
        let mut reading = Box::pin(index.whole(f.db.pool(), &zebra.words, row, true));
        let mut read = None;
        for _ in 0..waits {
            if let std::task::Poll::Ready(whole) = futures::poll!(&mut reading) {
                read = Some(whole);
                break;
            }
            // What it waits for is there when it goes on.
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        f.file(0, "alpha", "a.md", &[]).await;
        f.file(waits, "alpha", "b.md", &[("B", "a lion")]).await;
        while indexer.sweep_library().await.unwrap() {}
        assert_eq!(number().await, before, "the number is given again");
        let ended = read.is_some();
        let whole = match read {
            Some(whole) => whole,
            None => reading.await,
        };
        if let Some(whole) = whole.unwrap() {
            assert!(whole.sections[0].1.text.contains("zebra"), "stopped at wait {waits}: {:?}", whole.place);
        }
        // An answer can be there before it is waited for, so a round can end
        // early: the last one comes after enough were stopped.
        if !ended {
            stopped += 1;
        } else if stopped >= 4 {
            return;
        }
    }
    panic!("it never came to an end, or only {stopped} rounds were stopped");
}

/// A file of the Library is found by its text, its headings and its path, in no
/// session, and follows what the Library's scan makes of it.
#[tokio::test]
async fn a_file_of_the_library_is_found_and_followed() {
    let f = fixture().await;
    // Not a number of another file either: these take the first ones.
    f.file(2, "beta", "other.md", &[("Other", "lion"), ("Other > More", "lion")]).await;
    f.file(2, "alpha", "notes/keys.md", &[("Keys", "zebra one"), ("Keys > Deep", "two")]).await;
    let (index, mut indexer) = f.indexed().await;
    let found = hits(&f, &index, "zebra").await;
    assert_eq!(found.len(), 1);
    let place = Place::Library { file: None, project: "alpha".into(), path: "notes/keys.md".into(), part: 0, parts: 1, heading: Some("Keys".into()) };
    assert_eq!((&found[0].place, found[0].session.as_str(), found[0].who), (&place, "alpha", Who::Agent));
    assert_eq!((Kind::of(found[0].row), found[0].at), (Kind::Library, 1_798_160_523_457));
    for (typed, marks) in [("deep", 1), ("keys.md", 0)] {
        let by = hits(&f, &index, typed).await;
        assert_eq!((by.len(), by[0].row, by[0].snippet.marks.len()), (1, found[0].row, marks), "{typed}");
    }
    let whole = index.whole(f.db.pool(), &question("zebra").words, found[0].row, true).await.unwrap().unwrap();
    assert_eq!(whole.sections[0].1.text, "# Keys\n\nzebra one\n\n## Deep\n\ntwo\n\n");

    let with = |change: fn(&mut Question)| {
        let mut question = question("zebra");
        change(&mut question);
        question
    };
    assert_eq!(ask(&index, &with(|q| q.kinds = vec![Kind::Library])).await.len(), 1);
    assert!(ask(&index, &with(|q| q.kinds = vec![Kind::Message, Kind::Document, Kind::Card])).await.is_empty());
    let library = |project: &str| Some(Among { sessions: vec!["s1".into()], library: Some(project.into()) });
    assert_eq!(ask(&index, &Question { among: library("alpha"), ..question("zebra") }).await, [found[0].row]);
    assert!(ask(&index, &Question { among: library("beta"), ..question("zebra") }).await.is_empty());
    assert_eq!(ask(&index, &with(|q| q.order = Order::Newest)).await, [found[0].row]);

    // Written anew, as long as before: not shown before the next sweep, and then under another
    // number.
    f.file(3, "alpha", "notes/keys.md", &[("Keys", "zebra one"), ("Keys > Deep", "six")]).await;
    assert!(hits(&f, &index, "zebra").await.is_empty());
    all(&mut indexer).await;
    let again = hits(&f, &index, "zebra").await;
    assert!(again.len() == 1 && again[0].row != found[0].row, "{again:?}");
    assert!(ask(&index, &question("two ")).await.is_empty());
    assert!(!indexer.sweep_library().await.unwrap(), "once is enough");
    f.db.delete_atoms_for_file("alpha", "notes/keys.md").await.unwrap();
    all(&mut indexer).await;
    assert!(ask(&index, &question("zebra")).await.is_empty());
    assert_eq!(hits(&f, &index, "lion").await.len(), 1);
}

/// A session that is named like a project is not taken for its Library, nor the
/// Library for it, whatever the name.
#[tokio::test]
async fn a_session_named_like_a_project_is_not_its_library() {
    let f = fixture().await;
    for name in ["alpha", "library:alpha"] {
        f.db.create_session(name, "a namesake", None).await.unwrap();
        let said = f.row(name, "participant", "text", "zebra said").await;
        f.file(2, name, "a.md", &[("A", "zebra written")]).await;
        let (index, _) = f.indexed().await;
        let among = |sessions: &[&str], library: Option<&str>| Question {
            among: Some(Among { sessions: sessions.iter().map(|s| s.to_string()).collect(), library: library.map(Into::into) }),
            ..question("zebra")
        };
        assert_eq!(ask(&index, &among(&[name], None)).await, [said], "{name}");
        let files = ask(&index, &among(&[], Some(name))).await;
        assert_eq!(files.iter().map(|r| Kind::of(*r)).collect::<Vec<_>>(), [Kind::Library], "{name}");
        assert_eq!(ask(&index, &among(&[name], Some(name))).await.len(), 2);
        assert!(ask(&index, &among(&[], None)).await.is_empty());
    }
}

/// What stands in a file of the Library is masked, a value that its index holds
/// in two sections too.
#[tokio::test]
async fn a_file_of_the_library_is_masked_whole() {
    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED, CANARY_VALUE};
    let f = fixture().await;
    let secret = made_secret();
    let word = "Q9w8E7r6T5y4U3i2O1p0".repeat(3);
    let (begin, end) = (format!("-----BEGIN {} KEY-----", "RSA PRIVATE"), format!("-----END {} KEY-----", "RSA PRIVATE"));
    f.file(2, "alpha", "a.md", &[("(intro)", &format!("zebra {secret} {CANARY_ASSIGNMENT}")), ("(intro)", &format!("{begin}\nProc-Type: 4")), ("(intro)", &format!("{word}\n{end}\nlion"))])
        .await;
    let (index, _) = f.indexed().await;
    assert!(ask(&index, &question(&format!("{secret} "))).await.is_empty());
    assert!(ask(&index, &question(&format!("{word} "))).await.is_empty());
    let found = hits(&f, &index, "lion").await;
    let whole = index.whole(f.db.pool(), &question("lion").words, found[0].row, true).await.unwrap().unwrap();
    let text = &whole.sections[0].1.text;
    assert!(text.contains("zebra") && !text.contains(&secret) && !text.contains(&word), "{text}");
    assert!(text.contains(CANARY_REDACTED) && !text.contains(CANARY_VALUE), "{text}");
}

/// Who decided a card is the app's one derivation.
#[test]
fn a_cards_decider_is_the_trays() {
    for status in ["pending", "queued", "answered", "withdrawn", "superseded"] {
        for actor in [None, Some(r#"{"slug":"driver","session_id":"s2"}"#.to_string()), Some("{".to_string())] {
            let card = parts::CardRow { status: status.into(), decision_actor_json: actor.clone(), ..Default::default() };
            let theirs = crate::storage::tray_decider(status, Ok(Some(actor)));
            assert_eq!(card.decided_by_the_user(), theirs == Some(Ok("the user".into())), "{status}");
            assert_eq!(card.who() == Who::Agent, theirs.is_none(), "{status}");
        }
    }
}

#[test]
fn an_archive_is_the_bridges_archive() {
    for slug in ["plan", "plan@3", "plan@", "plan@x", "a@b@12", "@1", "plan@1x", "plan@٣"] {
        assert_eq!(parts::is_archive(slug), crate::signaling::is_archive_slug(slug), "{slug}");
    }
}

/// What the index holds, without the numbers that depend on the order it was
/// made in.
async fn content(index: &RecordIndex) -> Vec<(String, Vec<(i64, i64, i64, i64)>)> {
    let mut connection = read_options(index.file()).connect().await.unwrap();
    let mut out = Vec::new();
    for typed in ["zebra", "lion*", "w1", "w17 OR w23", "plan"] {
        let mut rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT CASE WHEN i.source IS NULL THEN i.id WHEN i.id >= 1 << 42 THEN (SELECT first FROM file WHERE id = i.source) ELSE -i.source END, i.part, i.who, i.at FROM fts JOIN item i ON i.id = fts.rowid WHERE fts MATCH ?",
        )
        .bind(typed)
        .fetch_all(&mut connection)
        .await
        .unwrap();
        rows.sort();
        out.push((typed.to_string(), rows));
    }
    let count: (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM item), (SELECT COUNT(*) FROM fts)").fetch_one(&mut connection).await.unwrap();
    out.push(("rows".into(), vec![(count.0, count.1, 0, 0)]));
    connection.close().await.unwrap();
    out
}

/// Followed step by step, stopped and started again anywhere, the index is the
/// one a fresh build makes.
#[tokio::test]
async fn followed_with_stops_it_equals_a_fresh_one() {
    let f = fixture().await;
    let mut indexer = f.indexer().await.unwrap();
    for n in 0..60 {
        let text = format!("zebra w{} w{} lions", n % 7, n % 29);
        let id = f.row(if n % 3 == 0 { "s1" } else { "s2" }, ["user", "participant", "system"][n % 3], "text", &text).await;
        if n % 6 == 0 {
            f.db.record_user_words("s1", id, &text).await.unwrap();
        }
        f.doc("s1", &format!("plan-{}", n % 5), &format!("# H{n}\n\nzebra {}\n\n# Next\n\nw{n}", "word ".repeat(40 * n))).await;
        f.file(n, "alpha", &format!("f-{}.md", n % 6), &[("H", &format!("zebra {}", "word ".repeat(20 * n))), ("H > Next", &format!("w{n}"))]).await;
        if n % 4 == 0 {
            f.card(&format!("c-{n}"), &format!("zebra w{n}?"), &["yes", "no"]).await;
        }
        if n % 8 == 0 {
            f.answer(&format!("c-{n}"), "yes", None).await;
        }
        if n == 40 {
            sqlx::query("DELETE FROM session_documents WHERE slug = 'plan-1'").execute(f.db.pool()).await.unwrap();
        }
        if n == 55 {
            f.db.delete_atoms_for_file("alpha", "f-2.md").await.unwrap();
        }
        // One step at a time, and a stop after some of them.
        match n % 4 {
            0 => drop(indexer.step().await.unwrap()),
            1 => drop((indexer.sweep_documents().await.unwrap(), indexer.sweep_library().await.unwrap())),
            2 => drop(indexer.sweep_cards().await.unwrap()),
            _ => {
                indexer.close().await;
                indexer = f.indexer().await.unwrap();
            }
        }
    }
    all(&mut indexer).await;
    let index = f.index();
    let followed = content(&index).await;
    assert!(followed[0].1.len() > 60 && followed[2].1.len() > 5, "{followed:?}");
    indexer.close().await;
    f.nothing_holds_the_index();
    index.discard().await.unwrap();
    all(&mut f.indexer().await.unwrap()).await;
    assert_eq!(content(&index).await, followed);
}

/// A refused file is closed when its refusal comes back: a connection closed
/// later would delete the log of the file made in its place.
#[tokio::test]
async fn a_refused_file_is_closed_at_once() {
    let f = fixture().await;
    f.row("s1", "participant", "text", "zebra").await;
    let mut indexer = f.indexer().await.unwrap();
    all(&mut indexer).await;
    let log = f.path.with_file_name(format!("{FILE_NAME}-wal"));
    assert!(log.exists());
    indexer.close().await;
    assert!(!log.exists(), "the last connection takes the log with it");
    let mut changing = index_options(&f.path.with_file_name(FILE_NAME)).connect().await.unwrap();
    sqlx::query("UPDATE mark SET derivation = derivation + 1").execute(&mut changing).await.unwrap();
    changing.close().await.unwrap();
    for _ in 0..20 {
        assert!(f.indexer().await.err().unwrap().remake);
        assert!(!log.exists());
    }
}

/// A file held for a moment is deleted when it is let go. What holds it here
/// is a folder of its log's name, which no system deletes as a file.
#[tokio::test]
async fn a_file_held_for_a_moment_is_deleted_all_the_same() {
    let f = fixture().await;
    let index = f.index();
    std::fs::write(index.file(), "no database").unwrap();
    let held = f.path.with_file_name(format!("{FILE_NAME}-wal"));
    std::fs::create_dir(&held).unwrap();
    let let_go = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::remove_dir(held).unwrap();
    });
    index.discard().await.unwrap();
    let_go.await.unwrap();
    assert!(!index.file().exists());
}

/// The window can hold a row's number longer than its document stands: the
/// number is not given to another part.
#[tokio::test]
async fn a_parts_number_is_not_given_twice() {
    let f = fixture().await;
    f.doc("s1", "plan", "zebra one").await;
    let (index, mut indexer) = f.indexed().await;
    let held = ask(&index, &question("zebra ")).await;
    assert_eq!(held.len(), 1);
    sqlx::query("DELETE FROM session_documents").execute(f.db.pool()).await.unwrap();
    while indexer.sweep_documents().await.unwrap() {}
    indexer.close().await;
    f.doc("s1", "notes", "zebra two").await;
    let mut indexer = f.indexer().await.unwrap();
    while indexer.sweep_documents().await.unwrap() {}
    let now = ask(&index, &question("zebra ")).await;
    assert!(now.len() == 1 && now != held, "{now:?} {held:?}");
    let words = question("zebra ").words;
    assert_eq!(index.hits(f.db.pool(), &words, &held).await.unwrap().0, []);
    // Nor is a row shown in which nothing matches.
    let other = question("lion ").words;
    assert_eq!(index.hits(f.db.pool(), &other, &now).await.unwrap().0, []);
}

/// Each reason to make the file again is seen when it is opened.
#[tokio::test]
async fn a_file_of_another_version_or_record_is_refused() {
    let f = fixture().await;
    f.row("s1", "participant", "text", "zebra").await;
    let mut indexer = f.indexer().await.unwrap();
    all(&mut indexer).await;
    indexer.close().await;
    let file = f.path.with_file_name(FILE_NAME);
    let on_index = |sql: &'static str| {
        let file = file.clone();
        async move {
            let mut connection = index_options(&file).connect().await.unwrap();
            sqlx::query(sql).execute(&mut connection).await.unwrap();
            connection.close().await.unwrap();
        }
    };
    f.indexer().await.unwrap().close().await;
    for (change, back) in [
        ("UPDATE mark SET derivation = derivation + 1", "UPDATE mark SET derivation = derivation - 1"),
        // A migration ran on the record.
        ("UPDATE mark SET record_schema = record_schema - 1", "UPDATE mark SET record_schema = record_schema + 1"),
        ("PRAGMA user_version = 99", "PRAGMA user_version = 2"),
    ] {
        on_index(change).await;
        assert!(f.indexer().await.err().unwrap().remake, "{change}");
        on_index(back).await;
        f.indexer().await.unwrap().close().await;
    }
    // Another record was put in its place: the same number, another message.
    sqlx::query("UPDATE messages SET content = 'zebra of another day'").execute(f.db.pool()).await.unwrap();
    assert!(f.indexer().await.err().unwrap().remake);
    sqlx::query("DELETE FROM messages").execute(f.db.pool()).await.unwrap();
    assert!(f.indexer().await.err().unwrap().remake);
    // No database at all.
    f.nothing_holds_the_index();
    f.index().discard().await.unwrap();
    std::fs::write(&file, "no database, and long enough to be looked at as one ".repeat(40)).unwrap();
    let trouble = f.indexer().await.err().unwrap();
    assert!(trouble.remake, "{trouble}");
}

/// The task itself: a damaged file is made again, and what is written while it
/// runs is found.
#[tokio::test]
async fn the_task_makes_a_damaged_file_again_and_follows() {
    let f = fixture().await;
    f.row("s1", "participant", "text", "zebra").await;
    let index = f.index();
    assert_eq!(index.state(), State::Starting);
    assert_eq!(index.ask(index.number(),&question("zebra"), Older::default()).await.unwrap(), Asked::NotYet);
    std::fs::write(index.file(), "no database, and long enough to be looked at as one ".repeat(40)).unwrap();
    let task = tokio::spawn(Arc::clone(&index).run());
    let found = |typed: &'static str| {
        let index = Arc::clone(&index);
        async move {
            for _ in 0..400 {
                if let Asked::Found(found) = index.ask(index.number(),&question(typed), Older::default()).await.unwrap() {
                    if !found.rows.is_empty() {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            false
        }
    };
    assert!(found("zebra").await);
    f.row("s1", "participant", "text", "lion").await;
    f.doc("s1", "plan", "giraffe").await;
    assert!(found("lion").await && found("giraffe").await);
    // Searches can see both rows before the indexer publishes Complete.
    for _ in 0..400 {
        if index.state() == State::Complete {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(index.state(), State::Complete);
    task.abort();
}

/// With little left on its disk the index is not begun, not put together and
/// not brought up to date; it says so, answers what it holds, and goes on when
/// there is room.
#[tokio::test]
async fn nothing_is_written_while_the_disk_is_short() {
    let f = fixture().await;
    f.row("s1", "participant", "text", "zebra").await;
    let free = Arc::new(AtomicU64::new(LEAST_FREE - 1));
    let read = Arc::clone(&free);
    let index = RecordIndex::new(&f.path, redact, move |folder| {
        assert!(folder.is_dir());
        Some(read.load(Ordering::Relaxed))
    });
    let task = tokio::spawn(Arc::clone(&index).run());
    let until = async |what: &str, is: &dyn Fn(State) -> bool| {
        for _ in 0..400 {
            if is(index.state()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{what}: {:?}", index.state());
    };
    let rows = async |typed: &str| match index.ask(index.number(),&question(typed), Older::default()).await.unwrap() {
        Asked::Found(found) => found.rows.len(),
        other => panic!("{other:?}"),
    };

    until("not begun", &|s| s == State::LowDisk { free: LEAST_FREE - 1, needed: LEAST_FREE }).await;
    assert!(!index.file().exists());
    assert_eq!(index.ask(index.number(),&question("zebra"), Older::default()).await.unwrap(), Asked::NotYet);

    // Enough for a batch, and not for writing the whole of it once more.
    free.store(LEAST_FREE, Ordering::Relaxed);
    until("not put together", &|s| matches!(s, State::LowDisk { needed, .. } if needed > LEAST_FREE)).await;
    assert_eq!(rows("zebra").await, 1);
    let stored = f.indexer().await.unwrap();
    assert!(!stored.complete);
    stored.close().await;

    free.store(u64::MAX, Ordering::Relaxed);
    until("made", &|s| s == State::Complete).await;
    free.store(0, Ordering::Relaxed);
    f.row("s1", "participant", "text", "lion").await;
    until("not brought up to date", &|s| matches!(s, State::LowDisk { free: 0, .. })).await;
    assert_eq!((rows("zebra").await, rows("lion").await), (1, 0));
    free.store(LEAST_FREE, Ordering::Relaxed);
    until("up to date", &|s| s == State::Complete).await;
    let mut there = 0;
    for _ in 0..400 {
        there = rows("lion").await;
        if there > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(there, 1);
    task.abort();
}

/// The record is only read, and nothing is held open on it between batches:
/// its write-ahead log can be emptied after each one.
#[tokio::test]
async fn the_record_is_not_written_and_its_log_is_not_kept_back() {
    let f = fixture().await;
    for n in 0..2_000 {
        f.row("s1", "participant", "text", &format!("zebra {n}")).await;
    }
    f.doc("s1", "plan", "zebra").await;
    f.card("c-1", "zebra?", &["yes"]).await;
    let mut readonly = read_options(&f.path).connect().await.unwrap();
    for sql in ["DELETE FROM messages", "CREATE TABLE x (y)", "PRAGMA user_version = 7"] {
        assert!(sqlx::query(sql).execute(&mut readonly).await.is_err(), "{sql}");
    }
    drop(readonly);
    let mut indexer = f.indexer().await.unwrap();
    let mut steps = 0;
    let mut go = true;
    while go {
        go = match steps % 3 {
            0 => indexer.step().await.unwrap(),
            1 => indexer.sweep_documents().await.unwrap() || steps < 9,
            _ => indexer.sweep_cards().await.unwrap() || steps < 9,
        };
        steps += 1;
        f.row("s1", "participant", "text", "written meanwhile").await;
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(f.db.pool()).await.unwrap();
        assert_eq!(busy, 0, "after step {steps} something still read the record");
        assert_eq!(std::fs::metadata(f.path.with_file_name("bot-hq.db-wal")).unwrap().len(), 0);
        if steps > 12 {
            break;
        }
    }
    assert!(steps >= 9);
}

#[tokio::test]
async fn the_filters_and_both_orders() {
    let f = fixture().await;
    let mut rows = Vec::new();
    for n in 0..130 {
        rows.push(f.row(if n % 2 == 0 { "s1" } else { "s2" }, "participant", "text", &format!("zebra {n}")).await);
    }
    sqlx::query("UPDATE messages SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', '2026-12-01', '+' || id || ' minutes')").execute(f.db.pool()).await.unwrap();
    f.doc("s1", "plan", "zebra plan").await;
    f.card("c-1", "zebra?", &["yes"]).await;
    let (index, mut indexer) = f.indexed().await;

    let mut q = question("zebra");
    assert_eq!(ask(&index, &q).await.len(), 132);
    q.among = Some(Among { sessions: vec!["s2".into()], library: None });
    assert_eq!(ask(&index, &q).await.len(), 65);
    q.among = Some(Among::default());
    assert!(ask(&index, &q).await.is_empty(), "no session is none, not all");
    q.among = None;
    q.kinds = vec![Kind::Message, Kind::Card];
    assert_eq!(ask(&index, &q).await.len(), 131);
    q.kinds = vec![Kind::Document];
    assert_eq!(ask(&index, &q).await.len(), 1);
    q.kinds.clear();
    let at: i64 = sqlx::query_scalar(&format!("SELECT {} FROM messages WHERE id = ?", time_sql("created_at"))).bind(rows[10]).fetch_one(f.db.pool()).await.unwrap();
    q.before = Some(at);
    assert_eq!(ask(&index, &q).await.len(), 10);
    (q.from, q.before) = (Some(at), None);
    assert_eq!(ask(&index, &q).await.len(), 122);

    // Newest first, page by page, while rows are added: none twice, none left out.
    let mut q = question("zebra");
    q.order = Order::Newest;
    let (mut seen, mut older) = (Vec::new(), Some(Older::default()));
    while let Some(from) = older {
        let Asked::Found(found) = index.ask(index.number(),&q, from).await.unwrap() else { panic!() };
        assert!(found.rows.len() <= PAGE);
        seen.extend(found.rows);
        older = found.older;
        f.row("s1", "participant", "text", "zebra meanwhile").await;
        all(&mut indexer).await;
    }
    assert_eq!(seen.len(), 132);
    let (others, messages): (Vec<i64>, Vec<i64>) = seen.into_iter().partition(|r| *r >= FIRST_PART);
    assert_eq!(others.len(), 2);
    assert_eq!(messages, rows.iter().rev().copied().collect::<Vec<_>>());
}

/// The same rows as reading everything and comparing word by word.
#[tokio::test]
async fn it_finds_what_reading_everything_finds() {
    let f = fixture().await;
    let words = ["halt", "restart", "install", "installed", "the", "keys.ts", "#1578", "1578", "snake_case_name", "Été", "09a7fb6ed98b57e1", "migration"];
    let mut texts = Vec::new();
    for n in 0..300usize {
        let picked: Vec<&str> = (0..5).map(|k| words[(n * 7 + k * k * 5 + n / 11) % words.len()]).collect();
        let text = picked.join(if n % 2 == 0 { " " } else { ", " });
        texts.push((f.row("s1", "participant", "text", &text).await, text.to_lowercase().replace('é', "e")));
    }
    let (index, _) = f.indexed().await;
    let split = |text: &str| text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>();
    for (typed, phrases) in [
        ("halt restart ", vec!["halt", "restart"]),
        ("keys.ts ", vec!["keys ts"]),
        ("\"halt keys.ts\"", vec!["halt keys ts"]),
        ("snake_case_name ", vec!["snake case name"]),
        ("ete ", vec!["ete"]),
        ("#1578", vec!["1578"]),
    ] {
        let mut found = ask(&index, &question(typed)).await;
        found.sort();
        let holds = |text: &str, phrase: &str| split(text).windows(split(phrase).len()).any(|w| w == split(phrase));
        let read: Vec<i64> = texts.iter().filter(|(_, t)| phrases.iter().all(|p| holds(t, p))).map(|(id, _)| *id).collect();
        assert!(!read.is_empty(), "{typed}");
        // Other forms of `halt` and `restart` do not stand in these texts.
        assert_eq!(found, read, "{typed}");
    }
    // The words as typed come before their other forms, whatever the score.
    let found = ask(&index, &question("install ")).await;
    let holds = |id: &i64| texts.iter().any(|(row, t)| row == id && split(t).contains(&"install".to_string()));
    let exact: Vec<bool> = found.iter().map(holds).collect();
    assert!(exact.contains(&false) && exact.contains(&true) && exact.is_sorted_by(|a, b| a >= b), "{exact:?}");
    let short = hits(&f, &index, "09a7fb6").await;
    let marked: Vec<String> = short.iter().flat_map(|h| marked_words(&h.snippet)).collect();
    assert!(!marked.is_empty() && marked.iter().all(|w| w == "09a7fb6ed98b57e1"), "{marked:?}");
}

/// bot-hq's notices are short and many: they do not push everyone else down.
#[tokio::test]
async fn repeated_notices_do_not_lead() {
    let f = fixture().await;
    for n in 0..200 {
        f.row("s1", "system", "system_notice", "halt before the restart").await;
        if n % 5 == 0 {
            f.row("s1", "participant", "text", &format!("I will halt here and wait for the restart, number {n}")).await;
        }
    }
    let (index, _) = f.indexed().await;
    let found = hits(&f, &index, "halt restart ").await;
    assert!(found[..40].iter().all(|h| h.who == Who::Agent), "{:?}", found[0]);
}

/// A question asked while another one runs stops it, and only the newest one
/// is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_question_stops_the_one_that_runs() {
    let f = fixture().await;
    let text = "zebra lion ".repeat(200);
    let mut tx = f.db.pool().begin().await.unwrap();
    for _ in 0..3_000 {
        sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES ('s1', 'participant', 'text', ?, 'hands', '2026-12-25T00:00:00.000Z')")
            .bind(&text)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let (index, _) = f.indexed().await;
    let slow = question("\"zebra lion zebra lion zebra lion\" lion \"lion zebra lion\"");
    let began = std::time::Instant::now();
    assert!(!ask(&index, &slow).await.is_empty());
    let alone = began.elapsed();
    let first = tokio::spawn({
        let (index, slow) = (Arc::clone(&index), slow.clone());
        async move { index.ask(index.number(),&slow, Older::default()).await.unwrap() }
    });
    tokio::time::sleep(alone / 10).await;
    let rows = ask(&index, &question("zebra")).await;
    assert_eq!(rows.len(), BEST);
    assert_eq!(first.await.unwrap(), Asked::Replaced);
    // The connection is well after it.
    assert_eq!(ask(&index, &slow).await.len(), BEST);
}

#[tokio::test]
async fn a_page_ends_when_its_texts_are_large() {
    let f = fixture().await;
    for _ in 0..10 {
        f.row("s1", "participant", "text", &format!("zebra {}", "word ".repeat(150_000))).await;
    }
    let (index, _) = f.indexed().await;
    let q = question("zebra");
    let rows = ask(&index, &q).await;
    let (hits, read) = index.hits(f.db.pool(), &q.words, &rows).await.unwrap();
    assert!(read < 10 && hits.len() == read, "{read}");
}

/// Many parts of one document on a page: it is read and masked once, so they
/// all stand on the page although their document is large.
#[tokio::test]
async fn a_page_reads_a_document_once() {
    let f = fixture().await;
    let body: String = (0..40).map(|n| format!("# Part {n}\n\nzebra {n} {}\n\n", "word ".repeat(1_100))).collect();
    f.doc("s1", "long", &body).await;
    let (index, _) = f.indexed().await;
    let q = question("zebra ");
    let rows = ask(&index, &q).await;
    assert_eq!(rows.len(), 40);
    let (hits, read) = index.hits(f.db.pool(), &q.words, &rows).await.unwrap();
    assert_eq!((hits.len(), read), (40, 40));
    let mut parts: Vec<i64> = hits.iter().map(|h| match &h.place { Place::Document { part, .. } => *part, other => panic!("{other:?}") }).collect();
    parts.sort();
    assert_eq!(parts, (0..40).collect::<Vec<_>>());
    for hit in &hits {
        let Place::Document { part, heading, .. } = &hit.place else { unreachable!() };
        assert!(heading.as_deref() == Some(format!("Part {part}").as_str()) && hit.snippet.text.contains(&format!("zebra {part} ")), "{hit:?}");
    }
}

/// The chat around a hit: its order, its ends, whose rows are masked, and a
/// bound on the text of one read.
#[tokio::test]
async fn the_chat_is_read_around_a_place() {
    let f = fixture().await;
    let index = f.index();
    let mut ids = Vec::new();
    for n in 0..SIDE as i64 * 3 {
        ids.push(f.row("s1", "participant", "text", &format!("line {n}")).await);
        f.row("s2", "participant", "text", "of another session").await;
    }
    let shown = |lines: &around::Lines| lines.lines.iter().map(|l| l.id).collect::<Vec<_>>();
    let at = async |spot| index.around(f.db.pool(), "s1", spot).await.unwrap();

    let middle = at(Spot::Message(ids[75])).await;
    assert_eq!((shown(&middle), middle.older, middle.newer), (ids[26..126].to_vec(), true, true));
    let before = at(Spot::Before(ids[26])).await;
    assert_eq!((shown(&before), before.older, before.newer), (ids[..26].to_vec(), false, false));
    let after = at(Spot::After(ids[125])).await;
    assert_eq!((shown(&after), after.older, after.newer), (ids[126..].to_vec(), false, false));
    // Exactly one side full: none is left to be promised.
    let first = at(Spot::Before(ids[SIDE])).await;
    assert_eq!((shown(&first), first.older), (ids[..SIDE].to_vec(), false));
    // A message that is gone, or of another session, still gives its place.
    assert_eq!(shown(&at(Spot::Message(ids[75] + 1)).await), ids[26..126].to_vec());

    sqlx::query("UPDATE messages SET created_at = printf('2026-12-25T00:%02d:%02d.000Z', id / 60, id % 60)").execute(f.db.pool()).await.unwrap();
    let moment: String = sqlx::query_scalar("SELECT created_at FROM messages WHERE id = ?").bind(ids[75]).fetch_one(f.db.pool()).await.unwrap();
    assert_eq!(shown(&at(Spot::Moment(moment)).await), ids[26..126].to_vec());
    let end = at(Spot::Moment("2027-01-01T00:00:00.000Z".into())).await;
    assert_eq!((shown(&end), end.newer), (ids[100..].to_vec(), false));

    // His own words stand as he typed them; the same from anyone else do not.
    let secret = made_secret();
    let his = f.row("s1", "user", "text", &secret).await;
    f.db.record_user_words("s1", his, &secret).await.unwrap();
    let not_his = f.row("s1", "user", "text", &secret).await;
    let agents = f.row("s1", "participant", "tool_result", &secret).await;
    let last = at(Spot::Message(agents)).await;
    let text = |id| last.lines.iter().find(|l| l.id == id).unwrap().content.clone();
    assert_eq!(text(his), secret);
    assert!(!text(not_his).contains(&secret) && !text(agents).contains(&secret));

    // Large rows end a read early, and the nearest is read whatever its size.
    let large = "word ".repeat(300_000);
    let one = f.row("s1", "participant", "text", &large).await;
    let two = f.row("s1", "participant", "text", &large).await;
    let near = at(Spot::Before(two + 1)).await;
    assert_eq!((shown(&near), near.older), (vec![two], true));
    assert_eq!(shown(&at(Spot::Before(two)).await), vec![one]);
}

/// A moment is a time, not a text: the row it names is found in whatever form
/// the record wrote it.
#[tokio::test]
async fn a_moment_is_found_in_whatever_form_its_row_was_written() {
    let f = fixture().await;
    let index = f.index();
    let mut ids = Vec::new();
    for n in 0..SIDE as i64 * 3 {
        ids.push(f.row("s1", "participant", "text", &format!("line {n}")).await);
    }
    let moment = format!("2026-12-25T00:{:02}:{:02}.000Z", ids[75] / 60, ids[75] % 60);
    for form in ["2026-12-25T00:%02d:%02d.000Z", "2026-12-25T00:%02d:%02d+00:00", "2026-12-25 00:%02d:%02d", "2026-12-25T01:%02d:%02d.000+01:00"] {
        sqlx::query("UPDATE messages SET created_at = printf(?, id / 60, id % 60)").bind(form).execute(f.db.pool()).await.unwrap();
        let lines = index.around(f.db.pool(), "s1", Spot::Moment(moment.clone())).await.unwrap();
        assert_eq!(lines.lines.iter().map(|l| l.id).collect::<Vec<_>>(), ids[26..126], "{form}");
    }
}
