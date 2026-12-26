//! `app_control hold` through the real tool call: a controller (`driver`)
//! keeps a session it directs at rest. `s1` has the fixture's live ring; a
//! session made by [`Held::room`] is dormant.
use super::*;
use crate::core::Authored;
use serde_json::{json, Value};

pub(super) struct Held {
    pub(super) f: Fixture,
    pub(super) driver: Arc<crate::core::ActivityTracker>,
}

const HOLDER: &str = "controller:driver/hands";

impl Held {
    pub(super) async fn new() -> Self {
        let f = Fixture::with_database(false, false).await;
        let (s, bridge) = (&f.state.storage, &f.state.bridge);
        let activity = f.state.sessions.lock().await["s1"].activity.clone();
        bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
        s.create_session("driver", "driver", None).await.unwrap();
        s.ensure_session_roster("driver", 2).await.unwrap();
        sqlx::query("UPDATE roles SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE id = ?")
            .bind(f.rows[0].role_id).execute(s.pool()).await.unwrap();
        bridge.register_mcp_token("driver", "hands", "token-driver");
        let awaiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let driver = crate::core::ActivityTracker::new("driver", awaiting, bridge.clone(), vec!["hands".into()]);
        bridge.register_session_activity("driver".into(), Arc::downgrade(&driver)).await;
        let held = Self { f, driver };
        held.make_controller("driver").await;
        held
    }

    async fn make_controller(&self, session: &str) {
        sqlx::query("UPDATE session_participants SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE session_id = ? AND slug = 'hands'")
            .bind(session).execute(self.f.state.storage.pool()).await.unwrap();
    }

    pub(super) async fn rpc(&self, args: Value) -> anyhow::Result<Value> {
        rpc_as(&self.f.state, "driver", "token-driver", args).await
    }

    async fn hold(&self, session: &str) -> anyhow::Result<Value> {
        self.rpc(json!({"action": "hold", "session_id": session, "reason": "at rest until the review is in"})).await.map(|v| v["result"].clone())
    }

    /// A dormant session the driver has sent its brief to.
    pub(super) async fn room(&self, id: &str) {
        let s = &self.f.state.storage;
        s.create_session(id, id, None).await.unwrap();
        s.ensure_session_roster(id, 2).await.unwrap();
        // The fixture granted the role; this session's invitation leaves it out.
        sqlx::query("UPDATE session_participants SET capabilities = (SELECT json_group_array(value) FROM json_each(capabilities) WHERE value <> 'control_bot_hq') WHERE session_id = ?")
            .bind(id).execute(s.pool()).await.unwrap();
        self.send(id, "brief").await;
    }

    async fn send(&self, session: &str, request: &str) {
        self.rpc(json!({"action": "send", "session_id": session, "request_id": format!("{session}-{request}"), "text": "Do the next part."})).await.unwrap();
    }

    pub(super) async fn halt_of(&self, session: &str) -> Option<(String, String)> {
        self.f.state.storage.session_halt(session).await.unwrap().map(|(by, reason, _)| (by, reason))
    }

    /// The hold is refused for `why`, and the slot is as it was.
    async fn refused(&self, session: &str, why: &str) {
        let before = self.halt_of(session).await;
        let error = self.hold(session).await.expect_err(why).to_string();
        assert!(error.contains(why), "{session}: {error}");
        assert_eq!(self.halt_of(session).await, before, "{session}: a refused hold changes nothing");
    }

    async fn ask(&self, id: &str) {
        self.f.state.storage.insert_tray_entry("s1", id, "hands", crate::storage::QuestionKind::Choice, "Next step?",
            Some(&["Wait".into(), "Continue".into()]), None, None).await.unwrap();
    }
}

