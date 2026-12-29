//! `app_control note` through the real tool call: the controller `driver`
//! notes what it would pick on a card of `s1`. The user's window shows it, and
//! `s1`'s own agents find it nowhere.
use super::hold_tests::Held;
use crate::storage::QuestionKind;
use serde_json::{json, Value};

const WHY: &str = "canary-why: the smaller change ships today";

async fn asked(h: &Held, id: &str) {
    h.f.state.storage
        .insert_tray_entry("s1", id, "hands", QuestionKind::Choice, "Which way?", Some(&["Split it".into(), "Leave it".into()]), None, None)
        .await
        .unwrap();
}

async fn note(h: &Held, id: &str, pick: Option<&str>, text: &str) -> anyhow::Result<Value> {
    h.rpc(json!({"action": "note", "choice_id": id, "pick": pick, "text": text})).await
}

/// Any tool as `hands` of `s1`, its whole answer as text.
async fn as_asker(h: &Held, tool: &str, args: Value) -> String {
    reqwest::Client::new()
        .post(format!("http://{}/sessions/s1/hands/mcp", h.f.state.signaling_addr))
        .header("x-bot-hq-mcp-token", "token-hands")
        .header("content-type", "application/json")
        .body(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}).to_string())
        .send().await.unwrap().text().await.unwrap()
}

/// The tables of the database with a column that holds `needle`.
async fn tables_with(s: &crate::storage::Storage, needle: &str) -> Vec<String> {
    let tables: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND sql NOT LIKE 'CREATE VIRTUAL%' ORDER BY name").fetch_all(s.pool()).await.unwrap();
    let mut found = Vec::new();
    for table in tables {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)").bind(&table).fetch_all(s.pool()).await.unwrap();
        let any = columns.iter().map(|c| format!("instr(CAST(\"{c}\" AS TEXT), ?1) > 0")).collect::<Vec<_>>().join(" OR ");
        if sqlx::query_scalar::<_, bool>(&format!("SELECT EXISTS(SELECT 1 FROM \"{table}\" WHERE {any})")).bind(needle).fetch_one(s.pool()).await.unwrap() {
            found.push(table);
        }
    }
    found
}

#[tokio::test]
async fn a_note_stands_beside_the_card_and_nowhere_the_asking_session_reads() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    asked(&h, "way").await;
    // The asker holds control too, so even its controller's reads are put to the test.
    let grant = "json_insert(capabilities, '$[#]', 'control_bot_hq')";
    sqlx::query(&format!("UPDATE session_participants SET capabilities = {grant} WHERE id = ?")).bind(h.f.rows[0].id).execute(s.pool()).await.unwrap();
    let before = h.rpc(json!({"action": "choice", "choice_id": "way"})).await.unwrap();
    assert_eq!(before["result"]["notes"], json!([]));
    let messages = "SELECT COUNT(*) FROM messages WHERE session_id = 's1'";
    let rows: i64 = sqlx::query_scalar(messages).fetch_one(s.pool()).await.unwrap();
    let led = s.session_led_by("s1").await.unwrap();
    let mut events = h.f.state.bridge.subscribe();

    let noted = note(&h, "way", Some("Split it"), WHY).await.unwrap();
    assert_eq!((&noted["result"]["status"], &noted["result"]["session_id"]), (&json!("noted"), &json!("s1")));

    // The window hears of it and reads it on the card, in both of its lists.
    loop {
        if let crate::signaling::SignalingEvent::CardNoted { session_id } = events.try_recv().expect("the window is told") {
            break assert_eq!(session_id, "s1");
        }
    }
    let read = s.card_notes_pending(None).await.unwrap();
    assert_eq!(s.card_notes_pending(Some("s1")).await.unwrap(), read);
    assert!(s.card_notes_pending(Some("driver")).await.unwrap().is_empty());
    let [n] = &read[..] else { panic!("one note: {read:?}") };
    assert_eq!((n.choice_id.as_str(), n.session_id.as_str(), n.session_title.as_deref(), n.slug.as_str()), ("way", "driver", Some("driver"), "hands"));
    assert_eq!((n.pick.as_deref(), n.text.as_str(), n.outdated), (Some("Split it"), WHY, false));

    // The card is as it was: open, with the hash an answer is claimed by.
    let after = h.rpc(json!({"action": "choice", "choice_id": "way"})).await.unwrap();
    assert_eq!(after["result"]["sha256"], before["result"]["sha256"]);
    assert_eq!(after["result"]["notes"][0]["text"], WHY);
    assert_eq!(s.get_tray_entry("way").await.unwrap().unwrap().status, "pending");
    assert_eq!(s.session_led_by("s1").await.unwrap(), led, "a note is no instruction");

    // Nothing of it reaches the asking session: no row anywhere but the audit's
    // own, and none of its reads shows that one.
    assert_eq!(sqlx::query_scalar::<_, i64>(messages).fetch_one(s.pool()).await.unwrap(), rows);
    assert_eq!(tables_with(s, "canary-why").await, ["application_control_audit"]);
    let reads = [
        ("list_my_pending_questions", json!({})),
        ("gate_status", json!({"gate_id": "way"})),
        ("gate_history", json!({})),
        ("session_history", json!({"source": "channel"})),
        ("app_control", json!({"action": "choice", "choice_id": "way"})),
        ("app_control", json!({"action": "tray", "session_id": "s1"})),
        ("app_control", json!({"action": "audit"})),
        ("app_control", json!({"action": "audit", "session_id": "s1"})),
        ("app_control", json!({"action": "since", "session_id": "s1", "since_id": 0})),
        ("app_control", json!({"action": "events"})),
        ("app_control", json!({"action": "inbox"})),
    ];
    for (tool, args) in reads {
        let answer = as_asker(&h, tool, args.clone()).await;
        assert!(!answer.contains("canary-why"), "{tool} {args}: {answer}");
        if tool == "app_control" {
            assert!(!answer.contains("\"isError\":true"), "{args} answered: {answer}");
        }
    }
    let audit = as_asker(&h, "app_control", json!({"action": "audit", "session_id": "s1"})).await;
    assert!(audit.contains("for the user who decides it"), "{audit}");
    // Its writer reads its own back.
    assert!(h.rpc(json!({"action": "audit", "session_id": "s1"})).await.unwrap().to_string().contains(WHY));
    h.f.end().await;
}

