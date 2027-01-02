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

/// The condition, in SQL, under which the row `m` of `models` bills the sign-in
/// of its folder: no key and no address of its own, also not in its CLI
/// settings (`core::session::bills_a_subscription`, for a row not spawned yet).
pub(crate) fn bills_its_folder(m: &str) -> String {
    format!(
        "nullif({m}.auth_token, '') IS NULL AND nullif({m}.base_url, '') IS NULL AND nullif(trim( \
         CASE WHEN json_valid({m}.cli_settings) THEN json_extract({m}.cli_settings, '$.env.ANTHROPIC_BASE_URL') END), '') IS NULL"
    )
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

    /// The provider's refusal of the account in `config_dir`, the newest that
    /// still concerns it. A refusal of another organisation does not, once the
    /// folder was seen signed in elsewhere after it: as `signed_in` says (an
    /// organisation and when it was read), or as a participant recorded it in a
    /// session made since. With nothing newer known, the refusal stands.
    pub async fn account_refusal(
        &self,
        config_dir: &str,
        signed_in: Option<(&str, chrono::DateTime<chrono::Utc>)>,
    ) -> Result<Option<AccountMark>> {
        sqlx::query_as::<_, AccountMark>(
            "SELECT config_dir, org_id, model_name, email, limited_until, limited_text, marked_at \
             FROM account_marks a WHERE config_dir = ?1 AND model_name = '' AND (org_id = '' OR org_id = coalesce(( \
                SELECT org FROM ( \
                    SELECT ?2 AS org, ?3 AS at \
                    UNION ALL \
                    SELECT p.account_org_at_spawn, s.created_at FROM session_participants p \
                    JOIN sessions s ON s.id = p.session_id WHERE p.account_dir_at_spawn = ?1) \
                WHERE nullif(org, '') IS NOT NULL AND at >= a.marked_at ORDER BY at DESC LIMIT 1), org_id)) \
             ORDER BY marked_at DESC LIMIT 1",
        )
        .bind(config_dir)
        .bind(signed_in.map(|(org, _)| org))
        .bind(signed_in.map(|(_, at)| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))
        .fetch_optional(&self.pool)
        .await
        .context("reading whether the provider refuses an account")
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

    /// Remove what a clean turn disproves: an older limit for its model and
    /// matching organisation, or a whole-account refusal (empty model).
    /// A refusal also clears when either side does not know the organisation.
    /// The fast path and delete use the same predicate, so a newer mark stays.
    /// Returns when each removed mark was set.
    pub async fn clear_account_marks_before(
        &self,
        config_dir: &str,
        org_id: &str,
        model_name: &str,
        began: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>> {
        const MATCH: &str = "config_dir = ?1 AND marked_at < ?4 AND ( \
            (model_name = ?3 AND org_id = ?2) \
            OR (model_name = '' AND (org_id = ?2 OR org_id = '' OR ?2 = '')))";
        let began = began.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let present: bool = sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM account_marks WHERE {MATCH})"))
            .bind(config_dir).bind(org_id).bind(model_name).bind(&began)
            .fetch_one(&self.pool).await.context("checking for a mark a clean turn clears")?;
        if !present {
            return Ok(Vec::new());
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let cleared: Vec<(String, Option<String>)> = sqlx::query_as(
            &format!("DELETE FROM account_marks WHERE {MATCH} RETURNING marked_at, email"),
        )
        .bind(config_dir).bind(org_id).bind(model_name).bind(&began)
        .fetch_all(&mut *tx).await.context("clearing an account's marks after a clean turn")?;
        // Only these rows can lose their recorded address. Keep it atomically
        // with the delete; a failed retention write rolls the marks back too.
        for (_, address) in &cleared {
            if let Some(address) = address {
                Self::note_address(&mut *tx, address).await?;
            }
        }
        tx.commit().await?;
        Ok(cleared.into_iter().map(|(marked_at, _)| marked_at).collect())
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
    async fn a_clean_turn_without_a_matching_mark_does_not_take_the_writer() {
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let db = Storage::open_waiting(&temp.path().join("classic.db"), Duration::from_millis(25))
            .await.unwrap();
        let writer = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let result = db.clear_account_marks_before("", "org", "model", chrono::Utc::now()).await;
        writer.rollback().await.unwrap();
        assert!(result.expect("a clean turn without a matching mark must not wait for the writer").is_empty());
    }

    async fn mark_to_clear(db: &Storage) {
        sqlx::query(
            "INSERT INTO account_marks (config_dir, org_id, model_name, email, limited_text, marked_at)
             VALUES ('', 'org', 'model', 'cleared@example.invalid', 'test limit', '2026-01-01T00:00:00.000Z')",
        ).execute(db.pool()).await.unwrap();
    }

    #[tokio::test]
    async fn a_clean_turn_keeps_only_the_addresses_of_its_removed_marks() {
        let db = Storage::memory().await.unwrap();
        db.create_session("worker", "Worker", None).await.unwrap();
        db.ensure_session_roster("worker", 1).await.unwrap();
        sqlx::query("UPDATE session_participants SET account_email_at_spawn = 'unrelated@example.invalid' WHERE session_id = 'worker'")
            .execute(db.pool()).await.unwrap();
        mark_to_clear(&db).await;
        let cleared = db.clear_account_marks_before("", "org", "model", chrono::Utc::now()).await.unwrap();
        assert_eq!(cleared, ["2026-01-01T00:00:00.000Z"]);
        let kept: Vec<String> = serde_json::from_str(&db.get_setting("account_addresses").await.unwrap().unwrap()).unwrap();
        assert_eq!(kept, ["cleared@example.invalid"]);
        assert!(db.recorded_account_emails().await.unwrap().contains(&"unrelated@example.invalid".to_string()));
    }

    #[tokio::test]
    async fn a_clean_turn_keeps_a_mark_when_its_address_cannot_be_retained() {
        let db = Storage::memory().await.unwrap();
        mark_to_clear(&db).await;
        sqlx::query("CREATE TRIGGER test_refuse_address BEFORE INSERT ON app_settings
                    WHEN NEW.key = 'account_addresses' BEGIN SELECT RAISE(ABORT, 'fixture refuses address'); END")
            .execute(db.pool()).await.unwrap();
        let error = db.clear_account_marks_before("", "org", "model", chrono::Utc::now()).await.unwrap_err();
        assert!(format!("{error:#}").contains("fixture refuses address"), "{error:#}");
        assert!(db.get_account_mark("", "org", "model").await.unwrap().is_some());
    }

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

    /// A refusal stands until the folder is known to hold another sign-in, and
    /// what was known before the refusal says nothing of it.
    #[tokio::test]
    async fn a_refusal_stands_until_the_folder_is_seen_signed_in_elsewhere_since() {
        let s = Storage::memory().await.unwrap();
        let spawned = |id: &'static str, dir: &'static str, org: &'static str, at: &'static str| {
            let s = s.clone();
            async move {
                s.create_session(id, "t", None).await.unwrap();
                s.ensure_session_roster(id, 1).await.unwrap();
                let p = &s.participants_for_session(id).await.unwrap()[0];
                s.set_account_at_spawn(p.id, dir, None, Some(org)).await.unwrap();
                sqlx::query("UPDATE sessions SET created_at = ? WHERE id = ?").bind(at).bind(id).execute(s.pool()).await.unwrap();
            }
        };
        let read = |signed_in: Option<(&'static str, &'static str)>| {
            let s = s.clone();
            async move {
                let mark = s.account_refusal("/a", signed_in.map(|(org, at)| (org, at.parse().unwrap()))).await.unwrap();
                mark.map(|m| m.limited_text)
            }
        };
        let at = |org: &'static str, at: &'static str| {
            let s = s.clone();
            async move {
                sqlx::query("UPDATE account_marks SET marked_at = ? WHERE org_id = ? AND model_name = ''").bind(at).bind(org).execute(s.pool()).await.unwrap();
            }
        };
        s.set_account_mark("/a", "org-1", "opus", None, None, "a limit").await.unwrap();
        s.set_account_mark("/b", "org-1", "", None, None, "another folder").await.unwrap();
        assert_eq!(read(None).await, None);
        s.set_account_mark("/a", "org-1", "", None, None, "refused").await.unwrap();
        at("org-1", "2026-12-25T14:24:00.000Z").await;
        let stands = Some("refused".to_string());
        assert_eq!(read(None).await, stands, "nothing is known of the folder");
        assert_eq!(read(Some(("org-1", "2026-12-26T00:00:00Z"))).await, stands);
        assert_eq!(read(Some(("", "2026-12-26T00:00:00Z"))).await, stands, "read, and no organisation named");
        assert_eq!(read(Some(("org-2", "2026-12-25T14:00:00Z"))).await, stands, "read before the refusal");
        assert_eq!(read(Some(("org-2", "2026-12-26T00:00:00Z"))).await, None);
        spawned("old", "/a", "org-2", "2026-12-25T10:00:00.000Z").await;
        spawned("elsewhere", "/b", "org-2", "2026-12-25T18:00:00.000Z").await;
        assert_eq!(read(None).await, stands);
        spawned("new", "/a", "org-2", "2026-12-25T20:00:00.000Z").await;
        assert_eq!(read(None).await, None, "a session made since runs on another sign-in there");
        assert_eq!(read(Some(("org-1", "2026-12-26T00:00:00Z"))).await, stands, "and the first one is back");
        // A refusal that names no organisation is of whoever is signed in.
        s.set_account_mark("/a", "", "", None, None, "of an unknown one").await.unwrap();
        at("", "2026-12-25T15:00:00.000Z").await;
        assert_eq!(read(None).await.as_deref(), Some("of an unknown one"));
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
