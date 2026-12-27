//! `app_control hold`: a controller keeps a session it directs at rest under
//! its own halt, without dealing a turn. The ring decides whether the session
//! is at rest (`core::sequencer::hold_session`); a dormant session has no
//! ring, and its row is written here. The checks on the session and the write
//! are one transaction under the claim, so nothing said between them is lost.
use super::control_claim::ControlClaim;
use super::control_watches::Stuck;
use super::*;
use crate::storage::{hold_owner, DirectedBy, HaltSnapshot};
use anyhow::{ensure, Context};
use serde_json::{json, Value};

/// A hold on its way to the ring. The ring does nothing for a caller that has
/// stopped waiting for `reply`.
pub struct HoldRequest {
    pub(crate) claim: ControlClaim,
    pub(crate) reason: String,
    pub(crate) reply: tokio::sync::oneshot::Sender<Result<HoldSet>>,
}

impl std::fmt::Debug for HoldRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HoldRequest").field("session", &self.claim.target()).finish_non_exhaustive()
    }
}

/// The hold as it was written, and the halt it replaced.
pub(crate) struct HoldSet {
    pub halt_id: String,
    pub reason: String,
    pub replaced: Option<HaltSnapshot>,
}

/// The Driver whose move a session's halt is: the controller that holds the
/// session, or the one that directs it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct HaltDriver {
    pub session_id: String,
    /// Whether the halt is the Driver's own hold.
    pub held: bool,
    /// Why bot-hq cannot give the Driver a turn by itself now. While it
    /// cannot, the halt is the user's move again.
    pub cannot_be_woken: Option<String>,
}

const MAX_REASON_BYTES: usize = 4_000;
/// Said on a running session by its ring, and on a dormant one here.
pub(crate) const STAGED_IS_DUE: &str = "the user's staged message is about to be delivered; it is not held back";
/// How long the caller waits for the ring's answer.
const RING_ANSWER: std::time::Duration = std::time::Duration::from_secs(10);

impl SignalingBridge {
    pub(super) async fn control_hold(&self, session: &str, reason: String, claim: &ControlClaim) -> Result<Value> {
        ensure!(session != claim.actor.session_id, "a hold is for another session; use halt for your own");
        ensure!(!reason.trim().is_empty() && reason.len() <= MAX_REASON_BYTES, "reason must be non-empty and at most {MAX_REASON_BYTES} bytes");
        let set = match self.session_ring(session).await {
            Some(ring) => {
                let (reply, answer) = tokio::sync::oneshot::channel();
                let request = HoldRequest { claim: claim.clone(), reason, reply };
                ring.try_send(crate::core::sequencer::SequencerCommand::Hold(Box::new(request)))
                    .map_err(|_| anyhow::anyhow!("the session's ring takes no command now; nothing was held; retry"))?;
                tokio::time::timeout(RING_ANSWER, answer)
                    .await
                    .context("the session's ring did not answer in 10 s; read session to see whether a hold stands")?
                    .context("the session stopped before it answered; read session to see whether a hold stands")??
            }
            None => {
                let registered = self.session_activity.lock().await.get(session).and_then(Weak::upgrade).is_some();
                ensure!(!registered, "the session is starting or stopping; nothing was held; retry");
                self.set_hold(claim, &reason).await?
            }
        };
        let owner = &claim.actor;
        Ok(json!({"status": "held", "session_id": session, "halt_id": set.halt_id, "reason": set.reason,
            "held_by": {"session": owner.session_id, "slug": owner.slug},
            "replaced": set.replaced.map(|h| json!({"by": h.by, "reason": h.reason, "declared_at": h.at})),
            "note": "The session rests under your halt and no turn was dealt. The user's message or resume releases it. An answer to a parked question is recorded and releases nothing; a watch of yours that covers the session and names no kinds takes it as decision_resolved, one that names kinds must name that."}))
    }

