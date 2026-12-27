//! `app_control send` with `deliver: "now"`: the message, and then the start
//! or the resume it waits for, in one call. Each step is the call a controller
//! makes by hand, with its own check and audit row; what holds the target is
//! read first, and [`SignalingBridge::what_stands`] says what is never
//! released this way.
use super::application_control::{called_by_message, unread_by};
use super::control_claim::{ControlClaim, Sent, StartedRuntime};
use super::control_since::{line, HALT_REASON_BYTES};
use super::*;
use crate::core::close_learnings::PROVIDER_LIMIT_HALT_PREFIX;
use crate::core::AppState;
use crate::storage::HaltSnapshot;
use anyhow::Context;
use serde_json::{json, Value};

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Deliver {
    Now,
    NextTool,
}

/// What keeps a target from a turn.
pub(super) enum Stands {
    /// Something this call does not release, and why.
    Kept(String),
    /// Nothing, or what the caller's own `resume` releases.
    Free { halt: Option<HaltSnapshot>, paused_since: Option<String> },
}

/// What the call did beyond storing the message.
#[derive(Default)]
struct Done {
    wake: bool,
    started: bool,
    resumed: bool,
    released: Value,
    why: Option<String>,
}

/// Whether a message was read is known only while its receipts are kept; a day
/// less, since a restart may wait for hours.
pub(super) const RECEIPT_DAYS: i64 = crate::storage::GC_RETENTION_DAYS - 1;

/// What an unread message waits behind, when that is more than the turn in
/// flight, and what its sender must do: the restart releases nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Behind {
    /// Everything that applies, not only what is met first.
    pub(super) on: Vec<String>,
    /// Without a `resume` it stays unread.
    pub(super) resume_needed: bool,
    /// Nothing runs there until a `start`, and a `resume` before it fails.
    pub(super) start_needed: bool,
}

impl Behind {
    pub(super) fn add_to(&self, shown: &mut Value) {
        shown["waits_behind"] = json!(self.on);
        shown["start_needed"] = json!(self.start_needed);
        shown["resume_needed"] = json!(self.resume_needed);
    }
}

/// How far a message got with the participants it called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    Done,
    Waits,
    NoReader,
}

/// Whether those a message called have been dealt it: whom it called then, as
/// its `send` wrote it down, and for a send that wrote nothing whom its words
/// call today. A receipt counts, also of one that has left since.
pub(super) async fn reading(storage: &Storage, (source, participant): (&str, i64), session: &str, message_id: i64, text: &str) -> Result<Reading> {
    let called = match storage.called_by_send(source, participant, session, message_id).await? {
        Some(called) => called,
        None => super::application_control::called_by_message(storage, session, text).await?,
    };
    reading_of(storage, &called, session, message_id).await
}

pub(super) async fn reading_of(storage: &Storage, called: &[i64], session: &str, message_id: i64) -> Result<Reading> {
    let mut reading = if called.is_empty() { Reading::NoReader } else { Reading::Done };
    for &id in called {
        if storage.wake_notice_delivered(id, message_id).await? {
            continue;
        }
        if storage.participant_by_id(id).await?.is_some_and(|p| p.enabled && p.session_id == session) {
            return Ok(Reading::Waits);
        }
        reading = Reading::NoReader;
    }
    Ok(reading)
}

impl SignalingBridge {
    /// Keep the controller's diagnosis separate from the peer relay's
    /// receipt-only read. Only a controller send has a recorded call list.
    pub(super) async fn control_message_status(&self, storage: &Storage, session: &str, id: i64) -> Result<Value> {
        let mut shown = self.message_receipts(storage, session, id).await?;
        let sent: Option<(String, i64, bool, String, String)> = sqlx::query_as(
            "SELECT d.source_session, d.source_participant, s.closed_at IS NOT NULL, m.created_at, m.content \
             FROM delegated_messages d JOIN messages m ON m.id = d.message_id AND m.session_id = d.target_session \
             JOIN sessions s ON s.id = d.target_session \
             WHERE d.target_session = ? AND d.message_id = ? AND instr(d.request_id, ':') = 0",
        ).bind(session).bind(id).fetch_optional(storage.pool()).await?;
        let Some((source, participant, closed, at, text)) = sent else { return Ok(shown) };
        let state = if closed {
            "session_closed"
        } else if at < crate::storage::cutoff_days_ago(RECEIPT_DAYS) {
            "unknown"
        } else {
            match reading(storage, (&source, participant), session, id, &text).await? {
                Reading::Done => "delivered",
                Reading::NoReader => "no_reader",
                Reading::Waits => {
                    self.message_waits_behind(storage, session).await?.add_to(&mut shown);
                    "unread"
                }
            }
        };
        shown["state"] = json!(state);
        if let Some(receipt) = self.line_status(session, id).await {
            shown["next_tool"] = receipt;
        }
        Ok(shown)
    }

