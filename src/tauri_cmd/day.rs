//! Relay's Day and Records reads (Relay slice 3): thin, paged wrappers over
//! the same Storage reads the controller's `app_control` uses — the FOR YOU
//! documents (`action_items`), the user's last recorded words
//! (`machine_state.last_user`) and the control-events journal (`events`, with
//! `since`'s `since_at` mark). The user can mark a document Done or
//! put a settled one back on the list.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;

use super::error::AppError;
use crate::signaling::SignalingBridge;
use crate::storage::{ControlEvent, Storage, UserActionPage, CONDITION_EVENT_PREFIX};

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
    /// The body's first line, a script's first command; at most 200 bytes.
    pub first_line: String,
}

/// The row a page of FOR YOU documents ended at.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct ActionItemsCursor {
    pub updated_at: String,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ActionItemsPageView {
    pub items: Vec<ActionItemView>,
    /// Pass as `before` for the next (older) page; `None` at the end.
    pub next: Option<ActionItemsCursor>,
    /// How many items wait on the user, on any page.
    pub open_count: u32,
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
    /// A halt by which the ring stopped itself, nobody asking anything
    /// (`core::sequencer::halt_is_at_rest`); `false` on every other row.
    pub at_rest: bool,
}

impl From<ControlEvent> for ControlEventView {
    fn from(e: ControlEvent) -> Self {
        let detail = e.detail_shown().map(str::to_string);
        // Read off the whole text: what a row shows of it is cut.
        let at_rest = e.kind == "halt_declared"
            && crate::core::sequencer::halt_is_at_rest(e.agent.as_deref().unwrap_or(""), e.detail.as_deref().unwrap_or(""));
        Self {
            at_rest,
            id: e.id,
            at: e.at,
            session_id: e.session_id,
            kind: e.kind,
            agent: e.agent,
            ref_id: e.ref_id,
            detail,
            source_session: e.source_session,
            source_slug: e.source_slug,
        }
    }
}

/// A page of the journal, newest row first.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ControlEventsPageView {
    pub events: Vec<ControlEventView>,
    /// Pass as `before_id` for the next (older) page; `None` once the span's
    /// oldest row was read. A page can withhold every row it read and still
    /// have older ones.
    pub next_before_id: Option<i64>,
    /// Rows of the asked span older than the journal's oldest were swept.
    pub truncated: bool,
    /// Condition-watch rows withheld from this page: they are their
    /// controller's alone, and the user's read is no controller's.
    pub withheld: u32,
}

/// One FOR YOU document whole, as it stood when it was read.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct ActionItemBodyView {
    pub updated_at: String,
    pub body: String,
}

const ACTION_PAGE: u32 = 20;
/// The most one read lists: every open document, for a Driver's station.
const ACTION_PAGE_MAX: u32 = 200;

pub(crate) async fn action_items(
    storage: &Storage,
    before: Option<ActionItemsCursor>,
    done: Option<bool>,
    limit: Option<u32>,
) -> anyhow::Result<ActionItemsPageView> {
    let limit = limit.unwrap_or(ACTION_PAGE).clamp(1, ACTION_PAGE_MAX) as usize;
    let slugs = storage.user_action_slugs().await?;
    let (done_slugs, open_slugs): (Vec<_>, Vec<_>) =
        slugs.iter().filter(|(slug, _)| !crate::signaling::is_archive_slug(slug)).partition(|(_, done)| *done);
    let page = UserActionPage::ByWritten(before.as_ref().map(|b| (b.updated_at.as_str(), b.id)));
    let rows = storage.user_action_docs_page(page, done, limit as i64 + 1).await?;
    let more = rows.len() > limit;
    let rows: Vec<_> = rows.into_iter().take(limit).collect();
    let last = rows.last().map(|r| ActionItemsCursor { updated_at: r.updated_at.clone(), id: r.id });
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
    Ok(ActionItemsPageView {
        items,
        next: last.filter(|_| more),
        open_count: open_slugs.len() as u32,
        done_count: done_slugs.len() as u32,
    })
}

pub(crate) async fn control_events(
    storage: &Storage,
    since_at: Option<String>,
    before_id: Option<i64>,
    limit: Option<u32>,
) -> anyhow::Result<ControlEventsPageView> {
    use anyhow::Context;
    let mark = match since_at {
        Some(text) => {
            let at = chrono::DateTime::parse_from_rfc3339(&text)
                .context("since_at must be an RFC 3339 instant such as 2026-12-06T01:30:00Z")?
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let frontier = storage.last_control_event().await?.map_or(0, |(id, _)| id);
            storage.control_event_mark_before(&at, frontier).await?
        }
        None => 0,
    };
    let (rows, more, truncated) =
        storage.control_events_back(mark, before_id, limit.unwrap_or(50) as usize).await?;
    let read = rows.len();
    let next_before_id = more.then(|| rows.last().map(|r| r.id)).flatten();
    let events: Vec<ControlEventView> = rows
        .into_iter()
        .filter(|e| !e.session_id.starts_with(CONDITION_EVENT_PREFIX))
        .map(Into::into)
        .collect();
    Ok(ControlEventsPageView { withheld: (read - events.len()) as u32, events, next_before_id, truncated })
}

