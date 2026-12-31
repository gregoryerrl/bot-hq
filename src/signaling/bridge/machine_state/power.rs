//! Share one bounded observation across both machine reads. Wall time
//! matters here because the Mac can sleep between calls.
use super::{Time, Utc, Value};
use std::time::Duration;

#[derive(Default)]
pub(in crate::signaling::bridge) struct PowerCache(tokio::sync::Mutex<Option<(Time, Value)>>);

impl PowerCache {
    pub(super) async fn read(&self) -> Value {
        self.sample(probe()).await
    }

    pub(super) async fn sample(&self, probe: impl std::future::Future<Output = Option<Value>>) -> Value {
        let mut last = self.0.lock().await;
        if let Some((at, value)) = &*last {
            let age = Utc::now() - *at;
            if age >= chrono::Duration::zero() && age < chrono::Duration::seconds(30) {
                return value.clone();
            }
        }
        let value = tokio::time::timeout(Duration::from_secs(2), probe)
            .await.ok().flatten().unwrap_or(Value::Null);
        *last = Some((Utc::now(), value.clone()));
        value
    }
}

#[cfg(not(target_os = "macos"))]
async fn probe() -> Option<Value> {
    None
}

#[cfg(target_os = "macos")]
async fn probe() -> Option<Value> {
    async fn pmset(args: &[&str]) -> Option<String> {
        let out = crate::process::tokio_command("/usr/bin/pmset")
            .args(args).kill_on_drop(true).output().await.ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()
    }
    let (battery, settings) = tokio::join!(pmset(&["-g", "batt"]), pmset(&["-g"]));
    parse(&battery?, &settings?, Utc::now())
}

#[cfg(any(target_os = "macos", test))]
fn parse(battery: &str, settings: &str, at: Time) -> Option<Value> {
    use serde_json::json;
    let mut lines = battery.lines().map(str::trim).filter(|line| !line.is_empty());
    let name = lines.next()?.strip_prefix("Now drawing from '")?.strip_suffix('\'')?;
    let source = match name {
        "AC Power" => "ac",
        "Battery Power" => "battery",
        other if !other.trim().is_empty() && other.len() <= 64 => other,
        _ => return None,
    };
    let percent = match lines.next() {
        None if source != "battery" => None,
        line => {
            let field = line?.split_once('%')?.0.split_whitespace().next_back()?;
            Some(field.parse::<u8>().ok().filter(|n| *n <= 100)?)
        }
    };
    let (profiles, active) = settings.split_once("Currently in use:")?;
    // Some versions mark the active profile with a star. If the source
    // changed between commands, do not pair it with the other setting.
    for line in profiles.lines().map(str::trim).filter(|line| line.ends_with('*')) {
        if !line.strip_prefix(name)?.starts_with(char::is_whitespace) {
            return None;
        }
    }
    let sleep = active.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if words.next()? != "sleep" {
            return None;
        }
        words.next()?.parse::<u32>().ok()
    })?;
    let mut power = json!({"source":source,"battery_percent":percent,"idle_sleep_minutes":sleep,"checked_at":at});
    if sleep > 0 {
        power["note"] = json!("Sessions, host commands and timed halts stop while the Mac sleeps.");
    }
    Some(power)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AC: &str = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged; 0:00 remaining present: true";
    const BATTERY: &str = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t73%; discharging; 4:02 remaining present: true";
    const NEVER: &str = "System-wide power settings:\nCurrently in use:\n disksleep 10\n sleep 0 (sleep prevented by powerd)\n displaysleep 5";
    const ONE: &str = "Currently in use:\n displaysleep 2\n sleep 1\n disksleep 10";

    #[test]
    fn reports_only_the_active_system_sleep_setting() {
        let at = Utc::now();
        let ac = parse(AC, NEVER, at).unwrap();
        assert_eq!(ac, json!({"source":"ac","battery_percent":100,"idle_sleep_minutes":0,"checked_at":at}));
        let battery = parse(BATTERY, ONE, at).unwrap();
        assert_eq!(battery["source"], "battery");
        assert_eq!(battery["battery_percent"], 73);
        assert_eq!(battery["idle_sleep_minutes"], 1);
        assert!(battery["note"].as_str().unwrap().contains("timed halts"));
        let desktop = parse("Now drawing from 'AC Power'\n", NEVER, at).unwrap();
        assert_eq!(desktop.get("battery_percent"), Some(&Value::Null));
        assert_eq!(parse("Now drawing from 'UPS Power'", ONE, at).unwrap()["source"], "UPS Power");
        for (source, settings) in [
            ("", NEVER), ("Now drawing from 'Battery Power'", ONE),
            ("Now drawing from 'AC Power'\n -InternalBattery-0 101%;", ONE),
            (AC, "Currently in use:\n displaysleep 1\n disksleep 0"),
            (BATTERY, "Currently in use:\n sleep unavailable"),
            (BATTERY, "AC Power -1*\nCurrently in use:\n sleep 0"),
        ] {
            assert!(parse(source, settings, at).is_none());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_and_caches_failed_reads_too() {
        let cache = PowerCache::default();
        let start = tokio::time::Instant::now();
        assert_eq!(cache.sample(std::future::pending()).await, Value::Null);
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        assert_eq!(cache.sample(async { panic!("probed again") }).await, Value::Null);
        cache.0.lock().await.as_mut().unwrap().0 -= chrono::Duration::seconds(30);
        let power = parse(AC, NEVER, Utc::now()).unwrap();
        assert_eq!(cache.sample(async { Some(power.clone()) }).await, power);
        assert_eq!(cache.sample(async { panic!("probed again") }).await, power);
    }
}
