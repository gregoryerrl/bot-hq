use super::{
    accounts::{Records, Slot},
    *,
};
use std::collections::{HashMap, HashSet};

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: String,
    working_repo_path: Option<String>,
    halt_declared_by: Option<String>,
    halt_reason: Option<String>,
    halt_declared_at: Option<String>,
    halt_wake_at: Option<String>,
    priority: i64,
    callers: i64,
    running: i64,
    dormant: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct Person {
    slug: String,
    model_id: Option<String>,
    wire_model: Option<String>,
    display_model: Option<String>,
    pub runtime: String,
    pub folder: Option<String>,
    pub thread: Option<String>,
    saved_billing: Option<String>,
    configured: Option<i64>,
    reported: Option<i64>,
    report_model: Option<String>,
    report_at: Option<String>,
    verdict: Option<String>,
    total: i64,
}

struct Session {
    row: SessionRow,
    activity: Sample,
    cards: Sample,
    people: Result<Vec<Person>, sqlx::Error>,
    people_at: Time,
}
pub(super) struct Sessions {
    rows: Vec<Session>,
    at: Time,
    totals: [usize; 3],
    pub(super) not_started: HashSet<String>,
}

pub(super) async fn sessions(
    bridge: &SignalingBridge,
    db: &Storage,
    caller: &str,
) -> Result<Sessions, sqlx::Error> {
    let at = Utc::now();
    // #199: the stored Pauses, read before the trackers.
    let stored: HashMap<String, crate::storage::SessionPause> = db
        .paused_sessions()
        .await
        .map_err(|e| sqlx::Error::Protocol(format!("{e:#}")))?
        .into_iter()
        .map(|p| (p.session_id.clone(), p))
        .collect();
    let mut live:HashMap<_,_>=bridge.session_activity.lock().await.iter().filter_map(|(id,weak)|{
        let tracker=weak.upgrade()?;
        // #216 A4: how the Pause stands beside the state.
        let mut reading = tracker.pause_reading();
        reading["state"] = json!(tracker.current().as_str());
        reading["work_held"] = json!(tracker.is_work_held());
        Some((id.clone(),reading))
    }).collect();
    // Running means a runtime: taken before a dormant Pause joins the map.
    let live_ids = json!(live.keys().collect::<Vec<_>>()).to_string();
    for (id, row) in &stored {
        match live.get_mut(id) {
            Some(reading) => {
                let paused = reading["paused"] == json!(true);
                crate::core::pause_record::add_stored_pause(reading, row, Some(paused));
            }
            None => {
                // A session paused with no runtime: the row is its state.
                let mut reading = json!({"state": "paused", "work_held": false, "turn_in_flight": false});
                crate::core::pause_record::add_stored_pause(&mut reading, row, None);
                live.insert(id.clone(), reading);
            }
        }
    }
    // Count untouched Driver records before they can spend the session
    // limit or the brief byte budget. Both reads share the same snapshot.
    let mut tx = db.pool().begin().await?;
    let not_started: HashSet<String> = sqlx::query_scalar(
        "SELECT s.id FROM project_drivers d JOIN sessions s ON s.id = d.session_id
         WHERE d.ended_at IS NULL AND s.closed_at IS NULL AND s.archived = 0
           AND s.id <> ?1 AND s.id NOT IN (SELECT value FROM json_each(?2))
           AND s.has_worked = 0 AND s.halt_reason IS NULL AND s.halt_declared_at IS NULL
           AND NULLIF(s.staged_message, '') IS NULL
           AND s.id NOT IN (SELECT target_session FROM delegated_messages)
           AND NOT EXISTS (SELECT 1 FROM session_participants p WHERE p.session_id = s.id AND p.claude_session_id IS NOT NULL)
           AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id
               AND ((m.participant_id IS NOT NULL AND m.kind IN ('text', 'tool_use', 'tool_result'))
                    OR (m.participant_id IS NULL AND m.kind = 'text' AND m.author = 'user')))
           AND NOT EXISTS (SELECT 1 FROM session_pauses p WHERE p.session_id = s.id)
           AND NOT EXISTS (SELECT 1 FROM session_tray t WHERE t.session_id = s.id AND t.status IN ('pending','queued'))",
    ).bind(caller).bind(&live_ids).fetch_all(&mut *tx).await?.into_iter().collect();
    let rows=sqlx::query_as::<_,SessionRow>(
        "WITH open AS (SELECT id,working_repo_path,created_at,halt_declared_by,substr(halt_reason,1,4097) AS halt_reason,halt_declared_at,halt_wake_at,
         CASE WHEN id=? THEN 0 WHEN id IN (SELECT value FROM json_each(?)) THEN 1 ELSE 2 END AS priority
         FROM sessions WHERE closed_at IS NULL AND archived=0 AND id NOT IN (SELECT value FROM json_each(?)))
         SELECT *,sum(priority=0) OVER () AS callers,sum(priority=1) OVER () AS running,sum(priority=2) OVER () AS dormant
         FROM open ORDER BY priority,created_at DESC,id LIMIT 32")
        .bind(caller).bind(live_ids).bind(json!(not_started).to_string()).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let totals = rows.first().map_or([0; 3], |r| {
        [r.callers as usize, r.running as usize, r.dormant as usize]
    });
    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let activity = match live.get(&row.id) {
            Some(v) => Sample::at("runtime.activity", at, v.clone()),
            None => Sample::missing("runtime.activity", at, "not_registered"),
        };
        let (cards, people) = tokio::join!(cards(db, &row.id), people(db, &row.id));
        sessions.push(Session {
            row,
            activity,
            cards,
            people,
            people_at: Utc::now(),
        });
    }
    Ok(Sessions {
        rows: sessions,
        at,
        totals,
        not_started,
    })
}

