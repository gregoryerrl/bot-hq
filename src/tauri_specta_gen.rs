//! Composes the tauri-specta `Builder` for the full command set.
//!
//! Re-export TypeScript bindings via `Builder::export(...)` at startup so
//! the frontend's `frontend/src/lib/bindings.ts` stays in lockstep with
//! the Rust command signatures + `AppError` shape + view types. Runtime
//! emit lives in Batch 4's `main.rs`.
//!
//! Note: i64 fields (e.g. message ids) map to TS `number` via
//! `BigIntExportBehavior::Number`. JS numbers are float64 — values stay
//! exact up to 2^53. Sqlite ROWIDs we use are bounded well below that.

pub fn typescript_config() -> specta_typescript::Typescript {
    // `@ts-nocheck` suppresses tsc on the generated file itself. The frontend
    // tsconfig enables `noUnusedLocals`, and tauri-specta unconditionally
    // imports `TAURI_CHANNEL` + emits `__makeEvents__` whether commands use
    // them or not — both trip the rule. Type-checking still happens at the
    // call sites that import from this file; the file is a thin pass-through.
    specta_typescript::Typescript::default()
        .header("// @ts-nocheck")
        .bigint(specta_typescript::BigIntExportBehavior::Number)
}

use crate::tauri_cmd::{
    claude_config, cl, critical, day, docs, files, find, findings, meeting, messages, models, native, notifications, participant_changes, plugin_api, plugins, policy, roles, sessions, telemetry, terminal, tool_gate, watches,
    tray, updates, window_commands,
};
use tauri_specta::{collect_commands, Builder};

