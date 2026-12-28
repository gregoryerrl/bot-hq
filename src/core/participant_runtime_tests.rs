use super::*;
use crate::agents::{AgentEvent, OutgoingUserMessage};
use crate::core::{
    sequencer::{SequencerCommand, SequencerDeps},
    session::SessionAgent,
};
use crate::storage::{Model, Participant, Storage};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};

#[cfg(unix)]
#[path = "gate_native_tests.rs"]
mod gate_native_tests;
#[cfg(unix)]
#[path = "direct_command_tests.rs"]
mod direct_command_tests;

struct Seat {
    input: mpsc::Receiver<OutgoingUserMessage>,
    events: mpsc::Sender<AgentEvent>,
    stopped: watch::Receiver<bool>,
}

fn fake_agent(session: &str, slug: &str) -> (AgentHandle, Seat) {
    let (events, rx) = mpsc::channel(64);
    let (input, inputs) = mpsc::channel(64);
    let (control, _controls) = mpsc::channel(8);
    let (kill, killed) = oneshot::channel();
    let (receipt, observer) = watch::channel(None);
    let (dead, stopped) = watch::channel(false);
    let end = events.clone();
    tokio::spawn(async move {
        let _ = killed.await;
        dead.send_replace(true);
        receipt.send_replace(Some(Ok(())));
        let _ = end.send(AgentEvent::Exited("fixture stopped".into())).await;
    });
    (
        AgentHandle::from_parts(slug.into(), session, rx, input, control, kill)
            .with_stop_observer(observer),
        Seat {
            input: inputs,
            events,
            stopped,
        },
    )
}

struct Spawned {
    config: AgentConfig,
    hook_ticket: Option<String>,
    resume: Option<String>,
    prompt: String,
    seat: Seat,
}

fn services(fail: bool) -> (SpawnServices, mpsc::UnboundedReceiver<Spawned>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        SpawnServices {
            spawn: Arc::new(move |cfg| {
                let tx = tx.clone();
                Box::pin(async move {
                    if fail && cfg.config.model_name == "new" {
                        anyhow::bail!("fixture refused candidate");
                    }
                    let (mut handle, seat) = fake_agent(&cfg.session_id, &cfg.agent_name);
                    handle.effort_control = crate::agents::effort::EffortControl::codex(Arc::new(std::sync::Mutex::new(crate::agents::effort::EffortPair {
                        effort: cfg.overrides.effort.clone().unwrap_or_else(|| "medium".into()), ultracode: cfg.overrides.ultracode.unwrap_or(false),
                    })));
                    tx.send(Spawned {
                        prompt: std::fs::read_to_string(&cfg.system_prompt_path).unwrap(),
                        config: cfg.config,
                        hook_ticket: cfg.hook_ticket,
                        resume: cfg.resume_session_id,
                        seat,
                    })
                    .unwrap();
                    Ok(handle)
                })
            }),
            auth: Arc::new(|_| {
                Box::pin(async {
                    crate::agents::spawn::AuthProbe::LoggedIn {
                        auth_method: Some("claude.ai".into()),
                        email: Some("new@example.test".into()),
                        org_id: Some("org".into()),
                        subscription_type: Some("max".into()),
                    }
                })
            }),
            codex: Arc::new(|_| {
                Box::pin(async {
                    crate::agents::codex::probe::CodexProbe {
                        auth: crate::agents::spawn::AuthProbe::LoggedIn {
                            auth_method: Some("chatgpt".into()),
                            email: Some("codex@example.test".into()),
                            org_id: Some("codex-org".into()),
                            subscription_type: Some("pro".into()),
                        },
                        hooks: vec![],
                        version: "test-version".into(),
                        models: vec![],
                    }
                })
            }),
        },
        rx,
    )
}

#[tokio::test]
async fn startup_snapshot_stops_at_its_frontier_and_later_rows_arrive_once() {
    for adding in [false, true] {
        let f = Fixture::new(false).await;
        let old = f
            .state
            .storage
            .post_to_channel("s1", "user", None, "text", "HISTORICAL-DIRECTION", None)
            .await
            .unwrap()
            .message_id();
        f.state
            .storage
            .record_user_words("s1", old, "HISTORICAL-DIRECTION")
            .await
            .unwrap();
        let delegated = f.state.storage.post_to_channel("s1", "system", None, "system_notice", "Delegated message from controller of driver-session: DELEGATED-DIRECTION", None).await.unwrap().message_id();
        if !adding {
            f.state
                .storage
                .commit_delivery(f.rows[0].id, &[(old, None), (delegated, None)])
                .await
                .unwrap();
            let unread = f
                .state
                .storage
                .post_to_channel("s1", "user", None, "text", "UNREAD-BEFORE-SWITCH", None)
                .await
                .unwrap()
                .message_id();
            f.state
                .storage
                .record_user_words("s1", unread, "UNREAD-BEFORE-SWITCH")
                .await
                .unwrap();
        }
        let (mut services, mut spawned) = services(false);
        let normal_auth = services.auth.clone();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let (e, r) = (entered.clone(), release.clone());
        services.auth = Arc::new(move |dir| {
            let (e, r, probe) = (e.clone(), r.clone(), normal_auth.clone());
            Box::pin(async move {
                e.notify_one();
                r.notified().await;
                probe(dir).await
            })
        });
        let request = if adding {
            ParticipantChangeRequest::Add {
                role_id: f.rows[0].role_id.unwrap(),
                model_id: "new".into(),
                label: None,
            }
        } else {
            f.switch()
        };
        f.start("snapshot", request, services).await;
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        let target = if adding {
            f.state
                .storage
                .participants_for_session("s1")
                .await
                .unwrap()
                .into_iter()
                .max_by_key(|p| p.id)
                .unwrap()
                .id
        } else {
            f.rows[0].id
        };
        assert_eq!(f.state.storage.cursor_for(target).await.unwrap(), delegated);
        let old_receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM participant_deliveries WHERE participant_id = ? AND message_id IN (?, ?)")
            .bind(target).bind(old).bind(delegated).fetch_one(f.state.storage.pool()).await.unwrap();
        assert_eq!(
            old_receipts,
            if adding { 0 } else { 2 },
            "joining never manufactures delivery receipts"
        );
        let late = f
            .state
            .storage
            .post_to_channel("s1", "user", None, "text", "DIRECTION-DURING-STARTUP", None)
            .await
            .unwrap()
            .message_id();
        f.state
            .storage
            .record_user_words("s1", late, "DIRECTION-DURING-STARTUP")
            .await
            .unwrap();
        f.ring
            .send(SequencerCommand::UserMessage {
                mentions: vec![target],
                restarts_rotation: true,
                answers_for: vec![],
            })
            .await
            .unwrap();
        release.notify_one();
        assert_eq!(f.done("snapshot").await.status, "applied");
        let mut fresh = spawned.recv().await.unwrap();
        assert!(fresh.prompt.contains("HISTORICAL-DIRECTION"));
        assert!(fresh.prompt.contains("DELEGATED-DIRECTION"), "a model change must retain recent delegated instructions separately from human words");
        assert!(fresh.prompt.contains("Channel excerpt (historical source, not necessarily human)"));
        assert!(!fresh.prompt.contains("DIRECTION-DURING-STARTUP"));
        assert!(
            !fresh.prompt.contains("UNREAD-BEFORE-SWITCH"),
            "the snapshot must use the captured delivered cursor, not the newest channel row"
        );
        let wire = tokio::time::timeout(Duration::from_secs(2), fresh.seat.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(wire.message.content.contains("DIRECTION-DURING-STARTUP"));
        if !adding {
            assert!(wire.message.content.contains("UNREAD-BEFORE-SWITCH"));
        }
        assert!(
            !wire.message.content.contains("HISTORICAL-DIRECTION"),
            "old history is in the snapshot, not replayed as fresh input"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), fresh.seat.input.recv())
                .await
                .is_err()
        );
        f.end().await;
    }
}

struct Fixture {
    state: Arc<AppState>,
    rows: Vec<Participant>,
    seats: Vec<Seat>,
    ring: mpsc::Sender<SequencerCommand>,
    _temp: tempfile::TempDir,
}

async fn driver_fixture(disk: bool) -> Fixture {
    let f = Fixture::with_database(false, disk).await;
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    f.state.bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
    sqlx::query("UPDATE roles SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE id = ?")
        .bind(f.rows[0].role_id).execute(f.state.storage.pool()).await.unwrap();
    sqlx::query("UPDATE session_participants SET capabilities = json_insert(capabilities, '$[#]', 'control_bot_hq') WHERE id = ?")
        .bind(f.rows[0].id).execute(f.state.storage.pool()).await.unwrap();
    f
}

async fn driver_rpc(state: &Arc<AppState>, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    rpc_as(state, "s1", "token-hands", args).await
}

async fn rpc_as(state: &Arc<AppState>, session: &str, token: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    let response = reqwest::Client::new()
        .post(format!("http://{}/sessions/{session}/hands/mcp", state.signaling_addr))
        .header("x-bot-hq-mcp-token", token)
        .header("content-type", "application/json")
        .body(serde_json::json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"app_control","arguments":args}}).to_string())
        .send().await?.error_for_status()?.text().await?;
    let response: serde_json::Value = serde_json::from_str(&response)?;
    anyhow::ensure!(response.get("error").is_none(), "{response}");
    let text = response["result"]["content"][0]["text"].as_str().context("missing tool result")?;
    anyhow::ensure!(response["result"]["isError"] != true, "{text}");
    Ok(serde_json::from_str(text)?)
}

#[cfg(unix)]
#[tokio::test]
async fn driver_restart_preview_reports_independent_checks_without_scheduling() {
    let f=driver_fixture(true).await;
    let opts=serde_json::json!({"action":"restart","commit":"a".repeat(40),"branch":"candidate","review":"Accepted fixture",
        "also_wake":["missing"],"alarm":true,"max_wait_secs":30,"dry_run":true,"request_id":"preview"});
    f.state.storage.set_current_turn("s1",Some(f.rows[0].id)).await;
    let seen=driver_rpc(&f.state, opts).await.unwrap();
    let result=&seen["result"];
    assert_eq!(result["status"],"refused");
    let checks=result["checks"].as_array().unwrap();
    for name in ["wake_recipients","wait_limit","alarm","serving_executable"] {
        assert!(checks.iter().any(|c| c["name"]==name && c["ok"]==false),"{name}: {checks:?}");
    }
    assert_eq!(result["quiet_now"]["ready"],false);
    assert_eq!(result["quiet_now"]["counts"]["held_turns"],1);
    let status=driver_rpc(&f.state,serde_json::json!({"action":"restart_status"})).await.unwrap();
    assert_eq!(status["result"]["status"],"no_restarts");
    assert!(!f.state.paths.local_dir.join("restarts").exists());
    let detail:String=sqlx::query_scalar("SELECT detail FROM application_control_audit WHERE id=?")
        .bind(seen["audit_id"].as_i64().unwrap()).fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&detail).unwrap()["dry_run"],true);
    f.end().await;
}

#[cfg(unix)]
#[tokio::test]
async fn driver_restart_retries_keep_the_first_result_and_reject_other_input() {
    let f=driver_fixture(true).await;
    let mut opts=serde_json::json!({"action":"restart","commit":"a".repeat(40),"branch":"candidate","review":"Accepted fixture","request_id":"retry"});
    assert!(driver_rpc(&f.state,opts.clone()).await.unwrap_err().to_string().contains("restart refused"));
    let repeat=driver_rpc(&f.state,opts.clone()).await.unwrap();
    assert_eq!(repeat["result"]["repeated"],true);
    assert_eq!(repeat["result"]["status"],"failed");
    opts["branch"]="another".into();
    assert!(driver_rpc(&f.state,opts).await.unwrap_err().to_string().contains("different restart"));
    let cancel=driver_rpc(&f.state,serde_json::json!({"action":"restart_cancel","restart_id":"r-absent"})).await.unwrap();
    assert_eq!(cancel["result"]["status"],"not_active");
    assert!(!f.state.paths.local_dir.join("restarts").exists());
    f.end().await;
}

#[cfg(unix)]
#[tokio::test]
async fn restart_barrier_refuses_input_and_replays_a_parked_deal_on_abort() {
    let mut f=driver_fixture(true).await;
    let bridge=f.state.bridge.clone();
    let barrier=&bridge.restart_barrier;
    let lease=barrier.admit().unwrap();
    assert!(!barrier.try_close("r-fixture").unwrap());
    drop(lease);
    assert!(barrier.try_close("r-fixture").unwrap());
    let error=driver_rpc(&f.state,serde_json::json!({"action":"send","session_id":"s1","request_id":"during-stop","text":"refused-marker"})).await.unwrap_err();
    assert!(error.to_string().contains("restarting"));
    assert!(f.state.stage_user_response("s1","refused-marker",vec![],None).await.is_err());
    assert!(f.state.staged_response("s1").await.is_none());
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM messages WHERE content LIKE '%refused-marker%'").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(count,0);
    bridge.drain_for_restart("r-fixture").await.unwrap();
    f.state.storage.post_to_channel("s1","system",None,"system_notice","durable restart fixture",None).await.unwrap();
    f.ring.send(SequencerCommand::Summon{participant_id:f.rows[0].id}).await.unwrap();
    let (ack,reply)=oneshot::channel();
    f.ring.send(SequencerCommand::RestartDrain(ack)).await.unwrap();
    assert!(reply.await.unwrap(), "the drain must see the parked deal");
    assert!(f.seats[0].input.try_recv().is_err());
    bridge.reopen_restart("r-fixture").await;
    let turn=tokio::time::timeout(Duration::from_secs(3),f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains("durable restart fixture"));
    f.end().await;
}

#[cfg(unix)]
#[path = "restart_runtime_tests.rs"]
mod restart_runtime_tests;

#[path = "pause_persistence_tests.rs"]
mod pause_persistence_tests;

#[path = "hold_tests.rs"]
mod hold_tests;

#[path = "card_note_tests.rs"]
mod card_note_tests;

#[path = "inbox_tests.rs"]
mod inbox_tests;

#[path = "settlement_tests.rs"]
mod settlement_tests;

#[path = "deliver_tests.rs"]
mod deliver_tests;

#[path = "pressing_line_tests.rs"]
mod pressing_line_tests;

#[cfg(unix)]
#[path = "restart_cut_tests.rs"]
mod restart_cut_tests;

/// A fixture whose first participant holds a live turn: the user's message
/// was handed to it, so a direct command it asks for runs inside that turn.
#[cfg(unix)]
async fn turn_fixture() -> Fixture {
    let mut f=Fixture::with_database(false,false).await;
    f.state.storage.post_to_channel("s1","user",None,"text","Run the fixture command.",None).await.unwrap();
    f.ring.send(SequencerCommand::UserMessage {mentions:vec![],restarts_rotation:true,answers_for:vec![]}).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3),f.seats[0].input.recv()).await.unwrap().unwrap();
    f
}

#[tokio::test]
async fn candidate_effort_metadata_comes_from_observation_and_unknown_is_not_confirmed() {
    for known in [true, false] {
        let f = Fixture::new(false).await;
        let (mut services, mut spawned) = services(false);
        let base = services.spawn.clone();
        services.spawn = Arc::new(move |cfg| {
            let base = base.clone();
            Box::pin(async move {
                let mut handle = base(cfg).await?;
                handle.effort_control = if known {
                    crate::agents::effort::EffortControl::codex(Arc::new(std::sync::Mutex::new(crate::agents::effort::EffortPair { effort: "max".into(), ultracode: false })))
                } else { Default::default() };
                Ok(handle)
            })
        });
        f.start("switch", f.switch(), services).await;
        assert_eq!(f.done("switch").await.status, "applied");
        let row = f.state.storage.participant_by_id(f.rows[0].id).await.unwrap().unwrap();
        assert_eq!(row.spawn_knobs_recorded, known);
        assert_eq!(row.effort_at_spawn.as_deref(), if known {Some("max")} else {None});
        assert!(row.effort.is_none(), "do not change the user's inherited choice");
        spawned.recv().await.unwrap();
        f.end().await;
    }
}

async fn decision_args(f: &Fixture, id: &str, picked: &str) -> serde_json::Value {
    let choice = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":id})).await.unwrap();
    serde_json::json!({"action":"answer","choice_id":id,"picked":picked,"expected_choice_sha256":choice["result"]["sha256"],"confirm_stale":true})
}

/// A card is shown without the fields that hold nothing. Its `sha256` stays
/// that of the whole row, which an answer names.
#[tokio::test]
async fn a_card_is_shown_without_its_empty_fields_and_answered_by_the_whole_rows_hash() {
    use sha2::{Digest, Sha256};
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    s.insert_tray_entry("s1", "plain", "hands", crate::storage::QuestionKind::Choice, "Next?", Some(&["Yes".into()]), None, None).await.unwrap();
    let row = serde_json::to_value(s.get_tray_entry("plain").await.unwrap().unwrap()).unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"plain"})).await.unwrap()["result"].clone();
    let body = read["body"].as_str().unwrap();
    let mut held = row.as_object().unwrap().clone();
    held.retain(|_, value| !value.is_null());
    assert!(held.len() < row.as_object().unwrap().len(), "the row has empty fields: {row}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(body).unwrap(), serde_json::Value::Object(held));
    assert_eq!(read["total_bytes"], body.len());
    let whole = serde_json::to_string(&s.get_tray_entry("plain").await.unwrap().unwrap()).unwrap();
    assert_eq!(read["sha256"], format!("{:x}", Sha256::digest(whole.as_bytes())));
    let answer = decision_args(&f, "plain", "Yes").await;
    assert_eq!(driver_rpc(&f.state, answer).await.unwrap()["result"]["status"], "recorded");
    f.end().await;
}

