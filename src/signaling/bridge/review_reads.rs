//! What each participant READ: the rows of the turns it was dealt, and how
//! each of those turns ended (#157, #154).
//!
//! A participant's cursor says a row was handed over. It moves at the deal,
//! before the model has seen a word, so it cannot say that anybody read the
//! row: the turn may be cut off, fail, or be passed. A gate queued for a
//! review needs the stronger fact, and this record holds it: a row was read
//! when a turn that received it ENDED BY ITSELF and was not a pass.
//!
//! In memory, by design (no table): after a relaunch nothing is known to be
//! read, and a gate that still waits is shown to its reviewer once more.
//! Unread is the default everywhere: a turn whose ending never arrives, a row
//! no turn is known to have received, a turn older than the record.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Context as _;

use super::action_gate::{revises_queued_gate, vetoes_queued_gate};
use super::SignalingBridge;
use crate::storage::row_begins::{GATE_CHANGED, SHOWN_AGAIN};
use crate::storage::{ExactText, MessageKind, Participant, SessionTrayEntry, Storage};

/// How many turns of one participant are kept.
const KEPT_TURNS: usize = 64;
/// How many notices are kept with the live text their diff was made against.
const KEPT_DIFFS: usize = 256;
/// After this many passes a gate is not shown again by itself.
const PASSES: u32 = 2;
/// After this many turns that were cut off or failed, neither.
const BROKEN_TURNS: u32 = 3;

/// How a dealt turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    /// By itself, and not as a pass: what it received was read. A closing
    /// `peer_ack` is one; so is a turn that called `pass_turn` and wrote more
    /// than a pass may, because there the text wins
    /// (`core::sequencer::turn_ending`).
    Completed,
    /// The participant declined the turn.
    Passed,
    /// The host stopped it: a Pause, a message, the participant's own halt.
    CutOff,
    /// It ended in an error.
    Failed,
    /// It ended at the provider's limit: the participant read nothing, and
    /// reads nothing until the limit is over.
    AtLimit,
}

struct Turn {
    epoch: u64,
    rows: Vec<i64>,
    dealt_at: String,
    ended: Option<(TurnEnd, String)>,
    /// For a turn that met the provider's limit: the newest row the channel
    /// held just before that was recorded.
    limit_after: Option<i64>,
}

/// What is known about one row and one participant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Seen {
    /// In a turn that ended at `at`, the turn numbered `epoch`.
    Read { epoch: u64, at: String },
    /// The last turn that received it ended this way.
    Unread(TurnEnd),
    /// The turn that received it has not ended.
    Open,
    /// No turn is known to have received it.
    Unknown,
}

/// How often a queued gate was shown without being read.
#[derive(Debug, Default)]
struct Tries {
    passes: u32,
    broken: u32,
    /// The body row counted last, so that one showing counts once however
    /// often the gate is looked at.
    counted: Option<i64>,
    stopped: Option<Stopped>,
    /// The body row a background pass found without a live reader.
    idle: Option<i64>,
    /// The outside message that last caused a new showing of THIS gate.
    /// Cutting that turn off leaves the provider limit standing (#281).
    last_request: i64,
    /// The first notice of the text the gate has now. What the turn of an
    /// earlier one did is not counted here.
    text_from: i64,
}

/// Since when a gate is not shown any more, and after what. `after`: the newest
/// row the channel held just before. What came later is told by its row id, not
/// by its time: two stamps can fall into one millisecond, two rows cannot share
/// an id (#277).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stopped {
    after: i64,
    passes: bool,
}

/// What follows for a gate that was shown and not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    ShowAgain,
    /// It is not shown again by itself; said once. After its passes, or after
    /// turns that were cut off or failed.
    Stop { passes: bool },
    /// That was said before.
    Stopped,
    /// The gate has a later notice: nothing follows from this one.
    Old,
}

/// One session's record.
#[derive(Default)]
pub(super) struct ReviewReads {
    turns: HashMap<i64, VecDeque<Turn>>,
    tries: HashMap<String, Tries>,
    /// A posted notice of an edit, and the hash of the live text its diff was
    /// made against. A row that is not here showed no diff that is known of.
    diffs: VecDeque<(i64, String)>,
}

impl ReviewReads {
    /// A page of `rows` reached the participant in the turn numbered `epoch`.
    /// A turn may take several pages.
    pub(super) fn dealt(&mut self, participant: i64, epoch: u64, rows: impl IntoIterator<Item = i64>, now: String) {
        let turns = self.turns.entry(participant).or_default();
        if turns.back().is_none_or(|turn| turn.epoch != epoch || turn.ended.is_some()) {
            turns.push_back(Turn { epoch, rows: Vec::new(), dealt_at: now, ended: None, limit_after: None });
            while turns.len() > KEPT_TURNS {
                turns.pop_front();
            }
        }
        if let Some(turn) = turns.back_mut() {
            turn.rows.extend(rows);
        }
    }

    /// The turn numbered `epoch` ended. A number the record does not know, or
    /// an ending that comes twice, changes nothing: a late ending of an old
    /// turn never speaks for another one.
    pub(super) fn ended(&mut self, participant: i64, epoch: u64, end: TurnEnd, now: String) {
        let turn = self.turns.get_mut(&participant).and_then(|turns| turns.iter_mut().rev().find(|t| t.epoch == epoch));
        if let Some(turn) = turn.filter(|turn| turn.ended.is_none()) {
            turn.ended = Some((end, now));
        }
    }

