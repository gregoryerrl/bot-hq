//! Deliver restart outcomes through ordinary session rows and ring receipts.
use super::*;
use crate::restart::{
    record::{Recipient, Record, Request},
    status, wake,
};
use anyhow::{Context, Result};

/// How often [`SignalingBridge::plain_halt`] looks for a halt's link while a
/// wake debt of the session is in use, and the pause between two looks: about
/// a second in all. Whoever holds a debt keeps it for one short step.
const LINK_LOOKS: u32 = 50;
const LINK_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// What one pass did for one recipient.
enum Told {
    /// It received the notice, or its session is closed.
    Settled,
    /// No turn now, and why.
    Rests(String),
    /// The notice is posted and a turn is due; `halt` is the one to release,
    /// `asker` on whose authority when its declarer did not link it.
    Due { participant: i64, notice: i64, halt: Option<(String, String)>, asker: Option<(String, String)> },
}

impl Told {
    fn rests(why: &str) -> Result<Self> {
        Ok(Self::Rests(why.into()))
    }
}

const NO_GRANT: &str = "the controller that asked for the restart holds no grant now";
const NOT_NEWEST: &str = "its newest instruction is not from the controller that asked for the restart";

/// The controller that asked, while it holds its grant. A read that failed is
/// an error and no answer: the wake stays owed.
async fn granted(db: &Storage, asker: &Recipient) -> Result<Option<crate::storage::ControlActor>> {
    match db.controller_actor(&asker.session, &asker.slug).await {
        Ok(actor) => Ok(Some(actor)),
        Err(e) if e.chain().any(|cause| cause.is::<sqlx::Error>()) => Err(e),
        Err(_) => Ok(None),
    }
}