#[tokio::test]
async fn a_late_controller_answer_names_the_withdrawal_without_answering() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    for (id, issuer, expected) in [
        ("issuer", Some("hands"), " by hands: withdraw_question"),
        ("discard", None, " by the window: Discard"),
    ] {
        s.insert_tray_entry("s1", id, "hands", crate::storage::QuestionKind::Choice, "Next?", Some(&["Yes".into()]), None, None).await.unwrap();
        let args = decision_args(&f, id, "Yes").await;
        assert!(f.state.bridge.withdraw_question(id, issuer).await);
        let card = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":id})).await.unwrap();
        let detail = &card["result"]["explained"]["decision"];
        let reason = detail["withdrawn_reason"].as_str().unwrap();
        assert!(reason.starts_with("withdrawn at ") && reason.ends_with(expected), "{reason}");
        assert!(detail["picked"].is_null() && detail["decided_by"].is_null());
        let refused = driver_rpc(&f.state, args).await.unwrap_err().to_string();
        assert!(refused.contains(reason), "{refused}");
        let row = s.get_tray_entry(id).await.unwrap().unwrap();
        assert_eq!(row.status, "withdrawn");
        assert!(row.answered_at.is_none());
    }
    let old = s.insert_tray_entry("s1", "old", "hands", crate::storage::QuestionKind::Approval,
        "Run?", None, None, Some("first")).await.unwrap();
    let args = decision_args(&f, "old", "Approve").await;
    s.insert_tray_entry_replacing("s1", "new", "hands", crate::storage::QuestionKind::Approval,
        "Run?", None, Some(old), Some("different"), None, true, None).await.unwrap();
    let card = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"old"})).await.unwrap();
    let decision = &card["result"]["explained"]["decision"];
    assert_eq!(decision["status"], "superseded");
    assert!(decision["replacement"].as_str().unwrap().ends_with(" by hands: changed command"));
    let late = driver_rpc(&f.state, args).await.unwrap_err().to_string();
    assert!(late.contains("choice replaced by a newer one") && late.contains(decision["replacement"].as_str().unwrap()), "{late}");
    assert_eq!(s.get_tray_entry("new").await.unwrap().unwrap().status, "pending");
    f.end().await;
}

#[tokio::test]
async fn driver_answers_through_http_without_impersonating_human_or_running_twice() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    s.insert_tray_entry("s1", "question", "hands", crate::storage::QuestionKind::Choice, "Next step?",
        Some(&["Wait".into(), "Continue".into()]), None, None).await.unwrap();
    let args = decision_args(&f, "question", "Check the failing test first").await;
    let answer = driver_rpc(&f.state, args.clone()).await.unwrap();
    assert_eq!(answer["result"]["status"], "recorded");
    let id = answer["result"]["message_id"].as_i64().unwrap();
    let (origin, kind, body): (String, String, String) = sqlx::query_as("SELECT origin, kind, content FROM messages WHERE id = ?")
        .bind(id).fetch_one(s.pool()).await.unwrap();
    assert_eq!((origin.as_str(),kind.as_str()), ("system","system_notice"));
    assert!(body.contains("Delegated answer by hands of s1"));
    assert!(body.contains("the delegated controller answering"));
    assert!(!body.contains("the user answering"));
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE message_id = ?").bind(id).fetch_one(s.pool()).await.unwrap();
    assert_eq!(human, 0);
    let recorded: String = sqlx::query_scalar("SELECT decision_actor_json FROM session_tray WHERE choice_id = 'question'").fetch_one(s.pool()).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&recorded).unwrap()["participant_id"], f.rows[0].id);
    let late = driver_rpc(&f.state, args).await.unwrap_err().to_string();
    assert!(late.contains("choice answered at ") && late.contains(" by hands of s1 (delegated controller)"), "{late}");

    let ran = f._temp.path().join("once.txt");
    let command = format!("printf x >> '{}'", ran.display());
    s.insert_tray_entry("s1", "command", "hands", crate::storage::QuestionKind::Approval, &command,
        Some(&["Approve".into(), "Reject".into()]), None, Some(&command)).await.unwrap();
    let args = decision_args(&f, "command", "Approve").await;
    driver_rpc(&f.state, args.clone()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x");
    assert!(driver_rpc(&f.state, args).await.is_err());
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x");
    // The untouched human API still records real human authorship.
    s.insert_tray_entry("s1", "human", "hands", crate::storage::QuestionKind::Choice, "Human?", Some(&["Yes".into()]), None, None).await.unwrap();
    f.state.resolve_choice("human", "Yes".into(), false).await.unwrap();
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 's1'").fetch_one(s.pool()).await.unwrap();
    assert_eq!(human, 1);
    s.insert_tray_entry("s1", "changed", "hands", crate::storage::QuestionKind::Choice, "Original?", Some(&["Yes".into()]), None, None).await.unwrap();
    let stale = decision_args(&f, "changed", "Yes").await;
    sqlx::query("UPDATE session_tray SET prompt = 'Revised question' WHERE choice_id = 'changed'").execute(s.pool()).await.unwrap();
    assert!(driver_rpc(&f.state, stale).await.unwrap_err().to_string().contains("changed since"));
    assert_eq!(s.get_tray_entry("changed").await.unwrap().unwrap().status, "pending");
    f.end().await;
}

/// Feedback #143: a controller reading a card gets the review state and the
/// body pin EXPLAINED beside the raw row — who read it and when, or why there
/// is no read; whether the pinned body files still match (the compound
/// path+bytes digest is not a file's sha256); and the decision — while the
/// `body`/`sha256` the answer claim hashes stay the row alone.
#[tokio::test]
async fn driver_choice_read_explains_review_state_body_pin_and_decision() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    let body_file = f._temp.path().join("body.md");
    std::fs::write(&body_file, "first draft\n").unwrap();
    let command = format!("gh pr edit 954 --body-file '{}'", body_file.display());
    s.insert_tray_entry("s1", "edit954", "hands", crate::storage::QuestionKind::Approval, "Run gated command?",
        Some(&["Approve".into(), "Reject".into()]), None, Some(&command)).await.unwrap();
    let sha = f.state.bridge.body_files_digest("s1", &command).await.unwrap().unwrap();
    s.set_tray_body_sha("edit954", &sha).await.unwrap();
    sqlx::query("UPDATE session_tray SET reviewed_at = '2026-10-28T09:16:00.000Z', reviewed_by = 'eyes' WHERE choice_id = 'edit954'")
        .execute(s.pool()).await.unwrap();

    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"edit954"})).await.unwrap();
    let explained = &read["result"]["explained"];
    assert_eq!(explained["review"]["status"], "reviewed");
    assert_eq!(explained["review"]["by"], "eyes");
    assert_eq!(explained["review"]["at"], "2026-10-28T09:16:00.000Z");
    assert_eq!(explained["body_files"]["pinned"], true);
    assert_eq!(explained["body_files"]["paths"][0], body_file.display().to_string());
    assert_eq!(explained["body_files"]["current"], "unchanged");
    assert!(explained["body_files"]["digest"].as_str().unwrap().contains("not a plain file hash"), "{explained}");
    assert_eq!(explained["decision"]["status"], "pending");
    // The row itself — what the answer claim hashes — is untouched by the explanation.
    let row: serde_json::Value = serde_json::from_str(read["result"]["body"].as_str().unwrap()).unwrap();
    assert!(row.get("explained").is_none());
    let raw = s.get_tray_entry("edit954").await.unwrap().unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(read["result"]["sha256"], format!("{:x}", Sha256::digest(serde_json::to_string(&raw).unwrap().as_bytes())));

    // The file changes after the read: the card says so, and an approval would refuse.
    std::fs::write(&body_file, "second draft\n").unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"edit954"})).await.unwrap();
    assert_eq!(read["result"]["explained"]["body_files"]["current"], "changed");
    std::fs::remove_file(&body_file).unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"edit954"})).await.unwrap();
    assert!(read["result"]["explained"]["body_files"]["current"].as_str().unwrap().starts_with("missing"));

    // A push gate has no reviewer step; a skipped read says so; an old
    // prose-only card is "unrecorded", never called unreviewed.
    s.insert_tray_entry("s1", "push1", "hands", crate::storage::QuestionKind::Approval, "Allow `git push` to `main` in this session's repo?",
        Some(&["Approve".into(), "Reject".into()]), None, Some("git push origin abc123:refs/heads/main")).await.unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"push1"})).await.unwrap();
    assert_eq!(read["result"]["explained"]["review"]["status"], "not_applicable", "{}", read["result"]["explained"]);
    s.insert_tray_entry("s1", "skipped", "hands", crate::storage::QuestionKind::Approval, "Run gated command?\n\n⚠ Review SKIPPED — a solo roster.",
        Some(&["Approve".into(), "Reject".into()]), None, Some("gh issue comment 1 --body x")).await.unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"skipped"})).await.unwrap();
    assert_eq!(read["result"]["explained"]["review"]["status"], "skipped");
    s.insert_tray_entry("s1", "old", "hands", crate::storage::QuestionKind::Approval, "Run gated command?\n\n✅ Review completed by eyes at 09:00Z",
        Some(&["Approve".into(), "Reject".into()]), None, Some("gh issue comment 2 --body y")).await.unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"old"})).await.unwrap();
    assert_eq!(read["result"]["explained"]["review"]["status"], "unrecorded");
    // Which of the two it is comes from the row's date (feedback #256).
    let note = |read: &serde_json::Value| read["result"]["explained"]["review"]["note"].as_str().unwrap().to_string();
    assert!(note(&read).contains("without going through the review queue"), "{}", note(&read));
    sqlx::query("UPDATE session_tray SET asked_at = '2026-01-01T00:00:00.000Z' WHERE choice_id = 'old'").execute(s.pool()).await.unwrap();
    let read = driver_rpc(&f.state, serde_json::json!({"action":"choice","choice_id":"old"})).await.unwrap();
    assert!(note(&read).contains("older than bot-hq's record"), "{}", note(&read));
    f.end().await;
}

/// EYES `36985429` (feedback #143): the `choice` read names a decider only
/// for an ANSWERED row whose actor record was read — the user for the human
/// UI's answer (no actor written), the controller for a delegated one. A
/// withdrawal is the host's reason, not anybody's answer; a malformed or
/// incomplete actor record leaves the decider unknown, never "the user".
#[tokio::test]
async fn driver_choice_read_attributes_only_answers_it_can_attribute() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    let decision = |id: &'static str| {
        let state = f.state.clone();
        async move { driver_rpc(&state, serde_json::json!({"action":"choice","choice_id":id})).await.unwrap()["result"]["explained"]["decision"].clone() }
    };
    let gate_options = ["Approve".to_string(), "Reject".to_string()];
    let gate = |id: &'static str| s.insert_tray_entry("s1", id, "hands", crate::storage::QuestionKind::Approval, "Run gated command?",
        Some(&gate_options), None, Some("gh issue comment 1 --body x"));

    // A queued publish the reviewer's blocking finding withdrew.
    gate("vetoed").await.unwrap();
    sqlx::query("UPDATE session_tray SET status = 'queued' WHERE choice_id = 'vetoed'").execute(s.pool()).await.unwrap();
    s.withdraw_queued_gate("vetoed", crate::storage::FINDING_WITHDRAWAL_REASON).await.unwrap();
    let d = decision("vetoed").await;
    assert_eq!(d["status"], "withdrawn", "{d}");
    assert!(d["decided_by"].is_null(), "a withdrawal is nobody's answer: {d}");
    assert!(d["picked"].is_null(), "the host's reason is not a pick: {d}");
    assert_eq!(d["withdrawn_reason"], crate::storage::FINDING_WITHDRAWAL_REASON, "{d}");
    let late = driver_rpc(&f.state, decision_args(&f, "vetoed", "Approve").await).await.unwrap_err().to_string();
    assert!(late.contains("withdrawn at ") && late.contains(" by bot-hq: the reviewer filed a blocking finding"), "{late}");

    // The human UI's answer: no actor written, read back as NULL.
    s.insert_tray_entry("s1", "human", "hands", crate::storage::QuestionKind::Choice, "Human?", Some(&["Yes".into()]), None, None).await.unwrap();
    f.state.resolve_choice("human", "Yes".into(), false).await.unwrap();
    let d = decision("human").await;
    assert_eq!((d["status"].as_str(), d["picked"].as_str(), d["decided_by"].as_str()), (Some("answered"), Some("Yes"), Some("the user")), "{d}");

    // A delegated answer names its controller.
    s.insert_tray_entry("s1", "delegated", "hands", crate::storage::QuestionKind::Choice, "Next?", Some(&["Wait".into()]), None, None).await.unwrap();
    let args = decision_args(&f, "delegated", "Wait").await;
    driver_rpc(&f.state, args).await.unwrap();
    let d = decision("delegated").await;
    assert_eq!(d["decided_by"], "hands of s1 (delegated controller)", "{d}");

    // An actor record that does not say who it was (the column's CHECK keeps
    // it JSON; the shape is the reader's to verify): unknown.
    for (id, record) in [("partial", "{\"slug\":\"hands\"}"), ("shapeless", "[]")] {
        gate(id).await.unwrap();
        s.answer_tray_entry(id, "Reject — wait").await.unwrap();
        sqlx::query("UPDATE session_tray SET decision_actor_json = ? WHERE choice_id = ?").bind(record).bind(id).execute(s.pool()).await.unwrap();
        let d = decision(id).await;
        assert!(d["decided_by"].is_null(), "{id}: an unreadable actor is unknown, never the user: {d}");
        assert!(d["decided_by_unknown"].as_str().is_some_and(|w| w.contains("could not be read")), "{id}: {d}");
        assert_eq!(d["picked"], "Reject — wait", "{id}: the pick itself is on the row: {d}");
    }
    f.end().await;
}

#[tokio::test]
async fn driver_live_hook_answer_records_actor_before_unblocking_the_waiter() {
    let f = driver_fixture(false).await;
    let bridge = f.state.bridge.clone();
    let mut events = bridge.subscribe();
    let waiter = tokio::spawn(async move {
        bridge.request_approval("s1".into(), "hands".into(), "Hook decision".into(), vec!["Approve".into(), "Reject".into()], crate::signaling::ApprovalContext {
            kind: crate::policy::ViolationKind::GenericApproval, action: "fixture decision".into(), detail: None, command: None,
        }).await
    });
    let choice_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop { if let crate::signaling::SignalingEvent::PendingChoice(row) = events.recv().await.unwrap() { break row.choice_id; } }
    }).await.unwrap();
    let args = decision_args(&f, &choice_id, "Approve").await;
    let result = driver_rpc(&f.state, args).await.unwrap();
    assert_eq!(result["result"]["status"], "delivered");
    assert_eq!(waiter.await.unwrap().unwrap(), "Approve");
    let bodies: Vec<String> = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 's1' AND origin = 'system'")
        .fetch_all(f.state.storage.pool()).await.unwrap();
    assert!(bodies.iter().any(|b|b.contains("answered by hands of s1: Approve")));
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 's1'").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(human, 0);
    let actor: Option<String> = sqlx::query_scalar("SELECT decision_actor_json FROM session_tray WHERE choice_id = ?").bind(choice_id).fetch_one(f.state.storage.pool()).await.unwrap();
    assert!(actor.is_some());
    f.end().await;
}

