//! What a restart's dry run says of the work its stop would cut and of the
//! caller's messages nobody has read, through the real tool call.
use super::hold_tests::Held;
use super::*;
use crate::core::activity::BackgroundWork;
use serde_json::{json, Value};

impl Held {
    /// `quiet_now` as the dry run answers it to the driver.
    async fn quiet_now(&self) -> Value {
        let opts = json!({"action": "restart", "commit": "a".repeat(40), "branch": "candidate", "review": "fixture", "dry_run": true});
        self.rpc(opts).await.unwrap()["result"]["quiet_now"].clone()
    }

    async fn seat(&self, session: &str, slug: &str) -> i64 {
        let all = self.f.state.storage.participants_for_session(session).await.unwrap();
        all.iter().find(|p| p.slug == slug).unwrap().id
    }

    async fn sent(&self, session: &str, request: &str, text: &str) -> i64 {
        let sent = self.rpc(json!({"action": "send", "session_id": session, "request_id": request, "text": text})).await.unwrap();
        sent["result"]["message_id"].as_i64().unwrap()
    }

    async fn dealt(&self, session: &str, slug: &str, message: i64) {
        let seat = self.seat(session, slug).await;
        self.f.state.storage.commit_delivery(seat, &[(message, None)]).await.unwrap();
    }

    async fn sql(&self, sql: &str) {
        sqlx::query(sql).execute(self.f.state.storage.pool()).await.unwrap();
    }
}

fn ids(quiet: &Value) -> Vec<&str> {
    quiet["undelivered"]["newest"].as_array().unwrap().iter().map(|u| u["request_id"].as_str().unwrap()).collect()
}

/// A message is unread until every participant it CALLS has been dealt it;
/// what else shares its table, and sessions no message can reach, are left
/// out. Each entry says what the message waits behind.
#[tokio::test]
async fn the_dry_run_names_messages_nobody_they_call_has_read() {
    let h = Held::new().await;
    for room in ["w", "gone"] {
        h.room(room).await;
    }
    let quiet = h.quiet_now().await;
    assert_eq!(ids(&quiet), ["gone-brief", "w-brief"], "newest first: {quiet}");
    assert_eq!((quiet["undelivered"]["total"].as_i64(), quiet["undelivered"]["of_other_controllers"].as_i64()), (Some(2), Some(0)));
    let entry = &quiet["undelivered"]["newest"][1];
    assert_eq!((entry["session"].as_str(), entry["resume_needed"].as_bool()), (Some("w"), Some(true)), "{entry}");
    assert_eq!((&entry["waits_behind"], entry["start_needed"].as_bool()), (&json!(["no runtime: the session is dormant"]), Some(true)));

    // A closed session is never dealt anything.
    h.sql("UPDATE sessions SET closed_at = '2026-12-01T00:00:00Z' WHERE id = 'gone'").await;
    // A message to @eyes is not read by hands having had it, and the brief
    // names nobody, so it calls the first active participant: hands.
    let named = h.sent("w", "for-eyes", "@eyes please read the plan").await;
    h.dealt("w", "hands", named).await;
    assert_eq!(ids(&h.quiet_now().await), ["for-eyes", "w-brief"]);
    h.dealt("w", "eyes", named).await;
    assert_eq!(ids(&h.quiet_now().await), ["w-brief"]);

    // bot-hq's own rows share the table, and an old message may have lost its
    // receipt: neither is listed. Another controller's is a number.
    for (request, source, age) in [("watch:3:41", "source_participant", "0"), ("old-one", "source_participant", "8"), ("theirs", "source_participant + 1000", "0")] {
        let id = h.f.state.storage.post_to_channel("w", "system", None, "text", request, None).await.unwrap().message_id();
        h.sql(&format!("UPDATE messages SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{age} days') WHERE id = {id}")).await;
        h.sql(&format!(
            "INSERT INTO delegated_messages SELECT source_session, {source}, '{request}', target_session, 'x', {id} FROM delegated_messages WHERE request_id = 'w-brief'"
        ))
        .await;
    }
    let quiet = h.quiet_now().await;
    assert_eq!(ids(&quiet), ["w-brief"]);
    assert_eq!(quiet["undelivered"]["of_other_controllers"], 1, "{quiet}");

    h.f.end().await;
}

