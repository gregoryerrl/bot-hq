//! The running app's answer to a participant's `UserPromptSubmit` hook (#216):
//! may this prompt start a turn now? The decision is the session's
//! [`PromptGate`](crate::core::prompt_gate::PromptGate), read against the
//! Pause latch of the caller's own session. The caller is the participant the
//! per-(session, agent) MCP token proves, never a pair a request names.
use super::*;
use crate::core::prompt_gate::Decision;
use serde_json::{json, Value};

/// What a blocked turn is told (the hook prints it on stderr; claude-code puts
/// it in the turn's `result`, which no participant reads as speech).
pub(crate) const BLOCK_REASON: &str = "this session is paused by the user, so this turn did not \
     start and no model call was made. What started it is held by bot-hq and handed to you at your \
     first turn after Resume.";

/// What the hook is told when the app cannot answer for the session at all.
pub(crate) const NO_RUNTIME_REASON: &str = "bot-hq has no live runtime for this session, so it cannot \
     confirm the session is not paused; this turn did not start.";

impl SignalingBridge {
    /// Decide one prompt for `agent` of `session_id`. `Ok` carries the hook's
    /// JSON answer; there is no `Err`: a session without a live runtime is a
    /// refusal, so the hook fails closed with a reason.
    pub(crate) async fn prompt_gate_decide(&self, session_id: &str, agent: &str, prompt: &str) -> Value {
        let tracker = self.session_activity.lock().await.get(session_id).and_then(|w| w.upgrade());
        let Some(tracker) = tracker else {
            tracing::warn!(session_id, agent, "prompt gate: no live runtime for the session; refused");
            return json!({"decision": "block", "reason": NO_RUNTIME_REASON});
        };
        let decision = tracker.prompt_gate.decide(agent, prompt, tracker.is_paused());
        match decision {
            Decision::Allow { context } => {
                if context.is_some() {
                    tracing::info!(session_id, agent, "prompt gate: a dealt turn carries what was held while paused");
                }
                json!({"decision": "allow", "context": context})
            }
            Decision::Block { id, dealt, first } => {
                tracing::info!(session_id, agent, ?dealt, first, "prompt gate: a turn was blocked because the session is paused");
                // Once per participant per paused stretch: a cron or a watcher
                // firing every minute must not fill the channel.
                if let (true, Some(storage)) = (first, self.storage_handle().await) {
                    // Generic on purpose: what started the turn (a notification,
                    // a cron prompt) can carry exactly what a stored row must not.
                    let what = if dealt.is_some() { "the turn bot-hq had just handed it" } else { "a turn on its own" };
                    let _ = crate::core::post_system_notice(
                        &storage,
                        Some(self),
                        session_id,
                        crate::storage::MessageKind::SystemNotice,
                        format!(
                            "[System: {agent}'s runtime tried to start {what} while the session is paused — \
                             it did not start and no model call was made. What started it is held and handed \
                             to {agent} at its first turn after Resume.]"
                        ),
                        None,
                    )
                    .await;
                }
                json!({"decision": "block", "reason": BLOCK_REASON, "block_id": id})
            }
        }
    }
}