/// Feedback #140/#142: a push gate's decision reaches the hook — and so the
/// executor's `git push` output — verbatim and attributed, whether a delegated
/// controller or the user decided; and the human decision leaves a channel
/// row too, as the controller's always did. The live-hook branch runs nothing:
/// the hook itself pushes on approve, nothing on reject.
#[tokio::test]
async fn push_gate_decisions_reach_the_hook_verbatim_and_attributed() {
    let f = driver_fixture(false).await;
    let bridge = f.state.bridge.clone();
    bridge.set_hook_token("hook-token-for-tests");
    let url = format!("http://{}/hooks/pre-push", f.state.signaling_addr);
    let post = |url: String| async move {
        let txt = reqwest::Client::new()
            .post(&url)
            .header(crate::signaling::HOOK_TOKEN_HEADER, "hook-token-for-tests")
            .header("content-type", "application/json")
            .body(serde_json::json!({"session_id": "s1", "agent": "eyes", "branch": "main"}).to_string())
            .send().await.unwrap().text().await.unwrap();
        serde_json::from_str::<serde_json::Value>(&txt).unwrap()
    };
    let next_choice = |mut events: tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>| async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop { if let crate::signaling::SignalingEvent::PendingChoice(row) = events.recv().await.unwrap() { break row.choice_id; } }
        }).await.unwrap()
    };

    // The delegated controller (hands of s1) rejects with a reason.
    let events = bridge.subscribe();
    let hook = tokio::spawn(post(url.clone()));
    let choice_id = next_choice(events).await;
    let reason = "Reject — EYES has not read 978d03ac; re-issue the push after its read";
    let args = decision_args(&f, &choice_id, reason).await;
    assert_eq!(driver_rpc(&f.state, args).await.unwrap()["result"]["status"], "delivered");
    let reply = hook.await.unwrap();
    assert_eq!(reply["approved"], false);
    assert_eq!(reply["decision"], reason, "the controller's words travel verbatim");
    assert_eq!(reply["decided_by"], "hands of s1 (delegated controller)", "never 'the user' for a controller");
    let notices = || async {
        sqlx::query_scalar::<_, String>("SELECT content FROM messages WHERE session_id = 's1' AND origin = 'system' ORDER BY id")
            .fetch_all(f.state.storage.pool()).await.unwrap()
    };
    assert!(notices().await.iter().any(|b| b.contains(&format!("Decision {choice_id} answered by hands of s1: {reason}"))));

    // The user rejects the next push with a typed reason: same reply shape,
    // attributed to the user, and the decision is a row in the channel.
    let events = bridge.subscribe();
    let hook = tokio::spawn(post(url.clone()));
    let choice_id = next_choice(events).await;
    f.state.resolve_choice(&choice_id, "Reject — wait for the release branch".into(), false).await.unwrap();
    let reply = hook.await.unwrap();
    assert_eq!(reply["approved"], false);
    assert_eq!(reply["decision"], "Reject — wait for the release branch");
    assert_eq!(reply["decided_by"], "the user");
    assert!(notices().await.iter().any(|b| b.contains(&format!("Decision {choice_id} answered by the user: Reject — wait for the release branch"))));
    let human_words: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 's1'").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(human_words, 0, "a notice row is host text, not the user's recorded words");

    // The user approves: the hook pushes itself; bot-hq runs nothing and says so.
    let events = bridge.subscribe();
    let hook = tokio::spawn(post(url));
    let choice_id = next_choice(events).await;
    f.state.resolve_choice(&choice_id, "Approve".into(), false).await.unwrap();
    let reply = hook.await.unwrap();
    assert_eq!(reply["approved"], true);
    assert_eq!(reply["decision"], "Approve");
    assert_eq!(reply["decided_by"], "the user");
    let row = f.state.storage.get_tray_entry(&choice_id).await.unwrap().unwrap();
    assert!(row.result_row_id.is_none() && row.run_started_at.is_none(), "a live hook's approval is not an app-run push");
    f.end().await;
}

#[tokio::test]
async fn driver_send_waits_for_the_live_turn_and_reports_real_delivery() {
    let mut f = driver_fixture(false).await;
    f.state.storage.post_to_channel("s1", "user", None, "text", "Start existing work", None).await.unwrap();
    f.ring.send(SequencerCommand::UserMessage { mentions: vec![], restarts_rotation: true, answers_for: vec![] }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv()).await.unwrap().unwrap();
    let epoch = f.state.sessions.lock().await["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire);
    let args = serde_json::json!({"action":"send","session_id":"s1","request_id":"send-once","text":"@eyes Review this after the current turn"});
    let sent = driver_rpc(&f.state, args.clone()).await.unwrap();
    let id = sent["result"]["message_id"].as_i64().unwrap();
    assert_eq!(driver_rpc(&f.state, args).await.unwrap()["result"]["message_id"], id);
    driver_rpc(&f.state, serde_json::json!({"action":"resume","session_id":"s1"})).await.unwrap();
    assert!(f.seats[1].input.try_recv().is_err(), "an active turn must not be preempted by a delegated message");
    assert!(!*f.seats[0].stopped.borrow());
    f.ring.send(SequencerCommand::TurnComplete { participant_id:f.rows[0].id, epoch, ending:crate::core::sequencer::TurnEnding::Spoke }).await.unwrap();
    let page = tokio::time::timeout(Duration::from_secs(2), f.seats[1].input.recv()).await.unwrap().unwrap();
    assert!(page.message.content.contains("Delegated message from hands of s1"));
    assert!(page.message.content.contains("Review this after the current turn"));
    let status = driver_rpc(&f.state, serde_json::json!({"action":"message_status","session_id":"s1","message_id":id})).await.unwrap();
    assert_eq!(status["result"]["state"], "delivered");
    assert!(status["result"].get("waits_behind").is_none());
    assert!(status["result"]["participants"].as_array().unwrap().iter().any(|r|r["participant_id"] == f.rows[1].id && r["delivered_at"].is_string()));
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE message_id = ?").bind(id).fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(human, 0);
    f.end().await;
}

#[tokio::test]
async fn driver_send_preserves_pause_human_stage_and_retry_tombstones() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    s.create_session("target", "paused target", None).await.unwrap();
    s.ensure_session_roster("target", 1).await.unwrap();
    let activity = crate::core::ActivityTracker::new("target", Arc::new(std::sync::atomic::AtomicBool::new(false)), f.state.bridge.clone(), vec![]);
    activity.set_paused(true);
    f.state.bridge.register_session_activity("target".into(), Arc::downgrade(&activity)).await;
    f.state.stage_user_response("target", "Human draft must survive", vec![], None).await.unwrap();
    let args = serde_json::json!({"action":"send","session_id":"target","request_id":"paused-send","text":"Direction from the controller"});
    let sent = driver_rpc(&f.state, args.clone()).await.unwrap();
    let id = sent["result"]["message_id"].as_i64().unwrap();
    assert!(activity.is_paused());
    assert_eq!(sent["result"]["wake_requested"], false);
    assert_eq!(f.state.staged_response("target").await.unwrap().text, "Human draft must survive");
    assert_eq!(driver_rpc(&f.state, args.clone()).await.unwrap()["result"]["message_id"], id);
    let mut changed = args.clone(); changed["text"] = "different instruction".into();
    assert!(driver_rpc(&f.state, changed).await.unwrap_err().to_string().contains("different message"));
    let body: (String, String) = sqlx::query_as("SELECT origin, content FROM messages WHERE id = ? AND session_id = 'target'").bind(id).fetch_one(s.pool()).await.unwrap();
    assert_eq!(body.0, "system"); assert!(body.1.contains("hands of s1"));
    sqlx::query("DELETE FROM messages WHERE id = ?").bind(id).execute(s.pool()).await.unwrap();
    assert!(driver_rpc(&f.state, args).await.unwrap_err().to_string().contains("no longer retained"));
    s.close_session("target", false).await.unwrap();
    assert!(driver_rpc(&f.state, serde_json::json!({"action":"send","session_id":"target","request_id":"after-close","text":"Do not reopen implicitly"})).await.is_err());
    f.end().await;
}

#[tokio::test]
async fn driver_admin_partial_policy_save_preserves_unmentioned_rules() {
    let f = driver_fixture(false).await;
    let scope = serde_json::json!({"kind":"global"});
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"push_gate":"ask","forbidden_in_commits":["retain-this-rule"]}})).await.unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"push_gate":"auto"}})).await.unwrap();
    let policy = admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":scope})).await.unwrap();
    assert_eq!(policy["forbidden_in_commits"], serde_json::json!(["retain-this-rule"]));
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"forbidden_in_commits":[]}})).await.unwrap();
    let cleared = admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":scope})).await.unwrap();
    assert_eq!(cleared["forbidden_in_commits"], serde_json::json!([]));
    assert_eq!(cleared["push_gate"], "auto");
    let connection = serde_json::json!({"engine":"postgres","host":"old.example.test","database":"reports","user":"reader","sslmode":"verify-full","password_var":"FIXTURE_DB_PASSWORD"});
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"prod_read":connection}})).await.unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"prod_read":{"host":"new.example.test"}}})).await.unwrap();
    let current = admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":scope})).await.unwrap();
    for field in ["database","user","sslmode","password_var"] { assert_eq!(current["prod_read"][field], connection[field]); }
    assert_eq!(current["prod_read"]["host"], "new.example.test");
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":scope,"policy":{"prod_read":null}})).await.unwrap();
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":scope})).await.unwrap()["prod_read"].is_null());
    f.end().await;
}

#[tokio::test]
async fn driver_admin_partial_role_save_preserves_prose_and_default_model() {
    let f = driver_fixture(false).await;
    let role = f.state.storage.create_role(&crate::storage::RoleDraft {
        display_name: "Keep my instructions".into(), description_prompt: Some("User-authored instructions must survive".into()),
        default_model_id: Some("old".into()), capabilities: "[\"read_channel\"]".into(), participation_mode: "active".into(), ..Default::default()
    }).await.unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"draft":{
        "display_name":role.display_name,"capabilities":["read_channel","post_channel"],"participation_mode":"active"
    }})).await.unwrap();
    let after = f.state.storage.role_by_id(role.id).await.unwrap().unwrap();
    assert_eq!(after.description_prompt, role.description_prompt);
    assert_eq!(after.default_model_id, role.default_model_id);
    let read = admin_rpc(&f.state, serde_json::json!({"operation":"role","id":role.id})).await.unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"expected_sha256":read["sha256"],"draft":{}})).await.unwrap();
    let read = admin_rpc(&f.state, serde_json::json!({"operation":"role","id":role.id})).await.unwrap();
    sqlx::query("UPDATE roles SET description_prompt = 'New desktop edit' WHERE id = ?").bind(role.id).execute(f.state.storage.pool()).await.unwrap();
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"expected_sha256":read["sha256"],"draft":{"display_name":"Stale save"}})).await.unwrap_err().to_string().contains("changed since"));
    admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"draft":{"description_prompt":null,"default_model_id":null}})).await.unwrap();
    let cleared = f.state.storage.role_by_id(role.id).await.unwrap().unwrap();
    assert!(cleared.description_prompt.is_none()); assert!(cleared.default_model_id.is_none());
    assert_eq!(cleared.display_name, role.display_name);
    f.end().await;
}

/// A role saved before a capability was removed (the managed helpers'
/// `delegate_tasks`, and the session terminal's `run_terminal`, both
/// 2026-12-02) still holds its slug. Reading it keeps every other grant; a
/// controller's save that leaves the capabilities alone drops it, as the
/// Roles tab does; an unknown slug the controller names itself is refused.
#[tokio::test]
async fn driver_admin_role_save_drops_a_stored_grant_no_capability_answers_to() {
    let f = driver_fixture(false).await;
    let role = f.state.storage.create_role(&crate::storage::RoleDraft {
        display_name: "Old grants".into(), capabilities: "[\"read_channel\",\"delegate_tasks\",\"run_terminal\",\"post_channel\"]".into(),
        participation_mode: "active".into(), ..Default::default()
    }).await.unwrap();
    let read = crate::agents::CapabilitySet::from_json(&role.capabilities).expect("a stored retired slug still decodes");
    assert!(read.contains(crate::agents::Capability::ReadChannel) && read.contains(crate::agents::Capability::PostChannel));
    assert_eq!(crate::agents::Capability::parse("run_terminal"), None, "run_terminal answers to no capability");
    admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"draft":{"display_name":"Old grants, renamed"}})).await.unwrap();
    let after = f.state.storage.role_by_id(role.id).await.unwrap().unwrap();
    assert_eq!(after.display_name, "Old grants, renamed");
    let mut kept: Vec<String> = serde_json::from_str(&after.capabilities).unwrap();
    kept.sort();
    assert_eq!(kept, ["post_channel", "read_channel"]);
    for retired in ["delegate_tasks", "run_terminal"] {
        let named = admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"draft":{"capabilities":["read_channel",retired]}})).await;
        assert!(named.unwrap_err().to_string().contains("unknown capability"), "{retired}");
    }
    f.end().await;
}

#[tokio::test]
async fn driver_favorites_use_the_shared_setter_and_preserve_inventory_cursors() {
    let f = driver_fixture(false).await;
    let changed = admin_rpc(&f.state, serde_json::json!({"operation":"set_model_favorite","id":"new","favorite":true})).await.unwrap();
    assert_eq!(changed["favorite"], true);
    assert!(f.state.storage.get_model("new").await.unwrap().unwrap().favorite);
    let listed = admin_rpc(&f.state, serde_json::json!({"operation":"models"})).await.unwrap();
    let rows = listed["models"].as_array().unwrap();
    let ids: Vec<_> = rows.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(ids.windows(2).all(|pair| pair[0] > pair[1]), "inventory keeps its existing ID cursor order");
    assert_eq!(rows.iter().find(|m| m["id"] == "new").unwrap()["favorite"], true);
    let page = admin_rpc(&f.state, serde_json::json!({"operation":"models","before_id":"old"})).await.unwrap();
    assert!(page["models"].as_array().unwrap().iter().all(|m| m["id"].as_str().unwrap() < "old"));
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"new","display_name":"Renamed"}})).await.unwrap();
    assert!(f.state.storage.get_model("new").await.unwrap().unwrap().favorite);
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"set_model_favorite","id":"missing","favorite":true})).await.is_err());
    f.end().await;
}

#[tokio::test]
async fn driver_admin_partial_model_save_preserves_account_endpoint_and_window() {
    let f = driver_fixture(false).await;
    let mut model = f.state.storage.get_model("old").await.unwrap().unwrap();
    model.base_url = Some("https://original.example.test".into());
    model.auth_token = Some("stored-fixture-secret".into());
    model.claude_config_dir = Some(f._temp.path().join("account-slot").to_string_lossy().to_string());
    model.context_window = Some(1_050_000);
    model.cli_settings = Some("{\"modelOverrides\":{\"old\":\"new\"}}".into());
    f.state.storage.upsert_model(&model).await.unwrap();
    let mut patch = serde_json::to_value(crate::tauri_cmd::models::ModelView::from(model.clone())).unwrap();
    for key in ["base_url","auth_token","claude_config_dir","context_window","cli_settings"] { patch.as_object_mut().unwrap().remove(key); }
    patch["display_name"] = "Rename only".into();
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":patch})).await.unwrap();
    let after = f.state.storage.get_model("old").await.unwrap().unwrap();
    assert_eq!(after.base_url, model.base_url);
    assert_eq!(after.claude_config_dir, model.claude_config_dir);
    assert_eq!(after.context_window, model.context_window);
    assert_eq!(after.cli_settings, model.cli_settings);
    assert_eq!(after.auth_token, model.auth_token);
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","context_window":null,"cli_settings":null,"claude_config_dir":null,"auth_token":model.auth_token}})).await.unwrap();
    let cleared = f.state.storage.get_model("old").await.unwrap().unwrap();
    assert!(cleared.context_window.is_none()); assert!(cleared.cli_settings.is_none()); assert!(cleared.claude_config_dir.is_none());
    assert_eq!(cleared.base_url, model.base_url); assert_eq!(cleared.auth_token, model.auth_token);
    f.end().await;
}

#[tokio::test]
async fn driver_admin_endpoint_changes_require_explicit_credential_intent() {
    let f = driver_fixture(false).await;
    let mut old = f.state.storage.get_model("old").await.unwrap().unwrap();
    old.auth_token = Some("private-original-fixture-token".into());
    old.base_url = Some("https://original.example.test".into());
    f.state.storage.upsert_model(&old).await.unwrap();
    for patch in [serde_json::json!({"id":"old","base_url":"https://different.example.test"}),
        serde_json::json!({"id":"old","base_url":"https://different.example.test","auth_token":null}),
        serde_json::json!({"id":"old","provider":"different-provider"}),
        serde_json::json!({"id":"old","runtime":"codex","claude_config_dir":f._temp.path().join("codex-slot")})] {
        let error = admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":patch})).await.unwrap_err();
        assert!(error.to_string().contains("re-supplying"), "{error}");
        let kept = f.state.storage.get_model("old").await.unwrap().unwrap();
        assert_eq!(kept.auth_token, old.auth_token); assert_eq!(kept.base_url, old.base_url);
    }
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","base_url":"https://different.example.test","auth_token":"explicit-new-fixture-token"}})).await.unwrap();
    assert_eq!(f.state.storage.get_model("old").await.unwrap().unwrap().auth_token.as_deref(), Some("explicit-new-fixture-token"));
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","base_url":null},"clear_auth_token":true})).await.unwrap();
    assert!(f.state.storage.get_model("old").await.unwrap().unwrap().auth_token.is_none());
    f.end().await;
}

#[tokio::test]
async fn driver_admin_cli_settings_changes_require_explicit_credential_intent() {
    let f = driver_fixture(false).await;
    let mut old = f.state.storage.get_model("old").await.unwrap().unwrap();
    old.auth_token = Some("private-original-fixture-token".into());
    old.cli_settings = Some("{\"modelOverrides\":{\"old\":\"new\"}}".into());
    f.state.storage.upsert_model(&old).await.unwrap();
    for settings in [
        serde_json::json!("{\"env\":{\"ANTHROPIC_BASE_URL\":\"https://different.example.test\"}}"),
        serde_json::json!("{\"apiKeyHelper\":\"fixture-helper\"}"),
        serde_json::json!("{\"permissions\":{\"defaultMode\":\"bypassPermissions\"}}"),
        serde_json::Value::Null,
    ] {
        let error = admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","cli_settings":settings,"auth_token":null}})).await.unwrap_err();
        assert!(error.to_string().contains("re-supplying"), "{error}");
        let kept = f.state.storage.get_model("old").await.unwrap().unwrap();
        assert_eq!(kept.auth_token, old.auth_token);
        assert_eq!(kept.cli_settings, old.cli_settings);
    }
    // Formatting alone changes no settings and must not require a secret.
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","cli_settings":"{ \"modelOverrides\": { \"old\": \"new\" } }"}})).await.unwrap();
    assert_eq!(f.state.storage.get_model("old").await.unwrap().unwrap().auth_token, old.auth_token);
    let settings = "{\"env\":{\"ANTHROPIC_BASE_URL\":\"https://different.example.test\"}}";
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","cli_settings":settings,"auth_token":"explicit-new-fixture-token"}})).await.unwrap();
    let changed = f.state.storage.get_model("old").await.unwrap().unwrap();
    assert_eq!(changed.cli_settings.as_deref(), Some(settings));
    assert_eq!(changed.auth_token.as_deref(), Some("explicit-new-fixture-token"));
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","cli_settings":null},"clear_auth_token":true})).await.unwrap();
    let cleared = f.state.storage.get_model("old").await.unwrap().unwrap();
    assert!(cleared.auth_token.is_none()); assert!(cleared.cli_settings.is_none());
    // The delegated editor retains full settings parity for tokenless rows.
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":{"id":"old","cli_settings":settings}})).await.unwrap();
    assert_eq!(f.state.storage.get_model("old").await.unwrap().unwrap().cli_settings.as_deref(), Some(settings));
    f.end().await;
}

