//! `say`: a line a participant puts in its session's chat in the middle of its
//! turn. What it writes before a tool call can reach bot-hq as
//! thinking and is then never posted, and the rest of a turn's text is read
//! when somebody looks; a line that must not wait goes through here.
//!
//! The row is the participant's own, through the door its turn's text uses:
//! masked, shown at once, dealt to its peers by their cursors. It asks
//! nothing, wakes nobody and leaves a halt standing. The line is text of the
//! turn it is said in, so the turn's end is judged with it
//! ([`crate::core::activity::Said`]).
use super::*;
use crate::storage::MessageKind;
use anyhow::Context;
use serde_json::{json, Value};

/// How long a line may be.
const SAY_BYTES: usize = 2_000;

impl SignalingBridge {
    pub(crate) async fn say(self: &Arc<Self>, session: &str, slug: &str, text: &str, proof: Option<&McpTokenProof>) -> Result<Value> {
        let text = text.trim();
        anyhow::ensure!(!text.is_empty(), "the line is empty; nothing was posted");
        anyhow::ensure!(
            text.len() <= SAY_BYTES,
            "the line has {} bytes and may have {SAY_BYTES}; nothing was posted. Put the rest in a session document and name it in the line.",
            text.len()
        );
        let storage = self.storage_handle().await.context("storage is unavailable; nothing was posted")?;
        let runtime = self.session_activity.lock().await.get(session).and_then(Weak::upgrade);
        let runtime = runtime.context("this session has no runtime; nothing was posted")?;
        let proof = proof.cloned();
        let current = move |bridge: &Self, session: &str, slug: &str| -> Result<()> {
            anyhow::ensure!(proof.as_ref().is_some_and(|proof| bridge.token_proof_is_current(session, slug, proof)), "this runtime was replaced");
            Ok(())
        };
        // Nothing waits from here to the line's account: the runtime that asks
        // is the one whose turn it is counted in.
        current(self, session, slug).context("nothing was posted")?;
        let kind = if runtime.is_orienting(slug) { MessageKind::Boot } else { MessageKind::Text };
        let Some(line) = runtime.take_line(slug) else {
            anyhow::bail!(
                "this turn has said its {} lines; nothing was posted. Say the rest in your turn's closing text.",
                crate::core::activity::LINES_A_TURN
            );
        };
        let left = line.left();
        let (bridge, session, slug, text): (_, Arc<str>, _, _) = (Arc::clone(self), session.into(), slug.to_string(), text.to_string());
        // A call that is dropped half way leaves no row that nobody counted. A
        // Pause, a close or another runtime while the write waits for the
        // database lets it write nothing: both are asked with the writer held.
        let write = crate::storage::with_commit_fence(crate::storage::current_commit_fence(), async move {
            let bytes = text.len();
            let row = storage.post_to_channel_fenced(session.clone(), &slug, kind.as_str(), text, || current(&bridge, &session, &slug)).await?;
            line.stored(bytes);
            bridge.notify_message_persisted(session, row.message_id());
            anyhow::Ok(row.message_id())
        });
        let message_id = tokio::spawn(write)
        .await
        .context("the write did not end; read the chat before you say it again")?
        .context("nothing was posted")?;
        Ok(json!({"posted": true, "message_id": message_id, "left": left}))
    }
}
