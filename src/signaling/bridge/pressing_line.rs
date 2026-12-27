//! A pressing line is always a normal delegated message. Only its optional
//! early copy and the mark on its next deal live here, for this app run.
use super::*;
use crate::storage::{ControlActor, DirectedBy};
use anyhow::{ensure, Context};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Instant;

mod news;

#[derive(Default)]
pub(super) struct Lines {
    news: news::News,
    pub(super) accepted: Mutex<HashMap<String, Instant>>,
    by_session: std::sync::Mutex<HashMap<String, BTreeMap<i64, Line>>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Turn {
    participant: i64,
    slug: String,
    runtime: u64,
    epoch: u64,
}

#[derive(Clone)]
struct Offer {
    turn: Turn,
    sender: ControlActor,
    proof: McpTokenProof,
    frame: String,
}

enum Line {
    Offered(Offer),
    Carried { recipient: String, at: String },
    Queued(String),
}

pub(super) async fn directed(conn: &mut sqlx::SqliteConnection, session: &str, actor: &ControlActor) -> Result<()> {
    ensure!(!Storage::session_holds_controller_on(conn, session).await?, "The session holds a controller of its own.");
    ensure!(
        Storage::session_directed_by_on(conn, session).await? == DirectedBy::Controller(actor.session_id.clone()),
        "Only the Driver that directs this session may send a pressing line."
    );
    Ok(())
}

fn utc(at: &str) -> &str {
    at.strip_suffix('Z').unwrap_or(at)
}

const ENDED: &str = "The turn ended or its runtime changed.";

impl SignalingBridge {
    #[cfg(test)]
    pub(crate) async fn age_line_for_test(&self, session: &str) {
        *self.lines.accepted.lock().await.get_mut(session).unwrap() -= std::time::Duration::from_secs(61);
    }

    /// A supervisor can keep its outer handle across several children.
    /// Match the child as well as the ring deal, never a stray or boot turn.
    pub(super) async fn line_turn(&self, session: &str) -> Option<Turn> {
        let core = self.app_state.get()?.upgrade()?;
        let sessions = core.sessions.lock().await;
        let handle = sessions.get(session)?;
        let activity = &handle.activity;
        let mut live = handle.agents().filter_map(|agent| {
            let epoch = activity.busy_epoch(&agent.slug)?;
            let runtime = agent.handle.hook_runtime.load(Ordering::Acquire);
            if runtime == 0
                || agent.handle.input().is_closed()
                || !agent.handle.incarnation().is_active()
                || activity.holds_wakes()
                || handle.is_orienting(agent)
                || agent.turn_epoch.as_ref()?.load(Ordering::Acquire) != epoch
            {
                return None;
            }
            Some(Turn { participant: agent.participant_id?, slug: agent.slug.clone(), runtime, epoch })
        });
        let turn = live.next()?;
        live.next().is_none().then_some(turn)
    }

    async fn line_allowed(
        &self,
        storage: &Storage,
        session: &str,
        turn: &Turn,
        sender: Option<(&ControlActor, &McpTokenProof)>,
    ) -> Result<()> {
        let core = self.app_state.get().and_then(Weak::upgrade).context("The runtime is unavailable.")?;
        let behind = self.message_waits_behind(storage, session).await?;
        ensure!(behind.on.is_empty(), "The message waits behind {}.", behind.on.join(", "));
        ensure!(!core.meetings.hold_view(session).await?.active, "A meeting holds the session.");
        ensure!(!core.has_staged_input(session).await, "The user's staged response goes first.");
        if let Some((actor, _)) = sender {
            ensure!(self.session_activity.lock().await.get(&actor.session_id).and_then(Weak::upgrade)
                .is_some_and(|a| !a.holds_wakes()), "The Driver is stopped.");
        }
        let mut conn = storage.pool().acquire().await?;
        if let Some((actor, _)) = sender {
            directed(&mut conn, session, actor).await?;
            ensure!(Storage::controller_actor_on(&mut conn, &actor.session_id, &actor.slug).await? == *actor,
                "The Driver's grant changed.");
        } else {
            // Watch news is for this controller itself, never for a worker.
            ensure!(Storage::controller_actor_on(&mut conn, session, &turn.slug).await?.participant_id == turn.participant,
                "The watcher changed.");
        }
        let (holder, staged, unread): (Option<i64>, bool, bool) = sqlx::query_as(
            "SELECT current_turn_participant_id, COALESCE(staged_message, '') <> '', \
              EXISTS(SELECT 1 FROM messages m WHERE m.session_id = s.id AND m.id > c.last_read_message_id \
              AND (m.origin = 'user' OR EXISTS (SELECT 1 FROM session_user_words u WHERE u.session_id = s.id AND u.message_id = m.id))) \
             FROM sessions s JOIN participant_cursors c ON c.participant_id = ? \
             WHERE s.id = ? AND s.closed_at IS NULL AND s.archived = 0",
        ).bind(turn.participant).bind(session).fetch_one(&mut *conn).await?;
        drop(conn);
        ensure!(!staged && !unread, "The user's input goes first.");
        ensure!(holder == Some(turn.participant) && self.line_turn(session).await.as_ref() == Some(turn), "{ENDED}");
        if let Some((actor, proof)) = sender {
            ensure!(self.token_proof_is_current(&actor.session_id, &actor.slug, proof), "The Driver's runtime changed.");
        }
        Ok(())
    }

