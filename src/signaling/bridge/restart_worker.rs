//! A single owned restart job, from build to the old app's shutdown.
use super::{restart_control::Work, *};
use crate::restart::{
    build,
    handover::{self, Attempt, Helpers, Verdict, Worker},
    preflight, repository,
};
use anyhow::{ensure, Context, Result};
use std::process::Child;
use std::time::Duration;
use tokio::time::{sleep, Instant};

const HANDOVER_LIMIT: Duration = Duration::from_secs(120);
/// How long a stalled stop holds session input while the incumbent's
/// executable and installation lock are rechecked.
const CONFIRM_INCUMBENT_LIMIT: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(60)
};

/// How often a changed line about the wait may reach the record.
const WAIT_LINE_EVERY: Duration = Duration::from_secs(60);

/// The wait for quiet between two looks.
#[derive(Default)]
pub(crate) struct QuietWait {
    in_a_row: u32,
    /// The last line recorded, and when the next may be.
    said: String,
    next_line: Option<Instant>,
}

impl QuietWait {
    /// One look: whether the handover may start, which takes two looks in a
    /// row that found quiet and every message in `after` read. What it waits
    /// on goes into the record under the same step when it changed: at most
    /// once a minute, and before every handover, so the record says what the
    /// stop was about to cut.
    pub(crate) async fn look(&mut self, bridge: &SignalingBridge, db: &Storage, actor: &crate::storage::ControlActor, after: &[String], record: &crate::restart::record::Record) -> Result<bool> {
        let quiet = bridge.restart_quiet(db).await?;
        // A receipt that cannot be read is not a message that was read.
        let awaited = bridge.awaited_sends(db, actor, after).await.map_err(|e| {
            tracing::warn!(?e, restart = %record.id, "the messages a restart waits for could not be read");
        });
        let read = awaited.as_ref().is_ok_and(|all| !all.iter().any(|a| a.unread()));
        self.in_a_row = if quiet.ready() && read { self.in_a_row + 1 } else { 0 };
        let go = self.in_a_row >= 2;
        if go || self.next_line.is_none_or(|at| Instant::now() >= at) {
            let line = bridge.restart_wait_line(db, actor, &quiet, awaited.ok().as_deref()).await;
            if line != self.said {
                // Said only once it is in the record: a line the record's lock
                // refused is tried again at the next look.
                if let Err(e) = record.try_mark("waiting-for-quiet", &line) {
                    tracing::warn!(?e, restart = %record.id, "what a restart waits for was not recorded");
                    return Ok(go);
                }
                self.said = line;
            }
            self.next_line = Some(Instant::now() + WAIT_LINE_EVERY);
        }
        Ok(go)
    }

    /// The handover was called off: start counting again.
    fn again(&mut self) {
        self.in_a_row = 0;
    }

