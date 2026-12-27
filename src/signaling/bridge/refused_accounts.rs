//! What a controller is told when a session, a participant or a planner task it
//! has just started runs on an account the provider refuses
//! (`Storage::account_refusal`). One line beside the answer, after the deed:
//! nothing is refused, held back or moved to another account, and nothing is
//! run to learn who is signed in.

use super::SignalingBridge;
use crate::agents::runtime::Runtime;
use crate::core::provider_limits::{refused_account, ProviderAccount};
use crate::storage::{AccountMark, ParticipantChangeRequest, Storage};
use anyhow::Result;
use serde_json::{json, Value};

/// What was started or chosen.
pub(super) enum Picked<'a> {
    /// The participants of a session, each on the folder it was started in,
    /// else its model row's.
    Session(&'a str),
    /// A saved model row.
    Row(&'a str),
    /// No row: Claude Code's own default folder.
    Default,
}

impl<'a> Picked<'a> {
    /// The row a roster change brings in. Another change picks no account.
    pub(super) fn by_change(request: &'a ParticipantChangeRequest) -> Option<Self> {
        match request {
            ParticipantChangeRequest::Add { model_id, .. } | ParticipantChangeRequest::SwitchModel { model_id, .. } => Some(Self::Row(model_id)),
            ParticipantChangeRequest::Remove { .. } | ParticipantChangeRequest::SetEffort { .. } => None,
        }
    }
}

impl SignalingBridge {
    /// `answer` with one `warning` where an account of `picked` is refused. A
    /// failed read is logged and changes no answer: the deed is done.
    pub(super) async fn with_refusal_warning(&self, storage: &Storage, picked: Picked<'_>, mut answer: Value) -> Value {
        match self.refusal_warning(storage, picked).await {
            Ok(Some(warning)) => answer["warning"] = json!(warning),
            Ok(None) => {}
            Err(e) => tracing::warn!(?e, "an answer does not say whether the provider refuses the account"),
        }
        answer
    }

    /// The refusal that stands for a folder, by who was last read as signed in
    /// there (a Codex home is not read).
    async fn refusal_of(&self, storage: &Storage, dir: &str) -> Result<Option<AccountMark>> {
        let seen = self.machine_auth.last_seen((!dir.is_empty()).then_some(dir));
        storage.account_refusal(dir, seen.as_ref().map(|(org, at)| (org.as_str(), *at))).await
    }

    /// The marks as the window shows them: every limit, and of the refusals
    /// those that stand.
    pub(crate) async fn standing_account_marks(&self, storage: &Storage) -> Result<Vec<AccountMark>> {
        let mut standing = Vec::new();
        for mark in storage.list_account_marks().await? {
            if !mark.model_name.is_empty() || self.refusal_of(storage, &mark.config_dir).await?.as_ref() == Some(&mark) {
                standing.push(mark);
            }
        }
        Ok(standing)
    }

    async fn refusal_warning(&self, storage: &Storage, picked: Picked<'_>) -> Result<Option<String>> {
        let mut refused = Vec::new();
        for (runtime, dir) in accounts_of(storage, picked).await? {
            let Some(runtime) = Runtime::parse(&runtime) else { continue };
            if let Some(mark) = self.refusal_of(storage, &dir).await? {
                refused.push(refused_account(&ProviderAccount::new(runtime, &dir), &mark));
            }
        }
        Ok((!refused.is_empty()).then(|| {
            format!("Turns on this account may fail: {}. Use a model row of another account, or let the user settle it with the provider.", refused.join("; "))
        }))
    }
}

/// Each account once, as (connector, folder). A row with its own key or URL
/// uses no account folder (`core::session::bills_a_subscription`).
async fn accounts_of(storage: &Storage, picked: Picked<'_>) -> Result<Vec<(String, String)>> {
    let own_sign_in = crate::storage::bills_its_folder("m");
    let (sql, id) = match picked {
        Picked::Default => return Ok(vec![(Runtime::ClaudeCode.as_str().to_string(), String::new())]),
        Picked::Row(id) => (format!("SELECT m.runtime, coalesce(m.claude_config_dir, '') FROM models m WHERE m.id = ? AND {own_sign_in}"), id),
        Picked::Session(id) => (
            format!(
                "SELECT DISTINCT CASE WHEN p.account_dir_at_spawn IS NULL THEN coalesce(m.runtime, p.runtime) ELSE p.runtime END, \
                    coalesce(p.account_dir_at_spawn, m.claude_config_dir, '') \
                 FROM session_participants p LEFT JOIN roles r ON r.id = p.role_id \
                 LEFT JOIN models m ON m.id = coalesce(p.model_id, r.default_model_id) \
                 WHERE p.session_id = ? AND p.enabled <> 0 AND p.left_at IS NULL AND {own_sign_in} ORDER BY 1, 2"
            ),
            id,
        ),
    };
    Ok(sqlx::query_as(&sql).bind(id).fetch_all(storage.pool()).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn bench() -> (std::sync::Arc<SignalingBridge>, Storage) {
        let storage = Storage::memory().await.unwrap();
        for (id, dir, runtime, url) in [
            ("refused", Some("/srv/one"), "claude_code", None),
            ("fine", Some("/srv/two"), "claude_code", None),
            ("gateway", Some("/srv/one"), "claude_code", Some("http://gateway.example")),
            ("codex", Some("/srv/codex"), "codex", None),
            ("default", None, "claude_code", None),
        ] {
            sqlx::query("INSERT INTO models(id, display_name, model_name, claude_config_dir, runtime, base_url) VALUES (?1, ?1, 'model', ?2, ?3, ?4)")
                .bind(id).bind(dir).bind(runtime).bind(url).execute(storage.pool()).await.unwrap();
        }
        sqlx::query("INSERT INTO models(id, display_name, model_name, claude_config_dir, cli_settings) VALUES ('by-settings', 'by-settings', 'model', '/srv/one', ?)")
            .bind(r#"{"env":{"ANTHROPIC_BASE_URL":"http://gateway.example"}}"#).execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE models SET cli_settings = 'not json' WHERE id = 'refused'").execute(storage.pool()).await.unwrap();
        storage.set_account_mark("/srv/one", "org-1", "", None, None, "Your plan has ended").await.unwrap();
        (SignalingBridge::new(), storage)
    }

    #[tokio::test]
    async fn only_a_row_of_the_refused_account_is_warned_of() {
        let (bridge, s) = bench().await;
        let said = |picked| {
            let (bridge, s) = (bridge.clone(), s.clone());
            async move { bridge.with_refusal_warning(&s, picked, json!({"status": "started"})).await }
        };
        let warned = said(Picked::Row("refused")).await;
        assert_eq!(warned["status"], "started", "the answer stands");
        let line = warned["warning"].as_str().unwrap();
        assert!(line.contains("the provider refused claude /srv/one at ") && line.contains("\"Your plan has ended\""), "{line}");
        for picked in [Picked::Row("fine"), Picked::Row("gateway"), Picked::Row("by-settings"), Picked::Row("codex"), Picked::Row("absent"), Picked::Default] {
            assert_eq!(said(picked).await, json!({"status": "started"}));
        }
        s.set_account_mark("/srv/codex", "", "", None, None, "Signed out").await.unwrap();
        s.set_account_mark("", "org-1", "", None, None, "Unpaid").await.unwrap();
        assert!(said(Picked::Row("codex")).await["warning"].as_str().unwrap().contains("refused codex /srv/codex at"));
        for picked in [Picked::Row("default"), Picked::Default] {
            assert!(said(picked).await["warning"].as_str().unwrap().contains("refused claude ~/.claude at"));
        }
        // Another account was read there since; the same one hides nothing.
        bridge.machine_auth.seen_for_tests(Some("/srv/one"), "org-1");
        assert!(said(Picked::Row("refused")).await["warning"].is_string());
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        bridge.machine_auth.seen_for_tests(Some("/srv/one"), "org-2");
        assert_eq!(said(Picked::Row("refused")).await, json!({"status": "started"}));
    }

    /// The window's marks leave out a refusal of another sign-in, as the
    /// warning does; a limit stays, which names its own.
    #[tokio::test]
    async fn the_windows_marks_hold_only_the_refusals_that_stand() {
        let (bridge, s) = bench().await;
        s.set_account_mark("/srv/one", "org-1", "model", None, None, "a limit").await.unwrap();
        let shown = || async {
            let marks = bridge.standing_account_marks(&s).await.unwrap();
            let mut all: Vec<_> = marks.into_iter().map(|m| (m.org_id, m.limited_text)).collect();
            all.sort();
            all
        };
        let mark = |org: &str, text: &str| (org.to_string(), text.to_string());
        assert_eq!(shown().await, [mark("org-1", "Your plan has ended"), mark("org-1", "a limit")]);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        bridge.machine_auth.seen_for_tests(Some("/srv/one"), "org-2");
        assert_eq!(shown().await, [mark("org-1", "a limit")]);
        // The one signed in there now is refused as well.
        s.set_account_mark("/srv/one", "org-2", "", None, None, "Unpaid").await.unwrap();
        assert_eq!(shown().await, [mark("org-1", "a limit"), mark("org-2", "Unpaid")]);
    }

    /// A session's participants: the folder each was started in counts, not
    /// the one its row names now; two on one account are one warning.
    #[tokio::test]
    async fn a_sessions_accounts_are_the_folders_its_participants_run_in() {
        let (bridge, s) = bench().await;
        s.create_session("s", "t", None).await.unwrap();
        s.ensure_session_roster("s", 2).await.unwrap();
        let ids: Vec<i64> = s.participants_for_session("s").await.unwrap().iter().map(|p| p.id).collect();
        let on = |id: i64, row: &'static str| sqlx::query("UPDATE session_participants SET model_id = ? WHERE id = ?").bind(row).bind(id).execute(s.pool());
        let said = || async { bridge.with_refusal_warning(&s, Picked::Session("s"), json!({})).await["warning"].as_str().map(str::to_owned) };
        on(ids[0], "fine").await.unwrap();
        on(ids[1], "gateway").await.unwrap();
        assert_eq!(said().await, None);
        on(ids[1], "refused").await.unwrap();
        assert!(said().await.unwrap().contains("/srv/one"), "not started yet: its row's");
        s.set_account_at_spawn(ids[1], "/srv/two", None, None).await.unwrap();
        assert_eq!(said().await, None);
        for id in &ids {
            s.set_account_at_spawn(*id, "/srv/one", None, None).await.unwrap();
        }
        assert_eq!(said().await.unwrap().matches("/srv/one").count(), 1);
        sqlx::query("UPDATE session_participants SET enabled = 0 WHERE session_id = 's'").execute(s.pool()).await.unwrap();
        assert_eq!(said().await, None);
    }

    #[test]
    fn only_a_change_that_brings_in_a_row_picks_an_account() {
        let row = |request: &ParticipantChangeRequest| matches!(Picked::by_change(request), Some(Picked::Row("m")));
        assert!(row(&ParticipantChangeRequest::Add { role_id: 1, model_id: "m".into(), label: None }));
        assert!(row(&ParticipantChangeRequest::SwitchModel { participant_id: 1, model_id: "m".into() }));
        assert!(Picked::by_change(&ParticipantChangeRequest::Remove { participant_id: 1 }).is_none());
        assert!(Picked::by_change(&ParticipantChangeRequest::SetEffort { participant_id: 1, effort: "low".into(), ultracode: false }).is_none());
    }
}
