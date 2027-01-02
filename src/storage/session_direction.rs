//! Who directs a session: whose instruction in it is the newest. The ONE
//! derivation behind a controller's hold (`bridge::control_hold`), and the
//! owner a held halt names.
//!
//! An instruction is one of: the user's recorded words
//! (`session_user_words`), a controller's `app_control send`, an answer to a
//! card (the user's, or the controller's its actor record names), and the
//! session's creation by a controller. A watch's notice and a peer relay are
//! no instruction, though both are kept in `delegated_messages`.
//!
//! The window reads whose move a halt is by the same instructions without the
//! user's answers to cards ([`Storage::session_led_by`]).

use super::*;

/// Whose instruction is the newest in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectedBy {
    User,
    /// A controller of this session.
    Controller(String),
    /// A controller's answer whose actor record cannot be read.
    Unknown,
    /// No instruction is on record.
    Nobody,
}

/// An open session and the controller it stands under
/// ([`Storage::session_drivers_open`]).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DrivenSession {
    pub session_id: String,
    /// The controller's session.
    pub driver: String,
    /// The start of the last message that controller sent it, as stored: under
    /// the host's line that names the sender, and with its secrets masked. No
    /// watch's notice and no relay.
    message: Option<String>,
    pub said_at: Option<String>,
}

impl DrivenSession {
    /// The message's first line, cut at 200 bytes on a character boundary.
    pub fn said(&self) -> Option<&str> {
        let (_, text) = self.message.as_deref()?.split_once('\n')?;
        let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
        Some(&line[..crate::text::floor_char_boundary(line, 200)])
    }
}

/// `sessions.halt_declared_by` of a halt a controller holds a session with:
/// `controller:<session>/<slug>`. No participant's slug has a colon.
const HOLD_OWNER_PREFIX: &str = "controller:";

pub fn hold_owner(session: &str, slug: &str) -> String {
    format!("{HOLD_OWNER_PREFIX}{session}/{slug}")
}

/// The `(session, slug)` of the controller holding a session, when the halt's
/// declarer is one; `None` for any other halt.
pub fn held_by(declared_by: &str) -> Option<(&str, &str)> {
    declared_by.strip_prefix(HOLD_OWNER_PREFIX)?.rsplit_once('/')
}

/// The detail of a journaled answer (`decision_resolved`): the pick on one
/// line, and under it who held the session when it was answered. The pick can
/// be text someone typed, so it never brings a line of its own.
pub fn answer_detail(picked: &str, halted_by: Option<&str>) -> String {
    let picked = picked.split('\n').collect::<Vec<_>>().join(" ");
    match halted_by.filter(|by| held_by(by).is_some()) {
        Some(holder) => format!("{picked}\n(held by {holder})"),
        None => picked,
    }
}

/// [`answer_detail`]'s two parts: the pick, and the holder's `(session, slug)`.
pub fn answer_parts(detail: &str) -> (&str, Option<(&str, &str)>) {
    let split = || {
        let (picked, held) = detail.rsplit_once('\n')?;
        Some((picked, held_by(held.strip_prefix("(held by ")?.strip_suffix(')')?)?))
    };
    split().map_or((detail, None), |(picked, holder)| (picked, Some(holder)))
}

