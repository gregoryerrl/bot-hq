//! `app_control halt`: one halt's own words, whole. A standing halt is read
//! from the session's slot; a released one from the journal, whose
//! `halt_declared` row keeps them ([`halt_detail`]). A pure read.
use super::*;
use crate::storage::{ControlEvent, HaltSnapshot, EVENT_DETAIL_BYTES};
use serde_json::{json, Value};

/// The most of a halt's reason the journal keeps, and a reply shows at once.
pub(super) const HALT_TEXT_BYTES: usize = 16 * 1024;
/// A page of the read.
const PAGE_BYTES: usize = 5000;

/// A halt's reason as the journal keeps it: redacted, whole up to
/// [`HALT_TEXT_BYTES`]; one cut there says so itself.
pub(super) fn halt_detail(reason: &str) -> String {
    let text = crate::policy::secret_scan::redact(reason);
    if text.len() <= HALT_TEXT_BYTES {
        return text.into_owned();
    }
    let said = format!("… [bot-hq keeps {HALT_TEXT_BYTES} bytes of a released halt; this one had {}]", text.len());
    format!("{}{said}", &text[..crate::text::floor_char_boundary(&text, HALT_TEXT_BYTES - said.len())])
}

/// Whether a halt's journal row may have been cut by a build before the
/// journal kept the whole reason: that one kept 200 bytes, to a character.
fn may_be_cut(detail: &str) -> bool {
    (EVENT_DETAIL_BYTES - 3..=EVENT_DETAIL_BYTES).contains(&detail.len())
}

/// `text` as it fits `bytes`, line breaks kept; `…` when cut.
pub(super) fn cut_to(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_string();
    }
    format!("{}…", &text[..crate::text::floor_char_boundary(text, bytes.saturating_sub('…'.len_utf8()))])
}

impl SignalingBridge {
    /// A standing halt without its reason: who, since when, its wake, and the
    /// watch it waits for.
    pub(super) async fn standing_halt(&self, storage: &Storage, session_id: &str, halt: &HaltSnapshot) -> Result<Value> {
        let mut shown = json!({"by": halt.by, "at": halt.at});
        if let Some(wake) = &halt.wake_at {
            shown["wakes_at"] = json!(wake);
        }
        if let (Some(id), Some((held, watch))) = (&halt.halt_id, storage.session_halt_hold(session_id).await?) {
            if *id == held {
                // As admission reads it: a holder gone or no longer waking
                // holds nothing.
                if let Some(watch) = storage.control_watch_by_id(watch).await?.filter(|w| w.wake) {
                    shown["held_for"] = json!(watch.request_id);
                }
            }
        }
        Ok(shown)
    }

    /// `session {brief: true}`: `runtime` is the full read's, with how a
    /// Pause stands.
    pub(super) async fn session_brief(&self, storage: &Storage, session: &crate::storage::Session, runtime: Option<Value>) -> Result<Value> {
        let halt = storage.session_halt_snapshot(&session.id).await?;
        let held_by = halt.as_ref().and_then(|h| crate::storage::held_by(&h.by)).map(|(session, slug)| json!({"session": session, "slug": slug}));
        let halt = match halt {
            None => Value::Null,
            Some(halt) => {
                let mut shown = self.standing_halt(storage, &session.id, &halt).await?;
                let reason = crate::policy::secret_scan::redact(&halt.reason);
                shown["halt_id"] = json!(halt.halt_id);
                shown["reason"] = json!(cut_to(&reason, HALT_TEXT_BYTES));
                if reason.len() > HALT_TEXT_BYTES {
                    shown["reason_bytes"] = json!(reason.len());
                }
                shown
            }
        };
        let open_cards: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_tray WHERE session_id = ? AND status = 'pending'")
            .bind(&session.id)
            .fetch_one(storage.pool())
            .await?;
        let mut read = json!({
            "session_id": session.id, "title": session.title, "state": state_of(session), "runtime": runtime,
            "halt": halt, "held_by": held_by, "phase": storage.persisted_ipav_phase(&session.id).await?, "open_cards": open_cards,
        });
        if let Some(project) = &session.driver_of { read["driver_of"] = json!(project); }
        Ok(read)
    }

