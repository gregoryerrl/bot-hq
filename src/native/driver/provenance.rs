//! Whose words a turn of the Driver's thread took: told from what Codex
//! itself reports. Authority is never taken from what a message says.
//!
//! **Every message a turn takes is reported with the id it was given.**
//! Codex reports each message a turn of the thread takes as a `userMessage`
//! item, with the id its sender gave it (`clientId`). bot-hq gives every
//! message it hands over (the user's typed words, and bot-hq's own
//! messages) an id that begins with [`OWN_MESSAGE_ID`] (`keep.rs`). A
//! message with no such id was not handed over by bot-hq: in Codex 0.170 it
//! is a hand-over of the voice's, which Codex starts a turn with, or adds to
//! the running one, by itself (`<realtime_delegation>`); nothing in bot-hq
//! can keep Codex from doing so. (Codex also writes the voice's transcript
//! into the thread's history now and then, as a `<realtime_delegation>`
//! with an empty input, into the running turn when there is one, without
//! reporting it: only the Driver's instructions speak of those.)
//!
//! **A hand-over is judged when the voice makes it.** Codex reports each
//! hand-over of the voice's as it routes it (`thread/realtime/itemAdded`,
//! an item of the type `handoff_request`), in order with the transcript it
//! reports of the call. The message that carries it into a turn can come
//! much later: one added to a running turn is taken only when that turn
//! next samples, after what the Driver was saying meanwhile. So the
//! hand-over is judged at its `handoff_request`, and the judgement goes to
//! the message that carries the same input as Codex renders it (escaped,
//! cut at 4 KiB, and Codex's transcript in place of an input there was
//! none of: [`routed_input`], [`same_input`]). That is the one use of a
//! message's words here: to find its report. A message whose hand-over is
//! not judged yet leaves its turn changing nothing until it is.
//!
//! **A hand-over is the user's only when the user was heard.** The voice
//! hands over what it takes to be the user's words; it can hand over its
//! own words, or what the Driver said. Whether the user said anything is
//! known only from the transcript of the user's side that Codex reports
//! (`thread/realtime/transcript/delta` and `/done`, role `user`): that role
//! is the transport's word for it, and is taken as it is. A hand-over is
//! heard when the user's own speech was reported since the previous
//! hand-over (as Codex's own transcript of a hand-over runs), or when it
//! follows a heard hand-over before the Driver has finished a message
//! since (one request the voice hands over in parts). The end of any turn
//! of the thread ends both: what the user said before it was the turn's
//! to answer (the final part of words already handed over, which can come
//! late, included). Speech the user is still giving goes on counting.
//!
//! **A turn that took a hand-over nobody heard changes nothing.** The host
//! reads every notification here, in the order Codex sent it and before
//! any request that came after it is worked on, and refuses every call of
//! one of bot-hq's tools that change something ([`super::tools::CHANGES`])
//! in a turn that took a hand-over that is unheard or not judged yet,
//! whatever else that turn took (`host.rs`): which of its messages a change
//! is for cannot be told. What the voice hands over by itself can still be
//! answered, read and talked about. The keeper keeps a copy fed by the same
//! notifications in the same order, for what it shows (`keep.rs`).

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::Value;

use crate::agents::codex::client::Notification;

/// How every id bot-hq gives a message it hands over begins (the row's
/// number follows): `keep.rs` makes the ids with it, and a message whose id
/// begins otherwise is not one bot-hq handed over.
pub const OWN_MESSAGE_ID: &str = "bhq-turn-";

/// How much of a part that is still being reported is kept, in bytes.
const HEARING_BYTES: usize = 4 * 1024;

/// How many turns, judged hand-overs, waiting messages and judged message
/// ids are remembered. Codex runs one turn of a thread at a time.
const KEPT: usize = 64;