impl Storage {
    pub(crate) async fn session_is_open_on(conn: &mut sqlx::SqliteConnection, session_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ? AND closed_at IS NULL AND archived = 0)")
            .bind(session_id)
            .fetch_one(&mut *conn)
            .await?)
    }

    /// By the snapshot rule of [`Self::controller_participants_open`].
    pub(crate) async fn session_holds_controller_on(conn: &mut sqlx::SqliteConnection, session_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM {} AND p.session_id = ?)", super::application_control::CONTROLLER_PARTICIPANTS))
            .bind(session_id)
            .fetch_one(&mut *conn)
            .await?)
    }

    pub async fn session_directed_by_on(conn: &mut sqlx::SqliteConnection, session_id: &str) -> Result<DirectedBy> {
        const WORDS: &str = "SELECT created_at AS at, 'user' AS who, NULL AS session FROM session_user_words WHERE session_id = ?1 \
             UNION ALL \
             SELECT answered_at, 'user', NULL FROM session_tray \
                 WHERE session_id = ?1 AND status = 'answered' AND answered_at IS NOT NULL AND decision_actor_json IS NULL";
        Self::newest_instruction(conn, session_id, WORDS).await
    }

    /// Whose move a plain halt of the session is, for the window:
    /// [`Self::session_directed_by_on`] without the user's answers to cards. An
    /// answer gives a session what it asked for; only the words the user typed
    /// take it from its Driver. A hold is never admitted by this.
    pub async fn session_led_by(&self, session_id: &str) -> Result<DirectedBy> {
        let typed = format!(
            "SELECT created_at AS at, 'user' AS who, NULL AS session FROM session_user_words WHERE session_id = ?1 AND NOT {}",
            super::user_words::IS_CARD_ANSWER,
        );
        Self::newest_instruction(&mut *self.pool.acquire().await?, session_id, &typed).await
    }

    /// The channel row of the newest message that the user typed into the
    /// session or a controller sent it; no answer to a card, no watch's notice,
    /// no relay.
    pub async fn newest_message_from_outside(&self, session_id: &str) -> Result<Option<i64>> {
        sqlx::query_scalar(&format!(
            "SELECT MAX(message_id) FROM ( \
                 SELECT message_id FROM session_user_words WHERE session_id = ?1 AND NOT {} \
                 UNION ALL \
                 SELECT message_id FROM delegated_messages \
                     WHERE target_session = ?1 AND instr(request_id, ':') = 0)",
            super::user_words::IS_CARD_ANSWER,
        ))
        .bind(session_id)
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("reading the newest message into session {session_id}"))
    }

    /// The newest of the `users` rows (`at, who, session`) and the controllers'
    /// instructions. Of two with one time stamp the user's counts.
    async fn newest_instruction(conn: &mut sqlx::SqliteConnection, session_id: &str, users: &str) -> Result<DirectedBy> {
        let newest: Option<(String, Option<String>)> = sqlx::query_as(
            &format!(
                "SELECT who, session FROM ( \
                     {users} \
                     UNION ALL \
                     SELECT at, 'controller', session FROM ({}) \
                 ) ORDER BY at DESC, who DESC LIMIT 1",
                controller_instructions("= ?1"),
            ),
        )
        .bind(session_id)
        .fetch_optional(&mut *conn)
        .await
        .with_context(|| format!("reading who directs session {session_id}"))?;
        Ok(match newest {
            None => DirectedBy::Nobody,
            Some((who, _)) if who == "user" => DirectedBy::User,
            Some((_, Some(session))) => DirectedBy::Controller(session),
            Some((_, None)) => DirectedBy::Unknown,
        })
    }

    /// Every open session with the last controller that instructed it, whose
    /// station it stands under in Relay's radio, and the last message that
    /// controller wrote into it. The user's own words and answers change nothing here
    /// (the words do in [`Self::session_led_by`], which says whose move it
    /// is). A session is left out when that controller's session is closed or
    /// holds control no more, when none ever instructed it, and when it holds
    /// control itself.
    pub async fn session_drivers_open(&self) -> Result<Vec<DrivenSession>> {
        Self::session_drivers_open_on(&mut *self.pool.acquire().await?).await
    }

    /// Find candidates by controller instruction, then apply the hold
    /// predicate (including the user's words and card answers) before
    /// reading any halt. All checks see the same database snapshot.
    pub(crate) async fn directed_at_compaction(&self, driver: &str) -> Result<Vec<(String, Option<String>, Option<String>, Option<String>)>> {
        let mut tx = self.pool.begin().await?;
        let candidates: Vec<String> = sqlx::query_scalar(&format!(
            "WITH led AS (SELECT id FROM sessions WHERE closed_at IS NULL AND archived = 0 \
                 AND id NOT IN (SELECT p.session_id FROM {})) \
             SELECT DISTINCT target FROM ({}) WHERE session = ? ORDER BY target",
            super::application_control::CONTROLLER_PARTICIPANTS,
            controller_instructions("IN (SELECT id FROM led)"),
        )).bind(driver).fetch_all(&mut *tx).await?;
        let mut rows = Vec::new();
        for id in candidates {
            if !matches!(Self::session_directed_by_on(&mut tx, &id).await?, DirectedBy::Controller(owner) if owner == driver) {
                continue;
            }
            rows.push(sqlx::query_as(
                "SELECT s.id, p.paused_at, s.halt_declared_at, s.halt_reason \
                 FROM sessions s LEFT JOIN session_pauses p ON p.session_id = s.id WHERE s.id = ?"
            ).bind(id).fetch_one(&mut *tx).await?);
        }
        tx.commit().await?;
        Ok(rows)
    }

    /// The same on a caller's connection, inside its transaction.
    pub(crate) async fn session_drivers_open_on(conn: &mut sqlx::SqliteConnection) -> Result<Vec<DrivenSession>> {
        sqlx::query_as(&format!(
            "WITH controllers AS (SELECT DISTINCT p.session_id AS id FROM {}), \
                  led AS (SELECT id FROM sessions WHERE closed_at IS NULL AND archived = 0
                  AND id NOT IN (SELECT id FROM controllers)), \
                  latest AS (SELECT target, session, MAX(at) FROM ({}) WHERE session IS NOT NULL GROUP BY target) \
             SELECT l.target AS session_id, l.session AS driver, substr(m.content, 1, 4096) AS message, m.created_at AS said_at \
                 FROM latest l LEFT JOIN messages m ON m.id = ( \
                     SELECT MAX(d.message_id) FROM delegated_messages d \
                     WHERE d.target_session = l.target AND d.source_session = l.session AND instr(d.request_id, ':') = 0) \
                 WHERE l.session IN (SELECT id FROM controllers) ORDER BY l.target",
            super::application_control::CONTROLLER_PARTICIPANTS,
            controller_instructions("IN (SELECT id FROM led)"),
        ))
        .fetch_all(&mut *conn)
        .await
        .context("reading which controller last instructed each open session")
    }

    /// Closed workers keep their last Driver for historical watch events.
    /// Seed the ranking from targets these Drivers actually instructed, then
    /// compare every instruction to those targets so a takeover still wins.
    pub(crate) async fn session_drivers_for_watch(
        &self, drivers: &[&str], targets: Option<&[&str]>,
    ) -> Result<Vec<(String, String)>> {
        sqlx::query_as(&watch_directions_sql())
            .bind(serde_json::to_string(drivers)?)
            .bind(targets.map(serde_json::to_string).transpose()?)
            .fetch_all(&self.pool)
            .await
            .context("reading open and closed sessions directed by the watched Drivers")
    }

    /// The last message of the controller an open session stands under
    /// ([`Self::session_drivers_open`]), whole, and when it was written: without
    /// the host's line that names the sender, its secrets masked as stored.
    pub async fn last_direction(&self, session_id: &str) -> Result<Option<(String, String)>> {
        let Some(stands) = self.session_drivers_open().await?.into_iter().find(|r| r.session_id == session_id) else {
            return Ok(None);
        };
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT content, created_at FROM messages WHERE id = (SELECT MAX(message_id) FROM delegated_messages \
             WHERE target_session = ? AND source_session = ? AND instr(request_id, ':') = 0)",
        )
        .bind(session_id)
        .bind(&stands.driver)
        .fetch_optional(&self.pool)
        .await
        .context("reading a controller's last message to a session")?;
        Ok(row.and_then(|(content, at)| Some((content.split_once('\n')?.1.trim().to_owned(), at))))
    }

    /// The finished calls of `operations` among the control audit's newest
    /// [`AUDIT_LOOKED_THROUGH`] rows, the newest first.
    pub async fn audited_directions(&self, operations: &[&str]) -> Result<Vec<AuditedDirection>> {
        let sql = format!(
            "SELECT source_session, source_session IN (SELECT p.session_id FROM {}) AS controls, detail FROM application_control_audit \
             WHERE id > (SELECT MAX(id) FROM application_control_audit) - {AUDIT_LOOKED_THROUGH} \
             AND operation IN ({}) AND outcome = 'ok' AND detail IS NOT NULL ORDER BY id DESC",
            super::application_control::CONTROLLER_PARTICIPANTS,
            vec!["?"; operations.len()].join(", "),
        );
        let mut read = sqlx::query_as(&sql);
        for operation in operations {
            read = read.bind(*operation);
        }
        read.fetch_all(&self.pool).await.context("reading who directed the planner's tasks")
    }
}