    /// The turn numbered `epoch` met the provider's limit after the channel's
    /// row `newest`. Like its ending, it is taken once.
    pub(super) fn limit_met_after(&mut self, participant: i64, epoch: u64, newest: i64) {
        let turn = self.turns.get_mut(&participant).and_then(|turns| turns.iter_mut().rev().find(|t| t.epoch == epoch));
        if let Some(turn) = turn.filter(|turn| matches!(turn.ended, Some((TurnEnd::AtLimit, _)))) {
            turn.limit_after.get_or_insert(newest);
        }
    }

    /// Another ring, whose turn numbers start over, or another roster: no turn
    /// before it says anything about the participants there are now.
    pub(super) fn forget_turns(&mut self) {
        self.turns.clear();
    }

    /// The notice `row` shows what an edit does to the live text `live`.
    pub(super) fn diff_shown(&mut self, row: i64, live: String) {
        self.diffs.push_back((row, live));
        while self.diffs.len() > KEPT_DIFFS {
            self.diffs.pop_front();
        }
    }

    /// The notice `from` was posted again, word for word, as `to`.
    pub(super) fn same_diff(&mut self, from: i64, to: i64) {
        if let Some(live) = self.diff_against(from).map(str::to_string) {
            self.diff_shown(to, live);
        }
    }

    /// The live text the diff in the notice `row` was made against.
    pub(super) fn diff_against(&self, row: i64) -> Option<&str> {
        self.diffs.iter().rev().find(|(of, _)| *of == row).map(|(_, live)| live.as_str())
    }

    pub(super) fn seen(&self, participant: i64, row: i64) -> Seen {
        let mut last = Seen::Unknown;
        for turn in self.turns.get(&participant).into_iter().flatten().filter(|turn| turn.rows.contains(&row)) {
            last = match &turn.ended {
                Some((TurnEnd::Completed, at)) => return Seen::Read { epoch: turn.epoch, at: at.clone() },
                Some((end, _)) => Seen::Unread(*end),
                None => Seen::Open,
            };
        }
        last
    }

    /// Whether the participant's newest ending met the provider's limit. A turn
    /// that was cut off says nothing about it; any other ending says it works
    /// again.
    pub(super) fn at_limit(&self, participant: i64) -> bool {
        self.at_limit_after(participant).is_some()
    }

    /// The channel's newest row when the participant met the limit it is at
    /// now. `0` where that is not known: every message counts as later then.
    fn at_limit_after(&self, participant: i64) -> Option<i64> {
        let turns = self.turns.get(&participant).into_iter().flatten().rev();
        let (turn, end) = turns.filter_map(|turn| Some((turn, turn.ended.as_ref()?.0))).find(|(_, end)| *end != TurnEnd::CutOff)?;
        (end == TurnEnd::AtLimit).then_some(turn.limit_after.unwrap_or(0))
    }

    fn stopped(&self, gate: &str) -> Option<&Stopped> {
        self.tries.get(gate)?.stopped.as_ref()
    }

    /// When the participant read what it opened itself at `at` (a file, a
    /// document): the end of the read turn that instant falls in.
    pub(super) fn read_turn_at(&self, participant: i64, at: &str) -> Option<String> {
        self.read_turns(participant)
            .find(|(turn, ended)| turn.dealt_at.as_str() <= at && at <= *ended)
            .map(|(_, ended)| ended.to_string())
    }

    /// Whether a turn dealt after `after` and at or before `until` was read.
    pub(super) fn read_turn_between(&self, participant: i64, after: &str, until: &str) -> bool {
        self.read_turns(participant).any(|(turn, _)| turn.dealt_at.as_str() > after && turn.dealt_at.as_str() <= until)
    }

    fn read_turns(&self, participant: i64) -> impl Iterator<Item = (&Turn, &str)> {
        self.turns.get(&participant).into_iter().flatten().filter_map(|turn| match &turn.ended {
            Some((TurnEnd::Completed, at)) => Some((turn, at.as_str())),
            _ => None,
        })
    }

    /// `gate`'s body row `row` was shown in a turn that ended as `end` and did
    /// not read it (`None`: nothing is known of that turn). `newest`: the
    /// channel's newest row at that ending, which a message must come after to
    /// have the gate shown again once it is stopped.
    pub(super) fn not_read(&mut self, gate: &str, row: i64, end: Option<TurnEnd>, newest: i64) -> Next {
        let tries = self.tries.entry(gate.to_string()).or_default();
        if tries.stopped.is_some() {
            return Next::Stopped;
        }
        if row < tries.text_from || tries.counted.is_some_and(|counted| row < counted) {
            return Next::Old;
        }
        if tries.counted != Some(row) {
            tries.counted = Some(row);
            match end {
                Some(TurnEnd::Passed) => tries.passes += 1,
                Some(TurnEnd::CutOff | TurnEnd::Failed) => tries.broken += 1,
                Some(TurnEnd::Completed | TurnEnd::AtLimit) | None => {}
            }
        }
        if tries.passes < PASSES && tries.broken < BROKEN_TURNS {
            return Next::ShowAgain;
        }
        let passes = tries.passes >= PASSES;
        tries.stopped = Some(Stopped { after: newest, passes });
        Next::Stop { passes }
    }

    /// A gate that had stopped being shown is to be shown again: its count
    /// starts over. False when it had not stopped.
    pub(super) fn start_over(&mut self, gate: &str) -> bool {
        let Some(tries) = self.tries.get_mut(gate).filter(|tries| tries.stopped.is_some()) else { return false };
        *tries = Tries { text_from: tries.text_from, last_request: tries.last_request, ..Tries::default() };
        true
    }

