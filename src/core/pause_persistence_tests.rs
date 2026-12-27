//! A classic session's Pause kept across a relaunch (#199): the record the
//! running app writes and clears, and what a boot does with it.
use super::*;
use crate::core::Authored;

/// Whether the bridge told the window that `s1`'s Pause is stored (#199).
fn told_stored(events: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>) -> bool {
    let mut told = false;
    while let Ok(ev) = events.try_recv() {
        if matches!(&ev, crate::signaling::SignalingEvent::PauseStored { session_id } if session_id == "s1") {
            told = true;
        }
    }
    told
}

async fn channel_says(f: &Fixture, needle: &str) -> bool {
    let rows: Vec<String> = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 's1'")
        .fetch_all(f.state.storage.pool())
        .await
        .unwrap();
    rows.iter().any(|r| r.contains(needle))
}

/// The public Pause stores who paused, when, and whose turn it cut; the
/// Resume button and the user's Send each release it and delete the row.
#[tokio::test]
async fn a_pause_is_stored_with_its_holder_and_a_resume_or_a_send_clears_it() {
    for release in ["resume", "send"] {
        let f = driver_fixture(true).await;
        f.state.storage.set_current_turn("s1", Some(f.rows[0].id)).await;
        let mut events = f.state.bridge.subscribe();
        f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
        let row = f.state.storage.pause_of("s1").await.unwrap().expect("the Pause is stored");
        // The window may have read "no row" when it heard the session pause.
        assert!(told_stored(&mut events), "{release}: the window is told the row exists");
        assert_eq!(row.paused_by, crate::storage::PAUSED_BY_USER);
        assert_eq!(row.turn_participant_id, Some(f.rows[0].id));
        assert!(!row.carried);
        // The escalation settles off-thread; the stored reading follows it.
        let activity = f.state.sessions.lock().await["s1"].activity.clone();
        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let stored = f.state.storage.pause_of("s1").await.unwrap().map(|r| r.state);
                if stored.as_deref() == Some(crate::core::activity::PAUSE_AT_REST)
                    && activity.pause_detail() == Some(crate::core::activity::PAUSE_AT_REST)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(settled.is_ok(), "{release}: the stored reading reached at_rest");
        match release {
            "resume" => f.state.resume_session("s1").await.unwrap(),
            _ => f.state.broadcast("s1", "steer", Authored::ByUser).await.unwrap(),
        }
        assert!(!activity.is_paused(), "{release}: released");
        assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None, "{release}: the row is gone");
        f.end().await;
    }
}

/// When the row cannot be written the Pause still holds, and the channel
/// says it lives in memory only (the DRIVER's note on the plan).
#[tokio::test]
async fn a_pause_that_cannot_be_stored_holds_and_says_so() {
    let f = driver_fixture(true).await;
    // A closed row takes no Pause record; the live roster still pauses.
    sqlx::query("UPDATE sessions SET closed_at = '2026-12-19T00:00:00Z' WHERE id = 's1'")
        .execute(f.state.storage.pool())
        .await
        .unwrap();
    let mut events = f.state.bridge.subscribe();
    f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    assert!(activity.is_paused());
    assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None);
    assert!(!told_stored(&mut events), "no row, no stored event");
    assert!(channel_says(&f, "⚠ [System: This Pause is kept in memory only").await);
    activity.set_paused(false);
    f.end().await;
}

/// A Resume whose stored Pause cannot be deleted is refused and the Pause
/// stands (EYES, 4th review of C2): nothing is dealt, the row stays, and a
/// relaunch would find exactly the Pause the session is still in. Once the
/// database accepts the delete, Resume works.
#[tokio::test]
async fn a_resume_whose_stored_pause_cannot_be_deleted_keeps_the_pause() {
    let f = driver_fixture(true).await;
    f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    assert!(f.state.storage.pause_of("s1").await.unwrap().is_some());
    sqlx::query("CREATE TRIGGER refuse_delete BEFORE DELETE ON session_pauses BEGIN SELECT RAISE(ABORT, 'refused'); END")
        .execute(f.state.storage.pool())
        .await
        .unwrap();
    for attempt in ["resume", "send"] {
        let refused = match attempt {
            "resume" => f.state.resume_session("s1").await,
            _ => f.state.broadcast("s1", "steer", Authored::ByUser).await,
        };
        assert!(refused.unwrap_err().to_string().contains("stays paused"), "{attempt}");
        assert!(activity.is_paused(), "{attempt}: the Pause stands");
        assert!(f.state.storage.pause_of("s1").await.unwrap().is_some(), "{attempt}: the row stays");
        assert!(!channel_says(&f, "steer").await, "{attempt}: nothing was posted");
    }
    sqlx::query("DROP TRIGGER refuse_delete").execute(f.state.storage.pool()).await.unwrap();
    f.state.resume_session("s1").await.unwrap();
    assert!(!activity.is_paused());
    assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None);
    f.end().await;
}