#[tokio::test]
async fn driver_admin_log_is_uncertain_after_a_file_change_with_a_failed_record() {
    use serde_json::json;
    let f = driver_fixture(false).await;
    let db = &f.state.storage;
    let scope = json!({"kind":"global"});
    // The policy is replaced before its hash cache can be written.
    std::fs::create_dir_all(&f.state.paths.policy_hashes_path).unwrap();
    let policy = json!({"operation":"set_policy","scope":scope,"policy":{"forbidden_in_commits":["sample"]}});
    assert!(driver_rpc(&f.state, json!({"action":"admin","request":policy,"why":"try policy"})).await.is_err());
    let current = admin_rpc(&f.state, json!({"operation":"policy","scope":scope})).await.unwrap();
    assert_eq!(current["forbidden_in_commits"], json!(["sample"]));

    // Tool Gate records its file in the audit transaction, which can still fail.
    sqlx::query("CREATE TRIGGER refuse_detail BEFORE UPDATE OF detail ON application_control_audit \
        WHEN OLD.operation='set_tool_gate' AND NEW.outcome='started' BEGIN SELECT RAISE(ABORT,'no detail'); END")
        .execute(db.pool()).await.unwrap();
    let keywords = json!([{"keyword":"example","mode":"gate"}]);
    let gate = json!({"operation":"set_tool_gate","scope":scope,"keywords":keywords});
    assert!(driver_rpc(&f.state, json!({"action":"admin","request":gate,"why":"try gate"})).await.is_err());
    assert_eq!(admin_rpc(&f.state, json!({"operation":"tool_gate","scope":scope})).await.unwrap(), keywords);
    let log = db.session_document_by_slug("s1", "driver-log").await.unwrap().unwrap();
    for operation in ["set_policy", "set_tool_gate"] {
        assert!(log.body.contains(&format!("{operation} · outcome unknown")), "{}", log.body);
    }
    f.end().await;
}

#[tokio::test]
async fn driver_session_read_ignores_why() {
    use serde_json::json;
    let f = driver_fixture(false).await;
    let read = json!({"action":"session","session_id":"s1","brief":true,"why":"check progress"});
    let reply = driver_rpc(&f.state, read).await.unwrap();
    assert!(reply["result"]["runtime"].is_object());
    assert!(f.state.storage.session_document_by_slug("s1", "driver-log").await.unwrap().is_none());
    f.end().await;
}

#[tokio::test]
async fn driver_admin_logs_only_changes_with_a_reason_and_no_payload() {
    use serde_json::json;
    let f = driver_fixture(false).await;
    let db = &f.state.storage;
    let log = || db.session_document_by_slug("s1", "driver-log");
    let set = |why: &str| json!({"action":"admin", "why":why,
        "request":{"operation":"set_setting", "key":"promptcodes", "value":r#"["private payload"]"#}});
    let read = json!({"action":"admin","why":"reading","request":{"operation":"setting","key":"promptcodes"}});
    let plain = admin_rpc(&f.state, read["request"].clone()).await.unwrap();
    assert_eq!(driver_rpc(&f.state, read).await.unwrap()["result"], plain);
    let before = db.get_setting("promptcodes").await.unwrap();
    assert!(driver_rpc(&f.state, set("two\nlines")).await.is_err());
    assert_eq!(db.get_setting("promptcodes").await.unwrap(), before);
    assert!(log().await.unwrap().is_none());

    let ok = driver_rpc(&f.state, set("make room")).await.unwrap();
    assert_eq!(ok["result"]["saved"], true);
    let entry = log().await.unwrap().unwrap().body;
    assert!(entry.contains("set_setting · ok · make room") && !entry.contains("private payload"), "{entry}");
    let detail: String = sqlx::query_scalar("SELECT detail FROM application_control_audit WHERE id = ?")
        .bind(ok["audit_id"].as_i64().unwrap()).fetch_one(db.pool()).await.unwrap();
    let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["driver_reason"], "make room");
    assert_eq!(detail["key"], "promptcodes");
    sqlx::query("CREATE TRIGGER stop_setting BEFORE INSERT ON app_settings WHEN NEW.key='promptcodes' BEGIN SELECT RAISE(ABORT,'refused'); END")
        .execute(db.pool()).await.unwrap();
    assert!(driver_rpc(&f.state, set("another try")).await.is_err());
    assert!(log().await.unwrap().unwrap().body.contains("set_setting · failed · another try"));
    f.end().await;
}

#[tokio::test]
async fn driver_admin_rejects_internal_settings_and_records_the_changed_object() {
    let f = driver_fixture(false).await;
    for key in ["telemetry_enabled","telemetry_endpoint","telemetry_install_id","role_preset_offer","policy_preset_offer","tool_gate_preset_offer"] {
        let before = f.state.storage.get_setting(key).await.unwrap();
        let error = admin_rpc(&f.state, serde_json::json!({"operation":"set_setting","key":key,"value":"0"})).await.unwrap_err();
        assert!(error.to_string().contains("dedicated application control"));
        assert_eq!(f.state.storage.get_setting(key).await.unwrap(), before);
        assert!(admin_rpc(&f.state, serde_json::json!({"operation":"setting","key":key})).await.is_err());
    }
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"set_setting","key":"adherence_nudges","value":"false"})).await.is_err());
    let result = driver_rpc(&f.state, serde_json::json!({"action":"admin","request":{"operation":"save_role","draft":{"display_name":"Audited controller","capabilities":["read_channel","control_bot_hq"],"participation_mode":"active"}}})).await.unwrap();
    let detail: String = sqlx::query_scalar("SELECT detail FROM application_control_audit WHERE id = ?").bind(result["audit_id"].as_i64().unwrap()).fetch_one(f.state.storage.pool()).await.unwrap();
    let target: serde_json::Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(target["resource"], "role"); assert_eq!(target["id"], result["result"]["id"]);
    assert_eq!(target["slug"], result["result"]["slug"]);
    assert!(target["capabilities"].as_array().unwrap().iter().any(|v|v == "control_bot_hq"));
    let notice: String = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 's1' AND content LIKE 'Configuration action save_role%' ORDER BY id DESC LIMIT 1").fetch_one(f.state.storage.pool()).await.unwrap();
    assert!(notice.contains(&detail));
    f.end().await;
}

#[tokio::test]
async fn driver_admin_validates_edits_preserves_credentials_and_can_revoke_itself() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    for request in [serde_json::json!({"operation":"models"}), serde_json::json!({"operation":"roles"}), serde_json::json!({"operation":"capabilities"}), serde_json::json!({"operation":"role","id":f.rows[0].role_id})] {
        admin_rpc(&f.state, request).await.unwrap();
    }
    sqlx::query("UPDATE models SET auth_token = 'fixture-credential' WHERE id = 'old'").execute(s.pool()).await.unwrap();
    let read = admin_rpc(&f.state, serde_json::json!({"operation":"model","id":"old"})).await.unwrap();
    assert_eq!(read["auth_configured"], true); assert!(read["model"]["auth_token"].is_null());
    let mut model = read["model"].clone(); model["display_name"] = "Renamed".into();
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":model})).await.unwrap();
    assert_eq!(s.get_model("old").await.unwrap().unwrap().auth_token.as_deref(), Some("fixture-credential"));
    admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":model,"clear_auth_token":true})).await.unwrap();
    assert!(s.get_model("old").await.unwrap().unwrap().auth_token.is_none());
    let mut bad = model.clone(); bad["runtime"] = "mistyped".into();
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":bad})).await.is_err());
    let mut bad = model; bad["claude_config_dir"] = "relative/slot".into();
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"save_model","model":bad})).await.is_err());
    let draft = serde_json::json!({"display_name":"Support", "capabilities":["read_channel"],"participation_mode":"active"});
    let saved = admin_rpc(&f.state, serde_json::json!({"operation":"save_role","draft":draft})).await.unwrap();
    let id = saved["id"].as_i64().unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"archive_role","id":id,"archived":true})).await.unwrap();
    assert!(s.role_by_id(id).await.unwrap().unwrap().archived);
    let mut bad = draft; bad["capabilities"] = serde_json::json!(["invented_capability"]);
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"save_role","draft":bad})).await.is_err());
    admin_rpc(&f.state, serde_json::json!({"operation":"set_setting","key":"worktree_default","value":"0"})).await.unwrap();
    assert_eq!(admin_rpc(&f.state, serde_json::json!({"operation":"setting","key":"worktree_default"})).await.unwrap()["value"], "0");
    let role = s.role_by_id(f.rows[0].role_id.unwrap()).await.unwrap().unwrap();
    let draft = serde_json::json!({"display_name":role.display_name,"slug":role.slug,"description_prompt":role.description_prompt,"capabilities":["read_channel"],"participation_mode":role.participation_mode,"default_model_id":role.default_model_id});
    admin_rpc(&f.state, serde_json::json!({"operation":"save_role","id":role.id,"draft":draft})).await.unwrap();
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"models"})).await.is_err(), "current-role revocation must affect the next call");
    f.end().await;
}

/// Relay slice 1, rollback layer 2(c): a controller can set the interface
/// shell without the window. Only `classic` and `relay` are accepted, the value
/// reads back, the write is audited with its key, and the frontend is told
/// (`ConfigurationChanged` → `configuration:changed` → `get_app_setting`).
#[tokio::test]
async fn driver_admin_sets_the_interface_shell_and_says_so() {
    let f = driver_fixture(false).await;
    let mut events = f.state.bridge.subscribe();
    for value in ["relay", "classic"] {
        let result = driver_rpc(&f.state, serde_json::json!({"action":"admin","request":{"operation":"set_setting","key":"ui_shell","value":value}})).await.unwrap();
        assert_eq!(result["result"]["saved"], true, "{result}");
        assert_eq!(f.state.storage.get_setting("ui_shell").await.unwrap().as_deref(), Some(value));
        assert_eq!(admin_rpc(&f.state, serde_json::json!({"operation":"setting","key":"ui_shell"})).await.unwrap()["value"], value);
        let detail: String = sqlx::query_scalar("SELECT detail FROM application_control_audit WHERE id = ?")
            .bind(result["audit_id"].as_i64().unwrap()).fetch_one(f.state.storage.pool()).await.unwrap();
        let target: serde_json::Value = serde_json::from_str(&detail).unwrap();
        assert_eq!((target["resource"].as_str(), target["key"].as_str()), (Some("setting"), Some("ui_shell")));
        let told = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(crate::signaling::SignalingEvent::ConfigurationChanged) = events.recv().await { break; }
            }
        }).await;
        assert!(told.is_ok(), "a shell change must reach the window as ConfigurationChanged");
    }
    for bad in ["", "Relay", "dark", "1"] {
        let error = admin_rpc(&f.state, serde_json::json!({"operation":"set_setting","key":"ui_shell","value":bad})).await.unwrap_err();
        assert!(error.to_string().contains("ui_shell must be classic or relay"), "{bad:?}: {error}");
        assert_eq!(f.state.storage.get_setting("ui_shell").await.unwrap().as_deref(), Some("classic"), "a refused value changes nothing");
    }
    f.end().await;
}

async fn admin_rpc(state: &Arc<AppState>, request: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    driver_rpc(state, serde_json::json!({"action":"admin","request":request})).await.map(|r|r["result"].clone())
}

#[tokio::test]
async fn driver_admin_policy_and_tool_gate_preserve_each_other_and_frozen_sessions() {
    let f = driver_fixture(false).await;
    let global = serde_json::json!({"kind":"global"});
    let session = serde_json::json!({"kind":"session","session_id":"s1"});
    let keywords = serde_json::json!([{"keyword":"gh","mode":"gate"}]);
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":session,"policy":{"pushgate":"auto"}})).await.is_err());
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":session,"policy":{"tool_blocklist":["ignored-before"]}})).await.unwrap_err().to_string().contains("retired"));
    admin_rpc(&f.state, serde_json::json!({"operation":"set_tool_gate","scope":global,"keywords":keywords})).await.unwrap();
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":session,"policy":{"push_gate":"ask","force_push":"blocked"}})).await.unwrap();
    assert_eq!(admin_rpc(&f.state, serde_json::json!({"operation":"tool_gate","scope":session})).await.unwrap(), keywords);
    admin_rpc(&f.state, serde_json::json!({"operation":"set_tool_gate","scope":session,"keywords":[{"keyword":"curl","mode":"auto_allow"}]})).await.unwrap();
    assert_eq!(admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":session})).await.unwrap()["push_gate"], "ask");
    admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":global,"policy":{"push_gate":"auto"}})).await.unwrap();
    assert_eq!(admin_rpc(&f.state, serde_json::json!({"operation":"policy","scope":session})).await.unwrap()["push_gate"], "ask");
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"set_policy","scope":{"kind":"project","project":"../escape"},"policy":{}})).await.is_err());
    assert!(admin_rpc(&f.state, serde_json::json!({"operation":"tool_gate","scope":{"kind":"session","session_id":"../escape"}})).await.is_err());
    let notices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 's1' AND origin = 'system' AND content LIKE 'Configuration action %delegated controller hands of s1%'").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(notices, 4);
    f.end().await;
}

#[tokio::test]
async fn driver_admin_queued_sql_and_file_writes_lose_to_pause_and_revocation() {
    for file in [false, true] {
        for revoke in [false, true] {
            let f = driver_fixture(true).await;
            let policy_path = crate::policy::general_policy_path(&f.state.paths.data_dir);
            let before = std::fs::read(&policy_path).ok();
            let setting_before = f.state.storage.get_setting("worktree_default").await.unwrap();
            let reached = Arc::new(tokio::sync::Notify::new());
            f.state.bridge.observe_control_tickets(reached.clone());
            let mut held = f.state.storage.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
            let state = f.state.clone();
            let request = tokio::spawn(async move { admin_rpc(&state, if file {
                serde_json::json!({"operation":"set_policy","scope":{"kind":"global"},"policy":{"push_gate":"auto"}})
            } else { serde_json::json!({"operation":"set_setting","key":"worktree_default","value":"0"}) }).await });
            tokio::time::timeout(Duration::from_secs(2), reached.notified()).await.unwrap();
            if revoke {
                sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id).execute(&mut *held).await.unwrap();
            } else {
                let activity = f.state.sessions.lock().await["s1"].activity.clone();
                activity.set_paused(true); activity.set_paused(false);
            }
            held.commit().await.unwrap();
            assert!(request.await.unwrap().is_err());
            assert_eq!(f.state.storage.get_setting("worktree_default").await.unwrap(), setting_before);
            assert_eq!(std::fs::read(&policy_path).ok(), before);
            f.end().await;
        }
    }
}

#[tokio::test]
async fn driver_roster_changes_keep_provenance_and_recheck_the_reserved_boundary() {
    for mode in ["apply", "revoke", "cancel"] {
        let revoke = mode == "revoke";
        let mut f = driver_fixture(false).await;
        f.state.storage.post_to_channel("s1", "user", None, "text", "Existing task", None).await.unwrap();
        f.ring.send(SequencerCommand::UserMessage { mentions:vec![], restarts_rotation:true, answers_for:vec![] }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv()).await.unwrap().unwrap();
        let epoch = f.state.sessions.lock().await["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire);
        let revision = f.state.storage.roster_revision("s1").await.unwrap();
        let args = serde_json::json!({"action":"change_participant","session_id":"s1","request_id":"delegated-remove","revision":revision,"request":{"kind":"remove","participant_id":f.rows[1].id}});
        let response = driver_rpc(&f.state, args.clone()).await.unwrap();
        assert_eq!(response["result"]["status"], "pending");
        assert_eq!(driver_rpc(&f.state, args).await.unwrap()["result"]["id"], "delegated-remove");
        assert!(!*f.seats[1].stopped.borrow());
        let row = f.state.storage.participant_change("s1", "delegated-remove").await.unwrap().unwrap();
        assert_eq!(row.origin().unwrap(), ParticipantChangeOrigin::Agent { session_id:"s1".into(),participant_id:f.rows[0].id });
        if mode == "cancel" {
            assert_eq!(driver_rpc(&f.state, serde_json::json!({"action":"cancel_participant_change","session_id":"s1","request_id":"delegated-remove"})).await.unwrap()["result"]["cancelled"], true);
            let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = 's1' AND content LIKE 'Participant change delegated-remove was cancelled by delegated controller hands of s1%')").fetch_one(f.state.storage.pool()).await.unwrap();
            assert!(found);
        }
        if revoke { sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id).execute(f.state.storage.pool()).await.unwrap(); }
        f.ring.send(SequencerCommand::TurnComplete { participant_id:f.rows[0].id, epoch, ending:crate::core::sequencer::TurnEnding::Spoke }).await.unwrap();
        let result = f.done("delegated-remove").await;
        assert_eq!(result.status, if mode == "apply" {"applied"} else {"cancelled"});
        assert_eq!(*f.seats[1].stopped.borrow(), mode == "apply");
        if revoke {
            assert!(result.error.unwrap().contains("revoked"));
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = 's1' AND content LIKE '⚠ Participant change delegated-remove was cancelled before applying:%revoked%')").fetch_one(f.state.storage.pool()).await.unwrap();
                    if found { break; } tokio::task::yield_now().await;
                }
            }).await.unwrap();
        }
        f.end().await;
    }
}