/// What one notification settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Judged {
    /// A finished part of the user's own speech.
    Spoken,
    /// A message bot-hq handed over, in `turn`.
    HandedOver { turn: String },
    /// A hand-over of the voice's in `turn`, heard.
    Heard { turn: String },
    /// A hand-over of the voice's in `turn` for which none of the user's
    /// speech was heard.
    Unheard { turn: String },
    /// A message in `turn` of no sender bot-hq knows: neither one bot-hq
    /// handed over nor a hand-over of the voice's. Not the user's.
    Unknown { turn: String },
}

/// Whose words the turns of one conversation's thread took.
#[derive(Debug, Default)]
pub(super) struct Provenance {
    state: Mutex<State>,
}

/// A hand-over judged when the voice made it, whose message has not come.
#[derive(Debug)]
struct Verdict {
    input: String,
    heard: bool,
}

/// A hand-over's message whose judgement has not come: its turn changes
/// nothing until it does.
#[derive(Debug)]
struct Waiting {
    turn: String,
    /// Its input as Codex rendered it.
    input: String,
}

#[derive(Debug, Default)]
struct Mark {
    /// It took a hand-over that was not heard.
    unheard: bool,
    /// Messages of hand-overs it took that are not judged yet.
    waiting: usize,
}

#[derive(Debug, Default)]
struct State {
    /// The user's own speech was reported since the last hand-over.
    spoken: bool,
    /// The user's part as it is being reported, before its end.
    hearing: String,
    /// The last hand-over was heard, and the Driver has finished no message
    /// since: what the voice hands over next is of the same request.
    carried: bool,
    verdicts: VecDeque<Verdict>,
    waiting: VecDeque<Waiting>,
    turns: VecDeque<(String, Mark)>,
    /// The messages already taken, by Codex's id: each is reported as it
    /// starts and again as it is completed.
    taken: VecDeque<String>,
}

impl Provenance {
    /// Take one notification of the conversation's thread `thread`, in the
    /// order Codex sent it: what it settled, when it settled whose words
    /// something was. Another thread's is not the conversation, and says
    /// nothing.
    pub(super) fn observe(&self, thread: &str, note: &Notification) -> Option<Judged> {
        if note.params.get("threadId").and_then(Value::as_str) != Some(thread) {
            return None;
        }
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.observe(note)
    }

    /// Whether `turn` took a hand-over of the voice's that is unheard or
    /// not judged yet: then it changes nothing.
    pub(super) fn unheard(&self, turn: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.turns.iter().find(|(known, _)| known == turn).is_some_and(|(_, mark)| mark.unheard || mark.waiting > 0)
    }
}

