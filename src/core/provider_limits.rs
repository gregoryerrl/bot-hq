//! What bot-hq says about a provider's limits: which account a limit is on,
//! named by its folder and never by an email address or an organisation, and
//! the words of the `provider_limit` rows in the control-event journal.

use crate::agents::runtime::Runtime;

/// The prefix of the pseudo-session an account's own journal rows go under
/// (`account:<label>`), beside `native:` and `condition:`: a default watch
/// covers it, and it skips a session that holds a controller.
pub const ACCOUNT_EVENT_PREFIX: &str = "account:";

/// Who a limit or a meter belongs to: the provider and its account folder,
/// as shown (`claude ~/.claude-work`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderAccount {
    pub provider: &'static str,
    pub label: String,
}

impl ProviderAccount {
    /// `dir` is the folder the participant was spawned into, `""` for the
    /// CLI's own default. A folder that names the default one explicitly is
    /// another sign-in, so its label says so.
    pub fn new(runtime: Runtime, dir: &str) -> Self {
        let home = directories::BaseDirs::new().map(|d| d.home_dir().to_owned());
        let (provider, default) = match runtime {
            Runtime::ClaudeCode => ("claude", "~/.claude"),
            Runtime::Codex => ("codex", "~/.codex"),
        };
        let path = std::path::Path::new(dir);
        let label = match home.and_then(|h| path.strip_prefix(h).ok().map(std::path::Path::to_path_buf)) {
            _ if dir.is_empty() => default.to_string(),
            Some(rest) => format!("~/{}", rest.display()),
            None => dir.to_string(),
        };
        let label = if !dir.is_empty() && label == default { format!("{label} (named)") } else { label };
        Self { provider, label }
    }

    /// A model row with its own key or URL: no account folder, so the model
    /// names it.
    pub fn gateway(model: &str) -> Self {
        Self { provider: "gateway", label: format!("gateway {model}") }
    }

    /// The session id the account's own rows carry in the journal.
    pub fn event_session(&self) -> String {
        format!("{ACCOUNT_EVENT_PREFIX}{}", self.label)
    }
}

impl std::fmt::Display for ProviderAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.provider {
            "gateway" => f.write_str(&self.label),
            provider => write!(f, "{provider} {}", self.label),
        }
    }
}

/// An instant as the journal and the reads write it.
pub fn instant(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_is_named_by_its_folder() {
        let home = directories::BaseDirs::new().unwrap().home_dir().to_owned();
        let under = |name: &str| home.join(name).to_string_lossy().into_owned();
        for (runtime, dir, shown) in [
            (Runtime::ClaudeCode, String::new(), "claude ~/.claude"),
            (Runtime::ClaudeCode, under(".claude"), "claude ~/.claude (named)"),
            (Runtime::ClaudeCode, under(".claude-work"), "claude ~/.claude-work"),
            (Runtime::Codex, under(".codex-work"), "codex ~/.codex-work"),
            (Runtime::Codex, "/srv/codex".into(), "codex /srv/codex"),
        ] {
            assert_eq!(ProviderAccount::new(runtime, &dir).to_string(), shown);
        }
        let gateway = ProviderAccount::gateway("some-model");
        assert_eq!((gateway.to_string().as_str(), gateway.event_session().as_str()), ("gateway some-model", "account:gateway some-model"));
    }
}
