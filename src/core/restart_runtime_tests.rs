use super::*;
use crate::core::state::StagedResponse;

pub(super) async fn restart_wake_record(f: &Fixture, participant: i64) -> crate::restart::record::Record {
    let to = crate::restart::record::Recipient { session: "s1".into(), participant, slug: f.rows[0].slug.clone() };
    restart_record(f, to, vec![])
}

pub(super) fn restart_record(
    f: &Fixture,
    requested_by: crate::restart::record::Recipient,
    also_wake: Vec<crate::restart::record::Recipient>,
) -> crate::restart::record::Record {
    use crate::restart::{
        record::{Owner, Request},
        repository::Revision,
    };
    std::fs::create_dir_all(&f.state.paths.local_dir).unwrap();
    let owner = Owner::take(&f.state.paths.local_dir).unwrap();
    let r = owner
        .schedule(&Request {
            revision: Revision {
                commit: "a".repeat(40),
                branch: "fixture".into(),
                review: "private review fixture".into(),
            },
            main_repo: f._temp.path().into(),
            main_from: "b".repeat(40),
            running_build: "bbbbbbb".into(),
            requested_by,
            also_wake,
            request_id: None,
            max_wait_secs: 60,
            alarm_env: None,
            schema_change: None,
        })
        .unwrap();
    owner.release().unwrap();
    r
}

#[tokio::test]
async fn restart_wake_delivers_once_after_an_associated_halt() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_some());
    r.mark("old-window-passed", "").unwrap();
    let mut finished = std::collections::HashSet::new();
    f.state
        .bridge
        .reconcile_restarts(&mut finished)
        .await
        .unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        turn.message.content.contains(&r.id)
            && !turn.message.content.contains("private review fixture")
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while !finished.contains(&r.id) {
            f.state
                .bridge
                .reconcile_restarts(&mut finished)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_none());
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["state"], "delivered");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE origin='system' AND content LIKE ?",
    )
    .bind(format!("[System: restart {} wake %", r.id))
    .fetch_one(f.state.storage.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
    f.end().await;
}

#[tokio::test]
async fn restart_wake_preserves_a_newer_halt_and_recovers_a_post_before_its_receipt() {
    let f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    f.state
        .bridge
        .mark_awaiting_user(
            "s1".into(),
            f.rows[0].slug.clone(),
            "keep this later halt".into(),
        )
        .await;
    let newer = f.state.storage.session_halt_owner("s1").await.unwrap();
    r.mark("window-passed", "").unwrap();
    let to = r.request().unwrap().requested_by;
    let posted =
        crate::restart::wake::post_once(&f.state.storage, &r, &to, to.participant, "window-passed", &[])
            .await
            .unwrap();
    for _ in 0..2 {
        f.state
            .bridge
            .reconcile_restarts(&mut std::collections::HashSet::new())
            .await
            .unwrap();
    }
    assert_eq!(
        f.state.storage.session_halt_owner("s1").await.unwrap(),
        newer
    );
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["notice_message_id"], posted);
    assert_eq!(status["wake"][0]["state"], "posted");
    f.end().await;
}

/// A second session with a participant `hands`; with `grant`, a controller.
async fn other_session(f: &Fixture, id: &str, grant: bool) -> crate::restart::record::Recipient {
    let storage = &f.state.storage;
    storage.create_session(id, "another", None).await.unwrap();
    storage.ensure_session_roster(id, 2).await.unwrap();
    let caps = if grant { r#"["read_channel","control_bot_hq"]"# } else { "[]" };
    sqlx::query("UPDATE session_participants SET capabilities = ? WHERE session_id = ?")
        .bind(caps).bind(id).execute(storage.pool()).await.unwrap();
    let hands = storage.participant_by_slug(id, "hands").await.unwrap().unwrap();
    crate::restart::record::Recipient { session: id.into(), participant: hands.id, slug: "hands".into() }
}

/// `from` gives session `to` its newest instruction.
async fn instruct(f: &Fixture, from: &str, request: &str, to: &str) {
    let pool = f.state.storage.pool();
    let id = sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', 'go on', 'user', ?)")
        .bind(to).bind(crate::storage::now_utc()).execute(pool).await.unwrap().last_insert_rowid();
    sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES (?, 1, ?, ?, 'h', ?)")
        .bind(from).bind(request).bind(to).bind(id).execute(pool).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;
}

async fn plain_halt(f: &Fixture, session: &str, by: &str) -> String {
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.state.bridge.mark_awaiting_user(session.into(), by.into(), "nothing to do".into()).await;
    f.state.storage.session_halt_snapshot(session).await.unwrap().unwrap().halt_id.unwrap()
}

async fn restart_notices(f: &Fixture, session: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM messages WHERE session_id = ? AND content LIKE '[System: restart %' ORDER BY id")
        .bind(session).fetch_all(f.state.storage.pool()).await.unwrap()
}

/// Feedback #257: a restart that stopped nothing left a session it names at a
/// plain halt, with the notice posted and no turn. The halt it declared after
/// the request is released, once; every session left resting is named to the
/// requester with the reason, also one whose record cannot be read.
#[tokio::test]
async fn a_finished_restart_wakes_a_session_that_halted_for_it_and_names_the_others() {
    for outcome in ["gave-up", "build-failed"] {
        let mut f = driver_fixture(true).await;
        let asker = other_session(&f, "asker", true).await;
        let kept = other_session(&f, "kept", false).await;
        let unread = other_session(&f, "unread", false).await;
        let s1 = crate::restart::record::Recipient { session: "s1".into(), participant: f.rows[0].id, slug: f.rows[0].slug.clone() };
        instruct(&f, "asker", "brief-1", "s1").await;
        let r = restart_record(&f, asker, vec![unread.clone(), s1, kept]);
        plain_halt(&f, "s1", &f.rows[0].slug.clone()).await;
        let stays = plain_halt(&f, "kept", "hands").await;
        // The requester rests as well: its halt names no restart.
        plain_halt(&f, "asker", "hands").await;
        let wake = r.dir.join("wake");
        std::fs::create_dir(&wake).unwrap();
        std::fs::write(wake.join(format!("{}.json", unread.participant)), "{").unwrap();
        r.mark(outcome, "").unwrap();
        let mut finished = std::collections::HashSet::new();
        for _ in 0..2 {
            f.state.bridge.reconcile_restarts(&mut finished).await.unwrap();
        }
        let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
        assert!(turn.message.content.contains(&r.id) && turn.message.content.contains(outcome));
        assert!(f.state.storage.session_halt("s1").await.unwrap().is_none());
        assert_eq!(restart_notices(&f, "s1").await.len(), 1);
        assert_eq!(f.state.storage.session_halt_snapshot("kept").await.unwrap().unwrap().halt_id, Some(stays));
        let told = restart_notices(&f, "asker").await;
        assert_eq!(told.len(), 1);
        assert!(told[0].contains("No turn was dealt in: unread (hands): it could not be told yet ("), "{told:?}");
        assert!(told[0].contains("; kept (hands): its newest instruction is not from the controller that asked"), "{told:?}");
        assert!(!told[0].contains("s1 ("), "{told:?}");
        assert!(!restart_notices(&f, "kept").await[0].contains("No turn was dealt"), "only the requester is told of the others");
        std::fs::remove_file(wake.join(format!("{}.json", unread.participant))).unwrap();
        let status = crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
        let row = status["wake"].as_array().unwrap().iter().find(|w| w["session"] == "kept").unwrap();
        assert_eq!((row["state"].as_str(), row["no_turn"].as_str().map(|w| w.starts_with("its newest instruction"))), (Some("posted"), Some(true)));
        f.end().await;
    }
}

/// `s1` rests under a plain halt it declared after `asker` asked for a restart
/// that has ended, so it is owed the wake. The asker rests as well.
async fn owed_wake(f: &Fixture) -> (crate::restart::record::Record, crate::restart::record::Recipient) {
    let asker = other_session(f, "asker", true).await;
    let s1 = crate::restart::record::Recipient { session: "s1".into(), participant: f.rows[0].id, slug: f.rows[0].slug.clone() };
    instruct(f, "asker", "brief-1", "s1").await;
    let r = restart_record(f, asker, vec![s1.clone()]);
    plain_halt(f, "s1", &s1.slug).await;
    plain_halt(f, "asker", "hands").await;
    r.mark("gave-up", "").unwrap();
    (r, s1)
}

/// One pass of the wakes, bounded: a pass that waits for what the test holds
/// is a failure, not a hang.
async fn wake_pass(f: &Fixture, finished: &mut std::collections::HashSet<String>) {
    tokio::time::timeout(Duration::from_secs(30), f.state.bridge.reconcile_restarts(finished))
        .await
        .expect("the pass waits for a lock the test holds")
        .unwrap();
}

/// Nothing was decided for `to`, and the asker reads that, not a halt that
/// waits for a restart.
async fn still_owed(f: &Fixture, r: &crate::restart::record::Record, to: &crate::restart::record::Recipient) {
    let owed = crate::restart::wake::LockedDebt::get(r, to).await.unwrap();
    let debt = &owed.debt;
    assert_eq!((debt.decided, debt.no_turn.as_deref(), debt.notice_message_id), (false, None, None), "a busy lock decided the wake");
    let told = restart_notices(f, "asker").await;
    let line = format!("s1 ({}): it could not be told yet (a record of its wakes is in use; bot-hq looks again by itself)", to.slug);
    assert!(told.len() == 1 && told[0].contains(&line) && !told[0].contains("waits for a restart"), "{told:?}");
}

/// The wake of `r` comes: its notice in a turn, and the plain halt released.
async fn wake_is_dealt(f: &mut Fixture, r: &crate::restart::record::Record, finished: &mut std::collections::HashSet<String>) {
    for _ in 0..2 {
        wake_pass(f, finished).await;
    }
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.expect("no turn was dealt").unwrap();
    assert!(turn.message.content.contains(&r.id), "{}", turn.message.content);
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_none());
}