impl State {
    fn observe(&mut self, note: &Notification) -> Option<Judged> {
        let params = &note.params;
        let text = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default();
        match note.method.as_str() {
            // A new connection, or none: what was heard was heard on another.
            "thread/realtime/started" | "thread/realtime/closed" => {
                self.forget_what_was_heard();
                None
            }
            "thread/realtime/transcript/delta" if text("role") == "user" => {
                keep_tail(&mut self.hearing, text("delta"), HEARING_BYTES);
                None
            }
            "thread/realtime/transcript/done" if text("role") == "user" => {
                self.hearing.clear();
                if text("text").trim().is_empty() {
                    return None;
                }
                self.spoken = true;
                Some(Judged::Spoken)
            }
            "thread/realtime/itemAdded" if params["item"]["type"] == "handoff_request" => {
                // What Codex routes for it; with nothing to route it starts no turn, and is no hand-over.
                let input = routed_input(&params["item"]);
                if input.is_empty() {
                    return None;
                }
                // Judged now, with what was reported before it; what was heard goes with this hand-over.
                let heard = self.spoken || !self.hearing.trim().is_empty() || self.carried;
                self.spoken = false;
                self.hearing.clear();
                self.carried = heard;
                match self.waiting.iter().position(|waiting| same_input(&input, &waiting.input)) {
                    Some(at) => {
                        let waiting = self.waiting.remove(at)?;
                        let mark = self.mark(&waiting.turn);
                        mark.waiting = mark.waiting.saturating_sub(1);
                        Some(self.settle(waiting.turn, heard))
                    }
                    None => {
                        remember(&mut self.verdicts, Verdict { input, heard });
                        None
                    }
                }
            }
            // Codex passes it to the voice: what the voice hands over after it is not of the request before it.
            "item/completed" if params["item"]["type"] == "agentMessage" => {
                self.carried = false;
                None
            }
            "item/started" | "item/completed" if params["item"]["type"] == "userMessage" => {
                let turn = text("turnId").to_string();
                let id = params["item"]["id"].as_str().unwrap_or_default().to_string();
                if turn.is_empty() || id.is_empty() || self.taken.contains(&id) {
                    return None;
                }
                remember(&mut self.taken, id);
                if params["item"]["clientId"].as_str().is_some_and(|given| given.starts_with(OWN_MESSAGE_ID)) {
                    return Some(Judged::HandedOver { turn });
                }
                let Some(input) = delegation_input(&words_of(&params["item"])) else {
                    // A message of nobody bot-hq knows: not the user's.
                    self.mark(&turn).unheard = true;
                    return Some(Judged::Unknown { turn });
                };
                match self.verdicts.iter().position(|verdict| same_input(&verdict.input, &input)) {
                    Some(at) => {
                        // Judged hand-overs before it never reached a turn.
                        let verdict = self.verdicts.drain(..=at).last()?;
                        Some(self.settle(turn, verdict.heard))
                    }
                    None => {
                        self.mark(&turn).waiting += 1;
                        remember(&mut self.waiting, Waiting { turn, input });
                        None
                    }
                }
            }
            "turn/completed" => {
                let turn = params["turn"]["id"].as_str().unwrap_or_default();
                self.turns.retain(|(known, _)| known != turn);
                self.waiting.retain(|waiting| waiting.turn != turn);
                // What the user said before a turn ended was that turn's to answer: a late final part of
                // words already handed over, and a request's hand-overs in parts, end with it. Speech the
                // user is still giving goes on counting.
                self.spoken = false;
                self.carried = false;
                None
            }
            _ => None,
        }
    }

    /// What was heard ends here: a new voice connection, or none.
    fn forget_what_was_heard(&mut self) {
        self.spoken = false;
        self.hearing.clear();
        self.carried = false;
    }

    /// The mark of `turn`, made when it has none.
    fn mark(&mut self, turn: &str) -> &mut Mark {
        let at = match self.turns.iter().position(|(known, _)| known == turn) {
            Some(at) => at,
            None => {
                self.turns.push_back((turn.to_string(), Mark::default()));
                while self.turns.len() > KEPT {
                    self.turns.pop_front();
                }
                self.turns.len() - 1
            }
        };
        &mut self.turns[at].1
    }

    /// A hand-over in `turn` judged: an unheard one marks its turn.
    fn settle(&mut self, turn: String, heard: bool) -> Judged {
        if heard {
            return Judged::Heard { turn };
        }
        self.mark(&turn).unheard = true;
        Judged::Unheard { turn }
    }
}