    /// Everything that keeps a new message from being dealt in `session`,
    /// whose Pause or halt it is, and what lifts it. A `resume` ends a Pause
    /// and a halt, but no approval and no meeting. A dormant session wants a
    /// `start` first, which a stored Pause refuses: there the `resume` starts
    /// it. A halt with a countdown ends by itself once the session runs.
    pub(super) async fn message_waits_behind(&self, storage: &Storage, session: &str) -> Result<Behind> {
        let runtime = self.session_activity.lock().await.get(session).and_then(Weak::upgrade);
        let dormant = runtime.is_none();
        let mut on = Vec::new();
        let recorded = storage.pause_of(session).await?;
        let paused = recorded.is_some() || runtime.as_ref().is_some_and(|a| a.is_paused());
        if paused {
            on.push(match recorded {
                Some(p) if p.paused_by == crate::storage::PAUSED_BY_USER => "the user's Pause".into(),
                Some(p) => match (p.controller_slug, p.controller_session) {
                    (Some(slug), Some(from)) => format!("the Pause of {slug} of {from}"),
                    _ => "a controller's Pause".into(),
                },
                // Latched, and its record not written yet.
                None => "a Pause".into(),
            });
        }
        let halt = storage.session_halt_snapshot(session).await?;
        let (halted, timed) = (halt.is_some(), halt.as_ref().is_some_and(|h| h.wake_at.is_some()));
        if let Some(halt) = halt {
            let until = halt.wake_at.map(|at| format!(" until {at}")).unwrap_or_default();
            on.push(format!("a halt declared by {}{until}", halt.by));
        }
        match storage.pending_gate_ids(session).await?.len() {
            0 => {}
            1 => on.push("an approval not answered yet".into()),
            n => on.push(format!("{n} approvals not answered yet")),
        }
        if runtime.is_some_and(|a| a.is_work_held()) {
            on.push("a meeting".into());
        }
        if dormant {
            on.push("no runtime: the session is dormant".into());
        }
        Ok(Behind { on, resume_needed: paused || (halted || dormant) && !timed, start_needed: dormant && !paused })
    }

    pub(super) async fn control_send_now(&self, storage: &Storage, session: &str, request_id: &str, text: &str, claim: &ControlClaim, audit: i64) -> Result<Value> {
        let core = self.app_state.get().and_then(Weak::upgrade).context("application control is not connected to the runtime")?;
        let Sent { id, called, .. } = self.persist_controlled_message(storage, claim, audit, request_id, text, false).await?;
        self.notify_message_persisted(Arc::from(session), id);
        let done = if called.is_empty() {
            Done { why: Some("no participant of the session takes a turn by itself; name one with @".into()), ..Done::default() }
        } else if unread_by(storage, id, &called).await?.is_empty() {
            Done { why: Some("the message was delivered before; nothing was done".into()), ..Done::default() }
        } else {
            // Read before the summons: an idle ring deals that one at once,
            // and its turn is not one the message waits for.
            let busy = self.live_activity(session).await.is_some_and(|a| a.any_busy() || a.turn_in_flight());
            let live = core.has_live_runtime(session).await;
            // Not on a ring that a start is about to end: it can still run
            // beside a participant whose runtime died, and would deal the
            // message to one the start ends too.
            let woken = (live || busy) && self.summon(storage, session, id, &called).await?;
            let mut done = self.release_for(&core, storage, claim, id, &called, (live, busy)).await;
            done.wake |= woken;
            done
        };
        Ok(json!({"sent": true, "message_id": id, "wake_requested": done.wake, "started": done.started, "resumed": done.resumed,
            "released": done.released, "why": done.why}))
    }

