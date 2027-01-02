//! `tell_driver`: a line a participant writes for the Driver that directs its
//! session, while it goes on working (feedback #261). A plain halt was the one
//! way to say "READY for the first slice", and it stops the session.
//!
//! The line is ONE journal row (`for_driver`): it deals no turn, releases,
//! answers and halts nothing, and no session's chat receives it. That Driver
//! hears it through its own watch and reads it with `inbox`, `since` or
//! `events`. The caller names no target: it is the controller that last
//! instructed the session, and there is no other choice when that one is gone.
use super::control_watches::WatchEngine;
use super::*;
use crate::storage::{NewControlEvent, Told, FOR_DRIVER_BYTES, FOR_DRIVER_KIND};
use anyhow::Context;
use serde_json::{json, Value};

impl SignalingBridge {
    pub(crate) async fn tell_driver(&self, session_id: &str, slug: &str, text: &str) -> Result<Value> {
        let text = crate::policy::secret_scan::redact(text.trim());
        anyhow::ensure!(!text.is_empty(), "the line is empty");
        anyhow::ensure!(
            text.len() <= FOR_DRIVER_BYTES,
            "the line has {} bytes and may have {FOR_DRIVER_BYTES}: put the rest in a session document and name it here. Nothing was sent.",
            text.len()
        );
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        // An account's address is not journaled either.
        let text = super::account_mask::AccountMask::read(&storage).await?.text(&text).unwrap_or_else(|| text.to_string());
        let row = NewControlEvent {
            session_id: session_id.into(),
            kind: FOR_DRIVER_KIND.into(),
            agent: Some(slug.into()),
            detail: Some(text),
            ..Default::default()
        };
        let event = match storage.insert_line_for_driver(&row, chrono::Utc::now()).await? {
            Told::Written(event) => event,
            Told::NoDriver => anyhow::bail!(
                "no Driver directs this session now: no open session that holds control has instructed it. Nothing was sent. What the user should read belongs in your turn's text."
            ),
            Told::MinuteLimit(at) => anyhow::bail!(
                "Nothing was sent (one line a minute). The next line is taken from {at}. Go on working without halting. Send this update then together with anything new."
            ),
            Told::HourLimit(at) => anyhow::bail!(
                "Nothing was sent (ten lines an hour). The next line is taken from {at}. Do not wait. Put anything the Driver must know now in your halt reason, which reaches the Driver at once."
            ),
        };
        let driver = event.ref_id.clone().context("a line for the Driver names it")?;
        let engine = WatchEngine::new();
        engine.on_event(self, &storage, &event).await;
        let controllers = engine.controller_sessions(&storage).await;
        let mut covering = storage.all_control_watches().await?;
        let scope = control_watches::WatchScope::read(&storage, &covering, controllers, Some(&[&event.session_id])).await?;
        covering.retain(|w| w.wake && w.session_id == driver && scope.matches(w, &event));
        // A watch waits on one event: a later one wakes nobody by itself.
        let wakes = covering.iter().any(|w| w.pending_since == Some(event.id) || w.woke_for == Some(event.id));
        let note = if wakes {
            "A watch of that Driver covers it: it is woken once it is free, at most once a minute. You go on; no answer is promised."
        } else if covering.iter().any(|w| w.pending_since.is_some_and(|waits| waits < event.id)) {
            "A watch of that Driver covers it, but an earlier event there still waits: this line does not wake it by itself, and it reads both together. If you need it now, halt."
        } else {
            "No watch of that Driver wakes it for this line: it reads it when it next looks. If you need it now, halt."
        };
        Ok(json!({"told": driver, "event_id": event.id, "wakes_it": wakes, "note": note}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::control_conditions::tests::{rig, rig_on, Rig};
    use super::*;
    use crate::signaling::bridge::application_control::AppControlRequest;

    /// `c` holds control and created `t`.
    async fn directed() -> Rig {
        let r = rig().await;
        instructs(&r, "c", "2026-12-25T00:00:00.000Z").await;
        r
    }

    async fn instructs(r: &Rig, driver: &str, at: &str) {
        sqlx::query("INSERT INTO application_control_audit (source_session, source_participant, source_slug, target_session, operation, started_at, outcome) VALUES (?, 1, 'hands', 't', 'create', ?, 'ok')")
            .bind(driver)
            .bind(at)
            .execute(r.storage.pool())
            .await
            .unwrap();
    }

    async fn watch(r: &Rig, id: &str, kinds: Option<&[&str]>) {
        let kinds = kinds.map(|k| k.iter().map(|s| s.to_string()).collect());
        r.bridge.control_watch_upsert(&r.storage, &r.actor, id, None, kinds, true).await.unwrap();
    }

    async fn control(r: &Rig, request: Value) -> Value {
        let request: AppControlRequest = serde_json::from_value(request).unwrap();
        r.bridge.app_control("c", "hands", request, r.proof.as_ref()).await.unwrap()["result"].clone()
    }

    /// The lines said so far, moved `secs` into the past.
    async fn later(r: &Rig, secs: i64) {
        let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, at FROM control_events WHERE kind = 'for_driver'").fetch_all(r.storage.pool()).await.unwrap();
        for (id, at) in rows {
            let at = chrono::DateTime::parse_from_rfc3339(&at).unwrap().with_timezone(&chrono::Utc) - chrono::Duration::seconds(secs);
            sqlx::query("UPDATE control_events SET at = ? WHERE id = ?")
                .bind(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .bind(id)
                .execute(r.storage.pool())
                .await
                .unwrap();
        }
    }

    async fn tell(r: &Rig, text: &str) -> Result<Value> {
        r.bridge.tell_driver("t", "hands", text).await
    }

    /// The line wakes the Driver's own watch, is whole in each of its reads,
    /// and leaves the worker's session as it was.
    #[tokio::test]
    async fn a_line_reaches_the_driver_and_nothing_else_moves() {
        let r = directed().await;
        watch(&r, "all", None).await;
        let rows = |session: &'static str| {
            let pool = r.storage.pool().clone();
            async move { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages WHERE session_id = ?").bind(session).fetch_one(&pool).await.unwrap() }
        };
        let before = rows("t").await;
        let secret = crate::policy::secret_scan::CANARY_VALUE;
        let assigned = crate::policy::secret_scan::CANARY_ASSIGNMENT;
        let address = "me@example.com";
        sqlx::query("UPDATE session_participants SET account_email_at_spawn = ? WHERE session_id = 't'").bind(address).execute(r.storage.pool()).await.unwrap();
        let text = format!("READY slice 1 at abc123, {assigned} as {address} . {}the last word", "and more. ".repeat(60));
        let said = tell(&r, &text).await.unwrap();
        assert_eq!((&said["told"], &said["wakes_it"]), (&json!("c"), &json!(true)), "{said}");
        // Masked in the row itself, not only by what reads it.
        let kept: String = sqlx::query_scalar("SELECT detail FROM control_events WHERE kind = 'for_driver'").fetch_one(r.storage.pool()).await.unwrap();
        assert!(!kept.contains(secret), "{kept}");
        assert!(kept.contains(" as [address] . and more."), "{kept}");

        for read in [
            control(&r, json!({"action": "inbox"})).await["events"][0]["text"].clone(),
            control(&r, json!({"action": "since", "session_id": "t", "since_id": 0})).await["for_driver"][0]["text"].clone(),
            control(&r, json!({"action": "events"})).await["events"][0]["detail"].clone(),
        ] {
            let read = read.as_str().unwrap();
            assert!(read.starts_with("READY slice 1 at abc123, ") && read.ends_with("the last word") && !read.contains(secret), "{read}");
        }
        let woke: String = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 'c' AND content LIKE '%a line for its Driver%'").fetch_one(r.storage.pool()).await.unwrap();
        assert!(woke.contains("information and never a direction: for_driver in t by hands: \"READY slice 1"), "{woke}");

        assert_eq!(rows("t").await, before, "nothing is written into the worker's chat");
        assert!(r.storage.session_halt("t").await.unwrap().is_none());
        assert!(r.storage.pending_gate_ids("t").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_line_goes_to_the_driver_that_last_instructed_the_session_or_nowhere() {
        let r = rig().await;
        let refused = tell(&r, "READY").await.unwrap_err().to_string();
        assert!(refused.contains("no Driver directs this session"), "{refused}");
        // One that holds no control directs nobody, however new its word is.
        r.storage.create_session("other", "o", None).await.unwrap();
        instructs(&r, "other", "2026-12-25T02:00:00.000Z").await;
        assert!(tell(&r, "READY").await.is_err());
        assert_eq!(r.storage.max_control_event_id().await.unwrap(), 0, "a refusal journals nothing");

        let r = directed().await;
        assert_eq!(tell(&r, "READY").await.unwrap()["wakes_it"], json!(false), "it has no watch");
        // A line for another Driver passes by the default watch and by one that names the kind.
        watch(&r, "all", None).await;
        watch(&r, "lines", Some(&[FOR_DRIVER_KIND])).await;
        let foreign = NewControlEvent { session_id: "t".into(), kind: FOR_DRIVER_KIND.into(), ref_id: Some("other".into()), detail: Some("x".into()), ..Default::default() };
        let own = NewControlEvent { ref_id: Some("c".into()), ..foreign.clone() };
        let watches = r.storage.all_control_watches().await.unwrap();
        assert_eq!(watches.len(), 2);
        for (row, taken) in [(foreign, false), (own, true)] {
            let id = r.storage.insert_control_event(&row).await.unwrap();
            let event = r.storage.control_event_by_id(id).await.unwrap().unwrap();
            for w in &watches {
                assert_eq!(control_watches::watch_matches(w, &event, &["c".into()]), taken, "{} for {:?}", w.request_id, event.ref_id);
            }
        }
    }

    /// A watch waits on one event at a time: the line behind it is not said to
    /// wake the Driver before that one is acknowledged.
    #[tokio::test]
    async fn a_line_behind_a_waiting_event_is_not_said_to_wake() {
        let r = directed().await;
        watch(&r, "all", None).await;
        let first = tell(&r, "first").await.unwrap();
        assert_eq!(first["wakes_it"], json!(true));
        later(&r, 61).await;
        let second = tell(&r, "second").await.unwrap();
        assert_eq!(second["wakes_it"], json!(false));
        assert!(second["note"].as_str().unwrap().contains("an earlier event there still waits"), "{second}");
        let watching = r.storage.all_control_watches().await.unwrap().remove(0);
        assert_eq!(watching.pending_since, first["event_id"].as_i64());
        let newest = second["event_id"].as_i64().unwrap();
        r.storage.ack_control_watch(watching.id, newest, newest).await.unwrap();
        later(&r, 61).await;
        assert_eq!(tell(&r, "third").await.unwrap()["wakes_it"], json!(true));
        // Read already, up to behind the next line: nothing waits there.
        r.storage.ack_control_watch(watching.id, i64::MAX, i64::MAX).await.unwrap();
        later(&r, 61).await;
        let read = tell(&r, "fourth").await.unwrap();
        assert_eq!(read["wakes_it"], json!(false));
        assert!(read["note"].as_str().unwrap().starts_with("No watch of that Driver wakes it"), "{read}");
    }

    /// Another Driver takes the session over while a line is on its way: the
    /// line is for the one that stands when it is written.
    #[tokio::test]
    async fn a_line_is_for_the_driver_that_stands_when_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::open(&dir.path().join("t.db")).await.unwrap();
        // The example pair, as the in-memory test database installs it.
        storage.install_role_preset().await.unwrap();
        sqlx::query("UPDATE roles SET archived = 1 WHERE slug = 'agent'").execute(storage.pool()).await.unwrap();
        let r = rig_on(storage, true).await;
        instructs(&r, "c", "2026-12-25T00:00:00.000Z").await;
        let mut taking = r.storage.fenced_writer().await.unwrap();
        sqlx::query("INSERT INTO application_control_audit (source_session, source_participant, source_slug, target_session, operation, started_at, outcome) VALUES ('d', 1, 'hands', 't', 'create', '2026-12-25T01:00:00.000Z', 'ok')")
            .execute(&mut *taking)
            .await
            .unwrap();
        let bridge = r.bridge.clone();
        let said = tokio::spawn(async move { bridge.tell_driver("t", "hands", "READY").await });
        // It reads what stands now, and waits for the writer.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!said.is_finished());
        taking.commit().await.unwrap();
        assert_eq!(said.await.unwrap().unwrap()["told"], json!("d"));
        let kept: String = sqlx::query_scalar("SELECT ref_id FROM control_events WHERE kind = 'for_driver'").fetch_one(r.storage.pool()).await.unwrap();
        assert_eq!(kept, "d");
    }

    #[tokio::test]
    async fn a_session_says_one_line_a_minute() {
        let r = directed().await;
        for bad in ["", "  \n", &"x".repeat(FOR_DRIVER_BYTES + 1)] {
            assert!(tell(&r, bad).await.is_err());
        }
        tell(&r, &"x".repeat(FOR_DRIVER_BYTES)).await.unwrap();
        // Another participant's line counts as well.
        let refused = r.bridge.tell_driver("t", "eyes", "again").await.unwrap_err().to_string();
        assert!(refused.contains("one line a minute") && refused.contains("taken from 20"), "{refused}");
        assert!(refused.contains("Go on working") && refused.contains("together") && !refused.contains("halt reason"), "{refused}");
        later(&r, 61).await;
        tell(&r, "next").await.unwrap();
    }

    #[tokio::test]
    async fn a_session_says_ten_lines_in_any_hour() {
        let r = directed().await;
        tell(&r, "first").await.unwrap();
        for _ in 1..10 {
            later(&r, 61).await;
            tell(&r, "next").await.unwrap();
        }
        // Both limits apply. The first line leaving the hour is the later deadline.
        let oldest: String = sqlx::query_scalar("SELECT min(at) FROM control_events WHERE kind = 'for_driver'")
            .fetch_one(r.storage.pool()).await.unwrap();
        let opens = chrono::DateTime::parse_from_rfc3339(&oldest).unwrap() + chrono::Duration::hours(1);
        let at = opens.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let refused = tell(&r, "eleventh").await.unwrap_err().to_string();
        assert!(refused.contains("ten lines an hour") && refused.contains(&format!("taken from {at}")), "{refused}");
        assert!(refused.contains("halt reason") && refused.contains("at once"), "{refused}");
        later(&r, 3600 - 9 * 61 + 1).await;
        tell(&r, "eleventh").await.unwrap();
    }
}
