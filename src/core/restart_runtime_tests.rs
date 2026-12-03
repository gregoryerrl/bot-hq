use super::*;

async fn restart_wake_record(f: &Fixture, participant: i64) -> crate::restart::record::Record {
    use crate::restart::{
        record::{Owner, Recipient, Request},
        repository::Revision,
    };
    std::fs::create_dir_all(&f.state.paths.local_dir).unwrap();
    let owner = Owner::take(&f.state.paths.local_dir).unwrap();
    let r = owner
        .schedule(&Request {
            revision: Revision {
                commit: "a".repeat(40),
                branch: "fixture".into(),
                review: "private review fixture".into(),
            },
            main_repo: f._temp.path().into(),
            main_from: "b".repeat(40),
            running_build: "bbbbbbb".into(),
            requested_by: Recipient {
                session: "s1".into(),
                participant,
                slug: f.rows[0].slug.clone(),
            },
            also_wake: vec![],
            request_id: None,
            max_wait_secs: 60,
            alarm_env: None,
        })
        .unwrap();
    owner.release().unwrap();
    r
}

#[tokio::test]
async fn restart_wake_delivers_once_after_an_associated_halt() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_some());
    r.mark("old-window-passed", "").unwrap();
    let mut finished = std::collections::HashSet::new();
    f.state
        .bridge
        .reconcile_restarts(&mut finished)
        .await
        .unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        turn.message.content.contains(&r.id)
            && !turn.message.content.contains("private review fixture")
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while !finished.contains(&r.id) {
            f.state
                .bridge
                .reconcile_restarts(&mut finished)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_none());
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["state"], "delivered");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE origin='system' AND content LIKE ?",
    )
    .bind(format!("[System: restart {} wake %", r.id))
    .fetch_one(f.state.storage.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
    f.end().await;
}

#[tokio::test]
async fn restart_wake_preserves_a_newer_halt_and_recovers_a_post_before_its_receipt() {
    let f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    f.state
        .bridge
        .mark_awaiting_user(
            "s1".into(),
            f.rows[0].slug.clone(),
            "keep this later halt".into(),
        )
        .await;
    let newer = f.state.storage.session_halt_owner("s1").await.unwrap();
    r.mark("window-passed", "").unwrap();
    let to = r.request().unwrap().requested_by;
    let posted =
        crate::restart::wake::post_once(&f.state.storage, &r, &to, to.participant, "window-passed")
            .await
            .unwrap();
    for _ in 0..2 {
        f.state
            .bridge
            .reconcile_restarts(&mut std::collections::HashSet::new())
            .await
            .unwrap();
    }
    assert_eq!(
        f.state.storage.session_halt_owner("s1").await.unwrap(),
        newer
    );
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["notice_message_id"], posted);
    assert_eq!(status["wake"][0]["state"], "posted");
    f.end().await;
}

#[tokio::test]
async fn restart_wake_keeps_a_pre_stop_pause_until_a_real_resume() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    activity.set_paused(true);
    f.state.bridge.snapshot_restart_pauses(&r).await.unwrap();
    activity.set_paused(false); // a fresh runtime has no previous in-memory latch
    r.mark("window-passed", "").unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    assert!(f.seats[0].input.try_recv().is_err());
    let held = crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(held["wake"][0]["state"], "owed");
    assert!(held["wake"][0]["notice_message_id"].is_null());
    f.state.resume_session("s1").await.unwrap();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains(&r.id));
    f.end().await;
}

#[tokio::test]
async fn a_replacement_with_a_later_cursor_gets_its_own_restart_notice() {
    let mut f = driver_fixture(true).await;
    let current = f.rows[0].id;
    let retired = current + 100;
    let r = restart_wake_record(&f, retired).await;
    let to = r.request().unwrap().requested_by;
    r.mark("window-passed", "").unwrap();
    let db = &f.state.storage;
    let old = crate::restart::wake::post_once(db, &r, &to, retired, "window-passed")
        .await
        .unwrap();
    let mut locked = crate::restart::wake::LockedDebt::get(&r, &to)
        .await
        .unwrap();
    locked.debt.notice_message_id = Some(old);
    locked.debt.state = "posted".into();
    locked.save().unwrap();
    drop(locked);
    // A newly admitted seat starts at the then-current end of the channel.
    sqlx::query("UPDATE participant_cursors SET last_read_message_id=? WHERE participant_id=?")
        .bind(old)
        .bind(current)
        .execute(db.pool())
        .await
        .unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(5), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn
        .message
        .content
        .contains(&format!("{retired}/{current}]")));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done.contains(&r.id) {
            f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["effective_participant"], current);
    assert!(status["wake"][0]["notice_message_id"].as_i64().unwrap() > old);
    assert_eq!(status["wake"][0]["state"], "delivered");
    f.end().await;
}

