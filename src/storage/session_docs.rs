//! `session_documents` table: per-session scratch docs, optionally tagged
//! with an IPAV phase for the session view's document tabs.

use super::*;
use serde::Serialize;
use sqlx::FromRow;

/// Automatic replacements of ordinary documents, including meeting notes.
pub(crate) const MAX_UNTAGGED_DOC_ARCHIVES: u32 = 10;

/// The reviewer's co-located review docs, one per IPAV phase: `plan-eyes` sits
/// beside the executor's `plan` under the same phase tag. One list, because
/// two things must agree on it exactly — the redirect that writes them
/// (`bridge::session_docs`) and the phase-vote fingerprint that leaves them
/// out ([`Storage::phase_artifact_fingerprint`]).
pub const REVIEWER_CODOC_SLUGS: [&str; 4] =
    ["investigate-eyes", "plan-eyes", "apply-eyes", "verify-eyes"];

/// The phase a reviewer co-doc belongs to (`plan-eyes` → `plan`), or `None`
/// for any other slug.
pub fn reviewer_codoc_phase(slug: &str) -> Option<&'static str> {
    REVIEWER_CODOC_SLUGS
        .iter()
        .find(|codoc| **codoc == slug)
        .and_then(|codoc| codoc.strip_suffix("-eyes"))
}

/// The phase a slug IS, when it is exactly a phase doc's own name (`plan` →
/// `plan`). Exact and case-sensitive, unlike the phase-argument parser, which
/// also takes `p` and `Plan`: a scratch doc called `a` is not the apply doc.
pub fn phase_doc_slug(slug: &str) -> Option<&'static str> {
    REVIEWER_CODOC_SLUGS
        .iter()
        .filter_map(|codoc| codoc.strip_suffix("-eyes"))
        .find(|phase| *phase == slug)
}

/// Full column projection for a `SessionDocument` row — shared by
/// `session_documents_for` and `session_document_by_slug`.
const DOCUMENT_COLUMNS: &str =
    "id, session_id, slug, body, created_at, updated_at, phase, last_writer, promoted_to, promoted_at, \
     CASE WHEN kind GLOB 'settled:*' THEN NULL ELSE kind END AS kind";

// Force the UNIQUE(session_id, slug) index from 0006. Checking the slug
// there avoids visiting archived table rows, where even updated_at lies
// behind the text. Match is_archive_slug exactly, including embedded NULs:
// trimming ASCII digits must shorten the name and leave a final '@' byte.
const LIVE_DOCUMENTS: &str =
    "INDEXED BY sqlite_autoindex_session_documents_1 WHERE session_id = ? AND NOT (\
     substr(CAST(rtrim(slug, '0123456789') AS BLOB), -1) = x'40' AND \
     octet_length(slug) > octet_length(rtrim(slug, '0123456789')))";

const PROJECT_DOCUMENT_PAGE: &str = "
    WITH page AS MATERIALIZED (
        SELECT d.id, d.updated_at
        FROM json_each(?1) AS member
        CROSS JOIN session_documents d INDEXED BY session_documents_project_page
        ON d.session_id = member.value
        WHERE (?2 IS NULL OR (d.updated_at, d.id) < (?2, ?3))
        ORDER BY d.updated_at DESC, d.id DESC LIMIT ?4
    )
    SELECT d.id, d.session_id, s.title AS session_title,
           s.closed_at IS NOT NULL AS session_closed, s.archived <> 0 AS session_archived,
           d.slug, d.phase, COALESCE(d.kind = 'user_action', 0) AS for_you,
           COALESCE(d.kind = 'user_action' AND d.dismissed_at IS NOT NULL, 0) AS done,
           COALESCE(d.kind GLOB 'settled:*', 0) AS settled,
           octet_length(d.body) AS bytes, page.updated_at
    FROM page JOIN session_documents d ON d.id = page.id JOIN sessions s ON s.id = d.session_id
    ORDER BY page.updated_at DESC, page.id DESC";

const PROJECT_DOCUMENT_TOTALS: &str = "
    SELECT (
        SELECT COUNT(*) FROM json_each(?1) AS member
        CROSS JOIN session_documents d INDEXED BY session_documents_project_page
        ON d.session_id = member.value
    ), (
        SELECT COUNT(*) FROM json_each(?1) AS member
        CROSS JOIN sessions s ON s.id = member.value
        CROSS JOIN session_documents d INDEXED BY session_documents_open_for_you ON d.session_id = s.id
        WHERE s.closed_at IS NULL AND s.archived = 0
          AND d.kind = 'user_action' AND d.dismissed_at IS NULL
          AND NOT (substr(CAST(rtrim(d.slug, '0123456789') AS BLOB), -1) = x'40'
                   AND octet_length(d.slug) > octet_length(rtrim(d.slug, '0123456789')))
    )";

#[derive(Debug, Clone, FromRow, Serialize, specta::Type, PartialEq)]
pub struct ProjectDocumentRow {
    pub id: i64,
    pub session_id: String,
    pub session_title: String,
    pub session_closed: bool,
    pub session_archived: bool,
    pub slug: String,
    pub phase: Option<String>,
    pub for_you: bool,
    pub done: bool,
    pub settled: bool,
    pub bytes: i64,
    pub updated_at: String,
    #[sqlx(default)]
    pub archived_version: bool,
}

/// The `app_settings` row that keeps, for the documents of a session that the
/// user has saved, the participant that wrote each last.
fn participant_writers_key(session_id: &str) -> String {
    format!("doc_writers:{session_id}")
}

/// Why a FOR YOU mark stays: `last` wrote the document last.
pub(crate) fn not_its_to_retire(slug: &str, last: &str) -> String {
    format!("`{slug}` was last written by {last}, so taking it off the user's list is {last}'s — say in the channel that it is settled")
}

/// What became of a document's FOR YOU mark (`retire_session_document_mark`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkRetired {
    NoDocument,
    /// `last` wrote it last, so the mark is that participant's to take off.
    Refused { last: String },
    Done { id: i64, marked: bool },
}

/// The one document kind besides "ordinary" (0099, feedback #89).
pub const DOC_KIND_USER_ACTION: &str = "user_action";

fn next_archive(versions: &[(u64, i64)]) -> Option<u64> {
    versions.last().map_or(0, |(n, _)| *n).checked_add(1)
}

impl Storage {
    pub(crate) async fn project_document_rows(
        &self, members: &[String], before: Option<(&str, i64)>, limit: i64,
    ) -> Result<(Vec<ProjectDocumentRow>, i64, i64)> {
        let mut tx = self.pool.begin().await?;
        let members = serde_json::to_string(members)?;
        let (total, open_for_you) = sqlx::query_as(PROJECT_DOCUMENT_TOTALS)
            .bind(&members).fetch_one(&mut *tx).await?;
        let mut rows: Vec<ProjectDocumentRow> = sqlx::query_as(PROJECT_DOCUMENT_PAGE)
            .bind(members)
            .bind(before.map(|(at, _)| at))
            .bind(before.map(|(_, id)| id))
            .bind(limit)
            .fetch_all(&mut *tx).await?;
        tx.commit().await?;
        for row in &mut rows {
            row.archived_version = crate::signaling::is_archive_slug(&row.slug);
        }
        Ok((rows, total, open_for_you))
    }

    pub(crate) async fn project_document_body(&self, id: i64) -> Result<Option<SessionDocument>> {
        Ok(sqlx::query_as(&format!("SELECT {DOCUMENT_COLUMNS} FROM session_documents WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?)
    }
    /// Upsert a per-session document by (session_id, slug). On conflict the
    /// body is overwritten, `phase` is replaced, and `updated_at` is refreshed;
    /// `created_at` is preserved. `phase` is the IPAV phase tag — one of
    /// `investigate` / `plan` / `apply` / `verify` — used by the session view's
    /// document tabs and by phase-filtered searches. Untagged docs (`None`)
    /// are custom documents — each gets its own tab beside I/P/A/V, named by
    /// its slug (round 11) — except the phase docs' archived versions
    /// (`<slug>@<n>`), which stay out of the tabs; neither kind answers a
    /// phase-filtered search. Returns the row id.
    pub async fn upsert_session_document(
        &self,
        session_id: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
    ) -> Result<i64> {
        self.write_session_document(session_id, slug, body, phase, None).await
    }

    /// The same, with who wrote it (0094, feedback #102): the replace guard
    /// reads that against the writer's last whole read, and a FOR YOU mark is
    /// its last writer's to take off. `None` leaves the recorded one.
    pub async fn write_session_document(
        &self,
        session_id: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        writer: Option<&str>,
    ) -> Result<i64> {
        // #216 A3: a document written for a paused session never lands.
        let mut tx = self.fenced_writer().await?;
        let id = Self::upsert_document_on(&mut tx, session_id, slug, body, phase, writer).await?;
        tx.commit().await?;
        self.sync_handoff_file(session_id, slug).await;
        Ok(id)
    }

    /// Use the stored prefix at the write itself. The two versions are for
    /// the seen guard only: never mark a prefix that arrived meanwhile as read.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn append_session_document(
        &self, session: &str, slug: &str, body: &str, phase: Option<&str>,
        writer: &str, retire_for: Option<&str>, require_custom: bool,
    ) -> Result<(Option<SessionDocument>, SessionDocument, bool)> {
        let mut tx = self.fenced_writer().await?;
        if let Some(user) = retire_for {
            if let Some(last) = Self::participant_writer_on(&mut tx, session, slug, user).await?.filter(|last| last != writer) {
                anyhow::bail!("{}. Nothing was changed.", not_its_to_retire(slug, &last));
            }
        }
        let previous = sqlx::query_as::<_, SessionDocument>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM session_documents WHERE session_id = ? AND slug = ?"
        )).bind(session).bind(slug).fetch_optional(&mut *tx).await?;
        if require_custom {
            anyhow::ensure!(phase.is_none() && previous.as_ref().is_none_or(|d| d.phase.is_none()),
                "user_action requires an untagged doc");
        }
        let now = now_utc();
        let written = sqlx::query_as::<_, SessionDocument>(&format!(
            "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at, phase, last_writer) \
             VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(session_id, slug) DO UPDATE SET \
             body = session_documents.body || ? || excluded.body, updated_at = excluded.updated_at, \
             phase = COALESCE(excluded.phase, session_documents.phase), \
             last_writer = COALESCE(excluded.last_writer, session_documents.last_writer) \
             RETURNING {DOCUMENT_COLUMNS}"
        )).bind(session).bind(slug).bind(body).bind(&now).bind(&now).bind(phase)
            .bind((!writer.is_empty()).then_some(writer)).bind(format!("\n\n---\n_appended {now}_\n\n"))
            .fetch_one(&mut *tx).await?;
        let retired = retire_for.is_some() && Self::clear_user_action_on(&mut tx, written.id).await?;
        tx.commit().await?;
        self.sync_handoff_file(session, slug).await;
        Ok((previous, written, retired))
    }

