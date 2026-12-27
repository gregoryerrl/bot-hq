//! The optional early copy of a Driver's send, through the normal RPC.
use super::hold_tests::Held;
use super::*;
use crate::agents::turn_status::{HookCall, RuntimeTurns};
use serde_json::{json, Value};

fn press(session: &str, request: &str, text: &str) -> Value {
    json!({"action":"send","session_id":session,"request_id":request,"text":text,"deliver":"next_tool"})
}

#[tokio::test]
async fn pressing_line_requires_one_short_line_and_a_session_already_directed() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    h.room("target").await;
    for bad in ["", " ", "a\nb", "a\r", "a\tb", "a\u{2028}b", "a\u{2029}", "a\u{85}", "a\0b"] {
        assert!(h.rpc(press("target", "bad", bad)).await.unwrap_err().to_string().contains("one nonempty line"));
    }
    let line = "桜".repeat(600);
    assert!(h.rpc(press("target", "long", &format!("{line}a"))).await.unwrap_err().to_string().contains("600"));
    s.create_session("another", "another", None).await.unwrap();
    assert!(h.rpc(press("another", "wrong", "go")).await.unwrap_err().to_string().contains("direct"));
    sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'target' AND slug = 'hands'")
        .execute(s.pool()).await.unwrap();
    assert!(h.rpc(press("target", "controller", "go")).await.unwrap_err().to_string().contains("controller"));
    sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'target' AND slug = 'hands'")
        .execute(s.pool())
        .await
        .unwrap();
    let first = h.rpc(press("target", "first", &line)).await.unwrap()["result"].clone();
    assert_eq!(first["rides"], false);
    assert!(first["why"].as_str().unwrap().contains("dormant"));
    assert_eq!(h.rpc(press("target", "first", &line)).await.unwrap()["result"]["message_id"], first["message_id"]);
    let status =
        h.rpc(json!({"action":"message_status","session_id":"target","message_id":first["message_id"]})).await.unwrap();
    assert_eq!(status["result"]["next_tool"]["state"], "queued_only");
    assert!(h.rpc(press("target", "again", "later")).await.unwrap_err().to_string().contains("minute"));
    let sent: i64 =
        sqlx::query_scalar("SELECT count(*) FROM delegated_messages WHERE target_session IN ('target','another')")
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(sent, 2, "only the original brief and the accepted line");
    h.f.end().await;
}

#[tokio::test]
async fn pressing_lines_share_a_minute_across_competing_sends() {
    let h = Held::new().await;
    h.room("target").await;
    let (a, b) = tokio::join!(h.rpc(press("target", "one", "first")), h.rpc(press("target", "two", "second")));
    assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
    assert!(a.err().or_else(|| b.err()).unwrap().to_string().contains("minute"));
    h.f.end().await;
}

async fn working() -> (Held, u64) {
    working_with(false).await
}

async fn working_with(claude: bool) -> (Held, u64) {
    let mut h = Held::new().await;
    h.rpc(json!({"action":"send","session_id":"s1","request_id":"begin","text":"Work here."})).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(5), h.f.seats[0].input.recv()).await.unwrap().unwrap();
    let mut turns = RuntimeTurns::default();
    let uuid = json!(msg.page);
    turns.input(msg.page, false);
    if claude {
        turns.claude_event(&json!({"type":"user","isReplay":true,"uuid":uuid}));
        turns.claude_event(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"current"}]}}));
    } else {
        turns.accepted(Some("current"));
    }
    let runtime = h.f.state.sessions.lock().await["s1"].participants[0].handle.hook_runtime.load(Ordering::Acquire);
    (h, runtime)
}

async fn offered(h: &Held) -> i64 {
    let reply = h.rpc(press("s1", "first", "Wait for my change.")).await.unwrap();
    assert_eq!(reply["result"]["rides"], true, "{reply}");
    reply["result"]["message_id"].as_i64().unwrap()
}

async fn receipt(h: &Held, id: i64) -> Value {
    h.rpc(json!({"action":"message_status","session_id":"s1","message_id":id})).await.unwrap()["result"].clone()
}