/// Stage the user's words on an idle ring and stop the app's stage worker
/// where `main.rs` would call `deliver_staged`: the ring has handed its
/// boundary to the app, and the release has not come back.
async fn staged_delivery_in_flight(f: &Fixture, text: &str) -> Arc<std::sync::atomic::AtomicBool> {
    let mut events = f.state.bridge.subscribe();
    f.state.stage_user_response("s1", text, vec![]).await.unwrap();
    next_staged_delivery(&mut events).await
}

async fn next_staged_delivery(
    events: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>,
) -> Arc<std::sync::atomic::AtomicBool> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(crate::signaling::SignalingEvent::StagedDeliveryDue { session_id, finished }) =
                events.recv().await
            {
                if session_id == "s1" {
                    break finished;
                }
            }
        }
    })
    .await
    .unwrap()
}

/// A staged response the ring handed to the app is work in flight until its
/// release reaches the ring, though no turn is live (EYES `6d9bb8f1`). The
/// barrier can close in that gap, before the stage worker takes its
/// admission. The drain must not call the ring quiet, and the user's words
/// must survive the abandoned attempt.
#[tokio::test]
async fn a_restart_drain_counts_a_staged_delivery_in_flight() {
    let mut f = driver_fixture(true).await;
    let finished = staged_delivery_in_flight(&f, "staged words").await;
    let bridge = f.state.bridge.clone();
    assert!(bridge.restart_barrier.try_close("r-stage").unwrap());
    let error = bridge.drain_for_restart("r-stage").await.unwrap_err();
    assert!(error.to_string().contains("work in flight"), "{error:#}");
    // The worker resumes under the closed barrier: it is refused, keeps the
    // words, and its release ends the delivery.
    f.state.deliver_staged("s1").await;
    assert!(f.state.staged_response("s1").await.is_some());
    bridge.finish_staged_delivery("s1", finished).await;
    bridge.drain_for_restart("r-stage").await.unwrap();
    assert!(f.seats[0].input.try_recv().is_err());
    // Reopening re-flags the kept stage; the worker then delivers it.
    let mut events = bridge.subscribe();
    bridge.reopen_restart("r-stage").await;
    let finished = next_staged_delivery(&mut events).await;
    f.state.deliver_staged("s1").await;
    bridge.finish_staged_delivery("s1", finished).await;
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains("staged words"));
    assert!(f.state.staged_response("s1").await.is_none());
    f.end().await;
}

/// A restart wake waits while a staged response owns the boundary, as a
/// watch wake does since `86e7ef2` (EYES `6d9bb8f1`): it neither clears its
/// halt nor deals its notice ahead of the user's words. The notice then
/// rides the user's turn, once, and that receipt completes the wake.
#[tokio::test]
async fn a_restart_wake_waits_for_a_staged_delivery_in_flight() {
    let mut f = driver_fixture(true).await;
    let r = restart_wake_record(&f, f.rows[0].id).await;
    f.state
        .bridge
        .halt_for_restart("s1", &f.rows[0].slug, "installing".into(), &r.id, None)
        .await
        .unwrap();
    let finished = staged_delivery_in_flight(&f, "staged words").await;
    r.mark("window-passed", "").unwrap();
    let mut done = std::collections::HashSet::new();
    f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
    // The ring answers a drain only after it has handled the wake before it.
    let (ack, reply) = oneshot::channel();
    f.ring.send(SequencerCommand::RestartDrain(ack)).await.unwrap();
    assert!(reply.await.unwrap(), "the staged delivery is still in flight");
    assert!(
        f.seats[0].input.try_recv().is_err(),
        "the wake must not deal ahead of the staged words"
    );
    assert!(
        f.state.storage.session_halt("s1").await.unwrap().is_some(),
        "the restart halt stands until the user's words land"
    );
    f.state.deliver_staged("s1").await;
    f.state.bridge.finish_staged_delivery("s1", finished).await;
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(turn.message.content.contains("staged words") && turn.message.content.contains(&r.id));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !done.contains(&r.id) {
            f.state.bridge.reconcile_restarts(&mut done).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(f.seats[0].input.try_recv().is_err(), "the receipt deals nothing more");
    let status =
        crate::restart::status::report(&f.state.paths.local_dir, Some(&r.id), None).unwrap();
    assert_eq!(status["wake"][0]["state"], "delivered");
    f.end().await;
}

use crate::restart::{
    handover::{Attempt, Helpers, Verdict},
    procs::Process,
    repository::tests::Fixture as Repository,
};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Stdio};