/// A dormant session whose Pause a previous run stored: the fixture's live
/// roster taken down, the row carried as a boot carries it, and an overdue
/// temporary halt in its slot. Starts go to a stub whose ring commands land
/// on the returned receiver; the counter says how many starts there were.
type Inputs = Arc<std::sync::Mutex<Vec<mpsc::Receiver<crate::agents::OutgoingUserMessage>>>>;

async fn carried_pause(f: &Fixture, holder: i64) -> (Arc<AtomicU64>, mpsc::Receiver<SequencerCommand>, Inputs) {
    let s = &f.state.storage;
    s.set_current_turn("s1", Some(holder)).await;
    s.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_TURN_IN_FLIGHT).await.unwrap();
    assert_eq!(s.carry_pauses_at_boot().await.unwrap(), 1);
    // What `AppState::new` does with the rows a boot finds.
    f.state.pause_records.note_stored("s1");
    s.declare_session_halt("s1", "hands", "waiting on CI").await.unwrap();
    sqlx::query("UPDATE sessions SET halt_wake_at = '2000-01-01T00:00:00Z' WHERE id = 's1'").execute(s.pool()).await.unwrap();
    let mut live = f.state.sessions.lock().await.remove("s1").unwrap();
    f.state.quiesce_session_handle(&mut live).await.unwrap();
    let (ring_tx, ring_rx) = mpsc::channel(64);
    let starts = Arc::new(AtomicU64::new(0));
    let inputs: Inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    f.state.set_session_starter(Arc::new({
        let (bridge, starts, inputs) = (f.state.bridge.clone(), starts.clone(), inputs.clone());
        move |id| {
            let (bridge, starts, ring_tx, inputs) = (bridge.clone(), starts.clone(), ring_tx.clone(), inputs.clone());
            Box::pin(async move {
                starts.fetch_add(1, Ordering::SeqCst);
                let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                inputs.lock().unwrap().push(input);
                bridge.register_session_activity(id.clone(), Arc::downgrade(&handle.activity)).await;
                bridge.register_session_sequencer(id, ring_tx).await;
                Ok(handle)
            })
        }
    }));
    (starts, ring_rx, inputs)
}

/// How many temporary-halt wakes the channel shows.
async fn wakes(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 's1' AND content LIKE '%temporary halt ended%'")
        .fetch_one(f.state.storage.pool())
        .await
        .unwrap()
}

/// The mentions of the first user message the ring is told about.
async fn dealt(ring: &mut mpsc::Receiver<SequencerCommand>) -> Vec<i64> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(SequencerCommand::UserMessage { mentions, .. }) = ring.recv().await {
                return mentions;
            }
        }
    })
    .await
    .expect("the release reached the ring")
}

/// #199, C4: Resume — or the user's Send, which resumes — on a session whose
/// Pause outlived a relaunch starts it with the Pause latched, lifts it,
/// posts ONE row saying what did not survive and naming the participant
/// whose turn was cut, ahead of the message, and deals that participant
/// unless the message names someone. The temporary halt whose wake fell due
/// while the Pause was carried fires once, on the release: never before it,
/// its own row, its declarer summoned after the cut holder, and never again.
#[tokio::test]
async fn a_resume_after_a_relaunch_starts_paused_says_what_was_lost_and_deals_the_cut_turn() {
    for release in ["resume", "send", "send-naming"] {
        let f = driver_fixture(true).await;
        let (holder, other) = (f.rows[1].clone(), f.rows[0].clone());
        let (starts, mut ring, inputs) = carried_pause(&f, holder.id).await;
        // A view's start and a boot pass leave it down, and its wake unfired.
        f.state.ensure_session_started("s1").await.unwrap();
        f.state.respawn_temporarily_halted_sessions().await;
        assert_eq!(starts.load(Ordering::SeqCst), 0, "{release}: a start is not a release");
        assert_eq!(wakes(&f).await, 0, "{release}: no wake before Resume");
        assert!(f.state.storage.session_halt("s1").await.unwrap().is_some());
        let text = match release {
            "resume" => {
                f.state.resume_session("s1").await.unwrap();
                crate::core::state::RESUME_NOTICE.to_string()
            }
            "send" => {
                f.state.broadcast("s1", "carry on", Authored::ByUser).await.unwrap();
                "carry on".to_string()
            }
            _ => {
                let t = format!("@{} take this", other.slug);
                f.state.broadcast("s1", &t, Authored::ByUser).await.unwrap();
                t
            }
        };
        assert_eq!(starts.load(Ordering::SeqCst), 1, "{release}: the release started it once");
        let activity = f.state.sessions.lock().await["s1"].activity.clone();
        assert_eq!(activity.pause_generation(), 1, "{release}: it came up latched");
        assert!(!activity.is_paused(), "{release}: and the release lowered it");
        assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None, "{release}: the row is gone");
        let rows: Vec<String> = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 's1' ORDER BY id")
            .fetch_all(f.state.storage.pool()).await.unwrap();
        let notices: Vec<&String> = rows.iter().filter(|r| r.contains("paused across a relaunch")).collect();
        assert_eq!(notices.len(), 1, "{release}: one row");
        assert!(notices[0].contains("(paused by you at "), "{}", notices[0]);
        assert!(notices[0].contains("did not survive; the stored rows, tray items and documents did."), "{}", notices[0]);
        assert!(notices[0].contains(&format!("@{}, your turn was cut by the Pause; nothing of it is replayed.", holder.slug)), "{}", notices[0]);
        assert!(rows.last().unwrap().contains(&text), "{release}: the message is the freshest row");
        // The halt's declarer (the first participant) after the cut holder;
        // a message naming it summons it once.
        let expected = if release == "send-naming" { vec![other.id] } else { vec![holder.id, other.id] };
        assert_eq!(dealt(&mut ring).await, expected, "{release}: who is dealt, in order");
        assert_eq!(wakes(&f).await, 1, "{release}: the overdue wake fired once");
        let wake_row = rows.iter().position(|r| r.contains("temporary halt ended — waiting on CI")).unwrap();
        assert!(rows[wake_row].contains("scheduled for 2000-01-01T00:00:00Z, woke ")
            && rows[wake_row].contains(" seconds late"), "{}", rows[wake_row]);
        assert!(wake_row < rows.len() - 1, "{release}: before the message");
        assert!(f.state.storage.session_halt("s1").await.unwrap().is_none(), "{release}: the halt is released with the Pause");
        // A second release in the same run says nothing more.
        f.state.broadcast("s1", "and again", Authored::ByUser).await.unwrap();
        let again: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 's1' AND content LIKE '%paused across a relaunch%'")
            .fetch_one(f.state.storage.pool()).await.unwrap();
        assert_eq!(again, 1, "{release}: said once");
        assert_eq!(wakes(&f).await, 1, "{release}: and the wake fired once");
        // The stub's input and ring end with its runtime (the teardown asks
        // the ring to confirm its end; this one has nobody to answer).
        inputs.lock().unwrap().clear();
        drop(ring);
        f.end().await;
    }
}