/// The wake is tried until it is received, and each time on the authority that
/// decided it: one the asker lost since, or a newer instruction from somebody
/// else, and the halt stands and the record says why. The ring asks once more
/// in the step that clears the halt.
#[tokio::test]
async fn a_restart_wake_asks_again_on_whose_authority_it_releases() {
    use crate::restart::wake::LockedDebt;
    let read = async |r: &crate::restart::record::Record, s1: &crate::restart::record::Recipient| {
        let owed = LockedDebt::get(r, s1).await.unwrap();
        (owed.debt.on_authority, owed.debt.associated_halt.clone(), owed.debt.no_turn.clone())
    };
    // "older": decided by a build that did not write down who linked the halt.
    for (case, why) in [("grant", Some("holds no grant now")), ("newer", Some("its newest instruction is not from")), ("older", Some("holds no grant now")), ("none", None)] {
        let mut f = driver_fixture(true).await;
        other_session(&f, "other", true).await;
        let (r, s1) = owed_wake(&f).await;
        let halt = f.state.storage.session_halt_snapshot("s1").await.unwrap().unwrap().halt_id;
        // The first pass decides and posts, and the ring does not hear of it.
        let (deaf, heard) = mpsc::channel(1);
        drop(heard);
        f.state.bridge.register_session_sequencer("s1".into(), deaf).await;
        let mut finished = std::collections::HashSet::new();
        wake_pass(&f, &mut finished).await;
        assert_eq!(read(&r, &s1).await, (Some(true), halt.clone(), None), "{case}");
        if case == "older" {
            let mut owed = LockedDebt::get(&r, &s1).await.unwrap();
            owed.debt.on_authority = None;
            owed.save().unwrap();
        }
        match case {
            "grant" | "older" => {
                sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'asker'").execute(f.state.storage.pool()).await.unwrap();
            }
            "newer" => instruct(&f, "other", "brief-2", "s1").await,
            _ => {}
        }
        f.state.bridge.register_session_sequencer("s1".into(), f.ring.clone()).await;
        let Some(why) = why else {
            wake_is_dealt(&mut f, &r, &mut finished).await;
            f.end().await;
            continue;
        };
        // What the ring was told before the authority went.
        let notice = LockedDebt::get(&r, &s1).await.unwrap().debt.notice_message_id.unwrap();
        let asker = Some(("asker".to_string(), "hands".to_string()));
        let told = SequencerCommand::RestartWake { participant_id: s1.participant, notice, halt: Some((halt.clone().unwrap(), s1.slug.clone())), asker };
        f.ring.send(told).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(200), f.seats[0].input.recv()).await.is_err(), "{case}: the ring");
        for _ in 0..2 {
            wake_pass(&f, &mut finished).await;
        }
        assert!(tokio::time::timeout(Duration::from_millis(200), f.seats[0].input.recv()).await.is_err(), "{case}: no turn");
        assert_eq!(f.state.storage.session_halt_snapshot("s1").await.unwrap().unwrap().halt_id, halt, "{case}");
        let (on_authority, linked, no_turn) = read(&r, &s1).await;
        assert_eq!((on_authority, linked), (Some(false), None), "{case}: a halt like any other");
        assert!(no_turn.as_ref().is_some_and(|no_turn| no_turn.contains(why)), "{case}: {no_turn:?}");
        assert_eq!(restart_notices(&f, "s1").await.len(), 1, "{case}: the notice waits for its next turn");
        f.end().await;
    }
}

/// The asker's own halt was linked by nobody but itself, also in a record of a
/// build that did not write that down: its wake is not held back by the check.
#[tokio::test]
async fn an_older_record_of_the_askers_own_halt_still_wakes_it() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state.bridge.halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None).await.unwrap();
    r.mark("gave-up", "").unwrap();
    let (deaf, heard) = mpsc::channel(1);
    drop(heard);
    f.state.bridge.register_session_sequencer("s1".into(), deaf).await;
    let mut finished = std::collections::HashSet::new();
    wake_pass(&f, &mut finished).await;
    let asker = r.request().unwrap().requested_by;
    let mut owed = crate::restart::wake::LockedDebt::get(&r, &asker).await.unwrap();
    assert_eq!((owed.debt.decided, owed.debt.on_authority), (true, Some(false)));
    owed.debt.on_authority = None;
    owed.save().unwrap();
    drop(owed);
    f.state.bridge.register_session_sequencer("s1".into(), f.ring.clone()).await;
    wake_is_dealt(&mut f, &r, &mut finished).await;
    f.end().await;
}

/// Feedback #275: another restart reads whether its recipients are paused, and
/// holds the debt of each one meanwhile. A wake that is due in that moment is
/// decided later, not for good on a lock that says nothing about the halt.
#[tokio::test]
async fn a_second_restarts_pause_snapshot_costs_no_session_its_wake() {
    use crate::restart::wake::{halt_awaits_restart, HaltLink};
    let mut f = driver_fixture(true).await;
    let local = f.state.paths.local_dir.clone();
    let (r, s1) = owed_wake(&f).await;
    let second = restart_record(&f, s1.clone(), vec![]);
    // It is under way: nothing settles it as abandoned.
    let under_way = crate::restart::record::Owner::take(&local).unwrap();
    let mut finished = std::collections::HashSet::new();

    // The snapshot takes the debt's lock and then waits for the sessions.
    let sessions = f.state.sessions.lock().await;
    let snapshot = {
        let (bridge, second) = (f.state.bridge.clone(), second.clone());
        tokio::spawn(async move { bridge.snapshot_restart_pauses(&second).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while halt_awaits_restart(&local, "s1", "no-such-halt") == HaltLink::Free {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the snapshot took no lock");
    wake_pass(&f, &mut finished).await;
    still_owed(&f, &r, &s1).await;
    drop(sessions);
    snapshot.await.unwrap().unwrap();

    wake_is_dealt(&mut f, &r, &mut finished).await;
    under_way.release().unwrap();
    f.end().await;
}

/// The same for a Resume, which takes the lock of every debt of its session,
/// those of settled restarts too (`release_restart_pause`). One that lets go
/// while the pass still looks costs no second pass.
#[tokio::test]
async fn a_resume_costs_no_session_its_wake() {
    use crate::restart::wake::LockedDebt;
    for lets_go_in_time in [false, true] {
        let mut f = driver_fixture(true).await;
        let s1 = crate::restart::record::Recipient { session: "s1".into(), participant: f.rows[0].id, slug: f.rows[0].slug.clone() };
        let settled = restart_record(&f, s1.clone(), vec![]);
        settled.mark("gave-up", "").unwrap();
        let mut finished = std::collections::HashSet::from([settled.id.clone()]);
        let (r, _) = owed_wake(&f).await;
        let mut held = LockedDebt::get(&settled, &s1).await.unwrap();
        held.debt.state = "delivered".into();
        held.save().unwrap();
        if lets_go_in_time {
            tokio::join!(wake_pass(&f, &mut finished), async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                drop(held);
            });
            assert!(LockedDebt::get(&r, &s1).await.unwrap().debt.decided, "one pass was enough");
        } else {
            wake_pass(&f, &mut finished).await;
            still_owed(&f, &r, &s1).await;
            drop(held);
        }
        wake_is_dealt(&mut f, &r, &mut finished).await;
        f.end().await;
    }
}

/// What keeps a plain halt standing, one by one, and that only the halt that
/// passes all of it is released.
#[tokio::test]
async fn a_plain_halt_is_released_for_a_restart_only_on_the_askers_authority() {
    let f = driver_fixture(true).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    let asker = other_session(&f, "asker", true).await;
    let hands = f.rows[0].slug.clone();
    let s1 = crate::restart::record::Recipient { session: "s1".into(), participant: f.rows[0].id, slug: hands.clone() };
    instruct(&f, "asker", "brief-1", "s1").await;
    let r = restart_record(&f, asker.clone(), vec![s1.clone()]);
    let request = r.request().unwrap();
    let asked_at = r.milestones().unwrap()[0].at.clone();
    let verdict = |to: &crate::restart::record::Recipient, asked: &str| {
        let (bridge, storage, request, to, asked) = (bridge.clone(), storage.clone(), request.clone(), to.clone(), asked.to_string());
        async move { bridge.plain_halt(&storage, &request, &asked, &to).await.unwrap() }
    };
    let why = |v: Option<Result<String, String>>| v.unwrap().unwrap_err();
    assert_eq!(verdict(&s1, &asked_at).await, None, "no halt stands");

    let stamp = plain_halt(&f, "s1", &hands).await;
    assert_eq!(verdict(&s1, &asked_at).await, Some(Ok(stamp.clone())));
    let later = (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc3339();
    assert!(why(verdict(&s1, &later).await).contains("stood before the restart was requested"));
    let own = plain_halt(&f, "asker", "hands").await;
    assert!(!own.is_empty() && why(verdict(&asker, &asked_at).await).contains("not declared with this restart_id"));

    // Any card, a question included.
    let yes_no = ["yes".to_string(), "no".to_string()];
    storage.insert_tray_entry("s1", "q", &hands, crate::storage::QuestionKind::Choice, "Go?", Some(&yes_no), None, None).await.unwrap();
    assert!(why(verdict(&s1, &asked_at).await).contains("a card is open"));
    let set = |sql: &'static str| {
        let pool = storage.pool().clone();
        async move { sqlx::query(sql).execute(&pool).await.unwrap(); }
    };
    set("UPDATE session_tray SET status = 'withdrawn'").await;
    storage.insert_tray_entry("s1", "g", &hands, crate::storage::QuestionKind::Approval, "Run?", Some(&yes_no), None, Some("true")).await.unwrap();
    assert!(why(verdict(&s1, &asked_at).await).contains("an approval gate is pending"));
    set("UPDATE session_tray SET status = 'withdrawn'").await;

    // A countdown, another declarer.
    set("UPDATE sessions SET halt_wake_at = '2099-01-01T00:00:00.000Z' WHERE id = 's1'").await;
    assert!(why(verdict(&s1, &asked_at).await).contains("has a countdown"));
    set("UPDATE sessions SET halt_wake_at = NULL, halt_declared_by = 'someone' WHERE id = 's1'").await;
    assert!(why(verdict(&s1, &asked_at).await).contains("declared by someone"));
    let stamp = plain_halt(&f, "s1", &hands).await;
    assert_eq!(verdict(&s1, &asked_at).await, Some(Ok(stamp.clone())));

    // The grant withdrawn between the request and the outcome.
    set("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'asker'").await;
    assert!(why(verdict(&s1, &asked_at).await).contains("holds no grant now"));
    set("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE session_id = 'asker'").await;

    // Another controller's word, then the user's, since the asker's own.
    instruct(&f, "third", "word", "s1").await;
    assert!(why(verdict(&s1, &asked_at).await).contains("its newest instruction"));
    instruct(&f, "asker", "brief-2", "s1").await;
    assert_eq!(verdict(&s1, &asked_at).await, Some(Ok(stamp)));
    storage.record_user_words("s1", 1, "stop").await.unwrap();
    assert!(why(verdict(&s1, &asked_at).await).contains("its newest instruction"));
    f.end().await;
}

/// Decided once: a debt an earlier build posted releases nothing at this
/// build's first pass, and a halt that replaced the decided one stands.
#[tokio::test]
async fn a_restart_wake_decides_once_which_plain_halt_it_releases() {
    use crate::restart::wake::{post_once, LockedDebt};
    let mut f = driver_fixture(true).await;
    let asker = other_session(&f, "asker", true).await;
    let hands = f.rows[0].slug.clone();
    let s1 = crate::restart::record::Recipient { session: "s1".into(), participant: f.rows[0].id, slug: hands.clone() };
    instruct(&f, "asker", "brief-1", "s1").await;
    plain_halt(&f, "asker", "hands").await;
    for decided in [false, true] {
        let r = restart_record(&f, asker.clone(), vec![s1.clone()]);
        let first = plain_halt(&f, "s1", &hands).await;
        r.mark("gave-up", "").unwrap();
        let notice = post_once(&f.state.storage, &r, &s1, s1.participant, "gave-up", &[]).await.unwrap();
        let mut debt = LockedDebt::get(&r, &s1).await.unwrap();
        debt.debt.state = "posted".into();
        debt.debt.notice_message_id = Some(notice);
        let standing = if decided {
            debt.debt.decided = true;
            debt.debt.associated_halt = Some(first);
            plain_halt(&f, "s1", &hands).await
        } else {
            first
        };
        debt.save().unwrap();
        drop(debt);
        for _ in 0..2 {
            f.state.bridge.reconcile_restarts(&mut Default::default()).await.unwrap();
        }
        assert!(tokio::time::timeout(Duration::from_millis(200), f.seats[0].input.recv()).await.is_err(), "no turn");
        assert_eq!(f.state.storage.session_halt_snapshot("s1").await.unwrap().unwrap().halt_id, Some(standing));
    }
    f.end().await;
}

#[tokio::test]
async fn restart_wake_keeps_a_pre_stop_pause_until_a_real_resume() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    activity.set_paused(true);
    f.state.bridge.snapshot_restart_pauses(&r).await.unwrap();
    activity.set_paused(false); // a fresh runtime has no previous in-memory latch
    r.mark("window-passed", "").unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    assert!(f.seats[0].input.try_recv().is_err());
    let held = crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(held["wake"][0]["state"], "owed");
    assert!(held["wake"][0]["notice_message_id"].is_null());
    f.state.resume_session("s1").await.unwrap();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains(&r.id));
    f.end().await;
}

/// Why a build failed goes to the session that asked, quoted line by line;
/// another recipient's notice says only that it failed.
#[tokio::test]
async fn a_failed_builds_notice_tells_the_requester_alone_why() {
    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_VALUE};
    let f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    let log = format!("bot-hq build step: cargo build\nerror[E0425]: no `x`\n{CANARY_ASSIGNMENT}\n");
    std::fs::write(r.dir.join("build.log"), log).unwrap();
    r.mark("build-failed", "scripts/build-release.sh failed (exit status: 101); see build.log").unwrap();
    let db = &f.state.storage;
    let asker = r.request().unwrap().requested_by;
    let other = crate::restart::record::Recipient {
        participant: f.rows[1].id,
        slug: f.rows[1].slug.clone(),
        ..asker.clone()
    };
    let mut said = Vec::new();
    for to in [&asker, &other] {
        let id = crate::restart::wake::post_once(db, &r, to, to.participant, "build-failed", &[]).await.unwrap();
        let text: String =
            sqlx::query_scalar("SELECT content FROM messages WHERE id=?").bind(id).fetch_one(db.pool()).await.unwrap();
        assert!(text.contains("Restart outcome build-failed"), "{text}");
        assert!(!text.contains(CANARY_VALUE), "{text}");
        said.push(text);
    }
    assert!(said[0].contains("Failed step: cargo build."), "{}", said[0]);
    assert!(said[0].contains("\n> scripts/build-release.sh failed (exit status: 101)"), "{}", said[0]);
    assert!(said[0].contains("\n> error[E0425]: no `x`\n> "), "{}", said[0]);
    assert!(!said[1].contains("cargo build") && !said[1].contains("E0425"), "{}", said[1]);
    assert!(!said[0].contains("the old build's"), "the same build runs on: {}", said[0]);
    let status = crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["failure"]["step"], "cargo build");
    assert!(!status.to_string().contains(CANARY_VALUE));
    f.end().await;
}