/// Whom a restart waits for is whom the send called then: neither one who
/// joined later or was renamed into the message, nor nobody when that one left.
#[tokio::test]
async fn a_message_is_waited_for_from_those_it_called() {
    let h = Held::new().await;
    h.room("w").await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    let actor = bridge.controller_authority("driver", "hands").await.unwrap();
    let state = async |id: &str| {
        let awaited = bridge.awaited_sends(s, &actor, &[id.to_string()]).await.unwrap();
        let opts = json!({"action": "restart", "commit": "a".repeat(40), "branch": "candidate", "review": "fixture", "dry_run": true, "after_delivered": [id]});
        let shown = h.rpc(opts).await.unwrap()["result"]["quiet_now"].clone();
        let line = bridge.restart_wait_line(s, &actor, &bridge.restart_quiet(s).await.unwrap(), Some(&awaited)).await;
        (shown["after_delivered"][0]["state"].as_str().unwrap().to_string(), awaited[0].unread(), line, shown["after_delivered_note"].to_string())
    };
    let (hands, eyes) = (h.seat("w", "hands").await, h.seat("w", "eyes").await);
    let brief = h.sent("w", "to-hands", "read the plan").await;
    let audit = s.called_by_send("driver", actor.participant_id, "w", brief).await.unwrap();
    assert_eq!(audit, Some(vec![hands]));
    let both = h.sent("w", "to-both", "@hands and @eyes, stop here").await;
    assert_eq!(s.called_by_send("driver", actor.participant_id, "w", both).await.unwrap(), Some(vec![hands, eyes]));
    // Eyes has read the brief and hands has not; then hands leaves. Today the
    // words would call eyes, who has it.
    s.commit_delivery(eyes, &[(brief, None)]).await.unwrap();
    s.commit_delivery(hands, &[(both, None)]).await.unwrap();
    assert_eq!(state("to-hands").await.0, "unread");
    h.sql(&format!("UPDATE session_participants SET enabled = 0 WHERE id = {hands}")).await;
    let (now, waits, line, note) = state("to-hands").await;
    assert_eq!((now.as_str(), waits), ("no_reader", true), "{line}");
    let status = h.rpc(json!({"action":"message_status","session_id":"w","message_id":brief})).await.unwrap();
    assert_eq!(status["result"]["state"], "no_reader");
    assert!(status["result"].get("start_needed").is_none());
    assert!(line.contains("your message to-hands, which nobody it called in w can read any more"), "{line}");
    assert!(note.contains("under a new request_id"), "{note}");
    assert!(!ids(&h.quiet_now().await).contains(&"to-hands"), "no start and no resume brings it to anyone");
    // Hands had this one before it left, so only eyes is waited for.
    assert_eq!(state("to-both").await.0, "unread");
    s.commit_delivery(eyes, &[(both, None)]).await.unwrap();
    assert_eq!((state("to-both").await.0.as_str(), state("to-both").await.1), ("delivered", false));

    // A repeat calls whom the first call did, and writes no list of its own.
    let again = h.sent("w", "to-hands", "read the plan").await;
    assert_eq!(again, brief);
    let lists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM application_control_audit WHERE CASE WHEN json_valid(detail) THEN json_extract(detail, '$.message_id') END = ?").bind(brief).fetch_one(s.pool()).await.unwrap();
    assert_eq!(lists, 1);

    // Nobody to call is written down too, and is not "read".
    h.sql(&format!("UPDATE session_participants SET enabled = 0 WHERE id = {eyes}")).await;
    let none = h.sent("w", "to-nobody", "is anyone there").await;
    assert_eq!(s.called_by_send("driver", actor.participant_id, "w", none).await.unwrap(), Some(vec![]));
    h.sql(&format!("UPDATE session_participants SET enabled = 1 WHERE id IN ({hands}, {eyes})")).await;
    assert_eq!(state("to-nobody").await.0, "no_reader", "nobody was called then");
    // A send of an earlier build wrote no list: its words, and today's roster.
    h.sql("UPDATE application_control_audit SET detail = NULL WHERE operation = 'send'").await;
    assert_eq!(state("to-nobody").await.0, "unread");
    h.sql(&format!("UPDATE session_participants SET enabled = 0 WHERE id IN ({hands}, {eyes})")).await;
    assert_eq!(state("to-nobody").await.0, "no_reader", "an empty roster read nothing");
    h.f.end().await;
}