/// #199, C4 (the DRIVER's note): a controller's `send` to a session paused
/// across a relaunch queues the row and starts nothing — no ring to summon,
/// the Pause stays stored; only an explicit resume starts it.
#[tokio::test]
async fn a_controllers_send_to_a_carried_pause_starts_nothing() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    s.create_session("target", "target", None).await.unwrap();
    s.ensure_session_roster("target", 1).await.unwrap();
    s.record_pause("target", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    s.carry_pauses_at_boot().await.unwrap();
    f.state.pause_records.note_stored("target");
    let starts = Arc::new(AtomicU64::new(0));
    f.state.set_session_starter(Arc::new({
        let starts = starts.clone();
        move |_| {
            starts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { anyhow::bail!("nothing may start a carried Pause here") })
        }
    }));
    let sent = driver_rpc(&f.state, serde_json::json!({"action":"send","session_id":"target","request_id":"r1","text":"status?"})).await.unwrap();
    assert_eq!(sent["result"]["status"], "queued", "{sent}");
    assert_eq!(sent["result"]["wake_requested"], false, "{sent}");
    let refused = driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"target"})).await.unwrap_err();
    assert!(refused.to_string().contains("explicit Resume"), "{refused}");
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    assert!(s.pause_of("target").await.unwrap().is_some_and(|p| p.carried));
    f.end().await;
}

/// The restart tool's quiet reading, as the dry run shows it.
async fn quiet(f: &Fixture) -> (bool, serde_json::Value) {
    let q = f.state.bridge.restart_quiet(&f.state.storage).await.unwrap();
    (q.ready(), serde_json::to_value(&q).unwrap())
}

/// #221, C6: a session paused while it held the turn blocks the restart
/// only until its Pause is stored and settled at rest; then its held turn
/// is carried and the dry run names it. An unsettled Pause counts as busy
/// and its turn as held; a Pause held in memory only (no row) still counts.
#[tokio::test]
async fn a_settled_stored_pause_does_not_block_the_restart_and_is_named() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    let (ready, q) = quiet(&f).await;
    assert!(ready, "the fixture starts quiet: {q}");
    s.set_current_turn("s1", Some(f.rows[0].id)).await;
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    // Paused in memory only, at rest: no row, so the held turn counts and
    // the Pause is named as unstored.
    activity.latch_pause();
    let (ready, q) = quiet(&f).await;
    assert!(!ready);
    assert_eq!((q["held_turns"].as_i64(), q["unstored_pauses"].as_u64()), (Some(1), Some(1)), "{q}");
    assert_eq!(q["paused_carried"], serde_json::json!([]));
    // Stored, but a turn still in flight, then stopping: busy, and held.
    s.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_TURN_IN_FLIGHT).await.unwrap();
    activity.set_busy_slug(&f.rows[0].slug, true);
    let (ready, q) = quiet(&f).await;
    assert!(!ready);
    assert_eq!((q["held_turns"].as_i64(), q["busy_sessions"].as_u64()), (Some(1), Some(1)), "{q}");
    assert_eq!(q["paused_carried"][0]["state"], crate::core::activity::PAUSE_TURN_IN_FLIGHT);
    activity.set_busy_slug(&f.rows[0].slug, false);
    activity.begin_pause_stop();
    assert_eq!(activity.pause_detail(), Some(crate::core::activity::PAUSE_STOPPING));
    let (ready, q) = quiet(&f).await;
    assert!(!ready);
    assert_eq!((q["held_turns"].as_i64(), q["busy_sessions"].as_u64()), (Some(1), Some(1)), "stopping: {q}");
    // Settled at rest and stored: carried.
    activity.end_pause_stop(activity.pause_generation());
    let (ready, q) = quiet(&f).await;
    assert!(ready, "{q}");
    assert_eq!((q["held_turns"].as_i64(), q["unstored_pauses"].as_u64()), (Some(0), Some(0)));
    let carried = &q["paused_carried"][0];
    assert_eq!((carried["session"].as_str(), carried["paused_by"].as_str(), carried["state"].as_str()),
        (Some("s1"), Some("user"), Some(crate::core::activity::PAUSE_AT_REST)), "{q}");
    assert!(carried["paused_at"].is_string() && carried["controller"].is_null());
    // The dry run's `quiet_now.counts` is this reading serialized as is
    // (`"counts":q`), so the existing count names stand and the list rides
    // beside them. (A dry run cannot be asked from this fixture's own paused
    // controller: a paused participant's tools are refused.)
    activity.set_paused(false);
    f.end().await;
}

