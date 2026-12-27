//! Controller entry points for the host's own installation.
use super::*;
use crate::restart::Options;
use crate::signaling::ControlClaim;
use crate::storage::ControlActor;
use anyhow::{ensure, Context};
use serde_json::{json, Value};

#[cfg(unix)]
use crate::restart::{
    preflight,
    record::{Owner, Record},
    status,
};

#[cfg(unix)]
pub(crate) struct Work {
    pub record: Record,
    pub owner: Owner,
    pub claim: ControlClaim,
    pub options: Options,
    pub cancel: tokio::sync::watch::Receiver<bool>,
}

#[cfg(unix)]
struct Active {
    id: String,
    cancel: tokio::sync::watch::Sender<bool>,
    closed: bool,
}

#[cfg(unix)]
#[derive(Default)]
pub(super) struct Coordinator {
    sender: std::sync::OnceLock<tokio::sync::mpsc::Sender<Work>>,
    active: std::sync::Mutex<Option<Active>>,
    requests: tokio::sync::Mutex<()>,
    /// Held by a restart request across its preview and claim. Housekeeping
    /// that takes the installation lock skips a round while it is held.
    housekeeping: std::sync::Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    checkout: std::sync::OnceLock<(std::path::PathBuf, crate::core::build_info::BuildManifest)>,
}

#[derive(serde::Serialize)]
pub(crate) struct Quiet {
    held_turns: i64,
    busy_sessions: usize,
    running_gates: i64,
    approved_unclaimed: i64,
    stale_gate_claims: i64,
    active_commands: usize,
    meetings: usize,
    /// Sessions whose stored Pause is being written, deleted or put back
    /// right now (#221): the restart waits for them to settle.
    pause_writes: usize,
    /// Live sessions paused with no stored row (the write failed, or has not
    /// happened yet): a relaunch would bring them back unpaused, so the
    /// restart waits for the row or the Resume (#199, EYES on `e47c1ad`).
    unstored_pauses: usize,
    /// The paused sessions the restart carries across (#199, #221), for the
    /// operator: a settled Pause's held turn is not counted in `held_turns`.
    paused_carried: Vec<PausedCarried>,
    /// What each count above that holds the restart back is about, by session
    /// (in `BTreeSet` order, each once). Beside the counts, not among them:
    /// the counts are written whole into a restart's record.
    #[serde(skip)]
    pub(super) waiting_on: std::collections::BTreeSet<WaitingOn>,
}

/// One session that holds the restart back, and why.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WaitingOn {
    pub session: String,
    pub why: &'static str,
    /// The approved command, when `why` is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
}

/// One paused session the restart carries across, as the dry run shows it.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct PausedCarried {
    session: String,
    /// `user` or `controller`.
    paused_by: String,
    /// The controller's slug and session, when a controller paused it.
    controller: Option<String>,
    paused_at: String,
    /// The live reading (`at_rest`, `turn_in_flight`, `stopping`,
    /// `exit_unconfirmed`) when the session runs; the stored one (`at_rest`)
    /// when it is dormant.
    state: String,
}

impl Quiet {
    pub(crate) fn ready(&self) -> bool {
        self.held_turns == 0
            && self.busy_sessions == 0
            && self.running_gates == 0
            && self.approved_unclaimed == 0
            && self.active_commands == 0
            && self.meetings == 0
            && self.pause_writes == 0
            && self.unstored_pauses == 0
    }
}

/// A held turn the restart need not wait for (#221): the session's Pause is
/// stored, and either nothing runs (dormant: no runtime can write) or the
/// Pause it runs under has settled at rest. An unsettled Pause, or one held
/// in memory only, still counts.
fn held_turn_is_carried(live_pause: Option<Option<&str>>, stored: bool) -> bool {
    stored
        && match live_pause {
            None => true,
            Some(detail) => detail == Some(crate::core::activity::PAUSE_AT_REST),
        }
}

impl SignalingBridge {
    #[cfg(all(unix, test))]
    pub(crate) fn set_restart_test_checkout(
        &self,
        repo: std::path::PathBuf,
        manifest: crate::core::build_info::BuildManifest,
    ) {
        self.restarts.checkout.set((repo, manifest)).unwrap();
    }

