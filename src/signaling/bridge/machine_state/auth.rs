use super::*;
use serde::Deserialize;
use std::{
    collections::HashMap,
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{Mutex as AsyncMutex, Semaphore},
    time::{timeout_at, Instant},
};

const SOURCE: &str = "claude.auth_status";

#[derive(Clone)]
pub(super) struct Login {
    pub sample: Sample,
    org: Option<String>,
    logged_in: Option<bool>,
}
impl Login {
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            sample: Sample::missing(SOURCE, Utc::now(), reason),
            org: None,
            logged_in: None,
        }
    }
    /// The organisation signed in there and when that was read, also of an
    /// older reading. None while nobody is signed in: that is no other account.
    pub fn signed_in_as(&self) -> Option<(&str, Time)> {
        Some((self.org.as_deref()?, self.sample.observed_at?))
    }
    pub fn matches(&self, mark_org: &str) -> Option<bool> {
        if self.sample.status == "stale" {
            return None;
        }
        if self.logged_in == Some(false) {
            return Some(false);
        }
        self.org
            .as_deref()
            .filter(|org| !org.is_empty() && !mark_org.is_empty())
            .map(|org| org == mark_org)
    }
}

#[derive(Default)]
struct Entry {
    loading: AsyncMutex<()>,
    // The original observation stays readable while a refresh is pending.
    value: Mutex<Option<(Instant, Login)>>,
}
impl Entry {
    fn fresh(&self) -> Option<Login> {
        self.value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(until, _)| *until > Instant::now())
            .map(|(_, v)| v.clone())
    }
    fn failure(&self, reason: &'static str) -> Login {
        let held = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, prior)) = held.as_ref().filter(|(_, v)| v.sample.value != Value::Null) {
            let mut stale = prior.clone();
            stale.sample = stale.sample.flag("stale", reason);
            stale
        } else {
            Login::unavailable(reason)
        }
    }
}

pub(in crate::signaling::bridge) struct AuthCache {
    entries: Mutex<HashMap<Option<String>, Arc<Entry>>>,
    children: Semaphore,
}
impl Default for AuthCache {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            children: Semaphore::new(4),
        }
    }
}
impl AuthCache {
    /// What the last read of a folder's sign-in said ([`Login::signed_in_as`]).
    /// It reads nothing itself.
    pub(in crate::signaling::bridge) fn last_seen(&self, selector: Option<&str>) -> Option<(String, Time)> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get(&selector.map(str::to_owned))?;
        let value = entry.value.lock().unwrap_or_else(|e| e.into_inner());
        let (org, at) = value.as_ref()?.1.signed_in_as()?;
        Some((org.to_owned(), at))
    }
    #[cfg(test)]
    pub(in crate::signaling::bridge) fn seen_for_tests(&self, selector: Option<&str>, org: &str) {
        let login = parse(json!({"loggedIn": true, "orgId": org}).to_string().as_bytes()).unwrap();
        let entry = Entry { value: Mutex::new(Some((Instant::now() + Duration::from_secs(60), login))), ..Entry::default() };
        self.entries.lock().unwrap().insert(selector.map(str::to_owned), Arc::new(entry));
    }
    pub(super) async fn get(
        &self,
        slot: &super::accounts::Slot,
        deadline: Instant,
        cli: &str,
    ) -> Login {
        let Some(folder) = slot.path.as_deref().filter(|p| p.is_absolute()) else {
            return Login::unavailable("invalid_folder");
        };
        let selector = slot.selection.as_deref();
        self.get_with(selector, deadline, probe(cli, folder, selector))
            .await
    }
    async fn get_with(
        &self,
        selector: Option<&str>,
        deadline: Instant,
        probe: impl Future<Output = Result<Login, &'static str>>,
    ) -> Login {
        let entry = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let key = selector.map(str::to_owned);
            if map.len() >= 64 && !map.contains_key(&key) {
                if let Some(key) = map
                    .iter()
                    .find(|(_, v)| Arc::strong_count(v) == 1)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&key);
                } else {
                    return Login::unavailable("busy");
                }
            }
            map.entry(key).or_default().clone()
        };
        if let Some(v) = entry.fresh() {
            return v;
        }
        let Ok(_loading) = timeout_at(deadline, entry.loading.lock()).await else {
            return entry.failure("timed_out");
        };
        if let Some(v) = entry.fresh() {
            return v;
        }
        let result = timeout_at(deadline, async {
            let _place = self.children.acquire().await.map_err(|_| "unavailable")?;
            probe.await
        })
        .await
        .unwrap_or(Err("timed_out"));
        let (ttl, value) = match result {
            Ok(v) => (60, v),
            Err(reason) => (5, entry.failure(reason)),
        };
        *entry.value.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now() + Duration::from_secs(ttl), value.clone()));
        value
    }
}