#[tokio::test]
async fn pressing_line_is_carried_once_and_marked_for_both_readers_without_a_deal() {
    for n in [2, 11] {
        let (h, runtime) = working().await;
        let id = offered(&h).await;
        let bridge = &h.f.state.bridge;
        let status = receipt(&h, id).await;
        assert_eq!(status["next_tool"]["state"], "offered", "{status}");
        assert!(bridge.claim_lines("s1", "eyes", runtime, 9000, HookCall::Codex("current")).await.is_empty());
        assert!(bridge.claim_lines("s1", "hands", runtime, 2, HookCall::Codex("current")).await.is_empty());
        let claims = futures::future::join_all(
            (0..n).map(|_| bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current"))),
        )
        .await;
        let lines: Vec<_> = claims.iter().filter(|s| !s.is_empty()).collect();
        assert_eq!(lines.len(), 1, "{claims:?}");
        assert!(lines[0].starts_with("[bot-hq] Pressing line from hands of driver, sent "));
        assert!(lines[0].ends_with(&format!(" UTC (message {id}). This is a delegated Driver direction, not the user's words. Your turn continues.\n> Wait for my change.")));
        let after = receipt(&h, id).await;
        assert_eq!(after["state"], "unread", "{after}");
        assert_eq!(after["next_tool"]["state"], "carried");
        assert_eq!(after["next_tool"]["recipient"], "hands");
        assert!(after["next_tool"]["at"].as_str().is_some());
        for reader in &h.f.rows {
            let mut page = h.f.state.storage.unread_for_participant(reader.id).await.unwrap();
            assert!(page.rows.iter().find(|r| r.id == id).unwrap().content.starts_with("Delegated message"));
            bridge.mark_carried("s1", &mut page);
            let wire =
                crate::storage::PersistedMessage::from_row(page.rows.iter().find(|r| r.id == id).unwrap()).wire();
            assert_eq!(wire.matches("This line was carried to hands").count(), 1, "{wire}");
            assert_eq!(wire.matches("Wait for my change.").count(), 1);
        }
        let retry = h.rpc(press("s1", "first", "Wait for my change.")).await.unwrap();
        assert_eq!(retry["result"]["message_id"], id);
        assert!(!bridge.line_waiting("s1", "hands"));
        h.f.end().await;
    }
}

#[tokio::test]
async fn pressing_line_checks_each_stop_again_at_the_claim() {
    for stop in [
        "pause", "halt", "hold", "approval", "meeting", "user", "stage", "picks", "epoch", "replaced", "revoked",
        "ended",
    ] {
        let (h, runtime) = working().await;
        let id = offered(&h).await;
        let core = &h.f.state;
        let storage = &core.storage;
        let activity = core.sessions.lock().await["s1"].activity.clone();
        match stop {
            "pause" => activity.set_paused(true),
            "halt" | "hold" => {
                let by =
                    if stop == "halt" { "hands".to_owned() } else { crate::storage::hold_owner("driver", "hands") };
                storage.declare_session_halt("s1", &by, "stay").await.unwrap();
            }
            "approval" => {
                storage
                    .insert_tray_entry(
                        "s1",
                        "gate",
                        "hands",
                        crate::storage::QuestionKind::Approval,
                        "Run?",
                        None,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
            }
            "meeting" => activity.set_work_hold(true),
            "user" => {
                storage.post_to_channel("s1", "user", None, "text", "My words", None).await.unwrap();
            }
            "stage" => core.stage_user_response("s1", "my draft", vec![], None).await.unwrap(),
            "picks" => core.stage_user_response("s1", "", vec![("a".into(), "No".into())], None).await.unwrap(),
            "epoch" => activity.mark_busy_for_epoch("hands", 12345),
            "replaced" => core.sessions.lock().await["s1"].participants[0]
                .handle
                .hook_runtime
                .store(runtime + 1, Ordering::Release),
            "revoked" => {
                sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'driver'")
                    .execute(storage.pool())
                    .await
                    .unwrap();
            }
            "ended" => assert!(activity.clear_busy_for_epoch("hands", activity.busy_epoch("hands"))),
            _ => unreachable!(),
        }
        assert!(
            core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await.is_empty(),
            "{stop}"
        );
        assert!(!core.bridge.line_waiting("s1", "hands"), "{stop}");
        if stop != "revoked" {
            assert_eq!(receipt(&h, id).await["next_tool"]["state"], "queued_only", "{stop}");
        }
        h.f.end().await;
    }
}

#[tokio::test]
async fn pressing_line_hook_needs_authentication_and_the_offered_child() {
    for claude in [false, true] {
        check_hook(claude).await;
    }
}

async fn check_hook(claude: bool) {
    let (h, runtime) = working_with(claude).await;
    let bridge = &h.f.state.bridge;
    bridge.set_hook_token("fixture-only");
    let client = reqwest::Client::new();
    let url = format!("http://{}/hooks", h.f.state.signaling_addr);
    let key = if claude { "claude_tool" } else { "codex_turn" };
    let ask = |endpoint: &str, label: u64, turn: &str| {
        client
            .post(format!("{url}/{endpoint}"))
            .body(json!({"session_id":"s1","agent":"hands","runtime":label,"budget":9000,(key):turn}).to_string())
    };
    let auth = |req: reqwest::RequestBuilder| req.header(crate::signaling::HOOK_TOKEN_HEADER, "fixture-only");
    let id = offered(&h).await;
    let hint = crate::agents::handoff::line_hint(bridge.data_dir().unwrap(), "s1", "hands").unwrap();
    assert_eq!(std::fs::metadata(&hint).unwrap().len(), 0);
    let waiting = auth(ask("posture", runtime, "current")).send().await.unwrap().text().await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&waiting).unwrap()["line_waiting"], true);
    assert_eq!(ask("next-tool", runtime, "current").send().await.unwrap().status().as_u16(), 401);
    for (child, turn) in [(runtime - 1, "current"), (runtime, "previous"), (runtime, "")] {
        let got = auth(ask("next-tool", child, turn)).send().await.unwrap().text().await.unwrap();
        assert!(got.is_empty(), "stale child or turn {turn} claimed the line: {got}");
    }
    assert_eq!(receipt(&h, id).await["next_tool"]["state"], "offered");
    let text = auth(ask("next-tool", runtime, "current")).send().await.unwrap().text().await.unwrap();
    assert!(text.contains("Wait for my change."), "{text}");
    assert!(!hint.exists());
    assert!(auth(ask("next-tool", runtime, "current")).send().await.unwrap().text().await.unwrap().is_empty());
    h.f.end().await;
}

