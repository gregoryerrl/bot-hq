//! claude-code subprocess management + stream-json IO.
//!
//! See `docs/stream-json-events.md` for the empirical schema this code is
//! built against, and `docs/decisions.md#mcp-server` for transport choices.

pub mod account_setup;
pub mod capability;
pub mod api_error;
pub mod codex;
pub mod compact_window;
pub mod capability_prompt;
pub mod events;
pub mod effort;
pub mod general_rules;
pub mod handoff;
pub mod helper_reads;
pub mod input;
pub mod incarnation;
pub mod llm_proxy;
pub mod prompts;
pub mod runtime;
pub mod protocol;
pub mod spawn;
#[cfg(unix)]
pub(crate) mod descendant_stop;
mod stop_state;
pub mod turn_cut;
pub mod turn_status;
pub mod usage_records;

pub use capability::{Capability, CapabilitySet, ResolvedCapabilities};
pub use capability_prompt::{PeerFact, RosterFacts};
pub use general_rules::GENERAL_RULES;
pub use protocol::{OutgoingUserMessage, StreamEvent};
pub use spawn::{
    reconcile_spawn_knobs, spawn_agent, spawn_supervised_agent, AgentEvent, AgentHandle,
    AgentHealth, ParticipantInput, RetryPolicy, SpawnConfig, NO_INTERRUPT_EPOCH,
};
