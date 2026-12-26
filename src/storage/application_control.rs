//! Explicit controller identity and its durable application-action audit.
use super::*;
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ControlActor {
    pub session_id: String,
    pub participant_id: i64,
    pub slug: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ControlAudit {
    pub id: i64,
    pub source_session: String,
    pub source_participant: i64,
    pub source_slug: String,
    pub target_session: Option<String>,
    pub operation: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub outcome: String,
    pub detail: Option<String>,
}

/// The application-control grant: every `app_control` action.
pub const CONTROL_GRANT: &str = "control_bot_hq";

/// The FROM/WHERE of "an enabled participant of an open, non-archived session
/// whose invite-time snapshot grants application control" — the one
/// eligibility rule the control-events journal and Relay's Driver read share,
/// so the two cannot drift. Aliases: `p` (session_participants), `s` (sessions).
pub(crate) const CONTROLLER_PARTICIPANTS: &str = "session_participants p JOIN sessions s ON s.id = p.session_id \
     WHERE p.enabled <> 0 AND s.closed_at IS NULL AND s.archived = 0 \
     AND p.capabilities LIKE '%\"control_bot_hq\"%'";
/// The narrower cross-session messaging grant (Plan Batch 6): attributed peer
/// text into another session, nothing else of the controller's reach.
pub const RELAY_GRANT: &str = "message_sessions";

fn grant_denial(grant: &str) -> String {
    match grant {
        CONTROL_GRANT => "full application control is not granted or has been revoked".into(),
        RELAY_GRANT => "cross-session messaging is not granted or has been revoked".into(),
        other => format!("the `{other}` capability is not granted or has been revoked"),
    }
}

impl Storage {
    /// Invite-time grant AND current role consent. Granting a role later does
    /// not upgrade existing participants; revocation takes effect immediately.
    pub async fn controller_actor(&self, session: &str, slug: &str) -> Result<ControlActor> {
        self.granted_actor(session, slug, CONTROL_GRANT).await
    }

    pub async fn granted_actor(&self, session: &str, slug: &str, grant: &str) -> Result<ControlActor> {
        let mut conn = self.pool.acquire().await?;
        Self::granted_actor_on(&mut conn, session, slug, grant).await
    }

    pub(crate) async fn controller_actor_on(
        conn: &mut sqlx::SqliteConnection,
        session: &str,
        slug: &str,
    ) -> Result<ControlActor> {
        Self::granted_actor_on(conn, session, slug, CONTROL_GRANT).await
    }

    /// The same two-sided check for any capability slug: the participant's
    /// snapshot AND its current role must both carry `grant`.
    pub(crate) async fn granted_actor_on(
        conn: &mut sqlx::SqliteConnection,
        session: &str,
        slug: &str,
        grant: &str,
    ) -> Result<ControlActor> {
        let row: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT p.id, p.capabilities, r.capabilities FROM session_participants p \
             JOIN sessions s ON s.id = p.session_id JOIN roles r ON r.id = p.role_id \
             WHERE p.session_id = ? AND p.slug = ? AND p.enabled <> 0 \
             AND r.archived = 0 AND s.closed_at IS NULL AND s.archived = 0",
        )
        .bind(session)
        .bind(slug)
        .fetch_optional(&mut *conn)
        .await?;
        let (participant_id, snapshot, live) =
            row.context("controller is no longer an enabled participant of an open session")?;
        for grants in [snapshot, live] {
            let values: Vec<String> =
                serde_json::from_str(&grants).context("controller grants cannot be read")?;
            anyhow::ensure!(values.iter().any(|s| s == grant), "{}", grant_denial(grant));
        }
        Ok(ControlActor {
            session_id: session.into(),
            participant_id,
            slug: slug.into(),
        })
    }

    pub async fn start_control_audit(
        &self,
        actor: &ControlActor,
        target: Option<&str>,
        operation: &str,
    ) -> Result<i64> {
        Ok(sqlx::query("INSERT INTO application_control_audit \
            (source_session, source_participant, source_slug, target_session, operation, started_at, outcome) \
            VALUES (?, ?, ?, ?, ?, ?, 'started')")
            .bind(&actor.session_id).bind(actor.participant_id).bind(&actor.slug).bind(target)
            .bind(operation).bind(now_utc()).execute(&self.pool).await?.last_insert_rowid())
    }

    pub async fn finish_control_audit(&self, id: i64, error: Option<&str>) -> Result<()> {
        let detail = error.map(|s| crate::policy::secret_scan::redact_string(s.to_string()));
        let detail = detail.map(|s| s[..crate::text::floor_char_boundary(&s, 2000)].to_string());
        // A failure's words take the detail's place, but for a detail that is an object already
        // (what a call wrote down of itself before it failed: its operation, its target, the id
        // it was asked under): there the words are added as its `error`, and the rest stands.
        sqlx::query("UPDATE application_control_audit SET outcome = ?1, \
            detail = CASE WHEN ?2 IS NULL THEN detail \
                          WHEN json_valid(detail) AND json_type(detail) = 'object' THEN json_set(detail, '$.error', ?2) \
                          ELSE ?2 END, \
            finished_at = ?3 WHERE id = ?4 AND outcome = 'started'")
            .bind(if error.is_some() { "failed" } else { "ok" }).bind(detail).bind(now_utc()).bind(id)
            .execute(&self.pool).await?;
        Ok(())
    }

    /// The call a controller made of `operation` under `request_id` that
    /// stands for the request, other than the call `not` itself: its audit
    /// id, how it ended (`started` when no end was recorded), and its
    /// detail. That is the call that wrote the id down as its own, never one
    /// that was answered as a repeat (`repeat_of`): audit ids are given out
    /// before a call takes its turn at the id, so a repeat can have the
    /// lower id, and its row says nothing of what the request came to
    /// (EYES-2 d36de8fb). The id is read from the detail a call wrote of
    /// itself, so only a call that wrote one is found.
    pub async fn control_audit_first_under(&self, actor: &ControlActor, operation: &str, request_id: &str, not: i64) -> Result<Option<(i64, String, Option<String>)>> {
        Ok(sqlx::query_as("SELECT id, outcome, detail FROM application_control_audit \
            WHERE source_session = ? AND source_participant = ? AND operation = ? AND id <> ? \
              AND CASE WHEN json_valid(detail) AND json_type(detail) = 'object' AND json_extract(detail, '$.repeat_of') IS NULL \
                       THEN json_extract(detail, '$.request_id') END = ? \
            ORDER BY id LIMIT 1")
            .bind(&actor.session_id).bind(actor.participant_id).bind(operation).bind(not).bind(request_id)
            .fetch_optional(&self.pool).await?)
    }

    /// The participants a controller's `send` called, from the audit row of the
    /// call that stored `message`. `None`: none was written down, as before
    /// December 2026; an empty list is a message that called nobody.
    pub async fn called_by_send(&self, source: &str, participant: i64, target: &str, message: i64) -> Result<Option<Vec<i64>>> {
        // By the target's index: a session is sent less than a controller sends.
        let called: Option<String> = sqlx::query_scalar("SELECT json_extract(detail, '$.called') FROM application_control_audit \
            WHERE target_session = ? AND +source_session = ? AND source_participant = ? AND operation = 'send' \
              AND CASE WHEN json_valid(detail) AND json_type(detail, '$.called') = 'array' THEN json_extract(detail, '$.message_id') END = ? \
            ORDER BY id LIMIT 1")
            .bind(target).bind(source).bind(participant).bind(message).fetch_optional(&self.pool).await?;
        Ok(called.map(|list| serde_json::from_str(&list)).transpose()?)
    }

    pub async fn control_audit_page(
        &self,
        session: Option<&str>,
        before: Option<i64>,
    ) -> Result<Vec<ControlAudit>> {
        Ok(sqlx::query_as("SELECT * FROM application_control_audit \
            WHERE (? IS NULL OR source_session = ? OR target_session = ?) AND (? IS NULL OR id < ?) \
            ORDER BY id DESC LIMIT 20")
            .bind(session).bind(session).bind(session).bind(before).bind(before).fetch_all(&self.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The call that stands for a request is the one that wrote its id down
    /// as its own, whatever its audit id: a call that was answered as a
    /// repeat can have the lower id (ids are given out before a call takes
    /// its turn), and is never taken for the request (EYES-2 d36de8fb). A
    /// failure's words are added to a detail that is an object, and take the
    /// place of any other.
    #[tokio::test]
    async fn the_call_that_stands_for_a_request_is_never_one_answered_as_a_repeat() {
        let s = Storage::memory().await.unwrap();
        let actor = ControlActor { session_id: "c".into(), participant_id: 7, slug: "driver".into() };
        let lower = s.start_control_audit(&actor, None, "native_task_stop").await.unwrap();
        let higher = s.start_control_audit(&actor, None, "native_task_stop").await.unwrap();
        assert!(lower < higher);
        let detail = |id: i64, detail: serde_json::Value| {
            let pool = s.pool().clone();
            async move { sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ?").bind(detail.to_string()).bind(id).execute(&pool).await.unwrap() }
        };
        // The higher id took its turn first; the lower one found it and was answered as its repeat.
        detail(higher, serde_json::json!({"operation": "task_stop", "request_id": "s-1", "request_sha": "x"})).await;
        detail(lower, serde_json::json!({"operation": "task_stop", "request_id": "s-1", "request_sha": "x", "repeat_of": higher})).await;
        s.finish_control_audit(lower, None).await.unwrap();
        s.finish_control_audit(higher, Some("the stop was refused")).await.unwrap();
        let third = s.start_control_audit(&actor, None, "native_task_stop").await.unwrap();
        let (first, outcome, kept) = s.control_audit_first_under(&actor, "native_task_stop", "s-1", third).await.unwrap().expect("the request's own call");
        assert_eq!((first, outcome.as_str()), (higher, "failed"));
        let kept: serde_json::Value = serde_json::from_str(&kept.unwrap()).unwrap();
        assert_eq!((kept["request_id"].clone(), kept["error"].clone()), (serde_json::json!("s-1"), serde_json::json!("the stop was refused")));
        // Another operation, another participant, another id, and the call itself: none is it.
        let other = ControlActor { participant_id: 8, ..actor.clone() };
        assert!(s.control_audit_first_under(&actor, "native_task_remove", "s-1", third).await.unwrap().is_none());
        assert!(s.control_audit_first_under(&other, "native_task_stop", "s-1", third).await.unwrap().is_none());
        assert!(s.control_audit_first_under(&actor, "native_task_stop", "s-2", third).await.unwrap().is_none());
        assert!(s.control_audit_first_under(&actor, "native_task_stop", "s-1", higher).await.unwrap().is_none());
        // A detail that is no object is replaced by the failure's words.
        sqlx::query("UPDATE application_control_audit SET detail = 'plain' WHERE id = ?").bind(third).execute(s.pool()).await.unwrap();
        s.finish_control_audit(third, Some("refused")).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT detail FROM application_control_audit WHERE id = ?").bind(third).fetch_one(s.pool()).await.unwrap(), "refused");
    }
}