    /// Run housekeeping that takes the installation lock (retention, an
    /// orphan's settlement) on a blocking thread, unless a restart request is
    /// being handled. `None`: skipped this round.
    #[cfg(unix)]
    pub(crate) async fn restart_housekeeping<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<Option<T>> {
        let Ok(held) = self.restarts.housekeeping.clone().try_lock_owned() else {
            return Ok(None);
        };
        Ok(Some(
            tokio::task::spawn_blocking(move || {
                let _held = held;
                work()
            })
            .await?,
        ))
    }

    #[cfg(unix)]
    pub(super) async fn restart_installation(&self) -> Result<preflight::Installation> {
        #[cfg(test)]
        if let Some((repo, build)) = self.restarts.checkout.get() {
            return Ok(preflight::Installation::fixture(
                repo.clone(),
                build.clone(),
            ));
        }
        let local = self
            .data_dir()
            .context("restart data home unavailable")?
            .join(".local");
        Ok(tokio::task::spawn_blocking(move || preflight::Installation::observe(&local)).await?)
    }
    pub(crate) async fn restart_quiet(&self, storage: &Storage) -> Result<Quiet> {
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("meeting state unavailable")?;
        // In flight first: a release that ends between this read and the
        // rows below is seen settled there, and one that begins after is
        // held out by the barrier's admission before any swap.
        let mut waiting_on = std::collections::BTreeSet::new();
        let mut wait = |session: &str, why: &'static str, gate: Option<&str>| {
            waiting_on.insert(WaitingOn { session: session.into(), why, gate: gate.map(str::to_string) });
        };
        let pause_writes = core.pause_records.in_flight();
        pause_writes.iter().for_each(|id| wait(id, "its Pause is being stored or lifted", None));
        let gates = gate_quiet_counts(storage).await?;
        gates.running.iter().for_each(|(s, gate)| wait(s, "an approved command is running", Some(gate)));
        gates.approved.iter().for_each(|(s, gate)| wait(s, "an approved command has not started yet", Some(gate)));
        let stored: std::collections::HashMap<String, crate::storage::SessionPause> = storage
            .paused_sessions()
            .await?
            .into_iter()
            .map(|p| (p.session_id.clone(), p))
            .collect();
        let activities: Vec<(String, std::sync::Arc<crate::core::ActivityTracker>)> = self
            .session_activity
            .lock()
            .await
            .iter()
            .filter_map(|(id, a)| a.upgrade().map(|a| (id.clone(), a)))
            .collect();
        let live = |id: &str| activities.iter().find(|(s, _)| s == id).map(|(_, a)| a);
        // A live session paused but not yet at rest is busy, whatever its
        // busy marks say: a turn it started itself may still be running.
        let busy_sessions = activities
            .iter()
            .filter(|(_, a)| {
                a.any_busy() || (a.is_paused() && a.pause_detail() != Some(crate::core::activity::PAUSE_AT_REST))
            })
            .inspect(|(id, _)| wait(id, "a participant is working", None))
            .count();
        let unstored_pauses = activities
            .iter()
            .filter(|(id, a)| a.is_paused() && !stored.contains_key(id.as_str()))
            .inspect(|(id, _)| wait(id, "its Pause is not stored", None))
            .count();
        let held_turns = gates
            .held
            .iter()
            .filter(|id| {
                let live_pause = live(id).map(|a| if a.is_paused() { a.pause_detail() } else { Some("unpaused") });
                !held_turn_is_carried(live_pause, stored.contains_key(id.as_str()))
            })
            .inspect(|id| wait(id, "a turn is held", None))
            .count() as i64;
        let paused_carried = stored
            .values()
            .map(|p| PausedCarried {
                session: p.session_id.clone(),
                paused_by: p.paused_by.clone(),
                controller: match (&p.controller_slug, &p.controller_session) {
                    (Some(slug), Some(session)) => Some(format!("{slug} of {session}")),
                    _ => None,
                },
                paused_at: p.paused_at.clone(),
                state: live(&p.session_id)
                    .and_then(|a| a.pause_detail())
                    .unwrap_or(p.state.as_str())
                    .to_string(),
            })
            .collect();
        let active: Vec<(String, String)> = self
            .running_gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        active.iter().for_each(|(s, gate)| wait(s, "an approved command is running", Some(gate)));
        let meetings = core.meetings.starting_or_live();
        meetings.iter().for_each(|s| wait(s, "a meeting is starting or live", None));
        let quiet = Quiet {
            held_turns,
            running_gates: gates.running.len() as i64,
            stale_gate_claims: gates.stale,
            approved_unclaimed: gates.approved.len() as i64,
            busy_sessions,
            active_commands: active.len(),
            meetings: meetings.len(),
            pause_writes: pause_writes.len(),
            unstored_pauses,
            paused_carried,
            waiting_on,
        };
        debug_assert_eq!(quiet.ready(), quiet.waiting_on.is_empty(), "what holds a restart back is named");
        Ok(quiet)
    }

    #[cfg(unix)]
    pub(crate) fn restart_receiver(&self) -> Result<tokio::sync::mpsc::Receiver<Work>> {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        ensure!(
            self.restarts.sender.set(tx).is_ok(),
            "restart coordinator already bound"
        );
        Ok(rx)
    }

    #[cfg(unix)]
    pub(crate) fn try_close_restart(&self, id: &str) -> Result<bool> {
        let mut active = self
            .restarts
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let job = active
            .as_mut()
            .filter(|a| a.id == id)
            .context("restart no longer active")?;
        ensure!(!*job.cancel.borrow(), "restart cancelled");
        if !self.restart_barrier.try_close(id)? {
            return Ok(false);
        }
        job.closed = true;
        Ok(true)
    }

    #[cfg(unix)]
    pub(super) async fn restart_drain_round(&self) -> Result<()> {
        let rings = self.session_sequencer.lock().await.clone();
        let replies =
            futures::future::try_join_all(rings.into_iter().map(|(session, tx)| async move {
                let (ack, reply) = tokio::sync::oneshot::channel();
                tx.send(crate::core::sequencer::SequencerCommand::RestartDrain(ack))
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!("ring {session} ended before the restart drain")
                    })?;
                ensure!(!reply.await?, "ring {session} has work in flight");
                Ok::<_, anyhow::Error>(())
            }));
        tokio::time::timeout(std::time::Duration::from_secs(5), replies)
            .await
            .context("restart ring drain timed out")??;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) async fn drain_for_restart(&self, id: &str) -> Result<()> {
        self.restart_drain_round().await?;
        self.restart_barrier.park_deals(id)?;
        self.restart_drain_round().await
    }

    #[cfg(unix)]
    pub(crate) async fn reopen_restart(self: &Arc<Self>, id: &str) {
        if !self.restart_barrier.open(id) {
            return;
        }
        if let Some(job) = self
            .restarts
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .filter(|a| a.id == id)
        {
            job.closed = false;
        }
        let rings = self.session_sequencer.lock().await.clone();
        for (session, tx) in rings {
            let bridge = self.clone();
            tokio::spawn(async move {
                if tx
                    .send(crate::core::sequencer::SequencerCommand::RestartOpen)
                    .await
                    .is_err()
                {
                    return;
                }
                bridge.rearm_temporary_halt_for(&session).await;
                if let Some(core) = bridge.app_state.get().and_then(Weak::upgrade) {
                    if core.staged_response(&session).await.is_some() {
                        bridge.notify_ring_stage(&session, true).await;
                    }
                }
            });
        }
    }

    #[cfg(unix)]
    pub(crate) fn finish_restart_work(&self, id: &str) {
        let mut active = self
            .restarts
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active.as_ref().is_some_and(|a| a.id == id) {
            *active = None;
        }
    }

    pub(super) async fn restart_report(
        &self,
        id: Option<String>,
        before: Option<usize>,
    ) -> Result<Value> {
        #[cfg(not(unix))]
        {
            let _ = (id, before);
            anyhow::bail!("supervised restart is unavailable on this platform")
        }
        #[cfg(unix)]
        {
            let local = self
                .data_dir()
                .context("restart data home unavailable")?
                .join(".local");
            let mut report =
                tokio::task::spawn_blocking(move || status::report(&local, id.as_deref(), before))
                    .await??;
            report["main_now"] = match preflight::installed_repo() {
                Ok(repo) => crate::restart::repository::checkout_status(&repo)
                    .await
                    .unwrap_or_else(|_| json!({"observed":false})),
                Err(_) => json!({"observed":false}),
            };
            Ok(report)
        }
    }

    pub(super) async fn restart_cancel(
        &self,
        storage: &Storage,
        id: &str,
        claim: &ControlClaim,
        audit: i64,
    ) -> Result<Value> {
        #[cfg(not(unix))]
        {
            let _ = (storage, id, claim, audit);
            anyhow::bail!("supervised restart is unavailable on this platform")
        }
        #[cfg(unix)]
        {
            self.authorize_control_effect(claim).await?;
            let outcome = {
                let active = self
                    .restarts
                    .active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                claim.check(self)?;
                match active.as_ref().filter(|j| j.id == id) {
                    None => "not_active",
                    Some(job) if job.closed => "too_late",
                    Some(job) => {
                        job.cancel.send_replace(true);
                        "cancel_requested"
                    }
                }
            };
            let result = json!({"status":outcome,"restart_id":id});
            set_audit(storage, audit, &result).await?;
            Ok(result)
        }
    }

    pub(super) async fn control_restart(
        &self,
        storage: &Storage,
        actor: &ControlActor,
        mut opts: Options,
        claim: Option<&ControlClaim>,
        audit: i64,
    ) -> Result<Value> {
        #[cfg(not(unix))]
        {
            let _ = (storage, actor, opts, claim, audit);
            anyhow::bail!("supervised restart is unavailable on this platform")
        }
        #[cfg(unix)]
        {
            opts.commit.make_ascii_lowercase();
            ensure!(
                opts.request_id.as_ref().is_none_or(|v| !v.is_empty()
                    && v.len() <= 120
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))),
                "invalid restart request_id"
            );
            let awaited = self.awaited_sends(storage, actor, &opts.after_delivered).await?;
            super::restart_cut::refuse_too_old(&awaited)?;
            let data = self.data_dir().context("restart data home unavailable")?;
            let mut detail = json!({"commit":opts.commit});
            if !opts.after_delivered.is_empty() {
                detail["after_delivered"] = json!(opts.after_delivered);
            }
            if !opts.dry_run {
                crate::restart::repository::Revision {
                    commit: opts.commit.clone(),
                    branch: opts.branch.clone(),
                    review: opts.review.clone(),
                }
                .validate()?;
                detail["review"] = json!(opts.review);
                let claim = claim.context("restart needs its controller ticket")?;
                self.authorize_control_effect(claim).await?;
                if let Some(id) = &opts.request_id {
                    let sha = crate::core::telemetry::sha256_hex(&serde_json::to_vec(&opts)?);
                    let _one = self.restarts.requests.lock().await;
                    if let Some((first, outcome, raw)) = storage
                        .control_audit_first_under(actor, "restart", id, audit)
                        .await?
                    {
                        let first_detail: Value = serde_json::from_str(
                            raw.as_deref().context("original restart audit missing")?,
                        )?;
                        ensure!(
                            first_detail["request_sha"] == sha,
                            "request_id already names a different restart"
                        );
                        claim.replaying();
                        set_audit(storage, audit, &json!({"repeat_of":first})).await?;
                        if let Some(answer) = first_detail.get("result") {
                            return Ok(answer.clone());
                        }
                        // If the app died between publishing the request and
                        // completing the audit, the verified request still names it.
                        for r in status::records(&data.join(".local"))? {
                            let req = r.request()?;
                            if req.requested_by.participant == actor.participant_id
                                && req.request_id.as_deref() == Some(id.as_str())
                            {
                                ensure!(
                                    req.requested_by.session == actor.session_id
                                        && req.revision.commit == opts.commit
                                        && req.revision.branch == opts.branch
                                        && req.revision.review == opts.review
                                        && req.max_wait_secs == opts.max_wait_secs.unwrap_or(3600)
                                        && opts
                                            .alarm
                                            .is_none_or(|on| on == req.alarm_env.is_some()),
                                    "stored restart does not match the original request"
                                );
                                return Ok(
                                    json!({"status":"scheduled","restart_id":r.id,"commit":req.revision.commit,"repeated":true}),
                                );
                            }
                        }
                        return Ok(
                            json!({"status":outcome,"first_audit_id":first,"repeated":true,"error":first_detail["error"]}),
                        );
                    }
                    detail["request_id"] = json!(id);
                    detail["request_sha"] = json!(sha);
                    set_audit(storage, audit, &detail).await?;
                }
            }
            // Housekeeping does not take the installation lock while this
            // request previews and claims it.
            let _housekeeping = self.restarts.housekeeping.lock().await;
            let mut preview = preflight::check(
                storage,
                data,
                actor,
                &opts,
                self.restart_installation().await?,
                None,
            )
            .await;
            let sender = self.restarts.sender.get().filter(|s| !s.is_closed());
            preview.checks.push(preflight::Check {
                name: "coordinator",
                ok: sender.is_some(),
                detail: if sender.is_some() {
                    "ready"
                } else {
                    "restart worker unavailable"
                }
                .into(),
            });
            let quiet = self.restart_quiet(storage).await;
            let quiet_view = match &quiet {
                Ok(q) if opts.dry_run => {
                    let mut view = self.restart_names(storage, actor, q, &awaited).await;
                    view["ready"] = json!(q.ready());
                    view["counts"] = json!(q);
                    view
                }
                Ok(_) => Value::Null,
                Err(_) => json!({"ready":false,"observable":false}),
            };
            let ok = preview.checks.iter().all(|c| c.ok) && quiet.is_ok();
            if opts.dry_run {
                set_audit(
                    storage,
                    audit,
                    &json!({"dry_run":true,"status":if ok {"would_schedule"} else {"refused"}}),
                )
                .await?;
                return Ok(
                    json!({"status":if ok {"would_schedule"} else {"refused"},"checks":preview.checks,
                    "quiet_now":quiet_view,"schema":preview.schemas,
                    "schema_change":crate::restart::repository::schema_change_line(preview.schema_change.as_ref())}),
                );
            }
            ensure!(
                ok,
                "restart refused: {}; quiet observable: {}",
                preview
                    .checks
                    .iter()
                    .filter(|c| !c.ok)
                    .map(|c| format!("{} ({})", c.name, c.detail))
                    .collect::<Vec<_>>()
                    .join(", "),
                quiet.is_ok()
            );
            let request = preview.request.context("restart preflight incomplete")?;
            let claim = claim.context("restart needs its controller ticket")?;
            let permit = sender
                .context("restart worker unavailable")?
                .clone()
                .try_reserve_owned()
                .map_err(|_| anyhow::anyhow!("restart worker is occupied"))?;
            self.authorize_control_effect(claim).await?;
            let owner = Owner::take(&data.join(".local"))?;
            claim.check(self)?;
            // No await between publishing the request and handing it to the
            // reserved worker. A client disconnect cannot strand a schedule.
            claim.attempting();
            let record = owner.schedule(&request)?;
            let mut answer = json!({"status":"scheduled","restart_id":record.id,"commit":request.revision.commit,"main_head":request.main_from,
                "running_build":request.running_build,"schema":preview.schemas,
                "schema_change":crate::restart::repository::schema_change_line(request.schema_change.as_ref()),"wake":std::iter::once(&request.requested_by).chain(request.also_wake.iter()).collect::<Vec<_>>(),
                "alarm":{"on":request.alarm_env.is_some()},"note":"End this turn. To wake on completion, pass this restart_id to halt or mark_awaiting_user. restart_status reports progress."});
            super::restart_cut::add_awaited(&mut answer, &awaited);
            let (stop, cancel) = tokio::sync::watch::channel(false);
            *self
                .restarts
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(Active {
                id: record.id.clone(),
                cancel: stop,
                closed: false,
            });
            permit.send(Work {
                record,
                owner,
                claim: claim.clone(),
                options: opts,
                cancel,
            });
            detail["result"] = answer.clone();
            set_audit(storage, audit, &detail).await?;
            Ok(answer)
        }
    }
}