#[tokio::test]
async fn a_replacement_with_a_later_cursor_gets_its_own_restart_notice() {
    let mut f = driver_fixture(true).await;
    let current = f.rows[0].id;
    let retired = current + 100;
    let r = restart_wake_record(&f, retired).await;
    let to = r.request().unwrap().requested_by;
    r.mark("window-passed", "").unwrap();
    let db = &f.state.storage;
    let old = crate::restart::wake::post_once(db, &r, &to, retired, "window-passed", &[])
        .await
        .unwrap();
    let mut locked = crate::restart::wake::LockedDebt::get(&r, &to)
        .await
        .unwrap();
    locked.debt.notice_message_id = Some(old);
    locked.debt.state = "posted".into();
    locked.save().unwrap();
    drop(locked);
    // A newly admitted seat starts at the then-current end of the channel.
    sqlx::query("UPDATE participant_cursors SET last_read_message_id=? WHERE participant_id=?")
        .bind(old)
        .bind(current)
        .execute(db.pool())
        .await
        .unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(5), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn
        .message
        .content
        .contains(&format!("{retired}/{current}]")));
    // Feedback #259: a resumed conversation can hold the old definitions.
    assert!(turn.message.content.contains("may still be the old build's"), "{}", turn.message.content);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done.contains(&r.id) {
            f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["effective_participant"], current);
    assert!(status["wake"][0]["notice_message_id"].as_i64().unwrap() > old);
    assert_eq!(status["wake"][0]["state"], "delivered");
    f.end().await;
}

/// Stage the user's words on an idle ring and stop the app's stage worker
/// where `main.rs` would call `deliver_staged`: the ring has handed its
/// boundary to the app, and the release has not come back.
async fn staged_delivery_in_flight(f: &Fixture, text: &str) -> Arc<std::sync::atomic::AtomicBool> {
    let mut events = f.state.bridge.subscribe();
    f.state.stage_user_response("s1", text, vec![], None).await.unwrap();
    next_staged_delivery(&mut events).await
}

async fn next_staged_delivery(
    events: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>,
) -> Arc<std::sync::atomic::AtomicBool> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(crate::signaling::SignalingEvent::StagedDeliveryDue { session_id, finished }) =
                events.recv().await
            {
                if session_id == "s1" {
                    break finished;
                }
            }
        }
    })
    .await
    .unwrap()
}

/// A staged response the ring handed to the app is work in flight until its
/// release reaches the ring, though no turn is live (EYES `6d9bb8f1`). The
/// barrier can close in that gap, before the stage worker takes its
/// admission. The drain must not call the ring quiet, and the user's words
/// must survive the abandoned attempt.
#[tokio::test]
async fn a_restart_drain_counts_a_staged_delivery_in_flight() {
    let mut f = driver_fixture(true).await;
    let finished = staged_delivery_in_flight(&f, "staged words").await;
    let bridge = f.state.bridge.clone();
    assert!(bridge.restart_barrier.try_close("r-stage").unwrap());
    let error = bridge.drain_for_restart("r-stage").await.unwrap_err();
    assert!(error.to_string().contains("work in flight"), "{error:#}");
    // The worker resumes under the closed barrier: it is refused, keeps the
    // words, and its release ends the delivery.
    f.state.deliver_staged("s1").await;
    assert!(f.state.staged_response("s1").await.is_some());
    bridge.finish_staged_delivery("s1", finished).await;
    bridge.drain_for_restart("r-stage").await.unwrap();
    assert!(f.seats[0].input.try_recv().is_err());
    // Reopening re-flags the kept stage; the worker then delivers it.
    let mut events = bridge.subscribe();
    bridge.reopen_restart("r-stage").await;
    let finished = next_staged_delivery(&mut events).await;
    f.state.deliver_staged("s1").await;
    bridge.finish_staged_delivery("s1", finished).await;
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains("staged words"));
    assert!(f.state.staged_response("s1").await.is_none());
    f.end().await;
}

/// Relay adds to the stage slot by reading it and writing it back. A delivery
/// in between would have been sent a second time, or handed back as unsent:
/// a change that names what it read is refused when the slot moved on.
#[tokio::test]
async fn a_change_of_the_stage_slot_is_refused_once_it_was_delivered() {
    let f = driver_fixture(true).await;
    let finished = staged_delivery_in_flight(&f, "first words").await;
    let read = f.state.staged_response("s1").await;
    assert!(read.is_some());
    f.state.deliver_staged("s1").await;
    f.state.bridge.finish_staged_delivery("s1", finished).await;
    let answer = vec![("c-1".to_string(), "Yes".to_string())];
    let error = f.state.stage_user_response("s1", "first words", answer.clone(), Some(read.clone())).await.unwrap_err();
    assert!(error.to_string().contains("delivered or changed"), "{error:#}");
    assert!(f.state.unstage_user_response("s1", Some(read)).await.is_err());
    assert!(f.state.staged_response("s1").await.is_none());
    // Read again, it takes the change; read as empty, a filled slot does not.
    f.state.stage_user_response("s1", "", answer.clone(), Some(None)).await.unwrap();
    assert!(f.state.stage_user_response("s1", "more", vec![], Some(None)).await.is_err());
    let held = f.state.staged_response("s1").await;
    assert_eq!(held.clone().map(|held| (held.text, held.picks)), Some((String::new(), answer)));
    f.state.unstage_user_response("s1", Some(held)).await.unwrap();
    // The classic composer names nothing and replaces, as before.
    f.state.stage_user_response("s1", "one", vec![], None).await.unwrap();
    f.state.stage_user_response("s1", "two", vec![], None).await.unwrap();
    assert_eq!(f.state.staged_response("s1").await.unwrap().text, "two");
    f.end().await;
}

/// The same words and the same answer staged again are another staged
/// response: a reading from before the delivery neither takes the new one back
/// nor changes it, though it looks the same.
#[tokio::test]
async fn a_reading_from_before_a_delivery_does_not_take_back_the_same_words_staged_again() {
    let f = driver_fixture(true).await;
    let finished = staged_delivery_in_flight(&f, "same words").await;
    let old = f.state.staged_response("s1").await;
    f.state.deliver_staged("s1").await;
    f.state.bridge.finish_staged_delivery("s1", finished).await;
    assert!(f.state.staged_response("s1").await.is_none());
    f.state.stage_user_response("s1", "same words", vec![], None).await.unwrap();
    let new = f.state.staged_response("s1").await;
    let error = f.state.unstage_user_response("s1", Some(old.clone())).await.unwrap_err();
    assert!(error.to_string().contains("delivered or changed"), "{error:#}");
    assert!(f.state.stage_user_response("s1", "other words", vec![], Some(old)).await.is_err());
    assert_eq!(f.state.staged_response("s1").await, new, "it is still staged as it was");
    // What was read now is what stands now.
    f.state.unstage_user_response("s1", Some(new)).await.unwrap();
    assert!(f.state.staged_response("s1").await.is_none());
    f.end().await;
}

/// One reading carries one change: the second write from it is refused, also
/// when the first one left the same words behind.
#[tokio::test]
async fn a_second_write_from_one_reading_of_the_stage_slot_is_refused() {
    let f = driver_fixture(true).await;
    f.state.stage_user_response("s1", "words", vec![], None).await.unwrap();
    let read = f.state.staged_response("s1").await;
    f.state.stage_user_response("s1", "words", vec![], Some(read.clone())).await.unwrap();
    let error = f.state.stage_user_response("s1", "words and more", vec![], Some(read.clone())).await.unwrap_err();
    assert!(error.to_string().contains("delivered or changed"), "{error:#}");
    assert!(f.state.unstage_user_response("s1", Some(read)).await.is_err());
    assert!(f.state.staged_response("s1").await.is_some());
    f.end().await;
}

/// Starting the session again puts its staged message back from the row; what
/// already stands in the slot is no new staging. A page that names no staging
/// is held against the content, as before.
#[tokio::test]
async fn a_start_leaves_a_staged_message_the_one_that_was_read() {
    let f = driver_fixture(true).await;
    f.state.stage_user_response("s1", "words", vec![], None).await.unwrap();
    let read = f.state.staged_response("s1").await;
    f.state.rehydrate_stage("s1").await;
    assert_eq!(f.state.staged_response("s1").await, read);
    let nameless = |text: &str| Some(read.clone().map(|read| StagedResponse { id: None, text: text.into(), ..read }));
    assert!(f.state.unstage_user_response("s1", nameless("other words")).await.is_err());
    f.state.unstage_user_response("s1", nameless("words")).await.unwrap();
    assert!(f.state.staged_response("s1").await.is_none());
    f.end().await;
}

