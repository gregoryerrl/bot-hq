//! `app_control send` with `deliver: "now"` through the real tool call: what
//! it starts and resumes, and what it leaves standing. A room of [`Held`] is
//! dormant; [`Rooms`] starts it on a stub whose ring commands land here.
use super::hold_tests::Held;
use super::*;
use crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX;
use crate::storage::{PausedBy, QuestionKind};
use serde_json::{json, Value};

type During = Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

struct Rooms {
    h: Held,
    starts: Arc<AtomicU64>,
    ring: mpsc::Receiver<SequencerCommand>,
    /// Dropping them is the runtimes ending for good.
    inputs: Arc<std::sync::Mutex<Vec<mpsc::Receiver<OutgoingUserMessage>>>>,
}

impl Rooms {
    async fn new() -> Self {
        Self::during(None).await
    }

    /// `during` runs while a start is under way.
    async fn during(during: Option<During>) -> Self {
        let h = Held::new().await;
        let (ring_tx, ring) = mpsc::channel(64);
        let starts = Arc::new(AtomicU64::new(0));
        let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (bridge, count, kept) = (h.f.state.bridge.clone(), starts.clone(), inputs.clone());
        h.f.state.set_session_starter(Arc::new(move |id| {
            let (bridge, count, kept, ring_tx, during) = (bridge.clone(), count.clone(), kept.clone(), ring_tx.clone(), during.clone());
            Box::pin(async move {
                count.fetch_add(1, Ordering::SeqCst);
                if let Some(during) = during {
                    during().await;
                }
                let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                kept.lock().unwrap().push(input);
                bridge.register_session_activity(id.clone(), Arc::downgrade(&handle.activity)).await;
                bridge.register_session_sequencer(id, ring_tx).await;
                Ok(handle)
            })
        }));
        Self { h, starts, ring, inputs }
    }

    fn storage(&self) -> &Storage {
        &self.h.f.state.storage
    }

    async fn deliver(&self, session: &str, request: &str, text: &str) -> anyhow::Result<Value> {
        self.h
            .rpc(json!({"action": "send", "session_id": session, "request_id": request, "text": text, "deliver": "now"}))
            .await
            .map(|v| v["result"].clone())
    }

    async fn activity(&self, session: &str) -> Arc<crate::core::ActivityTracker> {
        self.h.f.state.sessions.lock().await[session].activity.clone()
    }

    async fn seat_of(&self, session: &str, slug: &str) -> i64 {
        self.storage().participants_for_session(session).await.unwrap().iter().find(|p| p.slug == slug).unwrap().id
    }

    /// The steps the calls on `session` recorded since its brief.
    async fn steps(&self, session: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT operation || ' ' || outcome FROM application_control_audit WHERE target_session = ? ORDER BY id LIMIT -1 OFFSET 1")
            .bind(session)
            .fetch_all(self.storage().pool())
            .await
            .unwrap()
    }

    /// What the stub rings were told: a summons by its participant, the
    /// release a resume posts as 0.
    fn told(&mut self) -> Vec<i64> {
        std::iter::from_fn(|| self.ring.try_recv().ok())
            .filter_map(|command| match command {
                SequencerCommand::Summon { participant_id } => Some(participant_id),
                SequencerCommand::UserMessage { .. } => Some(0),
                _ => None,
            })
            .collect()
    }

    fn started(&self) -> u64 {
        self.starts.load(Ordering::SeqCst)
    }

    async fn sql(&self, sql: &str) {
        sqlx::query(sql).execute(self.storage().pool()).await.unwrap();
    }
}

fn did(reply: &Value) -> (bool, bool, Option<&str>) {
    assert_eq!(reply["sent"], true, "{reply}");
    (reply["started"].as_bool().unwrap(), reply["resumed"].as_bool().unwrap(), reply["why"].as_str())
}

fn mine() -> PausedBy {
    PausedBy::Controller { session: "driver".into(), slug: "hands".into() }
}

