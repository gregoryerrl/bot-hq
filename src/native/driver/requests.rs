//! The Driver's requests: what Codex asks of its host while a Driver's
//! thread runs, and what becomes of each.
//!
//! Codex's app-server puts requests to whoever started it, and waits for
//! each: a tool call, an approval of a command or of a change to files, a
//! grant of permissions, a question for the user. The Driver runs under the
//! user's own Codex settings, so which of these come at all is the user's
//! configuration. Whatever comes, **nothing is ever answered in the user's
//! name.** An approval, a grant or an answer to a question goes back to
//! Codex only as the user gave it, by a click on the request as it was
//! shown to them.
//!
//! **A request is the host's own, under the id Codex gave it.** It is known
//! by the host it came to and the envelope id of the wire, in that id's own
//! JSON type (`7` and `"7"` are two requests). Several requests can belong
//! to one item of a turn, so an item's id names none. A later host of the
//! same project can be given the same ids again, so the window names a
//! request by its row, whose id no other row ever has, and every word from
//! the window is taken back to the host and the id the row was made for.
//!
//! **A request is settled once.** These can settle one that is put to the
//! user, and the first to come does:
//! - the user's answer, to a request that was shown to them, in a shape the
//!   request itself allows ([`check_answer`]); an answer it does not allow
//!   settles nothing, and the request waits on;
//! - nobody having been shown it within [`SHOWN_WITHIN`]: Codex is told so
//!   in so many words, as an error, never as a refusal by the user;
//! - Codex's own word that the request is resolved (a turn that ended or was
//!   interrupted clears its questions): nothing is sent, for nobody waits;
//! - the end of the host: its process ended, or it was shut down.
//!
//! Whatever comes afterwards changes nothing: not a click, not being shown,
//! not a second clearing.
//!
//! **A request is on record before anything can settle it.** The host's
//! reader notes each request in the order it came ([`Requests::arrived`]),
//! before the work on it begins. Codex's word that it is resolved can come
//! before the request's row is written; it is found again when the row is
//! attached, and such a request is never shown as waiting.
//!
//! **What is written down is what happened here.** "Answered by the user"
//! says the user chose, and that the answer was queued for Codex or was not;
//! it does not say Codex read it or acted on it. An answer to a question
//! that Codex marked secret is sent and is not kept: not in the row, not in
//! a log, not in what this module hands on.
//!
//! **No wait holds anything another path needs.** The state of every live
//! request is behind one lock that is never held across a wait; a request's
//! row is written by the request's own work, after it is settled.
//!
//! **A row is a record, and a record is not a request.** The rows are read
//! back as records for the panel ([`Requests::recent`]): what is written of
//! each, in words that say no more than that ([`Record::standing`]), and
//! whether a live request still holds it. A row that says it waits and is
//! held by no live request is called "not on record": bot-hq ended while
//! the request was open, or its last state could not be written. It is
//! never called unanswered, and nothing is answered through a record.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::future::BoxFuture;
use serde_json::{json, Map, Value};
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

use crate::agents::codex::client::{ServerAnswer, ServerRequest};
use crate::native::db::{now, NativeDb};

/// A tool call: the Driver's tools answer it.
pub const TOOL_CALL: &str = "item/tool/call";
/// Codex's word that a request of its own is resolved: answered, or cleared.
pub const RESOLVED: &str = "serverRequest/resolved";

const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
const FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";
const PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
const USER_INPUT: &str = "item/tool/requestUserInput";

/// The requests that are the user's to answer.
pub const USER_METHODS: [&str; 4] = [COMMAND_APPROVAL, FILE_CHANGE_APPROVAL, PERMISSIONS_APPROVAL, USER_INPUT];

/// Of those, the approvals: what the user's answer would let Codex do.
pub const APPROVALS: [&str; 3] = [COMMAND_APPROVAL, FILE_CHANGE_APPROVAL, PERMISSIONS_APPROVAL];

/// How long a request for the user may wait to be shown to them.
pub const SHOWN_WITHIN: Duration = Duration::from_secs(10);

/// What Codex is told when nobody was shown a request in time.
pub const UNATTENDED: &str = "Nobody was at bot-hq's Driver panel to see this request in time, so it was not answered. Nothing was approved, declined, granted or said in the user's name.";

/// The decisions an approval has when it lists none of its own.
const PLAIN_DECISIONS: [&str; 4] = ["accept", "acceptForSession", "decline", "cancel"];
/// What is kept in place of an answer to a question that was marked secret.
const NOT_KEPT: &str = "(not kept: the question was marked secret)";
const CLEARED: &str = "Codex cleared the request before it was answered";
const EARLIER_HOST: &str = "an earlier Driver of this project ended while this request was open; what became of it is not on record";
/// A row's `sent` from the moment its answer is on record until what came of sending it is.
const SENDING: &str = "sending";
const SENT_UNKNOWN: &str = "not known: bot-hq ended before it noted whether this was queued";
const LET_GO: &str = "whoever ran the Driver's host let go of it";
const WENT_AWAY: &str = "whoever ran the Driver's host went away before its end was seen";
const SECOND_UNDER_ONE_ID: &str = "a second request arrived under an id that was still waiting; it was not answered";

/// One start of a project's Driver process: every start has its own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostId(String);

impl HostId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The way an answer goes back to Codex. `Ok` says it was queued for the
/// writer, and no more than that.
pub trait Reply: Send + Sync {
    fn send<'a>(&'a self, id: &'a Value, answer: &'a ServerAnswer) -> BoxFuture<'a, Result<()>>;
}

/// What came of noting a request that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// It is on record; the work on it can begin.
    Registered,
    /// A request under that id is still live for the host. This one is not
    /// on record, and takes nothing from the first.
    Duplicate,
    /// The host is closing, or is not known.
    HostGone,
}

/// What became of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The user answered, and the answer was queued for Codex, or was not.
    Answered { queued: bool },
    /// Nobody was shown it in time. A refusal that says so was sent to
    /// Codex; whether it was queued is on the request's row.
    Unattended,
    /// Codex cleared it before it was answered. Nothing was sent.
    Cleared,
    /// The host ended before it was answered. Nothing was sent.
    Ended,
    /// It was not put to the user or to a tool. A refusal that says why was
    /// sent to Codex; whether it was queued is on the request's row.
    Unsupported,
    /// The work on it failed. A word that the host could not handle it was
    /// sent to Codex, unless something had been sent for it already.
    Failed,
}

/// Why a word from the window changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No such request is waiting: it is settled, or is another host's.
    NotWaiting,
    /// It has not been shown to the user, so it cannot be their answer.
    NotShown,
    /// The time to show it was up.
    TooLate,
    /// The answer is not one the request allows, and why. It waits on.
    /// (The reason never repeats what was answered.)
    Invalid(String),
}

/// A request that waits for the user, as the Driver's panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingView {
    pub row: i64,
    pub method: String,
    /// The request's own body, exactly as Codex sent it.
    pub body: Value,
    pub shown: bool,
}

/// A request's row as a record: what is written of it, and whether a live
/// request holds it. A record is not a request: nothing can be answered
/// through it.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub row: i64,
    pub method: String,
    /// The request's own body, as it was written down (JSON, as Codex sent it).
    pub body: String,
    /// The row's state, as it is written.
    pub state: String,
    /// What is kept of the user's answer (JSON), or why there is none.
    pub answer: Option<String>,
    /// What is written of sending something to Codex for it.
    pub sent: Option<String>,
    pub created_at: String,
    pub shown_at: Option<String>,
    pub answered_at: Option<String>,
    /// A live request holds this row: it waits, or its own work has not yet
    /// written its last state and let go of it.
    pub held: bool,
}

impl Record {
    /// What became of the request, in words for the user, and only as far
    /// as it is written. What is known of anything sent to Codex is that it
    /// was queued: that Codex read it, or acted on it, is not, and nothing
    /// here says so.
    pub fn standing(&self) -> String {
        // What is written of sending something to Codex for the request. A sending that is
        // written as begun is under way only while a live request holds the row: of one that
        // nothing holds any more, it is not known whether it went out.
        enum Sending<'a> {
            Queued,
            UnderWay,
            NotOnRecord,
            Nothing,
            Other(&'a str),
        }
        let sending = match self.sent.as_deref() {
            Some("queued") => Sending::Queued,
            Some(SENDING) if self.held => Sending::UnderWay,
            Some(SENDING | SENT_UNKNOWN) => Sending::NotOnRecord,
            None => Sending::Nothing,
            Some(other) => Sending::Other(other),
        };
        // A request that was not answered: what is on record of the refusal that goes to Codex for it.
        let refused = |what: &str| match sending {
            Sending::Queued => format!("{what}; the refusal was queued for Codex"),
            Sending::UnderWay => format!("{what}; the refusal is being sent to Codex"),
            Sending::NotOnRecord => format!("{what}; whether the refusal was queued for Codex is not on record"),
            Sending::Nothing => format!("{what}; nothing was sent to Codex for it"),
            Sending::Other(written) => format!("{what}; of sending the refusal to Codex this is on record: {written}"),
        };
        match self.state.as_str() {
            "pending" if self.held => "Waiting".to_string(),
            // The row says that the request waits, and no live request holds it: bot-hq ended
            // while it was open, or its last state could not be written. That is not a request
            // that waits, and not one that went without an answer.
            "pending" => "Not on record: bot-hq has no word of what became of this request".to_string(),
            "answered_by_user" => match sending {
                Sending::Queued => "Answered by you; your answer was queued for Codex".to_string(),
                Sending::UnderWay => "Answered by you; your answer is being sent to Codex".to_string(),
                Sending::NotOnRecord | Sending::Nothing => "Answered by you; whether your answer was queued for Codex is not on record".to_string(),
                Sending::Other(written) => format!("Answered by you; of sending your answer to Codex this is on record: {written}"),
            },
            "refused_unattended" => refused("Refused as unattended"),
            "unsupported" => refused("Not put to you"),
            "withdrawn" => "Withdrawn".to_string(),
            other => format!("Its row says `{other}`, which this build of bot-hq does not know"),
        }
    }
}

/// How often the records of a project's requests are read at most, when a
/// request is let go of during a reading ([`Requests::recent`]).
const RECORD_TRIES: usize = 5;

/// What of a project's requests could not be written down, or was let go
/// of without a record: how often, and the last of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub count: u64,
    pub last: String,
    pub at: String,
}

/// Something of a project's requests changed: whoever shows them reads again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub project: String,
}

/// An answer that was checked: what is sent to Codex, and what is kept of
/// it here. (No `Debug`: what is sent can hold a secret.)
#[derive(Clone, PartialEq)]
pub struct Checked {
    pub send: Value,
    pub keep: Value,
}

/// The decisions a command approval offers: its own list, or the plain four
/// when it has none. An empty list offers nothing.
fn offered_decisions(body: &Value) -> Result<Vec<Value>, String> {
    match body.get("availableDecisions") {
        None | Some(Value::Null) => Ok(PLAIN_DECISIONS.iter().map(|plain| json!(plain)).collect()),
        Some(Value::Array(list)) => Ok(list.clone()),
        Some(_) => Err("the decisions it offers cannot be read".to_string()),
    }
}

/// One question of a request for the user's input.
struct Question {
    id: String,
    /// The labels an answer must be one of; `None` when anything may be said.
    one_of: Option<Vec<String>>,
    secret: bool,
}

/// The questions a request asks: at least one, each with an id of its own.
fn asked(body: &Value) -> Result<Vec<Question>, String> {
    let list = body.get("questions").and_then(Value::as_array).ok_or("its questions cannot be read")?;
    if list.is_empty() {
        return Err("it asks no question".to_string());
    }
    let mut questions = Vec::new();
    let mut ids = HashSet::new();
    for one in list {
        let id = one.get("id").and_then(Value::as_str).ok_or("a question of it has no id")?;
        if !ids.insert(id) {
            return Err("two of its questions have one id".to_string());
        }
        // A mark that is left out is a no (its default). One that is neither yes nor no is not
        // guessed at: a secret would be kept, or a free answer refused, on that guess.
        let flag = |name: &str| match one.get(name) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(set)) => Ok(*set),
            Some(_) => Err(format!("a question's {name} cannot be read")),
        };
        let labels: Vec<String> = match one.get("options") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(options)) => {
                options.iter().map(|option| option.get("label").and_then(Value::as_str).map(str::to_string).ok_or("an option of it has no label")).collect::<Result<_, _>>()?
            }
            Some(_) => return Err("a question's options cannot be read".to_string()),
        };
        let (other, secret) = (flag("isOther")?, flag("isSecret")?);
        // Options bind only when there are some and nothing else may be said.
        let one_of = (!labels.is_empty() && !other).then_some(labels);
        questions.push(Question { id: id.to_string(), one_of, secret });
    }
    Ok(questions)
}

/// Whether a request can be put to the user at all: `Err` says why not.
pub fn answerable(method: &str, body: &Value) -> Result<(), String> {
    match method {
        COMMAND_APPROVAL => match offered_decisions(body)?.is_empty() {
            true => Err("this approval offers no decision to pick".to_string()),
            false => Ok(()),
        },
        FILE_CHANGE_APPROVAL => Ok(()),
        PERMISSIONS_APPROVAL => match body.get("permissions") {
            Some(Value::Object(_)) => Ok(()),
            _ => Err("the permissions it asks for cannot be read".to_string()),
        },
        USER_INPUT => asked(body).map(|_| ()),
        other => Err(format!("{other} is not a request for the user")),
    }
}

/// The fields of an answer, when it has no others than `allowed`.
fn fields<'a>(answer: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let said = answer.as_object().ok_or("the answer is not an object")?;
    match said.keys().find(|field| !allowed.contains(&field.as_str())) {
        Some(_) => Err("the answer has a field this request has no place for".to_string()),
        None => Ok(said),
    }
}

/// Whether `answer` is one the request allows: the shape Codex reads for
/// that request, and nothing the request itself did not offer or ask. `Err`
/// says why not, without repeating what was answered.
pub fn check_answer(method: &str, body: &Value, answer: &Value) -> Result<Checked, String> {
    let same = || Checked { send: answer.clone(), keep: answer.clone() };
    match method {
        COMMAND_APPROVAL => {
            let decision = fields(answer, &["decision"])?.get("decision").ok_or("the answer has no decision")?;
            match offered_decisions(body)?.contains(decision) {
                true => Ok(same()),
                false => Err("that decision was not offered for this request".to_string()),
            }
        }
        FILE_CHANGE_APPROVAL => {
            let decision = fields(answer, &["decision"])?.get("decision").ok_or("the answer has no decision")?;
            match decision.as_str().is_some_and(|plain| PLAIN_DECISIONS.contains(&plain)) {
                true => Ok(same()),
                false => Err("that is no decision on a change to files".to_string()),
            }
        }
        PERMISSIONS_APPROVAL => {
            let said = fields(answer, &["permissions", "scope"])?;
            let granted = said.get("permissions").ok_or("the answer grants or refuses nothing")?;
            let nothing = granted.as_object().is_some_and(Map::is_empty);
            if !nothing && Some(granted) != body.get("permissions") {
                return Err("permissions are granted as they were asked, or not at all".to_string());
            }
            // For the turn, unless the answer itself says for the session.
            let scope = match said.get("scope") {
                None => "turn",
                Some(Value::String(scope)) if scope == "turn" || scope == "session" => scope.as_str(),
                Some(_) => return Err("a grant is for the turn or for the session".to_string()),
            };
            let send = json!({"permissions": granted, "scope": scope});
            Ok(Checked { send: send.clone(), keep: send })
        }
        USER_INPUT => {
            let answers = fields(answer, &["answers"])?.get("answers").and_then(Value::as_object).ok_or("the answer has no answers")?;
            let questions = asked(body)?;
            if answers.len() != questions.len() {
                return Err("the answers are not to exactly the questions that were asked".to_string());
            }
            let mut keep = answers.clone();
            for question in &questions {
                let given = answers.get(&question.id).ok_or("a question that was asked has no answer")?;
                let said = fields(given, &["answers"])?.get("answers").and_then(Value::as_array).ok_or("an answer to a question is not a list of texts")?;
                if said.is_empty() || said.iter().any(|text| text.as_str().is_none_or(str::is_empty)) {
                    return Err("an answer to a question says nothing".to_string());
                }
                if let Some(options) = &question.one_of {
                    if said.iter().any(|text| !options.iter().any(|option| Some(option.as_str()) == text.as_str())) {
                        return Err("an answer is none of the options its question gives".to_string());
                    }
                }
                if question.secret {
                    keep.insert(question.id.clone(), json!({"answers": [NOT_KEPT]}));
                }
            }
            Ok(Checked { send: answer.clone(), keep: json!({"answers": keep}) })
        }
        other => Err(format!("{other} is not a request for the user")),
    }
}

