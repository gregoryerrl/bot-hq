//! A Driver's read on a card that waits on the user: what it would pick and
//! why (`bridge::card_note`). The note is the call's own row of the
//! application audit, its text in the row's detail; the card's row is never
//! touched, so its hash stays what an answer is claimed by. Nothing here is
//! read for the asking session's agents.

use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The audit operation a note is recorded under.
pub const CARD_NOTE: &str = "note";

/// One Driver's read on an open card, for the user's eyes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct CardNote {
    pub choice_id: String,
    /// The session of the Driver that wrote it; it may be closed since.
    pub session_id: String,
    pub session_title: Option<String>,
    pub slug: String,
    pub at: String,
    /// One of the card's options, when it names one.
    pub pick: Option<String>,
    pub text: String,
    /// The card says something else now than when this was written.
    pub outdated: bool,
}

/// What a note is checked against, read on the connection that writes it.
#[derive(Debug, sqlx::FromRow)]
pub struct NotedCard {
    pub session_id: String,
    pub status: String,
    prompt: String,
    pub options_json: Option<String>,
    command_text: Option<String>,
    body_sha256: Option<String>,
}

/// What a card says, as one hash: the note is about these words. `prompt` is
/// the text the note's writer read; the line a promotion appends about the
/// reviewer's read (`promote_queued_gate_for_body`) changes nothing of it.
fn card_words(prompt: &str, options: Option<&str>, command: Option<&str>, body: Option<&str>) -> String {
    let words = serde_json::json!([prompt, options, command, body]).to_string();
    format!("{:x}", Sha256::digest(words.as_bytes()))
}

#[derive(sqlx::FromRow)]
struct NoteRow {
    choice_id: String,
    source_session: String,
    source_participant: i64,
    source_slug: String,
    title: Option<String>,
    started_at: String,
    detail: String,
    prompt: String,
    options_json: Option<String>,
    command_text: Option<String>,
    body_sha256: Option<String>,
}

impl Storage {
    pub async fn noted_card_on(conn: &mut sqlx::SqliteConnection, choice_id: &str) -> Result<Option<NotedCard>> {
        Ok(sqlx::query_as("SELECT session_id, status, prompt, options_json, command_text, body_sha256 FROM session_tray WHERE choice_id = ?")
            .bind(choice_id)
            .fetch_optional(&mut *conn)
            .await?)
    }

    /// Writes the note into the audit row of the call that brought it.
    pub async fn write_card_note_on(
        conn: &mut sqlx::SqliteConnection,
        audit: i64,
        choice_id: &str,
        card: &NotedCard,
        pick: Option<&str>,
        text: &str,
    ) -> Result<()> {
        let about = card_words(&card.prompt, card.options_json.as_deref(), card.command_text.as_deref(), card.body_sha256.as_deref());
        let detail = serde_json::json!({"choice_id": choice_id, "pick": pick, "text": text, "card_sha256": about, "prompt_bytes": card.prompt.len()});
        let written = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND operation = ? AND outcome = 'started'")
            .bind(detail.to_string())
            .bind(audit)
            .bind(CARD_NOTE)
            .execute(&mut *conn)
            .await?;
        anyhow::ensure!(written.rows_affected() == 1, "the note's audit row is gone");
        Ok(())
    }

    /// The notes on the cards that wait on the user, of one session or of all.
    pub async fn card_notes_pending(&self, session_id: Option<&str>) -> Result<Vec<CardNote>> {
        self.card_notes("t.status = 'pending' AND (?1 IS NULL OR t.session_id = ?1)", session_id).await
    }

    /// The notes on one card, waiting on the user or for its reviewer.
    pub async fn card_notes_on(&self, choice_id: &str) -> Result<Vec<CardNote>> {
        self.card_notes("t.choice_id = ?1 AND t.status IN ('pending', 'queued')", Some(choice_id)).await
    }

    /// The newest note of each writer on each card, oldest first.
    async fn card_notes(&self, cards: &str, bound: Option<&str>) -> Result<Vec<CardNote>> {
        let rows: Vec<NoteRow> = sqlx::query_as(&format!(
            "SELECT t.choice_id, a.source_session, a.source_participant, a.source_slug, s.title, a.started_at, a.detail, \
                    t.prompt, t.options_json, t.command_text, t.body_sha256 \
             FROM session_tray t \
             JOIN application_control_audit a ON a.target_session = t.session_id \
             LEFT JOIN sessions s ON s.id = a.source_session \
             WHERE {cards} AND a.operation = '{CARD_NOTE}' AND a.outcome = 'ok' \
               AND CASE WHEN json_valid(a.detail) THEN json_extract(a.detail, '$.choice_id') END = t.choice_id \
             ORDER BY a.id",
        ))
        .bind(bound)
        .fetch_all(&self.pool)
        .await?;
        let mut newest: Vec<(i64, CardNote)> = Vec::new();
        for r in rows {
            let detail: serde_json::Value = serde_json::from_str(&r.detail)?;
            let read = detail["prompt_bytes"].as_u64().and_then(|n| r.prompt.get(..n as usize)).unwrap_or(&r.prompt);
            let about = card_words(read,r.options_json.as_deref(), r.command_text.as_deref(), r.body_sha256.as_deref());
            newest.retain(|(writer, n)| (*writer, &n.choice_id) != (r.source_participant, &r.choice_id));
            newest.push((r.source_participant, CardNote {
                choice_id: r.choice_id,
                session_id: r.source_session,
                session_title: r.title,
                slug: r.source_slug,
                at: r.started_at,
                pick: detail["pick"].as_str().map(str::to_owned),
                text: detail["text"].as_str().unwrap_or_default().to_owned(),
                outdated: detail["card_sha256"].as_str() != Some(about.as_str()),
            }));
        }
        Ok(newest.into_iter().map(|(_, note)| note).collect())
    }
}
