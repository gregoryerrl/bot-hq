use super::{auth::Login, classic::Sessions, *};
use crate::agents::{
    runtime::Runtime,
    usage_records::{self, Issue, RecordReads},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Slot {
    runtime: String,
    pub(super) path: Option<PathBuf>,
    pub(super) selection: Option<String>,
}

fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().to_owned())
}

impl Slot {
    pub fn new(runtime: &str, raw: Option<&str>) -> Self {
        // The configured string is the credential slot. Two selections can
        // point at the same directory while selecting different logins.
        let selection = crate::storage::normalize_config_dir(raw);
        let path = match &selection {
            Some(dir) => Some(PathBuf::from(dir)),
            None if runtime == "claude_code" => home().map(|h| h.join(".claude")),
            None => None,
        };
        Self {
            runtime: runtime.to_owned(),
            path,
            selection,
        }
    }
    pub(super) fn default_slot(&self) -> bool {
        self.runtime == "claude_code" && self.selection.is_none()
    }
    pub fn display(&self) -> Option<String> {
        let path = self.path.as_ref()?;
        let shown = home()
            .and_then(|h| path.strip_prefix(h).ok().map(|p| Path::new("~").join(p)))
            .unwrap_or_else(|| path.clone());
        Some(label(&shown.to_string_lossy()))
    }
}

pub(super) struct SlotRow {
    slot: Slot,
    in_use_only: bool,
    total: usize,
    checked: Time,
}