/// #199, C6 (EYES on `e47c1ad`): an idle session — no held turn, nobody
/// busy — paused in memory only (its row was never written) blocks the
/// restart, which would otherwise bring it back unpaused; once its row is
/// stored it is carried.
#[tokio::test]
async fn an_idle_pause_held_in_memory_only_blocks_the_restart() {
    let f = driver_fixture(true).await;
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    activity.latch_pause();
    assert_eq!(activity.pause_detail(), Some(crate::core::activity::PAUSE_AT_REST));
    let (ready, q) = quiet(&f).await;
    assert!(!ready, "{q}");
    assert_eq!((q["held_turns"].as_i64(), q["busy_sessions"].as_u64(), q["unstored_pauses"].as_u64()), (Some(0), Some(0), Some(1)), "{q}");
    f.state.storage.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    let (ready, q) = quiet(&f).await;
    assert!(ready, "{q}");
    assert_eq!(q["paused_carried"][0]["session"], "s1");
    activity.set_paused(false);
    f.end().await;
}

/// #221, C6: a dormant session — no runtime — with a stored Pause is carried
/// even though its turn record stands; without a row a stale turn record
/// still blocks, as before.
#[tokio::test]
async fn a_dormant_stored_pause_is_carried_and_a_stale_turn_record_still_blocks() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    let mut live = f.state.sessions.lock().await.remove("s1").unwrap();
    f.state.quiesce_session_handle(&mut live).await.unwrap();
    drop(live);
    s.set_current_turn("s1", Some(f.rows[0].id)).await;
    let (ready, q) = quiet(&f).await;
    assert!(!ready, "a stale turn record with no Pause blocks: {q}");
    assert_eq!(q["held_turns"], 1);
    s.record_pause("s1", &crate::storage::PausedBy::Controller { session: "s9".into(), slug: "driver".into() }, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    let (ready, q) = quiet(&f).await;
    assert!(ready, "{q}");
    assert_eq!(q["paused_carried"][0]["controller"], "driver of s9", "{q}");
    assert_eq!(q["paused_carried"][0]["paused_by"], "controller");
    // `Fixture::end` needs a handle to take down.
    let (stub, _input) = crate::core::session::stub_session_for_tests("s1", &f.state.bridge).await;
    f.state.sessions.lock().await.insert("s1".into(), stub);
    f.end().await;
}

