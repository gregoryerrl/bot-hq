//! Reconcile built-in Drivers against the project registry without starting
//! a runtime. Host startup decides separately which Drivers to bring back.

use super::{session::resolve_session_project, AppState};
use crate::storage::{Project, CONTROL_GRANT};
use crate::tauri_cmd::sessions::{create_session_record, ParticipantPick, SessionCreateInput, SessionCreateOptions};
use anyhow::Result;
use std::path::Path;

impl AppState {
    pub async fn reconcile_project_drivers(&self) {
        let _guard = self.project_driver_gate.lock().await;
        self.reconcile_project_drivers_locked().await;
    }

    pub(crate) async fn reconcile_project_drivers_locked(&self) {
        let projects = match self.storage.list_projects().await {
            Ok(projects) => projects,
            Err(error) => {
                tracing::warn!(%error, "listing projects for Driver reconciliation failed");
                return;
            }
        };
        for project in projects {
            if let Err(error) = self.reconcile_project_driver(&project).await {
                tracing::warn!(%error, project = %project.name, "reconciling the project's Driver failed");
            }
        }
    }

    async fn reconcile_project_driver(&self, project: &Project) -> Result<()> {
        if let Some(id) = self.storage.current_project_driver(&project.name).await? {
            if !project.registered {
                self.close_driver_for_project_removal(&id, None).await?;
            } else {
                self.sync_dormant_project_driver_repo(&id).await?;
            }
            return Ok(());
        }
        if !project.registered {
            return Ok(());
        }

        let mut candidates = Vec::new();
        for id in self.storage.controller_sessions_open().await? {
            if self.storage.project_driver_association(&id).await?.is_some() {
                continue;
            }
            let Some(session) = self.storage.get_session(&id).await? else { continue };
            let (owner, _) = resolve_session_project(
                &self.storage, session.base_repo_path.as_deref(),
                session.working_repo_path.as_deref().map(Path::new),
            ).await;
            if owner.as_deref() == Some(project.name.as_str()) {
                candidates.push((session.created_at, id));
            }
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        for (_, id) in candidates {
            if self.storage.controller_participants_of(&id).await?.is_empty() {
                continue;
            }
            if self.storage.link_project_driver(&project.name, &id).await? {
                self.notify_project_driver_changed();
                self.sync_dormant_project_driver_repo(&id).await?;
                return Ok(());
            }
        }

        let role = self.storage.list_roles().await?.into_iter().filter(|role| {
            role.participation_mode == crate::storage::MODE_ACTIVE
                && serde_json::from_str::<Vec<String>>(&role.capabilities)
                .is_ok_and(|grants| grants.iter().any(|grant| grant == CONTROL_GRANT))
        }).min_by_key(|role| (role.slug != "driver", role.id));
        let Some(role) = role else {
            tracing::info!(project = %project.name, "no role grants control_bot_hq for a project Driver");
            return Ok(());
        };
        let id = format!("s-{}", uuid::Uuid::new_v4().simple());
        create_session_record(self, SessionCreateInput {
            id: id.clone(),
            title: format!("{} Driver", project.display_name),
            repo_path: project.working_repo_path.clone(),
            project: Some(project.name.clone()),
            multi_participant: None,
            slot0_model_id: None,
            slot1_model_id: None,
            options: SessionCreateOptions {
                use_worktree: Some(false),
                participants: Some(vec![ParticipantPick {
                    role_id: role.id, model_id: None, effort: None, ultracode: None,
                    color: None, label: None,
                }]),
                ..Default::default()
            },
        }, None, true).await?;
        self.notify_project_driver_changed();
        self.notify_session_created(&id);
        Ok(())
    }

    pub(crate) async fn unregister_project_and_driver(&self, name: &str) -> Result<()> {
        let _guard = self.project_driver_gate.lock().await;
        if let Some(id) = self.storage.current_project_driver(name).await? {
            self.close_driver_for_project_removal(&id, Some(name)).await?;
        } else {
            self.storage.unregister_project(name).await?;
        }
        self.reconcile_project_drivers_locked().await;
        Ok(())
    }

    pub(crate) fn notify_project_driver_changed(&self) {
        if let Some(app) = self.app_handle.get() {
            crate::tauri_cmd::cl::emit_project_driver_changed(app);
        }
    }

    async fn sync_dormant_project_driver_repo(&self, id: &str) -> Result<()> {
        let lifecycle = self.lifecycle_lock(id);
        let _guard = lifecycle.lock().await;
        if !self.sessions.lock().await.contains_key(id) {
            self.sync_project_driver_repo_for_start(id).await?;
        }
        Ok(())
    }

    /// The caller owns this session's lifecycle and no old handle is running.
    pub(super) async fn sync_project_driver_repo_for_start(&self, id: &str) -> Result<()> {
        if self.storage.sync_project_driver_repo(id).await? {
            self.notify_project_driver_changed();
        }
        Ok(())
    }

    pub async fn respawn_project_drivers(&self) {
        let projects = match self.storage.list_projects().await {
            Ok(projects) => projects,
            Err(error) => {
                tracing::warn!(%error, "boot: could not list project Drivers");
                return;
            }
        };
        for id in projects.into_iter().filter(|row| row.registered && row.driver_worked).filter_map(|row| row.driver_session_id) {
            if self.stays_paused_at_boot(&id).await {
                continue;
            }
            if let Err(error) = self.ensure_project_driver_started_quietly(&id).await {
                tracing::warn!(%error, session_id = %id, "boot: a project Driver did not start");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{ParticipantDraft, Role, RoleDraft, Storage, MODE_ACTIVE};
    use std::sync::Arc;

    async fn fixture() -> (Arc<AppState>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::memory().await.unwrap().with_handoff_dir(temp.path().join("handoffs"));
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(bridge).await.unwrap();
        let paths = crate::paths::Paths::for_data_dir(temp.path().to_path_buf());
        (AppState::new_shared(paths, storage, server).await, temp)
    }

    async fn controller(storage: &Storage, name: &str) -> Role {
        storage.create_role(&RoleDraft {
            display_name: name.into(),
            capabilities: "[\"control_bot_hq\"]".into(),
            participation_mode: MODE_ACTIVE.into(),
            ..Default::default()
        }).await.unwrap()
    }

    async fn register(storage: &Storage, name: &str, path: Option<&str>) {
        storage.upsert_project(name, name, path, None, None).await.unwrap();
    }

    #[tokio::test]
    async fn project_driver_pass_adopts_newest_and_creates_one_dormant_record() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        let alternate = controller(storage, "Controller").await;
        storage.create_role(&RoleDraft {
            display_name: "Driver".into(),
            capabilities: "[\"control_bot_hq\"]".into(),
            participation_mode: "on_mention".into(),
            ..Default::default()
        }).await.unwrap();
        register(storage, "alpha", Some("/fixtures/checkout")).await;
        register(storage, "beta", Some("")).await;
        for id in ["earlier", "later"] {
            storage.create_session(id, id, Some("/fixtures/checkout")).await.unwrap();
            storage.seed_session_roster(id, &[ParticipantDraft {
                role_id: alternate.id, model_id: None, effort: None, ultracode: None,
                color: None, label: None,
            }]).await.unwrap();
        }
        sqlx::query("UPDATE sessions SET created_at = CASE id WHEN 'earlier' THEN '2026-01-01' ELSE '2026-01-02' END")
            .execute(storage.pool()).await.unwrap();
        core.reconcile_project_drivers().await;
        let beta = storage.current_project_driver("beta").await.unwrap().unwrap();
        assert_eq!(storage.current_project_driver("alpha").await.unwrap().as_deref(), Some("later"));
        assert_eq!(storage.get_session("earlier").await.unwrap().unwrap().driver_of, None);
        let row = storage.get_session(&beta).await.unwrap().unwrap();
        assert_eq!(row.title, "beta Driver");
        assert!(row.working_repo_path.is_none() && row.base_repo_path.is_none());
        let roster = storage.participants_for_session(&beta).await.unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].role_id, Some(alternate.id));
        assert_eq!(storage.latest_message_id(&beta).await.unwrap(), 0);
        assert!(core.sessions.lock().await.is_empty());
        core.reconcile_project_drivers().await;
        assert_eq!(storage.list_active_sessions().await.unwrap().len(), 3);
        assert_eq!(storage.current_project_driver("beta").await.unwrap().as_deref(), Some(beta.as_str()));
    }

    #[tokio::test]
    async fn project_driver_pass_isolates_errors_and_does_nothing_without_a_role() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        register(storage, "alpha", None).await;
        register(storage, "beta", None).await;
        core.reconcile_project_drivers().await;
        assert!(storage.list_active_sessions().await.unwrap().is_empty());
        controller(storage, "Driver").await;
        sqlx::query(
            "CREATE TRIGGER refuse_alpha BEFORE INSERT ON project_drivers WHEN NEW.project = 'alpha'
             BEGIN SELECT RAISE(ABORT, 'fixture refusal'); END",
        ).execute(storage.pool()).await.unwrap();
        core.reconcile_project_drivers().await;
        assert!(storage.current_project_driver("alpha").await.unwrap().is_none());
        assert!(storage.current_project_driver("beta").await.unwrap().is_some());
        assert_eq!(storage.list_active_sessions().await.unwrap().len(), 1, "a failed link leaves no session row");
    }