#[derive(Default)]
struct GateQuiet {
    held: Vec<String>,
    running: Vec<(String, String)>,
    stale: i64,
    approved: Vec<(String, String)>,
}

/// The tray rows that keep a restart from being quiet: held turns, gate runs
/// claimed and still running, claims older than 15 minutes, and approvals
/// bot-hq itself will still run but has not claimed. Those are, in open
/// sessions only: a scheduled run whose window is open (the scheduler's
/// work), reviewed automatic work (the automatic worker's, on the same terms
/// as `reviewed_auto_gates`), and an approval answered in the last 60 seconds
/// whose run the answer is claiming now. An approval answered earlier and
/// never claimed is never run later (nothing runs it at boot), so it is not
/// counted: a push gate carried out by the hook, or a row from before run
/// tracking.
/// The running and unclaimed ones by session and choice id.
async fn gate_quiet_counts(storage: &Storage) -> Result<GateQuiet> {
    // The sessions holding a turn record, by id: a settled Pause's is carried
    // rather than waited for (#221, `restart_quiet`).
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM sessions WHERE closed_at IS NULL AND current_turn_participant_id IS NOT NULL ORDER BY id",
    )
    .fetch_all(storage.pool())
    .await?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "WITH gates AS (SELECT *, (julianday('now')-julianday(run_started_at))*86400 AS age FROM session_tray
               WHERE result_row_id IS NULL AND run_refusal IS NULL AND command_text IS NOT NULL)
             SELECT session_id, choice_id,
                    CASE WHEN run_started_at IS NULL THEN 'approved' WHEN age >= 900 THEN 'stale' ELSE 'running' END
               FROM gates WHERE run_started_at IS NOT NULL
                 OR (EXISTS (SELECT 1 FROM sessions s WHERE s.id = gates.session_id AND s.closed_at IS NULL) AND (
                       (status='answered' AND picked_option='Approve' AND run_not_before IS NOT NULL
                        AND julianday(run_not_before)<=julianday('now')
                        AND (run_not_after IS NULL OR julianday(run_not_after)>julianday('now')))
                    OR (status='queued' AND kind='approval' AND approval_required=0 AND reviewed_at IS NOT NULL
                        AND exec_kind IS NULL AND urgent_reason IS NULL
                        AND run_not_before IS NULL AND run_not_after IS NULL)
                    OR (status='answered' AND picked_option='Approve' AND run_not_before IS NULL
                        AND answered_at IS NOT NULL
                        AND (julianday('now')-julianday(answered_at))*86400 < 60
                        AND command_text NOT LIKE 'git push%' AND prompt NOT LIKE 'Allow `git push`%')))"
    )
    .fetch_all(storage.pool())
    .await?;
    let mut gates = GateQuiet { held, ..Default::default() };
    for (session, choice, state) in rows {
        match state.as_str() {
            "approved" => gates.approved.push((session, choice)),
            "stale" => gates.stale += 1,
            _ => gates.running.push((session, choice)),
        }
    }
    Ok(gates)
}

