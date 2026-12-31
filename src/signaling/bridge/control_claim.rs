//! A delegated write's authority is checked again after waiting for the DB
//! writer lock, at the claim. Pausing and resuming cannot revive an old ticket.
use super::*;
use crate::storage::ControlActor;
use anyhow::Context;

const TARGET_CHANGED: &str = "target session was paused, cancelled or restarted; read its state before retrying";

#[derive(Clone)]
pub(crate) struct ControlClaim {
    pub actor: ControlActor,
    /// The capability slug this claim stands on — `control_bot_hq` for every
    /// `app_control` action, `message_sessions` for a peer relay. Rechecked
    /// (snapshot AND live role) at every claim.
    pub grant: &'static str,
    pub(super) proof: McpTokenProof,
    source: Arc<ActivityTracker>,
    source_pause: u64,
    target_session: String,
    target: Option<RuntimeSeen>,
    expected_choice_sha: Option<String>,
    allow_target_paused: bool,
    pub(super) log: Option<Arc<super::driver_log::DriverLog>>,
    /// Per-call progress, including answers without a logged reason.
    pub(super) answer_committed: Option<Arc<AtomicBool>>,
}

/// A runtime at one of its Pauses: another tracker, or the same one paused
/// since, is another.
#[derive(Clone)]
pub(crate) struct RuntimeSeen {
    tracker: Arc<ActivityTracker>,
    pause_generation: u64,
}

impl RuntimeSeen {
    pub(crate) fn of(tracker: &Arc<ActivityTracker>) -> Self {
        Self { tracker: Arc::clone(tracker), pause_generation: tracker.pause_generation() }
    }

    fn is(&self, now: &Self) -> bool {
        Arc::ptr_eq(&self.tracker, &now.tracker) && self.pause_generation == now.pause_generation
    }
}

/// The receipt of a start that spawned a runtime and put it in the map
/// (#234): what was inserted, as it was then, and the ended runtime this
/// start took out for it (#308). Only the insert makes one, so a start that
/// found a runtime already running (another caller's) hands back none.
pub(crate) struct StartedRuntime {
    inserted: RuntimeSeen,
    replaced: Option<RuntimeSeen>,
}

impl StartedRuntime {
    pub(crate) fn of(tracker: &Arc<ActivityTracker>, replaced: Option<RuntimeSeen>) -> Self {
        Self { inserted: RuntimeSeen::of(tracker), replaced }
    }

    #[cfg(test)]
    pub(crate) fn tracker(&self) -> &Arc<ActivityTracker> {
        &self.inserted.tracker
    }
}

/// A controller's stored message.
pub(crate) struct Sent {
    pub id: i64,
    /// Only on first acceptance of a pressing line. Reuse the masked row.
    pub line: Option<(String, String)>,
    /// The participants it calls, as they were when it was stored; none is an
    /// answer too.
    pub called: Vec<i64>,
}

impl ControlClaim {
    pub(crate) fn attempting(&self) {
        if let Some(log) = &self.log { log.attempted(); }
    }

    pub(super) fn replaying(&self) {
        if let Some(log) = &self.log { log.repeated(); }
    }

    /// The session the claim acts on.
    pub(crate) fn target(&self) -> &str {
        &self.target_session
    }

    /// The claim's own grant, rechecked on THIS connection once the writer
    /// lock is held: the role can be edited while a write waits for it.
    pub(crate) async fn reverify_on(&self, conn: &mut sqlx::SqliteConnection) -> Result<()> {
        let current = Storage::granted_actor_on(conn, &self.actor.session_id, &self.actor.slug, self.grant).await?;
        anyhow::ensure!(current == self.actor, "caller identity changed");
        Ok(())
    }