#[tokio::test]
async fn pressing_lines_wait_together_and_leave_restart_receipts_alone() {
    let (h, runtime) = working().await;
    let core = &h.f.state;
    let id = offered(&h).await;
    core.bridge.age_line_for_test("s1").await;
    let second = h.rpc(press("s1", "second", "Then continue.")).await.unwrap();
    assert_eq!(second["result"]["rides"], true, "{second}");
    let claims = futures::future::join_all(
        (0..11).map(|_| core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current"))),
    )
    .await;
    let lines: Vec<_> = claims.iter().filter(|c| !c.is_empty()).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].matches("Pressing line from").count(), 2);
    assert!(lines[0].find("Wait for my change.").unwrap() < lines[0].find("Then continue.").unwrap());
    assert_eq!(receipt(&h, id).await["state"], "unread");
    #[cfg(unix)]
    {
        let actor = core.storage.controller_actor("driver", "hands").await.unwrap();
        let request = ["first".to_string()];
        assert!(core.bridge.awaited_sends(&core.storage, &actor, &request).await.unwrap()[0].unread());
        core.storage.commit_delivery(h.f.rows[0].id, &[(id, None)]).await.unwrap();
        assert!(!core.bridge.awaited_sends(&core.storage, &actor, &request).await.unwrap()[0].unread());
    }
    h.f.end().await;
}

#[tokio::test]
async fn pressing_line_only_rides_for_the_called_holder() {
    let (h, runtime) = working().await;
    let result = h.rpc(press("s1", "other", "@eyes check this")).await.unwrap();
    assert_eq!(result["result"]["rides"], false, "{result}");
    assert!(h.f.state.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await.is_empty());
    h.f.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressing_line_group_waits_if_a_word_is_staged_between_checks() {
    let (h, runtime) = working().await;
    let first = offered(&h).await;
    let bridge = &h.f.state.bridge;
    bridge.age_line_for_test("s1").await;
    let second = h.rpc(press("s1", "second", "Then continue.")).await.unwrap()["result"]["message_id"].as_i64().unwrap();
    assert_eq!(receipt(&h, second).await["next_tool"]["state"], "offered");
    let core = h.f.state.clone();
    bridge.at("line checked", move || {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(core.stage_user_response("s1", "wait", vec![], None)).unwrap();
        });
    });
    let got = bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(got.is_empty(), "the earlier check cannot release a partial group: {got}");
    assert_eq!(receipt(&h, first).await["next_tool"]["state"], "offered");
    let later = receipt(&h, second).await;
    assert_eq!(later["next_tool"]["state"], "queued_only");
    assert!(later["next_tool"]["why"].as_str().unwrap().contains("staged"));
    h.f.state.unstage_user_response("s1", None).await.unwrap();
    let got = bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(got.contains("Wait for my change.") && !got.contains("Then continue."), "{got}");
    h.f.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressing_line_hint_survives_a_new_offer_during_removal() {
    let (h, runtime) = working().await;
    offered(&h).await;
    let bridge = &h.f.state.bridge;
    let hint = crate::agents::handoff::line_hint(bridge.data_dir().unwrap(), "s1", "hands").unwrap();
    bridge.age_line_for_test("s1").await;
    let core = h.f.state.clone();
    bridge.at("before line hint removal", move || {
        let request = press("s1", "second", "Then continue.");
        let reply = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(rpc_as(&core, "driver", "token-driver", request)).unwrap()
        });
        assert_eq!(reply["result"]["rides"], true);
    });
    let first = bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(first.contains("Wait for my change."));
    assert!(bridge.line_waiting("s1", "hands"));
    assert!(hint.exists(), "the new offer lost its hint");
    let second = bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(second.contains("Then continue."));
    assert!(!hint.exists());
    h.f.end().await;
}