/// A dormant session: started, and resumed when a halt stands. A session its
/// caller paused is started by the resume alone.
#[tokio::test]
async fn a_message_delivered_now_starts_a_dormant_session() {
    let mut r = Rooms::new().await;
    for id in ["bare", "halted", "paused"] {
        r.h.room(id).await;
    }
    let reply = r.deliver("bare", "n1", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (true, false, None), "{reply}");
    assert!(reply["released"].is_null() && reply["wake_requested"] == true, "{reply}");
    assert_eq!(r.told(), [r.seat_of("bare", "hands").await]);
    assert_eq!(r.steps("bare").await, ["send ok", "start ok"]);

    r.storage().declare_session_halt("halted", "eyes", &format!("Which colour?\n{}", "é".repeat(200))).await.unwrap();
    let reply = r.deliver("halted", "n2", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (true, true, None), "{reply}");
    let halt = &reply["released"]["halt"];
    assert_eq!((halt["by"].as_str(), halt["provider_limit"].as_bool()), (Some("eyes"), Some(false)));
    let reason = halt["reason"].as_str().unwrap();
    assert!(reason.starts_with("Which colour? é") && reason.len() <= 203, "{reason}");
    assert!(halt["since"].is_string() && reply["released"]["pause"].is_null(), "{reply}");
    assert_eq!(r.told(), [r.seat_of("halted", "hands").await, 0], "called before the release deals");
    assert_eq!(r.steps("halted").await, ["send ok", "start ok", "resume ok"]);
    assert_eq!(r.started(), 2);

    r.storage().record_pause("paused", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
    r.h.f.state.pause_records.note_stored("paused");
    let reply = r.deliver("paused", "n3", "@eyes read the plan.").await.unwrap();
    assert_eq!(did(&reply), (true, true, None), "{reply}");
    assert_eq!((reply["released"]["pause"]["by"].as_str(), reply["released"]["halt"].is_null()), (Some("you"), true));
    assert_eq!(r.told(), [0, r.seat_of("paused", "eyes").await], "the participant it names is called once a ring exists");
    assert_eq!(r.steps("paused").await, ["send ok", "resume ok"]);
    assert_eq!(r.storage().pause_of("paused").await.unwrap(), None);
    r.h.f.end().await;
}

/// The message is checked first, and a retry of one that was read does
/// nothing. One nobody has read yet is delivered by the retry.
#[tokio::test]
async fn a_message_refused_or_read_already_starts_nothing() {
    let r = Rooms::new().await;
    r.h.room("w").await;
    for (request, text) in [("n1", " "), ("not an id", "Go on."), ("w-brief", "Another text.")] {
        r.deliver("w", request, text).await.unwrap_err();
    }
    let bad = json!({"action": "send", "session_id": "w", "request_id": "n1", "text": "Go on.", "deliver": "later"});
    r.h.rpc(bad).await.unwrap_err();
    assert_eq!(r.started(), 0);

    let brief = r.h.rpc(json!({"action": "send", "session_id": "w", "request_id": "w-brief", "text": "Do the next part."})).await.unwrap();
    assert_eq!(brief["result"]["status"], "queued", "without the field the reply is as it was");
    let id = brief["result"]["message_id"].as_i64().unwrap();
    r.storage().commit_delivery(r.seat_of("w", "hands").await, &[(id, None)]).await.unwrap();
    let reply = r.deliver("w", "w-brief", "Do the next part.").await.unwrap();
    assert_eq!(did(&reply), (false, false, Some("the message was delivered before; nothing was done")));
    assert_eq!((r.started(), reply["message_id"].as_i64()), (0, Some(id)));

    r.sql("DELETE FROM participant_deliveries").await;
    assert_eq!(did(&r.deliver("w", "w-brief", "Do the next part.").await.unwrap()), (true, false, None));
    r.h.f.end().await;
}

/// What a message never releases, on a dormant and on a running session:
/// it is stored, nothing is started or resumed, and the reply says why.
#[tokio::test]
async fn a_message_releases_nothing_that_is_not_its_senders_to_release() {
    for running in [false, true] {
        let r = Rooms::new().await;
        let s = r.storage();
        let cases = [
            ("gated", "an approval gate is pending"),
            ("limited", "a provider limit's halt until 2199-01-01T00:00:00Z"),
            ("held", "the controller hands of second holds the session"),
            ("users", "the user paused the session"),
            ("others", "another controller paused the session"),
            ("meeting", "held for a meeting"),
        ];
        for (id, _) in cases {
            r.h.room(id).await;
            if running {
                r.h.f.state.ensure_session_started(id).await.unwrap();
            }
        }
        let starts = r.started();
        s.insert_tray_entry("gated", "g1", "hands", QuestionKind::Choice, "Run it?", Some(&["Approve".into(), "Reject".into()]), None, Some("true")).await.unwrap();
        s.declare_temporary_session_halt("limited", "hands", &format!("{PROVIDER_LIMIT_HALT_PREFIX} \"a limit\""), "2199-01-01T00:00:00Z").await.unwrap();
        s.declare_session_halt("held", "controller:second/hands", "mine").await.unwrap();
        s.record_pause("users", &PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
        let other = PausedBy::Controller { session: "second".into(), slug: "hands".into() };
        s.record_pause("others", &other, crate::core::activity::PAUSE_AT_REST).await.unwrap();
        r.h.f.state.meetings.set_hold("meeting", true, "user").await.unwrap();
        for (id, why) in cases {
            let halt = r.h.halt_of(id).await;
            let reply = r.deliver(id, &format!("{id}-now"), "Go on.").await.unwrap();
            let (started, resumed, said) = did(&reply);
            assert!(!started && !resumed && reply["released"].is_null(), "{id}, running {running}: {reply}");
            assert!(said.is_some_and(|said| said.contains(why) && said.ends_with("the message waits behind it")), "{id}, running {running}: {reply}");
            assert_eq!(r.h.halt_of(id).await, halt, "{id}: the halt stands");
            assert_eq!(r.steps(id).await, ["send ok"], "{id}");
        }
        assert!(s.pause_of("users").await.unwrap().is_some() && s.pause_of("others").await.unwrap().is_some());
        assert_eq!(r.started(), starts, "nothing was started");
        r.h.f.end().await;
    }
}

/// A Pause that is held and has no row yet is not the caller's.
#[tokio::test]
async fn a_pause_without_a_record_is_somebody_elses() {
    let r = Rooms::new().await;
    r.h.room("w").await;
    r.h.f.state.ensure_session_started("w").await.unwrap();
    let activity = r.activity("w").await;
    activity.latch_pause();
    let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
    assert!(did(&reply).2.unwrap().contains("no record says that you paused it"), "{reply}");
    assert!(activity.is_paused() && reply["resumed"] == false);
    r.h.f.end().await;
}

/// A halt that waits for a restart is the restart's, and one whose link
/// cannot be read may be.
#[cfg(unix)]
#[tokio::test]
async fn a_message_does_not_release_a_halt_that_waits_for_a_restart() {
    let r = Rooms::new().await;
    let f = &r.h.f;
    let record = super::restart_runtime_tests::restart_wake_record(f, f.rows[0].id).await;
    f.state.bridge.halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &record.id, None).await.unwrap();
    let reply = r.deliver("s1", "n1", "Go on.").await.unwrap();
    assert!(did(&reply).2.unwrap().contains("waits for a restart, which wakes it"), "{reply}");
    // The same with the session down.
    let mut live = f.state.sessions.lock().await.remove("s1").unwrap();
    f.state.quiesce_session_handle(&mut live).await.unwrap();
    drop(live);
    let reply = r.deliver("s1", "n2", "Go on.").await.unwrap();
    assert!(did(&reply).2.unwrap().contains("waits for a restart, which wakes it"), "{reply}");
    assert_eq!((r.started(), r.h.halt_of("s1").await.unwrap().1.as_str()), (0, "installing"));

    let r = Rooms::new().await;
    r.h.room("w").await;
    r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
    let local = &r.h.f.state.paths.local_dir;
    std::fs::create_dir_all(local).unwrap();
    std::fs::write(local.join("restarts"), "not a folder").unwrap();
    let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
    assert!(did(&reply).2.unwrap().contains("could not be read"), "{reply}");
    assert_eq!(r.started(), 0);
    r.h.f.end().await;
}

/// While a restart's record of the session is in use, whether the halt waits
/// for a restart cannot be told: the message waits, and the answer says so.
#[cfg(unix)]
#[tokio::test]
async fn a_message_waits_while_a_restarts_record_is_in_use() {
    let r = Rooms::new().await;
    r.h.room("w").await;
    r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
    let to = crate::restart::record::Recipient { session: "w".into(), participant: r.seat_of("w", "hands").await, slug: "hands".into() };
    let record = super::restart_runtime_tests::restart_record(&r.h.f, to.clone(), vec![]);
    let debt = crate::restart::wake::LockedDebt::get(&record, &to).await.unwrap();
    let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
    let why = did(&reply).2.unwrap();
    assert!(why.contains("is in use at this moment; try again") && !why.contains("waits for a restart"), "{reply}");
    assert_eq!((r.started(), r.h.halt_of("w").await.unwrap().1.as_str()), (0, "done"));
    drop(debt);
    let reply = r.deliver("w", "n2", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (true, true, None), "{reply}");
    r.h.f.end().await;
}

/// A running session: what the caller's own resume releases is released, and
/// named. With nothing standing the message is all there is.
#[tokio::test]
async fn a_message_delivered_now_releases_what_its_senders_resume_does() {
    let mut r = Rooms::new().await;
    for id in ["plain", "timed", "limited", "overdue", "held", "paused", "busy", "idle"] {
        r.h.room(id).await;
        r.h.f.state.ensure_session_started(id).await.unwrap();
    }
    let s = r.storage();
    s.declare_session_halt("plain", "hands", "done").await.unwrap();
    s.declare_temporary_session_halt("timed", "hands", "waiting on CI", "2199-01-01T00:00:00Z").await.unwrap();
    s.declare_session_halt("limited", "hands", &format!("{PROVIDER_LIMIT_HALT_PREFIX} \"a limit\"")).await.unwrap();
    // A limit whose reset passed while nothing could wake the session.
    s.declare_temporary_session_halt("overdue", "hands", &format!("{PROVIDER_LIMIT_HALT_PREFIX} \"a limit\""), "2026-12-01T00:00:00Z").await.unwrap();
    s.declare_session_halt("held", "controller:driver/hands", "at rest").await.unwrap();
    r.activity("paused").await.latch_pause();
    s.record_pause("paused", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
    r.told();
    for (id, by) in [("plain", "hands"), ("timed", "hands"), ("limited", "hands"), ("overdue", "hands"), ("held", "controller:driver/hands")] {
        let reply = r.deliver(id, &format!("{id}-now"), "Go on.").await.unwrap();
        assert_eq!(did(&reply), (false, true, None), "{id}: {reply}");
        let halt = &reply["released"]["halt"];
        assert_eq!((halt["by"].as_str(), halt["provider_limit"].as_bool()), (Some(by), Some(matches!(id, "limited" | "overdue"))), "{id}: {reply}");
        assert_eq!(r.told(), [r.seat_of(id, "hands").await, 0], "{id}");
        assert_eq!(r.steps(id).await.last().unwrap(), "resume ok", "{id}");
    }
    let reply = r.deliver("paused", "now", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (false, true, None), "{reply}");
    assert!(reply["released"]["pause"]["since"].is_string() && !r.activity("paused").await.is_paused(), "{reply}");
    r.activity("busy").await.set_busy_slug("hands", true);
    r.told();
    for (id, why) in [("busy", Some("a turn is under way")), ("idle", None)] {
        let reply = r.deliver(id, &format!("{id}-now"), "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert!(!started && !resumed && said.is_some() == why.is_some() && said.unwrap_or("").contains(why.unwrap_or("")), "{id}: {reply}");
        assert_eq!(r.told(), [r.seat_of(id, "hands").await], "{id}");
        assert_eq!(r.steps(id).await, ["send ok"], "{id}");
    }
    r.h.f.end().await;
}

/// One participant's runtime died while another works: a start or a resume
/// would replace both, so the message waits for the turn. With the turn over,
/// a message starts the session.
#[tokio::test]
async fn a_message_never_ends_a_turn_beside_a_dead_runtime() {
    let mut r =Rooms::new().await;
    for id in ["bare", "halted"] {
        r.h.room(id).await;
        r.h.f.state.ensure_session_started(id).await.unwrap();
        r.activity(id).await.set_busy_slug("hands", true);
    }
    r.storage().declare_session_halt("halted", "hands", "done").await.unwrap();
    r.inputs.lock().unwrap().clear();
    let starts = r.started();
    for id in ["bare", "halted"] {
        assert!(!r.h.f.state.has_live_runtime(id).await);
        let reply = r.deliver(id, &format!("{id}-now"), "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert!(!started && !resumed && said.unwrap().contains("a turn is under way"), "{id}: {reply}");
        assert_eq!((r.started(), r.steps(id).await), (starts, vec!["send ok".to_string()]), "{id}");
    }
    r.activity("bare").await.set_busy_slug("hands", false);
    // A start stops the old ring and waits for its answer; the stub has none.
    r.ring.close();
    let reply = r.deliver("bare", "bare-again", "Go on.").await.unwrap();
    assert_eq!((did(&reply), r.started()), ((true, false, None), starts + 1), "{reply}");
    r.h.f.end().await;
}

/// One participant's runtime died and the session is at rest, no halt: the
/// ring still runs, and would deal the message to the living one at once. The
/// start ends that one too, so the message is called only on the new ring.
#[tokio::test]
async fn a_message_is_not_dealt_to_a_runtime_the_start_ends() {
    let mut r = Rooms::new().await;
    // The second seat's runtime ends for good.
    drop(r.h.f.seats.remove(1));
    assert!(!r.h.f.state.has_live_runtime("s1").await);
    // What the old ring hears; it would deal on a summons at once.
    let (old, mut heard) = mpsc::channel(8);
    r.h.f.state.bridge.register_session_sequencer("s1".into(), old).await;
    let called = Arc::new(AtomicU64::new(0));
    let count = called.clone();
    // Dropping a command answers the start, which stops this ring.
    tokio::spawn(async move {
        while let Some(command) = heard.recv().await {
            if matches!(command, SequencerCommand::Summon { .. }) {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let reply = r.deliver("s1", "n1", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (true, false, None), "{reply}");
    assert_eq!(called.load(Ordering::SeqCst), 0, "called on the ring the start ends");
    assert_eq!((r.told(), r.started()), (vec![r.seat_of("s1", "hands").await], 1), "{reply}");
    assert_eq!(reply["wake_requested"], true, "{reply}");
    // The end stops the new ring and waits for its answer; the stub has none.
    r.ring.close();
    r.h.f.end().await;
}

/// A start takes seconds: what stands is read again after it, and the grant
/// and the caller's own Pause are checked again by the resume.
#[tokio::test]
async fn what_changes_during_the_start_is_seen_before_the_resume() {
    for (case, sql, why) in [
        ("a newer hold", "UPDATE sessions SET halt_declared_by = 'controller:second/hands' WHERE id = 'w'", "the controller hands of second holds"),
        ("a lost grant", "UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'driver'", "not resumed"),
        ("a paused caller", "", "not resumed: caller was paused"),
    ] {
        let hook: Arc<std::sync::Mutex<Option<(Storage, Arc<crate::core::ActivityTracker>)>>> = Arc::default();
        let inner = hook.clone();
        let r = Rooms::during(Some(Arc::new(move || {
            let (storage, driver) = inner.lock().unwrap().clone().unwrap();
            Box::pin(async move {
                match sql {
                    "" => { driver.latch_pause(); }
                    sql => { sqlx::query(sql).execute(storage.pool()).await.unwrap(); }
                }
            })
        })))
        .await;
        *hook.lock().unwrap() = Some((r.storage().clone(), r.h.driver.clone()));
        r.h.room("w").await;
        r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert!(started && !resumed && reply["released"].is_null(), "{case}: {reply}");
        assert!(said.unwrap().contains(why), "{case}: {reply}");
        assert_eq!(r.h.halt_of("w").await.unwrap().1, "done", "{case}: the halt stands");
        r.h.driver.set_paused(false);
        r.h.f.end().await;
    }
}

/// A halt placed after the check and before the release stands: the resume
/// releases the halt that was checked, none at all where none stood, and none
/// that came while it was under way, the checked one replaced by then.
#[tokio::test]
async fn a_message_does_not_release_a_halt_that_came_after_the_check() {
    const PLACE: &str = "UPDATE sessions SET halt_declared_by = 'controller:second/hands', halt_reason = 'mine', \
        halt_declared_at = '2026-12-26T00:00:00.000Z', halt_wake_at = NULL, halt_id = 'newer' WHERE id =";
    for (case, halt, paused, at) in [
        ("another halt", Some("id"), false, "AFTER INSERT ON application_control_audit WHEN NEW.operation = 'resume' AND NEW.target_session = 'w'"),
        ("a halt without an id", Some("no id"), false, "AFTER INSERT ON application_control_audit WHEN NEW.operation = 'resume' AND NEW.target_session = 'w'"),
        ("no halt before", None, true, "AFTER INSERT ON application_control_audit WHEN NEW.operation = 'resume' AND NEW.target_session = 'w'"),
        ("during the resume", Some("id"), false, "AFTER INSERT ON messages WHEN NEW.session_id = 'w' AND NEW.content LIKE '%Session resumed by%'"),
    ] {
        let mut r = Rooms::new().await;
        r.h.room("w").await;
        r.h.f.state.ensure_session_started("w").await.unwrap();
        if let Some(id) = halt {
            r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
            if id == "no id" {
                r.sql("UPDATE sessions SET halt_id = NULL WHERE id = 'w'").await;
            }
        }
        if paused {
            r.activity("w").await.latch_pause();
            r.storage().record_pause("w", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
        }
        r.told();
        r.sql(&format!("CREATE TRIGGER newer {at} BEGIN {PLACE} 'w'; END")).await;
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        let during = case == "during the resume";
        assert!(!started && !resumed, "{case}: {reply}");
        assert!(reply["released"].is_null(), "{case}: {reply}");
        let why = if during { "another halt was declared meanwhile" } else { "not resumed: the session's halt changed" };
        assert!(said.unwrap().contains(why), "{case}: {reply}");
        assert_eq!(r.h.halt_of("w").await, Some(("controller:second/hands".into(), "mine".into())), "{case}");
        assert_eq!(r.told(), [r.seat_of("w", "hands").await], "{case}: called, and never released");
        assert_eq!(r.activity("w").await.is_paused(), paused, "{case}");
        r.h.f.end().await;
    }
}

#[tokio::test]
async fn an_unreadable_halt_after_release_keeps_the_ring_at_rest_without_claiming_a_new_halt() {
    let mut r = Rooms::new().await;
    r.h.room("w").await;
    r.h.f.state.ensure_session_started("w").await.unwrap();
    r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
    // The checked halt clears, but the next snapshot cannot decode its row.
    r.sql("CREATE TRIGGER unreadable AFTER UPDATE OF halt_reason ON sessions \
           WHEN NEW.id = 'w' AND NEW.halt_reason IS NULL BEGIN \
           UPDATE sessions SET halt_reason = CAST(X'80' AS TEXT) WHERE id = 'w'; END").await;
    r.told();
    let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
    let (started, resumed, said) = did(&reply);
    assert!(!started && !resumed, "{reply}");
    assert_eq!(reply["released"]["halt"]["by"], "hands", "{reply}");
    assert!(r.storage().session_halt_snapshot("w").await.is_err());
    let why = said.unwrap();
    assert!(why.contains("could not read whether a halt stands") && why.contains("call resume"), "{reply}");
    assert!(!why.contains("another halt"), "{reply}");
    assert_eq!(r.told(), [r.seat_of("w", "hands").await], "called, never released");
    r.h.f.end().await;
}

/// A Pause carried across a relaunch, over a halt whose wake fell due: the
/// resume fires that halt's wake and no other's. One that took its place after
/// the check stands, also when its own wake is due. The reply says what this
/// resume did by then: its start, the Pause it lifted, the halt it released.
#[tokio::test]
async fn a_carried_pause_fires_the_wake_of_the_halt_that_was_checked() {
    for newer in [
        None,
        Some("AFTER INSERT ON messages WHEN NEW.session_id = 'w' AND NEW.content LIKE '%paused across a relaunch%'"),
        Some("AFTER INSERT ON application_control_audit WHEN NEW.operation = 'resume' AND NEW.target_session = 'w'"),
    ] {
        let lifted = newer.is_none_or(|at| at.contains("messages"));
        let mut r = Rooms::new().await;
        r.h.room("w").await;
        r.storage().declare_temporary_session_halt("w", "hands", "waiting", "2026-12-01T00:00:00Z").await.unwrap();
        r.storage().record_pause("w", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
        r.sql("UPDATE session_pauses SET carried = 1").await;
        r.h.f.state.pause_records.note_stored("w");
        if let Some(at) = newer {
            r.sql(&format!(
                "CREATE TRIGGER newer {at} BEGIN \
                 UPDATE sessions SET halt_declared_by = 'eyes', halt_reason = 'mine', halt_declared_at = '2026-12-02T00:00:00.000Z', \
                 halt_wake_at = '2026-12-02T00:00:00Z', halt_id = 'newer' WHERE id = 'w'; END"
            ))
            .await;
        }
        let (at, newer) = (newer.unwrap_or("no newer halt"), newer.is_some());
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert_eq!((started, resumed), (true, !newer), "{at}: {reply}");
        assert_eq!(reply["released"]["pause"]["by"].as_str(), lifted.then_some("you"), "{at}: {reply}");
        assert_eq!(reply["released"]["halt"]["by"].as_str(), (!newer).then_some("hands"), "{at}: {reply}");
        let why = match (newer, lifted) {
            (false, _) => None,
            (true, true) => Some("another halt was declared meanwhile"),
            (true, false) => Some("not resumed: the session's halt changed"),
        };
        assert!(why.map_or(said.is_none(), |why| said.is_some_and(|said| said.contains(why))), "{at}: {reply}");
        assert_eq!(r.h.halt_of("w").await, newer.then(|| ("eyes".into(), "mine".into())), "{at}: {reply}");
        assert_eq!(r.activity("w").await.is_paused(), !lifted, "{at}: {reply}");
        let woke: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 'w' AND content LIKE '%temporary halt ended%'")
            .fetch_one(r.storage().pool())
            .await
            .unwrap();
        assert_eq!(woke, i64::from(!newer), "{at}: {reply}");
        let hands = r.seat_of("w", "hands").await;
        assert_eq!(r.told(), [if newer { hands } else { 0 }], "{at}: {reply}");
        r.h.f.end().await;
    }
}

/// A resume that fails late says what it did by then: the row that tells of it
/// was not taken, or a step after the ring's release failed. The wake of the
/// halt had fired either way, so the ring is told and its declarer summoned.
#[tokio::test]
async fn a_resume_that_fails_late_says_what_it_did() {
    // The step after the ring's release is the restart tool's: Unix only.
    let steps: &[bool] = if cfg!(unix) { &[false, true] } else { &[false] };
    for &after_the_ring in steps {
        let history: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> = Arc::default();
        let inner = history.clone();
        // Its own start is under way: what it reads of restarts is gone by the
        // time it asks for them.
        let mut r = Rooms::during(Some(Arc::new(move || {
            let path = inner.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(path) = path {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, "no folder").unwrap();
                }
            })
        })))
        .await;
        r.h.room("w").await;
        r.storage().declare_temporary_session_halt("w", "hands", "waiting", "2026-12-01T00:00:00Z").await.unwrap();
        r.storage().record_pause("w", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
        r.sql("UPDATE session_pauses SET carried = 1").await;
        r.h.f.state.pause_records.note_stored("w");
        let bridge = r.h.f.state.bridge.clone();
        if after_the_ring {
            *history.lock().unwrap() = Some(bridge.data_dir().unwrap().join(".local/restarts"));
        } else {
            r.sql("CREATE TRIGGER lost BEFORE INSERT ON messages WHEN NEW.content LIKE '%Session resumed by%' BEGIN SELECT RAISE(ABORT, 'not taken'); END").await;
        }
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert_eq!((started, resumed), (true, true), "{reply}");
        assert!(said.unwrap().starts_with("resumed, and a step of it failed"), "{reply}");
        assert_eq!((reply["released"]["pause"]["by"].as_str(), reply["released"]["halt"]["by"].as_str()), (Some("you"), Some("hands")), "{reply}");
        assert_eq!(r.h.halt_of("w").await, None, "{reply}");
        assert!(!bridge.halt_handoff_in_flight("w"), "the wake's handoff has ended: {reply}");
        let hands = r.seat_of("w", "hands").await;
        let heard: Vec<_> = std::iter::from_fn(|| r.ring.try_recv().ok()).filter(|c| !matches!(c, SequencerCommand::HaltWake { .. })).collect();
        assert!(matches!(&heard[..], [SequencerCommand::UserMessage { mentions, .. }] if *mentions == [hands]), "{heard:?}: {reply}");
        r.h.f.end().await;
    }
}

/// A resume whose own row is not taken leaves the halt standing, and the same
/// message sent again resumes. A Pause lifted by then is told to the ring: no
/// second resume would find it.
#[tokio::test]
async fn a_resume_whose_row_fails_can_be_repeated() {
    for (halted, paused) in [(true, false), (true, true), (false, true)] {
        let case = format!("halted {halted}, paused {paused}");
        let mut r = Rooms::new().await;
        r.h.room("w").await;
        r.h.f.state.ensure_session_started("w").await.unwrap();
        // The stub start leaves out what a real one registers.
        let flag = Arc::clone(&r.h.f.state.sessions.lock().await["w"].awaiting);
        r.h.f.state.bridge.register_session_awaiting("w".into(), flag).await;
        if halted {
            r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
        }
        if paused {
            r.activity("w").await.latch_pause();
            r.storage().record_pause("w", &mine(), crate::core::activity::PAUSE_AT_REST).await.unwrap();
            r.h.f.state.pause_records.note_stored("w");
        }
        let hands = r.seat_of("w", "hands").await;
        r.told();
        r.sql("CREATE TRIGGER lost BEFORE INSERT ON messages WHEN NEW.content LIKE '%Session resumed by%' BEGIN SELECT RAISE(ABORT, 'not taken'); END").await;
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert_eq!((started, resumed), (false, !halted), "{case}: {reply}");
        let why = if halted { "not resumed:" } else { "resumed, and a step of it failed" };
        assert!(said.unwrap().starts_with(why), "{case}: {reply}");
        assert_eq!(reply["released"]["pause"]["by"].as_str(), paused.then_some("you"), "{case}: {reply}");
        assert!(reply["released"]["halt"].is_null() && !r.activity("w").await.is_paused(), "{case}: {reply}");
        assert_eq!(r.h.halt_of("w").await.is_some(), halted, "{case}: the halt stands");
        let awaiting = r.h.f.state.sessions.lock().await["w"].awaiting.load(Ordering::Acquire);
        assert_eq!(awaiting, halted, "{case}: and the session reads as halted");
        assert_eq!(r.told(), if halted { vec![hands] } else { vec![hands, 0] }, "{case}: {reply}");

        r.sql("DROP TRIGGER lost").await;
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        assert_eq!(did(&reply), (false, halted, None), "{case}: {reply}");
        assert_eq!(reply["released"]["halt"]["by"].as_str(), halted.then_some("hands"), "{case}: {reply}");
        assert_eq!(r.h.halt_of("w").await, None, "{case}");
        assert_eq!(r.told(), if halted { vec![hands, 0] } else { vec![hands] }, "{case}: {reply}");
        r.h.f.end().await;
    }
}

/// A ring that does not take the release deals nothing: the reply says so and
/// names the call that tells it again.
#[tokio::test]
async fn a_resume_the_ring_does_not_take_is_not_told_as_one() {
    for full in [true, false] {
        let mut r = Rooms::new().await;
        r.h.room("w").await;
        r.h.f.state.ensure_session_started("w").await.unwrap();
        r.storage().declare_session_halt("w", "hands", "done").await.unwrap();
        r.told();
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(SequencerCommand::Resume).unwrap();
        let _kept = full.then_some(rx);
        let bridge = r.h.f.state.bridge.clone();
        bridge.register_session_sequencer("w".into(), tx).await;
        let reply = r.deliver("w", "n1", "Go on.").await.unwrap();
        let (started, resumed, said) = did(&reply);
        assert!(!started && !resumed, "full {full}: {reply}");
        assert!(said.unwrap().contains("did not take the release") && said.unwrap().ends_with("call resume"), "full {full}: {reply}");
        assert_eq!(reply["released"]["halt"]["by"], "hands", "full {full}: {reply}");
        assert_eq!(r.h.halt_of("w").await, None, "full {full}");

        let (tx, mut heard) = mpsc::channel(8);
        bridge.register_session_sequencer("w".into(), tx).await;
        r.h.rpc(json!({"action": "resume", "session_id": "w"})).await.unwrap();
        assert!(matches!(heard.try_recv(), Ok(SequencerCommand::UserMessage { .. })), "full {full}: the resume it names releases the ring");
        r.h.f.end().await;
    }
}

/// A real ring at rest with no halt deals the message at once, and its turn
/// is not told as one the message waits for.
#[tokio::test]
async fn the_turn_that_reads_the_message_is_not_what_it_waits_for() {
    let mut r = Rooms::new().await;
    let reply = r.deliver("s1", "n1", "Go on.").await.unwrap();
    assert_eq!(did(&reply), (false, false, None), "{reply}");
    let dealt = tokio::time::timeout(Duration::from_secs(5), r.h.f.seats[0].input.recv()).await;
    assert!(dealt.is_ok_and(|input| input.is_some()), "the idle ring deals it");
    let reply = r.deliver("s1", "n2", "And then this.").await.unwrap();
    assert!(did(&reply).2.unwrap().contains("a turn is under way"), "{reply}");
    r.h.f.end().await;
}

/// A real ring: the participant the message names is dealt it, though the
/// session rested under a halt.
#[tokio::test]
async fn a_message_delivered_now_reaches_the_participant_it_names() {
    let mut r = Rooms::new().await;
    r.storage().declare_session_halt("s1", "hands", "done").await.unwrap();
    let text = format!("@{} read the plan.", r.h.f.rows[1].slug);
    let reply = r.deliver("s1", "n1", &text).await.unwrap();
    assert_eq!(did(&reply), (false, true, None), "{reply}");
    let dealt = tokio::time::timeout(Duration::from_secs(5), r.h.f.seats[1].input.recv()).await;
    assert!(dealt.is_ok_and(|input| input.is_some()), "the named participant is dealt a turn");
    assert_eq!(r.h.halt_of("s1").await, None);
    r.h.f.end().await;
}
