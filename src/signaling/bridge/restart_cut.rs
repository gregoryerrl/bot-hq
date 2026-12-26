//! What a restart's stop would cut that the quiet reading does not wait for:
//! commands a participant runs outside a turn, and messages a controller sent
//! that nobody it called has been dealt yet. Shown, never acted on: nothing
//! here holds a restart back, starts or stops anything, and a reading that
//! fails says "unknown" instead of failing the restart.
use super::restart_control::Quiet;
use super::*;
use crate::storage::ControlActor;
use anyhow::Context;
use serde_json::{json, Value};
use std::sync::Weak;

/// Whether a message was read is known only while its receipts are kept; a day
/// less, since a restart may wait for hours.
const RECEIPT_DAYS: i64 = crate::storage::GC_RETENTION_DAYS - 1;

/// How many unread messages the dry run names; the rest are counted.
const UNREAD_SHOWN: usize = 10;

/// A `send` nobody it called has been dealt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unread {
    pub request_id: String,
    pub session: String,
    pub message_id: i64,
    pub sent_at: String,
    behind: Behind,
    mine: bool,
}

/// What an unread message waits behind, when that is more than the turn in
/// flight, and what its sender must do: the restart releases nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Behind {
    /// Everything that applies, not only what is met first.
    on: Vec<String>,
    /// Without a `resume` it stays unread.
    resume_needed: bool,
    /// Nothing runs there until a `start`, and a `resume` before it fails.
    start_needed: bool,
}

/// A message a restart waits for (`after_delivered`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Awaited {
    request_id: String,
    session: String,
    state: AwaitedState,
    /// Its receipts may be gone, or it is itself: how it stands is a guess.
    too_old: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AwaitedState {
    Delivered,
    /// Its session closed: it will never be dealt, so nothing waits for it.
    Closed,
    Unread(Unread),
    /// Unread, and by nobody who still could: it called nobody, or whom it
    /// called was turned off or replaced. That is not "read", so the restart
    /// waits, and says so.
    NoReader,
    /// The message is not kept any more, and its receipts do not show that
    /// those it called had read it: not known, so the restart waits.
    Gone,
}

/// How far a message got with the participants it called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Done,
    Waits,
    NoReader,
}

impl Awaited {
    pub(crate) fn unread(&self) -> bool {
        matches!(self.state, AwaitedState::Unread(_) | AwaitedState::NoReader | AwaitedState::Gone)
    }

    fn shown(&self) -> Value {
        match &self.state {
            AwaitedState::Delivered => json!({"request_id": self.request_id, "session": self.session, "state": "delivered"}),
            AwaitedState::Closed => json!({"request_id": self.request_id, "session": self.session, "state": "session_closed"}),
            AwaitedState::Unread(u) => {
                let mut shown = u.shown();
                shown["state"] = json!("unread");
                shown
            }
            AwaitedState::NoReader => json!({"request_id": self.request_id, "session": self.session, "state": "no_reader"}),
            AwaitedState::Gone => json!({"request_id": self.request_id, "session": self.session, "state": "message_gone"}),
        }
    }

    fn line(&self) -> Option<String> {
        match &self.state {
            AwaitedState::Delivered => None,
            AwaitedState::Closed => Some(format!("{} was closed before your message {} was read: not waited for", self.session, self.request_id)),
            AwaitedState::Unread(u) => Some(format!("waits for your message {} to be read in {}{}", u.request_id, u.session, u.behind_line())),
            AwaitedState::NoReader => Some(format!("waits for your message {}, which nobody it called in {} can read any more", self.request_id, self.session)),
            AwaitedState::Gone => Some(format!("waits for your message {} in {}, which is not kept any more: whether it was read is not known", self.request_id, self.session)),
        }
    }
}

impl Unread {
    fn behind_line(&self) -> String {
        if self.behind.on.is_empty() {
            return String::new();
        }
        let needs = match (self.behind.start_needed, self.behind.resume_needed) {
            (true, true) => " (it needs a start, then a resume)",
            (true, false) => " (it needs a start)",
            (false, true) => " (it needs a resume)",
            (false, false) => "",
        };
        format!(", behind {}{needs}", self.behind.on.join(" and "))
    }