    /// The `halt` read: the halt `halt_id`, or the session's newest.
    pub(crate) async fn control_halt(&self, storage: &Storage, session_id: &str, halt_id: Option<&str>, offset_bytes: usize) -> Result<Value> {
        anyhow::ensure!(storage.get_session(session_id).await?.is_some(), "session does not exist");
        let standing = storage.session_halt_snapshot(session_id).await?;
        let asked = |id: Option<&str>| halt_id.is_none() || halt_id == id;
        let (mut shown, text) = match standing.filter(|h| asked(h.halt_id.as_deref())) {
            Some(halt) => {
                let mut shown = self.standing_halt(storage, session_id, &halt).await?;
                shown["halt_id"] = json!(halt.halt_id);
                shown["stands"] = json!(true);
                (shown, crate::policy::secret_scan::redact(&halt.reason).into_owned())
            }
            None => {
                let Some(row) = storage.halt_event(session_id, halt_id, i64::MAX).await? else {
                    match halt_id {
                        Some(id) => anyhow::bail!(
                            "no halt {id} of {session_id} stands or is journaled: a halt is journaled just after its declaration, and kept for {} days",
                            crate::storage::CONTROL_EVENT_RETENTION_DAYS
                        ),
                        None => anyhow::bail!("no halt stands in {session_id} and none is journaled"),
                    }
                };
                let text = row.detail.clone().unwrap_or_default();
                let mut shown = released_halt(&row);
                shown["stands"] = json!(false);
                if may_be_cut(&text) {
                    shown["may_be_cut"] = json!("an earlier build kept 200 bytes of a halt; the session's history may hold the rest");
                }
                (shown, text)
            }
        };
        // Before it is cut: a page that ends inside an address shows a half of
        // it that no mask knows, and the next page shows the other.
        let text = super::account_mask::without_addresses(storage, text).await?;
        anyhow::ensure!(
            offset_bytes <= text.len() && text.is_char_boundary(offset_bytes),
            "offset_bytes must be a UTF-8 boundary in this halt's text"
        );
        let end = crate::text::floor_char_boundary(&text, offset_bytes.saturating_add(PAGE_BYTES).min(text.len()));
        shown["session_id"] = json!(session_id);
        shown["total_bytes"] = json!(text.len());
        shown["offset_bytes"] = json!(offset_bytes);
        shown["body"] = json!(&text[offset_bytes..end]);
        shown["next_offset_bytes"] = json!((end < text.len()).then_some(end));
        Ok(shown)
    }
}

/// `session {brief: true}`: where the session stands, without its roster.
pub(super) fn state_of(session: &crate::storage::Session) -> &'static str {
    match (session.closed_at.is_some(), session.archived != 0) {
        (_, true) => "archived",
        (true, false) => "closed",
        (false, false) => "open",
    }
}

/// A released halt from its journal row, without its reason. `at` is when it
/// was journaled, just after its declaration.
pub(super) fn released_halt(row: &ControlEvent) -> Value {
    json!({"halt_id": row.ref_id, "by": row.agent, "at": row.at, "event_id": row.id})
}

#[cfg(test)]
mod tests {
    use super::super::control_conditions::tests::{rig, Rig};
    use super::*;
    use crate::signaling::bridge::application_control::AppControlRequest;
    use crate::storage::NewControlEvent;

    async fn control(r: &Rig, request: Value) -> Result<Value> {
        let request: AppControlRequest = serde_json::from_value(request).unwrap();
        r.bridge.app_control("c", "hands", request, r.proof.as_ref()).await.map(|reply| reply["result"].clone())
    }

    /// `hands` of `t` declares a halt, journaled as the bridge says it.
    async fn halt(r: &Rig, reason: &str) -> String {
        let id = r.storage.declare_session_halt_stamped("t", "hands", reason).await.unwrap().unwrap();
        let said = SignalingEvent::AwaitingUser { session_id: "t".into(), agent: "hands".into(), reason: reason.into(), halt_id: Some(id.clone()) };
        r.bridge.control_event_journal_for_tests().record(&said).await;
        id
    }

