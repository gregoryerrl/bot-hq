//! `findings` table: the reviewer sign-off gate's persistence layer. The
//! reviewer files findings via `eyes_flag`; the executor resolves them via
//! `disposition_finding`. An `open` `blocking` finding gates `git commit` (the
//! MCP `check_open_findings` tool is the prompted primary; the pre-commit /
//! pre-push hooks are the mechanical backstop). Mirrors `tray.rs`'s shape.

use super::*;

/// How a caller-supplied finding id resolved — see `resolve_finding_uid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingUidResolution {
    Exact(String),
    UniquePrefix(String),
    Ambiguous(Vec<String>),
    TooShort,
    Unknown,
}


/// Full column projection for a `Finding` — shared by every read so they can't
/// drift (mirrors `tray.rs::TRAY_COLUMNS`).
/// The one predicate that decides "an open blocking finding gates this
/// session's commit/push" — bound `session_id`, oldest first. Shared with the
/// pre-commit/pre-push hook (`policy/hooks.rs`), which reads the DB over its
/// own read-only connection and used to spell this text a second time (round
/// 10): two spellings of a gate predicate can drift in one direction silently.
///
/// A finding that names one card stops that card, and no commit once the card
/// is withdrawn; in every other state of the card, and when its row is not
/// there, it stops commits like one that names no card.
pub const OPEN_BLOCKING_FOR_SESSION: &str =
    "WHERE session_id = ? AND status = 'open' AND severity = 'blocking' AND NOT EXISTS ( \
         SELECT 1 FROM session_tray t WHERE t.choice_id = findings.gate_id \
         AND t.session_id = findings.session_id AND t.status = 'withdrawn') \
     ORDER BY id ASC";

const FINDING_COLUMNS: &str = "id, session_id, finding_uid, agent, severity, summary, \
     code_ref, status, disposition_reason, disposed_by, created_at, updated_at, \
     raise_count, reviewer_approved, gate_id";

impl Storage {
    /// Insert a fresh finding in `open` status. Returns the row id. The session
    /// must already exist (FK).
    pub async fn insert_finding(
        &self,
        session_id: &str,
        finding_uid: &str,
        agent: &str,
        severity: FindingSeverity,
        summary: &str,
        code_ref: Option<&str>,
    ) -> Result<i64> {
        self.insert_finding_for_gate(session_id, finding_uid, agent, severity, summary, code_ref, None)
            .await
    }

    /// [`Self::insert_finding`] plus the queued outward publish the finding is
    /// about (0083): a gate's full choice_id vetoes only that gate at
    /// settlement, `"none"` vetoes no queued publish, `None` keeps the
    /// fail-closed withdraw-all. The bridge resolves and validates the id.
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_finding_for_gate(
        &self,
        session_id: &str,
        finding_uid: &str,
        agent: &str,
        severity: FindingSeverity,
        summary: &str,
        code_ref: Option<&str>,
        gate_id: Option<&str>,
    ) -> Result<i64> {
        // F10: a finding is agent text — its summary and code ref are redacted
        // before they are stored (and `latest_open_finding_by_summary` redacts
        // its probe the same way, so a re-raise still dedupes).
        let summary = crate::policy::secret_scan::redact(summary);
        let code_ref = code_ref.map(crate::policy::secret_scan::redact);
        let now = now_utc();
        let res = self.fenced_execute(sqlx::query(
            "INSERT INTO findings \
                (session_id, finding_uid, agent, severity, summary, code_ref, status, created_at, updated_at, gate_id) \
             VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?)",
        )
        .bind(session_id)
        .bind(finding_uid)
        .bind(agent)
        .bind(severity.as_str())
        .bind(summary.as_ref())
        .bind(code_ref.as_deref())
        .bind(&now)
        .bind(&now)
        .bind(gate_id)
        )
        .await
        .with_context(|| format!("inserting finding {finding_uid} for session {session_id}"))?;
        Ok(res.last_insert_rowid())
    }