/// #199, C7 (and the DRIVER's note on `since`): the readers show a session
/// paused across a relaunch — no runtime — as paused, at rest, carried, with
/// who paused it; a live Pause's readings gain who paused it; the window's
/// runtime rows include the dormant one.
#[tokio::test]
async fn the_readers_show_a_carried_pause_and_who_took_it() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    s.create_session("target", "target", None).await.unwrap();
    s.ensure_session_roster("target", 1).await.unwrap();
    s.record_pause("target", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_TURN_IN_FLIGHT).await.unwrap();
    s.carry_pauses_at_boot().await.unwrap();
    let since = driver_rpc(&f.state, serde_json::json!({"action":"since","session_id":"target"})).await.unwrap();
    let r = &since["result"];
    assert_eq!((r["paused"].as_bool(), r["pause"].as_str(), r["carried"].as_bool(), r["paused_by"].as_str()),
        (Some(true), Some("at_rest"), Some(true), Some("user")), "{since}");
    assert!(r["paused_at"].is_string() && r["controller"].is_null(), "{since}");
    let session = driver_rpc(&f.state, serde_json::json!({"action":"session","session_id":"target"})).await.unwrap();
    let runtime = &session["result"]["runtime"];
    assert_eq!((runtime["activity"].as_str(), runtime["paused"].as_bool(), runtime["pause"].as_str(), runtime["carried"].as_bool()),
        (Some("paused"), Some(true), Some("at_rest"), Some(true)), "{session}");
    for session in ["s1", "target"] {
        f.state.bridge.turns_fail(session, &f.rows[0].slug, crate::signaling::FailingOn::Network, "no answer", "claude ~/.claude".into(), None);
    }
    let rows = crate::tauri_cmd::sessions::session_runtimes(&f.state).await.unwrap();
    let dormant = rows.iter().find(|r| r.session_id == "target").expect("a row for the dormant Pause");
    assert_eq!((dormant.activity.as_str(), dormant.pause_detail.as_deref()), ("paused", Some("at_rest")));
    // The live one says whose turns fail; the other runs nothing.
    let live = rows.iter().find(|r| r.session_id == "s1").unwrap();
    assert_eq!(live.failing.iter().map(|x| (x.agent.as_str(), x.line.as_str())).collect::<Vec<_>>(), [(f.rows[0].slug.as_str(), "no answer")]);
    assert_eq!(dormant.failing, []);
    // A live Pause stored by a controller: its reading names the controller.
    s.record_pause("s1", &crate::storage::PausedBy::Controller { session: "s9".into(), slug: "driver".into() }, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    activity.latch_pause();
    let mut live = activity.pause_reading();
    crate::core::pause_record::add_stored_pause(&mut live, &s.pause_of("s1").await.unwrap().unwrap(), Some(true));
    assert_eq!((live["paused_by"].as_str(), live["controller"].as_str(), live["carried"].as_bool()), (Some("controller"), Some("driver of s9"), Some(false)), "{live}");
    activity.set_paused(false);
    f.end().await;
}

/// #232: the handover's ring drain carries what the quiet check carries. A
/// live session paused while a participant held the turn keeps its holder in
/// the ring; the drain called that "work in flight" and every handover was
/// aborted until the restart gave up. While the Pause's stop is still
/// settling the ring is still busy; once it rests (and its row is stored)
/// the drain passes, and so does the quiet check that follows it.
#[cfg(unix)]
#[tokio::test]
async fn a_settled_pause_that_cut_a_turn_passes_the_handover_drain() {
    let mut f = driver_fixture(true).await;
    let bridge = f.state.bridge.clone();
    // A turn dealt: the ring holds it.
    f.state.broadcast("s1", "go", Authored::ByUser).await.unwrap();
    let dealt = tokio::time::timeout(Duration::from_secs(5), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(dealt.message.content.contains("go"));
    // Paused mid-turn: the ring keeps its holder; the runtime then rests.
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    activity.latch_pause();
    f.ring.send(SequencerCommand::Pause).await.unwrap();
    activity.set_busy_slug(&f.rows[0].slug, false);
    f.state.storage.set_current_turn("s1", Some(f.rows[0].id)).await;
    f.state.storage.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    f.state.pause_records.note_stored("s1");
    activity.begin_pause_stop();
    assert!(bridge.restart_barrier.try_close("r-drain").unwrap());
    let error = bridge.drain_for_restart("r-drain").await.unwrap_err();
    assert!(error.to_string().contains("work in flight"), "stopping: {error:#}");
    activity.end_pause_stop(activity.pause_generation());
    assert_eq!(activity.pause_detail(), Some(crate::core::activity::PAUSE_AT_REST));
    bridge.drain_for_restart("r-drain").await.expect("a settled, stored Pause is carried");
    let (ready, q) = quiet(&f).await;
    assert!(ready, "{q}");
    // Retried handovers reopen the ring each time; nothing is dealt while
    // paused, and the barrier opens cleanly.
    bridge.reopen_restart("r-drain").await;
    for n in 0..3 {
        let id = format!("r-again-{n}");
        assert!(bridge.restart_barrier.try_close(&id).unwrap());
        bridge.drain_for_restart(&id).await.unwrap();
        bridge.reopen_restart(&id).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(f.seats[0].input.try_recv().is_err() && f.seats[1].input.try_recv().is_err(), "nothing dealt while paused");
    activity.set_paused(false);
    f.end().await;
}

/// #234: a controller's `resume` of a session whose Pause outlived a
/// relaunch works in ONE call. The release starts the dormant session (its
/// claim was taken with no runtime to expect) and checks the claim against
/// the runtime it started; before, the check read that new runtime as a
/// restart and refused, leaving the session started and still paused. The
/// started runtime keeps the Pause's own time, not the start's.
#[tokio::test]
async fn a_controllers_resume_of_a_carried_pause_works_in_one_call_and_keeps_its_time() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    s.create_session("target", "target", None).await.unwrap();
    s.ensure_session_roster("target", 1).await.unwrap();
    s.record_pause("target", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    s.carry_pauses_at_boot().await.unwrap();
    f.state.pause_records.note_stored("target");
    // Started by the release through a stub runtime whose ring is kept here.
    let (ring_tx, mut ring_rx) = mpsc::channel(64);
    let inputs: Inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    f.state.set_session_starter(Arc::new({
        let (bridge, inputs) = (f.state.bridge.clone(), inputs.clone());
        move |id| {
            let (bridge, ring_tx, inputs) = (bridge.clone(), ring_tx.clone(), inputs.clone());
            Box::pin(async move {
                let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                inputs.lock().unwrap().push(input);
                bridge.register_session_activity(id.clone(), Arc::downgrade(&handle.activity)).await;
                bridge.register_session_sequencer(id, ring_tx).await;
                Ok(handle)
            })
        }
    }));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let resumed = driver_rpc(&f.state, serde_json::json!({"action":"resume","session_id":"target"})).await;
    assert!(resumed.is_ok(), "one call: {resumed:?}");
    assert_eq!(s.pause_of("target").await.unwrap(), None, "the row is gone");
    let activity = f.state.sessions.lock().await["target"].activity.clone();
    assert!(!activity.is_paused(), "released");
    let rows: Vec<String> = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 'target'")
        .fetch_all(s.pool())
        .await
        .unwrap();
    assert_eq!(rows.iter().filter(|r| r.contains("paused across a relaunch")).count(), 1, "{rows:?}");
    let told = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(SequencerCommand::UserMessage { .. }) = ring_rx.recv().await {
                return;
            }
        }
    })
    .await;
    assert!(told.is_ok(), "the release reached the ring");
    inputs.lock().unwrap().clear();
    drop(ring_rx);
    f.end().await;
}