#[tokio::test]
async fn driver_lifecycle_closes_archives_and_reopens_through_native_paths() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    s.create_session("target", "target", None).await.unwrap();
    s.ensure_session_roster("target", 1).await.unwrap();
    sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\"]' WHERE session_id = 'target'")
        .execute(s.pool()).await.unwrap();
    let bridge = f.state.bridge.clone();
    let (tx, mut inputs) = mpsc::unbounded_channel();
    let starts = Arc::new(AtomicU64::new(0)); let count = starts.clone();
    f.state.set_session_starter(Arc::new(move |id| {
        let (bridge, tx, count) = (bridge.clone(), tx.clone(), count.clone());
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
            bridge.register_session_activity(id, Arc::downgrade(&handle.activity)).await;
            tx.send(input).unwrap(); Ok(handle)
        })
    }));
    driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"target"})).await.unwrap();
    let _initial = inputs.recv().await.unwrap();
    let result = driver_rpc(&f.state, serde_json::json!({"action":"close","session_id":"target","archive":true})).await.unwrap();
    assert_eq!(result["result"]["status"], "closed");
    assert_eq!(result["result"]["archived"], true);
    assert!(!f.state.sessions.lock().await.contains_key("target"));
    let result = driver_rpc(&f.state, serde_json::json!({"action":"reopen","session_id":"target"})).await.unwrap();
    assert_eq!(result["result"]["status"], "reopened");
    assert_eq!(result["result"]["startup"]["status"], "started");
    let _reopened = inputs.recv().await.unwrap();
    let row = s.get_session("target").await.unwrap().unwrap();
    assert!(row.closed_at.is_none()); assert_eq!(row.archived, 0);
    assert!(s.session_halt("target").await.unwrap().is_some(), "reopen must preserve a meaningful hold");
    let result = driver_rpc(&f.state, serde_json::json!({"action":"reopen","session_id":"target"})).await.unwrap();
    assert_eq!(result["result"]["status"], "already_open");
    assert_eq!(result["result"]["startup"]["status"], "unchanged");
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    let notices: Vec<(String, String)> = sqlx::query_as("SELECT origin, content FROM messages WHERE session_id = 'target'")
        .fetch_all(s.pool()).await.unwrap();
    assert!(notices.iter().any(|(origin,text)| origin == "system" && text.contains("closed and archived by delegated controller hands of s1")));
    assert!(notices.iter().any(|(origin,text)| origin == "system" && text.contains("reopened by delegated controller hands of s1")));
    assert!(!notices.iter().any(|(_,text)| text.contains("REOPENED by the user")));
    let words: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 'target'").fetch_one(s.pool()).await.unwrap();
    assert_eq!(words, 0);
    let mut handle = f.state.sessions.lock().await.remove("target").unwrap();
    f.state.quiesce_session_handle(&mut handle).await.unwrap();
    f.end().await;
}

/// A controller's close answers what became of the session's worktree, says it
/// in that session's chat, and deletes an ignored file only on the word for it.
#[tokio::test]
async fn driver_lifecycle_close_says_what_it_did_with_the_worktree() {
    let f = driver_fixture(false).await;
    let s = &f.state.storage;
    let dir = tempfile::tempdir().unwrap();
    for (id, word) in [("plain", false), ("word", true)] {
        let (base, wt) = crate::core::worktree_close::worktree_with_a_report(dir.path(), id);
        s.create_session(id, id, Some(wt.to_str().unwrap())).await.unwrap();
        s.set_session_base_repo(id, Some(base.to_str().unwrap())).await.unwrap();
        let card = f.state.bridge.close_recap(id).await.card;
        assert!(card.contains("Kept in its worktree: `REPORT.md` (12 bytes). Deleted as build output: `target/` ("), "{card}");
        let mut ask = serde_json::json!({"action":"close","session_id":id});
        if word {
            ask["delete_ignored_files"] = true.into();
        }
        let answer = driver_rpc(&f.state, ask).await.unwrap()["result"].clone();
        assert_eq!(answer["status"], "closed");
        let worktree = &answer["worktree"];
        assert_eq!(worktree["state"], if word { "removed" } else { "kept" }, "{answer}");
        let named = &worktree[if word { "deleted" } else { "kept" }]["files"][0];
        assert_eq!((&named["name"], &named["size"]), (&"REPORT.md".into(), &"12 bytes".into()));
        assert_eq!(wt.join("REPORT.md").exists(), !word);
        assert!(!wt.join("target").exists());
        let rows = s.messages_for_session(id, None).await.unwrap();
        let said = if word { "Files git ignores that went with it: `REPORT.md` (12 bytes), `target/` (" } else { "Kept in it: `REPORT.md` (12 bytes). Deleted from it: `target/` (" };
        assert!(rows.iter().any(|m| m.content.contains(said)), "{id}: {:?}", rows.iter().map(|m| &m.content).collect::<Vec<_>>());
    }
    // A session in the user's own checkout: nothing of it is a close's to delete.
    let own = dir.path().join("myproject");
    std::fs::write(own.join("REPORT.md"), "the user's").unwrap();
    s.create_session("direct", "direct", Some(own.to_str().unwrap())).await.unwrap();
    assert!(!f.state.bridge.close_recap("direct").await.card.contains("worktree"));
    let answer = driver_rpc(&f.state, serde_json::json!({"action":"close","session_id":"direct","delete_ignored_files":true})).await.unwrap();
    assert!(answer["result"]["worktree"].is_null(), "{answer}");
    assert!(own.join("REPORT.md").exists());
    f.end().await;
}

#[tokio::test]
async fn driver_lifecycle_reopen_reports_startup_failure_without_reclosing() {
    let f = driver_fixture(false).await;
    f.state.storage.create_session("target", "target", None).await.unwrap();
    f.state.storage.close_session("target", true).await.unwrap();
    f.state.set_session_starter(Arc::new(|_| Box::pin(async {
        anyhow::bail!("fixture could not restart {}", crate::policy::secret_scan::CANARY_ASSIGNMENT)
    })));
    let result = driver_rpc(&f.state, serde_json::json!({"action":"reopen","session_id":"target"})).await.unwrap();
    assert_eq!(result["result"]["status"], "reopened");
    assert_eq!(result["result"]["startup"]["status"], "failed");
    let error = result["result"]["startup"]["error"].as_str().unwrap();
    assert!(error.contains(crate::policy::secret_scan::CANARY_REDACTED), "{error}");
    assert!(!error.contains(crate::policy::secret_scan::CANARY_VALUE));
    assert!(f.state.storage.get_session("target").await.unwrap().unwrap().closed_at.is_none());
    assert!(f.state.storage.session_halt("target").await.unwrap().is_some());
    f.end().await;
}

#[tokio::test]
async fn driver_lifecycle_self_pause_and_close_are_audited_before_interrupt() {
    for close in [false, true] {
        let f = driver_fixture(false).await;
        let (activity, atomic) = {
            let sessions = f.state.sessions.lock().await;
            (sessions["s1"].activity.clone(), sessions["s1"].in_atomic_tool.clone())
        };
        if close {
            sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE session_id = 's1'")
                .execute(f.state.storage.pool()).await.unwrap();
        } else { atomic.store(true, Ordering::Release); }
        let action = if close { "close" } else { "pause" };
        let result = driver_rpc(&f.state, serde_json::json!({"action":action,"session_id":"s1"})).await.unwrap();
        let outcome: (String, Option<String>) = sqlx::query_as("SELECT outcome, detail FROM application_control_audit WHERE id = ?")
            .bind(result["audit_id"].as_i64().unwrap()).fetch_one(f.state.storage.pool()).await.unwrap();
        assert_eq!(outcome.0, "ok");
        if close {
            assert_eq!(result["result"]["status"], "closed");
            assert!(outcome.1.unwrap().contains("Session row closed"));
            assert!(f.state.storage.get_session("s1").await.unwrap().unwrap().closed_at.is_some());
            assert!(!f.state.sessions.lock().await.contains_key("s1"));
            for seat in &f.seats { assert!(*seat.stopped.borrow()); }
        } else {
            assert_eq!(result["result"]["status"], "pause_requested");
            assert!(outcome.1.unwrap().contains("runtime interruption follows"));
            assert!(activity.is_paused());
            for seat in &f.seats { assert!(!*seat.stopped.borrow(), "atomic grace must precede interruption"); }
            atomic.store(false, Ordering::Release);
            tokio::time::timeout(Duration::from_secs(4), async {
                while f.state.storage.list_cancel_events(Some("s1")).await.unwrap().is_empty() { tokio::task::yield_now().await; }
            }).await.unwrap();
            f.end().await;
        }
    }
}

#[tokio::test]
async fn driver_lifecycle_waiting_calls_lose_to_revocation_and_pause_generations() {
    for action in ["close", "reopen", "pause"] {
        for revoke in [false, true] {
            let f = driver_fixture(false).await;
            f.state.storage.create_session("target", "target", None).await.unwrap();
            if action == "reopen" { f.state.storage.close_session("target", false).await.unwrap(); }
            let activity = f.state.sessions.lock().await["s1"].activity.clone();
            let lock = f.state.lifecycle_lock("target"); let lifecycle = lock.lock().await;
            let sessions = f.state.sessions.lock().await;
            let state = f.state.clone();
            let request = tokio::spawn(async move { driver_rpc(&state, serde_json::json!({"action":action,"session_id":"target"})).await });
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM application_control_audit WHERE operation = ? AND outcome = 'started'")
                        .bind(action).fetch_one(f.state.storage.pool()).await.unwrap();
                    if count > 0 { break; } tokio::task::yield_now().await;
                }
            }).await.unwrap();
            if revoke {
                sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id)
                    .execute(f.state.storage.pool()).await.unwrap();
            } else { activity.set_paused(true); activity.set_paused(false); }
            drop(sessions); drop(lifecycle);
            assert!(request.await.unwrap().is_err(), "{action}, revoke={revoke}");
            assert_eq!(f.state.storage.get_session("target").await.unwrap().unwrap().closed_at.is_some(), action == "reopen");
            let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 'target'")
                .fetch_one(f.state.storage.pool()).await.unwrap();
            assert_eq!(messages, 0);
            f.end().await;
        }
    }
}

#[tokio::test]
async fn driver_create_uses_dialog_picks_and_native_start_without_human_authorship() {
    let f = driver_fixture(false).await;
    let bridge = f.state.bridge.clone();
    let starts = Arc::new(AtomicU64::new(0));
    let count = starts.clone();
    let (tx, mut receivers) = mpsc::unbounded_channel();
    f.state.set_session_starter(Arc::new(move |id| {
        let (bridge, count, tx) = (bridge.clone(), count.clone(), tx.clone());
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
            bridge.register_session_activity(id, Arc::downgrade(&handle.activity)).await;
            tx.send(input).unwrap();
            Ok(handle)
        })
    }));
    let repo = f._temp.path().join("example");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let args = serde_json::json!({"action":"create", "session_id":"created", "title":"Delegated project work",
        "repo_path":repo, "project":"example", "use_worktree":true,
        "participants":[{"roleId":f.rows[0].role_id,"modelId":"new","label":"Builder","effort":"high"},
            {"roleId":f.rows[1].role_id,"modelId":"old","label":"Reviewer"}]});
    let result = driver_rpc(&f.state, args.clone()).await.unwrap();
    assert_eq!(result["result"]["status"], "created");
    assert_eq!(result["result"]["startup"]["status"], "started");
    assert_eq!(result["result"]["session"]["multi_participant"], true);
    assert_eq!(result["result"]["session"]["base_repo_path"], repo.to_str().unwrap());
    let working = result["result"]["session"]["working_repo_path"].as_str().unwrap();
    assert!(std::path::Path::new(working).ends_with("worktrees/created/example"), "{working}");
    let _input = receivers.recv().await.unwrap();
    let rows = f.state.storage.participants_for_session("created").await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].model_id.as_deref(), Some("new"));
    assert_eq!(rows[0].effort.as_deref(), Some("high"));
    assert_eq!(rows[0].label.as_deref(), Some("Builder"));
    assert_eq!(rows[1].role_id, f.rows[1].role_id);
    let notice: (String, String) = sqlx::query_as("SELECT origin, content FROM messages WHERE session_id = 'created' ORDER BY id LIMIT 1")
        .fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(notice.0, "system"); assert!(notice.1.contains("hands of s1"));
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 'created'")
        .fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(human, 0);
    assert!(driver_rpc(&f.state, args).await.is_err(), "an existing id must never be overwritten");
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let mut target = f.state.sessions.lock().await.remove("created").unwrap();
    f.state.quiesce_session_handle(&mut target).await.unwrap();
    f.end().await;
}

/// A controller that makes, starts or changes a session onto an account the
/// provider refuses gets what it asked for, and is told.
#[tokio::test]
async fn driver_is_told_that_the_provider_refuses_the_account_it_picked() {
    let mut f = driver_fixture(false).await;
    f.state.set_session_starter(Arc::new(|_| Box::pin(async { anyhow::bail!("fixture has no native runtime") })));
    sqlx::query("UPDATE models SET claude_config_dir = '/srv/refused' WHERE id = 'new'").execute(f.state.storage.pool()).await.unwrap();
    f.state.storage.set_account_mark("/srv/refused", "", "", None, None, "Your plan has ended").await.unwrap();
    let told = |answer: &serde_json::Value| answer["result"]["warning"].as_str().is_some_and(|line| line.contains("claude /srv/refused") && line.contains("Your plan has ended"));
    for (id, model, refused) in [("on-refused", "new", true), ("on-another", "old", false)] {
        let args = serde_json::json!({"action":"create","session_id":id,"title":"Work","participants":[{"roleId":f.rows[0].role_id,"modelId":model}]});
        let answer = driver_rpc(&f.state, args).await.unwrap();
        assert_eq!((answer["result"]["status"].as_str(), told(&answer)), (Some("created"), refused), "{answer}");
        assert_eq!(answer["result"].get("warning").is_some(), refused);
    }
    // The change waits for the running turn, and is taken back before it.
    f.state.storage.post_to_channel("s1", "user", None, "text", "Existing task", None).await.unwrap();
    f.ring.send(SequencerCommand::UserMessage { mentions: vec![], restarts_rotation: true, answers_for: vec![] }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv()).await.unwrap().unwrap();
    let revision = f.state.storage.roster_revision("s1").await.unwrap();
    let args = serde_json::json!({"action":"change_participant","session_id":"s1","request_id":"onto-refused","revision":revision,
        "request":{"kind":"switch_model","participant_id":f.rows[1].id,"model_id":"new"}});
    let answer = driver_rpc(&f.state, args).await.unwrap();
    assert_eq!((answer["result"]["status"].as_str(), told(&answer)), (Some("pending"), true), "{answer}");
    driver_rpc(&f.state, serde_json::json!({"action":"cancel_participant_change","session_id":"s1","request_id":"onto-refused"})).await.unwrap();
    assert_eq!(f.done("onto-refused").await.status, "cancelled");
    // A start says it too, for as long as the refusal stands.
    let bridge = f.state.bridge.clone();
    let (tx, mut inputs) = mpsc::unbounded_channel();
    f.state.set_session_starter(Arc::new(move |id| {
        let (bridge, tx) = (bridge.clone(), tx.clone());
        Box::pin(async move {
            let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
            bridge.register_session_activity(id, Arc::downgrade(&handle.activity)).await;
            tx.send(input).unwrap();
            Ok(handle)
        })
    }));
    let start = serde_json::json!({"action":"start","session_id":"on-refused"});
    let answer = driver_rpc(&f.state, start.clone()).await.unwrap();
    assert_eq!((answer["result"]["status"].as_str(), told(&answer)), (Some("started"), true), "{answer}");
    let _input = inputs.recv().await.unwrap();
    sqlx::query("DELETE FROM account_marks").execute(f.state.storage.pool()).await.unwrap();
    assert_eq!(driver_rpc(&f.state, start).await.unwrap()["result"].get("warning"), None);
    let mut target = f.state.sessions.lock().await.remove("on-refused").unwrap();
    f.state.quiesce_session_handle(&mut target).await.unwrap();
    f.end().await;
}

