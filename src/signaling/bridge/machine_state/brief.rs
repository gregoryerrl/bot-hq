//! `machine_state {brief: true}`: what a controller looks at before it acts,
//! in at most [`BRIEF_MAX_BYTES`]. No provider record is scanned: the meters
//! are the ones the participants' own streams reported
//! (`SignalingBridge::note_provider_meters`), each with its time.
use super::*;

/// The most a brief read takes, serialized.
pub(super) const BRIEF_MAX_BYTES: usize = 4096;

/// A time as the brief read shows it, to the second.
pub(super) fn when(text: &str) -> String {
    text.parse::<Time>().map_or_else(|_| safe(text, 40), crate::core::provider_limits::instant)
}

impl SignalingBridge {
    pub(in crate::signaling::bridge) async fn machine_state_brief(&self, storage: &Storage, caller: &str) -> anyhow::Result<Value> {
        let accounts = async {
            let slots = accounts::slots(storage).await?;
            let logins = accounts::logins(&self.machine_auth, &slots).await;
            anyhow::Ok(accounts::lines(storage, &slots, &logins, self.provider_meters().await).await)
        };
        let ((sessions, not_listed, not_started), accounts, native, controllers, power) = tokio::try_join!(
            async { anyhow::Ok(classic::sessions(self, storage, caller).await?.lines()) },
            accounts,
            async { anyhow::Ok(host::native_counts(self).await) },
            storage.controller_participants_open(),
            async { anyhow::Ok(self.machine_power.read().await) },
        )?;
        let mut unwakeable = Vec::new();
        for (session, slug) in controllers {
            if not_started.contains(&session) {
                continue;
            }
            if let Some(why) = self.controller_cannot_be_woken(storage, &session, &slug).await {
                unwakeable.push(json!({"session": label(&session), "agent": safe(&slug, 40), "why": why}));
            }
        }
        // When and where, never the words. A row that can't be read is no
        // reason to give no answer.
        let last_user = match storage.last_user_words().await {
            Ok(last) => json!(last.map(|(session, at)| json!({"session": label(&session), "at": when(&at)}))),
            Err(e) => {
                tracing::warn!(?e, "a brief machine read does not say when the user last wrote");
                json!("unreadable")
            }
        };
        let mut reply = json!({
            "version": 1, "brief": true, "at": crate::core::provider_limits::instant(Utc::now()),
            "app": host::app_line(self), "power": power, "last_user": last_user, "cannot_be_woken": unwakeable, "accounts": accounts, "sessions": sessions, "native": native,
            "project_drivers_not_started": not_started.len(),
            "database": storage.database_writes(),
        });
        if not_listed > 0 {
            reply["cut"] = json!({"sessions": not_listed});
        }
        fit(&mut reply);
        let bytes = reply.to_string().len();
        anyhow::ensure!(bytes <= BRIEF_MAX_BYTES, "the brief read came to {bytes} bytes after every list was cut; read machine_state without brief");
        Ok(reply)
    }
}

/// Cut until the reply fits, the least wanted first: the halt words of
/// sessions with no runtime, those sessions, the other halt words, the other
/// sessions, the native projects, the accounts, the controllers. `cut` counts
/// what is not shown. Power and the last user activity are never cut.
fn fit(reply: &mut Value) {
    while reply.to_string().len() > BRIEF_MAX_BYTES {
        let Some(what) = cut_one(reply) else { return };
        let so_far = reply["cut"][what].as_u64().unwrap_or(0);
        reply["cut"][what] = json!(so_far + 1);
    }
}