/// #234 (EYES 303983d8): the release binds the controller's claim to the
/// runtime ITS start inserted, at that runtime's Pause then. A newer Pause of
/// that runtime, or another runtime put in its place, between the start and
/// the claim's check is refused, and the stored Pause is put back.
#[tokio::test]
async fn a_controllers_resume_refuses_a_runtime_replaced_or_paused_after_its_start() {
    for case in ["a newer Pause", "a replacement"] {
        let f = driver_fixture(true).await;
        let s = &f.state.storage;
        s.create_session("target", "target", None).await.unwrap();
        s.ensure_session_roster("target", 1).await.unwrap();
        s.record_pause("target", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
        s.carry_pauses_at_boot().await.unwrap();
        f.state.pause_records.note_stored("target");
        let (ring_tx, ring_rx) = mpsc::channel(64);
        let inputs: Inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        f.state.set_session_starter(Arc::new({
            let (bridge, ring_tx, inputs) = (f.state.bridge.clone(), ring_tx.clone(), inputs.clone());
            move |id| {
                let (bridge, ring_tx, inputs) = (bridge.clone(), ring_tx.clone(), inputs.clone());
                Box::pin(async move {
                    let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    inputs.lock().unwrap().push(input);
                    bridge.register_session_activity(id.clone(), Arc::downgrade(&handle.activity)).await;
                    bridge.register_session_sequencer(id, ring_tx).await;
                    Ok(handle)
                })
            }
        }));
        let state = Arc::downgrade(&f.state);
        let probe_inputs = inputs.clone();
        let replace = case == "a replacement";
        f.state.set_release_start_probe(Arc::new(move |started| {
            let (state, inputs) = (state.clone(), probe_inputs.clone());
            Box::pin(async move {
                if !replace {
                    started.latch_pause();
                    return;
                }
                let state = state.upgrade().unwrap();
                let (other, input) = crate::core::session::stub_session_for_tests("target", &state.bridge).await;
                inputs.lock().unwrap().push(input);
                state.bridge.register_session_activity("target".into(), Arc::downgrade(&other.activity)).await;
                state.sessions.lock().await.insert("target".into(), other);
            })
        }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let resumed = driver_rpc(&f.state, serde_json::json!({"action":"resume","session_id":"target"})).await;
        let err = resumed.expect_err(case).to_string();
        assert!(err.contains("target session was paused, cancelled or restarted"), "{case}: {err}");
        assert!(s.pause_of("target").await.unwrap().is_some(), "{case}: the stored Pause is put back");
        inputs.lock().unwrap().clear();
        drop(ring_rx);
        f.end().await;
    }
}

const TAKEN: &str = "2026-12-20T04:32:52.000Z";

/// A session `target` that its controller paused at [`TAKEN`] while it ran.
/// Each start gives it a stub runtime and a ring of its own.
struct EndedUnderPause {
    f: Fixture,
    inputs: Inputs,
    /// The starts whose ring was told of a release, by number.
    released: Arc<std::sync::Mutex<Vec<usize>>>,
    old: Arc<crate::core::ActivityTracker>,
}

impl EndedUnderPause {
    async fn new() -> Self {
        let f = driver_fixture(true).await;
        let s = &f.state.storage;
        s.create_session("target", "target", None).await.unwrap();
        s.ensure_session_roster("target", 1).await.unwrap();
        let inputs: Inputs = Default::default();
        let released: Arc<std::sync::Mutex<Vec<usize>>> = Default::default();
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        f.state.set_session_starter(Arc::new({
            let (bridge, inputs, released) = (f.state.bridge.clone(), inputs.clone(), released.clone());
            move |id| {
                let (bridge, inputs, released, starts) = (bridge.clone(), inputs.clone(), released.clone(), starts.clone());
                Box::pin(async move {
                    let start = starts.fetch_add(1, Ordering::SeqCst) + 1;
                    let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    inputs.lock().unwrap().push(input);
                    let (ring, mut told) = mpsc::channel(64);
                    // Dropping a command answers it, a stop of the ring too.
                    tokio::spawn(async move {
                        while let Some(command) = told.recv().await {
                            if matches!(command, SequencerCommand::UserMessage { .. }) {
                                released.lock().unwrap().push(start);
                            }
                        }
                    });
                    bridge.register_session_activity(id.clone(), Arc::downgrade(&handle.activity)).await;
                    bridge.register_session_sequencer(id, ring).await;
                    Ok(handle)
                })
            }
        }));
        f.state.ensure_session_started("target").await.unwrap();
        let old = f.state.sessions.lock().await["target"].activity.clone();
        old.latch_pause_at(Some(TAKEN.into()));
        s.record_pause("target", &crate::storage::PausedBy::Controller { session: "s1".into(), slug: "hands".into() }, crate::core::activity::PAUSE_AT_REST).await.unwrap();
        sqlx::query("UPDATE session_pauses SET paused_at = ? WHERE session_id = 'target'").bind(TAKEN).execute(s.pool()).await.unwrap();
        f.state.pause_records.note_stored("target");
        Self { f, inputs, released, old }
    }

    /// Every runtime of `target` ends by itself, the Pause still latched.
    fn runtimes_end(&self) {
        self.inputs.lock().unwrap().clear();
    }

    async fn now(&self) -> Arc<crate::core::ActivityTracker> {
        self.f.state.sessions.lock().await["target"].activity.clone()
    }

    async fn stored_at(&self) -> Option<String> {
        self.f.state.storage.pause_of("target").await.unwrap().map(|pause| pause.paused_at)
    }

    async fn resume(&self) -> anyhow::Result<serde_json::Value> {
        driver_rpc(&self.f.state, serde_json::json!({"action": "resume", "session_id": "target"})).await
    }

    async fn end(self) {
        self.runtimes_end();
        self.f.end().await;
    }
}

/// #308: the runtimes of a session its controller paused ended meanwhile. One
/// `resume`, or one `send` to deliver now, starts it and releases the Pause;
/// before, the call took its own start for somebody else's and refused.
#[tokio::test]
async fn one_call_releases_a_pause_whose_runtimes_ended() {
    for send in [false, true] {
        let t = EndedUnderPause::new().await;
        t.runtimes_end();
        if send {
            let sent = serde_json::json!({"action": "send", "session_id": "target", "request_id": "r1", "text": "Go on.", "deliver": "now"});
            let did = driver_rpc(&t.f.state, sent).await.unwrap()["result"].clone();
            assert_eq!((&did["started"], &did["resumed"], &did["released"]["pause"]["since"]), (&true.into(), &true.into(), &TAKEN.into()), "{did}");
        } else {
            t.resume().await.expect("one call");
        }
        assert!(!Arc::ptr_eq(&t.now().await, &t.old) && !t.now().await.is_paused(), "send {send}: a new runtime, released");
        assert_eq!(t.stored_at().await, None);
        let told = async { while t.released.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await } };
        tokio::time::timeout(Duration::from_secs(5), told).await.expect("the release reached the ring");
        assert_eq!(*t.released.lock().unwrap(), [2], "send {send}: only the ring it started");
        t.end().await;
    }
}

/// #308: the runtime that a release started ends too before the release is
/// through. Its next start is this call's own as well.
#[tokio::test]
async fn a_release_goes_on_from_the_runtime_it_started_itself() {
    let t = EndedUnderPause::new().await;
    t.runtimes_end();
    let (inputs, ended) = (t.inputs.clone(), Arc::new(AtomicU64::new(0)));
    let count = ended.clone();
    t.f.state.set_release_start_probe(Arc::new(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            inputs.lock().unwrap().clear();
        }
        Box::pin(async {})
    }));
    t.resume().await.expect("one call");
    assert_eq!(ended.load(Ordering::SeqCst), 2, "two starts");
    assert!(!t.now().await.is_paused());
    assert_eq!(t.stored_at().await, None);
    t.end().await;
}