/// A dormant session: the hold takes the slot, and the halt it replaced, a
/// question to the user perhaps, is in the reply and in the channel.
#[tokio::test]
async fn a_hold_replaces_the_halt_of_a_session_its_controller_directs() {
    let h = Held::new().await;
    h.room("w").await;
    h.f.state.storage.declare_session_halt("w", "hands", "Which colour should it be?").await.unwrap();
    let reply = h.hold("w").await.unwrap();
    assert_eq!((reply["status"].as_str(), reply["held_by"]["session"].as_str()), (Some("held"), Some("driver")));
    assert_eq!((reply["replaced"]["by"].as_str(), reply["replaced"]["reason"].as_str()), (Some("hands"), Some("Which colour should it be?")));
    assert_eq!(h.halt_of("w").await, Some((HOLDER.into(), "at rest until the review is in".into())));
    let last: (String, String) = sqlx::query_as("SELECT origin, content FROM messages WHERE session_id = 'w' ORDER BY id DESC LIMIT 1")
        .fetch_one(h.f.state.storage.pool()).await.unwrap();
    assert_eq!(last.0, "system");
    assert!(last.1.starts_with("Held at rest by delegated controller hands of driver: at rest until") && last.1.ends_with("Which colour should it be?"), "{}", last.1);
    let read = h.rpc(json!({"action": "session", "session_id": "w"})).await.unwrap();
    assert_eq!(read["result"]["held_by"], json!({"session": "driver", "slug": "hands"}));
    // The same controller may say it anew, and a session with no halt is held too.
    assert_eq!(h.hold("w").await.unwrap()["replaced"]["by"], HOLDER);
    h.room("bare").await;
    assert!(h.hold("bare").await.unwrap()["replaced"].is_null());
    // A secret in the reason is stored nowhere: not in the slot, not in the channel.
    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_VALUE};
    let reason = format!("at rest, {CANARY_ASSIGNMENT}");
    let reply = h.rpc(json!({"action": "hold", "session_id": "bare", "reason": reason})).await.unwrap();
    let rows = h.f.state.storage.messages_for_session("bare", None).await.unwrap();
    let kept = format!("{reply}{:?}{:?}", h.halt_of("bare").await, rows.iter().map(|m| &m.content).collect::<Vec<_>>());
    assert!(kept.contains("at rest, ") && !kept.contains(CANARY_VALUE), "{kept}");
    h.f.end().await;
}

/// Whose session it is: only the newest instruction's author holds it.
#[tokio::test]
async fn a_hold_is_refused_on_a_session_its_controller_does_not_direct() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    s.create_session("alone", "t", None).await.unwrap();
    h.refused("alone", "you have given the session no instruction").await;
    h.room("w").await;
    s.declare_session_halt("w", "hands", "Which colour should it be?").await.unwrap();
    s.record_user_words("w", 1, "wait for me").await.unwrap();
    h.refused("w", "the newest instruction in the session is the user's").await;
    h.send("w", "again").await;
    h.hold("w").await.unwrap();
    // Another controller spoke last.
    let id = s.post_to_channel("w", "system", None, "system_notice", "x", None).await.unwrap().message_id();
    sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('second', 9, 'r', 'w', 'h', ?)")
        .bind(id).execute(s.pool()).await.unwrap();
    h.refused("w", "from the controller session second, not yours").await;
    h.refused("driver", "a hold is for another session").await;
    h.room("d").await;
    h.make_controller("d").await;
    h.refused("d", "holds a controller of its own").await;
    h.f.end().await;
}

/// Whose move the window calls a halt: the Driver's while it directs or holds
/// the session, with the reason when bot-hq cannot give the Driver a turn.
#[tokio::test]
async fn a_halt_names_the_driver_whose_move_it_is() {
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    for id in ["plain", "kept", "users"] {
        h.room(id).await;
        s.declare_session_halt(id, "hands", "Which colour should it be?").await.unwrap();
    }
    s.record_user_words("users", 1, "wait for me").await.unwrap();
    s.declare_session_halt("driver", "hands", "your move").await.unwrap();
    h.hold("kept").await.unwrap();
    let read = || async {
        let halts = [("plain", "hands"), ("kept", HOLDER), ("users", "hands"), ("driver", "hands"), ("s1", "hands")];
        let drivers = bridge.halt_drivers(s, &halts).await.unwrap();
        assert_eq!((&drivers[2], &drivers[3], &drivers[4]), (&None, &None, &None), "the user's words, a controller, nobody's");
        drivers.into_iter().take(2).map(|d| d.map(|d| (d.session_id, d.held, d.cannot_be_woken))).collect::<Vec<_>>()
    };
    let both = |why: Option<&str>| [false, true].map(|held| Some(("driver".to_string(), held, why.map(String::from)))).to_vec();
    assert_eq!(read().await, both(Some("no runtime")));
    let (ring, _commands) = tokio::sync::mpsc::channel(4);
    bridge.register_session_sequencer("driver".into(), ring).await;
    assert_eq!(read().await, both(Some("halted, with no watch to wake it")));
    s.clear_session_halt("driver").await.unwrap();
    assert_eq!(read().await, both(None));
    // An answer to a card in it leaves the hold its Driver's.
    s.record_user_words("kept", 1, "blue").await.unwrap();
    assert_eq!(read().await, both(None));
    s.close_session("driver", false).await.unwrap();
    assert_eq!(read().await, [None, Some(("driver".into(), true, Some("its session is closed or holds no controller".into())))]);
    h.f.end().await;
}