/// What an unread message waits behind is listed whole, says whose Pause or
/// halt it is, and names the start and the resume it needs.
#[tokio::test]
async fn an_unread_message_names_everything_it_waits_behind() {
    use crate::storage::{PausedBy, QuestionKind};
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    h.room("w").await;
    // (behind, start needed, resume needed)
    let behind = || async {
        let entry = h.quiet_now().await["undelivered"]["newest"][0].clone();
        let status = h.rpc(json!({"action":"message_status","session_id":"w","message_id":entry["message_id"]})).await.unwrap();
        assert_eq!(status["result"]["state"], "unread");
        for field in ["waits_behind", "start_needed", "resume_needed"] {
            assert_eq!(status["result"][field], entry[field], "{field}: {status}");
        }
        let on: Vec<String> = serde_json::from_value(entry["waits_behind"].clone()).unwrap();
        (on, entry["start_needed"].as_bool().unwrap(), entry["resume_needed"].as_bool().unwrap())
    };
    let is = |on: &[&str], start: bool, resume: bool| (on.iter().map(|s| s.to_string()).collect::<Vec<_>>(), start, resume);
    let dormant = "no runtime: the session is dormant";

    // Dormant: a halt's countdown wakes only a session that runs, and a
    // stored Pause refuses a start, so its resume is what starts it.
    s.declare_session_halt("w", "hands", "waiting for CI").await.unwrap();
    assert_eq!(behind().await, is(&["a halt declared by hands", dormant], true, true));
    h.sql("UPDATE sessions SET halt_wake_at = '2026-12-24T09:00:00Z' WHERE id = 'w'").await;
    let timed = "a halt declared by hands until 2026-12-24T09:00:00Z";
    assert_eq!(behind().await, is(&[timed, dormant], true, false));
    s.record_pause("w", &PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    assert_eq!(behind().await, is(&["the user's Pause", timed, dormant], false, true));
    s.clear_pause("w").await.unwrap();
    s.record_pause("w", &PausedBy::Controller { session: "driver".into(), slug: "hands".into() }, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    assert_eq!(behind().await.0[0], "the Pause of hands of driver");
    s.clear_pause("w").await.unwrap();

    // Running: an approval and a meeting hold a message as well, and neither
    // a start nor a resume lifts them.
    let awaiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runtime = crate::core::ActivityTracker::new("w", awaiting, bridge.clone(), vec!["hands".into(), "eyes".into()]);
    bridge.register_session_activity("w".into(), Arc::downgrade(&runtime)).await;
    assert_eq!(behind().await, is(&[timed], false, false));
    s.clear_session_halt("w").await.unwrap();
    assert_eq!(behind().await, is(&[], false, false), "only the next turn");
    let options = ["Approve".to_string(), "Reject".to_string()];
    s.insert_tray_entry("w", "gate-w", "hands", QuestionKind::Approval, "Run it?", Some(&options), None, Some("gh pr view")).await.unwrap();
    runtime.set_work_hold(true);
    assert_eq!(behind().await, is(&["an approval not answered yet", "a meeting"], false, false));
    h.f.end().await;
}

/// A command that outlives its turn is named and does not hold the restart
/// back; one nobody can count says so instead of zero.
#[tokio::test]
async fn the_dry_run_names_background_commands_without_waiting_for_them() {
    let h = Held::new().await;
    let activity = h.f.state.sessions.lock().await["s1"].activity.clone();
    let quiet = h.quiet_now().await;
    assert_eq!((quiet["ready"].as_bool(), &quiet["would_cut"]), (Some(true), &json!([])), "{quiet}");
    activity.set_background("hands", Some(BackgroundWork::Reported(2)));
    activity.set_background("eyes", Some(BackgroundWork::Reported(0)));
    let quiet = h.quiet_now().await;
    assert_eq!(quiet["would_cut"], json!([{"session": "s1", "participant": "hands", "background_commands": 2}]));
    assert_eq!((quiet["ready"].as_bool(), &quiet["waiting_on"]), (Some(true), &json!([])), "named, not waited for: {quiet}");
    // Codex's driver is gone: its commands went with it.
    activity.set_background("hands", Some(BackgroundWork::Codex(std::sync::Weak::new())));
    assert_eq!(h.quiet_now().await["would_cut"], json!([]));
    h.f.end().await;
}

/// The same in the restart's record, in one step that is never cut mid-word.
#[tokio::test]
async fn the_record_says_what_the_restart_waits_on_and_cuts() {
    let h = Held::new().await;
    let bridge = &h.f.state.bridge;
    let actor = bridge.controller_authority("driver", "hands").await.unwrap();
    let line = || async {
        let quiet = bridge.restart_quiet(&h.f.state.storage).await.unwrap();
        bridge.restart_wait_line(&h.f.state.storage, &actor, &quiet, Some(&[])).await
    };
    assert_eq!(line().await, "quiet");
    let activity = h.f.state.sessions.lock().await["s1"].activity.clone();
    activity.set_background("hands", Some(BackgroundWork::Reported(1)));
    h.room("w").await;
    assert_eq!(
        line().await,
        "quiet; the stop will try to end what hands of s1 runs in the background (1); \
         your message w-brief to w is unread, behind no runtime: the session is dormant (it needs a start, then a resume)"
    );
    activity.set_busy_slug("hands", true);
    assert!(line().await.starts_with("waits on s1: a participant is working; the stop will try to end"));
    for n in 0..30 {
        h.sent("w", &format!("another-message-{n}"), "read this").await;
    }
    let long = line().await;
    assert!(long.chars().count() <= 1024 && long.ends_with(" more"), "{long}");
    h.f.end().await;
}

/// `after_delivered`: a real restart waits for the messages it names; the dry
/// run says how they stand and refuses nothing the restart would accept.
#[tokio::test]
async fn a_restart_waits_for_the_messages_it_names() {
    use crate::signaling::QuietWait;
    let h = Held::new().await;
    h.room("w").await;
    h.room("gone").await;
    let dry = |ids: Value| json!({"action": "restart", "commit": "a".repeat(40), "branch": "candidate", "review": "fixture", "dry_run": true, "after_delivered": ids});
    let without = h.rpc(dry(json!([]))).await.unwrap()["result"].clone();
    let with = h.rpc(dry(json!(["w-brief"]))).await.unwrap()["result"].clone();
    assert_eq!((&with["status"], &with["checks"]), (&without["status"], &without["checks"]), "an unread message is no refusal");
    assert!(without["quiet_now"].get("after_delivered").is_none());
    let entry = &with["quiet_now"]["after_delivered"][0];
    assert_eq!((entry["state"].as_str(), entry["resume_needed"].as_bool()), (Some("unread"), Some(true)), "{with}");
    assert!(with["quiet_now"]["after_delivered_note"].as_str().unwrap().contains("max_wait_secs"));

    // Not the caller's, or not a message: refused, dry run or not.
    let s = &h.f.state.storage;
    h.sql("INSERT INTO delegated_messages SELECT source_session, source_participant + 1000, 'theirs', target_session, 'x', message_id FROM delegated_messages WHERE request_id = 'w-brief'").await;
    h.sql("INSERT INTO delegated_messages SELECT source_session, source_participant, 'watch:1:2', target_session, 'x', message_id FROM delegated_messages WHERE request_id = 'w-brief'").await;
    for id in ["nothing", "theirs", "watch:1:2"] {
        let refused = h.rpc(dry(json!([id]))).await.unwrap_err().to_string();
        assert!(refused.contains("is not the request_id of a message you sent"), "{refused}");
    }

    // The wait itself: quiet all along, but the notice is unread.
    let bridge = &h.f.state.bridge;
    let actor = bridge.controller_authority("driver", "hands").await.unwrap();
    let record = super::restart_runtime_tests::restart_wake_record(&h.f, h.f.rows[0].id).await;
    let after = ["w-brief".to_string(), "gone-brief".to_string()];
    let mut wait = QuietWait::default();
    h.sql("UPDATE sessions SET closed_at = '2026-12-01T00:00:00Z' WHERE id = 'gone'").await;
    // A line the record could not take is not said yet: the next look, below,
    // writes it.
    let lock = crate::restart::record::hold_state_lock(&record);
    assert!(!wait.look(bridge, s, &actor, &after, &record).await.unwrap());
    drop(lock);
    for _ in 0..3 {
        assert!(!wait.look(bridge, s, &actor, &after, &record).await.unwrap());
    }
    let waiting = || {
        let steps = record.milestones().unwrap();
        steps.into_iter().filter(|s| s.step == "waiting-for-quiet").collect::<Vec<_>>()
    };
    let steps = waiting();
    assert_eq!(steps.len(), 1, "one line, not one per look: {steps:?}");
    for said in ["waits for your message w-brief to be read in w", "it needs a start, then a resume", "gone was closed before your message gone-brief was read"] {
        assert!(steps[0].detail.contains(said), "{steps:?}");
    }
    assert!(wait.line_now(bridge, s, &actor, &after).await.contains("w-brief"), "giving up names it");
    let brief: i64 = sqlx::query_scalar("SELECT message_id FROM delegated_messages WHERE request_id = 'w-brief'").fetch_one(s.pool()).await.unwrap();
    h.dealt("w", "hands", brief).await;
    assert!(!wait.look(bridge, s, &actor, &after, &record).await.unwrap(), "two looks in a row");
    assert!(wait.look(bridge, s, &actor, &after, &record).await.unwrap());
    let steps = waiting();
    assert!(steps.len() == 2 && !steps[1].detail.contains("w-brief"), "recorded before the handover: {steps:?}");
    // With nothing named, quiet alone decides; an unknown id is never "read".
    let mut wait = QuietWait::default();
    assert!(!wait.look(bridge, s, &actor, &[], &record).await.unwrap() && wait.look(bridge, s, &actor, &[], &record).await.unwrap());
    let mut wait = QuietWait::default();
    for _ in 0..3 {
        assert!(!wait.look(bridge, s, &actor, &["nothing".to_string()], &record).await.unwrap());
    }
    h.f.end().await;
}

/// Receipts are swept after ninety days, so an older message is refused at the
/// request, the dry run's too; one that grows old during the wait is not.
#[tokio::test]
async fn a_restart_is_not_asked_to_wait_for_a_message_without_receipts() {
    use crate::signaling::QuietWait;
    let h = Held::new().await;
    h.room("w").await;
    let s = &h.f.state.storage;
    let ask = async |id: &str| {
        h.rpc(json!({"action": "restart", "commit": "a".repeat(40), "branch": "candidate", "review": "fixture", "dry_run": true, "after_delivered": [id]})).await
    };
    let age = async |days: u32| {
        h.sql(&format!("UPDATE messages SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{days} days') \
            WHERE id = (SELECT message_id FROM delegated_messages WHERE request_id = 'w-brief')")).await;
    };
    age(88).await;
    assert_eq!(ask("w-brief").await.unwrap()["result"]["quiet_now"]["after_delivered"][0]["state"], "unread");
    age(90).await;
    let id: i64 = sqlx::query_scalar("SELECT message_id FROM delegated_messages WHERE request_id = 'w-brief'")
        .fetch_one(s.pool()).await.unwrap();
    let status = h.rpc(json!({"action":"message_status","session_id":"w","message_id":id})).await.unwrap();
    assert_eq!(status["result"]["state"], "unknown");
    let refused = ask("w-brief").await.unwrap_err().to_string();
    assert!(refused.contains("whether `w-brief` was read is not known any more"), "{refused}");
    // The wait that began before goes on as it was.
    let bridge = &h.f.state.bridge;
    let actor = bridge.controller_authority("driver", "hands").await.unwrap();
    let record = super::restart_runtime_tests::restart_wake_record(&h.f, h.f.rows[0].id).await;
    let mut wait = QuietWait::default();
    for _ in 0..3 {
        assert!(!wait.look(bridge, s, &actor, &["w-brief".to_string()], &record).await.unwrap());
    }
    // The message itself goes: nothing says that it was read, so the wait goes
    // on, until its receipts do.
    let message: i64 = sqlx::query_scalar("SELECT message_id FROM delegated_messages WHERE request_id = 'w-brief'").fetch_one(s.pool()).await.unwrap();
    h.sql(&format!("DELETE FROM messages WHERE id = {message}")).await;
    assert!(ask("w-brief").await.is_err());
    let state = async || bridge.awaited_sends(s, &actor, &["w-brief".to_string()]).await.unwrap().remove(0);
    assert!(state().await.unread());
    for _ in 0..3 {
        assert!(!wait.look(bridge, s, &actor, &["w-brief".to_string()], &record).await.unwrap());
    }
    h.sql(&format!("INSERT INTO participant_deliveries (participant_id, message_id, delivered_at) \
        SELECT id, {message}, '2026-12-01T00:00:00Z' FROM session_participants WHERE session_id = 'w' ON CONFLICT (participant_id, message_id) DO UPDATE SET delivered_at = excluded.delivered_at, withheld_reason = NULL")).await;
    assert!(!state().await.unread());
    // One to a closed session is not waited for.
    h.sql("UPDATE sessions SET closed_at = '2026-12-01T00:00:00Z' WHERE id = 'w'").await;
    assert_eq!(ask("w-brief").await.unwrap()["result"]["quiet_now"]["after_delivered"][0]["state"], "session_closed");
    h.f.end().await;
}

/// A request that names no messages has the bytes it had before the field
/// existed, so a repeat of one an older build recorded is recognized.
#[test]
fn a_restart_request_without_awaited_messages_keeps_its_bytes() {
    let opts: crate::restart::Options =
        serde_json::from_value(json!({"commit": "c", "branch": "b", "review": "r", "request_id": "once"})).unwrap();
    assert_eq!(
        serde_json::to_string(&opts).unwrap(),
        r#"{"commit":"c","branch":"b","review":"r","also_wake":[],"alarm":null,"max_wait_secs":null,"request_id":"once","dry_run":false}"#
    );
}

/// Everything that holds a restart back is named by session, and a reading
/// that is not ready always names something.
#[tokio::test]
async fn the_dry_run_names_what_the_restart_waits_for() {
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    let activity = h.f.state.sessions.lock().await["s1"].activity.clone();
    let names = |quiet: &Value| -> Vec<(String, String, Option<String>)> {
        assert_eq!(quiet["ready"].as_bool().unwrap(), quiet["waiting_on"].as_array().unwrap().is_empty(), "{quiet}");
        let text = |v: &Value| v.as_str().map(str::to_string);
        quiet["waiting_on"].as_array().unwrap().iter().map(|w| (text(&w["session"]).unwrap(), text(&w["why"]).unwrap(), text(&w["gate"]))).collect()
    };
    let s1 = |why: &str, gate: Option<&str>| vec![("s1".to_string(), why.to_string(), gate.map(str::to_string))];

    s.set_current_turn("driver", Some(h.seat("driver", "hands").await)).await;
    let quiet = h.quiet_now().await;
    assert_eq!(names(&quiet), [("driver".to_string(), "a turn is held".to_string(), None)]);
    assert_eq!(quiet["waiting_on"][0]["yours"], true, "the caller's own turn says so");
    s.set_current_turn("driver", None).await;

    activity.set_busy_slug("hands", true);
    let quiet = h.quiet_now().await;
    assert_eq!(names(&quiet), s1("a participant is working", None));
    assert!(quiet["waiting_on"][0].get("yours").is_none());
    activity.set_busy_slug("hands", false);

    let run = bridge.note_gate_running("s1", "gate-1", Duration::from_secs(60));
    assert_eq!(names(&h.quiet_now().await), s1("an approved command is running", Some("gate-1")));
    drop(run);

    let options = ["Approve".to_string(), "Reject".to_string()];
    s.insert_tray_entry("s1", "gate-2", "hands", crate::storage::QuestionKind::Approval, "Run it?", Some(&options), None, Some("gh pr view")).await.unwrap();
    let now = crate::storage::now_utc();
    h.sql(&format!("UPDATE session_tray SET status = 'answered', picked_option = 'Approve', answered_at = '{now}' WHERE choice_id = 'gate-2'")).await;
    assert_eq!(names(&h.quiet_now().await), s1("an approved command has not started yet", Some("gate-2")));
    h.sql(&format!("UPDATE session_tray SET run_started_at = '{now}' WHERE choice_id = 'gate-2'")).await;
    assert_eq!(names(&h.quiet_now().await), s1("an approved command is running", Some("gate-2")));
    h.sql("DELETE FROM session_tray WHERE choice_id = 'gate-2'").await;

    activity.latch_pause();
    assert_eq!(names(&h.quiet_now().await), s1("its Pause is not stored", None));
    activity.set_paused(false);
    let release = h.f.state.pause_records.begin_release(s, "s1").await.unwrap();
    assert_eq!(names(&h.quiet_now().await), s1("its Pause is being stored or lifted", None));
    drop(release);
    let slot = h.f.state.meetings.slot("s1").unwrap();
    slot.live_run.store(7, std::sync::atomic::Ordering::Release);
    assert_eq!(names(&h.quiet_now().await), s1("a meeting is starting or live", None));
    slot.live_run.store(0, std::sync::atomic::Ordering::Release);
    h.f.end().await;
}
