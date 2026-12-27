//! What bot-hq says about a provider's limits: which account a limit is on,
//! named by its folder and never by an email address or an organisation; the
//! meters the providers report by themselves in a participant's own stream;
//! and when a meter is worth a controller's turn.

use crate::agents::runtime::Runtime;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The prefix of the pseudo-session an account's own journal rows go under
/// (`account:<label>`), beside `native:` and `condition:`: a default watch
/// covers it, and it skips a session that holds a controller.
pub const ACCOUNT_EVENT_PREFIX: &str = "account:";

/// The `app_settings` key the newest readings are kept under, as one JSON map.
pub const METERS_KEY: &str = "provider_meters";

/// The percentages told to controllers, once each per account and window.
const TOLD_AT: [u8; 2] = [90, 100];

/// A reading is stored at most this often, unless it says something new.
const STORE_EVERY: Duration = Duration::seconds(60);

/// Two readings name the same window when their resets are this close: a
/// provider's reset moves by seconds between reports.
const SAME_RESET: Duration = Duration::minutes(10);

/// A meter not reported for this long is dropped at the next store: the
/// longest window is a week.
const KEEP: Duration = Duration::days(8);

/// The provider names a handful of windows; more is not a meter.
const MAX_WINDOWS: usize = 8;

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
pub fn instant(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// What is said of an account the provider refused, to whoever is about to use
/// it. `mark` is an account's own, with no model.
pub fn refused_account(account: &ProviderAccount, mark: &crate::storage::AccountMark) -> String {
    let at = mark.marked_at.parse().map_or_else(|_| mark.marked_at.clone(), instant);
    format!("the provider refused {account} at {at}, and no turn has worked there since: \"{}\"", mark.limited_text.trim())
}

/// One window of an account, as its provider reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterReading {
    /// `five_hour`, `seven_day`, or the provider's own name for another.
    pub window: String,
    pub used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

impl MeterReading {
    fn new(window: &str, used_percent: f64, resets_at: &Value) -> Option<Self> {
        let named = !window.is_empty() && window.len() <= 40 && window.chars().all(|c| c.is_ascii_alphanumeric() || "_- ".contains(c));
        (named && used_percent.is_finite() && used_percent >= 0.0).then(|| Self {
            window: window.to_string(),
            used_percent,
            resets_at: resets_at.as_i64().and_then(|secs| DateTime::from_timestamp(secs, 0)),
        })
    }
}

/// The readings in Claude Code's `rate_limit_event`: every window under
/// `unifiedWindows`, a fraction used and an epoch reset (measured on
/// 2.1.354). The CLI sends one when its limits change, not per model call.
pub fn claude_readings(event: &Value) -> Vec<MeterReading> {
    let Some(windows) = event["rate_limit_info"]["unifiedWindows"].as_object() else { return Vec::new() };
    windows
        .iter()
        .filter_map(|(name, w)| MeterReading::new(name, w["utilization"].as_f64()? * 100.0, &w["resetsAt"]))
        .take(MAX_WINDOWS)
        .collect()
}

/// The readings in Codex's `account/rateLimits/updated`, and in the answer
/// to `account/rateLimits/read`. An update is sparse: a window it leaves out
/// is unchanged. A limit other than the plan's own names itself.
pub fn codex_readings(message: &Value) -> Vec<MeterReading> {
    let limits = &message["rateLimits"];
    let own = limits["limitId"].as_str().filter(|id| *id != "codex");
    [&limits["primary"], &limits["secondary"]]
        .into_iter()
        .filter_map(|w| {
            let window = match w["windowDurationMins"].as_u64()? {
                300 => "five_hour".to_string(),
                10_080 => "seven_day".to_string(),
                minutes => format!("{minutes} minutes"),
            };
            let window = own.map_or(window.clone(), |id| format!("{window} {id}"));
            MeterReading::new(&window, w["usedPercent"].as_f64()?, &w["resetsAt"])
        })
        .collect()
}

/// The newest reading of one account's window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeldMeter {
    /// The account as shown: provider and folder.
    pub account: String,
    pub window: String,
    pub used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub observed_at: DateTime<Utc>,
    /// The highest of [`TOLD_AT`] controllers were told for this window.
    #[serde(default)]
    told: u8,
}