/// The text of a message item, its parts joined.
fn words_of(item: &Value) -> String {
    item["content"].as_array().map(|parts| parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

/// The input of a hand-over's message as Codex 0.170 renders it
/// (`<realtime_delegation>`, then `<input>`, escaped), when the message is
/// one.
fn delegation_input(text: &str) -> Option<String> {
    let rest = &text[text.find("<realtime_delegation>")?..];
    let from = rest.find("<input>")? + "<input>".len();
    let to = from + rest[from..].find("</input>")?;
    Some(rest[from..to].to_string())
}

/// What Codex 0.170 routes for a hand-over it reports: its input or, when
/// it has none, the transcript the report carries, written as Codex writes
/// it (`role: text`, a line each). Empty when Codex routes nothing.
fn routed_input(item: &Value) -> String {
    let input = item["input_transcript"].as_str().unwrap_or_default();
    if !input.is_empty() {
        return input.to_string();
    }
    let lines = item["active_transcript"].as_array().map(|entries| {
        entries.iter().map(|entry| format!("{}: {}", entry["role"].as_str().unwrap_or_default(), entry["text"].as_str().unwrap_or_default())).collect::<Vec<_>>()
    });
    lines.unwrap_or_default().join("\n")
}

/// The most bytes of an input Codex 0.170 renders, escaped; past it, Codex
/// keeps the start, cut to a character's edge, and adds `…`.
const RENDERED_INPUT_BYTES: usize = 4 * 1024;

/// Whether a hand-over whose routed input is `handed` is the one whose
/// message rendered `rendered`: the same text escaped as Codex escapes it,
/// or, for an input longer than Codex renders, the start Codex kept.
fn same_input(handed: &str, rendered: &str) -> bool {
    let escaped = handed.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    if escaped == rendered {
        return true;
    }
    // Codex keeps 4,093 bytes and moves back to a character's edge: at most three bytes fewer.
    let kept = RENDERED_INPUT_BYTES - '…'.len_utf8();
    escaped.len() > RENDERED_INPUT_BYTES && rendered.strip_suffix('…').is_some_and(|cut| (kept - 3..=kept).contains(&cut.len()) && escaped.starts_with(cut))
}

/// Add `more` to `text`, and keep no more than its last `most` bytes.
fn keep_tail(text: &mut String, more: &str, most: usize) {
    text.push_str(more);
    if text.len() > most {
        let mut from = text.len() - most;
        while !text.is_char_boundary(from) {
            from += 1;
        }
        text.drain(..from);
    }
}

/// Add one to a bounded list, forgetting the oldest past [`KEPT`].
fn remember<T>(list: &mut VecDeque<T>, one: T) {
    list.push_back(one);
    while list.len() > KEPT {
        list.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD: &str = "thr";

    fn note(method: &str, params: Value) -> Notification {
        Notification { method: method.to_string(), params }
    }

    fn part(role: &str, text: &str) -> Notification {
        note("thread/realtime/transcript/done", json!({"threadId": THREAD, "role": role, "text": text}))
    }

    fn piece(role: &str, delta: &str) -> Notification {
        note("thread/realtime/transcript/delta", json!({"threadId": THREAD, "role": role, "delta": delta}))
    }

    /// The voice hands over `input`, as Codex 0.170 reports it.
    fn handoff(input: &str) -> Notification {
        note("thread/realtime/itemAdded", json!({"threadId": THREAD, "item": {"type": "handoff_request", "handoff_id": "h", "item_id": "h", "input_transcript": input, "active_transcript": []}}))
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    /// A message a turn took: bot-hq's when `client` is given, else a hand-over's carrying `input`.
    fn message(turn: &str, id: &str, client: Option<&str>, input: &str) -> Notification {
        let text = match client {
            Some(_) => input.to_string(),
            None => format!("<realtime_delegation>\n  <input>{}</input>\n  <transcript_delta>user: {0}</transcript_delta>\n</realtime_delegation>", escape(input)),
        };
        note("item/started", json!({"threadId": THREAD, "turnId": turn, "item": {"type": "userMessage", "id": id, "clientId": client, "content": [{"type": "text", "text": text}]}}))
    }

    fn driver_says(turn: &str, id: &str) -> Notification {
        note("item/completed", json!({"threadId": THREAD, "turnId": turn, "item": {"type": "agentMessage", "id": id, "text": "An answer."}}))
    }

    fn ended(turn: &str) -> Notification {
        note("turn/completed", json!({"threadId": THREAD, "turn": {"id": turn, "status": "completed"}}))
    }

    fn take(seen: &Provenance, notes: impl IntoIterator<Item = Notification>) -> Vec<Judged> {
        notes.into_iter().filter_map(|note| seen.observe(THREAD, &note)).collect()
    }

    fn unheard(turn: &str) -> Judged {
        Judged::Unheard { turn: turn.into() }
    }

    fn heard(turn: &str) -> Judged {
        Judged::Heard { turn: turn.into() }
    }

    const RECORD: &str = "[Project record: bot_hq_turn_end] {\"record\":\"none comes\"}";

    /// The reported sequence: a typed question and its answer while the
    /// voice is connected, the voice saying the answer (the assistant's
    /// parts only), then a hand-over of the voice's that carries a record.
    /// Nothing of the user's was heard: the hand-over is unheard, its turn
    /// stays so until it ends, and the typed message is bot-hq's own.
    #[test]
    fn a_hand_over_after_only_the_assistant_side_spoke_is_unheard() {
        let seen = Provenance::default();
        let judged = take(&seen, [
            message("t1", "u1", Some("bhq-turn-7"), "What is on the board?"),
            driver_says("t1", "m1"),
            ended("t1"),
            piece("assistant", "Task 3 is agreed "),
            part("assistant", "Task 3 is agreed and waits for a start."),
            handoff(RECORD),
            message("t2", "u2", None, RECORD),
        ]);
        assert_eq!(judged, vec![Judged::HandedOver { turn: "t1".into() }, unheard("t2")]);
        assert!(seen.unheard("t2") && !seen.unheard("t1"));
        // Reported again as completed, it is the same message.
        assert!(take(&seen, [note("item/completed", json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2", "content": []}}))]).is_empty());
        take(&seen, [ended("t2")]);
        assert!(!seen.unheard("t2"), "an ended turn is still remembered");
    }

    /// The user's speech goes with the next hand-over, and with the parts
    /// the voice hands over of the same request before the Driver has
    /// finished a message; one the voice hands over after the Driver's
    /// answer, with nothing of the user's since, is unheard. What the
    /// transport reports as the user's is taken as the user's.
    #[test]
    fn the_users_speech_goes_with_the_next_hand_overs_of_its_request() {
        let seen = Provenance::default();
        let judged = take(&seen, [
            part("user", "Start task four and read its brief."),
            handoff("start task four"),
            message("t1", "u1", None, "start task four"),
            handoff("and read its brief"),
            message("t1", "u1b", None, "and read its brief"),
            driver_says("t1", "m1"),
            handoff("shall I go on?"),
            message("t1", "u1c", None, "shall I go on?"),
        ]);
        assert_eq!(judged, vec![Judged::Spoken, heard("t1"), heard("t1"), unheard("t1")]);
        assert!(seen.unheard("t1"), "a turn that took an unheard hand-over can still change things");
    }

    /// Reported finding 1: the user speaks while a turn runs, the Driver
    /// finishes a message, and the hand-over's message is taken only after
    /// it (Codex adds it when the turn next samples). Judged when the voice
    /// made it, it is heard, whichever came first of the user's speech and
    /// the Driver's message.
    #[test]
    fn a_hand_over_added_to_a_running_turn_is_judged_when_the_voice_made_it() {
        for speech_first in [true, false] {
            let seen = Provenance::default();
            take(&seen, [part("user", "Start task four."), handoff("start task four"), message("t1", "u1", None, "start task four")]);
            let (speech, answer) = (part("user", "On the main checkout."), driver_says("t1", "m1"));
            let between = if speech_first { [speech, answer] } else { [answer, speech] };
            take(&seen, between);
            take(&seen, [handoff("on the main checkout")]);
            // The steered message arrives after the Driver's next message.
            let judged = take(&seen, [driver_says("t1", "m2"), message("t1", "u2", None, "on the main checkout")]);
            assert_eq!(judged, vec![heard("t1")], "speech first: {speech_first}");
            assert!(!seen.unheard("t1"));
        }
    }

    /// Round-2 finding N1: the final part of words the voice already handed
    /// over can come after the hand-over (so can trailing words). It is
    /// that exchange's: when the turn ends, it ends too, and a hand-over the
    /// voice makes by itself after the Driver's answer is unheard. Round-2
    /// finding N3: a request's hand-overs in parts end with a turn that
    /// ended without a finished message of the Driver's, too.
    #[test]
    fn what_was_said_before_a_turn_ended_was_that_turns() {
        let seen = Provenance::default();
        take(&seen, [piece("user", "Start task "), piece("user", "four"), handoff("start task four"), message("t1", "u1", None, "start task four")]);
        assert_eq!(take(&seen, [part("user", "Start task four."), part("user", "Thanks.")]), vec![Judged::Spoken, Judged::Spoken]);
        take(&seen, [driver_says("t1", "m1"), ended("t1")]);
        assert_eq!(take(&seen, [handoff("shall I go on?"), message("t2", "u2", None, "shall I go on?")]), vec![unheard("t2")], "a late final authorized a self-prompt after the Driver's answer");

        let seen = Provenance::default();
        take(&seen, [part("user", "Start task four."), handoff("start task four"), message("t3", "u3", None, "start task four")]);
        take(&seen, [note("turn/completed", json!({"threadId": THREAD, "turn": {"id": "t3", "status": "failed"}}))]);
        assert_eq!(take(&seen, [handoff("and mark it agreed"), message("t4", "u4", None, "and mark it agreed")]), vec![unheard("t4")]);

        // Speech the user is still giving when a turn ends goes on counting.
        let seen = Provenance::default();
        take(&seen, [piece("user", "Also read the "), ended("t5"), piece("user", "decisions")]);
        assert_eq!(take(&seen, [handoff("also read the decisions"), message("t6", "u6", None, "also read the decisions")]), vec![heard("t6")]);
    }

    /// A turn's message can come before the hand-over's report: the turn
    /// changes nothing until the report judges it, and then as judged.
    /// Reports whose message never came are not given to a later one.
    #[test]
    fn a_message_before_its_hand_overs_report_waits_for_it() {
        let seen = Provenance::default();
        assert!(take(&seen, [part("user", "Read the decisions."), message("t1", "u1", None, "read the decisions")]).contains(&Judged::Spoken));
        assert!(seen.unheard("t1"), "a hand-over not judged yet let its turn change things");
        assert_eq!(take(&seen, [handoff("read the decisions")]), vec![heard("t1")]);
        assert!(!seen.unheard("t1"));
        // A heard hand-over whose message never came, then an unheard one: the second message gets its own.
        let seen = Provenance::default();
        take(&seen, [part("user", "Mark task two done."), handoff("mark task two done"), driver_says("t0", "m0"), handoff("shall I go on?")]);
        assert_eq!(take(&seen, [message("t2", "u2", None, "shall I go on?")]), vec![unheard("t2")]);
    }

    /// Round-2 finding N2: a hand-over the voice made with no input is
    /// routed by Codex with the report's transcript in its place, and is
    /// matched by that; one with neither is routed nowhere, starts no turn,
    /// and is no hand-over: it takes nothing that was heard, and is given
    /// to no later message.
    #[test]
    fn a_hand_over_with_no_input_is_matched_by_what_codex_routes_for_it() {
        let seen = Provenance::default();
        let empty = note("thread/realtime/itemAdded", json!({"threadId": THREAD, "item": {"type": "handoff_request", "handoff_id": "e", "item_id": "e", "input_transcript": "", "active_transcript": []}}));
        // A Driver's message between them: had the report taken the speech, nothing would carry it on.
        assert!(take(&seen, [part("user", "Read the brief."), empty, driver_says("t0", "m0")]).contains(&Judged::Spoken));
        assert_eq!(take(&seen, [handoff("read the brief"), message("t1", "u1", None, "read the brief")]), vec![heard("t1")], "a hand-over routed nowhere took what was heard");

        let seen = Provenance::default();
        let transcript = note("thread/realtime/itemAdded", json!({"threadId": THREAD, "item": {"type": "handoff_request", "handoff_id": "f", "item_id": "f", "input_transcript": "",
            "active_transcript": [{"role": "user", "text": "Read the <brief> & notes."}, {"role": "assistant", "text": "Checking."}]}}));
        let rendered = format!("<realtime_delegation>\n  <input>{}</input>\n</realtime_delegation>", escape("user: Read the <brief> & notes.\nassistant: Checking."));
        let carried = note("item/started", json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2", "content": [{"type": "text", "text": rendered}]}}));
        assert_eq!(take(&seen, [part("user", "Read the brief and notes."), transcript, carried]), vec![Judged::Spoken, heard("t2")]);
    }

    /// Codex renders the input escaped, and cuts one longer than 4 KiB to
    /// its start and `…`: both are the same hand-over. A shorter text that
    /// ends in `…` is no cut, and an input does not match another.
    #[test]
    fn a_hand_overs_input_is_matched_as_codex_renders_it() {
        assert!(same_input("use a < b && c > d", "use a &lt; b &amp;&amp; c &gt; d"));
        let long = "word ".repeat(1_000);
        assert!(same_input(&long, &format!("{}…", &long[..4_093])));
        assert!(!same_input(&long, &format!("{}…", &long[..100])), "a short start of a long input was taken for Codex's cut");
        assert!(!same_input("start task four and more", "start task four…"));
        assert!(!same_input("start task four", "start task five"));
        assert!(!same_input("start task four", "start task four and more"));
        assert_eq!(delegation_input("<realtime_delegation>\n  <input>a &lt; b</input>\n</realtime_delegation>").as_deref(), Some("a &lt; b"));
        assert_eq!(delegation_input("a typed question"), None);
    }

    /// Round-1 finding 4 and round-2 finding N4: speech that was being
    /// reported and never finished goes with the next hand-over only; a
    /// message bot-hq hands over takes nothing that was heard (the user
    /// may speak while it is handed over), but the end of its turn does;
    /// a new voice connection begins with nothing heard; another thread
    /// says nothing; and a message of no known sender is not the user's.
    #[test]
    fn what_was_heard_ends_where_it_should() {
        let seen = Provenance::default();
        take(&seen, [piece("user", "Please read the ")]);
        assert_eq!(take(&seen, [handoff("read"), message("t1", "u1", None, "read")]), vec![heard("t1")]);
        take(&seen, [driver_says("t1", "m1"), ended("t1")]);
        assert_eq!(take(&seen, [handoff("start task four"), message("t2", "u2", None, "start task four")]), vec![unheard("t2")], "a part never finished authorized a later hand-over");

        let seen = Provenance::default();
        take(&seen, [message("t3", "u3", Some("bhq-turn-12"), "[bot-hq, not the user] The session of task 3 has ended a turn."), part("user", "Start task four.")]);
        assert_eq!(take(&seen, [handoff("start task four"), message("t3", "u3b", None, "start task four")]), vec![heard("t3")], "bot-hq's own message took the user's speech");
        take(&seen, [part("user", "Hmm, interesting."), ended("t3")]);
        assert_eq!(take(&seen, [handoff("start task five"), message("t4", "u4", None, "start task five")]), vec![unheard("t4")], "speech from before a turn ended authorized a later hand-over");

        let seen = Provenance::default();
        take(&seen, [part("user", "Start task four, I confirm it."), note("thread/realtime/closed", json!({"threadId": THREAD})), note("thread/realtime/started", json!({"threadId": THREAD}))]);
        assert_eq!(take(&seen, [handoff("start task four"), message("t5", "u5", None, "start task four")]), vec![unheard("t5")]);
        let other = note("thread/realtime/transcript/done", json!({"threadId": "sub-agent", "role": "user", "text": "Start task four."}));
        assert_eq!(seen.observe(THREAD, &other), None);
        assert_eq!(take(&seen, [message("t6", "u6", Some("someone-else-1"), "start task four")]), vec![Judged::Unknown { turn: "t6".into() }]);
        assert!(seen.unheard("t6"));
    }

    /// What is kept is bounded.
    #[test]
    fn what_is_kept_is_bounded() {
        let seen = Provenance::default();
        for n in 0..500 {
            take(&seen, [handoff(&format!("hand-over {n}")), message(&format!("t{n}"), &format!("u{n}"), None, &format!("never reported {n}"))]);
        }
        let state = seen.state.lock().unwrap();
        assert!(state.verdicts.len() <= KEPT && state.waiting.len() <= KEPT && state.turns.len() <= KEPT && state.taken.len() <= KEPT);
        drop(state);
        let mut hearing = String::new();
        keep_tail(&mut hearing, &"é".repeat(HEARING_BYTES), HEARING_BYTES);
        assert!(hearing.len() <= HEARING_BYTES && hearing.is_char_boundary(0));
    }
}