async fn people(db: &Storage, id: &str) -> Result<Vec<Person>, sqlx::Error> {
    let own_sign_in = crate::storage::bills_its_folder("m");
    sqlx::query_as(&format!(
        "SELECT p.slug,coalesce(p.model_id,r.default_model_id) AS model_id,m.model_name AS wire_model,m.display_name AS display_model,
         p.runtime,p.account_dir_at_spawn AS folder,p.claude_session_id AS thread,m.context_window AS configured,
         CASE WHEN m.id IS NULL OR m.runtime<>p.runtime THEN NULL WHEN m.runtime='codex' THEN 'codex'
              WHEN {own_sign_in} THEN 'subscription' ELSE 'gateway' END AS saved_billing,
         c.reported_window AS reported,c.model AS report_model,c.created_at AS report_at,c.verdict,count(*) OVER () AS total
         FROM session_participants p LEFT JOIN roles r ON r.id=p.role_id LEFT JOIN models m ON m.id=coalesce(p.model_id,r.default_model_id)
         LEFT JOIN context_readings c ON c.id=(SELECT id FROM context_readings WHERE session_id=p.session_id AND participant_slug=p.slug
            AND created_at>=p.joined_at ORDER BY id DESC LIMIT 1)
         WHERE p.session_id=? AND p.enabled<>0 AND p.left_at IS NULL ORDER BY p.turn_position,p.id LIMIT 8"))
        .bind(id).fetch_all(db.pool()).await
}

async fn cards(db: &Storage, id: &str) -> Sample {
    type Card = (String, String, String, String, String, i64, Option<String>);
    let rows = sqlx::query_as::<_, Card>(
        "SELECT choice_id,agent,kind,status,asked_at,count(*) OVER (),CASE WHEN options_json=?2 THEN ?2 END FROM session_tray
         WHERE session_id=?1 AND status IN ('pending','queued') ORDER BY id LIMIT 16",
    )
    .bind(id)
    .bind(crate::storage::GATE_OPTIONS_JSON)
    .fetch_all(db.pool())
    .await;
    let at = Utc::now();
    let Ok(rows) = rows else {
        return Sample::missing("classic.session_tray", at, "unreadable");
    };
    let mut page = Page::new(rows.first().map_or(0, |r| r.5 as usize));
    for (id, by, kind, status, asked_at, _, menu) in rows {
        page.push(json!({"id":label(&id),"by":label(&by),"kind":label(&kind),"gate":crate::storage::is_gate_row(&kind,menu.as_deref()),"status":status,"asked_at":label(&asked_at)}),16,2500);
    }
    Sample::at("classic.session_tray", at, json!(page))
}

impl Sessions {
    pub(super) fn participants(&self) -> impl Iterator<Item = (&Person, Option<&str>)> {
        self.rows.iter().flat_map(|s| {
            s.people
                .as_ref()
                .into_iter()
                .flatten()
                .map(move |p| (p, s.row.working_repo_path.as_deref()))
        })
    }

    /// Each session in one line for the brief read, and how many the read
    /// did not list. A session with no runtime says `dormant`.
    pub(super) fn lines(self) -> (Vec<Value>, usize, HashSet<String>) {
        let total: usize = self.totals.iter().sum();
        let lines: Vec<Value> = self
            .rows
            .into_iter()
            .map(|Session { row, activity, cards, .. }| {
                let mut line = json!({"id": label(&row.id)});
                if activity.value.is_object() {
                    line["state"] = activity.value["state"].clone();
                    if activity.value["paused"] == json!(true) {
                        line["pause"] = activity.value["pause"].clone();
                    }
                }
                if row.priority == 2 {
                    line["dormant"] = json!(true);
                }
                match cards.value["items"].as_array() {
                    None => line["cards"] = json!("unreadable"),
                    Some(items) if items.is_empty() => {}
                    Some(items) => {
                        line["cards"] = json!(items.len() as u64 + cards.value["omitted"].as_u64().unwrap_or(0));
                        if items.iter().any(|c| c["gate"] == json!(true)) {
                            line["gate"] = json!(true);
                        }
                    }
                }
                if let Some(reason) = row.halt_reason {
                    let limited = reason.starts_with(crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX);
                    let first = reason.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
                    let mut halt = json!({"by": row.halt_declared_by.as_deref().map(label), "since": row.halt_declared_at.as_deref().map(brief::when), "reason": safe(first, 80)});
                    if let Some(at) = row.halt_wake_at {
                        halt["wakes_at"] = json!(brief::when(&at));
                    }
                    if limited {
                        halt["provider_limit"] = json!(true);
                    }
                    line["halt"] = halt;
                }
                line
            })
            .collect();
        let missing = total.saturating_sub(lines.len());
        (lines, missing, self.not_started)
    }

    pub(super) fn project(self, records: &Records) -> Sample {
        let mut groups = self.totals;
        let mut page = Page::new(groups.iter().sum());
        for session in self.rows {
            let r = session.row;
            let halt=r.halt_reason.map(|reason|{
                let first=reason.split(['\r','\n']).next().unwrap_or("");
                let first=if first.len()>4096 {"[long halt reason]".into()} else {safe(first,160)};
                json!({"by":r.halt_declared_by.as_deref().map(label),"first_line":first,"declared_at":r.halt_declared_at,"wake_at":r.halt_wake_at})
            });
            let at = session.people_at;
            let participants = match session.people {
                Err(_) => Sample::missing("classic.session_participants", at, "unreadable"),
                Ok(people) => {
                    let mut parts = Page::new(people.first().map_or(0, |p| p.total as usize));
                    for p in people {
                        let slot = p.folder.as_deref().map(|f| Slot::new(&p.runtime, Some(f)));
                        let last = last_call(&p, slot.as_ref(), records, at);
                        parts.push(json!({"slug":label(&p.slug),"model_id":p.model_id.as_deref().map(label),"wire_model":p.wire_model.as_deref().map(label),
                            "display_model":p.display_model.as_deref().map(label),"runtime":label(&p.runtime),"saved_billing":p.saved_billing,
                            "folder":slot.as_ref().and_then(Slot::display),"default_slot":slot.as_ref().map(Slot::default_slot),"last_call":last}),8,10000);
                    }
                    Sample::at("classic.session_participants", at, json!(parts))
                }
            };
            if page.push(json!({"id":label(&r.id),"activity":session.activity,"halt":halt,"cards":session.cards,"participants":participants}),32,24800) {
                groups[r.priority as usize]-=1;
            }
        }
        let mut value = json!(page);
        value["omitted_by_group"] =
            json!({"caller":groups[0],"running":groups[1],"dormant":groups[2]});
        Sample::at("classic.sessions", self.at, value)
    }
}

fn last_call(p: &Person, slot: Option<&Slot>, records: &Records, db_at: Time) -> Sample {
    let source = match p.runtime.as_str() {
        "codex" => "codex.token_count.last_token_usage",
        "claude_code" => "claude.assistant.usage",
        _ => return Sample::missing("provider.record", db_at, "unsupported"),
    };
    let (Some(slot), Some(id)) = (slot, p.thread.as_deref()) else {
        return Sample::missing(source, db_at, "not_recorded");
    };
    let (checked, home) = match records.get(slot) {
        Some(pair) => pair,
        None => return Sample::missing(source, db_at, "scan_limit"),
    };
    let found = home.as_ref().map_err(|e| *e).and_then(|h| {
        h.calls
            .get(id)
            .ok_or(crate::agents::usage_records::Issue::Missing)?
            .as_ref()
            .map_err(|e| *e)
    });
    let record = match found {
        Ok(v) => v,
        Err(e) => return Sample::missing(source, *checked, e.reason()),
    };
    let call = &record.value;
    let window = if p.runtime == "codex" {
        match call.window {
            Some(n) => Sample::observed(
                "codex.token_count.model_context_window",
                *checked,
                record.at,
                json!(n),
            ),
            None => Sample::missing(
                "codex.token_count.model_context_window",
                *checked,
                "not_reported",
            ),
        }
    } else if let Some((n, at)) = p
        .reported
        .filter(|n| {
            *n > 0
                && p.verdict.as_deref() == Some("usable")
                && call.model.is_some()
                && call.model == p.report_model
        })
        .zip(p.report_at.as_deref().and_then(|v| v.parse::<Time>().ok()))
    {
        Sample::observed("classic.context_readings", db_at, at, json!(n))
    } else if let Some(n) = p
        .configured
        .filter(|n| *n > 0 && call.model.is_some() && call.model == p.wire_model)
    {
        Sample::at("models.context_window", db_at, json!(n))
    } else {
        Sample::missing("classic.context_readings", db_at, "not_reported")
    };
    let sample = Sample::observed(
        source,
        *checked,
        record.at,
        json!({"used_tokens":call.used_tokens,"model":call.model.as_deref().map(label),"window":window}),
    );
    if let Some(reason) = record.warning {
        sample.flag("partial", reason)
    } else {
        sample
    }
}

pub(super) async fn last_user(db: &Storage) -> Sample {
    let row = db.last_user_words().await;
    let at = Utc::now();
    match row {
        Ok(Some((id, time))) => match time.parse::<Time>() {
            Ok(time) => Sample::observed(
                "classic.session_user_words",
                at,
                time,
                json!({"session_id":label(&id),"wrote_at":time}),
            ),
            Err(_) => Sample::missing("classic.session_user_words", at, "malformed"),
        },
        Ok(None) => Sample::at("classic.session_user_words", at, Value::Null),
        Err(_) => Sample::missing("classic.session_user_words", at, "unreadable"),
    }
}

#[cfg(test)]
mod stored_pause_tests {
    use crate::storage::{PausedBy, Storage};

    /// #199, C7: a session paused with no runtime reads as paused in the
    /// machine state, with its stored state, who paused it and that it was
    /// carried; it is not counted as running.
    #[tokio::test]
    async fn a_dormant_stored_pause_reads_as_paused() {
        let db = Storage::memory().await.unwrap();
        db.create_session("s1", "t", None).await.unwrap();
        db.ensure_session_roster("s1", 1).await.unwrap();
        db.record_pause("s1", &PausedBy::Controller { session: "s9".into(), slug: "driver".into() }, "turn_in_flight").await.unwrap();
        db.carry_pauses_at_boot().await.unwrap();
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(db.clone()).await;
        let read = super::sessions(&bridge, &db, "other").await.unwrap();
        assert_eq!(read.totals, [0, 0, 1], "dormant, not running");
        let v = serde_json::to_value(&read.rows[0].activity).unwrap();
        assert_eq!(v["status"], "ok", "{v}");
        let value = &v["value"];
        assert_eq!((value["state"].as_str(), value["paused"].as_bool(), value["pause"].as_str()), (Some("paused"), Some(true), Some("at_rest")), "{v}");
        assert_eq!((value["paused_by"].as_str(), value["controller"].as_str(), value["carried"].as_bool()), (Some("controller"), Some("driver of s9"), Some(true)), "{v}");
        assert!(value["paused_at"].is_string());
    }
}