async fn probe(cli: &str, folder: &Path, selector: Option<&str>) -> Result<Login, &'static str> {
    let meta = tokio::fs::metadata(folder).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unreadable"
        }
    })?;
    if !meta.is_dir() {
        return Err("unreadable");
    }
    // The status command initializes this file in a fresh slot. A controller
    // inspecting account state must leave first-time setup to its owner.
    let base = if selector.is_none() {
        folder.parent().ok_or("invalid_folder")?
    } else {
        folder
    };
    let config = tokio::fs::metadata(base.join(".claude.json"))
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "not_initialized"
            } else {
                "unreadable"
            }
        })?;
    if !config.is_file() {
        return Err("unreadable");
    }
    let mut cmd = crate::agents::spawn::auth_status_command(cli, selector);
    cmd.stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "command_missing"
        } else {
            "unreadable"
        }
    })?;
    let mut buf = vec![];
    child
        .stdout
        .take()
        .ok_or("unreadable")?
        .take(16385)
        .read_to_end(&mut buf)
        .await
        .map_err(|_| "unreadable")?;
    if buf.len() > 16384 {
        return Err("oversize");
    }
    let exit = child.wait().await.map_err(|_| "unreadable")?;
    let login = parse(&buf)?;
    if !exit.success() && login.logged_in == Some(true) {
        return Err("command_failed");
    }
    Ok(login)
}

fn parse(bytes: &[u8]) -> Result<Login, &'static str> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply {
        logged_in: bool,
        auth_method: Option<String>,
        org_id: Option<String>,
        login_expires_at: Option<String>,
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| "malformed")?;
    let on = reply.logged_in && reply.auth_method.as_deref() != Some("none");
    let expiry = reply
        .login_expires_at
        .as_deref()
        .and_then(|s| s.parse::<Time>().ok())
        .filter(|_| on);
    let mut sample = Sample::at(
        SOURCE,
        Utc::now(),
        json!({"logged_in":on,"expires_at":expiry}),
    );
    if on && expiry.is_none() {
        sample = sample.flag(
            "partial",
            if reply.login_expires_at.is_some() {
                "malformed_expiry"
            } else {
                "expiry_not_reported"
            },
        );
    }
    Ok(Login {
        sample,
        org: reply.org_id.filter(|_| on),
        logged_in: Some(on),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(unix)]
    #[tokio::test]
    async fn machine_state_default_probe_leaves_the_override_unset_and_uses_its_own_cache_slot() {
        use super::super::accounts::Slot;
        use std::{fs, os::unix::fs::PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("slot");
        fs::create_dir(&folder).unwrap();
        let cli = root.path().join("stand-in");
        fs::write(
            &cli,
            r#"#!/bin/sh
[ "$#" -eq 3 ] && [ "$1" = auth ] && [ "$2" = status ] && [ "$3" = --json ] || exit 2
if [ "${CLAUDE_CONFIG_DIR+x}" != x ]; then
    printf '{"loggedIn":true,"orgId":"implicit"}\n'
elif [ "$CLAUDE_CONFIG_DIR" = "${0%/*}/slot" ]; then
    printf '{"loggedIn":true,"orgId":"explicit"}\n'
else
    exit 3
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let mut implicit = Slot::new("claude_code", None);
        implicit.path = Some(folder.clone());
        let explicit = Slot::new("claude_code", folder.to_str());
        // Real processes on a real clock: a loaded machine can take longer than
        // the 3 seconds a read gives them, and that is not what is tested here.
        let until = Instant::now() + Duration::from_secs(60);
        let uninitialized = AuthCache::default()
            .get(&explicit, until, cli.to_str().unwrap())
            .await;
        assert_eq!(uninitialized.sample.reason, Some("not_initialized"));
        assert!(!folder.join(".claude.json").exists());
        fs::write(root.path().join(".claude.json"), "{}").unwrap();
        fs::write(folder.join(".claude.json"), "{}").unwrap();
        let cache = AuthCache::default();
        let a = cache.get(&implicit, until, cli.to_str().unwrap()).await;
        let b = cache.get(&explicit, until, cli.to_str().unwrap()).await;
        assert_eq!(a.matches("implicit"), Some(true));
        assert_eq!(b.matches("explicit"), Some(true));
        assert_eq!(b.matches("implicit"), Some(false));
    }
    #[tokio::test(start_paused = true)]
    async fn machine_state_auth_coalesces_by_folder_and_retains_the_original_sample_on_failure() {
        let cache = AuthCache::default();
        let calls = AtomicUsize::new(0);
        let probe = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            parse(br#"{"loggedIn":true,"orgId":"first","email":"private fixture","loginExpiresAt":"2026-01-08T03:00:00Z"}"#)
        };
        let path = Some("first");
        let until = Instant::now() + Duration::from_secs(3);
        let (a, b) = tokio::join!(
            cache.get_with(path, until, probe()),
            cache.get_with(path, until, probe())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(a.sample.checked_at, b.sample.checked_at);
        assert_eq!(b.matches("other"), Some(false));
        assert!(!json!(b.sample).to_string().contains("private fixture"));
        let other = cache
            .get_with(Some("second"), until, async {
                parse(br#"{"loggedIn":false}"#)
            })
            .await;
        assert_eq!(other.matches("first"), Some(false));
        tokio::time::advance(Duration::from_secs(61)).await;
        let stale = cache
            .get_with(path, Instant::now() + Duration::from_secs(3), async {
                Err("unreadable")
            })
            .await;
        assert_eq!(stale.sample.status, "stale");
        assert_eq!(stale.sample.observed_at, a.sample.observed_at);
        assert_eq!(stale.matches("first"), None);
    }
}
