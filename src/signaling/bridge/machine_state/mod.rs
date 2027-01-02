//! Bounded projections for the delegated controller's machine_state read.
mod accounts;
mod auth;
mod brief;
mod classic;
mod host;
mod power;
pub(super) use power::PowerCache;
pub(super) use auth::AuthCache;

use super::SignalingBridge;
use crate::policy::secret_scan::redact;
use crate::storage::Storage;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};

type Time = DateTime<Utc>;

#[derive(Clone, Serialize)]
struct Sample {
    source: &'static str,
    checked_at: Time,
    observed_at: Option<Time>,
    status: &'static str,
    reason: Option<&'static str>,
    value: Value,
}

impl Sample {
    fn observed(source: &'static str, checked_at: Time, observed_at: Time, value: Value) -> Self {
        Self {
            source,
            checked_at,
            observed_at: Some(observed_at),
            status: "ok",
            reason: None,
            value,
        }
    }
    fn at(source: &'static str, at: Time, value: Value) -> Self {
        Self::observed(source, at, at, value)
    }
    fn missing(source: &'static str, at: Time, reason: &'static str) -> Self {
        Self {
            source,
            checked_at: at,
            observed_at: None,
            status: "unavailable",
            reason: Some(reason),
            value: Value::Null,
        }
    }
    fn flag(mut self, status: &'static str, reason: &'static str) -> Self {
        self.status = status;
        self.reason = Some(reason);
        self
    }
}

fn safe(value: &str, max: usize) -> String {
    let redacted = redact(value);
    let clean: String = redacted
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    clean[..crate::text::floor_char_boundary(&clean, max.min(clean.len()))].to_owned()
}

fn label(value: &str) -> String {
    safe(value, 256)
}

#[derive(Serialize)]
struct Page {
    items: Vec<Value>,
    omitted: usize,
    #[serde(skip)]
    bytes: usize,
}

impl Page {
    fn new(total: usize) -> Self {
        Self {
            items: Vec::new(),
            omitted: total,
            bytes: 64,
        }
    }
    fn push(&mut self, value: Value, limit: usize, budget: usize) -> bool {
        let size = value.to_string().len() + 1;
        if self.items.len() >= limit || self.bytes + size > budget {
            return false;
        }
        self.bytes += size;
        self.omitted -= 1;
        self.items.push(value);
        true
    }
}