fn watch_directions_sql() -> String {
    format!(
        "WITH interested AS (SELECT value FROM json_each(?1)),
              only_targets AS (SELECT value FROM json_each(?2)),
              controllers AS (SELECT DISTINCT p.session_id AS id FROM {}),
              candidates AS MATERIALIZED (
                  SELECT target_session AS id FROM delegated_messages
                  WHERE source_session IN interested AND instr(request_id, ':') = 0
                    AND (?2 IS NULL OR target_session IN only_targets)
                  UNION
                  SELECT session_id FROM session_tray
                  WHERE (?2 IS NULL OR session_id IN only_targets)
                    AND status = 'answered' AND answered_at IS NOT NULL
                    AND CASE WHEN json_valid(decision_actor_json) THEN json_extract(decision_actor_json, '$.session_id') END IN interested
                  UNION
                  SELECT target_session FROM application_control_audit
                  WHERE source_session IN interested AND operation = 'create' AND outcome = 'ok'
                    AND (?2 IS NULL OR target_session IN only_targets)
              ),
              led AS (
                  SELECT s.id FROM candidates c JOIN sessions s ON s.id = c.id
                  WHERE s.id NOT IN (SELECT id FROM controllers)
                    AND ((s.closed_at IS NULL AND s.archived = 0) OR NOT EXISTS (
                        SELECT 1 FROM session_participants p JOIN json_each(CASE WHEN json_valid(p.capabilities) THEN p.capabilities ELSE '[]' END) grant
                        WHERE p.session_id = s.id AND p.enabled <> 0 AND grant.value = 'control_bot_hq'
                    ))
              ),
              latest AS (SELECT target, session, MAX(at) FROM ({}) WHERE session IS NOT NULL GROUP BY target)
         SELECT target, session FROM latest WHERE session IN interested
           AND session IN (SELECT id FROM controllers)",
        super::application_control::CONTROLLER_PARTICIPANTS,
        controller_instructions("IN (SELECT id FROM led)"),
    )
}