/// #308: what the call did not start itself, or may not do any more, is
/// refused as before. The Pause is put back with the time it was taken, in the
/// row and on the runtime that came up meanwhile.
#[tokio::test]
async fn a_release_that_is_given_up_leaves_the_pause_as_it_was() {
    for case in ["a newer Pause", "a replacement", "the grant is gone"] {
        let t = EndedUnderPause::new().await;
        t.runtimes_end();
        let (state, inputs) = (Arc::downgrade(&t.f.state), t.inputs.clone());
        t.f.state.set_release_start_probe(Arc::new(move |started| {
            let (state, inputs) = (state.clone(), inputs.clone());
            Box::pin(async move {
                let state = state.upgrade().unwrap();
                match case {
                    "a newer Pause" => {
                        started.latch_pause_at(Some(TAKEN.into()));
                    }
                    "a replacement" => {
                        let (other, input) = crate::core::session::stub_session_for_tests("target", &state.bridge).await;
                        inputs.lock().unwrap().push(input);
                        state.bridge.register_session_activity("target".into(), Arc::downgrade(&other.activity)).await;
                        state.sessions.lock().await.insert("target".into(), other);
                    }
                    _ => {
                        sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 's1' AND slug = 'hands'")
                            .execute(state.storage.pool())
                            .await
                            .unwrap();
                    }
                }
            })
        }));
        let refused = t.resume().await.expect_err(case).to_string();
        assert_eq!(refused.contains("paused, cancelled or restarted"), case != "the grant is gone", "{case}: {refused}");
        assert_eq!(t.stored_at().await.as_deref(), Some(TAKEN), "{case}");
        let now = t.now().await;
        assert!(now.is_paused() && !Arc::ptr_eq(&now, &t.old), "{case}");
        assert_eq!(now.pause_reading()["paused_at"], TAKEN, "{case}");
        assert!(t.released.lock().unwrap().is_empty(), "{case}: the ring was told nothing");
        t.end().await;
    }
}

