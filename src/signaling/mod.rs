//! The embedded MCP server for agent ↔ host signaling.
//!
//! ONE in-process HTTP MCP server lives under this module: the UI-signaling
//! tools served to spawned claude-code agents. (A second, the **external**
//! driver server for outside MCP clients, lived here until it was deleted
//! with the driver on 2026-08-17.) The tool surface — `ask_user_choice`, `advance_phase`,
//! `request_approval`, `check_commit_message`, `cl_index_search`,
//! `session_doc_*`, `action_gate`, `webview_*`, and more — is defined by the
//! descriptors in `protocol.rs`; see ARCHITECTURE.md and README.md for the
//! full list. (The deleted `external_jsonrpc.rs` held the second list until the external
//! driver was removed, 2026-08-17.) Counts
//! drift on every tool add — read them from the descriptor lists, not here.
//!
//! Transport: streamable HTTP, one server in the GUI process. Each spawned
//! agent gets a per-agent `mcp-config.json` pointing at
//! `http://127.0.0.1:<port>/sessions/<session_id>/<agent>/mcp` so the bridge
//! can attribute tool calls to the right (session, agent).
//!
//! **Autonomous decision** (recorded 2026-05 in the then-changelog; git
//! history carries it): we deviate from
//! `docs/decisions.md#mcp-server`'s stdio + UDS-bridge sketch. HTTP in-process
//! is simpler — no re-exec, no IPC framing, direct AppState access. The
//! decision doc itself flagged HTTP as the "promote if IPC gets hairy" fallback.

mod bridge;
mod control_help;
/// Only our server gets this limit; command execution remains independently
/// bounded to 600 seconds, leaving room for cancellation and the reply.
pub(crate) const MCP_TOOL_TIMEOUT_SECS: u64 = 660;
pub(crate) use bridge::control_claim::{ControlClaim, RuntimeSeen, StartedRuntime};
pub use bridge::control_hold::{HaltDriver, HoldRequest};
pub use bridge::control_watches::Stuck;
pub(crate) use bridge::control_hold::{HoldSet, STAGED_IS_DUE};
pub(crate) use bridge::is_archive_slug;
pub(crate) use bridge::{task_drivers, QUEUED_WHAT_NOW};
pub use bridge::{FailingOn, TurnEnd, TurnsFailing};
#[cfg(all(unix, test))]
pub(crate) use bridge::restart_worker::QuietWait;
#[cfg(test)]
pub(crate) use bridge::ApprovalContext;
#[cfg(test)]
pub(crate) use bridge::executed_scripts_split;
pub(crate) use bridge::{commands_run, gate_surface, gh_api_read, help_pipe, is_gh_api_read, is_outward, GateSurface, GhApiGet, RunCommand, ShellKind, Word};
mod jsonrpc;
pub use jsonrpc::PROMPT_GATE_METHOD;
pub(crate) use jsonrpc::requests_temporary_halt;
/// Parity oracle for the session-focused redesign — pins today's tool
/// authorization so the capability rewrite can be proven not to change it.
/// Test-only: compiles to nothing in a release build.
#[cfg(test)]
mod parity;
pub mod protocol;
mod response;
mod server;
mod tool_args;
pub mod web_search;
mod webview_js;

pub use bridge::{
    gate_age_secs, is_scheduled, GateDecision, HaltWakeOutcome, temporary_halt_is, LibraryPushKind, LibraryPushSeen, PendingChoice, ResolveOutcome, SignalingBridge, SignalingEvent,
    UserActionChange, WorkHoldDelivery, RETIREMENT_MARKERS, STALE_GATE_MAX_AGE_SECS, WORK_HOLD_DELIVERY_TIMEOUT,
};

/// The git hooks' strict path (#217 C2b-2): the ticket a participant's runtime
/// carries and the two signed read-only routes (`bridge::hook_answers`).
pub(crate) use bridge::hook_answers::{hook_ticket_for, HOOK_TICKET_ENV};
#[cfg(test)]
pub(crate) use bridge::hook_answers::HookRefusal;

/// MCP server keys bot-hq strips from a spawned agent's forwarded
/// `--mcp-config`. `bot-hq`: would create a recursive driver loop (the agent
/// already has `bot-hq-signaling` for its per-(session,agent) channel).
/// `claude-in-chrome`: claude-code rejects this reserved name when it appears
/// in a `--mcp-config` file, crashing the subprocess on startup. Single source
/// of truth for both the spawn-time filter (`server.rs`) and the Claude Config
/// read view (`claude_config::reader`).
pub(crate) const RESERVED_MCP_KEYS: &[&str] = &["bot-hq", "claude-in-chrome"];
pub use server::{
    default_user_settings_paths, load_user_mcp_servers, mcp_config_json, start_signaling_server,
    SignalingServer, HOOK_TOKEN_HEADER, MCP_TOKEN_HEADER,
};