    fn shown(&self) -> Value {
        json!({"request_id": self.request_id, "session": self.session, "message_id": self.message_id, "sent_at": self.sent_at,
            "waits_behind": self.behind.on, "resume_needed": self.behind.resume_needed, "start_needed": self.behind.start_needed})
    }
}

impl SignalingBridge {
    /// Commands running outside a turn, one entry per participant that has
    /// any: `background_commands` is their number, or `"unknown"`.
    pub(super) async fn restart_would_cut(&self) -> Vec<Value> {
        let mut work = Vec::new();
        for (session, activity) in self.session_activity.lock().await.iter() {
            let Some(activity) = activity.upgrade() else { continue };
            for (slug, background) in activity.background() {
                // Codex's processes are listed whole: while its participant
                // works, they are its turn's, which the restart waits for.
                let of_a_turn = matches!(background, crate::core::activity::BackgroundWork::Codex(_)) && activity.is_busy_slug(&slug);
                if !of_a_turn {
                    work.push((session.clone(), slug, background));
                }
            }
        }
        // `running` may list processes.
        let counted = tokio::task::spawn_blocking(move || {
            work.into_iter().map(|(session, slug, work)| (session, slug, work.running())).collect::<Vec<_>>()
        })
        .await;
        let Ok(mut counted) = counted else {
            return vec![json!({"background_commands": "unknown"})];
        };
        counted.sort();
        counted
            .into_iter()
            .filter(|(_, _, running)| *running != Some(0))
            .map(|(session, slug, running)| {
                json!({"session": session, "participant": slug, "background_commands": running.map_or(json!("unknown"), |n| json!(n))})
            })
            .collect()
    }

    /// The `send`s of the last seven days, to sessions still open, that a
    /// participant they called can read and has not been dealt; the newest first. Not
    /// bot-hq's own wake rows and relays, which share the table: their ids
    /// hold a colon, which a `send` id cannot. Seven days, because receipts
    /// are deleted after 90 and an old message would then read as unread.
    pub(super) async fn unread_sends(&self, storage: &Storage, actor: &ControlActor) -> Result<Vec<Unread>> {
        let rows: Vec<(String, i64, String, String, i64, String, String)> = sqlx::query_as(
            "SELECT d.source_session, d.source_participant, d.request_id, d.target_session, d.message_id, m.created_at, m.content \
             FROM delegated_messages d JOIN messages m ON m.id = d.message_id AND m.session_id = d.target_session \
             JOIN sessions s ON s.id = d.target_session \
             WHERE s.closed_at IS NULL AND instr(d.request_id, ':') = 0 AND julianday(m.created_at) > julianday('now', '-7 days') \
             AND EXISTS (SELECT 1 FROM session_participants p WHERE p.session_id = d.target_session AND p.enabled <> 0 \
               AND NOT EXISTS (SELECT 1 FROM participant_deliveries r WHERE r.participant_id = p.id AND r.message_id = d.message_id \
                 AND r.delivered_at IS NOT NULL AND r.withheld_reason IS NULL)) \
             ORDER BY d.message_id DESC",
        )
        .fetch_all(storage.pool())
        .await?;
        let mut unread = Vec::new();
        for (from, source, request_id, session, message_id, sent_at, text) in rows {
            if reading(storage, (&from, source), &session, message_id, &text).await? != Reading::Waits {
                continue;
            }
            let behind = self.message_waits_behind(storage, &session).await?;
            unread.push(Unread { request_id, session, message_id, sent_at, behind, mine: source == actor.participant_id });
        }
        Ok(unread)
    }