/// How far back the audit is read, which grows for as long as bot-hq is used
/// and has no index by operation: 200,000 rows, about six weeks of heavy use,
/// are read in some tens of milliseconds. A task directed only before them
/// stands by its project.
const AUDIT_LOOKED_THROUGH: i64 = 200_000;

/// A finished call of a controller's, from the control audit.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AuditedDirection {
    pub source_session: String,
    /// Its session is open and holds control still.
    pub controls: bool,
    /// The call's own record, as JSON.
    pub detail: String,
}

/// Every instruction a controller gave the sessions in `scope` (`"= ?1"`), as
/// `(target, at, session)`: its `app_control send`, its answer to a card, and
/// the creation. `session` is NULL where an answer's actor record cannot be
/// read.
fn controller_instructions(scope: &str) -> String {
    format!(
        "SELECT d.target_session AS target, m.created_at AS at, d.source_session AS session \
             FROM delegated_messages d JOIN messages m ON m.id = d.message_id \
             WHERE d.target_session {scope} AND instr(d.request_id, ':') = 0 \
         UNION ALL \
         SELECT session_id, answered_at, CASE WHEN json_valid(decision_actor_json) THEN json_extract(decision_actor_json, '$.session_id') END \
             FROM session_tray \
             WHERE session_id {scope} AND status = 'answered' AND answered_at IS NOT NULL AND decision_actor_json IS NOT NULL \
         UNION ALL \
         SELECT target_session, started_at, source_session FROM application_control_audit \
             WHERE target_session {scope} AND operation = 'create' AND outcome = 'ok'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn delegated(s: &Storage, from: &str, request: &str, to: &str, at: &str) {
        let id = sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', 'x', 'user', ?)")
            .bind(to).bind(at).execute(s.pool()).await.unwrap().last_insert_rowid();
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES (?, 1, ?, ?, 'h', ?)")
            .bind(from).bind(request).bind(to).bind(id).execute(s.pool()).await.unwrap();
    }

    async fn asked(s: &Storage, choice: &str, session: &str) {
        let options = ["a".to_string(), "b".to_string()];
        s.insert_tray_entry(session, choice, "hands", QuestionKind::Choice, "which?", Some(&options), None, None).await.unwrap();
    }

    async fn directed_by(s: &Storage) -> DirectedBy {
        let mut conn = s.pool().acquire().await.unwrap();
        Storage::session_directed_by_on(&mut conn, "w").await.unwrap()
    }

    async fn answered(s: &Storage, choice: &str, session: &str, at: &str, actor: Option<&str>) {
        asked(s, choice, session).await;
        sqlx::query("UPDATE session_tray SET status = 'answered', answered_at = ?, decision_actor_json = ? WHERE choice_id = ?")
            .bind(at).bind(actor).bind(choice).execute(s.pool()).await.unwrap();
    }

    fn at(minute: u32) -> String {
        format!("2026-01-01T00:{minute:02}:00.000Z")
    }

    /// The newest instruction decides, whichever table it is in; a watch's
    /// notice and a relay are none.
    #[tokio::test]
    async fn the_newest_instruction_says_who_directs_a_session() {
        let s = Storage::memory().await.unwrap();
        for id in ["w", "other"] {
            s.create_session(id, "t", None).await.unwrap();
        }
        let by = || directed_by(&s);
        assert_eq!(by().await, DirectedBy::Nobody);
        // The message its Driver created it with is the only instruction.
        sqlx::query("INSERT INTO application_control_audit (source_session, source_participant, source_slug, target_session, operation, started_at, outcome) VALUES ('driver', 1, 'hands', 'w', 'create', ?, 'ok')")
            .bind(at(1)).execute(s.pool()).await.unwrap();
        assert_eq!(by().await, DirectedBy::Controller("driver".into()));
        delegated(&s, "driver", "brief-1", "w", &at(2)).await;
        assert_eq!(by().await, DirectedBy::Controller("driver".into()));
        // Neither a watch's notice, a relay, nor another session's message.
        delegated(&s, "third", "watch:4:9", "w", &at(3)).await;
        delegated(&s, "third", "relay:r1", "w", &at(4)).await;
        delegated(&s, "third", "brief-2", "other", &at(5)).await;
        assert_eq!(by().await, DirectedBy::Controller("driver".into()));
        delegated(&s, "second", "word", "w", &at(6)).await;
        assert_eq!(by().await, DirectedBy::Controller("second".into()), "another controller");
        s.record_user_words("w", 1, "stop").await.unwrap();
        sqlx::query("UPDATE session_user_words SET created_at = ?").bind(at(7)).execute(s.pool()).await.unwrap();
        assert_eq!(by().await, DirectedBy::User);
        delegated(&s, "driver", "same-instant", "w", &at(7)).await;
        assert_eq!(by().await, DirectedBy::User, "of two at one instant the user's counts");
    }

    /// An answer to a card directs too: the user's, and the controller's that
    /// gave it — which is on record nowhere else.
    #[tokio::test]
    async fn an_answer_to_a_card_directs_a_session() {
        let s = Storage::memory().await.unwrap();
        s.create_session("w", "t", None).await.unwrap();
        delegated(&s, "driver", "brief-1", "w", &at(1)).await;
        let by = || directed_by(&s);
        answered(&s, "q1", "w", &at(2), Some(r#"{"session_id":"second","participant_id":3,"slug":"hands"}"#)).await;
        assert_eq!(by().await, DirectedBy::Controller("second".into()));
        answered(&s, "q2", "w", &at(3), None).await;
        assert_eq!(by().await, DirectedBy::User);
        answered(&s, "q3", "w", &at(4), Some("{}")).await;
        assert_eq!(by().await, DirectedBy::Unknown);
        asked(&s, "q4", "w").await;
        delegated(&s, "driver", "brief-2", "w", &at(5)).await;
        assert_eq!(by().await, DirectedBy::Controller("driver".into()), "a card nobody answered says nothing");
    }

    /// The station a session stands under: its last controller, whatever the
    /// user said since, while that controller's session is open and holds
    /// control.
    #[tokio::test]
    async fn an_open_session_stands_under_the_last_open_controller_that_instructed_it() {
        let s = Storage::memory().await.unwrap();
        for id in ["driver", "second", "w", "own", "gone"] {
            s.create_session(id, "t", None).await.unwrap();
        }
        for id in ["driver", "second"] {
            s.ensure_session_roster(id, 1).await.unwrap();
            sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = ?")
                .bind(id).execute(s.pool()).await.unwrap();
        }
        let under = || async {
            s.session_drivers_open().await.unwrap().into_iter().map(|r| (r.session_id, r.driver)).collect::<Vec<_>>()
        };
        let row = |session: &str, driver: &str| (session.to_string(), driver.to_string());
        assert!(under().await.is_empty(), "nobody instructed any");
        delegated(&s, "driver", "brief-1", "w", &at(1)).await;
        delegated(&s, "driver", "brief-2", "gone", &at(1)).await;
        // One Driver writing to another leaves both their own stations.
        delegated(&s, "driver", "word", "second", &at(1)).await;
        assert_eq!(under().await, [row("gone", "driver"), row("w", "driver")]);
        s.close_session("gone", false).await.unwrap();
        // The user's word makes it their move, and moves it to no other station.
        s.record_user_words("w", 1, "stop").await.unwrap();
        answered(&s, "q1", "w", &at(3), None).await;
        // A watch's notice, a relay, and an answer nobody can be named for.
        delegated(&s, "second", "watch:4:9", "w", &at(4)).await;
        delegated(&s, "second", "relay:r1", "w", &at(5)).await;
        answered(&s, "q2", "w", &at(6), Some("{}")).await;
        assert_eq!(under().await, [row("w", "driver")]);
        answered(&s, "q3", "w", &at(7), Some(r#"{"session_id":"second","participant_id":3,"slug":"hands"}"#)).await;
        assert_eq!(under().await, [row("w", "second")]);
        // Its last controller closed: no older one takes it.
        s.close_session("second", false).await.unwrap();
        assert!(under().await.is_empty());
    }

    /// The audit's read for the planner's tasks: the operations asked for that
    /// finished, newest first, with who holds control still, within its bound.
    #[tokio::test]
    async fn the_audits_directions_are_read_newest_first_and_no_further_than_the_bound() {
        let s = Storage::memory().await.unwrap();
        for id in ["driver", "gone"] {
            s.create_session(id, "t", None).await.unwrap();
            s.ensure_session_roster(id, 1).await.unwrap();
            sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = ?")
                .bind(id).execute(s.pool()).await.unwrap();
        }
        s.close_session("gone", false).await.unwrap();
        let write = |id: i64, from: &'static str, operation: &'static str, outcome: &'static str, detail: Option<&'static str>| {
            let s = &s;
            async move {
                sqlx::query("INSERT INTO application_control_audit (id, source_session, source_participant, source_slug, operation, started_at, outcome, detail) VALUES (?, ?, 1, 'hands', ?, 't', ?, ?)")
                    .bind(id).bind(from).bind(operation).bind(outcome).bind(detail).execute(s.pool()).await.unwrap();
            }
        };
        let read = || async {
            s.audited_directions(&["a", "b"]).await.unwrap().into_iter().map(|r| (r.source_session, r.controls, r.detail)).collect::<Vec<_>>()
        };
        let row = |from: &str, controls: bool, detail: &str| (from.to_string(), controls, detail.to_string());
        assert!(read().await.is_empty());
        write(1, "driver", "a", "ok", Some("1")).await;
        write(2, "gone", "b", "ok", Some("2")).await;
        write(3, "driver", "c", "ok", Some("3")).await;
        write(4, "driver", "a", "failed", Some("4")).await;
        write(5, "driver", "a", "ok", None).await;
        assert_eq!(read().await, [row("gone", false, "2"), row("driver", true, "1")]);
        write(AUDIT_LOOKED_THROUGH + 1, "driver", "c", "ok", None).await;
        assert_eq!(read().await, [row("gone", false, "2")]);
    }

    /// What counts as a message from outside, by its channel row: what the user
    /// typed and what a controller sent, whatever their stamps say. No answer
    /// to a card, no watch's notice and no other session's message does.
    #[tokio::test]
    async fn the_newest_message_from_outside_is_a_row_and_no_card_answer() {
        let s = Storage::memory().await.unwrap();
        for id in ["driver", "w"] {
            s.create_session(id, "t", None).await.unwrap();
        }
        let newest = || async { s.newest_message_from_outside("w").await.unwrap() };
        assert_eq!(newest().await, None);
        delegated(&s, "driver", "brief", "w", &at(9)).await;
        let sent = s.latest_message_id("w").await.unwrap();
        assert_eq!(newest().await, Some(sent));
        // An earlier stamp and a later row: the row decides.
        delegated(&s, "driver", "more", "w", &at(1)).await;
        let sent = s.latest_message_id("w").await.unwrap();
        assert_eq!(newest().await, Some(sent));
        delegated(&s, "driver", "watch:1", "w", &at(10)).await;
        delegated(&s, "w", "to-the-driver", "driver", &at(10)).await;
        // What a row holds, and what is recorded of it as the user's words.
        let words = |row: &'static str, text: &'static str| {
            let s = &s;
            async move {
                let row = s.post_to_channel("w", "user", None, "text", row, None).await.unwrap().message_id();
                s.record_user_words("w", row, text).await.unwrap();
                row
            }
        };
        words("Tray answer c6f79538 — Q: which?\nPicked: a\n", "Q: which? → Picked: a").await;
        assert_eq!(newest().await, Some(sent), "neither a notice, nor another session's, nor an answer");
        let typed = words("go on", "go on").await;
        assert_eq!(newest().await, Some(typed));
    }

    /// The line beside a session on the Desk is what its Driver last wrote to
    /// it: no notice, no relay, no other controller's, and none when it only
    /// answered a card.
    #[tokio::test]
    async fn the_last_line_is_the_last_message_of_the_controller_it_stands_under() {
        let s = Storage::memory().await.unwrap();
        for id in ["driver", "w"] {
            s.create_session(id, "t", None).await.unwrap();
        }
        s.ensure_session_roster("driver", 1).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'driver'")
            .execute(s.pool()).await.unwrap();
        let said = || async {
            let rows = s.session_drivers_open().await.unwrap();
            (rows[0].said().map(str::to_owned), rows[0].said_at.clone())
        };
        let write = |request: &'static str, minute: u32, text: String| {
            let s = &s;
            async move {
                delegated(s, "driver", request, "w", &at(minute)).await;
                sqlx::query("UPDATE messages SET content = ? WHERE id = (SELECT MAX(id) FROM messages)").bind(text).execute(s.pool()).await.unwrap();
            }
        };
        answered(&s, "q1", "w", &at(1), Some(r#"{"session_id":"driver","participant_id":1,"slug":"hands"}"#)).await;
        assert_eq!(said().await, (None, None));
        assert_eq!(s.last_direction("w").await.unwrap(), None);
        write("brief", 2, "Delegated message from hands of driver:\n\n  **Start** with it.\nThen more.".into()).await;
        write("watch:4:9", 3, "Delegated message from hands of driver:\na notice".into()).await;
        write("relay:r1", 4, "Message from hands of driver:\na relay".into()).await;
        delegated(&s, "stranger", "word", "w", &at(1)).await;
        assert_eq!(said().await, (Some("**Start** with it.".into()), Some(at(2))));
        write("long", 5, format!("Delegated message from hands of driver:\n{}", "é".repeat(300))).await;
        assert_eq!(said().await.0.unwrap().len(), 200);
        // Read for one session, it is whole.
        write("whole", 6, format!("Delegated message from hands of driver:\n\nStart.\n{}", "é".repeat(5000))).await;
        assert_eq!(s.last_direction("w").await.unwrap(), Some((format!("Start.\n{}", "é".repeat(5000)), at(6))));
        assert_eq!(s.last_direction("driver").await.unwrap(), None);
    }

    #[test]
    fn a_held_halt_names_its_controller_and_no_other_declarer_does() {
        assert_eq!(held_by(&hold_owner("s-1", "hands")), Some(("s-1", "hands")));
        // An answer keeps the holder it was given under; typed text names none.
        let owner = hold_owner("s-1", "hands");
        assert_eq!(answer_parts(&answer_detail("yes", Some(&owner))), ("yes", Some(("s-1", "hands"))));
        assert_eq!(answer_parts(&answer_detail("yes", Some("hands"))), ("yes", None), "a participant's halt is no hold");
        let forged = format!("no\n(held by {owner})");
        assert_eq!(answer_parts(&answer_detail(&forged, None)).1, None);
        assert_eq!(answer_parts(&answer_detail(&forged, Some("controller:s-2/eyes"))).1, Some(("s-2", "eyes")));
        for plain in ["hands", "system", "eyes-2", ""] {
            assert_eq!(held_by(plain), None);
        }
    }
}