    async fn upsert_document_on(
        conn: &mut sqlx::SqliteConnection,
        session_id: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        writer: Option<&str>,
    ) -> Result<i64> {
        // Project standard: RFC3339-Z via now_utc() (matches every other write
        // site + the time.rs baseline), not chrono's `+00:00` offset form.
        let now = now_utc();
        // `RETURNING id` yields the row id for BOTH the INSERT and the DO
        // UPDATE branch (SQLite >= 3.35), so we never trust `last_insert_rowid()`
        // here: on an upsert that takes the UPDATE branch it can report the
        // bumped AUTOINCREMENT value of the attempted-but-unused insert rowid
        // instead of the real row id (observed in prod: a rewrite returned a
        // five-digit id while actually updating the existing low-id row).
        sqlx::query_scalar(
            "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at, phase, last_writer) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(session_id, slug) DO UPDATE SET \
               body = excluded.body, \
               updated_at = excluded.updated_at, \
               phase = excluded.phase, \
               last_writer = COALESCE(excluded.last_writer, last_writer) \
             RETURNING id",
        )
        .bind(session_id)
        .bind(slug)
        .bind(body)
        .bind(&now)
        .bind(&now)
        .bind(phase)
        .bind(writer)
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("upsert session_documents session={session_id} slug={slug}"))
    }

    /// Write an UNTAGGED document only if it is still what the caller last saw
    /// (the meeting's notes, slice 1b G, EYES-2): `expected` `None` means it
    /// must not exist yet; `Some((updated_at, body))` means it must still have
    /// exactly that body and update time. One statement, so nothing can slip
    /// between the check and the write. True when written — `writer` stamped
    /// in the same statement — and false when the document changed or
    /// appeared meanwhile (nothing written).
    pub async fn write_session_document_if(
        &self,
        session_id: &str,
        slug: &str,
        expected: Option<(&str, &str)>,
        body: &str,
        writer: &str,
    ) -> Result<bool> {
        let now = now_utc();
        let mut tx = self.fenced_writer().await?;
        let written = match expected {
            None => sqlx::query(
                "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at, phase, last_writer) \
                 VALUES (?, ?, ?, ?, ?, NULL, ?) ON CONFLICT(session_id, slug) DO NOTHING",
            )
            .bind(session_id).bind(slug).bind(body).bind(&now).bind(&now).bind(writer)
            .execute(&mut *tx).await,
            Some((updated_at, previous)) => sqlx::query(
                "UPDATE session_documents SET body = ?, updated_at = ?, last_writer = ? \
                 WHERE session_id = ? AND slug = ? AND updated_at = ? AND body = ? AND phase IS NULL",
            )
            .bind(body).bind(&now).bind(writer).bind(session_id).bind(slug).bind(updated_at).bind(previous)
            .execute(&mut *tx).await,
        }
        .with_context(|| format!("conditional write of session_documents session={session_id} slug={slug}"))?
        .rows_affected() == 1;
        if let (true, Some((_, previous))) = (written, expected) {
            Self::archive_body_on(&mut tx, session_id, slug, previous, MAX_UNTAGGED_DOC_ARCHIVES).await?;
        }
        tx.commit().await?;
        if written {
            self.sync_handoff_file(session_id, slug).await;
        }
        Ok(written)
    }

    /// The user's save of a document, whole: its body, `user` (the name a save
    /// of theirs is recorded under) as its last writer, and beside them the
    /// participant that had written it last, since a save does not make the
    /// document the user's. That is kept as long as the document is; one that
    /// nobody but the user has written has none.
    pub(crate) async fn save_session_document_as_user(
        &self, session_id: &str, slug: &str, body: &str, user: &str,
        opened: Option<(i64, String, String)>, cap: u32,
    ) -> Result<Option<(String, Option<String>, String)>> {
        let mut tx = self.fenced_writer().await?;
        let current = sqlx::query_as::<_, SessionDocument>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM session_documents WHERE session_id = ? AND slug = ?"
        )).bind(session_id).bind(slug).fetch_optional(&mut *tx).await?;
        let last = current.as_ref().and_then(|d| d.last_writer.clone());
        let mut kept = None;
        if let Some(d) = current {
            anyhow::ensure!(d.phase.is_none(), "`{slug}` is a phase document and cannot be edited here");
            let unchanged = opened.is_some_and(|(id, at, text)| id == d.id && at == d.updated_at && text == d.body);
            if !unchanged && d.body != body {
                let name = Self::archive_body_on(&mut tx, session_id, slug, &d.body, cap).await?;
                kept = Some((name, d.last_writer, d.updated_at));
            }
        }
        // At an earlier save of the user's the participant was kept already;
        // a new document inherits none from a deleted one of its name.
        if last.as_deref() != Some(user) {
            let mut writers = Self::participant_writers_on(&mut tx, session_id).await?;
            let before = writers.clone();
            match last {
                Some(writer) => writers.insert(slug.to_string(), writer),
                None => writers.remove(slug),
            };
            if writers != before {
                Self::set_setting_on(&mut tx, &participant_writers_key(session_id), &serde_json::to_string(&writers)?).await?;
            }
        }
        Self::upsert_document_on(&mut tx, session_id, slug, body, None, Some(user)).await?;
        tx.commit().await?;
        self.sync_handoff_file(session_id, slug).await;
        Ok(kept)
    }

    /// Take a document's FOR YOU mark off for `writer`, in one step with the
    /// check that it is the participant that wrote it last (`user`: see
    /// [`Self::save_session_document_as_user`]): a write in between would have
    /// made the mark another's.
    pub async fn retire_session_document_mark(&self, session_id: &str, slug: &str, writer: &str, user: &str) -> Result<MarkRetired> {
        let mut tx = self.fenced_writer().await?;
        let id: Option<i64> = sqlx::query_scalar("SELECT id FROM session_documents WHERE session_id = ? AND slug = ?")
            .bind(session_id)
            .bind(slug)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(id) = id else { return Ok(MarkRetired::NoDocument) };
        if let Some(last) = Self::participant_writer_on(&mut tx, session_id, slug, user).await?.filter(|last| last != writer) {
            return Ok(MarkRetired::Refused { last });
        }
        let marked = Self::clear_user_action_on(&mut tx, id).await?;
        tx.commit().await?;
        Ok(MarkRetired::Done { id, marked })
    }

    /// A writer can retire an open or Done item. A settlement is already
    /// off the list and must keep the user's seven days to put it back.
    async fn clear_user_action_on(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<bool> {
        Ok(sqlx::query("UPDATE session_documents SET kind = NULL, dismissed_at = NULL WHERE id = ? AND kind = ?")
            .bind(id)
            .bind(DOC_KIND_USER_ACTION)
            .execute(conn)
            .await
            .with_context(|| format!("taking the mark off session document {id}"))?
            .rows_affected() > 0)
    }

    /// Read the actual mark, including a settlement hidden from ordinary reads.
    pub(crate) async fn archive_candidate(&self, session: &str, slug: &str) -> Result<Option<SessionDocument>> {
        Ok(sqlx::query_as("SELECT * FROM session_documents WHERE session_id = ? AND slug = ?")
            .bind(session).bind(slug).fetch_optional(self.pool()).await?)
    }

    /// Move the exact version inspected, leaving all prior versions alone.
    /// This is an explicit archive, so even at the replacement cap do not
    /// rotate an older version out to make room.
    pub(crate) async fn archive_document_if_current(
        &self, doc: &SessionDocument, writer: &str,
    ) -> Result<std::result::Result<u64, &'static str>> {
        let mut tx = self.fenced_writer().await?;
        if doc.kind.as_deref().is_some_and(|k| k.starts_with("settled:"))
            && Self::restorable_on(&mut tx, doc.id).await? {
            return Ok(Err("the user can still restore this item for seven days"));
        }
        let versions = Self::archive_versions_on(&mut tx, &doc.session_id, &doc.slug).await?;
        let Some(next) = next_archive(&versions) else { return Ok(Err("archive version limit reached")); };
        let changed = sqlx::query(
            "UPDATE session_documents SET slug = ?, kind = NULL, dismissed_at = NULL \
             WHERE id = ? AND session_id = ? AND slug = ? AND phase IS NULL AND last_writer = ? \
             AND updated_at = ? AND body = ? AND kind IS ? AND (kind IS NULL OR kind GLOB 'settled:*')"
        ).bind(format!("{}@{next}", doc.slug)).bind(doc.id).bind(&doc.session_id).bind(&doc.slug).bind(writer)
            .bind(&doc.updated_at).bind(&doc.body).bind(doc.kind.as_deref()).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Ok(Err("document changed before archiving, read it again"));
        }
        tx.commit().await?;
        Ok(Ok(next))
    }

    async fn archive_body_on(
        tx: &mut sqlx::SqliteConnection, session: &str, slug: &str, body: &str, cap: u32,
    ) -> Result<String> {
        let versions = Self::archive_versions_on(tx, session, slug).await?;
        let n = next_archive(&versions).context("archive version limit reached")?;
        // An explicit move can already have taken us past the replacement
        // cap. Displace just one oldest row per replacement, never renumber.
        if versions.len() >= cap as usize {
            if let Some((_, oldest)) = versions.first() {
                sqlx::query("DELETE FROM session_documents WHERE id = ?").bind(oldest).execute(&mut *tx).await?;
            }
        }
        let name = format!("{slug}@{n}");
        Self::upsert_document_on(tx, session, &name, body, None, None).await?;
        Ok(name)
    }

    /// Only replace the row the bridge checked. A concurrent append may
    /// change the body in the same millisecond without changing its author.
    /// Return None on conflict, before touching archives or action marks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn replace_document_if_current(
        &self, session: &str, slug: &str, expected: Option<&SessionDocument>,
        body: &str, phase: Option<&str>, writer: &str, retire_for: Option<&str>, archive_cap: Option<u32>,
    ) -> Result<Option<(SessionDocument, Option<String>, bool)>> {
        let mut tx = self.fenced_writer().await?;
        let current = sqlx::query_as::<_, SessionDocument>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM session_documents WHERE session_id = ? AND slug = ?"
        )).bind(session).bind(slug).fetch_optional(&mut *tx).await?;
        let version = |doc: &SessionDocument| (doc.id, doc.updated_at.clone(), doc.phase.clone(), doc.last_writer.clone());
        if expected.map(version) != current.as_ref().map(version)
            || expected.map(|d| &d.body) != current.as_ref().map(|d| &d.body) {
            return Ok(None);
        }
        if let Some(user) = retire_for {
            if let Some(last) = Self::participant_writer_on(&mut tx, session, slug, user).await?.filter(|last| last != writer) {
                anyhow::bail!("{}. Nothing was changed.", not_its_to_retire(slug, &last));
            }
        }
        let archive = if let (Some(cap), Some(old)) = (archive_cap, current.filter(|d| d.body != body)) {
            Some(Self::archive_body_on(&mut tx, session, slug, &old.body, cap).await?)
        } else { None };
        let id = Self::upsert_document_on(&mut tx, session, slug, body, phase, (!writer.is_empty()).then_some(writer)).await?;
        let retired = retire_for.is_some() && Self::clear_user_action_on(&mut tx, id).await?;
        let written = sqlx::query_as::<_, SessionDocument>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM session_documents WHERE id = ?"
        )).bind(id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        self.sync_handoff_file(session, slug).await;
        Ok(Some((written, archive, retired)))
    }

    /// The participant that wrote the document last, also when the user has
    /// saved it since. `None`: nobody is recorded, nobody but the user wrote
    /// it, or that save is from before the participant was kept beside it.
    pub async fn session_document_participant_writer(&self, session_id: &str, slug: &str, user: &str) -> Result<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        Self::participant_writer_on(&mut conn, session_id, slug, user).await
    }

    async fn participant_writer_on(conn: &mut sqlx::SqliteConnection, session_id: &str, slug: &str, user: &str) -> Result<Option<String>> {
        let last = sqlx::query_scalar::<_, Option<String>>("SELECT last_writer FROM session_documents WHERE session_id = ? AND slug = ?")
            .bind(session_id)
            .bind(slug)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
        match last {
            Some(last) if last == user => Ok(Self::participant_writers_on(conn, session_id).await?.remove(slug)),
            last => Ok(last),
        }
    }

    async fn participant_writers_on(conn: &mut sqlx::SqliteConnection, session_id: &str) -> Result<std::collections::BTreeMap<String, String>> {
        let kept: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
            .bind(participant_writers_key(session_id))
            .fetch_optional(&mut *conn)
            .await?;
        match kept {
            Some(kept) => serde_json::from_str(&kept).context("who wrote the session's documents last can't be read"),
            None => Ok(Default::default()),
        }
    }

    pub(crate) async fn mark_written_as_action(&self, session: &str, slug: &str, writer: &str, id: i64) -> Result<()> {
        let updated = self.fenced_execute(
            sqlx::query("UPDATE session_documents SET kind = ?, dismissed_at = NULL \
                WHERE session_id = ? AND slug = ? AND id = ? AND last_writer = ? AND phase IS NULL")
                .bind(DOC_KIND_USER_ACTION).bind(session).bind(slug).bind(id).bind(writer)
        ).await?;
        anyhow::ensure!(updated.rows_affected() == 1,
            "The document was written but changed or moved before it could be listed. It was not marked FOR YOU. Read it again.");
        Ok(())
    }

    /// Mark a document as one of the user's action items (0099, feedback
    /// #89) — or clear the mark with `None`. Either way the user's Done goes:
    /// a document marked again is asked again, and an unmarked one has none.
    pub async fn set_session_document_kind(&self, session_id: &str, slug: &str, kind: Option<&str>) -> Result<()> {
        self.fenced_execute(
            sqlx::query("UPDATE session_documents SET kind = ?, dismissed_at = NULL WHERE session_id = ? AND slug = ?")
                .bind(kind)
                .bind(session_id)
                .bind(slug),
        )
        .await
        .with_context(|| format!("marking session doc {session_id}/{slug} kind {kind:?}"))?;
        Ok(())
    }

    /// The user's Done on a FOR YOU document, set or taken back, by document
    /// id: `(session, slug)` when it changed, `None` when it already stood so.
    /// An id that names no FOR YOU document (gone, or unmarked meanwhile) is
    /// an error. The document itself is untouched, `updated_at` included.
    ///
    /// Done is said of the text the user read: `read` is that text's
    /// `updated_at`, and Done without it, or of a text that was written again
    /// since, is an error, never "already so". Taking it back asks for none.
    /// Two writes within one millisecond have the same time and are not told
    /// apart.
    pub async fn set_user_action_done(&self, id: i64, done: bool, read: Option<&str>) -> Result<Option<(String, String)>> {
        let changed: Option<(String, String)> = sqlx::query_as(
            "UPDATE session_documents SET dismissed_at = CASE WHEN ?1 THEN ?2 END \
             WHERE id = ?3 AND kind = ?4 AND (dismissed_at IS NOT NULL) <> ?1 AND (NOT ?1 OR updated_at = ?5) RETURNING session_id, slug",
        )
        .bind(done)
        .bind(now_utc())
        .bind(id)
        .bind(DOC_KIND_USER_ACTION)
        .bind(read)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("marking FOR YOU document {id} done={done}"))?;
        if changed.is_none() {
            let written: Option<String> = sqlx::query_scalar("SELECT updated_at FROM session_documents WHERE id = ? AND kind = ?")
                .bind(id)
                .bind(DOC_KIND_USER_ACTION)
                .fetch_optional(&self.pool)
                .await?;
            anyhow::ensure!(written.is_some(), "document {id} is no FOR YOU document any more");
            anyhow::ensure!(!done || written.as_deref() == read, "it was written again since you read it");
        }
        Ok(changed)
    }

    /// Does `slug` stand as a FOR YOU document the user marked Done?
    pub async fn user_action_is_done(&self, session_id: &str, slug: &str) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT id FROM session_documents WHERE session_id = ? AND slug = ? AND kind = ? AND dismissed_at IS NOT NULL",
        )
        .bind(session_id)
        .bind(slug)
        .bind(DOC_KIND_USER_ACTION)
        .fetch_optional(&self.pool)
        .await?
        .is_some())
    }

    /// Mark only the version copied. A retry can arrive long after the
    /// original read, even after a delete and recreation under the same slug.
    pub async fn mark_session_document_promoted(&self, doc: &SessionDocument, to: &str) -> Result<()> {
        sqlx::query(
            "UPDATE session_documents SET promoted_to = ?, promoted_at = ? \
             WHERE session_id = ? AND slug = ? AND id = ? AND updated_at = ? AND body = ?",
        )
        .bind(to)
        .bind(now_utc())
        .bind(&doc.session_id)
        .bind(&doc.slug)
        .bind(doc.id)
        .bind(&doc.updated_at)
        .bind(&doc.body)
        .execute(&self.pool)
        .await
        .context("marking a session document promoted")?;
        Ok(())
    }

    /// Re-render the handoff FILE of the participant `slug` belongs to, from
    /// the row as it now is (`agents::handoff`: the file is what the
    /// post-compaction hook prints into that participant's context).
    ///
    /// Called by the write and the delete in this file — the ONE choke point
    /// every session-doc write passes through (an agent's write, append or
    /// edit; the reviewer redirect; the user's save or delete; a plugin's), so
    /// no path can leave the file behind the doc and have a stale handoff put
    /// back after a compaction. Also called at spawn, so the file exists (as
    /// the "you have no handoff doc" text) before any doc is written.
    ///
    /// A no-op for a slug that is not a handoff doc and for a storage with no
    /// handoff directory. Best-effort by design: the doc write has already
    /// succeeded, so a failed mirror is logged and never returned.
    pub async fn sync_handoff_file(&self, session_id: &str, slug: &str) {
        self.mirror_handoff_file(session_id, slug, true).await;
    }

    /// Roster changes do not count as an author's handoff update: keep the
    /// reminder and the human-word cutoff, and only replace the host section.
    pub async fn refresh_roster_handoffs(&self, session_id: &str) {
        if self.handoff_dir.is_none() { return; }
        match self.participants_for_session(session_id).await {
            Ok(rows) => for row in rows.iter().filter(|p| p.enabled) {
                self.mirror_handoff_file(session_id, &crate::agents::handoff::doc_slug(&row.slug), false).await;
            },
            Err(e) => tracing::warn!(?e, session_id, "reading roster to refresh handoffs"),
        }
    }

    async fn mirror_handoff_file(&self, session_id: &str, slug: &str, clear_due: bool) {
        let (Some(dir), Some(participant)) =
            (self.handoff_dir.as_deref(), crate::agents::handoff::participant_of(slug))
        else {
            return;
        };
        let Some(path) = crate::agents::handoff::file_path(dir, session_id, participant) else {
            return;
        };
        // A write of the handoff doc is what the mid-turn reminder asked for
        // (B1e): the due file goes, whatever reading wrote it.
        if let Some(due) = crate::agents::handoff::due_path(dir, session_id, participant).filter(|_| clear_due) {
            crate::agents::handoff::clear_due(&due);
        }
        let doc = match self.session_document_by_slug(session_id, slug).await {
            Ok(doc) => doc,
            Err(e) => {
                tracing::warn!(?e, session_id, slug, "reading a handoff doc to mirror it");
                return;
            }
        };
        let mut roster = String::new();
        match self.participants_for_session(session_id).await {
            Ok(rows) if !rows.is_empty() => {
                roster.push_str("\n[bot-hq] Current enabled session roster (host snapshot, refreshed on membership/model changes). This supersedes older roster descriptions; each participant's grants are listed, not granted to you:\n");
                for row in rows.into_iter().filter(|p| p.enabled).take(super::MAX_SESSION_PARTICIPANTS) {
                    let model = match row.model_id.as_deref() {
                        Some(id) => self.get_model(id).await.ok().flatten().map(|m| m.display_name),
                        None => None,
                    };
                    let cap = |s: &str| s[..crate::text::floor_char_boundary(s, 160)].to_string();
                    let entry = serde_json::json!({ "participant": row.slug, "model": model.as_deref().map(cap),
                        "label": row.label.as_deref().map(cap), "mode": row.participation_mode,
                        "capabilities": serde_json::from_str::<serde_json::Value>(&row.capabilities).unwrap_or(serde_json::Value::Null) });
                    roster.push_str(&entry.to_string());
                    roster.push('\n');
                }
            }
            Ok(_) => {},
            Err(e) => tracing::warn!(?e, session_id, "reading current roster for handoff"),
        }
        let text = crate::agents::handoff::render_with_roster(
            session_id,
            participant,
            doc.as_ref().map(|d| (d.body.as_str(), d.updated_at.as_str())),
            &roster,
        );
        if let Err(e) = crate::agents::handoff::write_file(&path, &text) {
            tracing::warn!(?e, path = %path.display(), "writing a handoff file");
        }
        self.sync_gate_results_file(session_id, participant).await;
    }

    /// Write the mid-turn handoff reminder's due file for `participant`
    /// (B1e, `agents::handoff::due_path`): the `handoff-due` hook prints
    /// `text` on every tool call until the participant writes its handoff doc.
    /// Best-effort, like the rendered file.
    pub fn write_handoff_due(&self, session_id: &str, participant: &str, text: &str) {
        let Some(dir) = self.handoff_dir.as_deref() else { return };
        let Some(path) = crate::agents::handoff::due_path(dir, session_id, participant) else { return };
        if let Err(e) = crate::agents::handoff::write_file(&path, text) {
            tracing::warn!(?e, path = %path.display(), "writing a handoff due file");
        }
    }

    /// Remove `participant`'s due file (B1e): its handoff doc was written, or
    /// its context was compacted.
    pub fn clear_handoff_due(&self, session_id: &str, participant: &str) {
        let Some(dir) = self.handoff_dir.as_deref() else { return };
        if let Some(path) = crate::agents::handoff::due_path(dir, session_id, participant) {
            crate::agents::handoff::clear_due(&path);
        }
    }

    fn unposted_path(&self, session_id: &str, participant: &str) -> Option<std::path::PathBuf> {
        crate::agents::handoff::unposted_path(self.handoff_dir.as_deref()?, session_id, participant)
    }

    /// Count characters `participant` wrote that were never posted (feedback
    /// #244, `agents::handoff::unposted_path`). Best-effort, like its two
    /// readers below.
    pub fn add_unposted(&self, session_id: &str, participant: &str, chars: u64) {
        if let Some(path) = self.unposted_path(session_id, participant) {
            crate::agents::handoff::add_unposted(&path, chars);
        }
    }

    /// `participant` starts on `resume`d or, with `None`, on a new
    /// conversation: a count left by the old one, and why its turns were cut,
    /// are dropped, because the new one wrote and had none of it.
    pub fn untold_at_start(&self, session_id: &str, participant: &str, resume: Option<&str>) {
        if resume.is_some() {
            return;
        }
        if let Some(path) = self.unposted_path(session_id, participant) {
            crate::agents::handoff::claim_unposted(&path);
        }
        if let Some(path) = self.turn_cut_path(session_id, participant) {
            crate::agents::turn_cut::clear(&path);
        }
    }

    fn turn_cut_path(&self, session_id: &str, participant: &str) -> Option<std::path::PathBuf> {
        crate::agents::turn_cut::path(self.handoff_dir.as_deref()?, session_id, participant)
    }

    /// bot-hq ended `participant`'s turn (`agents::turn_cut`): its next page
    /// says why.
    pub fn note_turn_cut(&self, session_id: &str, participant: &str, cut: crate::agents::turn_cut::TurnCut) {
        if let Some(path) = self.turn_cut_path(session_id, participant) {
            crate::agents::turn_cut::note(&path, cut);
        }
    }

    /// The cuts not told yet, left in place until a page that tells them lands.
    pub fn turn_cuts(&self, session_id: &str, participant: &str) -> Vec<crate::agents::turn_cut::TurnCut> {
        self.turn_cut_path(session_id, participant)
            .map(|path| crate::agents::turn_cut::peek(&path))
            .unwrap_or_default()
    }

    /// That page landed.
    pub fn settle_turn_cuts(&self, session_id: &str, participant: &str, told: &[crate::agents::turn_cut::TurnCut]) {
        if let Some(path) = self.turn_cut_path(session_id, participant) {
            crate::agents::turn_cut::settle(&path, told);
        }
    }

    /// At boot, before a ring runs: whoever held a turn when the last process
    /// ended had it cut by that. Only where the record shows both — the ring's
    /// holder, which it clears whenever it rests, and a session last seen
    /// working — and never for a paused session, whose holder
    /// [`Storage::carry_pauses_at_boot`] has cleared by then. Returns how many
    /// were noted.
    pub async fn note_turns_cut_by_a_stop(&self) -> Result<usize> {
        let cut: Vec<(String, String)> = sqlx::query_as(
            "SELECT s.id, p.slug FROM sessions s \
               JOIN session_participants p ON p.id = s.current_turn_participant_id AND p.session_id = s.id \
              WHERE s.closed_at IS NULL \
                AND (SELECT a.state FROM activity_events a WHERE a.session_id = s.id \
                      ORDER BY a.id DESC LIMIT 1) IN ('busy', 'cancelling')",
        )
        .fetch_all(&self.pool)
        .await
        .context("reading whose turn the last stop cut")?;
        for (session, participant) in &cut {
            self.note_turn_cut(session, participant, crate::agents::turn_cut::TurnCut::HostStopped);
        }
        Ok(cut.len())
    }

    /// The count not told yet, left in place until a page that tells it lands.
    pub fn unposted(&self, session_id: &str, participant: &str) -> Option<crate::agents::handoff::Unposted> {
        crate::agents::handoff::peek_unposted(&self.unposted_path(session_id, participant)?)
    }

    /// That page landed: what it told is off the count it told of.
    pub fn settle_unposted(&self, session_id: &str, participant: &str, told: &crate::agents::handoff::Unposted) {
        if let Some(path) = self.unposted_path(session_id, participant) {
            crate::agents::handoff::settle_unposted(&path, told);
        }
    }

    /// Remove a session's rendered handoff files — at close, when no
    /// participant is left to be compacted. Best-effort; a reopen re-renders
    /// them at spawn.
    pub fn remove_handoff_files(&self, session_id: &str) {
        let Some(dir) = self.handoff_dir.as_deref() else { return };
        // The same guard `file_path` applies to a session id.
        let Some(probe) = crate::agents::handoff::file_path(dir, session_id, "x") else { return };
        if let Some(session_dir) = probe.parent() {
            if let Err(e) = std::fs::remove_dir_all(session_dir) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(?e, path = %session_dir.display(), "removing a session's handoff files");
                }
            }
        }
    }

    fn document_list_sql() -> String {
        format!(
            "SELECT id, session_id, slug, phase, created_at, updated_at, last_writer, \
             CASE WHEN kind GLOB 'settled:*' THEN NULL ELSE kind END AS kind, \
             octet_length(body) AS bytes FROM session_documents {LIVE_DOCUMENTS} \
             ORDER BY updated_at DESC, phase, id"
        )
    }

    pub async fn session_document_list(&self, session: &str) -> Result<Vec<SessionDocumentSummary>> {
        Ok(sqlx::query_as(&Self::document_list_sql()).bind(session).fetch_all(&self.pool).await?)
    }

    /// Search a session's documents. Optional `query` is a case-insensitive
    /// substring filter across slug + body. Optional `phase` filters to a
    /// specific IPAV phase tag. Ordered newest-first.
    pub async fn session_documents_for(
        &self,
        session_id: &str,
        query: Option<&str>,
        phase: Option<&str>,
    ) -> Result<Vec<SessionDocument>> {
        self.search_session_documents(session_id, query, phase, true).await
    }

    fn document_search_sql(query: bool, phase: bool, include_archives: bool) -> String {
        let source = if include_archives { "WHERE session_id = ?" } else { LIVE_DOCUMENTS };
        let mut sql = format!("SELECT {DOCUMENT_COLUMNS} FROM session_documents {source}");
        if query {
            sql.push_str(" AND (LOWER(slug) LIKE ? ESCAPE '\\' OR LOWER(body) LIKE ? ESCAPE '\\')");
        }
        if phase {
            sql.push_str(" AND phase = ?");
        }
        sql.push_str(" ORDER BY updated_at DESC");
        if !include_archives {
            // The inclusive read visits (session_id, phase, rowid) in that
            // order. Preserve its ties when changing indexes: order decides
            // which bodies fit in an agent's reply.
            sql.push_str(", phase, id");
        }
        sql
    }

    pub(crate) async fn search_session_documents(
        &self, session_id: &str, query: Option<&str>, phase: Option<&str>, include_archives: bool,
    ) -> Result<Vec<SessionDocument>> {
        let like = query.map(crate::storage::like_pattern);
        let sql = Self::document_search_sql(like.is_some(), phase.is_some(), include_archives);
        let mut q = sqlx::query_as::<_, SessionDocument>(&sql).bind(session_id);
        if let Some(l) = like.as_deref() {
            q = q.bind(l).bind(l);
        }
        if let Some(p) = phase {
            q = q.bind(p);
        }
        let rows = q.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// The session's documents changed at or after `since` (an RFC3339-Z
    /// stamp, compared as text like every other cutoff; inclusive, so a change
    /// in the same millisecond as the last digest is repeated rather than
    /// lost), oldest first, without their bodies — the reviewer's turn digest
    /// (feedback #76) lists them. Archived versions (`<slug>@<n>`) are left
    /// out: the replace that made one is already the change on the live slug.
    pub async fn session_documents_changed_since(
        &self,
        session_id: &str,
        since: &str,
    ) -> Result<Vec<SessionDocumentChange>> {
        let rows = sqlx::query_as::<_, SessionDocumentChange>(
            "SELECT slug, phase, last_writer, updated_at, LENGTH(CAST(body AS BLOB)) AS bytes \
             FROM session_documents \
             WHERE session_id = ? AND updated_at >= ? AND slug NOT LIKE '%@%' \
             ORDER BY updated_at ASC",
        )
        .bind(session_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("reading session docs changed since {since} for {session_id}"))?;
        Ok(rows)
    }

    /// Convenience wrapper: all docs tagged with `phase` for `session_id`,
    /// newest-first (the session view's tabs read `session_documents_for`
    /// with a phase filter directly). Test-only since round 7 (2026-08-17):
    /// no production caller — kept as a test seam, not shipped.
    #[cfg(test)]
    pub async fn session_documents_for_phase(
        &self,
        session_id: &str,
        phase: &str,
    ) -> Result<Vec<SessionDocument>> {
        self.session_documents_for(session_id, None, Some(phase))
            .await
    }

    /// Numeric order, independent of display sorting and creation timestamps.
    pub async fn session_document_archive_slots(&self, session_id: &str, slug: &str) -> Result<Vec<u64>> {
        let mut conn = self.pool.acquire().await?;
        Ok(Self::archive_versions_on(&mut conn, session_id, slug).await?
            .into_iter().map(|(n, _)| n).collect())
    }

    async fn archive_versions_on(
        conn: &mut sqlx::SqliteConnection, session_id: &str, slug: &str,
    ) -> Result<Vec<(u64, i64)>> {
        let prefix = format!("{slug}@");
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, slug FROM session_documents WHERE session_id = ? AND instr(slug, ?) = 1"
        ).bind(session_id).bind(&prefix).fetch_all(conn).await?;
        let mut versions: Vec<_> = rows.into_iter().filter_map(|(id, name)| {
            let n = name.strip_prefix(&prefix)?;
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| (n.parse().unwrap_or(u64::MAX), id))
        }).collect();
        versions.sort_unstable();
        Ok(versions)
    }

    /// A reader following an expired citation needs the first revision it
    /// can still request. Unknown names and future numbers remain absent.
    pub(crate) async fn document_for_read(&self, session: &str, name: &str) -> Result<Option<SessionDocument>> {
        let doc = self.session_document_by_slug(session, name).await?;
        if doc.is_none() {
            if let Some((slug, number)) = name.rsplit_once('@') {
                if let Ok(n) = number.parse::<u64>() {
                    if n > 0 && n.to_string() == number {
                        if let Some(first) = self.session_document_archive_slots(session, slug).await?.first() {
                            if n < *first {
                                anyhow::bail!("This archived version was dropped. The oldest kept is {slug}@{first}.");
                            }
                        }
                    }
                }
            }
        }
        Ok(doc)
    }

    /// Delete only the custom document the user saw. ID catches a reused
    /// name, text catches writes that share a timestamp. A missing row
    /// returns false. A different version or phase document is refused.
    pub async fn delete_session_document(
        &self, session_id: &str, slug: &str, opened: (i64, String, String),
    ) -> Result<bool> {
        let mut tx = self.fenced_writer().await?;
        let res = sqlx::query(
            "DELETE FROM session_documents WHERE session_id = ? AND slug = ? AND phase IS NULL \
             AND id = ? AND updated_at = ? AND body = ?",
        )
        .bind(session_id)
        .bind(slug)
        .bind(opened.0)
        .bind(opened.1)
        .bind(opened.2)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("delete session_documents session={session_id} slug={slug}"))?;
        let deleted = res.rows_affected() > 0;
        if !deleted {
            // Classify the miss under the same writer lock, without reading the text again.
            let remaining: Option<(Option<String>,)> = sqlx::query_as(
                "SELECT phase FROM session_documents WHERE session_id = ? AND slug = ?",
            ).bind(session_id).bind(slug).fetch_optional(&mut *tx).await?;
            match remaining {
                Some((Some(phase),)) => anyhow::bail!("`{slug}` is a phase document ({phase}) and cannot be deleted"),
                Some((None,)) => anyhow::bail!("This document was written again. Reopen it and read it before deleting it."),
                None => {}
            }
        }
        tx.commit().await?;
        if deleted {
            self.sync_handoff_file(session_id, slug).await;
        }
        Ok(deleted)
    }

    /// Fetch one document by (session_id, slug). None when not found.
    pub async fn session_document_by_slug(
        &self,
        session_id: &str,
        slug: &str,
    ) -> Result<Option<SessionDocument>> {
        let row = sqlx::query_as::<_, SessionDocument>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM session_documents \
             WHERE session_id = ? AND slug = ?"
        ))
        .bind(session_id)
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }
}