/// Wait only on this disposable attempt. The parent supplies the same
/// readiness evidence (PID, start and executable) as a real kept helper.
fn waiting_helper(dir: &Path, ready_file: &str, finish_file: &str) -> Child {
    let mut child = crate::process::command("/bin/sh")
        .args(["-c", ": > \"$1.started\"; i=0; while [ ! -f \"$2\" ] && [ \"$i\" -lt 600 ]; do i=$((i+1)); sleep 0.05; done",
            "restart-helper", ready_file, finish_file])
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn().unwrap();
    // On macOS /bin/sh execs the configured shell after spawn returns.
    // Capture the identity once the helper itself has started its script.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !dir.join(format!("{ready_file}.started")).exists() {
        assert!(child.try_wait().unwrap().is_none() && std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (identity, _) = crate::restart::procs::observe(child.id()).unwrap().unwrap();
    std::fs::write(dir.join(ready_file), serde_json::to_vec(&identity).unwrap()).unwrap();
    child
}

/// A helper that never acknowledges: it starts and waits like the others,
/// and writes no readiness file. `exits` makes it end at once instead.
fn silent_helper(dir: &Path, finish_file: &str, exits: bool) -> Child {
    let script = if exits {
        "exit 0"
    } else {
        "i=0; while [ ! -f \"$1\" ] && [ \"$i\" -lt 600 ]; do i=$((i+1)); sleep 0.05; done"
    };
    crate::process::command("/bin/sh")
        .args(["-c", script, "restart-helper", finish_file])
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

#[derive(Clone, Copy, PartialEq)]
enum Finish {
    Go,
    /// As Go, with retention holding the installation lock as it is asked.
    Contended,
    StopReturns,
    StopStalls,
    StopMismatched,
    WatchLost,
    /// The watch ends before it acknowledges (the detached child is gone).
    WatchExitsUnready,
    /// The watch runs and never acknowledges within the readiness bound.
    WatchNeverReady,
    Deadline,
}

async fn scheduled_handover(finish: Finish) {
    let f = driver_fixture(true).await;
    let bridge = &f.state.bridge;
    let db = &f.state.storage;
    let repo = Repository::new();
    repo.commit_build_contract();
    let revision = repo.review();
    let base = repo.git(&["rev-parse", "main"]);
    let root = repo.root.path();
    let hooks = root.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    repo.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let stop_failure = matches!(
        finish,
        Finish::StopReturns | Finish::StopStalls | Finish::StopMismatched
    );
    let incumbent_bytes = b"the incumbent fixture image";
    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    std::fs::write(root.join(".git/info/exclude"), "/target/\n").unwrap();
    std::fs::create_dir_all(root.join("target/release")).unwrap();
    std::fs::write(root.join("target/release/bot-hq"), incumbent_bytes).unwrap();
    let local = &f.state.paths.local_dir;
    std::fs::create_dir_all(local.join("native")).unwrap();
    sqlx::query("VACUUM INTO ?")
        .bind(local.join("bot-hq.db").to_str().unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    let planner = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(local.join("native/native.db"))
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::query("PRAGMA user_version=7")
        .execute(&planner)
        .await
        .unwrap();
    planner.close().await;

    // Only the installed executable, process inventory and disk space are
    // substituted. The transport, authorization, Git, schema and policy
    // reads, queue, barrier, helper acknowledgements and decision are real.
    bridge.set_restart_test_checkout(
        root.to_owned(),
        crate::core::build_info::BuildManifest {
            commit: Some(base.clone()),
            profile: "release".into(),
            planner_schema: 7,
            ..crate::core::build_info::BuildManifest::current()
        },
    );
    let mut queue = bridge.restart_receiver().unwrap();
    let args = serde_json::json!({"action":"restart","branch":revision.branch,"commit":revision.commit,
        "review":revision.review,"request_id":"handover-fixture","alarm":false});
    let scheduled = if finish == Finish::Contended {
        let home = local.clone();
        let (held, holding) = tokio::sync::oneshot::channel();
        let housekeeping = bridge.restart_housekeeping(move || {
            let owner = crate::restart::record::Owner::take(&home).unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            owner.release().unwrap();
        });
        let request = async {
            holding.await.unwrap();
            driver_rpc(&f.state, args.clone()).await.unwrap()
        };
        let (kept, scheduled) = tokio::join!(housekeeping, request);
        assert!(kept.unwrap().is_some(), "housekeeping ran");
        scheduled
    } else {
        driver_rpc(&f.state, args.clone()).await.unwrap()
    };
    assert_eq!(scheduled["result"]["status"], "scheduled", "{scheduled}");
    let repeated = driver_rpc(&f.state, args).await.unwrap();
    assert_eq!(
        repeated["result"]["restart_id"],
        scheduled["result"]["restart_id"]
    );
    let job = queue.try_recv().unwrap();
    assert!(queue.try_recv().is_err());
    assert_eq!(
        job.record.id,
        scheduled["result"]["restart_id"].as_str().unwrap()
    );
    let attempt = Attempt::seal(
        &job.owner,
        &job.record,
        Process::current().unwrap(),
        vec![],
        crate::core::telemetry::sha256_hex(incumbent_bytes),
        "b".repeat(64),
    )
    .unwrap();
    if finish == Finish::WatchLost {
        // Remove acknowledgement during the actual fast-forward, after its
        // first readiness check. Main moves, but the incumbent must stay up.
        std::fs::write(
            root.join(".git/fixture-watch"),
            attempt.dir.join("watch.ready").to_str().unwrap().to_owned() + "\n",
        )
        .unwrap();
        let hook = hooks.join("post-merge");
        std::fs::write(
            &hook,
            "#!/bin/sh\nIFS= read -r path < .git/fixture-watch\nmv \"$path\" \"$path.lost\"\n",
        )
        .unwrap();
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut helpers = Helpers {
        supervisor: waiting_helper(
            &attempt.dir,
            "supervisor.ready",
            if stop_failure {
                "callback-started"
            } else {
                "decision.json"
            },
        ),
        watch: None,
    };
    // An immediate transaction held in this fixture delays the authority
    // claim before Git. A deadline cannot leave a write queued behind it.
    let blocking = if finish == Finish::Deadline {
        Some(db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap())
    } else {
        None
    };
    let unready = matches!(finish, Finish::WatchExitsUnready | Finish::WatchNeverReady);
    let limit = if blocking.is_some() {
        Duration::from_millis(400)
    } else if finish == Finish::WatchNeverReady {
        // The readiness wait ends at the earlier of 30 s and the attempt's end.
        Duration::from_millis(1500)
    } else {
        Duration::from_secs(30)
    };
    let result = bridge
        .restart_attempt(
            &job,
            &attempt,
            db,
            tokio::time::Instant::now() + limit,
            &mut helpers,
            || {
                Ok(if unready {
                    silent_helper(
                        &attempt.dir,
                        "decision.json",
                        finish == Finish::WatchExitsUnready,
                    )
                } else {
                    waiting_helper(&attempt.dir, "watch.ready", "decision.json")
                })
            },
        )
        .await;
    if let Some(tx) = blocking {
        tx.rollback().await.unwrap();
    }
    let steps = job.record.milestones().unwrap();
    let has = |name: &str| steps.iter().any(|s| s.step == name);
    if matches!(finish, Finish::Go | Finish::Contended) || stop_failure {
        result.unwrap();
        assert_eq!(attempt.decision().unwrap(), Some(Verdict::Go));
        assert!(has("go") && bridge.restart_barrier.deals_parked());
        if !stop_failure {
            helpers.reap().await.unwrap();
        }
    } else {
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            error.contains(match finish {
                Finish::Deadline => "deadline",
                Finish::WatchExitsUnready => "ended before readiness",
                Finish::WatchNeverReady => "readiness cancelled or timed out",
                _ => "helpers lost before go",
            }),
            "{error}"
        );
        assert_eq!(attempt.decision().unwrap(), Some(Verdict::Abort));
        assert!(!has("go") && bridge.restart_barrier.admit().is_ok());
        if unready {
            assert!(!attempt.dir.join("watch.ready").exists());
        }
        assert!(helpers.supervisor.try_wait().unwrap().is_some());
        assert!(helpers
            .watch
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some());
    }
    let moved = !matches!(
        finish,
        Finish::Deadline | Finish::WatchExitsUnready | Finish::WatchNeverReady
    );
    assert_eq!(has("main-moving"), moved);
    assert_eq!(has("main-moved"), moved);
    assert_eq!(
        repo.git(&["rev-parse", "main"]),
        if moved { revision.commit } else { base }
    );
    let status = driver_rpc(
        &f.state,
        serde_json::json!({"action":"restart_status","restart_id":job.record.id}),
    )
    .await
    .unwrap();
    assert_eq!(
        status["result"]["fast_forward"],
        if moved {
            "target_confirmed"
        } else {
            "not_claimed"
        }
    );
    if stop_failure {
        if finish == Finish::StopMismatched {
            // A build in the user's checkout replaced the kept image.
            std::fs::write(root.join("target/release/bot-hq"), b"a later build").unwrap();
        }
        let id = job.record.id.clone();
        let signal = attempt.dir.join("callback-started");
        let (late_exit, allow_exit) = tokio::sync::oneshot::channel::<()>();
        let cleanup = async {
            assert!(bridge.restart_barrier.admit().is_err());
            std::fs::write(&signal, "").unwrap();
            if finish == Finish::StopStalls {
                allow_exit.await.unwrap();
                panic!("a recovered incumbent must not run the abandoned exit");
            }
        };
        tokio::time::timeout(
            Duration::from_secs(10),
            bridge.finish_restart_stop(job, attempt, helpers, cleanup),
        )
        .await
        .unwrap();
        assert!(signal.exists(), "shutdown callback was polled");
        if finish == Finish::StopStalls {
            assert!(late_exit.send(()).is_err(), "pending exit was cancelled");
        }
        assert!(bridge.restart_barrier.admit().is_ok());
        assert!(!crate::restart::record::Owner::is_held(local).unwrap());
        let cancel = driver_rpc(
            &f.state,
            serde_json::json!({"action":"restart_cancel","restart_id":id}),
        )
        .await
        .unwrap();
        assert_eq!(cancel["result"]["status"], "not_active");
        let stored = crate::restart::status::report(local, Some(&id), None).unwrap();
        assert_eq!(stored["outcome"], "stop-failed");
        if finish == Finish::StopMismatched {
            let failed = stored["milestones"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["step"] == "stop-failed")
                .unwrap()["detail"]
                .to_string();
            assert!(failed.contains("differs from the incumbent"), "{failed}");
        }
    } else {
        bridge.reopen_restart(&job.record.id).await;
        bridge.finish_restart_work(&job.record.id);
        drop(job);
    }
    f.end().await;
}

#[tokio::test]
async fn a_scheduled_restart_fast_forwards_then_authorizes_only_its_attempt() {
    scheduled_handover(Finish::Go).await;
}

#[tokio::test]
async fn a_request_waits_for_retention_holding_the_installation_lock() {
    scheduled_handover(Finish::Contended).await;
}

#[tokio::test]
async fn losing_helper_readiness_after_main_moves_aborts_and_reopens_admission() {
    scheduled_handover(Finish::WatchLost).await;
}

#[tokio::test]
async fn a_watch_that_ends_before_acknowledging_aborts_without_moving_main() {
    scheduled_handover(Finish::WatchExitsUnready).await;
}

#[tokio::test]
async fn a_watch_that_never_acknowledges_aborts_within_the_bound_without_moving_main() {
    scheduled_handover(Finish::WatchNeverReady).await;
}

#[tokio::test]
async fn a_slow_final_check_expires_before_moving_main_and_releases_the_barrier() {
    scheduled_handover(Finish::Deadline).await;
}

#[tokio::test]
async fn a_returned_shutdown_recovers_after_its_supervisor_exits() {
    scheduled_handover(Finish::StopReturns).await;
}

#[tokio::test]
async fn a_stalled_shutdown_is_cancelled_before_the_incumbent_accepts_work() {
    scheduled_handover(Finish::StopStalls).await;
}

#[tokio::test]
async fn an_incumbent_whose_image_was_replaced_reopens_within_a_bound() {
    scheduled_handover(Finish::StopMismatched).await;
}
