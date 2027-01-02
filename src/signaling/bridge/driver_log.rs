//! Answers keep their transactional line. Other acts write after their outcome.
//! The reason is for the record. Nothing here changes an answer or message.
use super::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use crate::storage::{ControlActor, SessionTrayEntry};

const REPLY_BUDGET: Duration = Duration::from_millis(500);

pub(super) struct DriverLog {
    pub audit: i64,
    pub why: String,
    attempted: AtomicBool,
    file_replaced: AtomicBool,
    repeated: AtomicBool,
    mask: super::account_mask::AccountMask,
}

impl DriverLog {
    pub(super) fn new(mask: super::account_mask::AccountMask, audit: i64, why: &str) -> Result<Self> {
        anyhow::ensure!(!why.trim().is_empty() && why.chars().count() <= 600 &&
            !why.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "why must be one line of 1 to 600 characters");
        let why = crate::policy::secret_scan::redact_string(why.trim().into());
        Ok(Self { audit, why: mask.string(&why).unwrap_or(why), mask, attempted: false.into(), file_replaced: false.into(), repeated: false.into() })
    }

    // Keep the full timestamp on the document and shorten only the visible line.
    fn line_time(at: &str) -> Result<String> {
        Ok(chrono::DateTime::parse_from_rfc3339(at)?.format("%b %-d, %H:%M UTC").to_string())
    }

    pub async fn append_on(
        &self, conn: &mut sqlx::SqliteConnection, actor: &ControlActor, session: &str, action: &str,
        answer: Option<(&SessionTrayEntry, &str)>,
    ) -> Result<()> {
        let at = crate::storage::now_utc();
        let field = |value: &str, max| self.field(value, max);
        let mut line = format!("- {} · {} · {action}", Self::line_time(&at)?, field(session, usize::MAX));
        if let Some((row, picked)) = answer {
            line.push_str(&format!(" · {} · {} · {}", field(&row.choice_id, usize::MAX),
                field(&row.prompt, 160), field(picked, usize::MAX)));
        }
        line.push_str(&format!(" · {} · audit {}", field(&self.why, usize::MAX), self.audit));
        Self::append_line(conn, actor, &at, line).await
    }

    fn field(&self, value: &str, max: usize) -> String {
        // Mask complete fields before shortening the question. Keep Markdown
        // in the prompt or reason from creating a link or another log entry.
        let clean = crate::policy::secret_scan::redact(value);
        let masked = self.mask.string(&clean);
        let mut escaped = String::new();
        for c in super::control_since::line(masked.as_deref().unwrap_or(&clean), max).chars() {
            if matches!(c, '\\' | '[' | ']' | '<' | '>' | '*' | '_' | '|' | '`') { escaped.push('\\'); }
            escaped.push(c);
        }
        escaped
    }

    async fn append_line(conn: &mut sqlx::SqliteConnection, actor: &ControlActor, at: &str, line: String) -> Result<()> {
        // Append in SQLite so two simultaneous actions keep both lines.
        // A body can be large. Leave its author, marks and promotion intact.
        sqlx::query(
            "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at, last_writer) \
             VALUES (?, 'driver-log', ?, ?, ?, ?) ON CONFLICT(session_id, slug) DO UPDATE SET \
             body = session_documents.body || char(10) || excluded.body, updated_at = excluded.updated_at"
        ).bind(&actor.session_id).bind(line).bind(at).bind(at).bind(&actor.slug).execute(conn).await?;
        Ok(())
    }

    pub(super) fn attempted(&self) {
        self.attempted.store(true, Ordering::Relaxed);
    }

    pub(super) fn file_replaced(&self) {
        self.file_replaced.store(true, Ordering::Relaxed);
    }

    pub(super) fn repeated(&self) {
        self.repeated.store(true, Ordering::Relaxed);
    }