    /// Write the hold and say it in the session's channel. The caller has made
    /// sure no turn is in flight.
    pub(crate) async fn set_hold(&self, claim: &ControlClaim, reason: &str) -> Result<HoldSet> {
        let session = claim.target();
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        ensure!(storage.pause_of(session).await?.is_none(), "the session is paused; a Pause already keeps it at rest");
        let before = storage.session_halt_snapshot(session).await?;
        if let Some(why) = self.kept_at_rest(&storage, session, before.as_ref()).await? {
            anyhow::bail!("{why}; nothing was held");
        }
        let reason = crate::policy::secret_scan::redact_string(reason.trim().to_string());
        let owner = hold_owner(&claim.actor.session_id, &claim.actor.slug);
        let halt_id = uuid::Uuid::new_v4().to_string();

        let mut tx = self.begin_session_control(claim, session).await?;
        ensure!(Storage::session_is_open_on(&mut tx, session).await?, "the session is closed");
        // The next start delivers it, and with it releases any halt.
        let staged: bool = sqlx::query_scalar("SELECT COALESCE(staged_message, '') <> '' FROM sessions WHERE id = ?").bind(session).fetch_one(&mut *tx).await?;
        ensure!(!staged, STAGED_IS_DUE);
        ensure!(
            !Storage::session_holds_controller_on(&mut tx, session).await?,
            "the session holds a controller of its own; a controller is not held by another"
        );
        match Storage::session_directed_by_on(&mut tx, session).await? {
            DirectedBy::Controller(by) if by == claim.actor.session_id => {}
            DirectedBy::User => anyhow::bail!("the newest instruction in the session is the user's, a message or an answer to a card; send it one of your own before you hold it"),
            DirectedBy::Controller(by) => anyhow::bail!("the newest instruction in the session is from the controller session {by}, not yours"),
            DirectedBy::Unknown => anyhow::bail!("whose the newest instruction in the session is could not be read; nothing was held"),
            DirectedBy::Nobody => anyhow::bail!("you have given the session no instruction; it is not yours to hold"),
        }
        let standing = Storage::session_halt_snapshot_on(&mut tx, session).await?;
        ensure!(
            standing.as_ref().map(|h| (&h.halt_id, &h.at)) == before.as_ref().map(|h| (&h.halt_id, &h.at)),
            "the session's halt changed while it was read; read session and retry"
        );
        if let Some(halt) = &standing {
            ensure!(
                !halt.reason.starts_with(crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX),
                "the session rests under a provider limit's halt, which that limit's reset releases; it is not replaced"
            );
            if let Some(at) = &halt.wake_at {
                anyhow::bail!("the session's halt has a countdown and wakes its declarer at {at}; it is not replaced");
            }
        }
        claim.attempting();
        sqlx::query(
            "UPDATE sessions SET halt_declared_by = ?, halt_reason = ?, halt_declared_at = ?, halt_wake_at = NULL, halt_id = ?, halt_held_for = NULL WHERE id = ?",
        )
        .bind(&owner)
        .bind(&reason)
        .bind(crate::storage::now_utc())
        .bind(&halt_id)
        .bind(session)
        .execute(&mut *tx)
        .await?;
        let mut notice = format!("Held at rest by delegated controller {} of {}: {reason}", claim.actor.slug, claim.actor.session_id);
        if let Some(halt) = &standing {
            notice.push_str(&format!("\nThis replaced the halt {} declared at {}:\n{}", halt.by, halt.at, halt.reason));
        }
        let message = sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', ?, 'user', ?)")
            .bind(session)
            .bind(notice)
            .bind(crate::storage::now_utc())
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
        claim.check(self)?;
        tx.commit().await?;

        self.notify_message_persisted(Arc::from(session), message);
        self.set_session_awaiting(session, &owner, false).await;
        let _ = self.event_tx.send(SignalingEvent::AwaitingUser {
            session_id: session.to_string(),
            agent: owner,
            reason: reason.clone(),
            halt_id: Some(halt_id.clone()),
        });
        Ok(HoldSet { halt_id, reason, replaced: standing })
    }

    /// For each `(session, halt_declared_by)`, whose halt it is: the rule a
    /// hold is admitted with, but the user's answer to a card leaves the
    /// session its Driver's (`session_led_by`). `None` is the user's move:
    /// the user wrote to the session last, its Driver holds no controller any
    /// more, it holds a controller itself, or the record could not be read. A
    /// hold stays its Driver's, whoever answered a card in it since.
    pub(crate) async fn halt_drivers(&self, storage: &Storage, halts: &[(&str, &str)]) -> Result<Vec<Option<HaltDriver>>> {
        let controllers = storage.controller_participants_open().await?;
        let mut woken: HashMap<String, Option<String>> = HashMap::new();
        let mut drivers = Vec::with_capacity(halts.len());
        for (session, declared_by) in halts {
            if controllers.iter().any(|(s, _)| s == session) {
                drivers.push(None);
                continue;
            }
            let (driver, held) = match crate::storage::held_by(declared_by) {
                Some((driver, _)) => (driver.to_string(), true),
                None => match storage.session_led_by(session).await {
                    Ok(DirectedBy::Controller(driver)) if controllers.iter().any(|(s, _)| *s == driver) => (driver, false),
                    Ok(_) => {
                        drivers.push(None);
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%session, %error, "who directs a halted session could not be read; its halt counts as the user's move");
                        drivers.push(None);
                        continue;
                    }
                },
            };
            let cannot_be_woken = match woken.get(&driver) {
                Some(known) => known.clone(),
                None => {
                    let why = self.driver_cannot_be_woken(storage, &controllers, &driver).await;
                    woken.insert(driver.clone(), why.clone());
                    why
                }
            };
            drivers.push(Some(HaltDriver { session_id: driver, held, cannot_be_woken }));
        }
        Ok(drivers)
    }

    /// A Driver session can be woken while one of its controllers can.
    async fn driver_cannot_be_woken(&self, storage: &Storage, controllers: &[(String, String)], driver: &str) -> Option<String> {
        self.driver_stuck(storage, controllers, driver).await.map(|(_, why)| why)
    }

    async fn driver_stuck(&self, storage: &Storage, controllers: &[(String, String)], driver: &str) -> Option<(Stuck, String)> {
        let mut stuck = (Stuck::Other, "its session is closed or holds no controller".to_string());
        for (session, slug) in controllers.iter().filter(|(s, _)| s == driver) {
            stuck = self.controller_stuck(storage, session, slug).await?;
        }
        Some(stuck)
    }

    /// Every open Driver session bot-hq cannot give a turn by itself now, with
    /// the reason: `(session, kind, words)`. Read only.
    pub(crate) async fn stuck_drivers(&self, storage: &Storage) -> anyhow::Result<Vec<(String, Stuck, String)>> {
        let controllers = storage.controller_participants_open().await?;
        let mut sessions: Vec<&String> = controllers.iter().map(|(s, _)| s).collect();
        sessions.dedup();
        let mut out = Vec::new();
        for session in sessions {
            if let Some((kind, why)) = self.driver_stuck(storage, &controllers, session).await {
                out.push((session.clone(), kind, why));
            }
        }
        Ok(out)
    }

    /// Whether a controller holds the session. Unreadable reads as not held.
    pub(crate) async fn session_is_held(&self, session: &str) -> bool {
        let Some(storage) = self.storage_handle().await else { return false };
        matches!(storage.session_halt(session).await, Ok(Some((by, ..))) if crate::storage::held_by(&by).is_some())
    }
}