#[cfg(test)]
mod session_doc_tests {
    use super::*;

    #[tokio::test]
    async fn project_document_page_picks_ids_from_a_covering_index() {
        use sqlx::Row;
        let db = Storage::memory().await.unwrap();
        let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {PROJECT_DOCUMENT_PAGE}"))
            .bind("[\"one\",\"two\"]")
            .bind(Some("now"))
            .bind(7)
            .bind(201)
            .fetch_all(db.pool())
            .await
            .unwrap();
        let details: Vec<String> = plan.iter().map(|row| row.get("detail")).collect();
        assert!(details.iter().any(|line| line.contains("COVERING INDEX session_documents_project_page")), "{details:?}");
    }

    async fn assert_index_filter(s: &Storage, sql: &str) {
        use sqlx::Row;
        let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}")).fetch_all(s.pool()).await.unwrap();
        let details: Vec<_> = plan.iter().map(|r| r.get::<String, _>(3)).collect();
        eprintln!("{details:?}");
        assert!(details.iter().any(|d| d.contains("USING INDEX sqlite_autoindex_session_documents_1")));

        // DeferredSeek doesn't visit the table until the first table Column.
        // The index supplies slug (column 1) and can skip straight to Next.
        let program = sqlx::query(&format!("EXPLAIN {sql}")).fetch_all(s.pool()).await.unwrap();
        let op = |i: usize| program[i].get::<&str, _>("opcode");
        let arg = |i: usize, name: &str| program[i].get::<i64, _>(name);
        let seek = (0..program.len()).find(|&i| op(i) == "DeferredSeek").unwrap();
        let index = arg(seek, "p1");
        let table = arg(seek, "p3");
        let read = (0..program.len()).find(|&i| op(i) == "Column" && arg(i, "p1") == table).unwrap();
        assert!((seek..read).any(|i| op(i) == "Column" && arg(i, "p1") == index && arg(i, "p2") == 1));
        assert!((seek..read).any(|i| {
            let dest = arg(i, "p2") as usize;
            op(i) == "Gt" && dest > read && op(dest) == "Next" && arg(dest, "p1") == index
        }));
    }

    #[tokio::test]
    async fn document_search_rejects_archives_in_the_index() {
        let s = Storage::memory().await.unwrap();
        for (query, phase) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_index_filter(&s, &Storage::document_search_sql(query, phase, false)).await;
        }
    }

    #[tokio::test]
    async fn document_search_matches_the_inclusive_read_filtered_in_memory() {
        let s = Storage::memory().await.unwrap();
        let session = "sample";
        s.create_session(session, "test", None).await.unwrap();
        for (slug, phase) in [
            ("plan", Some("plan")), ("z", None), ("a", None), ("apply", Some("apply")),
            ("plan@1", None), ("plan@2", Some("plan")), ("a@1@2", None), ("a@1x", None),
            ("a@１", None), ("a@1\0", None), ("a\0@1", None), ("plan-eyes", Some("plan")),
        ] {
            let text = if slug == "z" { "skipped" } else { "Needle %_" };
            s.upsert_session_document(session, slug, text, phase).await.unwrap();
        }
        sqlx::query("UPDATE session_documents SET updated_at = 'same'").execute(s.pool()).await.unwrap();
        for query in [None, Some("NEEDLE"), Some("%_"), Some("plan"), Some("missing")] {
            for phase in [None, Some("plan")] {
                let mut expected = s.session_documents_for(session, query, phase).await.unwrap();
                expected.retain(|d| !crate::signaling::is_archive_slug(&d.slug));
                let actual = s.search_session_documents(session, query, phase, false).await.unwrap();
                assert_eq!(serde_json::to_value(actual).unwrap(), serde_json::to_value(expected).unwrap());
            }
        }
    }

    #[tokio::test]
    async fn document_list_rejects_archives_in_the_index() {
        let s = Storage::memory().await.unwrap();
        assert_index_filter(&s, &Storage::document_list_sql()).await;
    }

    #[tokio::test]
    async fn document_list_matches_live_names_and_metadata() {
        let s = Storage::memory().await.unwrap();
        let session = "sample";
        s.create_session(session, "test", None).await.unwrap();
        s.create_session("other", "test", None).await.unwrap();
        s.upsert_session_document("other", "outside", "text", None).await.unwrap();
        let names = ["phase", "draft", "a@1", "a@", "a@1b", "a@1@02", "@0", "a@９", "a\0@1",
            "a@1\0", "a@1@b", "a@000000000000000000000000000000001"];
        for (i, slug) in names.iter().enumerate() {
            sqlx::query("INSERT INTO session_documents \
                (session_id,slug,body,created_at,updated_at,phase,kind,last_writer) VALUES (?,?,?,?,?,?,?,?)")
                .bind(session).bind(slug).bind("猫\0a").bind("start").bind(format!("{i:02}"))
                .bind((i == 0).then_some("plan")).bind(if i == 1 { "user_action" } else { "settled:1" })
                .bind("writer").execute(s.pool()).await.unwrap();
        }
        let list = s.session_document_list(session).await.unwrap();
        let expected: Vec<_> = names.into_iter().rev().filter(|n| !crate::signaling::is_archive_slug(n)).collect();
        assert_eq!(list.iter().map(|d| d.slug.as_str()).collect::<Vec<_>>(), expected);
        for d in list {
            let row = s.session_document_by_slug(session, &d.slug).await.unwrap().unwrap();
            assert_eq!(serde_json::to_value(&d).unwrap(), serde_json::json!({
                "id": row.id, "session_id": session, "slug": d.slug,
                "phase": (d.slug == "phase").then_some("plan"), "kind": (d.slug == "draft").then_some("user_action"),
                "created_at": "start", "updated_at": d.updated_at, "last_writer": "writer", "bytes": 5
            }));
        }
    }

    /// Run explicitly with --ignored --nocapture. Compare command payloads
    /// on the same migrated file without putting a timing threshold on CI.
    #[tokio::test]
    #[ignore = "large document read measurement"]
    async fn document_list_measurement() {
        use crate::tauri_cmd::docs::SessionDocumentView;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let s = Storage::file_for_test(dir.path()).await;
        let session = "sample";
        s.create_session(session, "test", None).await.unwrap();
        let mut tx = s.pool().begin().await.unwrap();
        let small = "x".repeat(30 * 1024);
        let log = "y".repeat(4 * 1024 * 1024);
        for i in 0..1900 {
            let name = if i < 10 { "driver-log".to_owned() } else { format!("doc-{}", i / 10) };
            let slug = if i % 10 == 0 { name } else { format!("{name}@{}", i % 10) };
            sqlx::query("INSERT INTO session_documents (session_id,slug,body,created_at,updated_at,last_writer) \
                VALUES (?,?,?,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z','writer')")
                .bind(session).bind(slug).bind(if i == 0 { &log } else { &small })
                .execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let mut times = [Vec::new(), Vec::new()];
        let mut bytes = [0; 2];
        for run in 0..=5 {
            for path in [run % 2, 1 - run % 2] {
                let start = Instant::now();
                let (elapsed, size) = if path == 0 {
                    let rows = s.session_documents_for(session, None, None).await.unwrap();
                    let elapsed = start.elapsed();
                    assert_eq!(rows.len(), 1900);
                    let views: Vec<_> = rows.into_iter().map(SessionDocumentView::from).collect();
                    (elapsed, serde_json::to_vec(&views).unwrap().len())
                } else {
                    let rows = s.session_document_list(session).await.unwrap();
                    let elapsed = start.elapsed();
                    assert_eq!(rows.len(), 190);
                    (elapsed, serde_json::to_vec(&rows).unwrap().len())
                };
                if run > 0 { times[path].push(elapsed); }
                bytes[path] = size;
            }
        }
        for t in &mut times { t.sort(); }
        eprintln!("body bytes {}, median full {:?}, list {:?}, JSON bytes full {}, list {}",
            log.len() + 1899 * small.len(), times[0][2], times[1][2], bytes[0], bytes[1]);
        assert!(bytes[1] < bytes[0] / 100);
        for name in ["doc-1", "driver-log"] {
            let row = s.document_for_read(session, name).await.unwrap().unwrap();
            let one = serde_json::to_vec(&SessionDocumentView::from(row)).unwrap().len();
            eprintln!("list + {name}: {} bytes", bytes[1] + one);
        }
    }

    #[tokio::test]
    async fn delete_session_document_checks_id_time_and_whole_text() {
        let db = Storage::memory().await.unwrap();
        let session = "sample";
        db.create_session(session, "test", None).await.unwrap();
        db.upsert_session_document(session, "note", "new", None).await.unwrap();
        let row = db.session_document_by_slug(session, "note").await.unwrap().unwrap();
        for (id, at, text) in [
            (row.id + 1, row.updated_at.as_str(), "new"),
            (row.id, "earlier", "new"),
            (row.id, row.updated_at.as_str(), "old"),
        ] {
            let err = db.delete_session_document(session, "note", (id, at.into(), text.into())).await.unwrap_err();
            assert!(err.to_string().contains("written again"));
            assert_eq!(db.session_document_by_slug(session, "note").await.unwrap().unwrap().body, "new");
        }
    }

    /// A phase document stays in place. A missing custom document returns false.
    #[tokio::test]
    async fn delete_session_document_removes_custom_docs_and_never_phase_docs() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        s.upsert_session_document("s1", "checklist", "- [ ] a", None).await.unwrap();
        s.upsert_session_document("s1", "plan", "the plan", Some("plan")).await.unwrap();
        let doc = s.session_document_by_slug("s1", "checklist").await.unwrap().unwrap();
        let opened = (doc.id, doc.updated_at, doc.body);
        assert!(s.delete_session_document("s1", "checklist", opened.clone()).await.unwrap());
        assert!(s.session_document_by_slug("s1", "checklist").await.unwrap().is_none());
        let plan = s.session_document_by_slug("s1", "plan").await.unwrap().unwrap();
        assert!(s.delete_session_document("s1", "plan", (plan.id, plan.updated_at, plan.body)).await.is_err());
        assert!(s.session_document_by_slug("s1", "plan").await.unwrap().is_some());
        assert!(!s.delete_session_document("s1", "checklist", opened.clone()).await.unwrap(), "gone is gone");
        // Scoped to the session.
        s.create_session("s2", "t", None).await.unwrap();
        s.upsert_session_document("s2", "checklist", "other", None).await.unwrap();
        assert!(!s.delete_session_document("s1", "checklist", opened).await.unwrap());
        assert!(s.session_document_by_slug("s2", "checklist").await.unwrap().is_some());
    }

    /// The wire for the handoff mirror: every write and delete of a
    /// `handoff-<participant>` doc re-renders that participant's file, which is
    /// what the post-compaction hook prints. Deleting either `sync_handoff_file`
    /// call in this file turns this red. Other slugs, and the archived versions
    /// a replace leaves behind, write no file.
    #[tokio::test]
    async fn every_write_and_delete_of_a_handoff_doc_re_renders_its_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::agents::handoff::dir_under(tmp.path());
        let s = Storage::memory().await.unwrap().with_handoff_dir(dir.clone());
        s.create_session("s1", "t", None).await.unwrap();
        let file = crate::agents::handoff::file_path(&dir, "s1", "hands").unwrap();
        let read = || std::fs::read_to_string(&file).unwrap();

        // Spawn renders the file before any doc exists.
        s.sync_handoff_file("s1", "handoff-hands").await;
        assert_eq!(crate::agents::handoff::injected_doc(&read()), Some(false), "the no-doc text");

        s.upsert_session_document("s1", "handoff-hands", "Standing order: gate every read.", None)
            .await
            .unwrap();
        assert_eq!(crate::agents::handoff::injected_doc(&read()), Some(true));
        assert!(read().contains("Standing order: gate every read."));

        // A rewrite replaces what the file says.
        s.upsert_session_document("s1", "handoff-hands", "The order was lifted at 12:00Z.", None)
            .await
            .unwrap();
        assert!(read().contains("The order was lifted at 12:00Z."));
        assert!(!read().contains("gate every read"), "a stale handoff must not be put back");

        // The user deleting the doc takes the file back to the no-doc text.
        let d = s.session_document_by_slug("s1", "handoff-hands").await.unwrap().unwrap();
        assert!(s.delete_session_document("s1", "handoff-hands", (d.id, d.updated_at, d.body)).await.unwrap());
        assert_eq!(crate::agents::handoff::injected_doc(&read()), Some(false));

        // Not handoff docs: nothing is written for them.
        for slug in ["plan", "handoff-eyes@1", "eyes-handoff"] {
            s.upsert_session_document("s1", slug, "x", None).await.unwrap();
        }
        let files: Vec<String> = std::fs::read_dir(dir.join("s1"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(files, vec!["hands.md".to_string()], "only the one participant's file");

        // Close removes the session's files; a storage with no directory mirrors nothing.
        s.remove_handoff_files("s1");
        assert!(!dir.join("s1").exists());
        let plain = Storage::memory().await.unwrap();
        plain.create_session("s1", "t", None).await.unwrap();
        plain.upsert_session_document("s1", "handoff-hands", "x", None).await.unwrap();
        plain.remove_handoff_files("s1");
    }

    #[tokio::test]
    async fn conditional_notes_save_archives_the_exact_previous_body_in_the_writer() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "test", None).await.unwrap();
        s.upsert_session_document("s1","notes@99","earlier", None).await.unwrap();
        s.upsert_session_document("s1","notes","old", None).await.unwrap();
        let current = s.session_document_by_slug("s1","notes").await.unwrap().unwrap();
        let expected = Some((current.updated_at.as_str(), "old"));
        assert!(s.write_session_document_if("s1","notes",expected,"new","notes").await.unwrap());
        assert!(!s.write_session_document_if("s1","notes",expected,"stale","notes").await.unwrap());
        assert_eq!(s.session_document_archive_slots("s1","notes").await.unwrap(), vec![99, 100]);
        assert_eq!(s.session_document_by_slug("s1","notes@100").await.unwrap().unwrap().body, "old");
    }

    /// The archive-slot read is one query and reads only THIS slug's numbered
    /// archives (round 10): a slug with a LIKE metacharacter is matched
    /// literally, a non-numeric suffix is ignored, and a sibling slug that
    /// shares a prefix is not counted.
    #[tokio::test]
    async fn archive_slots_are_read_in_one_query_for_this_slug_only() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        for slug in ["plan@1", "plan@3", "plan@final", "plan_v2@2", "planning@1", "plan"] {
            s.upsert_session_document("s1", slug, "x", None).await.unwrap();
        }
        assert_eq!(s.session_document_archive_slots("s1", "plan").await.unwrap(), vec![1, 3]);
        assert_eq!(s.session_document_archive_slots("s1", "plan_v2").await.unwrap(), vec![2]);
        assert!(s.session_document_archive_slots("s1", "apply").await.unwrap().is_empty());
        assert!(
            s.session_document_archive_slots("s2", "plan").await.unwrap().is_empty(),
            "another session's archives are not this session's"
        );
    }

    /// `%` and `_` in a search are LITERALS (round 8, N3): the pattern is
    /// escaped and every `LIKE` carries `ESCAPE '\\'`. Before this a search for
    /// `_` matched every document and `foo_bar` matched `fooXbar`.
    #[tokio::test]
    async fn a_search_for_a_wildcard_character_matches_it_literally() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        s.upsert_session_document("s1", "a", "progress 100% done", None).await.unwrap();
        s.upsert_session_document("s1", "b", "snake_case names", None).await.unwrap();
        s.upsert_session_document("s1", "c", "snakeXcase names", None).await.unwrap();
        s.upsert_session_document("s1", "d", "plain prose", None).await.unwrap();
        let slugs = |docs: Vec<SessionDocument>| {
            let mut v: Vec<String> = docs.into_iter().map(|d| d.slug).collect();
            v.sort();
            v
        };
        assert_eq!(slugs(s.session_documents_for("s1", Some("%"), None).await.unwrap()), vec!["a"]);
        assert_eq!(slugs(s.session_documents_for("s1", Some("snake_case"), None).await.unwrap()), vec!["b"]);
        assert_eq!(slugs(s.session_documents_for("s1", Some("_"), None).await.unwrap()), vec!["b"]);
        assert_eq!(slugs(s.session_documents_for("s1", Some("names"), None).await.unwrap()), vec!["b", "c"]);
        assert_eq!(crate::storage::like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    }

    async fn seeded() -> (Storage, &'static str, &'static str) {
        let s = Storage::memory().await.unwrap();
        s.create_session("sess-a", "a", None).await.unwrap();
        s.create_session("sess-b", "b", None).await.unwrap();
        (s, "sess-a", "sess-b")
    }

    #[tokio::test]
    async fn upsert_then_read_by_slug() {
        let (s, a, _) = seeded().await;
        let id = s
            .upsert_session_document(a, "plan-v1", "first body", None)
            .await
            .unwrap();
        assert!(id > 0);
        let doc = s
            .session_document_by_slug(a, "plan-v1")
            .await
            .unwrap()
            .expect("doc should exist");
        assert_eq!(doc.slug, "plan-v1");
        assert_eq!(doc.body, "first body");
        assert_eq!(doc.session_id, "sess-a");
    }

    #[tokio::test]
    async fn upsert_is_idempotent_overwrites_body() {
        let (s, a, _) = seeded().await;
        let id1 = s
            .upsert_session_document(a, "findings", "v1", None)
            .await
            .unwrap();
        let id2 = s
            .upsert_session_document(a, "findings", "v2", None)
            .await
            .unwrap();
        assert_eq!(id1, id2, "same slug should return same row id");
        let doc = s
            .session_document_by_slug(a, "findings")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(doc.body, "v2");
        // Only one row total for this slug.
        let all = s.session_documents_for(a, None, None).await.unwrap();
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn search_filters_by_query_across_slug_and_body() {
        let (s, a, _) = seeded().await;
        s.upsert_session_document(a, "plan-v1", "rewrites broadcast.rs", None)
            .await
            .unwrap();
        s.upsert_session_document(a, "findings-perf", "irrelevant", None)
            .await
            .unwrap();
        let hits_slug = s
            .session_documents_for(a, Some("plan"), None)
            .await
            .unwrap();
        assert_eq!(hits_slug.len(), 1);
        assert_eq!(hits_slug[0].slug, "plan-v1");
        let hits_body = s
            .session_documents_for(a, Some("broadcast"), None)
            .await
            .unwrap();
        assert_eq!(hits_body.len(), 1);
        assert_eq!(hits_body[0].slug, "plan-v1");
        let no_query = s.session_documents_for(a, None, None).await.unwrap();
        assert_eq!(no_query.len(), 2);
    }

    #[tokio::test]
    async fn docs_are_isolated_per_session() {
        let (s, a, b) = seeded().await;
        s.upsert_session_document(a, "plan", "for a", None)
            .await
            .unwrap();
        let in_b = s.session_documents_for(b, None, None).await.unwrap();
        assert!(in_b.is_empty(), "session B sees no docs from A: {in_b:?}");
        let read_in_b = s.session_document_by_slug(b, "plan").await.unwrap();
        assert!(read_in_b.is_none(), "session B can't read A's slug");
    }

    #[tokio::test]
    async fn unknown_slug_returns_none() {
        let (s, a, _) = seeded().await;
        let row = s
            .session_document_by_slug(a, "nope")
            .await
            .unwrap();
        assert!(row.is_none());
    }

    #[tokio::test]
    async fn phase_filter_returns_only_matching_docs() {
        let (s, a, _) = seeded().await;
        s.upsert_session_document(a, "plan-v1", "x", Some("plan"))
            .await
            .unwrap();
        s.upsert_session_document(a, "find-1", "y", Some("investigate"))
            .await
            .unwrap();
        s.upsert_session_document(a, "scratch", "z", None)
            .await
            .unwrap();
        let plans = s.session_documents_for_phase(a, "plan").await.unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].slug, "plan-v1");
        assert_eq!(plans[0].phase.as_deref(), Some("plan"));
        let all = s.session_documents_for(a, None, None).await.unwrap();
        assert_eq!(all.len(), 3, "no filter returns all docs including untagged");
    }

    #[tokio::test]
    async fn upsert_overwrites_phase() {
        let (s, a, _) = seeded().await;
        s.upsert_session_document(a, "doc", "v1", Some("plan"))
            .await
            .unwrap();
        s.upsert_session_document(a, "doc", "v2", Some("apply"))
            .await
            .unwrap();
        let doc = s
            .session_document_by_slug(a, "doc")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(doc.body, "v2");
        assert_eq!(doc.phase.as_deref(), Some("apply"));
    }

    #[tokio::test]
    async fn upsert_returns_real_row_id_after_autoincrement_bump() {
        // Regression: a rewrite (DO UPDATE branch) used to return the bumped
        // AUTOINCREMENT value from `last_insert_rowid()` instead of the real
        // row id. Insert two docs (bumping the sequence), then rewrite the
        // first — the returned id must be the first doc's real id.
        let (s, a, _) = seeded().await;
        let id_a = s
            .upsert_session_document(a, "doc-a", "v1", None)
            .await
            .unwrap();
        let id_b = s
            .upsert_session_document(a, "doc-b", "v1", None)
            .await
            .unwrap();
        assert_ne!(id_a, id_b);
        let id_a2 = s
            .upsert_session_document(a, "doc-a", "v2", None)
            .await
            .unwrap();
        assert_eq!(
            id_a2, id_a,
            "rewrite must return doc-a's real id, not a bumped autoincrement value"
        );
        let doc = s
            .session_document_by_slug(a, "doc-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(doc.id, id_a);
        assert_eq!(doc.body, "v2");
    }
}

