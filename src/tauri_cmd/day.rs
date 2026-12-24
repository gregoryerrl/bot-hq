//! Relay's Day and Records reads (Relay slice 3): thin, paged wrappers over
//! the same Storage reads the controller's `app_control` uses — the FOR YOU
//! documents (`action_items`), the user's last recorded words
//! (`machine_state.last_user`) and the control-events journal (`events`, with
//! `since`'s `since_at` mark). One derivation each. The one write is the
//! user's own Done on a FOR YOU document (`set_action_item_done`).

use std::sync::Arc;

use serde::Serialize;
use specta::Type;

use super::error::AppError;
use crate::signaling::SignalingBridge;
use crate::storage::{ControlEvent, Storage, CONDITION_EVENT_PREFIX};

/// One FOR YOU document row, as `app_control action_items` shows it.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ActionItemView {
    pub id: i64,
    pub session_id: String,
    /// The session's title.
    pub title: String,
    pub slug: String,
    pub updated_at: String,
    /// The user marked it done.
    pub done: bool,
    /// The body's first non-blank line, at most 200 bytes.
    pub first_line: String,
}

#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ActionItemsPageView {
    pub items: Vec<ActionItemView>,
    /// Pass as `before_id` for the next (older) page; `None` at the end.
    pub next_before_id: Option<i64>,
    /// How many items the user has marked done, on any page.
    pub done_count: u32,
}

/// The user's last recorded words: where and when.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct LastUserActivityView {
    pub session_id: String,
    pub at: String,
}

/// One journal row, as stored.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ControlEventView {
    pub id: i64,
    pub at: String,
    pub session_id: String,
    pub kind: String,
    pub agent: Option<String>,
    pub ref_id: Option<String>,
    pub detail: Option<String>,
    pub source_session: Option<String>,
    pub source_slug: Option<String>,
}

impl From<ControlEvent> for ControlEventView {
    fn from(e: ControlEvent) -> Self {
        Self {
            id: e.id,
            at: e.at,
            session_id: e.session_id,
            kind: e.kind,
            agent: e.agent,
            ref_id: e.ref_id,
            detail: e.detail,
            source_session: e.source_session,
            source_slug: e.source_slug,
        }
    }
}

/// A forward page of the journal.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ControlEventsPageView {
    /// The id the page started after (a `since_at` resolved to its mark).
    pub mark: i64,
    pub events: Vec<ControlEventView>,
    /// Rows scanned, condition rows included.
    pub scanned: u32,
    /// Pass as `since_id` for the next page; equal to `mark` at the end.
    pub next_since_id: i64,
    /// Rows between the mark and the oldest retained row were swept.
    pub truncated: bool,
    /// `journal_restart` / `journal_gap` rows among the scanned ones.
    pub markers: Vec<ControlEventView>,
    /// Condition-watch rows withheld from this page: they are their
    /// controller's alone, and the user's read is no controller's.
    pub withheld: u32,
}

const ACTION_PAGE: usize = 20;

pub(crate) async fn action_items_page(
    storage: &Storage,
    before_id: Option<i64>,
    done: Option<bool>,
) -> anyhow::Result<ActionItemsPageView> {
    let done_slugs = storage.done_user_action_slugs().await?;
    let done_count = done_slugs.iter().filter(|s| !crate::signaling::is_archive_slug(s)).count() as u32;
    let rows = storage.user_action_docs_page(before_id, done, ACTION_PAGE as i64 + 1).await?;
    let more = rows.len() > ACTION_PAGE;
    let rows: Vec<_> = rows.into_iter().take(ACTION_PAGE).collect();
    let next_before_id = more.then(|| rows.last().map(|r| r.id)).flatten();
    let items = rows
        .iter()
        .filter(|r| !crate::signaling::is_archive_slug(&r.slug))
        .map(|r| ActionItemView {
            id: r.id,
            session_id: r.session_id.clone(),
            title: r.title.clone(),
            slug: r.slug.clone(),
            updated_at: r.updated_at.clone(),
            done: r.done,
            first_line: r.first_line().to_string(),
        })
        .collect();
    Ok(ActionItemsPageView { items, next_before_id, done_count })
}

pub(crate) async fn control_events(
    storage: &Storage,
    since_id: Option<i64>,
    since_at: Option<String>,
    limit: Option<u32>,
) -> anyhow::Result<ControlEventsPageView> {
    use anyhow::Context;
    let mark = match (since_id, since_at) {
        (Some(_), Some(_)) => anyhow::bail!("since_id and since_at are one or the other"),
        (Some(id), None) => {
            anyhow::ensure!(id >= 0, "since_id must be 0 or a journal id");
            id
        }
        (None, Some(text)) => {
            let at = chrono::DateTime::parse_from_rfc3339(&text)
                .context("since_at must be an RFC 3339 instant such as 2026-12-06T01:30:00Z")?
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let frontier = storage.last_control_event().await?.map_or(0, |(id, _)| id);
            storage.control_event_mark_before(&at, frontier).await?
        }
        (None, None) => 0,
    };
    let page = storage.control_events_page(mark, None, None, limit.unwrap_or(50) as usize).await?;
    let before = page.events.len();
    let events: Vec<ControlEventView> = page
        .events
        .into_iter()
        .filter(|e| !e.session_id.starts_with(CONDITION_EVENT_PREFIX))
        .map(Into::into)
        .collect();
    Ok(ControlEventsPageView {
        mark,
        withheld: (before - events.len()) as u32,
        events,
        scanned: page.scanned as u32,
        next_since_id: page.next_since_id,
        truncated: page.truncated,
        markers: page.markers.into_iter().map(Into::into).collect(),
    })
}