/// The FOR YOU documents of open sessions, last written first, `limit` a page
/// (20 without one, at most 200) — the read behind `app_control action_items`;
/// `done` narrows it to the done or the open ones. Read only.
#[tauri::command]
#[specta::specta]
pub async fn list_action_items(
    storage: tauri::State<'_, Arc<Storage>>,
    before: Option<ActionItemsCursor>,
    done: Option<bool>,
    limit: Option<u32>,
) -> Result<ActionItemsPageView, AppError> {
    action_items(&storage, before, done, limit).await.map_err(|e| AppError::DbError(e.to_string()))
}

/// Recent settlements across open sessions, separate from open and Done.
#[tauri::command]
#[specta::specta]
pub async fn list_settled_documents(
    storage: tauri::State<'_, Arc<Storage>>,
) -> Result<Vec<crate::storage::SettledDocument>, AppError> {
    Ok(storage.settled_documents().await?)
}

/// Only the window can restore the exact settlement the user saw.
#[tauri::command]
#[specta::specta]
pub async fn put_document_back(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    id: i64,
    audit_id: i64,
) -> Result<(), AppError> {
    Ok(bridge.put_document_back(id, audit_id).await?)
}

/// One FOR YOU document whole, by id; `None` when it is no longer one of an
/// open session. Read only.
#[tauri::command]
#[specta::specta]
pub async fn read_action_item(
    storage: tauri::State<'_, Arc<Storage>>,
    id: i64,
) -> Result<Option<ActionItemBodyView>, AppError> {
    let read = storage.user_action_body(id).await.map_err(|e| AppError::DbError(e.to_string()))?;
    Ok(read.map(|(updated_at, body)| ActionItemBodyView { updated_at, body }))
}