/// One document a participant wrote for the user to act on (`kind =
/// user_action`), with its session's title — a row of the FOR YOU list.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserActionDoc {
    pub id: i64,
    pub session_id: String,
    pub title: String,
    pub slug: String,
    pub updated_at: String,
    pub done: bool,
    /// The body's first 4,096 characters: enough for its first line. Of a
    /// script whose first command comes later, that command alone. The whole
    /// is [`Storage::user_action_body`].
    pub body: String,
}

/// How many characters of a document's body the FOR YOU list reads.
const OPENING_CHARS: usize = 4096;

/// How a document opens: its first line that says something and, when it is a
/// script (it opens with `#!` or a code fence), its first command, which is
/// `Some(None)` when it has none.
fn opening(body: &str) -> (&str, Option<Option<&str>>) {
    let fence = |l: &str| l.starts_with("```") || l.starts_with("~~~");
    let mut lines = body.lines().map(str::trim).filter(|l| !l.is_empty()).peekable();
    let fenced = lines.next_if(|l| fence(l)).is_some_and(|l| !matches!(l[3..].trim(), "md" | "markdown"));
    let first = lines.peek().copied().unwrap_or("");
    let command = (fenced || first.starts_with("#!")).then(|| lines.find(|l| !(l.starts_with('#') || l.starts_with("set -") || fence(l))));
    (first, command)
}