const REFUSE_STAGE: &str = "CREATE TRIGGER refuse_stage BEFORE UPDATE OF staged_message ON sessions \
                            BEGIN SELECT RAISE(ABORT, 'write failed'); END";

#[tokio::test]
async fn a_failed_stage_write_only_refuses_a_change_of_words() {
    let f = driver_fixture(true).await;
    let s = &f.state;
    let picks = |answer: &str| vec![("q".to_string(), answer.to_string())];
    s.stage_user_response("s1", "words", picks("Yes"), None).await.unwrap();
    sqlx::query(REFUSE_STAGE).execute(s.storage.pool()).await.unwrap();
    s.stage_user_response("s1", "words", picks("No"), None).await.unwrap();
    let changed = s.staged_response("s1").await.unwrap();
    assert_eq!(changed.picks, picks("No"));
    assert!(s.stage_user_response("s1", "other", picks("Yes"), None).await.is_err());
    assert!(s.unstage_user_response("s1", None).await.is_err());
    assert_eq!(s.staged_response("s1").await, Some(changed));
    assert_eq!(s.storage.staged_message("s1").await.unwrap().as_deref(), Some("words"));
    f.end().await;
}

#[tokio::test]
async fn a_failed_stage_write_allows_taking_back_and_restaging_picks_alone() {
    let f = driver_fixture(true).await;
    let s = &f.state;
    let picks = |answer: &str| vec![("q".to_string(), answer.to_string())];
    s.stage_user_response("s1", "", picks("Yes"), None).await.unwrap();
    sqlx::query(REFUSE_STAGE).execute(s.storage.pool()).await.unwrap();
    s.unstage_user_response("s1", None).await.unwrap();
    assert!(s.staged_response("s1").await.is_none());
    s.stage_user_response("s1", "", picks("No"), Some(None)).await.unwrap();
    assert_eq!(s.staged_response("s1").await.unwrap().picks, picks("No"));
    assert!(s.storage.staged_message("s1").await.unwrap().is_none());
    f.end().await;
}

#[tokio::test]
async fn stage_delivery_names_only_the_cards_that_were_answered() {
    let f = driver_fixture(true).await;
    let state = &f.state;
    state.storage.insert_tray_entry("s1", "answered", "hands", crate::storage::QuestionKind::Choice,
        "Next?", Some(&["Yes".into(), "No".into()]), None, None).await.unwrap();
    let mut events = state.bridge.subscribe();
    let picks = vec![("answered".into(), "Yes".into()), ("absent".into(), "No".into())];
    state.stage_user_response("s1", "words", picks, None).await.unwrap();
    let finished = next_staged_delivery(&mut events).await;
    state.deliver_staged("s1").await;
    let mut delivered = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let crate::signaling::SignalingEvent::StageDelivered { choice_ids, .. } = event {
            delivered.push(choice_ids);
        }
    }
    assert_eq!(delivered, vec![vec!["answered".to_string()]]);
    state.bridge.finish_staged_delivery("s1", finished).await;
    f.end().await;
}

#[tokio::test]
async fn successor_with_only_an_answered_card_is_not_delivered_again() {
    check_successor("  ", false).await;
    check_successor("", false).await;
}

#[tokio::test]
async fn successor_with_another_card_delivers_only_that_answer() {
    check_successor("", true).await;
}

#[tokio::test]
async fn successor_with_words_delivers_them_once_without_the_answered_card() {
    check_successor("second message", false).await;
}

