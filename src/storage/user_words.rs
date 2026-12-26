//! `session_user_words` table (migration 0092): the user's OWN words in a
//! session, recorded by the caller that knows whose words a user-origin row
//! carries, and mirrored to the per-session file the `compact-user-words`
//! hook prints after a compaction (`agents::handoff`).
//!
//! A user-origin row is not always the user speaking — the resume notice,
//! the close-out prompt, a plugin's send and an approved gate's output all
//! post as origin `user` (`post_to_channel_verbatim`'s doc) — so nothing here
//! re-derives it from the text: `record_user_words` is called by
//! `core::broadcast::broadcast_user_message` for a message the caller marked
//! as the user's (`Authored::ByUser`) and by the tray's `deliver_oob` with the
//! answer's summary.
//!
//! Known limit: the mirror reads the table and then writes the file, so two
//! records landing at the same instant (a typed Send and a tray click) can
//! leave the file one entry behind until the next record or spawn re-renders
//! it. The table is the fact; the file is a best-effort copy of it.

use super::*;
use crate::agents::handoff::{self, UserWordsEntry};

/// SQL, over a `session_user_words` row: the row records an answer to a card,
/// not a message the user typed. Nothing stored links the two. An answer has
/// the fixed text the bridge's `user_words_of_answer` writes (a gate's also
/// names a gate of the session), and its channel row holds another. A typed
/// message's row holds exactly what is recorded, so words that only read like
/// an answer are none. Without the row the text decides. That function's test
/// runs every form it writes through this.
pub(crate) const IS_CARD_ANSWER: &str = "((session_user_words.text GLOB 'Q: * → Picked: *' OR EXISTS ( \
     SELECT 1 FROM session_tray g WHERE g.session_id = session_user_words.session_id \
         AND substr(session_user_words.text, 1, 6 + length(substr(g.choice_id, 1, 8))) = 'Gate ' || substr(g.choice_id, 1, 8) || ' ')) \
     AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.id = session_user_words.message_id \
         AND m.session_id = session_user_words.session_id AND m.content = session_user_words.text))";

