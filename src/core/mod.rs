//! Session lifecycle, IPAV state, the turn ring and its per-participant pumps.
//!
//! `AppState` is the top-level handle the UI holds. It owns:
//! - persistent storage (sqlite)
//! - the signaling MCP bridge
//! - the per-session in-memory IPAV state
//! - the per-session live agent handles

pub mod activity;
mod atomic_work;
pub use atomic_work::AtomicWork;
pub mod build_info;
mod broadcast;
pub use broadcast::{post_system_notice, Authored};
pub mod mentions;
pub mod close_learnings;
pub mod git;
pub mod pump;
pub mod prompt_gate;
pub mod provider_limits;
pub mod ipav;
pub mod loopback;
pub mod sequencer;
pub mod roster_boundary;
pub mod session;
mod project_drivers;
pub mod participant_runtime;
pub(crate) mod pause_record;
mod participant_effort;
pub mod state;
pub mod telemetry;
pub mod term_text;
pub mod terminal;
pub mod webview_watchdog;
pub mod updates;
pub mod watchdog;
pub mod worktree;
pub mod worktree_close;

pub use activity::{ActivityTracker, SessionActivity};
pub use close_learnings::{decide as decide_close_epilogue, Epilogue};
pub use ipav::{IpavPhase, IpavState};
pub use session::SessionHandle;
pub use state::AppState;
pub use terminal::{SessionTerminal, TerminalRegistry};
pub use watchdog::{run_stall_watchdog, AgentLiveness};
