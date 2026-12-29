//! A card only the user in person may answer (0121, #151).
//!
//! The asker marks it with one line that says why. The mark is written with
//! the card's own row, so no controller meets the card without it: the reason
//! travels in the parking request's future ([`user_only_park`]) as a typed
//! gate's kind does. A controller's answer is refused where it is claimed
//! ([`refuse_controller`]); its note stays possible. In the window only a real
//! press answers such a card.

use super::*;
use crate::storage::SessionTrayEntry;

/// The most characters the reason may have: one line on a card.
pub const USER_ONLY_MAX_CHARS: usize = 200;

/// The reason as the card shows it: trimmed, one line with no control
/// character, not empty, at most [`USER_ONLY_MAX_CHARS`] characters.
pub fn validate_user_only_reason(reason: &str) -> Result<String> {
    let line = reason.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let chars = line.chars().count();
    anyhow::ensure!(chars > 0, "user_only_reason must say why only the user in person may answer this card");
    anyhow::ensure!(
        chars <= USER_ONLY_MAX_CHARS,
        "user_only_reason is {chars} characters; at most {USER_ONLY_MAX_CHARS}: one line on the card"
    );
    Ok(line)
}

tokio::task_local! {
    /// Why only the user may answer the card parked in THIS request's future.
    static PARK_USER_ONLY: Option<String>;
}

/// Run `park` so that the card it parks is the user's alone, for `reason`.
/// `None` parks as ever.
pub(crate) async fn user_only_park<F: std::future::Future>(reason: Option<String>, park: F) -> F::Output {
    PARK_USER_ONLY.scope(reason, park).await
}

/// The reason the card parked in the current request's future is written with.
pub(super) fn park_user_only() -> Option<String> {
    PARK_USER_ONLY.try_with(Clone::clone).ok().flatten()
}

/// What the asker is told of the mark, and its way out.
fn said_to_asker(reason: &str) -> String {
    format!(
        "Only the user in person may answer this card ({reason}); a controller's answer is refused. If somebody \
         else may answer after all, withdraw it and ask again without user_only_reason."
    )
}

/// The mark was asked for and the card does not have it.
const NOT_MARKED: &str = "⚠ This card does not carry user_only_reason: it was settled first, or the mark could not be \
     stored. Read gate_status before you rely on it.";

/// Refuses a controller's answer to a card that is the user's alone.
pub(super) fn refuse_controller(card: &SessionTrayEntry) -> Result<()> {
    if let Some(reason) = &card.user_only_reason {
        // Quoted: these are the asker's words inside a sentence of bot-hq's.
        let reason = serde_json::json!(reason);
        anyhow::bail!("This card is the user's alone ({reason}): a controller's answer is refused. You can leave a `note` beside it. \
            If the user told you to answer this card, pass their exact words to the asking session, which alone can withdraw it and ask again without `user_only_reason`.");
    }
    Ok(())
}

impl SignalingBridge {
    /// Puts the mark this request asks for on an identical card that is open
    /// already, and tells the window. True when this call marked it.
    pub(super) async fn mark_open_card(&self, storage: &crate::storage::Storage, card: &SessionTrayEntry) -> Result<bool> {
        let Some(reason) = park_user_only() else { return Ok(false) };
        let marked = storage.mark_tray_user_only(&card.choice_id, &reason).await?;
        if marked {
            self.card_noted(&card.session_id);
        }
        Ok(marked)
    }

    /// What the asker is told of the mark, read from the card's row: for a
    /// request that asked for it, and for a card that may have it from the one
    /// it replaced. A card without the mark that was asked for says so.
    pub(super) async fn user_only_note(&self, choice_id: &str, asked: bool, may_inherit: bool) -> Option<String> {
        if !asked && !may_inherit {
            return None;
        }
        let storage = self.storage.lock().await.clone();
        let card = match storage {
            Some(storage) => storage.get_tray_entry(choice_id).await.ok().flatten(),
            None => None,
        };
        match card.and_then(|c| c.user_only_reason) {
            Some(reason) => Some(said_to_asker(&reason)),
            None => asked.then(|| NOT_MARKED.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_one_line_that_says_something() {
        assert_eq!(validate_user_only_reason("  it moves\n money ").unwrap(), "it moves money");
        assert_eq!(validate_user_only_reason("it\u{1b}[31m moves\u{0}money").unwrap(), "it [31m moves money");
        assert!(validate_user_only_reason(" \n\u{7} ").is_err());
        assert!(validate_user_only_reason(&"ü".repeat(USER_ONLY_MAX_CHARS)).is_ok());
        assert!(validate_user_only_reason(&"ü".repeat(USER_ONLY_MAX_CHARS + 1)).is_err());
    }
}
