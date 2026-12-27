//! `app_control note`: a Driver's read on another session's card, shown to the
//! user beside it. It decides nothing and releases nothing, and it is no
//! instruction to the session, so that session's Driver stays who it was. Its
//! agents never get to read it: no channel row, nothing in their own reads of
//! the card, and nothing for a controller among them either
//! ([`shown_to`]).

use super::*;
use crate::storage::ControlActor;
use anyhow::Context;
use serde_json::{json, Value};

/// The longest note, in characters: a read on a card, not a report.
const MAX_CHARS: usize = 600;

/// May `actor` read the notes on a card of `asking`? Not when it asked: the
/// note is for the user who decides.
pub(crate) fn shown_to(actor: &ControlActor, asking: &str) -> bool {
    actor.session_id != asking
}

impl SignalingBridge {
    pub(super) async fn control_note(
        &self,
        choice_id: &str,
        pick: Option<&str>,
        text: &str,
        claim: &super::control_claim::ControlClaim,
        audit: i64,
    ) -> Result<Value> {
        let text = text.trim();
        anyhow::ensure!(
            !text.is_empty() && text.chars().count() <= MAX_CHARS,
            "a note is 1 to {MAX_CHARS} characters: what you would pick and why"
        );
        let text = crate::policy::secret_scan::redact_string(text.to_string());
        // Its own Pause, replacement and grant are checked under the writer
        // lock. The card's session is not acted on, so how it stands is nothing.
        let mut tx = self.begin_session_control(claim, &claim.actor.session_id).await?;
        let card = Storage::noted_card_on(&mut tx, choice_id).await?.context("choice does not exist")?;
        anyhow::ensure!(
            shown_to(&claim.actor, &card.session_id),
            "a note is a read on another session's card; your own card says what you recommend in its question"
        );
        anyhow::ensure!(
            matches!(card.status.as_str(), "pending" | crate::storage::TRAY_STATUS_QUEUED),
            "the card is settled ({}): nothing waits on the user there",
            card.status
        );
        if let Some(pick) = pick {
            let options: Vec<String> = card.options_json.as_deref().and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
            anyhow::ensure!(options.iter().any(|o| o == pick), "pick is not one of the card's options; leave it out, or pass one verbatim");
        }
        claim.attempting();
        Storage::write_card_note_on(&mut tx, audit, choice_id, &card, pick, &text).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(json!({"status": "noted", "choice_id": choice_id, "session_id": card.session_id, "pick": pick, "text": text,
            "note": "The user sees this beside the card. It answers and releases nothing, and the asking session is not told: to have it go on under an assumption, send it that."}))
    }

    /// Tells the window that a card's notes changed; the note's row has ended
    /// by then, which is when the reads show it.
    pub(super) fn card_noted(&self, session_id: &str) {
        let _ = self.event_tx.send(SignalingEvent::CardNoted { session_id: session_id.to_string() });
    }
}
