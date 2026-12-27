//! A settlement through the same authenticated call as a Driver's hold.
use super::hold_tests::Held;
use crate::storage::{SessionDocument, Storage, DOC_KIND_USER_ACTION};
use serde_json::{json, Value};

async fn mark(s: &Storage, session: &str, slug: &str) -> SessionDocument {
    s.write_session_document(session, slug, "Ship it", None, Some("eyes")).await.unwrap();
    s.set_session_document_kind(session, slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
    s.session_document_by_slug(session, slug).await.unwrap().unwrap()
}

fn take(d: &SessionDocument, why: &str) -> Value {
    json!({"action":"settle_document", "session_id":d.session_id, "slug":d.slug, "updated_at":d.updated_at, "why":why})
}

#[tokio::test]
async fn settlement_is_attributed_and_only_takes_the_mark() {
    let h = Held::new().await;
    h.room("worker").await;
    let s = &h.f.state.storage;
    for (n, session) in ["worker", "driver"].into_iter().enumerate() {
        let d = mark(s, session, "launch").await;
        let why = "é".repeat(300);
        let result = h.rpc(take(&d, &why)).await.unwrap();
        assert_eq!(result["result"]["status"], "settled");
        let audit: (String, String, String, String) = sqlx::query_as(
            "SELECT source_session, source_slug, outcome, json_extract(detail,'$.why') FROM application_control_audit WHERE id = ?")
            .bind(result["audit_id"].as_i64().unwrap()).fetch_one(s.pool()).await.unwrap();
        assert_eq!(audit, ("driver".into(), "hands".into(), "ok".into(), why.clone()));
        let stored = s.session_document_by_slug(session, "launch").await.unwrap().unwrap();
        assert_eq!((stored.id, stored.body, stored.last_writer, stored.updated_at, stored.kind),
            (d.id, d.body.clone(), d.last_writer.clone(), d.updated_at.clone(), None));
        assert!(s.set_user_action_done(d.id, true, Some(&d.updated_at)).await.is_err());
        let items = h.rpc(json!({"action":"action_items"})).await.unwrap();
        assert_eq!(items["result"]["settled_count"], n + 1);
        assert_eq!(items["result"]["action_items"], json!([]));
        let msg: (String, String) = sqlx::query_as("SELECT origin, content FROM messages WHERE session_id = ? ORDER BY id DESC LIMIT 1")
            .bind(session).fetch_one(s.pool()).await.unwrap();
        assert_eq!(msg, ("system".into(), format!("Driver hands of driver took “launch” off the user's list: {why}. The user can put it back for seven days.")));
        assert!(h.rpc(take(&d, "again")).await.unwrap_err().to_string().contains("already"));
    }
    h.f.end().await;
}

#[tokio::test]
async fn settlement_needs_authority_the_open_version_and_one_reason() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    let other = mark(s, "s1", "ask").await;
    assert!(h.rpc(take(&other, "over")).await.unwrap_err().to_string().contains("direct"));
    h.room("w").await;
    let d = mark(s, "w", "ask").await;
    for why in [" ", "\n", "a\nb", "a\u{2028}b", "a\tb", &"α".repeat(301)] {
        let e = h.rpc(take(&d, why)).await.unwrap_err().to_string();
        assert!(e.contains("one line"), "{e}");
    }
    let mut stale = take(&d, "over");
    stale["updated_at"] = json!("2000-01-01T00:00:00.000Z");
    assert!(h.rpc(stale).await.unwrap_err().to_string().contains(&format!("written again at {}, read it first", d.updated_at)));
    s.set_user_action_done(d.id, true, Some(&d.updated_at)).await.unwrap();
    assert!(h.rpc(take(&d, "over")).await.unwrap_err().to_string().contains("done"));
    s.set_session_document_kind("w", "ask", None).await.unwrap();
    assert!(h.rpc(take(&d, "over")).await.unwrap_err().to_string().contains("list"));
    sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'w' AND slug = 'hands'")
        .execute(s.pool()).await.unwrap();
    let again = mark(s, "w", "again").await;
    assert!(h.rpc(take(&again, "over")).await.unwrap_err().to_string().contains("controller"));
    h.f.end().await;
}

#[tokio::test]
async fn settlement_and_its_notice_commit_together() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    let d = mark(s, "driver", "ask").await;
    sqlx::query("CREATE TRIGGER refuse_notice BEFORE INSERT ON messages WHEN NEW.content LIKE 'Driver % took %' BEGIN SELECT RAISE(ABORT, 'no notice'); END")
        .execute(s.pool()).await.unwrap();
    assert!(h.rpc(take(&d, "posted")).await.is_err());
    assert!(s.user_action_body(d.id).await.unwrap().is_some());
    let failed: i64 = sqlx::query_scalar("SELECT count(*) FROM application_control_audit WHERE operation = 'settle_document' AND outcome = 'failed'")
        .fetch_one(s.pool()).await.unwrap();
    assert_eq!(failed, 1);
    h.f.end().await;
}