    /// The caller's messages a restart waits for, each with how it stands now.
    /// An id that names no `send` of the caller's is refused.
    pub(crate) async fn awaited_sends(&self, storage: &Storage, actor: &ControlActor, ids: &[String]) -> Result<Vec<Awaited>> {
        anyhow::ensure!(ids.len() <= 8, "after_delivered takes at most eight request ids");
        let mut awaited = Vec::new();
        for request_id in ids {
            let row: Option<(String, i64, bool, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT d.target_session, d.message_id, s.closed_at IS NOT NULL, m.created_at, m.content FROM delegated_messages d \
                 LEFT JOIN sessions s ON s.id = d.target_session \
                 LEFT JOIN messages m ON m.id = d.message_id AND m.session_id = d.target_session \
                 WHERE d.source_session = ? AND d.source_participant = ? AND d.request_id = ? AND instr(d.request_id, ':') = 0",
            )
            .bind(&actor.session_id)
            .bind(actor.participant_id)
            .bind(request_id)
            .fetch_optional(storage.pool())
            .await?;
            let (session, message_id, closed, sent_at, text) =
                row.with_context(|| format!("after_delivered: `{request_id}` is not the request_id of a message you sent"))?;
            let oldest = crate::storage::cutoff_days_ago(RECEIPT_DAYS);
            let too_old = !closed && sent_at.as_ref().is_none_or(|at| *at < oldest);
            let state = match (closed, sent_at.zip(text)) {
                (true, _) => AwaitedState::Closed,
                // Gone since the restart was asked for (a request that names one
                // is refused). Its receipts outlive it.
                (false, None) => match storage.called_by_send(&actor.session_id, actor.participant_id, &session, message_id).await? {
                    Some(called) if reading_of(storage, &called, &session, message_id).await? == Reading::Done => AwaitedState::Delivered,
                    _ => AwaitedState::Gone,
                },
                (false, Some((sent_at, text))) => match reading(storage, (&actor.session_id, actor.participant_id), &session, message_id, &text).await? {
                    Reading::Done => AwaitedState::Delivered,
                    Reading::NoReader => AwaitedState::NoReader,
                    Reading::Waits => {
                        let behind = self.message_waits_behind(storage, &session).await?;
                        AwaitedState::Unread(Unread { request_id: request_id.clone(), session: session.clone(), message_id, sent_at, behind, mine: true })
                    }
                },
            };
            awaited.push(Awaited { request_id: request_id.clone(), session, state, too_old });
        }
        Ok(awaited)
    }