    #[tokio::test]
    async fn project_driver_close_replaces_it_and_unregistration_keeps_the_record() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        controller(storage, "Driver").await;
        register(storage, "alpha", None).await;
        core.reconcile_project_drivers().await;
        let first = storage.current_project_driver("alpha").await.unwrap().unwrap();
        storage.upsert_session_document(&first, "notes", "history", None).await.unwrap();
        core.close_session(&first, true, crate::core::close_learnings::ClosePath::User).await.unwrap();
        let next = storage.current_project_driver("alpha").await.unwrap().unwrap();
        assert_ne!(first, next);
        assert!(storage.reopen_session(&first).await.unwrap());
        assert_eq!(storage.get_session(&first).await.unwrap().unwrap().driver_of, None);
        storage.rename_project("alpha", "new", "New").await.unwrap();
        core.reconcile_project_drivers().await;
        assert_eq!(storage.current_project_driver("new").await.unwrap().as_deref(), Some(next.as_str()));
        storage.unregister_project("new").await.unwrap();
        core.reconcile_project_drivers().await;
        assert!(storage.current_project_driver("new").await.unwrap().is_none());
        assert!(storage.get_session(&next).await.unwrap().unwrap().closed_at.is_some());
        assert_eq!(storage.session_document_by_slug(&first, "notes").await.unwrap().unwrap().body, "history");
    }

    #[tokio::test]
    async fn project_driver_is_replaced_when_the_close_tail_fails() {
        let (core, _temp) = fixture().await;
        register(&core.storage, "alpha", None).await;
        controller(&core.storage, "Driver").await;
        core.reconcile_project_drivers().await;
        let first = core.storage.current_project_driver("alpha").await.unwrap().unwrap();
        core.storage.close_session(&first, true).await.unwrap();
        let result = core.finish_session_close(
            &first, crate::core::close_learnings::ClosePath::User,
            Err(anyhow::anyhow!("shutdown was unconfirmed")),
        ).await;
        assert!(result.is_err(), "the caller still learns that the close tail failed");
        let next = core.storage.current_project_driver("alpha").await.unwrap().unwrap();
        assert_ne!(first, next);
    }

    #[tokio::test]
    async fn project_driver_rename_rejects_a_running_change_but_stops_a_finished_one() {
        let (core, _temp) = fixture().await;
        let (mut handle, _input) = crate::core::session::stub_session_for_tests("driver", &core.bridge).await;
        let (change, finished) = crate::core::participant_runtime::ChangeRun::new("model".into());
        handle.change_run = Some(change);
        core.sessions.lock().await.insert("driver".into(), handle);
        let lifecycle = core.lifecycle_lock("driver");
        let _guard = lifecycle.lock().await;
        assert!(core.quiesce_driver_for_rename("driver").await.is_err());
        assert!(core.sessions.lock().await.contains_key("driver"));
        drop(finished);
        assert!(core.quiesce_driver_for_rename("driver").await.unwrap());
        assert!(!core.sessions.lock().await.contains_key("driver"));
    }

    #[tokio::test]
    async fn project_driver_boot_starts_only_worked_unpaused_drivers_and_restores_a_stage() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        for name in ["broken", "cold", "paused", "quiet", "staged"] {
            register(storage, name, None).await;
            storage.create_session(name, name, None).await.unwrap();
            storage.link_project_driver(name, name).await.unwrap();
            if name != "cold" {
                assert!(storage.set_current_turn(name, Some(1)).await);
                assert!(!storage.set_current_turn(name, None).await);
            }
        }
        sqlx::query("INSERT INTO session_pauses (session_id, paused_at, paused_by, state, state_at) VALUES ('paused', 'now', 'user', 'at_rest', 'now')")
            .execute(storage.pool()).await.unwrap();
        storage.set_staged_message("staged", Some("queued earlier")).await.unwrap();
        let started = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        core.set_session_starter_with_intent(Arc::new({
            let started = Arc::clone(&started);
            let inputs = Arc::clone(&inputs);
            let bridge = Arc::clone(&core.bridge);
            move |id, quiet| {
                let tx = tx.clone();
                let bridge = Arc::clone(&bridge);
                let inputs = Arc::clone(&inputs);
                started.lock().unwrap().push((id.clone(), quiet));
                Box::pin(async move {
                    anyhow::ensure!(id != "broken", "fixture failure");
                    let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    inputs.lock().unwrap().push(input);
                    if id == "staged" { bridge.register_session_sequencer(id, tx).await; }
                    Ok(handle)
                })
            }
        }));
        core.respawn_project_drivers().await;
        let seen = started.lock().unwrap().clone();
        assert_eq!(seen.iter().map(|(id, quiet)| (id.as_str(), *quiet)).collect::<Vec<_>>(), [
            ("broken", true), ("quiet", true), ("staged", true),
        ]);
        assert_eq!(storage.latest_message_id("quiet").await.unwrap(), 0);
        assert!(!core.sessions.lock().await["quiet"].activity.turn_in_flight());
        assert!(matches!(rx.try_recv(), Ok(crate::core::sequencer::SequencerCommand::MessageStaged)));
        assert_eq!(core.staged_response("staged").await.unwrap().text, "queued earlier");
        core.deliver_staged("staged").await;
        let messages = storage.messages_for_session("staged", None).await.unwrap();
        assert!(messages.iter().any(|row| row.content == "queued earlier"));
        assert!(storage.staged_message("staged").await.unwrap().is_none());
        core.ensure_session_started("cold").await.unwrap();
        assert_eq!(started.lock().unwrap().last().map(|(id, quiet)| (id.as_str(), *quiet)), Some(("cold", false)));
    }

    #[tokio::test]
    async fn project_driver_view_keeps_a_cold_driver_down_until_explicit_input() {
        use crate::tauri_cmd::tray::{send_user_response_from_window, StagedPick};
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        for id in ["typed", "answered", "ordinary"] {
            storage.create_session(id, id, None).await.unwrap();
            if id != "ordinary" {
                register(storage, id, None).await;
                storage.link_project_driver(id, id).await.unwrap();
            }
        }
        storage.insert_tray_entry("answered", "pick", "hands", crate::storage::QuestionKind::Choice,
            "Proceed?", Some(&["yes".into(), "no".into()]), None, None).await.unwrap();
        let kicks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        core.set_session_starter(Arc::new({
            let kicks = Arc::clone(&kicks);
            let inputs = Arc::clone(&inputs);
            let bridge = Arc::clone(&core.bridge);
            move |id| {
                let inputs = Arc::clone(&inputs);
                let bridge = Arc::clone(&bridge);
                kicks.lock().unwrap().push(id.clone());
                Box::pin(async move {
                    let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    if id != "ordinary" {
                        handle.activity.defer_idle_nudge();
                    }
                    inputs.lock().unwrap().push(input);
                    Ok(handle)
                })
            }
        }));
        core.ensure_session_started_for_view("typed").await.unwrap();
        core.ensure_session_started_for_view("answered").await.unwrap();
        assert!(kicks.lock().unwrap().is_empty(), "mount spent a first start on a cold Driver");
        send_user_response_from_window(&core, "typed", "first instruction", Vec::new()).await.unwrap();
        send_user_response_from_window(&core, "answered", "", vec![StagedPick {
            choice_id: "pick".into(), picked: "yes".into(),
        }]).await.unwrap();
        core.ensure_session_started_for_view("ordinary").await.unwrap();
        assert_eq!(*kicks.lock().unwrap(), ["typed", "answered", "ordinary"]);
        assert_eq!(storage.get_tray_entry("pick").await.unwrap().unwrap().status, "answered");
        assert_eq!(storage.count_user_messages("typed").await.unwrap(), 1);
        for id in ["typed", "answered"] {
            let sessions = core.sessions.lock().await;
            let activity = &sessions[id].activity;
            assert!(!activity.turn_in_flight(), "the fixture should never deal the input");
            assert!(activity.idle_nudge_due(std::time::Instant::now(), std::time::Duration::ZERO),
                "user input without a deal must arm idle nudges for {id}");
        }
    }

    #[tokio::test]
    async fn project_driver_syncs_direct_repo_without_moving_a_live_runtime_or_worktree() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        register(storage, "alpha", Some("/fixtures/old")).await;
        register(storage, "beta", Some("/fixtures/old")).await;
        for (project, id) in [("alpha", "driver"), ("beta", "isolated")] {
            storage.create_session(id, id, Some("/fixtures/old")).await.unwrap();
            storage.link_project_driver(project, id).await.unwrap();
        }
        storage.post_to_channel("driver", "user", None, "system_notice",
            "Delegated message from a controller: check this later", None).await.unwrap();
        storage.set_session_base_repo("isolated", Some("/fixtures/base")).await.unwrap();
        register(storage, "alpha", Some("/fixtures/next")).await;
        core.reconcile_project_drivers().await;
        let working = |id: &'static str| async move { storage.get_session(id).await.unwrap().unwrap().working_repo_path };
        assert_eq!(working("driver").await.as_deref(), Some("/fixtures/next"));
        assert_eq!(working("isolated").await.as_deref(), Some("/fixtures/old"));

        let (handle, _input) = crate::core::session::stub_session_for_tests("driver", &core.bridge).await;
        handle.activity.mark_busy_for_epoch("hands", 1);
        core.sessions.lock().await.insert("driver".into(), handle);
        register(storage, "alpha", Some("")).await;
        core.reconcile_project_drivers().await;
        assert_eq!(working("driver").await.as_deref(), Some("/fixtures/next"), "the live checkout moved");
        let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        core.set_session_starter(Arc::new({
            let storage = storage.clone();
            let bridge = Arc::clone(&core.bridge);
            move |id| {
                let storage = storage.clone();
                let bridge = Arc::clone(&bridge);
                let inputs = Arc::clone(&inputs);
                Box::pin(async move {
                    assert_eq!(storage.get_session(&id).await.unwrap().unwrap().working_repo_path, None);
                    let (handle, input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    inputs.lock().unwrap().push(input);
                    Ok(handle)
                })
            }
        }));
        core.restart_session("driver").await.unwrap();
        assert_eq!(working("driver").await, None);
    }

    #[tokio::test]
    async fn project_driver_fallback_adoption_preserves_the_repo_when_the_project_path_is_unset() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        let role = controller(storage, "Driver").await;
        register(storage, "alpha", None).await;
        storage.create_session("worked", "Previously worked", Some("/fixtures/alpha")).await.unwrap();
        storage.seed_session_roster("worked", &[ParticipantDraft {
            role_id: role.id, model_id: None, effort: None, ultracode: None,
            color: None, label: None,
        }]).await.unwrap();
        storage.set_current_turn("worked", Some(1)).await;
        storage.set_current_turn("worked", None).await;
        core.reconcile_project_drivers().await;
        let adopted = storage.get_project("alpha").await.unwrap().unwrap();
        assert_eq!(adopted.driver_session_id.as_deref(), Some("worked"));
        assert!(adopted.driver_worked);
        assert_eq!(storage.get_session("worked").await.unwrap().unwrap().working_repo_path.as_deref(), Some("/fixtures/alpha"));
    }

    #[tokio::test]
    async fn project_driver_pins_a_saved_checkout_through_adoption_and_start() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        let role = controller(storage, "Driver").await;
        let cases = [
            ("saved", Some("saved-thread"), Some("saved-anchor"), true, false),
            ("resume-only", Some("other-thread"), None, false, false),
            ("anchor-only", None, Some("another-anchor"), false, false),
            ("worked-only", None, None, true, false),
            ("oriented", None, None, false, true),
        ];
        for (name, resume, anchor, worked, boot) in cases {
            register(storage, name, Some("/fixtures/new")).await;
            let old_path = format!("/fixtures/{name}");
            storage.create_session(name, name, Some(&old_path)).await.unwrap();
            let draft = ParticipantDraft {
                role_id: role.id, model_id: None, effort: None, ultracode: None,
                color: None, label: None,
            };
            let drafts = if name == "resume-only" { vec![draft.clone(), draft] } else { vec![draft] };
            let roster = storage.seed_session_roster(name, &drafts).await.unwrap();
            if let Some(id) = resume {
                storage.set_participant_claude_id(name, roster[0], id).await.unwrap();
            }
            if name == "resume-only" {
                sqlx::query("UPDATE session_participants SET enabled = 0 WHERE id = ?")
                    .bind(roster[0]).execute(storage.pool()).await.unwrap();
            }
            if let Some(sha) = anchor {
                storage.set_session_start_sha_if_absent(name, sha).await.unwrap();
            }
            if worked {
                storage.set_current_turn(name, Some(roster[0])).await;
                storage.set_current_turn(name, None).await;
            }
            if boot {
                storage.post_to_channel(name, "user", None, "boot", "orientation", None).await.unwrap();
            }
        }
        core.reconcile_project_drivers().await;
        for (name, _, _, _, _) in cases {
            let old_path = format!("/fixtures/{name}");
            assert_eq!(storage.current_project_driver(name).await.unwrap().as_deref(), Some(name));
            assert_eq!(storage.get_session(name).await.unwrap().unwrap().working_repo_path.as_deref(), Some(old_path.as_str()),
                "adoption moved the checkout for {name}");
            register(storage, name, Some("")).await;
        }

        let bridge = Arc::clone(&core.bridge);
        core.set_session_starter(Arc::new(move |id| {
            let bridge = Arc::clone(&bridge);
            Box::pin(async move {
                let (handle, _input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                Ok(handle)
            })
        }));
        for (name, resume, anchor, _, _) in cases {
            core.ensure_session_started(name).await.unwrap();
            let old_path = format!("/fixtures/{name}");
            assert_eq!(storage.get_session(name).await.unwrap().unwrap().working_repo_path.as_deref(), Some(old_path.as_str()),
                "startup moved the checkout for {name}");
            assert_eq!(storage.session_start_sha(name).await.unwrap().as_deref(), anchor);
            assert_eq!(storage.participants_for_session(name).await.unwrap()[0].claude_session_id.as_deref(), resume);
        }

        register(storage, "saved", Some("/fixtures/new")).await;
        core.close_session("saved", true, crate::core::close_learnings::ClosePath::User).await.unwrap();
        let replacement = storage.current_project_driver("saved").await.unwrap().unwrap();
        assert_ne!(replacement, "saved");
        assert_eq!(storage.get_session(&replacement).await.unwrap().unwrap().working_repo_path.as_deref(), Some("/fixtures/new"));
    }

    #[tokio::test]
    async fn project_driver_restart_leaves_only_unworked_dormant_drivers_down() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        for id in ["cold", "worked", "live", "ordinary"] {
            storage.create_session(id, id, None).await.unwrap();
            if id != "ordinary" {
                register(storage, id, None).await;
                storage.link_project_driver(id, id).await.unwrap();
            }
        }
        storage.set_current_turn("worked", Some(1)).await;
        storage.set_current_turn("worked", None).await;
        let (handle, _input) = crate::core::session::stub_session_for_tests("live", &core.bridge).await;
        core.sessions.lock().await.insert("live".into(), handle);
        let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        core.set_session_starter(Arc::new({
            let starts = Arc::clone(&starts);
            let bridge = Arc::clone(&core.bridge);
            move |id| {
                starts.lock().unwrap().push(id.clone());
                let bridge = Arc::clone(&bridge);
                Box::pin(async move {
                    let (handle, _input) = crate::core::session::stub_session_for_tests(&id, &bridge).await;
                    Ok(handle)
                })
            }
        }));
        for id in ["cold", "worked", "live", "ordinary"] {
            core.restart_session(id).await.unwrap();
        }
        assert_eq!(*starts.lock().unwrap(), ["worked", "live", "ordinary"]);
    }

    #[tokio::test]
    async fn project_driver_failed_registry_stop_leaves_the_original_link_visible() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        controller(storage, "Driver").await;
        register(storage, "alpha", Some("/fixtures/checkout")).await;
        core.reconcile_project_drivers().await;
        let id = storage.current_project_driver("alpha").await.unwrap().unwrap();
        let (mut handle, _input) = crate::core::session::stub_session_for_tests(&id, &core.bridge).await;
        let (kill, killed) = tokio::sync::oneshot::channel();
        let (receipt, observer) = tokio::sync::watch::channel(None);
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel(1);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel(1);
        let (_event_tx, event_rx) = tokio::sync::mpsc::channel(1);
        handle.participants[0].handle = crate::agents::AgentHandle::from_parts(
            "hands".into(), id.as_str(), event_rx, input_tx, control_tx, kill,
        ).with_stop_observer(observer);
        handle.activity.mark_busy_for_epoch("hands", 1);
        core.sessions.lock().await.insert(id.clone(), handle);
        let unregister = tokio::spawn({
            let core = Arc::clone(&core);
            async move { core.unregister_project_and_driver("alpha").await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), killed).await.unwrap().unwrap();
        let project = storage.get_project("alpha").await.unwrap().unwrap();
        assert!(project.registered, "unregister committed before the Driver's stop was confirmed");
        assert_eq!(project.driver_session_id.as_deref(), Some(id.as_str()), "shutdown concealed a live Driver");
        assert!(core.ensure_session_started(&id).await.unwrap_err().to_string().contains("is closing"));
        receipt.send_replace(Some(Err("fixture could not confirm exit".into())));
        assert!(unregister.await.unwrap().unwrap_err().to_string().contains("fixture could not confirm exit"));
        let project = storage.get_project("alpha").await.unwrap().unwrap();
        assert!(project.registered);
        assert_eq!(project.working_repo_path.as_deref(), Some("/fixtures/checkout"));
        assert_eq!(project.driver_session_id.as_deref(), Some(id.as_str()));
        assert!(storage.session_halt(&id).await.unwrap().is_none());
        assert_eq!(storage.turn_cuts(&id, "hands"), [crate::agents::turn_cut::TurnCut::SessionRestart]);

        assert!(core.close_driver_for_project_removal(&id, None).await.is_err());
        core.reconcile_project_drivers().await;
        assert_eq!(storage.current_project_driver("alpha").await.unwrap().as_deref(), Some(id.as_str()));
        assert_eq!(storage.list_active_sessions().await.unwrap().len(), 1);
        receipt.send_replace(Some(Ok(())));
        core.unregister_project_and_driver("alpha").await.unwrap();
        assert!(!storage.get_project("alpha").await.unwrap().unwrap().registered);
        assert!(storage.get_session(&id).await.unwrap().unwrap().closed_at.is_some());
    }

    #[tokio::test]
    async fn project_driver_failed_registry_write_after_stop_leaves_it_startable() {
        let (core, _temp) = fixture().await;
        let storage = &core.storage;
        controller(storage, "Driver").await;
        register(storage, "alpha", None).await;
        core.reconcile_project_drivers().await;
        let id = storage.current_project_driver("alpha").await.unwrap().unwrap();
        let (handle, _input) = crate::core::session::stub_session_for_tests(&id, &core.bridge).await;
        core.sessions.lock().await.insert(id.clone(), handle);
        sqlx::query(
            "CREATE TRIGGER refuse_unregister BEFORE UPDATE OF unregistered ON projects
             WHEN NEW.unregistered = 1 BEGIN SELECT RAISE(ABORT, 'registry fixture refusal'); END",
        ).execute(storage.pool()).await.unwrap();
        assert!(core.unregister_project_and_driver("alpha").await.is_err());
        assert!(storage.get_project("alpha").await.unwrap().unwrap().registered);
        assert_eq!(storage.current_project_driver("alpha").await.unwrap(), Some(id.clone()));
        assert!(storage.get_session(&id).await.unwrap().unwrap().closed_at.is_none());
        assert!(!core.sessions.lock().await.contains_key(&id));
        let bridge = Arc::clone(&core.bridge);
        core.set_session_starter(Arc::new(move |sid| {
            let bridge = Arc::clone(&bridge);
            Box::pin(async move {
                let (handle, _input) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
                Ok(handle)
            })
        }));
        core.ensure_session_started(&id).await.expect("a failed registry write left the closing mark set");
        assert!(core.sessions.lock().await.contains_key(&id));
    }
}