// A watcher is the holder of the running turn here. Use the same real
// controller and hook paths as the sender and recipient tests above.
async fn watching(claude: bool, wake: bool) -> (Held, u64) {
    let (h, runtime) = working_with(claude).await;
    h.room("worker").await;
    sqlx::query("UPDATE session_participants SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE id = ?")
        .bind(h.f.rows[0].id).execute(h.f.state.storage.pool()).await.unwrap();
    driver_rpc(&h.f.state, json!({"action":"watch","request_id":"main","sessions":["worker"],"wake":wake})).await.unwrap();
    (h, runtime)
}

async fn news(h: &Held, kind: &str, reference: Option<&str>) -> i64 {
    let (bridge, storage) = (&h.f.state.bridge, &h.f.state.storage);
    let id = storage.insert_control_event(&crate::storage::NewControlEvent {
        session_id:"worker".into(), kind:kind.into(), ref_id:reference.map(str::to_string), ..Default::default()
    }).await.unwrap();
    let event = storage.control_event_by_id(id).await.unwrap().unwrap();
    bridge.control_event_journal_for_tests().watches().on_event(bridge, storage, &event).await;
    id
}

#[tokio::test]
async fn watch_news_rides_once_without_spending_the_wake_or_the_cursor() {
    for claude in [false,true] {
        let (h, runtime) = watching(claude, true).await;
        let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
        let participant = h.f.rows[0].id;
        let watch = || s.control_watch(participant, "main");
        let before = watch().await.unwrap().unwrap().cursor;
        let one = news(&h, "halt_declared", None).await;
        news(&h, "session_closed", None).await;
        assert!(bridge.line_waiting("s1","hands"));
        let call = if claude {HookCall::Claude("current")} else {HookCall::Codex("current")};
        assert!(bridge.claim_lines("s1","hands",runtime + 1,9000,call).await.is_empty());
        assert!(bridge.claim_lines("s1","hands",runtime,9000,HookCall::Codex("stale")).await.is_empty());
        assert!(bridge.claim_lines("s1","hands",runtime,3,call).await.is_empty());
        let claims = futures::future::join_all((0..11).map(|_| bridge.claim_lines("s1","hands",runtime,9000,call))).await;
        let shown: Vec<_> = claims.iter().filter(|l| !l.is_empty()).collect();
        assert_eq!(shown.len(), 1, "{claims:?}");
        assert!(shown[0].starts_with("[bot-hq] While you work:") && shown[0].contains("1 halt") && shown[0].contains("worker") && shown[0].contains("inbox"), "{shown:?}");
        let held = watch().await.unwrap().unwrap();
        assert_eq!((held.pending_since, held.cursor, held.woke_for), (Some(one), before, None));
        news(&h, "halt_declared", None).await;
        assert!(bridge.claim_lines("s1","hands",runtime,9000,call).await.is_empty(), "one line a minute");
        h.f.end().await;
    }
}

#[tokio::test]
async fn watch_news_respects_the_card_delay_and_skips_a_withdrawal() {
    let (h,runtime) = watching(false,true).await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    for key in ["gone","wait"] {
        s.insert_tray_entry("worker",key,"hands",crate::storage::QuestionKind::Choice,
            &format!("{key} now?\n{}",crate::policy::secret_scan::CANARY_ASSIGNMENT),None,None,None).await.unwrap();
        news(&h,"decision_pending",Some(key)).await;
    }
    let claim = || bridge.claim_lines("s1","hands",runtime,9000,HookCall::Codex("current"));
    assert!(claim().await.is_empty());
    sqlx::query("UPDATE session_tray SET asked_at = '2020-01-01T00:00:00.000Z', status = CASE choice_id WHEN 'gone' THEN 'withdrawn' ELSE status END")
        .execute(s.pool()).await.unwrap();
    let line = claim().await;
    assert!(line.contains("1 card") && line.contains("wait now?") && !line.contains("gone"), "{line}");
    assert!(!line.contains(crate::policy::secret_scan::CANARY_VALUE) && !line.contains('\n'));
    h.f.end().await;
}

