//! Relay's Watches pane (slice 4): the watches a Driver session's controllers
//! hold, read only — the same `Storage::control_watches_for` read that
//! `app_control watches` returns to the controller itself, for each
//! participant of the session that holds application control
//! (`Storage::controller_participants_of`). Nothing here writes.

use std::sync::Arc;

use serde::Serialize;
use specta::Type;

use super::error::AppError;
use crate::storage::{ControlEvent, ControlWatch, Storage};

/// One watch as stored. A condition watch carries its condition and what
/// the host read at registration as the stored JSON text; an event watch
/// carries its targets and kinds.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct WatchView {
    pub request_id: String,
    /// The controller participant that holds it.
    pub slug: String,
    /// Sessions it names (`None`: every other non-controller session).
    pub targets: Option<Vec<String>>,
    /// Kinds it names (`None`: the attention kinds).
    pub kinds: Option<Vec<String>>,
    pub wake: bool,
    pub cursor: i64,
    /// The first unacknowledged matching event, and its kind.
    pub pending_since: Option<i64>,
    pub pending_kind: Option<String>,
    pub woke_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// A condition watch's condition, as stored (JSON text); `None` for an
    /// event watch.
    pub condition: Option<String>,
    /// What the host read at registration (JSON text).
    pub condition_base: Option<String>,
    pub every_secs: Option<i64>,
    pub deadline: Option<String>,
    pub next_check_at: Option<String>,
    pub probe_errors: i64,
    /// Since when no check of a condition could be read, and the last error;
    /// both `None` while the checks answer.
    pub blind_since: Option<String>,
    pub blind_error: Option<String>,
    /// `met`, `expired` or `failed` once the condition's one event is written.
    pub ended: Option<String>,
    /// When, and what that event says; both `None` while it waits, and once
    /// the journal has swept the event.
    pub ended_at: Option<String>,
    pub ended_detail: Option<String>,
}

impl WatchView {
    /// `end` is the event that ended it.
    fn of(w: ControlWatch, end: Option<ControlEvent>) -> Self {
        let (ended_at, ended_detail) = end.map_or((None, None), |e| (Some(e.at), e.detail));
        let blind = |field: &str| Some(w.condition_base.as_ref()?.get("blind")?.get(field)?.as_str()?.to_string());
        let (blind_since, blind_error) = (blind("since"), blind("error"));
        Self {
            request_id: w.request_id,
            slug: w.slug,
            targets: w.targets,
            kinds: w.kinds,
            wake: w.wake,
            cursor: w.cursor,
            pending_since: w.pending_since,
            pending_kind: w.pending_kind,
            woke_at: w.woke_at,
            created_at: w.created_at,
            updated_at: w.updated_at,
            condition: w.condition.map(|v| v.to_string()),
            condition_base: w.condition_base.map(|v| v.to_string()),
            every_secs: w.every_secs,
            deadline: w.deadline,
            next_check_at: w.next_check_at,
            probe_errors: w.probe_errors,
            blind_since,
            blind_error,
            ended: w.ended,
            ended_at,
            ended_detail,
        }
    }
}

/// Every watch held by the session's controller participants, by slug then
/// in the order they were made. A session with no controller has none.
pub(crate) async fn session_watches(storage: &Storage, session_id: &str) -> anyhow::Result<Vec<WatchView>> {
    let mut out = Vec::new();
    for (participant_id, _) in storage.controller_participants_of(session_id).await? {
        for watch in storage.control_watches_for(participant_id).await? {
            let end = match watch.ended_event {
                Some(id) => storage.control_event_by_id(id).await?,
                None => None,
            };
            out.push(WatchView::of(watch, end));
        }
    }
    Ok(out)
}

