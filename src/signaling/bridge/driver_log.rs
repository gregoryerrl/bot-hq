//! One Driver log line, written in the transaction of the operation it names.
//! The reason is for the record. Nothing here changes an answer or message.
use super::*;
use crate::storage::{ControlActor, SessionTrayEntry};

pub(super) struct DriverLog {
    pub audit: i64,
    pub why: String,
    mask: super::account_mask::AccountMask,
}

impl DriverLog {
    pub async fn new(storage: &Storage, audit: i64, why: &str) -> Result<Self> {
        anyhow::ensure!(!why.trim().is_empty() && why.chars().count() <= 600 &&
            !why.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "why must be one line of 1 to 600 characters");
        let mask = super::account_mask::AccountMask::read(storage).await?;
        let why = crate::policy::secret_scan::redact_string(why.trim().into());
        Ok(Self { audit, why: mask.string(&why).unwrap_or(why), mask })
    }

    pub async fn append_on(
        &self, conn: &mut sqlx::SqliteConnection, actor: &ControlActor, session: &str, action: &str,
        answer: Option<(&SessionTrayEntry, &str)>,
    ) -> Result<()> {
        let at = crate::storage::now_utc();
        // Mask complete fields before shortening the question. Keep Markdown
        // in the prompt or reason from creating a link or another log entry.
        let field = |value: &str, max| {
            let clean = crate::policy::secret_scan::redact(value);
            let masked = self.mask.string(&clean);
            let mut escaped = String::new();
            for c in super::control_since::line(masked.as_deref().unwrap_or(&clean), max).chars() {
                if matches!(c, '\\' | '[' | ']' | '<' | '>' | '*' | '_' | '|' | '`') { escaped.push('\\'); }
                escaped.push(c);
            }
            escaped
        };
        let mut line = format!("- {at} · {} · {action}", field(session, usize::MAX));
        if let Some((row, picked)) = answer {
            line.push_str(&format!(" · {} · {} · {}", field(&row.choice_id, usize::MAX),
                field(&row.prompt, 160), field(picked, usize::MAX)));
        }
        line.push_str(&format!(" · {} · audit {}", field(&self.why, usize::MAX), self.audit));
        // Append in SQLite so two simultaneous actions keep both lines.
        // A body can be large. Leave its author, marks and promotion intact.
        sqlx::query(
            "INSERT INTO session_documents (session_id, slug, body, created_at, updated_at, last_writer) \
             VALUES (?, 'driver-log', ?, ?, ?, ?) ON CONFLICT(session_id, slug) DO UPDATE SET \
             body = session_documents.body || char(10) || excluded.body, updated_at = excluded.updated_at"
        ).bind(&actor.session_id).bind(line).bind(&at).bind(&at).bind(&actor.slug).execute(conn).await?;
        Ok(())
    }
}
