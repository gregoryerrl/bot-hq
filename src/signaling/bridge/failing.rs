//! Whose turns fail: a participant whose session bot-hq halted after failed
//! turns or a refusal, until a turn of it works again. In memory only: a
//! relaunch forgets it, as nothing runs then. Its pump writes it under its
//! incarnation's lease, so a runtime that was replaced touches nothing here.

use super::*;

/// What the turns fail on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum FailingOn {
    /// The provider was not reached.
    Network,
    /// The provider failed, or took no more requests.
    Provider,
    /// The provider refuses the account or its key.
    Refused,
    Other,
}

/// A participant whose turns fail, as the window and `cannot_be_woken` read it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct TurnsFailing {
    pub agent: String,
    /// The first halt of these failures (UTC); the rest is of the last one.
    pub since: String,
    pub on: FailingOn,
    /// The CLI's line, without secrets, addresses and the home folder.
    pub line: String,
    /// By its folder's name, or by the name of a model row with a key of its own.
    pub account: String,
    /// That row's id: two rows may bear one name.
    pub row: Option<String>,
}

impl TurnsFailing {
    /// The words of `cannot_be_woken`: a watch's next event would be only
    /// another try.
    pub(crate) fn why(&self) -> String {
        let Self { since, account, line, .. } = self;
        let line = crate::core::session::truncate_chars(line, 80);
        match self.on {
            FailingOn::Refused => format!("the provider refuses {account} since {since}: \"{line}\""),
            FailingOn::Network => format!("its turns fail on the network since {since}: \"{line}\""),
            FailingOn::Provider => format!("its turns fail at the provider since {since}: \"{line}\""),
            FailingOn::Other => format!("its turns fail since {since}: \"{line}\""),
        }
    }
}

impl SignalingBridge {
    /// Just before the halt that says it.
    pub(crate) fn turns_fail(&self, session_id: &str, agent: &str, on: FailingOn, line: &str, account: String, row: Option<String>) {
        let mut all = self.failing.lock().unwrap_or_else(|p| p.into_inner());
        let of_session = all.entry(session_id.to_string()).or_default();
        let since = of_session.get(agent).map(|f| f.since.clone());
        let failing = TurnsFailing {
            agent: agent.to_string(),
            since: since.unwrap_or_else(|| crate::core::provider_limits::instant(chrono::Utc::now())),
            on,
            line: crate::agents::api_error::shown_line(line),
            account,
            row,
        };
        of_session.insert(agent.to_string(), failing);
    }

    /// A turn worked, or the runtime that failed is no more.
    pub(crate) fn turns_fail_no_more(&self, session_id: &str, agent: &str) {
        let mut all = self.failing.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(of_session) = all.get_mut(session_id) {
            of_session.remove(agent);
        }
    }

    pub(crate) fn turns_failing(&self, session_id: &str, agent: &str) -> Option<TurnsFailing> {
        self.failing.lock().unwrap_or_else(|p| p.into_inner()).get(session_id)?.get(agent).cloned()
    }
}