#[tokio::test]
async fn watch_news_omits_passive_and_read_events_but_still_names_the_next_one() {
    for read in ["passive","events","inbox","ack"] {
        let (h,runtime) = watching(false,read != "passive").await;
        let bridge = &h.f.state.bridge;
        let one = news(&h, "halt_declared", None).await;
        if read != "passive" {
            let args = if read == "ack" { json!({"action":"ack","request_id":"main","up_to":one}) } else { json!({"action":read}) };
            driver_rpc(&h.f.state, args).await.unwrap();
        }
        let claim = || bridge.claim_lines("s1","hands",runtime,9000,HookCall::Codex("current"));
        assert!(claim().await.is_empty(), "{read}");
        if read != "passive" {
            news(&h, "session_closed", None).await;
            let line = claim().await;
            assert!(line.contains("worker") && !line.contains("halt"), "{read} {line}");
        }
        h.f.end().await;
    }
}

#[tokio::test(flavor="multi_thread", worker_threads=2)]
async fn watch_news_rechecks_a_read_or_stop_before_the_hook_handoff() {
    for how in ["inbox", "ack", "watch", "unwatch", "stage", "revoked", "paused", "other turn"] {
        let (h, runtime) = watching(false,true).await;
        news(&h, "halt_declared", None).await;
        let core = h.f.state.clone();
        h.f.state.bridge.at("news checked", move || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(async {
                match how {
                    "inbox" | "ack" => {
                        let read = driver_rpc(&core, json!({"action":"inbox","ack":how=="ack"})).await.unwrap();
                        assert_eq!(read["result"]["events"][0]["kind"], "halt_declared");
                    }
                    "watch" => {
                        driver_rpc(&core, json!({"action":"watch","request_id":"main","sessions":["worker"],"wake":false})).await.unwrap();
                    }
                    "unwatch" => {
                        driver_rpc(&core, json!({"action":"unwatch","request_id":"main"})).await.unwrap();
                    }
                    "stage" => core.stage_user_response("s1","first",vec![],None).await.unwrap(),
                    "revoked" => {
                        sqlx::query("UPDATE session_participants SET capabilities='[]' WHERE session_id='s1'")
                            .execute(core.storage.pool()).await.unwrap();
                    }
                    "paused" => core.sessions.lock().await["s1"].activity.set_paused(true),
                    _ => core.sessions.lock().await["s1"].activity.mark_busy_for_epoch("hands", 987),
                }
            }));
        });
        let line = h.f.state.bridge.claim_lines("s1","hands",runtime,9000,HookCall::Codex("current")).await;
        assert!(line.is_empty(), "{how}: {line}");
        h.f.end().await;
    }
}

#[tokio::test]
async fn watch_news_previews_the_urgent_card_even_when_already_counted() {
    let (h, runtime) = watching(false, true).await;
    let s = &h.f.state.storage;
    for id in ["ordinary", "urgent", "gone"] {
        s.insert_tray_entry("worker", id, "hands", crate::storage::QuestionKind::Approval,
            &format!("Read {id}?"), None, None, None).await.unwrap();
        sqlx::query("UPDATE session_tray SET asked_at = datetime('now', '-1 minute'), urgent_reason = CASE WHEN choice_id != 'ordinary' THEN 'live' END WHERE choice_id = ?")
            .bind(id).execute(s.pool()).await.unwrap();
        news(&h, "decision_pending", Some(id)).await;
        if id != "ordinary" {
            news(&h, "gate_urgent", Some(id)).await;
        }
    }
    s.withdraw_tray_entry("gone").await.unwrap();
    let line = h.f.state.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(line.contains("2 cards") && line.contains("Read urgent?"), "{line}");
    h.f.end().await;
}