/// The watches of a Driver session's controllers (Relay's radio). Read only;
/// at most eight per controller, the cap `watch` enforces.
#[tauri::command]
#[specta::specta]
pub async fn list_session_watches(
    storage: tauri::State<'_, Arc<Storage>>,
    session_id: String,
) -> Result<Vec<WatchView>, AppError> {
    session_watches(&storage, &session_id).await.map_err(|e| AppError::DbError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::NewConditionWatch;

    async fn participant(db: &Storage, session: &str, slug: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM session_participants WHERE session_id = ? AND slug = ?")
            .bind(session)
            .bind(slug)
            .fetch_one(db.pool())
            .await
            .unwrap()
    }

    async fn grant(db: &Storage, pid: i64) {
        sqlx::query("UPDATE session_participants SET capabilities = '[\"read_channel\",\"control_bot_hq\"]' WHERE id = ?")
            .bind(pid)
            .execute(db.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_drivers_event_and_condition_watches_are_listed_and_no_one_elses() {
        let db = Storage::memory().await.unwrap();
        for sid in ["s-drv", "s-other"] {
            db.create_session(sid, sid, None).await.unwrap();
            db.ensure_session_roster(sid, 2).await.unwrap();
        }
        let hands = participant(&db, "s-drv", "hands").await;
        let eyes = participant(&db, "s-drv", "eyes").await;
        let other = participant(&db, "s-other", "hands").await;
        grant(&db, hands).await;
        grant(&db, other).await;
        db.upsert_control_watch("s-drv", hands, "hands", "cards", Some(&["s-w".to_string()]), Some(&["decision_pending".to_string()]), true, 0)
            .await
            .unwrap();
        let condition = serde_json::json!({"kind": "time", "at": "2026-12-22T06:00:00Z"});
        db.upsert_condition_watch(&NewConditionWatch {
            session_id: "s-drv",
            participant_id: hands,
            slug: "hands",
            request_id: "wake-at-six",
            condition: &condition,
            base: &serde_json::json!({"blind": {"since": "2026-12-22T04:38:00.000Z", "error": "no network", "healing": 2}}),
            every_secs: 60,
            deadline: "2026-12-22T07:00:00Z",
            next_check_at: "2026-12-22T05:01:00Z",
            wake: true,
            initial_cursor: 0,
        })
        .await
        .unwrap();
        // eyes holds no grant: its watch is not the Driver's.
        db.upsert_control_watch("s-drv", eyes, "eyes", "not-a-driver", None, None, true, 0).await.unwrap();
        db.upsert_control_watch("s-other", other, "hands", "elsewhere", None, None, true, 0).await.unwrap();

        let watches = session_watches(&db, "s-drv").await.unwrap();
        let ids: Vec<_> = watches.iter().map(|w| w.request_id.as_str()).collect();
        assert_eq!(ids, ["cards", "wake-at-six"]);
        assert_eq!(watches[0].targets.as_deref(), Some(&["s-w".to_string()][..]));
        assert_eq!(watches[0].condition, None);
        let c: serde_json::Value = serde_json::from_str(watches[1].condition.as_deref().unwrap()).unwrap();
        assert_eq!(c, condition);
        assert_eq!(watches[1].deadline.as_deref(), Some("2026-12-22T07:00:00Z"));
        assert_eq!((watches[1].blind_since.as_deref(), watches[1].blind_error.as_deref()), (Some("2026-12-22T04:38:00.000Z"), Some("no network")));
        assert_eq!((&watches[0].blind_since, &watches[0].blind_error), (&None, &None));
        assert!(session_watches(&db, "s-missing").await.unwrap().is_empty());
    }

    /// A watch that ended says when, and in the words of its one event how;
    /// one whose event is swept says neither.
    #[tokio::test]
    async fn an_ended_watch_says_when_and_with_what() {
        let db = Storage::memory().await.unwrap();
        db.create_session("s-drv", "s-drv", None).await.unwrap();
        db.ensure_session_roster("s-drv", 2).await.unwrap();
        let hands = participant(&db, "s-drv", "hands").await;
        grant(&db, hands).await;
        let mut ids = Vec::new();
        for request_id in ["waits", "ended"] {
            let new = NewConditionWatch {
                session_id: "s-drv",
                participant_id: hands,
                slug: "hands",
                request_id,
                condition: &serde_json::json!({"kind": "time", "at": "2026-12-22T06:00:00Z"}),
                base: &serde_json::json!({}),
                every_secs: 60,
                deadline: "2026-12-22T07:00:00Z",
                next_check_at: "2026-12-22T05:01:00Z",
                wake: true,
                initial_cursor: 0,
            };
            ids.push(db.upsert_condition_watch(&new).await.unwrap().id);
        }
        let event = crate::storage::NewControlEvent {
            session_id: "condition:ended".into(),
            kind: "condition_met".into(),
            detail: Some("it is six".into()),
            ..Default::default()
        };
        let written = db.end_condition_watch(ids[1], "met", &event).await.unwrap().unwrap();
        let seen = async || {
            let watches = session_watches(&db, "s-drv").await.unwrap();
            let one = |w: &WatchView| {
                let w = serde_json::to_value(w).unwrap();
                [w["ended"].clone(), w["ended_at"].clone(), w["ended_detail"].clone()]
            };
            watches.iter().map(one).collect::<Vec<_>>()
        };
        use serde_json::{json, Value::Null};
        assert_eq!(seen().await, [[Null, Null, Null], [json!("met"), json!(written.at), json!("it is six")]]);
        sqlx::query("DELETE FROM control_events").execute(db.pool()).await.unwrap();
        assert_eq!(seen().await[1], [json!("met"), Null, Null]);
    }
}