    /// The claim, bound to the runtime a start under it put in the map
    /// (#234): a controller's release of a session with no runtime, or with
    /// one that ended, starts it, and the claim then acts on THAT tracker at
    /// the Pause generation it had when it was inserted — so a later
    /// replacement or a newer Pause still fails [`check`](Self::check). A
    /// claim taken while a runtime was registered follows only the start that
    /// took out that very runtime, at the Pause the claim saw (#308), and one
    /// that saw none only a start that took out none.
    pub(crate) fn with_started_target(&self, started: &StartedRuntime) -> Result<ControlClaim> {
        let as_seen = match (&self.target, &started.replaced) {
            (Some(seen), Some(replaced)) => seen.is(replaced),
            (None, None) => true,
            _ => false,
        };
        anyhow::ensure!(as_seen, TARGET_CHANGED);
        let mut claim = self.clone();
        claim.target = Some(started.inserted.clone());
        Ok(claim)
    }

    /// Before a start under this claim takes out the ended runtime `ended`,
    /// under the lock its Pause changes under: it is still the one the claim
    /// saw, with no newer Pause. A claim that saw none takes out none.
    pub(crate) fn may_replace(&self, ended: &RuntimeSeen) -> Result<()> {
        anyhow::ensure!(self.target.as_ref().is_some_and(|seen| seen.is(ended)), TARGET_CHANGED);
        Ok(())
    }

    pub(crate) fn check(&self, bridge: &SignalingBridge) -> Result<()> {
        anyhow::ensure!(
            bridge.token_proof_is_current(&self.actor.session_id, &self.actor.slug, &self.proof),
            "caller runtime was replaced or its credential was revoked"
        );
        let trackers = bridge
            .session_activity
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session control state is changing; retry the action"))?;
        let source = trackers
            .get(&self.actor.session_id)
            .and_then(Weak::upgrade)
            .context("caller runtime stopped")?;
        anyhow::ensure!(
            Arc::ptr_eq(&source, &self.source)
                && source.pause_generation() == self.source_pause
                && !source.holds_wakes(),
            "caller was paused, cancelled or restarted before the action claimed"
        );
        let target = trackers.get(&self.target_session).and_then(Weak::upgrade);
        match (&self.target, target) {
            (Some(seen), Some(now))
                if seen.is(&RuntimeSeen::of(&now))
                    && (self.allow_target_paused || !now.holds_wakes()) => {}
            (None, None) => {}
            _ => anyhow::bail!(TARGET_CHANGED),
        }
        Ok(())
    }
}

impl SignalingBridge {
    #[cfg(test)]
    pub(crate) fn observe_control_tickets(&self, signal: Arc<tokio::sync::Notify>) {
        *self.control_ticket_observer.lock().unwrap() = Some(signal);
    }

    pub(crate) async fn control_claim(
        &self,
        actor: ControlActor,
        proof: Option<&McpTokenProof>,
        target_session: String,
        expected_choice_sha: String,
    ) -> Result<ControlClaim> {
        anyhow::ensure!(
            expected_choice_sha.len() == 64
                && expected_choice_sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected_choice_sha256 must be the hash returned by app_control choice"
        );
        self.control_ticket(
            actor,
            proof,
            target_session,
            Some(expected_choice_sha),
            false,
        )
        .await
    }

    pub(crate) async fn control_message_ticket(
        &self,
        actor: ControlActor,
        proof: Option<&McpTokenProof>,
        target: String,
    ) -> Result<ControlClaim> {
        self.control_ticket(actor, proof, target, None, true).await
    }

    /// A peer relay's ticket (Plan Batch 6): the `message_sessions` grant,
    /// a target that may be paused or dormant — the row waits for it.
    pub(crate) async fn relay_ticket(
        &self,
        actor: ControlActor,
        proof: Option<&McpTokenProof>,
        target: String,
    ) -> Result<ControlClaim> {
        self.ticket(actor, crate::storage::RELAY_GRANT, proof, target, None, true).await
    }