    /// `gate` has another text, shown to nobody yet: its first notice is `row`.
    pub(super) fn new_text(&mut self, gate: &str, row: i64) {
        let tries = self.tries.entry(gate.to_string()).or_default();
        *tries = Tries { text_from: row, last_request: tries.last_request, ..Tries::default() };
    }

    /// A background pass found `gate`'s body unread and nobody reading it.
    /// True the second time in a row, so that a turn whose ending is on its
    /// way is not taken for one that has none.
    pub(super) fn idle_twice(&mut self, gate: &str, row: i64) -> bool {
        let tries = self.tries.entry(gate.to_string()).or_default();
        if tries.stopped.is_some() {
            return false;
        }
        tries.idle.replace(row) == Some(row)
    }

    pub(super) fn not_idle(&mut self, gate: &str) {
        if let Some(tries) = self.tries.get_mut(gate) {
            tries.idle = None;
        }
    }

    #[cfg(test)]
    pub(super) fn counted_gates(&self) -> Vec<String> {
        self.tries.keys().cloned().collect()
    }

    /// Drop the counts of the gates among `counted` that are not `queued`.
    /// `counted` was taken before `queued` was read, so a count that began
    /// after that reading stays.
    fn drop_settled(&mut self, counted: &HashSet<String>, queued: &HashSet<String>) {
        self.tries.retain(|gate, _| queued.contains(gate) || !counted.contains(gate));
    }
}

/// Why a gate that was shown is shown again, for its reviewer.
fn shown_again_because(gate: &str, end: Option<TurnEnd>) -> String {
    let because = match end {
        Some(TurnEnd::Passed) => {
            return format!(
                "{SHOWN_AGAIN} {gate} is still queued, because a pass is not a read. One line that says you \
                 read it is enough; after another pass it is not shown a third time."
            )
        }
        Some(TurnEnd::CutOff) => "the turn that received it was cut off",
        Some(TurnEnd::Failed) => "the turn that received it failed",
        Some(TurnEnd::AtLimit) => "the turn that received it met the provider's limit",
        Some(TurnEnd::Completed) | None => "bot-hq has no record that it was read",
    };
    format!("{SHOWN_AGAIN} {gate} is still queued, because {because}.")
}

/// Why bot-hq shows a gate no more.
fn unread_because(reviewer: &str, passes: bool) -> String {
    if passes {
        format!("{reviewer} passed twice on it")
    } else {
        "three turns that received it were cut off or failed".to_string()
    }
}

/// How the asker has a gate shown again that is shown no more.
fn asked_again_by(kind: &str) -> &'static str {
    if kind == crate::storage::QuestionKind::Close.as_str() {
        "call close_session again"
    } else {
        "issue the identical command again"
    }
}

/// The most of a command the card about an unread gate shows.
const CARD_COMMAND_BYTES: usize = 160;

/// The card about a gate that is shown no more: its question and its two
/// answers. The row stands under the asker, who did not write it, so its first
/// words say who did. It shows one line of the command, masked, and nothing of
/// a body. The FIRST answer has bot-hq show the gate again; the second is the
/// asker's to carry out. Neither approves anything.
fn unread_card(gate: &SessionTrayEntry, reviewer: &str, passes: bool) -> (String, Vec<String>) {
    let asker = &gate.agent;
    let what = match gate.command_text.as_deref().filter(|_| gate.kind != crate::storage::QuestionKind::Close.as_str()) {
        Some(command) => {
            // Masked before the cut: a value the cut goes through would not be
            // known as one.
            let command = crate::policy::secret_scan::redact(command.trim());
            let line = command.split(['\n', '\r']).next().unwrap_or_default();
            let shown = &line[..crate::text::floor_char_boundary(line, CARD_COMMAND_BYTES)];
            let more = if shown.len() < command.len() { " …" } else { "" };
            format!("{asker} asked to run: {shown}{more}")
        }
        None => format!("{asker} asked to close the session."),
    };
    let question = format!(
        "Written by bot-hq in the name of {asker}: gate {} was not read by its reviewer: {}. It stays queued and \
         nothing runs. Your answer here approves nothing.\n\n{what}",
        gate.choice_id,
        unread_because(reviewer, passes),
    );
    (question, vec![format!("Show it to {reviewer} again"), format!("Drop it ({asker} withdraws it)")])
}

/// The channel's newest row. Where it cannot be read, `0`: a message from
/// before then shows a gate once more, and none from after is missed.
pub(super) async fn newest_row(storage: &Storage, session_id: &str) -> i64 {
    storage.latest_message_id(session_id).await.unwrap_or_else(|error| {
        tracing::warn!(session_id, %error, "the channel's newest row could not be read; every message counts as later");
        0
    })
}

impl SignalingBridge {
    pub(super) fn review_reads_of<R>(&self, session_id: &str, of: impl FnOnce(&mut ReviewReads) -> R) -> R {
        let mut sessions = self.review_reads.lock().unwrap_or_else(|p| p.into_inner());
        of(sessions.entry(session_id.to_string()).or_default())
    }

    /// The ring handed `rows` to a participant in the turn numbered `epoch`.
    pub(crate) fn note_rows_dealt(&self, session_id: &str, participant_id: i64, epoch: u64, rows: impl IntoIterator<Item = i64>) {
        self.review_reads_of(session_id, |reads| reads.dealt(participant_id, epoch, rows, crate::storage::now_utc()));
    }

    /// The notice `row` was posted with a diff against the live text `live`.
    /// Called before a gate points at the row, so before it can be judged.
    pub(super) fn note_diff_shown(&self, session_id: &str, row: i64, live: Option<&str>) {
        if let Some(live) = live {
            self.review_reads_of(session_id, |reads| reads.diff_shown(row, live.to_string()));
        }
    }