/// The newest readings, in memory; `app_settings` holds a copy for the next
/// launch, and so that a crossing already told is not told again.
#[derive(Debug, Default)]
pub struct Meters {
    held: BTreeMap<String, HeldMeter>,
    stored_at: BTreeMap<String, DateTime<Utc>>,
}

/// What one reading asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Observed {
    pub store: bool,
    /// The words of the crossing, when the reading made one.
    pub crossed: Option<String>,
}

impl Meters {
    /// What the last launch stored. Unreadable text is no reading.
    pub fn restore(stored: Option<&str>) -> Self {
        let held = stored
            .and_then(|text| {
                serde_json::from_str(text)
                    .inspect_err(|e| tracing::warn!(?e, "the stored provider meters are unreadable; starting without them"))
                    .ok()
            })
            .unwrap_or_default();
        Self { held, stored_at: BTreeMap::new() }
    }

    pub fn to_store(&mut self, now: DateTime<Utc>) -> serde_json::Result<String> {
        self.held.retain(|_, m| now - m.observed_at < KEEP);
        serde_json::to_string(&self.held)
    }

    pub fn held(&self) -> Vec<HeldMeter> {
        self.held.values().cloned().collect()
    }

    pub fn observe(&mut self, account: &ProviderAccount, reading: &MeterReading, now: DateTime<Utc>) -> Observed {
        let key = format!("{account} · {}", reading.window);
        let before = self.held.get(&key);
        // A report without a reset keeps the one still ahead.
        let resets_at = reading.resets_at.or(before.and_then(|b| b.resets_at).filter(|at| *at > now));
        let same_window = before.is_some_and(|b| match (b.resets_at, resets_at) {
            (Some(a), Some(b)) => (a - b).abs() <= SAME_RESET,
            // No reset to tell windows apart by: a lower use is a new one.
            (None, None) => reading.used_percent >= b.used_percent,
            _ => false,
        });
        let told = before.filter(|_| same_window).map_or(0, |b| b.told);
        let reached = TOLD_AT.into_iter().filter(|at| reading.used_percent >= f64::from(*at)).max().unwrap_or(0);
        let crossed = (reached > told).then(|| {
            let used = if reached >= 100 { "reached 100 %".to_string() } else { format!("is at {} %", reading.used_percent.floor()) };
            let reset = resets_at.map_or("no reset given".to_string(), |at| format!("resets {}", instant(at)));
            format!("{} {used}; {reset}", reading.window)
        });
        let store = !same_window || crossed.is_some() || self.stored_at.get(&key).is_none_or(|at| now - *at >= STORE_EVERY);
        self.held.insert(
            key.clone(),
            HeldMeter {
                account: account.to_string(),
                window: reading.window.clone(),
                used_percent: reading.used_percent,
                resets_at,
                observed_at: now,
                told: told.max(reached),
            },
        );
        if store {
            self.stored_at.insert(key, now);
        }
        Observed { store, crossed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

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

    /// Both shapes as the CLIs send them, and nothing from one that is not.
    #[test]
    fn both_providers_reports_read_as_the_same_windows() {
        let reading = |window: &str, used_percent: f64, reset: Option<&str>| MeterReading {
            window: window.into(), used_percent, resets_at: reset.map(at),
        };
        let claude = claude_readings(&json!({"rate_limit_info": {"status": "allowed", "resetsAt": 1_798_116_600, "rateLimitType": "five_hour", "unifiedWindows": {
            "five_hour": {"utilization": 0.5, "resetsAt": 1_798_116_600, "status": "allowed"},
            "seven_day": {"utilization": 0.25, "resetsAt": null}}}}));
        assert_eq!(claude, [reading("five_hour", 50.0, Some("2026-12-24T12:50:00Z")), reading("seven_day", 25.0, None)]);
        let window = |used: f64, minutes: u64| json!({"usedPercent": used, "windowDurationMins": minutes, "resetsAt": 1_798_116_600});
        let codex = codex_readings(&json!({"rateLimits": {"limitId": "codex", "primary": window(100.0, 300), "secondary": window(12.0, 10_080)}}));
        let reset = Some("2026-12-24T12:50:00Z");
        assert_eq!(codex, [reading("five_hour", 100.0, reset), reading("seven_day", 12.0, reset)]);
        let other = codex_readings(&json!({"rateLimits": {"limitId": "codex_other", "primary": window(3.0, 60), "secondary": null}}));
        assert_eq!(other, [reading("60 minutes codex_other", 3.0, reset)]);
        for odd in [json!({}), json!({"rate_limit_info": {"unifiedWindows": {"a\nb": {"utilization": 0.1}, "five_hour": {"utilization": "x"}, "x": {"utilization": -1}}}}), json!({"rateLimits": {"primary": 3}})] {
            assert!(claude_readings(&odd).is_empty() && codex_readings(&odd).is_empty(), "{odd}");
        }
    }

    /// 90 % and 100 % are told once per window, whatever the reports do in
    /// between, across a relaunch, and again in the next window.
    #[test]
    fn a_crossing_is_told_once_per_window() {
        let account = ProviderAccount { provider: "claude", label: "~/.claude-work".into() };
        let other = ProviderAccount { provider: "codex", label: "~/.codex-work".into() };
        let now = at("2026-12-24T08:00:00Z");
        let reading = |used_percent: f64, reset: &str| MeterReading { window: "five_hour".into(), used_percent, resets_at: Some(at(reset)) };
        let mut meters = Meters::default();
        let told = |m: &mut Meters, account: &ProviderAccount, used: f64, reset: &str| m.observe(account, &reading(used, reset), now).crossed;
        let reset = "2026-12-24T12:50:00Z";
        assert_eq!(told(&mut meters, &account, 89.9, reset), None);
        assert_eq!(told(&mut meters, &account, 92.7, reset).as_deref(), Some("five_hour is at 92 %; resets 2026-12-24T12:50:00Z"));
        assert_eq!(told(&mut meters, &account, 88.0, "2026-12-24T12:50:03Z"), None);
        assert_eq!(told(&mut meters, &account, 95.0, reset), None, "a late lower report opens nothing new");
        assert_eq!(told(&mut meters, &other, 91.0, reset).as_deref(), Some("five_hour is at 91 %; resets 2026-12-24T12:50:00Z"), "each account its own");
        let mut again = Meters::restore(Some(&meters.to_store(now).unwrap()));
        assert_eq!(told(&mut again, &account, 97.0, reset), None, "told before the relaunch");
        assert_eq!(told(&mut again, &account, 100.0, reset).as_deref(), Some("five_hour reached 100 %; resets 2026-12-24T12:50:00Z"));
        assert_eq!(told(&mut again, &account, 104.0, reset), None);
        assert!(told(&mut again, &account, 90.0, "2026-12-24T17:50:00Z").is_some(), "the next window");
        assert!(Meters::restore(Some("not json")).held().is_empty());
    }

    /// Stored at once when it says something new, else once a minute.
    #[test]
    fn a_reading_that_says_nothing_new_is_stored_once_a_minute() {
        let account = ProviderAccount { provider: "claude", label: "~/.claude".into() };
        let mut meters = Meters::default();
        let start = at("2026-12-24T08:00:00Z");
        let mut stored = |secs: i64, used: f64, reset: Option<&str>| {
            let reading = MeterReading { window: "seven_day".into(), used_percent: used, resets_at: reset.map(at) };
            meters.observe(&account, &reading, start + Duration::seconds(secs)).store
        };
        let reset = Some("2026-12-27T00:00:00Z");
        assert!(stored(0, 10.0, reset), "the first");
        assert!(!stored(1, 11.0, reset) && !stored(59, 12.0, reset));
        assert!(!stored(59, 12.0, None), "a report without a reset keeps the known one");
        assert!(stored(60, 12.0, reset), "a minute");
        assert!(stored(61, 90.0, reset), "a crossing");
        assert!(!stored(62, 91.0, reset));
        assert!(stored(63, 1.0, Some("2027-01-03T00:00:00Z")), "a new reset");
        let held = meters.held();
        assert_eq!((held.len(), held[0].used_percent, held[0].observed_at), (1, 1.0, start + Duration::seconds(63)), "the newest is in memory");
        assert_eq!(meters.to_store(start + Duration::days(9)).unwrap(), "{}", "an old meter is dropped");
    }
}