    /// Every page of the halt `id`, or of the newest.
    async fn whole(r: &Rig, id: Option<&str>) -> (Value, String) {
        let (mut text, mut first, mut offset) = (String::new(), None, json!(0));
        while !offset.is_null() {
            let page = control(r, json!({"action": "halt", "session_id": "t", "halt_id": id, "offset_bytes": offset})).await.unwrap();
            assert!(page["body"].as_str().unwrap().len() <= PAGE_BYTES);
            text += page["body"].as_str().unwrap();
            offset = page["next_offset_bytes"].clone();
            first.get_or_insert(page);
        }
        (first.unwrap(), text)
    }

    fn long(say: &str, bytes: usize) -> String {
        let mut text = format!("{say}\n\"é\" — ");
        while text.len() < bytes {
            text += "the head, the gates, the limits;\n";
        }
        text + "the last word"
    }

    #[tokio::test]
    async fn a_halts_words_are_read_whole_while_it_stands_and_after() {
        let r = rig().await;
        let ready = long("READY", 12_000);
        let first = halt(&r, &ready).await;
        for id in [None, Some(first.as_str())] {
            let (page, text) = whole(&r, id).await;
            assert_eq!(text, ready);
            assert_eq!((&page["stands"], &page["by"], &page["halt_id"], &page["total_bytes"]), (&json!(true), &json!("hands"), &json!(first), &json!(ready.len())));
        }
        // Released, and another declared: the first is still whole, by id.
        r.storage.clear_session_halt("t").await.unwrap();
        let (page, text) = whole(&r, None).await;
        assert_eq!((text, &page["stands"]), (ready.clone(), &json!(false)));
        let second = halt(&r, "next").await;
        assert_eq!(whole(&r, Some(&first)).await.1, ready);
        let (page, text) = whole(&r, None).await;
        assert_eq!((text.as_str(), &page["halt_id"]), ("next", &json!(second)));
        assert!(page.get("may_be_cut").is_none());

        // A standing one is whole at any length; released, it says it was cut.
        let huge = long("READY", HALT_TEXT_BYTES * 2);
        let id = halt(&r, &huge).await;
        assert_eq!(whole(&r, None).await.1, huge);
        r.storage.clear_session_halt("t").await.unwrap();
        let (_, text) = whole(&r, Some(&id)).await;
        assert!(text.len() <= HALT_TEXT_BYTES && text.ends_with(&format!("this one had {}]", huge.len())), "{}", &text[text.len() - 90..]);

        // A row an earlier build cut.
        let old = NewControlEvent { session_id: "t".into(), kind: "halt_declared".into(), ref_id: Some("old".into()), detail: Some("x".repeat(199)), ..Default::default() };
        r.storage.insert_control_event(&old).await.unwrap();
        assert!(whole(&r, Some("old")).await.0["may_be_cut"].is_string());
        let refused = control(&r, json!({"action": "halt", "session_id": "t", "halt_id": "none"})).await.unwrap_err().to_string();
        assert!(refused.contains("journaled just after"), "{refused}");
        let refused = control(&r, json!({"action": "halt", "session_id": "t", "offset_bytes": 9_999})).await.unwrap_err().to_string();
        assert!(refused.contains("offset_bytes"), "{refused}");
    }

    /// Written again after a gap, a row keeps the whole reason too; a list of
    /// events shows its start, in `app_control` as in the window.
    #[tokio::test]
    async fn a_list_of_events_shows_a_halts_start_and_the_journal_keeps_it_whole() {
        let r = rig().await;
        let ready = long("READY", 9_000);
        r.storage.declare_session_halt("t", "hands", &ready).await.unwrap();
        r.bridge.control_event_journal_for_tests().gap(3).await;
        r.storage.clear_session_halt("t").await.unwrap();
        assert_eq!(whole(&r, None).await.1, ready);
        for n in 0..100 {
            let row = NewControlEvent { session_id: "t".into(), kind: "halt_declared".into(), ref_id: Some(format!("h{n}")), detail: Some(long("READY", 15_000)), ..Default::default() };
            r.storage.insert_control_event(&row).await.unwrap();
        }
        let page = control(&r, json!({"action": "events", "kinds": ["halt_declared"], "limit": 100})).await.unwrap();
        let shown = page["events"].as_array().unwrap();
        assert_eq!((shown.len(), page["markers"]["journal_gap"]["count"].as_u64().unwrap()), (100, 1), "the gap's own row is a marker and takes no place");
        assert!(shown.iter().all(|e| e["detail"].as_str().unwrap().len() <= EVENT_DETAIL_BYTES));
        assert_eq!(shown[0]["detail_bytes"], json!(ready.len()));
        let row = r.storage.halt_event("t", None, i64::MAX).await.unwrap().unwrap();
        assert!(crate::tauri_cmd::day::ControlEventView::from(row).detail.unwrap().len() <= EVENT_DETAIL_BYTES);
    }