async fn check_successor(text: &str, another: bool) {
    use crate::signaling::SignalingEvent;
    let mut f = driver_fixture(true).await;
    let s = &f.state;
    for id in ["A", "B"] {
        s.storage.insert_tray_entry("s1", id, "hands", crate::storage::QuestionKind::Choice,
            id, Some(&["Yes".into(), "No".into()]), None, None).await.unwrap();
    }
    let mut events = s.bridge.subscribe();
    let pick = |id: &str, answer: &str| (id.to_string(), answer.to_string());
    s.stage_user_response("s1", "first message", vec![pick("A", "Yes")], None).await.unwrap();
    let finished = next_staged_delivery(&mut events).await;
    // Keep the first message inside its send while the next stage arrives.
    let hold = s.sessions.lock().await;
    let send = tokio::spawn({
        let s = s.clone();
        async move { s.deliver_staged("s1").await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while s.staged_response("s1").await.is_some() { tokio::task::yield_now().await; }
    }).await.unwrap();
    let mut picks = vec![pick("A", "No")];
    if another { picks.push(pick("B", "Yes")); }
    s.stage_user_response("s1", text, picks, Some(None)).await.unwrap();
    let old = s.staged_response("s1").await.unwrap();
    drop(hold);
    send.await.unwrap();
    s.bridge.finish_staged_delivery("s1", finished).await;
    assert_eq!(s.storage.get_tray_entry("A").await.unwrap().unwrap().picked_option.as_deref(), Some("Yes"));
    let slot = s.staged_response("s1").await;
    let remains = another || !text.trim().is_empty();
    assert_eq!(slot.is_some(), remains, "{slot:?}");
    if let Some(slot) = slot {
        assert_eq!(slot.picks, if another { vec![pick("B", "Yes")] } else { vec![] });
        assert_eq!(slot.text, text);
        assert_ne!(slot.id, old.id);
    }
    assert!(s.unstage_user_response("s1", Some(Some(old))).await.is_err());
    assert_eq!(s.storage.staged_message("s1").await.unwrap().as_deref(), (!text.trim().is_empty()).then_some(text));

    // Cross the real boundary. The drain acknowledges all earlier commands
    // so a missing delivery can be checked without sleeping.
    let mut events = s.bridge.subscribe();
    let turn = tokio::time::timeout(Duration::from_secs(5), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains("first message"));
    let epoch = {
        let sessions = s.sessions.lock().await;
        sessions["s1"].activity.set_busy_slug(&f.rows[0].slug, false);
        sessions["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
    };
    f.ring.send(SequencerCommand::TurnComplete {
        participant_id: f.rows[0].id, epoch, ending: crate::core::sequencer::TurnEnding::Passed,
    }).await.unwrap();
    let (ack, drained) = oneshot::channel();
    f.ring.send(SequencerCommand::RestartDrain(ack)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), drained).await.unwrap().unwrap();
    if remains {
        let finished = next_staged_delivery(&mut events).await;
        s.deliver_staged("s1").await;
        s.bridge.finish_staged_delivery("s1", finished).await;
    }
    let mut tried = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            SignalingEvent::StagedDeliveryDue { .. } => panic!("unexpected extra delivery"),
            SignalingEvent::ChoiceResolved { choice_id, .. } => tried.push(choice_id),
            _ => {}
        }
    }
    assert_eq!(tried, if another { vec!["B".to_string()] } else { vec![] });
    assert!(s.staged_response("s1").await.is_none());
    assert!(s.storage.staged_message("s1").await.unwrap().is_none());
    let b = s.storage.get_tray_entry("B").await.unwrap().unwrap();
    assert_eq!(b.picked_option.as_deref(), another.then_some("Yes"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE session_id = 's1' AND origin = 'user' AND kind = 'text' AND content = 'second message'")
        .fetch_one(s.storage.pool()).await.unwrap();
    assert_eq!(count, i64::from(!text.trim().is_empty()));
    f.end().await;
}

/// Hold the first send at its lookup of the live roster, after it took the
/// slot. The worker never holds the stage lock across that lookup.
#[tokio::test]
async fn a_second_stage_survives_both_endings_of_the_first_send() {
    for (second, fails, unstage) in [
        ("new", false, false), ("first", false, false),
        ("new", true, false), ("first", true, false),
        ("new", false, true), ("new", true, true),
    ] {
        let mut f = driver_fixture(true).await;
        let state = &f.state;
        let storage = &state.storage;
        if fails {
            sqlx::query("CREATE TRIGGER refuse_send BEFORE INSERT ON messages WHEN NEW.origin = 'user' AND NEW.kind = 'text' \
                         BEGIN SELECT RAISE(ABORT, 'send failed'); END").execute(storage.pool()).await.unwrap();
        }
        let mut events = state.bridge.subscribe();
        let pick = |id: &str, value: &str| (id.to_owned(), value.to_owned());
        state.stage_user_response("s1", "first", vec![pick("one", "A"), pick("both", "old")], None).await.unwrap();
        let finished = next_staged_delivery(&mut events).await;
        let first = state.staged_response("s1").await.unwrap();
        assert_eq!(storage.staged_message("s1").await.unwrap().as_deref(), Some("first"));
        let hold = state.sessions.lock().await;
        let send = tokio::spawn({
            let state = state.clone();
            async move { state.deliver_staged("s1").await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.staged_response("s1").await.is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert_eq!(storage.staged_message("s1").await.unwrap().as_deref(), Some("first"));
        state.stage_user_response("s1", second, vec![pick("both", "new"), pick("two", "B")], Some(None)).await.unwrap();
        let newer = state.staged_response("s1").await.unwrap();
        let joined = format!("first\n\n{second}");
        assert_eq!(storage.staged_message("s1").await.unwrap().as_deref(), Some(joined.as_str()));
        let too_big = "a".repeat(crate::storage::WIRE_BODY_CLAMP_BYTES - "first".len() - 1);
        let error = state.stage_user_response("s1", &too_big, vec![], Some(Some(newer.clone()))).await.unwrap_err();
        assert!(error.to_string().contains("try again in a moment"), "{error}");
        assert_eq!(state.staged_response("s1").await.as_ref(), Some(&newer));
        assert_eq!(storage.staged_message("s1").await.unwrap().as_deref(), Some(joined.as_str()));
        if unstage {
            state.unstage_user_response("s1", Some(Some(newer.clone()))).await.unwrap();
            assert_eq!(storage.staged_message("s1").await.unwrap().as_deref(), Some("first"));
        }
        let mut delivered = state.bridge.subscribe();
        drop(hold);
        send.await.unwrap();
        let mut ids = Vec::new();
        let mut refreshes = 0;
        while let Ok(event) = delivered.try_recv() {
            match event {
                crate::signaling::SignalingEvent::StageDelivered { session_id, id, choice_ids } => {
                    assert_eq!(session_id, "s1");
                    assert!(choice_ids.is_empty(), "none of the fixture's cards exists");
                    ids.push(id);
                }
                crate::signaling::SignalingEvent::StageMerged { session_id } if session_id == "s1" => refreshes += 1,
                _ => {}
            }
        }
        assert_eq!(refreshes, i32::from(fails), "even a lone restored stage needs a refresh");
        assert_eq!(ids, if fails { vec![] } else { vec![first.id.clone().unwrap()] });
        state.bridge.finish_staged_delivery("s1", finished).await;
        let slot = state.staged_response("s1").await;
        assert_eq!(storage.staged_message("s1").await.unwrap(), slot.as_ref().map(|s| s.text.clone()));
        let retry_text = slot.as_ref().map(|s| s.text.clone());
        match (fails, unstage) {
            (false, false) => assert_eq!(slot, Some(newer)),
            (false, true) => assert!(slot.is_none()),
            (true, true) => assert_eq!(slot, Some(first)),
            (true, false) => {
                let merged = slot.unwrap();
                assert!(merged.id.is_some() && merged.id != first.id && merged.id != newer.id);
                assert_eq!(merged.text, joined);
                assert_eq!(merged.picks, [pick("one", "A"), pick("both", "new"), pick("two", "B")]);
            }
        }
        let mut expected = Vec::new();
        if fails {
            sqlx::query("DROP TRIGGER refuse_send").execute(storage.pool()).await.unwrap();
        } else {
            let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
            assert!(turn.message.content.contains("first"));
            expected.push("first".to_string());
            let epoch = {
                let sessions = state.sessions.lock().await;
                sessions["s1"].activity.set_busy_slug(&f.rows[0].slug, false);
                sessions["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
            };
            f.ring.send(SequencerCommand::TurnComplete {
                participant_id: f.rows[0].id, epoch, ending: crate::core::sequencer::TurnEnding::Passed,
            }).await.unwrap();
        }
        if let Some(words) = retry_text {
            let finished = next_staged_delivery(&mut events).await;
            state.deliver_staged("s1").await;
            state.bridge.finish_staged_delivery("s1", finished).await;
            let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
            assert!(turn.message.content.contains(&words), "{:?}", turn.message.content);
            expected.push(words);
            assert!(state.staged_response("s1").await.is_none());
            assert!(storage.staged_message("s1").await.unwrap().is_none());
        }
        let posted: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM messages WHERE session_id = 's1' AND origin = 'user' AND kind = 'text' ORDER BY id"
        ).fetch_all(storage.pool()).await.unwrap();
        assert_eq!(posted, expected);
        f.end().await;
    }
}

#[tokio::test]
async fn changing_the_next_slot_does_not_reset_a_failing_sends_retry_limit() {
    let f = driver_fixture(true).await;
    let s = &f.state;
    sqlx::query("CREATE TRIGGER refuse_send BEFORE INSERT ON messages WHEN NEW.origin = 'user' AND NEW.kind = 'text' \
                 BEGIN SELECT RAISE(ABORT, 'send failed'); END").execute(s.storage.pool()).await.unwrap();
    let mut events = s.bridge.subscribe();
    s.stage_user_response("s1", "first", vec![], None).await.unwrap();
    for i in 0..crate::core::state::STAGED_DELIVERY_MAX_ATTEMPTS {
        let finished = next_staged_delivery(&mut events).await;
        let hold = s.sessions.lock().await;
        let state = Arc::clone(s);
        let send = tokio::spawn(async move { state.deliver_staged("s1").await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while s.staged_response("s1").await.is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
        s.stage_user_response("s1", "next", vec![], Some(None)).await.unwrap();
        if i % 2 == 0 {
            s.unstage_user_response("s1", None).await.unwrap();
        }
        drop(hold);
        send.await.unwrap();
        s.bridge.finish_staged_delivery("s1", finished).await;
    }
    let messages = s.storage.messages_for_session("s1", None).await.unwrap();
    assert_eq!(messages.iter().filter(|m| m.content.starts_with("⚠ [System: your staged message could not be delivered")).count(), 1);
    assert_eq!(s.staged_response("s1").await.unwrap().text, "first\n\nnext");
    f.end().await;
}

/// A delivery that failed puts back the response it took, not another one: what
/// was read before it still takes it back.
#[tokio::test]
async fn a_staged_response_put_back_after_a_failed_delivery_is_the_one_that_was_read() {
    let f = driver_fixture(true).await;
    // An answer to a card that does not exist, and no message: nothing to send.
    f.state.stage_user_response("s1", "", vec![("no-card".into(), "Yes".into())], None).await.unwrap();
    let read = f.state.staged_response("s1").await;
    f.state.deliver_staged("s1").await;
    assert_eq!(f.state.staged_response("s1").await, read, "it was not delivered and stands again");
    f.state.unstage_user_response("s1", Some(read)).await.unwrap();
    assert!(f.state.staged_response("s1").await.is_none());
    f.end().await;
}

/// A restart wake waits while a staged response owns the boundary, as a
/// watch wake does since `86e7ef2` (EYES `6d9bb8f1`): it neither clears its
/// halt nor deals its notice ahead of the user's words. The notice then
/// rides the user's turn, once, and that receipt completes the wake.
#[tokio::test]
async fn a_restart_wake_waits_for_a_staged_delivery_in_flight() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    let finished = staged_delivery_in_flight(&f, "staged words").await;
    r.mark("window-passed", "").unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    // The ring answers a drain only after it has handled the wake before it.
    let (ack, reply) = oneshot::channel();
    f.ring.send(SequencerCommand::RestartDrain(ack)).await.unwrap();
    assert!(reply.await.unwrap(), "the staged delivery is still in flight");
    assert!(
        f.seats[0].input.try_recv().is_err(),
        "the wake must not deal ahead of the staged words"
    );
    assert!(
        f.state.storage.session_halt("s1").await.unwrap().is_some(),
        "the restart halt stands until the user's words land"
    );
    f.state.deliver_staged("s1").await;
    f.state.bridge.finish_staged_delivery("s1", finished).await;
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains("staged words") && turn.message.content.contains(&r.id));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !done.contains(&r.id) {
            f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(f.seats[0].input.try_recv().is_err(), "the receipt deals nothing more");
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["state"], "delivered");
    f.end().await;
}

use crate::restart::{
    handover::{Attempt, Helpers, Verdict},
    procs::Process,
    repository::tests::Fixture as Repository,
};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Stdio};

/// Wait only on this disposable attempt. The parent supplies the same
/// readiness evidence (PID, start and executable) as a real kept helper.
fn waiting_helper(dir: &Path, ready_file: &str, finish_file: &str) -> Child {
    let mut child = crate::process::command("/bin/sh")
        .args(["-c", ": > \"$1.started\"; i=0; while [ ! -f \"$2\" ] && [ \"$i\" -lt 600 ]; do i=$((i+1)); sleep 0.05; done",
            "restart-helper", ready_file, finish_file])
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn().unwrap();
    // On macOS /bin/sh execs the configured shell after spawn returns.
    // Capture the identity once the helper itself has started its script.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !dir.join(format!("{ready_file}.started")).exists() {
        assert!(child.try_wait().unwrap().is_none() && std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (identity, _) = crate::restart::procs::observe(child.id()).unwrap().unwrap();
    std::fs::write(dir.join(ready_file), serde_json::to_vec(&identity).unwrap()).unwrap();
    child
}

/// A helper that never acknowledges: it starts and waits like the others,
/// and writes no readiness file. `exits` makes it end at once instead.
fn silent_helper(dir: &Path, finish_file: &str, exits: bool) -> Child {
    let script = if exits {
        "exit 0"
    } else {
        "i=0; while [ ! -f \"$1\" ] && [ \"$i\" -lt 600 ]; do i=$((i+1)); sleep 0.05; done"
    };
    crate::process::command("/bin/sh")
        .args(["-c", script, "restart-helper", finish_file])
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

#[derive(Clone, Copy, PartialEq)]
enum Finish {
    Go,
    /// As Go, with retention holding the installation lock as it is asked.
    Contended,
    StopReturns,
    StopStalls,
    StopMismatched,
    WatchLost,
    /// The watch ends before it acknowledges (the detached child is gone).
    WatchExitsUnready,
    /// The watch runs and never acknowledges within the readiness bound.
    WatchNeverReady,
    Deadline,
    /// A ring holds a turn at the last look: the handover is retried, and
    /// the record says why (#232).
    DrainBusy,
}

async fn scheduled_handover(finish: Finish) {
    let mut f = driver_fixture(true).await;
    let bridge = &f.state.bridge;
    let db = &f.state.storage;
    let repo = Repository::new();
    repo.commit_build_contract();
    let revision = repo.review();
    let base = repo.git(&["rev-parse", "main"]);
    let root = repo.root.path();
    let hooks = root.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    repo.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let stop_failure = matches!(
        finish,
        Finish::StopReturns | Finish::StopStalls | Finish::StopMismatched
    );
    let incumbent_bytes = b"the incumbent fixture image";
    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    std::fs::write(root.join(".git/info/exclude"), "/target/\n").unwrap();
    std::fs::create_dir_all(root.join("target/release")).unwrap();
    std::fs::write(root.join("target/release/bot-hq"), incumbent_bytes).unwrap();
    let local = &f.state.paths.local_dir;
    std::fs::create_dir_all(local.join("native")).unwrap();
    sqlx::query("VACUUM INTO ?")
        .bind(local.join("bot-hq.db").to_str().unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    let planner = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(local.join("native/native.db"))
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::query("PRAGMA user_version=7")
        .execute(&planner)
        .await
        .unwrap();
    planner.close().await;

    // Only the installed executable, process inventory and disk space are
    // substituted. The transport, authorization, Git, schema and policy
    // reads, queue, barrier, helper acknowledgements and decision are real.
    bridge.set_restart_test_checkout(
        root.to_owned(),
        crate::core::build_info::BuildManifest {
            commit: Some(base.clone()),
            profile: "release".into(),
            planner_schema: 7,
            ..crate::core::build_info::BuildManifest::current()
        },
    );
    let mut queue = bridge.restart_receiver().unwrap();
    let args = serde_json::json!({"action":"restart","branch":revision.branch,"commit":revision.commit,
        "review":revision.review,"request_id":"handover-fixture","alarm":false});
    let scheduled = if finish == Finish::Contended {
        let home = local.clone();
        let (held, holding) = tokio::sync::oneshot::channel();
        let housekeeping = bridge.restart_housekeeping(move || {
            let owner = crate::restart::record::Owner::take(&home).unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            owner.release().unwrap();
        });
        let request = async {
            holding.await.unwrap();
            driver_rpc(&f.state, args.clone()).await.unwrap()
        };
        let (kept, scheduled) = tokio::join!(housekeeping, request);
        assert!(kept.unwrap().is_some(), "housekeeping ran");
        scheduled
    } else {
        driver_rpc(&f.state, args.clone()).await.unwrap()
    };
    assert_eq!(scheduled["result"]["status"], "scheduled", "{scheduled}");
    let repeated = driver_rpc(&f.state, args).await.unwrap();
    assert_eq!(
        repeated["result"]["restart_id"],
        scheduled["result"]["restart_id"]
    );
    let job = queue.try_recv().unwrap();
    assert!(queue.try_recv().is_err());
    assert_eq!(
        job.record.id,
        scheduled["result"]["restart_id"].as_str().unwrap()
    );
    let attempt = Attempt::seal(
        &job.owner,
        &job.record,
        Process::current().unwrap(),
        vec![],
        crate::core::telemetry::sha256_hex(incumbent_bytes),
        "b".repeat(64),
    )
    .unwrap();
    if finish == Finish::WatchLost {
        // Remove acknowledgement during the actual fast-forward, after its
        // first readiness check. Main moves, but the incumbent must stay up.
        std::fs::write(
            root.join(".git/fixture-watch"),
            attempt.dir.join("watch.ready").to_str().unwrap().to_owned() + "\n",
        )
        .unwrap();
        let hook = hooks.join("post-merge");
        std::fs::write(
            &hook,
            "#!/bin/sh\nIFS= read -r path < .git/fixture-watch\nmv \"$path\" \"$path.lost\"\n",
        )
        .unwrap();
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut helpers = Helpers {
        supervisor: waiting_helper(
            &attempt.dir,
            "supervisor.ready",
            if stop_failure {
                "callback-started"
            } else {
                "decision.json"
            },
        ),
        watch: None,
    };
    // An immediate transaction held in this fixture delays the authority
    // claim before Git. A deadline cannot leave a write queued behind it.
    let blocking = if finish == Finish::Deadline {
        Some(db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap())
    } else {
        None
    };
    let unready = matches!(finish, Finish::WatchExitsUnready | Finish::WatchNeverReady);
    let limit = if blocking.is_some() {
        Duration::from_millis(400)
    } else if finish == Finish::WatchNeverReady {
        // The readiness wait ends at the earlier of 30 s and the attempt's end.
        Duration::from_millis(1500)
    } else {
        Duration::from_secs(30)
    };
    if finish == Finish::DrainBusy {
        f.state.broadcast("s1", "go", crate::core::Authored::ByUser).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), f.seats[0].input.recv()).await.unwrap().unwrap();
    }
    let result = bridge
        .restart_attempt(
            &job,
            &attempt,
            db,
            tokio::time::Instant::now() + limit,
            &mut helpers,
            || {
                Ok(if unready {
                    silent_helper(
                        &attempt.dir,
                        "decision.json",
                        finish == Finish::WatchExitsUnready,
                    )
                } else {
                    waiting_helper(&attempt.dir, "watch.ready", "decision.json")
                })
            },
        )
        .await;
    if let Some(tx) = blocking {
        tx.rollback().await.unwrap();
    }
    let steps = job.record.milestones().unwrap();
    let has = |name: &str| steps.iter().any(|s| s.step == name);
    if finish == Finish::DrainBusy {
        assert_eq!(format!("{:?}", result.unwrap()), "Retry");
        assert_eq!(attempt.decision().unwrap(), Some(Verdict::Abort));
        let why = steps.iter().find(|s| s.step == "handover-retry").expect("the retry says why");
        assert!(why.detail.contains("ring drain") && why.detail.contains("work in flight"), "{}", why.detail);
        assert!(!has("go") && bridge.restart_barrier.admit().is_ok());
        helpers.reap().await.unwrap();
    } else if matches!(finish, Finish::Go | Finish::Contended) || stop_failure {
        result.unwrap();
        assert_eq!(attempt.decision().unwrap(), Some(Verdict::Go));
        assert!(has("go") && bridge.restart_barrier.deals_parked());
        if !stop_failure {
            helpers.reap().await.unwrap();
        }
    } else {
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            error.contains(match finish {
                Finish::Deadline => "deadline",
                Finish::WatchExitsUnready => "ended before readiness",
                Finish::WatchNeverReady => "readiness cancelled or timed out",
                _ => "helpers lost before go",
            }),
            "{error}"
        );
        assert_eq!(attempt.decision().unwrap(), Some(Verdict::Abort));
        assert!(!has("go") && bridge.restart_barrier.admit().is_ok());
        if unready {
            assert!(!attempt.dir.join("watch.ready").exists());
        }
        assert!(helpers.supervisor.try_wait().unwrap().is_some());
        assert!(helpers
            .watch
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some());
    }
    let moved = !matches!(
        finish,
        Finish::Deadline | Finish::WatchExitsUnready | Finish::WatchNeverReady | Finish::DrainBusy
    );
    assert_eq!(has("main-moving"), moved);
    assert_eq!(has("main-moved"), moved);
    assert_eq!(
        repo.git(&["rev-parse", "main"]),
        if moved { revision.commit } else { base }
    );
    let status = driver_rpc(
        &f.state,
        serde_json::json!({"action":"restart_status","restart_id":job.record.id}),
    )
    .await
    .unwrap();
    assert_eq!(
        status["result"]["fast_forward"],
        if moved {
            "target_confirmed"
        } else {
            "not_claimed"
        }
    );
    if stop_failure {
        if finish == Finish::StopMismatched {
            // A build in the user's checkout replaced the kept image.
            std::fs::write(root.join("target/release/bot-hq"), b"a later build").unwrap();
        }
        let id = job.record.id.clone();
        let signal = attempt.dir.join("callback-started");
        let (late_exit, allow_exit) = tokio::sync::oneshot::channel::<()>();
        let cleanup = async {
            assert!(bridge.restart_barrier.admit().is_err());
            std::fs::write(&signal, "").unwrap();
            if finish == Finish::StopStalls {
                allow_exit.await.unwrap();
                panic!("a recovered incumbent must not run the abandoned exit");
            }
        };
        tokio::time::timeout(
            Duration::from_secs(10),
            bridge.finish_restart_stop(job, attempt, helpers, cleanup),
        )
        .await
        .unwrap();
        assert!(signal.exists(), "shutdown callback was polled");
        if finish == Finish::StopStalls {
            assert!(late_exit.send(()).is_err(), "pending exit was cancelled");
        }
        assert!(bridge.restart_barrier.admit().is_ok());
        assert!(!crate::restart::record::Owner::is_held(local).unwrap());
        let cancel = driver_rpc(
            &f.state,
            serde_json::json!({"action":"restart_cancel","restart_id":id}),
        )
        .await
        .unwrap();
        assert_eq!(cancel["result"]["status"], "not_active");
        let stored = crate::restart::status::report(local, Some(&id), None).unwrap();
        assert_eq!(stored["outcome"], "stop-failed");
        if finish == Finish::StopMismatched {
            let failed = stored["milestones"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["step"] == "stop-failed")
                .unwrap()["detail"]
                .to_string();
            assert!(failed.contains("differs from the incumbent"), "{failed}");
        }
    } else {
        bridge.reopen_restart(&job.record.id).await;
        bridge.finish_restart_work(&job.record.id);
        drop(job);
    }
    f.end().await;
}

#[tokio::test]
async fn a_scheduled_restart_fast_forwards_then_authorizes_only_its_attempt() {
    scheduled_handover(Finish::Go).await;
}

#[tokio::test]
async fn a_request_waits_for_retention_holding_the_installation_lock() {
    scheduled_handover(Finish::Contended).await;
}

#[tokio::test]
async fn losing_helper_readiness_after_main_moves_aborts_and_reopens_admission() {
    scheduled_handover(Finish::WatchLost).await;
}

#[tokio::test]
async fn a_watch_that_ends_before_acknowledging_aborts_without_moving_main() {
    scheduled_handover(Finish::WatchExitsUnready).await;
}

#[tokio::test]
async fn a_watch_that_never_acknowledges_aborts_within_the_bound_without_moving_main() {
    scheduled_handover(Finish::WatchNeverReady).await;
}

#[tokio::test]
async fn a_ring_busy_at_the_last_look_retries_and_the_record_says_why() {
    scheduled_handover(Finish::DrainBusy).await;
}

#[tokio::test]
async fn a_slow_final_check_expires_before_moving_main_and_releases_the_barrier() {
    scheduled_handover(Finish::Deadline).await;
}

#[tokio::test]
async fn a_returned_shutdown_recovers_after_its_supervisor_exits() {
    scheduled_handover(Finish::StopReturns).await;
}

#[tokio::test]
async fn a_stalled_shutdown_is_cancelled_before_the_incumbent_accepts_work() {
    scheduled_handover(Finish::StopStalls).await;
}

#[tokio::test]
async fn an_incumbent_whose_image_was_replaced_reopens_within_a_bound() {
    scheduled_handover(Finish::StopMismatched).await;
}

/// A target session for a watch: not a controller, with one parked question
/// whose `decision_pending` event the journal can record.
async fn watch_target(f: &Fixture, choice: &str) -> crate::signaling::SignalingEvent {
    let storage = &f.state.storage;
    if storage.get_session("t").await.unwrap().is_none() {
        storage.create_session("t", "target", None).await.unwrap();
        storage.ensure_session_roster("t", 2).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 't'")
            .execute(storage.pool())
            .await
            .unwrap();
    }
    let yes_no = ["yes".to_string(), "no".to_string()];
    storage
        .insert_tray_entry("t", choice, "hands", crate::storage::QuestionKind::Choice, "Deploy?", Some(&yes_no), None, None)
        .await
        .unwrap();
    // This fixture exercises wake delivery after the five-second grace.
    sqlx::query("UPDATE session_tray SET asked_at = datetime('now', '-1 minute') WHERE choice_id = ?")
        .bind(choice).execute(storage.pool()).await.unwrap();
    crate::signaling::SignalingEvent::PendingChoice(crate::signaling::PendingChoice {
        choice_id: choice.into(),
        session_id: "t".into(),
        agent: "hands".into(),
        question: "Deploy?".into(),
        options: yes_no.to_vec(),
        approval: None,
    })
}

/// End the turns the ring deals (as each pump would: idle first, then the
/// completion), until a turn to the controller carries watch `w1`'s wake;
/// returns that turn's text.
async fn until_watch_wake(f: &mut Fixture) -> String {
    let (state, ring) = (f.state.clone(), f.ring.clone());
    let seats: Vec<(i64, String)> = f.rows.iter().map(|r| (r.id, r.slug.clone())).collect();
    let end_turn = |i: usize| {
        let (state, ring, (id, slug)) = (state.clone(), ring.clone(), seats[i].clone());
        async move {
            let epoch = {
                let sessions = state.sessions.lock().await;
                sessions["s1"].activity.set_busy_slug(&slug, false);
                sessions["s1"].participants[i].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
            };
            let ending = crate::core::sequencer::TurnEnding::Passed;
            ring.send(SequencerCommand::TurnComplete { participant_id: id, epoch, ending }).await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            state.bridge.retry_all_watches().await;
            for i in 0..f.seats.len() {
                if let Ok(turn) = f.seats[i].input.try_recv() {
                    if i == 0 && turn.message.content.contains("watch w1 woke") {
                        return turn.message.content;
                    }
                    end_turn(i).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the pending event wakes the controller")
}

/// #190: a controller's halt tied to a restart is not released by a watch
/// wake while the restart's wake is owed. The matching event stays pending
/// and unclaimed, no wake row is written and the halt stands; the restart's
/// own wake releases the halt and deals its notice; when that turn ends the
/// pending event wakes the controller exactly once.
#[tokio::test]
async fn a_watch_wake_waits_for_the_restart_that_holds_the_controllers_halt() {
    let mut f = driver_fixture(true).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    let slug = f.rows[0].slug.clone();
    let actor = storage.controller_actor("s1", &slug).await.unwrap();
    bridge.control_watch_upsert(&storage, &actor, "w1", None, None, true).await.unwrap();
    let journal = bridge.control_event_journal_for_tests();
    let r = restart_wake_record(&f, f.rows[0].id).await;
    bridge.halt_for_restart("s1", &slug, "installing".into(), &r.id, None).await.unwrap();
    let halt = storage.session_halt_id("s1").await.unwrap().expect("the restart halt");

    journal.record(&watch_target(&f, "q1").await).await;
    bridge.retry_all_watches().await;
    let w = storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap();
    assert!(w.pending_since.is_some() && w.woke_for.is_none(), "pending, unclaimed: {w:?}");
    assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(halt.as_str()), "the restart halt stands");
    let woke = |rows: &[crate::storage::Message]| rows.iter().filter(|m| m.content.contains("watch w1 woke")).count();
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap()), 0, "no wake row");
    assert!(f.seats[0].input.try_recv().is_err(), "nothing dealt");

    // The restart settles: its own wake releases the halt and deals. The
    // ring is stopped between its clear and its deal, and a watch tries
    // there: the restart's handoff holds it (EYES `06e0b236`).
    let (entered, release) = crate::core::sequencer::halt_clear_pause::install(&bridge, "s1");
    r.mark("old-window-passed", "").unwrap();
    let reconcile = {
        let bridge = bridge.clone();
        tokio::spawn(async move { bridge.reconcile_restarts(&mut std::collections::HashSet::new()).await.unwrap() })
    };
    tokio::time::timeout(Duration::from_secs(3), entered).await.unwrap().unwrap();
    assert!(storage.session_halt("s1").await.unwrap().is_none(), "cleared, not yet dealt");
    bridge.retry_all_watches().await;
    let w = storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap();
    assert!(w.pending_since.is_some() && w.woke_for.is_none(), "the handoff holds the watch: {w:?}");
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap()), 0, "no wake row in the handoff");
    release.send(()).unwrap();
    reconcile.await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains(&r.id), "the restart's notice is the turn");
    assert!(!turn.message.content.contains("watch w1 woke"), "no watch notice rides on the restart's turn");
    assert!(storage.session_halt("s1").await.unwrap().is_none());
    bridge.retry_all_watches().await;
    assert!(
        storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap().woke_for.is_none(),
        "the restart's turn is live: the watch still waits"
    );

    // That turn ends, and the ring's own next turns: the event wakes the
    // controller, once.
    f.seats[0].input.try_recv().ok();
    {
        let epoch = {
            let sessions = f.state.sessions.lock().await;
            sessions["s1"].activity.set_busy_slug(&slug, false);
            sessions["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
        };
        let ending = crate::core::sequencer::TurnEnding::Passed;
        f.ring.send(SequencerCommand::TurnComplete { participant_id: f.rows[0].id, epoch, ending }).await.unwrap();
    }
    let woken = until_watch_wake(&mut f).await;
    assert!(woken.contains("watch w1 woke"), "{woken}");
    for _ in 0..5 {
        bridge.retry_all_watches().await;
    }
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap()), 1, "once");
    f.end().await;
}

/// B3.2, end to end: a controller's halt held for its condition watch is
/// not released by another watch's event — pending, unclaimed, no wake row,
/// the halt standing. The condition's end wakes it (its own notice is the
/// turn); when that turn ends the other event wakes the controller once. The
/// MCP `halt` refuses `hold_for` beside `restart_id`.
#[tokio::test]
async fn a_held_halt_waits_for_its_watch_and_the_other_event_wakes_after() {
    let mut f = driver_fixture(false).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    let slug = f.rows[0].slug.clone();
    let actor = storage.controller_actor("s1", &slug).await.unwrap();
    bridge.control_watch_upsert(&storage, &actor, "w1", None, None, true).await.unwrap();
    let at = (bridge.condition_now() + chrono::Duration::seconds(60)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let deadline = (bridge.condition_now() + chrono::Duration::seconds(3600)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    driver_rpc(&f.state, serde_json::json!({"action":"watch","request_id":"ci","condition":{"kind":"time","at":at},"deadline":deadline}))
        .await
        .unwrap();
    // `hold_for` with `restart_id` is refused before anything is declared.
    let call = |args: serde_json::Value| {
        let addr = f.state.signaling_addr;
        async move {
            let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"halt","arguments":args}});
            let text = reqwest::Client::new()
                .post(format!("http://{addr}/sessions/s1/hands/mcp"))
                .header("x-bot-hq-mcp-token", "token-hands")
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&text).unwrap()
        }
    };
    let refused = call(serde_json::json!({"reason":"x","hold_for":"ci","restart_id":"r"})).await;
    assert!(refused["error"]["message"].as_str().unwrap_or_default().contains("one or the other"), "{refused}");
    let refused = call(serde_json::json!({"reason":"x","hold_for":"nope"})).await;
    assert!(refused["error"]["message"].as_str().unwrap_or_default().contains("Your watches: w1, ci") || refused["error"]["message"].as_str().unwrap_or_default().contains("Your watches: ci, w1"), "{refused}");
    assert!(storage.session_halt_id("s1").await.unwrap().is_none(), "nothing declared");

    bridge.halt_for_watch("s1", &slug, "waiting on CI".into(), "ci", None).await.unwrap();
    let halt = storage.session_halt_id("s1").await.unwrap().expect("the held halt");
    let journal = bridge.control_event_journal_for_tests();
    journal.record(&watch_target(&f, "q1").await).await;
    bridge.retry_all_watches().await;
    let w = storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap();
    assert!(w.pending_since.is_some() && w.woke_for.is_none(), "pending, unclaimed: {w:?}");
    assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(halt.as_str()), "the held halt stands");
    let woke = |rows: &[crate::storage::Message], id: &str| rows.iter().filter(|m| m.content.contains(&format!("watch {id} woke"))).count();
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap(), "w1"), 0, "no wake row");
    assert!(f.seats[0].input.try_recv().is_err(), "nothing dealt");

    // The condition comes: its own wake releases the halt and is the turn.
    bridge.condition_clock_offset_secs.fetch_add(61, Ordering::SeqCst);
    bridge.run_condition_pass().await;
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains("watch ci woke"), "{}", turn.message.content);
    assert!(!turn.message.content.contains("watch w1 woke"), "no other notice rides on it");
    assert!(storage.session_halt("s1").await.unwrap().is_none(), "released");
    bridge.retry_all_watches().await;
    assert!(storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap().woke_for.is_none(), "the condition's turn is live: w1 waits");
    {
        let epoch = {
            let sessions = f.state.sessions.lock().await;
            sessions["s1"].activity.set_busy_slug(&slug, false);
            sessions["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
        };
        let ending = crate::core::sequencer::TurnEnding::Passed;
        f.ring.send(SequencerCommand::TurnComplete { participant_id: f.rows[0].id, epoch, ending }).await.unwrap();
    }
    let woken = until_watch_wake(&mut f).await;
    assert!(woken.contains("watch w1 woke"), "{woken}");
    for _ in 0..5 {
        bridge.retry_all_watches().await;
    }
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap(), "w1"), 1, "once");
    f.end().await;
}