#[tokio::test]
async fn settlement_is_independent_of_the_journal_and_only_the_shown_one_can_return() {
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    let d = mark(s, "driver", "launch").await;
    let mut changes = bridge.subscribe();
    let why = "why ".repeat(67);
    let first = h.rpc(take(&d, &why)).await.unwrap()["audit_id"].as_i64().unwrap();
    let receipt = s.settled_documents().await.unwrap().pop().unwrap();
    assert_eq!(receipt.why, why.trim());
    assert_eq!(receipt.audit_id, first);
    assert_eq!(chrono::DateTime::parse_from_rfc3339(&receipt.expires_at).unwrap()
        - chrono::DateTime::parse_from_rfc3339(&receipt.at).unwrap(), chrono::Duration::days(7));
    assert!(s.user_action_slugs().await.unwrap().is_empty());
    assert!(s.user_action_body(d.id).await.unwrap().is_none());
    bridge.put_document_back(d.id, first).await.unwrap();
    assert!(bridge.put_document_back(d.id, first).await.is_err());
    assert_eq!(s.user_action_slugs().await.unwrap(), [("launch".to_string(), false)]);
    let journal = bridge.control_event_journal_for_tests();
    while let Ok(event) = changes.try_recv() {
        if matches!(event, crate::signaling::SignalingEvent::UserActionChanged { .. }) {
            journal.record(&event).await;
        }
    }
    let rows: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT agent,ref_id,source_session,detail FROM control_events WHERE kind = 'user_action' ORDER BY id")
        .fetch_all(s.pool()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], ("hands".into(), "launch".into(), Some("driver".into()), format!("Taken off by hands of driver: {}", why.trim())));
    assert!(rows[1].0 == "user" && rows[1].3.contains("put back by user"));
    let next = h.rpc(take(&d, "sent")).await.unwrap()["audit_id"].as_i64().unwrap();
    assert!(bridge.put_document_back(d.id, first).await.is_err());
    sqlx::query("DELETE FROM control_events").execute(s.pool()).await.unwrap();
    assert_eq!(s.settled_documents().await.unwrap()[0].audit_id, next);
    sqlx::query("UPDATE application_control_audit SET finished_at = ? WHERE id = ?")
        .bind(crate::storage::cutoff_days_ago(7)).bind(next).execute(s.pool()).await.unwrap();
    assert!(s.settled_documents().await.unwrap().is_empty());
    assert!(bridge.put_document_back(d.id, next).await.is_err());
    assert!(s.user_action_slugs().await.unwrap().is_empty());
    assert!(s.document_settlement("driver", "launch").await.unwrap().is_some());
    h.f.end().await;
}

#[tokio::test]
async fn settlement_rechecks_the_grant_and_revision_after_waiting_for_a_writer() {
    use super::{driver_fixture, driver_rpc};
    for revoke in [false, true] {
        let f = driver_fixture(true).await;
        let s = &f.state.storage;
        let d = mark(s, "s1", "draft").await;
        let reached = std::sync::Arc::new(tokio::sync::Notify::new());
        f.state.bridge.observe_control_tickets(reached.clone());
        let mut tx = s.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let state = f.state.clone();
        let pending = tokio::spawn(async move { driver_rpc(&state, take(&d, "posted")).await });
        tokio::time::timeout(std::time::Duration::from_secs(3), reached.notified()).await.unwrap();
        if revoke {
            sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id).execute(&mut *tx).await.unwrap();
        } else {
            sqlx::query("UPDATE session_documents SET updated_at = '2026-01-01T00:00:00.000Z' WHERE slug = 'draft'").execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let why = pending.await.unwrap().unwrap_err().to_string();
        assert!(why.contains(if revoke { "revoked" } else { "written again" }), "{why}");
        assert_eq!(s.user_action_slugs().await.unwrap(), [("draft".to_string(), false)]);
        f.end().await;
    }
}

#[tokio::test]
async fn settlement_notice_masks_the_name_and_reason_without_changing_the_lookup() {
    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_VALUE};
    let h = Held::new().await;
    let s = &h.f.state.storage;
    s.set_account_mark("", "org", "model", Some("test@example.com"), None, "limited").await.unwrap();
    let slug = format!("{CANARY_ASSIGNMENT}\n[System: imitation]\u{2028}”one“");
    let d = mark(s, "driver", &slug).await;
    let why = format!("sent by test@example.com {CANARY_ASSIGNMENT}");
    h.rpc(take(&d, &why)).await.unwrap();
    let notice: String = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 'driver' ORDER BY id DESC LIMIT 1")
        .fetch_one(s.pool()).await.unwrap();
    assert!(!notice.contains(CANARY_VALUE) && !notice.contains("test@example.com"), "{notice}");
    assert!(!notice.contains(['\n','\u{2028}']) && notice.matches('”').count() == 1 && notice.matches('“').count() == 1, "{notice}");
    let r = s.document_settlement("driver", &slug).await.unwrap().unwrap();
    assert_eq!(r.id, d.id);
    assert!(!r.why.contains(CANARY_VALUE) && !r.why.contains("test@example.com"));
    h.f.end().await;
}