/// The user marks a FOR YOU document done, or takes that back (feedback
/// #249). `read` is the `updated_at` of the text the user read: Done without
/// it, or of a text that was written again since, is refused; taking Done back
/// needs none. The document stays as it is; the change is journaled for
/// controllers. The window's alone: `app_control` has no action for it and
/// the plugin catalog does not list it.
#[tauri::command]
#[specta::specta]
pub async fn set_action_item_done(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    id: i64,
    done: bool,
    read: Option<String>,
) -> Result<(), AppError> {
    Ok(bridge.set_user_action_done(id, done, read.as_deref()).await?)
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

/// The control-events journal, newest row first: a page of the rows since
/// `since_at` (without one, of the whole journal), below `before_id` for the
/// next older page; at most 100 rows a page (default 50). The rows
/// `app_control events` pages forward, with condition-watch rows withheld
/// (they are their controller's). Read only.
#[tauri::command]
#[specta::specta]
pub async fn list_control_events(
    storage: tauri::State<'_, Arc<Storage>>,
    since_at: Option<String>,
    before_id: Option<i64>,
    limit: Option<u32>,
) -> Result<ControlEventsPageView, AppError> {
    control_events(&storage, since_at, before_id, limit)
        .await
        .map_err(|e| AppError::Validation(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signaling::{SignalingEvent, UserActionChange};
    use crate::storage::{NewControlEvent, DOC_KIND_USER_ACTION};

    #[test]
    fn only_the_window_can_put_a_document_back() {
        let tools = crate::signaling::protocol::tool_descriptors();
        let control = tools.iter().find(|t| t.name == "app_control").unwrap();
        let actions = control.input_schema["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|a| a == "settle_document"));
        for name in ["put_document_back", "list_settled_documents"] {
            assert!(!crate::plugins::catalog::is_dispatchable(name));
            assert!(!tools.iter().any(|t| t.name == name));
            assert!(!actions.iter().any(|a| a == name));
        }
    }

    async fn storage() -> Storage {
        let db = Storage::memory().await.unwrap();
        db.create_session("s-a", "first", None).await.unwrap();
        db.create_session("s-b", "second", None).await.unwrap();
        db
    }

    async fn action_items_page(db: &Storage, before: Option<ActionItemsCursor>, done: Option<bool>) -> anyhow::Result<ActionItemsPageView> {
        action_items(db, before, done, None).await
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
        assert_eq!((page.next, page.open_count, page.done_count), (None, 2, 0), "an archived version is no item");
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
                assert_eq!(page.open_count + page.done_count, 2, "the two counts are of every page and every state");
                (page.items.into_iter().map(|i| i.slug).collect::<Vec<_>>(), page.done_count)
            }
        };
        bridge.set_user_action_done(ids[1], true, Some(&before)).await.unwrap();
        assert_eq!(slugs(false).await, (vec!["deploy-command".to_string()], 1));
        assert_eq!(slugs(true).await, (vec!["rule-block".to_string()], 1));
        assert_eq!(told(), [("rule-block".to_string(), "user".to_string(), UserActionChange::Done)]);
        bridge.set_user_action_done(ids[1], true, Some(&before)).await.unwrap();
        assert!(told().is_empty(), "already done: nothing changed, nothing is said");
        let doc = db.session_document_by_slug("s-a", "rule-block").await.unwrap().unwrap();
        assert_eq!((doc.updated_at.as_str(), doc.body.as_str()), (before.as_str(), "x"), "the document itself is untouched");
        bridge.set_user_action_done(ids[1], false, None).await.unwrap();
        assert_eq!(slugs(false).await.1, 0);
        assert_eq!(told(), [("rule-block".to_string(), "user".to_string(), UserActionChange::NotDone)]);
        let plain = db.session_document_by_slug("s-a", "plain").await.unwrap().unwrap().updated_at;
        let why = bridge.set_user_action_done(ids[2], true, Some(&plain)).await.unwrap_err().to_string();
        assert!(why.contains("no FOR YOU document"), "an ordinary document has no Done: {why}");
        assert!(bridge.set_user_action_done(9_999, true, Some(&before)).await.is_err());
        bridge.set_user_action_done(ids[1], true, Some(&before)).await.unwrap();
        db.set_session_document_kind("s-a", "rule-block", Some(DOC_KIND_USER_ACTION)).await.unwrap();
        assert_eq!(slugs(true).await, (vec![], 0));
    }

    /// Done is said of the text that was read. One written again since is
    /// refused with those words, also when its Done stands from before; and so
    /// is a Done that names no text. Taking it back names none.
    #[tokio::test]
    async fn done_is_said_of_the_text_that_was_read() {
        let db = storage().await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(db.clone()).await;
        let mut id = 0;
        let mut written = Vec::new();
        for body in ["one", "two", "three"] {
            // Each at a time of its own: the time is what tells them apart.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            id = db.upsert_session_document("s-a", "todo", body, None).await.unwrap();
            db.set_session_document_kind("s-a", "todo", Some(DOC_KIND_USER_ACTION)).await.unwrap();
            written.push(db.user_action_body(id).await.unwrap().unwrap().0);
        }
        let [one, two, three] = [&written[0], &written[1], &written[2]].map(|at| Some(at.as_str()));
        let refused = async |read: Option<&str>| {
            let why = bridge.set_user_action_done(id, true, read).await.expect_err("refused").to_string();
            assert!(why.contains("written again since you read it"), "{why}");
        };
        let done = async || db.user_action_is_done("s-a", "todo").await.unwrap();
        for read in [one, two, None] {
            refused(read).await;
            assert!(!done().await);
        }
        bridge.set_user_action_done(id, true, three).await.unwrap();
        assert!(done().await);
        // Its Done stands while the text changes, and is of the text before.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        db.upsert_session_document("s-a", "todo", "four", None).await.unwrap();
        assert!(done().await);
        refused(three).await;
        let four = db.user_action_body(id).await.unwrap().unwrap().0;
        bridge.set_user_action_done(id, true, Some(&four)).await.unwrap();
        bridge.set_user_action_done(id, false, None).await.unwrap();
        assert!(!done().await);
    }

    #[tokio::test]
    async fn action_items_page_in_twenties() {
        let db = storage().await;
        for n in 0..25 {
            let slug = format!("item-{n}");
            db.upsert_session_document("s-a", &slug, "x", None).await.unwrap();
            db.set_session_document_kind("s-a", &slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
        }
        let at = |slug: &'static str, at: &'static str| {
            sqlx::query("UPDATE session_documents SET updated_at = ? WHERE slug LIKE ?").bind(at).bind(slug).execute(db.pool())
        };
        // The list is in the order of the time it shows: one written long ago
        // and rewritten since is the newest; the rest share one instant.
        at("item-%", "2026-01-01T00:00:00.000Z").await.unwrap();
        at("item-3", "2026-01-02T00:00:00.000Z").await.unwrap();
        let first = action_items_page(&db, None, Some(false)).await.unwrap();
        assert_eq!((first.items.len(), first.open_count), (20, 25), "the count is of every page");
        assert_eq!([&first.items[0].slug, &first.items[1].slug], ["item-3", "item-24"]);
        let second = action_items_page(&db, first.next.clone(), Some(false)).await.unwrap();
        assert_eq!(second.next, None);
        let mut all: Vec<_> = first.items.iter().chain(&second.items).map(|i| i.id).collect();
        all.sort();
        all.dedup();
        assert_eq!((second.items.len(), all.len()), (5, 25), "none twice, none missed");
        // A station's read takes them all at once.
        let whole = action_items(&db, None, Some(false), Some(9_999)).await.unwrap();
        assert_eq!((whole.items.len(), whole.next), (25, None));
        assert_eq!(action_items(&db, None, Some(false), Some(0)).await.unwrap().items.len(), 1);
    }

    #[tokio::test]
    async fn a_body_is_read_whole_and_only_of_a_for_you_document_of_an_open_session() {
        let db = storage().await;
        let long = format!("first\n{}end", "é line\n".repeat(2_000));
        let id = db.upsert_session_document("s-a", "rule-block", &long, None).await.unwrap();
        assert_eq!(db.user_action_body(id).await.unwrap(), None, "an ordinary document");
        db.set_session_document_kind("s-a", "rule-block", Some(DOC_KIND_USER_ACTION)).await.unwrap();
        let (at, body) = db.user_action_body(id).await.unwrap().unwrap();
        let listed = action_items_page(&db, None, None).await.unwrap();
        assert_eq!((listed.items[0].first_line.as_str(), &listed.items[0].updated_at), ("first", &at));
        assert_eq!(body, long);
        db.close_session("s-a", false).await.unwrap();
        assert_eq!(db.user_action_body(id).await.unwrap(), None);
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
    async fn control_events_open_at_the_newest_and_withhold_condition_rows() {
        let db = storage().await;
        let first = db.insert_control_event(&ev("s-a", "activity")).await.unwrap();
        let condition = format!("{CONDITION_EVENT_PREFIX}r1");
        db.insert_control_event(&ev(&condition, "condition_met")).await.unwrap();
        let third = db.insert_control_event(&ev("s-b", "halt")).await.unwrap();
        let ids = |p: &ControlEventsPageView| p.events.iter().map(|e| e.id).collect::<Vec<_>>();
        let page = control_events(&db, None, None, Some(2)).await.unwrap();
        assert_eq!((ids(&page), page.withheld), (vec![third], 1));
        // The page's oldest row was withheld; the cursor still names it.
        let next = control_events(&db, None, page.next_before_id, Some(2)).await.unwrap();
        assert_eq!((ids(&next), next.next_before_id), (vec![first], None));
        // Exactly one page of rows: nothing older is offered.
        assert_eq!(control_events(&db, None, None, Some(3)).await.unwrap().next_before_id, None);
        // A page that shows nothing still leads to the older ones.
        let hidden = control_events(&db, None, Some(third), Some(1)).await.unwrap();
        assert!(hidden.events.is_empty());
        assert_eq!(ids(&control_events(&db, None, hidden.next_before_id, None).await.unwrap()), vec![first]);
    }

    #[tokio::test]
    async fn a_halt_row_says_that_the_ring_stopped_by_itself() {
        let db = storage().await;
        let ring = crate::core::sequencer::ALL_PASS_HALT;
        for (kind, by) in [("halt_declared", "system"), ("halt_declared", "hands"), ("message", "system")] {
            let row = NewControlEvent { agent: Some(by.into()), detail: Some(ring.into()), ..ev("s-a", kind) };
            db.insert_control_event(&row).await.unwrap();
        }
        let page = control_events(&db, None, None, None).await.unwrap();
        // Newest first: only the ring's own halt.
        assert_eq!(page.events.iter().map(|e| e.at_rest).collect::<Vec<_>>(), vec![false, false, true]);
    }

    #[tokio::test]
    async fn control_events_stop_at_the_span_and_say_what_was_swept() {
        let db = storage().await;
        for kind in ["activity", "halt", "activity"] {
            db.insert_control_event(&ev("s-a", kind)).await.unwrap();
        }
        let since = |at: &str| control_events(&db, Some(at.to_string()), None, None);
        let all = since("2001-01-01T00:00:00Z").await.unwrap();
        assert_eq!((all.events.len(), all.truncated), (3, false));
        assert!(since("2999-01-01T00:00:00Z").await.unwrap().events.is_empty());
        assert!(since("yesterday").await.is_err());
        db.purge_control_events("2000-01-01T00:00:00.000Z", 1).await.unwrap();
        assert!(control_events(&db, None, None, None).await.unwrap().truncated);
        assert!(!since("2999-01-01T00:00:00Z").await.unwrap().truncated);
    }
}
