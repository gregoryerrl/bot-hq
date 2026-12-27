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