/// The user's answer to a card gives the session what it asked for: its next
/// halt is still its Driver's move. What the user types takes the session, and
/// a hold is refused after either.
#[tokio::test]
async fn the_users_answer_to_a_card_leaves_the_session_its_drivers() {
    use crate::core::state::UserSend;
    use crate::storage::{QuestionKind, GATE_OPTIONS_JSON};
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    let ask = async |session: &str, id: &str| {
        s.insert_tray_entry(session, id, "hands", QuestionKind::Choice, "Next step?", Some(&["Wait".into(), "Continue".into()]), None, None).await.unwrap();
    };
    let driver_of = async |session: &str| {
        s.declare_session_halt(session, "hands", "Done; what next?").await.unwrap();
        bridge.halt_drivers(s, &[(session, "hands")]).await.unwrap().remove(0).map(|d| d.session_id)
    };
    for (id, picked) in [("option", "Wait"), ("own-words", "neither:\nask `eyes` first")] {
        h.room(id).await;
        ask(id, &format!("{id}-question")).await;
        h.f.state.resolve_choice(&format!("{id}-question"), picked.into(), false).await.unwrap();
        assert_eq!(driver_of(id).await.as_deref(), Some("driver"), "{id}");
        h.refused(id, "the newest instruction in the session is the user's").await;
    }
    h.room("gate").await;
    let options: Vec<String> = serde_json::from_str(GATE_OPTIONS_JSON).unwrap();
    s.insert_tray_entry("gate", "gate-card", "hands", QuestionKind::Approval, "Run it?", Some(&options), None, Some("git push\n--tags")).await.unwrap();
    h.f.state.resolve_choice("gate-card", "Reject: not today".into(), false).await.unwrap();
    assert_eq!(driver_of("gate").await.as_deref(), Some("driver"));
    // On the live session: answers alone, then words typed beside an answer.
    let brief = s.post_to_channel("s1", "system", None, "system_notice", "brief", None).await.unwrap().message_id();
    sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('driver', 9, 'brief', 's1', 'h', ?)")
        .bind(brief).execute(s.pool()).await.unwrap();
    for (id, words, whose) in [("alone", "", Some("driver")), ("beside", "and tell me when", None)] {
        ask("s1", id).await;
        h.f.state.send_user_response("s1", words, vec![(id.into(), "Continue".into())], UserSend::Typed).await.unwrap();
        assert_eq!(driver_of("s1").await.as_deref(), whose, "{id}");
    }
    s.record_user_words("gate", 1, "wait for me").await.unwrap();
    assert_eq!(driver_of("gate").await, None);
    h.send("gate", "again").await;
    assert_eq!(driver_of("gate").await.as_deref(), Some("driver"));
    h.f.end().await;
}