    /// Whether the notice a gate points at shows its edit against another live
    /// text than `now`: from the record, or, after a relaunch, from the notice's
    /// envelope. A notice that names none does not; an error is no answer.
    pub(super) async fn last_diff_was_against_another(&self, session_id: &str, gate: Option<&SessionTrayEntry>, now: &str) -> anyhow::Result<bool> {
        let Some(row) = gate.and_then(|gate| gate.body_row_id) else { return Ok(false) };
        if let Some(live) = self.review_reads_of(session_id, |reads| reads.diff_against(row).map(str::to_string)) {
            return Ok(live != now);
        }
        let storage = self.storage.lock().await.clone().context("no storage wired")?;
        let (_, envelope) = storage.row_with_envelope(session_id, row).await?.context("the notice is gone")?;
        Ok(envelope.is_some_and(|e| e.diff_against().is_some_and(|live| live != now)))
    }

    /// When the participant read message `row`: the end of the turn that
    /// received it, or, for a row it wrote itself (a file it opened), of the
    /// turn it wrote it in. `None` while it has not.
    pub(super) async fn read_at(&self, storage: &Storage, session_id: &str, participant_id: i64, row: i64) -> anyhow::Result<Option<String>> {
        if let Seen::Read { at, .. } = self.review_reads_of(session_id, |reads| reads.seen(participant_id, row)) {
            return Ok(Some(at));
        }
        let Some(wrote) = storage.own_row_time(participant_id, row).await? else { return Ok(None) };
        Ok(self.review_reads_of(session_id, |reads| reads.read_turn_at(participant_id, &wrote)))
    }

    /// `row`'s body was dealt to its reviewer in a turn that ended as `end`
    /// (`None`: nothing is known of it) and did not read it. Shown again, or,
    /// at the bound, said once that it is not. Neither while the reviewer is at
    /// its provider's limit: the next turn it ends without one looks again.
    /// `newest` is the channel's newest row at the ending, or, where no turn
    /// ended, now: a message after it asks for a showing.
    pub(super) async fn shown_and_not_read(
        &self,
        storage: &Storage,
        row: &SessionTrayEntry,
        reviewer: &Participant,
        end: Option<TurnEnd>,
        newest: i64,
        summon: bool,
    ) {
        let Some(body_row) = row.body_row_id else { return };
        let (session_id, gate) = (row.session_id.as_str(), &row.choice_id);
        if self.review_reads_of(session_id, |reads| reads.at_limit(reviewer.id)) {
            return;
        }
        match self.review_reads_of(session_id, |reads| reads.not_read(gate, body_row, end, newest)) {
            Next::ShowAgain => {
                self.show_again(storage, session_id, gate, body_row, &shown_again_because(gate, end), reviewer.id, summon, None).await;
            }
            Next::Stopped | Next::Old => {}
            Next::Stop { passes } => {
                let why = unread_because(&reviewer.slug, passes);
                let again = asked_again_by(&row.kind);
                let said = format!(
                    "{GATE_CHANGED} {gate} stays queued and is not shown again by itself: {why}. {}: to have it shown \
                     again, {again}; to drop it, withdraw_question(\"{gate}\").",
                    row.agent
                );
                let _ = crate::core::post_system_notice(storage, Some(self), session_id, MessageKind::SystemNotice, said, None).await;
                self.park_unread_card(storage, row, &reviewer.slug, passes).await;
            }
        }
    }

    /// Ask the user what becomes of a gate that is shown no more. An ordinary
    /// question of its asker's: a controller's watch hears it as any other, and
    /// no answer to it can approve the gate. One card for one showing; a card
    /// that was withdrawn is not parked twice, and one a Pause refused is
    /// parked by the background pass.
    async fn park_unread_card(&self, storage: &Storage, gate: &SessionTrayEntry, reviewer: &str, passes: bool) {
        let Some(body_row) = gate.body_row_id else { return };
        let _one = self.showing_again.lock().await;
        let id = crate::storage::unread_card_id(&gate.choice_id, body_row);
        if !matches!(storage.get_tray_entry(&id).await, Ok(None)) {
            return;
        }
        let (question, options) = unread_card(gate, reviewer, passes);
        if let Err(error) = self.park_question_as(id, &gate.session_id, &gate.agent, question, options).await {
            tracing::info!(gate = %gate.choice_id, %error, "the card about an unread gate was not parked now");
        }
    }

    /// The queued gates of a session that bot-hq shows nobody any more.
    pub(crate) fn unread_gates(&self, session_id: &str) -> Vec<String> {
        let mut gates: Vec<String> = self.review_reads_of(session_id, |reads| {
            reads.tries.iter().filter(|(_, tries)| tries.stopped.is_some()).map(|(gate, _)| gate.clone()).collect()
        });
        gates.sort();
        gates
    }

