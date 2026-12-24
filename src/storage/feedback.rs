//! `agent_feedback` queries — agents' issues/ideas about bot-hq itself.
//!
//! Cross-session by design: a session working on any project files here, and a
//! later bot-hq session reads the queue. That is the whole point, so none of
//! these reads are scoped to a session.

use super::{time::now_utc, Storage};
use crate::storage::row_types::AgentFeedback;
use anyhow::{Context, Result};

/// The kinds a caller may file. Anything else is rejected at the tool layer
/// rather than silently stored, so the reader's filters stay meaningful.
pub const FEEDBACK_KINDS: &[&str] = &["issue", "idea"];

impl Storage {
    /// File one piece of feedback. Returns the new row id.
    pub async fn insert_feedback(
        &self,
        session_id: &str,
        project: Option<&str>,
        agent: &str,
        kind: &str,
        title: &str,
        body: &str,
    ) -> Result<i64> {
        // F10: feedback is filed by agents — redacted before it is stored.
        let title = crate::policy::secret_scan::redact(title);
        let body = crate::policy::secret_scan::redact(body);
        let now = now_utc();
        let res = self.fenced_execute(sqlx::query(
            "INSERT INTO agent_feedback \
             (session_id, project, agent, kind, title, body, status, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?)",
        )
        .bind(session_id)
        .bind(project)
        .bind(agent)
        .bind(kind)
        .bind(title.as_ref())
        .bind(body.as_ref())
        .bind(&now)
        .bind(&now)
        )
        .await
        .with_context(|| format!("filing {kind} feedback from {agent}"))?;
        Ok(res.last_insert_rowid())
    }

    /// Feedback rows below `before_id`, newest first, at most `limit`.
    /// `status = None` takes every row. As stored: `read_feedback` cleans what
    /// it shows.
    pub async fn feedback_page(&self, status: Option<&str>, before_id: Option<i64>, limit: i64) -> Result<Vec<AgentFeedback>> {
        sqlx::query_as::<_, AgentFeedback>(
            "SELECT id, session_id, project, agent, kind, title, body, status, \
                    created_at, updated_at, resolution, resolved_by \
             FROM agent_feedback WHERE (?1 IS NULL OR status = ?1) AND (?2 IS NULL OR id < ?2) \
             ORDER BY id DESC LIMIT ?3",
        )
        .bind(status)
        .bind(before_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("listing agent feedback")
    }

    pub async fn feedback_row(&self, id: i64) -> Result<Option<AgentFeedback>> {
        let row = self.feedback_page(None, id.checked_add(1), 1).await?.pop();
        Ok(row.filter(|row| row.id == id))
    }

    /// How many rows there are, of `status` or in all.
    pub async fn feedback_count(&self, status: Option<&str>) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_feedback WHERE ?1 IS NULL OR status = ?1")
            .bind(status)
            .fetch_one(&self.pool)
            .await
            .context("counting agent feedback")
    }

    /// Every row of `status` (all when `None`), newest first: the tests' read.
    #[cfg(test)]
    pub async fn list_feedback(&self, status: Option<&str>) -> Result<Vec<AgentFeedback>> {
        self.feedback_page(status, None, -1).await
    }

