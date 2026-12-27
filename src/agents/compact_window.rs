//! The window Claude Code compacts a participant's conversation in, as far as
//! its model row tells: the number bot-hq passes at the spawn and the one the
//! pump's rows, the mid-turn reminder and the window's meter reckon with.
//!
//! Since CLI 2.1.334 a current model with a native 1M window compacts near
//! 400,000 tokens unless told otherwise, and later in some cases: a
//! conversation that is resumed past that point keeps the whole 1M until it
//! has been compacted once (code.claude.com/docs, "Default auto-compact
//! thresholds"). bot-hq reckoned with the whole window, so no context row came
//! before a compaction. It now passes the documented default by name, which
//! holds after a resume too.

use serde_json::Value;

use crate::agents::runtime::Runtime;
use crate::storage::AgentConfig;

/// Claude Code's own default for a current model with a native 1M window.
pub const DEFAULT_AUTO_COMPACT_WINDOW: u64 = 400_000;
/// The window of those models.
const NATIVE_WINDOW: u64 = 1_000_000;
/// The variable that carries it. It wins over `--autocompact`, `/autocompact`
/// and every settings file's `autoCompactWindow`.
pub const AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The CLI reads a smaller value of the variable as this one, and refuses it
/// in a settings key.
const SMALLEST_WINDOW: u64 = 100_000;

/// Where a row's conversations are compacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCompactWindow {
    /// The CLI's default for this model, which bot-hq passes by name.
    Default,
    /// The row's own CLI settings name it; bot-hq passes nothing.
    Row(u64),
    /// Nothing names one: reckoned from the model's whole window.
    Whole,
}

impl AutoCompactWindow {
    pub fn of(config: &AgentConfig) -> Self {
        if config.runtime() != Runtime::ClaudeCode {
            return Self::Whole;
        }
        let settings = settings_of(config);
        if let Some(window) = named_by(&settings, &config.model_name) {
            return Self::Row(window);
        }
        if native_1m(config, &settings) {
            return Self::Default;
        }
        Self::Whole
    }

    /// The window to reckon with; `None` for the model's whole one.
    pub fn tokens(self) -> Option<u64> {
        match self {
            Self::Default => Some(DEFAULT_AUTO_COMPACT_WINDOW),
            Self::Row(window) => Some(window),
            Self::Whole => None,
        }
    }
}

/// The model's window to reckon with until the CLI reports one, which it does
/// at a turn's end: the first turn after a start or a resume is long enough to
/// fill a context. `None` when nothing says it, and for Codex. Of an older
/// Claude id nothing does: the CLI ignores the row's number for it.
pub fn window_until_reported(config: &AgentConfig) -> Option<u64> {
    if config.runtime() != Runtime::ClaudeCode {
        return None;
    }
    let settings = settings_of(config);
    if native_1m(config, &settings) {
        return Some(NATIVE_WINDOW);
    }
    if !by_gateway(config, &settings) && canonical(&config.model_name).starts_with("claude-") {
        return None;
    }
    config.context_window.and_then(|w| u64::try_from(w).ok()).filter(|w| *w > 0)
}

/// Whether two model ids name one model, whatever their date or `[1m]`.
pub fn same_model(a: &str, b: &str) -> bool {
    canonical(a) == canonical(b)
}

fn settings_of(config: &AgentConfig) -> Value {
    config
        .cli_settings
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null)
}

/// Anthropic's own model with a native 1M window. Not the row's own
/// `context_window`: the CLI keeps its catalog's window for a Claude id,
/// whatever the row says.
fn native_1m(config: &AgentConfig, settings: &Value) -> bool {
    !by_gateway(config, settings) && compacts_near_400k(&config.model_name)
}

/// Whether the row's requests go to an address of its own: the row's, or the
/// one its CLI settings name.
pub(crate) fn has_own_address(config: &AgentConfig) -> bool {
    by_gateway(config, &settings_of(config))
}

fn by_gateway(config: &AgentConfig, settings: &Value) -> bool {
    let own = |url: Option<&str>| url.is_some_and(|u| !u.trim().is_empty());
    own(config.base_url.as_deref()) || own(settings["env"]["ANTHROPIC_BASE_URL"].as_str())
}