/// B3.1, the dormant controller: a condition that ends while its
/// controller's session runs no ring starts that session — rechecked each
/// pass (the grant), at most once a minute per SESSION however many of its
/// watches ended (EYES `e1b6fbf3`), and for 30 minutes after the ending;
/// after that the boot scan still counts it. A session that runs a ring is
/// never started.
#[tokio::test]
async fn a_conditions_end_starts_its_dormant_controller_within_its_bounds() {
    let f = driver_fixture(false).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    storage.create_session("dorm", "dormant controller", None).await.unwrap();
    storage.ensure_session_roster("dorm", 2).await.unwrap();
    let grant = |on: bool| {
        let pool = storage.pool().clone();
        async move {
            let caps = if on { "[\"read_channel\",\"control_bot_hq\"]" } else { "[\"read_channel\"]" };
            sqlx::query("UPDATE session_participants SET capabilities = ? WHERE session_id = 'dorm' AND slug = 'hands'").bind(caps).execute(&pool).await.unwrap();
        }
    };
    grant(true).await;
    let actor = storage.controller_actor("dorm", "hands").await.unwrap();
    bridge.time_watch_for_tests(&storage, &actor, "t", 60).await.unwrap();
    bridge.time_watch_for_tests(&storage, &actor, "t2", 60).await.unwrap();
    // The ring-running controller s1 has one too: never started.
    let own = storage.controller_actor("s1", &f.rows[0].slug).await.unwrap();
    bridge.time_watch_for_tests(&storage, &own, "t", 60).await.unwrap();
    let starts: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let seen = starts.clone();
    f.state.set_session_starter(Arc::new(move |id| {
        seen.lock().unwrap().push(id);
        Box::pin(async { anyhow::bail!("fixture could not start") })
    }));
    let count = || starts.lock().unwrap().len();
    let a_minute_passes = || bridge.condition_starts.lock().unwrap().clear();
    bridge.condition_clock_offset_secs.fetch_add(61, Ordering::SeqCst);
    bridge.run_condition_pass().await;
    assert_eq!(starts.lock().unwrap().clone(), vec!["dorm".to_string()], "the dormant one, once for its two endings");
    bridge.run_condition_pass().await;
    assert_eq!(count(), 1, "not again within the minute");
    a_minute_passes();
    bridge.run_condition_pass().await;
    assert_eq!(count(), 2, "a failed start is tried again a minute on");
    // The grant is rechecked at each attempt.
    grant(false).await;
    a_minute_passes();
    bridge.run_condition_pass().await;
    assert_eq!(count(), 2, "no grant, no start");
    grant(true).await;
    // Thirty minutes after the ending: no more starts; the boot scan counts it.
    bridge.condition_clock_offset_secs.fetch_add(31 * 60, Ordering::SeqCst);
    a_minute_passes();
    bridge.run_condition_pass().await;
    assert_eq!(count(), 2, "given up after 30 minutes");
    assert!(storage.sessions_with_pending_attention_watch().await.unwrap().contains(&"dorm".to_string()));
    f.end().await;
}