/// Words the user typed are an instruction also when they read like the record
/// of an answer, a card's own words quoted back above all: the row they came
/// in says that they were typed.
#[tokio::test]
async fn words_typed_like_an_answer_take_the_session_from_its_driver() {
    use crate::storage::{QuestionKind, GATE_OPTIONS_JSON};
    let h = Held::new().await;
    let (s, bridge) = (&h.f.state.storage, &h.f.state.bridge);
    let driver_of = async |session: &str| {
        s.declare_session_halt(session, "hands", "Done; what next?").await.unwrap();
        bridge.halt_drivers(s, &[(session, "hands")]).await.unwrap().remove(0).map(|d| d.session_id)
    };
    let gate: Vec<String> = serde_json::from_str(GATE_OPTIONS_JSON).unwrap();
    let mut seen = Vec::new();
    for (id, kind, options, command, picked, words) in [
        ("question", QuestionKind::Choice, vec!["Wait".to_string()], None, "Wait", "Q: Next step? → Picked: Wait"),
        ("approval", QuestionKind::Approval, gate, Some("git status"), "Reject", "Gate approval rejected: `git status`"),
    ] {
        h.room(id).await;
        let card = format!("{id}-card");
        s.insert_tray_entry(id, &card, "hands", kind, "Next step?", Some(&options), None, command).await.unwrap();
        let brief = s.newest_message_from_outside(id).await.unwrap();
        h.f.state.resolve_choice(&card, picked.into(), false).await.unwrap();
        let recorded = s.user_words(id, 1000).await.unwrap().pop().unwrap().text;
        assert_eq!(recorded, words);
        assert_eq!(s.newest_message_from_outside(id).await.unwrap(), brief, "{id}: the answer is none");
        assert_eq!(driver_of(id).await.as_deref(), Some("driver"), "{id}");
        let typed = crate::core::broadcast::broadcast_user_message(s, id, &recorded, crate::core::ipav::IpavPhase::Investigate, None, Authored::ByUser).await.unwrap();
        seen.push((id, s.newest_message_from_outside(id).await.unwrap() == Some(typed), driver_of(id).await));
        h.send(id, "again").await;
        assert_eq!(driver_of(id).await.as_deref(), Some("driver"), "{id}: the Driver's next word counts");
    }
    // Typed, it is the newest message, and the halt after it is the user's.
    assert_eq!(seen, [("question", true, None), ("approval", true, None)]);
    h.f.end().await;
}