    /// A refusal before the first effect is not a failed attempt. Keep raw
    /// errors out of the record, including native terminal diagnostics.
    fn outcome(&self, result: &Result<Value>) -> Option<&'static str> {
        if self.repeated.load(Ordering::Relaxed) { return Some("repeated"); }
        let reply = match result {
            Ok(value) => &value["result"],
            // A later hash or audit error cannot roll back the file.
            Err(_) if self.file_replaced.load(Ordering::Relaxed) => return Some("outcome unknown"),
            Err(_) if !self.attempted.load(Ordering::Relaxed) => return None,
            Err(error) => {
                let text = error.to_string().to_ascii_lowercase();
                return Some(if ["timeout", "timed out", "unknown", "uncertain", "lost reply"].iter().any(|word| text.contains(word)) {
                    "outcome unknown"
                } else { "failed" });
            }
        };
        if reply["repeated"] == true || reply["again"] == true { return Some("repeated"); }
        let state = reply["commit"]["state"].as_str()
            .or_else(|| reply["report"]["state"].as_str())
            .or_else(|| reply["answer"]["state"].as_str())
            .or_else(|| reply["state"].as_str())
            .or_else(|| reply["status"].as_str());
        match state {
            // A follow-up can be saved while delivery waits for the turn
            // to end. The delivery report alone doesn't describe that write.
            Some("nothing_to_do") if reply["answer"]["saved"] == true && reply["answer"]["tag"].is_string() => Some("queued"),
            Some("unknown" | "uncertain" | "timeout") => Some("outcome unknown"),
            Some("refused" | "nothing_to_do") => None,
            Some("failed" | "error") => Some("failed"),
            Some("waiting" | "queued" | "scheduled" | "pending" | "applying") => Some("queued"),
            _ if reply["did"] == false || reply["opened"] == false => None,
            _ if reply["startup"]["status"] == "failed" => Some("startup failed"),
            _ => Some("ok"),
        }
    }

    /// Bound the caller's wait and report the committed document even after
    /// that caller has left.
    pub(super) async fn record(&self, bridge: &SignalingBridge, storage: &Storage, actor: &ControlActor, target: &str, operation: &str, text: &str, result: &mut Result<Value>) {
        let Some(outcome) = self.outcome(result) else {
            if let Err(e) = result {
                *e = anyhow::anyhow!("{e} (no driver-log entry)");
            }
            return;
        };
        // The act and its audit have finished. A discarded preparation
        // never submitted COMMIT.
        let deadline = Instant::now() + REPLY_BUDGET;
        let prepare = async {
            let after = super::account_mask::AccountMask::read(storage).await?;
            let masked = |v: &str| after.string(v).unwrap_or_else(|| v.to_owned());
            let at = crate::storage::now_utc();
            let mut line = format!("- {} · {} · {operation} · {outcome}", Self::line_time(&at)?, self.field(&masked(target), 160));
            if !text.is_empty() {
                line.push_str(&format!(" · {}", self.field(&masked(text), 160)));
            }
            let why = masked(&self.why);
            line.push_str(&format!(" · {} · audit {}", self.field(&why, usize::MAX), self.audit));
            let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
            Self::append_line(&mut tx, actor, &at, line).await?;
            // Preserve the operation's own fields, especially its replay receipt.
            sqlx::query("UPDATE application_control_audit SET detail = json_set( \
                CASE WHEN detail IS NULL THEN '{}' WHEN json_type(CASE WHEN json_valid(detail) THEN detail END) = 'object' THEN detail \
                ELSE json_object('record',detail) END, '$.driver_reason', ?, '$.driver_outcome', ?) WHERE id = ?")
                .bind(why).bind(outcome).bind(self.audit).execute(&mut *tx).await?;
            Ok::<_, anyhow::Error>(tx)
        };
        let dropped = |cause| {
            storage.note_driver_log_loss(&actor.session_id, self.audit, cause);
            format!("driver-log line dropped before commit for audit {}. Do not repeat the act for this.", self.audit)
        };
        let warning = match timeout_at(deadline, prepare).await {
            Ok(Ok(tx)) => {
                let storage = storage.clone();
                let session_id = actor.session_id.clone();
                let audit = self.audit;
                let events = bridge.event_tx.clone();
                // Timing out the join leaves COMMIT running and preserves its
                // receipt. Only a reported failure counts as a loss.
                let commit = tokio::spawn(async move {
                    if tx.commit().await.is_err() {
                        storage.note_driver_log_loss(&session_id, audit, "commit_error");
                        return false;
                    }
                    let _ = events.send(SignalingEvent::DocChanged {
                        session_id,
                        slug: Some("driver-log".into()),
                    });
                    true
                });
                match timeout_at(deadline, commit).await {
                    Ok(Ok(true)) => return,
                    Ok(Ok(false)) => format!("driver-log commit failed for audit {audit}. Do not repeat the act for this."),
                    Ok(Err(_)) => format!("driver-log write unconfirmed for audit {audit}. Do not repeat the act for this."),
                    Err(_) => format!("driver-log commit still pending for audit {audit}. Do not repeat the act for this."),
                }
            }
            Ok(Err(_)) => dropped("error"),
            Err(_) => dropped("timeout"),
        };
        match result {
            Ok(reply) => reply["log_warning"] = json!(warning),
            Err(e) => *e = anyhow::anyhow!("{e}; {warning}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn commit_after_reply(allow_commit: bool) {
        use std::time::Duration;
        use tokio::sync::oneshot;
        use tokio::time::timeout;

        let storage = Storage::memory().await.unwrap();
        let bridge = SignalingBridge::new();
        let mut events = bridge.subscribe();
        storage.create_session("driver", "Driver", None).await.unwrap();
        let actor = ControlActor { session_id: "driver".into(), participant_id: 1, slug: "agent".into() };
        let mask = super::super::account_mask::AccountMask::read(&storage).await.unwrap();
        let log = DriverLog::new(mask, 1, "reviewed").unwrap();
        log.attempted();

        // The fixture has one SQLite worker. Hold it inside the real COMMIT
        // until the caller answers, then either let COMMIT finish or refuse it.
        let (entered, entering) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let mut entered = Some(entered);
        let mut conn = storage.pool().acquire().await.unwrap();
        conn.lock_handle().await.unwrap().set_commit_hook(move || {
            let Some(entered) = entered.take() else { return true };
            let _ = entered.send(());
            released.recv_timeout(Duration::from_secs(5)).is_ok() && allow_commit
        });
        drop(conn);

        let write_storage = storage.clone();
        let mut caller = tokio::spawn(async move {
            let mut result = Ok(json!({"result":{"status":"ok"}}));
            log.record(&bridge, &write_storage, &actor, "worker", "send", "test line", &mut result).await;
            result.unwrap()
        });
        timeout(Duration::from_secs(5), entering).await.unwrap().unwrap();
        let reply_before_commit = timeout(Duration::from_secs(2), &mut caller).await;
        assert_eq!(storage.database_writes().writes_lost, 0, "an outstanding COMMIT is not yet a loss");
        release.send(()).unwrap();
        let reply = reply_before_commit.expect("the reply must return while COMMIT is still held").unwrap();
        assert!(reply["log_warning"].as_str().is_some_and(|line| line.contains("pending")));
        timeout(Duration::from_secs(5), async {
            loop {
                let saved = storage.session_document_by_slug("driver", "driver-log").await.unwrap().is_some();
                let lost = storage.database_writes().writes_lost;
                if saved || lost != 0 {
                    assert_eq!(saved, allow_commit);
                    assert_eq!(lost, u64::from(!allow_commit));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the task must observe the eventual COMMIT outcome");
        if allow_commit {
            let event = timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            assert!(matches!(event, SignalingEvent::DocChanged { session_id, slug: Some(slug) }
                if session_id == "driver" && slug == "driver-log"));
        } else {
            assert!(events.try_recv().is_err(), "a rolled-back line must not refresh the document");
        }
    }

    #[tokio::test]
    async fn driver_log_reply_is_bounded_and_a_late_commit_persists() {
        commit_after_reply(true).await;
    }

    #[tokio::test]
    async fn driver_log_reply_is_bounded_and_a_late_commit_failure_is_counted() {
        commit_after_reply(false).await;
    }

    #[tokio::test]
    async fn driver_log_counts_a_line_discarded_before_commit() {
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::open_waiting(&temp.path().join("classic.db"), Duration::from_secs(2))
            .await.unwrap();
        storage.create_session("driver", "Driver", None).await.unwrap();
        let actor = ControlActor { session_id: "driver".into(), participant_id: 1, slug: "agent".into() };
        let mask = super::super::account_mask::AccountMask::read(&storage).await.unwrap();
        let log = DriverLog::new(mask, 1, "reviewed").unwrap();
        log.attempted();
        let mut result = Ok(json!({"result":{"status":"ok"}}));

        let writer = storage.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        log.record(&SignalingBridge::new(), &storage, &actor, "worker", "send", "test line", &mut result).await;
        writer.rollback().await.unwrap();

        assert!(result.unwrap()["log_warning"].is_string());
        assert!(storage.session_document_by_slug("driver", "driver-log").await.unwrap().is_none());
        assert_eq!(storage.database_writes().writes_lost, 1, "one line timed out before COMMIT");
    }

    #[tokio::test]
    async fn driver_log_classifies_a_nested_commit_before_the_outer_success() {
        let storage = Storage::memory().await.unwrap();
        let mask = super::super::account_mask::AccountMask::read(&storage).await.unwrap();
        let log = DriverLog::new(mask, 1, "reviewed").unwrap();
        log.attempted();
        for (state, wanted) in [
            ("unknown", Some("outcome unknown")), ("failed", Some("failed")),
            ("refused", None), ("committed", Some("ok")),
        ] {
            let result = Ok(json!({"result":{"commit":{"state":state}}}));
            assert_eq!(log.outcome(&result), wanted, "{state}");
        }
    }

    #[tokio::test]
    async fn driver_log_classifies_native_reports_and_refused_terminal_opens() {
        let storage = Storage::memory().await.unwrap();
        let mask = super::super::account_mask::AccountMask::read(&storage).await.unwrap();
        let log = DriverLog::new(mask, 1, "reviewed").unwrap();
        log.attempted();
        for (state, expected) in [("failed", Some("failed")), ("unknown", Some("outcome unknown")),
            ("nothing_to_do", None), ("succeeded", Some("ok")), ("waiting", Some("queued"))] {
            let result = Ok(json!({"result":{"report":{"state":state}}}));
            assert_eq!(log.outcome(&result), expected, "{state}");
        }
        assert_eq!(log.outcome(&Ok(json!({"result":{"opened":false}}))), None);
        let saved = json!({"result":{"did":true,"answer":{"saved":true,"tag":"follow-up",
            "state":"nothing_to_do","code":"waits_for_the_turn_end"}}});
        assert_eq!(log.outcome(&Ok(saved)), Some("queued"));
    }
}