    /// Whether a gate that waits is shown again now, because somebody asked for
    /// it: the user's or a controller's answer to its card, or a message of
    /// either into the session since it stopped, or since its reviewer met the
    /// provider's limit. Keep the triggering message id across the write:
    /// a later message can arrive while the notice is being posted.
    async fn asked_to_show_again(&self, storage: &Storage, row: &SessionTrayEntry, reviewer: &Participant) -> Option<(String, Option<i64>)> {
        let (session, gate) = (row.session_id.as_str(), &row.choice_id);
        let (stopped, limited) = self.review_reads_of(session, |reads| {
            (reads.stopped(gate).cloned(), reads.at_limit_after(reviewer.id))
        });
        let mut lead = None;
        let mut outside = None;
        if let Some(stopped) = &stopped {
            let card = storage.get_tray_entry(&crate::storage::unread_card_id(gate, row.body_row_id?)).await.ok()?;
            let Some(card) = card else {
                self.park_unread_card(storage, row, &reviewer.slug, stopped.passes).await;
                return None;
            };
            let options: Vec<String> = card.options_json.as_deref().and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
            match card.picked_option.as_deref().filter(|_| card.status == "answered") {
                Some(picked) if options.first().is_some_and(|show| show == picked) => {
                    lead = Some("an answer to its card asked for it");
                }
                // The asker withdraws it.
                Some(picked) if options.get(1).is_some_and(|drop| drop == picked) => return None,
                _ => {}
            }
        }
        if lead.is_none() {
            // Whichever is later: at the limit, a message sent before the last
            // turn met it changes nothing.
            let after = stopped.map(|s| s.after).max(limited)?;
            let newest = storage.newest_message_from_outside(session).await.ok()??;
            if newest <= after || self.review_reads_of(session, |r| r.tries.get(gate).is_some_and(|t| newest <= t.last_request)) {
                return None;
            }
            outside = Some(newest);
            lead = Some("a message reached this session");
        }
        // Nobody asked: the stop stands, and with it what names the gate.
        let why = lead?;
        if outside.is_none() {
            self.review_reads_of(session, |reads| reads.start_over(gate));
        }
        Some((format!("{SHOWN_AGAIN} {gate} is still queued, and {why}. One line that says you read it is enough; a pass is not a read."), outside))
    }

    /// Withdraw the cards about gates that were shown again since, or that
    /// wait for no read any more.
    async fn withdraw_settled_unread_cards(&self, storage: &Storage) {
        match storage.settled_unread_cards().await {
            Ok(cards) => {
                for card in cards {
                    self.withdraw_for_host(&card, "the gate was shown again or no longer awaits review").await;
                }
            }
            Err(error) => tracing::warn!(%error, "the cards about unread gates could not be read"),
        }
    }

    /// `agent` issued a queued gate's command again, unchanged. When bot-hq had
    /// stopped showing it, it is shown again and its count starts over.
    pub(super) async fn show_again_on_request(
        &self,
        storage: &Storage,
        session_id: &str,
        row: &SessionTrayEntry,
        agent: &str,
        reviewer_id: i64,
    ) {
        let Some(body_row) = row.body_row_id else { return };
        let gate = &row.choice_id;
        if !self.review_reads_of(session_id, |reads| reads.start_over(gate)) {
            return;
        }
        let lead = format!(
            "{SHOWN_AGAIN} {gate} is still queued, and {agent} issued it again. One line that says you read \
             it is enough; a pass is not a read."
        );
        self.show_again(storage, session_id, gate, body_row, &lead, reviewer_id, true, None).await;
    }

    /// The session's close was asked for again while its recap is queued.
    pub(crate) async fn close_requested_again(&self, session_id: &str, agent: &str) {
        let Some(storage) = self.storage.lock().await.clone() else { return };
        let Ok(queued) = storage.queued_gates_for_session(session_id).await else { return };
        let Some(row) = queued.iter().find(|row| row.kind == crate::storage::QuestionKind::Close.as_str()) else { return };
        if let Ok(Some(reviewer)) = self.reader_of(&storage, row).await {
            self.show_again_on_request(&storage, session_id, row, agent, reviewer.id).await;
        }
    }