/// What a queued dormant start loses while it waits on the session's lock.
#[derive(Clone, Copy, Debug)]
enum Lost {
    Unwatched,
    Paused,
}

/// EYES `e1b6fbf3` / `3e425913`: what owed a dormant start — the waking
/// endings, the grant, no Pause — is read again once the start holds the
/// session's locks, whether the condition pass or the boot scan asked for
/// it: what was lost while it queued behind another lifecycle action starts
/// nothing.
async fn queued_dormant_start(lost: Lost, boot: bool) {
    let f = driver_fixture(false).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    storage.create_session("dorm", "dormant controller", None).await.unwrap();
    storage.ensure_session_roster("dorm", 2).await.unwrap();
    sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE session_id = 'dorm' AND slug = 'hands'").execute(storage.pool()).await.unwrap();
    let actor = storage.controller_actor("dorm", "hands").await.unwrap();
    let ids = [
        bridge.time_watch_for_tests(&storage, &actor, "t", 60).await.unwrap().id,
        bridge.time_watch_for_tests(&storage, &actor, "t2", 60).await.unwrap().id,
    ];
    let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = starts.clone();
    f.state.set_session_starter(Arc::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { anyhow::bail!("fixture could not start") })
    }));
    let tracker = crate::core::activity::ActivityTracker::new("dorm", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()]);
    bridge.register_session_activity("dorm".into(), Arc::downgrade(&tracker)).await;
    bridge.condition_clock_offset_secs.fetch_add(61, Ordering::SeqCst);
    if boot {
        // The endings, owed and pending; the pass's own start is spent.
        bridge.run_condition_pass().await;
        assert_eq!(starts.swap(0, Ordering::SeqCst), 1);
        assert_eq!(storage.sessions_owed_a_boot_start().await.unwrap(), [("dorm".to_string(), false)], "owed by its conditions alone");
    }
    let lock = f.state.lifecycle_lock("dorm");
    let held = lock.lock().await;
    let queued = tokio::spawn({
        let (bridge, state) = (bridge.clone(), f.state.clone());
        async move {
            if boot {
                state.respawn_watching_controllers().await;
            } else {
                bridge.run_condition_pass().await;
            }
        }
    });
    // It decided (both endings owed one start) and waits on the lock.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !f.state.spawn_gate_held_for_tests() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the start queued behind the lifecycle lock");
    match lost {
        Lost::Unwatched => {
            for id in ids {
                storage.delete_control_watch_by_id(id).await.unwrap();
            }
        }
        Lost::Paused => tracker.set_paused(true),
    }
    drop(held);
    queued.await.unwrap();
    assert_eq!(starts.load(Ordering::SeqCst), 0, "{lost:?} while queued (boot: {boot}): nothing owed the start any more");
    f.end().await;
}