    /// Disposition an OPEN finding (fixed / rebutted / stale). Only flips a row
    /// still in `open` status, so a duplicate/stale call is a no-op. Returns the
    /// number of rows affected (0 = uid unknown or already resolved). `reason`
    /// requiredness for fixed/rebutted is enforced at the bridge layer.
    pub async fn disposition_finding(
        &self,
        session_id: &str,
        finding_uid: &str,
        status: FindingStatus,
        reason: Option<&str>,
        disposed_by: &str,
    ) -> Result<u64> {
        // SESSION-SCOPED (EYES 6f774d93): this write opens a commit gate;
        // scoping is defense in depth under the scoped resolver above.
        // F10: the reason is the executor's text — redacted before it is stored.
        let reason = reason.map(crate::policy::secret_scan::redact);
        let res = self.fenced_execute(sqlx::query(
            "UPDATE findings \
             SET status = ?, disposition_reason = ?, disposed_by = ?, updated_at = ? \
             WHERE finding_uid = ? AND session_id = ? AND status = 'open'",
        )
        .bind(status.as_str())
        .bind(reason.as_deref())
        .bind(disposed_by)
        .bind(now_utc())
        .bind(finding_uid)
        .bind(session_id)
        )
        .await
        .with_context(|| format!("dispositioning finding {finding_uid}"))?;
        Ok(res.rows_affected())
    }