pub(super) async fn slots(db: &Storage) -> Result<Vec<SlotRow>, sqlx::Error> {
    let own_sign_in = crate::storage::bills_its_folder("m");
    let rows=sqlx::query_as::<_,(String,Option<String>,bool,i64)>(&format!(
        "WITH raw(runtime,dir,in_use_only) AS (
           SELECT m.runtime,m.claude_config_dir,0 FROM models m WHERE m.runtime<>'claude_code' OR ({own_sign_in})
           UNION ALL SELECT p.runtime,p.account_dir_at_spawn,1 FROM session_participants p JOIN sessions s ON s.id=p.session_id
           LEFT JOIN roles r ON r.id=p.role_id LEFT JOIN models m ON m.id=coalesce(p.model_id,r.default_model_id)
           WHERE p.enabled<>0 AND p.left_at IS NULL AND s.closed_at IS NULL AND s.archived=0 AND p.account_dir_at_spawn IS NOT NULL
           AND (p.runtime='codex' OR (p.runtime='claude_code' AND
                (p.account_org_at_spawn IS NOT NULL OR p.account_email_at_spawn IS NOT NULL OR
                 (m.runtime=p.runtime AND {own_sign_in}))))),
         normalized AS (SELECT runtime,nullif(dir,'') AS folder,in_use_only FROM raw),
         slots AS (SELECT runtime,folder,min(in_use_only) AS only_in_use FROM normalized GROUP BY runtime,folder)
         SELECT runtime,folder,only_in_use,count(*) OVER () FROM slots ORDER BY only_in_use,runtime,folder LIMIT 16"))
        .fetch_all(db.pool()).await?;
    let checked = Utc::now();
    Ok(rows
        .into_iter()
        .map(|(rt, dir, in_use_only, n)| SlotRow {
            slot: Slot::new(&rt, dir.as_deref()),
            in_use_only,
            total: n as usize,
            checked,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn machine_state_record_scan_capacity_fails_with_a_dated_timeout() {
        let slot = Slot::new("codex", Some("/fixture/busy"));
        let row = SlotRow {
            slot: slot.clone(),
            in_use_only: false,
            total: 1,
            checked: Utc::now(),
        };
        let places = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let result = records(places, &[row], None).await;
        assert_eq!(
            result.get(&slot).unwrap().1.as_ref().unwrap_err(),
            &Issue::TimedOut
        );
    }

    #[tokio::test]
    async fn machine_state_separates_default_and_explicit_claude_slots_and_marks() {
        let db = Storage::memory().await.unwrap();
        sqlx::query("DELETE FROM models")
            .execute(db.pool())
            .await
            .unwrap();
        let implicit = Slot::new("claude_code", None);
        let path = implicit.path.as_deref().unwrap().to_str().unwrap();
        for (id, dir) in [
            ("implicit", None),
            ("empty", Some("")),
            ("explicit", Some(path)),
        ] {
            sqlx::query("INSERT INTO models(id,display_name,model_name,claude_config_dir) VALUES(?,?,'model',?)")
                .bind(id).bind(id).bind(dir).execute(db.pool()).await.unwrap();
        }
        let rows = slots(&db).await.unwrap();
        assert_eq!(rows.len(), 2);
        let explicit = Slot::new("claude_code", Some(path));
        assert_ne!(implicit, explicit);
        for (dir, name) in [("", "default-model"), (path, "explicit-model")] {
            db.set_account_mark(dir, "org", name, None, None, "")
                .await
                .unwrap();
        }
        for (slot, model) in [(&implicit, "default-model"), (&explicit, "explicit-model")] {
            let sample = marks(&db, slot, None).await;
            let items = sample.value["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["model"], model);
        }
    }

    /// The refusal of the whole account stands beside the limits, is none of
    /// them, and is there for a Codex home as for a Claude folder.
    #[tokio::test]
    async fn machine_state_says_which_account_the_provider_refuses() {
        let db = Storage::memory().await.unwrap();
        sqlx::query("DELETE FROM models").execute(db.pool()).await.unwrap();
        for (id, runtime) in [("claude", "claude_code"), ("codex", "codex"), ("fine", "claude_code")] {
            sqlx::query("INSERT INTO models(id,display_name,model_name,runtime,claude_config_dir) VALUES(?1,?1,'model',?2,'/fixture/' || ?1)")
                .bind(id).bind(runtime).execute(db.pool()).await.unwrap();
            if id != "fine" {
                db.set_account_mark(&format!("/fixture/{id}"), "private-org", "", None, None, "Your plan has ended").await.unwrap();
            }
        }
        db.set_account_mark("/fixture/fine", "private-org", "model", None, None, "a limit").await.unwrap();
        // A row whose CLI settings name an address bills no folder.
        sqlx::query("INSERT INTO models(id,display_name,model_name,claude_config_dir,cli_settings) VALUES('own','own','model','/fixture/own',?)")
            .bind(r#"{"env":{"ANTHROPIC_BASE_URL":"http://gateway.example"}}"#).execute(db.pool()).await.unwrap();
        let folders: Vec<_> = slots(&db).await.unwrap().into_iter().filter_map(|s| s.slot.selection).collect();
        assert_eq!(folders, ["/fixture/claude", "/fixture/fine", "/fixture/codex"]);
        let read = project(&db, slots(&db).await, &Records::new(), &BTreeMap::new()).await;
        let row = |folder: &str| read.value["items"].as_array().unwrap().iter().find(|r| r["folder"] == folder).unwrap().clone();
        for folder in ["/fixture/claude", "/fixture/codex"] {
            assert_eq!(row(folder)["refused"]["line"], "Your plan has ended");
            assert!(row(folder)["refused"]["at"].is_string());
        }
        assert_eq!(row("/fixture/claude")["limit_marks"]["value"]["items"], json!([]));
        assert_eq!(row("/fixture/fine").get("refused"), None);
        assert_eq!(row("/fixture/fine")["limit_marks"]["value"]["items"][0]["model"], "model");
        assert!(!read.value.to_string().contains("private"));
        // A sign-in that has ended is no other account's.
        let slot = Slot::new("claude_code", Some("/fixture/claude"));
        assert!(refusal(&db, &slot, Some(&Login::unavailable("not_reported")), 80).await.is_some());
    }

    #[tokio::test]
    async fn machine_state_projects_only_unexpired_or_indefinite_marks_and_flags_bad_resets() {
        let db = Storage::memory().await.unwrap();
        let slot = Slot::new("claude_code", Some("/fixture/account"));
        for (model, until) in [
            ("old", Some("2000-01-01T00:00:00Z")),
            ("open", None),
            ("future", Some("2200-01-01T00:00:00Z")),
            ("invalid", Some("5")),
        ] {
            db.set_account_mark(
                "/fixture/account",
                "private-org",
                model,
                Some("private-email"),
                until,
                "private raw limit text",
            )
            .await
            .unwrap();
        }
        let sample = marks(&db, &slot, None).await;
        assert_eq!(sample.status, "partial");
        assert_eq!(sample.reason, Some("malformed_time"));
        let names = sample.value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["model"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names, ["future", "invalid", "open"].into_iter().collect());
        assert!(!sample.value.to_string().contains("private"));
    }
}

pub(super) type Records = BTreeMap<Slot, (Time, Result<RecordReads, Issue>)>;
pub(super) async fn records(
    places: std::sync::Arc<tokio::sync::Semaphore>,
    slots: &[SlotRow],
    sessions: Option<&Sessions>,
) -> Records {
    // An account meter can have no open participant. A gateway transcript can
    // have no subscription account. Neither depends on the other being listed.
    let mut work: BTreeMap<Slot, HashMap<String, PathBuf>> = BTreeMap::new();
    for s in slots.iter().filter(|s| s.slot.runtime == "codex") {
        work.entry(s.slot.clone()).or_default();
    }
    for (p, cwd) in sessions.into_iter().flat_map(Sessions::participants) {
        if let (Some(dir), Some(id)) = (p.folder.as_deref(), p.thread.as_ref()) {
            work.entry(Slot::new(&p.runtime, Some(dir)))
                .or_default()
                .insert(id.clone(), PathBuf::from(cwd.unwrap_or_default()));
        }
    }
    if work.is_empty() {
        return Records::new();
    }
    let keys: Vec<_> = work.keys().cloned().collect();
    let deadline = Instant::now() + Duration::from_secs(3);
    let permit = match tokio::time::timeout_at(deadline, places.acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        _ => {
            return keys
                .into_iter()
                .map(|key| (key, (Utc::now(), Err(Issue::TimedOut))))
                .collect()
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let job = tokio::task::spawn_blocking(move || {
        // A kernel filesystem call cannot be cancelled. Keep its permit
        // until it returns, and never open another home for a departed reader.
        let _permit = permit;
        let mut remaining = 32 * 1024 * 1024;
        for (i, (slot, dirs)) in work.into_iter().enumerate() {
            if tx.is_closed() || Instant::now() >= deadline {
                break;
            }
            let result = match (Runtime::parse(&slot.runtime), slot.path.as_deref()) {
                _ if i >= 32 => Err(Issue::ScanLimit),
                (None, _) => Err(Issue::Unsupported),
                (Some(rt), Some(dir)) if dir.is_absolute() => {
                    let ids = dirs.keys().cloned().collect::<Vec<_>>();
                    usage_records::read_home(dir, rt, &ids, &dirs, &mut remaining)
                }
                _ => Err(Issue::Missing),
            };
            if tx.send((slot, (Utc::now(), result))).is_err() {
                break;
            }
        }
    });
    let mut output = Records::new();
    let reason = loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some((slot, result))) => {
                output.insert(slot, result);
            }
            Ok(None) if Instant::now() < deadline => break Issue::Unreadable,
            _ => {
                job.abort();
                break Issue::TimedOut;
            }
        }
    };
    for key in keys {
        output
            .entry(key)
            .or_insert_with(|| (Utc::now(), Err(reason)));
    }
    output
}

pub(super) async fn logins(cache: &AuthCache, slots: &[SlotRow]) -> BTreeMap<Slot, Login> {
    let deadline = Instant::now() + Duration::from_secs(3);
    futures::future::join_all(
        slots
            .iter()
            .filter(|r| r.slot.runtime == "claude_code")
            .map(|r| async move {
                let login = cache.get(&r.slot, deadline, "claude").await;
                (r.slot.clone(), login)
            }),
    )
    .await
    .into_iter()
    .collect()
}

pub(super) async fn project(
    db: &Storage,
    slots: Result<Vec<SlotRow>, sqlx::Error>,
    records: &Records,
    logins: &BTreeMap<Slot, Login>,
) -> Sample {
    let now = Utc::now();
    let Ok(slots) = slots else {
        return Sample::missing("classic.account_folders", now, "unreadable");
    };
    let checked = slots.first().map_or(now, |s| s.checked);
    let mut page = Page::new(slots.first().map_or(0, |s| s.total));
    for r in slots {
        let slot = &r.slot;
        let mut row = json!({"runtime":label(&slot.runtime),"folder":slot.display(),"default_slot":slot.default_slot(),"in_use_only":r.in_use_only});
        match slot.runtime.as_str() {
            "claude_code" => {
                let login = logins.get(slot);
                row["login"] = json!(login
                    .map(|l| l.sample.clone())
                    .unwrap_or_else(|| Login::unavailable("not_reported").sample));
                row["limit_marks"] = json!(marks(db, slot, login).await);
            }
            "codex" => row["meter"] = json!(meter(records, slot)),
            _ => row["probe"] = json!(Sample::missing("provider.account", now, "unsupported")),
        }
        if let Some(refused) = refusal(db, slot, logins.get(slot), 256).await {
            row["refused"] = refused;
        }
        page.push(row, 16, 10000);
    }
    Sample::at("classic.account_folders", checked, json!(page))
}

/// Each account in one line for the brief read: its sign-in (Claude Code's;
/// a Codex home's is not read), the provider's refusal of it, the limits
/// marked on it and the meters its participants' streams reported. An account
/// with a meter and no saved row is listed too.
pub(super) async fn lines(db: &Storage, slots: &[SlotRow], logins: &BTreeMap<Slot, Login>, meters: Vec<crate::core::provider_limits::HeldMeter>) -> Vec<Value> {
    use crate::core::provider_limits::{instant, ProviderAccount};
    let now = Utc::now();
    let mut held: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for m in meters {
        let mut line = json!({"window": m.window, "used_percent": m.used_percent.floor(), "resets_at": m.resets_at.map(instant), "at": instant(m.observed_at)});
        if m.resets_at.is_some_and(|at| at <= now) {
            line["over"] = json!(true);
        }
        held.entry(m.account).or_default().push(line);
    }
    let mut lines = Vec::new();
    for SlotRow { slot, .. } in slots {
        let Some(runtime) = Runtime::parse(&slot.runtime) else { continue };
        let name = ProviderAccount::new(runtime, slot.selection.as_deref().unwrap_or("")).to_string();
        let mut line = json!({"account": label(&name)});
        if let Some(login) = logins.get(slot) {
            line["signed_in"] = match login.sample.value["logged_in"].as_bool() {
                Some(on) => json!(on),
                None => json!(format!("unknown: {}", login.sample.reason.unwrap_or("not_reported"))),
            };
        }
        if let Some(refused) = refusal(db, slot, logins.get(slot), 80).await {
            line["refused"] = refused;
        }
        let marks = marks(db, slot, logins.get(slot)).await;
        match marks.value["items"].as_array() {
            None => line["limits"] = json!("unreadable"),
            Some(items) => {
                // A mark of another sign-in in this folder limits nobody now.
                let own: Vec<Value> = items
                    .iter()
                    .filter(|m| m["for_current_sign_in"] != json!(false))
                    .map(|m| json!({"model": m["model"], "until": m["limited_until"].as_str().map(brief::when)}))
                    .collect();
                if !own.is_empty() {
                    line["limits"] = json!(own);
                }
            }
        }
        if let Some(meters) = held.remove(&name) {
            line["meters"] = json!(meters);
        }
        lines.push(line);
    }
    lines.extend(held.into_iter().map(|(name, meters)| json!({"account": label(&name), "meters": meters})));
    lines
}

fn meter(records: &Records, slot: &Slot) -> Sample {
    let source = "codex.token_count.rate_limits";
    let Some((checked, result)) = records.get(slot) else {
        return Sample::missing(source, Utc::now(), "scan_limit");
    };
    let found = result
        .as_ref()
        .map_err(|e| *e)
        .and_then(|r| r.meter.as_ref().map_err(|e| *e));
    let r = match found {
        Ok(r) => r,
        Err(e) => return Sample::missing(source, *checked, e.reason()),
    };
    let sample = Sample::observed(source, *checked, r.at, json!(r.value));
    if r.value
        .windows
        .iter()
        .any(|w| w.window_minutes == 10080 && w.resets_at <= *checked)
    {
        sample.flag("stale", "expired_reading")
    } else if let Some(reason) = r.warning.or(r.value.coverage_warning) {
        sample.flag("partial", reason)
    } else {
        sample
    }
}

/// The provider's refusal of the whole account, by its last refused turn, with
/// at most `most` bytes of its line. A sign-in that has ended hides none.
async fn refusal(db: &Storage, slot: &Slot, login: Option<&Login>, most: usize) -> Option<Value> {
    let dir = slot.selection.as_deref().unwrap_or("");
    match db.account_refusal(dir, login.and_then(Login::signed_in_as)).await {
        Ok(mark) => mark.map(|m| json!({"at": brief::when(&m.marked_at), "line": safe(&m.limited_text, most)})),
        Err(e) => {
            tracing::warn!(?e, "a machine read does not say whether the provider refuses an account");
            Some(json!("unreadable"))
        }
    }
}

/// The limits marked in the folder, a model each.
async fn marks(db: &Storage, slot: &Slot, login: Option<&Login>) -> Sample {
    let now = Utc::now();
    let source = "classic.account_marks";
    let selector = slot.selection.as_deref().unwrap_or("");
    use futures::TryStreamExt;
    type Mark = (String, String, String, Option<String>);
    let mut rows = sqlx::query_as::<_, Mark>(
        "SELECT model_name,org_id,marked_at,limited_until FROM account_marks WHERE config_dir=? AND model_name<>'' ORDER BY marked_at DESC")
        .bind(selector).fetch(db.pool());
    let mut page = Page::new(0);
    let mut partial = false;
    loop {
        let (model, org, marked_at, until) = match rows.try_next().await {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(_) => return Sample::missing(source, now, "unreadable"),
        };
        let reset = until.as_deref().and_then(|v| v.parse::<Time>().ok());
        if reset.is_some_and(|at| at <= now) {
            continue;
        }
        page.omitted += 1;
        let marked = marked_at.parse::<Time>().ok();
        if (until.is_some() && reset.is_none()) || marked.is_none() {
            partial = true;
        }
        page.push(json!({"model":label(&model),"marked_at":marked,"limited_until":reset,"for_current_sign_in":login.and_then(|l|l.matches(&org))}),16,3000);
    }
    let sample = Sample::at(source, now, json!(page));
    if partial {
        sample.flag("partial", "malformed_time")
    } else {
        sample
    }
}