#[tokio::test]
async fn a_dormant_start_queued_behind_a_lock_rechecks_what_owed_it() {
    queued_dormant_start(Lost::Unwatched, false).await;
    queued_dormant_start(Lost::Paused, false).await;
}

#[tokio::test]
async fn a_boot_start_owed_only_by_conditions_rechecks_what_owed_it() {
    queued_dormant_start(Lost::Unwatched, true).await;
    queued_dormant_start(Lost::Paused, true).await;
}

/// #190, the link's own edges. While the debt's lock is held with the debt
/// already naming a new halt B and the slot still holding A (a publisher
/// between its two writes), a watch defers. A replacement whose write fails
/// leaves A standing and still linked — the watch keeps waiting and the
/// restart's wake still releases A. A debt of the controller's that cannot be
/// read defers too; an unrelated record whose request cannot be read does not.
#[tokio::test]
async fn a_restart_link_is_checked_under_its_lock_and_survives_a_failed_replacement() {
    use crate::restart::wake::{halt_awaits_restart, HaltLink};
    // A check made while someone holds the debt's lock answers `Busy`. An answer expected
    // of a debt nobody should hold is therefore asked again while it is `Busy`, for a
    // bounded time, and the answer that comes then is the one asserted.
    async fn settled_link(local: &std::path::Path, session: &str, halt: &str) -> HaltLink {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let link = halt_awaits_restart(local, session, halt);
            if link != HaltLink::Busy || std::time::Instant::now() >= until {
                return link;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let mut f = driver_fixture(true).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    let local = f.state.paths.local_dir.clone();
    let slug = f.rows[0].slug.clone();
    let actor = storage.controller_actor("s1", &slug).await.unwrap();
    bridge.control_watch_upsert(&storage, &actor, "w1", None, None, true).await.unwrap();
    let journal = bridge.control_event_journal_for_tests();
    let r = restart_wake_record(&f, f.rows[0].id).await;
    bridge.halt_for_restart("s1", &slug, "installing".into(), &r.id, None).await.unwrap();
    let a = storage.session_halt_id("s1").await.unwrap().expect("halt A");
    assert_eq!(halt_awaits_restart(&local, "s1", &a), HaltLink::Held);
    assert_eq!(settled_link(&local, "s1", "another-halt").await, HaltLink::Free);
    let why = || bridge.controller_cannot_be_woken(&storage, "s1", &slug);
    assert_eq!(why().await.as_deref(), Some("its halt waits for a restart"));

    // A publisher between "debt → B" and "publish B": the lock is held.
    let to = r.request().unwrap().requested_by;
    {
        let mut held = crate::restart::wake::LockedDebt::get(&r, &to).await.unwrap();
        held.debt.associated_halt = Some("halt-b".into());
        held.save().unwrap();
        assert_eq!(halt_awaits_restart(&local, "s1", &a), HaltLink::Busy, "a held lock defers");
        assert_eq!(why().await.as_deref(), Some("unknown: a restart's record is in use"));
        journal.record(&watch_target(&f, "q1").await).await;
        bridge.retry_all_watches().await;
        assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(a.as_str()), "A was not cleared");
        held.debt.associated_halt = Some(a.clone());
        held.save().unwrap();
    }

    // A replacement B whose slot write fails: A stands, still linked.
    sqlx::query(
        "CREATE TRIGGER fail_b BEFORE UPDATE OF halt_reason ON sessions \
         WHEN NEW.halt_reason LIKE '%replacement%' BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(storage.pool())
    .await
    .unwrap();
    let err = bridge.halt_for_restart("s1", &slug, "replacement".into(), &r.id, None).await.unwrap_err();
    assert!(format!("{err:#}").contains("injected"), "{err:#}");
    assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(a.as_str()), "A stands");
    let debt = r.dir.join("wake").join(format!("{}.json", to.participant));
    let named: serde_json::Value = serde_json::from_slice(&std::fs::read(&debt).unwrap()).unwrap();
    assert_eq!(named["associated_halt"], serde_json::json!(a), "the debt still names A: {named}");
    assert_eq!(halt_awaits_restart(&local, "s1", &a), HaltLink::Held);
    bridge.retry_all_watches().await;
    assert!(storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap().woke_for.is_none(), "still waiting");

    // An unrelated record whose request cannot be read is skipped …
    let junk = local.join("restarts").join("r00000000T000000000Z-junk");
    std::fs::create_dir_all(&junk).unwrap();
    assert_eq!(settled_link(&local, "s1", "another-halt").await, HaltLink::Free);
    // … but the controller's own debt that cannot be read is unknown.
    let kept = std::fs::read(&debt).unwrap();
    std::fs::write(&debt, b"{not json").unwrap();
    assert!(matches!(settled_link(&local, "s1", &a).await, HaltLink::Unknown(_)));
    std::fs::write(&debt, kept).unwrap();

    // The restart's wake still releases A.
    r.mark("old-window-passed", "").unwrap();
    bridge.reconcile_restarts(&mut std::collections::HashSet::new()).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains(&r.id));
    assert!(storage.session_halt("s1").await.unwrap().is_none());
    f.end().await;
}

/// #198 with the real ring (EYES `3078b766`, `62f3d768`): a temporary halt's
/// wake is the ring's. The ring is stopped between its clear and its deal:
/// a watch's event arriving there stays pending and unclaimed, with no wake
/// row; a second timer's wake for the same halt, queued behind it, finds the
/// halt gone and wakes nobody. Released, the ring deals the declarer's turn
/// with the "temporary halt ended" row; after that turn the event wakes the
/// controller once.
#[tokio::test]
async fn a_temporary_halts_wake_is_dealt_by_the_ring_under_its_handoff() {
    let mut f = driver_fixture(true).await;
    let (storage, bridge) = (f.state.storage.clone(), f.state.bridge.clone());
    let slug = f.rows[0].slug.clone();
    let actor = storage.controller_actor("s1", &slug).await.unwrap();
    bridge.control_watch_upsert(&storage, &actor, "w1", None, None, true).await.unwrap();
    let journal = bridge.control_event_journal_for_tests();
    let (entered, release) = crate::core::sequencer::halt_clear_pause::install(&bridge, "s1");
    let at = chrono::Utc::now() + chrono::Duration::milliseconds(300);
    let id = bridge.declare_temporary_halt_at("s1".into(), slug.clone(), "limit".into(), at).await.expect("declared");
    let wake_at = storage.session_halt_snapshot("s1").await.unwrap().unwrap().wake_at.unwrap();
    tokio::time::timeout(Duration::from_secs(5), entered).await.unwrap().unwrap();
    assert!(storage.session_halt("s1").await.unwrap().is_none(), "cleared by the ring");
    assert!(f.seats[0].input.try_recv().is_err(), "not dealt yet");
    // A second timer for the same halt, as a ring re-registration arms one.
    let (reply, loser) = tokio::sync::oneshot::channel();
    let wake = SequencerCommand::HaltWake { halt_id: Some(id.clone()), wake_at: wake_at.clone(), agent: slug.clone(), reply };
    f.ring.send(wake).await.unwrap();
    // The event lands in the handoff.
    journal.record(&watch_target(&f, "q1").await).await;
    bridge.retry_all_watches().await;
    let w = storage.control_watch(f.rows[0].id, "w1").await.unwrap().unwrap();
    assert!(w.pending_since.is_some() && w.woke_for.is_none(), "pending, unclaimed: {w:?}");
    let woke = |rows: &[crate::storage::Message]| rows.iter().filter(|m| m.content.contains("watch w1 woke")).count();
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap()), 0);
    release.send(()).unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains("temporary halt ended"), "{}", turn.message.content);
    assert!(!turn.message.content.contains("watch w1 woke"), "no watch notice rides on the reset turn");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), loser).await.unwrap().unwrap(),
        crate::signaling::HaltWakeOutcome::NotCurrent,
        "the second timer wakes nobody"
    );
    let ended = storage.messages_for_session("s1", None).await.unwrap().iter().filter(|m| m.content.contains("temporary halt ended")).count();
    assert_eq!(ended, 1, "one halt, one wake row");
    {
        let epoch = {
            let sessions = f.state.sessions.lock().await;
            sessions["s1"].activity.set_busy_slug(&slug, false);
            sessions["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
        };
        let ending = crate::core::sequencer::TurnEnding::Passed;
        f.ring.send(SequencerCommand::TurnComplete { participant_id: f.rows[0].id, epoch, ending }).await.unwrap();
    }
    let woken = until_watch_wake(&mut f).await;
    assert!(woken.contains("watch w1 woke"), "{woken}");
    for _ in 0..5 {
        bridge.retry_all_watches().await;
    }
    assert_eq!(woke(&storage.messages_for_session("s1", None).await.unwrap()), 1, "once");
    f.end().await;
}

/// #199, C5: a recipient whose Pause is stored — here with no latch, as
/// after a relaunch — gets no restart notice and no wake while the row
/// stands, and gets the wake on Resume. The snapshot records the stored
/// Pause; a Pause stored after the snapshot holds the wake too.
#[tokio::test]
async fn restart_wake_waits_for_a_stored_pause_and_comes_on_resume() {
    for stored_first in [true, false] {
        let mut f = driver_fixture(true).await;
        let r = restart_wake_record(&f, f.rows[0].id).await;
        let s = f.state.storage.clone();
        let store = || async {
            s.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
            s.carry_pauses_at_boot().await.unwrap();
            f.state.pause_records.note_stored("s1");
        };
        if stored_first {
            store().await;
        }
        let snapshot = f.state.bridge.snapshot_restart_pauses(&r).await.unwrap();
        assert_eq!(snapshot, vec![("s1".to_string(), stored_first)], "the stored Pause counts");
        if !stored_first {
            store().await;
        }
        r.mark("window-passed", "").unwrap();
        let mut done = std::collections::HashSet::new();
        f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
        assert!(f.seats[0].input.try_recv().is_err(), "stored_first={stored_first}: no turn while paused");
        let held = crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
        assert_eq!(held["wake"][0]["state"], "owed");
        assert!(held["wake"][0]["notice_message_id"].is_null(), "stored_first={stored_first}: nothing posted");
        f.state.resume_session("s1").await.unwrap();
        assert_eq!(s.pause_of("s1").await.unwrap(), None);
        let woke = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
                for seat in 0..2 {
                    if let Ok(turn) = f.seats[seat].input.try_recv() {
                        if seat == 0 && turn.message.content.contains(&r.id) {
                            return;
                        }
                        // Any other turn (the Resume's own, the rotation's
                        // next) ends as spoken, so the rotation reaches the
                        // recipient, whose batch carries the notice.
                        let epoch = {
                            let sessions = f.state.sessions.lock().await;
                            sessions["s1"].activity.set_busy_slug(&f.rows[seat].slug, false);
                            sessions["s1"].participants[seat].turn_epoch.as_ref().unwrap().load(Ordering::Acquire)
                        };
                        let ending = crate::core::sequencer::TurnEnding::Spoke;
                        f.ring.send(SequencerCommand::TurnComplete { participant_id: f.rows[seat].id, epoch, ending }).await.unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(woke.is_ok(), "stored_first={stored_first}: the wake came on Resume");
        f.end().await;
    }
}
