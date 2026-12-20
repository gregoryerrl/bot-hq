//! Deliver restart outcomes through ordinary session rows and ring receipts.
use super::*;
use crate::restart::{
    record::{Recipient, Record},
    status, wake,
};
use anyhow::{Context, Result};

impl SignalingBridge {
    pub(crate) async fn snapshot_restart_pauses(
        &self,
        record: &Record,
    ) -> Result<Vec<(String, bool)>> {
        let db = self
            .storage_handle()
            .await
            .context("restart storage unavailable")?;
        let request = record.request()?;
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("restart runtime unavailable")?;
        let mut snapshot = Vec::new();
        for to in std::iter::once(&request.requested_by).chain(request.also_wake.iter()) {
            let mut locked = wake::LockedDebt::get(record, to).await?;
            let live = core
                .sessions
                .lock()
                .await
                .get(&to.session)
                .is_some_and(|handle| handle.activity.is_paused());
            // A stored Pause counts as well (#199): a dormant session the
            // user paused before an earlier relaunch has no latch to read,
            // and is paused after this restart all the same.
            let paused = live || db.pause_of(&to.session).await?.is_some();
            locked.debt.paused_after = if paused {
                Some(
                    sqlx::query_scalar(
                        "SELECT COALESCE(MAX(id),0) FROM messages WHERE session_id=?",
                    )
                    .bind(&to.session)
                    .fetch_one(db.pool())
                    .await?,
                )
            } else {
                None
            };
            locked.save()?;
            snapshot.push((to.session.clone(), paused));
        }
        Ok(snapshot)
    }

    pub(crate) async fn release_restart_pause(&self, session: &str) -> Result<()> {
        let Some(data) = self.data_dir() else {
            return Ok(());
        };
        for r in status::records(&data.join(".local"))? {
            let request = match r.request() {
                Ok(request) => request,
                Err(error) => {
                    tracing::warn!(restart=%r.id, %error, "cannot identify restart wake recipients");
                    continue;
                }
            };
            for to in std::iter::once(&request.requested_by)
                .chain(request.also_wake.iter())
                .filter(|to| to.session == session)
            {
                if !r
                    .dir
                    .join("wake")
                    .join(format!("{}.json", to.participant))
                    .try_exists()?
                {
                    continue;
                }
                let mut locked = wake::LockedDebt::get(&r, to).await?;
                if locked.debt.paused_after.take().is_some() {
                    locked.save()?;
                }
            }
        }
        Ok(())
    }

    async fn restart_recipient(
        &self,
        db: &Storage,
        record: &Record,
        to: &Recipient,
        outcome: &str,
    ) -> Result<bool> {
        let mut locked = wake::LockedDebt::get(record, to).await?;
        if matches!(locked.debt.state.as_str(), "delivered" | "dropped") {
            return Ok(true);
        }
        let session = db.get_session(&to.session).await?;
        if !session.is_some_and(|s| s.closed_at.is_none() && s.archived == 0) {
            locked.debt.state = "dropped".into();
            locked.save()?;
            return Ok(true);
        }
        if let Some(notice) = locked.debt.notice_message_id {
            if wake::received(db, locked.debt.effective_participant, notice).await? {
                locked.debt.state = "delivered".into();
                locked.debt.delivered_at = Some(crate::storage::now_utc());
                locked.save()?;
                return Ok(true);
            }
        }
        let Some(target) = db
            .participant_by_slug(&to.session, &to.slug)
            .await?
            .filter(|p| p.enabled)
        else {
            return Ok(false);
        };
        if locked.debt.effective_participant != target.id {
            locked.debt.effective_participant = target.id;
            locked.debt.notice_message_id = None;
            locked.debt.state = "owed".into();
            locked.save()?;
        }
        // A stored Pause holds the wake, whatever the snapshot said (#199):
        // nothing is posted and nothing started; the Resume that deletes the
        // row is what lets it through.
        if db.pause_of(&to.session).await?.is_some() {
            return Ok(false);
        }
        if let Some(after) = locked.debt.paused_after {
            let human_steer: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM session_user_words w
                JOIN messages m ON m.id=w.message_id AND m.session_id=w.session_id
                WHERE w.session_id=? AND m.id>? AND m.origin='user' AND m.kind='text')",
            )
            .bind(&to.session)
            .bind(after)
            .fetch_one(db.pool())
            .await?;
            if !human_steer {
                return Ok(false);
            }
            locked.debt.paused_after = None;
            locked.save()?;
        }
        if self
            .session_activity
            .lock()
            .await
            .get(&to.session)
            .and_then(Weak::upgrade)
            .is_some_and(|a| a.holds_wakes())
        {
            return Ok(false);
        }
        let notice = match locked.debt.notice_message_id {
            Some(id) => id,
            None => {
                let id = wake::post_once(db, record, to, target.id, outcome).await?;
                locked.debt.state = "posted".into();
                locked.debt.notice_message_id = Some(id);
                locked.save()?;
                self.notify_message_persisted(Arc::from(to.session.as_str()), id);
                id
            }
        };
        let halt = locked
            .debt
            .associated_halt
            .as_ref()
            .map(|stamp| (stamp.clone(), to.slug.clone()));
        if let Some((current, by)) = db.session_halt_owner(&to.session).await? {
            let Some(stamp) = current else {
                return Ok(false);
            };
            if halt.as_ref() != Some(&(stamp, by)) {
                return Ok(false);
            }
        }
        if !db.pending_gate_ids(&to.session).await?.is_empty() {
            return Ok(false);
        }
        drop(locked);
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("restart runtime unavailable")?;
        core.ensure_session_started(&to.session).await?;
        if let Some(ring) = self.session_ring(&to.session).await {
            let _ = ring.try_send(crate::core::sequencer::SequencerCommand::RestartWake {
                participant_id: target.id,
                notice,
                halt,
            });
        }
        Ok(false)
    }

    pub(crate) async fn reconcile_restarts(
        &self,
        finished: &mut std::collections::HashSet<String>,
    ) -> Result<()> {
        let db = self
            .storage_handle()
            .await
            .context("restart storage unavailable")?;
        let local = self
            .data_dir()
            .context("restart data home unavailable")?
            .join(".local");
        for r in status::records(&local)? {
            if finished.contains(&r.id) {
                continue;
            }
            let steps = match r.milestones() {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(restart=%r.id,error=%e,"unreadable restart history");
                    continue;
                }
            };
            let Some(outcome) = status::outcome(&steps) else {
                let pending = r.clone();
                let home = local.clone();
                if let Some(Err(error)) = self
                    .restart_housekeeping(move || {
                        let announced = crate::restart::admission::announced_ready();
                        if status::settle_serving_candidate(&home, &pending, announced)? {
                            return Ok(());
                        }
                        status::settle_orphan(&home, &pending)
                    })
                    .await?
                {
                    tracing::warn!(restart=%r.id, %error, "cannot settle unfinished restart");
                }
                continue;
            };
            let request = match r.request() {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(restart=%r.id,error=%e,"unreadable restart request");
                    continue;
                }
            };
            let mut done = true;
            for to in std::iter::once(&request.requested_by).chain(request.also_wake.iter()) {
                match self.restart_recipient(&db, &r, to, &outcome.step).await {
                    Ok(settled) => done &= settled,
                    Err(e) => {
                        tracing::warn!(restart=%r.id,error=%e,"restart wake will retry");
                        done = false;
                    }
                }
            }
            if done {
                finished.insert(r.id);
            }
        }
        Ok(())
    }
}