    /// What the wait stands on now, for the step that gives up.
    pub(crate) async fn line_now(&self, bridge: &SignalingBridge, db: &Storage, actor: &crate::storage::ControlActor, after: &[String]) -> String {
        let Ok(quiet) = bridge.restart_quiet(db).await else { return self.said.clone() };
        let awaited = bridge.awaited_sends(db, actor, after).await.ok();
        bridge.restart_wait_line(db, actor, &quiet, awaited.as_deref()).await
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LastLook {
    Retry,
    Go,
}

impl SignalingBridge {
    /// Bind only in the GUI runtime. Tests can build a controller bridge with
    /// no worker, or provide a shutdown callback that cannot exit the process.
    pub fn start_restart_worker<F, Fut>(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        shutdown: F,
    ) -> Result<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut receiver = self.restart_receiver()?;
        let bridge = self.clone();
        rt.spawn(async move {
            while let Some(mut job) = receiver.recv().await {
                let id = job.record.id.clone();
                let result = bridge.restart_job(&mut job).await;
                match result {
                    Ok((attempt, helpers)) => {
                        let record = job.record.clone();
                        let exit = shutdown();
                        bridge.finish_restart_stop(job, attempt, helpers, async move {
                            // The old executable still owns the participants.
                            // One inventory and grace before its group reaper.
                            crate::agents::descendant_stop::at_restart().await.record(&record);
                            exit.await;
                        }).await;
                    }
                    Err(error) => {
                        let word = if *job.cancel.borrow() {
                            "cancelled"
                        } else {
                            let steps = job.record.milestones().unwrap_or_default();
                            if steps.iter().any(|s| s.step == "build-finished") {
                                "handover-failed"
                            } else if steps.iter().any(|s| s.step == "checking-candidate") {
                                "candidate-refused"
                            } else {
                                "build-failed"
                            }
                        };
                        if job
                            .record
                            .milestones()
                            .is_ok_and(|s| crate::restart::status::outcome(&s).is_none())
                        {
                            let _ = job.record.mark(word, &format!("{error:#}"));
                        }
                        bridge.reopen_restart(&id).await;
                        bridge.finish_restart_work(&id);
                        // If abort could not reap a helper, its inherited
                        // descriptor must continue to exclude another job.
                        drop(job);
                    }
                }
            }
        });
        let bridge = self.clone();
        rt.spawn(async move {
            let mut done = std::collections::HashSet::new();
            let mut maintain_at = Instant::now();
            loop {
                if let Err(e) = bridge.reconcile_restarts(&mut done).await {
                    tracing::warn!(error=%e,"restart reconciliation will retry");
                }
                if Instant::now() >= maintain_at {
                    if let Some(data) = bridge.data_dir() {
                        let local = data.join(".local");
                        match bridge
                            .restart_housekeeping(move || {
                                if let Err(error) = crate::restart::build::reclaim_pending(&local) {
                                    tracing::warn!(%error, "build cache reclaim will retry");
                                }
                                crate::restart::retention::sweep(&local)
                            })
                            .await
                        {
                            Ok(None) => (), // a request holds it; next round
                            Ok(Some(Ok(removed))) => {
                                for id in removed {
                                    done.remove(&id);
                                }
                            }
                            result => tracing::warn!(?result, "restart retention will retry"),
                        }
                    }
                    maintain_at = Instant::now() + Duration::from_secs(60);
                }
                sleep(Duration::from_secs(3)).await;
            }
        });
        Ok(())
    }

    /// Normally the callback exits this process. If shutdown returns or
    /// stalls, the surviving incumbent still owns both the job and the actual
    /// supervisor child. A milestone or a stale PID alone cannot reopen it.
    pub(crate) async fn finish_restart_stop(
        self: &Arc<Self>,
        job: Work,
        attempt: Attempt,
        mut helpers: Helpers,
        shutdown: impl std::future::Future<Output = ()>,
    ) {
        let stopped = async {
            let began = Instant::now();
            let mut slow_reported = false;
            loop {
                if let Ok(Some(status)) = helpers.supervisor.try_wait() {
                    break status;
                }
                if !slow_reported && began.elapsed() >= Duration::from_secs(60) {
                    slow_reported = true;
                    if let Some(db) = self.storage_handle().await {
                        let notice = crate::core::post_system_notice(
                            &db, Some(self), &job.claim.actor.session_id,
                            crate::storage::MessageKind::SystemNotice,
                            format!("Restart {} is waiting for this app to exit. restart_status reports the supervisor's last observation.", job.record.id),
                            None,
                        );
                        let _ = tokio::time::timeout(Duration::from_secs(1), notice).await;
                    }
                }
                sleep(Duration::from_millis(200)).await;
            }
        };
        tokio::pin!(stopped);
        let status = {
            use futures::FutureExt;
            let cleanup = std::panic::AssertUnwindSafe(shutdown).catch_unwind();
            tokio::select! {
                biased;
                status = &mut stopped => status,
                _ = cleanup => stopped.await,
            }
        }; // Drop a pending callback before accepting work: it must not exit later.

        // Input is held only for a bounded time: a check that keeps failing
        // (a build in the user's checkout replaced the kept image) is
        // recorded with the stop, and the live app reopens.
        let confirm_until = Instant::now() + CONFIRM_INCUMBENT_LIMIT;
        let mut last_error: Option<String> = None;
        let unconfirmed = loop {
            // A stalled read (the hash of the installed executable) cannot
            // outlast the bound either.
            let checked = tokio::time::timeout_at(
                confirm_until,
                attempt.confirm_serving_incumbent(&job.owner, &job.record),
            )
            .await;
            match checked {
                Ok(Ok(())) => break None,
                Ok(Err(error)) => {
                    if last_error.is_none() {
                        tracing::error!(restart=%job.record.id, %error, "cannot confirm the incumbent following supervisor exit");
                        let _ = job.record.try_mark(
                            "stop-unconfirmed",
                            "supervisor exited; could not confirm the serving executable and owner",
                        );
                        if let Some(db) = self.storage_handle().await {
                            let notice = crate::core::post_system_notice(
                                &db, Some(self), &job.claim.actor.session_id,
                                crate::storage::MessageKind::SystemNotice,
                                format!("⚠ Restart {} lost its supervisor. Session input is held while the app verifies its installed executable and installation lock. See restart_status.", job.record.id),
                                None,
                            );
                            let _ = tokio::time::timeout(Duration::from_secs(1), notice).await;
                        }
                    }
                    last_error = Some(format!("{error:#}"));
                }
                Err(_) => (),
            }
            if Instant::now() >= confirm_until {
                // The last check may have been cut short: report the last
                // cause a check actually gave.
                let error = last_error
                    .take()
                    .unwrap_or_else(|| "the check did not finish in time".into());
                tracing::error!(restart=%job.record.id, %error, "reopening without confirming the incumbent");
                break Some(error);
            }
            sleep(Duration::from_secs(2)).await;
        };
        let id = job.record.id.clone();
        let detail = match &unconfirmed {
            None => format!("supervisor exited ({status}); incumbent still serving"),
            Some(error) => format!(
                "supervisor exited ({status}); incumbent still serving, unconfirmed after {}s: {error}",
                CONFIRM_INCUMBENT_LIMIT.as_secs()
            ),
        };
        if let Err(error) = job.record.try_mark("stop-failed", &detail) {
            tracing::warn!(restart=%id, %error, "could not record failed stop");
        }
        if let Err(error) = job.owner.release() {
            tracing::warn!(restart=%id, %error, "could not explicitly release the installation lock");
        }
        self.reopen_restart(&id).await;
        self.finish_restart_work(&id);
        // The watch observes stop-failed with the old app alive. Reap it when
        // it finishes without interrupting its independent monitoring.
        if let Some(mut watch) = helpers.watch {
            tokio::spawn(async move {
                while matches!(watch.try_wait(), Ok(None)) {
                    sleep(Duration::from_secs(1)).await;
                }
            });
        }
    }

    async fn restart_job(self: &Arc<Self>, job: &mut Work) -> Result<(Attempt, Helpers)> {
        let db = self
            .storage_handle()
            .await
            .context("restart storage unavailable")?;
        let req = job.record.request()?;
        let built = build::candidate(
            &job.owner,
            &job.record,
            &crate::core::build_info::BuildManifest::current(),
            &mut job.cancel,
            || self.authorize_control_effect(&job.claim),
        )
        .await?;
        let end = Instant::now() + Duration::from_secs(req.max_wait_secs);
        let mut wait = QuietWait::default();
        job.record.mark("waiting-for-quiet", "")?;
        loop {
            ensure!(!*job.cancel.borrow(), "restart cancelled");
            let after = &job.options.after_delivered;
            if Instant::now() >= end {
                let line = wait.line_now(self, &db, &job.claim.actor, after).await;
                job.record.mark("gave-up", &format!("the quiet wait expired; {line}"))?;
                anyhow::bail!("restart quiet wait expired");
            }
            self.authorize_control_effect(&job.claim).await?;
            if wait.look(self, &db, &job.claim.actor, after, &job.record).await? {
                let attempt =
                    handover::prepare(&job.owner, &job.record, &built, &mut job.cancel).await?;
                let supervisor =
                    handover::spawn_worker(Worker::Supervisor, &job.owner, &job.record, &attempt)?;
                let mut helpers = Helpers {
                    supervisor,
                    watch: None,
                };
                let result = self
                    .restart_attempt(job, &attempt, &db, end, &mut helpers, || {
                        handover::spawn_worker(Worker::Watch, &job.owner, &job.record, &attempt)
                    })
                    .await?;
                if result == LastLook::Go {
                    return Ok((attempt, helpers));
                }
                wait.again();
            }
            tokio::select! {
                _=job.cancel.wait_for(|v|*v)=>anyhow::bail!("restart cancelled"),
                _=sleep(Duration::from_secs(5).min(end.saturating_duration_since(Instant::now())))=>(),
            }
        }
    }

    pub(crate) async fn restart_attempt(
        self: &Arc<Self>,
        job: &Work,
        attempt: &Attempt,
        db: &Storage,
        end: Instant,
        helpers: &mut Helpers,
        start_watch: impl FnOnce() -> Result<Child>,
    ) -> Result<LastLook> {
        let last = async {
            helpers.watch = Some(start_watch()?);
            let ready_by = end.min(Instant::now() + Duration::from_secs(30));
            while !helpers.ready(attempt)? {
                ensure!(
                    !*job.cancel.borrow() && Instant::now() < ready_by,
                    "handover readiness cancelled or timed out"
                );
                sleep(Duration::from_millis(100)).await;
            }
            self.restart_last_look(
                job,
                attempt,
                db,
                end.min(Instant::now() + HANDOVER_LIMIT),
                helpers,
            )
            .await
        }
        .await;
        if matches!(last, Ok(LastLook::Go)) || matches!(attempt.decision(), Ok(Some(Verdict::Go))) {
            return Ok(LastLook::Go);
        }
        let abort = attempt.decide(&job.owner, &job.record, Verdict::Abort);
        if abort.is_ok() {
            // The decision is write-once. Session input can resume
            // immediately while we reap these owned children.
            self.reopen_restart(&job.record.id).await;
        } else if matches!(attempt.decision(), Ok(Some(Verdict::Go))) {
            return Ok(LastLook::Go);
        }
        let cleanup = helpers.reap().await;
        // A readable go wins even if a directory sync returned an
        // error. If neither abort nor helper exit is confirmed, keep
        // admission closed until the supervisor can no longer swap.
        if abort.is_err() && cleanup.is_err() {
            let _ = job.record.mark("handover-unconfirmed", &attempt.id);
            loop {
                if matches!(attempt.decision(), Ok(Some(Verdict::Go))) {
                    return Ok(LastLook::Go);
                }
                if matches!(attempt.decision(), Ok(Some(Verdict::Abort)))
                    || matches!(helpers.supervisor.try_wait(), Ok(Some(_)))
                {
                    break;
                }
                sleep(Duration::from_secs(1)).await;
            }
        }
        self.reopen_restart(&job.record.id).await;
        abort?;
        cleanup?;
        last
    }

    async fn restart_last_look(
        &self,
        job: &Work,
        attempt: &Attempt,
        db: &Storage,
        end: Instant,
        helpers: &mut Helpers,
    ) -> Result<LastLook> {
        // Each retry says why in the record (#232): the operator may not be
        // able to read the helpers' logs.
        let retry = |why: &str| {
            let _ = job.record.try_mark("handover-retry", why);
            Ok(LastLook::Retry)
        };
        if !self.try_close_restart(&job.record.id)? {
            return retry("admission could not close yet: an admitted session input is still in progress");
        }
        // One clock covers both drains, every commit inspected, SQLite,
        // helper readiness and the fast-forward. Dropping a pending git
        // command cancels its owned process group. Only this task issues go.
        tokio::time::timeout_at(end, async {
            ensure!(Instant::now() < end, "handover deadline expired");
            if let Err(e) = self.drain_for_restart(&job.record.id).await {
                return retry(&format!("ring drain: {e:#}"));
            }
            let quiet = self.restart_quiet(db).await?;
            if !quiet.ready() {
                let counts = serde_json::to_string(&quiet).unwrap_or_default();
                return retry(&format!("not quiet after the drain: {counts}"));
            }
            let data = self.data_dir().context("no restart data directory")?;
            let preview = preflight::check(
                db,
                data,
                &job.claim.actor,
                &job.options,
                self.restart_installation().await?,
                Some((&job.owner, &job.record, attempt)),
            )
            .await;
            if preview.transient_refusal() {
                // A hook or policy check of the installed executable was
                // passing through: look again rather than fail the restart.
                tracing::info!(restart=%job.record.id, "final look saw another application process; retrying");
                return retry("the final look saw another process of the installed executable passing through");
            }
            let now = preview.request.with_context(|| {
                let failures = preview
                    .checks
                    .iter()
                    .filter(|c| !c.ok)
                    .map(|c| format!("{} ({})", c.name, c.detail))
                    .collect::<Vec<_>>();
                format!("final preflight refused: {}", failures.join(", "))
            })?;
            let original = job.record.request()?;
            ensure!(now == original, "restart inputs changed before handover");
            repository::fast_forward(
                &now.main_repo,
                &now.main_from,
                &now.revision,
                data,
                &job.claim.actor,
                || async {
                    self.authorize_control_effect(&job.claim).await?;
                    ensure!(
                        helpers.ready(attempt)?,
                        "handover helpers lost before fast-forward"
                    );
                    ensure!(
                        Instant::now() < end,
                        "handover deadline expired before fast-forward"
                    );
                    job.record.try_mark(
                        "main-moving",
                        &format!("{} {}", now.main_from, now.revision.commit),
                    )?;
                    job.claim.check(self)?;
                    ensure!(
                        Instant::now() < end,
                        "handover deadline expired before fast-forward"
                    );
                    Ok(())
                },
            )
            .await?;
            job.record.try_mark("main-moved", &now.revision.commit)?;
            self.restart_drain_round().await?;
            ensure!(
                repository::clean_main_head(&now.main_repo).await? == now.revision.commit,
                "local main changed after the fast-forward"
            );
            ensure!(
                self.restart_quiet(db).await?.ready(),
                "work resumed after main moved"
            );
            let pauses = self.snapshot_restart_pauses(&job.record).await?;
            // The stored half of each recipient's Pause, read BEFORE the
            // sessions lock: no database wait under it (#199).
            let mut stored = std::collections::HashMap::new();
            for (id, _) in &pauses {
                stored.insert(id.clone(), db.pause_of(id).await?.is_some());
            }
            self.authorize_control_effect(&job.claim).await?;
            ensure!(helpers.ready(attempt)?, "handover helpers lost before go");
            // The Pause button sets its latch under this same session lock.
            // Serialize the decision with a last-minute press on any recipient.
            let core = self
                .app_state
                .get()
                .and_then(Weak::upgrade)
                .context("restart runtime unavailable")?;
            let sessions = core.sessions.lock().await;
            ensure!(
                recipients_pause_unchanged(
                    &pauses,
                    |id| sessions.get(id).is_some_and(|h| h.activity.is_paused()),
                    &stored,
                ),
                "a recipient's pause changed before go"
            );
            job.claim.check(self)?;
            ensure!(Instant::now() < end, "handover deadline expired before go");
            attempt.decide(&job.owner, &job.record, Verdict::Go)?;
            drop(sessions);
            let _ = job.record.try_mark("go", &attempt.id);
            Ok(LastLook::Go)
        })
        .await
        .context("the handover deadline expired")?
    }
}

/// The go check's comparison (#199): each recipient's Pause now — its live
/// latch, or the stored row read just before the sessions lock — is what the
/// snapshot recorded. A recipient whose stored reading is missing counts as
/// unstored.
fn recipients_pause_unchanged(
    snapshot: &[(String, bool)],
    latched: impl Fn(&str) -> bool,
    stored: &std::collections::HashMap<String, bool>,
) -> bool {
    snapshot
        .iter()
        .all(|(id, paused)| (latched(id) || stored.get(id).copied().unwrap_or(false)) == *paused)
}

#[cfg(test)]
mod pause_go_tests {
    use super::recipients_pause_unchanged;

    /// #199: a dormant recipient paused by its stored row alone reads as the
    /// snapshot recorded it; a latch or a row that appeared or went since
    /// does not.
    #[test]
    fn a_stored_pause_counts_at_the_go_check() {
        let snapshot = vec![("dormant".to_string(), true), ("live".to_string(), false)];
        let stored = |d: bool, l: bool| std::collections::HashMap::from([("dormant".to_string(), d), ("live".to_string(), l)]);
        assert!(recipients_pause_unchanged(&snapshot, |_| false, &stored(true, false)));
        assert!(!recipients_pause_unchanged(&snapshot, |_| false, &stored(false, false)), "its row went");
        assert!(!recipients_pause_unchanged(&snapshot, |id| id == "live", &stored(true, false)), "a press on the live one");
        assert!(!recipients_pause_unchanged(&snapshot, |_| false, &stored(true, true)), "a row for the live one");
        assert!(recipients_pause_unchanged(&snapshot, |id| id == "dormant", &stored(false, false)), "latched instead of stored");
    }
}