    /// Everything that keeps a new message from being dealt in `session`,
    /// whose Pause or halt it is, and what lifts it. A `resume` ends a Pause
    /// and a halt, but no approval and no meeting. A dormant session wants a
    /// `start` first, which a stored Pause refuses: there the `resume` starts
    /// it. A halt with a countdown ends by itself once the session runs.
    async fn message_waits_behind(&self, storage: &Storage, session: &str) -> Result<Behind> {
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

    /// The names beside `quiet_now`'s counts.
    pub(super) async fn restart_names(&self, storage: &Storage, actor: &ControlActor, quiet: &Quiet, awaited: &[Awaited]) -> Value {
        let waiting: Vec<Value> = quiet
            .waiting_on
            .iter()
            .map(|w| {
                let mut shown = json!(w);
                if w.session == actor.session_id {
                    shown["yours"] = json!(true);
                }
                shown
            })
            .collect();
        let undelivered = match self.unread_sends(storage, actor).await {
            Ok(all) => {
                let mine: Vec<&Unread> = all.iter().filter(|u| u.mine).collect();
                json!({"total": mine.len(), "newest": mine.iter().take(UNREAD_SHOWN).map(|u| u.shown()).collect::<Vec<_>>(),
                    "of_other_controllers": all.len() - mine.len()})
            }
            Err(e) => {
                tracing::warn!(?e, "the restart reading could not list unread messages");
                json!("unknown")
            }
        };
        let mut names = json!({"waiting_on": waiting, "would_cut": self.restart_would_cut().await, "undelivered": undelivered});
        add_awaited(&mut names, awaited);
        names
    }

    /// The same in one line for the restart's record: what it waits on, what
    /// its stop would cut, and the caller's messages still unread.
    pub(crate) async fn restart_wait_line(&self, storage: &Storage, actor: &ControlActor, quiet: &Quiet, awaited: Option<&[Awaited]>) -> String {
        let mut said: Vec<String> = quiet.waiting_on.iter().map(|w| format!("waits on {}: {}", w.session, w.why)).collect();
        if said.is_empty() {
            said.push("quiet".into());
        }
        if awaited.is_none() {
            said.push("waits: whether the messages it waits for were read is unknown".into());
        }
        let awaited = awaited.unwrap_or_default();
        said.extend(awaited.iter().filter_map(Awaited::line));
        for cut in self.restart_would_cut().await {
            said.push(match (cut["session"].as_str(), cut["participant"].as_str()) {
                (Some(session), Some(slug)) => format!("the stop cuts what {slug} of {session} runs in the background ({})", cut["background_commands"]),
                _ => "what runs in the background is unknown".into(),
            });
        }
        match self.unread_sends(storage, actor).await {
            Ok(all) => said.extend(
                all.iter()
                    .filter(|u| u.mine && !awaited.iter().any(|a| a.request_id == u.request_id))
                    .map(|u| format!("your message {} to {} is unread{}", u.request_id, u.session, u.behind_line())),
            ),
            Err(_) => said.push("which of your messages are unread is unknown".into()),
        }
        one_step(&said)
    }
}

/// Whether those a message called have been dealt it: whom it called then, as
/// its `send` wrote it down, and for a send that wrote nothing whom its words
/// call today. A receipt counts, also of one that has left since.
async fn reading(storage: &Storage, (source, participant): (&str, i64), session: &str, message_id: i64, text: &str) -> Result<Reading> {
    let called = match storage.called_by_send(source, participant, session, message_id).await? {
        Some(called) => called,
        None => super::application_control::called_by_message(storage, session, text).await?,
    };
    reading_of(storage, &called, session, message_id).await
}

async fn reading_of(storage: &Storage, called: &[i64], session: &str, message_id: i64) -> Result<Reading> {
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

/// A restart is not asked to wait for a message whose reading is not known any
/// more. Asked at the request alone: a wait that began goes on.
pub(super) fn refuse_too_old(awaited: &[Awaited]) -> Result<()> {
    match awaited.iter().find(|a| a.too_old) {
        Some(old) => anyhow::bail!(
            "after_delivered: whether `{}` was read is not known any more (it was sent more than {RECEIPT_DAYS} days ago, or is no longer kept); leave it out, or send it again under a new request_id",
            old.request_id
        ),
        None => Ok(()),
    }
}

/// How the messages a restart waits for stand, added to a dry run's or a
/// scheduled restart's answer; nothing when it waits for none.
pub(super) fn add_awaited(answer: &mut Value, awaited: &[Awaited]) {
    if awaited.is_empty() {
        return;
    }
    answer["after_delivered"] = json!(awaited.iter().map(Awaited::shown).collect::<Vec<_>>());
    if awaited.iter().any(Awaited::unread) {
        let mut note = String::from(
            "The restart waits until these are read and gives up when max_wait_secs ends first. It releases no halt and no Pause and starts no session: where start_needed is true, start the session; where resume_needed is true, resume it after that. An approval waits for its answer and a meeting for its end; no resume lifts them.",
        );
        if awaited.iter().any(|a| a.state == AwaitedState::NoReader) {
            note.push_str(" A message with state no_reader is read by nobody: it called nobody, or whom it called was turned off or replaced. Send it again under a new request_id and wait for that one.");
        }
        if awaited.iter().any(|a| a.state == AwaitedState::Gone) {
            note.push_str(" A message with state message_gone is not kept any more, and whether it was read is not known.");
        }
        answer["after_delivered_note"] = json!(note);
    }
}

/// `parts` in one line a restart's step keeps whole (it cuts at 1,024
/// characters): what does not fit is counted.
fn one_step(parts: &[String]) -> String {
    let mut line = String::new();
    for (i, part) in parts.iter().enumerate() {
        if line.chars().count() + part.chars().count() > 950 {
            return format!("{line}; and {} more", parts.len() - i);
        }
        if i > 0 {
            line.push_str("; ");
        }
        line.push_str(part);
    }
    line
}