    /// Post a queued gate's stored notice once more, its blocks under a new
    /// code, and point the gate at it. The text is the one its hash was taken
    /// of, whatever the file holds now.
    #[allow(clippy::too_many_arguments)]
    async fn show_again(
        &self,
        storage: &Storage,
        session_id: &str,
        gate: &str,
        body_row: i64,
        lead: &str,
        reviewer_id: i64,
        summon: bool,
        outside: Option<i64>,
    ) {
        let _one = self.showing_again.lock().await;
        if let Some(id) = outside {
            if self.review_reads_of(session_id, |r| r.tries.get(gate).is_some_and(|t| id <= t.last_request)) {
                return;
            }
        }
        let waits = matches!(storage.get_tray_entry(gate).await, Ok(Some(row))
            if row.status == crate::storage::TRAY_STATUS_QUEUED && row.run_started_at.is_none() && row.body_row_id == Some(body_row));
        if !waits {
            return;
        }
        let (body, envelope) = match storage.row_with_envelope(session_id, body_row).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(%gate, error = %e, "a queued gate's notice could not be read to show it again");
                return;
            }
        };
        // Without the line an earlier showing began with.
        let body = match body.strip_prefix(SHOWN_AGAIN).and_then(|rest| rest.split_once("\n\n")) {
            Some((_, notice)) => notice,
            None => &body,
        };
        let (body, envelope) = ExactText::again(body, envelope.as_ref());
        let mut notice = format!("{lead}\n\n{body}");
        if !crate::storage::body_delivered_whole(envelope.as_ref(), &notice) {
            // The notice fits alone, or it would not have been queued.
            notice = body;
        }
        let Some(posted) =
            crate::core::post_system_notice(storage, Some(self), session_id, MessageKind::SystemNotice, notice, envelope).await
        else {
            return;
        };
        self.review_reads_of(session_id, |reads| reads.same_diff(body_row, posted.message_id()));
        match storage.move_queued_body_row(gate, body_row, posted.message_id()).await {
            Ok(true) => if let Some(id) = outside {
                self.review_reads_of(session_id, |reads| {
                    reads.start_over(gate);
                    reads.tries.entry(gate.into()).or_default().last_request = id;
                });
            },
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(%gate, error = %e, "could not point a queued gate at its body shown again");
                return;
            }
        }
        if summon {
            self.summon_participant(session_id, reviewer_id).await;
        }
    }

    /// Drop the counts of gates that wait no longer. A gate waits while it is
    /// queued, also while its text is replaced and it points at no notice.
    async fn drop_settled_counts(&self, storage: &Storage) {
        let counted: HashSet<String> = {
            let sessions = self.review_reads.lock().unwrap_or_else(|p| p.into_inner());
            sessions.values().flat_map(|reads| reads.tries.keys().cloned()).collect()
        };
        let queued = match storage.queued_gate_ids().await {
            Ok(queued) => queued.into_iter().collect(),
            Err(error) => {
                tracing::warn!(%error, "the queued gates could not be read; every count stays");
                return;
            }
        };
        self.reached("gates read");
        for reads in self.review_reads.lock().unwrap_or_else(|p| p.into_inner()).values_mut() {
            reads.drop_settled(&counted, &queued);
        }
    }

    /// The background pass: a gate whose body was dealt and not read, and whose
    /// reviewer holds no turn. That is a turn whose ending never came (its
    /// process died, the ring released it) and nobody else would notice. It also
    /// shows a gate again that somebody asked for, and clears cards that are
    /// answered by events.
    pub(super) async fn show_idle_reviews_again(&self) {
        let Some(storage) = self.storage.lock().await.clone() else { return };
        self.withdraw_settled_unread_cards(&storage).await;
        self.drop_settled_counts(&storage).await;
        let waiting = match storage.gates_waiting_for_a_read().await {
            Ok(waiting) => waiting,
            Err(error) => {
                tracing::warn!(%error, "the gates that wait for a read could not be read");
                return;
            }
        };
        for row in waiting {
            let session = row.session_id.as_str();
            // No ring: nobody can be dealt a turn, and the ring's start looks
            // at the gate itself (`rearm_queued_outward_for`).
            if !self.session_sequencer.lock().await.contains_key(session) {
                continue;
            }
            // Read before anything is judged: a message that comes while this
            // gate is judged is later than what the judgement rests on.
            let newest = newest_row(&storage, session).await;
            self.judge_idle_review(&storage, &row, newest).await;
        }
    }

    /// [`Self::show_idle_reviews_again`] for one gate. `newest`: the channel's
    /// newest row when its judgement began.
    pub(super) async fn judge_idle_review(&self, storage: &Storage, row: &SessionTrayEntry, newest: i64) {
        let session = row.session_id.as_str();
        let Ok(Some(reviewer)) = self.reader_of(storage, row).await else { return };
        let Some(body_row) = row.body_row_id else { return };
        let activity = self.session_activity.lock().await.get(session).and_then(std::sync::Weak::upgrade);
        let resting = activity.is_none_or(|a| !a.holds_wakes() && !a.busy_slugs().contains(&reviewer.slug));
        let dealt = storage.cursor_for(reviewer.id).await.is_ok_and(|cursor| body_row <= cursor);
        let seen = self.review_reads_of(session, |reads| reads.seen(reviewer.id, body_row));
        if dealt && !matches!(seen, Seen::Read { .. } | Seen::Open) {
            if let Some((lead, outside)) = self.asked_to_show_again(storage, row, &reviewer).await {
                self.show_again(storage, session, &row.choice_id, body_row, &lead, reviewer.id, true, outside).await;
                return;
            }
        }
        if !resting || !dealt || matches!(seen, Seen::Read { .. }) {
            self.review_reads_of(session, |reads| reads.not_idle(&row.choice_id));
            return;
        }
        if !self.review_reads_of(session, |reads| reads.idle_twice(&row.choice_id, body_row)) {
            return;
        }
        let Ok(findings) = storage.findings_for_session(session).await else { return };
        if let Some(veto) = findings.iter().find(|f| vetoes_queued_gate(f, row)) {
            self.withdraw_vetoed_row(storage, session, row, veto).await;
            return;
        }
        if findings.iter().any(|f| revises_queued_gate(f, row)) {
            return;
        }
        let end = match seen {
            Seen::Unread(end) => Some(end),
            Seen::Open => Some(TurnEnd::CutOff),
            Seen::Unknown | Seen::Read { .. } => None,
        };
        self.shown_and_not_read(storage, row, &reviewer, end, newest, true).await;
    }
}