/// The FOR YOU documents of open sessions, newest first, 20 a page — the
/// read behind `app_control action_items`; `done` narrows it to the done or
/// the open ones. Read only.
#[tauri::command]
#[specta::specta]
pub async fn list_action_items(
    storage: tauri::State<'_, Arc<Storage>>,
    before_id: Option<i64>,
    done: Option<bool>,
) -> Result<ActionItemsPageView, AppError> {
    action_items_page(&storage, before_id, done).await.map_err(|e| AppError::DbError(e.to_string()))
}

/// The user marks a FOR YOU document done, or takes that back (feedback
/// #249). The document stays as it is; the change is journaled for
/// controllers. The window's alone: `app_control` has no action for it and
/// the plugin catalog does not list it.
#[tauri::command]
#[specta::specta]
pub async fn set_action_item_done(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    id: i64,
    done: bool,
) -> Result<(), AppError> {
    Ok(bridge.set_user_action_done(id, done).await?)
}

/// The user's last recorded words across sessions (`None` when none are on
/// record) — the read behind `machine_state.last_user`. Read only.
#[tauri::command]
#[specta::specta]
pub async fn get_last_user_activity(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Option<LastUserActivityView>, AppError> {
    storage
        .last_user_words()
        .await
        .map(|row| row.map(|(session_id, at)| LastUserActivityView { session_id, at }))
        .map_err(|e| AppError::DbError(e.to_string()))
}

/// A forward page of the control-events journal after `since_id`, or after
/// the last row stamped before `since_at` (neither: from the start); at most
/// 100 rows a page (default 50). The read behind `app_control events`, with
/// condition-watch rows withheld (they are their controller's). Read only.
#[tauri::command]
#[specta::specta]
pub async fn list_control_events(
    storage: tauri::State<'_, Arc<Storage>>,
    since_id: Option<i64>,
    since_at: Option<String>,
    limit: Option<u32>,
) -> Result<ControlEventsPageView, AppError> {
    control_events(&storage, since_id, since_at, limit)
        .await
        .map_err(|e| AppError::Validation(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signaling::{SignalingEvent, UserActionChange};
    use crate::storage::{NewControlEvent, DOC_KIND_USER_ACTION};

    async fn storage() -> Storage {
        let db = Storage::memory().await.unwrap();
        db.create_session("s-a", "first", None).await.unwrap();
        db.create_session("s-b", "second", None).await.unwrap();
        db
    }

    #[tokio::test]
    async fn action_items_page_newest_first_skips_closed_sessions_and_archive_slugs() {
        let db = storage().await;
        for (sid, slug) in [("s-a", "deploy-command"), ("s-b", "rule-block"), ("s-a", "deploy-command@1")] {
            db.upsert_session_document(sid, slug, "\n  run this\nthen that", None).await.unwrap();
            db.set_session_document_kind(sid, slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
        }
        db.upsert_session_document("s-a", "plain-notes", "not for the user", None).await.unwrap();
        let page = action_items_page(&db, None, None).await.unwrap();
        let slugs: Vec<_> = page.items.iter().map(|i| (i.slug.as_str(), i.title.as_str())).collect();
        assert_eq!(slugs, vec![("rule-block", "second"), ("deploy-command", "first")]);
        assert_eq!(page.items[0].first_line, "run this");
        assert_eq!(page.next_before_id, None);
        db.close_session("s-b", false).await.unwrap();
        let page = action_items_page(&db, None, None).await.unwrap();
        assert_eq!(page.items.iter().map(|i| i.slug.as_str()).collect::<Vec<_>>(), vec!["deploy-command"]);
    }

    /// Feedback #249: the user's Done moves an item from the open page to the
    /// done one and back, says so once, and touches nothing but FOR YOU
    /// documents; marking the document again asks again.
    #[tokio::test]
    async fn a_done_item_leaves_the_open_page_and_comes_back() {
        let db = storage().await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(db.clone()).await;
        let mut ids = Vec::new();
        for slug in ["deploy-command", "rule-block", "plain"] {
            ids.push(db.upsert_session_document("s-a", slug, "x", None).await.unwrap());
        }
        for slug in ["deploy-command", "rule-block"] {
            db.set_session_document_kind("s-a", slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
        }
        let before = db.session_document_by_slug("s-a", "rule-block").await.unwrap().unwrap().updated_at;
        let mut events = bridge.subscribe();
        let mut told = move || {
            let mut out = Vec::new();
            while let Ok(e) = events.try_recv() {
                if let SignalingEvent::UserActionChanged { slug, by, change, .. } = e {
                    out.push((slug, by, change));
                }
            }
            out
        };
        let slugs = |done: bool| {
            let db = db.clone();
            async move {
                let page = action_items_page(&db, None, Some(done)).await.unwrap();
                (page.items.into_iter().map(|i| i.slug).collect::<Vec<_>>(), page.done_count)
            }
        };
        bridge.set_user_action_done(ids[1], true).await.unwrap();
        assert_eq!(slugs(false).await, (vec!["deploy-command".to_string()], 1));
        assert_eq!(slugs(true).await, (vec!["rule-block".to_string()], 1));
        assert_eq!(told(), [("rule-block".to_string(), "user".to_string(), UserActionChange::Done)]);
        bridge.set_user_action_done(ids[1], true).await.unwrap();
        assert!(told().is_empty(), "already done: nothing changed, nothing is said");
        let doc = db.session_document_by_slug("s-a", "rule-block").await.unwrap().unwrap();
        assert_eq!((doc.updated_at, doc.body.as_str()), (before, "x"), "the document itself is untouched");
        bridge.set_user_action_done(ids[1], false).await.unwrap();
        assert_eq!(slugs(false).await.1, 0);
        assert_eq!(told(), [("rule-block".to_string(), "user".to_string(), UserActionChange::NotDone)]);
        assert!(bridge.set_user_action_done(ids[2], true).await.is_err(), "an ordinary document has no Done");
        assert!(bridge.set_user_action_done(9_999, true).await.is_err());
        bridge.set_user_action_done(ids[1], true).await.unwrap();
        db.set_session_document_kind("s-a", "rule-block", Some(DOC_KIND_USER_ACTION)).await.unwrap();
        assert_eq!(slugs(true).await, (vec![], 0));
    }

    #[tokio::test]
    async fn action_items_page_in_twenties() {
        let db = storage().await;
        for n in 0..25 {
            let slug = format!("item-{n}");
            db.upsert_session_document("s-a", &slug, "x", None).await.unwrap();
            db.set_session_document_kind("s-a", &slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
        }
        let first = action_items_page(&db, None, Some(false)).await.unwrap();
        assert_eq!(first.items.len(), 20);
        let second = action_items_page(&db, first.next_before_id, Some(false)).await.unwrap();
        assert_eq!(second.items.len(), 5);
        assert_eq!(second.next_before_id, None);
    }

    #[tokio::test]
    async fn last_user_activity_is_the_newest_recorded_words() {
        let db = storage().await;
        assert_eq!(db.last_user_words().await.unwrap(), None);
        db.record_user_words("s-a", 1, "first").await.unwrap();
        db.record_user_words("s-b", 2, "second").await.unwrap();
        let (sid, _) = db.last_user_words().await.unwrap().unwrap();
        assert_eq!(sid, "s-b");
    }

    fn ev(session: &str, kind: &str) -> NewControlEvent {
        NewControlEvent { session_id: session.into(), kind: kind.into(), ..Default::default() }
    }

    #[tokio::test]
    async fn control_events_page_forward_withhold_condition_rows() {
        let db = storage().await;
        let first = db.insert_control_event(&ev("s-a", "activity")).await.unwrap();
        db.insert_control_event(&ev(&format!("{CONDITION_EVENT_PREFIX}r1"), "condition_met")).await.unwrap();
        let third = db.insert_control_event(&ev("s-b", "halt")).await.unwrap();
        let page = control_events(&db, None, None, Some(2)).await.unwrap();
        assert_eq!(page.mark, 0);
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![first]);
        assert_eq!((page.scanned, page.withheld), (2, 1));
        let next = control_events(&db, Some(page.next_since_id), None, Some(2)).await.unwrap();
        assert_eq!(next.events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![third]);
        let end = control_events(&db, Some(next.next_since_id), None, None).await.unwrap();
        assert!(end.events.is_empty());
        assert_eq!(end.next_since_id, next.next_since_id);
    }

    #[tokio::test]
    async fn control_events_since_at_starts_after_the_last_row_before_it() {
        let db = storage().await;
        db.insert_control_event(&ev("s-a", "activity")).await.unwrap();
        let all = control_events(&db, None, Some("2001-01-01T00:00:00Z".into()), None).await.unwrap();
        assert_eq!((all.mark, all.events.len()), (0, 1));
        let none = control_events(&db, None, Some("2999-01-01T00:00:00Z".into()), None).await.unwrap();
        assert!(none.events.is_empty());
        assert!(none.mark > 0);
        assert!(control_events(&db, Some(0), Some("2001-01-01T00:00:00Z".into()), None).await.is_err());
        assert!(control_events(&db, None, Some("yesterday".into()), None).await.is_err());
    }
}