impl Storage {
    /// Record `text` as the user's own words, tied to the channel row
    /// `message_id`, and re-render the session's user-words file. The row
    /// insert is the fact; the file mirror is best-effort (logged, never
    /// returned), as for the handoff file.
    pub async fn record_user_words(&self, session_id: &str, message_id: i64, text: &str) -> Result<i64> {
        let now = now_utc();
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO session_user_words (session_id, message_id, created_at, text) \
             VALUES (?, ?, ?, ?) RETURNING id",
        )
        .bind(session_id)
        .bind(message_id)
        .bind(&now)
        .bind(text)
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("insert session_user_words session={session_id} message={message_id}"))?;
        self.sync_user_words_file(session_id).await;
        Ok(row.0)
    }

    /// The user's words of a session, OLDEST first, as many of the newest as
    /// fit `budget` bytes of text — the file budget, so a long session's early
    /// words fall off the file first.
    pub async fn user_words(&self, session_id: &str, budget: usize) -> Result<Vec<UserWordsEntry>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT created_at, text FROM session_user_words WHERE session_id = ? ORDER BY id DESC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("read session_user_words session={session_id}"))?;
        let mut used = 0usize;
        let mut kept: Vec<UserWordsEntry> = Vec::new();
        for (at, text) in rows {
            let size = at.len() + text.len() + 4;
            if !kept.is_empty() && used + size > budget {
                break;
            }
            used += size;
            kept.push(UserWordsEntry { at, text });
        }
        kept.reverse();
        Ok(kept)
    }

    /// The newest `limit` records of the user's own words in a session, OLDEST
    /// first, each with the channel row it is tied to — what Relay's Driver
    /// chat shows as the user's (a `user`-origin channel row is not always the
    /// user, and a gate answer's row can also carry the command's output; the
    /// recorded text is the user's words alone).
    pub async fn user_words_rows(&self, session_id: &str, limit: i64) -> Result<Vec<(i64, String, String)>> {
        let mut rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT message_id, created_at, text FROM session_user_words WHERE session_id = ? ORDER BY id DESC LIMIT ?",
        )
        .bind(session_id)
        .bind(limit.clamp(1, 1000))
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("read session_user_words session={session_id}"))?;
        rows.reverse();
        Ok(rows)
    }

    /// The user's most recent recorded words across every session:
    /// `(session_id, created_at)` — the last human activity bot-hq records
    /// (`machine_state.last_user`, Relay's Day).
    pub async fn last_user_words(&self) -> Result<Option<(String, String)>> {
        Ok(sqlx::query_as("SELECT session_id, created_at FROM session_user_words ORDER BY created_at DESC, id DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await
            .context("read the last session_user_words row")?)
    }

    /// Re-render the session's user-words file (`agents::handoff::USER_WORDS_FILE`)
    /// from the table as it now is. Called by [`Self::record_user_words`] and
    /// at spawn beside `sync_handoff_file`, so the file exists before the
    /// first compaction and again after a relaunch. A no-op for a storage with
    /// no handoff directory; best-effort by design.
    pub async fn sync_user_words_file(&self, session_id: &str) {
        let Some(dir) = self.handoff_dir.as_deref() else { return };
        let Some(path) = handoff::user_words_path(dir, session_id) else { return };
        let entries = match self.user_words(session_id, handoff::USER_WORDS_FILE_BUDGET_BYTES).await {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(?e, session_id, "reading the user's words to mirror them");
                return;
            }
        };
        if let Err(e) = handoff::write_file(&path, &handoff::render_user_words_file(&entries)) {
            tracing::warn!(?e, path = %path.display(), "writing a user-words file");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_users_words_are_recorded_oldest_first_and_bounded_newest_kept() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "test", None).await.unwrap();
        s.create_session("s2", "other", None).await.unwrap();
        s.record_user_words("s1", 11, "first").await.unwrap();
        s.record_user_words("s1", 12, "second").await.unwrap();
        s.record_user_words("s2", 13, "elsewhere").await.unwrap();
        let words = s.user_words("s1", 64 * 1024).await.unwrap();
        assert_eq!(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        assert!(words[0].at <= words[1].at && words[0].at.ends_with('Z'), "{words:?}");
        // The budget keeps the NEWEST: a budget for one entry drops "first".
        let one = s.user_words("s1", 40).await.unwrap();
        assert_eq!(one.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["second"]);
        assert!(s.user_words("s3", 1_000).await.unwrap().is_empty());
    }

    /// Relay's read: the newest records, oldest first, tied to their rows;
    /// another session's words never mix in; the bound is clamped.
    #[tokio::test]
    async fn the_users_words_rows_carry_their_message_and_keep_the_newest() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "test", None).await.unwrap();
        s.create_session("s2", "other", None).await.unwrap();
        s.record_user_words("s1", 11, "first").await.unwrap();
        s.record_user_words("s2", 12, "elsewhere").await.unwrap();
        s.record_user_words("s1", 13, "Approve").await.unwrap();
        let rows = s.user_words_rows("s1", 10).await.unwrap();
        assert_eq!(rows.iter().map(|r| (r.0, r.2.as_str())).collect::<Vec<_>>(), [(11, "first"), (13, "Approve")]);
        assert!(rows[0].1.ends_with('Z'));
        assert_eq!(s.user_words_rows("s1", 1).await.unwrap().iter().map(|r| r.0).collect::<Vec<_>>(), [13]);
        assert_eq!(s.user_words_rows("s1", 0).await.unwrap().len(), 1, "a zero bound is clamped to one");
        assert!(s.user_words_rows("s3", 10).await.unwrap().is_empty());
    }

    /// The wire for the mirror: a record re-renders the file the hook prints,
    /// and a storage without a handoff dir writes nothing.
    #[tokio::test]
    async fn every_record_re_renders_the_sessions_user_words_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = handoff::dir_under(tmp.path());
        let s = Storage::memory().await.unwrap().with_handoff_dir(dir.clone());
        s.create_session("s1", "test", None).await.unwrap();
        let path = handoff::user_words_path(&dir, "s1").unwrap();
        assert!(!path.exists());
        s.record_user_words("s1", 1, "keep gating reads").await.unwrap();
        let entries = handoff::parse_user_words_file(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "keep gating reads");
        s.record_user_words("s1", 2, "and push").await.unwrap();
        let entries = handoff::parse_user_words_file(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["keep gating reads", "and push"]);
        // Removing the session's handoff files takes the words file with them.
        s.remove_handoff_files("s1");
        assert!(!path.exists());
        // A spawn-time sync recreates it from the table.
        s.sync_user_words_file("s1").await;
        assert_eq!(handoff::parse_user_words_file(&std::fs::read_to_string(&path).unwrap()).len(), 2);
        let bare = Storage::memory().await.unwrap();
        bare.create_session("s1", "test", None).await.unwrap();
        bare.record_user_words("s1", 1, "x").await.unwrap();
        bare.sync_user_words_file("s1").await;
    }
}
