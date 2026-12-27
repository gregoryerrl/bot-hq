//! `account_marks` — the advisory usage-limit mark per account and model
//! (migration 0091). See the migration for why it is keyed by config dir +
//! organisation id + model and why it never refuses anything. A mark with an
//! empty model is another thing: the provider refuses the whole account.

use super::*;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
pub struct AccountMark {
    /// The config dir, `''` for the default `~/.claude`.
    pub config_dir: String,
    /// The organisation id the CLI reported for the dir at spawn, `''` when
    /// unknown.
    pub org_id: String,
    /// The wire model id the participant that hit the limit ran on —
    /// claude.ai limits are per model. `''`: the provider refuses the account,
    /// whatever the model; there is no reset and no address then.
    pub model_name: String,
    /// The signed-in email at spawn, for display.
    pub email: Option<String>,
    /// RFC 3339 UTC, or `None` when the line carried no reset and no fallback
    /// applied (the credits message).
    pub limited_until: Option<String>,
    /// The CLI's own line, verbatim.
    pub limited_text: String,
    /// RFC 3339 UTC.
    pub marked_at: String,
}

impl Storage {
    pub async fn list_account_marks(&self) -> Result<Vec<AccountMark>> {
        let rows = sqlx::query_as::<_, AccountMark>(
            "SELECT config_dir, org_id, model_name, email, limited_until, limited_text, marked_at \
             FROM account_marks ORDER BY marked_at DESC",
        )
        .fetch_all(&self.pool)
        .await
        .context("listing account marks")?;
        Ok(rows)
    }