/// What a hold never takes the place of.
#[tokio::test]
async fn a_hold_does_not_replace_a_halt_with_a_release_of_its_own() {
    let h = Held::new().await;
    let s = &h.f.state.storage;
    for id in ["timed", "limited", "gated", "paused", "closed"] {
        h.room(id).await;
    }
    s.declare_temporary_session_halt("timed", "hands", "CI", "2199-01-01T00:00:00Z").await.unwrap();
    h.refused("timed", "has a countdown").await;
    s.declare_session_halt("limited", "hands", &format!("{} \"a limit\"", crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX)).await.unwrap();
    h.refused("limited", "provider limit").await;
    s.insert_tray_entry("gated", "g1", "hands", crate::storage::QuestionKind::Choice, "Run it?", Some(&["Approve".into(), "Reject".into()]), None, Some("true")).await.unwrap();
    h.refused("gated", "an approval gate is pending").await;
    s.record_pause("paused", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    h.refused("paused", "is paused").await;
    s.close_session("closed", false).await.unwrap();
    h.refused("closed", "is closed").await;
    let empty = h.rpc(json!({"action": "hold", "session_id": "timed", "reason": " "})).await.unwrap_err().to_string();
    assert!(empty.contains("reason must be non-empty"), "{empty}");
    h.f.end().await;
}

/// A meeting holds a session's work by the user's own hand, and a message the
/// user staged is on its way: neither is a session at rest.
#[tokio::test]
async fn a_hold_is_refused_during_a_meeting_and_before_a_staged_message() {
    let h = Held::new().await;
    let activity = h.f.state.sessions.lock().await["s1"].activity.clone();
    activity.set_work_hold(true);
    h.refused("s1", "held for a meeting").await;
    activity.set_work_hold(false);
    // A turn in flight, and a message staged for its end.
    h.f.state.broadcast("s1", "go on", Authored::ByUser).await.unwrap();
    h.f.ring.send(SequencerCommand::MessageStaged).await.unwrap();
    h.refused("s1", "the user's staged message is about to be delivered").await;
    // On a dormant session its next start delivers the stored one. Answers
    // staged without a message leave an empty one, which delivers nothing.
    h.room("w").await;
    h.f.state.storage.set_staged_message("w", Some("wait for me")).await.unwrap();
    h.refused("w", "the user's staged message is about to be delivered").await;
    h.f.state.storage.set_staged_message("w", Some("")).await.unwrap();
    h.hold("w").await.unwrap();
    h.f.end().await;
}

/// A halt that waits for an install is the restart's to release.
#[cfg(unix)]
#[tokio::test]
async fn a_hold_does_not_replace_a_halt_that_waits_for_a_restart() {
    let h = Held::new().await;
    let r = super::restart_runtime_tests::restart_wake_record(&h.f, h.f.rows[0].id).await;
    h.f.state.bridge.halt_for_restart("s1", &h.f.rows[0].slug, "installing".into(), &r.id, None).await.unwrap();
    h.refused("s1", "waits for a restart").await;
    h.f.end().await;
}

/// Whether it does cannot be told while the restart's record is in use: the
/// hold is refused with that reason, and taken when the record is free.
#[cfg(unix)]
#[tokio::test]
async fn a_hold_is_refused_while_a_restarts_record_is_in_use() {
    let h = Held::new().await;
    h.room("w").await;
    let storage = &h.f.state.storage;
    storage.declare_session_halt("w", "hands", "done").await.unwrap();
    let hands = storage.participant_by_slug("w", "hands").await.unwrap().unwrap();
    let to = crate::restart::record::Recipient { session: "w".into(), participant: hands.id, slug: "hands".into() };
    let record = super::restart_runtime_tests::restart_record(&h.f, to.clone(), vec![]);
    let debt = crate::restart::wake::LockedDebt::get(&record, &to).await.unwrap();
    let error = h.hold("w").await.unwrap_err().to_string();
    assert!(error.contains("is in use at this moment; try again") && !error.contains("waits for a restart"), "{error}");
    assert_eq!(h.halt_of("w").await, Some(("hands".into(), "done".into())));
    drop(debt);
    assert_eq!(h.hold("w").await.unwrap()["status"], "held");
    h.f.end().await;
}

/// A live ring: the hold deals nothing, the user's answers under it deal
/// nothing and leave it standing, and the user's message or the controller's
/// resume releases it. No hold lands on a turn in flight.
#[tokio::test]
async fn a_held_session_rests_until_the_users_message_or_a_resume() {
    for release in ["message", "resume"] {
        let mut h = Held::new().await;
        // The brief, as the ring's own turn would have read it already.
        let id = h.f.state.storage.post_to_channel("s1", "system", None, "system_notice", "brief", None).await.unwrap().message_id();
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES ('driver', 9, 'brief', 's1', 'h', ?)")
            .bind(id).execute(h.f.state.storage.pool()).await.unwrap();
        h.hold("s1").await.unwrap();
        let dealt = async |f: &mut Fixture, wait: u64| tokio::time::timeout(Duration::from_millis(wait), f.seats[0].input.recv()).await.is_ok();
        h.ask("q1").await;
        h.f.state.resolve_choice("q1", "Wait".into(), false).await.unwrap();
        h.ask("q2").await;
        let pick = ("q2".to_string(), "Wait".to_string());
        h.f.state.send_user_response("s1", "", vec![pick], crate::core::state::UserSend::Typed).await.unwrap();
        h.f.ring.send(SequencerCommand::Summon { participant_id: h.f.rows[0].id }).await.unwrap();
        assert!(!dealt(&mut h.f, 300).await, "{release}: neither an answer nor a message to it deals a turn");
        assert_eq!(h.halt_of("s1").await.map(|(by, _)| by).as_deref(), Some(HOLDER), "{release}: the hold stands");
        match release {
            "message" => h.f.state.broadcast("s1", "go on", Authored::ByUser).await.unwrap(),
            _ => { h.rpc(json!({"action": "resume", "session_id": "s1"})).await.unwrap(); }
        }
        assert!(dealt(&mut h.f, 3000).await, "{release}: the release deals");
        assert_eq!(h.halt_of("s1").await, None, "{release}: the hold is gone");
        h.refused("s1", "a turn is in flight").await;
        h.f.end().await;
    }
}