/// The window a row's CLI settings name for `model`, in the CLI's own order:
/// the variable, the model's entry, the key for every model. A value the CLI
/// ignores names none, and `"auto"` for the model asks for the default.
fn named_by(settings: &Value, model: &str) -> Option<u64> {
    let variable = match &settings["env"][AUTO_COMPACT_WINDOW_ENV] {
        Value::String(text) => tokens_of(text),
        other => other.as_u64().filter(|n| *n > 0),
    };
    if let Some(window) = variable {
        return Some(window.max(SMALLEST_WINDOW));
    }
    let usable = |v: &Value| v.as_u64().filter(|n| *n >= SMALLEST_WINDOW);
    let own = settings["modelSettings"].as_object().and_then(|models| {
        models
            .iter()
            .find(|(name, _)| canonical(name) == canonical(model))
            .map(|(_, entry)| &entry["autoCompactWindow"])
    });
    match own {
        Some(Value::String(word)) if word == "auto" => None,
        Some(value) if usable(value).is_some() => usable(value),
        _ => usable(&settings["autoCompactWindow"]),
    }
}

/// `400000`, `400k` or `1M`, as the CLI reads the variable.
fn tokens_of(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, unit) = match text.chars().last()? {
        'k' | 'K' => (&text[..text.len() - 1], 1_000),
        'm' | 'M' => (&text[..text.len() - 1], 1_000_000),
        _ => (text, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(unit).filter(|n| *n > 0)
}

/// A model id without `[1m]` and without its date: the name the CLI keeps a
/// model's settings under.
fn canonical(model: &str) -> String {
    let id = model.trim().to_ascii_lowercase();
    let id = id.strip_suffix("[1m]").unwrap_or(&id);
    match id.rsplit_once('-') {
        Some((name, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => name.to_string(),
        _ => id.to_string(),
    }
}

/// Whether the CLI's own default for `model` is a window of 400,000 tokens:
/// the Fable models, Sonnet 5 and later, Haiku 5.5, Opus 4.7 and later. An id
/// that cannot be placed (an alias, another provider's) is none of them.
fn compacts_near_400k(model: &str) -> bool {
    let id = canonical(model);
    let mut parts = id.split('-');
    if parts.next() != Some("claude") {
        return false;
    }
    let Some(family) = parts.next() else { return false };
    let Some(numbers) = parts.map(|p| p.parse::<u32>().ok()).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let version = match numbers[..] {
        [major] => (major, 0),
        [major, minor] => (major, minor),
        _ => return false,
    };
    match family {
        "fable" => true,
        "sonnet" => version >= (5, 0),
        "haiku" => version == (5, 5),
        "opus" => version >= (4, 7),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(model: &str, window: Option<i64>, settings: Option<&str>) -> AgentConfig {
        AgentConfig {
            agent_name: "hands".into(),
            provider: "anthropic".into(),
            model_name: model.into(),
            base_url: None,
            auth_token: None,
            updated_at: String::new(),
            context_window: window,
            cli_settings: settings.map(Into::into),
            claude_config_dir: None,
            runtime: "claude_code".into(),
        }
    }

    const LARGE: Option<i64> = Some(1_000_000);

    #[test]
    fn a_native_1m_claude_model_is_reckoned_with_the_documented_default() {
        for model in [
            "claude-fable-5",
            "claude-fable-5-2",
            "claude-sonnet-5",
            "claude-sonnet-5-6",
            "claude-haiku-5-5",
            "claude-opus-4-7",
            "claude-opus-5-6",
            "claude-opus-5-6[1m]",
            "claude-opus-5-5-20260901",
        ] {
            let window = AutoCompactWindow::of(&row(model, LARGE, None));
            assert_eq!(window, AutoCompactWindow::Default, "{model}");
            assert_eq!(window.tokens(), Some(400_000));
        }
        // The row's number is inert for a Claude id: it decides nothing here.
        for window in [None, Some(0), Some(200_000), Some(400_000)] {
            assert_eq!(
                AutoCompactWindow::of(&row("claude-opus-5-6", window, None)),
                AutoCompactWindow::Default,
                "{window:?}"
            );
        }
    }

    /// Another default, or an id that cannot be placed: reckoned as before.
    #[test]
    fn every_other_row_keeps_its_whole_window() {
        for model in [
            "claude-opus-4-6",
            "claude-opus-4-20250514",
            "claude-sonnet-4-6[1m]",
            "claude-haiku-4-5",
            "claude-3-5-sonnet",
            "opus",
            "deepseek-v4-pro",
            "vendor/claude-opus-5-6",
        ] {
            assert_eq!(AutoCompactWindow::of(&row(model, LARGE, None)), AutoCompactWindow::Whole, "{model}");
        }
        let mut gateway = row("claude-opus-5-6", LARGE, None);
        gateway.base_url = Some("https://gateway.example".into());
        assert_eq!(AutoCompactWindow::of(&gateway), AutoCompactWindow::Whole);
        let by_env = r#"{"env":{"ANTHROPIC_BASE_URL":"https://gateway.example"}}"#;
        assert_eq!(AutoCompactWindow::of(&row("claude-opus-5-6", LARGE, Some(by_env))), AutoCompactWindow::Whole);
        let mut codex = row("claude-opus-5-6", LARGE, Some(r#"{"autoCompactWindow":500000}"#));
        codex.runtime = "codex".into();
        assert_eq!(AutoCompactWindow::of(&codex), AutoCompactWindow::Whole, "Codex keeps its own point");
    }

    #[test]
    fn the_window_until_the_cli_reports_one_is_the_models_or_the_rows() {
        // The row's number is inert for such an id; for every other it is all
        // that is known.
        for window in [None, Some(200_000), LARGE] {
            assert_eq!(window_until_reported(&row("claude-opus-5-6", window, None)), Some(1_000_000));
        }
        let named = row("claude-opus-5-6", None, Some(r#"{"autoCompactWindow":500000}"#));
        assert_eq!(window_until_reported(&named), Some(1_000_000), "the model's, not the one it compacts in");
        let mut gateway = row("claude-opus-5-6", Some(200_000), None);
        gateway.base_url = Some("https://gateway.example".into());
        assert_eq!(window_until_reported(&gateway), Some(200_000));
        // An older Claude id: the row's number is inert there too, and nothing
        // else says it. Behind a gateway it still counts.
        for model in ["claude-opus-4-6", "claude-sonnet-4-6[1m]", "claude-haiku-4-5-20251001", "claude-3-5-sonnet"] {
            assert_eq!(window_until_reported(&row(model, LARGE, None)), None, "{model}");
            let mut gateway = row(model, LARGE, None);
            gateway.base_url = Some("https://gateway.example".into());
            assert_eq!(window_until_reported(&gateway), Some(1_000_000), "{model}");
        }
        assert_eq!(window_until_reported(&row("vendor/model", Some(131_072), None)), Some(131_072));
        assert_eq!(window_until_reported(&row("vendor/model", None, None)), None);
        assert_eq!(window_until_reported(&row("vendor/model", Some(0), None)), None);
        let mut codex = row("gpt", Some(1_050_000), None);
        codex.runtime = "codex".into();
        assert_eq!(window_until_reported(&codex), None, "its reports carry its own room");

        assert!(same_model("claude-opus-5-5-20260901", "Claude-Opus-5-5[1m]"));
        assert!(!same_model("claude-opus-5-5", "claude-opus-5-6"));
    }

    #[test]
    fn a_window_the_row_names_stands() {
        let named = |settings: &str| AutoCompactWindow::of(&row("claude-opus-5-6[1m]", LARGE, Some(settings)));
        for (settings, window) in [
            (r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"600000"}}"#, 600_000),
            (r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"1M"}}"#, 1_000_000),
            (r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"250k"}}"#, 250_000),
            (r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200"}}"#, 100_000),
            (r#"{"autoCompactWindow":500000}"#, 500_000),
            (r#"{"modelSettings":{"claude-opus-5-6":{"autoCompactWindow":700000}},"autoCompactWindow":500000}"#, 700_000),
            (r#"{"modelSettings":{"claude-fable-5":{"autoCompactWindow":700000}},"autoCompactWindow":500000}"#, 500_000),
            (r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"600000"},"autoCompactWindow":500000}"#, 600_000),
        ] {
            assert_eq!(named(settings), AutoCompactWindow::Row(window), "{settings}");
        }
        for settings in [
            r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"soon"}}"#,
            r#"{"autoCompactWindow":5000}"#,
            r#"{"modelSettings":{"claude-opus-5-6":{"autoCompactWindow":"auto"}},"autoCompactWindow":500000}"#,
            r#"{"effortLevel":"high"}"#,
            "not json",
        ] {
            assert_eq!(named(settings), AutoCompactWindow::Default, "{settings}");
        }
        let mut gateway = row("vendor/model", LARGE, Some(r#"{"autoCompactWindow":500000}"#));
        gateway.base_url = Some("https://gateway.example".into());
        assert_eq!(AutoCompactWindow::of(&gateway), AutoCompactWindow::Row(500_000));
    }
}