pub fn builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        // Sessions
        sessions::create_session,
        sessions::get_session,
        sessions::get_session_runtime,
        sessions::get_session_pause,
        sessions::get_session_project_info,
        sessions::get_session_accepts_relay,
        sessions::set_session_accepts_relay,
        // Relay slice 1: which open sessions are Drivers.
        sessions::list_controller_sessions,
        critical::list_stuck_drivers,
        critical::get_restart_trouble,
        // Relay R3: which Driver last instructed each open session.
        sessions::list_session_drivers,
        sessions::list_task_drivers,
        // rc3 D10: the roster read that replaced every brian_*/rain_* pair.
        sessions::list_session_participants,
        participant_changes::get_session_participant_controls,
        participant_changes::change_session_participant,
        participant_changes::cancel_session_participant_change,
        // WS1c: per-participant delivery lag — the starvation chip's read.
        sessions::session_participant_backlogs,
        // rc3 P1: what a running participant was actually told.
        sessions::get_participant_system_prompt,
        // rc3 P7: what its context window was doing, closed session included.
        sessions::list_participant_context_readings,
        sessions::check_session_dirty,
        sessions::session_worktree_kept,
        sessions::list_sessions,
        sessions::list_closed_sessions,
        sessions::respawn_session,
        sessions::reopen_session,
        sessions::swap_session_order,
        sessions::restart_session,
        sessions::advance_session_phase,
        sessions::cancel_session_turn,
        sessions::resume_session,
        sessions::rename_session,
        sessions::get_session_phase,
        sessions::close_session,
        // Messages
        messages::get_session_messages,
        messages::broadcast_message,
        // Relay slice 1: the user's own words of a session.
        messages::get_session_user_words,
        // Relay: what a Driver itself said, however long it has worked since.
        messages::get_driver_lines,
        // Relay: a session's last words and its Driver's to it, whole.
        messages::read_session_last_words,
        // Relay slice 3: Day and Records — the FOR YOU documents, the user's
        // last words and the control-events journal. Done and Put it back
        // belong to the user.
        day::list_action_items,
        day::read_action_item,
        day::set_action_item_done,
        day::list_settled_documents,
        day::put_document_back,
        day::get_last_user_activity,
        day::list_control_events,
        watches::list_session_watches,
        // Terminal subtab (per-session PTY)
        // The session meeting (voice meeting slice 1): the work hold.
        meeting::meeting_hold_get,
        meeting::meeting_hold_set,
        meeting::meeting_models,
        meeting::meeting_get,
        meeting::meeting_start,
        meeting::meeting_connect,
        meeting::meeting_send_text,
        meeting::meeting_diag,
        meeting::meeting_pause,
        meeting::meeting_resume,
        meeting::meeting_end_paused,
        meeting::meeting_orient,
        meeting::meeting_prepare_notes,
        meeting::meeting_notes_save,
        meeting::meeting_notes_discard,
        meeting::meeting_stop_talking,
        meeting::meeting_set_depth,
        meeting::meeting_cancel_research,
        meeting::meeting_end,
        terminal::terminal_input,
        terminal::terminal_resize,
        terminal::terminal_snapshot,
        // Native tasks (the planner): a project's tasks, their sessions and
        // views. A view is typed into through the terminal commands above.
        native::native_health,
        native::native_projects,
        native::native_project_enable,
        native::native_project_set_git_rule,
        native::native_project_set_max_running,
        native::native_project_pause,
        native::native_project_resume,
        native::native_pause_all,
        native::native_resume_all,
        native::native_project_look,
        native::native_tasks,
        native::native_task_create,
        native::native_task_detail,
        native::native_task_set_status,
        native::native_task_archive,
        native::native_task_restore,
        native::native_task_start,
        native::native_start_request_cancel,
        native::native_task_follow_up,
        native::native_task_hold,
        native::native_task_deliver_now,
        native::native_task_stop,
        native::native_task_remove,
        native::native_task_release,
        native::native_follow_up_send_again,
        native::native_follow_up_cancel,
        native::native_project_setup_open,
        native::native_checkout_trust_open,
        native::native_checkout_trust_close,
        native::native_checkout_trust_ping,
        native::native_task_view_open,
        native::native_task_view_close,
        // Agent configs
        // Roles tab (rc3 D8: the Roles tab owns the default model)
        roles::list_roles,
        roles::create_role,
        roles::update_role,
        roles::archive_role,
        roles::list_capabilities,
        roles::resolve_role_preset_offer,
        roles::get_role_default_prose,
        // Models registry + default-model setting
        models::list_models,
        models::set_model_favorite,
        models::upsert_model,
        models::account_setup_commands,
        models::list_account_marks,
        models::clear_account_mark,
        models::delete_model,
        models::get_app_setting,
        models::set_app_setting,
        // CL
        cl::cl_index_search,
        cl::cl_folder_search,
        cl::cl_rescan,
        cl::cl_retrieval_stats,
        cl::list_projects,
        cl::cl_read_file,
        cl::cl_write_file,
        cl::cl_set_description,
        cl::cl_set_agent_visibility,
        cl::cl_set_folder_description,
        cl::cl_delete_folder_description,
        cl::cl_register_project,
        cl::cl_unregister_project,
        cl::cl_create_project,
        cl::cl_delete_project,
        cl::cl_rename_project,
        cl::cl_create_file,
        cl::cl_mkdir,
        cl::cl_rename,
        cl::cl_delete_path,
        // Tool Gate (global gated-Bash keywords)
        tool_gate::get_tool_gate_keywords,
        tool_gate::set_tool_gate_keywords,
        tool_gate::resolve_gate_preset_offer,
        // Policy (3-tier toggles: global / project / session — user-only)
        policy::get_general_policy,
        policy::set_general_policy,
        policy::get_project_policy,
        policy::get_project_prod_read_readiness,
        policy::set_project_policy,
        policy::get_session_policy,
        policy::set_session_policy,
        policy::get_session_tool_gate,
        policy::set_session_tool_gate,
        policy::resolve_policy_preset_offer,
        // Claude Config (surface + override the config agents inherit)
        claude_config::claude_config_read,
        claude_config::get_claude_overrides,
        claude_config::set_claude_overrides,
        claude_config::claude_config_set_string,
        claude_config::claude_config_set_bool,
        claude_config::claude_config_set_plugin_enabled,
        // Tray (choices / approvals / halts)
        tray::resolve_choice,
        tray::send_user_response,
        tray::get_session_halt,
        tray::list_session_halts,
        tray::stage_user_response,
        tray::unstage_user_response,
        tray::get_staged_response,
        tray::discard_choice,
        tray::list_session_tray,
        tray::list_pending_tray,
        tray::cancel_scheduled_gate,
        tray::list_scheduled_gates,
        // Workspace file preview (full-screen viewer)
        files::read_workspace_file,
        files::save_pasted_file,
        // Find in record: the window's search, and nobody else's.
        find::find_in_record,
        find::find_page,
        find::read_found,
        find::read_record_around,
        find::find_state,
        // Findings (EYES-sign-off gate)
        findings::list_session_findings,
        // Session documents
        docs::list_project_documents,
        docs::read_project_document,
        docs::session_doc_list,
        docs::session_doc_read,
        docs::session_doc_search,
        docs::session_doc_save,
        docs::session_doc_delete,
        docs::validate_model,
        // Plugins
        plugins::preview_plugin_manifest,
        plugins::install_plugin,
        plugins::reapprove_linked_plugin,
        plugins::reinstall_plugin,
        plugins::update_plugin_from_source,
        plugins::list_installed_plugins,
        plugins::enable_plugin,
        plugins::disable_plugin,
        plugins::uninstall_plugin,
        plugins::plugin_note_ping,
        plugins::plugin_note_pong,
        plugin_api::plugin_invoke_proxy,
        // Updates (check GitHub Releases for a newer bot-hq)
        updates::check_for_update,
        updates::app_build_info,
        notifications::windows_toast_enabled,
        // Diagnostics (opt-in telemetry: status / toggle / endpoint / asked)
        telemetry::get_telemetry_status,
        telemetry::set_telemetry_enabled,
        telemetry::set_telemetry_endpoint,
        telemetry::mark_telemetry_asked,
        window_commands::report_window_command_error,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_constructs_with_full_command_set() {
        let _b = builder();
    }

    #[test]
    fn builder_exports_to_typescript() {
        let b = builder();
        let out = std::env::temp_dir().join("bot-hq-types-batch2.ts");
        b.export(typescript_config(), &out)
            .expect("tauri-specta export must succeed");
        assert!(out.exists());
        let body = std::fs::read_to_string(&out).expect("read generated TS");
        // Sanity: a few of the command names should appear in the bindings.
        assert!(body.contains("createSession") || body.contains("create_session"));
        assert!(body.contains("clWriteFile") || body.contains("cl_write_file"));
        assert!(body.contains("clRetrievalStats") || body.contains("cl_retrieval_stats"));
        // The planner's commands, and the shapes they answer with.
        for name in ["nativeHealth", "nativeTasks", "nativeTaskStart", "nativeFollowUpSendAgain", "nativeTaskViewOpen", "NativeHealthView", "SentAgainView", "TaskPageView", "Board"] {
            assert!(body.contains(name), "the bindings do not hold {name}");
        }
        // The project Driver was removed: none of its commands or shapes is left in them.
        for gone in ["nativeDriver", "DriverStatusView", "DriverRequestView"] {
            assert!(!body.contains(gone), "the bindings still hold {gone}");
        }
    }

    /// Every exported type lands in one TypeScript file under its bare name,
    /// whatever Rust module it lives in. Two Rust types with one name are two
    /// declarations of it there: the file no longer parses, and every frontend
    /// test that loads it stops. The Rust build sees nothing wrong.
    #[test]
    fn the_bindings_declare_each_type_once() {
        let out = std::env::temp_dir().join(format!("bot-hq-types-once-{}.ts", std::process::id()));
        builder().export(typescript_config(), &out).expect("tauri-specta export must succeed");
        let body = std::fs::read_to_string(&out).expect("read generated TS");
        let _ = std::fs::remove_file(&out);
        let mut seen = std::collections::BTreeMap::<&str, usize>::new();
        for line in body.lines() {
            if let Some(rest) = line.strip_prefix("export type ") {
                let name = rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
                *seen.entry(name).or_default() += 1;
            }
        }
        assert!(seen.len() > 100, "the export held {} types: was it read at all?", seen.len());
        let twice: Vec<&str> = seen.iter().filter(|(_, n)| **n > 1).map(|(name, _)| *name).collect();
        assert!(twice.is_empty(), "declared more than once in the bindings: {twice:?}");
    }
}