/// A live request: the host it came to, and its id of the wire as JSON text.
type Key = (HostId, String);

fn key_of(host: &HostId, id: &Value) -> Key {
    (host.clone(), id.to_string())
}

/// How a request was settled. (No `Debug`: an answer can hold a secret.)
#[derive(Clone, PartialEq)]
enum Settled {
    /// By the user's answer.
    Answered(Checked),
    /// Nobody was shown it in time.
    Unattended,
    /// Codex said it is resolved.
    Cleared,
    /// Its host ended, and why.
    Ended(String),
    /// Whoever took it answers Codex itself: a tool's answer, a refusal of
    /// what is not supported, the word that its work failed.
    Taken,
}

#[derive(Clone, PartialEq)]
enum Stage {
    /// On record; its work has not given it a row yet.
    Arrived,
    /// It has its row and waits: to be shown by `show_by`, then for the user.
    Waiting { show_by: Instant },
    Settled(Settled),
}

struct Entry {
    project: String,
    method: String,
    body: Value,
    stage: Stage,
    /// Until when it can be shown: set when it arrived, whenever its row comes.
    show_by: Instant,
    row: Option<i64>,
    /// When the window said it was before the user.
    shown_at: Option<String>,
    /// What came of sending something to Codex for it, once that was done.
    sent: Option<String>,
    /// Moved at every change of this entry: its work waits on it.
    tick: watch::Sender<u64>,
}

struct Host {
    project: String,
    /// Why it is closing, once it is.
    closed: Option<String>,
    /// Whoever runs the host still has work of its own under way ([`Requests::keep`]).
    kept: bool,
}

#[derive(Default)]
struct Live {
    hosts: HashMap<HostId, Host>,
    entries: HashMap<Key, Entry>,
    /// The requests that wait, by their row.
    rows: HashMap<i64, Key>,
    /// How many requests were let go of, over all: moved with each one, under this lock.
    let_go: u64,
    /// What could not be written down, by project.
    troubles: HashMap<String, Trouble>,
}

impl Live {
    /// Settle the request, if nothing has. `true`: this settled it.
    fn settle(&mut self, key: &Key, to: Settled) -> bool {
        match self.entries.get_mut(key) {
            Some(entry) if !matches!(entry.stage, Stage::Settled(_)) => {
                entry.stage = Stage::Settled(to);
                entry.tick.send_modify(|moved| *moved += 1);
                true
            }
            _ => false,
        }
    }
}

/// An opening of a host: which of its two sides has come to its end.
#[derive(Default)]
struct Handover {
    /// The opening's statement has settled.
    settled: bool,
    /// Whoever asked for the opening has gone without its answer.
    asker_gone: bool,
}

/// The side of an opening that asked for it. When it goes without its
/// answer, the project is let go of: at once when the statement has settled,
/// and by the statement's own work otherwise.
struct Asked {
    requests: Arc<Requests>,
    host: HostId,
    handover: Arc<Mutex<Handover>>,
    has_it: bool,
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.has_it {
            return;
        }
        let mut handover = self.handover.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        handover.asker_gone = true;
        if handover.settled {
            self.requests.live().hosts.remove(&self.host);
            self.requests.left.send_modify(|moved| *moved += 1);
        }
    }
}

/// A host that is kept by whoever runs it ([`Requests::keep`]): the
/// project is held for as long as this is.
///
/// Whoever runs the host says when everything of it has been seen to end
/// ([`Self::let_go`]): then the host is closed, if nothing has closed it,
/// and the project is free once none of its requests is on record. When
/// this goes WITHOUT that word (the keeper's own work broke off), the host
/// is closed as well, so that the work on its requests can finish, but the
/// project stays held: nothing says that what the keeper ran has ended, and
/// unknown is not free.
pub struct Kept {
    requests: Arc<Requests>,
    host: HostId,
    seen_out: bool,
}

impl Kept {
    /// Everything of the host has been seen to end: let go of the project.
    pub fn let_go(mut self) {
        self.seen_out = true;
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.requests.close_host(&self.host, if self.seen_out { LET_GO } else { WENT_AWAY });
        if self.seen_out {
            let mut live = self.requests.live();
            if let Some(open) = live.hosts.get_mut(&self.host) {
                open.kept = false;
            }
            // Closed, by now. With none of its requests on record it is over; else the last
            // of them to be let go of takes the host with it.
            if !live.entries.keys().any(|key| key.0 == self.host) {
                live.hosts.remove(&self.host);
            }
        }
        self.requests.left.send_modify(|moved| *moved += 1);
    }
}

/// What a send to Codex came to, in a word for the row.
fn sent_word(sent: &Result<()>) -> String {
    match sent {
        Ok(()) => "queued".to_string(),
        Err(why) => format!("not queued: {why:#}"),
    }
}

/// Every live request of every Driver's host, and their rows.
pub struct Requests {
    db: NativeDb,
    live: Mutex<Live>,
    changes: broadcast::Sender<Changed>,
    /// Moved whenever a request leaves: [`Self::drained`] waits on it.
    left: watch::Sender<u64>,
    shown_within: Duration,
    /// Waited for by a request's own work before each row it writes, when set.
    #[cfg(test)]
    before_a_row: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// How often the time to show a request has run out, over all requests.
    #[cfg(test)]
    times_up: std::sync::atomic::AtomicUsize,
    /// Waited for by an opening's statement, when set.
    #[cfg(test)]
    before_opening: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Which write of a request's row fails, when set: `before` its answer is sent, or `after`.
    #[cfg(test)]
    failing_write: Mutex<Option<&'static str>>,
    /// Where an opening's own work breaks off, when set: `before` its statement begins, or `inside` it.
    #[cfg(test)]
    breaking_opening: Mutex<Option<&'static str>>,
    /// Whether saying that a request's work failed breaks off as well.
    #[cfg(test)]
    breaking_repairs: std::sync::atomic::AtomicBool,
    /// Waited for by a reading of the records once it has its rows, when set.
    #[cfg(test)]
    before_records: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// How often a reading of the records has read its rows.
    #[cfg(test)]
    records_read: std::sync::atomic::AtomicUsize,
}

impl Requests {
    pub fn new(db: NativeDb) -> Arc<Self> {
        Self::pacing(db, SHOWN_WITHIN)
    }

