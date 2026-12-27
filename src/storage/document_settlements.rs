//! A settled FOR YOU document points to exactly one successful control audit.
//! Replacing the mark breaks the link even if the next write has the same time.
use super::*;
use anyhow::ensure;

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, specta::Type)]
pub struct SettledDocument {
    pub id: i64,
    pub session_id: String,
    pub slug: String,
    pub audit_id: i64,
    pub source_session: String,
    pub source_slug: String,
    pub why: String,
    pub at: String,
    pub expires_at: String,
}

const DAYS: i64 = 7;

/// Read the marker and its receipt together. An ordinary edit keeps the mark,
/// so the writer still needs the reason after it leaves the seven-day list.
async fn receipts(
    conn: &mut sqlx::SqliteConnection,
    after: Option<&str>,
    id: Option<i64>,
    doc: Option<(&str, &str)>,
) -> Result<Vec<SettledDocument>> {
    let mut rows = sqlx::query_as::<_, SettledDocument>(
        "SELECT d.id, d.session_id, d.slug, a.id AS audit_id, a.source_session, a.source_slug, \
                json_extract(a.detail,'$.why') AS why, a.finished_at AS at, \
                strftime('%Y-%m-%dT%H:%M:%fZ', a.finished_at, ?1) AS expires_at \
         FROM session_documents d JOIN sessions s ON s.id = d.session_id \
         JOIN application_control_audit a ON a.id = CAST(substr(d.kind, 9) AS INTEGER) \
         WHERE d.kind = 'settled:' || a.id AND d.phase IS NULL AND d.dismissed_at IS NULL \
           AND s.closed_at IS NULL AND s.archived = 0 AND a.target_session = d.session_id \
           AND a.operation = 'settle_document' AND a.outcome = 'ok' AND a.finished_at IS NOT NULL \
           AND CASE WHEN json_valid(a.detail) THEN json_extract(a.detail,'$.id') = d.id \
                 AND json_extract(a.detail,'$.slug') = d.slug AND json_type(a.detail,'$.why') = 'text' END \
           AND (?2 IS NULL OR a.finished_at > ?2) AND (?3 IS NULL OR d.id = ?3) \
           AND (?4 IS NULL OR (d.session_id = ?4 AND d.slug = ?5)) \
         ORDER BY a.finished_at DESC, a.id DESC",
    )
    .bind(format!("+{DAYS} days")).bind(after).bind(id)
    .bind(doc.map(|d| d.0)).bind(doc.map(|d| d.1))
    .fetch_all(conn).await?;
    rows.retain(|r| !crate::signaling::is_archive_slug(&r.slug));
    Ok(rows)
}

impl Storage {
    pub async fn settled_documents(&self) -> Result<Vec<SettledDocument>> {
        let mut conn = self.pool.acquire().await?;
        receipts(&mut conn, Some(&cutoff_days_ago(DAYS)), None, None).await
    }

    pub(crate) async fn document_settlement(&self, session: &str, slug: &str) -> Result<Option<SettledDocument>> {
        let mut conn = self.pool.acquire().await?;
        Ok(receipts(&mut conn, None, None, Some((session, slug))).await?.pop())
    }

    /// The same writer holds the direction and grant checks and the chat notice.
    pub(crate) async fn settle_document_on(
        conn: &mut sqlx::SqliteConnection, session: &str, slug: &str, id: Option<i64>,
        read: &str, why: &str, audit: i64,
    ) -> Result<()> {
        let current: Option<(i64, String, Option<String>, bool)> = sqlx::query_as(
            "SELECT d.id, d.updated_at, d.kind, d.dismissed_at IS NOT NULL \
             FROM session_documents d JOIN sessions s ON s.id = d.session_id \
             WHERE d.session_id = ? AND d.slug = ? AND d.phase IS NULL AND s.closed_at IS NULL AND s.archived = 0",
        ).bind(session).bind(slug).fetch_optional(&mut *conn).await?;
        let absent = "this document is not on the user's list";
        let (actual, at, kind, done) = current.context(absent)?;
        ensure!(!crate::signaling::is_archive_slug(slug), "{absent}");
        ensure!(id == Some(actual) && at == read, "written again at {at}, read it first");
        ensure!(!kind.as_deref().is_some_and(|k| k.starts_with("settled:")), "this document was already taken off the list");
        ensure!(kind.as_deref() == Some(DOC_KIND_USER_ACTION), "{absent}");
        ensure!(!done, "the user already marked this document done");
        let detail = serde_json::json!({"id":actual, "slug":slug, "why":why});
        let finished = sqlx::query(
            "UPDATE application_control_audit SET outcome = 'ok', finished_at = ?, detail = ? \
             WHERE id = ? AND target_session = ? AND operation = 'settle_document' AND outcome = 'started'",
        ).bind(now_utc()).bind(detail.to_string()).bind(audit).bind(session).execute(&mut *conn).await?;
        ensure!(finished.rows_affected() == 1, "settlement audit is unavailable");
        let changed = sqlx::query("UPDATE session_documents SET kind = ? WHERE id = ?")
            .bind(format!("settled:{audit}")).bind(actual).execute(conn).await?;
        ensure!(changed.rows_affected() == 1, "{absent}");
        Ok(())
    }

    /// Renaming a document would break the user's restore receipt.
    pub(super) async fn restorable_on(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<bool> {
        Ok(!receipts(conn, Some(&cutoff_days_ago(DAYS)), Some(id), None).await?.is_empty())
    }

    /// The window's Put it back names the exact settlement it showed.
    pub(crate) async fn restore_settled_document(&self, id: i64, audit: i64) -> Result<(String, String)> {
        let mut tx = self.fenced_writer().await?;
        let stale = "this settlement expired or changed. Read the list again.";
        let row = receipts(&mut tx, Some(&cutoff_days_ago(DAYS)), Some(id), None).await?
            .pop().filter(|r| r.audit_id == audit).context(stale)?;
        let changed = sqlx::query("UPDATE session_documents SET kind = ? WHERE id = ? AND kind = ?")
            .bind(DOC_KIND_USER_ACTION).bind(id).bind(format!("settled:{audit}")).execute(&mut *tx).await?;
        ensure!(changed.rows_affected() == 1, "{stale}");
        tx.commit().await?;
        Ok((row.session_id, row.slug))
    }
}