#[cfg(unix)]
async fn set_audit(storage: &Storage, id: i64, detail: &Value) -> Result<()> {
    let result = sqlx::query(
        "UPDATE application_control_audit SET detail=? WHERE id=? AND outcome='started'",
    )
    .bind(detail.to_string())
    .bind(id)
    .execute(storage.pool())
    .await?;
    ensure!(
        result.rows_affected() == 1,
        "restart audit could not be updated"
    );
    Ok(())
}

#[cfg(test)]
mod quiet_tests {
    use super::gate_quiet_counts;
    use crate::storage::{QuestionKind, Storage};

    const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";
    const LONG_AGO: &str = "'2026-09-05T10:00:00.000Z'";

    async fn approval(s: &Storage, session: &str, id: &str, prompt: &str, command: &str) {
        let gate = ["Approve".to_string(), "Reject".to_string()];
        s.insert_tray_entry(
            session,
            id,
            "hands",
            QuestionKind::Approval,
            prompt,
            Some(&gate),
            None,
            Some(command),
        )
        .await
        .unwrap();
    }

    async fn sql(s: &Storage, sql: &str) {
        sqlx::query(sql).execute(s.pool()).await.unwrap();
    }

    async fn answered(s: &Storage, id: &str, at: &str) {
        sql(s, &format!("UPDATE session_tray SET status='answered', picked_option='Approve', answered_at={at} WHERE choice_id='{id}'")).await;
    }