    /// Close a row with the reason in words — the commit that fixed it, or the
    /// decision that declined it — and who closed it (0101). `status` is
    /// `done` or `dismissed`; the caller validates it. Returns rows affected
    /// (0 = unknown id). The reason is agent text, so it is redacted like the
    /// row's own body.
    pub async fn resolve_feedback(
        &self,
        id: i64,
        status: &str,
        reason: &str,
        resolved_by: &str,
    ) -> Result<u64> {
        let reason = crate::policy::secret_scan::redact(reason);
        let res = sqlx::query(
            "UPDATE agent_feedback SET status = ?, resolution = ?, resolved_by = ?, \
                 updated_at = ? WHERE id = ?",
        )
        .bind(status)
        .bind(reason.as_ref())
        .bind(resolved_by)
        .bind(now_utc())
        .bind(id)
        .execute(&self.pool)
        .await
        .with_context(|| format!("resolving feedback {id} as {status}"))?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> Storage {
        Storage::memory().await.unwrap()
    }

    #[tokio::test]
    async fn filed_feedback_is_readable_across_sessions() {
        // The whole point: filed from another project's session, read with no
        // session scope at all by a later bot-hq session.
        let s = db().await;
        s.create_session("s-other", "t", None).await.unwrap();
        s.insert_feedback(
            "s-other",
            Some("acme-data-ingest"),
            "hands",
            "issue",
            "Gate command is unreadable",
            "The body-file content never renders.",
        )
        .await
        .unwrap();

        let all = s.list_feedback(None).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].project.as_deref(), Some("acme-data-ingest"));
        assert_eq!(all[0].status, "open");
        assert_eq!(all[0].agent, "hands");
    }

    #[tokio::test]
    async fn either_agent_may_file() {
        let s = db().await;
        s.create_session("s1", "t", None).await.unwrap();
        s.insert_feedback("s1", None, "hands", "issue", "a", "b")
            .await
            .unwrap();
        s.insert_feedback("s1", None, "eyes", "idea", "c", "d")
            .await
            .unwrap();
        let all = s.list_feedback(None).await.unwrap();
        let agents: Vec<_> = all.iter().map(|f| f.agent.as_str()).collect();
        assert!(agents.contains(&"hands") && agents.contains(&"eyes"));
    }

    #[tokio::test]
    async fn status_filter_and_transitions() {
        let s = db().await;
        s.create_session("s1", "t", None).await.unwrap();
        let id = s
            .insert_feedback("s1", None, "eyes", "idea", "batch approvals", "…")
            .await
            .unwrap();
        assert_eq!(s.feedback_count(Some("open")).await.unwrap(), 1);

        assert_eq!(s.resolve_feedback(id, "done", "shipped in abc1234", "hands · s1").await.unwrap(), 1);
        assert_eq!(s.feedback_count(Some("open")).await.unwrap(), 0);
        assert!(s.list_feedback(Some("open")).await.unwrap().is_empty());
        assert_eq!(s.list_feedback(Some("done")).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unknown_id_reports_zero_rather_than_erroring() {
        let s = db().await;
        assert_eq!(s.resolve_feedback(9999, "done", "shipped", "hands · s1").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn newest_first() {
        let s = db().await;
        s.create_session("s1", "t", None).await.unwrap();
        s.insert_feedback("s1", None, "hands", "issue", "first", "…")
            .await
            .unwrap();
        s.insert_feedback("s1", None, "hands", "issue", "second", "…")
            .await
            .unwrap();
        let all = s.list_feedback(None).await.unwrap();
        assert_eq!(all[0].title, "second", "newest first");
    }

    /// F10 (plan C4c): feedback is filed by agents, so its title and body are
    /// stored redacted.
    #[tokio::test]
    async fn filed_feedback_is_stored_redacted() {
        let s = db().await;
        s.create_session("s1", "t", None).await.unwrap();
        let token = format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF");
        let marker = "[redacted: a GitHub access token]";
        // B4: an assignment canary in both, found by its key alone.
        let (canary, red) = (crate::policy::secret_scan::CANARY_ASSIGNMENT, crate::policy::secret_scan::CANARY_REDACTED);
        s.insert_feedback("s1", None, "hands", "issue", &format!("gate printed {token} {canary}"), &format!("output: {token}\n{canary}"))
            .await
            .unwrap();
        let rows = s.list_feedback(None).await.unwrap();
        assert_eq!(rows[0].title, format!("gate printed {marker} {red}"));
        assert_eq!(rows[0].body, format!("output: {marker}\n{red}"));
    }
}