#[tokio::test]
async fn the_newest_note_stands_and_says_when_the_card_changed() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    asked(&h, "way").await;
    asked(&h, "other").await;
    note(&h, "way", Some("Split it"), "first").await.unwrap();
    note(&h, "other", None, "about the other").await.unwrap();
    note(&h, "way", Some("Leave it"), &format!("better: {}", "x".repeat(580))).await.unwrap();
    let on = |id: &'static str| async move { s.card_notes_on(id).await.unwrap() };
    let [n] = &on("way").await[..] else { panic!("one per writer") };
    assert!(n.pick.as_deref() == Some("Leave it") && n.text.starts_with("better") && !n.outdated);
    assert_eq!(s.card_notes_pending(None).await.unwrap().len(), 2);
    // The card says something else now, and its writer is gone.
    sqlx::query("UPDATE session_tray SET prompt = 'Which way, then?' WHERE choice_id = 'way'").execute(s.pool()).await.unwrap();
    sqlx::query("UPDATE sessions SET closed_at = '2026-12-24T00:00:00Z' WHERE id = 'driver'").execute(s.pool()).await.unwrap();
    let [n] = &on("way").await[..] else { panic!("it outlives its writer's session") };
    assert!(n.outdated && n.session_title.as_deref() == Some("driver"));
    // Waiting for its reviewer it is not the user's yet; settled, it is nobody's.
    let to = |status: &'static str| sqlx::query("UPDATE session_tray SET status = ? WHERE choice_id = 'way'").bind(status).execute(s.pool());
    to("queued").await.unwrap();
    assert_eq!((on("way").await.len(), s.card_notes_pending(Some("s1")).await.unwrap().len()), (1, 1));
    to("answered").await.unwrap();
    assert!(on("way").await.is_empty());
    h.f.end().await;
}

/// The line a promotion appends about the reviewer's read is not the card's.
#[tokio::test]
async fn a_note_on_a_queued_gate_stands_through_its_review_and_not_through_a_change() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    s.insert_queued_gate("s1", "g", "hands", "Post it — as é?", "gh issue comment 5 --body-file /tmp/x.md").await.unwrap();
    note(&h, "g", Some("Approve"), "it says what was agreed").await.unwrap();
    let promoted = s.promote_queued_gate_for_body("g", None, Some("\n\nReview completed by eyes"), crate::storage::ReviewRead::Now("eyes")).await.unwrap();
    assert_eq!(promoted, 1);
    let outdated = || async { s.card_notes_pending(None).await.unwrap()[0].outdated };
    assert!(!outdated().await);
    for change in ["command_text = command_text || ' --edit-last'", "body_sha256 = 'other'", "prompt = 'Post it?'"] {
        let before: (String, Option<String>, String) = sqlx::query_as("SELECT command_text, body_sha256, prompt FROM session_tray WHERE choice_id = 'g'").fetch_one(s.pool()).await.unwrap();
        sqlx::query(&format!("UPDATE session_tray SET {change} WHERE choice_id = 'g'")).execute(s.pool()).await.unwrap();
        assert!(outdated().await, "{change}");
        sqlx::query("UPDATE session_tray SET command_text = ?, body_sha256 = ?, prompt = ? WHERE choice_id = 'g'").bind(before.0).bind(before.1).bind(before.2).execute(s.pool()).await.unwrap();
    }
    assert!(!outdated().await);
    h.f.end().await;
}