fn cut_one(reply: &mut Value) -> Option<&'static str> {
    let sessions = reply["sessions"].as_array_mut()?;
    for dormant in [true, false] {
        let of_kind = |s: &Value| !dormant || s["dormant"] == json!(true);
        // `get_mut`: an index would write `"halt": null` where there is none.
        let worded = sessions
            .iter_mut()
            .rev()
            .filter(|s| of_kind(s))
            .find_map(|s| s.get_mut("halt").and_then(Value::as_object_mut).filter(|h| h.contains_key("reason")));
        if let Some(halt) = worded {
            halt.remove("reason");
            return Some("halt_reasons");
        }
        if sessions.last().is_some_and(of_kind) {
            sessions.pop();
            return Some("sessions");
        }
    }
    ["native", "accounts", "cannot_be_woken"].into_iter().find(|list| reply[*list].as_array_mut().is_some_and(|items| items.pop().is_some()))
}

#[cfg(test)]
mod tests {
    use super::super::super::control_conditions::tests::rig;
    use super::*;
    use crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX;
    use crate::core::provider_limits::{MeterReading, ProviderAccount};
    use std::sync::Arc;

    #[tokio::test]
    async fn project_driver_machine_state_counts_untouched_drivers_without_displacing_workers() {
        let r = rig().await;
        let db = &r.storage;
        db.close_session("d", true).await.unwrap();
        let workers: Vec<_> = std::iter::once("t".to_string())
            .chain((1..10).map(|index| format!("worker-{index}"))).collect();
        for id in &workers {
            if id != "t" {
                db.create_session(id, "Worker", None).await.unwrap();
            }
            db.declare_session_halt(id, "hands", "Waiting").await.unwrap();
        }
        sqlx::query("UPDATE sessions SET created_at = '2026-01-01'").execute(db.pool()).await.unwrap();
        let drivers: Vec<_> = (0..25).map(|index| format!("cold-{index:02}")).collect();
        for id in &drivers {
            db.upsert_project(id, id, None, None, None).await.unwrap();
            db.create_session(id, "Cold Driver", None).await.unwrap();
            db.ensure_session_roster(id, 1).await.unwrap();
            db.link_project_driver(id, id).await.unwrap();
        }

        let brief_ids = |state: &Value| state["sessions"].as_array().unwrap().iter()
            .map(|row| row["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let whole_ids = |state: &Value| state["sessions"]["value"]["items"].as_array().unwrap().iter()
            .map(|row| row["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let read = || async {
            (r.bridge.machine_state_brief(db, "c").await.unwrap(), r.bridge.machine_state(db, "c").await)
        };
        let (brief, whole) = read().await;
        assert_eq!(brief["project_drivers_not_started"], 25);
        assert_eq!(whole["project_drivers_not_started"], 25);
        let counters = json!({"writes_retried": 0, "writes_lost": 0, "sqlite_memory_management": false});
        assert_eq!(brief["database"], counters);
        assert_eq!(whole["database"], counters);
        let brief_sessions = brief_ids(&brief);
        let whole_sessions = whole_ids(&whole);
        for ids in [&brief_sessions, &whole_sessions] {
            assert_eq!(ids.len(), 11, "{ids:?}");
            assert!(ids.iter().any(|id| id == "c"));
            assert!(workers.iter().all(|id| ids.contains(id)), "{ids:?}");
            assert!(drivers.iter().all(|id| !ids.contains(id)), "{ids:?}");
        }
        assert!(brief["cannot_be_woken"].as_array().unwrap().iter()
            .all(|row| !drivers.iter().any(|id| row["session"].as_str() == Some(id.as_str()))));

        let mut seen = Vec::new();
        let mut before = Value::Null;
        loop {
            let request = serde_json::from_value(json!({"action":"sessions","before_id": before})).unwrap();
            let reply = r.bridge.app_control("c", "hands", request, r.proof.as_ref())
                .await.unwrap();
            let page = &reply["result"];
            for row in page["sessions"].as_array().unwrap() {
                if row["driver_of"].as_str().is_some() {
                    seen.push(row["id"].as_str().unwrap().to_string());
                }
            }
            before = page["next_before_id"].clone();
            if before.is_null() { break; }
        }
        seen.sort();
        assert_eq!(seen, drivers, "machine-state omission changed the session inventory");

        db.set_current_turn("cold-00", Some(1)).await;
        db.set_current_turn("cold-00", None).await;
        let (brief, whole) = read().await;
        assert_eq!(brief["project_drivers_not_started"], 24);
        assert_eq!(whole["project_drivers_not_started"], 24);
        assert!(brief_ids(&brief).iter().any(|id| id == "cold-00"));
        assert!(whole_ids(&whole).iter().any(|id| id == "cold-00"));

        sqlx::query("UPDATE sessions SET halt_declared_at = '2026-01-02' WHERE id = 'cold-01'")
            .execute(db.pool()).await.unwrap();
        sqlx::query(
            "INSERT INTO session_pauses (session_id, paused_at, paused_by, state, state_at)
             VALUES ('cold-02', '2026-01-02', 'user', 'at_rest', '2026-01-02')",
        ).execute(db.pool()).await.unwrap();
        db.insert_tray_entry("cold-03", "choose", "hands", crate::storage::QuestionKind::Choice,
            "Proceed?", Some(&["yes".into(), "no".into()]), None, None).await.unwrap();
        let saved = db.participants_for_session("cold-04").await.unwrap()[0].id;
        db.set_participant_claude_id("cold-04", saved, "saved-thread").await.unwrap();
        db.post_to_channel("cold-05", "participant", Some("hands"), "text", "legacy turn output", None).await.unwrap();
        let live = crate::core::ActivityTracker::new(
            "cold-06", Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::clone(&r.bridge), vec!["hands".into()],
        );
        r.bridge.register_session_activity("cold-06".into(), Arc::downgrade(&live)).await;
        let (brief, whole) = read().await;
        assert_eq!(brief["project_drivers_not_started"], 18);
        assert_eq!(whole["project_drivers_not_started"], 18);
        for id in ["cold-01", "cold-02", "cold-03", "cold-04", "cold-05", "cold-06"] {
            assert!(brief_ids(&brief).iter().any(|visible| visible == id), "{brief}");
            assert!(whole_ids(&whole).iter().any(|visible| visible == id), "{whole}");
        }
    }

    #[tokio::test]
    async fn project_driver_machine_state_keeps_waiting_words_visible() {
        let r = rig().await;
        let db = &r.storage;
        let targets = ["human", "delegated", "staged", "notice-only"];
        for target in targets {
            db.upsert_project(target, target, None, None, None).await.unwrap();
            db.create_session(target, target, None).await.unwrap();
            db.ensure_session_roster(target, 1).await.unwrap();
            db.link_project_driver(target, target).await.unwrap();
        }
        db.post_to_channel("notice-only", "system", None, "system_notice", "A host notice", None).await.unwrap();
        let initial = r.bridge.machine_state_brief(db, "c").await.unwrap();
        assert_eq!(initial["project_drivers_not_started"], 4);

        db.post_to_channel("human", "user", None, "text", "first instruction", None).await.unwrap();
        db.post_to_channel("delegated", "system", None, "system_notice", "delegated instruction", None)
            .await.unwrap();
        let id = db.latest_message_id("delegated").await.unwrap();
        sqlx::query(
            "INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id)
             VALUES ('c', ?, 'first', 'delegated', 'fixture', ?)",
        ).bind(r.actor.participant_id).bind(id).execute(db.pool()).await.unwrap();
        db.set_staged_message("staged", Some("staged instruction")).await.unwrap();

        let brief = r.bridge.machine_state_brief(db, "c").await.unwrap();
        let whole = r.bridge.machine_state(db, "c").await;
        let contains = |rows: &Value, key: &str, id: &str| {
            rows.as_array().unwrap().iter().any(|row| row[key].as_str() == Some(id))
        };
        let visibility: Vec<_> = targets.into_iter().map(|id| (
            id,
            contains(&brief["sessions"], "id", id),
            contains(&whole["sessions"]["value"]["items"], "id", id),
            contains(&brief["cannot_be_woken"], "session", id),
        )).collect();
        assert_eq!(
            (brief["project_drivers_not_started"].as_u64(), whole["project_drivers_not_started"].as_u64(), visibility),
            (Some(1), Some(1), vec![
                ("human", true, true, true),
                ("delegated", true, true, true),
                ("staged", true, true, true),
                ("notice-only", false, false, false),
            ]),
            "waiting input must be visible in both reads and the brief wake summary",
        );
    }

    #[tokio::test]
    async fn restart_requirement_is_in_the_brief_app_line_when_measurable() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::new_with(None, Some(dir.path().to_owned()));
        let local = dir.path().join(".local");
        std::fs::create_dir_all(local.join("native")).unwrap();
        std::fs::write(local.join("bot-hq.db"), b"ab").unwrap();
        assert_eq!(host::app_line(&bridge).get("restart_wants_bytes"), Some(&Value::Null));
        std::fs::write(local.join("native/native.db"), b"cde").unwrap();
        let app = host::app_line(&bridge);
        #[cfg(unix)]
        assert_eq!(app["restart_wants_bytes"], (20_u64 << 30) + 15);
        #[cfg(not(unix))]
        assert_eq!(app["restart_wants_bytes"], Value::Null);
    }

    /// The whole of a small machine: the build, each account with its newest
    /// meters and its marks, each session in one line, and nothing private.
    #[tokio::test]
    async fn the_brief_read_holds_accounts_meters_marks_and_one_line_a_session() {
        let r = rig().await;
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().join("absent");
        let dir = dir.to_str().unwrap();
        sqlx::query("DELETE FROM models").execute(r.storage.pool()).await.unwrap();
        sqlx::query("INSERT INTO models(id,display_name,model_name,claude_config_dir) VALUES('m','M','model-a',?)").bind(dir).execute(r.storage.pool()).await.unwrap();
        r.storage.set_account_mark(dir, "private-org", "model-a", Some("private@example.com"), Some("2200-01-01T00:00:00Z"), "private text").await.unwrap();
        r.storage.set_account_mark(dir, "private-org", "model-b", None, Some("2000-01-01T00:00:00Z"), "over").await.unwrap();
        r.storage.set_account_mark(dir, "private-org", "", None, None, &format!("Your plan has ended {}", "x".repeat(100))).await.unwrap();
        let account = ProviderAccount::new(crate::agents::runtime::Runtime::ClaudeCode, dir);
        let elsewhere = ProviderAccount { provider: "codex", label: "/fixture/other".into() };
        let reading = |used_percent: f64, reset: &str| MeterReading { window: "five_hour".into(), used_percent, resets_at: Some(reset.parse().unwrap()) };
        r.bridge.note_provider_meters(&account, &[reading(41.6, "2200-01-01T00:00:00Z")]).await;
        r.bridge.note_provider_meters(&elsewhere, &[reading(99.0, "2000-01-01T00:00:00Z")]).await;
        r.storage.declare_session_halt("t", "eyes", &format!("Waiting for a word\nprivate {}", "x".repeat(400))).await.unwrap();
        let state = r.bridge.machine_state_brief(&r.storage, "c").await.unwrap();
        assert!(!state.to_string().contains("private") && !state.to_string().contains("example.com"), "{state}");
        assert_eq!(state["app"]["pid"], std::process::id());
        assert!(state["app"]["free_disk_bytes"].is_null(), "no data folder in this rig");
        let accounts = state["accounts"].as_array().unwrap();
        let own = accounts.iter().find(|a| a["account"] == account.to_string()).unwrap();
        assert_eq!(own["signed_in"], json!("unknown: missing"));
        assert_eq!(own["limits"], json!([{"model": "model-a", "until": "2200-01-01T00:00:00Z"}]));
        let line = own["refused"]["line"].as_str().unwrap();
        assert!(line.starts_with("Your plan has ended xxx") && line.len() == 80, "{line}");
        assert!(own["refused"]["at"].as_str().is_some_and(|at| at.len() == 20), "{own}");
        assert_eq!((own["meters"][0]["window"].as_str(), own["meters"][0]["used_percent"].as_f64()), (Some("five_hour"), Some(41.0)));
        assert_eq!(own["meters"][0]["resets_at"], "2200-01-01T00:00:00Z");
        assert!(own["meters"][0]["at"].is_string() && own["meters"][0].get("over").is_none());
        let other = accounts.iter().find(|a| a["account"] == "codex /fixture/other").unwrap();
        assert_eq!((other["meters"][0]["over"].as_bool(), other.get("signed_in")), (Some(true), None), "a window that has reset says nothing of now");
        let sessions = state["sessions"].as_array().unwrap();
        assert_eq!((sessions[0]["id"].as_str(), sessions[0]["state"].as_str(), sessions[0].get("dormant")), (Some("c"), Some("idle"), None));
        let t = sessions.iter().find(|s| s["id"] == "t").unwrap();
        assert_eq!((t["dormant"].as_bool(), t["halt"]["by"].as_str(), t["halt"]["reason"].as_str()), (Some(true), Some("eyes"), Some("Waiting for a word")));
        assert_eq!(state["native"], json!("not_connected"));
        assert_eq!(state["cannot_be_woken"], json!([{"session": "d", "agent": "hands", "why": "no runtime"}]));
        assert!(state.get("cut").is_none());
    }

    /// When the user last wrote and in which session, never what; nobody yet,
    /// and a row that can't be read, are said and stop nothing.
    #[tokio::test]
    async fn the_brief_read_says_when_and_where_the_user_last_wrote() {
        let r = rig().await;
        let read = || async { r.bridge.machine_state_brief(&r.storage, "c").await.unwrap() };
        assert_eq!(read().await.get("last_user"), Some(&Value::Null));
        for (session, id, at) in [("t", 1, "2026-01-02T03:04:05.678Z"), ("c", 2, "2026-01-02T01:00:00.000Z")] {
            r.storage.record_user_words(session, id, "the words themselves").await.unwrap();
            sqlx::query("UPDATE session_user_words SET created_at = ? WHERE session_id = ?").bind(at).bind(session).execute(r.storage.pool()).await.unwrap();
        }
        let state = read().await;
        assert_eq!(state["last_user"], json!({"session": "t", "at": "2026-01-02T03:04:05Z"}));
        assert!(!state.to_string().contains("themselves"), "{state}");
        sqlx::query("DROP TABLE session_user_words").execute(r.storage.pool()).await.unwrap();
        assert_eq!(read().await["last_user"], "unreadable");
    }

    /// A machine with more than fits stays inside the bound, says how much is
    /// not shown, and gives up the dormant sessions before a live one.
    #[tokio::test]
    async fn the_brief_read_stays_inside_its_bound_and_counts_what_it_cut() {
        let r = rig().await;
        for i in 0..60 {
            let id = format!("room-{i}");
            r.storage.create_session(&id, "t", None).await.unwrap();
            r.storage.declare_session_halt(&id, "hands", &"\"\\é".repeat(60)).await.unwrap();
        }
        r.storage.record_user_words("t", 1, "words").await.unwrap();
        let power = json!({"source":"battery","battery_percent":100,"idle_sleep_minutes":1,
            "checked_at":Utc::now(),"note":"Sessions, host commands and timed halts stop while the Mac sleeps."});
        r.bridge.machine_power.sample(async { Some(power.clone()) }).await;
        let state = r.bridge.machine_state_brief(&r.storage, "c").await.unwrap();
        assert_eq!(state.get("power"), Some(&power));
        assert!(state.to_string().len() <= BRIEF_MAX_BYTES);
        assert_eq!(state["last_user"]["session"], "t", "never cut: {state}");
        let sessions = state["sessions"].as_array().unwrap();
        assert_eq!(sessions[0]["id"], "c");
        assert!(sessions.len() > 5, "{state}");
        assert_eq!(state["cut"]["sessions"].as_u64().unwrap() as usize + sessions.len(), 63);
        // A session with no halt gains none by the cut.
        let mut halts = json!({"sessions": [{"id": "a", "dormant": true}, {"id": "b", "dormant": true, "title": "x".repeat(5000)}]});
        fit(&mut halts);
        assert_eq!(halts, json!({"sessions": [{"id": "a", "dormant": true}], "cut": {"sessions": 1}}));
        // Nothing left to give up but the lists themselves: it ends.
        let mut packed = json!({"sessions": [], "native": [], "accounts": [], "cannot_be_woken": [], "app": "x".repeat(5000)});
        fit(&mut packed);
        assert!(packed.get("cut").is_none());
    }

    /// A dormant controller with a waking condition watch is started by
    /// bot-hq when that condition ends, so it is not named: while the
    /// condition stands, and while its ending is owed the start (30 minutes).
    /// Not under a stored Pause, and not for a watch of events.
    #[tokio::test]
    async fn a_dormant_controller_its_condition_will_start_is_not_named() {
        let r = rig().await;
        let why = || async { r.bridge.controller_cannot_be_woken(&r.storage, "d", "hands").await };
        let actor = r.storage.controller_actor("d", "hands").await.unwrap();
        r.bridge.control_watch_upsert(&r.storage, &actor, "events", None, None, true).await.unwrap();
        assert_eq!(why().await.as_deref(), Some("no runtime"));
        r.bridge.time_watch_for_tests(&r.storage, &actor, "t", 60).await.unwrap();
        assert_eq!(why().await, None, "the condition is still checked");
        let paused = crate::storage::PausedBy::Controller { session: "c".into(), slug: "hands".into() };
        r.storage.record_pause("d", &paused, "at_rest").await.unwrap();
        assert_eq!(why().await.as_deref(), Some("no runtime"), "a Pause holds the start");
        sqlx::query("DELETE FROM session_pauses").execute(r.storage.pool()).await.unwrap();
        r.bridge.condition_clock_offset_secs.fetch_add(61, std::sync::atomic::Ordering::SeqCst);
        r.bridge.run_condition_pass().await;
        assert!(r.storage.control_watch(actor.participant_id, "t").await.unwrap().unwrap().ended.is_some());
        assert_eq!(why().await, None, "ended, and owed the start");
        r.bridge.condition_clock_offset_secs.fetch_add(31 * 60, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(why().await.as_deref(), Some("no runtime"), "given up after 30 minutes");
    }

    /// Each reason a controller cannot be given a turn, and the states that
    /// only look like one.
    #[tokio::test]
    async fn a_controller_that_nothing_would_wake_is_named_with_the_reason() {
        let r = rig().await;
        let why = || async { r.bridge.controller_cannot_be_woken(&r.storage, "c", "hands").await };
        assert_eq!(why().await, None, "idle, with no halt");
        r.storage.declare_session_halt("c", "hands", "your move").await.unwrap();
        assert_eq!(why().await.as_deref(), Some("halted, with no watch to wake it"));
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "passive", None, None, false).await.unwrap();
        assert!(why().await.is_some(), "a passive watch wakes nobody");
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "w", None, None, true).await.unwrap();
        assert_eq!(why().await, None);
        r.tracker.set_paused(true);
        assert_eq!(why().await.as_deref(), Some("paused"), "whatever watches it has");
        r.tracker.set_paused(false);
        let limit = format!("{PROVIDER_LIMIT_HALT_PREFIX} \"a limit\"");
        r.storage.declare_temporary_session_halt_stamped("c", "hands", &limit, "2200-01-01T00:00:00Z").await.unwrap();
        assert_eq!(why().await.as_deref(), Some("provider limit until 2200-01-01T00:00:00Z"));
        r.storage.declare_session_halt("c", "hands", &limit).await.unwrap();
        assert_eq!(why().await.as_deref(), Some("provider limit, and bot-hq no longer resumes it"));
        // What Relay reads of the same, a line a Driver session.
        use crate::signaling::bridge::control_watches::Stuck;
        assert_eq!(
            r.bridge.stuck_drivers(&r.storage).await.unwrap(),
            [
                ("c".to_string(), Stuck::ProviderLimit, "provider limit, and bot-hq no longer resumes it".to_string()),
                ("d".to_string(), Stuck::Other, "no runtime".to_string()),
            ]
        );
        assert!(r.bridge.control_watch_remove(&r.storage, &r.actor, "w").await.unwrap());
        r.storage.declare_temporary_session_halt_stamped("c", "hands", "a build", "2200-01-01T00:00:00Z").await.unwrap();
        assert_eq!(why().await, None, "its own countdown wakes it");
        r.storage.insert_tray_entry("c", "g1", "hands", crate::storage::QuestionKind::Approval, "git push", Some(&["Approve".into(), "Reject".into()]), None, Some("git push")).await.unwrap();
        assert_eq!(why().await.as_deref(), Some("a gate waits for the user"));
        r.bridge.notify_agent_health("c".into(), "hands", "dead");
        assert_eq!(why().await.as_deref(), Some("its runtime is dead"));
    }

    /// A controller whose turns fail is named by that, whatever would wake it:
    /// a watch, its countdown, or nothing with no halt. Not while it has a
    /// turn, and a Pause and a dead runtime are said first.
    #[tokio::test]
    async fn a_controller_whose_turns_fail_is_named_also_with_a_watch() {
        use crate::signaling::bridge::control_watches::Stuck;
        use crate::signaling::FailingOn;
        let r = rig().await;
        let stuck = || async { r.bridge.controller_stuck(&r.storage, "c", "hands").await };
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "w", None, None, true).await.unwrap();
        let limit = format!("{PROVIDER_LIMIT_HALT_PREFIX} \"a limit\"");
        r.storage.declare_session_halt("c", "hands", &limit).await.unwrap();
        r.bridge.turns_fail("c", "hands", FailingOn::Refused, "the plan has ended", "claude ~/.claude-2".into(), None);
        let since = r.bridge.turns_failing("c", "hands").unwrap().since;
        let refused = Some((Stuck::Failing, format!("the provider refuses claude ~/.claude-2 since {since}: \"the plan has ended\"")));
        assert_eq!(stuck().await, refused);
        r.storage.declare_temporary_session_halt_stamped("c", "hands", "a build", "2200-01-01T00:00:00Z").await.unwrap();
        assert_eq!(stuck().await, refused);
        r.storage.clear_session_halt("c").await.unwrap();
        assert_eq!(stuck().await, refused);
        for (on, words) in [
            (FailingOn::Network, "its turns fail on the network since "),
            (FailingOn::Provider, "its turns fail at the provider since "),
            (FailingOn::Other, "its turns fail since "),
        ] {
            r.bridge.turns_fail("c", "hands", on, &"x".repeat(300), "claude ~/.claude".into(), None);
            let (_, why) = stuck().await.unwrap();
            assert!(why.starts_with(words) && why.len() < 160, "{why}");
        }
        r.tracker.set_paused(true);
        assert_eq!(stuck().await, Some((Stuck::Other, "paused".into())));
        r.tracker.set_paused(false);
        r.tracker.set_busy_slug("hands", true);
        assert_eq!(stuck().await, None, "a turn runs");
        r.tracker.set_busy_slug("hands", false);
        r.bridge.notify_agent_health("c".into(), "hands", "dead");
        assert_eq!(stuck().await.map(|(kind, _)| kind), Some(Stuck::Dead));
        r.bridge.notify_agent_health("c".into(), "hands", "running");
        r.bridge.turns_fail_no_more("c", "hands");
        assert_eq!(stuck().await, None);
    }
}