#[tokio::test]
async fn watch_news_names_an_urgent_review_and_the_inbox_offers_no_answer_hash() {
    let (h, runtime) = watching(false, true).await;
    let core = &h.f.state;
    core.storage.insert_tray_entry("worker", "review", "hands", crate::storage::QuestionKind::Approval,
        "Proceed?", None, None, None).await.unwrap();
    sqlx::query("UPDATE session_tray SET status = 'queued', urgent_reason = 'incident' WHERE choice_id = 'review'")
        .execute(core.storage.pool()).await.unwrap();
    news(&h, "decision_pending", Some("review")).await;
    news(&h, "gate_urgent", Some("review")).await;
    let line = core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(line.contains("queued, the reviewer reads it first"), "{line}");
    for whole in [false, true] {
        let page = driver_rpc(core, json!({"action":"inbox","whole":whole})).await.unwrap();
        let result = &page["result"];
        assert_eq!(result["events"].as_array().unwrap().len(), 1);
        assert_eq!(result["events"][0]["kind"], "gate_urgent");
        assert_eq!(result["events"][0]["status"], "queued");
        let card = &result["cards"][0];
        assert_eq!(card["choice_id"], "review");
        assert_eq!(card["status"], "queued");
        assert!(card.get("sha256").is_none());
    }
    sqlx::query("UPDATE session_tray SET status = 'withdrawn' WHERE choice_id = 'review'")
        .execute(core.storage.pool()).await.unwrap();
    let page = driver_rpc(core, json!({"action":"inbox","whole":true})).await.unwrap();
    assert_eq!(page["result"]["cards"], json!([]));
    h.f.end().await;
}

#[tokio::test]
async fn watch_news_an_urgent_card_and_a_condition_share_the_line() {
    let (h, runtime) = watching(false,true).await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    s.insert_tray_entry("worker","now","hands",crate::storage::QuestionKind::Approval,"Drop it?",None,None,None).await.unwrap();
    sqlx::query("UPDATE session_tray SET urgent_reason = 'live' WHERE choice_id = 'now'").execute(s.pool()).await.unwrap();
    news(&h,"decision_pending",Some("now")).await;
    news(&h,"gate_urgent",Some("now")).await;
    let ahead = |m| (chrono::Utc::now() + chrono::Duration::minutes(m)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    driver_rpc(&h.f.state, json!({"action":"watch","request_id":"time","condition":{"kind":"time","at":ahead(5)},"deadline":ahead(15)})).await.unwrap();
    let w = s.control_watch(h.f.rows[0].id,"time").await.unwrap().unwrap();
    let event = s.end_condition_watch(w.id, "met", &crate::storage::NewControlEvent {
        session_id:crate::storage::condition_event_session("time"), kind:"condition_met".into(),
        ref_id:Some(crate::storage::condition_event_ref(w.id,w.participant_id)),source_session:Some("s1".into()),
        source_slug:Some("hands".into()), ..Default::default()
    }).await.unwrap().unwrap();
    bridge.control_event_journal_for_tests().watches().on_event(bridge,s,&event).await;
    let line = bridge.claim_lines("s1","hands",runtime,9000,HookCall::Codex("current")).await;
    assert!(line.contains("1 card") && line.contains("urgent") && line.contains("1 condition"), "{line}");
    assert!(s.control_watch_by_id(w.id).await.unwrap().is_some());
    h.f.end().await;
}

#[tokio::test]
async fn watch_news_skips_an_urgent_event_after_the_inbox_showed_its_card() {
    let (h, runtime) = watching(false, true).await;
    let s = &h.f.state.storage;
    s.insert_tray_entry("worker", "shown", "hands", crate::storage::QuestionKind::Approval, "Go?", None, None, None).await.unwrap();
    sqlx::query("UPDATE session_tray SET urgent_reason = 'live' WHERE choice_id = 'shown'").execute(s.pool()).await.unwrap();
    let page = driver_rpc(&h.f.state, json!({"action":"inbox"})).await.unwrap();
    assert_eq!(page["result"]["cards"][0]["choice_id"], "shown");
    // The open card was visible before the journal delivered either event.
    news(&h, "gate_urgent", Some("shown")).await;
    news(&h, "decision_pending", Some("shown")).await;
    news(&h, "halt_declared", None).await;
    let line = h.f.state.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(line.contains("1 halt") && !line.contains("card") && !line.contains("Go?"), "{line}");
    h.f.end().await;
}

async fn wait_for_reminder(h: &Held) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.f.state.bridge.line_waiting("s1", "hands") {
            tokio::task::yield_now().await;
        }
    }).await.expect("waiting input should eventually reach the hook");
}

#[tokio::test]
async fn a_stage_never_waits_for_the_reminders_sessions_lock() {
    let (h, _) = watching(false, false).await;
    let core = &h.f.state;
    let held = core.sessions.lock().await;
    tokio::time::timeout(Duration::from_secs(2), core.stage_user_response("s1", "later", vec![], None))
        .await.expect("the stage waited for its reminder").unwrap();
    drop(held);
    wait_for_reminder(&h).await;
    h.f.end().await;
}