    pub async fn get_account_mark(
        &self,
        config_dir: &str,
        org_id: &str,
        model_name: &str,
    ) -> Result<Option<AccountMark>> {
        let row = sqlx::query_as::<_, AccountMark>(
            "SELECT config_dir, org_id, model_name, email, limited_until, limited_text, marked_at \
             FROM account_marks WHERE config_dir = ? AND org_id = ? AND model_name = ?",
        )
        .bind(config_dir)
        .bind(org_id)
        .bind(model_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Mark the account + model limited now. A later limit on the same pair
    /// replaces the earlier mark — the newest reset is the one that counts.
    pub async fn set_account_mark(
        &self,
        config_dir: &str,
        org_id: &str,
        model_name: &str,
        email: Option<&str>,
        limited_until: Option<&str>,
        limited_text: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::keep_recorded_addresses(&mut tx).await?;
        sqlx::query(
            "INSERT INTO account_marks (config_dir, org_id, model_name, email, limited_until, limited_text, marked_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(config_dir, org_id, model_name) DO UPDATE SET \
                email = excluded.email, \
                limited_until = excluded.limited_until, \
                limited_text = excluded.limited_text, \
                marked_at = excluded.marked_at",
        )
        .bind(config_dir)
        .bind(org_id)
        .bind(model_name)
        .bind(email)
        .bind(limited_until)
        .bind(limited_text)
        .bind(now_utc())
        .execute(&mut *tx)
        .await
        .context("marking an account limited")?;
        tx.commit().await?;
        Ok(())
    }

    /// Remove what a clean turn begun at `began` disproves: the mark of the
    /// model that answered, and the refusal of the whole account (an empty
    /// model), whatever model answered. In one statement, so that a mark set
    /// meanwhile stays. A refusal is also over where either side does not know
    /// the organisation. Returns when each was set.
    pub async fn clear_account_marks_before(
        &self,
        config_dir: &str,
        org_id: &str,
        model_name: &str,
        began: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::keep_recorded_addresses(&mut tx).await?;
        let cleared = sqlx::query_scalar::<_, String>(
            "DELETE FROM account_marks WHERE config_dir = ?1 AND marked_at < ?4 AND ( \
                (model_name = ?3 AND org_id = ?2) \
                OR (model_name = '' AND (org_id = ?2 OR org_id = '' OR ?2 = ''))) \
             RETURNING marked_at",
        )
        .bind(config_dir)
        .bind(org_id)
        .bind(model_name)
        .bind(began.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .fetch_all(&mut *tx)
        .await
        .context("clearing an account's marks after a clean turn")?;
        tx.commit().await?;
        Ok(cleared)
    }

    /// Remove the mark. Returns whether one was there.
    pub async fn clear_account_mark(
        &self,
        config_dir: &str,
        org_id: &str,
        model_name: &str,
    ) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::keep_recorded_addresses(&mut tx).await?;
        let res = sqlx::query(
            "DELETE FROM account_marks WHERE config_dir = ? AND org_id = ? AND model_name = ?",
        )
        .bind(config_dir)
        .bind(org_id)
        .bind(model_name)
            .execute(&mut *tx)
            .await
            .context("clearing an account mark")?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_mark_round_trips_replaces_and_clears() {
        let s = Storage::memory().await.unwrap();
        let fable = "claude-fable-5-1";
        assert_eq!(s.get_account_mark("", "org-1", fable).await.unwrap(), None);
        s.set_account_mark("", "org-1", fable, Some("a@x"), Some("2026-10-05T06:00:00Z"), "weekly limit")
            .await
            .unwrap();
        let m = s.get_account_mark("", "org-1", fable).await.unwrap().unwrap();
        assert_eq!(m.limited_until.as_deref(), Some("2026-10-05T06:00:00Z"));
        assert_eq!(m.limited_text, "weekly limit");
        assert_eq!(m.email.as_deref(), Some("a@x"));
        assert_eq!(m.model_name, fable);
        // The same dir under another org is another account; the same account
        // on another model is another limit (EYES 6c45b98e).
        assert_eq!(s.get_account_mark("", "org-2", fable).await.unwrap(), None);
        assert_eq!(s.get_account_mark("", "org-1", "claude-opus-5-5").await.unwrap(), None);
        s.set_account_mark("", "org-1", fable, None, None, "out of credits").await.unwrap();
        let m = s.get_account_mark("", "org-1", fable).await.unwrap().unwrap();
        assert_eq!(m.limited_until, None);
        assert_eq!(m.limited_text, "out of credits");
        assert_eq!(s.list_account_marks().await.unwrap().len(), 1);
        assert!(s.clear_account_mark("", "org-1", fable).await.unwrap());
        assert!(!s.clear_account_mark("", "org-1", fable).await.unwrap());
        assert_eq!(s.get_account_mark("", "org-1", fable).await.unwrap(), None);
    }

    /// A clean turn takes its own model's mark and the account's refusal, of
    /// this folder and this or an unknown organisation, and none set since it
    /// began.
    #[tokio::test]
    async fn a_clean_turn_clears_its_models_mark_and_the_refusal_before_it() {
        let s = Storage::memory().await.unwrap();
        let all = [
            ("/a", "org-1", "opus"),
            ("/a", "org-1", "fable"),
            ("/a", "org-1", ""),
            ("/a", "org-2", ""),
            ("/a", "", ""),
            ("/b", "org-1", ""),
        ];
        let mark_all = || async {
            for (dir, org, model) in all {
                s.set_account_mark(dir, org, model, None, None, "refused").await.unwrap();
            }
        };
        let left = || async {
            let mut left: Vec<_> = s.list_account_marks().await.unwrap().into_iter().map(|m| (m.config_dir, m.org_id, m.model_name)).collect();
            left.sort();
            left.iter().map(|(d, o, m)| format!("{d} {o} {m}")).collect::<Vec<_>>()
        };
        let before = chrono::Utc::now() - chrono::Duration::seconds(5);
        let after = || chrono::Utc::now() + chrono::Duration::seconds(5);
        mark_all().await;
        assert_eq!(s.clear_account_marks_before("/a", "org-1", "opus", before).await.unwrap(), Vec::<String>::new());
        assert_eq!(left().await.len(), all.len(), "marks set since the turn began stay");
        assert_eq!(s.clear_account_marks_before("/a", "org-1", "opus", after()).await.unwrap().len(), 3);
        assert_eq!(left().await, ["/a org-1 fable", "/a org-2 ", "/b org-1 "]);
        // The organisation of the turn is not known: no refusal of the folder
        // is known to be another's.
        mark_all().await;
        assert_eq!(s.clear_account_marks_before("/a", "", "opus", after()).await.unwrap().len(), 3);
        assert_eq!(left().await, ["/a org-1 fable", "/a org-1 opus", "/b org-1 "]);
    }
}