    /// Start or resume the target, as far as the caller may. A refused step
    /// ends it; what was done until then is in the answer. A target neither
    /// live nor busy has not been called to the message yet.
    async fn release_for(&self, core: &Arc<AppState>, storage: &Storage, claim: &ControlClaim, message: i64, called: &[i64], (live, busy): (bool, bool)) -> Done {
        let session = claim.target();
        // One participant's runtime that died makes the session startable, and
        // a start or a resume replaces them all: not while another works.
        let dormant = !live && !busy;
        let mut done = Done::default();
        let mut claim = claim.clone();
        let mut stands = self.what_stands(core, storage, &claim).await;
        if dormant && matches!(stands, Stands::Free { paused_since: None, .. }) {
            match self.audited(storage, &claim, "start", self.start_step(core, session, &claim)).await {
                Ok(receipt) => {
                    done.started = receipt.is_some();
                    // Only this start's own receipt renews the ticket's
                    // target; without one a resume below is refused.
                    if let Some(bound) = receipt.and_then(|receipt| claim.with_started_target(&receipt).ok()) {
                        claim = bound;
                    }
                }
                Err(e) => {
                    done.why = Some(format!("not started: {e:#}; the message waits"));
                    return done;
                }
            }
            // The new ring has not heard of the message.
            done.wake |= self.summon(storage, session, message, called).await.unwrap_or(false);
            // The start took seconds.
            stands = self.what_stands(core, storage, &claim).await;
        }
        let (halt, paused_since) = match stands {
            Stands::Kept(why) => {
                if dormant && !done.started {
                    // No start ends the ring, if one still runs.
                    done.wake |= self.summon(storage, session, message, called).await.unwrap_or(false);
                }
                done.why = Some(format!("{why}; the message waits behind it"));
                return done;
            }
            Stands::Free { .. } if busy && !live => {
                done.why = Some("a turn is under way beside a participant whose runtime ended, and a start would end that turn too; the message waits: send again when the turn is over".into());
                return done;
            }
            Stands::Free { halt: None, paused_since: None } => {
                if busy {
                    done.why = Some("a turn is under way; the message waits for its end, and behind any halt that turn declares".into());
                }
                return done;
            }
            Stands::Free { halt, paused_since } => (halt, paused_since),
        };
        let was_started = done.started;
        let did = std::sync::Mutex::new(crate::core::state::Resumed::default());
        let result = self.audited(storage, &claim, "resume", core.resume_session_checked(session, &claim, halt.as_ref(), &did)).await;
        let did = *did.lock().unwrap();
        // Only this resume's own start: another caller's is not this message's.
        done.started |= did.started;
        if (did.pause_lifted && paused_since.is_some()) || did.halt_released {
            done.released = json!({
                "pause": paused_since.filter(|_| did.pause_lifted).map(|since| json!({"by": "you", "since": since})),
                "halt": halt.filter(|_| did.halt_released).map(|h| json!({"by": h.by, "since": h.at, "reason": line(&h.reason, HALT_REASON_BYTES),
                    "provider_limit": h.reason.starts_with(PROVIDER_LIMIT_HALT_PREFIX)})),
            });
        }
        let failed = result.err().map(|e| format!("{e:#}"));
        match failed {
            // The ring was told, whatever failed after it.
            failed if did.ring_released => {
                if dormant && !was_started {
                    // The release deals the front of the rotation; whoever else
                    // the message names is called.
                    let front = called_by_message(storage, session, "").await.unwrap_or_default();
                    let named: Vec<i64> = called.iter().copied().filter(|id| !front.contains(id)).collect();
                    done.wake |= self.summon(storage, session, message, &named).await.unwrap_or(false);
                }
                done.resumed = true;
                done.why = failed.map(|e| format!("resumed, and a step of it failed: {e}"));
                return done;
            }
            failed if did.halt_unreadable => {
                let failed = failed.map(|e| format!(" A step of the resume failed too: {e}")).unwrap_or_default();
                done.why = Some(format!("bot-hq could not read whether a halt stands. The message waits. Read session and call resume when it is free.{failed}"));
            }
            // A second `send` would find nothing to release.
            failed if did.ring_missed => {
                let failed = failed.map(|e| format!("; a step of the resume failed too: {e}")).unwrap_or_default();
                done.why = Some(format!("nothing keeps the session at rest any more, but its turn ring did not take the release, so no turn is dealt and the message waits: call resume{failed}"));
            }
            None => done.why = Some("the session was told of the resume, and another halt was declared meanwhile and stands, so the message waits behind it: read session and decide again".into()),
            Some(e) => done.why = Some(format!("not resumed: {e}; the message waits")),
        }
        if did.started {
            // That new ring has not heard of the message.
            done.wake |= self.summon(storage, session, message, called).await.unwrap_or(false);
        }
        done
    }

    /// Whether the target rests under something a message never releases: an
    /// approval gate, a meeting's work hold, a Pause that is not the caller's,
    /// another controller's hold, a halt that waits for a restart, or a
    /// provider limit's countdown. What cannot be read counts as one.
    async fn what_stands(&self, core: &AppState, storage: &Storage, claim: &ControlClaim) -> Stands {
        self.read_what_stands(core, storage, claim.target(), &claim.actor)
            .await
            .unwrap_or_else(|e| Stands::Kept(format!("what holds the session could not be read ({e:#})")))
    }