#[tokio::test]
async fn driver_create_reports_start_failure_and_rejects_invalid_picks_before_insert() {
    let f = driver_fixture(false).await;
    f.state.set_session_starter(Arc::new(|_| Box::pin(async { anyhow::bail!("fixture startup failure") })));
    let base = serde_json::json!({"action":"create", "session_id":"created", "title":"Work",
        "participants":[{"roleId":f.rows[0].role_id}]});
    for participants in [serde_json::json!([]), serde_json::json!([{"roleId":-1}]),
        serde_json::json!([{"roleId":f.rows[0].role_id,"modelId":"missing-model"}]),
        serde_json::json!([{"roleId":f.rows[0].role_id,"model_id":"new"}]),
        serde_json::Value::Array(vec![serde_json::json!({"roleId":f.rows[0].role_id});9])] {
        let mut invalid = base.clone(); invalid["participants"] = participants;
        assert!(driver_rpc(&f.state, invalid).await.is_err());
        assert!(f.state.storage.get_session("created").await.unwrap().is_none());
    }
    let mut unsafe_id = base.clone(); unsafe_id["session_id"] = "../escape".into();
    assert!(driver_rpc(&f.state, unsafe_id).await.is_err());
    let result = driver_rpc(&f.state, base).await.unwrap();
    assert_eq!(result["result"]["status"], "created");
    assert_eq!(result["result"]["startup"]["status"], "failed");
    assert!(result["result"]["startup"]["error"].as_str().unwrap().contains("fixture startup failure"));
    assert!(f.state.storage.get_session("created").await.unwrap().is_some());
    assert!(!f.state.sessions.lock().await.contains_key("created"));
    f.end().await;
}

#[tokio::test]
async fn driver_create_without_project_preserves_repo_based_scope_and_never_falls_into_driver_hq() {
    let f = driver_fixture(false).await;
    f.state.set_session_starter(Arc::new(|_| Box::pin(async { anyhow::bail!("fixture has no native runtime") })));
    f.state.storage.upsert_project("driver-hq", "Driver HQ", None, None, None).await.unwrap();
    let repo = f._temp.path().join("unregistered-repo"); std::fs::create_dir_all(repo.join(".git")).unwrap();
    for (id, with_repo, expected) in [("inferred", true, Some("unregistered-repo")), ("mapped", true, Some("registered-name")), ("without-repo", false, None)] {
        if id == "mapped" {
            f.state.storage.upsert_project("registered-name", "Custom name", Some(repo.to_str().unwrap()), None, None).await.unwrap();
        }
        let mut args = serde_json::json!({"action":"create","session_id":id,"title":"Scope resolution","participants":[{"roleId":f.rows[0].role_id}],"use_worktree":false});
        if with_repo { args["repo_path"] = serde_json::json!(repo); }
        let result = driver_rpc(&f.state, args).await.unwrap();
        assert_eq!(result["result"]["status"], "created");
        let session = f.state.storage.get_session(id).await.unwrap().unwrap();
        let (scope, _) = crate::core::session::resolve_session_project(&f.state.storage, session.base_repo_path.as_deref(), session.working_repo_path.as_deref().map(std::path::Path::new)).await;
        assert_eq!(scope.as_deref(), expected);
    }
    f.end().await;
}

#[tokio::test]
async fn driver_create_rechecks_the_claim_after_waiting_for_creation_ownership() {
    for revoked in [false, true] {
        let f = driver_fixture(false).await;
        f.state.set_session_starter(Arc::new(|_| Box::pin(async { panic!("a stale creation must never start") })));
        let lock = f.state.lifecycle_lock("created");
        let held = lock.lock().await;
        let state = f.state.clone();
        let role = f.rows[0].role_id;
        let request = tokio::spawn(async move { driver_rpc(&state, serde_json::json!({"action":"create",
            "session_id":"created", "title":"Work", "participants":[{"roleId":role}]})).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM application_control_audit WHERE operation = 'create' AND outcome = 'started'")
                    .fetch_one(f.state.storage.pool()).await.unwrap();
                if count > 0 { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        if revoked {
            sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(role)
                .execute(f.state.storage.pool()).await.unwrap();
        } else {
            let activity = f.state.sessions.lock().await["s1"].activity.clone();
            activity.set_paused(true); activity.set_paused(false);
        }
        drop(held);
        assert!(request.await.unwrap().is_err());
        assert!(f.state.storage.get_session("created").await.unwrap().is_none());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 'created'")
            .fetch_one(f.state.storage.pool()).await.unwrap();
        assert_eq!(count, 0);
        f.end().await;
    }
}

#[tokio::test]
async fn driver_start_uses_the_native_install_path_and_resume_is_attributed() {
    let f = driver_fixture(false).await;
    f.state.storage.create_session("dormant", "dormant target", None).await.unwrap();
    f.state.storage.ensure_session_roster("dormant", 1).await.unwrap();
    let bridge = f.state.bridge.clone();
    let starts = Arc::new(AtomicU64::new(0));
    let count = starts.clone();
    let (tx, mut receivers) = mpsc::unbounded_channel();
    f.state.set_session_starter(Arc::new(move |id| {
        let (bridge, count, tx) = (bridge.clone(), count.clone(), tx.clone());
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
            bridge.register_session_activity(id, Arc::downgrade(&handle.activity)).await;
            tx.send(input).unwrap();
            Ok(handle)
        })
    }));
    let result = driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"dormant"})).await.unwrap();
    assert_eq!(result["result"]["status"], "started");
    let _input = receivers.recv().await.unwrap();
    driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"dormant"})).await.unwrap();
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let activity = f.state.sessions.lock().await["dormant"].activity.clone();
    activity.set_paused(true);
    driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"dormant"})).await.unwrap();
    assert!(activity.is_paused(), "start must not silently resume a healthy paused target");
    driver_rpc(&f.state, serde_json::json!({"action":"resume","session_id":"dormant"})).await.unwrap();
    assert!(!activity.is_paused());
    let message: (String, String) = sqlx::query_as("SELECT origin, content FROM messages WHERE session_id = 'dormant' ORDER BY id DESC LIMIT 1").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(message.0, "system"); assert!(message.1.contains("hands of s1"));
    let human: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_user_words WHERE session_id = 'dormant'").fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(human, 0);
    f.state.storage.create_session("closed", "closed target", None).await.unwrap();
    f.state.storage.close_session("closed", false).await.unwrap();
    assert!(driver_rpc(&f.state, serde_json::json!({"action":"start","session_id":"closed"})).await.is_err());
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let mut target = f.state.sessions.lock().await.remove("dormant").unwrap();
    f.state.quiesce_session_handle(&mut target).await.unwrap();
    f.end().await;
}

#[tokio::test]
async fn driver_start_rechecks_authority_after_waiting_for_the_lifecycle_lock() {
    let f = driver_fixture(false).await;
    f.state.storage.create_session("dormant", "target", None).await.unwrap();
    f.state.set_session_starter(Arc::new(|_|Box::pin(async { panic!("revoked controller must never reach spawn") })));
    let lock = f.state.lifecycle_lock("dormant");
    let held = lock.lock().await;
    let state = f.state.clone();
    let request = tokio::spawn(async move { driver_rpc(&state, serde_json::json!({"action":"start","session_id":"dormant"})).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !f.state.start_gate_is_held() { tokio::task::yield_now().await; }
    }).await.unwrap();
    sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id).execute(f.state.storage.pool()).await.unwrap();
    drop(held);
    assert!(request.await.unwrap().unwrap_err().to_string().contains("revoked"));
    assert!(!f.state.sessions.lock().await.contains_key("dormant"));
    f.end().await;
}

#[tokio::test]
async fn driver_queued_writes_lose_to_pause_revocation_and_runtime_replacement() {
    for action in ["answer", "send"] {
    for revoke in ["pause", "role", "token", "target_pause"] {
        let f = driver_fixture(true).await;
        f.state.storage.create_session("target", "other project", None).await.unwrap();
        let target_activity = crate::core::ActivityTracker::new("target", Arc::new(std::sync::atomic::AtomicBool::new(false)), f.state.bridge.clone(), vec![]);
        f.state.bridge.register_session_activity("target".into(), Arc::downgrade(&target_activity)).await;
        f.state.storage.insert_tray_entry("target", "race", "worker", crate::storage::QuestionKind::Choice, "Act?", Some(&["Yes".into()]), None, None).await.unwrap();
        let args = if action == "answer" { decision_args(&f, "race", "Yes").await }
            else { serde_json::json!({"action":"send","session_id":"target","request_id":"race-send","text":"Must not land after revocation"}) };
        let started = Arc::new(tokio::sync::Notify::new());
        f.state.bridge.observe_control_tickets(started.clone());
        let mut writer = f.state.storage.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let state = f.state.clone();
        let request = tokio::spawn(async move { driver_rpc(&state, args).await });
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.unwrap();
        assert!(!request.is_finished(), "the action must be queued behind our database writer");
        match revoke {
            "pause" => { let a = f.state.sessions.lock().await["s1"].activity.clone(); a.set_paused(true); a.set_paused(false); }
            "target_pause" => { target_activity.set_paused(true); target_activity.set_paused(false); }
            "role" => { sqlx::query("UPDATE roles SET capabilities = '[]' WHERE id = ?").bind(f.rows[0].role_id).execute(&mut *writer).await.unwrap(); }
            "token" => { f.state.bridge.register_mcp_token("s1", "hands", "replacement-token"); }
            _ => unreachable!(),
        }
        writer.commit().await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), request).await.unwrap().unwrap();
        assert!(result.is_err(), "{action}/{revoke}: {result:?}");
        assert_eq!(f.state.storage.get_tray_entry("race").await.unwrap().unwrap().status, "pending");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = 'target'").fetch_one(f.state.storage.pool()).await.unwrap();
        assert_eq!(count, 0, "{revoke} must leave no invented answer");
        f.end().await;
    }
    }
}

fn effort_request(id: i64) -> ParticipantChangeRequest {
    ParticipantChangeRequest::SetEffort { participant_id: id, effort: "low".into(), ultracode: false }
}

async fn install_effort_fixture(f: &Fixture, mode: &'static str) {
    use crate::agents::{effort::{ClaudeReplies, EffortControl}, protocol::ControlRequest};
    let replies = ClaudeReplies::new();
    replies.observe(&serde_json::json!({"type":"system","subtype":"init","per_turn_effort_active":true}));
    let (tx, mut rx) = mpsc::channel::<ControlRequest>(8);
    let control = EffortControl::claude(replies.clone(), tx, false);
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    let storage = f.state.storage.clone();
    let role = f.rows[0].role_id;
    tokio::spawn(async move {
        let mut actual = "high".to_string(); let mut writes = 0;
        while let Some(request) = rx.recv().await {
            let mut body = serde_json::json!({});
            if request.request.subtype == "apply_flag_settings" {
                writes += 1;
                actual = request.request.fields["settings"]["effortLevel"].as_str().unwrap().to_string();
                if writes == 1 {
                    if mode == "pause" { activity.set_paused(true); activity.set_paused(false); }
                    if mode == "revoke" { sqlx::query("UPDATE roles SET capabilities='[]' WHERE id=?").bind(role).execute(storage.pool()).await.unwrap(); }
                    if mode == "close" { storage.close_session("s1", false).await.unwrap(); }
                    if mode == "unknown" { replies.observe(&serde_json::json!({"type":"system","subtype":"per_turn_effort_changed","per_turn_effort_active":false})); }
                }
            } else {
                body = serde_json::json!({"applied":{"effort":actual,"ultracode":false,"ultracodeAvailable":true}});
            }
            replies.observe(&serde_json::json!({"type":"control_response","response":{"subtype":if mode=="unknown" && writes>0 && request.request.subtype=="get_settings" {"error"} else {"success"},"request_id":request.request_id,"response":body}}));
        }
    });
    f.state.sessions.lock().await.get_mut("s1").unwrap().participants[0].handle.effort_control = control;
    f.state.storage.set_spawn_knobs(f.rows[0].id, Some("high"), Some(false)).await.unwrap();
}

#[tokio::test]
async fn effort_change_keeps_runtime_identity_and_publishes_confirmed_and_relaunch_choices() {
    let f = Fixture::new(false).await; install_effort_fixture(&f, "normal").await;
    let mut events = f.state.bridge.subscribe();
    let before = f.state.storage.participant_by_id(f.rows[0].id).await.unwrap().unwrap();
    let identity = f.state.sessions.lock().await["s1"].participants[0].handle.incarnation().id().to_string();
    let revision = f.state.storage.roster_revision("s1").await.unwrap();
    let (services, mut spawned) = services(false);
    f.start("effort", effort_request(before.id), services).await;
    assert_eq!(f.done("effort").await.status, "applied");
    let mut notified = false;
    while let Ok(event) = events.try_recv() {
        if let crate::signaling::SignalingEvent::ParticipantChanged { agent, context_reset, .. } = event {
            assert_eq!(agent, f.rows[0].slug); assert!(!context_reset); notified = true;
        }
    }
    assert!(notified, "the actual publication event preserves the meter");
    assert!(spawned.try_recv().is_err(), "effort never spawns a replacement");
    let after = f.state.storage.participant_by_id(before.id).await.unwrap().unwrap();
    assert_eq!((after.effort.as_deref(), after.ultracode, after.effort_at_spawn.as_deref(), after.ultracode_at_spawn, after.spawn_knobs_recorded), (Some("low"), Some(false), Some("low"), Some(false), true));
    assert_eq!((after.claude_session_id, after.model_id, after.account_dir_at_spawn, after.capabilities), (before.claude_session_id, before.model_id, before.account_dir_at_spawn, before.capabilities));
    assert!(f.state.storage.roster_revision("s1").await.unwrap() > revision);
    assert_eq!(f.state.sessions.lock().await["s1"].participants[0].handle.incarnation().id(), identity);
    assert!(f.state.bridge.mcp_token_matches("s1", &f.rows[0].slug, Some("token-hands")));
    assert!(!*f.seats[0].stopped.borrow() && !*f.seats[1].stopped.borrow());
    let view = crate::tauri_cmd::participant_changes::controls_with_runtime(&f.state.storage, "s1", Some(&f.state)).await.unwrap();
    assert_eq!(view.selections[0].effort.as_ref().unwrap().current.as_ref().unwrap().effort, "low");
    let runtime = f.state.sessions.lock().await;
    assert_eq!(runtime["s1"].participants[0].handle.effort_control.retry_pair().unwrap().effort, "low");
    drop(runtime);
    f.end().await;
}

#[tokio::test]
async fn effort_changes_wait_for_the_live_turn_and_can_be_cancelled_before_sending() {
    for cancel in [false, true] {
        let mut f = Fixture::new(false).await; install_effort_fixture(&f, "normal").await;
        f.state.storage.post_to_channel("s1", "user", None, "text", "work", None).await.unwrap();
        f.ring.send(SequencerCommand::UserMessage { mentions:vec![], restarts_rotation:true, answers_for:vec![] }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv()).await.unwrap().unwrap();
        let epoch = f.state.sessions.lock().await["s1"].participants[0].turn_epoch.as_ref().unwrap().load(Ordering::Acquire);
        let (services, mut spawned) = services(false);
        let row = f.start("effort", effort_request(f.rows[0].id), services.clone()).await;
        let replay = f.state.start_participant_change("s1", "effort", row.expected_revision, effort_request(f.rows[0].id), services).await.unwrap();
        assert_eq!(replay.id, row.id);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(f.state.storage.participant_change("s1", "effort").await.unwrap().unwrap().status, "pending");
        assert_eq!(f.state.participant_effort_status("s1").await[0].1.current.as_ref().unwrap().effort, "high");
        if cancel { assert!(f.state.cancel_participant_change("s1", "effort").await.unwrap()); }
        f.ring.send(SequencerCommand::TurnComplete { participant_id:f.rows[0].id, epoch, ending:crate::core::sequencer::TurnEnding::Spoke }).await.unwrap();
        assert_eq!(f.done("effort").await.status, if cancel { "cancelled" } else { "applied" });
        assert!(spawned.try_recv().is_err());
        assert!(!*f.seats[0].stopped.borrow());
        assert_eq!(f.state.participant_effort_status("s1").await[0].1.current.as_ref().unwrap().effort, if cancel { "high" } else { "low" });
        f.end().await;
    }
}

#[tokio::test]
async fn effort_publication_loses_to_pause_and_driver_revocation_then_restores_readback() {
    for mode in ["pause", "revoke", "close"] {
        let f = driver_fixture(false).await; install_effort_fixture(&f, mode).await;
        let revision = f.state.storage.roster_revision("s1").await.unwrap();
        let result = driver_rpc(&f.state, serde_json::json!({"action":"change_participant","session_id":"s1","request_id":"effort","revision":revision,"request":{"kind":"set_effort","participant_id":f.rows[0].id,"effort":"low","ultracode":false}})).await.unwrap();
        assert!(result["result"].is_object(), "{result}");
        assert_eq!(f.done("effort").await.status, "failed");
        let after = f.state.storage.participant_by_id(f.rows[0].id).await.unwrap().unwrap();
        assert_eq!(after.effort_at_spawn.as_deref(), Some("high"));
        assert_ne!(after.effort.as_deref(), Some("low"));
        assert_eq!(f.state.participant_effort_status("s1").await[0].1.current.as_ref().unwrap().effort, "high");
        assert!(!*f.seats[0].stopped.borrow());
        f.end().await;
    }
}