/// For the tests of what follows a read: the reviewer's cursor stands where a
/// test put it, and these say what the turn did that moved it there.
#[cfg(test)]
impl SignalingBridge {
    /// The participant read everything up to its cursor, in a turn dealt when
    /// its last delivery was recorded. Returns that turn's number.
    pub(crate) async fn note_read_to_cursor(&self, session_id: &str, participant_id: i64) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 32);
        let epoch = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let storage = self.storage.lock().await.clone().expect("a storage");
        let cursor = storage.cursor_for(participant_id).await.unwrap();
        let rows: Vec<i64> = sqlx::query_scalar("SELECT id FROM messages WHERE session_id = ? AND id <= ?")
            .bind(session_id)
            .bind(cursor)
            .fetch_all(storage.pool())
            .await
            .unwrap();
        let dealt_at = storage.deal_instants(participant_id, 1).await.unwrap().pop().unwrap_or_default();
        self.review_reads_of(session_id, |reads| {
            reads.dealt(participant_id, epoch, rows, dealt_at);
            reads.ended(participant_id, epoch, TurnEnd::Completed, crate::storage::now_utc());
        });
        epoch
    }

    /// When the participant's newest turn ended: no later than the stop or the
    /// limit that ending led to.
    pub(crate) fn last_ending(&self, session_id: &str, participant: i64) -> String {
        self.review_reads_of(session_id, |reads| {
            let mut turns = reads.turns.get(&participant).into_iter().flatten().rev();
            turns.find_map(|turn| Some(turn.ended.as_ref()?.1.clone())).expect("an ended turn")
        })
    }

    /// The row a message must come after to have this gate shown again, and the
    /// newest one there is: for the message of an assertion that fails.
    pub(crate) async fn weighed_for_a_showing(&self, session_id: &str, gate: &str, reviewer: i64) -> String {
        let storage = self.storage.lock().await.clone().expect("a storage");
        let (stopped, limited) = self.review_reads_of(session_id, |reads| {
            (reads.stopped(gate).cloned(), reads.at_limit_after(reviewer))
        });
        let newest = storage.newest_message_from_outside(session_id).await;
        format!("stopped {stopped:?}, limited {limited:?}, newest {newest:?}")
    }

    pub(crate) fn row_is_in_an_open_turn(&self, session_id: &str, participant_id: i64, row: i64) -> bool {
        self.review_reads_of(session_id, |reads| reads.seen(participant_id, row)) == Seen::Open
    }

    /// The participant's turn that read everything up to its cursor ends now,
    /// and the queued gates are settled.
    pub(crate) async fn settle_after_a_read(&self, session_id: &str, participant_id: i64) {
        let epoch = self.note_read_to_cursor(session_id, participant_id).await;
        self.reviewer_turn_ended(session_id, participant_id, epoch, TurnEnd::Completed, false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: u32) -> String {
        format!("2026-01-01T00:00:{second:02}.000000Z")
    }

    #[test]
    fn a_row_is_read_only_by_a_turn_that_ended_by_itself_and_was_no_pass() {
        let mut reads = ReviewReads::default();
        assert_eq!(reads.seen(1, 10), Seen::Unknown);
        for (epoch, end) in [(1, TurnEnd::Passed), (2, TurnEnd::CutOff), (3, TurnEnd::Failed)] {
            let row = 10 + epoch as i64;
            reads.dealt(1, epoch, [row], at(0));
            assert_eq!(reads.seen(1, row), Seen::Open, "unread until an ending says otherwise");
            reads.ended(1, epoch, end, at(1));
            assert_eq!(reads.seen(1, row), Seen::Unread(end));
        }
        // Two pages of one turn are one turn.
        reads.dealt(1, 4, [20], at(2));
        reads.dealt(1, 4, [21], at(3));
        reads.ended(1, 4, TurnEnd::Completed, at(4));
        for row in [20, 21] {
            assert_eq!(reads.seen(1, row), Seen::Read { epoch: 4, at: at(4) });
        }
        assert_eq!(reads.seen(2, 20), Seen::Unknown, "another participant's turn says nothing");
        reads.forget_turns();
        assert_eq!(reads.seen(1, 20), Seen::Unknown);
    }

    #[test]
    fn a_notice_keeps_the_live_text_its_diff_was_made_against() {
        let mut reads = ReviewReads::default();
        reads.diff_shown(10, "a".into());
        reads.same_diff(10, 12);
        reads.same_diff(11, 13);
        let known = |reads: &ReviewReads| [10, 11, 12, 13].map(|row| reads.diff_against(row).map(str::to_string));
        let a = || Some("a".to_string());
        assert_eq!(known(&reads), [a(), None, a(), None], "a row without a diff passes none on");
        reads.forget_turns();
        assert_eq!(known(&reads), [a(), None, a(), None], "another ring changes no posted row");
        for row in 0..KEPT_DIFFS as i64 {
            reads.diff_shown(100 + row, "b".into());
        }
        assert_eq!((known(&reads), reads.diffs.len()), ([None, None, None, None], KEPT_DIFFS));
    }

    #[test]
    fn a_late_ending_speaks_for_its_own_turn_only() {
        let mut reads = ReviewReads::default();
        reads.dealt(1, 1, [10], at(0));
        reads.dealt(1, 2, [11], at(1));
        reads.ended(1, 1, TurnEnd::Completed, at(2));
        assert_eq!(reads.seen(1, 11), Seen::Open);
        reads.ended(1, 7, TurnEnd::Completed, at(2));
        assert_eq!(reads.seen(1, 11), Seen::Open, "a number the record does not know");
        reads.ended(1, 2, TurnEnd::CutOff, at(3));
        reads.ended(1, 2, TurnEnd::Completed, at(4));
        assert_eq!(reads.seen(1, 11), Seen::Unread(TurnEnd::CutOff), "the first ending stands");
    }

    #[test]
    fn a_turn_counts_for_an_instant_only_when_it_was_read() {
        let mut reads = ReviewReads::default();
        reads.dealt(1, 1, [10], at(10));
        reads.ended(1, 1, TurnEnd::Passed, at(20));
        reads.dealt(1, 2, [11], at(30));
        assert!(!reads.read_turn_between(1, "", &at(59)));
        assert_eq!(reads.read_turn_at(1, &at(35)), None);
        reads.ended(1, 2, TurnEnd::Completed, at(40));
        assert_eq!(reads.read_turn_at(1, &at(35)), Some(at(40)));
        assert_eq!(reads.read_turn_at(1, &at(15)), None, "a passed turn");
        assert_eq!(reads.read_turn_at(1, &at(41)), None);
        assert!(reads.read_turn_between(1, &at(20), &at(30)));
        assert!(!reads.read_turn_between(1, &at(30), &at(59)), "after the deal, strictly");
    }

    #[test]
    fn the_record_keeps_the_last_turns_only() {
        let mut reads = ReviewReads::default();
        for epoch in 1..=KEPT_TURNS as u64 + 1 {
            reads.dealt(1, epoch, [epoch as i64], at(0));
            reads.ended(1, epoch, TurnEnd::Completed, at(1));
        }
        assert_eq!(reads.seen(1, 1), Seen::Unknown);
        assert!(matches!(reads.seen(1, 2), Seen::Read { .. }));
    }

    #[test]
    fn two_passes_or_three_broken_turns_end_the_showing() {
        let mut reads = ReviewReads::default();
        assert_eq!(reads.not_read("g", 1, Some(TurnEnd::Passed), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("g", 1, Some(TurnEnd::Passed), 9), Next::ShowAgain, "one showing counts once");
        assert_eq!(reads.not_read("g", 2, Some(TurnEnd::Passed), 9), Next::Stop { passes: true });
        assert_eq!(reads.not_read("g", 2, Some(TurnEnd::Passed), 9), Next::Stopped);
        assert!(!reads.idle_twice("g", 2) && !reads.idle_twice("g", 2), "a stopped gate is left alone");
        assert!(reads.start_over("g") && !reads.start_over("g"));

        assert_eq!(reads.not_read("h", 1, Some(TurnEnd::CutOff), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("h", 2, Some(TurnEnd::Passed), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("h", 3, None, 9), Next::ShowAgain, "nothing known of the turn counts as neither");
        assert_eq!(reads.not_read("h", 4, Some(TurnEnd::Failed), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("h", 5, Some(TurnEnd::CutOff), 9), Next::Stop { passes: false });
        reads.drop_settled(&HashSet::from(["h".to_string()]), &HashSet::new());
        assert!(!reads.start_over("h"));

        // A notice the gate has left behind says nothing, in whatever order.
        assert_eq!(reads.not_read("n", 5, Some(TurnEnd::Passed), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("n", 4, Some(TurnEnd::Passed), 9), Next::Old);
        reads.new_text("n", 7);
        assert_eq!(reads.not_read("n", 5, Some(TurnEnd::Passed), 9), Next::Old);
        assert_eq!(reads.not_read("n", 7, Some(TurnEnd::Passed), 9), Next::ShowAgain);
        assert_eq!(reads.not_read("n", 8, Some(TurnEnd::Passed), 9), Next::Stop { passes: true });
        assert!(reads.start_over("n"));
        assert_eq!(reads.not_read("n", 5, Some(TurnEnd::Passed), 9), Next::Old);

        for row in 1..=9 {
            assert_eq!(reads.not_read("l", row, Some(TurnEnd::AtLimit), 9), Next::ShowAgain, "a provider's limit is no try");
        }
    }

    #[test]
    fn a_participant_is_at_its_limit_until_a_turn_ends_without_one() {
        let mut reads = ReviewReads::default();
        assert!(!reads.at_limit(1));
        reads.dealt(1, 1, [10], at(0));
        reads.ended(1, 1, TurnEnd::AtLimit, at(1));
        assert!(reads.at_limit(1) && !reads.at_limit(2));
        assert_eq!(reads.at_limit_after(1), Some(0), "not known: every message is later");
        reads.limit_met_after(1, 1, 40);
        reads.limit_met_after(1, 1, 50);
        assert_eq!(reads.at_limit_after(1), Some(40), "taken once");
        reads.dealt(1, 2, [11], at(2));
        assert!(reads.at_limit(1), "a turn under way proves nothing yet");
        reads.ended(1, 2, TurnEnd::CutOff, at(3));
        reads.limit_met_after(1, 2, 60);
        assert!(reads.at_limit(1), "nor does one that was cut off");
        assert_eq!(reads.at_limit_after(1), Some(40), "and it moves nothing");
        reads.dealt(1, 3, [12], at(4));
        reads.ended(1, 3, TurnEnd::Passed, at(5));
        assert!(!reads.at_limit(1));
    }

    #[test]
    fn only_the_second_idle_sight_in_a_row_counts() {
        let mut reads = ReviewReads::default();
        assert!(!reads.idle_twice("g", 1));
        reads.not_idle("g");
        assert!(!reads.idle_twice("g", 1));
        assert!(!reads.idle_twice("g", 2), "another body row starts over");
        assert!(reads.idle_twice("g", 2));
    }

    /// The card's line of the command, as the card's own function writes it:
    /// the tray masks what it stores as well, so a parked card alone would not
    /// show that this masks, nor that it masks before it cuts.
    #[tokio::test]
    async fn the_card_about_an_unread_gate_masks_an_assigned_secret() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED, CANARY_VALUE};
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        let before_value = CANARY_ASSIGNMENT.len() - CANARY_VALUE.len();
        let padded = "x".repeat(CARD_COMMAND_BYTES - "printf  ".len() - before_value - 4);
        for (gate, command) in [("whole", format!("printf {CANARY_ASSIGNMENT} done")), ("cut", format!("printf {padded} {CANARY_ASSIGNMENT}"))] {
            storage.insert_queued_gate("s1", gate, "hands", "Run gated command?", &command).await.unwrap();
            let row = storage.get_tray_entry(gate).await.unwrap().unwrap();
            assert_eq!(row.command_text.as_deref(), Some(command.as_str()), "the row keeps the command as written");
            let (question, _) = unread_card(&row, "eyes", true);
            assert!(!question.contains(&CANARY_VALUE[..4]), "{question}");
            match gate {
                "whole" => assert!(question.ends_with(&format!("hands asked to run: printf {CANARY_REDACTED} done")), "{question}"),
                _ => assert!(question.ends_with("CANARY_DB_PASSWORD=[red …"), "cut inside the mask: {question}"),
            }
        }
    }
}