    pub fn pacing(db: NativeDb, shown_within: Duration) -> Arc<Self> {
        Arc::new(Self {
            db,
            live: Mutex::default(),
            changes: broadcast::channel(64).0,
            left: watch::channel(0).0,
            shown_within,
            #[cfg(test)]
            before_a_row: Mutex::default(),
            #[cfg(test)]
            times_up: Default::default(),
            #[cfg(test)]
            before_opening: Mutex::default(),
            #[cfg(test)]
            failing_write: Mutex::default(),
            #[cfg(test)]
            breaking_opening: Mutex::default(),
            #[cfg(test)]
            breaking_repairs: Default::default(),
            #[cfg(test)]
            before_records: Mutex::default(),
            #[cfg(test)]
            records_read: Default::default(),
        })
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn changed(&self, project: &str) {
        let _ = self.changes.send(Changed { project: project.to_string() });
    }

    #[cfg(test)]
    async fn gate(&self) {
        let gate = self.before_a_row.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn gate(&self) {}

    #[cfg(test)]
    async fn opening_gate(&self) {
        let gate = self.before_opening.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn opening_gate(&self) {}

    /// A reading of the records has its rows: counted, and held when the test says so.
    #[cfg(test)]
    async fn records_gate(&self) {
        self.records_read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = self.before_records.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn records_gate(&self) {}

    /// Hold every reading of the records, once it has its rows, until the
    /// returned gate is given permits.
    #[cfg(test)]
    fn hold_records(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.before_records.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }

    /// Whether the test wants this write to fail.
    #[cfg(test)]
    fn fails(&self, which: &str) -> bool {
        *self.failing_write.lock().unwrap() == Some(which)
    }

    #[cfg(not(test))]
    fn fails(&self, _which: &str) -> bool {
        false
    }

    /// For the tests of whoever uses these requests: hold every row write of a request's own
    /// work until the returned gate is given permits.
    #[cfg(test)]
    pub(crate) fn hold_rows(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }

    /// For the tests of whoever uses these requests: hold the statement of every opening of a
    /// host until the returned gate is given permits.
    #[cfg(test)]
    pub(crate) fn hold_openings(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.before_opening.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }

    /// For the tests of whoever uses these requests: from now on, saying that a request's
    /// work failed ([`Self::task_failed`]) breaks off as well.
    #[cfg(test)]
    pub(crate) fn break_repairs(&self) {
        self.breaking_repairs.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The test's broken opening: its work breaks off here, when the test says so.
    #[cfg(test)]
    fn opening_breaks(&self, at: &str) {
        if *self.breaking_opening.lock().unwrap() == Some(at) {
            panic!("the test's broken opening ({at})");
        }
    }

    #[cfg(not(test))]
    fn opening_breaks(&self, _at: &str) {}

    /// What changes, as it changes.
    pub fn changes(&self) -> broadcast::Receiver<Changed> {
        self.changes.subscribe()
    }

    /// A new host for `project`: its identity, which every request that
    /// comes to it is kept under. A project has one host at a time, and the
    /// next only once nothing of the earlier one is under way. The rows an
    /// earlier host of THIS project left as waiting are written as
    /// withdrawn: nobody can answer them any more. They stay the earlier
    /// host's.
    ///
    /// Whoever asks can go away at any moment, and the opening's own work
    /// can break off: in neither case does the project stay held, and in
    /// neither is it let go of while a statement of the opening could still
    /// change a row ([`Self::retire_earlier`]).
    pub async fn open_host(self: &Arc<Self>, project: &str) -> Result<HostId> {
        let host = HostId(uuid::Uuid::new_v4().simple().to_string());
        {
            let mut live = self.live();
            if live.hosts.values().any(|earlier| earlier.project == project) {
                bail!("the Driver of {project} has a host already, or its earlier one has not finished ending");
            }
            live.hosts.insert(host.clone(), Host { project: project.to_string(), closed: None, kept: false });
        }
        // The project is held from here. The statement below runs as work of its own, so that
        // whoever asked can go away: the project stays held until the statement is over
        // (a late one beside a newer host would withdraw that host's rows), and is let go of
        // by whichever of the two is last, the opening's work or the one who asked.
        let handover = Arc::new(Mutex::new(Handover::default()));
        let mut asked = Asked { requests: Arc::clone(self), host: host.clone(), handover: Arc::clone(&handover), has_it: false };
        let (said, word) = tokio::sync::oneshot::channel();
        let (requests, opening, of) = (Arc::clone(self), host.clone(), project.to_string());
        tokio::spawn(async move {
            // The statement is a task of its own, so that its breaking off is seen here and
            // not only by its silence. It is over when that task has ended, however it ended:
            // what it had not committed is undone by its transaction's own end.
            let statement = {
                let (requests, opening, of) = (Arc::clone(&requests), opening.clone(), of.clone());
                tokio::spawn(async move {
                    requests.opening_gate().await;
                    requests.opening_breaks("before");
                    requests.retire_earlier(&of, &opening).await
                })
            };
            let came = match statement.await {
                Ok(came) => came,
                Err(broke) => Err(anyhow::anyhow!("the opening of the Driver's host broke off before it was done ({broke})")),
            };
            {
                let mut handover = handover.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                handover.settled = true;
                if handover.asker_gone || came.is_err() {
                    requests.live().hosts.remove(&opening);
                    requests.left.send_modify(|moved| *moved += 1);
                }
            }
            let _ = said.send(came);
        });
        let came = match word.await {
            Ok(came) => came,
            // The opening's work ended without a word. Nothing of it says that its statement
            // is over, so the project stays held: unknown is not free.
            Err(_) => {
                asked.has_it = true;
                bail!("the opening of the Driver's host broke off without a word; the Driver of {project} cannot be started until bot-hq is started again");
            }
        };
        // It has its answer: the host is its own, or the opening's work has let go of the project.
        asked.has_it = true;
        came.map(|()| host)
    }

    /// The rows an earlier host of `project` left open: nobody can answer
    /// them any more. A row that still waited is withdrawn, and what is
    /// written says that its outcome is not on record: a row that says
    /// "waiting" is no proof that nothing was answered. A row whose answer
    /// was on record and whose sending was not is left as answered, with
    /// that said.
    ///
    /// In one transaction, so that a statement of it that is given up
    /// half-way changes nothing: when the work on it breaks off, the
    /// transaction's own end undoes what was not committed, and nothing of
    /// it can land later, beside a newer host of the project.
    async fn retire_earlier(&self, project: &str, host: &HostId) -> Result<()> {
        let mut both = self.db.begin_writing().await.context("beginning to retire what an earlier Driver of the project left open")?;
        sqlx::query("UPDATE driver_requests SET state = 'withdrawn', answer = ?, answered_at = ? WHERE project = ? AND state = 'pending' AND host != ?")
            .bind(EARLIER_HOST)
            .bind(now())
            .bind(project)
            .bind(host.as_str())
            .execute(&mut *both)
            .await
            .context("withdrawing the requests an earlier Driver of the project left open")?;
        sqlx::query("UPDATE driver_requests SET sent = ? WHERE project = ? AND sent = ? AND host != ?")
            .bind(SENT_UNKNOWN)
            .bind(project)
            .bind(SENDING)
            .bind(host.as_str())
            .execute(&mut *both)
            .await
            .context("noting the answers of an earlier Driver whose sending is not on record")?;
        self.opening_breaks("inside");
        both.commit().await.context("keeping what was retired of an earlier Driver of the project")?;
        Ok(())
    }

    /// Note a request that arrived, in the order it came and before the work
    /// on it begins: from here on Codex's word that it is resolved, the
    /// host's end and a failure of its work all find it. Waits for nothing.
    pub fn arrived(&self, host: &HostId, request: &ServerRequest) -> Arrival {
        let mut live = self.live();
        let project = match live.hosts.get(host) {
            Some(open) if open.closed.is_none() => open.project.clone(),
            _ => return Arrival::HostGone,
        };
        let key = key_of(host, &request.id);
        if live.entries.contains_key(&key) {
            return Arrival::Duplicate;
        }
        let entry = Entry { project, method: request.method.clone(), body: request.params.clone(), stage: Stage::Arrived, show_by: Instant::now() + self.shown_within, row: None, shown_at: None, sent: None, tick: watch::channel(0).0 };
        live.entries.insert(key, entry);
        Arrival::Registered
    }

    /// Codex's word that the request `native_id` is resolved. A request that
    /// is not settled is withdrawn; anything else is left as it is. It is no
    /// proof that what an answer chose was done.
    ///
    /// The word names the request by its id of the wire, and the thread it
    /// belongs to (`thread`). When the request's own body names a thread as
    /// well, the two have to be the same: Codex 0.163.0 announces a
    /// resolution on the thread that issued the request. A word that names
    /// another thread clears nothing, and that is noted. `true`: this
    /// withdrew the request.
    pub fn resolved(&self, host: &HostId, native_id: &Value, thread: Option<&str>) -> bool {
        let key = key_of(host, native_id);
        let another = {
            let mut live = self.live();
            let of_another = live.entries.get(&key).and_then(|entry| {
                let its_own = entry.body.get("threadId").and_then(Value::as_str)?;
                (thread.is_some_and(|named| named != its_own)).then(|| entry.project.clone())
            });
            match of_another {
                Some(project) => project,
                None => return live.settle(&key, Settled::Cleared),
            }
        };
        self.note_trouble(&another, "Codex's word that a request is resolved named another thread than the request's own; nothing was cleared".to_string());
        false
    }

    /// Note something of `project`'s requests that could not be written
    /// down, or was let go of without a record, for whoever shows the
    /// Driver's standing ([`Self::trouble`]). `what` holds no answer.
    fn note_trouble(&self, project: &str, what: String) {
        {
            let mut live = self.live();
            let count = live.troubles.get(project).map_or(0, |earlier| earlier.count) + 1;
            live.troubles.insert(project.to_string(), Trouble { count, last: what, at: now() });
        }
        self.changed(project);
    }

    /// What of `project`'s requests could not be written down since bot-hq
    /// started: `None` when there was nothing. A record that looks whole is
    /// no proof while this says otherwise.
    pub fn trouble(&self, project: &str) -> Option<Trouble> {
        self.live().troubles.get(project).cloned()
    }

    /// Wait until nothing of these requests can still write, `within` at
    /// most: no host is open, closing or being opened, and no request is on
    /// record. `false`: not in that time. (A project is held from the
    /// moment an opening begins until its statement is over, and by a host
    /// until whoever runs it has let go of it, so this also covers an
    /// opening whose asker went away.)
    pub async fn at_rest(&self, within: Duration) -> bool {
        let mut left = self.left.subscribe();
        let until = Instant::now() + within;
        loop {
            {
                let live = self.live();
                if live.hosts.is_empty() && live.entries.is_empty() {
                    return true;
                }
            }
            if tokio::time::timeout_at(until, left.changed()).await.is_err() {
                return false;
            }
        }
    }

    /// Let go of a request whose work could not even say that it failed
    /// ([`Self::task_failed`] broke off too), so that its host can end.
    /// Nothing is sent and nothing is written: its row, if it has one, stays
    /// as it is, and a later host of the project calls its outcome not on
    /// record. That is noted. Said again, it does nothing.
    pub fn forget(&self, host: &HostId, request: &ServerRequest) {
        let key = key_of(host, &request.id);
        let project = {
            let mut live = self.live();
            let project = live.entries.get(&key).map(|entry| entry.project.clone());
            live.settle(&key, Settled::Taken);
            project
        };
        let Some(project) = project else { return };
        self.finish(&key);
        self.note_trouble(&project, format!("the work on a request ({}) broke off and could not say so; what became of the request is not on record", request.method));
    }

    /// The whole of a request that is the user's to answer: its row, the
    /// wait for the user, what is sent to Codex, and its row's last state.
    /// The request was noted before ([`Self::arrived`]).
    pub async fn put_to_user(&self, host: &HostId, request: &ServerRequest, reply: &dyn Reply) -> Outcome {
        let key = key_of(host, &request.id);
        if let Err(why) = answerable(&request.method, &request.params) {
            return self.unsupported(host, request, reply, &format!("bot-hq's Driver cannot put this request to the user: {why}")).await;
        }
        // Settled before its work began (Codex cleared it, or the host is closing): it never
        // waits, and its one row is written in its last state.
        let early = match self.live().entries.get(&key).map(|entry| entry.stage.clone()) {
            Some(Stage::Settled(settled)) => Some(settled),
            Some(_) => None,
            None => return Outcome::Ended,
        };
        if let Some(settled) = early {
            return self.carry_out(&key, request, reply, settled).await;
        }
        self.gate().await;
        let row = match self.insert(&key, request, "pending", None, None).await {
            Ok(row) => row,
            Err(failed) => {
                tracing::warn!(method = %request.method, "a Driver's request could not be written down, so it is not shown: {failed:#}");
                if let Some(project) = self.live().entries.get(&key).map(|entry| entry.project.clone()) {
                    self.note_trouble(&project, format!("a request ({}) could not be written down, so it was not shown: {failed:#}", request.method));
                }
                return self.task_failed(host, request, reply).await;
            }
        };
        // The row is the request's from here. It waits, unless it was settled meanwhile.
        let waits = {
            let mut live = self.live();
            let Some(entry) = live.entries.get_mut(&key) else { return Outcome::Ended };
            entry.row = Some(row);
            let waits = match entry.stage {
                Stage::Arrived => {
                    let show_by = entry.show_by;
                    entry.stage = Stage::Waiting { show_by };
                    Some((entry.tick.subscribe(), entry.project.clone(), show_by))
                }
                _ => None,
            };
            if waits.is_some() {
                live.rows.insert(row, key.clone());
            }
            waits
        };
        let Some((mut tick, project, show_by)) = waits else {
            let settled = match self.live().entries.get(&key).map(|entry| entry.stage.clone()) {
                Some(Stage::Settled(settled)) => settled,
                _ => return Outcome::Ended,
            };
            return self.carry_out(&key, request, reply, settled).await;
        };
        self.changed(&project);
        // The time to show it runs out once. After that the request waits for whatever settles it.
        let mut unseen_until = Some(show_by);
        let settled = loop {
            match self.live().entries.get(&key).map(|entry| entry.stage.clone()) {
                Some(Stage::Settled(settled)) => break settled,
                Some(_) => {}
                None => return Outcome::Ended,
            }
            match unseen_until {
                None => {
                    let _ = tick.changed().await;
                }
                Some(show_by) => {
                    tokio::select! {
                        _ = tick.changed() => {}
                        _ = tokio::time::sleep_until(show_by) => {
                            unseen_until = None;
                            #[cfg(test)]
                            self.times_up.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            // Nobody was shown it in time, unless somebody was.
                            let mut live = self.live();
                            if live.entries.get(&key).is_some_and(|entry| entry.shown_at.is_none()) {
                                live.settle(&key, Settled::Unattended);
                            }
                        }
                    }
                }
            }
        };
        self.carry_out(&key, request, reply, settled).await
    }

    /// Do what a settlement says: send what is to be sent, write the row's
    /// last state, and let go of the request.
    async fn carry_out(&self, key: &Key, request: &ServerRequest, reply: &dyn Reply, settled: Settled) -> Outcome {
        let (state, kept, answer, outcome) = match settled {
            Settled::Answered(checked) => ("answered_by_user", checked.keep.to_string(), Some(ServerAnswer::Result(checked.send)), Outcome::Answered { queued: false }),
            Settled::Unattended => ("refused_unattended", UNATTENDED.to_string(), Some(ServerAnswer::Error { code: -32000, message: UNATTENDED.to_string() }), Outcome::Unattended),
            Settled::Cleared => ("withdrawn", CLEARED.to_string(), None, Outcome::Cleared),
            Settled::Ended(why) => ("withdrawn", why, None, Outcome::Ended),
            // Whoever took it answers for it, writes it down and lets go of it.
            Settled::Taken => return Outcome::Failed,
        };
        let Some(answer) = answer else {
            // Nothing is sent: one write, of its last state.
            self.gate().await;
            self.write_last(key, request, state, &kept, None).await;
            self.finish(key);
            return outcome;
        };
        // What was decided is written down BEFORE it is sent, as "sending": if the write after
        // the send fails, or bot-hq ends in between, the row still says what was decided, and
        // nothing can later call the request unanswered. If this write fails, the answer is
        // sent all the same, once: Codex waits for it, and the row then says nothing false
        // (it stays open, and a later host calls its outcome not on record).
        self.gate().await;
        self.write_last(key, request, state, &kept, Some(SENDING)).await;
        let word = sent_word(&reply.send(&request.id, &answer).await);
        if let Some(entry) = self.live().entries.get_mut(key) {
            entry.sent = Some(word.clone());
        }
        self.gate().await;
        self.write_sent(key, &word).await;
        self.finish(key);
        match outcome {
            Outcome::Answered { .. } => Outcome::Answered { queued: word == "queued" },
            other => other,
        }
    }

    /// Send `answer` for a request that is not the user's to answer (a
    /// tool's result), unless the request is settled already: Codex cleared
    /// it, or its host is closing. `true`: it was sent, or tried. The
    /// request is let go of either way.
    pub async fn reply_once(&self, host: &HostId, request: &ServerRequest, reply: &dyn Reply, answer: ServerAnswer) -> bool {
        let key = key_of(host, &request.id);
        let mine = self.live().settle(&key, Settled::Taken);
        if mine {
            let _ = reply.send(&request.id, &answer).await;
        }
        self.finish(&key);
        mine
    }

    /// Refuse a request the host does not support, and write it down. Codex
    /// is told `why` as an error of the method, unless the request is
    /// settled already.
    pub async fn unsupported(&self, host: &HostId, request: &ServerRequest, reply: &dyn Reply, why: &str) -> Outcome {
        let key = key_of(host, &request.id);
        let (mine, was) = {
            let mut live = self.live();
            let was = live.entries.get(&key).map(|entry| entry.stage.clone());
            (live.settle(&key, Settled::Taken), was)
        };
        if !mine {
            return match was {
                Some(Stage::Settled(settled)) => self.carry_out(&key, request, reply, settled).await,
                _ => Outcome::Ended,
            };
        }
        let sent = sent_word(&reply.send(&request.id, &ServerAnswer::Error { code: -32601, message: why.to_string() }).await);
        self.write_last(&key, request, "unsupported", why, Some(&sent)).await;
        self.write_sent(&key, &sent).await;
        self.finish(&key);
        Outcome::Unsupported
    }

    /// Write down a request that came under an id that was still live
    /// ([`Arrival::Duplicate`]). Nothing is sent for it: an answer under
    /// that id would be read as the first one's.
    pub async fn duplicate(&self, host: &HostId, request: &ServerRequest) {
        let project = self.live().hosts.get(host).map(|open| open.project.clone());
        let Some(project) = project else { return };
        if let Err(failed) = self.insert_as(&project, host, request, "unsupported", Some(SECOND_UNDER_ONE_ID), None, None).await {
            tracing::warn!(method = %request.method, "a second request under a live id could not be written down: {failed:#}");
            self.note_trouble(&project, format!("a second request under a live id ({}) could not be written down: {failed:#}", request.method));
        }
    }

    /// The work on a request failed (its task broke off). If nothing was
    /// sent to Codex for the request and Codex still waits for it, Codex is
    /// told that the host could not handle it: never a decision, a grant or
    /// an answer in the user's name. What happened is written down, and the
    /// request is let go of. Said again, it does nothing.
    pub async fn task_failed(&self, host: &HostId, request: &ServerRequest, reply: &dyn Reply) -> Outcome {
        #[cfg(test)]
        if self.breaking_repairs.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("the test's broken repair");
        }
        let key = key_of(host, &request.id);
        let (was, already_sent) = {
            let mut live = self.live();
            let Some(entry) = live.entries.get(&key) else { return Outcome::Failed };
            let found = (entry.stage.clone(), entry.sent.clone());
            live.settle(&key, Settled::Taken);
            found
        };
        let failed = format!("bot-hq could not handle {}. Nothing was answered in the user's name.", request.method);
        // Codex still waits when nothing was sent for it and it has not cleared the request itself.
        let codex_waits = already_sent.is_none() && !matches!(was, Stage::Settled(Settled::Cleared | Settled::Ended(_)));
        // A call of a tool whose work broke off is answered as a tool's answer: an error would reach the
        // Driver's thread as words of Codex's own. A change may have been made: its answer is bot-hq's word
        // that what became of it is not known. A read made nothing, and can be asked for again.
        let tool = request.params.get("tool").and_then(Value::as_str).unwrap_or_default();
        let answer = match (request.method.as_str(), super::tools::CHANGES.contains(&tool)) {
            (TOOL_CALL, true) => ServerAnswer::Result(json!({"success": false, "contentItems": [{"type": "inputText", "text": super::tools::answer_not_known(&anyhow::anyhow!(failed.clone())).to_string()}]})),
            (TOOL_CALL, false) => ServerAnswer::Result(json!({"success": false, "contentItems": [{"type": "inputText", "text": format!("{failed} It can be asked for again.")}]})),
            _ => ServerAnswer::Error { code: -32603, message: failed.clone() },
        };
        let told = match codex_waits {
            true => Some(sent_word(&reply.send(&request.id, &answer).await)),
            false => None,
        };
        let (state, kept, sent) = match was {
            Stage::Settled(Settled::Answered(checked)) => {
                // The answer did not go out. What went in its place is said as far as it is known:
                // that it was queued, or was not. Not that Codex was told.
                let sent = already_sent.unwrap_or_else(|| match &told {
                    Some(word) => format!("not sent: bot-hq failed after the answer was given; the word that the host could not handle the request, sent in its place, was {word}"),
                    None => "not sent: bot-hq failed after the answer was given, and nothing was sent in its place".to_string(),
                });
                ("answered_by_user", checked.keep.to_string(), Some(sent))
            }
            Stage::Settled(Settled::Cleared) => ("withdrawn", CLEARED.to_string(), None),
            Stage::Settled(Settled::Ended(why)) => ("withdrawn", why, None),
            Stage::Settled(Settled::Unattended) if already_sent.is_some() => ("refused_unattended", UNATTENDED.to_string(), already_sent),
            _ => ("unsupported", failed, told.or(already_sent)),
        };
        self.write_last(&key, request, state, &kept, sent.as_deref()).await;
        if let Some(sent) = &sent {
            self.write_sent(&key, sent).await;
        }
        self.finish(&key);
        Outcome::Failed
    }

    /// How many requests wait for the user, of all projects: those
    /// [`Self::pending`] would list.
    pub fn waiting_in_all(&self) -> usize {
        self.live().entries.values().filter(|entry| entry.row.is_some() && matches!(entry.stage, Stage::Waiting { .. })).count()
    }

    /// The requests of `project` that wait for the user, oldest first.
    pub fn pending(&self, project: &str) -> Vec<PendingView> {
        let live = self.live();
        let mut waiting: Vec<PendingView> = live
            .entries
            .values()
            .filter(|entry| entry.project == project && matches!(entry.stage, Stage::Waiting { .. }))
            .filter_map(|entry| Some(PendingView { row: entry.row?, method: entry.method.clone(), body: entry.body.clone(), shown: entry.shown_at.is_some() }))
            .collect();
        waiting.sort_by_key(|one| one.row);
        waiting
    }

    /// The newest `limit` rows of `project`'s requests as records, newest
    /// first: what is written of each, and whether a live request holds it.
    ///
    /// The rows are read first, and who holds them is looked at after. A
    /// request that was let go of between the two has written its last
    /// state meanwhile, and its row as it was read would then say that it
    /// waits with nothing holding it: "not on record", of a request whose
    /// outcome is on record. So when any request was let go of during a
    /// reading, the rows are read again, [`RECORD_TRIES`] times at most;
    /// after that this fails and gives no records. With no request let go
    /// of during the reading, a row that says `pending` and is held by
    /// nothing was let go of before the reading began: its last state was
    /// never written.
    pub async fn recent(&self, project: &str, limit: i64) -> Result<Vec<Record>> {
        type Row = (i64, String, String, String, String, String, Option<String>, Option<String>, String, Option<String>, Option<String>);
        for _ in 0..RECORD_TRIES {
            let let_go_before = self.live().let_go;
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT id, host, native_id, method, body, state, answer, sent, created_at, shown_at, answered_at
                 FROM driver_requests WHERE project = ? ORDER BY id DESC LIMIT ?",
            )
            .bind(project)
            .bind(limit)
            .fetch_all(self.db.pool())
            .await
            .context("reading the records of the Driver's requests")?;
            self.records_gate().await;
            let live = self.live();
            if live.let_go != let_go_before {
                continue;
            }
            return Ok(rows
                .into_iter()
                .map(|(row, host, native_id, method, body, state, answer, sent, created_at, shown_at, answered_at)| {
                    // The request this row was written for is on record under the host and the
                    // id of the wire the row names. Its row is this one, or, for the moment
                    // between its row's writing and its noting which row that is, not yet noted.
                    let held = live.entries.get(&(HostId(host), native_id)).is_some_and(|entry| entry.row == Some(row) || (entry.row.is_none() && state == "pending"));
                    Record { row, method, body, state, answer, sent, created_at, shown_at, answered_at, held }
                })
                .collect());
        }
        bail!("the Driver's requests changed while their records were read, {RECORD_TRIES} times over, so no record of them is given; the next reading may find them at rest")
    }

    /// The live request the row `row` was made for, if it still waits. A row
    /// is in this index from the moment its request waits to the moment the
    /// request is let go of, and under no other request ever: a row's id is
    /// never an earlier row's (`db.rs`).
    fn waiting_under<'a>(live: &'a mut Live, row: i64) -> Result<(&'a Key, &'a mut Entry), Refusal> {
        let Live { rows, entries, .. } = live;
        let key = rows.get(&row).ok_or(Refusal::NotWaiting)?;
        match entries.get_mut(key) {
            Some(entry) if matches!(entry.stage, Stage::Waiting { .. }) => Ok((key, entry)),
            _ => Err(Refusal::NotWaiting),
        }
    }

    /// The window's word that the request `row` is before the user: rendered
    /// in the panel of its project, in a window that is to be seen. From
    /// then on it waits for the user, however long. A word that comes after
    /// the time to show it is too late: the request is refused as unattended
    /// all the same.
    pub fn shown(&self, row: i64) -> Result<(), Refusal> {
        let project = {
            let mut live = self.live();
            let (key, entry) = Self::waiting_under(&mut live, row)?;
            if entry.shown_at.is_some() {
                return Ok(());
            }
            let Stage::Waiting { show_by } = entry.stage else { return Err(Refusal::NotWaiting) };
            if Instant::now() > show_by {
                let key = key.clone();
                live.settle(&key, Settled::Unattended);
                return Err(Refusal::TooLate);
            }
            entry.shown_at = Some(now());
            entry.tick.send_modify(|moved| *moved += 1);
            entry.project.clone()
        };
        self.changed(&project);
        Ok(())
    }

    /// The user's answer to the request `row`, from their click on it. It
    /// counts only for a request that waits and was shown, and only in a
    /// shape the request allows ([`check_answer`]); otherwise nothing
    /// changes, and the request waits on. The first answer settles it.
    pub fn answer(&self, row: i64, answer: &Value) -> Result<(), Refusal> {
        let mut live = self.live();
        let (key, entry) = Self::waiting_under(&mut live, row)?;
        if entry.shown_at.is_none() {
            return Err(Refusal::NotShown);
        }
        let checked = check_answer(&entry.method, &entry.body, answer).map_err(Refusal::Invalid)?;
        let key = key.clone();
        live.settle(&key, Settled::Answered(checked));
        Ok(())
    }

    /// Keep `host` for whoever runs it: the project stays held until what
    /// this returns is let go of ([`Kept::let_go`]), also when the host is
    /// closed and nothing of its requests is on record any more. The one
    /// who runs a host has work of its own (its process, its tasks), and
    /// the next host of the project must not begin beside it.
    pub fn keep(self: &Arc<Self>, host: &HostId) -> Kept {
        if let Some(open) = self.live().hosts.get_mut(host) {
            open.kept = true;
        }
        Kept { requests: Arc::clone(self), host: host.clone(), seen_out: false }
    }

    /// The host is ending, and why: nothing more arrives at it, and every
    /// request of it that is not settled is, as ended. Their own work writes
    /// that down and lets go of them ([`Self::drained`] waits for that).
    pub fn close_host(&self, host: &HostId, why: &str) {
        {
            let mut live = self.live();
            let kept = match live.hosts.get_mut(host) {
                Some(open) if open.closed.is_none() => {
                    open.closed = Some(why.to_string());
                    open.kept
                }
                _ => return,
            };
            let its: Vec<Key> = live.entries.keys().filter(|key| &key.0 == host).cloned().collect();
            for key in &its {
                live.settle(key, Settled::Ended(why.to_string()));
            }
            if its.is_empty() && !kept {
                live.hosts.remove(host);
            }
        }
        self.left.send_modify(|moved| *moved += 1);
    }

    /// Wait until `host` is closed and nothing of it is under way, `within`
    /// at most: every request of it has written its last state and was let
    /// go of, and whoever kept it has let go of it. `false`: not in that
    /// time, or the host is still open.
    pub async fn drained(&self, host: &HostId, within: Duration) -> bool {
        let mut left = self.left.subscribe();
        let until = Instant::now() + within;
        loop {
            {
                let live = self.live();
                let over = live.hosts.get(host).is_none_or(|open| open.closed.is_some() && !open.kept);
                if over && !live.entries.keys().any(|key| &key.0 == host) {
                    return true;
                }
            }
            if tokio::time::timeout_at(until, left.changed()).await.is_err() {
                return false;
            }
        }
    }

    /// Let go of a request: nothing more can settle it, be shown or
    /// answered. A closed host with nothing left is forgotten with it.
    fn finish(&self, key: &Key) {
        let waited = {
            let mut live = self.live();
            let Some(entry) = live.entries.remove(key) else { return };
            live.let_go += 1;
            let waited = entry.row.is_some_and(|row| live.rows.remove(&row).is_some());
            let host_is_over = live.hosts.get(&key.0).is_some_and(|open| open.closed.is_some() && !open.kept);
            if host_is_over && !live.entries.keys().any(|other| other.0 == key.0) {
                live.hosts.remove(&key.0);
            }
            waited.then_some(entry.project)
        };
        self.left.send_modify(|moved| *moved += 1);
        if let Some(project) = waited {
            self.changed(&project);
        }
    }

    /// Write a request's state as settled: into its row when it has one and
    /// the row still says "waiting"; as a row of its own when it never
    /// waited, which is the request's row from then on.
    async fn write_last(&self, key: &Key, request: &ServerRequest, state: &str, kept: &str, sent: Option<&str>) {
        let (row, shown_at, project) = match self.live().entries.get(key) {
            Some(entry) => (entry.row, entry.shown_at.clone(), Some(entry.project.clone())),
            None => (None, None, None),
        };
        let written = match row {
            _ if self.fails("before") => Err(anyhow::anyhow!("the test's failing write")),
            Some(row) => sqlx::query("UPDATE driver_requests SET state = ?, answer = ?, sent = ?, shown_at = ?, answered_at = ? WHERE id = ? AND state = 'pending'")
                .bind(state)
                .bind(kept)
                .bind(sent)
                .bind(shown_at)
                .bind(now())
                .bind(row)
                .execute(self.db.pool())
                .await
                .map(|_| ())
                .map_err(anyhow::Error::from),
            None => match self.insert(key, request, state, Some(kept), sent).await {
                Ok(row) => {
                    if let Some(entry) = self.live().entries.get_mut(key) {
                        entry.row = Some(row);
                    }
                    Ok(())
                }
                Err(failed) => Err(failed),
            },
        };
        if let Err(failed) = written {
            tracing::warn!(method = %request.method, state, "what became of a Driver's request could not be written down: {failed:#}");
            if let Some(project) = project {
                self.note_trouble(&project, format!("what became of a request ({}: {state}) could not be written down: {failed:#}", request.method));
            }
        }
    }

    /// Note what came of sending something for a request, in its row.
    async fn write_sent(&self, key: &Key, sent: &str) {
        let (row, project) = match self.live().entries.get(key) {
            Some(entry) => (entry.row, entry.project.clone()),
            None => return,
        };
        let Some(row) = row else { return };
        let written = match self.fails("after") {
            true => Err(anyhow::anyhow!("the test's failing write")),
            false => sqlx::query("UPDATE driver_requests SET sent = ? WHERE id = ?").bind(sent).bind(row).execute(self.db.pool()).await.map(|_| ()).map_err(anyhow::Error::from),
        };
        if let Err(failed) = written {
            tracing::warn!("what came of sending an answer of a Driver's request could not be written down: {failed:#}");
            self.note_trouble(&project, format!("whether an answer was queued for Codex could not be written down: {failed:#}"));
        }
    }

    /// A row for a live request.
    async fn insert(&self, key: &Key, request: &ServerRequest, state: &str, kept: Option<&str>, sent: Option<&str>) -> Result<i64> {
        let (project, shown_at) = match self.live().entries.get(key) {
            Some(entry) => (entry.project.clone(), entry.shown_at.clone()),
            None => bail!("the request is no longer on record"),
        };
        self.insert_as(&project, &key.0, request, state, kept, sent, shown_at.as_deref()).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_as(&self, project: &str, host: &HostId, request: &ServerRequest, state: &str, kept: Option<&str>, sent: Option<&str>, shown_at: Option<&str>) -> Result<i64> {
        let named = |field: &str| request.params.get(field).and_then(Value::as_str).map(str::to_string);
        let at = now();
        let row = sqlx::query(
            "INSERT INTO driver_requests (project, host, native_id, thread_id, turn_id, item_id, method, body, state, answer, sent, created_at, shown_at, answered_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(project)
        .bind(host.as_str())
        .bind(request.id.to_string())
        .bind(named("threadId"))
        .bind(named("turnId"))
        .bind(named("itemId"))
        .bind(&request.method)
        .bind(request.params.to_string())
        .bind(state)
        .bind(kept)
        .bind(sent)
        .bind(&at)
        .bind(shown_at)
        .bind((state != "pending").then_some(&at))
        .execute(self.db.pool())
        .await
        .context("writing a Driver's request down")?
        .last_insert_rowid();
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    const PROJECT: &str = "pilot";
    const COMMAND: &str = "item/commandExecution/requestApproval";
    const FILE_CHANGE: &str = "item/fileChange/requestApproval";
    const PERMISSIONS: &str = "item/permissions/requestApproval";
    const QUESTIONS: &str = "item/tool/requestUserInput";

    /// What was queued for Codex, in order. It can be told to refuse (the
    /// transport is closed), or to break once.
    #[derive(Default)]
    struct Sent {
        lines: Mutex<Vec<(Value, ServerAnswer)>>,
        refuses: AtomicBool,
        breaks_once: AtomicBool,
    }

    impl Reply for Sent {
        fn send<'a>(&'a self, id: &'a Value, answer: &'a ServerAnswer) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                if self.breaks_once.swap(false, Ordering::SeqCst) {
                    panic!("the way back to Codex broke");
                }
                if self.refuses.load(Ordering::SeqCst) {
                    anyhow::bail!("the app-server's stdin is closed");
                }
                self.lines.lock().unwrap().push((id.clone(), answer.clone()));
                Ok(())
            })
        }
    }

    impl Sent {
        fn all(&self) -> Vec<(Value, ServerAnswer)> {
            self.lines.lock().unwrap().clone()
        }
    }

    struct World {
        requests: Arc<Requests>,
        db: NativeDb,
        sent: Arc<Sent>,
    }

    async fn world(shown_within: Duration) -> World {
        let db = NativeDb::memory().await.unwrap();
        World { requests: Requests::pacing(db.clone(), shown_within), db, sent: Arc::default() }
    }

    /// A command approval as Codex 0.163.0 sends it, with every field its
    /// schema requires.
    fn command(id: Value, item: &str, command: &str, decisions: Option<Value>) -> ServerRequest {
        let mut params = json!({"threadId": "thr_1", "turnId": "turn_1", "itemId": item, "startedAtMs": 1_762_950_000_000u64,
            "command": command, "cwd": "/repo", "reason": "it reaches the remote"});
        if let Some(decisions) = decisions {
            params["availableDecisions"] = decisions;
        }
        ServerRequest { id, method: COMMAND.into(), params }
    }

    fn file_change(id: Value) -> ServerRequest {
        let params = json!({"threadId": "thr_1", "turnId": "turn_1", "itemId": "item_2", "startedAtMs": 1_762_950_000_000u64, "reason": null, "grantRoot": null});
        ServerRequest { id, method: FILE_CHANGE.into(), params }
    }

    fn permissions(id: Value) -> ServerRequest {
        let params = json!({"threadId": "thr_1", "turnId": "turn_1", "itemId": "item_3", "startedAtMs": 1_762_950_000_000u64, "cwd": "/repo",
            "reason": "it needs the network", "permissions": {"network": {"enabled": true}}});
        ServerRequest { id, method: PERMISSIONS.into(), params }
    }

    fn questions(id: Value, questions: Value) -> ServerRequest {
        let params = json!({"threadId": "thr_1", "turnId": "turn_1", "itemId": "item_4", "isBlocking": true, "questions": questions});
        ServerRequest { id, method: QUESTIONS.into(), params }
    }

    fn one_question() -> Value {
        json!([{"id": "q1", "header": "Branch", "question": "Which branch?", "isOther": false, "isSecret": false,
            "options": [{"label": "main", "description": "the default branch"}, {"label": "release", "description": "the release branch"}]}])
    }

    /// Put a request to the user as the host does: noted as it arrives, and
    /// worked on in a task of its own.
    fn put(w: &World, host: &HostId, request: ServerRequest) -> tokio::task::JoinHandle<Outcome> {
        assert_eq!(w.requests.arrived(host, &request), Arrival::Registered);
        let (requests, sent, host) = (Arc::clone(&w.requests), Arc::clone(&w.sent), host.clone());
        tokio::spawn(async move { requests.put_to_user(&host, &request, &*sent).await })
    }

    /// What the request's work came to. It ends in a moment or the test fails: no test waits on it for good.
    async fn ended(work: tokio::task::JoinHandle<Outcome>) -> Outcome {
        tokio::time::timeout(Duration::from_secs(5), work).await.expect("the request's work did not end").expect("the request's work broke")
    }

    async fn until(what: &str, mut holds: impl FnMut() -> bool) {
        for _ in 0..600 {
            if holds() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("it never came to this: {what}");
    }

    /// The requests that wait, once there are `many`.
    async fn waiting(w: &World, many: usize) -> Vec<PendingView> {
        until(&format!("{many} waiting"), || w.requests.pending(PROJECT).len() == many).await;
        w.requests.pending(PROJECT)
    }

    async fn the_one_waiting(w: &World) -> PendingView {
        waiting(w, 1).await.remove(0)
    }

    /// A row as it is written.
    #[derive(Debug, Clone, PartialEq)]
    struct Row {
        id: i64,
        project: String,
        host: String,
        native_id: String,
        method: String,
        state: String,
        answer: Option<String>,
        sent: Option<String>,
        shown: bool,
        ids: (Option<String>, Option<String>, Option<String>),
    }

    async fn rows(w: &World) -> Vec<Row> {
        use sqlx::Row as _;
        sqlx::query("SELECT id, project, host, native_id, method, state, answer, sent, shown_at, thread_id, turn_id, item_id FROM driver_requests ORDER BY id")
            .fetch_all(w.db.pool())
            .await
            .unwrap()
            .into_iter()
            .map(|r| Row {
                id: r.get("id"),
                project: r.get("project"),
                host: r.get("host"),
                native_id: r.get("native_id"),
                method: r.get("method"),
                state: r.get("state"),
                answer: r.get("answer"),
                sent: r.get("sent"),
                shown: r.get::<Option<String>, _>("shown_at").is_some(),
                ids: (r.get("thread_id"), r.get("turn_id"), r.get("item_id")),
            })
            .collect()
    }

    async fn row(w: &World, id: i64) -> Row {
        rows(w).await.into_iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no row {id}"))
    }

    fn accept() -> Value {
        json!({"decision": "accept"})
    }

    /// A request for the user waits for them. It is shown as Codex sent it,
    /// an answer before it was shown is no answer, and Codex is sent the
    /// user's answer, under the id as it came, and nothing else.
    #[tokio::test]
    async fn a_request_for_the_user_waits_for_them_and_codex_is_sent_only_their_answer() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let mut changes = w.requests.changes();
        let request = command(json!(7), "item_1", "git push origin main", Some(json!(["accept", "decline", "cancel"])));
        let work = put(&w, &host, request.clone());
        let one = the_one_waiting(&w).await;
        assert_eq!((one.method.as_str(), &one.body, one.shown), (COMMAND, &request.params, false));
        let told = tokio::time::timeout(Duration::from_secs(2), changes.recv()).await.expect("nobody was told that a request waits").unwrap();
        assert_eq!(told, Changed { project: PROJECT.into() });
        let written = row(&w, one.row).await;
        assert_eq!((written.state.as_str(), written.native_id.as_str(), written.host.as_str(), written.project.as_str()), ("pending", "7", host.as_str(), PROJECT));
        assert_eq!(written.ids, (Some("thr_1".into()), Some("turn_1".into()), Some("item_1".into())));

        assert_eq!(w.requests.answer(one.row, &accept()), Err(Refusal::NotShown));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(w.sent.all().is_empty() && !work.is_finished(), "something was sent, or the request was let go of, before the user answered");

        assert_eq!(w.requests.shown(one.row), Ok(()));
        assert!(w.requests.pending(PROJECT)[0].shown);
        // It waits for the user: counted, for whoever shows that at a glance.
        assert_eq!(w.requests.waiting_in_all(), 1);
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(7), ServerAnswer::Result(accept()))]);
        let written = row(&w, one.row).await;
        assert_eq!(
            (written.state.as_str(), written.answer.as_deref(), written.sent.as_deref(), written.shown),
            ("answered_by_user", Some(r#"{"decision":"accept"}"#), Some("queued"), true)
        );
        assert!(w.requests.pending(PROJECT).is_empty());
        assert_eq!(w.requests.waiting_in_all(), 0, "an answered request was still counted as waiting");
        assert_eq!(w.requests.trouble(PROJECT), None);
    }

    /// Nobody is shown the request in time: Codex is told so in so many
    /// words, as an error and never as the user's refusal, and what the
    /// window says afterwards changes nothing.
    #[tokio::test]
    async fn a_request_nobody_is_shown_in_time_is_refused_in_so_many_words() {
        let w = world(Duration::from_millis(150)).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, questions(json!("q-1"), one_question()));
        let one = the_one_waiting(&w).await;
        assert_eq!(ended(work).await, Outcome::Unattended);
        assert_eq!(w.sent.all(), [(json!("q-1"), ServerAnswer::Error { code: -32000, message: UNATTENDED.into() })]);
        let written = row(&w, one.row).await;
        assert_eq!(
            (written.state.as_str(), written.answer.as_deref(), written.sent.as_deref(), written.shown, written.native_id.as_str()),
            ("refused_unattended", Some(UNATTENDED), Some("queued"), false, "\"q-1\"")
        );
        assert_eq!(w.requests.shown(one.row), Err(Refusal::NotWaiting));
        assert_eq!(w.requests.answer(one.row, &json!({"answers": {"q1": {"answers": ["main"]}}})), Err(Refusal::NotWaiting));
        assert_eq!(w.sent.all().len(), 1);
        assert!(w.requests.pending(PROJECT).is_empty());
    }

    /// A request that was shown in time waits for the user, however long:
    /// the time to show it runs out behind it, once, and changes nothing.
    #[tokio::test]
    async fn a_request_that_was_shown_in_time_waits_on_when_that_time_is_up() {
        let w = world(Duration::from_millis(150)).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!work.is_finished() && w.sent.all().is_empty(), "a request that was shown in time was refused as unattended");
        assert_eq!(w.requests.pending(PROJECT).len(), 1);
        assert_eq!(w.requests.times_up.load(Ordering::SeqCst), 1, "the time to show it ran out more than once");
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
    }

    /// The time to show a request is up, and the window's word that it is
    /// shown comes before the request's own work has noticed: it is too
    /// late all the same.
    #[tokio::test]
    async fn being_shown_after_the_time_is_up_keeps_nothing() {
        let w = world(Duration::from_millis(300)).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        // Nothing else gets to run meanwhile: this test's one thread sleeps.
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(w.requests.shown(one.row), Err(Refusal::TooLate));
        assert_eq!(ended(work).await, Outcome::Unattended);
        assert_eq!(row(&w, one.row).await.state, "refused_unattended");
    }

    /// Codex clears a request while it is before the user (its turn ended,
    /// or was interrupted). It is withdrawn, nothing is sent, and a click
    /// that comes afterwards does nothing. A clearing under the same digits
    /// as another type of id is another request's.
    #[tokio::test]
    async fn a_request_codex_clears_is_withdrawn_and_a_late_click_does_nothing() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, command(json!(7), "item_1", "git push", None));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        w.requests.resolved(&host, &json!("7"), Some("thr_1"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(w.requests.pending(PROJECT).len(), 1, "a clearing of \"7\" took the request 7");

        w.requests.resolved(&host, &json!(7), Some("thr_1"));
        assert_eq!(ended(work).await, Outcome::Cleared);
        assert!(w.sent.all().is_empty(), "something was sent for a request Codex had cleared");
        let written = row(&w, one.row).await;
        assert_eq!((written.state.as_str(), written.sent.as_deref()), ("withdrawn", None));
        assert!(written.answer.as_deref().is_some_and(|why| why.contains("Codex cleared")), "{written:?}");
        assert_eq!(w.requests.answer(one.row, &accept()), Err(Refusal::NotWaiting));
        w.requests.resolved(&host, &json!(7), Some("thr_1"));
        assert!(w.sent.all().is_empty() && w.requests.pending(PROJECT).is_empty());
    }

    /// Codex's word that a request is resolved comes while the request's row
    /// is being written: the reader notes requests and clearings in the
    /// order they come, and the row is the work of a task of its own. The
    /// request never waits: it is not offered to the user, nothing is sent,
    /// and its row ends as withdrawn.
    #[tokio::test]
    async fn a_request_cleared_while_its_row_is_being_written_never_waits() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        let mut changes = w.requests.changes();
        let work = put(&w, &host, command(json!(7), "item_1", "git push", None));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rows(&w).await.is_empty() && w.requests.pending(PROJECT).is_empty());

        w.requests.resolved(&host, &json!(7), Some("thr_1"));
        // Its row is written now, and then its row's last state.
        gate.add_permits(1);
        until("its row", || w.requests.pending(PROJECT).is_empty() && gate.available_permits() == 0).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(w.requests.pending(PROJECT).is_empty(), "a request Codex had cleared was offered to the user");
        gate.add_permits(1);
        assert_eq!(ended(work).await, Outcome::Cleared);
        let all = rows(&w).await;
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].state.as_str(), all[0].native_id.as_str(), all[0].sent.as_deref()), ("withdrawn", "7", None));
        assert!(w.sent.all().is_empty() && w.requests.pending(PROJECT).is_empty());
        assert!(changes.try_recv().is_err(), "a request that never waited was announced as waiting");
        assert_eq!(w.requests.answer(all[0].id, &accept()), Err(Refusal::NotWaiting));
    }

    /// The clearing comes before the request's work has begun at all. Its
    /// one row is written as withdrawn at once: it never says "waiting".
    #[tokio::test]
    async fn a_request_cleared_before_its_work_begins_is_written_down_as_withdrawn() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let request = command(json!("call-9"), "item_1", "git push", None);
        assert_eq!(w.requests.arrived(&host, &request), Arrival::Registered);
        w.requests.resolved(&host, &json!("call-9"), Some("thr_1"));
        // Every write of a row would wait here, and only one is let through.
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        assert_eq!(w.requests.put_to_user(&host, &request, &*w.sent).await, Outcome::Cleared);
        let all = rows(&w).await;
        assert_eq!((all.len(), all[0].state.as_str(), all[0].native_id.as_str()), (1, "withdrawn", "\"call-9\""));
        assert!(w.sent.all().is_empty());
    }

    /// Two requests of one item of a turn are two requests: each is
    /// answered under its own id, and an answer to one leaves the other.
    #[tokio::test]
    async fn two_requests_of_one_item_are_two_requests() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let first = put(&w, &host, command(json!(7), "item_1", "git push", None));
        let second = put(&w, &host, command(json!(8), "item_1", "git fetch", None));
        let both = waiting(&w, 2).await;
        let of = |command: &str| both.iter().find(|one| one.body["command"] == command).unwrap().row;
        for one in &both {
            assert_eq!(w.requests.shown(one.row), Ok(()));
        }
        assert_eq!(w.requests.answer(of("git fetch"), &json!({"decision": "decline"})), Ok(()));
        assert_eq!(ended(second).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(8), ServerAnswer::Result(json!({"decision": "decline"})))]);
        assert_eq!(w.requests.pending(PROJECT).len(), 1);
        assert_eq!(row(&w, of("git push")).await.state, "pending");

        assert_eq!(w.requests.answer(of("git push"), &accept()), Ok(()));
        assert_eq!(ended(first).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all()[1], (json!(7), ServerAnswer::Result(accept())));
    }

    /// A later host of the project is given the same ids again, as a number
    /// and as a string. A row of the earlier host is no way to either: a
    /// click on it does nothing, and it stays the earlier host's.
    #[tokio::test]
    async fn an_earlier_hosts_row_cannot_answer_a_later_hosts_request_under_the_same_id() {
        let w = world(SHOWN_WITHIN).await;
        let earlier = w.requests.open_host(PROJECT).await.unwrap();
        let old_work = put(&w, &earlier, command(json!(7), "item_1", "git push", None));
        let old = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(old.row), Ok(()));
        w.requests.close_host(&earlier, "the Driver was started again");
        assert_eq!(ended(old_work).await, Outcome::Ended);
        assert!(w.requests.drained(&earlier, Duration::from_secs(2)).await);

        let later = w.requests.open_host(PROJECT).await.unwrap();
        assert_ne!(later, earlier);
        let as_number = put(&w, &later, command(json!(7), "item_1", "git fetch", None));
        let as_string = put(&w, &later, command(json!("7"), "item_1", "git status", None));
        let both = waiting(&w, 2).await;
        assert!(both.iter().all(|one| one.row != old.row), "a later request took an earlier row");

        assert_eq!(w.requests.shown(old.row), Err(Refusal::NotWaiting));
        assert_eq!(w.requests.answer(old.row, &accept()), Err(Refusal::NotWaiting));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(w.sent.all().is_empty() && w.requests.pending(PROJECT).len() == 2);
        assert_eq!(w.requests.waiting_in_all(), 2, "a withdrawn request was counted, or a waiting one was not");
        let old_row = row(&w, old.row).await;
        assert_eq!((old_row.state.as_str(), old_row.host.as_str()), ("withdrawn", earlier.as_str()));

        let of = |command: &str| both.iter().find(|one| one.body["command"] == command).unwrap().row;
        for one in &both {
            assert_eq!(w.requests.shown(one.row), Ok(()));
        }
        assert_eq!(w.requests.answer(of("git status"), &json!({"decision": "cancel"})), Ok(()));
        assert_eq!(ended(as_string).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!("7"), ServerAnswer::Result(json!({"decision": "cancel"})))]);
        assert_eq!(w.requests.answer(of("git fetch"), &accept()), Ok(()));
        assert_eq!(ended(as_number).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all()[1], (json!(7), ServerAnswer::Result(accept())));
        assert_eq!(row(&w, of("git fetch")).await.host, later.as_str());
    }

    /// Only the first answer counts: a second click sends nothing, and what
    /// settled the request stays what settled it.
    #[tokio::test]
    async fn only_the_first_answer_counts() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(3)));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(w.requests.answer(one.row, &json!({"decision": "decline"})), Err(Refusal::NotWaiting));
        // Nor does Codex's word that the request is resolved take the answer back.
        w.requests.resolved(&host, &json!(3), Some("thr_1"));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(3), ServerAnswer::Result(accept()))]);
        assert_eq!(row(&w, one.row).await.answer.as_deref(), Some(r#"{"decision":"accept"}"#));
    }

    /// The user's answer and Codex's clearing at the same moment settle a
    /// request once: either the answer was taken and is the one thing sent,
    /// or it was refused and nothing is sent. Never both, never neither.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_answer_and_a_clearing_at_once_settle_a_request_once() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let (mut answered, mut cleared) = (0, 0);
        for n in 0..60u64 {
            let work = put(&w, &host, command(json!(n), "item_1", "git push", None));
            let one = the_one_waiting(&w).await;
            assert_eq!(w.requests.shown(one.row), Ok(()));
            let before = w.sent.all().len();
            let start = Arc::new(std::sync::Barrier::new(2));
            let (requests, at) = (Arc::clone(&w.requests), Arc::clone(&start));
            let click = std::thread::spawn(move || {
                at.wait();
                requests.answer(one.row, &accept())
            });
            let (requests, at, cleared_host) = (Arc::clone(&w.requests), Arc::clone(&start), host.clone());
            let clear = std::thread::spawn(move || {
                at.wait();
                requests.resolved(&cleared_host, &json!(n), Some("thr_1"));
            });
            let taken = click.join().unwrap();
            clear.join().unwrap();
            let outcome = ended(work).await;
            let sent = w.sent.all().len() - before;
            let state = row(&w, one.row).await.state;
            match taken {
                Ok(()) => {
                    answered += 1;
                    assert_eq!((outcome, sent, state.as_str()), (Outcome::Answered { queued: true }, 1, "answered_by_user"), "request {n}");
                }
                Err(refused) => {
                    cleared += 1;
                    assert_eq!(refused, Refusal::NotWaiting, "request {n}");
                    assert_eq!((outcome, sent, state.as_str()), (Outcome::Cleared, 0, "withdrawn"), "request {n}");
                }
            }
        }
        assert_eq!(answered + cleared, 60);
    }

    /// Being shown and the time running out at the same moment settle a
    /// request once: either it was shown in time and waits for the user, or
    /// it was not and Codex is told so once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn being_shown_and_the_time_running_out_at_once_settle_a_request_once() {
        let w = world(Duration::from_millis(25)).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        for n in 0..40u64 {
            let before = w.sent.all().len();
            let work = put(&w, &host, file_change(json!(n)));
            let one = the_one_waiting(&w).await;
            tokio::time::sleep(Duration::from_millis(20 + n % 10)).await;
            match w.requests.shown(one.row) {
                Ok(()) => {
                    // In time: it waits for the user, however long.
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    assert!(!work.is_finished() && w.sent.all().len() == before, "request {n} was shown in time and was refused all the same");
                    assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
                    assert_eq!(ended(work).await, Outcome::Answered { queued: true });
                    assert_eq!(w.sent.all().len(), before + 1);
                }
                Err(refused) => {
                    assert!(matches!(refused, Refusal::TooLate | Refusal::NotWaiting), "request {n}: {refused:?}");
                    assert_eq!(ended(work).await, Outcome::Unattended, "request {n}");
                    assert_eq!(w.sent.all().len(), before + 1, "request {n}");
                    assert_eq!(w.requests.answer(one.row, &accept()), Err(Refusal::NotWaiting));
                }
            }
        }
    }

    /// The host is closed while a request is before the user. The wait is
    /// let go of at once, nothing is sent, why is written down, nothing new
    /// arrives at the host, and the host is seen to be done.
    #[tokio::test]
    async fn closing_the_host_frees_a_request_that_was_shown_and_says_why() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let shown = put(&w, &host, command(json!(1), "item_1", "git push", None));
        let unseen = put(&w, &host, command(json!(2), "item_1", "git fetch", None));
        let both = waiting(&w, 2).await;
        let pushed = both.iter().find(|one| one.body["command"] == "git push").unwrap().row;
        assert_eq!(w.requests.shown(pushed), Ok(()));
        assert!(!w.requests.drained(&host, Duration::from_millis(50)).await, "a host with requests waiting was called done");

        w.requests.close_host(&host, "bot-hq is closing");
        assert_eq!((ended(shown).await, ended(unseen).await), (Outcome::Ended, Outcome::Ended));
        assert!(w.requests.drained(&host, Duration::from_secs(2)).await);
        assert!(w.sent.all().is_empty());
        for written in rows(&w).await {
            assert_eq!((written.state.as_str(), written.answer.as_deref(), written.sent.as_deref()), ("withdrawn", Some("bot-hq is closing"), None));
        }
        assert!(w.requests.pending(PROJECT).is_empty());
        assert_eq!(w.requests.arrived(&host, &file_change(json!(3))), Arrival::HostGone);
        assert_eq!(w.requests.answer(pushed, &accept()), Err(Refusal::NotWaiting));
    }

    /// An answer the request does not allow settles nothing: the request
    /// waits on, nothing is sent, and the right answer still counts.
    #[tokio::test]
    async fn an_answer_the_request_does_not_allow_leaves_it_waiting() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, command(json!(7), "item_1", "git push", Some(json!(["accept", "decline"]))));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        for not_allowed in [json!({"decision": "acceptForSession"}), json!({"decision": "accept", "extra": true}), json!("accept"), json!({})] {
            assert!(matches!(w.requests.answer(one.row, &not_allowed), Err(Refusal::Invalid(_))), "{not_allowed}");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(w.sent.all().is_empty() && w.requests.pending(PROJECT).len() == 1 && !work.is_finished());
        assert_eq!(row(&w, one.row).await.state, "pending");
        assert_eq!(w.requests.answer(one.row, &json!({"decision": "decline"})), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
    }

    /// What a command approval offers is read exactly: no list (absent or
    /// null) means the four plain decisions; a list means its entries and
    /// no others, a structured one only as it was offered; an empty list
    /// offers nothing.
    #[test]
    fn what_a_command_approval_offers_is_read_exactly() {
        let ok = |body: &Value, answer: Value| check_answer(COMMAND, body, &answer).is_ok();
        for no_list in [command(json!(1), "i", "c", None).params, command(json!(1), "i", "c", Some(Value::Null)).params] {
            for plain in ["accept", "acceptForSession", "decline", "cancel"] {
                assert!(ok(&no_list, json!({"decision": plain})), "{plain}");
            }
            assert!(!ok(&no_list, json!({"decision": "approved"})));
            assert!(!ok(&no_list, json!({"decision": {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["git", "push"]}}})), "a structured decision that was not offered");
            assert_eq!(answerable(COMMAND, &no_list), Ok(()));
        }
        let amendment = json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["git", "push"]}});
        let listed = command(json!(1), "i", "c", Some(json!(["accept", amendment, "cancel"]))).params;
        assert!(ok(&listed, json!({"decision": "accept"})) && ok(&listed, json!({"decision": "cancel"})));
        assert!(ok(&listed, json!({"decision": amendment})));
        assert!(!ok(&listed, json!({"decision": "decline"})), "a plain decision the list does not offer");
        assert!(!ok(&listed, json!({"decision": {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["git"]}}})), "another amendment than the one offered");
        assert!(!ok(&listed, json!({"decision": "accept", "decisions": ["decline"]})));

        let empty = command(json!(1), "i", "c", Some(json!([]))).params;
        assert!(answerable(COMMAND, &empty).is_err(), "an empty list was taken to offer the plain decisions");
        assert!(!ok(&empty, json!({"decision": "accept"})));
        assert!(answerable(COMMAND, &command(json!(1), "i", "c", Some(json!("accept"))).params).is_err(), "a list that is no list");

        // A change to files has its own four, and no list.
        let change = file_change(json!(1)).params;
        for plain in ["accept", "acceptForSession", "decline", "cancel"] {
            assert!(check_answer(FILE_CHANGE, &change, &json!({"decision": plain})).is_ok(), "{plain}");
        }
        assert!(check_answer(FILE_CHANGE, &change, &json!({"decision": amendment})).is_err());
        assert!(check_answer(FILE_CHANGE, &change, &json!({"decision": "approved"})).is_err());
        assert_eq!(answerable(FILE_CHANGE, &change), Ok(()));
    }

    /// Permissions are granted as they were asked or not at all, for the
    /// turn unless the answer itself says for the session.
    #[test]
    fn permissions_are_all_or_nothing_and_a_grant_for_the_session_has_to_be_said() {
        let body = permissions(json!(1)).params;
        let ok = |answer: Value| check_answer(PERMISSIONS, &body, &answer);
        let asked = json!({"network": {"enabled": true}});
        assert_eq!(ok(json!({"permissions": asked})).unwrap().send, json!({"permissions": asked, "scope": "turn"}), "no scope said is the turn's");
        assert_eq!(ok(json!({"permissions": asked, "scope": "turn"})).unwrap().send["scope"], "turn");
        assert_eq!(ok(json!({"permissions": asked, "scope": "session"})).unwrap().send["scope"], "session");
        assert_eq!(ok(json!({"permissions": {}})).unwrap().send, json!({"permissions": {}, "scope": "turn"}));
        for not_allowed in [
            json!({"permissions": {"network": {"enabled": false}}}),
            json!({"permissions": {"network": {"enabled": true}, "fileSystem": {"write": ["/"]}}}),
            json!({"permissions": asked, "scope": "forever"}),
            json!({"permissions": asked, "strictAutoReview": true}),
            json!({"scope": "turn"}),
            json!({}),
        ] {
            assert!(ok(not_allowed.clone()).is_err(), "{not_allowed}");
        }
        assert_eq!(answerable(PERMISSIONS, &body), Ok(()));
        assert!(answerable(PERMISSIONS, &json!({"permissions": "all"})).is_err());
    }

    /// Answers to questions name exactly the questions asked, each with
    /// something said; where options are given and nothing else is allowed,
    /// an answer is one of them.
    #[test]
    fn answers_name_exactly_the_questions_that_were_asked() {
        let two = json!([
            {"id": "q1", "header": "Branch", "question": "Which branch?", "isOther": false, "isSecret": false, "options": [{"label": "main", "description": "d"}, {"label": "release", "description": "d"}]},
            {"id": "q2", "header": "Why", "question": "Why now?", "isOther": true, "isSecret": false, "options": [{"label": "it is due", "description": "d"}]},
            {"id": "q3", "header": "Note", "question": "Anything else?"}
        ]);
        let body = questions(json!(1), two).params;
        let ok = |answer: Value| check_answer(QUESTIONS, &body, &answer).is_ok();
        let said = |q1: Value, q2: Value, q3: Value| json!({"answers": {"q1": {"answers": q1}, "q2": {"answers": q2}, "q3": {"answers": q3}}});
        assert!(ok(said(json!(["main"]), json!(["it is due"]), json!(["no"]))));
        assert!(ok(said(json!(["release"]), json!(["because of the freeze"]), json!(["no", "really"]))), "free text where other is allowed, and where no options are given");
        assert!(!ok(said(json!(["develop"]), json!(["x"]), json!(["x"]))), "an answer that is none of the options");
        assert!(!ok(said(json!([]), json!(["x"]), json!(["x"]))), "nothing said to a question");
        assert!(!ok(said(json!(["main"]), json!([""]), json!(["x"]))), "an empty answer");
        assert!(!ok(said(json!(["main"]), json!([7]), json!(["x"]))), "an answer that is no text");
        assert!(!ok(json!({"answers": {"q1": {"answers": ["main"]}, "q2": {"answers": ["x"]}}})), "a question left out");
        assert!(!ok(json!({"answers": {"q1": {"answers": ["main"]}, "q2": {"answers": ["x"]}, "q3": {"answers": ["x"]}, "q4": {"answers": ["x"]}}})), "a question that was not asked");
        assert!(!ok(json!({"answers": {"q1": {"answers": ["main"], "note": "x"}, "q2": {"answers": ["x"]}, "q3": {"answers": ["x"]}}})));
        assert!(!ok(json!({"answers": {"q1": {"answers": ["main"]}, "q2": {"answers": ["x"]}, "q3": {"answers": ["x"]}}, "more": 1})));
        assert_eq!(answerable(QUESTIONS, &body), Ok(()));

        // Questions that cannot be told apart, or none at all, are not put to the user.
        let twice = questions(json!(1), json!([{"id": "q1", "header": "a", "question": "a"}, {"id": "q1", "header": "b", "question": "b"}])).params;
        assert!(answerable(QUESTIONS, &twice).is_err());
        assert!(answerable(QUESTIONS, &questions(json!(1), json!([])).params).is_err());
        assert!(answerable(QUESTIONS, &questions(json!(1), json!([{"header": "a", "question": "a"}])).params).is_err(), "a question with no id");
        assert!(answerable(QUESTIONS, &json!({"questions": "which?"})).is_err());
    }

    /// An answer to a question Codex marked secret is sent to Codex, and is
    /// not kept: the row holds a mark in its place, and the other answers.
    #[tokio::test]
    async fn a_secret_answer_is_sent_and_not_kept() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let asked = json!([
            {"id": "token", "header": "Token", "question": "The deploy token?", "isOther": true, "isSecret": true},
            {"id": "env", "header": "Where", "question": "Which environment?", "isOther": true, "isSecret": false}
        ]);
        let work = put(&w, &host, questions(json!(5), asked));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        let answer = json!({"answers": {"token": {"answers": ["s3cr3t-value"]}, "env": {"answers": ["staging"]}}});
        assert_eq!(w.requests.answer(one.row, &answer), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(5), ServerAnswer::Result(answer))]);
        let written = row(&w, one.row).await;
        let kept = written.answer.unwrap();
        assert!(!kept.contains("s3cr3t-value"), "the secret was kept: {kept}");
        assert!(kept.contains("staging") && kept.contains("not kept"), "{kept}");
        assert_eq!(written.state, "answered_by_user");
    }

    /// A method the host does not support is refused as that, and written
    /// down. So is a request that offers the user nothing to pick: it is
    /// never put to them.
    #[tokio::test]
    async fn what_the_host_does_not_support_is_refused_and_written_down() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let elicitation = ServerRequest { id: json!(11), method: "mcpServer/elicitation/request".into(), params: json!({"serverName": "x", "message": "which?"}) };
        assert_eq!(w.requests.arrived(&host, &elicitation), Arrival::Registered);
        let why = "bot-hq's Driver does not support mcpServer/elicitation/request";
        assert_eq!(w.requests.unsupported(&host, &elicitation, &*w.sent, why).await, Outcome::Unsupported);
        assert_eq!(w.sent.all(), [(json!(11), ServerAnswer::Error { code: -32601, message: why.into() })]);

        let nothing_to_pick = command(json!(12), "item_1", "git push", Some(json!([])));
        assert_eq!(ended(put(&w, &host, nothing_to_pick)).await, Outcome::Unsupported);
        let (id, answer) = w.sent.all().remove(1);
        assert_eq!(id, json!(12));
        assert!(matches!(&answer, ServerAnswer::Error { code: -32601, message } if message.contains("offers no decision")), "{answer:?}");

        let all = rows(&w).await;
        assert_eq!(all.iter().map(|r| (r.state.as_str(), r.native_id.as_str(), r.sent.as_deref())).collect::<Vec<_>>(), [("unsupported", "11", Some("queued")), ("unsupported", "12", Some("queued"))]);
        assert_eq!(all[0].answer.as_deref(), Some(why));
        assert!(w.requests.pending(PROJECT).is_empty());
        assert!(w.requests.drained(&host, Duration::from_millis(50)).await == false, "an open host with nothing under way is not a host that is done");
    }

    /// A second request under an id that is still live takes nothing from
    /// the first: it is written down as what it is, nothing is sent for it,
    /// and the first is answered as before.
    #[tokio::test]
    async fn a_second_request_under_a_live_id_takes_nothing_from_the_first() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, command(json!(7), "item_1", "git push", None));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        let again = command(json!(7), "item_9", "rm -rf build", None);
        assert_eq!(w.requests.arrived(&host, &again), Arrival::Duplicate);
        w.requests.duplicate(&host, &again).await;
        assert!(w.sent.all().is_empty());
        assert_eq!(w.requests.pending(PROJECT), [PendingView { row: one.row, method: COMMAND.into(), body: one.body.clone(), shown: true }]);
        let all = rows(&w).await;
        assert_eq!((all.len(), all[1].state.as_str(), all[1].sent.as_deref()), (2, "unsupported", None));
        assert!(all[1].answer.as_deref().is_some_and(|why| why.contains("still waiting")), "{:?}", all[1]);

        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(7), ServerAnswer::Result(accept()))]);
    }

    /// The work on a request fails while it waits: Codex is told that the
    /// host could not handle it, once, and the row says so. Nothing is
    /// answered in the user's name, and a click afterwards does nothing.
    #[tokio::test]
    async fn work_that_fails_is_answered_for_once_and_not_in_the_users_name() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let request = questions(json!(7), one_question());
        let work = put(&w, &host, request.clone());
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        // The work is ended under it, as a failure of its task would.
        work.abort();
        let _ = work.await;
        assert_eq!(w.requests.task_failed(&host, &request, &*w.sent).await, Outcome::Failed);
        let sent = w.sent.all();
        assert_eq!(sent.len(), 1);
        assert!(matches!(&sent[0], (id, ServerAnswer::Error { code: -32603, message }) if *id == json!(7) && message.contains("could not handle") && message.contains("Nothing was answered in the user's name")), "{sent:?}");
        let written = row(&w, one.row).await;
        assert_eq!((written.state.as_str(), written.sent.as_deref()), ("unsupported", Some("queued")));
        assert_eq!(w.requests.answer(one.row, &json!({"answers": {"q1": {"answers": ["main"]}}})), Err(Refusal::NotWaiting));
        // Said again, it says nothing more.
        assert_eq!(w.requests.task_failed(&host, &request, &*w.sent).await, Outcome::Failed);
        assert_eq!(w.sent.all().len(), 1);
        assert!(w.requests.pending(PROJECT).is_empty());

        // A request whose work failed before it had a row is written down too.
        let early = command(json!(8), "item_1", "git push", None);
        assert_eq!(w.requests.arrived(&host, &early), Arrival::Registered);
        assert_eq!(w.requests.task_failed(&host, &early, &*w.sent).await, Outcome::Failed);
        assert_eq!(w.sent.all().len(), 2);
        let all = rows(&w).await;
        assert_eq!((all.len(), all[1].state.as_str(), all[1].native_id.as_str()), (2, "unsupported", "8"));
    }

    /// A failure after the request was settled says nothing more to Codex:
    /// not after its answer went out, and not after Codex cleared it.
    #[tokio::test]
    async fn work_that_fails_after_a_request_is_settled_sends_nothing_more() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let answered = file_change(json!(1));
        let work = put(&w, &host, answered.clone());
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.requests.task_failed(&host, &answered, &*w.sent).await, Outcome::Failed);
        assert_eq!(w.sent.all(), [(json!(1), ServerAnswer::Result(accept()))]);
        assert_eq!(row(&w, one.row).await.state, "answered_by_user");

        // Cleared by Codex, and then its work fails before it has written anything.
        let cleared = command(json!(2), "item_1", "git push", None);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        let work = put(&w, &host, cleared.clone());
        tokio::time::sleep(Duration::from_millis(30)).await;
        w.requests.resolved(&host, &json!(2), Some("thr_1"));
        work.abort();
        let _ = work.await;
        assert_eq!(w.requests.task_failed(&host, &cleared, &*w.sent).await, Outcome::Failed);
        assert_eq!(w.sent.all().len(), 1, "something was sent for a request Codex had cleared");
        let all = rows(&w).await;
        assert_eq!((all.len(), all[1].state.as_str(), all[1].sent.as_deref()), (2, "withdrawn", None));
    }

    /// The user's answer went out, and the work failed before it had written
    /// that down. Nothing more is sent: Codex has its answer. The row says
    /// what was sent.
    #[tokio::test]
    async fn work_that_fails_after_the_answer_went_out_sends_nothing_more_and_writes_it_down() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let request = file_change(json!(6));
        let work = put(&w, &host, request.clone());
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        // The write before the send is let through; the one after it is held back, and the
        // work is ended while it waits there.
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        until("the answer went out", || w.sent.all().len() == 1).await;
        work.abort();
        let _ = work.await;
        let left = row(&w, one.row).await;
        assert_eq!((left.state.as_str(), left.sent.as_deref()), ("answered_by_user", Some("sending")));

        assert_eq!(w.requests.task_failed(&host, &request, &*w.sent).await, Outcome::Failed);
        assert_eq!(w.sent.all(), [(json!(6), ServerAnswer::Result(accept()))], "something more was sent after the user's answer had gone out");
        let written = row(&w, one.row).await;
        assert_eq!((written.state.as_str(), written.answer.as_deref(), written.sent.as_deref()), ("answered_by_user", Some(r#"{"decision":"accept"}"#), Some("queued")));
        assert!(w.requests.pending(PROJECT).is_empty());
    }

    /// The user answered, and the work failed before the answer went out.
    /// Codex is told once that the host could not handle the request, and
    /// the row says that the user's answer was not sent.
    #[tokio::test]
    async fn work_that_fails_between_the_users_answer_and_its_sending_says_so() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let request = file_change(json!(4));
        let work = put(&w, &host, request.clone());
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        w.sent.breaks_once.store(true, Ordering::SeqCst);
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert!(tokio::time::timeout(Duration::from_secs(5), work).await.expect("the request's work did not end").is_err(), "the work did not fail");
        assert_eq!(w.requests.task_failed(&host, &request, &*w.sent).await, Outcome::Failed);
        let sent = w.sent.all();
        assert!(matches!(&sent[..], [(id, ServerAnswer::Error { code: -32603, .. })] if *id == json!(4)), "{sent:?}");
        let written = row(&w, one.row).await;
        assert_eq!(written.state, "answered_by_user");
        // What is written says what is known: the answer did not go out, and what went in its
        // place was queued. Not that Codex was told anything.
        assert_eq!(
            written.sent.as_deref(),
            Some("not sent: bot-hq failed after the answer was given; the word that the host could not handle the request, sent in its place, was queued")
        );
        assert!(w.requests.drained(&host, Duration::from_millis(50)).await == false && w.requests.pending(PROJECT).is_empty());
    }

    /// An answer that could not be queued is written down as that: the user
    /// did answer, and Codex was not sent it.
    #[tokio::test]
    async fn an_answer_that_could_not_be_queued_is_written_down_as_that() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        w.sent.refuses.store(true, Ordering::SeqCst);
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: false });
        let written = row(&w, one.row).await;
        assert_eq!(written.state, "answered_by_user");
        assert!(written.sent.as_deref().is_some_and(|sent| sent.starts_with("not queued") && sent.contains("stdin is closed")), "{written:?}");
    }

    /// A tool's answer goes out once, under the request's id, and not at
    /// all for a request Codex has cleared meanwhile.
    #[tokio::test]
    async fn a_tools_answer_goes_out_once_and_not_after_a_clearing() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let call = |id: Value| ServerRequest { id, method: TOOL_CALL.into(), params: json!({"tool": "tasks_list", "arguments": {}, "callId": "c", "threadId": "t", "turnId": "u"}) };
        let answer = ServerAnswer::Result(json!({"success": true, "contentItems": [{"type": "inputText", "text": "[]"}]}));
        assert_eq!(w.requests.arrived(&host, &call(json!(1))), Arrival::Registered);
        assert!(w.requests.reply_once(&host, &call(json!(1)), &*w.sent, answer.clone()).await);
        assert!(!w.requests.reply_once(&host, &call(json!(1)), &*w.sent, answer.clone()).await, "a second answer went out");
        assert_eq!(w.sent.all(), [(json!(1), answer.clone())]);

        assert_eq!(w.requests.arrived(&host, &call(json!(2))), Arrival::Registered);
        w.requests.resolved(&host, &json!(2), Some("t"));
        assert!(!w.requests.reply_once(&host, &call(json!(2)), &*w.sent, answer.clone()).await);
        assert_eq!(w.sent.all().len(), 1);
        // Nothing of either is left with the host, and a tool call leaves no row.
        w.requests.close_host(&host, "done");
        assert!(w.requests.drained(&host, Duration::from_secs(1)).await);
        assert!(rows(&w).await.is_empty());
    }

    /// A new host withdraws the rows an earlier host of ITS project left as
    /// waiting, and no others: not another project's, and not one that was
    /// settled.
    #[tokio::test]
    async fn a_new_host_withdraws_only_its_own_projects_earlier_rows() {
        let w = world(SHOWN_WITHIN).await;
        for (project, host, state) in [(PROJECT, "earlier", "pending"), ("other", "another", "pending"), (PROJECT, "earlier", "answered_by_user")] {
            sqlx::query("INSERT INTO driver_requests (project, host, native_id, method, body, state, created_at) VALUES (?, ?, '1', ?, '{}', ?, 'then')")
                .bind(project)
                .bind(host)
                .bind(COMMAND)
                .bind(state)
                .execute(w.db.pool())
                .await
                .unwrap();
        }
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let all = rows(&w).await;
        assert_eq!(all.iter().map(|r| r.state.as_str()).collect::<Vec<_>>(), ["withdrawn", "pending", "answered_by_user"]);
        assert!(all[0].answer.as_deref().is_some_and(|why| why.contains("earlier")), "{:?}", all[0]);
        assert_eq!(all[0].host, "earlier", "an earlier row was given to the new host");
        assert!(all.iter().all(|r| r.host != host.as_str()));
        // None of them is offered, and none of them can be answered.
        assert!(w.requests.pending(PROJECT).is_empty() && w.requests.pending("other").is_empty());
        for old in &all {
            assert_eq!(w.requests.answer(old.id, &accept()), Err(Refusal::NotWaiting));
        }
    }

    /// Whoever asked for a host goes away while the opening's statement is
    /// still under way. The project is held until that statement has
    /// settled, and is free afterwards: no host that nobody holds is left,
    /// and the late statement touches nothing of the next host.
    #[tokio::test]
    async fn an_opening_that_is_given_up_frees_the_project_once_its_statement_has_settled() {
        let w = world(SHOWN_WITHIN).await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_opening.lock().unwrap() = Some(Arc::clone(&gate));
        let requests = Arc::clone(&w.requests);
        let given_up = tokio::spawn(async move { requests.open_host(PROJECT).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        given_up.abort();
        let _ = given_up.await;
        // Its statement has not run yet: the project is still held.
        let requests = Arc::clone(&w.requests);
        let too_early = tokio::spawn(async move { requests.open_host(PROJECT).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(tokio::time::timeout(Duration::from_secs(2), too_early).await.unwrap().unwrap().is_err(), "a host was opened beside a statement that was still under way");

        gate.add_permits(8);
        let mut next = None;
        for _ in 0..200 {
            if let Ok(host) = w.requests.open_host(PROJECT).await {
                next = Some(host);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let next = next.expect("the project stayed held by an opening nobody holds");
        let work = put(&w, &next, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(row(&w, one.row).await.state, "pending", "a late statement of the opening that was given up touched the next host's row");
        assert_eq!(w.requests.shown(one.row), Ok(()));
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
    }

    /// What the user decided is on record before it is sent. The write
    /// after the send fails, and bot-hq is started again: the row still says
    /// that the user answered, says that it is not known whether the answer
    /// was queued, and no later host calls it unanswered. Codex was sent the
    /// answer once. A secret is still not kept.
    #[tokio::test]
    async fn an_answer_is_on_record_before_it_is_sent_and_is_never_called_unanswered_afterwards() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let asked = json!([{"id": "token", "header": "Token", "question": "The deploy token?", "isOther": true, "isSecret": true}]);
        let work = put(&w, &host, questions(json!(5), asked));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        *w.requests.failing_write.lock().unwrap() = Some("after");
        let answer = json!({"answers": {"token": {"answers": ["s3cr3t-value"]}}});
        assert_eq!(w.requests.answer(one.row, &answer), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(5), ServerAnswer::Result(answer))]);
        let trouble = w.requests.trouble(PROJECT).expect("a write that failed was not said");
        assert!(trouble.count == 1 && !trouble.last.contains("s3cr3t-value"), "{trouble:?}");
        let left = row(&w, one.row).await;
        assert_eq!((left.state.as_str(), left.sent.as_deref()), ("answered_by_user", Some("sending")));
        assert!(!left.answer.as_deref().unwrap().contains("s3cr3t-value"));

        // bot-hq is started again: other requests, the same database.
        let later = Requests::pacing(w.db.clone(), SHOWN_WITHIN);
        later.open_host(PROJECT).await.unwrap();
        let read_again = row(&w, one.row).await;
        assert_eq!(read_again.state, "answered_by_user", "an answer the user gave was written over");
        assert!(read_again.sent.as_deref().is_some_and(|sent| sent.starts_with("not known")), "{read_again:?}");
        assert!(!read_again.answer.as_deref().unwrap().contains("s3cr3t-value") && read_again.answer.as_deref().unwrap().contains("not kept"));
        assert_eq!(w.sent.all().len(), 1, "something was sent again");
    }

    /// The decision cannot be written down before it is sent. It is sent
    /// all the same, once. Its row then still says "waiting", and a later
    /// host does not call it unanswered: it says that what became of it is
    /// not on record.
    #[tokio::test]
    async fn a_decision_that_could_not_be_written_down_is_sent_once_and_not_called_unanswered() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        *w.requests.failing_write.lock().unwrap() = Some("before");
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
        assert_eq!(w.sent.all(), [(json!(1), ServerAnswer::Result(accept()))]);
        assert_eq!(row(&w, one.row).await.state, "pending");
        assert_eq!(w.requests.trouble(PROJECT).map(|trouble| trouble.count), Some(1), "a decision that could not be written down was not said");

        let later = Requests::pacing(w.db.clone(), SHOWN_WITHIN);
        later.open_host(PROJECT).await.unwrap();
        let read_again = row(&w, one.row).await;
        assert_eq!(read_again.state, "withdrawn");
        let said = read_again.answer.unwrap();
        assert!(said.contains("not on record") && !said.contains("before this was answered"), "{said}");
        assert_eq!(w.sent.all().len(), 1);
    }

    /// The time to show a request runs from its arrival. A row that comes
    /// late, when that time is up, gets no new time: the request is refused
    /// as unattended at once.
    #[tokio::test]
    async fn a_row_that_comes_late_gets_no_new_time_to_be_shown() {
        let w = world(Duration::from_millis(400)).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        let work = put(&w, &host, file_change(json!(1)));
        tokio::time::sleep(Duration::from_millis(500)).await;
        gate.add_permits(8);
        let at = std::time::Instant::now();
        assert_eq!(ended(work).await, Outcome::Unattended);
        assert!(at.elapsed() < Duration::from_millis(250), "a row that came late was given a new time to be shown: {:?}", at.elapsed());
    }

    /// A project has one host at a time. The next can be opened once the
    /// earlier one is closed and nothing of it is under way.
    #[tokio::test]
    async fn a_project_has_one_host_at_a_time() {
        let w = world(SHOWN_WITHIN).await;
        let first = w.requests.open_host(PROJECT).await.unwrap();
        assert!(w.requests.open_host(PROJECT).await.is_err(), "a second host was opened beside the first");
        let other = w.requests.open_host("other").await.expect("another project's host");
        assert_ne!(first, other);

        let work = put(&w, &first, file_change(json!(1)));
        let _ = the_one_waiting(&w).await;
        // Closed, and its request not yet let go of: held here, before its last write.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_a_row.lock().unwrap() = Some(Arc::clone(&gate));
        w.requests.close_host(&first, "started again");
        assert!(w.requests.open_host(PROJECT).await.is_err(), "the next host was opened while the earlier one's request was still under way");
        // Nor does anything new arrive at the host that is closing, while it still has that request.
        assert_eq!(w.requests.arrived(&first, &file_change(json!(2))), Arrival::HostGone);
        gate.add_permits(8);
        assert_eq!(ended(work).await, Outcome::Ended);
        assert!(w.requests.drained(&first, Duration::from_secs(2)).await);
        let next = w.requests.open_host(PROJECT).await.expect("the next host");
        assert_ne!(next, first);
    }

    /// An earlier host's row that still waits, and one whose answer was on
    /// record while its sending was not.
    async fn two_rows_of_an_earlier_host(w: &World) {
        for (state, sent) in [("pending", None), ("answered_by_user", Some("sending"))] {
            sqlx::query("INSERT INTO driver_requests (project, host, native_id, method, body, state, sent, created_at) VALUES (?, 'earlier', '1', ?, '{}', ?, ?, 'then')")
                .bind(PROJECT)
                .bind(COMMAND)
                .bind(state)
                .bind(sent)
                .execute(w.db.pool())
                .await
                .unwrap();
        }
    }

    async fn opened(w: &World) -> Result<HostId> {
        tokio::time::timeout(Duration::from_secs(5), w.requests.open_host(PROJECT)).await.expect("the opening never answered")
    }

    /// The opening's own work breaks off before its statement begins.
    /// Whoever asked is told so, and the project is free again: nothing of
    /// that opening can still touch the database.
    #[tokio::test]
    async fn an_opening_whose_work_breaks_before_its_statement_frees_the_project() {
        let w = world(SHOWN_WITHIN).await;
        two_rows_of_an_earlier_host(&w).await;
        *w.requests.breaking_opening.lock().unwrap() = Some("before");
        let why = format!("{:#}", opened(&w).await.expect_err("an opening whose work broke gave a host"));
        assert!(why.contains("broke off"), "{why}");
        assert_eq!(rows(&w).await.iter().map(|r| r.state.as_str()).collect::<Vec<_>>(), ["pending", "answered_by_user"]);

        *w.requests.breaking_opening.lock().unwrap() = None;
        let host = opened(&w).await.expect("the project stayed held by an opening whose work broke");
        assert_eq!(rows(&w).await[0].state, "withdrawn");
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        assert_eq!(w.requests.shown(one.row), Ok(()));
        assert_eq!(w.requests.answer(one.row, &accept()), Ok(()));
        assert_eq!(ended(work).await, Outcome::Answered { queued: true });
    }

    /// The same, when whoever asked has gone as well: neither side is left
    /// to free the project, and it is freed all the same.
    #[tokio::test]
    async fn an_opening_that_is_given_up_and_whose_work_breaks_frees_the_project() {
        let w = world(SHOWN_WITHIN).await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_opening.lock().unwrap() = Some(Arc::clone(&gate));
        *w.requests.breaking_opening.lock().unwrap() = Some("before");
        let requests = Arc::clone(&w.requests);
        let given_up = tokio::spawn(async move { requests.open_host(PROJECT).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        given_up.abort();
        let _ = given_up.await;
        gate.add_permits(8);
        assert!(w.requests.at_rest(Duration::from_secs(2)).await, "the opening's work is still under way");
        *w.requests.breaking_opening.lock().unwrap() = None;
        opened(&w).await.expect("the project stayed held by an opening nobody holds and whose work broke");
    }

    /// The opening's work breaks off in the middle of its statement. What
    /// the statement had changed is undone, so nothing of it can land later,
    /// beside a newer host; the project is free, and the next opening does
    /// the whole of it.
    #[tokio::test]
    async fn an_opening_that_breaks_in_its_statement_changes_nothing_and_frees_the_project() {
        let w = world(SHOWN_WITHIN).await;
        two_rows_of_an_earlier_host(&w).await;
        *w.requests.breaking_opening.lock().unwrap() = Some("inside");
        assert!(opened(&w).await.is_err(), "an opening whose statement broke gave a host");
        let left = rows(&w).await;
        assert_eq!(left.iter().map(|r| (r.state.as_str(), r.sent.as_deref())).collect::<Vec<_>>(), [("pending", None), ("answered_by_user", Some("sending"))],
            "a statement that broke off half-way changed something");

        *w.requests.breaking_opening.lock().unwrap() = None;
        opened(&w).await.expect("the project stayed held by an opening whose statement broke");
        let after = rows(&w).await;
        assert_eq!(after[0].state, "withdrawn");
        assert!(after[1].state == "answered_by_user" && after[1].sent.as_deref().is_some_and(|sent| sent.starts_with("not known")), "{:?}", after[1]);
    }

    /// The broker is at rest when nothing of it can still write: no opening
    /// is under way, and no request is on record.
    #[tokio::test]
    async fn the_broker_is_at_rest_only_when_no_opening_and_no_request_is_under_way() {
        let w = world(SHOWN_WITHIN).await;
        assert!(w.requests.at_rest(Duration::from_millis(50)).await);
        // An opening that was given up, its statement still to run.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.requests.before_opening.lock().unwrap() = Some(Arc::clone(&gate));
        let requests = Arc::clone(&w.requests);
        let given_up = tokio::spawn(async move { requests.open_host(PROJECT).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        given_up.abort();
        let _ = given_up.await;
        assert!(!w.requests.at_rest(Duration::from_millis(100)).await, "an opening's statement was still to run");
        gate.add_permits(8);
        assert!(w.requests.at_rest(Duration::from_secs(2)).await);
        *w.requests.before_opening.lock().unwrap() = None;

        // A request on record.
        let host = opened(&w).await.unwrap();
        let work = put(&w, &host, file_change(json!(1)));
        let _ = the_one_waiting(&w).await;
        assert!(!w.requests.at_rest(Duration::from_millis(100)).await, "a request was still on record");
        w.requests.close_host(&host, "done");
        assert_eq!(ended(work).await, Outcome::Ended);
        assert!(w.requests.at_rest(Duration::from_secs(2)).await);
    }

    /// Codex's word that a request is resolved names the thread the request
    /// belongs to. A word that names another thread clears nothing, and that
    /// is said.
    #[tokio::test]
    async fn a_clearing_that_names_another_thread_clears_nothing() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, file_change(json!(4)));
        let one = the_one_waiting(&w).await;
        assert!(w.requests.trouble(PROJECT).is_none());
        assert!(!w.requests.resolved(&host, &json!(4), Some("thr_other")));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.requests.pending(PROJECT).len(), 1, "a word about another thread cleared the request");
        assert!(w.requests.trouble(PROJECT).is_some_and(|trouble| trouble.count == 1 && trouble.last.contains("thread")));
        // Its own thread's word clears it; so does a word that names no thread.
        assert!(w.requests.resolved(&host, &json!(4), Some("thr_1")));
        assert_eq!(ended(work).await, Outcome::Cleared);
        assert_eq!(row(&w, one.row).await.state, "withdrawn");
        let again = put(&w, &host, file_change(json!(5)));
        let _ = the_one_waiting(&w).await;
        assert!(w.requests.resolved(&host, &json!(5), None));
        assert_eq!(ended(again).await, Outcome::Cleared);
    }

    /// A question whose marks cannot be read is not put to the user: a mark
    /// that is no yes or no is not taken for a no. (A secret would be kept,
    /// or a free answer refused, on a guess.)
    #[test]
    fn a_question_whose_marks_cannot_be_read_is_not_put_to_the_user() {
        for (mark, value) in [("isSecret", json!("true")), ("isSecret", json!(1)), ("isOther", json!("no")), ("isOther", json!([]))] {
            let mut question = json!({"id": "q1", "header": "H", "question": "Q?"});
            question[mark] = value.clone();
            let why = answerable(QUESTIONS, &json!({"questions": [question]})).expect_err("a mark that cannot be read was taken for a no");
            assert!(why.contains(mark), "{mark} = {value}: {why}");
        }
        // Left out, or null, they are a no: that is their default.
        for value in [None, Some(Value::Null), Some(json!(false)), Some(json!(true))] {
            let mut question = json!({"id": "q1", "header": "H", "question": "Q?"});
            if let Some(value) = value {
                question["isSecret"] = value.clone();
                question["isOther"] = value;
            }
            assert_eq!(answerable(QUESTIONS, &json!({"questions": [question]})), Ok(()));
        }
    }

    /// A request whose work could not even say that it failed is let go of,
    /// so that its host can end; that is said, and nothing is written.
    #[tokio::test]
    async fn a_request_that_is_forgotten_lets_its_host_end() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let request = file_change(json!(1));
        assert_eq!(w.requests.arrived(&host, &request), Arrival::Registered);
        w.requests.close_host(&host, "ending");
        assert!(!w.requests.drained(&host, Duration::from_millis(50)).await);
        w.requests.forget(&host, &request);
        assert!(w.requests.drained(&host, Duration::from_secs(1)).await);
        assert!(w.requests.trouble(PROJECT).is_some_and(|trouble| trouble.count == 1));
        assert!(rows(&w).await.is_empty());
        // Said again, it does nothing.
        w.requests.forget(&host, &request);
        assert_eq!(w.requests.trouble(PROJECT).map(|trouble| trouble.count), Some(1));
        opened(&w).await.expect("the project stayed held");
    }

    /// A host that is kept holds its project until whoever runs it lets go:
    /// also when it is closed and none of its requests is on record. The
    /// one who runs it still has its process and its tasks.
    #[tokio::test]
    async fn a_host_that_is_kept_holds_its_project_until_it_is_let_go_of() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let kept = w.requests.keep(&host);
        w.requests.close_host(&host, "ending");
        assert!(!w.requests.drained(&host, Duration::from_millis(50)).await, "a host that is still kept was called drained");
        assert!(!w.requests.at_rest(Duration::from_millis(50)).await);
        assert!(w.requests.open_host(PROJECT).await.is_err(), "the next host was opened beside one whose own work is not over");
        assert_eq!(w.requests.arrived(&host, &file_change(json!(1))), Arrival::HostGone);
        // Whoever waits for it is woken when it is let go of.
        let (requests, waited_for) = (Arc::clone(&w.requests), host.clone());
        let waiting = tokio::spawn(async move { requests.drained(&waited_for, Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        kept.let_go();
        assert!(tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("letting go of the host woke nobody").unwrap());
        assert!(w.requests.at_rest(Duration::from_millis(50)).await);
        opened(&w).await.expect("the project stayed held");
    }

    /// Letting go of a kept host that nothing has closed closes it: its
    /// open request is withdrawn, and says why.
    #[tokio::test]
    async fn letting_go_of_a_kept_host_closes_it() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let kept = w.requests.keep(&host);
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        kept.let_go();
        assert_eq!(ended(work).await, Outcome::Ended);
        let written = row(&w, one.row).await;
        assert!(written.state == "withdrawn" && written.answer.is_some(), "{written:?}");
        assert!(w.requests.drained(&host, Duration::from_secs(1)).await);
        opened(&w).await.expect("the project stayed held");
    }

    /// Closing a host wakes whoever waits for its end: they are not left
    /// to their own time running out.
    #[tokio::test]
    async fn closing_a_host_wakes_whoever_waits_for_it() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let (requests, waited_for) = (Arc::clone(&w.requests), host.clone());
        let waiting = tokio::spawn(async move { requests.drained(&waited_for, Duration::from_secs(30)).await });
        let requests = Arc::clone(&w.requests);
        let resting = tokio::spawn(async move { requests.at_rest(Duration::from_secs(30)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished() && !resting.is_finished());
        w.requests.close_host(&host, "done");
        assert!(tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("closing the host woke nobody who waited for it").unwrap());
        assert!(tokio::time::timeout(Duration::from_secs(1), resting).await.expect("closing the host woke nobody who waited for rest").unwrap());
    }

    /// Whoever keeps a host goes without saying that everything of it has
    /// ended (its own work broke off). The host's requests are ended, so
    /// that their work can finish; the project is NOT freed: nothing says
    /// that the host's process has ended, and unknown is not free.
    #[tokio::test]
    async fn a_kept_host_whose_keeper_goes_without_a_word_stays_held() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let kept = w.requests.keep(&host);
        let work = put(&w, &host, file_change(json!(1)));
        let one = the_one_waiting(&w).await;
        drop(kept);
        assert_eq!(ended(work).await, Outcome::Ended);
        let written = row(&w, one.row).await;
        assert!(written.state == "withdrawn" && written.answer.as_deref().is_some_and(|why| why.contains("went away")), "{written:?}");
        assert_eq!(w.requests.arrived(&host, &file_change(json!(2))), Arrival::HostGone);
        assert!(!w.requests.drained(&host, Duration::from_millis(100)).await, "a host nobody saw out was called drained");
        assert!(!w.requests.at_rest(Duration::from_millis(50)).await);
        assert!(w.requests.open_host(PROJECT).await.is_err(), "the project of a host nobody saw out was given to the next");
        // Another project is not held by it.
        w.requests.open_host("other").await.expect("another project's host");
    }

    /// An earlier run's row, as it was left.
    async fn left_row(w: &World, project: &str, state: &str, answer: Option<&str>, sent: Option<&str>) -> i64 {
        sqlx::query("INSERT INTO driver_requests (project, host, native_id, method, body, state, answer, sent, created_at) VALUES (?, 'h-old', '1', ?, '{\"command\":\"ls\"}', ?, ?, ?, 'then')")
            .bind(project)
            .bind(COMMAND)
            .bind(state)
            .bind(answer)
            .bind(sent)
            .execute(w.db.pool())
            .await
            .unwrap()
            .last_insert_rowid()
    }

    /// The newest rows of a project's requests, as records: each says what
    /// is written of it, and whether a live request holds it. A row that
    /// says `pending` and that no live request holds is not a request that
    /// waits: what became of it is not on record.
    #[tokio::test]
    async fn the_records_of_a_projects_requests_say_which_a_live_request_holds() {
        let w = world(SHOWN_WITHIN).await;
        // What an earlier run of the app left: a row that still says pending, and one whose answer was never seen to go out.
        let left_pending = left_row(&w, PROJECT, "pending", None, None).await;
        let left_sending = left_row(&w, PROJECT, "answered_by_user", Some(r#"{"decision":"accept"}"#), Some(SENDING)).await;
        left_row(&w, "a third project", "pending", None, None).await;
        let host = w.requests.open_host("another").await.unwrap();
        let work = put(&w, &host, command(json!(7), "item_1", "git push origin main", None));
        until("the request to wait", || w.requests.pending("another").len() == 1).await;
        let live_row = w.requests.pending("another")[0].row;

        // The earlier run's rows of this project, newest first: neither is held by a live request.
        let records = w.requests.recent(PROJECT, 10).await.unwrap();
        let told: Vec<(i64, &str, Option<&str>, bool)> = records.iter().map(|record| (record.row, record.state.as_str(), record.sent.as_deref(), record.held)).collect();
        assert_eq!(told, [(left_sending, "answered_by_user", Some(SENDING), false), (left_pending, "pending", None, false)]);
        assert!(records.iter().all(|record| record.method == COMMAND && record.created_at == "then" && record.body == r#"{"command":"ls"}"#), "{records:?}");
        assert_eq!(records[0].answer.as_deref(), Some(r#"{"decision":"accept"}"#));
        // No more of them than was asked for.
        assert_eq!(w.requests.recent(PROJECT, 1).await.unwrap().iter().map(|record| record.row).collect::<Vec<_>>(), [left_sending]);
        // The other project's waiting request is held by a live one, and is none of this project's.
        let another = w.requests.recent("another", 10).await.unwrap();
        assert_eq!(another.iter().map(|record| (record.row, record.state.as_str(), record.held)).collect::<Vec<_>>(), [(live_row, "pending", true)]);

        w.requests.close_host(&host, "the test is over");
        ended(work).await;
        let another = w.requests.recent("another", 10).await.unwrap();
        assert_eq!((another[0].state.as_str(), another[0].held, another[0].answer.as_deref()), ("withdrawn", false, Some("the test is over")));
    }

    /// The records are read in two steps: the rows, and then who holds
    /// them. A request that is let go of between the two had its outcome
    /// written meanwhile, so the rows are read again: its record never says
    /// that a row waits which no live request holds.
    #[tokio::test]
    async fn a_request_that_is_let_go_of_while_the_records_are_read_is_read_again() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        let work = put(&w, &host, command(json!(7), "item_1", "git push origin main", None));
        let one = the_one_waiting(&w).await;
        let gate = w.requests.hold_records();
        let reading = {
            let requests = Arc::clone(&w.requests);
            tokio::spawn(async move { requests.recent(PROJECT, 10).await })
        };
        until("the reading to have its rows", || w.requests.records_read.load(Ordering::SeqCst) == 1).await;
        // The request is let go of meanwhile: its row is written as withdrawn.
        w.requests.close_host(&host, "the test is over");
        assert_eq!(ended(work).await, Outcome::Ended);
        gate.add_permits(8);
        let records = tokio::time::timeout(Duration::from_secs(5), reading).await.expect("the reading did not end").unwrap().unwrap();
        assert_eq!(records.iter().map(|record| (record.row, record.state.as_str(), record.held)).collect::<Vec<_>>(), [(one.row, "withdrawn", false)]);
        assert_eq!(w.requests.records_read.load(Ordering::SeqCst), 2, "the rows were not read again");
    }

    /// The reading is tried a few times and no more. When requests are let
    /// go of during every try, it says so and gives no records: none of
    /// them is told with a holder that was not looked at.
    #[tokio::test]
    async fn records_that_never_come_to_rest_are_not_guessed_at() {
        let w = world(SHOWN_WITHIN).await;
        let host = w.requests.open_host(PROJECT).await.unwrap();
        left_row(&w, PROJECT, "pending", None, None).await;
        let call = |id: usize| ServerRequest { id: json!(id), method: TOOL_CALL.into(), params: json!({"tool": "tasks_list", "arguments": {}, "callId": "c", "threadId": "t", "turnId": "u"}) };
        let gate = w.requests.hold_records();
        let reading = {
            let requests = Arc::clone(&w.requests);
            tokio::spawn(async move { requests.recent(PROJECT, 10).await })
        };
        for round in 1..=RECORD_TRIES {
            until("a try to have its rows", || w.requests.records_read.load(Ordering::SeqCst) == round).await;
            // A tool's call comes and goes during the try.
            assert_eq!(w.requests.arrived(&host, &call(round)), Arrival::Registered);
            assert!(w.requests.reply_once(&host, &call(round), &*w.sent, ServerAnswer::Result(json!({"success": true}))).await);
            gate.add_permits(1);
        }
        let failed = tokio::time::timeout(Duration::from_secs(5), reading).await.expect("the reading did not end").unwrap().expect_err("records were given though nothing came to rest");
        assert!(failed.to_string().contains("changed while"), "{failed:#}");
        assert_eq!(w.requests.records_read.load(Ordering::SeqCst), RECORD_TRIES);
        // At rest, the same reading gives the row, as one that nothing holds.
        gate.add_permits(8);
        let records = w.requests.recent(PROJECT, 10).await.unwrap();
        assert_eq!(records.iter().map(|record| (record.state.as_str(), record.held)).collect::<Vec<_>>(), [("pending", false)]);
    }

    /// What a record says became of its request: only what is written of
    /// it. A row that says `pending` with no live request is "not on
    /// record", never a request that waits; an answer is called sent only as
    /// far as its sending was noted; and no record is called unanswered or
    /// still running.
    #[test]
    fn a_records_standing_says_only_what_is_written_of_it() {
        let record = |state: &str, sent: Option<&str>, held: bool| Record {
            row: 1,
            method: COMMAND.into(),
            body: "{}".into(),
            state: state.into(),
            answer: None,
            sent: sent.map(str::to_string),
            created_at: "then".into(),
            shown_at: None,
            answered_at: None,
            held,
        };
        let says = |state: &str, sent: Option<&str>, held: bool| record(state, sent, held).standing();
        assert_eq!(says("pending", None, true), "Waiting");
        assert_eq!(says("pending", None, false), "Not on record: bot-hq has no word of what became of this request");

        assert_eq!(says("answered_by_user", Some("queued"), false), "Answered by you; your answer was queued for Codex");
        assert_eq!(says("answered_by_user", Some(SENDING), true), "Answered by you; your answer is being sent to Codex");
        for unconfirmed in [Some(SENDING), Some(SENT_UNKNOWN), None] {
            assert_eq!(says("answered_by_user", unconfirmed, false), "Answered by you; whether your answer was queued for Codex is not on record", "{unconfirmed:?}");
        }
        assert_eq!(
            says("answered_by_user", Some("not queued: the app-server's stdin is closed"), false),
            "Answered by you; of sending your answer to Codex this is on record: not queued: the app-server's stdin is closed"
        );

        // What goes to Codex for a request that was not answered is a refusal. That it was
        // queued is all that is known of it: nothing here says that Codex read it.
        assert_eq!(says("refused_unattended", Some("queued"), false), "Refused as unattended; the refusal was queued for Codex");
        assert_eq!(says("refused_unattended", Some(SENDING), true), "Refused as unattended; the refusal is being sent to Codex");
        assert_eq!(says("refused_unattended", Some(SENDING), false), "Refused as unattended; whether the refusal was queued for Codex is not on record");
        assert_eq!(says("unsupported", Some("queued"), false), "Not put to you; the refusal was queued for Codex");
        assert_eq!(says("unsupported", None, false), "Not put to you; nothing was sent to Codex for it");
        assert_eq!(says("unsupported", Some("not queued: closed"), false), "Not put to you; of sending the refusal to Codex this is on record: not queued: closed");
        assert_eq!(says("withdrawn", None, false), "Withdrawn");
        assert_eq!(says("approved", None, false), "Its row says `approved`, which this build of bot-hq does not know");

        // Whatever a row says, its record is never called unanswered, and never still running.
        for state in ["pending", "answered_by_user", "refused_unattended", "unsupported", "withdrawn", "approved"] {
            for sent in [None, Some("queued"), Some(SENDING), Some(SENT_UNKNOWN), Some("not queued: closed")] {
                for held in [true, false] {
                    let said = says(state, sent, held).to_lowercase();
                    assert!(!said.contains("unanswered") && !said.contains("running"), "{state} {sent:?} {held}: {said}");
                    // Nor is Codex said to have been told, to have read or to have acted on anything.
                    assert!(!said.contains("was told") && !said.contains("reached") && !said.contains("acted"), "{state} {sent:?} {held}: {said}");
                }
            }
        }
    }
}