#[tokio::test]
async fn a_tray_answer_never_waits_for_the_reminders_sessions_lock() {
    let (h, _) = watching(false, false).await;
    let core = &h.f.state;
    core.storage.insert_tray_entry("s1", "q", "hands", crate::storage::QuestionKind::Choice,
        "Which?", None, None, None).await.unwrap();
    let held = core.sessions.lock().await;
    tokio::time::timeout(Duration::from_secs(2), core.bridge.resolve_choice("q", "second".into()))
        .await.expect("the answer waited for its reminder").unwrap();
    drop(held);
    wait_for_reminder(&h).await;
    h.f.end().await;
}

// The controller learns only that input waits. Neither hook consumes it.
#[tokio::test]
async fn waiting_user_input_reaches_both_hooks_once_without_its_words() {
    for claude in [false, true] {
        let (h, runtime) = watching(claude, false).await;
        let core = &h.f.state;
        let call = if claude { HookCall::Claude("current") } else { HookCall::Codex("current") };
        core.stage_user_response("s1", "Private draft", vec![], None).await.unwrap();
        wait_for_reminder(&h).await;
        let claim = || core.bridge.claim_lines("s1", "hands", runtime, 9000, call);
        assert!(core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("stale")).await.is_empty());
        assert!(core.bridge.claim_lines("s1", "hands", runtime + 1, 9000, call).await.is_empty());
        assert!(core.bridge.claim_lines("s1", "hands", runtime, 1, call).await.is_empty());
        let activity = core.sessions.lock().await["s1"].activity.clone();
        activity.set_paused(true);
        assert!(claim().await.is_empty());
        activity.set_paused(false);
        let lines = futures::future::join_all((0..11).map(|_| claim())).await;
        let shown: Vec<_> = lines.iter().filter(|s| !s.is_empty()).collect();
        assert_eq!(shown.len(), 1, "{lines:?}");
        let text = shown[0];
        assert!(text.starts_with("[bot-hq] The user has a message waiting since ") &&
            text.ends_with(" UTC. Finish this step and end your turn: it lands then.") && !text.contains("Private"), "{text}");
        assert_eq!(core.staged_response("s1").await.unwrap().text, "Private draft");
        core.unstage_user_response("s1", None).await.unwrap();
        core.stage_user_response("s1", "Another", vec![], None).await.unwrap();
        wait_for_reminder(&h).await;
        assert!(claim().await.is_empty(), "same minute");
        h.f.end().await;
    }
}

#[tokio::test]
async fn waiting_user_pick_is_visible_only_to_its_asker_and_never_disclosed() {
    let (h, runtime) = watching(false, false).await;
    let core = &h.f.state;
    let args = json!({"action":"choice","choice_id":"mine"});
    core.storage.insert_tray_entry("s1", "mine", "hands", crate::storage::QuestionKind::Choice,
        "Which?", None, None, None).await.unwrap();
    let before = driver_rpc(core, args.clone()).await.unwrap();
    core.stage_user_response("s1", "", vec![("mine".into(), "Private answer".into())], None).await.unwrap();
    wait_for_reminder(&h).await;
    let mine = driver_rpc(core, args.clone()).await.unwrap();
    assert_eq!(mine["result"]["sha256"], before["result"]["sha256"]);
    assert!(mine["result"]["answer_staged"].as_str().unwrap().contains("turn"), "{mine}");
    let since = mine["result"]["answer_staged_since"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(since).is_ok());
    core.stage_user_response("s1", "also a message", vec![("mine".into(), "Private answer".into())], None).await.unwrap();
    for whole in [false, true] {
        let inbox = driver_rpc(core, json!({"action":"inbox","whole":whole,"ack":whole})).await.unwrap();
        assert_eq!(inbox["result"]["answer_staged_since"], since);
        assert!(!inbox.to_string().contains("Private answer") && !inbox.to_string().contains("mine"), "{inbox}");
        assert!(h.rpc(json!({"action":"inbox"})).await.unwrap()["result"].get("answer_staged_since").is_none());
    }
    core.stage_user_response("s1", "", vec![("mine".into(), "Private answer".into())], None).await.unwrap();
    assert!(!mine.to_string().contains("Private answer"));
    assert!(h.rpc(args.clone()).await.unwrap()["result"].get("answer_staged").is_none());
    let line = core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
    assert!(line.contains("an answer waiting since") && !line.contains("Private"), "{line}");
    core.unstage_user_response("s1", None).await.unwrap();
    assert!(driver_rpc(core, args).await.unwrap()["result"].get("answer_staged").is_none());
    assert!(driver_rpc(core, json!({"action":"inbox"})).await.unwrap()["result"].get("answer_staged_since").is_none());
    h.f.end().await;
}