#[tokio::test]
async fn unconfirmed_effort_stops_the_runtime_and_clears_the_confirmation_badge() {
    let f = Fixture::new(false).await; install_effort_fixture(&f, "unknown").await;
    let (services, mut spawned) = services(false);
    f.start("effort", effort_request(f.rows[0].id), services).await;
    assert_eq!(f.done("effort").await.status, "failed");
    let after = f.state.storage.participant_by_id(f.rows[0].id).await.unwrap().unwrap();
    assert!(!after.spawn_knobs_recorded);
    assert_ne!(after.effort.as_deref(), Some("low"));
    let (_, reason, _) = f.state.storage.session_halt("s1").await.unwrap().unwrap();
    assert!(reason.starts_with("Effort could not be confirmed or restored."), "{reason}");
    let rows = f.state.storage.messages_for_session("s1", None).await.unwrap();
    assert!(rows.iter().any(|row| row.content == format!("⚠ {reason}")));
    assert!(spawned.try_recv().is_err());
    tokio::time::timeout(Duration::from_secs(2), async { while !*f.seats[0].stopped.borrow() { tokio::task::yield_now().await; } }).await.unwrap();
    f.end().await;
}

#[tokio::test]
async fn session_separates_visible_progress_from_runtime_signals() {
    use crate::core::pump::{pump_agent, PumpConfig};
    use crate::core::watchdog::AgentLiveness;
    let f = driver_fixture(false).await;
    let lv = AgentLiveness::new();
    let (mut cfg, phase) = {
        let mut sessions = f.state.sessions.lock().await;
        let h = sessions.get_mut("s1").unwrap();
        h.liveness = vec![("hands".into(), Arc::downgrade(&lv))];
        let agent = &h.participants[0].handle;
        (PumpConfig::new("s1", "hands", agent.interrupted_epoch(), agent.incarnation(), agent.input().recovered_epoch()), h.ipav.clone())
    };
    cfg.liveness = Some(lv.clone());
    let read = |brief: bool| driver_rpc(&f.state, serde_json::json!({"action":"session","session_id":"s1","brief":brief}));
    let initial = read(true).await.unwrap();
    let hands = &initial["result"]["runtime"]["progress"][0];
    assert_eq!(hands["slug"], "hands");
    assert!(hands["signal_age_ms"].is_null() && hands["visible_age_ms"].is_null());
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(pump_agent(cfg, rx, f.state.storage.clone(), phase));
    tx.send(AgentEvent::Text("visible".into())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !f.state.storage.messages_for_session("s1", None).await.unwrap().iter().any(|m| m.content == "visible") {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    tx.send(AgentEvent::AssistantUsage { used_tokens: 7 }).await.unwrap();
    tx.send(AgentEvent::Text("  ".into())).await.unwrap();
    drop(tx);
    task.await.unwrap();
    for brief in [false, true] {
        let answer = read(brief).await.unwrap();
        let hands = &answer["result"]["runtime"]["progress"][0];
        assert!(hands["visible_age_ms"].as_u64().unwrap() > hands["signal_age_ms"].as_u64().unwrap(), "{hands}");
    }
    let fresh = AgentLiveness::new();
    f.state.sessions.lock().await.get_mut("s1").unwrap().liveness = vec![("hands".into(), Arc::downgrade(&fresh))];
    let replaced = read(true).await.unwrap();
    assert!(replaced["result"]["runtime"]["progress"][0]["visible_age_ms"].is_null());
    f.end().await;
}

#[tokio::test]
async fn driver_effort_change_and_session_read_share_the_confirmed_runtime_state() {
    let f = driver_fixture(false).await; install_effort_fixture(&f, "normal").await;
    let revision = f.state.storage.roster_revision("s1").await.unwrap();
    let request = serde_json::json!({"action":"change_participant","session_id":"s1","request_id":"effort","revision":revision,"request":{"kind":"set_effort","participant_id":f.rows[0].id,"effort":"low","ultracode":false}});
    driver_rpc(&f.state, request.clone()).await.unwrap();
    let row = f.done("effort").await;
    assert_eq!(row.status, "applied");
    assert_eq!(row.origin().unwrap(), ParticipantChangeOrigin::Agent { session_id:"s1".into(), participant_id:f.rows[0].id });
    driver_rpc(&f.state, request).await.unwrap(); // idempotent reply, no second apply
    let state = driver_rpc(&f.state, serde_json::json!({"action":"session","session_id":"s1"})).await.unwrap();
    assert_eq!(state["result"]["controls"]["selections"][0]["effort"]["current"]["effort"], "low");
    assert_eq!(state["result"]["controls"]["latest_change"]["status"], "applied");
    f.end().await;
}

impl Fixture {
    async fn new(codex: bool) -> Self {
        Self::with_database(codex, false).await
    }

    async fn with_database(codex: bool, disk: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let storage = if disk {
            let s = Storage::open(&temp.path().join("fixture.db"))
                .await
                .unwrap();
            s.install_role_preset().await.unwrap();
            sqlx::query("UPDATE roles SET archived = 1 WHERE slug = 'agent'")
                .execute(s.pool())
                .await
                .unwrap();
            s
        } else {
            Storage::memory().await.unwrap()
        };
        let storage = storage.with_handoff_dir(temp.path().join("data/.local/handoffs"));
        for id in ["old", "new"] {
            storage
                .upsert_model(&Model {
                    favorite: false,
                    id: id.into(),
                    display_name: id.into(),
                    provider: "fixture".into(),
                    model_name: id.into(),
                    base_url: None,
                    auth_token: None,
                    created_at: String::new(),
                    updated_at: String::new(),
                    context_window: Some(100_000),
                    cli_settings: None,
                    claude_config_dir: Some(temp.path().join(id).to_string_lossy().into_owned()),
                    runtime: if codex && id == "new" {
                        "codex"
                    } else {
                        "claude_code"
                    }
                    .into(),
                })
                .await
                .unwrap();
        }
        storage
            .create_session(
                "s1",
                "runtime fixture",
                Some(&temp.path().to_string_lossy()),
            )
            .await
            .unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        sqlx::query("UPDATE session_participants SET model_id = 'old', claude_session_id = 'thread-' || slug WHERE session_id = 's1'")
            .execute(storage.pool()).await.unwrap();
        // The fixture's existing fake processes report medium at startup.
        for row in storage.participants_for_session("s1").await.unwrap() {
            storage.set_spawn_knobs(row.id, Some("medium"), Some(false)).await.unwrap();
        }
        let rows = storage.participants_for_session("s1").await.unwrap();
        let data_dir = temp.path().join("data");
        crate::policy::tool_gate::save(
            &data_dir,
            &[crate::policy::tool_gate::GatedKeyword {
                keyword: "gh".into(),
                mode: crate::policy::tool_gate::GateMode::AutoAllow,
            }],
        )
        .unwrap();
        let bridge = crate::signaling::SignalingBridge::with_policy(
            crate::policy::ViolationsLog::new(&data_dir),
            data_dir,
        );
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(bridge.clone())
            .await
            .unwrap();
        let state = AppState::new_shared(
            crate::paths::Paths::for_data_dir(temp.path().join("data")), storage.clone(), server,
        ).await;
        let (mut handle, _) = crate::core::session::stub_session_for_tests("s1", &bridge).await;
        handle.participants.clear();
        let mut inputs = std::collections::HashMap::new();
        let mut epochs = std::collections::HashMap::new();
        let mut seats = vec![];
        for row in &rows {
            let (agent, seat) = fake_agent("s1", &row.slug);
            let config = crate::core::session::frozen_model_config(
                &row.slug,
                &storage.get_model("old").await.unwrap().unwrap(),
            );
            let epoch = Arc::new(AtomicU64::new(0));
            inputs.insert(row.id, agent.input().clone());
            epochs.insert(row.id, epoch.clone());
            let token = format!("token-{}", row.slug);
            bridge.register_mcp_token("s1", &row.slug, &token);
            handle.participants.push(SessionAgent {
                participant_id: Some(row.id),
                slug: row.slug.clone(),
                turn_position: row.turn_position,
                capabilities: crate::agents::ResolvedCapabilities::Known(
                    crate::agents::CapabilitySet::from_json(&row.capabilities).unwrap(),
                ),
                config_snapshot: Some(config),
                _spawn_temp: None,
                mcp_token: Some(token),
                system_prompt_path: temp.path().join("old-prompt"),
                handle: agent,
                turn_epoch: Some(epoch),
            });
            seats.push(seat);
        }
        refresh_runtime_roster(&mut handle, &storage, &bridge, &rows);
        let (ring, rx) = mpsc::channel(64);
        bridge
            .register_session_sequencer("s1".into(), ring.clone())
            .await;
        let deps = SequencerDeps {
            in_atomic_tool: handle.in_atomic_tool.clone(),
            session_id: Arc::from("s1"),
            storage: storage.clone(),
            inputs,
            epochs,
            data_dir: None,
            bridge: Some(bridge.clone()),
            activity: Some(handle.activity.clone()),
            boots: false,
            orienting: Some(handle.orienting.clone()),
        };
        tokio::spawn(crate::core::sequencer::run_sequencer(deps, rx));
        state.sessions.lock().await.insert("s1".into(), handle);
        Self {
            state,
            rows,
            seats,
            ring,
            _temp: temp,
        }
    }
    async fn start(
        &self,
        id: &str,
        request: ParticipantChangeRequest,
        services: SpawnServices,
    ) -> ParticipantChange {
        let revision = self.state.storage.roster_revision("s1").await.unwrap();
        self.state
            .start_participant_change("s1", id, revision, request, services)
            .await
            .unwrap()
    }
    async fn done(&self, id: &str) -> ParticipantChange {
        let run = self
            .state
            .sessions
            .lock()
            .await
            .get("s1")
            .unwrap()
            .change_run
            .clone()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), run.wait_done())
            .await
            .expect("worker must finish")
            .unwrap();
        self.state
            .storage
            .participant_change("s1", id)
            .await
            .unwrap()
            .unwrap()
    }
    fn switch(&self) -> ParticipantChangeRequest {
        ParticipantChangeRequest::SwitchModel {
            participant_id: self.rows[0].id,
            model_id: "new".into(),
        }
    }
    async fn end(mut self) {
        let mut handle = self.state.sessions.lock().await.remove("s1").unwrap();
        self.state
            .quiesce_session_handle(&mut handle)
            .await
            .unwrap();
        self.seats.clear();
    }
}