/// `line`, cut at 200 bytes on a character boundary.
fn list_line(line: &str) -> &str {
    &line[..crate::text::floor_char_boundary(line, 200)]
}

impl UserActionDoc {
    /// The body's first line that says what it is, cut at 200 bytes on a
    /// character boundary — what the FOR YOU list shows of a document. In a
    /// script (it opens with `#!` or a code fence) that is its first command:
    /// the shebang, comments and `set -…` are passed over, unless there is
    /// nothing else.
    pub fn first_line(&self) -> &str {
        let (first, command) = opening(&self.body);
        list_line(command.flatten().unwrap_or(first))
    }

    /// Whether `body` was cut before its script's first command, or in it.
    fn cut_before_its_command(&self) -> bool {
        let (_, command) = opening(&self.body);
        command.is_some_and(|command| command.is_none_or(|command| self.body.trim_end().ends_with(command)))
            && self.body.chars().count() >= OPENING_CHARS
    }
}

/// Which order a page of FOR YOU documents is in, newest first, and the row it
/// follows (`None` for the first page).
#[derive(Debug, Clone, Copy)]
pub enum UserActionPage<'a> {
    /// As they were first written: `app_control action_items`.
    ById(Option<i64>),
    /// As they were last written, the time Relay's Day shows: `(updated_at, id)`.
    ByWritten(Option<(&'a str, i64)>),
}

impl Storage {
    /// The FOR YOU documents of open, unarchived sessions: up to `limit` rows
    /// of `page`, only the done or only the open ones when `done` says which.
    /// The one read behind `app_control action_items` and Relay's Day; an
    /// archived version's slug is the caller's to drop.
    pub async fn user_action_docs_page(
        &self,
        page: UserActionPage<'_>,
        done: Option<bool>,
        limit: i64,
    ) -> Result<Vec<UserActionDoc>> {
        let (after, order, at, id) = match page {
            UserActionPage::ById(id) => ("?3 IS NULL OR d.id < ?3", "d.id DESC", None, id),
            UserActionPage::ByWritten(row) => (
                "?3 IS NULL OR (d.updated_at, d.id) < (?2, ?3)",
                "d.updated_at DESC, d.id DESC",
                row.map(|(at, _)| at),
                row.map(|(_, id)| id),
            ),
        };
        let mut docs: Vec<UserActionDoc> = sqlx::query_as(&format!(
            "SELECT d.id, d.session_id, s.title, d.slug, d.updated_at, d.dismissed_at IS NOT NULL AS done, \
                    substr(d.body, 1, {OPENING_CHARS}) AS body \
             FROM session_documents d JOIN sessions s ON s.id = d.session_id \
             WHERE d.kind = ?1 AND s.closed_at IS NULL AND s.archived = 0 AND ({after}) \
               AND (?4 IS NULL OR (d.dismissed_at IS NOT NULL) = ?4) \
             ORDER BY {order} LIMIT ?5"
        ))
        .bind(DOC_KIND_USER_ACTION)
        .bind(at)
        .bind(id)
        .bind(done)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("read the user_action documents")?;
        for doc in docs.iter_mut().filter(|doc| doc.cut_before_its_command()) {
            let Some((_, whole)) = self.user_action_body(doc.id).await? else { continue };
            if let (_, Some(Some(command))) = opening(&whole) {
                doc.body = list_line(command).to_string();
            }
        }
        Ok(docs)
    }

    /// One FOR YOU document of an open, unarchived session, whole:
    /// `(updated_at, body)`. `None` when `id` names none.
    pub async fn user_action_body(&self, id: i64) -> Result<Option<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT d.updated_at, d.body FROM session_documents d JOIN sessions s ON s.id = d.session_id \
             WHERE d.id = ? AND d.kind = ? AND s.closed_at IS NULL AND s.archived = 0",
        )
        .bind(id)
        .bind(DOC_KIND_USER_ACTION)
        .fetch_optional(&self.pool)
        .await
        .context("read a user_action document")?)
    }

    /// Every FOR YOU document of open, unarchived sessions as `(slug, done)`,
    /// for the counts (archived versions are the caller's to drop, as above).
    pub async fn user_action_slugs(&self) -> Result<Vec<(String, bool)>> {
        Ok(sqlx::query_as(
            "SELECT d.slug, d.dismissed_at IS NOT NULL FROM session_documents d JOIN sessions s ON s.id = d.session_id \
             WHERE d.kind = ? AND s.closed_at IS NULL AND s.archived = 0",
        )
        .bind(DOC_KIND_USER_ACTION)
        .fetch_all(&self.pool)
        .await
        .context("count the user_action documents")?)
    }
}