impl SignalingBridge {
    pub(super) async fn machine_state(&self, storage: &Storage, caller: &str) -> Value {
        let classic = async {
            let (sessions, accounts) = tokio::join!(
                classic::sessions(self, storage, caller),
                accounts::slots(storage)
            );
            let (records, logins) = tokio::join!(
                accounts::records(
                    self.machine_record_scans.clone(),
                    accounts.as_deref().unwrap_or_default(),
                    sessions.as_ref().ok()
                ),
                accounts::logins(&self.machine_auth, accounts.as_deref().unwrap_or_default())
            );
            let not_started = sessions.as_ref().ok().map(|s| s.not_started.len());
            let sessions = match sessions {
                Ok(s) => s.project(&records),
                Err(_) => Sample::missing("classic.sessions", Utc::now(), "unreadable"),
            };
            (
                accounts::project(storage, accounts, &records, &logins).await,
                sessions,
                not_started,
            )
        };
        let ((accounts, sessions, not_started), (app, native), last_user, power) = tokio::join!(
            classic,
            host::read(self, storage),
            classic::last_user(storage),
            self.machine_power.read()
        );
        json!({"version":1,"generated_at":Utc::now(),"app":app,"power":power,"accounts":accounts,"sessions":sessions,
            "project_drivers_not_started":not_started,"native":native,"last_user":last_user,
            "database":storage.database_writes()})
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    fn record(path: &Path, row: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{row}\n")).unwrap();
    }

    #[tokio::test]
    async fn machine_state_projects_live_account_pins_gateway_calls_and_bounded_omissions() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::with_policy(
            crate::policy::ViolationsLog::new(dir.path()),
            dir.path().into(),
        );
        let db = Storage::memory().await.unwrap();
        let pool = db.pool();
        db.create_session("first", "session", None).await.unwrap();
        db.ensure_session_roster("first", 2).await.unwrap();
        sqlx::query("DELETE FROM models")
            .execute(pool)
            .await
            .unwrap();
        let codex = dir.path().join("old-home");
        let saved = dir.path().join("saved-home");
        let gateway = dir.path().join("gateway-records");
        sqlx::query("INSERT INTO models(id,display_name,model_name,runtime,claude_config_dir) VALUES('code','Code','code-a','codex',?)")
            .bind(saved.to_str()).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO models(id,display_name,model_name,claude_config_dir,auth_token,context_window) VALUES('gw','Gateway','g',?,'private-key-fixture',777)")
            .bind(gateway.to_str()).execute(pool).await.unwrap();
        let id = "22222222-2222-4222-8222-222222222222";
        for (slug, model, rt, folder) in [
            ("hands", "code", "codex", &codex),
            ("eyes", "gw", "claude_code", &gateway),
        ] {
            sqlx::query("UPDATE session_participants SET model_id=?,runtime=?,account_dir_at_spawn=?,claude_session_id=? WHERE session_id='first' AND slug=?")
                .bind(model).bind(rt).bind(folder.to_str()).bind(id).bind(slug).execute(pool).await.unwrap();
        }
        let at = Utc::now();
        record(
            &codex.join(format!(
                "sessions/2026/01/01/rollout-2026-01-01T10-00-00-{id}.jsonl"
            )),
            json!({
            "type":"event_msg","timestamp":at,"payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":812345},"model_context_window":999999},
            "rate_limits":{"primary":{"used_percent":97,"window_minutes":10080,"resets_at":at.timestamp()-1}}}}),
        );
        record(
            &gateway.join(format!("projects/proj/{id}.jsonl")),
            json!({"type":"assistant","sessionId":id,"timestamp":at,
            "message":{"model":"g","content":"private conversation fixture","usage":{"input_tokens":2,"cache_read_input_tokens":500,"cache_creation_input_tokens":10}}}),
        );
        for i in 0..42 {
            db.create_session(&format!("new-{i}"), "unrelated", None)
                .await
                .unwrap();
        }
        let power = json!({"source":"ac","battery_percent":null,"idle_sleep_minutes":0,"checked_at":Utc::now()});
        bridge.machine_power.sample(async { Some(power.clone()) }).await;
        let state = bridge.machine_state(&db, "first").await;
        assert_eq!(state.get("power"), Some(&power));
        let raw = state.to_string();
        assert!(raw.len() <= 48000);
        assert!(
            !raw.contains("private-key-fixture") && !raw.contains("private conversation fixture")
        );
        let slots = state["accounts"]["value"]["items"].as_array().unwrap();
        assert_eq!(
            slots.len(),
            2,
            "gateway does not bill its transcript folder's login"
        );
        let old = slots.iter().find(|r| r["in_use_only"] == true).unwrap();
        assert_eq!(old["meter"]["status"], "stale");
        assert_eq!(old["meter"]["reason"], "expired_reading");
        let rooms = &state["sessions"]["value"];
        assert_eq!(rooms["items"][0]["id"], "first");
        assert_eq!(
            rooms["omitted_by_group"]["dormant"].as_u64().unwrap() as usize,
            43 - rooms["items"].as_array().unwrap().len()
        );
        let people = rooms["items"][0]["participants"]["value"]["items"]
            .as_array()
            .unwrap();
        let code = people.iter().find(|r| r["slug"] == "hands").unwrap();
        assert_eq!(code["last_call"]["value"]["used_tokens"], 812345);
        assert_eq!(code["last_call"]["value"]["window"]["value"], 999999);
        let gw = people.iter().find(|r| r["slug"] == "eyes").unwrap();
        assert_eq!(gw["wire_model"], "g");
        assert_eq!(gw["display_model"], "Gateway");
        assert_eq!(gw["saved_billing"], "gateway");
        assert_eq!(gw["last_call"]["value"]["used_tokens"], 512);
        assert_eq!(
            gw["last_call"]["value"]["window"]["source"],
            "models.context_window"
        );
    }

    #[test]
    fn machine_state_page_budgets_count_escaped_bytes_and_each_omission() {
        let mut page = Page::new(100);
        for _ in 0..100 {
            page.push(json!(safe(&"\"\\é".repeat(200), 160)), 100, 3000);
        }
        assert!(page.omitted > 0);
        assert_eq!(page.items.len() + page.omitted, 100);
        assert!(json!(page).to_string().len() <= 3000);
    }
}