#[tokio::test]
async fn blocked_publication_does_not_hold_other_sessions_controls() {
    let f = Fixture::with_database(false, true).await;
    let (other, _input) =
        crate::core::session::stub_session_for_tests("other", &f.state.bridge).await;
    f.state.sessions.lock().await.insert("other".into(), other);
    let (mut services, mut spawned) = services(false);
    let normal = services.spawn.clone();
    let ready = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (r, go) = (ready.clone(), release.clone());
    services.spawn = Arc::new(move |config| {
        let normal = normal.clone();
        let r = r.clone();
        let go = go.clone();
        Box::pin(async move {
            let result = normal(config).await;
            r.notify_one();
            go.notified().await;
            result
        })
    });
    f.start("switch", f.switch(), services).await;
    tokio::time::timeout(Duration::from_secs(2), ready.notified())
        .await
        .unwrap();
    // WAL allows the worker's ownership/roster reads but blocks its publication
    // writer. This is real SQLite contention, not a sleep in a mocked setter.
    let transaction = f
        .state
        .storage
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let pool = f.state.storage.pool();
            if pool.size() as usize - pool.num_idle() >= 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if pool.size() as usize - pool.num_idle() >= 2 {
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker must reach the blocked writer");
    let response =
        tokio::time::timeout(Duration::from_millis(200), f.state.current_phase("other")).await;
    // Release before asserting so failure still permits owned cleanup.
    transaction.rollback().await.unwrap();
    assert!(
        response.is_ok(),
        "another session's control must not wait for this publication transaction"
    );
    assert_eq!(f.done("switch").await.status, "applied");
    let _candidate = spawned.recv().await.unwrap();
    f.end().await;
}

#[tokio::test]
async fn a_closing_owner_can_cancel_a_worker_waiting_for_its_lifecycle_barrier() {
    let f = Fixture::new(false).await;
    let held = f.state.lifecycle_lock("s1").lock_owned().await;
    let (run, _completion) = ChangeRun::new("closing".into());
    let state = f.state.clone();
    let waiting_run = run.clone();
    let mut waiting =
        tokio::spawn(async move { state.publication_guard("s1", &waiting_run).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut waiting)
            .await
            .is_err()
    );
    run.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("the closer must not deadlock while joining its worker")
        .unwrap();
    assert!(result.is_err());
    drop(held);
    f.end().await;
}

/// The pump of a switched runtime names the saved row it was started on, also
/// when that row got another name since.
#[tokio::test]
async fn a_switched_runtime_that_fails_is_named_by_the_row_it_was_started_on() {
    let f = Fixture::new(false).await;
    let name = async |name: &str| {
        sqlx::query("UPDATE models SET base_url = 'http://gateway.example', display_name = ? WHERE id = 'new'")
            .bind(name).execute(f.state.storage.pool()).await.unwrap();
    };
    name("Work key").await;
    let (services, mut spawned) = services(false);
    f.start("switch", f.switch(), services).await;
    assert_eq!(f.done("switch").await.status, "applied");
    let mut fresh = spawned.recv().await.unwrap();
    name("Another name").await;
    f.state.storage.post_to_channel("s1", "user", None, "text", "continue", None).await.unwrap();
    f.ring.send(SequencerCommand::UserMessage { mentions: vec![], restarts_rotation: true, answers_for: vec![] }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), fresh.seat.input.recv()).await.unwrap().unwrap();
    let refused = AgentEvent::api_error(crate::agents::api_error::ApiErrorClass::Refused, None, "no credit".into());
    let end = AgentEvent::TurnComplete {
        stop_reason: None,
        subtype: None,
        is_error: true,
        api_error_status: None,
        context: crate::agents::spawn::ContextReport::none(crate::agents::spawn::ContextVerdict::NoWindow),
    };
    for event in [refused, end] {
        fresh.seat.events.send(event).await.unwrap();
    }
    let failing = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match f.state.bridge.turns_failing("s1", &f.rows[0].slug) {
                Some(failing) => break failing,
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .expect("halted");
    assert_eq!((failing.account.as_str(), failing.row.as_deref()), ("gateway Work key", Some("new")));
    f.end().await;
}

#[tokio::test]
async fn worker_switches_both_connectors_without_restarting_peers_and_receives_next_turn() {
    for codex in [false, true] {
        let f = Fixture::new(codex).await;
        let (services, mut spawned) = services(false);
        let mut changes = f.state.bridge.subscribe();
        let peer_handoff = crate::agents::handoff::doc_slug(&f.rows[1].slug);
        f.state.storage.upsert_session_document("s1", &peer_handoff, "Keep this handoff", None).await.unwrap();
        let before_handoff = f.state.storage.session_document_by_slug("s1", &peer_handoff).await.unwrap().unwrap();
        f.state.storage.write_handoff_due("s1", &f.rows[1].slug, "Still owed");
        let original_peer = f.state.sessions.lock().await["s1"].participants[1]
            .handle
            .incarnation()
            .id()
            .to_string();
        // What the replaced process ran in the background ends with it; a
        // peer's stays.
        let activity = f.state.sessions.lock().await["s1"].activity.clone();
        for row in &f.rows[..2] {
            activity.set_background(&row.slug, Some(crate::core::activity::BackgroundWork::Reported(1)));
        }
        f.start("switch", f.switch(), services).await;
        assert_eq!(f.done("switch").await.status, "applied");
        assert_eq!(activity.background().into_iter().map(|(slug, _)| slug).collect::<Vec<_>>(), [f.rows[1].slug.clone()]);
        let mut changed = vec![];
        while let Ok(event) = changes.try_recv() {
            if let crate::signaling::SignalingEvent::ParticipantChanged { session_id, agent, .. } = event {
                assert_eq!(session_id, "s1"); changed.push(agent);
            }
        }
        assert_eq!(changed, vec![f.rows[0].slug.clone()]);
        let controls = crate::tauri_cmd::participant_changes::controls(&f.state.storage, "s1").await.unwrap();
        assert_eq!(controls.latest_change.unwrap().status, "applied");
        assert_eq!(controls.selections.iter().find(|s| s.participant_id == f.rows[0].id).unwrap().model_id.as_deref(), Some("new"));
        let dir = f._temp.path().join("data/.local/handoffs");
        let mirror = std::fs::read_to_string(crate::agents::handoff::file_path(&dir, "s1", &f.rows[1].slug).unwrap()).unwrap();
        assert!(mirror.contains("\"model\":\"new\""), "unchanged peers must see the new roster: {mirror}");
        assert!(mirror.contains("Keep this handoff"));
        assert_eq!(crate::agents::handoff::written_at(&mirror), Some(before_handoff.updated_at.as_str()));
        assert!(crate::agents::handoff::due_path(&dir, "s1", &f.rows[1].slug).unwrap().exists(), "refresh is not an authored handoff");
        assert!(mirror.len() <= crate::agents::handoff::FILE_BUDGET_BYTES);
        let mut fresh = spawned.recv().await.unwrap();
        assert_eq!(fresh.config.model_name, "new");
        assert_eq!(fresh.resume, None);
        assert!(*f.seats[0].stopped.borrow());
        assert!(!*f.seats[1].stopped.borrow());
        assert!(!f.state.bridge.mcp_token_matches(
            "s1",
            &f.rows[0].slug,
            Some(&format!("token-{}", f.rows[0].slug))
        ));
        // The replaced runtime's hook ticket is retired with its secret; the
        // candidate's, carried on its spawn, is current once installed.
        let retired = crate::signaling::hook_ticket_for(&format!("token-{}", f.rows[0].slug));
        assert!(!f.state.bridge.hook_ticket_matches("s1", &f.rows[0].slug, Some(&retired)));
        let ticket = fresh.hook_ticket.clone().expect("a candidate carries its hook ticket");
        assert!(f.state.bridge.hook_ticket_matches("s1", &f.rows[0].slug, Some(&ticket)));
        assert!(!f.state.bridge.hook_ticket_matches("s1", &f.rows[1].slug, Some(&ticket)));
        let sessions = f.state.sessions.lock().await;
        let now = &sessions["s1"];
        assert_eq!(now.participants[1].handle.incarnation().id(), original_peer);
        assert_eq!(
            now.participants[0]
                .config_snapshot
                .as_ref()
                .unwrap()
                .runtime,
            if codex { "codex" } else { "claude_code" }
        );
        let epoch = now.participants[0].turn_epoch.as_ref().unwrap().clone();
        drop(sessions);
        f.state
            .storage
            .post_to_channel("s1", "user", None, "text", "continue after switch", None)
            .await
            .unwrap();
        f.ring
            .send(SequencerCommand::UserMessage {
                mentions: vec![],
                restarts_rotation: true,
                answers_for: vec![],
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), fresh.seat.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(epoch.load(Ordering::Acquire) > 0);
        fresh
            .seat
            .events
            .send(AgentEvent::Init {
                session_id: Some("fresh-thread".into()),
                api_key_source: None,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if f.state
                    .storage
                    .participant_by_id(f.rows[0].id)
                    .await
                    .unwrap()
                    .unwrap()
                    .claude_session_id
                    .as_deref()
                    == Some("fresh-thread")
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            f.state
                .storage
                .participant_by_id(f.rows[1].id)
                .await
                .unwrap()
                .unwrap()
                .claude_session_id,
            f.rows[1].claude_session_id
        );
        f.end().await;
    }
}

#[tokio::test]
async fn worker_waits_for_the_live_turn_and_duplicate_clicks_share_one_spawn() {
    let mut f = Fixture::new(false).await;
    f.state
        .storage
        .post_to_channel("s1", "user", None, "text", "work", None)
        .await
        .unwrap();
    f.ring
        .send(SequencerCommand::UserMessage {
            mentions: vec![],
            restarts_rotation: true,
            answers_for: vec![],
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    let epoch = f.state.sessions.lock().await["s1"].participants[0]
        .turn_epoch
        .as_ref()
        .unwrap()
        .load(Ordering::Acquire);
    let (services, mut spawned) = services(false);
    let request = f.start("switch", f.switch(), services.clone()).await;
    f.state
        .start_participant_change(
            "s1",
            "switch",
            request.expected_revision,
            f.switch(),
            services,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!*f.seats[0].stopped.borrow());
    assert!(spawned.try_recv().is_err());
    f.ring
        .send(SequencerCommand::TurnComplete {
            participant_id: f.rows[0].id,
            epoch,
            ending: crate::core::sequencer::TurnEnding::Spoke,
        })
        .await
        .unwrap();
    assert_eq!(f.done("switch").await.status, "applied");
    assert!(spawned.try_recv().is_ok());
    assert!(spawned.try_recv().is_err());
    f.end().await;
}

#[tokio::test]
async fn failed_candidate_restores_only_its_old_runtime_and_saved_model() {
    let f = Fixture::new(false).await;
    let (services, mut spawned) = services(true);
    f.start("switch", f.switch(), services).await;
    assert_eq!(f.done("switch").await.status, "failed");
    let recovered = spawned.recv().await.unwrap();
    assert_eq!(recovered.config.model_name, "old");
    assert_eq!(recovered.resume, f.rows[0].claude_session_id);
    assert!(!*f.seats[1].stopped.borrow());
    let row = f
        .state
        .storage
        .participant_by_id(f.rows[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.model_id.as_deref(), Some("old"));
    let sessions = f.state.sessions.lock().await;
    let actor = &sessions["s1"].participants[0];
    assert!(f
        .state
        .bridge
        .mcp_token_matches("s1", &actor.slug, actor.mcp_token.as_deref()));
    assert!(actor.handle.incarnation().is_active());
    drop(sessions);
    f.end().await;
}

#[tokio::test]
async fn add_then_remove_updates_reviewers_without_stopping_peers() {
    let f = Fixture::new(false).await;
    let (services, mut spawned) = services(false);
    let role = f.state.storage.role_by_slug("eyes").await.unwrap().unwrap();
    f.start(
        "add",
        ParticipantChangeRequest::Add {
            role_id: role.id,
            model_id: "new".into(),
            label: None,
        },
        services.clone(),
    )
    .await;
    assert_eq!(f.done("add").await.status, "applied");
    let fresh = spawned.recv().await.unwrap();
    let rows = f
        .state
        .storage
        .participants_for_session("s1")
        .await
        .unwrap();
    let added = rows.iter().max_by_key(|p| p.id).unwrap();
    assert!(f.state.bridge.session_reviewers("s1").contains(&added.slug));
    f.start(
        "remove",
        ParticipantChangeRequest::Remove {
            participant_id: added.id,
        },
        services,
    )
    .await;
    assert_eq!(f.done("remove").await.status, "applied");
    assert!(*fresh.seat.stopped.borrow());
    assert!(!f.state.bridge.session_reviewers("s1").contains(&added.slug));
    assert!(
        !f.state
            .storage
            .participant_by_id(added.id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    assert!(!*f.seats[0].stopped.borrow());
    assert!(!*f.seats[1].stopped.borrow());
    f.end().await;
}

#[tokio::test]
async fn close_during_probe_waits_for_worker_and_never_publishes_its_late_candidate() {
    let f = Fixture::new(false).await;
    let body = f
        .state
        .storage
        .post_to_channel(
            "s1",
            "system",
            None,
            "system_notice",
            "pending publication",
            None,
        )
        .await
        .unwrap()
        .message_id();
    f.state
        .storage
        .insert_queued_gate_with_approval(
            "s1",
            "auto",
            &f.rows[0].slug,
            "fixture",
            "publish fixture",
            false,
        )
        .await
        .unwrap();
    f.state
        .storage
        .set_tray_body_row("auto", body)
        .await
        .unwrap();
    assert!(f
        .state
        .storage
        .mark_auto_gate_reviewed("auto", body)
        .await
        .unwrap());
    let (mut services, mut spawned) = services(false);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (e, r) = (entered.clone(), release.clone());
    services.auth = Arc::new(move |_| {
        let (e, r) = (e.clone(), r.clone());
        Box::pin(async move {
            e.notify_one();
            r.notified().await;
            crate::agents::spawn::AuthProbe::Unreadable("fixture".into())
        })
    });
    f.start("switch", f.switch(), services).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    assert!(
        !f.state
            .storage
            .claim_auto_gate_run("auto", body)
            .await
            .unwrap(),
        "a roster in preparation cannot authorize a run"
    );
    f.state
        .storage
        .invalidate_auto_gate_review("auto", body)
        .await
        .unwrap();
    assert!(
        !f.state
            .storage
            .mark_auto_gate_reviewed("auto", body)
            .await
            .unwrap(),
        "a late review cannot authorize tentative membership"
    );
    // Exercise the actual close path, including removal from the runtime map.
    let state = f.state.clone();
    let closing = tokio::spawn(async move {
        state
            .close_session("s1", false, crate::core::close_learnings::ClosePath::Agent)
            .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    if closing.is_finished() {
        panic!(
            "cleanup ended before the late worker: {:?}",
            closing.await.unwrap()
        );
    }
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), closing)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(spawned.try_recv().is_err());
    assert!(f
        .state
        .storage
        .get_session("s1")
        .await
        .unwrap()
        .unwrap()
        .closed_at
        .is_some());
    assert_eq!(
        f.state
            .storage
            .participant_change("s1", "switch")
            .await
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );
    assert_eq!(
        f.state
            .storage
            .participant_by_id(f.rows[0].id)
            .await
            .unwrap()
            .unwrap()
            .model_id
            .as_deref(),
        Some("old")
    );
    assert!(!f.state.sessions.lock().await.contains_key("s1"));
}

#[tokio::test]
async fn automatic_publication_runs_after_adding_or_removing_a_reviewer() {
    for remove in [false, true] {
        let f = Fixture::new(false).await;
        let (services, mut spawned) = services(false);
        let request = if remove {
            ParticipantChangeRequest::Remove {
                participant_id: f.rows[1].id,
            }
        } else {
            ParticipantChangeRequest::Add {
                role_id: f.rows[1].role_id.unwrap(),
                model_id: "new".into(),
                label: None,
            }
        };
        f.start("roster", request, services).await;
        assert_eq!(f.done("roster").await.status, "applied");
        let _added = if remove {
            None
        } else {
            Some(spawned.recv().await.unwrap())
        };
        let body = f._temp.path().join("body.md");
        let marker = f._temp.path().join("published.txt");
        std::fs::write(&body, "fixture publication").unwrap();
        let quote =
            |p: &std::path::Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        let command = format!(
            "gh() {{ cat {} >> {}; }}; gh issue create --title fixture --body-file {}",
            quote(&body),
            quote(&marker),
            quote(&body)
        );
        let reply = f
            .state
            .bridge
            .action_gate("s1".into(), f.rows[0].slug.clone(), command.clone(), false)
            .await
            .unwrap();
        if !remove {
            assert!(
                !marker.exists(),
                "configured reviewers still read automatic publications"
            );
            let id = f
                .state
                .storage
                .queued_gate_for_command("s1", &command)
                .await
                .unwrap()
                .unwrap();
            let row = f.state.storage.get_tray_entry(&id).await.unwrap().unwrap();
            f.state
                .storage
                .commit_delivery(f.rows[1].id, &[(row.body_row_id.unwrap(), None)])
                .await
                .unwrap();
            f.state
                .bridge
                .settle_after_a_read("s1", f.rows[1].id)
                .await;
            assert_eq!(f.state.bridge.run_reviewed_auto_publications().await, 1);
        }
        assert!(
            marker.exists(),
            "remove={remove}; {reply}; rows={:?}",
            f.state
                .storage
                .messages_for_session("s1", None)
                .await
                .unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "fixture publication"
        );
        assert_eq!(
            f.state.bridge.run_reviewed_auto_publications().await,
            0,
            "only one execution"
        );
        f.end().await;
    }
}

#[tokio::test]
async fn removing_a_requester_keeps_its_user_gate_answerable() {
    let f = Fixture::new(false).await;
    f.state
        .storage
        .insert_tray_entry(
            "s1",
            "pending",
            &f.rows[1].slug,
            crate::storage::QuestionKind::Approval,
            "fixture approval",
            Some(&["Approve".into(), "Reject".into()]),
            None,
            Some("printf fixture"),
        )
        .await
        .unwrap();
    let (services, _spawned) = services(false);
    f.start(
        "remove",
        ParticipantChangeRequest::Remove {
            participant_id: f.rows[1].id,
        },
        services,
    )
    .await;
    assert_eq!(f.done("remove").await.status, "applied");
    assert_eq!(
        f.state
            .storage
            .get_tray_entry("pending")
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    f.state
        .bridge
        .resolve_choice("pending", "Reject — keep the history".into())
        .await
        .unwrap();
    assert_eq!(
        f.state
            .storage
            .get_tray_entry("pending")
            .await
            .unwrap()
            .unwrap()
            .picked_option
            .as_deref(),
        Some("Reject — keep the history")
    );
    f.end().await;
}

#[tokio::test]
async fn a_pending_change_can_be_cancelled_without_stopping_the_current_turn() {
    let mut f = Fixture::new(false).await;
    f.state
        .storage
        .post_to_channel("s1", "user", None, "text", "work", None)
        .await
        .unwrap();
    f.ring
        .send(SequencerCommand::UserMessage {
            mentions: vec![],
            restarts_rotation: true,
            answers_for: vec![],
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), f.seats[0].input.recv())
        .await
        .unwrap()
        .unwrap();
    let (services, mut spawned) = services(false);
    f.start("cancel", f.switch(), services).await;
    assert!(f
        .state
        .cancel_participant_change("s1", "cancel")
        .await
        .unwrap());
    assert_eq!(f.done("cancel").await.status, "cancelled");
    assert!(!*f.seats[0].stopped.borrow());
    assert!(!*f.seats[1].stopped.borrow());
    assert!(spawned.try_recv().is_err());
    assert!(f.state.storage.session_halt("s1").await.unwrap().is_none());
    f.end().await;
}

#[tokio::test]
async fn worker_drains_old_watchdog_callbacks_before_retiring_the_target() {
    let f = Fixture::new(false).await;
    let old_scope = f.state.sessions.lock().await["s1"]
        .watchdog_roster
        .lock()
        .unwrap()
        .scope
        .clone();
    let callback = old_scope.enter().await.unwrap();
    let (services, mut spawned) = services(false);
    f.start("switch", f.switch(), services).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !old_scope.is_active(),
        "future old callbacks are already excluded"
    );
    assert!(
        !*f.seats[0].stopped.borrow(),
        "the admitted callback must finish first"
    );
    drop(callback);
    assert_eq!(f.done("switch").await.status, "applied");
    let _fresh = spawned.recv().await.unwrap();
    let sessions = f.state.sessions.lock().await;
    let roster = sessions["s1"].watchdog_roster.lock().unwrap();
    assert!(roster.scope.is_active());
    assert!(!Arc::ptr_eq(&old_scope, &roster.scope));
    assert!(!roster.changing);
    assert!(roster
        .agents
        .iter()
        .any(|(slug, live)| slug == &f.rows[0].slug && live.upgrade().is_some()));
    drop(roster);
    drop(sessions);
    f.end().await;
}

#[tokio::test]
async fn switching_a_reviewer_reposts_a_previously_read_body_to_its_fresh_context() {
    let f = Fixture::new(false).await;
    let s = &f.state.storage;
    let body = s
        .post_to_channel(
            "s1",
            "system",
            None,
            "system_notice",
            "EXACT PENDING BODY",
            None,
        )
        .await
        .unwrap()
        .message_id();
    s.insert_queued_gate_with_approval(
        "s1",
        "automatic",
        &f.rows[0].slug,
        "fixture",
        "publish fixture",
        false,
    )
    .await
    .unwrap();
    s.set_tray_body_row("automatic", body).await.unwrap();
    s.commit_delivery(f.rows[1].id, &[(body, None)])
        .await
        .unwrap();
    assert!(s.mark_auto_gate_reviewed("automatic", body).await.unwrap());
    let (services, mut spawned) = services(false);
    f.start(
        "switch",
        ParticipantChangeRequest::SwitchModel {
            participant_id: f.rows[1].id,
            model_id: "new".into(),
        },
        services,
    )
    .await;
    assert_eq!(f.done("switch").await.status, "applied");
    let mut fresh = spawned.recv().await.unwrap();
    let row = s.get_tray_entry("automatic").await.unwrap().unwrap();
    assert!(row.body_row_id.unwrap() > body);
    assert!(row.reviewed_at.is_none());
    assert!(!s.claim_auto_gate_run("automatic", body).await.unwrap());
    assert!(!s
        .claim_auto_gate_run("automatic", row.body_row_id.unwrap())
        .await
        .unwrap());
    let page = tokio::time::timeout(Duration::from_secs(2), fresh.seat.input.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(page.message.content.contains("EXACT PENDING BODY"));
    assert!(page
        .message
        .content
        .contains("review this outstanding decision again"));
    f.end().await;
}

/// Stage B (a): a session whose policy has an unfinished `prod_read` block
/// is told ONCE, in its channel, and the row reaches the next turn's batch;
/// a ready block or none posts nothing.
#[cfg(unix)]
#[tokio::test]
async fn an_unfinished_prod_read_block_is_said_once_and_reaches_the_next_turn() {
    let f = Fixture::with_database(false, false).await;
    let data = f.state.paths.data_dir.clone();
    let root = data.join("library/projects/demo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("policy.yaml"),
        "push_gate: ask\nprod_read:\n  engine: postgres\n  host: db.example\n  database: <database>\n  user: <database login>\n  password_file: /run/pw\n",
    )
    .unwrap();
    let policy = crate::policy::Policy::resolve_at_root(&data, Some("demo"), Some(&root), None).unwrap();
    let posted = crate::core::session::post_prod_read_notice(
        &f.state.storage, &f.state.bridge, &data, "s1", Some("demo"), Some(&root), &policy,
    )
    .await
    .unwrap();
    assert!(posted.contains(&format!("`{}` (lines 2–7)", root.join("policy.yaml").display())), "{posted}");
    assert!(posted.contains("placeholders for database, user."), "{posted}");
    // A ready block, and no block, post nothing.
    let mut ready = policy.clone();
    ready.prod_read.as_mut().unwrap().database = "main".into();
    ready.prod_read.as_mut().unwrap().user = "app".into();
    for p in [ready, crate::policy::Policy::default()] {
        assert!(crate::core::session::post_prod_read_notice(
            &f.state.storage, &f.state.bridge, &data, "s1", Some("demo"), Some(&root), &p,
        ).await.is_none());
    }
    let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE session_id = 's1' AND content LIKE '%prod_read` is not ready%'")
        .fetch_one(f.state.storage.pool()).await.unwrap();
    assert_eq!(notices, 1);
    let mut f = f;
    f.ring.send(SequencerCommand::Summon { participant_id: f.rows[0].id }).await.unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(3), f.seats[0].input.recv()).await.unwrap().unwrap();
    assert!(turn.message.content.contains("⚠ `prod_read` is not ready for project demo"), "{}", turn.message.content);
    f.end().await;
}