#[cfg(test)]
mod first_line_tests {
    use super::{UserActionDoc, UserActionPage, DOC_KIND_USER_ACTION, OPENING_CHARS};
    use crate::storage::Storage;

    /// A script shows its first command also behind a header longer than what
    /// the list reads of a document, and whole when that cut falls in it.
    #[tokio::test]
    async fn a_script_with_a_long_header_shows_its_first_command() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "one", None).await.unwrap();
        let header = |chars: usize| format!("#!/bin/sh\n# {}\n", "x".repeat(chars - 13));
        assert_eq!(header(100).chars().count(), 100);
        let command = "git push origin main";
        for (slug, body) in [
            ("in-it", format!("{}{command}\necho done", header(OPENING_CHARS - 8))),
            ("before-it", format!("{}set -e\n{command}\necho done", header(OPENING_CHARS * 2))),
            ("none", header(OPENING_CHARS * 2)),
            ("prose", format!("{command}\n{}", "x".repeat(OPENING_CHARS * 2))),
        ] {
            s.upsert_session_document("s1", slug, &body, None).await.unwrap();
            s.set_session_document_kind("s1", slug, Some(DOC_KIND_USER_ACTION)).await.unwrap();
        }
        let listed = s.user_action_docs_page(UserActionPage::ById(None), None, 10).await.unwrap();
        let shown: Vec<_> = listed.iter().map(|d| (d.slug.as_str(), d.first_line())).collect();
        assert_eq!(shown, [("prose", command), ("none", "#!/bin/sh"), ("before-it", command), ("in-it", command)]);
    }

    #[test]
    fn a_documents_first_line_is_what_it_says_and_a_scripts_its_first_command() {
        let first = |body: &str| {
            let doc = UserActionDoc {
                id: 1,
                session_id: "s".into(),
                title: "t".into(),
                slug: "d".into(),
                updated_at: "t".into(),
                done: false,
                body: body.into(),
            };
            doc.first_line().to_string()
        };
        assert_eq!(first("\n  # Deploy\nrun this"), "# Deploy", "a heading is no comment");
        assert_eq!(first("#!/bin/bash\n# what it does\nset -euo pipefail\n\ngit push"), "git push");
        assert_eq!(first("```sh\n# first\nmake deploy\n```"), "make deploy");
        assert_eq!(first("```markdown\n# Title\ntext\n```"), "# Title");
        assert_eq!(first("#!/bin/sh\n# only this"), "#!/bin/sh");
        assert_eq!(first(" \n"), "");
    }
}