    pub(super) async fn offer_line(
        &self,
        storage: &Storage,
        claim: &control_claim::ControlClaim,
        turn: Option<Turn>,
        id: i64,
        called: &[i64],
        at: &str,
        body: &str,
    ) {
        let session = claim.target();
        let actor = &claim.actor;
        let offer = async {
            let turn = match turn {
                Some(t) if called.contains(&t.participant) => t,
                _ => {
                    let behind = self.message_waits_behind(storage, session).await?;
                    ensure!(behind.on.is_empty(), "The message waits behind {}.", behind.on.join(", "));
                    anyhow::bail!("No called participant has a turn in flight.")
                }
            };
            self.line_allowed(storage, session, &turn, Some((actor, &claim.proof))).await?;
            let (_, text) = body.split_once('\n').context("The message has no line.")?;
            let frame = format!("[bot-hq] Pressing line from {} of {}, sent {} UTC (message {id}). This is a delegated Driver direction, not the user's words. Your turn continues.\n> {text}",
                actor.slug, actor.session_id, utc(at));
            anyhow::Ok(Offer { turn, sender: actor.clone(), proof: claim.proof.clone(), frame })
        }.await;
        let line = match offer {
            Ok(offer) => Line::Offered(offer),
            Err(error) => Line::Queued(error.to_string()),
        };
        let slug = match &line {
            Line::Offered(o) => Some(o.turn.slug.clone()),
            _ => None,
        };
        self.lines
            .by_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session.to_owned())
            .or_default()
            .insert(id, line);
        if let Some(slug) = slug {
            self.refresh_line_hint(session, &slug);
        }
    }

    pub(super) async fn line_status(&self, session: &str, id: i64) -> Option<Value> {
        let pending = {
            let book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
            matches!(book.get(session)?.get(&id)?, Line::Offered(_))
        };
        let live = if pending { self.line_turn(session).await } else { None };
        let mut book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
        let line = book.get_mut(session)?.get_mut(&id)?;
        if matches!(line, Line::Offered(o) if live.as_ref() != Some(&o.turn)) {
            *line = Line::Queued(ENDED.into());
        }
        Some(match line {
            Line::Offered(o) => json!({"state":"offered","recipient":o.turn.slug}),
            Line::Carried { recipient, at } => json!({"state":"carried","recipient":recipient,"at":at}),
            Line::Queued(why) => json!({"state":"queued_only","why":why}),
        })
    }

    // Only a hint for Claude's cheap file check. A stale hint can cause a
    // lookup, never a delivery. It holds no text and grants no authority.
    fn refresh_line_hint(&self, session: &str, slug: &str) {
        let Some(dir) = self.data_dir() else { return };
        let Some(path) = crate::agents::handoff::line_hint(dir, session, slug) else { return };
        if !self.line_waiting(session, slug) {
            self.reached("before line hint removal");
            let _ = std::fs::remove_file(&path);
            // A new offer could have put its hint in place before removal.
            if !self.line_waiting(session, slug) { return; }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
            let _ = std::fs::File::create_new(path);
        }
    }