    /// Admission point for a synchronous application operation. Async workers
    /// must additionally validate when they take ownership (as startup does).
    pub(crate) async fn authorize_control_effect(&self, claim: &ControlClaim) -> Result<()> {
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        let current = Storage::controller_actor_on(&mut tx, &claim.actor.session_id, &claim.actor.slug).await?;
        anyhow::ensure!(current == claim.actor, "controller identity changed");
        claim.check(self)?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn create_controlled_session_row(
        &self,
        claim: &ControlClaim,
        id: &str,
        title: &str,
        working: Option<&str>,
    ) -> Result<()> {
        anyhow::ensure!(id == claim.target_session, "creation target differs from its claim");
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        let actor = Storage::controller_actor_on(&mut tx, &claim.actor.session_id, &claim.actor.slug).await?;
        anyhow::ensure!(actor == claim.actor, "controller identity changed");
        claim.check(self)?;
        claim.attempting();
        Storage::insert_session_on(&mut tx, id, title, working).await?;
        let notice = format!("Session created by delegated controller {} of {}.", actor.slug, actor.session_id);
        sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', ?, 'user', ?)")
            .bind(id).bind(notice).bind(crate::storage::now_utc()).execute(&mut *tx).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(())
    }

    async fn control_ticket(
        &self,
        actor: ControlActor,
        proof: Option<&McpTokenProof>,
        target_session: String,
        expected_choice_sha: Option<String>,
        allow_target_paused: bool,
    ) -> Result<ControlClaim> {
        self.ticket(actor, crate::storage::CONTROL_GRANT, proof, target_session, expected_choice_sha, allow_target_paused).await
    }

    async fn ticket(
        &self,
        actor: ControlActor,
        grant: &'static str,
        proof: Option<&McpTokenProof>,
        target_session: String,
        expected_choice_sha: Option<String>,
        allow_target_paused: bool,
    ) -> Result<ControlClaim> {
        let proof = proof
            .context("an authenticated HTTP caller is required for delegated writes")?
            .clone();
        let trackers = self.session_activity.lock().await;
        let source = trackers
            .get(&actor.session_id)
            .and_then(Weak::upgrade)
            .context("caller runtime is not registered")?;
        let target = trackers
            .get(&target_session)
            .and_then(Weak::upgrade)
            .map(|a| RuntimeSeen::of(&a));
        let claim = ControlClaim {
            actor,
            grant,
            proof,
            source_pause: source.pause_generation(),
            source,
            target_session,
            target,
            expected_choice_sha,
            allow_target_paused,
            log: None,
            answer_committed: None,
        };
        drop(trackers);
        claim.check(self)?;
        #[cfg(test)]
        if let Some(signal) = &*self.control_ticket_observer.lock().unwrap() {
            signal.notify_one();
        }
        Ok(claim)
    }

    pub(super) async fn begin_session_control(
        &self,
        claim: &ControlClaim,
        id: &str,
    ) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        anyhow::ensure!(id == claim.target_session, "lifecycle target differs from its claim");
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        let actor = Storage::controller_actor_on(&mut tx, &claim.actor.session_id, &claim.actor.slug).await?;
        anyhow::ensure!(actor == claim.actor, "controller identity changed");
        claim.check(self)?;
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?)")
            .bind(id).fetch_one(&mut *tx).await?;
        anyhow::ensure!(exists, "target session does not exist");
        Ok(tx)
    }

    pub(crate) async fn close_controlled_session_row(&self, claim: &ControlClaim, id: &str, archive: bool, audit: i64) -> Result<()> {
        let mut tx = self.begin_session_control(claim, id).await?;
        claim.attempting();
        Storage::close_session_on(&mut tx, id, archive).await?;
        if archive {
            sqlx::query("UPDATE sessions SET archived = 1 WHERE id = ? AND closed_at IS NOT NULL")
                .bind(id).execute(&mut *tx).await?;
        }
        let notice = format!("Session closed{} by delegated controller {} of {}.", if archive { " and archived" } else { "" }, claim.actor.slug, claim.actor.session_id);
        sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', ?, 'user', ?)")
            .bind(id).bind(notice).bind(crate::storage::now_utc()).execute(&mut *tx).await?;
        // Persist the close outcome BEFORE teardown can kill a controller
        // closing its own session. This describes the row, not cleanup success.
        sqlx::query("UPDATE application_control_audit SET outcome = 'ok', detail = 'Session row closed; runtime cleanup follows.', finished_at = ? WHERE id = ? AND outcome = 'started'")
            .bind(crate::storage::now_utc()).bind(audit).execute(&mut *tx).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn reopen_controlled_session_row(&self, claim: &ControlClaim, id: &str) -> Result<bool> {
        let mut tx = self.begin_session_control(claim, id).await?;
        claim.attempting();
        let moved = Storage::reopen_session_on(&mut tx, id).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(moved)
    }

    pub(crate) async fn record_controlled_pause(&self, claim: &ControlClaim, id: &str, audit: i64) -> Result<()> {
        let mut tx = self.begin_session_control(claim, id).await?;
        claim.attempting();
        let notice = format!("Pause requested by delegated controller {} of {}.", claim.actor.slug, claim.actor.session_id);
        sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', ?, 'user', ?)")
            .bind(id).bind(notice).bind(crate::storage::now_utc()).execute(&mut *tx).await?;
        sqlx::query("UPDATE application_control_audit SET outcome = 'ok', detail = 'Pause requested; runtime interruption follows.', finished_at = ? WHERE id = ? AND outcome = 'started'")
            .bind(crate::storage::now_utc()).bind(audit).execute(&mut *tx).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn request_controlled_participant_change(&self, claim: &ControlClaim, session: &str, id: &str, revision: i64, request: crate::storage::ParticipantChangeRequest) -> Result<crate::storage::ParticipantChange> {
        let mut tx = self.begin_session_control(claim, session).await?;
        let origin = crate::storage::ParticipantChangeOrigin::Agent { session_id: claim.actor.session_id.clone(), participant_id: claim.actor.participant_id };
        let row = Storage::request_participant_change_on(&mut tx, session, id, revision, request, origin, |retry| {
            if retry { claim.replaying(); } else { claim.attempting(); }
        }).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn claim_controlled_participant_change(&self, claim: &ControlClaim, session: &str, id: &str) -> Result<Option<crate::storage::ParticipantChange>> {
        let mut tx = self.begin_session_control(claim, session).await?;
        let row = Storage::claim_participant_change_on(&mut tx, session, id).await?;
        if let Some(row) = &row {
            anyhow::ensure!(row.origin()? == crate::storage::ParticipantChangeOrigin::Agent { session_id: claim.actor.session_id.clone(), participant_id: claim.actor.participant_id }, "participant change belongs to another caller");
        }
        claim.check(self)?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn cancel_controlled_participant_change(&self, claim: &ControlClaim, session: &str, id: &str) -> Result<bool> {
        let mut tx = self.begin_session_control(claim, session).await?;
        let cancelled = Storage::cancel_participant_change_on(&mut tx, session, id).await?;
        claim.check(self)?;
        tx.commit().await?;
        Ok(cancelled)
    }

    pub(crate) async fn claim_delegated_answer(
        &self,
        storage: &Storage,
        choice_id: &str,
        picked: &str,
        claim: &ControlClaim,
    ) -> Result<Option<crate::storage::SettledCard>> {
        use sha2::{Digest, Sha256};
        // The role can be edited while this waits. Validate on THIS connection
        // once we own the writer lock, rather than reusing the earlier read.
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        let current =
            Storage::controller_actor_on(&mut tx, &claim.actor.session_id, &claim.actor.slug)
                .await?;
        anyhow::ensure!(current == claim.actor, "controller identity changed");
        let row: crate::storage::SessionTrayEntry =
            sqlx::query_as("SELECT * FROM session_tray WHERE choice_id = ?")
                .bind(choice_id)
                .fetch_optional(&mut *tx)
                .await?
                .context("choice does not exist")?;
        anyhow::ensure!(
            row.session_id == claim.target_session,
            "choice is no longer pending in the expected session"
        );
        claim.check(self)?;
        match row.status.as_str() {
            "pending" => {}
            "withdrawn" => match row.withdrawal() {
                Some(reason) => anyhow::bail!("choice {reason}"),
                None => match row.picked_option.as_deref() {
                    Some(reason) => anyhow::bail!("choice withdrawn: {reason}"),
                    None => anyhow::bail!("choice withdrawn; who and when were not recorded"),
                },
            },
            "answered" => {
                let by = crate::storage::tray_decider(&row.status, Ok(Some(row.decision_actor_json.clone())))
                    .and_then(|d| d.ok()).unwrap_or_else(|| "an unknown actor".into());
                anyhow::bail!("choice answered at {} by {by}", row.answered_at.as_deref().unwrap_or("an unrecorded time"));
            }
            "superseded" => match row.replacement() {
                Some(receipt) => anyhow::bail!("choice replaced by a newer one ({receipt})"),
                None => anyhow::bail!("choice replaced by a newer one"),
            },
            _ => anyhow::bail!("choice is no longer pending in the expected session"),
        }
        super::user_only::refuse_controller(&row)?;
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&row)?));
        anyhow::ensure!(
            claim.expected_choice_sha.as_deref() == Some(hash.as_str()),
            "choice changed since it was read; read the choice again before answering"
        );
        claim.check(self)?;
        // Only the stored receipt carries the reason. The answer and its
        // channel delivery still use picked and the authenticated actor.
        let decision = match &claim.log {
            Some(log) => {
                let mut receipt = serde_json::to_value(&claim.actor)?;
                receipt["why"] = serde_json::json!(log.why);
                receipt["audit_id"] = serde_json::json!(log.audit);
                receipt.to_string()
            }
            None => serde_json::to_string(&claim.actor)?,
        };
        let halted_by = sqlx::query_scalar::<_, Option<String>>(&format!(
            "UPDATE session_tray SET status = 'answered', picked_option = ?, answered_at = ?, decision_actor_json = ? \
             WHERE choice_id = ? AND status = 'pending' RETURNING {}",
            crate::storage::CARD_HALTED_BY,
        ))
        .bind(picked)
        .bind(crate::storage::now_utc())
        .bind(decision)
        .bind(choice_id)
        .fetch_optional(&mut *tx)
        .await?;
        let log = claim.log.as_ref().filter(|_| halted_by.is_some());
        if let Some(log) = log {
            log.append_on(&mut tx, &claim.actor, &row.session_id, "answer", Some((&row, picked))).await?;
        }
        // A Pause during the database write rolls this tentative answer back.
        claim.check(self)?;
        tx.commit().await?;
        if let (Some(_), Some(committed)) = (&halted_by, &claim.answer_committed) {
            committed.store(true, Ordering::Release);
        }
        if log.is_some() {
            self.notify_doc_changed(&claim.actor.session_id, Some("driver-log"));
        }
        Ok(halted_by.map(|halted_by| crate::storage::SettledCard { halted_by }))
    }

    /// Store a controller's message once under `request_id`, with whom it calls
    /// in the call's own audit row, in one transaction: who is waited for later
    /// is that list, whatever the roster has become. A repeat answers with the
    /// first one's.
    pub(crate) async fn persist_controlled_message(
        &self,
        storage: &Storage,
        claim: &ControlClaim,
        audit: i64,
        request_id: &str,
        text: &str,
        pressing: bool,
    ) -> Result<Sent> {
        use sha2::{Digest, Sha256};
        if pressing {
            anyhow::ensure!(!text.trim().is_empty() && !text.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
                "A pressing line must be one nonempty line without control characters.");
            anyhow::ensure!(text.chars().count() <= 600, "A pressing line may contain at most 600 characters.");
        }
        anyhow::ensure!(
            !request_id.is_empty()
                && request_id.len() <= 128
                && request_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
            "request_id must be a stable identifier of at most 128 characters"
        );
        anyhow::ensure!(
            !text.trim().is_empty() && text.len() <= 64_000,
            "message must be non-empty and at most 64 KB"
        );
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        let called = super::application_control::called_by_message(storage, &claim.target_session, text).await?;
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        let actor =
            Storage::controller_actor_on(&mut tx, &claim.actor.session_id, &claim.actor.slug)
                .await?;
        anyhow::ensure!(actor == claim.actor, "controller identity changed");
        let open: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ? AND closed_at IS NULL AND archived = 0)")
            .bind(&claim.target_session).fetch_one(&mut *tx).await?;
        anyhow::ensure!(
            open,
            "target session is missing or closed; reopen it before sending"
        );
        claim.check(self)?;
        let prior: Option<(String, String, i64)> = sqlx::query_as("SELECT target_session, content_sha256, message_id FROM delegated_messages WHERE source_session = ? AND source_participant = ? AND request_id = ?")
            .bind(&actor.session_id).bind(actor.participant_id).bind(request_id).fetch_optional(&mut *tx).await?;
        if let Some((target, hash, id)) = prior {
            anyhow::ensure!(
                target == claim.target_session && hash == digest,
                "request_id already belongs to a different message"
            );
            let retained: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ? AND session_id = ?)",
            )
            .bind(id)
            .bind(&target)
            .fetch_one(&mut *tx)
            .await?;
            anyhow::ensure!(
                retained,
                "the original message is no longer retained; use a new request_id to send again"
            );
            claim.check(self)?;
            tx.rollback().await?;
            claim.replaying();
            // A send of an earlier build wrote none down.
            let first = storage.called_by_send(&actor.session_id, actor.participant_id, &target, id).await?;
            return Ok(Sent { id, called: first.unwrap_or(called), line: None });
        }
        // Test direction before this very message can establish it. Serialize
        // the in-memory minute through commit, after checking for a retry.
        let mut rate = if pressing {
            super::pressing_line::directed(&mut tx, &claim.target_session, &actor).await?;
            let rate = self.lines.accepted.lock().await;
            anyhow::ensure!(!rate.get(&claim.target_session).is_some_and(|at| at.elapsed().as_secs() < 60),
                "Only one pressing line a minute may be sent to this session.");
            Some(rate)
        } else { None };
        claim.attempting();
        let body = crate::policy::secret_scan::redact_string(format!(
            "Delegated message from {} of {}:\n{}",
            actor.slug, actor.session_id, text
        ));
        let at = crate::storage::now_utc();
        let id = sqlx::query("INSERT INTO messages (session_id, participant_id, origin, kind, content, envelope, author, created_at) VALUES (?, NULL, 'system', 'system_notice', ?, NULL, 'user', ?)")
            .bind(&claim.target_session).bind(&body).bind(&at).execute(&mut *tx).await?.last_insert_rowid();
        sqlx::query("INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&actor.session_id).bind(actor.participant_id).bind(request_id).bind(&claim.target_session).bind(digest).bind(id).execute(&mut *tx).await?;
        let noted = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND operation = 'send' AND outcome = 'started'")
            .bind(serde_json::json!({"message_id": id, "called": called}).to_string()).bind(audit).execute(&mut *tx).await?;
        anyhow::ensure!(noted.rows_affected() == 1, "whom the message calls could not be recorded");
        claim.check(self)?;
        tx.commit().await?;
        if let Some(rate) = rate.as_mut() {
            rate.insert(claim.target_session.clone(), std::time::Instant::now());
        }
        let line = pressing.then_some((at, body));
        Ok(Sent { id, called, line })
    }
}
