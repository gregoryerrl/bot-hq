//! `findings` bridge methods — server-side logic for the reviewer sign-off
//! gate. A participant holding `FileFinding` files via `eyes_flag`; one holding
//! `DispositionFinding` resolves via `disposition_finding`; the gate's
//! prompted-primary read is `check_open_findings`. Thin bridge→storage,
//! mirroring the other tool surfaces. Access is by CAPABILITY, enforced in
//! `jsonrpc.rs::call_tool` (`caller.capabilities.allows_tool`) — no agent name
//! is compared anywhere (rc3 D10/D16; `agents/capability.rs::required_for`).

use super::*;
use crate::storage::row_begins::PUBLISH_HELD;
use crate::storage::{Finding, FindingSeverity, FindingStatus};
use uuid::Uuid;

impl SignalingBridge {
    /// Storage handle or a descriptive error (test bridges may have none).
    async fn findings_storage(&self) -> Result<Storage> {
        self.storage
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("findings: storage is not wired into this bridge"))
    }

    /// EYES files a review finding. Returns the generated `finding_uid` the
    /// HANDS agent passes to `disposition_finding`.
    pub async fn eyes_flag(
        &self,
        session_id: String,
        agent: String,
        severity: FindingSeverity,
        summary: String,
        code_ref: Option<String>,
    ) -> Result<String> {
        self.eyes_flag_for_gate(session_id, agent, severity, summary, code_ref, None)
            .await
    }

    /// [`Self::eyes_flag`] with the queued outward publish the finding is
    /// about (feedback #42/#43). `gate_id` is a QUEUED gate's id (full, or a
    /// unique 8+ prefix) → a blocking finding withdraws only that publish;
    /// `"none"` → it withdraws no queued publish; omitted → the fail-closed
    /// default, every publish queued before it. Only an EXPLICIT id narrows
    /// the veto — never a gate id mentioned in the summary or code_ref (plan
    /// review M2: prose that cites another gate must not mis-target).
    pub async fn eyes_flag_for_gate(
        &self,
        session_id: String,
        agent: String,
        severity: FindingSeverity,
        summary: String,
        code_ref: Option<String>,
        gate_id: Option<String>,
    ) -> Result<String> {
        let storage = self.findings_storage().await?;
        let gate = match gate_id.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(g) if g.eq_ignore_ascii_case("none") => Some("none".to_string()),
            Some(g) => Some(Self::resolve_queued_gate_or_bail(&storage, &session_id, g).await?),
        };

        // Re-raise dedup: if an OPEN finding with the same summary already exists,
        // don't insert a duplicate. Bump its raise_count — but ONLY if somebody
        // ELSE has had a turn since it was last raised, so a double-flag before
        // the peer's turn (buffer / turn-boundary latency) can't false-escalate.
        //
        // rc3 D10: was an author-NAMED predicate asking for `"brian"`, which
        // under role-derived slugs matches nothing — the escalation would have
        // stopped firing entirely, silently. "Anyone but the filer" is the same
        // question asked without naming an agent. (That predecessor,
        // `has_message_from_author_since`, was deleted in round 6 once this was
        // its only remaining reader; do not grep for it.)
        //
        // A re-raise that names a DIFFERENT gate is not a duplicate: it is the
        // same defect found in a new publish (the executor re-issued without
        // fixing it), and only a row of its own can veto that one.
        if let Some(existing) = storage
            .latest_open_finding_by_summary(&session_id, &summary, gate.as_deref())
            .await?
        {
            let peer_acted = storage
                .has_message_from_other_participant_since(&session_id, &agent, &existing.updated_at)
                .await
                .unwrap_or(false);
            if peer_acted {
                storage.increment_raise_count(&existing.finding_uid).await?;
                let _ = self
                    .event_tx
                    .send(SignalingEvent::FindingsChanged { session_id });
            }
            // Either way return the existing finding's id — no duplicate row.
            return Ok(existing.finding_uid);
        }

        let uid = Uuid::new_v4().to_string();
        storage
            .insert_finding_for_gate(
                &session_id,
                &uid,
                &agent,
                severity,
                &summary,
                code_ref.as_deref(),
                gate.as_deref(),
            )
            .await?;
        // A REVISE (feedback #69; EYES cd098697): the executor is told once,
        // in the channel, that its publish is held and the two ways out —
        // `gate_status` says the same until it moves.
        // …never for a queued CLOSE card, which has no body to revise and is
        // not held by an advisory (EYES d95f95c7).
        let is_close = match gate.as_deref() {
            Some(g) if g != "none" => storage
                .get_tray_entry(g)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.kind == crate::storage::QuestionKind::Close.as_str()),
            _ => false,
        };
        if let (FindingSeverity::Advisory, Some(gate), false) = (severity, gate.as_deref().filter(|g| *g != "none"), is_close) {
            let text = format!(
                "{PUBLISH_HELD} {} is HELD for a revision by advisory finding {} ({summary}). It will \
                 not park for the user on its own. Two ways out: change the body file and re-issue the \
                 identical command — the new body is re-posted for the reviewer and this finding is \
                 settled as fixed — or rebut the finding with disposition_finding to let the publish \
                 park unchanged (either way it parks at the reviewer's next turn end, not at once).",
                &gate[..gate.len().min(8)],
                &uid[..8]
            );
            crate::core::post_system_notice(
                &storage,
                Some(self),
                &session_id,
                crate::storage::MessageKind::SystemNotice,
                text,
                None,
            )
            .await;
        }
        let _ = self
            .event_tx
            .send(SignalingEvent::FindingsChanged { session_id });
        Ok(uid)
    }

    /// Resolve a finding's `gate_id` against this session's QUEUED outward
    /// publishes — the only ones a finding can withdraw. Exact id, or a unique
    /// prefix of 8+ characters (the id a reviewer reads in the queued row).
    /// Anything else is an ERROR naming what is queued: a finding aimed at a
    /// gate that cannot be withdrawn (already parked for the user, answered,
    /// or mistyped) must not read as a veto that landed.
    async fn resolve_queued_gate_or_bail(
        storage: &Storage,
        session_id: &str,
        input: &str,
    ) -> Result<String> {
        let wanted = input.to_ascii_lowercase();
        let queued = storage.queued_gates_for_session(session_id).await?;
        if let Some(row) = queued.iter().find(|r| r.choice_id == wanted) {
            return Ok(row.choice_id.clone());
        }
        let listing = if queued.is_empty() {
            "no outward publish is queued in this session".to_string()
        } else {
            format!(
                "queued now: {}",
                queued
                    .iter()
                    .map(|r| format!(
                        "{} `{}`",
                        &r.choice_id[..r.choice_id.len().min(8)],
                        r.command_text.as_deref().unwrap_or("")
                    ))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        if wanted.len() < 8 {
            anyhow::bail!(
                "gate_id '{input}' is shorter than 8 characters — pass the queued publish's gate \
                 id (a unique 8+ prefix works), \"none\", or omit gate_id ({listing})"
            );
        }
        let hits: Vec<&crate::storage::SessionTrayEntry> =
            queued.iter().filter(|r| r.choice_id.starts_with(&wanted)).collect();
        match hits.as_slice() {
            [one] => Ok(one.choice_id.clone()),
            [] => anyhow::bail!(
                "gate_id '{input}' matches no QUEUED outward publish ({listing}). A finding can \
                 only withdraw a publish still queued for review — a card already parked for \
                 the user is theirs to reject; say so in chat. Pass \"none\" for a finding about \
                 no queued publish, or omit gate_id to withdraw every queued publish."
            ),
            many => anyhow::bail!(
                "gate_id prefix '{input}' matches {} queued publishes — use more characters ({listing})",
                many.len()
            ),
        }
    }

    /// Resolve a caller-supplied finding id within `session_id` or bail with
    /// the actionable error (T1's three arms, shared by disposition AND
    /// approve so the two paths cannot disagree about what a bad id means —
    /// approve briefly swallowed these and answered a 6-char id with the
    /// success-shaped "not found" this whole fix exists to kill).
    async fn resolve_finding_or_bail(
        storage: &Storage,
        session_id: &str,
        input: &str,
    ) -> Result<String> {
        match storage.resolve_finding_uid(session_id, input).await? {
            crate::storage::FindingUidResolution::Exact(uid)
            | crate::storage::FindingUidResolution::UniquePrefix(uid) => Ok(uid),
            crate::storage::FindingUidResolution::Ambiguous(matches) => anyhow::bail!(
                "finding id prefix '{input}' matches {} findings ({}) — use more characters",
                matches.len(),
                matches.join(", ")
            ),
            crate::storage::FindingUidResolution::TooShort => anyhow::bail!(
                "finding id '{input}' is shorter than 8 characters — pass the id \
                 from flag_finding / check_open_findings (a unique prefix of 8+ \
                 characters works)"
            ),
            crate::storage::FindingUidResolution::Unknown => anyhow::bail!(
                "no finding matches '{input}' — call check_open_findings for \
                 the open list and pass one of its ids"
            ),
        }
    }

    /// The reviewer (`ApproveFinding`) confirms an escalated finding's resolution — clears the
    /// escalation "awaiting reviewer confirm" signal (sets `reviewer_approved`). NON-
    /// gating: the commit gate is already open once HANDS dispositioned, so this
    /// only closes the soft-escalation loop. Returns a human-readable result.
    pub async fn approve_finding(&self, session_id: String, finding_uid: String) -> Result<String> {
        let storage = self.findings_storage().await?;
        let finding_uid = Self::resolve_finding_or_bail(&storage, &session_id, &finding_uid).await?;
        let affected = storage.approve_finding(&session_id, &finding_uid).await?;
        if affected == 0 {
            return Ok(format!("no-op: finding '{finding_uid}' not found"));
        }
        if let Ok(Some(f)) = storage.get_finding(&finding_uid).await {
            let _ = self
                .event_tx
                .send(SignalingEvent::FindingsChanged {
                    session_id: f.session_id,
                });
        }
        Ok(format!(
            "finding '{finding_uid}' approved by EYES — escalation cleared"
        ))
    }

    /// HANDS dispositions a finding (`fixed` / `rebutted`). Returns a
    /// human-readable result. A `reason` is always supplied by the dispatch
    /// layer (required for both statuses).
    pub async fn disposition_finding(
        &self,
        session_id: String,
        finding_uid: String,
        status: FindingStatus,
        reason: String,
        disposed_by: String,
    ) -> Result<String> {
        let storage = self.findings_storage().await?;
        // Unique-PREFIX resolution, >= 8 chars (1.0.0 Batch 9 T1, dissect #5):
        // reviewers cite findings by short id everywhere humans read them, and
        // the old exact-match answered a truncated id with a success-shaped
        // "no-op … already resolved" — a silent miss on a BLOCKER-clearing
        // call, reproduced live twice during this very run. An ambiguous or
        // unknown id is now an ERROR that lists what is actually open.
        let finding_uid = Self::resolve_finding_or_bail(&storage, &session_id, &finding_uid).await?;
        let affected = storage
            .disposition_finding(&session_id, &finding_uid, status, Some(&reason), &disposed_by)
            .await?;
        if affected == 0 {
            return Ok(format!(
                "no-op: finding '{finding_uid}' is not open (already resolved)"
            ));
        }
        // Refresh the banner — the disposed finding stops gating, so the count
        // drops. Look up its session_id from the (still-present) row.
        if let Ok(Some(f)) = storage.get_finding(&finding_uid).await {
            let _ = self
                .event_tx
                .send(SignalingEvent::FindingsChanged { session_id: f.session_id });
        }
        Ok(format!("finding '{finding_uid}' marked {}", status.as_str()))
    }

    /// The gate's read: open blocking findings for the session. Returns `ok`
    /// when clear, else `blocked: <N> unresolved blocking finding(s)` + a list.
    /// Mirrors `check_commit_message`'s `ok` / `forbidden_word: …` contract.
    pub async fn check_open_findings(&self, session_id: &str) -> Result<String> {
        self.open_findings_verdict(session_id, false).await
    }

    /// The verdict. A blocking finding always comes with its text: it is what
    /// has to be answered before the commit. Open advisories are named by id,
    /// or with their text when `details` asks for it (feedback #165), beside
    /// the blocking ones too. Every call reads the findings and the reviewers'
    /// health afresh either way.
    pub(crate) async fn open_findings_verdict(&self, session_id: &str, details: bool) -> Result<String> {
        let storage = self.findings_storage().await?;
        let open = storage.open_blocking_findings_for_session(session_id).await?;
        // With `details`, a verdict that is about something else has the
        // advisories' texts under it.
        let with_advisories = |verdict: String| async {
            let advisories = if details { open_advisories(&storage, session_id).await } else { Vec::new() };
            if advisories.is_empty() {
                return verdict;
            }
            format!("{verdict}\nand {} advisory finding(s), none blocks:\n{}", advisories.len(), advisory_lines(&advisories))
        };
        let blocking = render_open_findings(&open);
        if blocking != "ok" {
            // Open blocking findings gate first.
            return Ok(with_advisories(blocking).await);
        }
        // Batch 7 fail-closed: a Stalled/Dead reviewer can't have reviewed this
        // change — block commit unless the executor overrode it. No-op when the
        // session has no reviewer, or when every reviewer is healthy.
        //
        // **rc3 D10: "the reviewer" is a registered slug, not the literal
        // `rain`.** Asking for `"rain"`'s health under role-derived slugs would
        // return `None`, and `None` means "healthy" here — the gate would have
        // failed OPEN, silently, which is the one direction this gate must never
        // fail. `session_reviewers` is registered at spawn from the roster's
        // capability snapshots. With several reviewers, ANY of them being down
        // blocks: the change is unreviewed by that one either way.
        //
        // One decision per reviewer, made by the pure fn with BOTH inputs —
        // the event-derived health and the wire-level liveness (round 11: the
        // finder used to fold the liveness in and then hand the decision a
        // literal `false`, so the branch the decision documents as the
        // s-32196a61 fix could never run and the liveness rule lived twice).
        let override_reason = self.reviewer_override_reason(session_id);
        for slug in self.session_reviewers(session_id) {
            let health = self.current_agent_health(session_id, &slug);
            let recent = self.agent_rpc_recent(session_id, &slug, REVIEWER_LIVENESS_WINDOW);
            if let Some(verdict) =
                reviewer_block_decision(true, health.as_deref(), recent, override_reason.as_deref())
            {
                return Ok(with_advisories(verdict).await);
            }
        }
        // T13: advisories don't gate, but a clean "ok" that never names them
        // is how open nits vanish at close. Visibility only — the verdict is
        // still ok and nothing blocks.
        let advisories = open_advisories(&storage, session_id).await;
        let verdict = render_open_advisories(&advisories, details);
        let stopped = storage.findings_that_stopped_a_card(session_id).await.unwrap_or_default();
        let stopped: Vec<String> = stopped.iter().filter(|f| f.status == "open").map(stopped_card_text).collect();
        Ok(match (stopped.is_empty(), verdict.as_str()) {
            (true, _) => verdict,
            (false, "ok") => format!("ok ({})", stopped.join("; ")),
            (false, _) => format!("{verdict}\n({})", stopped.join("; ")),
        })
    }

    /// `flag_finding`'s answer: the id, and for a blocking finding that names a
    /// queued card what it stops and what it does not (feedback #283).
    pub(crate) async fn filed_text(&self, finding_uid: &str) -> Result<String> {
        let filed = format!("finding filed: {finding_uid}");
        let finding = self.findings_storage().await?.get_finding(finding_uid).await?;
        let Some(gate) = finding.filter(|f| f.severity == "blocking").and_then(|f| f.gate_id).filter(|g| g != "none") else {
            return Ok(filed);
        };
        Ok(format!(
            "{filed}. Gate {} is withdrawn when this turn ends; from then on this finding does not stop commits. If \
             the code must stop too, file a finding without a gate.",
            short_id(&gate)
        ))
    }

    /// One finding of the caller's session by its id or an 8+ character prefix
    /// of it (`get_finding`, feedback #87 b): the whole text, where it points,
    /// who filed it, its status and disposition — what `check_open_findings`'s
    /// list and the close card abbreviate.
    pub async fn get_finding(&self, session_id: &str, finding_id: &str) -> Result<String> {
        let storage = self.findings_storage().await?;
        let all = storage.findings_for_session(session_id).await?;
        let exact: Vec<&Finding> = all.iter().filter(|f| f.finding_uid == finding_id).collect();
        let found: Vec<&Finding> = if !exact.is_empty() {
            exact
        } else if finding_id.len() >= FINDING_ID_PREFIX_MIN {
            all.iter().filter(|f| f.finding_uid.starts_with(finding_id)).collect()
        } else {
            return Ok(format!(
                "get_finding: no finding `{finding_id}` in this session (give the full id, or at least \
                 {FINDING_ID_PREFIX_MIN} characters of it)"
            ));
        };
        Ok(match found.as_slice() {
            [] => format!("get_finding: no finding `{finding_id}` in this session"),
            [f] => render_finding(f),
            many => format!(
                "get_finding: `{finding_id}` is the start of {} ids in this session — give more of it",
                many.len()
            ),
        })
    }

    /// All findings for a session — backs the `list_session_findings` Tauri
    /// command (the UI banner + a future detail view).
    pub async fn list_findings_for_session(&self, session_id: &str) -> Result<Vec<Finding>> {
        let storage = self.findings_storage().await?;
        storage.findings_for_session(session_id).await
    }

    /// For the same view: the card each finding stopped, by finding id
    /// ([`Storage::findings_that_stopped_a_card`]).
    pub async fn cards_stopped_by_findings(&self, session_id: &str) -> Result<std::collections::HashMap<String, String>> {
        let stopped = self.findings_storage().await?.findings_that_stopped_a_card(session_id).await?;
        Ok(stopped.into_iter().filter_map(|f| Some((f.finding_uid, f.gate_id?))).collect())
    }
}

/// The shortest prefix `get_finding` resolves — the eight characters a
/// finding is quoted with in chat.
const FINDING_ID_PREFIX_MIN: usize = 8;

async fn open_advisories(storage: &Storage, session_id: &str) -> Vec<Finding> {
    let all = storage.findings_for_session(session_id).await.unwrap_or_default();
    all.into_iter().filter(|f| f.severity == "advisory" && f.status == "open").collect()
}

/// Each advisory with its id, its text and its place.
fn advisory_lines(advisories: &[Finding]) -> String {
    let line = |f: &Finding| {
        let r = f.code_ref.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
        format!("- advisory [{}] {}{}", f.finding_uid, f.summary.trim(), r)
    };
    advisories.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn short_id(id: &str) -> &str {
    id.get(..FINDING_ID_PREFIX_MIN).unwrap_or(id)
}

/// An open blocking finding whose card is withdrawn, for the `ok` verdict.
fn stopped_card_text(f: &Finding) -> String {
    format!(
        "finding {} stopped gate {} and does not stop commits; the same command stays refused until it is dispositioned",
        short_id(&f.finding_uid),
        short_id(f.gate_id.as_deref().unwrap_or_default())
    )
}

/// The ids a short verdict names, as `get_finding` and `disposition_finding`
/// take them.
fn short_ids(findings: &[Finding]) -> String {
    findings.iter().map(|f| short_id(&f.finding_uid)).collect::<Vec<_>>().join(", ")
}

/// The `ok` verdict with the open advisories named, so they are handled during
/// the work rather than at the door (feedback #87 b): by id, or in full.
fn render_open_advisories(advisories: &[Finding], details: bool) -> String {
    if advisories.is_empty() {
        return "ok".to_string();
    }
    if !details {
        return format!(
            "ok — {} advisory finding(s) open, none blocks: {}. get_finding(id) reads one, details: true lists them; \
             disposition each before the close",
            advisories.len(),
            short_ids(advisories)
        );
    }
    format!(
        "ok — {} advisory finding(s) open (non-blocking; they archive undispositioned at close — \
         disposition each with disposition_finding, or read one whole with get_finding):\n{}",
        advisories.len(),
        advisory_lines(advisories)
    )
}

/// One finding, whole, for `get_finding`.
fn render_finding(f: &Finding) -> String {
    let mut out = format!(
        "[{}] {} finding by {}, filed {}, status: {}\n{}",
        f.finding_uid,
        f.severity,
        f.agent,
        f.created_at,
        f.status,
        f.summary.trim()
    );
    if let Some(r) = f.code_ref.as_deref() {
        out.push_str(&format!("\nWhere: {r}"));
    }
    if let Some(gate) = f.gate_id.as_deref() {
        out.push_str(&format!("\nAbout queued publish: {gate}"));
    }
    if f.raise_count > 1 {
        out.push_str(&format!("\nRaised {} times.", f.raise_count));
    }
    if let (Some(by), Some(reason)) = (f.disposed_by.as_deref(), f.disposition_reason.as_deref()) {
        out.push_str(&format!("\nDispositioned by {by}: {reason}"));
    }
    if f.reviewer_approved == 1 {
        out.push_str("\nThe reviewer approved the resolution.");
    }
    out
}

/// Format the open-blocking-findings list into the gate's response string.
/// Pure → unit-testable without a bridge.
fn render_open_findings(open: &[Finding]) -> String {
    if open.is_empty() {
        return "ok".to_string();
    }
    let list = open
        .iter()
        .map(|f| {
            let r = f
                .code_ref
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            format!("- [{}] {}{}", f.finding_uid, f.summary, r)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "blocked: {} unresolved blocking finding(s) — resolve each via \
         disposition_finding(finding_id, status, reason):\n{list}",
        open.len()
    )
}

/// How recent an RPC call must be to overrule an event-derived Stalled/Dead
/// verdict in the reviewer gate. Generous on purpose: a reviewer mid-review
/// makes a call at least this often, while a genuinely dead one never does.
pub(super) const REVIEWER_LIVENESS_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Pure: the reviewer-down gate verdict (Batch 7). `Some(gate_string)` when a
/// registered reviewer is down — either `blocked: …` or, with an approved override,
/// `ok (reviewer-down overridden: …)`. `None` when the gate should fall through to
/// plain "ok" (solo session, or the reviewer is healthy).
///
/// `recently_active` is the wire-level liveness signal (`agent_rpc_recent`): the
/// health map is event-derived and once reported the reviewer Stalled 4ms after
/// her own tool call (archive study, s-32196a61), burning a tray question and
/// nearly prompting a needless override. An agent talking to the bridge is
/// alive, whatever the last health event said.
fn reviewer_block_decision(
    has_reviewer: bool,
    reviewer_health: Option<&str>,
    recently_active: bool,
    override_reason: Option<&str>,
) -> Option<String> {
    if !has_reviewer || !matches!(reviewer_health, Some("stalled") | Some("dead")) {
        return None;
    }
    if recently_active {
        tracing::debug!(
            health = reviewer_health,
            "reviewer gate: health says down but the reviewer made an RPC call \
             within the liveness window — treating as alive"
        );
        return None;
    }
    Some(match override_reason {
        Some(r) => format!("ok (reviewer-down overridden: {r})"),
        None => format!(
            "blocked: reviewer down — review cannot be confirmed (the reviewer is {} and \
             has made no tool call in the last {}s). This means the REVIEWER IS GONE, not \
             that the change is unreviewed — restore the reviewer, or REQUEST an override \
             with override_reviewer_block(reason): it parks an Approve/Reject decision \
             for the user and the session waits at the gate. The user decides; you do not.",
            reviewer_health.unwrap_or("down"),
            REVIEWER_LIVENESS_WINDOW.as_secs()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    #[test]
    fn reviewer_block_decision_cases() {
        // Solo (no reviewer) → never blocks.
        assert_eq!(reviewer_block_decision(false, Some("stalled"), false, None), None);
        // Duo + reviewer healthy (running / no transition yet) → no block.
        assert_eq!(reviewer_block_decision(true, Some("running"), false, None), None);
        assert_eq!(reviewer_block_decision(true, None, false, None), None);
        // Duo + reviewer down + no override → blocked.
        assert!(reviewer_block_decision(true, Some("stalled"), false, None)
            .unwrap()
            .starts_with("blocked: reviewer down"));
        assert!(reviewer_block_decision(true, Some("dead"), false, None)
            .unwrap()
            .starts_with("blocked:"));
        // Duo + reviewer down + override → ok-with-reason (not blocked).
        let ov = reviewer_block_decision(
            true,
            Some("stalled"),
            false,
            Some("verified safe; reviewer crashed"),
        )
        .unwrap();
        assert!(ov.starts_with("ok (reviewer-down overridden:"));
        assert!(ov.contains("verified safe"));
    }

    #[test]
    fn recent_rpc_activity_overrules_a_stale_stalled_verdict() {
        // The s-32196a61 false positive: health said "stalled" 4ms after Rain's
        // own tool call. Wire activity wins over the event-derived health map.
        assert_eq!(reviewer_block_decision(true, Some("stalled"), true, None), None);
        assert_eq!(reviewer_block_decision(true, Some("dead"), true, None), None);
        // Activity doesn't matter when health is fine anyway.
        assert_eq!(reviewer_block_decision(true, Some("running"), true, None), None);
    }

    #[tokio::test]
    async fn gate_treats_calling_reviewer_as_alive() {
        // End-to-end through the bridge: mark the reviewer stalled, then stamp
        // an RPC call — the gate must return plain ok, not "reviewer down".
        //
        // rc3 D10: the session's reviewers are REGISTERED at spawn from the
        // roster's capability snapshots, in place of the literal `"rain"` this
        // gate used to ask about. Without the registration the gate has no
        // reviewer to watch and returns `ok` unconditionally — which is exactly
        // the fail-open this test now also rules out.
        let bridge = bridge_with_session("s-live").await;
        assert_eq!(
            bridge.check_open_findings("s-live").await.unwrap(),
            "ok",
            "a session with no registered reviewer has no reviewer to be down"
        );
        bridge.register_session_reviewers("s-live".into(), vec!["eyes".into()]);
        bridge.notify_agent_health("s-live".to_string(), "eyes", "stalled");
        assert!(
            bridge
                .check_open_findings("s-live")
                .await
                .unwrap()
                .starts_with("blocked: reviewer down"),
            "without RPC activity the stalled verdict blocks"
        );
        bridge.note_agent_rpc("s-live", "eyes");
        assert_eq!(
            bridge.check_open_findings("s-live").await.unwrap(),
            "ok",
            "an actively-calling reviewer is alive regardless of health events"
        );
        // And the recovery path, which is what the override auto-clear hangs
        // off: a registered reviewer back to `running` drops the override. The
        // override itself is now user-approved (vision alignment, 2026-08-14):
        // the request parks an approval and takes effect only on Approve.
        let request = bridge
            .override_reviewer_block("s-live", "hands", "confirmed safe")
            .await;
        assert!(
            request.contains("REQUESTED"),
            "the tool parks a request, it does not override: {request}"
        );
        assert!(
            bridge.reviewer_override_reason("s-live").is_none(),
            "no override is active until the user approves"
        );
        let pending = bridge
            .list_questions_for_session("s-live")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.status == "pending" && r.prompt.contains("override the review block"))
            .expect("the request parked an Approve/Reject row");
        bridge
            .resolve_choice_confirmable(&pending.choice_id, "Approve".into(), false)
            .await
            .unwrap();
        assert_eq!(
            bridge.reviewer_override_reason("s-live").as_deref(),
            Some("confirmed safe"),
            "the user's Approve is what activates the override"
        );
        bridge.notify_agent_health("s-live".to_string(), "eyes", "running");
        assert!(
            bridge.reviewer_override_reason("s-live").is_none(),
            "a recovered reviewer must clear the one-incident override"
        );
    }

    /// The other half of the user-decides redesign: a REJECT leaves the block
    /// standing, and a reviewer that recovers while the request is still parked
    /// VOIDS it — an approval landing later must not lift a future block.
    #[tokio::test]
    async fn an_override_request_rejected_or_outlived_never_takes_effect() {
        let bridge = bridge_with_session("s-live").await;
        bridge.register_session_reviewers("s-live".into(), vec!["eyes".into()]);
        bridge.notify_agent_health("s-live".to_string(), "eyes", "dead");

        // Reject: the request is consumed and nothing is overridden.
        bridge
            .override_reviewer_block("s-live", "hands", "please let me ship")
            .await;
        let pending = bridge
            .list_questions_for_session("s-live")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.status == "pending")
            .expect("request parked");
        bridge
            .resolve_choice_confirmable(&pending.choice_id, "Reject".into(), false)
            .await
            .unwrap();
        assert!(
            bridge.reviewer_override_reason("s-live").is_none(),
            "a rejected request overrides nothing"
        );
        assert!(
            bridge
                .check_open_findings("s-live")
                .await
                .unwrap()
                .starts_with("blocked: reviewer down"),
            "the block stands after a reject"
        );

        // A second request parks; the reviewer recovers BEFORE the user answers
        // → the request is voided (map consumed, row withdrawn). Approving the
        // now-withdrawn row later must not activate anything.
        bridge
            .override_reviewer_block("s-live", "hands", "second attempt")
            .await;
        let second = bridge
            .list_questions_for_session("s-live")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.status == "pending")
            .expect("second request parked");
        bridge.notify_agent_health("s-live".to_string(), "eyes", "running");
        // The void's withdraw is spawned; give it a beat.
        for _ in 0..100 {
            let still_pending = bridge
                .list_questions_for_session("s-live")
                .await
                .unwrap()
                .into_iter()
                .any(|r| r.choice_id == second.choice_id && r.status == "pending");
            if !still_pending {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let _ = bridge
            .resolve_choice_confirmable(&second.choice_id, "Approve".into(), false)
            .await;
        assert!(
            bridge.reviewer_override_reason("s-live").is_none(),
            "a request outlived by the down-incident is void — approving it \
             activates nothing"
        );
    }

    async fn bridge_with_session(sid: &str) -> Arc<SignalingBridge> {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session(sid, "t", None).await.unwrap();
        bridge
    }

    #[tokio::test]
    async fn flag_blocks_then_disposition_clears() {
        let bridge = bridge_with_session("s1").await;
        assert_eq!(bridge.check_open_findings("s1").await.unwrap(), "ok");

        let uid = bridge
            .eyes_flag(
                "s1".into(),
                "eyes".into(),
                FindingSeverity::Blocking,
                "NPE: job reads adAccount->id but command aliased it away".into(),
                Some("ReconcileMetaData.php:42".into()),
            )
            .await
            .unwrap();

        let blocked = bridge.check_open_findings("s1").await.unwrap();
        assert!(blocked.starts_with("blocked: 1"), "got: {blocked}");
        assert!(blocked.contains(&uid), "block message lists the uid: {blocked}");
        assert!(blocked.contains("aliased it away (ReconcileMetaData.php:42)"), "with its text, unasked: {blocked}");
        // Beside it an advisory is named only when the texts are asked for.
        let advisory = bridge.eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Advisory, "nit: a typo".into(), None).await.unwrap();
        assert_eq!(bridge.check_open_findings("s1").await.unwrap(), blocked);
        let details = bridge.open_findings_verdict("s1", true).await.unwrap();
        assert_eq!(details, format!("{blocked}\nand 1 advisory finding(s), none blocks:\n- advisory [{advisory}] nit: a typo"));
        bridge.disposition_finding("s1".into(), advisory, FindingStatus::Rebutted, "no typo".into(), "hands".into()).await.unwrap();

        let res = bridge
            .disposition_finding("s1".into(), uid, FindingStatus::Fixed, "fixed in abc123".into(), "hands".into())
            .await
            .unwrap();
        assert!(res.contains("fixed"), "got: {res}");
        assert_eq!(bridge.check_open_findings("s1").await.unwrap(), "ok");
    }

    /// `details` promises the advisories' texts, also where the verdict is about
    /// a reviewer that is down (R111-F3). The verdict itself comes first and is
    /// the short form's, word for word.
    #[tokio::test]
    async fn the_advisories_are_listed_beside_a_reviewer_that_is_down() {
        let bridge = bridge_with_session("s1").await;
        bridge.register_session_reviewers("s1".into(), vec!["eyes".into()]);
        bridge.notify_agent_health("s1".to_string(), "eyes", "dead");
        let mut said = Vec::new();
        for (overridden, begins) in [(false, "blocked: reviewer down"), (true, "ok (reviewer-down overridden: ")] {
            if overridden {
                bridge.reviewer_override.lock().unwrap().insert("s1".into(), "user-approved fixture".into());
            }
            let short = bridge.check_open_findings("s1").await.unwrap();
            assert!(short.starts_with(begins), "{short}");
            assert_eq!(bridge.open_findings_verdict("s1", true).await.unwrap(), short, "with none open nothing is added");
            let nit = bridge.eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Advisory, "nit: a typo".into(), None).await.unwrap();
            assert_eq!(bridge.check_open_findings("s1").await.unwrap(), short);
            let details = bridge.open_findings_verdict("s1", true).await.unwrap();
            said.push((details, format!("{short}\nand 1 advisory finding(s), none blocks:\n- advisory [{nit}] nit: a typo")));
            bridge.disposition_finding("s1".into(), nit, FindingStatus::Fixed, "done".into(), "hands".into()).await.unwrap();
        }
        assert!(said.iter().all(|(details, wanted)| details == wanted), "{said:#?}");
    }

    #[tokio::test]
    async fn advisory_does_not_block() {
        let bridge = bridge_with_session("s1").await;
        bridge
            .eyes_flag(
                "s1".into(),
                "eyes".into(),
                FindingSeverity::Advisory,
                "nit: rename a variable".into(),
                None,
            )
            .await
            .unwrap();
        // T13: still ok (nothing gates), and the advisory is now VISIBLE in
        // the verdict instead of vanishing behind a bare ok — three open
        // advisories once sailed silently through a close.
        let verdict = bridge.check_open_findings("s1").await.unwrap();
        assert!(verdict.starts_with("ok"), "advisories never gate: {verdict}");
        assert!(
            verdict.contains("1 advisory finding(s) open"),
            "…but they are named: {verdict}"
        );
        // Feedback #165: by id, with the way to the text, and no text.
        assert!(!verdict.contains("rename a variable") && verdict.contains("get_finding(id)"), "{verdict}");
        // Feedback #87 b: asked for, each is there IN FULL, labelled.
        let short = verdict;
        let verdict = bridge.open_findings_verdict("s1", true).await.unwrap();
        assert!(verdict.contains("- advisory [") && verdict.contains("] nit: rename a variable"), "{verdict}");
        assert!(verdict.contains("get_finding"), "{verdict}");
        let uid = verdict.split("- advisory [").nth(1).and_then(|r| r.split(']').next()).unwrap().to_string();
        assert!(short.contains(&uid[..8]), "{short}");
        let whole = bridge.get_finding("s1", &uid).await.unwrap();
        assert!(whole.starts_with(&format!("[{uid}] advisory finding by eyes, filed ")), "{whole}");
        assert!(whole.contains("status: open\nnit: rename a variable"), "{whole}");
        // An 8+ character prefix resolves; a short one and a stranger do not;
        // another session cannot read it.
        assert_eq!(bridge.get_finding("s1", &uid[..8]).await.unwrap(), whole);
        assert!(bridge.get_finding("s1", &uid[..4]).await.unwrap().contains("at least 8 characters"));
        assert!(bridge.get_finding("s1", "ffffffffffff").await.unwrap().starts_with("get_finding: no finding"));
        assert!(bridge.get_finding("s2", &uid).await.unwrap().starts_with("get_finding: no finding"));
        // A dispositioned one shows its disposition.
        bridge
            .disposition_finding("s1".into(), uid.clone(), FindingStatus::Rebutted, "the name is right".into(), "hands".into())
            .await
            .unwrap();
        let whole = bridge.get_finding("s1", &uid).await.unwrap();
        assert!(whole.contains("status: rebutted") && whole.contains("Dispositioned by hands: the name is right"), "{whole}");
        assert_eq!(bridge.check_open_findings("s1").await.unwrap(), "ok", "a rebutted advisory is no longer listed");
    }

    /// T1 (dissect #5): a truncated id used to answer with a success-shaped
    /// "no-op … already resolved" while the finding stayed open and blocking —
    /// reproduced live twice during the run that fixed it. Short input, an
    /// unknown full-length id, and a UNIQUE 8-char prefix each answer
    /// distinctly now.
    #[tokio::test]
    async fn disposition_resolves_prefixes_and_errors_on_unknowns() {
        let bridge = bridge_with_session("s1").await;
        let err = bridge
            .disposition_finding("s1".into(), "nope".into(), FindingStatus::Fixed, "x".into(), "hands".into())
            .await
            .expect_err("a 4-char id is an error, not a silent no-op");
        assert!(err.to_string().contains("shorter than 8"), "got: {err}");

        let err = bridge
            .disposition_finding(
                "s1".into(),
                "0123456789abcdef-not-a-real-finding".into(),
                FindingStatus::Fixed,
                "x".into(),
                "hands".into(),
            )
            .await
            .expect_err("an unknown id is an error naming the next move");
        assert!(err.to_string().contains("no finding matches"), "got: {err}");

        let uid = bridge
            .eyes_flag(
                "s1".into(),
                "eyes".into(),
                FindingSeverity::Blocking,
                "real bug".into(),
                None,
            )
            .await
            .unwrap();
        let res = bridge
            .disposition_finding("s1".into(), uid[..8].to_string(), FindingStatus::Fixed, "fixed at HEAD".into(), "hands".into())
            .await
            .unwrap();
        assert!(res.contains("marked fixed"), "an 8-char unique prefix resolves: {res}");
        assert_eq!(bridge.check_open_findings("s1").await.unwrap(), "ok");
    }

    /// **The disposition path is SESSION-SCOPED** (EYES blocking 6f774d93).
    /// The prefix resolution made cross-session clears reachable with exactly
    /// the 8-char ids transcripts quote — a participant "tidying up" findings
    /// from a dissect report must not open ANOTHER session's commit gate.
    #[tokio::test]
    async fn a_disposition_cannot_reach_another_sessions_finding() {
        let bridge = bridge_with_session("s1").await;
        {
            let storage = bridge.storage.lock().await.clone().unwrap();
            storage.create_session("s2", "other", None).await.unwrap();
        }
        let uid = bridge
            .eyes_flag(
                "s2".into(),
                "eyes".into(),
                FindingSeverity::Blocking,
                "s2's blocker".into(),
                None,
            )
            .await
            .unwrap();
        // Full uuid AND 8-char prefix, both from the wrong session: refused.
        for id in [uid.clone(), uid[..8].to_string()] {
            let err = bridge
                .disposition_finding("s1".into(), id, FindingStatus::Fixed, "x".into(), "hands".into())
                .await
                .expect_err("another session's finding must be unreachable");
            assert!(err.to_string().contains("no finding matches"), "got: {err}");
        }
        // s2's gate still holds.
        let verdict = bridge.check_open_findings("s2").await.unwrap();
        assert!(verdict.starts_with("blocked"), "s2's blocker survives: {verdict}");
    }

    #[test]
    fn render_open_findings_empty_is_ok() {
        assert_eq!(render_open_findings(&[]), "ok");
    }

    #[tokio::test]
    async fn reraise_dedups_and_escalates_only_after_the_executor_turn() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();

        let uid = bridge
            .eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Blocking, "same bug".into(), None)
            .await
            .unwrap();
        // Re-flag with NO Brian turn since → dedups to the same finding, NO bump.
        let uid2 = bridge
            .eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Blocking, "same bug".into(), None)
            .await
            .unwrap();
        assert_eq!(uid, uid2, "re-flag dedups to the same finding id");
        assert_eq!(
            storage.get_finding(&uid).await.unwrap().unwrap().raise_count,
            1,
            "no Brian turn → no false escalation"
        );

        // Backdate the finding so the next Brian message is unambiguously "after"
        // (deterministic; no reliance on wall-clock advancing mid-test).
        sqlx::query("UPDATE findings SET updated_at = '2000-01-01T00:00:00.000Z' WHERE finding_uid = ?")
            .bind(&uid)
            .execute(storage.pool())
            .await
            .unwrap();
        storage
            .post_to_channel("s1", "participant", Some("hands"), crate::storage::MessageKind::Text.as_str(), "looking", None)
            .await
            .unwrap();
        // Re-flag now that Brian has had a turn → escalates.
        let uid3 = bridge
            .eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Blocking, "same bug".into(), None)
            .await
            .unwrap();
        assert_eq!(uid, uid3);
        assert_eq!(
            storage.get_finding(&uid).await.unwrap().unwrap().raise_count,
            2,
            "Brian had a turn → re-raise escalates"
        );
    }

    #[tokio::test]
    async fn approve_finding_sets_reviewer_approved() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let uid = bridge
            .eyes_flag("s1".into(), "eyes".into(), FindingSeverity::Blocking, "bug".into(), None)
            .await
            .unwrap();
        // HANDS fixes (gate clears); escalation still awaits EYES confirm.
        bridge
            .disposition_finding("s1".into(), uid.clone(), FindingStatus::Fixed, "fixed".into(), "hands".into())
            .await
            .unwrap();
        assert_eq!(storage.get_finding(&uid).await.unwrap().unwrap().reviewer_approved, 0);
        // EYES approves → escalation cleared.
        let res = bridge.approve_finding("s1".into(), uid.clone()).await.unwrap();
        assert!(res.contains("approved"), "got: {res}");
        assert_eq!(storage.get_finding(&uid).await.unwrap().unwrap().reviewer_approved, 1);
    }

    /// F10 (plan C4c): a finding is agent text — its summary, code ref and
    /// disposition reason are stored redacted — and a re-raise of the same
    /// secret-bearing summary still dedupes onto the first row, because the
    /// lookup redacts its probe the way the insert redacted the row.
    #[tokio::test]
    async fn a_findings_text_is_redacted_and_a_re_raise_still_dedupes() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let token = format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF");
        let marker = "[redacted: a GitHub access token]";
        // B4: an assignment canary in each field, found by its key alone.
        let (canary, red) = (crate::policy::secret_scan::CANARY_ASSIGNMENT, crate::policy::secret_scan::CANARY_REDACTED);
        let flag = || {
            bridge.eyes_flag(
                "s1".into(),
                "eyes".into(),
                FindingSeverity::Blocking,
                format!("the log prints {token} {canary}"),
                Some(format!("deploy.sh:3 {token} {canary}")),
            )
        };
        let first = flag().await.unwrap();
        let again = flag().await.unwrap();
        assert_eq!(first, again, "a re-raise dedupes onto the first finding");
        let rows = storage.findings_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary, format!("the log prints {marker} {red}"));
        assert_eq!(rows[0].code_ref.as_deref(), Some(format!("deploy.sh:3 {marker} {red}").as_str()));

        bridge
            .disposition_finding(
                "s1".into(),
                first.clone(),
                FindingStatus::Fixed,
                format!("rotated {token} and removed the echo; {canary}"),
                "hands".into(),
            )
            .await
            .unwrap();
        let row = storage.get_finding(&first).await.unwrap().unwrap();
        assert_eq!(row.disposition_reason, Some(format!("rotated {marker} and removed the echo; {red}")));
    }
}