    async fn unclaimed(s: &Storage) -> i64 {
        gate_quiet_counts(s).await.unwrap().approved.len() as i64
    }

    /// Only approvals bot-hq itself will still run keep a restart from being
    /// quiet: a due scheduled run, reviewed automatic work, and an approval
    /// answered moments ago whose run is being claimed now. Push approvals the
    /// hook carries out, rows from before run tracking and rows of closed
    /// sessions never run here and must not hold a restart for good.
    #[tokio::test]
    async fn only_approvals_bot_hq_will_still_run_are_counted() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s-open", "open", None).await.unwrap();
        s.create_session("s-closed", "closed", None).await.unwrap();
        assert_eq!(unclaimed(&s).await, 0);

        // Answered long ago and never claimed (before run tracking).
        approval(
            &s,
            "s-open",
            "old",
            "Run gated command?",
            "gh pr create --fill",
        )
        .await;
        answered(&s, "old", LONG_AGO).await;
        // A push gate the hook carried out just now: bot-hq runs nothing.
        approval(
            &s,
            "s-open",
            "push",
            "Allow `git push` to `main` in this session's repo?",
            "git push origin abc123:refs/heads/main",
        )
        .await;
        answered(&s, "push", NOW).await;
        // Answered just now, in a session that is closed.
        approval(
            &s,
            "s-closed",
            "closed",
            "Run gated command?",
            "gh issue close 3",
        )
        .await;
        answered(&s, "closed", NOW).await;
        // Scheduled runs whose window has not opened, or has closed.
        approval(
            &s,
            "s-open",
            "later",
            "Run gated command?",
            "gh release view",
        )
        .await;
        answered(&s, "later", NOW).await;
        sql(&s, "UPDATE session_tray SET run_not_before='2999-01-01T00:00:00.000Z' WHERE choice_id='later'").await;
        approval(
            &s,
            "s-open",
            "expired",
            "Run gated command?",
            "gh release list",
        )
        .await;
        answered(&s, "expired", LONG_AGO).await;
        sql(&s, "UPDATE session_tray SET run_not_before='2026-09-05T10:00:00.000Z', run_not_after='2026-09-05T11:00:00.000Z' WHERE choice_id='expired'").await;
        // Reviewed automatic work of the closed session.
        s.insert_queued_gate_with_approval(
            "s-closed",
            "auto-closed",
            "hands",
            "Run gated command?",
            "gh issue view 1",
            false,
        )
        .await
        .unwrap();
        sql(&s, "UPDATE session_tray SET reviewed_at='2026-12-04T00:00:00.000Z' WHERE choice_id='auto-closed'").await;
        sql(
            &s,
            "UPDATE sessions SET closed_at='2026-12-04T00:00:00.000Z' WHERE id='s-closed'",
        )
        .await;
        assert_eq!(unclaimed(&s).await, 0, "none of these will run here");