    #[tokio::test]
    async fn a_brief_session_read_has_the_halt_whole_and_no_roster() {
        let r = rig().await;
        let brief = json!({"action": "session", "session_id": "t", "brief": true});
        let read = control(&r, brief.clone()).await.unwrap();
        assert_eq!((&read["halt"], &read["state"], &read["open_cards"], &read["runtime"]), (&Value::Null, &json!("open"), &json!(0), &Value::Null));
        let ready = long("READY", 6_000);
        let id = halt(&r, &ready).await;
        r.storage.insert_tray_entry("t", "q1", "hands", crate::storage::QuestionKind::Choice, "Which?", None, None, None).await.unwrap();
        let read = control(&r, brief).await.unwrap();
        assert_eq!((&read["halt"]["reason"], &read["halt"]["halt_id"], &read["open_cards"]), (&json!(ready), &json!(id), &json!(1)));
        assert!(read.get("participants").is_none() && read["held_by"].is_null(), "{read}");
        let full = control(&r, json!({"action": "session", "session_id": "t"})).await.unwrap();
        assert_eq!(full["participants"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn overdue_gates_are_diagnosed_without_releasing_or_retrying_them() {
        let r = rig().await;
        for id in ["owned", "lost", "done", "refused", "scheduled", "automatic"] {
            r.storage.insert_tray_entry("t", id, "hands", crate::storage::QuestionKind::Approval,
                "approval", Some(&["Approve".into(), "Reject".into()]), None, Some("private command")).await.unwrap();
            r.storage.answer_tray_entry(id, "Approve").await.unwrap();
        }
        sqlx::query("UPDATE session_tray SET run_started_at = '2000-01-01T00:00:00Z', run_timeout_secs = 30 \
                     WHERE session_id = 't' AND choice_id <> 'scheduled'").execute(r.storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_tray SET status = 'auto_running', approval_required = 0 WHERE choice_id = 'automatic'")
            .execute(r.storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_tray SET ran_ms = 2, exit_code = 0 WHERE choice_id = 'done'").execute(r.storage.pool()).await.unwrap();
        r.storage.set_tray_run_interrupted("refused", "interrupted").await.unwrap();
        let guard = r.bridge.note_gate_running("t", "owned", std::time::Duration::from_secs(30));
        let key = ("t".to_string(), "owned".to_string());
        let status = |id: &'static str| r.bridge.gate_status_for(id, Some("t"));
        assert!(!status("owned").await.unwrap().contains("OVERDUE"), "the live clock wins");
        r.bridge.running_gates.lock().unwrap().get_mut(&key).unwrap().started -= std::time::Duration::from_secs(31);
        let before = r.storage.get_tray_entry("lost").await.unwrap().unwrap();
        for id in ["lost", "owned", "automatic"] {
            let text = status(id).await.unwrap();
            assert!(text.contains("OVERDUE") && text.contains("30 s") && text.contains("Do not re-run"), "{text}");
            assert!(text.contains(if id == "owned" { "still holds" } else { "does not hold" }), "{text}");
        }
        for brief in [true, false] {
            let read = control(&r, json!({"action":"session", "session_id":"t", "brief":brief})).await.unwrap();
            let runs = read["overdue_gates"].as_array().unwrap();
            assert_eq!(runs.len(), 3);
            for id in ["owned", "lost", "automatic"] {
                let run = runs.iter().find(|g| g["choice_id"] == id).unwrap();
                assert_eq!(run["guard_held"], id == "owned");
                assert_eq!(run["limit_secs"], 30);
            }
            assert!(!read.to_string().contains("private command"));
        }
        assert!(r.bridge.is_gate_running("t", "owned"));
        drop(guard);
        assert!(status("owned").await.unwrap().contains("does not hold"));
        assert_eq!(json!(before), json!(r.storage.get_tray_entry("lost").await.unwrap().unwrap()));
        assert!(!status("done").await.unwrap().contains("OVERDUE"));
        assert!(!status("refused").await.unwrap().contains("OVERDUE"));
        assert!(!r.bridge.gate_status_for("lost", Some("c")).await.unwrap().contains("OVERDUE"));
        for id in ["ordinary", "hook", "third"] {
            r.storage.insert_tray_entry("t", id, "hands", crate::storage::QuestionKind::Approval,
                if id == "hook" { "Allow `git push`?" } else { "approval" },
                Some(&["Approve".into(), "Reject".into()]), None, Some("git push origin a:b")).await.unwrap();
            r.storage.answer_tray_entry(id, "Approve").await.unwrap();
            sqlx::query("UPDATE session_tray SET run_started_at = '2000-01-01T00:00:00Z' WHERE choice_id = ?")
                .bind(id).execute(r.storage.pool()).await.unwrap();
        }
        let read = control(&r, json!({"action":"session", "session_id":"t", "brief":true})).await.unwrap();
        assert_eq!(read["overdue_more"], 1);
        assert_eq!(read["overdue_gates"].as_array().unwrap().len(), 5);
        assert_eq!(read["overdue_gates"][1]["limit_secs"], 600);
        assert_eq!(read["overdue_gates"][2]["limit_secs"], crate::policy::tool_gate::DEFAULT_TIMEOUT.as_secs());
    }

    /// A halt's whole text is redacted in each read of it, standing and
    /// released.
    #[tokio::test]
    async fn no_read_of_a_halt_carries_an_assigned_secret() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED, CANARY_VALUE};
        let r = rig().await;
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "all", None, None, true).await.unwrap();
        let reason = format!("{} {CANARY_ASSIGNMENT}", long("READY", 1_000));
        let reads = [
            json!({"action": "halt", "session_id": "t"}),
            json!({"action": "since", "session_id": "t", "since_id": 0}),
            json!({"action": "inbox"}),
            json!({"action": "session", "session_id": "t", "brief": true}),
        ];
        let clean = |read: &Value| read.to_string().contains(CANARY_REDACTED) && !read.to_string().contains(CANARY_VALUE);
        halt(&r, &reason).await;
        for request in &reads {
            let read = control(&r, request.clone()).await.unwrap();
            assert!(clean(&read), "standing, {request}: {read}");
        }
        r.storage.clear_session_halt("t").await.unwrap();
        for request in &reads[..3] {
            let read = control(&r, request.clone()).await.unwrap();
            assert!(clean(&read), "released, {request}: {read}");
        }
    }

    /// An address on a page's edge is in neither page, wherever the edge falls
    /// in it: before, inside or behind its name, by the page's length or by the
    /// caller's own offset.
    #[tokio::test]
    async fn an_address_on_a_pages_edge_is_in_no_page() {
        let r = rig().await;
        let address = "first.last@example.com";
        let roster = r.storage.participants_for_session("t").await.unwrap();
        r.storage.set_account_at_spawn(roster[0].id, "/accounts/two", Some(address), None).await.unwrap();
        for before in [PAGE_BYTES - address.len() - 1, PAGE_BYTES - 11, PAGE_BYTES - 10, PAGE_BYTES - 5, PAGE_BYTES - 1] {
            let reason = format!("{} {address} is signed in", "w".repeat(before - 1));
            let id = halt(&r, &reason).await;
            let (_, text) = whole(&r, Some(&id)).await;
            assert_eq!(text, reason.replace(address, "[address]"), "{before}");
        }
        let id = halt(&r, &format!("As {address} .")).await;
        for (offset, shown) in [(0, "As [address] ."), (3, "[address] ."), (4, "address] .")] {
            let page = control(&r, json!({"action": "halt", "session_id": "t", "halt_id": id, "offset_bytes": offset})).await.unwrap();
            assert_eq!((page["body"].as_str(), &page["total_bytes"]), (Some(shown), &json!(14)));
        }
    }

    /// The same for the pages of a document and of a card, whose own hash stays
    /// that of the card as it is.
    #[tokio::test]
    async fn an_address_on_an_edge_is_in_no_page_of_a_document_or_a_card() {
        let r = rig().await;
        let address = "first.last@example.com";
        let roster = r.storage.participants_for_session("t").await.unwrap();
        r.storage.set_account_at_spawn(roster[0].id, "/accounts/two", Some(address), None).await.unwrap();
        for before in (PAGE_BYTES - 400..PAGE_BYTES).step_by(address.len() / 2) {
            let text = format!("{} {address} is signed in", "w".repeat(before - 1));
            r.storage.upsert_session_document("t", "notes", &text, None).await.unwrap();
            let card = format!("q{before}");
            r.storage.insert_tray_entry("t", &card, "hands", crate::storage::QuestionKind::Choice, &text, None, None, None).await.unwrap();
            for request in [json!({"action": "document", "session_id": "t", "slug": "notes"}), json!({"action": "choice", "choice_id": card})] {
                let (mut said, mut offset) = (String::new(), json!(0));
                while !offset.is_null() {
                    let mut request = request.clone();
                    request["offset_bytes"] = offset;
                    let page = control(&r, request).await.unwrap();
                    let body = page["body"].as_str().unwrap();
                    assert!(body.len() <= PAGE_BYTES && !body.contains("first") && !body.contains("example"), "{before}: {}", &body[body.len().saturating_sub(40)..]);
                    said += body;
                    offset = page["next_offset_bytes"].clone();
                }
                assert!(said.contains("w [address] is signed in"), "{before}");
            }
        }
    }

    /// A card is read as the text of a JSON value, where a line break is two
    /// letters, and its options are such a text inside it. The pages make that
    /// text whole again, also where another's address stands behind a line break
    /// whose `n` would make it one of ours.
    #[tokio::test]
    async fn an_address_at_a_lines_start_is_in_no_card_that_is_read() {
        let r = rig().await;
        let address = "name@example.com";
        let roster = r.storage.participants_for_session("t").await.unwrap();
        r.storage.set_account_at_spawn(roster[0].id, "/accounts/two", Some(address), None).await.unwrap();
        for long in [0, PAGE_BYTES] {
            let lines = |address: &str| format!("Signed in:\n{address}\t{address}\r\n{address}\name@example.com{}", " w".repeat(long / 2));
            let (card, text) = (format!("q{long}"), lines(address));
            r.storage.insert_tray_entry("t", &card, "hands", crate::storage::QuestionKind::Choice, &text, Some(&[text.clone()]), None, None).await.unwrap();
            let row = serde_json::to_string(&r.storage.get_tray_entry(&card).await.unwrap().unwrap()).unwrap();
            let (mut said, mut offset) = (String::new(), json!(0));
            while !offset.is_null() {
                let page = control(&r, json!({"action": "choice", "choice_id": card, "offset_bytes": offset})).await.unwrap();
                // The hash is the card's own, which an answer must name.
                use sha2::Digest;
                assert_eq!(page["sha256"], format!("{:x}", sha2::Sha256::digest(row.as_bytes())));
                said += page["body"].as_str().unwrap();
                offset = page["next_offset_bytes"].clone();
            }
            let shown: Value = serde_json::from_str(&said).unwrap();
            assert_eq!(shown["prompt"], lines("[address]"));
            assert_eq!(shown["options_json"], serde_json::to_string(&[lines("[address]")]).unwrap());
        }
    }

    /// A history's body is masked whole and cut then: not half an address at a
    /// page's edge, and none behind a line break of a stored JSON text, whose
    /// `n` reads as the first letter of a name.
    #[tokio::test]
    async fn the_pages_of_a_history_are_cut_from_the_masked_text() {
        let r = rig().await;
        let address = "name@example.com";
        let roster = r.storage.participants_for_session("t").await.unwrap();
        r.storage.set_account_at_spawn(roster[0].id, "/accounts/two", Some(address), None).await.unwrap();
        let edge = |at: usize| format!("{} {address} {}", "w".repeat(at - 8), "v".repeat(9_000));
        let json = |address: &str| json!({"output": format!("Signed in:\n{address}"), "rest": "v\n".repeat(20_000)}).to_string();
        for (stored, masked) in [
            (edge(4_096), edge(4_096).replace(address, "[address]")),
            (edge(32_000), edge(32_000).replace(address, "[address]")),
            (json(address), json("[address]")),
        ] {
            let id = r.storage.post_to_channel("t", "system", None, "system_notice", &stored, None).await.unwrap().message_id();
            let mut request = json!({"action": "history", "session_id": "t", "query": {"limit": 1}});
            let mut rebuilt = String::new();
            loop {
                let read = control(&r, request).await.unwrap();
                let record = &read["records"][0];
                assert_eq!((&record["id"], &record["total_bytes"]), (&json!(id), &json!(masked.len())));
                rebuilt.push_str(record["body"].as_str().unwrap());
                let Some(next) = record["next_offset_bytes"].as_u64() else { break };
                request = json!({"action": "history", "session_id": "t", "query": {"record_id": id, "offset_bytes": next}});
            }
            assert!(rebuilt == masked, "{} and {} bytes", rebuilt.len(), masked.len());
        }
    }

    /// Whatever quotes a recorded address, no reply and no wake row has it.
    #[tokio::test]
    async fn no_reply_and_no_wake_row_carries_an_accounts_address() {
        let r = rig().await;
        let address = "first.last@example.com";
        let roster = r.storage.participants_for_session("t").await.unwrap();
        r.storage.set_account_at_spawn(roster[0].id, "/accounts/two", Some(address), None).await.unwrap();
        let said = format!("signed in as {address}; you@example.com is not recorded");
        sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES ('t', 'system', 'system_notice', ?, 'user', ?)")
            .bind(&said)
            .bind(crate::storage::now_utc())
            .execute(r.storage.pool())
            .await
            .unwrap();
        r.storage.upsert_session_document("t", "notes", &format!("{}{said}", "x".repeat(4_975)), None).await.unwrap();
        r.storage.insert_tray_entry("t", "q1", "hands", crate::storage::QuestionKind::Choice, &said, None, None, None).await.unwrap();
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "all", None, None, true).await.unwrap();
        // The caller's own halt, which the wake row quotes, has one too.
        r.storage.declare_session_halt("c", "hands", &said).await.unwrap();
        // One in the middle, and one across each length a halt is cut at.
        let mut reason = format!("READY {said}");
        for cut in [EVENT_DETAIL_BYTES, 600] {
            reason += &format!(" {} {address}", "w".repeat(cut - 13 - reason.len()));
        }
        halt(&r, &reason).await;
        for request in [
            json!({"action": "session", "session_id": "t"}),
            json!({"action": "session", "session_id": "t", "brief": true}),
            json!({"action": "halt", "session_id": "t"}),
            json!({"action": "history", "session_id": "t"}),
            json!({"action": "document", "session_id": "t", "slug": "notes"}),
            json!({"action": "document", "session_id": "t", "slug": "notes", "offset_bytes": 5_000}),
            json!({"action": "tray", "session_id": "t"}),
            json!({"action": "choice", "choice_id": "q1"}),
            json!({"action": "events"}),
            json!({"action": "since", "session_id": "t", "since_id": 0}),
            json!({"action": "inbox"}),
            json!({"action": "machine_state", "brief": true}),
        ] {
            let read = control(&r, request.clone()).await.unwrap().to_string();
            assert!(!read.contains("first.last@") && !read.contains("last@example"), "{request}: {read}");
            assert!(!read.contains("account_email_at_spawn"), "{request}");
        }
        let read = control(&r, json!({"action": "halt", "session_id": "t"})).await.unwrap();
        assert!(read["body"].as_str().unwrap().contains("you@example.com"), "another's address stays: {read}");
        let refused = control(&r, json!({"action": "session", "session_id": address})).await.unwrap_err().to_string();
        assert!(!refused.contains(address), "{refused}");

        let woke: String = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 'c' AND content LIKE '%woke hands%'").fetch_one(r.storage.pool()).await.unwrap();
        assert!(woke.contains("READY signed in as [address]") && !woke.contains("first.last@"), "{woke}");
    }
}
