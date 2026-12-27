//! The Driver's inbox and answers through the authenticated tool.
use super::hold_tests::Held;
use crate::storage::{NewControlEvent, QuestionKind};
use serde_json::{json, Value};

async fn watch(h: &Held, name: &str) {
    h.rpc(json!({"action":"watch","request_id":name,"sessions":["s1"]})).await.unwrap();
}

async fn card(h: &Held, id: &str, prompt: &str) -> i64 {
    let s = &h.f.state.storage;
    s.insert_tray_entry("s1", id, "hands", QuestionKind::Choice, prompt, Some(&["Yes".into(), "No".into()]), None, None).await.unwrap();
    s.insert_control_event(&NewControlEvent {
        session_id:"s1".into(), kind:"decision_pending".into(), agent:Some("hands".into()), ref_id:Some(id.into()), ..Default::default()
    }).await.unwrap()
}

async fn read(h: &Held, args: Value) -> Value {
    h.rpc(args).await.unwrap()["result"].clone()
}

#[tokio::test]
async fn whole_inbox_cards_match_choice_and_travel_once_in_priority_order() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    watch(&h, "first").await;
    watch(&h, "second").await;
    s.set_account_mark("", "org", "model", Some("test@example.com"), None, "limited").await.unwrap();
    card(&h, "old", "a \"quote\" and test@example.com").await;
    card(&h, "large", &"字".repeat(6500)).await;
    card(&h, "urgent", "which?").await;
    sqlx::query("UPDATE session_tray SET urgent_reason = 'today' WHERE choice_id = 'urgent'").execute(s.pool()).await.unwrap();
    let plain = read(&h, json!({"action":"inbox"})).await;
    assert!(plain.to_string().len() <= 4096 && plain.get("whole_count").is_none());
    let page = read(&h, json!({"action":"inbox","whole":true})).await;
    assert!(page.to_string().len() <= 16384 && !page.to_string().contains("test@example.com"));
    assert_eq!(page["whole_count"], 2);
    assert_eq!(page["summary_count"], 1);
    assert_eq!(page["cards_left_out"], 0);
    let cards = page["cards"].as_array().unwrap();
    assert_eq!(cards.iter().map(|c| c["choice_id"].as_str().unwrap()).collect::<Vec<_>>(), ["urgent", "old", "large"]);
    for item in &cards[..2] {
        let choice = read(&h, json!({"action":"choice","choice_id":item["choice_id"]})).await;
        assert_eq!(*item, choice);
    }
    assert!(cards[2].get("sha256").is_none() && cards[2]["summary"] == true);
    assert_eq!(page["marks"], plain["marks"]);
    sqlx::query("UPDATE session_tray SET prompt = 'new' WHERE choice_id = 'old'").execute(s.pool()).await.unwrap();
    let attempt = json!({"action":"answer","choice_id":"old","expected_choice_sha256":cards[1]["sha256"],"picked":"Yes"});
    assert!(h.rpc(attempt).await.unwrap_err().to_string().contains("choice changed"));
    h.f.end().await;
}

#[tokio::test]
async fn whole_inbox_keeps_the_users_card_and_never_grants_an_answer() {
    let h = Held::new().await;
    watch(&h, "all").await;
    h.f.state.storage.insert_tray_entry_replacing("s1", "only", "hands", QuestionKind::Choice, "Choose",
        Some(&["Yes".into(),"No".into()]), None, None, None, false, Some("your own call")).await.unwrap();
    let page = read(&h, json!({"action":"inbox","whole":true})).await;
    let shown = &page["cards"][0];
    assert!(shown["body"].as_str().unwrap().contains("your own call"));
    let answer = json!({"action":"answer","choice_id":"only","expected_choice_sha256":shown["sha256"],"picked":"Yes"});
    assert!(h.rpc(answer).await.unwrap_err().to_string().contains("user's alone"));
    h.f.end().await;
}

async fn cursor(h: &Held, key: &str) -> i64 {
    let s = &h.f.state.storage;
    let actor = s.controller_actor("driver", "hands").await.unwrap();
    s.control_watch(actor.participant_id, key).await.unwrap().unwrap().cursor
}