        // What bot-hq will still run, one at a time.
        approval(
            &s,
            "s-open",
            "fresh",
            "Run gated command?",
            "gh issue view 9",
        )
        .await;
        answered(&s, "fresh", NOW).await;
        assert_eq!(
            unclaimed(&s).await,
            1,
            "an approval answered moments ago is being claimed"
        );
        sql(
            &s,
            &format!("UPDATE session_tray SET run_started_at={NOW} WHERE choice_id='fresh'"),
        )
        .await;
        assert_eq!(
            unclaimed(&s).await,
            0,
            "once claimed it counts as a running gate"
        );
        approval(&s, "s-open", "due", "Run gated command?", "gh pr merge 2").await;
        answered(&s, "due", LONG_AGO).await;
        sql(&s, "UPDATE session_tray SET run_not_before='2026-12-01T00:00:00.000Z', run_not_after='2999-01-01T00:00:00.000Z' WHERE choice_id='due'").await;
        assert_eq!(unclaimed(&s).await, 1, "a due scheduled run");
        sql(
            &s,
            "UPDATE session_tray SET run_refusal='cancelled' WHERE choice_id='due'",
        )
        .await;
        s.insert_queued_gate_with_approval(
            "s-open",
            "auto",
            "hands",
            "Run gated command?",
            "gh issue view 2",
            false,
        )
        .await
        .unwrap();
        sql(
            &s,
            "UPDATE session_tray SET reviewed_at='2026-12-04T00:00:00.000Z' WHERE choice_id='auto'",
        )
        .await;
        assert_eq!(unclaimed(&s).await, 1, "reviewed automatic work");
    }
}