    /// [`Self::what_stands`] for `actor` without a call of its own: a finished
    /// restart asks it for the Driver that requested it (`restart_wakes.rs`).
    pub(super) async fn read_what_stands(&self, core: &AppState, storage: &Storage, session: &str, actor: &crate::storage::ControlActor) -> Result<Stands> {
        // The live tracker first: a Pause just taken has no row yet.
        let paused_live = self.live_activity(session).await.is_some_and(|a| a.is_paused());
        let pause = storage.pause_of(session).await?;
        let mine = pause.as_ref().is_some_and(|p| {
            p.paused_by == crate::storage::PAUSED_BY_CONTROLLER
                && p.controller_session.as_deref() == Some(actor.session_id.as_str())
                && p.controller_slug.as_deref() == Some(actor.slug.as_str())
        });
        if (paused_live || pause.is_some()) && !mine {
            return Ok(Stands::Kept(match &pause {
                Some(p) if p.paused_by == crate::storage::PAUSED_BY_USER => format!("the user paused the session at {}", p.paused_at),
                Some(p) => format!("another controller paused the session at {}", p.paused_at),
                None => "the session is paused, and no record says that you paused it".into(),
            }));
        }
        if core.meetings.hold_view(session).await?.active {
            return Ok(Stands::Kept("the session's work is held for a meeting".into()));
        }
        let halt = storage.session_halt_snapshot(session).await?;
        if let Some(why) = self.kept_at_rest(storage, session, halt.as_ref()).await? {
            return Ok(Stands::Kept(why));
        }
        if let Some(halt) = &halt {
            if let Some((by, slug)) = crate::storage::held_by(&halt.by).filter(|by| *by != (actor.session_id.as_str(), actor.slug.as_str())) {
                return Ok(Stands::Kept(format!("the controller {slug} of {by} holds the session at rest")));
            }
            // An instant that passed wakes nobody: the session was paused or
            // down at it. One that cannot be read counts as still ahead.
            let ahead = |at: &str| chrono::DateTime::parse_from_rfc3339(at).map_or(true, |at| at > chrono::Utc::now());
            if let Some(at) = halt.wake_at.as_ref().filter(|at| halt.reason.starts_with(PROVIDER_LIMIT_HALT_PREFIX) && ahead(at)) {
                return Ok(Stands::Kept(format!("the session rests under a provider limit's halt until {at}")));
            }
        }
        Ok(Stands::Free { halt, paused_since: pause.map(|p| p.paused_at) })
    }

    /// What neither a controller's hold nor its message puts aside: an open
    /// approval gate, and a halt that waits for a restart.
    pub(super) async fn kept_at_rest(&self, storage: &Storage, session: &str, halt: Option<&HaltSnapshot>) -> Result<Option<String>> {
        if !storage.pending_gate_ids(session).await?.is_empty() {
            return Ok(Some("an approval gate is pending in the session; it is answered first".into()));
        }
        #[cfg(unix)]
        if let (Some(id), Some(data)) = (halt.and_then(|h| h.halt_id.clone()), self.data_dir()) {
            use crate::restart::wake::HaltLink;
            let (local, session) = (data.join(".local"), session.to_string());
            return Ok(match tokio::task::spawn_blocking(move || crate::restart::wake::halt_awaits_restart(&local, &session, &id)).await? {
                HaltLink::Free => None,
                HaltLink::Held => Some("the session's halt waits for a restart, which wakes it".into()),
                HaltLink::Busy => return Err(crate::restart::wake::LinkBusy.into()),
                HaltLink::Unknown(why) => Some(format!("whether the session's halt waits for a restart could not be read ({why})")),
            });
        }
        #[cfg(not(unix))]
        let _ = halt;
        Ok(None)
    }

    pub(super) async fn start_step(&self, core: &Arc<AppState>, session: &str, claim: &ControlClaim) -> Result<Option<StartedRuntime>> {
        let started = core.ensure_session_started_controlled(session, claim).await?;
        core.notify_session_created(session);
        Ok(started)
    }

    /// One step under an audit row of its own, as its own call has.
    async fn audited<T>(&self, storage: &Storage, claim: &ControlClaim, operation: &str, step: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        let audit = storage.start_control_audit(&claim.actor, Some(claim.target()), operation).await?;
        let result = step.await;
        let error = result.as_ref().err().map(|e| e.to_string());
        if let Err(e) = storage.finish_control_audit(audit, error.as_deref()).await {
            tracing::warn!(audit, ?e, "a delivered message's step was taken and its audit row not finished");
        }
        result
    }

    async fn live_activity(&self, session: &str) -> Option<Arc<ActivityTracker>> {
        self.session_activity.lock().await.get(session).and_then(Weak::upgrade)
    }
}