#[tokio::test]
async fn inbox_ack_commits_only_the_page_and_keeps_the_old_cursor_for_recovery() {
    let h = Held::new().await;
    watch(&h, "read").await;
    let before = cursor(&h, "read").await;
    for n in 0..40 {
        card(&h, &format!("c-{n}"), &"q".repeat(220)).await;
    }
    let ordinary = read(&h, json!({"action":"inbox"})).await;
    assert!(ordinary["events_left_out"].as_u64().unwrap() > 0);
    assert_eq!(cursor(&h, "read").await, before);
    let reply = h.rpc(json!({"action":"inbox","ack":true,"whole":true})).await.unwrap();
    let result = &reply["result"];
    assert!(result.to_string().len() <= 16384);
    assert_eq!(result["acknowledged"], true);
    let after = result["marks"]["read"].as_i64().unwrap();
    assert_eq!(cursor(&h, "read").await, after);
    assert!(after > before);
    let detail: String = sqlx::query_scalar("SELECT detail FROM application_control_audit WHERE id = ? AND outcome = 'ok'")
        .bind(reply["audit_id"].as_i64().unwrap()).fetch_one(h.f.state.storage.pool()).await.unwrap();
    let saved: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(saved["before"]["read"], before);
    assert_eq!(saved["after"], result["marks"]);
    let next = read(&h, json!({"action":"inbox"})).await;
    assert_eq!(next["events"][0]["id"], after + 1);
    assert_eq!(cursor(&h, "read").await, after);
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_is_atomic_on_a_second_cursor_failure() {
    let h = Held::new().await;
    watch(&h, "one").await;
    watch(&h, "two").await;
    let old = cursor(&h, "one").await;
    card(&h, "c", "ready?").await;
    sqlx::query("CREATE TRIGGER stop_ack BEFORE UPDATE OF cursor ON control_watches WHEN NEW.request_id = 'two' BEGIN SELECT RAISE(ABORT, 'second cursor'); END")
        .execute(h.f.state.storage.pool()).await.unwrap();
    let failed = h.rpc(json!({"action":"inbox","ack":true})).await.unwrap_err().to_string();
    assert!(failed.contains("second cursor"), "{failed}");
    assert_eq!(cursor(&h, "one").await, old);
    assert_eq!(cursor(&h, "two").await, old);
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_reports_a_lost_mask_before_moving_the_cursor() {
    let h = Held::new().await;
    watch(&h, "read").await;
    let before = cursor(&h, "read").await;
    card(&h, "c", "ready?").await;
    // Fail the address read after admission, and keep it unreadable while
    // the facade returns the error. No real account data is involved.
    sqlx::query("CREATE TRIGGER lose_mask AFTER INSERT ON application_control_audit WHEN NEW.operation = 'inbox' \
        BEGIN INSERT OR REPLACE INTO app_settings (key,value) VALUES ('account_addresses','not JSON'); END")
        .execute(h.f.state.storage.pool()).await.unwrap();
    let error = h.rpc(json!({"action":"inbox","ack":true})).await.unwrap_err().to_string();
    assert!(error.ends_with("Nothing was acknowledged") && !error.contains("went through"), "{error}");
    assert_eq!(cursor(&h, "read").await, before);
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_refuses_mask_expansion_before_the_first_cursor_moves() {
    let h = Held::new().await;
    watch(&h, "page").await;
    let s = &h.f.state.storage;
    s.set_account_mark("", "org", "model", Some("a@b"), None, "limited").await.unwrap();
    let old = cursor(&h, "page").await;
    for n in 0..24 {
        card(&h, &format!("mask-{n}"), &"a@b ".repeat(38)).await;
    }
    let why = h.rpc(json!({"action":"inbox","ack":true})).await.unwrap_err().to_string();
    assert!(why.contains("masked inbox does not fit"), "{why}");
    assert_eq!(cursor(&h, "page").await, old);
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_removes_only_a_finished_condition() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    let actor = s.controller_actor("driver","hands").await.unwrap();
    let ahead = |minutes| (chrono::Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    for name in ["ends", "runs"] {
        h.rpc(json!({"action":"watch","request_id":name,"condition":{"kind":"time","at":ahead(10)},
            "deadline":ahead(15),"wake":false})).await.unwrap();
    }
    let w = s.control_watch(actor.participant_id,"ends").await.unwrap().unwrap();
    let end = NewControlEvent {
        session_id:crate::storage::condition_event_session("ends"),
        kind:"condition_met".into(),
        ref_id:Some(crate::storage::condition_event_ref(w.id,w.participant_id)),
        source_session:Some("driver".into()), source_slug:Some("hands".into()), ..Default::default()
    };
    let id = s.end_condition_watch(w.id, "met", &end).await.unwrap().unwrap().id;
    let page = read(&h, json!({"action":"inbox","ack":true})).await;
    assert_eq!(page["marks"], json!({"ends":id}));
    assert!(s.control_watch(actor.participant_id,"ends").await.unwrap().is_none());
    assert!(s.control_watch(actor.participant_id,"runs").await.unwrap().is_some());
    assert_eq!(read(&h, json!({"action":"inbox","ack":true})).await["marks"], json!({}));
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_fits_the_receipt_before_widening_a_long_halt() {
    let h = Held::new().await;
    watch(&h, "read").await;
    let end = h.f.state.storage.insert_control_event(&NewControlEvent {
        session_id:"s1".into(), kind:"halt_declared".into(), agent:Some("hands".into()),
        ref_id:Some("halt-1".into()), detail:Some("wait ".repeat(1300)), ..Default::default()
    }).await.unwrap();
    let page = read(&h, json!({"action":"inbox","ack":true})).await;
    assert!((4080..=4096).contains(&page.to_string().len()), "{}", page.to_string().len());
    assert_eq!(page["marks"]["read"], end);
    assert_eq!(cursor(&h, "read").await, end);
    h.f.end().await;
}

#[tokio::test]
async fn inbox_ack_fits_the_receipt_before_expanding_a_card() {
    let h = Held::new().await;
    watch(&h, "read").await;
    let end = card(&h, "fits", "q").await;
    let small = read(&h, json!({"action":"inbox","whole":true})).await;
    // Fill the plain full-card page, allowing for total_bytes growing by two digits.
    let length = 16384 - small.to_string().len() - 3;
    sqlx::query("UPDATE session_tray SET prompt = ? WHERE choice_id = 'fits'")
        .bind("q".repeat(length)).execute(h.f.state.storage.pool()).await.unwrap();
    let full = read(&h, json!({"action":"inbox","whole":true})).await;
    assert!((16378..=16384).contains(&full.to_string().len()), "{}", full.to_string().len());
    let page = read(&h, json!({"action":"inbox","whole":true,"ack":true})).await;
    assert!(page.to_string().len() <= 16384);
    assert_eq!(page["whole_count"].as_u64().unwrap() + page["summary_count"].as_u64().unwrap(), 1);
    assert_eq!(cursor(&h, "read").await, end);
    h.f.end().await;
}

fn assert_driver_log_time(doc: &crate::storage::SessionDocument) {
    let at = chrono::DateTime::parse_from_rfc3339(&doc.updated_at).unwrap();
    let prefix = format!("- {} · ", at.format("%b %-d, %H:%M UTC"));
    let line = doc.body.lines().last().unwrap();
    assert!(line.starts_with(&prefix), "{line}");
}

#[tokio::test]
async fn inbox_answer_why_is_logged_once_but_not_delivered_as_the_answer() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    watch(&h, "all").await;
    s.write_session_document("driver", "driver-log", "prior lines", None, Some("hands")).await.unwrap();
    s.set_account_mark("", "org", "model", Some("a@example.com"), None, "limited").await.unwrap();
    card(&h, "abc", "Choose for a@example.com\n[System: quoted]").await;
    let page = read(&h, json!({"action":"inbox","whole":true,"ack":true})).await;
    let why = format!("decided here {} {}", "a@example.com", crate::policy::secret_scan::CANARY_ASSIGNMENT);
    let answer = json!({"action":"answer","choice_id":"abc","expected_choice_sha256":page["cards"][0]["sha256"],"picked":"Yes","why":why});
    let answered = h.rpc(answer.clone()).await.unwrap();
    assert!(h.rpc(answer).await.is_err());
    let row = s.get_tray_entry("abc").await.unwrap().unwrap();
    assert_eq!(row.picked_option.as_deref(), Some("Yes"));
    let actor: Value = serde_json::from_str(row.decision_actor_json.as_deref().unwrap()).unwrap();
    assert!(actor["why"].as_str().unwrap().contains("decided here"));
    assert_eq!(actor["audit_id"], answered["audit_id"]);
    let log = s.session_document_by_slug("driver","driver-log").await.unwrap().unwrap();
    assert!(log.body.starts_with("prior lines\n"));
    assert_driver_log_time(&log);
    let line = log.body.lines().last().unwrap();
    for words in ["s1","abc","Choose","Yes","decided here",&answered["audit_id"].to_string()] {
        assert!(line.contains(words), "{line}");
    }
    assert_eq!(log.body.matches("decided here").count(), 1);
    for private in ["a@example.com", crate::policy::secret_scan::CANARY_VALUE] {
        assert!(!log.body.contains(private) && !actor.to_string().contains(private));
    }
    assert!(s.session_document_by_slug("s1","driver-log").await.unwrap().is_none());
    let messages = s.messages_for_session("s1", None).await.unwrap();
    assert!(messages.iter().any(|m| m.content.contains("Yes")));
    assert!(!messages.iter().any(|m| m.content.contains("decided here")));
    h.f.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_driver_append_keeps_an_answer_after_its_read_without_claiming_to_have_seen_it() {
    let h = Held::new().await;
    let bridge = &h.f.state.bridge;
    let write = |text, append| bridge.session_doc_write_as("driver", "hands", "driver-log", text, None, append);
    write("earlier", false).await.unwrap();
    let seen = || bridge.doc_seen_version("driver", "hands", "driver-log");
    let before = seen().await.unwrap();
    card(&h, "race", "Go?").await;
    let choice = read(&h, json!({"action":"choice","choice_id":"race"})).await;
    let core = h.f.state.clone();
    bridge.at("before document append", move || {
        let answer = json!({"action":"answer","choice_id":"race","picked":"Yes","why":"review passed",
            "expected_choice_sha256":choice["sha256"]});
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(super::rpc_as(&core, "driver", "token-driver", answer)).unwrap()
        });
    });
    write("afterwards", true).await.unwrap();
    let log = h.f.state.storage.session_document_by_slug("driver", "driver-log").await.unwrap().unwrap();
    assert!(log.body.starts_with("earlier\n- ") && log.body.ends_with("_\n\nafterwards"), "{}", log.body);
    assert_eq!(log.body.matches("review passed").count(), 1);
    assert_eq!(log.body.matches("\n\n---\n_appended ").count(), 1);
    assert_eq!(seen().await, Some(before));
    h.f.end().await;
}

#[tokio::test]
async fn inbox_answer_why_is_one_line_and_a_failed_append_rolls_back() {
    let h = Held::new().await;
    watch(&h, "all").await;
    card(&h, "why", "Go?").await;
    let choice = read(&h,json!({"action":"choice","choice_id":"why"})).await;
    let answer = |why: &str| json!({"action":"answer","choice_id":"why","expected_choice_sha256":choice["sha256"],"picked":"No","why":why});
    for why in [" ", "a\nb", "two\u{2028}lines", &"é".repeat(601)] {
        assert!(h.rpc(answer(why)).await.unwrap_err().to_string().contains("one line"));
    }
    let s = &h.f.state.storage;
    sqlx::query("CREATE TRIGGER reject_log BEFORE INSERT ON session_documents WHEN NEW.slug='driver-log' BEGIN SELECT RAISE(ABORT,'no log'); END")
        .execute(s.pool()).await.unwrap();
    let refused = h.rpc(answer("wait")).await.unwrap_err().to_string();
    assert!(refused.contains("no log"), "{refused}");
    assert_eq!(s.get_tray_entry("why").await.unwrap().unwrap().status,"pending");
    sqlx::query("DROP TRIGGER reject_log").execute(s.pool()).await.unwrap();
    h.rpc(answer(&"é".repeat(600))).await.unwrap();
    assert_eq!(s.get_tray_entry("why").await.unwrap().unwrap().status,"answered");
    h.f.end().await;
}

/// Insert a line after the bridge has read the document but before it writes.
fn race_log(h: &Held, text: &'static str, times: usize) {
    fn arm(bridge: &std::sync::Arc<crate::signaling::SignalingBridge>, storage: crate::storage::Storage, text: &'static str, times: usize) {
        let next = std::sync::Arc::downgrade(bridge);
        bridge.at("before guarded document write", move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(
                    sqlx::query("UPDATE session_documents SET body = body || ? WHERE slug = 'driver-log' AND session_id = 'driver'")
                        .bind(text).execute(storage.pool())
                ).unwrap();
            });
            if times > 1 { arm(&next.upgrade().unwrap(), storage, text, times - 1); }
        });
    }
    arm(&h.f.state.bridge, h.f.state.storage.clone(), text, times);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guarded_document_edit_recounts_and_archives_the_version_it_changes() {
    let h = Held::new().await;
    let b = &h.f.state.bridge;
    b.session_doc_write_as("driver", "hands", "driver-log", "old", None, false).await.unwrap();
    let seen = b.doc_seen_version("driver", "hands", "driver-log").await;
    let doc = |slug| h.f.state.storage.session_document_by_slug("driver", slug);
    race_log(&h, "\nact", 1);
    b.session_doc_edit("driver", "hands", "driver-log", "old", "new", 1).await.unwrap();
    assert_eq!(doc("driver-log").await.unwrap().unwrap().body, "new\nact");
    assert_eq!(doc("driver-log@1").await.unwrap().unwrap().body, "old\nact");
    assert_eq!(b.doc_seen_version("driver", "hands", "driver-log").await, seen);
    race_log(&h, "\nnew", 1);
    let edit = || b.session_doc_edit("driver", "hands", "driver-log", "new", "fixed", 1);
    assert!(edit().await.unwrap_err().to_string().contains("found 2"));
    race_log(&h, ".", 3);
    assert!(b.session_doc_edit("driver", "hands", "driver-log", "act", "fixed", 1).await.is_err());
    assert_eq!(doc("driver-log").await.unwrap().unwrap().body, "new\nact\nnew...");
    assert!(doc("driver-log@2").await.unwrap().is_none());
    h.f.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guarded_document_replace_refuses_a_race_and_rolls_back_the_archive_on_failure() {
    let h = Held::new().await;
    let b = &h.f.state.bridge;
    let write = |text| b.session_doc_write_as("driver", "hands", "driver-log", text, None, false);
    write("old").await.unwrap();
    race_log(&h, "\nact", 1);
    assert!(write("replacement").await.is_err());
    let s = &h.f.state.storage;
    sqlx::query("CREATE TRIGGER reject_update BEFORE UPDATE ON session_documents WHEN OLD.slug='driver-log' BEGIN SELECT RAISE(ABORT,'refused'); END")
        .execute(s.pool()).await.unwrap();
    assert!(b.session_doc_edit("driver", "hands", "driver-log", "old", "new", 1).await.is_err());
    assert_eq!(s.session_document_by_slug("driver", "driver-log").await.unwrap().unwrap().body, "old\nact");
    assert!(s.session_document_by_slug("driver", "driver-log@1").await.unwrap().is_none());
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_send_records_attempts_without_changing_delivery_or_retry() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    let log = || s.session_document_by_slug("driver", "driver-log");
    h.room("room").await;
    assert!(log().await.unwrap().is_none());
    let send = |id: &str, why: &str| json!({"action":"send","session_id":"room","text":"review [this]", "request_id":id, "why":why});
    for bad in ["", "   ", "two\nlines", &"é".repeat(601)] {
        assert!(h.rpc(send("once",bad)).await.is_err());
    }
    assert!(h.rpc(json!({"action":"native","request":{"operation":"health"},"why":"no"})).await.is_err());
    assert!(h.rpc(send("","no")).await.is_err());
    assert!(log().await.unwrap().is_none());
    s.note_account_address("me@example.com").await.unwrap();
    let first = h.rpc(send("once","private reason me@example.com")).await.unwrap();
    let second = h.rpc(send("once","reply lost")).await.unwrap();
    assert_eq!(first["result"]["message_id"], second["result"]["message_id"]);
    let saved = log().await.unwrap().unwrap();
    assert_driver_log_time(&saved);
    let body = saved.body;
    assert_eq!(body.lines().count(), 2);
    assert!(body.contains("review \\[this\\]") && body.contains("private reason") && !body.contains("me@example.com"), "{body}");
    assert!(body.lines().last().unwrap().contains("repeat") && body.contains("reply lost"), "{body}");
    for reply in [first, second] {
        assert!(body.contains(&format!("audit {}",reply["audit_id"])));
    }
    let delivered: String = sqlx::query_scalar("SELECT content FROM messages WHERE session_id='room' ORDER BY id DESC LIMIT 1")
        .fetch_one(s.pool()).await.unwrap();
    assert!(delivered.ends_with("review [this]") && !delivered.contains("private reason"));
    for (id, error, expected) in [("fail", "write failed", "failed"), ("timeout", "timed out", "outcome unknown")] {
        let trigger = format!("CREATE TRIGGER reject_send BEFORE INSERT ON delegated_messages BEGIN SELECT RAISE(ABORT,'{error}'); END");
        sqlx::query(&trigger).execute(s.pool()).await.unwrap();
        assert!(h.rpc(send(id,"try")).await.is_err());
        sqlx::query("DROP TRIGGER reject_send").execute(s.pool()).await.unwrap();
        let log = log().await.unwrap().unwrap().body;
        assert!(log.lines().last().unwrap().contains(expected), "{log}");
    }
    let body = log().await.unwrap().unwrap().body;
    sqlx::query("CREATE TRIGGER reject_log BEFORE INSERT ON session_documents WHEN NEW.slug='driver-log' BEGIN SELECT RAISE(ABORT,'no log'); END")
        .execute(s.pool()).await.unwrap();
    let sent = h.rpc(send("another","still sent")).await.unwrap();
    assert!(sent["result"]["message_id"].is_number() && sent["log_warning"].is_string(), "{sent}");
    assert_eq!(log().await.unwrap().unwrap().body, body);
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_reasons_stay_out_of_the_recipient_controllers_audit() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    sqlx::query("UPDATE session_participants SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE session_id = 's1' AND slug = 'hands'")
        .execute(s.pool()).await.unwrap();
    h.f.state.bridge.register_mcp_token("s1", "hands", "recipient");
    let sent = h.rpc(json!({"action":"send","session_id":"s1","request_id":"once","text":"Go on","why":"private reason"})).await.unwrap();
    let query = json!({"action":"audit","session_id":"s1"});
    let own = h.rpc(query.clone()).await.unwrap();
    assert!(own.to_string().contains("private reason"));
    let audit = super::rpc_as(&h.f.state, "s1", "recipient", query).await.unwrap();
    let row = audit["result"]["rows"].as_array().unwrap().iter().find(|r| r["id"] == sent["audit_id"]).unwrap();
    let detail: Value = serde_json::from_str(row["detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["message_id"], sent["result"]["message_id"]);
    assert!(detail.get("driver_reason").is_none() && detail.get("driver_outcome").is_none());
    assert!(!audit.to_string().contains("private reason"));
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_records_a_failed_participant_change_insert_after_validation() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    let revision = s.roster_revision("s1").await.unwrap();
    sqlx::query("CREATE TRIGGER reject_change BEFORE INSERT ON session_participant_changes BEGIN SELECT RAISE(ABORT,'insert failed'); END")
        .execute(s.pool()).await.unwrap();
    let change = |rev| json!({"action":"change_participant","session_id":"s1","request_id":"remove","revision":rev,
        "request":{"kind":"remove","participant_id":h.f.rows[1].id},"why":"test change"});
    assert!(h.rpc(change(revision + 1)).await.is_err());
    assert!(s.session_document_by_slug("driver", "driver-log").await.unwrap().is_none());
    let error = h.rpc(change(revision)).await.unwrap_err();
    assert!(error.to_string().contains("insert failed"), "{error}");
    let log = s.session_document_by_slug("driver", "driver-log").await.unwrap().unwrap();
    assert!(log.body.contains("failed") && log.body.contains("test change"));
    h.f.end().await;
}

#[tokio::test]
async fn compact_state_signed_snapshot_respects_scope_budget_and_current_ticket() {
    use crate::policy::hook_strict::{ask, StrictContext};
    let h = Held::new().await;
    let data = tempfile::tempdir().unwrap();
    let paths = crate::paths::Paths::for_data_dir(data.path().to_owned());
    std::fs::create_dir_all(&paths.local_dir).unwrap();
    let state = &h.f.state;
    state.bridge.set_hook_signing_key(crate::policy::hook_trust::ensure_signing_key(data.path()).unwrap());
    paths.write_signaling_addr(state.signaling_addr).unwrap();
    let cx = StrictContext { session_id: Some("driver".into()), agent: Some("hands".into()),
        ticket: Some(crate::signaling::hook_ticket_for("token-driver")) };
    let read = || ask(data.path(), "/hooks/compact-state", &cx, std::time::Duration::from_secs(3));
    let s = &state.storage;
    s.note_account_address("hidden@example.com").await.unwrap();
    h.room("room").await;
    s.declare_session_halt("room","hands","review hidden@example.com").await.unwrap();
    s.create_session("unrelated","elsewhere",None).await.unwrap();
    s.declare_session_halt("unrelated","hands","unrelated text").await.unwrap();
    s.upsert_session_document("driver", "notes", "private content", None).await.unwrap();
    watch(&h,"worker-news").await;
    card(&h, "open-card", "Proceed?").await;
    let mark = cursor(&h,"worker-news").await;
    h.rpc(json!({"action":"send","session_id":"room","request_id":"log","text":"Read","why":"review complete"})).await.unwrap();
    s.insert_tray_entry("driver", "local-card", "hands", QuestionKind::Choice, "secret question", None, None, None).await.unwrap();
    s.insert_finding("driver", "local-finding", "eyes", crate::storage::FindingSeverity::Advisory, "private finding", None).await.unwrap();
    let snapshot = read().await.unwrap();
    let text = snapshot.as_str().unwrap();
    for expected in ["[bot-hq] Current state", "phase", "notes", "room", "review", "worker-news", "review complete", "local-card", "local-finding", "unavailable"] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    for hidden in ["hidden@example.com", "unrelated", "private content", "secret question", "private finding"] { assert!(!text.contains(hidden), "{text}"); }
    assert_eq!(cursor(&h,"worker-news").await, mark);
    s.declare_session_halt("room", "hands", "new halt after takeover").await.unwrap();
    s.record_user_words("room", 1, "take over").await.unwrap();
    let after = read().await.unwrap();
    assert!(!after.as_str().unwrap().contains("new halt after takeover"), "{after}");
    for i in 0..100 {
        s.upsert_session_document("driver", &format!("{i}-{}", "界".repeat(60)), "body", None).await.unwrap();
    }
    let full = read().await.unwrap();
    let text = full.as_str().unwrap();
    assert!(text.len() <= 2500 && text.contains("omitted") && text.contains("worker-news"), "{text}");
    sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'driver'").execute(s.pool()).await.unwrap();
    let ordinary = read().await.unwrap();
    let text = ordinary.as_str().unwrap();
    assert!(text.contains("phase") && !text.contains("worker-news") && !text.contains("review complete") && !text.contains("room"), "{text}");
    state.bridge.register_mcp_token("driver", "hands", "replacement");
    assert!(read().await.is_err());
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_omits_a_start_refused_by_stored_pause() {
    let h = Held::new().await;
    h.room("paused").await;
    let s = &h.f.state.storage;
    s.record_pause("paused", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    let error = h.rpc(json!({"action":"start","session_id":"paused","why":"check pause"})).await.unwrap_err();
    assert!(error.to_string().contains("paused"), "{error}");
    assert!(s.session_document_by_slug("driver", "driver-log").await.unwrap().is_none());
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_notifies_only_after_a_committed_line() {
    let h = Held::new().await;
    h.room("room").await;
    let mut events = h.f.state.bridge.subscribe();
    let count = |events: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>| {
        std::iter::from_fn(|| events.try_recv().ok()).filter(|e| matches!(e,
            crate::signaling::SignalingEvent::DocChanged { session_id, slug: Some(slug) } if session_id == "driver" && slug == "driver-log"
        )).count()
    };
    let send = |id: &str| json!({"action":"send","session_id":"room","request_id":id,"text":"read","why":"ready"});
    h.rpc(send("first")).await.unwrap();
    assert_eq!(count(&mut events), 1);
    sqlx::query("CREATE TRIGGER prevent_log BEFORE INSERT ON session_documents WHEN NEW.slug='driver-log' BEGIN SELECT RAISE(ABORT,'no'); END")
        .execute(h.f.state.storage.pool()).await.unwrap();
    assert!(h.rpc(send("second")).await.unwrap()["log_warning"].is_string());
    assert_eq!(count(&mut events), 0);
    h.f.end().await;
}

#[tokio::test]
async fn driver_log_pages_the_audit_with_long_reasons_without_losing_ids() {
    let h = Held::new().await;
    h.room("room").await;
    let mut ids = Vec::new();
    for i in 0..20 {
        let sent = h.rpc(json!({"action":"send","session_id":"room","request_id":format!("m{i}"),"text":"read","why":"🦀".repeat(600)})).await.unwrap();
        ids.push(sent["audit_id"].as_i64().unwrap());
    }
    let mut query = json!({"action":"audit","session_id":"room"});
    let mut pages = 0;
    loop {
        let page = h.rpc(query.clone()).await.unwrap();
        assert!(page.to_string().len() <= 49152);
        pages += 1;
        let rows = page["result"]["rows"].as_array().unwrap();
        for row in rows {
            if row["operation"] == "send" && !ids.is_empty() {
                assert_eq!(row["id"], ids.pop().unwrap());
                assert!(row["detail"].as_str().unwrap().contains(&"🦀".repeat(600)));
            }
        }
        let Some(next) = page["result"]["next_before_id"].as_i64() else { break };
        assert_eq!(rows.last().unwrap()["id"], next);
        assert!(pages < 25);
        query["before_id"] = next.into();
    }
    assert!(ids.is_empty() && pages > 1);
    h.f.end().await;
}

async fn signed_state(h: &Held) -> String {
    use crate::policy::hook_strict::{ask, StrictContext};
    let data = tempfile::tempdir().unwrap();
    let paths = crate::paths::Paths::for_data_dir(data.path().to_owned());
    std::fs::create_dir_all(&paths.local_dir).unwrap();
    let state = &h.f.state;
    state.bridge.set_hook_signing_key(crate::policy::hook_trust::ensure_signing_key(data.path()).unwrap());
    paths.write_signaling_addr(state.signaling_addr).unwrap();
    let cx = StrictContext { session_id: Some("driver".into()), agent: Some("hands".into()),
        ticket: Some(crate::signaling::hook_ticket_for("token-driver")) };
    ask(data.path(), "/hooks/compact-state", &cx, std::time::Duration::from_secs(3)).await.unwrap().as_str().unwrap().to_owned()
}

#[tokio::test]
async fn compact_state_redacts_the_halt_canary_before_quoting_it() {
    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED, CANARY_VALUE};
    let h = Held::new().await;
    h.room("worker").await;
    let s = &h.f.state.storage;
    s.declare_session_halt("worker", "hands", "waiting").await.unwrap();
    // A historical raw row exercises this read independently of the mask
    // that protects a new halt at the time it is written.
    sqlx::query("UPDATE sessions SET halt_reason = ? WHERE id = 'worker'")
        .bind(format!("waiting {CANARY_ASSIGNMENT}")).execute(s.pool()).await.unwrap();
    let block = signed_state(&h).await;
    assert!(!block.contains(CANARY_VALUE));
    assert!(block.contains(CANARY_REDACTED));
    h.f.end().await;
}

#[tokio::test]
async fn compact_state_names_unfinished_approvals_and_distinguishes_live_runs() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    for id in ["later", "live", "live-only", "unconfirmed", "refused", "finished", "another", "rejected"] {
        let agent = if id == "another" { "eyes" } else { "hands" };
        s.insert_tray_entry("driver", id, agent, QuestionKind::Approval, "not for the snapshot", None, None, None).await.unwrap();
        sqlx::query("UPDATE session_tray SET status='answered', command_text='private command', \
            picked_option=CASE WHEN choice_id='rejected' THEN 'Reject' ELSE 'Approve' END, \
            run_not_before=CASE WHEN choice_id NOT IN ('live','live-only') THEN '2099-01-01T01:00:00Z' END, \
            run_started_at=CASE WHEN choice_id IN ('live','unconfirmed','finished') THEN '2026-01-01T00:00:00Z' END, \
            run_refusal=CASE WHEN choice_id='refused' THEN 'cancelled' END, \
            exit_code=CASE WHEN choice_id='finished' THEN 0 END WHERE choice_id=?")
            .bind(id).execute(s.pool()).await.unwrap();
    }
    let _early = h.f.state.bridge.note_gate_running("driver", "live-only", std::time::Duration::from_secs(10));
    let _running = h.f.state.bridge.note_gate_running("driver", "live", std::time::Duration::from_secs(10));
    let text = signed_state(&h).await;
    for expected in ["later scheduled for 2099-01-01T01:00:00Z", "live running", "live-only running", "unconfirmed result unconfirmed"] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    for absent in ["refused","finished","another","rejected","private command","not for the snapshot"] {
        assert!(!text.contains(absent), "{text}");
    }
    h.f.end().await;
}

#[tokio::test]
async fn compact_state_dates_a_pause_and_a_halt_separately() {
    let h = Held::new().await;
    h.room("worker").await;
    let s = &h.f.state.storage;
    s.declare_session_halt("worker", "hands", "waiting for review").await.unwrap();
    s.record_pause("worker", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    sqlx::query("UPDATE session_pauses SET paused_at = '2026-12-20T10:00:00Z' WHERE session_id='worker'").execute(s.pool()).await.unwrap();
    let halt = s.session_halt_snapshot("worker").await.unwrap().unwrap();
    let text = signed_state(&h).await;
    assert!(text.contains("worker paused since 2026-12-20T10:00:00Z"), "{text}");
    assert!(text.contains(&format!("halted since {} waiting for review",halt.at)), "{text}");
    h.f.end().await;
}