#[tokio::test]
async fn a_note_is_refused_where_it_could_not_help_or_its_writer_may_not_act() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    asked(&h, "way").await;
    s.insert_tray_entry("driver", "mine", "hands", QuestionKind::Choice, "Mine?", Some(&["Yes".into()]), None, None).await.unwrap();
    s.insert_tray_entry("s1", "done", "hands", QuestionKind::Choice, "Done?", Some(&["Yes".into()]), None, None).await.unwrap();
    sqlx::query("UPDATE session_tray SET status = 'answered', picked_option = 'Yes' WHERE choice_id = 'done'").execute(s.pool()).await.unwrap();
    let long = "x".repeat(601);
    for (id, pick, text, why) in [
        ("mine", None, WHY, "another session's card"),
        ("done", None, WHY, "settled (answered)"),
        ("way", Some("Split"), WHY, "not one of the card's options"),
        ("way", None, "  ", "1 to 600 characters"),
        ("way", None, long.as_str(), "1 to 600 characters"),
        ("nowhere", None, WHY, "does not exist"),
    ] {
        let refused = note(&h, id, pick, text).await.unwrap_err().to_string();
        assert!(refused.contains(why), "{id}: {refused}");
    }
    // The grant is read again under the writer lock.
    let grant = |to: &'static str| sqlx::query("UPDATE session_participants SET capabilities = replace(capabilities, ?, ?) WHERE session_id = 'driver'")
        .bind(if to == "none" { "control_bot_hq" } else { "none" }).bind(to).execute(s.pool());
    grant("none").await.unwrap();
    assert!(note(&h, "way", None, WHY).await.is_err());
    grant("control_bot_hq").await.unwrap();
    note(&h, "way", None, WHY).await.unwrap();
    h.driver.set_paused(true);
    assert!(note(&h, "way", None, "paused").await.unwrap_err().to_string().contains("paused"));
    let texts: Vec<String> = s.card_notes_pending(None).await.unwrap().into_iter().map(|n| n.text).collect();
    assert_eq!(texts, [WHY]);
    h.f.end().await;
}

/// #151: a card for the user alone. A controller reads why, its answer is
/// refused and leaves the card open, its note stays; a card without the mark
/// is answered as ever, and the user answers both.
#[tokio::test]
async fn a_card_for_the_user_alone_refuses_a_controllers_answer_and_keeps_its_note() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    asked(&h, "open").await;
    let options = ["Split it".to_string(), "Leave it".to_string()];
    s.insert_tray_entry_replacing("s1", "alone", "hands", QuestionKind::Choice, "Which way?", Some(&options), None, None, None, false, Some("it moves money"))
        .await
        .unwrap();
    let answer = |id: &'static str| {
        let h = &h;
        async move {
            let read = h.rpc(json!({"action": "choice", "choice_id": id})).await.unwrap();
            let args = json!({"action": "answer", "choice_id": id, "picked": "Leave it", "expected_choice_sha256": read["result"]["sha256"], "confirm_stale": true});
            (read.to_string(), h.rpc(args).await)
        }
    };
    let (read, refused) = answer("alone").await;
    assert!(read.contains("user_only_reason") && read.contains("it moves money"), "{read}");
    let refused = refused.unwrap_err().to_string();
    assert!(
        refused.contains("This card is the user's alone (\"it moves money\"): a controller's answer is refused. You can leave a `note` beside it. \
            If the user told you to answer this card, pass their exact words to the asking session, which alone can withdraw it and ask again without `user_only_reason`."),
        "{refused}"
    );
    let card = s.get_tray_entry("alone").await.unwrap().unwrap();
    assert_eq!((card.status.as_str(), card.picked_option, card.decision_actor_json), ("pending", None, None));
    note(&h, "alone", Some("Leave it"), WHY).await.unwrap();
    assert_eq!(s.card_notes_on("alone").await.unwrap().len(), 1);

    assert_eq!(answer("open").await.1.unwrap()["result"]["status"], "recorded");
    h.f.state.bridge.resolve_choice("alone", "Split it".into()).await.unwrap();
    let card = s.get_tray_entry("alone").await.unwrap().unwrap();
    assert_eq!((card.status.as_str(), card.picked_option.as_deref(), card.decision_actor_json), ("answered", Some("Split it"), None));
    h.f.end().await;
}