    pub(crate) fn line_waiting(&self, session: &str, slug: &str) -> bool {
        let book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
        self.lines.news.waiting(session, slug) || book.get(session)
            .is_some_and(|rows| rows.values().any(|line| matches!(line, Line::Offered(o) if o.turn.slug == slug)))
    }

    /// A stale process must leave a replacement's offers alone. Parallel
    /// hooks can read the same candidates, but only one takes each offer.
    pub(crate) async fn claim_lines(
        &self,
        session: &str,
        slug: &str,
        runtime: u64,
        budget: usize,
        call: crate::agents::turn_status::HookCall<'_>,
    ) -> String {
        if self.lines.news.waiting(session, slug) {
            if let Some(line) = self.claim_user_wait(session, slug, runtime, budget, call).await {
                return line;
            }
            let line = self.claim_news(session, slug, runtime, budget, call).await.unwrap_or_default();
            self.refresh_line_hint(session, slug);
            if !line.is_empty() { return line; }
        }
        let pending: Vec<_> = {
            let book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rows) = book.get(session) else { return String::new() };
            rows.iter()
                .filter_map(|(&id, line)| match line {
                    Line::Offered(o) if o.turn.slug == slug && o.turn.runtime == runtime => Some((id, o.clone())),
                    _ => None,
                })
                .collect()
        };
        if pending.is_empty() {
            self.refresh_line_hint(session, slug);
            return String::new();
        }
        let Some(storage) = self.storage_handle().await else { return String::new() };
        let Some(core) = self.app_state.get().and_then(Weak::upgrade) else { return String::new() };
        let input = {
            let sessions = core.sessions.lock().await;
            let Some(agent) = sessions.get(session).and_then(|h| h.by_slug(slug)) else { return String::new() };
            agent.handle.input().clone()
        };
        let mut checked = Vec::new();
        for (id, offer) in pending {
            if !input.matches_hook(offer.turn.epoch, call) {
                continue;
            }
            let allowed = self.line_allowed(&storage, session, &offer.turn, Some((&offer.sender, &offer.proof))).await;
            checked.push((id, allowed));
            self.reached("line checked");
        }
        // Commit the entire group together. No await or file operation under
        // the book lock. A parallel caller may have taken the lines already.
        let mut output = String::new();
        let mut book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rows) = book.get_mut(session) else { return output };
        let blocked = checked.iter().any(|(_, allowed)| allowed.is_err());
        for (id, allowed) in checked {
            let Some(row) = rows.get_mut(&id) else { continue };
            let Line::Offered(offer) = row else { continue };
            if let Err(why) = allowed {
                *row = Line::Queued(why.to_string());
                continue;
            }
            if blocked { continue; }
            let sep = if output.is_empty() { "" } else { "\n\n" };
            if output.len() + sep.len() + offer.frame.len() > budget {
                break;
            }
            output.push_str(sep);
            output.push_str(&offer.frame);
            *row = Line::Carried { recipient: slug.into(), at: crate::storage::now_utc() };
        }
        drop(book);
        self.refresh_line_hint(session, slug);
        output
    }

    pub(crate) fn end_lines(&self, session: &str, slug: Option<&str>, epoch: Option<u64>) {
        let mut book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed: Vec<_> = self.lines.news.end(session, slug, epoch).into_iter().collect();
        if let Some(rows) = book.get_mut(session) {
            for line in rows.values_mut() {
                let Line::Offered(o) = line else { continue };
                if slug.is_none_or(|s| o.turn.slug == s) && epoch.is_none_or(|n| o.turn.epoch == n) {
                    changed.push(o.turn.slug.clone());
                    *line = Line::Queued(ENDED.into());
                }
            }
        }
        drop(book);
        for slug in changed {
            self.refresh_line_hint(session, &slug);
        }
    }

    pub(crate) fn mark_carried(&self, session: &str, page: &mut crate::storage::ChannelPage) {
        let book = self.lines.by_session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lines) = book.get(session) else { return };
        for row in &mut page.rows {
            if let Some(Line::Carried { recipient, at }) = lines.get(&row.id) {
                row.content.insert_str(0, &format!("[bot-hq] This line was carried to {recipient} during its turn at {} UTC. It is the same direction, not a second one.\n", utc(at)));
            }
        }
    }
}