/// #308: a claim takes out the ended runtime it saw, at the Pause it saw, and
/// follows the start that did. With a newer Pause there nothing is evicted.
#[tokio::test]
async fn a_claim_replaces_only_the_runtime_it_saw() {
    use crate::signaling::{RuntimeSeen, StartedRuntime};
    let t = EndedUnderPause::new().await;
    t.runtimes_end();
    let bridge = &t.f.state.bridge;
    let actor = t.f.state.storage.controller_actor("s1", "hands").await.unwrap();
    let proof = bridge.mcp_token_proof("s1", "hands", Some("token-hands"));
    let claim = bridge.control_message_ticket(actor, proof.as_ref(), "target".into()).await.unwrap();
    let (new, _input) = crate::core::session::stub_session_for_tests("target", bridge).await;
    let seen = RuntimeSeen::of(&t.old);
    let follows = |replaced: Option<RuntimeSeen>| claim.with_started_target(&StartedRuntime::of(&new.activity, replaced)).is_ok();
    assert!(claim.may_replace(&seen).is_ok() && follows(Some(seen.clone())));
    assert!(!follows(None), "a start that took out nothing");
    for other in [RuntimeSeen::of(&new.activity), { t.old.latch_pause(); RuntimeSeen::of(&t.old) }] {
        assert!(claim.may_replace(&other).is_err() && !follows(Some(other)));
    }
    // A claim that saw no runtime takes out none that came and ended since.
    let actor = t.f.state.storage.controller_actor("s1", "hands").await.unwrap();
    let nothing_seen = bridge.control_message_ticket(actor, proof.as_ref(), "elsewhere".into()).await.unwrap();
    let start = |replaced| nothing_seen.with_started_target(&StartedRuntime::of(&new.activity, replaced)).is_ok();
    assert!(start(None) && !start(Some(seen.clone())) && nothing_seen.may_replace(&seen).is_err());
    let refused = t.f.state.ensure_session_started_controlled("target", &claim).await.err().unwrap().to_string();
    assert!(refused.contains("paused, cancelled or restarted"), "{refused}");
    assert!(Arc::ptr_eq(&t.now().await, &t.old), "the ended runtime is still there");
    t.end().await;
}

/// #234: a spawn seeded from a stored Pause keeps the time the Pause was
/// taken; the readers show that time, not the relaunch's.
#[tokio::test]
async fn a_spawn_seeded_from_a_stored_pause_keeps_its_time() {
    let f = driver_fixture(true).await;
    let s = &f.state.storage;
    s.record_pause("s1", &crate::storage::PausedBy::User, crate::core::activity::PAUSE_AT_REST).await.unwrap();
    sqlx::query("UPDATE session_pauses SET paused_at = '2026-12-20T04:32:52.000Z' WHERE session_id = 's1'")
        .execute(s.pool())
        .await
        .unwrap();
    let activity = crate::core::ActivityTracker::new(
        "s1".to_string(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        f.state.bridge.clone(),
        vec![f.rows[0].slug.clone()],
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    let earlier = || Some("2026-12-19T00:00:00.000Z".to_string());
    for start_paused in [None, earlier()] {
        assert!(crate::core::pause_record::seed_stored_pause(s, "s1", &activity, start_paused.clone()).await);
        assert_eq!(activity.pause_reading()["paused_at"], "2026-12-20T04:32:52.000Z", "start_paused {start_paused:?}");
    }
    // No row, because the release that starts it deleted it: the time it names.
    s.clear_pause("s1").await.unwrap();
    assert!(crate::core::pause_record::seed_stored_pause(s, "s1", &activity, earlier()).await);
    assert_eq!(activity.pause_reading()["paused_at"], "2026-12-19T00:00:00.000Z");
    activity.set_paused(false);
    f.end().await;
}