    /// Count OPEN BLOCKING findings for a session — the gate's hot path
    /// (`check_open_findings` + the git hooks). `advisory` is excluded by design.
    pub async fn count_open_blocking_findings(&self, session_id: &str) -> Result<i64> {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM findings {OPEN_BLOCKING_FOR_SESSION}"))
        .bind(session_id)
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("counting open blocking findings for {session_id}"))?;
        Ok(n)
    }

    /// The blocking findings, whatever became of them, whose one card is
    /// withdrawn: the open ones among them stop no commit
    /// ([`OPEN_BLOCKING_FOR_SESSION`]), while the same command stays refused.
    pub async fn findings_that_stopped_a_card(&self, session_id: &str) -> Result<Vec<Finding>> {
        let rows = sqlx::query_as::<_, Finding>(&format!(
            "SELECT {FINDING_COLUMNS} FROM findings WHERE session_id = ? AND severity = 'blocking' AND gate_id IN ( \
                 SELECT choice_id FROM session_tray t WHERE t.session_id = findings.session_id AND t.status = 'withdrawn') \
             ORDER BY id ASC"
        ))
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// All OPEN BLOCKING findings for a session, oldest-first — for the gate's
    /// block message that lists the offenders the agent must disposition.
    pub async fn open_blocking_findings_for_session(
        &self,
        session_id: &str,
    ) -> Result<Vec<Finding>> {
        let rows = sqlx::query_as::<_, Finding>(&format!(
            "SELECT {FINDING_COLUMNS} FROM findings {OPEN_BLOCKING_FOR_SESSION}"
        ))
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Every finding for a session, oldest-first — the full `check_open_findings`
    /// view and (later) the UI panel.
    pub async fn findings_for_session(&self, session_id: &str) -> Result<Vec<Finding>> {
        let rows = sqlx::query_as::<_, Finding>(&format!(
            "SELECT {FINDING_COLUMNS} FROM findings WHERE session_id = ? ORDER BY id ASC"
        ))
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Look up a single finding by its public uid. None when absent.
    /// UNSCOPED by session — safe only because every caller reaches it AFTER
    /// a session-scoped mutation reported `affected != 0` (EYES 6f774d93:
    /// this module's isolation now lives in its callers; new callers must
    /// scope first or thread a session id here).
    pub async fn get_finding(&self, finding_uid: &str) -> Result<Option<Finding>> {
        let row = sqlx::query_as::<_, Finding>(&format!(
            "SELECT {FINDING_COLUMNS} FROM findings WHERE finding_uid = ?"
        ))
        .bind(finding_uid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Most recent OPEN finding with this exact summary about the same gate —
    /// the re-raise dedup target for `eyes_flag`. None when no open finding
    /// matches. One that names no gate matches one filed with "none" too, and
    /// never one that names a card: that one stops commits only until its card
    /// is withdrawn.
    pub async fn latest_open_finding_by_summary(
        &self,
        session_id: &str,
        summary: &str,
        gate: Option<&str>,
    ) -> Result<Option<Finding>> {
        // F10: compared as it was stored — redacted (see `insert_finding_for_gate`).
        let summary = crate::policy::secret_scan::redact(summary);
        let row = sqlx::query_as::<_, Finding>(&format!(
            "SELECT {FINDING_COLUMNS} FROM findings \
             WHERE session_id = ?1 AND summary = ?2 AND status = 'open' \
             AND (gate_id IS ?3 OR (?3 IS NULL AND gate_id = 'none')) \
             ORDER BY id DESC LIMIT 1"
        ))
        .bind(session_id)
        .bind(summary.as_ref())
        .bind(gate)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Bump a finding's `raise_count` (a genuine, turn-guarded re-raise) and
    /// touch `updated_at`. Returns rows affected (0 if the uid is unknown).
    /// UNSCOPED by session — safe only because its one caller resolves the
    /// uid through the session-scoped `latest_open_finding_by_summary` first
    /// (EYES 6f774d93; same caveat as `get_finding`).
    pub async fn increment_raise_count(&self, finding_uid: &str) -> Result<u64> {
        // #216 A3: fenced like the finding it re-raises.
        let res = self.fenced_execute(sqlx::query(
            "UPDATE findings SET raise_count = raise_count + 1, updated_at = ? \
             WHERE finding_uid = ?",
        )
        .bind(now_utc())
        .bind(finding_uid))
        .await
        .with_context(|| format!("incrementing raise_count for {finding_uid}"))?;
        Ok(res.rows_affected())
    }

    /// EYES confirms a finding's resolution (`approve_finding`): set
    /// Open ADVISORY findings for a session (1.0.0 Batch 9 T13): advisory-
    /// open-at-close is specified behavior, but a bare "ok" that never
    /// mentions them is how three open advisories sailed silently through a
    /// close in the dissected session.
    pub async fn open_advisory_count(&self, session_id: &str) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM findings \
             WHERE session_id = ? AND status = 'open' AND severity = 'advisory'",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }

    /// Resolve a possibly-truncated finding id (1.0.0 Batch 9 T1). Exact hit
    /// wins; otherwise a UNIQUE prefix of >= 8 chars resolves; shorter input,
    /// several matches, or none each get their own answer so the caller can
    /// say something actionable instead of the old success-shaped no-op.
    pub async fn resolve_finding_uid(
        &self,
        session_id: &str,
        input: &str,
    ) -> Result<FindingUidResolution> {
        // SESSION-SCOPED on every branch (EYES blocking 6f774d93): the
        // resolution feeds the commit gate, and an unscoped prefix would let
        // any participant clear ANOTHER session's blocking finding with an
        // 8-char id quoted in a transcript — exactly the ids reports quote.
        let exact: Option<(String,)> = sqlx::query_as(
            "SELECT finding_uid FROM findings WHERE finding_uid = ? AND session_id = ?",
        )
        .bind(input)
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((uid,)) = exact {
            return Ok(FindingUidResolution::Exact(uid));
        }
        if input.len() < 8 {
            return Ok(FindingUidResolution::TooShort);
        }
        // ESCAPE the LIKE metacharacters: a uuid prefix never contains them,
        // but the input is caller-supplied text.
        let pat = format!("{}%", input.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT finding_uid FROM findings \
             WHERE finding_uid LIKE ? ESCAPE '\\' AND session_id = ? LIMIT 5",
        )
        .bind(&pat)
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        match rows.len() {
            0 => Ok(FindingUidResolution::Unknown),
            1 => Ok(FindingUidResolution::UniquePrefix(rows[0].0.clone())),
            _ => Ok(FindingUidResolution::Ambiguous(
                rows.into_iter().map(|(u,)| u).collect(),
            )),
        }
    }

    /// `reviewer_approved = 1`, clearing the escalation signal. Returns rows
    /// affected (0 if the uid is unknown). Non-gating — purely signal-clearing.
    pub async fn approve_finding(&self, session_id: &str, finding_uid: &str) -> Result<u64> {
        // Same session scope as disposition (EYES 6f774d93) — non-gating, but
        // the cross-session reach was identical.
        let res = self.fenced_execute(sqlx::query(
            "UPDATE findings SET reviewer_approved = 1, updated_at = ? \
             WHERE finding_uid = ? AND session_id = ?",
        )
        .bind(now_utc())
        .bind(finding_uid)
        .bind(session_id)
        )
        .await
        .with_context(|| format!("approving finding {finding_uid}"))?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seed(s: &Storage) {
        s.create_session("s1", "t", None).await.unwrap();
    }

    #[tokio::test]
    async fn insert_count_disposition_flow() {
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.insert_finding(
            "s1",
            "f1",
            "eyes",
            FindingSeverity::Blocking,
            "NPE: job reads adAccount->id but command aliased it",
            Some("ReconcileMetaData.php:42"),
        )
        .await
        .unwrap();
        // An advisory finding must NOT count toward the gate.
        s.insert_finding(
            "s1",
            "f2",
            "eyes",
            FindingSeverity::Advisory,
            "nit: rename variable",
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            s.count_open_blocking_findings("s1").await.unwrap(),
            1,
            "only the blocking finding counts"
        );

        // Dispositioning the blocking one clears the gate.
        let n = s
            .disposition_finding("s1", "f1", FindingStatus::Fixed, Some("fixed in abc123"), "hands")
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            s.count_open_blocking_findings("s1").await.unwrap(),
            0,
            "a disposed finding no longer gates"
        );

        // Idempotent: a second disposition of the same uid is a no-op.
        assert_eq!(
            s.disposition_finding("s1", "f1", FindingStatus::Fixed, Some("x"), "hands")
                .await
                .unwrap(),
            0,
            "already-resolved finding flips no rows"
        );

        let one = s.get_finding("f1").await.unwrap().unwrap();
        assert_eq!(one.status, "fixed");
        assert_eq!(one.disposed_by.as_deref(), Some("hands"));
        assert_eq!(one.disposition_reason.as_deref(), Some("fixed in abc123"));

        // Exercise the storage boundary directly, before any bridge masking.
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED};
        s.insert_finding("s1", "f3", "eyes", FindingSeverity::Advisory, "reference", Some(CANARY_ASSIGNMENT)).await.unwrap();
        s.disposition_finding("s1", "f3", FindingStatus::Fixed, Some(CANARY_ASSIGNMENT), "hands").await.unwrap();
        let masked = s.get_finding("f3").await.unwrap().unwrap();
        assert_eq!(masked.code_ref.as_deref(), Some(CANARY_REDACTED));
        assert_eq!(masked.disposition_reason.as_deref(), Some(CANARY_REDACTED));
    }

    #[tokio::test]
    async fn open_blocking_list_is_ordered_and_scoped() {
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.create_session("s2", "t", None).await.unwrap();
        s.insert_finding("s1", "f1", "eyes", FindingSeverity::Blocking, "bug A", None)
            .await
            .unwrap();
        s.insert_finding("s1", "f2", "eyes", FindingSeverity::Blocking, "bug B", None)
            .await
            .unwrap();
        s.insert_finding("s2", "f3", "eyes", FindingSeverity::Blocking, "other session", None)
            .await
            .unwrap();

        let open = s.open_blocking_findings_for_session("s1").await.unwrap();
        assert_eq!(open.len(), 2, "scoped to the session");
        assert_eq!(open[0].summary, "bug A", "oldest-first");
        assert_eq!(open[1].summary, "bug B");
        assert_eq!(s.findings_for_session("s1").await.unwrap().len(), 2);
    }

    /// A finding aimed at one card stops that card alone: once it is withdrawn
    /// commits go on, and the finding stays open. In every other state of the
    /// card, for another session's card, for none and for a row that is not
    /// there it stops commits. The purge keeps what decides this.
    #[tokio::test]
    async fn a_finding_whose_one_card_is_withdrawn_stops_no_commit() {
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.create_session("s2", "t", None).await.unwrap();
        const GOES_ON: &str = "withdrawn";
        let states = ["queued", "pending", "answered", "superseded", "auto_running", "auto_resolved", GOES_ON];
        for state in states {
            s.insert_tray_entry("s1", state, "hands", crate::storage::QuestionKind::Choice, "q?", None, None, None).await.unwrap();
            sqlx::query("UPDATE session_tray SET status = ?1, asked_at = '2000-01-01T00:00:00Z' WHERE choice_id = ?1")
                .bind(state).execute(s.pool()).await.unwrap();
        }
        s.insert_tray_entry("s2", "elsewhere", "hands", crate::storage::QuestionKind::Choice, "q?", None, None, None).await.unwrap();
        s.withdraw_tray_entry("elsewhere").await.unwrap();
        let gates = states.into_iter().chain(["elsewhere", "missing", "none"]);
        for gate in gates {
            s.insert_finding_for_gate("s1", &format!("f-{gate}"), "eyes", FindingSeverity::Blocking, gate, None, Some(gate)).await.unwrap();
        }
        s.insert_finding("s1", "f-no-gate", "eyes", FindingSeverity::Blocking, "no gate", None).await.unwrap();
        s.insert_finding_for_gate("s1", "f-advice", "eyes", FindingSeverity::Advisory, "advice", None, Some(GOES_ON)).await.unwrap();

        for round in ["at first", "after the purge"] {
            let open = s.open_blocking_findings_for_session("s1").await.unwrap();
            let open: Vec<&str> = open.iter().map(|f| f.finding_uid.as_str()).collect();
            assert_eq!(
                open,
                ["f-queued", "f-pending", "f-answered", "f-superseded", "f-auto_running", "f-auto_resolved", "f-elsewhere",
                 "f-missing", "f-none", "f-no-gate"],
                "{round}"
            );
            assert_eq!(s.count_open_blocking_findings("s1").await.unwrap(), 10, "{round}: the count is the same rule");
            let stopped = s.findings_that_stopped_a_card("s1").await.unwrap();
            assert_eq!(stopped.iter().map(|f| f.finding_uid.as_str()).collect::<Vec<_>>(), ["f-withdrawn"], "{round}");
            assert_eq!(s.get_finding("f-withdrawn").await.unwrap().unwrap().status, "open");
            let gc = s.purge_resolved_tray(90).await.unwrap();
            assert_eq!(gc.purged, 0, "{round}: a row an open finding names stays");
            assert!(gc.left.contains(&GOES_ON.to_string()), "{round}: and is reported: {:?}", gc.left);
        }

        // Answered, the finding no longer keeps its card.
        s.disposition_finding("s1", "f-withdrawn", FindingStatus::Fixed, Some("done"), "hands").await.unwrap();
        s.purge_resolved_tray(90).await.unwrap();
        assert!(s.get_tray_entry(GOES_ON).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rebutted_clears_the_gate_too() {
        // §6 decision #2: a rebuttal (HANDS disagrees, with a reason) resolves the
        // finding without EYES agreement — no deadlock.
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.insert_finding("s1", "f1", "eyes", FindingSeverity::Blocking, "disputed bug", None)
            .await
            .unwrap();
        s.disposition_finding(
            "s1",
            "f1",
            FindingStatus::Rebutted,
            Some("tests prove the path is unreachable"),
            "hands",
        )
        .await
        .unwrap();
        assert_eq!(s.count_open_blocking_findings("s1").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn reraise_target_increment_and_approve() {
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.insert_finding("s1", "f1", "eyes", FindingSeverity::Blocking, "dup bug", None)
            .await
            .unwrap();
        // An OPEN same-summary finding is the dedup target.
        let found = s
            .latest_open_finding_by_summary("s1", "dup bug", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.finding_uid, "f1");
        assert_eq!(found.raise_count, 1);
        assert_eq!(found.reviewer_approved, 0);
        // A later one about a card hides it from nobody, and is found by its
        // own gate alone.
        s.insert_finding_for_gate("s1", "f-card", "eyes", FindingSeverity::Blocking, "dup bug", None, Some("card")).await.unwrap();
        for (gate, uid) in [(None, Some("f1")), (Some("card"), Some("f-card")), (Some("other"), None), (Some("none"), None)] {
            let found = s.latest_open_finding_by_summary("s1", "dup bug", gate).await.unwrap();
            assert_eq!(found.as_ref().map(|f| f.finding_uid.as_str()), uid, "{gate:?}");
        }
        // A disposed finding is NOT a dedup target (a re-flag becomes a fresh one).
        s.disposition_finding("s1", "f1", FindingStatus::Fixed, Some("done"), "hands")
            .await
            .unwrap();
        assert!(s
            .latest_open_finding_by_summary("s1", "dup bug", None)
            .await
            .unwrap()
            .is_none());
        // increment + approve mechanics.
        assert_eq!(s.increment_raise_count("f1").await.unwrap(), 1);
        assert_eq!(s.get_finding("f1").await.unwrap().unwrap().raise_count, 2);
        assert_eq!(s.approve_finding("s1", "f1").await.unwrap(), 1);
        assert_eq!(s.get_finding("f1").await.unwrap().unwrap().reviewer_approved, 1);
    }

    /// The findings re-raise turn-evidence guard's actual question: has anyone
    /// OTHER than the filer had a turn since the last raise?
    ///
    /// Inherited from `has_message_from_author_since_detects_turn` when that
    /// name-bearing predecessor was deleted (round 6, F6). The predecessor had
    /// four test callers and the surviving function had **none** — so deleting
    /// the dead code without moving its tests would have removed the only
    /// coverage of this behaviour while leaving the live path bare. The
    /// `origin = 'participant'` case below was never asserted at all.
    #[tokio::test]
    async fn has_message_from_other_participant_since_detects_a_peer_turn() {
        let s = Storage::memory().await.unwrap();
        seed(&s).await;
        s.post_to_channel("s1", "participant", Some("hands"), crate::storage::MessageKind::Text.as_str(), "looking", None)
        .await
        .unwrap();
        // Fixed-string bounds avoid wall-clock flakiness.
        let past = "2000-01-01T00:00:00.000Z";
        let future = "2999-01-01T00:00:00.000Z";
        // hands spoke, so from EYES' vantage a peer has had a turn.
        assert!(s
            .has_message_from_other_participant_since("s1", "eyes", past)
            .await
            .unwrap());
        // ...but not from hands' own: `author <> ?` excludes the filer, which is
        // the whole point — a participant cannot supply its own turn evidence.
        assert!(!s
            .has_message_from_other_participant_since("s1", "hands", past)
            .await
            .unwrap());
        // A bound in the future admits nothing.
        assert!(!s
            .has_message_from_other_participant_since("s1", "eyes", future)
            .await
            .unwrap());

        // `origin = 'participant'` is load-bearing and was untested: a host
        // system_notice or the user's own reply must not stand in for a peer
        // turn. Both are written with `author = 'user'` / origin `user`.
        let s2 = Storage::memory().await.unwrap();
        seed(&s2).await;
        s2.post_to_channel("s1", "user", None, crate::storage::MessageKind::Text.as_str(), "any update?", None)
            .await
            .unwrap();
        assert!(
            !s2.has_message_from_other_participant_since("s1", "hands", past)
                .await
                .unwrap(),
            "a user message is not a peer turn — without the origin filter the \
             re-raise guard escalates on the user's own prompt"
        );
    }
}