/// Why `asker` no longer has a word on the halt of `session`, or `None`.
async fn asks_no_more(db: &Storage, asker: &Recipient, session: &str) -> Result<Option<&'static str>> {
    if granted(db, asker).await?.is_none() {
        return Ok(Some(NO_GRANT));
    }
    let newest = Storage::session_directed_by_on(&mut *db.pool().acquire().await?, session).await?;
    Ok((newest != crate::storage::DirectedBy::Controller(asker.session.clone())).then_some(NOT_NEWEST))
}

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

    /// Whether the outcome may release the plain halt a named session rests
    /// under (feedback #257): `Ok(stamp)`, or why it stands. `None`: no halt.
    /// The release is on the asking Driver's authority, so that Driver still
    /// holds its grant, gave the session's newest instruction, and is held
    /// back by all that holds its own `deliver: "now"`. A question that stands
    /// only in the halt's own words cannot be told from any other halt. While
    /// a debt that may link the halt is in use it looks again, `LINK_LOOKS`
    /// times; then it is an error, so nothing is decided and the wake stays
    /// owed for the next pass (feedback #275).
    pub(crate) async fn plain_halt(
        &self,
        db: &Storage,
        request: &Request,
        asked_at: &str,
        to: &Recipient,
    ) -> Result<Option<std::result::Result<String, String>>> {
        use super::control_deliver::Stands;
        use crate::storage::DirectedBy;
        let Some(halt) = db.session_halt_snapshot(&to.session).await? else {
            return Ok(None);
        };
        let kept = |why: String| Ok(Some(Err(why)));
        let asker = &request.requested_by;
        if to == asker {
            return kept("its halt was not declared with this restart_id".into());
        }
        let Some(stamp) = halt.halt_id.clone() else {
            return kept("its halt is from an older build".into());
        };
        if halt.by != to.slug {
            return kept(format!("its halt was declared by {}", halt.by));
        }
        let at = |t: &str| chrono::DateTime::parse_from_rfc3339(t).ok();
        if !matches!((at(&halt.at), at(asked_at)), (Some(halted), Some(asked)) if halted > asked) {
            return kept(format!("its halt of {} stood before the restart was requested", halt.at));
        }
        if let Some(wakes) = &halt.wake_at {
            return kept(format!("its halt has a countdown to {wakes}"));
        }
        if db.session_halt_hold(&to.session).await?.is_some_and(|(held, _)| held == stamp) {
            return kept("its halt waits for a watch".into());
        }
        let Some(actor) = granted(db, asker).await? else {
            return kept(NO_GRANT.into());
        };
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("restart runtime unavailable")?;
        let mut looks = 1;
        let stands = loop {
            match self.read_what_stands(&core, db, &to.session, &actor).await {
                Err(e) if e.is::<wake::LinkBusy>() && looks < LINK_LOOKS => {
                    looks += 1;
                    tokio::time::sleep(LINK_PAUSE).await;
                }
                // The requester reads this, and has nothing to try again.
                Err(e) if e.is::<wake::LinkBusy>() => {
                    anyhow::bail!("a record of its wakes is in use; bot-hq looks again by itself")
                }
                read => break read?,
            }
        };
        if let Stands::Kept(why) = stands {
            return kept(why);
        }
        if db.has_pending_tray(&to.session).await? {
            return kept("a card is open in the session".into());
        }
        let newest = Storage::session_directed_by_on(&mut *db.pool().acquire().await?, &to.session).await?;
        if newest != DirectedBy::Controller(asker.session.clone()) {
            return kept(NOT_NEWEST.into());
        }
        Ok(Some(Ok(stamp)))
    }

    /// Post the outcome to one recipient, once, and say whether a turn is due.
    /// `others`: for the requester, the named sessions that got none.
    #[allow(clippy::too_many_arguments)]
    async fn tell_recipient(
        &self,
        db: &Storage,
        record: &Record,
        request: &Request,
        asked_at: &str,
        to: &Recipient,
        outcome: &str,
        others: &[String],
    ) -> Result<Told> {
        let mut locked = wake::LockedDebt::get(record, to).await?;
        if matches!(locked.debt.state.as_str(), "delivered" | "dropped") {
            return Ok(Told::Settled);
        }
        let session = db.get_session(&to.session).await?;
        if !session.is_some_and(|s| s.closed_at.is_none() && s.archived == 0) {
            locked.debt.state = "dropped".into();
            locked.save()?;
            return Ok(Told::Settled);
        }
        if let Some(notice) = locked.debt.notice_message_id {
            if wake::received(db, locked.debt.effective_participant, notice).await? {
                locked.debt.state = "delivered".into();
                locked.debt.delivered_at = Some(crate::storage::now_utc());
                locked.save()?;
                return Ok(Told::Settled);
            }
        }
        let Some(target) = db
            .participant_by_slug(&to.session, &to.slug)
            .await?
            .filter(|p| p.enabled)
        else {
            return Told::rests("the participant is not enabled; the notice waits");
        };
        if locked.debt.effective_participant != target.id {
            // Its replacement is told again; what was decided when the first
            // notice went out (or by a build that decided nothing) stands.
            locked.debt.decided |= locked.debt.notice_message_id.is_some();
            locked.debt.effective_participant = target.id;
            locked.debt.notice_message_id = None;
            locked.debt.state = "owed".into();
            locked.save()?;
        }
        // A stored Pause holds the wake, whatever the snapshot said (#199):
        // nothing is posted and nothing started; the Resume that deletes the
        // row is what lets it through.
        if db.pause_of(&to.session).await?.is_some() {
            return Told::rests("the session is paused; the notice waits for its Resume");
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
                return Told::rests("the session was paused before the restart; the notice waits for its Resume");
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
            return Told::rests("the session is paused or held; the notice waits");
        }
        if locked.debt.notice_message_id.is_none() && !locked.debt.decided {
            // Not under this debt's own lock: a halt linked to a restart is
            // looked for among the debts, and a locked one cannot be read.
            drop(locked);
            let plain = self.plain_halt(db, request, asked_at, to).await?;
            locked = wake::LockedDebt::get(record, to).await?;
            let linked = match (&locked.debt.associated_halt, db.session_halt_owner(&to.session).await?) {
                (Some(linked), Some((Some(standing), _))) => Some(*linked == standing),
                (Some(_), _) => Some(false),
                (None, _) => None,
            };
            locked.debt.on_authority = Some(false);
            locked.debt.no_turn = match (linked, plain) {
                // The recipient linked the standing halt itself.
                (Some(true), _) | (_, None) => None,
                (Some(false), Some(_)) => Some("its halt replaced the one it declared for this restart".into()),
                (None, Some(Err(why))) => Some(why),
                (None, Some(Ok(stamp))) => {
                    locked.debt.associated_halt = Some(stamp);
                    locked.debt.on_authority = Some(true);
                    None
                }
            };
            locked.debt.decided = true;
            locked.save()?;
        }
        let notice = match locked.debt.notice_message_id {
            Some(id) => id,
            None => {
                let id = wake::post_once(db, record, to, target.id, outcome, others).await?;
                locked.debt.state = "posted".into();
                locked.debt.notice_message_id = Some(id);
                locked.save()?;
                self.notify_message_persisted(Arc::from(to.session.as_str()), id);
                id
            }
        };
        let standing = db.session_halt_owner(&to.session).await?;
        // A build before the field decided without saying who had linked the
        // halt: it may stand on the asker's authority, unless it is the asker's.
        let on_authority = locked.debt.on_authority.unwrap_or(*to != request.requested_by);
        // The wake is tried until it is received, and what was decided once may
        // no longer hold: then the halt stands like any other.
        if on_authority && standing.as_ref().is_some_and(|(id, _)| *id == locked.debt.associated_halt) {
            if let Some(why) = asks_no_more(db, &request.requested_by, &to.session).await? {
                locked.debt.associated_halt = None;
                locked.debt.on_authority = Some(false);
                locked.debt.no_turn = Some(why.into());
                locked.save()?;
            }
        }
        let halt = locked
            .debt
            .associated_halt
            .as_ref()
            .map(|stamp| (stamp.clone(), to.slug.clone()));
        if let Some((current, by)) = standing {
            if current.is_none_or(|stamp| halt.as_ref() != Some(&(stamp, by))) {
                return Told::rests(locked.debt.no_turn.as_deref().unwrap_or("a later halt stands"));
            }
        }
        if !db.pending_gate_ids(&to.session).await?.is_empty() {
            return Told::rests("an approval gate is open in the session");
        }
        let asker = on_authority.then(|| (request.requested_by.session.clone(), request.requested_by.slug.clone()));
        Ok(Told::Due { participant: target.id, notice, halt, asker })
    }

    /// The turn a recipient is due. The ring clears exactly `halt`.
    async fn deal_recipient(
        &self,
        to: &Recipient,
        participant: i64,
        notice: i64,
        halt: Option<(String, String)>,
        asker: Option<(String, String)>,
    ) -> Result<()> {
        let core = self
            .app_state
            .get()
            .and_then(Weak::upgrade)
            .context("restart runtime unavailable")?;
        core.ensure_session_started(&to.session).await?;
        if let Some(ring) = self.session_ring(&to.session).await {
            let _ = ring.try_send(crate::core::sequencer::SequencerCommand::RestartWake {
                participant_id: participant,
                notice,
                halt,
                asker,
            });
        }
        Ok(())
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
            let asked_at = steps.first().map_or("", |s| s.at.as_str());
            let mut done = true;
            let mut others = Vec::new();
            let mut due = Vec::new();
            // The requester last, so its notice names what the others got; an
            // error in one of them is a line there and holds nothing back.
            for to in request.also_wake.iter().chain(std::iter::once(&request.requested_by)) {
                let named: &[String] = if *to == request.requested_by { &others } else { &[] };
                let told = self.tell_recipient(&db, &r, &request, asked_at, to, &outcome.step, named).await;
                match told {
                    Ok(Told::Settled) => continue,
                    Ok(Told::Rests(why)) => others.push(format!("{} ({}): {why}", to.session, to.slug)),
                    Ok(Told::Due { participant, notice, halt, asker }) => due.push((to, participant, notice, halt, asker)),
                    Err(e) => {
                        tracing::warn!(restart=%r.id,error=%e,"restart wake will retry");
                        let why: String = e.to_string().chars().take(160).collect();
                        others.push(format!("{} ({}): it could not be told yet ({why})", to.session, to.slug));
                    }
                }
                done = false;
            }
            // The requester's turn first; starting a session can take long.
            for (to, participant, notice, halt, asker) in due.into_iter().rev() {
                if let Err(e) = self.deal_recipient(to, participant, notice, halt, asker).await {
                    tracing::warn!(restart=%r.id,error=%e,"restart wake will retry");
                }
            }
            if done {
                finished.insert(r.id);
            }
        }
        Ok(())
    }
}