#[tokio::test]
async fn waiting_user_answer_after_a_take_back_can_still_reach_the_controller() {
    let (h, runtime) = watching(false, false).await;
    let core = &h.f.state;
    let claim = || core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current"));
    core.stage_user_response("s1", "Taken back", vec![], None).await.unwrap();
    wait_for_reminder(&h).await;
    core.unstage_user_response("s1", None).await.unwrap();
    assert!(claim().await.is_empty());
    core.storage.insert_tray_entry("s1", "answer", "hands", crate::storage::QuestionKind::Choice,
        "Which?", None, None, None).await.unwrap();
    core.resolve_choice("answer", "Private answer".into(), false).await.unwrap();
    wait_for_reminder(&h).await;
    let line = claim().await;
    assert!(line.contains("an answer waiting since") && !line.contains("Private"), "{line}");
    assert!(claim().await.is_empty());
    h.f.end().await;
}

#[tokio::test]
async fn user_wait_moves_past_delivered_answers_to_newer_answers_and_stages() {
    for another in [true, false] {
        let (h, runtime) = watching(false, false).await;
        let core = &h.f.state;
        core.stage_user_response("s1", "Later message", vec![], None).await.unwrap();
        wait_for_reminder(&h).await;
        for n in 0..2 {
            let id = core.storage.post_to_channel("s1", "user", None, "text", "choice recorded", None).await.unwrap().message_id();
            core.bridge.offer_user_wait("s1", Some(id), chrono::Utc::now()).await;
            if n == 0 || !another {
                core.storage.commit_delivery(h.f.rows[0].id, &[(id, None)]).await.unwrap();
            }
        }
        let line = core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current")).await;
        let expected = if another { "an answer" } else { "a message" };
        assert!(line.contains(&format!("{expected} waiting since")), "{expected}: {line}");
        h.f.end().await;
    }
}

#[tokio::test(flavor="multi_thread", worker_threads=2)]
async fn watch_news_remembers_the_state_actually_previewed() {
    let (h, runtime) = watching(false, true).await;
    let core = &h.f.state;
    let storage = core.storage.clone();
    storage.insert_tray_entry("worker", "race", "hands", crate::storage::QuestionKind::Approval,
        "Proceed?", None, None, None).await.unwrap();
    sqlx::query("UPDATE session_tray SET status = 'queued', urgent_reason = 'incident' WHERE choice_id = 'race'")
        .execute(storage.pool()).await.unwrap();
    news(&h, "gate_urgent", Some("race")).await;
    core.bridge.at("before news preview", move || {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(async {
            sqlx::query("UPDATE session_tray SET status = 'pending' WHERE choice_id = 'race'")
                .execute(storage.pool()).await.unwrap();
        }));
    });
    let claim = || core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current"));
    let shown = claim().await;
    assert!(shown.contains("Proceed?") && !shown.contains("queued"), "{shown}");
    core.bridge.age_news_for_test("s1");
    news(&h, "gate_urgent", Some("race")).await;
    assert!(claim().await.is_empty(), "already shown as pending");
    h.f.end().await;
}

#[tokio::test]
async fn watch_news_after_a_queued_read_announces_the_answerable_gate() {
    for whole in [false, true] {
        let (h, runtime) = watching(false, true).await;
        let core = &h.f.state;
        core.storage.insert_tray_entry("worker", "promoted", "hands", crate::storage::QuestionKind::Approval,
            "Proceed?", None, None, None).await.unwrap();
        sqlx::query("UPDATE session_tray SET status = 'queued', urgent_reason = 'incident' WHERE choice_id = 'promoted'")
            .execute(core.storage.pool()).await.unwrap();
        news(&h, "gate_urgent", Some("promoted")).await;
        let page = driver_rpc(core, json!({"action":"inbox","whole":whole})).await.unwrap();
        assert_eq!(page["result"]["cards"][0]["status"], "queued");
        let claim = || core.bridge.claim_lines("s1", "hands", runtime, 9000, HookCall::Codex("current"));
        news(&h, "gate_urgent", Some("promoted")).await;
        assert!(claim().await.is_empty(), "still queued");
        sqlx::query("UPDATE session_tray SET status = 'pending' WHERE choice_id = 'promoted'")
            .execute(core.storage.pool()).await.unwrap();
        news(&h, "decision_pending", Some("promoted")).await;
        news(&h, "gate_urgent", Some("promoted")).await;
        let line = claim().await;
        assert!(line.contains("Proceed?") && !line.contains("queued"), "{line}");
        h.f.end().await;
    }
}
