//! The watcher: a look, again and again, at Claude Code's list of sessions
//! and at each session's own record, for all runs at once.
//!
//! What a session is doing is observed here, never decided. A look writes
//! down what the list shows of every run's session (`runs.sight`, what it
//! waits for, where it works) and what its record shows (what it last said,
//! what it asks), and says so once when that has changed. It settles each
//! message that has left for a session by that session's record: found
//! there, the message is accepted; not found in time, it is the user's to
//! decide. And it finds what there is to ask the runner: to send a waiting
//! message on, or to look again for the session of a start.
//!
//! - **What cannot be told is written down as not known, with why.** A list
//!   that cannot be read, or one that does not say what a session is doing,
//!   makes the run's sight `unknown`, with what is missing
//!   (`runs.unknown_because`, from [`registry::sight_and_why`]): what a run
//!   shows as its session's state now is never an earlier look's. What was
//!   seen before is kept apart, as history, and never stands in for now:
//!   when the list last said something certain of the session
//!   (`runs.last_seen_at`), and when it last showed it alive, and how
//!   (`runs.last_alive_at`, `runs.last_alive_sight`). A record that is
//!   missing, or not yet read to its end, leaves what the session was last
//!   known to have said.
//! - **A run is read before the list is.** What the list then shows is
//!   newer than what the look knows of the run, so the one thing a look
//!   takes off a run, the mark of a session set going a moment ago
//!   (`runs.set_going_at`), is taken off only if it is still the mark that
//!   was read: one written since belongs to a later wake.
//! - **A session seen alive settles nothing.** It says the list has caught
//!   up with whatever set the session going, and no more. A wake is settled
//!   by its message's record ([`FollowUps::accept`]), or by the user.
//! - **A message is accepted from its record alone,** in the shape and from
//!   the time [`crate::native::transcript`] asks for, in the run's own
//!   session.
//! - **A record's silence is believed late.** A message that has left is
//!   called uncertain only when all of this holds: the turn that could have
//!   carried it is over, as seen at a look after the one that first found
//!   it gone (the hook reported a turn's end, the record shows one, or the
//!   list shows the session idle, without a process, or not at all); since
//!   then [`Pace::doubt`] has passed, on this watcher's own clock; the wake
//!   that carried it, if one did, is not still under way; and, all that
//!   being so, the record has been read once more from its start to its
//!   end without showing it. That last reading is begun when the message's
//!   absence has become believable, never earlier: a reading made before,
//!   or one that went on from where an earlier one stood, is evidence and
//!   not proof, since what it read may have changed behind it. It takes a
//!   bounded part at a look, and nothing is concluded before its end. A
//!   message that was already gone when this watcher first looked needs no
//!   turn's end: the app was not there to see one. A record that cannot be read at all for
//!   the whole wait makes the message uncertain too. Nothing is ever sent
//!   again from here.
//! - **A record is read off the threads everything else runs on,** a
//!   bounded part at a look. Each watcher reads every record to its end
//!   once, for what the session did while nobody watched. After that a
//!   record is read again when its file has changed (its length, or the
//!   time it was last written), whatever the list shows of its session: a
//!   session can run and sleep again between two looks. While a message is
//!   out for a session, its record is read at every look. A record that
//!   cannot be found or read is looked for again at every look while its
//!   session has a process or a message is out for it, and otherwise in
//!   time ([`Pace::retry`]).
//! - **A look asks nothing of the runner, and waits for nothing it does.**
//!   What a look finds to do is done beside the looking
//!   ([`Watcher::act`]), each run on its own. Whether a session is woken,
//!   and whether a session is a run's, is the runner's to say, by its own
//!   rules and its own look at the list ([`Runner::pump`],
//!   [`Runner::look_again`]); the watcher only asks, when things stand
//!   otherwise than at the last asking, or in time.
//! - **A session that is not the run's own is written down and left
//!   alone.** Listed under a run's name with another session's id, it is a
//!   copy, or the session of a start its user gave up. It goes into
//!   `copies`, once, and is said. It is never taken as the run's, nothing
//!   is sent to it, and it is not stopped: the list is everyone's.
//! - **A run's report is kept when a turn of it has ended, and once for
//!   every run when the watching begins.** A look that finds a turn of a
//!   run ended (judged from its record, whether the hook had reported it or
//!   it is counted here, or a turn that an API error ended) hands the run
//!   on, and its report is kept beside the looking, like everything else a
//!   look finds to do ([`Runner::keep_report`]; `report.rs` says what a
//!   copy is). When the watching begins, the report of every run there is,
//!   ended ones too, is kept once (`keep_all`): the newest first,
//!   [`Pace::keep_batch`] at a go, beside the looks, and no further once a
//!   stop is asked for. What a keeping came to is logged; it changes
//!   nothing a look writes down.
//! - **The looking stops when it is told to, and says when it has.**
//!   [`Watching::stop`] is `Ok` only when no look and nothing a look set to
//!   work is left; until then the area's database has to stay open.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::json;
use sqlx::Row;
use tokio::sync::broadcast;

use crate::native::claude_cli::ClaudeCli;
use crate::native::db::{now, NativeDb};
use crate::native::followups::{Counted, FollowUps, Route, Stored, TurnEnded};
use crate::native::registry::{self, AgentRow, IdentityDoubt, Lists, Registry, Sight, Unclear};
use crate::native::rest;
use crate::native::runner::{list_caught_up, own_worktree_seen, same_place, Runner, State, NAME_OPENS};
use crate::native::transcript::{Facts, Follow, Look, Question, LOOK_BYTES};

/// What a look replays ([`Watcher::replaying`]).
pub type Replay = std::sync::Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// Something a look found changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Something of a run changed.
    Run { project: String, task: i64, run: i64, what: What },
    /// Claude Code's list of sessions cannot be read, or can be again.
    List { readable: bool },
}

/// What changed of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// What the list shows of its session: the state (as `runs.sight` now
    /// has it), what it waits for, where it works, or why it is not known.
    Sight(&'static str),
    /// What its session last said, or what it asks, or what its record says
    /// it runs on (`runs.model_seen`, `effort_seen`, `model_seen_at`).
    Said,
    /// A message that had left for its session: `accepted`, its record is
    /// there; or `uncertain`, it was not there in time. Or one of bot-hq's
    /// own that the watcher had queued: `queued`.
    Message { tag: String, state: &'static str },
    /// Why its waiting message has not gone (`runs.waits_because`).
    Waits,
    /// A wake of its session with a waiting message was tried: the runner's
    /// word for how it ended.
    Wake(&'static str),
    /// Its start, which was not settled, found its session.
    Start(&'static str),
    /// A session that is not the run's own is listed under the run's name.
    /// It is written down (`copies`), and never taken as the run's.
    Stray { session: String },
    /// So many turn ends in its session's record that no hook had reported
    /// were counted on the run ([`FollowUps::judge_turn_ends`]).
    TurnEnds(u32),
    /// Its session's record now ends in a turn that an API error ended
    /// (`true`), or no longer does (`false`): `runs.failed_turn_at`.
    FailedTurn(bool),
}

/// How long the watcher waits, and how much it reads at once.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// How long a message that has left may go without its record, once the
    /// turn that could have carried it is over, before it is called
    /// uncertain. Longer than the turn-end hook may run
    /// ([`crate::native::hook::HOOK_TIMEOUT_SECS`]): the hook's own word
    /// that it never printed a message comes first, and sends it back.
    pub doubt: Duration,
    /// How much of a session's record one look reads at most.
    pub look_bytes: u64,
    /// How long until the runner is asked again for something it could not
    /// do, when nothing about the run has changed: wake a session whose
    /// wake was held back by what other runs do, or look for a start's
    /// session; and why a message waits, where its stored words were written
    /// by another than the watcher, or say otherwise than a look sees.
    /// And how long until a sleeping session's record that could not be
    /// found or read is looked for again.
    pub retry: Duration,
    /// How long after the last run ended the list is still read: a start
    /// that was given up may show its session after all.
    pub after_end: Duration,
    /// From one look to the next while something is going on
    /// ([`Looked::busy`]).
    pub look: Duration,
    /// From one look to the next while nothing is.
    pub quiet: Duration,
    /// How long the turn ends of a session that keeps work of its own in
    /// flight are held back at most
    /// ([`crate::native::followups::FollowUps::hold_turn_end`]); the watcher
    /// says the run's count when a hold has run out.
    pub turn_ends_held: Duration,
    /// How many runs' reports are kept in one go once the watching has begun
    /// ([`Watcher::keep_all`]), and how long it rests between two such goes.
    pub keep_batch: usize,
    pub keep_pause: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            doubt: Duration::from_secs(60),
            look_bytes: LOOK_BYTES,
            retry: Duration::from_secs(15),
            after_end: Duration::from_secs(600),
            look: Duration::from_secs(3),
            quiet: Duration::from_secs(15),
            turn_ends_held: crate::native::followups::TURN_ENDS_HELD,
            keep_batch: 16,
            keep_pause: Duration::from_millis(50),
        }
    }
}

/// What a look found.
#[derive(Debug, Default)]
pub struct Looked {
    pub changes: Vec<Change>,
    /// What there is to do about it: [`Watcher::act`] does it.
    pub to_do: ToDo,
    /// Whether the next look should come soon: something is going on that
    /// a look would see change. It is not when the list could not be read
    /// at this look and at the one before (nothing is learned sooner by
    /// asking a list that does not answer), nor when every session sleeps
    /// with its record read, no message is out or about to go, and no
    /// start is unsettled.
    pub busy: bool,
    /// How many sessions' records this look read, or tried to. A record
    /// that is as it was when it was last read to its end is not read.
    pub records_read: usize,
}

/// How the watcher is doing, for whoever shows that it is at work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// When the last look ended.
    pub looked_at: Option<String>,
    /// Whether that look could read Claude Code's list. `None` when it had
    /// no reason to read it.
    pub list_readable: Option<bool>,
    /// Why the last look failed, when it did.
    pub trouble: Option<String>,
}

/// A stop's wait ran out with the watcher still at work: a look, or what a
/// look set to work, has not ended. It goes on, so the area's database has
/// to stay open for it; the stop is asked for again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillWorking;

/// A watcher that looks again and again: see [`Watcher::run`]. Letting go
/// of this tells the watcher to stop, as [`Watching::stop`] does, without
/// waiting for it.
pub struct Watching {
    stop: tokio::sync::watch::Sender<bool>,
    /// Held, shared, by the looking for as long as it goes on, and by what a
    /// look set to work until that has ended.
    working: Arc<tokio::sync::RwLock<()>>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        // The word itself, not only the silence of nobody being there: the
        // looking reads it before each look and before it sets anything to
        // work, and would otherwise notice only at its next pause.
        let _ = self.stop.send(true);
    }
}

impl Watching {
    /// Stop looking, and wait up to `wait` for a look that is under way and
    /// for what a look set to work. `Ok` only when nothing is left at work.
    pub async fn stop(&self, wait: Duration) -> Result<(), StillWorking> {
        // Nobody listening means the looking has ended already.
        let _ = self.stop.send(true);
        // Alone with the lock: neither the looking nor its work holds it.
        match tokio::time::timeout(wait, self.working.write()).await {
            Ok(_alone) => Ok(()),
            Err(_) => Err(StillWorking),
        }
    }
}

/// What a look found to do. [`Watcher::act`] does it.
#[derive(Debug, Default)]
pub struct ToDo {
    asks: Vec<Ask>,
    /// The runs a turn of which the look found ended: the report of each is
    /// kept as it stands now ([`Watcher::keep`]).
    keeps: Vec<i64>,
}

impl ToDo {
    pub fn is_empty(&self) -> bool {
        self.asks.is_empty() && self.keeps.is_empty()
    }
}

/// Something to ask the runner for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    /// Send a run's waiting message on, if it can go now.
    Pump,
    /// Look again for the session of a start that is not settled.
    Start,
    /// Check whether the API answers again after a turn that a passing API
    /// error ended, when a check is due ([`crate::native::followups::ApiChecks`]).
    Probe,
    /// Finish a stop a project's Pause owes a run whose own start, wake,
    /// stop or opening was not settled when it looked (#216, EYES c8b44dcf).
    PauseOwed,
}

#[derive(Debug)]
struct Ask {
    kind: Kind,
    project: String,
    task: i64,
    run: i64,
    /// How things stood for the run when this was found to do.
    was: String,
    /// What was stored for why the run's message waits, before this
    /// (`<code>: <words>`).
    said: Option<String>,
    /// Where the session's record was read, for a [`Kind::Probe`].
    record: Option<PathBuf>,
    /// Held from the look that found this to do until it has its answer,
    /// or is let go of unasked.
    _under_way: UnderWay,
}

/// What the runner is being asked right now, by kind and run.
type Flight = Arc<std::sync::Mutex<HashSet<(Kind, i64)>>>;

/// One thing the runner is being asked. While this is held, no look finds
/// the same thing to do again: the runner would only be asked twice.
#[derive(Debug)]
struct UnderWay {
    key: (Kind, i64),
    flight: Flight,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.flight.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.key);
    }
}

/// The last time the runner was asked something for a run.
struct Tried {
    was: String,
    at: Instant,
    code: &'static str,
    /// What is stored for why the message waits once this asking's pump
    /// has answered (`<code>: <words>`, as `Runner::pump` writes it; what
    /// was stored before, when its answer could not be written down):
    /// stored words that are not these were written by another since.
    said: Option<String>,
}

/// Whether what the runner said last can change only with something a look
/// sees of the run itself: its session's state, a doubt of its short id, a
/// hold, a view, or an operation of its own. Anything else may change by what
/// other runs do, or with time, and is asked again after [`Pace::retry`].
fn only_the_run_changes(code: &str) -> bool {
    matches!(code, "waits_for_the_turn_end" | "short_id_in_doubt" | "held" | "open_in_a_view" | "operation_unsettled" | "wake_unsettled" | "session_gone")
}

/// Whether why a message waits, as it is stored (`said`, `<code>: <words>`),
/// says otherwise than a look sees of the run (`doubt`: its short id's doubt
/// as the look wrote it, `<code>: <words>` or empty; `shown`: its sight):
/// Deliver now refused for a doubt the look does not see, or for another
/// doubt than it sees (`short_id_in_doubt`); Deliver now offered where the
/// look refuses it (beside a doubt it sees, or a sight it cannot tell, or a
/// session it sees gone); or the session no longer listed while the look
/// lists it (`session_gone`). Whoever pumped last read the list itself, and
/// may have seen otherwise; such words are asked about again in time, for
/// as long as they are at odds.
fn at_odds_with_the_look(said: Option<&str>, doubt: &str, shown: &str) -> bool {
    let doubted = doubt.strip_prefix("short_id_in_doubt: ");
    match said {
        None => false,
        Some(said) if said.starts_with("short_id_in_doubt:") => doubted.is_none_or(|words| !said.contains(words)),
        Some(said) if said.starts_with("session_gone:") => matches!(shown, "working" | "idle" | "waiting" | "no_process"),
        Some(said) => (doubted.is_some() || matches!(shown, "unknown" | "gone")) && said.ends_with(crate::native::runner::OR_WITH_DELIVER_NOW),
    }
}

/// A run as a look reads it, before it reads the list.
struct Watched {
    id: i64,
    task: i64,
    project: String,
    session: Option<String>,
    account_dir: Option<String>,
    sight: String,
    /// Why what the list shows of the session is not known, when it is not.
    unknown_because: Option<String>,
    /// What puts in doubt the session a command taking the short id alone
    /// would reach, as the last look wrote it (`<code>: <words>`).
    identity_doubt: Option<String>,
    /// The short id the run recorded for its session.
    short: Option<String>,
    waiting_for: Option<String>,
    worktree_path: Option<String>,
    transcript_path: Option<String>,
    last_line: Option<String>,
    asking: Option<String>,
    set_going_at: Option<String>,
    checkout: Option<String>,
    /// The name of the run's session, which is the name of the run's own worktree too.
    name: String,
    /// The run's own worktree, once the list has shown its session there.
    own_worktree: Option<String>,
    /// When the turn that an API error ended was ended, while that is how
    /// the session's record ends.
    failed_turn_at: Option<String>,
    /// What the session's record last said it runs on: the model, the
    /// effort, and the time of the reply that said so.
    model_seen: Option<String>,
    effort_seen: Option<String>,
    model_seen_at: Option<String>,
}

impl Watched {
    fn change(&self, what: What) -> Change {
        Change::Run { project: self.project.clone(), task: self.task, run: self.id, what }
    }

    /// The word for the state of the run's session: what the list showed at
    /// this look (`seen`), and where it did not say, what it last showed.
    fn shown<'a>(&'a self, seen: &'a HashMap<i64, Sight>) -> &'a str {
        match seen.get(&self.id) {
            Some(sight) => sight.as_str(),
            None => self.sight.as_str(),
        }
    }

    /// Whether the run's session has no process, as far as is known: such a
    /// session adds nothing to its record, and does nothing by itself.
    fn sleeps(&self, seen: &HashMap<i64, Sight>) -> bool {
        matches!(self.shown(seen), "no_process" | "gone")
    }
}

/// The reading of one session's record, kept from look to look.
struct Record {
    session: String,
    follow: Follow,
    /// The record's file as it was when it was last read to its end. While
    /// the file is still that, there is nothing new in it.
    read_out: Option<Stamp>,
    /// After a look that found no record, or could not read it: when it is
    /// looked for again, for as long as its session sleeps and no message
    /// is out for it.
    not_before: Option<Instant>,
    /// The look at which this reading began at the record's start. A
    /// message's absence is believed only from a reading that began after
    /// the look at which that absence became believable
    /// ([`Doubt::believable_at`]).
    began: u64,
    /// Where the record was when its reading was begun anew: it is read
    /// there again, whatever a search would find.
    was_at: Option<PathBuf>,
}

impl Record {
    fn new(session: &str, look_no: u64) -> Self {
        Self { session: session.to_string(), follow: Follow::new(session), read_out: None, not_before: None, began: look_no, was_at: None }
    }

    /// Begin the reading anew at the record's start, from the look after
    /// `look_no` on: what was read so far was read on from where an earlier
    /// reading stood, which is evidence and not proof (see
    /// [`crate::native::transcript`]).
    fn begin_anew(&mut self, look_no: u64) {
        self.was_at = self.follow.path().map(Path::to_path_buf).or(self.was_at.take());
        self.follow = Follow::new(&self.session);
        (self.read_out, self.not_before, self.began) = (None, None, look_no + 1);
    }

    /// Whether the record is as it was when it was last read to its end:
    /// the same file, as long as it was and not written to since. `hint` is
    /// where the hook last said the record is: another file there is
    /// another record. (A place where no file is names none.)
    fn unchanged(&self, hint: Option<&Path>) -> bool {
        let Some(read) = &self.read_out else {
            return false;
        };
        hint.is_none_or(|hint| hint == read.path || Stamp::of(hint).is_none()) && Stamp::of(&read.path).as_ref() == Some(read)
    }
}

/// What a file looked like: enough to tell, cheaply, that nothing has been
/// added to it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl Stamp {
    /// Of the file at `path`, when it is a file and not a link to one.
    fn of(path: &Path) -> Option<Self> {
        let found = std::fs::symlink_metadata(path).ok().filter(|found| found.is_file())?;
        Some(Self { path: path.to_path_buf(), len: found.len(), modified: found.modified().ok() })
    }

    /// Of the file a reading has just come to the end of, when every byte
    /// of it has been read: a line that is still being written, or rows
    /// added since the reading stopped, leave something to read.
    fn of_read(follow: &Follow) -> Option<Self> {
        Self::of(follow.path()?).filter(|file| file.len == follow.read_to())
    }
}

/// What this watcher has seen of a message that has left and has no record
/// yet.
struct Doubt {
    /// The look that first found it gone. The first look of all finds what
    /// was left open before this watcher began.
    first: u64,
    /// Since when the turn that could have carried it has been over.
    over_since: Option<Instant>,
    /// Since when its session's record could not be read.
    unread_since: Option<Instant>,
    /// The look at which its absence first became believable: its turn
    /// over, its wait passed, and the record read to its end without
    /// showing it. From then on the record is read anew, and the absence is
    /// believed only from a reading that began AFTER this look and has
    /// missed no look since. A reading made earlier, however soon after the
    /// message was found gone, is not a confirmation: what it read may have
    /// changed behind it during the wait.
    believable_at: Option<u64>,
}

/// What is kept from one look to the next.
struct Kept {
    /// How many looks there have been, this one included.
    looks: u64,
    /// Whether the last look could read the list. `None` before the first.
    list_readable: Option<bool>,
    /// The turn ends the hook reports.
    turn_ends: broadcast::Receiver<TurnEnded>,
    /// By run.
    records: HashMap<i64, Record>,
    /// By a message's tag and which offer of it has left.
    doubts: HashMap<(String, i64), Doubt>,
}

/// One run at one look: what a message of it is held against.
struct Seen<'a> {
    run: &'a Watched,
    look_no: u64,
    look: &'a Look,
    record: &'a Record,
    /// What the list showed of the session at this look, if it said.
    sight: Option<&'a Sight>,
    /// The hook reported a turn's end of the session since the last look.
    turn_ended: bool,
}

pub struct Watcher {
    db: NativeDb,
    claude: Arc<dyn ClaudeCli>,
    runner: Arc<Runner>,
    follow_ups: FollowUps,
    /// Where Claude Code keeps sessions' records.
    projects_dir: PathBuf,
    pace: Pace,
    changes: broadcast::Sender<Change>,
    /// Held for the whole of a look: looks do not overlap.
    kept: tokio::sync::Mutex<Kept>,
    /// What the runner was last asked for each run. Its own lock, held for a
    /// moment only: it is written by [`Watcher::act`], which a look does not
    /// wait for.
    tried: std::sync::Mutex<HashMap<(Kind, i64), Tried>>,
    flight: Flight,
    health: std::sync::Mutex<Health>,
    /// Who is told that a turn's end was counted on a run from its record,
    /// as the hook's server tells them of one a hook reported.
    counted: Option<Counted>,
    /// What is replayed at each look: the Codex outbox's turn ends the journal has not acknowledged ([`Self::replaying`]).
    replay: Option<Replay>,
    /// The runs a turn of which a look found ended, until a look hands them
    /// on to be done ([`ToDo::keeps`]): a look that failed half-way loses none.
    turn_ended: std::sync::Mutex<std::collections::BTreeSet<i64>>,
}

/// The runs whose turn ends were heard since the last look.
fn heard(turn_ends: &mut broadcast::Receiver<TurnEnded>) -> HashSet<i64> {
    let mut ended = HashSet::new();
    loop {
        match turn_ends.try_recv() {
            Ok(TurnEnded { run_id }) => {
                ended.insert(run_id);
            }
            // Some were missed. Which is not known, and nothing is made of them.
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => return ended,
        }
    }
}

/// What a session asks, as it is stored on its run.
fn asking(question: &Question) -> String {
    let asked: Vec<_> = question.asked.iter().map(|one| json!({"question": one.question, "options": one.options})).collect();
    json!({"at": question.at.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)), "asked": asked}).to_string()
}

impl Watcher {
    /// `projects_dir` is where Claude Code keeps sessions' records
    /// ([`crate::native::transcript::projects_dir`]).
    pub fn new(db: NativeDb, claude: Arc<dyn ClaudeCli>, runner: Arc<Runner>, follow_ups: FollowUps, projects_dir: PathBuf) -> Self {
        let (changes, _) = broadcast::channel(256);
        let kept = Kept { looks: 0, list_readable: None, turn_ends: follow_ups.turn_ends(), records: HashMap::new(), doubts: HashMap::new() };
        Self { db, claude, runner, follow_ups, projects_dir, pace: Pace::default(), changes, kept: tokio::sync::Mutex::new(kept), tried: Default::default(), flight: Default::default(), health: Default::default(), counted: None, replay: None, turn_ended: Default::default() }
    }

    /// Who is told when a turn's end that no hook reported was counted on a
    /// run from its session's record.
    pub fn telling(mut self, counted: Option<Counted>) -> Self {
        self.counted = counted;
        self
    }

    /// What is replayed at each look, the first after a start included:
    /// the Codex outbox's turn ends the journal has not acknowledged
    /// (`area::replay_outbox`).
    pub fn replaying(mut self, replay: Option<Replay>) -> Self {
        self.replay = replay;
        self
    }

    pub fn with_pace(mut self, pace: Pace) -> Self {
        self.pace = pace;
        self
    }

    /// Every change, as it is found.
    pub fn changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// A look, and then what it found to do, done before this returns.
    /// Returns what changed.
    pub async fn tick(&self) -> Result<Vec<Change>> {
        let Looked { mut changes, to_do, .. } = self.look().await?;
        changes.extend(self.act(to_do).await);
        Ok(changes)
    }

    /// Look again and again, until the [`Watching`] this returns is told to
    /// stop, or is let go of: every [`Pace::look`] while something is going
    /// on, every [`Pace::quiet`] otherwise. No look begins, and nothing is
    /// set to work, once that word is given; what is under way ends. What a look finds to do is set
    /// to work beside the looking, which does not wait for it; a thing that
    /// is still being asked is not found to do again until it has its
    /// answer.
    pub fn run(self: Arc<Self>) -> Watching {
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let working = Arc::new(tokio::sync::RwLock::new(()));
        let shared = working.clone();
        // Once, beside the looking and not before it: the report of every run is kept
        // ([`Self::keep_all`]). Whoever waits for the watching to stop waits for it too.
        if let Ok(at_work) = working.clone().try_read_owned() {
            let (watcher, told) = (self.clone(), stopped.clone());
            tokio::spawn(async move {
                watcher.keep_all(told).await;
                drop(at_work);
            });
        }
        tokio::spawn(async move {
            let _looking = shared.clone().read_owned().await;
            while !*stopped.borrow() {
                let pause = match self.look().await {
                    Ok(looked) => {
                        // Nothing is set to work once the looking is told to stop.
                        if !looked.to_do.is_empty() && !*stopped.borrow() {
                            if let Ok(at_work) = shared.clone().try_read_owned() {
                                let watcher = self.clone();
                                tokio::spawn(async move {
                                    watcher.act(looked.to_do).await;
                                    drop(at_work);
                                });
                            }
                        }
                        if looked.busy {
                            self.pace.look
                        } else {
                            self.pace.quiet
                        }
                    }
                    Err(failed) => {
                        // Not asked again at once: whatever failed is given time.
                        tracing::warn!("a look at the native runs failed: {failed:#}");
                        self.pace.quiet
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(pause) => {}
                    told = stopped.changed() => {
                        if told.is_err() {
                            // Nobody holds the `Watching` any more; it said so as it went.
                            break;
                        }
                    }
                }
            }
        });
        Watching { stop, working }
    }

    /// How the watcher is doing.
    pub fn health(&self) -> Health {
        self.health.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// One look: what the list and the records show of every run that has
    /// not ended, written down where it differs from what was last seen.
    /// Returns what changed, and what there is to do about it. A look asks
    /// nothing of the runner, and so waits for nothing the runner does.
    pub async fn look(&self) -> Result<Looked> {
        let looked = self.look_once().await;
        let mut health = self.health.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        health.looked_at = Some(now());
        match looked {
            Ok((looked, list_readable)) => {
                (health.list_readable, health.trouble) = (list_readable, None);
                Ok(looked)
            }
            Err(failed) => {
                health.trouble = Some(format!("{failed:#}"));
                Err(failed)
            }
        }
    }

    /// The look itself. Beside what it found: whether the list could be
    /// read, when there was a reason to read it.
    async fn look_once(&self) -> Result<(Looked, Option<bool>)> {
        let mut kept = self.kept.lock().await;
        let kept = &mut *kept;
        kept.looks += 1;
        let (mut changes, mut to_do) = (Vec::new(), ToDo::default());
        // A Codex worker's runs are observed through their daemons, not the list.
        // What the journal has not acknowledged of the Codex runs' turn ends, ended runs' too: first,
        // so that an observation that fails does not keep it back.
        if let Some(replay) = &self.replay {
            replay().await;
        }
        let codex_busy = self.observe_codex(&mut changes).await?;
        // The runs first, then the list: see the module's words on the order.
        let runs = self.runs().await?;
        // All ended_at values use now()'s UTC representation. An unbounded duration includes every end.
        let since = chrono::Duration::from_std(self.pace.after_end).ok()
            .and_then(|ago| chrono::Utc::now().checked_sub_signed(ago))
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_default();
        if runs.is_empty() {
            kept.records.clear();
            kept.doubts.clear();
            if !sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM runs WHERE ended_at > ?)").bind(&since).fetch_one(self.db.pool()).await? {
                return Ok((Looked { changes, to_do, busy: codex_busy, records_read: 0 }, None));
            }
        }
        let could_be_read = kept.list_readable;
        // The list is as old as the beginning of its reading: what it shows
        // of each session is said for its run's generation as it stood then
        // ([`crate::native::rest`]).
        let began: HashMap<i64, u64> = runs.iter().map(|run| (run.id, self.follow_ups.rests().generation(run.id))).collect();
        let listed = self.read_list(kept, &mut changes, &since).await;
        let seen = match &listed {
            Some(listed) => self.see_all(&runs, listed, &mut changes).await?,
            None => self.none_seen(&runs, &mut changes).await?,
        };
        for (run, sight) in &seen {
            let shown = match sight {
                Sight::Idle => rest::Seen::Idle,
                Sight::Working | Sight::Waiting(_) => rest::Seen::Active,
                Sight::NoProcess | Sight::Gone | Sight::Unknown => continue,
            };
            self.follow_ups.rests().observed(*run, began.get(run).copied().unwrap_or_default(), shown);
        }
        let (out, records_read) = self.read_records(kept, &runs, &seen, &mut changes).await?;
        // Turn ends that were held back because their session had work of its own in flight, and
        // whose hold has run out: the run's count is said, once.
        if let Some(counted) = &self.counted {
            for run in self.follow_ups.holds_run_out() {
                counted(run).await;
            }
        }
        // A run whose failed turn stands is asked at every look whether bot-hq's own continue is
        // to be queued for it: what kept it back (a hold, a pause, a message of somebody's) may be gone.
        for run in runs.iter().filter(|run| run.failed_turn_at.is_some()) {
            self.continue_after_failure(run, &mut changes).await?;
            // Whether the API answers again, when a check of it is due (#189). The runner asks
            // whether the run is one to check now; the schedule alone says when.
            let failed_at = run.failed_turn_at.as_deref().unwrap_or_default();
            if self.follow_ups.api_checks().due(run.id, failed_at) {
                if let Some(under_way) = self.due(Kind::Probe, run.id, failed_at, true) {
                    let record = kept.records.get(&run.id).and_then(|record| record.follow.path().map(Path::to_path_buf));
                    to_do.asks.push(Ask { kind: Kind::Probe, project: run.project.clone(), task: run.task, run: run.id, was: failed_at.to_string(), said: None, record, _under_way: under_way });
                }
            }
        }
        // A stop a Pause owes a run is asked again at every look, paced like any ask, until the
        // runner says it came to something or the Pause is gone (#216, EYES c8b44dcf).
        for (run, task, project) in self.runner.owed_pause_runs() {
            if let Some(under_way) = self.due(Kind::PauseOwed, run, "owed", true) {
                to_do.asks.push(Ask { kind: Kind::PauseOwed, project, task, run, was: "owed".into(), said: None, record: None, _under_way: under_way });
            }
        }
        if let Some(listed) = &listed {
            for (folder, local) in listed.each() {
                self.by_name(folder, local, &mut changes, &mut to_do).await?;
            }
        }
        // Lists that could not all be read twice running: a run under a folder whose list was not
        // read is not followed, and quickens nothing; the others are followed as before (EYES,
        // plan review of `f560e60a`). With nothing to follow, the list is not asked again soon.
        let failing = could_be_read == Some(false) && kept.list_readable == Some(false);
        let followed = |run: &Watched| listed.as_ref().is_some_and(|listed| listed.in_folder(run.account_dir.as_deref()).is_some());
        let counted: HashSet<i64> = runs.iter().filter(|run| !failing || followed(run)).map(|run| run.id).collect();
        let soon = self.waiting(&runs, &seen, &counted, &mut changes, &mut to_do).await?;
        // The runs a turn of which ended: their reports are kept beside the looking, like everything a look finds to do.
        to_do.keeps = std::mem::take(&mut *self.turn_ended.lock().unwrap_or_else(|poisoned| poisoned.into_inner())).into_iter().collect();
        // A session that does not sleep, and a start whose session is not
        // known yet, are things a look would see change.
        let awake = runs.iter().filter(|run| counted.contains(&run.id)).any(|run| run.session.is_none() || !run.sleeps(&seen));
        let no_list = failing && !runs.iter().any(followed);
        let busy = codex_busy || (!no_list && (awake || out || soon || !to_do.is_empty()));
        Ok((Looked { changes, to_do, busy, records_read }, kept.list_readable))
    }

    /// Do what a look found to do: ask the runner, for each run on its own,
    /// so that one that waits for its turn holds up no other. Returns what
    /// changed, once every one of them has its answer. Each answer is kept
    /// and said when it comes: see [`Self::ask`].
    pub async fn act(&self, to_do: ToDo) -> Vec<Change> {
        let asked = to_do.asks.into_iter().map(|ask| self.ask(ask));
        let kept = to_do.keeps.into_iter().map(|run| self.keep(run));
        let (changes, _) = futures::future::join(futures::future::join_all(asked), futures::future::join_all(kept)).await;
        changes.into_iter().flatten().collect()
    }

    /// Keep the report of a run a turn of which has ended, as it stands in
    /// the run's worktree now ([`Runner::keep_report`]). The report is not
    /// committed and goes with the worktree; a turn's end is when a session
    /// has written what it found. Nothing waits for this, and nothing fails
    /// by it: what it could not do is in the log, and the next turn's end,
    /// the task's mark, the session's removal and the next start of the app
    /// each keep it again.
    async fn keep(&self, run: i64) {
        use crate::native::report::Keep;
        match self.runner.keep_report(run).await {
            Keep::Kept(_) | Keep::NoReport => {}
            Keep::NotRead(report) => tracing::info!(target: "native", run, state = report.state(), "a run's report was not kept at its turn's end: it is not read as one"),
            Keep::Failed(why) => tracing::warn!(target: "native", run, why = %why, "a run's report could not be kept at its turn's end"),
        }
    }

    /// Keep the report of every run there is, once the watching has begun
    /// ([`Self::run`]): the runs that are over too, because a worktree
    /// stands until its session is removed, whatever became of the run. It
    /// covers what no turn's end kept: the reports an earlier build never
    /// copied, and those written while the app was not running.
    ///
    /// Beside the looking, [`Pace::keep_batch`] runs at a go with
    /// [`Pace::keep_pause`] between two goes, the newest runs first; a run
    /// with nothing at its report's place costs one look at a folder and no
    /// write. It ends when it is told to stop, between two goes.
    async fn keep_all(&self, mut stopped: tokio::sync::watch::Receiver<bool>) {
        use crate::native::report::Keep;
        let runs: Vec<i64> = match sqlx::query_scalar("SELECT id FROM runs ORDER BY id DESC").fetch_all(self.db.pool()).await {
            Ok(runs) => runs,
            Err(failed) => {
                tracing::warn!(target: "native", error = %failed, "the runs could not be read to keep their reports");
                return;
            }
        };
        let (mut kept, mut failed) = (0usize, 0usize);
        let mut goes = runs.chunks(self.pace.keep_batch.max(1)).peekable();
        while let Some(go) = goes.next() {
            if *stopped.borrow() {
                return;
            }
            for run in go {
                match self.runner.keep_report(*run).await {
                    Keep::Kept(_) => kept += 1,
                    Keep::NoReport | Keep::NotRead(_) => {}
                    Keep::Failed(why) => {
                        failed += 1;
                        tracing::warn!(target: "native", run = *run, why = %why, "a run's report could not be kept after the app came up");
                    }
                }
            }
            if goes.peek().is_some() {
                tokio::select! {
                    _ = tokio::time::sleep(self.pace.keep_pause) => {}
                    told = stopped.changed() => {
                        if told.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        tracing::info!(target: "native", runs = runs.len(), kept, failed, "the runs' reports were kept after the app came up");
    }

    /// Ask the runner one thing. When its answer comes, that answer is
    /// kept, what it changed is said, and the asking is over: the run can
    /// be found to need asking again. None of that waits for anything else
    /// that is being asked.
    async fn ask(&self, ask: Ask) -> Option<Change> {
        let answer = match ask.kind {
            Kind::Pump => self.runner.pump(ask.task).await.map(Some),
            Kind::Start => self.runner.look_again(ask.task).await,
            Kind::Probe => self.runner.api_check(ask.task, ask.record.clone()).await,
            Kind::PauseOwed => self.runner.finish_owed_pause(ask.run).await,
        };
        let code = match &answer {
            Ok(Some(report)) => report.code,
            Ok(None) => "nothing_to_do",
            Err(_) => "failed",
        };
        // What is stored for why the message waits once the pump has answered, as `Runner::pump` writes
        // it: kept, so that words another writes later are told from these. An answer that could not be
        // written down leaves what was stored before, which is then no other's.
        let stored = match (&ask.kind, &answer) {
            (Kind::Pump, Ok(Some(report))) if report.text.contains(crate::native::runner::NOT_WRITTEN_DOWN) => ask.said.clone(),
            (Kind::Pump, Ok(Some(report))) if report.state == State::Nothing && !matches!(report.code, "nothing_waiting" | "no_session") => {
                Some(format!("{}: {}", report.code, report.text))
            }
            _ => None,
        };
        let what = match (ask.kind, answer) {
            (_, Err(failed)) => {
                tracing::warn!(task = ask.task, kind = ?ask.kind, "the runner could not be asked: {failed:#}");
                None
            }
            // A wake was tried: however it ended, that is news.
            (Kind::Pump, Ok(Some(report))) if report.state != State::Nothing => Some(What::Wake(report.code)),
            // Nothing was sent. What is stored for why is the runner's
            // answer of this try, as `Runner::pump` writes it (`<code>:
            // <words>`); it is news when it says otherwise: another word, or
            // the same word in other words (what is in doubt, what is known
            // of the session's rest), which the window shows as they are.
            (Kind::Pump, Ok(Some(_))) => (stored.as_deref() != ask.said.as_deref()).then_some(What::Waits),
            (Kind::Start, Ok(Some(report))) if report.state == State::Succeeded => Some(What::Start(report.code)),
            // A check was made: what it came to is shown with why the message waits, and a delivery is news.
            (Kind::Probe, Ok(Some(report))) if report.state != State::Nothing => Some(What::Wake(report.code)),
            (Kind::Probe, Ok(Some(_))) => Some(What::Waits),
            _ => None,
        };
        let Ask { kind, project, task, run, was, _under_way: under_way, .. } = ask;
        {
            let mut tried = self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            tried.insert((kind, run), Tried { was, at: Instant::now(), code, said: stored });
            // A check was made: the pump is asked again at the next look, so that why the message
            // waits, as stored, says where the checks stand now.
            if kind == Kind::Probe && code != "nothing_to_do" {
                tried.remove(&(Kind::Pump, run));
            }
        }
        // Its answer is on record: the run may be found to need asking again.
        drop(under_way);
        let change = Change::Run { project, task, run, what: what? };
        // Nobody listening is not a failure.
        let _ = self.changes.send(change.clone());
        Some(change)
    }

    /// Whether the runner is to be asked `kind` for `run`, as things stand
    /// (`was`): it is not being asked that right now, and it was never
    /// asked, or things stood otherwise when it was, or what it said then
    /// may have changed by itself and [`Pace::retry`] has passed. What it
    /// said may have changed by itself when its word says so, or when
    /// `again`: why the run's message waits, as stored, was written by
    /// another than this asking's pump since (a message's own sending), or
    /// says otherwise than this look sees ([`at_odds_with_the_look`]).
    /// `Some` is the mark of the asking, held until its answer.
    fn due(&self, kind: Kind, run: i64, was: &str, again: bool) -> Option<UnderWay> {
        let key = (kind, run);
        // Looked at and marked under one lock: of two looks, one finds it.
        let mut flight = self.flight.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if flight.contains(&key) {
            return None;
        }
        let due = match self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
            None => true,
            Some(last) if last.was != was => true,
            Some(last) => {
                let by_itself = !(kind == Kind::Pump && only_the_run_changes(last.code)) || again;
                by_itself && last.at.elapsed() >= self.pace.retry
            }
        };
        if !due {
            return None;
        }
        flight.insert(key);
        Some(UnderWay { key, flight: self.flight.clone() })
    }

    /// Whether the runner is being asked `kind` for `run` right now.
    fn under_way(&self, kind: Kind, run: i64) -> bool {
        self.flight.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(&(kind, run))
    }

    /// The sessions the list shows under names bot-hq gave to runs.
    ///
    /// Under the name of a start that is not settled, its session may have
    /// shown at last: the runner is asked to look again, and it alone takes
    /// a session as a run's. Under any other run's name, a session that is
    /// not the run's own is one that was started with what was the run's: a
    /// copy, or the session of a start its user gave up. It is written
    /// down, once, and said. Nothing is done to it, and it is never taken
    /// as the run's.
    async fn by_name(&self, folder: Option<&str>, listed: &Registry, changes: &mut Vec<Change>, to_do: &mut ToDo) -> Result<()> {
        let mut names: Vec<&str> = listed.rows.iter().filter_map(|row| row.name.as_deref()).filter(|name| name.starts_with(NAME_OPENS)).collect();
        names.sort_unstable();
        names.dedup();
        if names.is_empty() {
            return Ok(());
        }
        let runs = sqlx::query(
            "SELECT r.id, r.task_id, t.project, r.name_tag, r.claude_session_id, r.ended_at
               FROM runs r JOIN tasks t ON t.id = r.task_id
              WHERE r.account_dir IS ?2 AND r.name_tag IN (SELECT value FROM json_each(?1)) ORDER BY r.id",
        )
        .bind(serde_json::to_string(&names)?)
        .bind(folder)
        .fetch_all(self.db.pool())
        .await?;
        for row in runs {
            let (run, task, project): (i64, i64, String) = (row.try_get("id")?, row.try_get("task_id")?, row.try_get("project")?);
            let (name, own, ended): (String, Option<String>, Option<String>) = (row.try_get("name_tag")?, row.try_get("claude_session_id")?, row.try_get("ended_at")?);
            let under = registry::named(listed, &name);
            if own.is_none() && ended.is_none() {
                let mut sessions: Vec<&str> = under.iter().filter_map(|row| row.session_id.as_deref()).collect();
                sessions.sort_unstable();
                let was = sessions.join(",");
                if let Some(under_way) = self.due(Kind::Start, run, &was, false) {
                    to_do.asks.push(Ask { kind: Kind::Start, project, task, run, was, said: None, record: None, _under_way: under_way });
                }
                continue;
            }
            for listed_row in under {
                let Some(session) = listed_row.session_id.as_deref().filter(|session| !session.is_empty() && own.as_deref() != Some(*session)) else {
                    continue;
                };
                let note = if ended.is_some() { "seen in Claude Code's list under the run's name, after the run had ended" } else { "seen in Claude Code's list under the run's name" };
                // One statement: written down if it is not there, by whoever sees it first.
                let written = sqlx::query(
                    "INSERT INTO copies (run_id, claude_session_id, cwd, first_seen_at, note)
                     SELECT ?1, ?2, ?3, ?4, ?5 WHERE NOT EXISTS (SELECT 1 FROM copies WHERE run_id = ?1 AND claude_session_id = ?2)",
                )
                .bind(run)
                .bind(session)
                .bind(listed_row.cwd.as_deref())
                .bind(now())
                .bind(note)
                .execute(self.db.pool())
                .await?;
                if written.rows_affected() == 1 {
                    self.say(changes, Change::Run { project: project.clone(), task, run, what: What::Stray { session: session.to_string() } });
                }
            }
        }
        Ok(())
    }

    /// The runs with a message waiting: whether the runner is to be asked
    /// to send it on. It is asked when things stand otherwise than at the
    /// last try (the session's state, its short id's doubt, a hold, a view,
    /// the run's unsettled operations, how many other sessions of the
    /// project are alive, what is known of its rest), and again in time when
    /// what held the message back may have changed by itself, or when why it
    /// waits, as stored, was written by another or says otherwise than the
    /// look sees; the runner decides, and keeps its word for why a message
    /// waits on the run. A session that is alive is asked about
    /// too: the runner's word is then that the message goes at the turn's
    /// end.
    ///
    /// Returns whether a message waits for something that may change by
    /// itself: the runner is to be asked again in time, so the next look
    /// should not be long. Only a run in `counted` says so: one whose
    /// folder's list could not be read twice running waits for that list.
    async fn waiting(&self, runs: &[Watched], seen: &HashMap<i64, Sight>, counted: &HashSet<i64>, changes: &mut Vec<Change>, to_do: &mut ToDo) -> Result<bool> {
        let mut soon = false;
        // Where no message waits any more, nothing is said to wait: one
        // statement, so that a message queued meanwhile keeps its word.
        let cleared: Vec<i64> = sqlx::query_scalar(
            "UPDATE runs SET waits_because = NULL
              WHERE ended_at IS NULL AND waits_because IS NOT NULL AND resume_owed = 0
                AND NOT EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = runs.id AND f.state = 'queued')
          RETURNING id",
        )
        .fetch_all(self.db.pool())
        .await?;
        for run in runs.iter().filter(|run| cleared.contains(&run.id)) {
            self.say(changes, run.change(What::Waits));
        }
        let waiting = sqlx::query(
            "SELECT r.id, t.hold, r.attached, r.waits_because, r.identity_doubt,
                    (SELECT COUNT(*) FROM ops o WHERE o.run_id = r.id AND o.state IN ('running', 'unknown')) AS unsettled
               FROM runs r JOIN tasks t ON t.id = r.task_id
              WHERE r.ended_at IS NULL AND r.claude_session_id IS NOT NULL
                AND (r.resume_owed <> 0 OR EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'queued'))
              ORDER BY r.id",
        )
        .fetch_all(self.db.pool())
        .await?;
        for row in waiting {
            let id: i64 = row.try_get("id")?;
            // A run that began since this look read the runs is the next look's.
            let Some(run) = runs.iter().find(|run| run.id == id) else {
                continue;
            };
            let (hold, attached, unsettled): (i64, i64, i64) = (row.try_get("hold")?, row.try_get("attached")?, row.try_get("unsettled")?);
            let said: Option<String> = row.try_get("waits_because")?;
            let shown = run.shown(seen);
            // What puts the short id in doubt decides too, word and words, as this look wrote them:
            // what stops the session by its short id (a delivery at rest, Deliver now) waits while it
            // stands, why the message waits names it, and nothing else that may change says when it
            // goes or that it is another doubt now.
            let doubt: String = row.try_get::<Option<String>, _>("identity_doubt")?.unwrap_or_default();
            // What other runs of the project do decides too: how many of them are alive.
            let beside = runs.iter().filter(|other| other.project == run.project && other.id != id && seen.get(&other.id).is_some_and(Sight::is_alive)).count();
            // What is known of the session's rest decides too: a word that
            // comes for a session that stays idle changes nothing a look
            // reads from the database or the list, and lets its message go
            // ([`crate::native::rest`]).
            let rest = self.follow_ups.rests().standing(id).mark();
            // Which messages wait is not among it: what holds one back holds any.
            let was = format!("{shown}|{doubt}|{hold}|{attached}|{unsettled}|{beside}|{rest}");
            // Whoever pumped last read the list itself, and may have seen other than this look; and another
            // than this watcher may have pumped since it last asked (a message's own sending). Stored words
            // that this watcher's last asking did not store are asked about again in time, once, after which
            // its own answer stands; words at odds with this look ([`at_odds_with_the_look`]) are asked about
            // again in time for as long as they are. Neither quickens a look.
            let at_odds = at_odds_with_the_look(said.as_deref(), &doubt, shown);
            let another_wrote = self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&(Kind::Pump, id)).is_some_and(|last| last.said != said);
            if let Some(under_way) = self.due(Kind::Pump, id, &was, at_odds || another_wrote) {
                to_do.asks.push(Ask { kind: Kind::Pump, project: run.project.clone(), task: run.task, run: id, was, said, record: None, _under_way: under_way });
            } else {
                // Being asked right now, or held back by what may change by itself.
                soon |= counted.contains(&id)
                    && (self.under_way(Kind::Pump, id)
                        || self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&(Kind::Pump, id)).is_some_and(|last| !only_the_run_changes(last.code)));
            }
        }
        // What was asked for runs that have ended is forgotten.
        self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(_, run), _| runs.iter().any(|live| live.id == *run));
        Ok(soon)
    }

    /// A change is said when it is found: what was written down before a
    /// later step failed has been said.
    fn say(&self, changes: &mut Vec<Change>, change: Change) {
        // Nobody listening is not a failure.
        let _ = self.changes.send(change.clone());
        changes.push(change);
    }

    /// Observe every Codex worker's run that has not ended, once: its turn
    /// ends are counted with their receipts, whoever follows the task is
    /// told of a new count, and what its thread shows is written as the
    /// run's sight. Whether one is at work, or not known, so that the next
    /// look comes soon.
    async fn observe_codex(&self, changes: &mut Vec<Change>) -> Result<bool> {
        type Row = (i64, i64, String, Option<String>, Option<String>, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT r.id, r.task_id, t.project, r.account_dir, r.sight, r.name_tag FROM runs r JOIN tasks t ON t.id = r.task_id
              WHERE r.ended_at IS NULL AND r.runtime = 'codex' ORDER BY r.id",
        )
        .fetch_all(self.db.pool())
        .await?;
        let workers = self.runner.codex().cloned();
        let (mut busy, mut any_lost) = (false, false);
        for (run, task, project, home, was, name) in rows {
            use crate::native::codex::runs::Sight as Codex;
            // The daemon the run recorded, found dead while the run was not at rest: the run is lost
            // ([`crate::native::codex::runs::lose`]) before anything else is read of it.
            if let Some(workers) = &workers {
                any_lost |= self.lose_if_dead(workers.as_ref(), run).await?;
            }
            let state: Option<(Option<String>, Option<String>, Option<String>, bool)> = sqlx::query_as(
                "SELECT CASE WHEN lost_continued_at IS NULL THEN lost_at END, lost_because, lost_survivors, rested_at IS NOT NULL AND cleanup_doubt IS NULL FROM codex_runs WHERE run_id = ?",
            )
            .bind(run)
            .fetch_optional(self.db.pool())
            .await?;
            let (lost, at_rest) = match state {
                Some((Some(at), because, survivors, _)) => (Some(crate::native::codex::runs::lost_text(&at, because.as_deref(), survivors.as_deref())), false),
                Some((None, _, _, at_rest)) => (None, at_rest),
                None => (None, false),
            };
            let seen = match (home.as_deref().map(Path::new), &workers) {
                (None, _) => Codex::Unknown("the run names no worker home".into()),
                (_, None) => Codex::Unknown("this app holds no Codex worker daemons".into()),
                (Some(home), Some(workers)) => match workers.open_conn(home, false).await {
                    // Lost: its words, until a Deliver now continues it.
                    Err(_) if lost.is_some() => Codex::Unknown(lost.clone().unwrap_or_default()),
                    // At rest, its daemon not serving: nothing of it runs.
                    Err((code, _)) if at_rest && code == "daemon_down" => Codex::NotLoaded,
                    Err((_, why)) => Codex::Unknown(why),
                    Ok(conn) => {
                        let generation = || conn.generation_now();
                        let worker = crate::native::codex::runs::Worker { db: &self.db, call: conn.call(), generation: &generation, fences: workers.fences() };
                        let mut observed = worker.observe(run).await?;
                        if !observed.counted.is_empty() {
                            tracing::info!(run, counted = observed.counted.len(), "turn ends of a Codex run were counted");
                        }
                        // The newest context reading of a counted turn, kept at every look.
                        if let Some(thread) = sqlx::query_scalar::<_, Option<String>>("SELECT thread_id FROM codex_runs WHERE run_id = ?").bind(run).fetch_optional(self.db.pool()).await?.flatten() {
                            crate::native::codex::runs::keep_context(&self.db, run, &conn.usage(&thread)).await?;
                        }
                        // Its turns ended while no client was connected, and the daemon let the
                        // thread go: its terminals are listed only once it is resumed, in the
                        // run's own worktree, and its rest is proven so.
                        let owed: bool = sqlx::query_scalar("SELECT rested_at IS NULL AND cleanup_doubt IS NULL FROM codex_runs WHERE run_id = ?")
                            .bind(run)
                            .fetch_optional(self.db.pool())
                            .await?
                            .unwrap_or(false);
                        if observed.sight == Codex::NotLoaded && owed {
                            if let Some(worktree) = self.runner.codex_proven_worktree(&project, &name).await {
                                match worker.prove_unloaded_rest(run, &worktree).await? {
                                    Ok(()) => observed.at_rest = true,
                                    Err(why) => tracing::debug!(run, "the rest of a Codex run whose thread is not loaded is not proven: {why}"),
                                }
                            }
                        }
                        // A brief whose answer was lost, now seen taken: its start is settled; a
                        // follow-up's, its message has arrived.
                        self.runner.settle_codex_start(run).await?;
                        self.runner.settle_codex_follow_up(run).await?;
                        observed.sight
                    }
                },
            };
            // What is counted and not yet told is told, or held, whether or not its daemon
            // answered this look: the count is the planner's own, written before.
            self.tell_codex(run).await?;
            // A run proven at rest with a message waiting, or a pause's continue owed: it is sent now. And a claim a
            // delivery left open (the app stopped in it), whatever else waits and however the run
            // stands: the pump settles it first ([`Runner::pump`]).
            let (waits, open_claim): (bool, bool) = sqlx::query_as(
                "SELECT c.rested_at IS NOT NULL AND c.cleanup_doubt IS NULL
                          AND (EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = c.run_id AND f.state = 'queued') OR r.resume_owed <> 0),
                        EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = c.run_id AND f.state = 'claimed')
                   FROM codex_runs c JOIN runs r ON r.id = c.run_id WHERE c.run_id = ?",
            )
            .bind(run)
            .fetch_optional(self.db.pool())
            .await?
            .unwrap_or((false, false));
            if open_claim || (waits && matches!(seen, Codex::Idle | Codex::NotLoaded)) {
                match self.runner.pump(task).await {
                    Ok(report) => tracing::info!(run, code = report.code, "a waiting message of a Codex run at rest"),
                    Err(failed) => tracing::warn!(run, "a waiting message of a Codex run at rest could not be sent: {failed:#}"),
                }
            }
            let word = match &seen {
                Codex::Working => Sight::Working.as_str(),
                Codex::Waiting => "waiting",
                Codex::Idle => Sight::Idle.as_str(),
                Codex::NotLoaded => Sight::NoProcess.as_str(),
                Codex::Unknown(why) => {
                    sqlx::query("UPDATE codex_runs SET observe_error = ? WHERE run_id = ?").bind(why).bind(run).execute(self.db.pool()).await?;
                    Sight::Unknown.as_str()
                }
            };
            // A lost run is fenced: nothing of it is at work that a sooner look would see.
            busy |= matches!(seen, Codex::Working | Codex::Waiting | Codex::Unknown(_)) && lost.is_none();
            if was.as_deref() != Some(word) {
                let written = sqlx::query("UPDATE runs SET sight = ?, unknown_because = NULL, waiting_for = NULL WHERE id = ? AND ended_at IS NULL")
                    .bind(word)
                    .bind(run)
                    .execute(self.db.pool())
                    .await?;
                if written.rows_affected() == 1 {
                    self.say(changes, Change::Run { project, task, run, what: What::Sight(word) });
                }
            }
        }
        // A loss is told now, not at the next look.
        if any_lost {
            if let Some(replay) = &self.replay {
                replay().await;
            }
        }
        Ok(busy)
    }

    /// Lose a Codex run whose recorded daemon is dead ([`Alive::No`]) while
    /// it is not at rest and not lost already: the census of what that
    /// daemon may have left (its session, the run's worktree) is made and
    /// recorded with the loss ([`crate::native::codex::runs::lose`]). A
    /// daemon whose life cannot be told keeps today's doubt. Whether the run
    /// was lost now.
    ///
    /// [`Alive::No`]: crate::native::codex::census::Alive::No
    async fn lose_if_dead(&self, workers: &dyn crate::native::codex::workers::Daemons, run: i64) -> Result<bool> {
        use crate::native::codex::census;
        let found: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT c.daemon_generation, r.worktree_path FROM codex_runs c JOIN runs r ON r.id = c.run_id
              WHERE c.run_id = ? AND (c.lost_at IS NULL OR c.lost_continued_at IS NOT NULL) AND c.rested_at IS NULL AND c.thread_id IS NOT NULL",
        )
        .bind(run)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((Some(generation), worktree)) = found else { return Ok(false) };
        if workers.alive(&generation) != census::Alive::No {
            return Ok(false);
        }
        let pid = census::parse_generation(&generation).map(|(pid, _)| pid).unwrap_or(0);
        let survivors = match &worktree {
            Some(worktree) => match workers.census(pid, Path::new(worktree)) {
                Ok(found) => census::named(&found),
                Err(why) => format!("not made: {why}"),
            },
            None => "not made: the run has no worktree on record".to_string(),
        };
        let because = format!("its process {pid} is gone (daemon {generation})");
        let lost = crate::native::codex::runs::lose(&self.db, workers.fences(), run, &generation, &because, &survivors).await?;
        if let Some(lost) = &lost {
            // The census's command lines are the controller's to read (task_read), not the app log's.
            tracing::warn!(run, generation, counted = lost.counted.is_some(), "a Codex run's daemon was found dead while the run was not at rest; the run is lost");
        }
        Ok(lost.is_some())
    }

    /// Say a Codex run's turn ends that are counted and not yet said
    /// (`turn_ends > told_turn_ends`: a count committed before a restart is
    /// said at the next look, whether or not its daemon answers it). Said at
    /// once when the run's rest was proven (`rested_at`, written by an
    /// observation after the count and cleared by any dispatch); held
    /// back while work of its own may still be in flight (a turn at work, a
    /// listed terminal, a doubt about what its daemon started) until it is,
    /// or until the hold runs out; said at once, too, when the run is lost
    /// (nothing of it is at work through a daemon any more) ([`FollowUps::hold_turn_end`]; the look
    /// says a hold that ran out).
    async fn tell_codex(&self, run: i64) -> Result<()> {
        let Some(counted) = &self.counted else { return Ok(()) };
        let found: Option<(i64, i64, bool)> = sqlx::query_as(
            "SELECT r.turn_ends, r.told_turn_ends, (c.rested_at IS NOT NULL AND c.cleanup_doubt IS NULL) OR (c.lost_at IS NOT NULL AND c.lost_continued_at IS NULL) FROM runs r JOIN codex_runs c ON c.run_id = r.id WHERE r.id = ?",
        )
        .bind(run)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((count, told, at_rest)) = found else { return Ok(()) };
        if count <= told {
            return Ok(());
        }
        if at_rest {
            self.follow_ups.release_hold(run);
            counted(run).await;
        } else {
            self.follow_ups.hold_turn_end(run, count).await?;
        }
        Ok(())
    }

    /// Every Claude Code run that has not ended, as it is now.
    async fn runs(&self) -> Result<Vec<Watched>> {
        let rows = sqlx::query(
            "SELECT r.id, r.task_id, t.project, r.claude_session_id, r.sight, r.unknown_because, r.identity_doubt, r.short_id, r.waiting_for, r.worktree_path, r.transcript_path, r.last_line, r.asking,
                    r.account_dir, r.set_going_at, p.checkout_path, r.name_tag, r.own_worktree, r.failed_turn_at, r.model_seen, r.effort_seen, r.model_seen_at
               FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
              WHERE r.ended_at IS NULL AND r.runtime = 'claude_code' ORDER BY r.id",
        )
        .fetch_all(self.db.pool())
        .await?;
        let mut runs = Vec::with_capacity(rows.len());
        for row in rows {
            runs.push(Watched {
                id: row.try_get("id")?,
                task: row.try_get("task_id")?,
                project: row.try_get("project")?,
                session: row.try_get("claude_session_id")?,
                account_dir: row.try_get("account_dir")?,
                sight: row.try_get("sight")?,
                unknown_because: row.try_get("unknown_because")?,
                identity_doubt: row.try_get("identity_doubt")?,
                short: row.try_get("short_id")?,
                waiting_for: row.try_get("waiting_for")?,
                worktree_path: row.try_get("worktree_path")?,
                transcript_path: row.try_get("transcript_path")?,
                last_line: row.try_get("last_line")?,
                asking: row.try_get("asking")?,
                set_going_at: row.try_get("set_going_at")?,
                checkout: row.try_get("checkout_path")?,
                name: row.try_get("name_tag")?,
                own_worktree: row.try_get("own_worktree")?,
                failed_turn_at: row.try_get("failed_turn_at")?,
                model_seen: row.try_get("model_seen")?,
                effort_seen: row.try_get("effort_seen")?,
                model_seen_at: row.try_get("model_seen_at")?,
            });
        }
        Ok(runs)
    }

    /// The list, read once at a look. That it cannot be read, or can be
    /// again, is said once.
    async fn read_list(&self, kept: &mut Kept, changes: &mut Vec<Change>, since: &str) -> Option<Lists> {
        let listed = Lists::read(&self.db, self.claude.as_ref(), Some(since)).await;
        let readable = listed.as_ref().is_some_and(Lists::complete);
        if readable != kept.list_readable.unwrap_or(true) {
            self.say(changes, Change::List { readable });
        }
        kept.list_readable = Some(readable);
        listed
    }

    /// What the list shows of each run, written down where that changed.
    /// Returns what it showed of every run that has a session, `Unknown`
    /// included.
    async fn see_all(&self, runs: &[Watched], listed: &Lists, changes: &mut Vec<Change>) -> Result<HashMap<i64, Sight>> {
        let mut seen = HashMap::new();
        for run in runs {
            let Some(local) = listed.in_folder(run.account_dir.as_deref()) else {
                if run.session.is_some() {
                    self.not_known(run, &Unclear::Unread, None, changes).await?;
                    seen.insert(run.id, Sight::Unknown);
                }
                continue;
            };
            if let Some(sight) = self.see(run, local, changes).await? {
                seen.insert(run.id, sight);
            }
        }
        // One statement for all of them: when the list last said something certain of each, and,
        // of each it showed alive, that this was the last time it was seen alive, and how.
        // Not known is no sighting: it moves neither.
        let certain: Vec<i64> = seen.iter().filter(|(_, sight)| **sight != Sight::Unknown).map(|(run, _)| *run).collect();
        let alive: HashMap<String, &str> = seen.iter().filter(|(_, sight)| sight.is_alive()).map(|(run, sight)| (run.to_string(), sight.as_str())).collect();
        sqlx::query(
            "UPDATE runs
                SET last_seen_at = ?1,
                    last_alive_sight = COALESCE((SELECT value FROM json_each(?3) WHERE key = CAST(runs.id AS TEXT)), last_alive_sight),
                    last_alive_at = CASE WHEN EXISTS (SELECT 1 FROM json_each(?3) WHERE key = CAST(runs.id AS TEXT)) THEN ?1 ELSE last_alive_at END
              WHERE ended_at IS NULL AND id IN (SELECT value FROM json_each(?2))",
        )
        .bind(now())
        .bind(serde_json::to_string(&certain)?)
        .bind(serde_json::to_string(&alive)?)
        .execute(self.db.pool())
        .await?;
        Ok(seen)
    }

    /// The list could not be read: what it shows of every run's session now
    /// is not known, and that is written down, with why. When each was last
    /// seen, and last seen alive, stands as it was.
    async fn none_seen(&self, runs: &[Watched], changes: &mut Vec<Change>) -> Result<HashMap<i64, Sight>> {
        let mut seen = HashMap::new();
        for run in runs.iter().filter(|run| run.session.is_some()) {
            self.not_known(run, &Unclear::Unread, None, changes).await?;
            seen.insert(run.id, Sight::Unknown);
        }
        Ok(seen)
    }

    /// What the list shows of a run's session now is not known, for `why`,
    /// with what puts its short id in doubt beside it, if anything does
    /// ([`registry::identity_doubt`]): written down where the run has
    /// another word, another reason or another doubt. Where it works, and
    /// when it was last seen, are left as they were.
    async fn not_known(&self, run: &Watched, why: &Unclear, doubt: Option<&IdentityDoubt>, changes: &mut Vec<Change>) -> Result<()> {
        let because = why.stored();
        let doubt = doubt.map(IdentityDoubt::stored);
        if run.sight == Sight::Unknown.as_str() && run.unknown_because.as_deref() == Some(because.as_str()) && run.waiting_for.is_none() && run.identity_doubt == doubt {
            return Ok(());
        }
        // A run that ended since it was read keeps what was last seen of it.
        let written = sqlx::query("UPDATE runs SET sight = ?, unknown_because = ?, identity_doubt = ?, waiting_for = NULL WHERE id = ? AND ended_at IS NULL")
            .bind(Sight::Unknown.as_str())
            .bind(&because)
            .bind(&doubt)
            .bind(run.id)
            .execute(self.db.pool())
            .await?;
        if written.rows_affected() == 1 {
            self.say(changes, run.change(What::Sight(Sight::Unknown.as_str())));
        }
        Ok(())
    }

    /// Write down what `listed` shows of one run's session, where that is
    /// not what the run has. Returns what it shows; `None` for a run that
    /// has no session yet.
    async fn see(&self, run: &Watched, listed: &Registry, changes: &mut Vec<Change>) -> Result<Option<Sight>> {
        let Some(session) = run.session.as_deref() else {
            return Ok(None);
        };
        let (sight, why) = registry::sight_and_why(Some(listed), session);
        // What may be done to the session by its short id, from the same list: apart from what it
        // is seen doing, and written beside it.
        let doubt = registry::identity_doubt(listed, session, run.short.as_deref(), &sight, why.as_ref());
        if let Some(why) = why {
            // The list does not say. That is what is seen now, with why; what was seen before is
            // history, and kept as that (`last_seen_at`, `last_alive_*`).
            self.not_known(run, &why, doubt.as_ref(), changes).await?;
            return Ok(Some(sight));
        }
        let doubt = doubt.map(|doubt| doubt.stored());
        if sight.is_alive() {
            if let Some(read) = &run.set_going_at {
                list_caught_up(&self.db, run.id, read).await?;
            }
        }
        // Which worktree is the run's own is written down the first time the list shows its
        // session there. A start writes it too, when the list shows it that soon.
        let mut placed = false;
        if let (None, Some(checkout)) = (&run.own_worktree, run.checkout.as_deref()) {
            let cwd = registry::row_of(listed, session).and_then(|row| row.cwd.as_deref());
            placed = own_worktree_seen(&self.db, run.id, Path::new(checkout), &run.name, cwd).await?;
        }
        let waiting_for = sight.waiting_for().map(str::to_string);
        let place = place(registry::row_of(listed, session), run, &sight);
        if sight.as_str() == run.sight && waiting_for == run.waiting_for && place == run.worktree_path && run.unknown_because.is_none() && doubt == run.identity_doubt {
            // Nothing the list shows has changed. But what there is to read of the run has, once
            // its own worktree is on record (its report can be reached from then on): that is said.
            if placed {
                self.say(changes, run.change(What::Sight(sight.as_str())));
            }
            return Ok(Some(sight));
        }
        // A run that ended since it was read keeps what was last seen of it.
        let written = sqlx::query("UPDATE runs SET sight = ?, unknown_because = NULL, identity_doubt = ?, waiting_for = ?, worktree_path = ? WHERE id = ? AND ended_at IS NULL")
            .bind(sight.as_str())
            .bind(&doubt)
            .bind(&waiting_for)
            .bind(&place)
            .bind(run.id)
            .execute(self.db.pool())
            .await?;
        if written.rows_affected() == 1 {
            self.say(changes, run.change(What::Sight(sight.as_str())));
        }
        Ok(Some(sight))
    }

    /// The sessions' own records: what each last said and asks, and what
    /// became of each message that has left for it.
    ///
    /// Whether a record has something new is told by the record itself,
    /// never by what the list shows of its session: a record is read when
    /// its file is not what it was when it was last read to its end. (A
    /// session can run and sleep again between two looks, and the list
    /// shows it asleep at both.) While a message is out for the session,
    /// its record is read at every look.
    ///
    /// Returns whether a look has more to find here soon (a message is out,
    /// or the record of a session that sleeps is not read to its end yet),
    /// and how many records were read.
    async fn read_records(&self, kept: &mut Kept, runs: &[Watched], seen: &HashMap<i64, Sight>, changes: &mut Vec<Change>) -> Result<(bool, usize)> {
        let awaiting = self.follow_ups.awaiting_receipt().await?;
        // The turn ends the hook reported are taken AFTER the messages are
        // read, never before. The hook reports a turn's end and then takes a
        // message; so every report made before a message left has been made
        // by the time that message is read here, and is taken by this look
        // or an earlier one. The look that first finds a message gone
        // concludes nothing from what it took, so a turn's end from before a
        // message is never heard as the end of the turn that message set
        // going. (Taken first, a report made while the look was under way
        // stayed for the next look, which took it for a later turn's.)
        let ended = heard(&mut kept.turn_ends);
        let (mut more, mut read_now) = (false, 0);
        // The wakes that are under way right now, by the message each carries.
        let under_way: HashSet<String> = sqlx::query_scalar::<_, Option<String>>("SELECT json_extract(payload, '$.tag') FROM ops WHERE kind = 'resume' AND state = 'running'")
            .fetch_all(self.db.pool())
            .await?
            .into_iter()
            .flatten()
            .collect();
        for run in runs {
            let Some(session) = run.session.as_deref() else {
                continue;
            };
            let mine: Vec<&Stored> = awaiting.iter().filter(|message| message.run_id == run.id).collect();
            let gone_out = mine.iter().any(|message| message.state == "claimed");
            more |= gone_out;
            let quiet = run.sleeps(seen);
            let mut record = kept.records.remove(&run.id).filter(|record| record.session == session).unwrap_or_else(|| Record::new(session, kept.looks));
            if quiet && !gone_out && record.not_before.is_some_and(|at| Instant::now() < at) {
                // Not found, or not readable, a moment ago; its session
                // sleeps and nothing is out for it. It is looked for again
                // in time, not at every look.
                kept.records.insert(run.id, record);
                continue;
            }
            // Where the hook last said the record is.
            let hint = run.transcript_path.as_deref().map(PathBuf::from);
            let dir = run.account_dir.as_ref().map(|folder| Path::new(folder).join("projects")).unwrap_or_else(|| self.projects_dir.clone());
            let bytes = self.pace.look_bytes;
            // A file is looked at off the threads everything else here runs on.
            let read = tokio::task::spawn_blocking(move || {
                if !gone_out && record.unchanged(hint.as_deref()) {
                    return (record, None);
                }
                // A reading begun anew goes on where the record was, when the hook names no place.
                let at = hint.or_else(|| record.was_at.clone());
                let look = record.follow.look_up_to(&dir, at.as_deref(), bytes);
                record.read_out = match look {
                    Look::Read { caught_up: true } => Stamp::of_read(&record.follow),
                    _ => None,
                };
                (record, Some(look))
            })
            .await;
            let (mut record, look) = match read {
                Ok(read) => read,
                Err(failed) => {
                    // The reading is begun anew at the next look.
                    tracing::warn!(run = run.id, "reading a session's record did not end: {failed}");
                    continue;
                }
            };
            let Some(look) = look else {
                // As it was when it was read to its end: nothing new in it.
                kept.records.insert(run.id, record);
                continue;
            };
            read_now += 1;
            record.not_before = matches!(look, Look::Missing | Look::Unreadable(_)).then(|| Instant::now() + self.pace.retry);
            more |= quiet && matches!(look, Look::Read { caught_up: false });
            let at = Seen { run, look_no: kept.looks, look: &look, record: &record, sight: seen.get(&run.id), turn_ended: ended.contains(&run.id) };
            let done = self.read_one(&mut kept.doubts, &at, &mine, &under_way, changes).await;
            if matches!(done, Ok(true)) {
                record.begin_anew(kept.looks);
            }
            kept.records.insert(run.id, record);
            done?;
        }
        // What is kept is of runs that have not ended, and of messages that
        // are still out.
        kept.records.retain(|run, _| runs.iter().any(|live| live.id == *run));
        kept.doubts.retain(|(tag, offer), _| awaiting.iter().any(|message| message.state == "claimed" && message.tag == *tag && message.offers == *offer));
        Ok((more, read_now))
    }

    /// One run's record at one look. Returns whether the record is to be
    /// read anew from its start: see [`Self::settle`].
    async fn read_one(&self, doubts: &mut HashMap<(String, i64), Doubt>, at: &Seen<'_>, mine: &[&Stored], under_way: &HashSet<String>, changes: &mut Vec<Change>) -> Result<bool> {
        if matches!(at.look, Look::Read { caught_up: true }) {
            // Only a record read to its end says what was said LAST, and which reply is the newest.
            self.said(at.run, at.record.follow.facts(), changes).await?;
            self.failed_turn(at.run, at.record.follow.facts(), changes).await?;
        }
        if matches!(at.look, Look::Read { .. }) {
            // The turn ends in what has been read so far, held against what the hooks reported:
            // one that no hook reported (the app was not running, its socket was not there) is
            // counted here. A row that can be read is one whose hooks are through, so nothing is
            // judged too early; and each is judged once, whatever is read again.
            let judged = self.follow_ups.judge_turn_ends(at.run.id, at.record.follow.facts()).await?;
            if judged.heard + judged.counted > 0 {
                // A turn of the run has ended, reported by its hook or not: its report is kept as it stands now.
                self.turn_ended(at.run.id);
            }
            if judged.counted > 0 {
                tracing::info!(run = at.run.id, counted = judged.counted, "turn ends that no hook reported were counted from the session's record");
                // Nothing says what such a turn left in flight: it is told like any, and what was held of the run with it.
                self.follow_ups.release_hold(at.run.id);
                self.say(changes, at.run.change(What::TurnEnds(judged.counted)));
                if let Some(counted) = &self.counted {
                    counted(at.run.id).await;
                }
            }
        }
        let mut anew = false;
        for message in mine {
            anew |= self.settle(doubts, at, message, under_way.contains(&message.tag), changes).await?;
        }
        Ok(anew)
    }

    /// A turn of the run has ended: its report is to be kept, by what this
    /// look hands on to be done ([`ToDo::keeps`]).
    fn turn_ended(&self, run: i64) {
        self.turn_ended.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(run);
    }

    /// Write down what the session last said, what it asks and what it runs
    /// on, where that is not what its run has.
    ///
    /// What it runs on is what its newest reply that the API answered says
    /// ([`Facts::runs_on`]): the model and the effort, and that reply's time,
    /// written together, and only over an older reading or none. A reading
    /// begun anew from the start of a file that was replaced or cut back can
    /// hold only older replies than the run has seen: the newer reading then
    /// stands, whole, and what was said and asked is written all the same.
    /// Nothing here takes a reading away.
    async fn said(&self, run: &Watched, facts: &Facts, changes: &mut Vec<Change>) -> Result<()> {
        let (last, asks) = (facts.last_said(), facts.pending_question().map(asking));
        let runs_on = facts.runs_on().map(|seen| (seen, seen.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))).filter(|(seen, at)| {
            // Times as this database stores them: their order is their text's.
            let newer = run.model_seen_at.as_deref().is_none_or(|had| had <= at.as_str());
            newer && (run.model_seen.as_deref(), run.effort_seen.as_deref(), run.model_seen_at.as_deref()) != (Some(seen.model.as_str()), seen.effort.as_deref(), Some(at.as_str()))
        });
        if last == run.last_line.as_deref() && asks == run.asking && runs_on.is_none() {
            return Ok(());
        }
        let (model, effort, at) = match &runs_on {
            Some((seen, at)) => (Some(seen.model.as_str()), seen.effort.as_deref(), Some(at.as_str())),
            None => (None, None, None),
        };
        // The reading is held to the run's as it stands when this is written, not as the look read it: a
        // newer one written meanwhile stands. (Every expression reads the row as it was before this write.)
        let written = sqlx::query(
            "UPDATE runs
                SET last_line = ?1, asking = ?2,
                    model_seen = CASE WHEN ?5 IS NOT NULL AND (model_seen_at IS NULL OR model_seen_at <= ?5) THEN ?3 ELSE model_seen END,
                    effort_seen = CASE WHEN ?5 IS NOT NULL AND (model_seen_at IS NULL OR model_seen_at <= ?5) THEN ?4 ELSE effort_seen END,
                    model_seen_at = CASE WHEN ?5 IS NOT NULL AND (model_seen_at IS NULL OR model_seen_at <= ?5) THEN ?5 ELSE model_seen_at END
              WHERE id = ?6 AND ended_at IS NULL",
        )
        .bind(last)
        .bind(&asks)
        .bind(model)
        .bind(effort)
        .bind(at)
        .bind(run.id)
        .execute(self.db.pool())
        .await?;
        if written.rows_affected() == 1 {
            self.say(changes, run.change(What::Said));
        }
        Ok(())
    }

    /// Write down that the session's record ends in a turn an API error
    /// ended, or that it no longer does, where that is not what its run has.
    ///
    /// Claude Code runs no `Stop` hook for such a turn and writes no
    /// `turn_duration` row for it (2.1.331), so nothing else here hears of
    /// it: the session sits with its process, idle, as after any turn. It is
    /// a turn's end all the same, and is counted as one, once: when it is
    /// later than the last turn end counted on the run. Whoever is told of
    /// counted turn ends is told. Only a record read to its end says how the
    /// session stands.
    async fn failed_turn(&self, run: &Watched, facts: &Facts, changes: &mut Vec<Change>) -> Result<()> {
        // Before anything is written: whatever was known of the session's rest from before that
        // turn is gone, and so is a claim on it that has not acted yet (EYES-2 6f5d2f46). Said at
        // every such reading, whatever the run already has: it takes away only what is older than
        // the error, and only a turn end heard after the error says "at rest" again.
        if let Some((at, _)) = facts.failed_turn() {
            self.follow_ups.rests().turn_failed(run.id, at);
        }
        let stands = facts.failed_turn().map(|(at, error)| (at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true), error));
        match (stands, run.failed_turn_at.as_deref()) {
            (None, None) => {}
            (Some((at, _)), Some(was)) if was == at => {}
            (None, Some(_)) => {
                // The session went on: bot-hq's continue for that failure, where it still waits, is
                // taken back in the change that takes the failure off the run.
                let mut change = self.db.begin_writing().await?;
                let written = sqlx::query("UPDATE runs SET failed_turn_at = NULL, failed_turn_error = NULL WHERE id = ? AND ended_at IS NULL").bind(run.id).execute(&mut *change).await?;
                let taken_back = FollowUps::withdraw_continues_within(&mut change, run.id).await?;
                change.commit().await?;
                if written.rows_affected() == 1 {
                    self.say(changes, run.change(What::FailedTurn(false)));
                }
                if taken_back > 0 {
                    tracing::info!(run = run.id, "bot-hq's own continue was taken back: the session went on by itself");
                }
            }
            (Some((at, error)), _) => {
                let mut change = self.db.begin_writing().await?;
                let last: Option<Option<String>> = sqlx::query_scalar("SELECT turn_end_at FROM runs WHERE id = ? AND ended_at IS NULL").bind(run.id).fetch_optional(&mut *change).await?;
                let Some(last) = last else {
                    return Ok(());
                };
                // Both as this database writes a time: to the millisecond, so their order is the text's.
                let counts = last.as_deref().is_none_or(|last| last < at.as_str());
                sqlx::query("UPDATE runs SET failed_turn_at = ?1, failed_turn_error = ?2, turn_ends = turn_ends + ?3, turn_end_at = CASE WHEN ?3 = 1 THEN ?1 ELSE turn_end_at END WHERE id = ?4")
                    .bind(&at)
                    .bind(error)
                    .bind(i64::from(counts))
                    .bind(run.id)
                    .execute(&mut *change)
                    .await?;
                change.commit().await?;
                tracing::info!(run = run.id, error, counted = counts, "a session's turn was ended by an API error");
                // A turn's end like any: the report is kept as the session left it.
                self.turn_ended(run.id);
                // A failure is no routine progress: what was held back of the run is told with it.
                self.follow_ups.release_hold(run.id);
                self.say(changes, run.change(What::FailedTurn(true)));
                // At once, not a look later; and before the turn end is said, which names the first
                // check of whether the API answers again only when a message waits.
                let continued = self.continue_after_failure(run, changes).await;
                if counts {
                    if let Some(counted) = &self.counted {
                        counted(run.id).await;
                    }
                }
                continued?;
            }
        }
        Ok(())
    }

    /// Have bot-hq's own continue queued for a run whose failed turn stands,
    /// where that is to be done ([`FollowUps::continue_after_failure`]), and
    /// say so. Nothing is stopped for it: the pump that follows says why it
    /// waits, and sends it when the session has no process.
    async fn continue_after_failure(&self, run: &Watched, changes: &mut Vec<Change>) -> Result<()> {
        if let Some(tag) = self.follow_ups.continue_after_failure(run.id).await? {
            tracing::info!(run = run.id, tag, "bot-hq queued its own continue for a session whose turn an API error ended");
            self.say(changes, run.change(What::Message { tag, state: "queued" }));
        }
        Ok(())
    }

    /// Hold one message that has left against its session's record: see the
    /// module's words on when a record's silence is believed.
    ///
    /// Returns whether the record is to be read anew from its start. That
    /// is asked for when everything else says the message did not arrive
    /// and the reading at hand was begun before that was so: the message's
    /// absence is then concluded at a later look, from the new reading,
    /// once that has come to the record's end. Like every reading here it
    /// takes a bounded part at a look.
    async fn settle(&self, doubts: &mut HashMap<(String, i64), Doubt>, at: &Seen<'_>, message: &Stored, wake_under_way: bool, changes: &mut Vec<Change>) -> Result<bool> {
        let (Some(route), Some(claimed_at)) = (message.route.as_deref().and_then(Route::of), message.claimed_at.as_deref()) else {
            return Ok(false);
        };
        let key = (message.tag.clone(), message.offers);
        let facts = at.record.follow.facts();
        if matches!(at.look, Look::Read { .. }) && facts.receipt(&message.tag, route, claimed_at) {
            doubts.remove(&key);
            self.accepted(at.run, message, changes).await?;
            return Ok(false);
        }
        if message.state != "claimed" {
            // Uncertain already: only its record changes that.
            return Ok(false);
        }
        let doubt = doubts.entry(key.clone()).or_insert(Doubt { first: at.look_no, over_since: None, unread_since: None, believable_at: None });
        if route == Route::Resume && wake_under_way {
            // Its wake has not answered yet, and may still send it back.
            return Ok(false);
        }
        // A message that was gone before this watcher's first look was left
        // open by whoever was here before.
        let (from_before, first_sight) = (doubt.first == 1, doubt.first == at.look_no);
        if first_sight && !from_before {
            // Whatever this look saw, it may have seen before the message
            // left: a turn's end that the hook reports is reported before
            // the message is taken.
            return Ok(false);
        }
        let now = Instant::now();
        match at.look {
            Look::Read { .. } => doubt.unread_since = None,
            Look::Missing | Look::Unreadable(_) => {
                doubt.unread_since.get_or_insert(now);
                // A reading that missed a look is not one reading of the
                // record from its start to its end: the confirmation, if
                // one was under way, begins again.
                doubt.believable_at = None;
            }
        }
        let over = from_before || at.turn_ended || matches!(at.sight, Some(Sight::Idle | Sight::NoProcess | Sight::Gone)) || facts.turn_end_after(claimed_at).is_some();
        if over {
            doubt.over_since.get_or_insert(now);
        }
        let waited = |since: Option<Instant>| since.is_some_and(|since| since.elapsed() >= self.pace.doubt);
        let (unread, silent) = (waited(doubt.unread_since), waited(doubt.over_since) && matches!(at.look, Look::Read { caught_up: true }));
        // The look at which its absence became believable: this one, if none before.
        let believable_at = silent.then(|| *doubt.believable_at.get_or_insert(at.look_no));
        if unread {
            doubts.remove(&key);
            self.uncertain(at.run, message, changes).await?;
            return Ok(false);
        }
        let Some(believable_at) = believable_at else {
            return Ok(false);
        };
        if at.record.began <= believable_at {
            // The reading at hand was begun before the message's absence
            // became believable, and went on from where it stood. That the
            // message is not there is concluded only from a reading of the
            // whole record that began since: this one is begun anew.
            return Ok(true);
        }
        doubts.remove(&key);
        self.uncertain(at.run, message, changes).await?;
        Ok(false)
    }

    /// The session's record shows the message.
    async fn accepted(&self, run: &Watched, message: &Stored, changes: &mut Vec<Change>) -> Result<()> {
        if self.follow_ups.accept(&message.tag).await? {
            self.say(changes, run.change(What::Message { tag: message.tag.clone(), state: "accepted" }));
        }
        Ok(())
    }

    /// The offer that was watched has no record in time.
    async fn uncertain(&self, run: &Watched, message: &Stored, changes: &mut Vec<Change>) -> Result<()> {
        if self.follow_ups.mark_uncertain(&message.tag, message.offers).await? {
            self.say(changes, run.change(What::Message { tag: message.tag.clone(), state: "uncertain" }));
        }
        Ok(())
    }
}

/// Where the run's session works, when that is not the project's checkout
/// itself: the folder its row names. A row that names none, and no row,
/// leave the place last seen.
///
/// So does the row of a session that has no process. Claude Code's list
/// names the folder such a session was started from, the checkout, also
/// when the session worked in a worktree and that worktree is still there
/// (seen on 2.1.328): it does not say where the session was.
fn place(row: Option<&AgentRow>, run: &Watched, sight: &Sight) -> Option<String> {
    if !sight.is_alive() {
        return run.worktree_path.clone();
    }
    let Some(cwd) = row.and_then(|row| row.cwd.as_deref()).filter(|cwd| !cwd.is_empty()) else {
        return run.worktree_path.clone();
    };
    if run.worktree_path.as_deref() == Some(cwd) {
        return run.worktree_path.clone();
    }
    match run.checkout.as_deref() {
        Some(checkout) if cwd == checkout || same_place(Path::new(cwd), Path::new(checkout)) => None,
        Some(_) => Some(cwd.to_string()),
        // Which folder is the checkout is not known, so neither is whether this is another.
        None => run.worktree_path.clone(),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::native::checkout::Checkouts;
    use crate::native::claude_cli::{CliReply, Ran};
    use crate::native::followups::AtTurnEnd;
    use crate::native::hook::{block_reason, FollowUp, Sender, TurnEnd, PROTOCOL};
    use crate::native::runner::{Places, Waits};
    use crate::native::transcript::recorded::{ask_row, feedback_row, prompt_row, reply_row, result_row, said_row, turn_end_row};
    use futures::future::BoxFuture;
    use serde_json::Value;
    use std::io::{Seek, SeekFrom, Write};
    use std::sync::Mutex;

    const SESSIONS: [&str; 2] = ["2db186c2-7d3d-43d9-9ecd-d75125f27323", "56898fcb-79be-4d7b-a1b3-0aa0273a2fab"];
    const CHECKOUT: &str = "/x/native/pilot/checkout";
    /// Before any message of these tests left, and after.
    const EARLIER: &str = "2020-01-01T00:00:00.000Z";
    const LATER: &str = "2099-01-01T00:00:00.000Z";
    const HOUR: Duration = Duration::from_secs(3600);
    const TEXT: &str = "Also add a test for the empty file.";
    /// No wait at all: what was seen decides alone. And the runner is asked
    /// again only when something changed.
    const AT_ONCE: Pace = Pace { doubt: Duration::ZERO, look_bytes: LOOK_BYTES, retry: HOUR, after_end: Duration::from_secs(600), look: Duration::from_millis(5), quiet: Duration::from_millis(5), turn_ends_held: Duration::from_secs(600), keep_batch: 16, keep_pause: Duration::from_millis(1) };

    /// A stand-in for `claude` that has only a list: the rows the test set,
    /// or nothing that can be read.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Option<Vec<Value>>>,
        accounts: Mutex<HashMap<String, Vec<Value>>>,
        reads: Mutex<usize>,
        /// What happens to the database while the list is being read.
        meanwhile: Mutex<Option<(NativeDb, &'static str)>>,
        /// Every wake asked for: the session, and the prompt it was given.
        woken: Mutex<Vec<(String, String)>>,
        /// When set, a wake waits here until the test lets it go on.
        wake_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// When set, only wakes of this session wait at the gate.
        wake_gate_for: Mutex<Option<&'static str>>,
        /// When set, a read of the list waits here.
        list_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// Every check of whether the API answers: the model it named.
        probed: Mutex<Vec<String>>,
        /// Whether those checks are answered.
        probes_answer: std::sync::atomic::AtomicBool,
        /// From the read of each number on, the list shows the rows given with it (`None`: it cannot be read).
        from_read: Mutex<std::collections::VecDeque<(usize, Option<Vec<Value>>)>>,
    }

    impl Listing {
        fn shows(&self, rows: Vec<Value>) {
            *self.rows.lock().unwrap() = Some(rows);
        }

        /// The list shows each set of rows from the read of its number on (counted as `reads` counts).
        fn shows_from(&self, shown: Vec<(usize, Vec<Value>)>) {
            self.reads_from(shown.into_iter().map(|(from, rows)| (from, Some(rows))).collect());
        }

        /// As [`Self::shows_from`], where `None` is a list that cannot be read from that read on.
        fn reads_from(&self, shown: Vec<(usize, Option<Vec<Value>>)>) {
            *self.from_read.lock().unwrap() = shown.into();
        }

        fn cannot_be_read(&self) {
            *self.rows.lock().unwrap() = None;
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }

        fn woken(&self) -> Vec<(String, String)> {
            self.woken.lock().unwrap().clone()
        }
    }

    fn never() -> CliReply {
        CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
    }

    impl ClaudeCli for Listing {
        fn launch<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a Path, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        /// A wake that wakes: the session takes the prompt, and the list shows it at work.
        fn resume<'a>(&'a self, _: &'a Path, session_id: &'a str, prompt: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.woken.lock().unwrap().push((session_id.to_string(), prompt.to_string()));
                let only = *self.wake_gate_for.lock().unwrap();
                let gate = self.wake_gate.lock().unwrap().clone().filter(|_| only.is_none_or(|only| only == session_id));
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                if let Some(rows) = self.rows.lock().unwrap().as_mut() {
                    for row in rows.iter_mut().filter(|row| row["sessionId"] == session_id) {
                        *row = working(session_id);
                    }
                }
                let stdout = format!("note: woke session {} with its saved options (--settings /x/settings.json)\n", &session_id[..8]);
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout, stderr: String::new() }
            })
        }
        fn agents<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                let read = {
                    let mut reads = self.reads.lock().unwrap();
                    *reads += 1;
                    *reads
                };
                {
                    let mut from_read = self.from_read.lock().unwrap();
                    while from_read.front().is_some_and(|(from, _)| *from <= read) {
                        let (_, rows) = from_read.pop_front().unwrap();
                        *self.rows.lock().unwrap() = rows;
                    }
                }
                let gate = self.list_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let meanwhile = self.meanwhile.lock().unwrap().take();
                if let Some((db, sql)) = meanwhile {
                    sqlx::query(sql).execute(db.pool()).await.unwrap();
                }
                let rows = match account {
                    Some(folder) => self.accounts.lock().unwrap().get(folder).cloned(),
                    None => self.rows.lock().unwrap().clone(),
                };
                match rows {
                    Some(rows) => CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(rows).to_string(), stderr: String::new() },
                    None => CliReply { ran: Ran::Finished { code: Some(1) }, stdout: String::new(), stderr: "error: the service could not be reached\n".into() },
                }
            })
        }
        fn stop<'a>(&'a self, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn probe<'a>(&'a self, _account: Option<&'a str>, model: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.probed.lock().unwrap().push(model.unwrap_or("default").to_string());
                let stdout = if self.probes_answer.load(std::sync::atomic::Ordering::SeqCst) { r#"{"is_error":false}"# } else { r#"{"is_error":true,"api_error_status":529}"# };
                CliReply { ran: Ran::Finished { code: Some(i32::from(!self.probes_answer.load(std::sync::atomic::Ordering::SeqCst))) }, stdout: stdout.into(), stderr: String::new() }
            })
        }
    }

    struct World {
        db: NativeDb,
        list: Arc<Listing>,
        follow_ups: FollowUps,
        runner: Arc<Runner>,
        /// Where the stand-in sessions' records are, and the runner's own files.
        projects: tempfile::TempDir,
        watcher: Arc<Watcher>,
    }

    impl World {
        /// The project `pilot` and its task 1, whose run 1 has the session
        /// `SESSIONS[0]`; and a watcher that waits for nothing.
        async fn new() -> Self {
            Self::pacing(AT_ONCE).await
        }

        async fn pacing(pace: Pace) -> Self {
            let db = NativeDb::memory().await.unwrap();
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/x/user/pilot', ?, 'git@example.invalid:pilot.git', 'then')")
                .bind(CHECKOUT)
                .execute(db.pool())
                .await
                .unwrap();
            let list = Arc::new(Listing::default());
            let follow_ups = FollowUps::new(db.clone());
            let projects = tempfile::tempdir().unwrap();
            // A runner that believes the list at once, with its files in a folder of the test's own.
            let native = projects.path().join("native");
            let places = Places { native_dir: native.clone(), exe: PathBuf::from("/Applications/bot-hq"), data_dir: None, socket: native.join("hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO };
            let runner = Arc::new(Runner::new(db.clone(), list.clone(), Checkouts::with_env(std::iter::empty()), follow_ups.clone(), places).with_waits(waits));
            let watcher = Arc::new(Watcher::new(db.clone(), list.clone(), runner.clone(), follow_ups.clone(), projects.path().join("records")).with_pace(pace));
            let world = Self { db, list, follow_ups, runner, projects, watcher };
            world.a_run(1, Some(SESSIONS[0])).await;
            world
        }

        /// A watcher that begins now, over the same database, list and
        /// records: the app was started again.
        fn begun_again(&self, pace: Pace) -> Watcher {
            Watcher::new(self.db.clone(), self.list.clone(), self.runner.clone(), self.follow_ups.clone(), self.projects.path().join("records")).with_pace(pace)
        }

        fn record_of(&self, session: &str) -> PathBuf {
            self.projects.path().join("records").join("-x-native-pilot-checkout").join(format!("{session}.jsonl"))
        }

        /// Add rows to a session's record.
        fn writes(&self, session: &str, rows: &[String]) {
            let path = self.record_of(session);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            for row in rows {
                writeln!(file, "{row}").unwrap();
            }
        }

        /// A message for run 1 that has left by `route`. Returns its tag.
        async fn gone_out(&self, route: Route) -> String {
            let tag = self.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
            assert_eq!(self.follow_ups.claim(1, route).await.unwrap().unwrap().follow_up.tag, tag);
            tag
        }

        async fn state_of(&self, tag: &str) -> String {
            sqlx::query_scalar("SELECT state FROM follow_ups WHERE tag = ?").bind(tag).fetch_one(self.db.pool()).await.unwrap()
        }

        /// A wake of run 1 that carried `tag`, as the runner writes one down.
        async fn a_wake(&self, tag: &str, state: &str) -> i64 {
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'resume', 'user', ?, ?, 'then')")
                .bind(json!({"tag": tag, "offer": 1}).to_string())
                .bind(state)
                .execute(self.db.pool())
                .await
                .unwrap()
                .last_insert_rowid()
        }

        /// Task `number` of the project, with a run of the same number.
        async fn a_run(&self, number: i64, session: Option<&str>) {
            self.a_run_in("pilot", number, session).await;
        }

        /// Another project, with a checkout of its own.
        async fn a_project(&self, project: &str, checkout: &str) {
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES (?1, '/x/user/' || ?1, ?2, 'git@example.invalid:other.git', 'then')")
                .bind(project)
                .bind(checkout)
                .execute(self.db.pool())
                .await
                .unwrap();
        }

        /// Task `number` (its id too) of `project`, with a run of the same number.
        async fn a_run_in(&self, project: &str, number: i64, session: Option<&str>) {
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (?1, ?2, ?1, 'tasks/' || ?1 || '.md', 't', 'running', 'then', 'then')")
                .bind(number)
                .bind(project)
                .execute(self.db.pool())
                .await
                .unwrap();
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id) VALUES (?1, ?1, 'bhq-pilot-t' || ?1 || '-r1-a1b2', ?2, ?3)")
                .bind(number)
                .bind(session)
                .bind(session.map(|session| &session[..8]))
                .execute(self.db.pool())
                .await
                .unwrap();
        }

        async fn run(&self, sql: &str) {
            sqlx::query(sql).execute(self.db.pool()).await.unwrap();
        }

        /// One column of a run, as text.
        async fn of_run(&self, run: i64, column: &str) -> Option<String> {
            sqlx::query_scalar(&format!("SELECT {column} FROM runs WHERE id = ?")).bind(run).fetch_one(self.db.pool()).await.unwrap()
        }

        async fn tick(&self) -> Vec<Change> {
            self.watcher.tick().await.unwrap()
        }
    }

    fn sight(run: i64, word: &'static str) -> Change {
        Change::Run { project: "pilot".into(), task: run, run, what: What::Sight(word) }
    }

    fn said(run: i64) -> Change {
        Change::Run { project: "pilot".into(), task: run, run, what: What::Said }
    }

    /// What run 1 has of what its session runs on: the model, the effort, and the reply's time.
    async fn runs_on(w: &World) -> (Option<String>, Option<String>, Option<String>) {
        (w.of_run(1, "model_seen").await, w.of_run(1, "effort_seen").await, w.of_run(1, "model_seen_at").await)
    }

    fn on(model: &str, effort: Option<&str>, at: &str) -> (Option<String>, Option<String>, Option<String>) {
        (Some(model.to_string()), effort.map(str::to_string), Some(at.to_string()))
    }

    fn message(run: i64, tag: &str, state: &'static str) -> Change {
        Change::Run { project: "pilot".into(), task: run, run, what: What::Message { tag: tag.into(), state } }
    }

    fn of(run: i64, what: What) -> Change {
        Change::Run { project: "pilot".into(), task: run, run, what }
    }

    /// The name `World::a_run` gives run `run`'s session.
    fn name_of(run: i64) -> String {
        format!("bhq-pilot-t{run}-r1-a1b2")
    }

    /// `row`, listed under `name`.
    fn named(mut row: Value, name: &str) -> Value {
        row["name"] = json!(name);
        row
    }

    /// The words a message enters a session with, at a turn's end and with a wake alike.
    fn reason(tag: &str) -> String {
        block_reason(&FollowUp { tag: tag.into(), from: Sender::User, text: TEXT.into() })
    }

    /// The hook's question at the end of a turn of run 1's own session.
    fn turn_end() -> TurnEnd {
        TurnEnd { v: PROTOCOL, run: 1, session_id: SESSIONS[0].into(), stop_hook_active: false, transcript_path: None, last_message: Default::default(), in_flight: None, scheduled: None, prompt: None }
    }

    const FIRST_PROMPT: &str = "Create the file one.txt.";

    /// A session's row as the list shows it while it has a process.
    fn alive(session: &str, status: &str, cwd: &str) -> Value {
        let state = if status == "busy" { "working" } else { "done" };
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "pid": 4242, "cwd": cwd, "status": status, "state": state, "startedAt": 1})
    }

    fn working(session: &str) -> Value {
        alive(session, "busy", CHECKOUT)
    }

    fn waiting(session: &str, what: &str) -> Value {
        let mut row = alive(session, "waiting", CHECKOUT);
        row["state"] = json!("blocked");
        row["waitingFor"] = json!(what);
        row
    }

    /// A session's row once it has no process, as it was recorded.
    fn stopped(session: &str) -> Value {
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "cwd": CHECKOUT, "state": "done", "startedAt": 1})
    }

    #[tokio::test]
    async fn a_change_of_what_the_list_shows_is_written_and_said_once() {
        let w = World::new().await;
        let mut heard = w.watcher.changes();
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        // The session runs: written down, and said.
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "working"));
        assert!(w.of_run(1, "last_seen_at").await.is_some());
        // The same list again: read once more, nothing new, nothing said.
        assert_eq!(w.tick().await, []);
        assert!(heard.try_recv().is_err());
        assert_eq!(w.list.reads(), 2, "a look reads the list once, for all runs");
        // Its turn has ended; then it has no process; then it is not listed.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("no_process"));
        w.list.shows(vec![]);
        assert_eq!(w.tick().await, [sight(1, "gone")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("gone"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "idle"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "no_process"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "gone"));
        assert!(heard.try_recv().is_err());
    }

    #[tokio::test]
    async fn every_run_that_has_not_ended_is_seen_in_the_one_look() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        // A run with no session yet, and one that has ended: neither is looked for.
        w.a_run(3, None).await;
        w.a_run(4, Some("9fd2128a-c57b-4bb8-8c7c-fa10421260d2")).await;
        w.run("UPDATE runs SET ended_at = 'then' WHERE id = 4").await;
        w.list.shows(vec![working(SESSIONS[0]), stopped(SESSIONS[1]), working("9fd2128a-c57b-4bb8-8c7c-fa10421260d2")]);
        assert_eq!(w.tick().await, [sight(1, "working"), sight(2, "no_process")]);
        assert_eq!(w.list.reads(), 1);
        assert_eq!(w.of_run(3, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(4, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(4, "last_seen_at").await, None);
    }

    #[tokio::test]
    async fn a_run_that_ends_while_the_list_is_read_keeps_what_was_last_seen_of_it() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET ended_at = 'now' WHERE id = 1"));
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(1, "last_seen_at").await, None);
    }

    #[tokio::test]
    async fn with_no_run_to_watch_the_list_is_not_read() {
        let w = World::new().await;
        w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z'").await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads(), 0);
    }

    /// What a run keeps of its session apart from what the list shows now:
    /// when it was last seen alive, and how.
    async fn last_alive(w: &World, run: i64) -> (Option<String>, Option<String>) {
        (w.of_run(run, "last_alive_sight").await, w.of_run(run, "last_alive_at").await)
    }

    #[tokio::test]
    async fn a_list_that_cannot_be_read_makes_what_is_seen_now_not_known_and_is_said_once() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        w.run("UPDATE runs SET last_seen_at = 'when it was read', last_alive_at = 'when it was read' WHERE id = 1").await;

        w.list.cannot_be_read();
        assert_eq!(w.tick().await, [Change::List { readable: false }, sight(1, "unknown")]);
        assert_eq!(w.tick().await, [], "said once, not at every look");
        // What is seen now is not known, and why; when it was last seen, and seen alive, stands apart.
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(1, "unknown_because").await.as_deref(), Some("registry_unreadable: Claude Code's list of sessions could not be read"));
        assert_eq!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"));
        assert_eq!(last_alive(&w, 1).await, (Some("working".into()), Some("when it was read".into())));

        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [Change::List { readable: true }, sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "unknown_because").await, None, "a reason outlived what it was the reason for");
        assert_ne!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"));
        assert_eq!(last_alive(&w, 1).await, (Some("working".into()), Some("when it was read".into())), "no process is not a sighting of one");

        // A watcher whose first look cannot read the list says so; one whose first look can says nothing of it.
        let fresh = w.begun_again(AT_ONCE);
        assert_eq!(fresh.tick().await.unwrap(), []);
        w.list.cannot_be_read();
        let fresh = w.begun_again(AT_ONCE);
        assert_eq!(fresh.tick().await.unwrap(), [Change::List { readable: false }, sight(1, "unknown")]);
    }

    #[tokio::test]
    async fn what_the_list_does_not_say_of_a_session_is_written_down_as_not_known_with_why() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.list.shows(vec![working(SESSIONS[0]), stopped(SESSIONS[1])]);
        assert_eq!(w.tick().await, [sight(1, "working"), sight(2, "no_process")]);
        w.run("UPDATE runs SET last_seen_at = 'when it was read'").await;
        let first_alive = last_alive(&w, 1).await;
        assert_eq!(first_alive.0.as_deref(), Some("working"));
        assert_eq!(last_alive(&w, 2).await, (None, None), "a session never seen alive has no last sighting alive");
        // The first session's entry cannot be read as a row; the second's can.
        w.list.shows(vec![json!({"sessionId": SESSIONS[0], "pid": "not a number"}), alive(SESSIONS[1], "busy", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "unknown"), sight(2, "working")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(1, "unknown_because").await.as_deref(), Some("row_in_doubt: an entry of Claude Code's list for this session could not be read as a row"));
        assert_eq!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"), "not known is no sighting");
        assert_eq!(last_alive(&w, 1).await, first_alive);
        assert_ne!(w.of_run(2, "last_seen_at").await.as_deref(), Some("when it was read"));
        assert_eq!(last_alive(&w, 2).await.0.as_deref(), Some("working"));
        // An entry that names no session could be about any: "no process" and "gone" are not said beside it,
        // and why is said anew.
        w.list.shows(vec![json!({"kind": "background", "state": "done"}), stopped(SESSIONS[1])]);
        assert_eq!(w.tick().await, [sight(1, "unknown"), sight(2, "unknown")]);
        assert_eq!(
            w.of_run(1, "unknown_because").await.as_deref(),
            Some("row_in_doubt: Claude Code's list has no row for this session, but it has an entry that names no session, which could be this session's")
        );
        assert_eq!(
            w.of_run(2, "unknown_because").await.as_deref(),
            Some("row_in_doubt: Claude Code's list shows this session's row as stopped, but it also has an entry that names no session, which could say otherwise")
        );
        assert_eq!(last_alive(&w, 2).await.0.as_deref(), Some("working"));
        assert_eq!(w.tick().await, [], "the same reason is not said twice");
    }

    /// The row Claude Code 2.1.330 leaves for a session whose worker sat idle
    /// at its prompt and was retired: still listed, `blocked`, with no process
    /// id and no status.
    fn retired(session: &str) -> Value {
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "cwd": CHECKOUT, "state": "blocked", "startedAt": 1})
    }

    const RETIRED_WHY: &str = "session_retired: Claude Code's list shows this session's row as `blocked` with no process id and no status: the row its service leaves of a session it retired after about an hour at a prompt. \
                               That row does not say the session has no process, so nothing is woken from it; `claude stop` settles it either way, and keeps the conversation and the worktree";

    /// A row that says neither "alive" nor "stopped", and is not what a
    /// retirement leaves: no process id, and a state nobody recorded.
    fn unsaid(session: &str) -> Value {
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "cwd": CHECKOUT, "state": "suspended", "startedAt": 1})
    }

    /// The reproducer of 2026-11-23: a session last seen idle whose worker
    /// Claude Code retired. What the list shows of it now is written down as
    /// not known, with what is missing; that it was last seen idle, and
    /// when, is kept apart and is not what it is doing now.
    #[tokio::test]
    async fn a_retired_workers_row_is_not_known_and_its_last_idle_sighting_is_history() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        let seen_idle = w.of_run(1, "last_seen_at").await;
        assert!(seen_idle.is_some());
        assert_eq!(last_alive(&w, 1).await, (Some("idle".into()), seen_idle.clone()), "seen alive now is the last sighting alive");

        w.list.shows(vec![retired(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "unknown")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"), "the idle of an earlier look stood in for now");
        assert_eq!(w.of_run(1, "unknown_because").await.as_deref(), Some(RETIRED_WHY));
        assert_eq!(w.of_run(1, "waiting_for").await, None);
        assert_eq!(w.of_run(1, "last_seen_at").await, seen_idle, "when the list last said something certain of it");
        assert_eq!(last_alive(&w, 1).await, (Some("idle".into()), seen_idle.clone()));
        // Looked at again and again: nothing new, nothing said, nothing kept moves.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        assert_eq!(last_alive(&w, 1).await, (Some("idle".into()), seen_idle));
        assert!(w.list.woken().is_empty());
    }

    /// The unknown-only branch, and the recovery from it. A message for a
    /// session the list does not say anything certain of is kept, never
    /// sent on a guess, and the reason it waits names what is missing;
    /// Deliver now is refused on that evidence and stops nothing. When the
    /// list shows the session stopped as recorded, the look that sees it
    /// has the runner wake it with that same message, claimed once.
    #[tokio::test]
    async fn a_message_for_a_session_not_known_waits_and_goes_once_the_list_shows_it_stopped() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.tick().await;
        w.list.shows(vec![unsaid(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "unknown")]);

        // The message is kept, and why it waits names what is missing.
        let (tag, report) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        assert_eq!((report.state, report.code), (State::Nothing, "row_unclear"), "{report:?}");
        assert!(report.text.contains("its state is `suspended`") && report.text.contains("cannot be told"), "{}", report.text);
        let because = w.of_run(1, "waits_because").await.unwrap();
        assert!(because.starts_with("row_unclear: Claude Code's list shows this session's row with no process id"), "{because}");
        // However often it is looked at, nothing is sent, claimed or written down as begun.
        for _ in 0..3 {
            w.tick().await;
        }
        assert_eq!(w.state_of(&tag).await, "queued");
        assert!(w.list.woken().is_empty(), "a session that cannot be told was woken");
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(ops, 0);
        // Deliver now is refused on this evidence, and stops nothing.
        let refused = w.runner.deliver_now(1, crate::native::runner::Actor::User).await.unwrap();
        assert_eq!((refused.state, refused.code), (State::Failed, "row_unclear"), "{refused:?}");
        assert!(refused.text.contains("Nothing was stopped"), "{}", refused.text);
        assert_eq!(w.state_of(&tag).await, "queued");
        assert!(w.list.woken().is_empty());

        // Fresh evidence: the list shows the session stopped as recorded. The look that sees it has the
        // runner wake it, with the message that waited, which is claimed once for that wake.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let changes = w.tick().await;
        assert!(changes.contains(&sight(1, "no_process")) && changes.contains(&of(1, What::Wake("woke"))), "{changes:?}");
        assert_eq!(w.of_run(1, "unknown_because").await, None);
        assert_eq!(w.list.woken(), [(SESSIONS[0].to_string(), reason(&tag))]);
        let (state, route, offers): (String, Option<String>, i64) =
            sqlx::query_as("SELECT state, claim_route, offers FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), route.as_deref(), offers), ("claimed", Some("resume"), 1));
        // The woken session works; nothing is woken twice, and it is seen alive anew.
        assert_eq!(w.tick().await, [sight(1, "working")]);
        w.tick().await;
        assert_eq!(w.list.woken().len(), 1, "the message was sent twice");
        assert_eq!(last_alive(&w, 1).await.0.as_deref(), Some("working"));
        assert_eq!(w.of_run(1, "waits_because").await, None);
    }

    /// Recovery the other way: the list shows the session alive again. Fresh
    /// evidence takes the place of what was not known, and the message waits
    /// for that session's turn end, as it does for any session that is alive
    /// (what a turn end then does with it is the hook's, tested there).
    #[tokio::test]
    async fn a_session_not_known_that_is_seen_alive_again_has_its_message_wait_for_its_turn_end() {
        let w = World::new().await;
        w.list.shows(vec![unsaid(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "unknown")]);
        assert_eq!(last_alive(&w, 1).await, (None, None));
        let (tag, _) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();

        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let changes = w.tick().await;
        assert!(changes.contains(&sight(1, "idle")) && changes.contains(&of(1, What::Waits)), "{changes:?}");
        assert_eq!(w.of_run(1, "unknown_because").await, None);
        assert_eq!(last_alive(&w, 1).await.0.as_deref(), Some("idle"));
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("waits_for_the_turn_end: "));
        assert_eq!(w.state_of(&tag).await, "queued");
        assert!(w.list.woken().is_empty(), "a session that is alive was woken");
    }

    /// What puts in doubt the session a command taking the run's short id
    /// alone would reach is written down beside what is seen, at each look,
    /// from the list as it is then, and said as a change of the run; a
    /// session seen alive stays seen alive beside it. A message whose wait
    /// it shapes is asked about again when it comes or goes, whatever else
    /// stays as it was. Beside a list that cannot be read, none is kept.
    #[tokio::test]
    async fn a_short_id_in_doubt_is_written_beside_what_is_seen_and_asked_about_again_when_it_goes() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        assert_eq!(w.of_run(1, "identity_doubt").await, None);
        let (tag, _) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("the message goes at its next turn end, or with Deliver now"));

        // Another session's row with the same short id. Why the message waits is said anew, in other
        // words under the same word, and that is said too: the window reads it again.
        let twin = "2db186c2-0000-4000-8000-000000000000";
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT), alive(twin, "busy", "/x/elsewhere")]);
        assert_eq!(w.tick().await, [sight(1, "idle"), of(1, What::Waits)]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("idle"), "a session seen alive is seen alive beside a doubt of its short id");
        assert_eq!(w.of_run(1, "identity_doubt").await.as_deref(), Some("short_id_in_doubt: another session's row in Claude Code's list has the same short id `2db186c2`"));
        let waits = w.of_run(1, "waits_because").await.unwrap();
        assert!(waits.ends_with("Deliver now stops the session by its short id, and is refused while that is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`"), "{waits}");
        assert_eq!(w.tick().await, [], "the same doubt is said twice");
        // Another doubt under the same word, as the list is now: an entry that names no session. The
        // message is asked about again, and its words name the doubt there is now.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT), json!({})]);
        assert_eq!(w.tick().await, [sight(1, "idle"), of(1, What::Waits)]);
        assert_eq!(
            w.of_run(1, "identity_doubt").await.as_deref(),
            Some("short_id_in_doubt: Claude Code's list has an entry that names no session, which could carry this session's short id")
        );
        let waits = w.of_run(1, "waits_because").await.unwrap();
        assert!(waits.ends_with("is refused while that is in doubt: Claude Code's list has an entry that names no session, which could carry this session's short id"), "{waits}");
        // The doubt goes: written down as gone, and the message is asked about again, with Deliver now there again.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle"), of(1, What::Waits)]);
        assert_eq!(w.of_run(1, "identity_doubt").await, None);
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("the message goes at its next turn end, or with Deliver now"), "the message was not asked about again");
        assert_eq!(w.state_of(&tag).await, "queued");

        // With no process, under a short id the run did not record; then a list that cannot be read.
        w.run("UPDATE runs SET short_id = 'aaaaaaaa' WHERE id = 1").await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("no_process"));
        assert_eq!(w.of_run(1, "identity_doubt").await.as_deref(), Some("short_id_in_doubt: its row's short id `2db186c2` is not the one the run recorded"));
        w.list.cannot_be_read();
        w.tick().await;
        assert_eq!((w.of_run(1, "sight").await.as_deref(), w.of_run(1, "identity_doubt").await), (Some("unknown"), None));
        // Its own row that does not say, under that short id: the doubt is kept beside the reason.
        w.list.shows(vec![retired(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "unknown_because").await.as_deref(), Some(RETIRED_WHY));
        assert_eq!(w.of_run(1, "identity_doubt").await.as_deref(), Some("short_id_in_doubt: its row's short id `2db186c2` is not the one the run recorded"));
    }

    /// The pump decides on a list it reads itself, which can show other than
    /// the look that asked it: a doubt of the short id that only the pump's
    /// read saw, or one that only the look saw. Neither is left standing in
    /// why the message waits: words that refuse Deliver now for a doubt the
    /// look does not see, and words that offer it beside one the look sees,
    /// are asked about again in time.
    #[tokio::test]
    async fn a_doubt_seen_by_the_pump_alone_or_by_the_look_alone_is_asked_about_again_in_time() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        let twin = "2db186c2-0000-4000-8000-000000000000";
        let plain = vec![alive(SESSIONS[0], "idle", CHECKOUT)];
        let doubted = vec![alive(SESSIONS[0], "idle", CHECKOUT), alive(twin, "busy", "/x/elsewhere")];
        w.list.shows(plain.clone());
        w.tick().await;
        let (tag, _) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        const DELIVER_NOW: &str = "the message goes at its next turn end, or with Deliver now";
        const REFUSED: &str = "is refused while that is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`";
        let waits = |w: &World| {
            let db = w.db.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT waits_because FROM runs WHERE id = 1").fetch_one(db.pool()).await.unwrap() }
        };

        // Only the pump's read sees the twin: the look that asks it, and the next, see none.
        let read = w.list.reads();
        w.list.shows_from(vec![(read + 2, doubted.clone()), (read + 3, plain.clone())]);
        w.tick().await;
        assert_eq!(w.list.reads(), read + 2, "a look and its pump read the list once each");
        assert!(waits(&w).await.ends_with(REFUSED), "{}", waits(&w).await);
        assert_eq!(w.of_run(1, "identity_doubt").await, None, "the look saw no doubt");
        // The next look sees what the one before saw; the wait the doubt shaped is asked about again all the same.
        w.tick().await;
        assert!(waits(&w).await.ends_with(DELIVER_NOW), "a wait shaped by a doubt nobody sees any more was left standing: {}", waits(&w).await);

        // Only the look sees the twin: the pump it asks reads none; the looks after see it again.
        let read = w.list.reads();
        w.list.shows_from(vec![(read + 1, doubted.clone()), (read + 2, plain.clone()), (read + 3, doubted.clone())]);
        w.tick().await;
        assert!(w.of_run(1, "identity_doubt").await.is_some(), "the look saw the doubt");
        assert!(waits(&w).await.ends_with(DELIVER_NOW), "{}", waits(&w).await);
        // While the look sees a doubt, the pump is asked again in time, and its words come to say so.
        w.tick().await;
        assert!(waits(&w).await.ends_with(REFUSED), "Deliver now was left offered in words while the look saw a doubt: {}", waits(&w).await);
        assert_eq!(w.state_of(&tag).await, "queued");
    }

    /// An answer the pump gives before it reads the list (a hold, an open
    /// view, something not settled) says nothing a doubt of the short id
    /// changes: a look that sees the doubt does not ask it again in time, and
    /// a sleeping session's doubt does not quicken the looks.
    #[tokio::test]
    async fn an_answer_given_before_the_list_is_read_is_not_asked_again_for_a_doubt() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        // Asleep beside another session's entry that cannot be read: no process, its short id in doubt.
        w.list.shows(vec![stopped(SESSIONS[0]), json!({"sessionId": "aaaaaaaa-0000-4000-8000-000000000000", "pid": "not a number"})]);
        w.run("UPDATE tasks SET hold = 1 WHERE id = 1").await;
        w.tick().await;
        assert!(w.of_run(1, "identity_doubt").await.is_some_and(|doubt| doubt.starts_with("short_id_in_doubt: ")));
        // On hold, a message waits: the pump says so before it reads the list.
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("held: "));
        let looked = w.watcher.look().await.unwrap();
        assert!(looked.to_do.is_empty(), "an answer given before the list was read was asked again for a doubt");
        assert!(!looked.busy, "a sleeping session's doubt quickened the looks");
    }

    /// Why a message waits is written by whoever pumped last: this watcher,
    /// or a message's own sending, whose pump read the list itself. Words
    /// that refuse Deliver now for a doubt no look sees are asked about again
    /// in time, whoever wrote them.
    #[tokio::test]
    async fn words_a_sending_pump_wrote_for_a_doubt_no_look_sees_are_asked_about_again() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        let twin = "2db186c2-0000-4000-8000-000000000000";
        let plain = vec![alive(SESSIONS[0], "idle", CHECKOUT)];
        let doubted = vec![alive(SESSIONS[0], "idle", CHECKOUT), alive(twin, "busy", "/x/elsewhere")];
        w.list.shows(plain.clone());
        w.tick().await;
        w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"));
        // A second message: its own pump alone reads the twin.
        let read = w.list.reads();
        w.list.shows_from(vec![(read + 1, doubted), (read + 2, plain)]);
        w.runner.follow_up(1, "And the second thing.", crate::native::runner::Actor::User).await.unwrap();
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("short_id_in_doubt: "));
        // The looks see no doubt; the words are asked about again, and come to offer Deliver now.
        w.tick().await;
        assert_eq!(w.of_run(1, "identity_doubt").await, None);
        assert!(
            w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"),
            "words refusing Deliver now for a doubt no look sees were left standing: {:?}",
            w.of_run(1, "waits_because").await
        );
    }

    /// Why a message waits that another pump wrote, from a read the looks do
    /// not share (a message's own sending, whose read failed), is asked about
    /// again in time, once: the watcher's own answer then stands, and is not
    /// asked again while nothing changes.
    #[tokio::test]
    async fn words_another_pump_wrote_are_asked_about_again_once() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        let plain = vec![alive(SESSIONS[0], "idle", CHECKOUT)];
        w.list.shows(plain.clone());
        w.tick().await;
        w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"));
        // A second message: its own pump's read of the list fails.
        let read = w.list.reads();
        w.list.reads_from(vec![(read + 1, None), (read + 2, Some(plain))]);
        w.runner.follow_up(1, "And the second thing.", crate::native::runner::Actor::User).await.unwrap();
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("registry_unreadable: "));
        // The looks read the list: the words are asked about again, and come to say what they see.
        w.tick().await;
        assert!(
            w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"),
            "words another pump wrote from a read no look shares were left standing: {:?}",
            w.of_run(1, "waits_because").await
        );
        // Once: the watcher's own answer stands while nothing changes.
        assert!(w.watcher.look().await.unwrap().to_do.is_empty(), "the watcher's own answer was asked again");
    }

    /// The pump's own read can see another doubt than the looks around it,
    /// or miss the session's row: why the message waits then names what the
    /// looks do not see, and is asked about again in time until it does not.
    #[tokio::test]
    async fn words_naming_another_doubt_or_the_session_gone_are_asked_about_again() {
        let twin = "2db186c2-0000-4000-8000-000000000000";
        let nameless = vec![alive(SESSIONS[0], "idle", CHECKOUT), json!({})];
        let twinned = vec![alive(SESSIONS[0], "idle", CHECKOUT), alive(twin, "busy", "/x/elsewhere")];
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        w.list.shows(nameless.clone());
        w.tick().await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        // The look sees the nameless entry; the pump it asks reads the twin; the looks after see the nameless entry again.
        let read = w.list.reads();
        w.list.shows_from(vec![(read + 2, twinned), (read + 3, nameless)]);
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().contains("the same short id"), "{:?}", w.of_run(1, "waits_because").await);
        w.tick().await;
        let waits = w.of_run(1, "waits_because").await.unwrap();
        assert!(waits.contains("an entry that names no session"), "words naming a doubt no look sees were left standing: {waits}");

        // The pump's read misses the session's row; the looks around it see the session idle.
        let plain = vec![alive(SESSIONS[0], "idle", CHECKOUT)];
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        w.list.shows(plain.clone());
        w.tick().await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        let read = w.list.reads();
        w.list.shows_from(vec![(read + 2, vec![]), (read + 3, plain)]);
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("session_gone: "));
        w.tick().await;
        assert!(
            w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"),
            "words saying the session is gone were left beside looks that list it: {:?}",
            w.of_run(1, "waits_because").await
        );
    }

    /// Words that offer Deliver now beside a look that cannot tell whether the
    /// session runs are at odds with it: Deliver now is refused there. A
    /// pump whose own read of the list worked, between looks whose reads
    /// fail, does not leave them standing.
    #[tokio::test]
    async fn words_offering_deliver_now_beside_a_look_that_cannot_tell_are_asked_about_again() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        let plain = vec![alive(SESSIONS[0], "idle", CHECKOUT)];
        w.list.shows(plain.clone());
        w.tick().await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        w.tick().await;
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"));
        // From now on the looks cannot read the list; the pump the first of them asks reads it once more.
        let read = w.list.reads();
        w.list.reads_from(vec![(read + 1, None), (read + 2, Some(plain)), (read + 3, None)]);
        w.tick().await;
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        assert!(w.of_run(1, "waits_because").await.unwrap().ends_with("or with Deliver now"), "{:?}", w.of_run(1, "waits_because").await);
        w.tick().await;
        assert!(
            w.of_run(1, "waits_because").await.unwrap().starts_with("registry_unreadable: "),
            "words offering Deliver now were left beside a look that refuses it: {:?}",
            w.of_run(1, "waits_because").await
        );
    }

    /// A pump whose answer could not be written down leaves what was stored
    /// before: that is not taken for another's words, and nothing is asked
    /// again for it while nothing changes.
    #[tokio::test]
    async fn an_answer_that_could_not_be_written_down_is_not_asked_again_and_again() {
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.tick().await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        w.run("CREATE TRIGGER no_word_now BEFORE UPDATE OF waits_because ON runs BEGIN SELECT RAISE(ABORT, 'not now'); END").await;
        w.tick().await;
        assert_eq!(w.of_run(1, "waits_because").await, None, "the stand-in's refusal to write let the write through");
        assert!(w.watcher.look().await.unwrap().to_do.is_empty(), "an answer that could not be written down was asked again with nothing changed");
    }

    /// While the stored words and the looks agree about the short id, a
    /// doubt that stands asks nothing again in time: not for a session at
    /// work, whose words say nothing of Deliver now, and not for an idle one
    /// whose words already name the doubt. The doubt's going changes how
    /// things stand, and that asks again.
    #[tokio::test]
    async fn a_doubt_that_stands_asks_nothing_again_where_the_words_agree() {
        let twin = "2db186c2-0000-4000-8000-000000000000";
        for status in ["busy", "idle"] {
            let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
            w.list.shows(vec![alive(SESSIONS[0], status, CHECKOUT), alive(twin, "busy", "/x/elsewhere")]);
            w.tick().await;
            w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
            w.tick().await;
            let said = w.of_run(1, "waits_because").await.unwrap();
            let looked = w.watcher.look().await.unwrap();
            assert!(looked.to_do.is_empty(), "{status}: asked again while the words already agree with the look: {said}");
            drop(looked);
            // The doubt goes: asked again at once.
            w.list.shows(vec![alive(SESSIONS[0], status, CHECKOUT)]);
            assert!(!w.watcher.look().await.unwrap().to_do.is_empty(), "{status}: the doubt's going asked nothing");
        }
    }

    /// Open the terminal of task 1's session through the runner, as a view
    /// does: `Ok` with whether it wakes the session and the short id its
    /// client was to attach to, or the runner's refusal.
    async fn open_terminal(w: &World) -> Result<(bool, String), crate::native::runner::Report> {
        let short = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let noted = short.clone();
        let opened = w
            .runner
            .open_view(
                1,
                None,
                |_| async { None::<&'static str> },
                move |_, short, _, _| async move {
                    *noted.lock().unwrap() = short;
                    Ok("a terminal")
                },
                |_, terminal| terminal,
            )
            .await
            .unwrap();
        let short = short.lock().unwrap().clone();
        opened.map(|viewed| (viewed.wakes, short))
    }

    /// The terminal-access acceptance, with the recovery: while the session
    /// is not known its terminal is refused and nothing is written down; once
    /// the list shows it stopped, the look wakes the run's own session with
    /// the message that waited, once; and its terminal then opens on that
    /// same session, attaching to it as it runs, with no second wake.
    #[tokio::test]
    async fn after_the_recovery_the_terminal_opens_on_the_runs_own_session_and_nothing_is_woken_twice() {
        let w = World::new().await;
        // A terminal's client is started in the project's checkout, which has to be there.
        let checkout = w.projects.path().join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        sqlx::query("UPDATE projects_native SET checkout_path = ? WHERE project = 'pilot'").bind(checkout.to_string_lossy().as_ref()).execute(w.db.pool()).await.unwrap();
        w.list.shows(vec![unsaid(SESSIONS[0])]);
        w.tick().await;
        let (tag, _) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        let refused = open_terminal(&w).await.expect_err("a terminal was opened on a row that does not say");
        assert_eq!((refused.state, refused.code), (State::Nothing, "row_unclear"));
        let ops = || async { sqlx::query_scalar::<_, String>("SELECT kind || ' ' || state FROM ops ORDER BY id").fetch_all(w.db.pool()).await.unwrap() };
        let attached: i64 = sqlx::query_scalar("SELECT attached FROM runs WHERE id = 1").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((ops().await, attached), (Vec::<String>::new(), 0), "something of an opening was written down for a refused one");

        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.list.woken(), [(SESSIONS[0].to_string(), reason(&tag))], "the run's own session was not woken with the message that waited");
        assert_eq!(w.tick().await, [sight(1, "working")]);
        // Its terminal now attaches to the session as it runs: nothing wakes it a second time.
        assert_eq!(open_terminal(&w).await.expect("refused"), (false, SESSIONS[0][..8].to_string()));
        w.tick().await;
        assert_eq!(w.list.woken().len(), 1, "the session was woken twice");
        assert_eq!(ops().await, ["resume succeeded", "attach running"]);
    }

    /// The recovery keeps to what keeps any wake back: a hold, and an open
    /// view. Neither is passed by fresh evidence; once it is gone, the
    /// message goes, once.
    #[tokio::test]
    async fn recovery_from_not_known_keeps_to_a_hold_and_to_an_open_view() {
        let w = World::new().await;
        w.list.shows(vec![unsaid(SESSIONS[0])]);
        w.tick().await;
        let (tag, _) = w.runner.follow_up(1, TEXT, crate::native::runner::Actor::User).await.unwrap();
        w.runner.hold(1, true, crate::native::runner::Actor::User).await.unwrap();
        w.follow_ups.set_attached(1, true).await.unwrap();

        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.tick().await;
        w.tick().await;
        assert!(w.list.woken().is_empty() && w.state_of(&tag).await == "queued", "a held task's session was woken");
        w.runner.hold(1, false, crate::native::runner::Actor::User).await.unwrap();
        w.tick().await;
        assert!(w.list.woken().is_empty() && w.state_of(&tag).await == "queued", "a session open in a view was woken");
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("open_in_a_view: "));
        w.follow_ups.set_attached(1, false).await.unwrap();
        w.tick().await;
        assert_eq!(w.list.woken(), [(SESSIONS[0].to_string(), reason(&tag))]);
        w.tick().await;
        assert_eq!(w.list.woken().len(), 1);
    }

    #[tokio::test]
    async fn what_a_session_waits_for_and_where_it_works_are_kept_with_its_sight() {
        let w = World::new().await;
        w.list.shows(vec![waiting(SESSIONS[0], "input needed")]);
        assert_eq!(w.tick().await, [sight(1, "waiting")]);
        assert_eq!(w.of_run(1, "waiting_for").await.as_deref(), Some("input needed"));
        // In the checkout itself it has no place of its own.
        assert_eq!(w.of_run(1, "worktree_path").await, None);
        // It waits for something else: a change, though the word for its state is the same.
        w.list.shows(vec![waiting(SESSIONS[0], "permission prompt")]);
        assert_eq!(w.tick().await, [sight(1, "waiting")]);
        assert_eq!(w.of_run(1, "waiting_for").await.as_deref(), Some("permission prompt"));
        // It works again, in a worktree of its own.
        let own = format!("{CHECKOUT}/.claude/worktrees/bg-one");
        w.list.shows(vec![alive(SESSIONS[0], "busy", &own)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "waiting_for").await, None);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(own.as_str()));
        // Moving alone is a change too.
        let other = format!("{CHECKOUT}/.claude/worktrees/bg-two");
        w.list.shows(vec![alive(SESSIONS[0], "busy", &other)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(other.as_str()));
        // A row that does not say where keeps the place last seen.
        let mut nowhere = stopped(SESSIONS[0]);
        nowhere.as_object_mut().unwrap().remove("cwd");
        w.list.shows(vec![nowhere]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(other.as_str()));
        // A row with no process does not say where either: Claude Code's list names the checkout for a
        // stopped session whose worktree is still there (seen on 2.1.328). Nothing has changed.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(other.as_str()));
        // Back in the checkout itself, with a process there.
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "worktree_path").await, None);
    }

    #[tokio::test]
    async fn a_place_is_the_checkout_whatever_way_its_path_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(checkout.join("sub")).unwrap();
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET checkout_path = ?").bind(checkout.to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        // The same folder, written another way.
        let roundabout = checkout.join("sub").join("..");
        w.list.shows(vec![alive(SESSIONS[0], "busy", roundabout.to_str().unwrap())]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "worktree_path").await, None);
    }

    /// A look writes down that a run's worktree is its own once the list
    /// shows the run's session exactly there: in the folder its own name
    /// gives under the project's checkout, however that path is written.
    /// Another worktree, the checkout, and a folder reached through a link
    /// are not that. Once written it stays, wherever the session is seen
    /// later.
    #[tokio::test]
    async fn a_look_writes_down_a_runs_own_worktree_once_its_session_is_seen_there() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout");
        let worktrees = checkout.join(".claude/worktrees");
        let (own, other, elsewhere) = (worktrees.join("bhq-pilot-t1-r1-a1b2"), worktrees.join("bg-one"), dir.path().join("elsewhere"));
        for folder in [&own, &other, &elsewhere, &checkout.join("sub")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET checkout_path = ?").bind(checkout.to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        let seen_in = |cwd: &Path| alive(SESSIONS[0], "busy", cwd.to_str().unwrap());

        // In the checkout itself, and in a worktree of another name: not its own.
        w.list.shows(vec![seen_in(&checkout)]);
        w.tick().await;
        w.list.shows(vec![seen_in(&other)]);
        w.tick().await;
        assert_eq!(w.of_run(1, "own_worktree").await, None);
        // In the folder its own name gives, written a roundabout way.
        w.list.shows(vec![seen_in(&checkout.join("sub/../.claude/worktrees/bhq-pilot-t1-r1-a1b2"))]);
        w.tick().await;
        assert_eq!(w.of_run(1, "own_worktree").await.as_deref(), own.to_str(), "what is written is the path as the project's checkout and the run's name give it");
        // A look that writes down nothing but that says a change all the same: what there is to
        // read of the run has changed (its report can be reached now), though the list shows
        // the session as it did.
        w.run("UPDATE runs SET own_worktree = NULL WHERE id = 1").await;
        assert_eq!(w.tick().await, [sight(1, "working")], "the run's own worktree was written down, and nobody was told");
        assert_eq!(w.of_run(1, "own_worktree").await.as_deref(), own.to_str());
        assert_eq!(w.tick().await, [], "nothing changed, and a change was said");
        // Seen elsewhere later: it stays.
        w.list.shows(vec![seen_in(&other)]);
        w.tick().await;
        assert_eq!(w.of_run(1, "own_worktree").await.as_deref(), own.to_str());
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), other.to_str(), "where the session was last seen is kept apart from which worktree is the run's own");

        // A second run, whose own folder is a link to somewhere else: neither the link nor where it leads is the run's own.
        w.a_run(2, Some(SESSIONS[1])).await;
        let linked = worktrees.join("bhq-pilot-t2-r1-a1b2");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        for cwd in [&linked, &elsewhere] {
            w.list.shows(vec![alive(SESSIONS[1], "busy", cwd.to_str().unwrap())]);
            w.tick().await;
            assert_eq!(w.of_run(2, "own_worktree").await, None, "{}", cwd.display());
        }
        // And a project whose checkout is not known has no place to compare with.
        w.run("UPDATE runs SET own_worktree = NULL WHERE id = 1").await;
        w.run("DELETE FROM projects_native").await;
        w.list.shows(vec![seen_in(&own), alive(SESSIONS[1], "busy", elsewhere.to_str().unwrap())]);
        w.tick().await;
        assert_eq!((w.of_run(1, "own_worktree").await, w.of_run(1, "ended_at").await), (None, None), "the run was looked at, and nothing was written for it");
    }

    #[tokio::test]
    async fn a_session_seen_alive_takes_off_only_the_mark_the_look_read() {
        // The mark of a session set going a moment ago: the list has caught up once it shows the session alive.
        let w = World::new().await;
        w.run("UPDATE runs SET set_going_at = '2026-11-11T03:00:00.000Z' WHERE id = 1").await;
        // With no process shown, the mark stays: the list may be behind.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await.as_deref(), Some("2026-11-11T03:00:00.000Z"));
        w.list.shows(vec![working(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await, None);

        // The session is woken again while the list is being read: the mark of
        // that wake is newer than the look, and what the look shows is not about it.
        w.run("UPDATE runs SET set_going_at = '2026-11-11T03:00:00.000Z' WHERE id = 1").await;
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET set_going_at = '2026-11-11T03:00:07.000Z' WHERE id = 1"));
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await.as_deref(), Some("2026-11-11T03:00:07.000Z"));
        // A mark that cannot be read as a time is a mark all the same.
        w.run("UPDATE runs SET set_going_at = 'not a time' WHERE id = 1").await;
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await, None);
    }

    #[tokio::test]
    async fn what_a_session_last_said_and_what_it_asks_are_kept_from_its_own_record() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), said_row(SESSIONS[0], EARLIER, "one.txt is written.")]);
        assert_eq!(w.tick().await, [sight(1, "working"), said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("one.txt is written."));
        assert_eq!(w.of_run(1, "asking").await, None);
        assert_eq!(w.tick().await, [], "said once");
        // It asks something.
        w.writes(SESSIONS[0], &[ask_row(SESSIONS[0], EARLIER, "toolu_1", "Which name?", &["one", "two"])]);
        assert_eq!(w.tick().await, [said(1)]);
        let asking: Value = serde_json::from_str(&w.of_run(1, "asking").await.unwrap()).unwrap();
        assert_eq!(asking, json!({"at": EARLIER, "asked": [{"question": "Which name?", "options": ["one", "two"]}]}));
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("one.txt is written."));
        assert_eq!(w.tick().await, []);
        // It is answered, and goes on.
        w.writes(SESSIONS[0], &[result_row(SESSIONS[0], EARLIER, "toolu_1", "two"), said_row(SESSIONS[0], EARLIER, "two it is.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "asking").await, None);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("two it is."));
        // Rows of another session in the same file (a copy carries the original's) are not this session's words.
        w.writes(SESSIONS[0], &[said_row(SESSIONS[1], EARLIER, "I am somebody else.")]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("two it is."));
        // A run that ended while its record was read keeps what it had.
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Said after the run ended.")]);
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET ended_at = 'now' WHERE id = 1"));
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("two it is."));
    }

    /// What the watcher writes down of a session's words is safe to show:
    /// a credential that lies across the place where a long text is cut is
    /// in the row neither whole nor in part. (The text is made safe whole,
    /// before it is cut: `transcript::kept`.)
    #[tokio::test]
    async fn what_is_written_down_of_a_sessions_words_holds_no_part_of_a_credential() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let (head, tail) = token.split_at(20);
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        // The last thing said: the credential begins twenty bytes before the cut at 8,192.
        let long = format!("{}{token} and so on", "x".repeat(8 * 1024 - 20));
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), said_row(SESSIONS[0], EARLIER, &long)]);
        assert_eq!(w.tick().await, [sight(1, "working"), said(1)]);
        let last_line = w.of_run(1, "last_line").await.expect("what it last said");
        assert!(!last_line.contains(head) && !last_line.contains(tail), "a part of a credential is in the run's last line");
        // A question and an option: each with the credential twenty bytes before the cut at 2,048.
        let question = format!("{}{token}?", "q".repeat(2 * 1024 - 20));
        let option = format!("{}{token}", "o".repeat(2 * 1024 - 20));
        w.writes(SESSIONS[0], &[ask_row(SESSIONS[0], EARLIER, "toolu_1", &question, &[&option, "plain"])]);
        assert_eq!(w.tick().await, [said(1)]);
        let asking = w.of_run(1, "asking").await.expect("what it asks");
        assert!(!asking.contains(head) && !asking.contains(tail), "a part of a credential is in what the run is written down as asking");
        assert!(asking.contains("plain"));
    }

    /// Another file under the session's name, in another project's folder, newer than any written here.
    fn a_newer_file_elsewhere(w: &World, session: &str, rows: &[String]) {
        let elsewhere = w.projects.path().join("records").join("-somewhere-else");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let path = elsewhere.join(format!("{session}.jsonl"));
        std::fs::write(&path, rows.iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() + HOUR).unwrap();
    }

    #[tokio::test]
    async fn saved_model_watcher_reads_each_account_once_and_ignores_foreign_names() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.run("UPDATE runs SET account_dir = '/accounts/second'").await;
        let mut foreign = stopped(SESSIONS[0]);
        foreign["name"] = json!(name_of(2));
        w.list.shows(vec![foreign]);
        w.list.accounts.lock().unwrap().insert("/accounts/second".into(), vec![working(SESSIONS[0]), stopped(SESSIONS[1])]);
        w.tick().await;
        assert_eq!(w.list.reads(), 2);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(w.of_run(2, "sight").await.as_deref(), Some("no_process"));
        let copies: i64 = sqlx::query_scalar("SELECT count(*) FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(copies, 0);
    }

    #[tokio::test]
    async fn saved_model_record_uses_the_runs_folder_and_hook_hint() {
        let w = World::new().await;
        let session = SESSIONS[0];
        w.list.shows(vec![working(session)]);
        w.writes(session, &[said_row(session, EARLIER, "Default account")]);
        let folder = w.projects.path().join("second");
        let records = folder.join("projects");
        let write = |place: &str, words: &str| {
            let dir = records.join(place);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{session}.jsonl"));
            std::fs::write(&path, format!("{}\n", said_row(session, EARLIER, words))).unwrap();
            path
        };
        w.list.accounts.lock().unwrap().insert(folder.display().to_string(), vec![working(session)]);
        let hint = write("-first", "Hook record");
        write("-second", "Other record");
        sqlx::query("UPDATE runs SET account_dir = ?, transcript_path = ? WHERE id = 1")
            .bind(folder.to_str()).bind(hint.to_str()).execute(w.db.pool()).await.unwrap();
        w.tick().await;
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Hook record"));
    }

    #[tokio::test]
    async fn a_record_is_read_where_the_hook_last_said_it_is() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        // Two files carry the session's name; a search would take the newer.
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "From the file the hook named.")]);
        a_newer_file_elsewhere(&w, SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "From a newer file.")]);
        sqlx::query("UPDATE runs SET transcript_path = ? WHERE id = 1").bind(w.record_of(SESSIONS[0]).to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "working"), said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("From the file the hook named."));
    }

    #[tokio::test]
    async fn nothing_is_taken_from_a_record_that_is_not_read_to_its_end() {
        // One look reads a bounded part: here, one row. What a session said
        // last in the part read so far is not what it said last.
        let w = World::pacing(Pace { look_bytes: 10, ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "first"), said_row(SESSIONS[0], EARLIER, "second"), said_row(SESSIONS[0], EARLIER, "third")]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "last_line").await, None);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "last_line").await, None);
        // Nor what it runs on: that is the newest reply's of the whole record.
        assert_eq!(runs_on(&w).await, (None, None, None));
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("third"));
        assert_eq!(runs_on(&w).await, on("claude-haiku-5-5", None, EARLIER));

        // A session without a process is read on, part by part, to its record's end.
        let w = World::pacing(Pace { look_bytes: 10, ..AT_ONCE }).await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "first"), said_row(SESSIONS[0], EARLIER, "second"), said_row(SESSIONS[0], EARLIER, "third")]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("third"));
    }

    #[tokio::test]
    async fn a_message_whose_receipt_is_in_the_sessions_own_record_is_accepted() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        // Sent at a turn's end: its receipt is the row Claude Code writes for the hook's reason.
        let tag = w.gone_out(Route::TurnEnd).await;
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), feedback_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [sight(1, "working"), message(1, &tag, "accepted")]);
        assert_eq!(w.state_of(&tag).await, "accepted");
        assert_eq!(w.tick().await, []);

        // Sent with a wake whose own answer was never had: the prompt's row
        // is the receipt, and the wake is settled with it.
        let tag = w.gone_out(Route::Resume).await;
        let wake = w.a_wake(&tag, "unknown").await;
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [message(1, &tag, "accepted")]);
        let settled: String = sqlx::query_scalar("SELECT state FROM ops WHERE id = ?").bind(wake).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(settled, "succeeded");

        // A record is a file: it is read, and its message accepted, with a list that cannot be read.
        w.list.cannot_be_read();
        let tag = w.gone_out(Route::TurnEnd).await;
        w.writes(SESSIONS[0], &[feedback_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [Change::List { readable: false }, sight(1, "unknown"), message(1, &tag, "accepted")]);
    }

    #[tokio::test]
    async fn words_without_the_receipts_shape_or_from_before_the_message_left_accept_nothing() {
        let w = World::pacing(Pace { doubt: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        let tag = w.gone_out(Route::TurnEnd).await;
        w.writes(
            SESSIONS[0],
            &[
                // The hook's row, from before the message left: a copy carries the original's earlier rows.
                feedback_row(SESSIONS[0], EARLIER, &reason(&tag)),
                // The right row, in another session's name.
                feedback_row(SESSIONS[1], LATER, &reason(&tag)),
                // The words as a prompt: the receipt of the other route.
                prompt_row(SESSIONS[0], LATER, &reason(&tag)),
            ],
        );
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&tag).await, "claimed");
    }

    #[tokio::test]
    async fn a_message_is_not_called_uncertain_while_its_turn_may_still_carry_it() {
        // No wait at all: only what was seen decides.
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        // A turn of the session ended long before the message left.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), turn_end_row(SESSIONS[0], EARLIER)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::TurnEnd).await;
        // The session works on: its turn may carry the message, whatever its record shows so far.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
        // Its turn is over. The record is read anew from its start; that
        // reading comes to its end at the next look, and does not show the message.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
        assert_eq!(w.state_of(&tag).await, "uncertain");
        assert_eq!(w.tick().await, []);
    }

    #[tokio::test]
    async fn each_sign_that_a_turn_is_over_counts_when_it_is_seen_after_the_message_left() {
        for sign in ["no process", "not listed", "the hook's report", "the record's own turn end"] {
            let w = World::new().await;
            w.list.shows(vec![working(SESSIONS[0])]);
            w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
            assert_eq!(w.tick().await, [sight(1, "working")]);
            let tag = w.gone_out(Route::TurnEnd).await;
            assert_eq!(w.tick().await, [], "{sign}");
            match sign {
                "no process" => w.list.shows(vec![stopped(SESSIONS[0])]),
                "not listed" => w.list.shows(vec![]),
                // The hook asks again: a later turn has ended. Nothing waits, so nothing is taken.
                "the hook's report" => assert_eq!(w.follow_ups.turn_end(&turn_end()).await.unwrap(), None),
                _ => w.writes(SESSIONS[0], &[turn_end_row(SESSIONS[0], LATER)]),
            }
            // Seen at this look, and the record begun anew; its silence is believed at the next.
            assert!(!w.tick().await.contains(&message(1, &tag, "uncertain")), "{sign}");
            assert_eq!(w.tick().await, [message(1, &tag, "uncertain")], "{sign}");
        }
    }

    #[tokio::test]
    async fn what_the_look_that_first_finds_a_message_gone_sees_is_not_about_its_turn() {
        // The hook reports a turn's end and THEN takes the message: the
        // report, and an idle session seen around it, are of the turn before.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        // As the hook's server does it.
        assert_eq!(w.follow_ups.turn_end(&turn_end()).await.unwrap().unwrap().follow_up.tag, tag);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&tag).await, "claimed");
        // The session goes on with the message; its record shows it a moment later.
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        w.writes(SESSIONS[0], &[feedback_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [message(1, &tag, "accepted")]);
    }

    /// Finding 31597043: the hook reports a turn's end and takes a message
    /// while a look is under way. That look is the first to find the message
    /// gone; the report, which it had no chance to hear, is still of the turn
    /// before, and must not be heard by the next look as the end of the turn
    /// the message set going.
    #[tokio::test]
    async fn a_turn_end_reported_while_a_look_is_under_way_is_not_the_end_of_the_turn_it_set_going() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        // The next look is held at its read of the list.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.list_gate.lock().unwrap() = Some(gate.clone());
        let looking = tokio::spawn({
            let watcher = w.watcher.clone();
            async move { watcher.tick().await.unwrap() }
        });
        let held = tokio::time::timeout(Duration::from_secs(20), async {
            while w.list.reads() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(held.is_ok(), "the look never came to the list");
        // Meanwhile, as the hook's server does it: the turn's end is told, then the message is taken.
        assert_eq!(w.follow_ups.turn_end(&turn_end()).await.unwrap().unwrap().follow_up.tag, tag);
        *w.list.list_gate.lock().unwrap() = None;
        gate.add_permits(100);
        let found = tokio::time::timeout(Duration::from_secs(20), looking).await.expect("the look never ended").unwrap();
        assert!(!found.iter().any(|change| matches!(change, Change::Run { what: What::Message { .. }, .. })), "{found:?}");
        // The session works on with the message. No turn has ended since, and its record does not show it yet.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
    }

    #[tokio::test]
    async fn a_message_waits_out_the_doubt_before_it_is_called_uncertain() {
        let patient = Pace { doubt: HOUR, ..AT_ONCE };
        let w = World::pacing(patient).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::TurnEnd).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
        // One that was left open before a watcher began waits as long.
        let again = w.begun_again(patient);
        for _ in 0..3 {
            assert_eq!(again.tick().await.unwrap(), []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
    }

    #[tokio::test]
    async fn a_message_left_open_before_the_watcher_began_needs_no_turns_end() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        // The app went away with two messages gone out, and is back. The
        // session is at work; nobody saw whether a turn ended meanwhile.
        let lost = w.gone_out(Route::TurnEnd).await;
        let arrived = w.gone_out(Route::Resume).await;
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], LATER, &reason(&arrived))]);
        // The one in the record is accepted from it. For the other the record
        // is read once more, and then it is the user's to decide.
        assert_eq!(w.tick().await, [sight(1, "working"), message(1, &arrived, "accepted")]);
        assert_eq!(w.state_of(&lost).await, "claimed");
        assert_eq!(w.tick().await, [message(1, &lost, "uncertain")]);
    }

    #[tokio::test]
    async fn a_record_that_cannot_be_read_for_the_whole_wait_makes_its_message_uncertain() {
        // No record at all, and a session at work: no turn's end is seen.
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::Resume).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);

        // Not before the wait is over.
        let w = World::pacing(Pace { doubt: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::Resume).await;
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");

        // A session that sleeps, with a message out for it: its record is
        // looked for at every look all the same, not "in time".
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        let tag = w.gone_out(Route::Resume).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);

        // And a record that was missing for a moment and is read again starts no such wait.
        let w = World::pacing(Pace { doubt: Duration::from_millis(150), ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::Resume).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [], "missing: the wait begins");
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [], "read: the wait is off");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&tag).await, "claimed");
    }

    #[tokio::test]
    async fn a_wake_that_is_under_way_settles_its_own_message_first() {
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        let tag = w.gone_out(Route::Resume).await;
        let wake = w.a_wake(&tag, "running").await;
        // The list shows no process, look after look. The wake's command has
        // not answered yet, and may still send its message back.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
        // It has answered, and what became of it is not known.
        sqlx::query("UPDATE ops SET state = 'unknown' WHERE id = ?").bind(wake).execute(w.db.pool()).await.unwrap();
        assert_eq!(w.tick().await, [], "the record is read anew first");
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
    }

    #[tokio::test]
    async fn a_receipt_the_reading_passed_over_is_found_when_the_record_is_read_anew() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        let tag = w.gone_out(Route::Resume).await;
        // The record: a first row, then the wake's prompt with one character
        // of its mark spoiled, then more than the stretch a look checks again.
        let receipt = prompt_row(SESSIONS[0], LATER, &reason(&tag));
        let spoiled = receipt.replacen("[follow-up ", "(follow-up ", 1);
        assert_eq!((spoiled.len(), spoiled == receipt), (receipt.len(), false));
        let filler: Vec<String> = (0..400).map(|n| said_row(SESSIONS[0], EARLIER, &format!("{n} {}", "x".repeat(1000)))).collect();
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), spoiled]);
        w.writes(SESSIONS[0], &filler);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        // The character is put right in place: the same file, as long as it
        // was, its beginning and its end unchanged.
        let path = w.record_of(SESSIONS[0]);
        let at = std::fs::read_to_string(&path).unwrap().find("(follow-up ").unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(at as u64)).unwrap();
        file.write_all(b"[").unwrap();
        drop(file);
        // A newer file under the session's name appears elsewhere. The whole
        // read is of the record that was being read, not of whatever a
        // search finds now.
        a_newer_file_elsewhere(&w, SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        // The reading goes on from where it stood, and finds nothing new: the
        // record is begun anew. The reading of the whole record finds the row.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&tag).await, "claimed");
        assert_eq!(w.tick().await, [message(1, &tag, "accepted")]);
    }

    /// Finding 6f614c0b: a reading that was made before a message's wait was
    /// over is not what the message's absence is believed from, however
    /// early the message was found gone. The record is read anew once the
    /// absence has become believable.
    #[tokio::test]
    async fn a_message_left_open_before_the_watcher_began_is_not_believed_absent_from_a_reading_made_before_its_wait() {
        let w = World::pacing(Pace { doubt: Duration::from_millis(150), ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        // The app went away with a message out. The session's record holds the
        // wake's prompt with one character of its mark spoiled, and after it
        // more than the stretch a look checks again.
        let tag = w.gone_out(Route::Resume).await;
        let receipt = prompt_row(SESSIONS[0], LATER, &reason(&tag));
        let spoiled = receipt.replacen("[follow-up ", "(follow-up ", 1);
        assert_eq!((spoiled.len(), spoiled == receipt), (receipt.len(), false));
        let filler: Vec<String> = (0..400).map(|n| said_row(SESSIONS[0], EARLIER, &format!("{n} {}", "x".repeat(1000)))).collect();
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), spoiled]);
        w.writes(SESSIONS[0], &filler);
        // The watcher's first look reads the record to its end. The message's wait has only begun.
        assert_eq!(w.tick().await, [sight(1, "working"), said(1)]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        // During the wait the character is put right in place: the same file,
        // as long as it was, its beginning and its end unchanged.
        let path = w.record_of(SESSIONS[0]);
        let at = std::fs::read_to_string(&path).unwrap().find("(follow-up ").unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(at as u64)).unwrap();
        file.write_all(b"[").unwrap();
        drop(file);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The wait is over. The record is read anew, and the row is found.
        let mut said_since = Vec::new();
        for _ in 0..3 {
            said_since.extend(w.tick().await);
        }
        assert_eq!(said_since, [message(1, &tag, "accepted")]);
        assert_eq!(w.state_of(&tag).await, "accepted");
    }

    /// Finding 6f614c0b, the other half: the reading that confirms a
    /// message's absence is one reading, from the record's start to its end,
    /// with no look missed. If the record cannot be read at a look meanwhile,
    /// what was read before that look confirms nothing: once the record can
    /// be read again and the absence is believable again, it is read anew.
    #[tokio::test]
    async fn a_confirming_reading_that_missed_a_look_is_begun_again() {
        // One row at a look; a wait that is short, and not nothing.
        let w = World::pacing(Pace { doubt: Duration::from_millis(150), look_bytes: 10, ..AT_ONCE }).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let rows: Vec<String> = (0..4).map(|n| said_row(SESSIONS[0], EARLIER, &format!("row {n}"))).collect();
        w.writes(SESSIONS[0], &rows);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [said(1)]);
        let tag = w.gone_out(Route::Resume).await;
        // Found gone; then its turn is seen over, and its wait begins.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Its absence is believable: the record is begun anew, and its first row read.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        // For one look the record is not there.
        let path = w.record_of(SESSIONS[0]);
        let aside = w.projects.path().join("set-aside");
        std::fs::rename(&path, &aside).unwrap();
        assert_eq!(w.tick().await, []);
        std::fs::rename(&aside, &path).unwrap();
        // It is read on to its end: three more rows. That is not a confirmation.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.state_of(&tag).await, "claimed");
        // The record is read anew once more, row by row, and then its silence is believed.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
        }
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
    }

    /// Finding 6f614c0b, for two messages of one session: the record has one
    /// reading, and a reading begun anew for one message confirms nothing
    /// for another whose wait was not over when it began.
    #[tokio::test]
    async fn a_reading_begun_for_one_message_confirms_nothing_for_another_whose_wait_was_not_over() {
        let wait = Duration::from_millis(600);
        let w = World::pacing(Pace { doubt: wait, ..AT_ONCE }).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        // The first message was out before the watcher began: its wait begins with the first look.
        let first = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.follow_ups.claim(1, Route::TurnEnd).await.unwrap().unwrap().follow_up.tag, first);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        // The second leaves later; it is found gone, and then its turn is seen over: its wait begins there.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.follow_ups.claim(1, Route::Resume).await.unwrap().unwrap().follow_up.tag, second);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        // The first one's wait is over, the second one's is not. The record is read anew for the first.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [message(1, &first, "uncertain")]);
        assert_eq!(w.state_of(&second).await, "claimed");
        // The second one's wait is over. The reading that was made for the first began before that: the record is read anew again.
        tokio::time::sleep(wait).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&second).await, "claimed");
        assert_eq!(w.tick().await, [message(1, &second, "uncertain")]);
    }

    /// Advisory a5aa61fd: the reading of a whole record, from its start, is
    /// a bounded part at a look like every other reading here. Until it has
    /// come to the record's end, the message is not called anything.
    #[tokio::test]
    async fn the_reading_of_a_whole_record_takes_a_bounded_part_at_a_look() {
        // One row at a look.
        let w = World::pacing(Pace { look_bytes: 10, ..AT_ONCE }).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let rows: Vec<String> = (0..4).map(|n| said_row(SESSIONS[0], EARLIER, &format!("row {n}"))).collect();
        w.writes(SESSIONS[0], &rows);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [said(1)]);
        let tag = w.gone_out(Route::Resume).await;
        // The look that first finds it gone; then the look that finds the turn over and begins the record anew.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        // The record is read from its start, a row at a look. Nothing is concluded before its end.
        for _ in 0..3 {
            assert_eq!(w.tick().await, []);
            assert_eq!(w.state_of(&tag).await, "claimed");
        }
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
    }

    #[tokio::test]
    async fn an_uncertain_message_whose_record_shows_later_is_accepted() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        let tag = w.gone_out(Route::TurnEnd).await;
        assert_eq!(w.tick().await, []);
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
        // Its row is written after all.
        w.writes(SESSIONS[0], &[feedback_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [message(1, &tag, "accepted")]);
        assert_eq!(w.state_of(&tag).await, "accepted");
    }

    #[tokio::test]
    async fn a_message_offered_a_second_time_is_watched_anew() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        let first = w.follow_ups.claim(1, Route::TurnEnd).await.unwrap().unwrap();
        assert_eq!(w.tick().await, []);
        // The hook says it never began to write it: it waits again, and leaves again.
        assert_eq!(w.follow_ups.not_delivered(&tag, first.offer).await.unwrap().as_deref(), Some("queued"));
        assert_eq!(w.follow_ups.claim(1, Route::TurnEnd).await.unwrap().unwrap().offer, 2);
        // The look that first finds the second offer gone makes nothing of the idle session it sees.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.state_of(&tag).await, "claimed");
        // The next one does, and has the record read anew; the one after believes its silence.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
    }

    /// What the session runs on is written down with what it last said: the
    /// model and effort of its newest reply that the API answered, and that
    /// reply's time, all three together, only over an older reading or none,
    /// and never taken away. What it said is written all the same.
    #[tokio::test]
    async fn what_a_session_runs_on_is_kept_from_its_newest_reply() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), reply_row(SESSIONS[0], "2026-12-02T10:00:05.000Z", "claude-haiku-5-5", Some("low"), "First words.")]);
        assert_eq!(w.tick().await, [sight(1, "working"), said(1)]);
        assert_eq!(runs_on(&w).await, on("claude-haiku-5-5", Some("low"), "2026-12-02T10:00:05.000Z"));
        assert_eq!(w.tick().await, [], "written once");
        // A newer reply in the same words, on another model and effort: the reading moves.
        w.writes(SESSIONS[0], &[reply_row(SESSIONS[0], "2026-12-02T10:01:00.000Z", "claude-sonnet-5-5", Some("max"), "First words.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(runs_on(&w).await, on("claude-sonnet-5-5", Some("max"), "2026-12-02T10:01:00.000Z"));
        // A reply placed later with an earlier time: its words are the last said, the reading stands.
        w.writes(SESSIONS[0], &[reply_row(SESSIONS[0], "2026-12-02T10:00:30.000Z", "claude-opus-5-5", Some("high"), "Late row.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Late row."));
        assert_eq!(runs_on(&w).await, on("claude-sonnet-5-5", Some("max"), "2026-12-02T10:01:00.000Z"));
        // The record replaced by one that holds only an older reply, with no effort: read anew from its
        // start, its words are written and the newer reading stands whole.
        std::fs::remove_file(w.record_of(SESSIONS[0])).unwrap();
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT), reply_row(SESSIONS[0], "2026-12-02T09:59:00.000Z", "claude-fable-5-1", None, "An older copy.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("An older copy."));
        assert_eq!(runs_on(&w).await, on("claude-sonnet-5-5", Some("max"), "2026-12-02T10:01:00.000Z"));
        // A newer reply that names no effort: all three are that reply's.
        w.writes(SESSIONS[0], &[reply_row(SESSIONS[0], "2026-12-02T10:05:00.000Z", "claude-opus-5-5", None, "Newest.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(runs_on(&w).await, on("claude-opus-5-5", None, "2026-12-02T10:05:00.000Z"));
        // A newer reading written while this look was under way (here: while the list was read) is not
        // written over by the older one the look read; the words are written all the same.
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET model_seen = 'claude-later', effort_seen = NULL, model_seen_at = '2099-01-01T00:00:00.000Z' WHERE id = 1"));
        w.writes(SESSIONS[0], &[reply_row(SESSIONS[0], "2026-12-02T10:06:00.000Z", "claude-haiku-5-5", Some("low"), "After it.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("After it."));
        assert_eq!(runs_on(&w).await, on("claude-later", None, "2099-01-01T00:00:00.000Z"));
        // Its run ended: nothing more is written.
        w.run("UPDATE runs SET ended_at = 'now' WHERE id = 1").await;
        w.writes(SESSIONS[0], &[reply_row(SESSIONS[0], "2099-01-02T00:00:00.000Z", "claude-sonnet-5-5", Some("max"), "After the end.")]);
        w.tick().await;
        assert_eq!(runs_on(&w).await, on("claude-later", None, "2099-01-01T00:00:00.000Z"));
    }

    /// Finding 8209e335. Whether a record has something new is told by the
    /// record: by the file's length and time, never by what the list shows
    /// of the session.
    #[tokio::test]
    async fn a_record_is_read_again_when_its_file_has_changed_and_not_otherwise() {
        let w = World::new().await;
        w.run("UPDATE runs SET sight = 'no_process' WHERE id = 1").await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Done while the app was away.")]);
        // Asleep when the watcher began: its record is read once, for what the session did meanwhile.
        let first = w.watcher.look().await.unwrap();
        assert_eq!((first.changes, first.records_read), (vec![said(1)], 1));
        // As it was: not read again, look after look.
        for _ in 0..3 {
            let again = w.watcher.look().await.unwrap();
            assert_eq!((again.changes, again.records_read), (vec![], 0));
        }
        // The session ran and slept again between two looks: the list shows it as before, and its record has grown.
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Done a second time.")]);
        let grown = w.watcher.look().await.unwrap();
        assert_eq!((grown.changes, grown.records_read), (vec![said(1)], 1));
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Done a second time."));
        assert_eq!(w.watcher.look().await.unwrap().records_read, 0);
        // Written to in place, and as long as it was: the file's time says so.
        let path = w.record_of(SESSIONS[0]);
        let text = std::fs::read_to_string(&path).unwrap();
        let at = text.find("second time").unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(at as u64)).unwrap();
        file.write_all(b"SECOND TIME").unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(2)).unwrap();
        drop(file);
        let rewritten = w.watcher.look().await.unwrap();
        assert_eq!((rewritten.changes, rewritten.records_read), (vec![said(1)], 1));
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Done a SECOND TIME."));
        assert_eq!(w.watcher.look().await.unwrap().records_read, 0);
        // Grown, with a time that did not move (a clock too coarse to tell two writes apart): its length says so.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Done a third time.")]);
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(before).unwrap();
        let longer = w.watcher.look().await.unwrap();
        assert_eq!((longer.changes, longer.records_read), (vec![said(1)], 1));
        assert_eq!(w.watcher.look().await.unwrap().records_read, 0);
        // The same for a session that has a process and writes nothing: it is waiting for its user.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let idle = w.watcher.look().await.unwrap();
        assert_eq!((idle.changes, idle.records_read), (vec![sight(1, "idle")], 0));
        // A line that is still being written is not read, and the record is not taken as read to its end.
        let unfinished = said_row(SESSIONS[0], EARLIER, "Still being written.");
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(unfinished.as_bytes()).unwrap();
        for _ in 0..2 {
            let partly = w.watcher.look().await.unwrap();
            assert_eq!((partly.changes, partly.records_read), (vec![], 1));
        }
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"\n").unwrap();
        let whole = w.watcher.look().await.unwrap();
        assert_eq!((whole.changes, whole.records_read), (vec![said(1)], 1));
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Still being written."));
        // The hook names another file as the record: that one is read, though the first has not changed.
        a_newer_file_elsewhere(&w, SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "From where the hook says now.")]);
        let named = w.projects.path().join("records").join("-somewhere-else").join(format!("{}.jsonl", SESSIONS[0]));
        sqlx::query("UPDATE runs SET transcript_path = ? WHERE id = 1").bind(named.to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        let moved = w.watcher.look().await.unwrap();
        assert_eq!((moved.changes, moved.records_read), (vec![said(1)], 1));
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("From where the hook says now."));
        assert_eq!(w.watcher.look().await.unwrap().records_read, 0);
        // A place the hook once named, where no file is any more, names no other record.
        w.run("UPDATE runs SET transcript_path = '/x/gone/2db186c2-7d3d-43d9-9ecd-d75125f27323.jsonl' WHERE id = 1").await;
        assert_eq!(w.watcher.look().await.unwrap().records_read, 0);
    }

    /// Finding 8209e335: a record that was not there is not thereby read.
    #[tokio::test]
    async fn a_sleeping_sessions_record_that_was_missing_is_read_once_it_is_there() {
        // Looked for again at once here (`retry` is nothing).
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.tick().await, []);
        // The record is there now. What the list shows of the session has not changed.
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Done.")]);
        assert_eq!(w.tick().await, [said(1)]);
        assert_eq!(w.of_run(1, "last_line").await.as_deref(), Some("Done."));

        // In time, not at every look: a record that is missing is looked for again after `retry`.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let first = w.watcher.look().await.unwrap();
        assert_eq!((first.changes, first.records_read), (vec![sight(1, "no_process")], 1));
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], EARLIER, "Done.")]);
        let soon = w.watcher.look().await.unwrap();
        assert_eq!((soon.changes, soon.records_read), (vec![], 0));
        // A session that has a process is not made to wait.
        w.list.shows(vec![working(SESSIONS[0])]);
        let awake = w.watcher.look().await.unwrap();
        assert_eq!((awake.changes, awake.records_read), (vec![sight(1, "working"), said(1)], 1));
    }

    /// Finding 8209e335: a message that was called uncertain is still held
    /// against the record of a session that sleeps.
    #[tokio::test]
    async fn an_uncertain_message_of_a_sleeping_session_is_accepted_when_its_record_shows_it() {
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], EARLIER, FIRST_PROMPT)]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        let tag = w.gone_out(Route::Resume).await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, [message(1, &tag, "uncertain")]);
        assert_eq!(w.tick().await, []);
        // Its row is in the record after all. The list shows the session asleep, as before.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [message(1, &tag, "accepted")]);
        assert_eq!(w.state_of(&tag).await, "accepted");
    }

    #[tokio::test]
    async fn a_sleeping_session_with_a_waiting_message_is_woken_with_it() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        // A message comes while the session is at work: it waits for the turn's end, and the run says so.
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [of(1, What::Waits)]);
        assert_eq!(w.of_run(1, "waits_because").await.as_deref(), Some("waits_for_the_turn_end: the session is alive; the message goes at its next turn end"));
        assert_eq!(w.tick().await, [], "said once");
        assert_eq!(w.list.woken(), []);
        // The session goes to sleep with the message still waiting: it is woken with it.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Wake("woke"))]);
        assert_eq!(w.list.woken(), [(SESSIONS[0].to_string(), reason(&tag))]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        assert_eq!(w.of_run(1, "waits_because").await, None);
        // The list shows it at work again; nothing is sent a second time.
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.list.woken().len(), 1);
    }

    #[tokio::test]
    async fn a_wake_that_is_held_back_says_why_and_is_tried_again_when_something_changed() {
        // Two tasks, in a project that lets one session run.
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.run("UPDATE projects_native SET max_running = 1").await;
        w.list.shows(vec![stopped(SESSIONS[0]), working(SESSIONS[1])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), sight(2, "working"), of(1, What::Waits)]);
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("at_capacity: "), "{:?}", w.of_run(1, "waits_because").await);
        assert_eq!(w.list.reads(), 2, "the look's read of the list, and the try's own");
        // Nothing changed: the look reads the list, and the wake is not tried again.
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads(), 3);
        assert_eq!(w.list.woken(), []);
        // The other session stops: tried again at once, and made.
        w.list.shows(vec![stopped(SESSIONS[0]), stopped(SESSIONS[1])]);
        assert_eq!(w.tick().await, [sight(2, "no_process"), of(1, What::Wake("woke"))]);

        // A hold, and its end: the run's own state is what changed.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.run("UPDATE tasks SET hold = 1").await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Waits)]);
        assert_eq!(w.of_run(1, "waits_because").await.as_deref(), Some("held: the task is on hold"));
        assert_eq!(w.tick().await, []);
        w.run("UPDATE tasks SET hold = 0").await;
        assert_eq!(w.tick().await, [of(1, What::Wake("woke"))]);

        // A view of the session, and its closing.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.follow_ups.set_attached(1, true).await.unwrap();
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Waits)]);
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("open_in_a_view: "), "{:?}", w.of_run(1, "waits_because").await);
        assert_eq!(w.tick().await, []);
        w.follow_ups.set_attached(1, false).await.unwrap();
        assert_eq!(w.tick().await, [of(1, What::Wake("woke"))]);
    }

    #[tokio::test]
    async fn a_message_behind_a_wake_that_is_not_settled_goes_once_that_wakes_message_is_accepted() {
        let w = World::pacing(Pace { doubt: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        // A wake carried the first message, and what became of it is not known. A second message waits.
        let first = w.gone_out(Route::Resume).await;
        w.a_wake(&first, "unknown").await;
        let second = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [of(1, What::Waits)]);
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("wake_unsettled: "), "{:?}", w.of_run(1, "waits_because").await);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.woken(), []);
        // The session's record shows the first message: its wake arrived, and is settled by that. The second goes.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], LATER, &reason(&first))]);
        assert_eq!(w.tick().await, [message(1, &first, "accepted"), of(1, What::Wake("woke"))]);
        assert_eq!(w.list.woken(), [(SESSIONS[0].to_string(), reason(&second))]);
    }

    #[tokio::test]
    async fn what_other_runs_hold_back_is_tried_again_in_time_and_what_only_the_run_changes_is_not() {
        // The runner is asked again at once here (`retry` is nothing).
        let impatient = Pace { retry: Duration::ZERO, ..AT_ONCE };
        // A list that the runner cannot believe yet (a mark of a moment ago, in a world whose runner waits for the list).
        let w = World::pacing(impatient).await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.run("UPDATE projects_native SET max_running = 1").await;
        w.list.shows(vec![stopped(SESSIONS[0]), working(SESSIONS[1])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), sight(2, "working"), of(1, What::Waits)]);
        // Held back by what another run does: asked again at every look, each with its own read of the list.
        let before = w.list.reads();
        assert_eq!(w.tick().await, []);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads() - before, 4);

        // Held back by the task's own hold: only its end is a reason to ask again.
        let w = World::pacing(impatient).await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.run("UPDATE tasks SET hold = 1").await;
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Waits)]);
        // A try that finds the task on hold does not read the list, so the look's own to-do says
        // whether it would be asked again. (Words another writes are asked about once: see
        // `words_another_pump_wrote_are_asked_about_again_once`.)
        assert!(w.watcher.look().await.unwrap().to_do.is_empty(), "asked again with nothing changed");
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "waits_because").await.as_deref(), Some("held: the task is on hold"));
    }

    /// EYES-2, on C12: `waits_for_the_turn_end` is of the kind that only
    /// the run changes, so the runner is asked again only when what a look
    /// compares has changed. A word of rest that comes for a session that
    /// stays idle is such a change, with nothing else different.
    #[tokio::test]
    async fn a_word_of_rest_that_comes_for_a_session_that_stays_idle_is_asked_about() {
        use crate::native::rest::Word;
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "idle"), of(1, What::Waits)]);
        let waits = w.of_run(1, "waits_because").await.unwrap();
        assert!(waits.starts_with("waits_for_the_turn_end: the session is idle, and nothing is known of its rest"), "{waits}");
        assert_eq!(w.tick().await, [], "asked again with nothing changed");
        let tries = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ops WHERE kind = 'deliver_now'").fetch_one(w.db.pool()).await.unwrap() };
        assert_eq!(tries().await, 0);

        // The session's last turn end is heard through: nothing in flight, nothing scheduled. The list shows what it showed.
        let place = w.follow_ups.rests().asking(1);
        assert!(w.follow_ups.rests().publish(place, Word::AtRest));
        // The runner is asked, and tries the delivery at rest. (This stand-in runs no stop: the try is on record as that.)
        assert_eq!(w.tick().await, [of(1, What::Wake("not_run"))]);
        assert_eq!(tries().await, 1);
        let payload: String = sqlx::query_scalar("SELECT payload FROM ops WHERE kind = 'deliver_now'").fetch_one(w.db.pool()).await.unwrap();
        assert!(payload.contains("at_rest"), "{payload}");
        // The word went with the try: looked at again, the message waits as before, and nothing more is tried.
        w.tick().await;
        w.tick().await;
        assert_eq!(tries().await, 1, "a second try was made on a word that was used up");
        assert_eq!(w.list.woken(), [], "a session whose stop was never run was woken");
    }

    /// EYES-2 23273209, by the watcher's own looks. A session that was said
    /// to be at rest and seen idle, and that a look then shows working or
    /// waiting, was given something bot-hq does not know of. Its word is
    /// gone when that is seen. When it is idle again with no turn end heard
    /// in between (that turn was interrupted), nothing is tried for a
    /// message that waits.
    #[tokio::test]
    async fn a_session_that_a_look_shows_at_work_after_its_word_is_not_stopped_when_it_is_idle_again() {
        use crate::native::rest::Word;
        for (row, how) in [(working(SESSIONS[0]), "working"), (waiting(SESSIONS[0], "input needed"), "waiting")] {
            let w = World::new().await;
            w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
            let place = w.follow_ups.rests().asking(1);
            assert!(w.follow_ups.rests().publish(place, Word::AtRest));
            assert_eq!(w.tick().await, [sight(1, "idle")]);
            assert_eq!(w.follow_ups.rests().standing(1).word, Some(Word::AtRest), "{how}: seeing it idle took its word away");

            w.list.shows(vec![row]);
            w.tick().await;
            assert_eq!(w.follow_ups.rests().standing(1).word, None, "{how}: the word outlived the activity a look showed");

            w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
            w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
            w.tick().await;
            w.tick().await;
            let tries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops WHERE kind = 'deliver_now'").fetch_one(w.db.pool()).await.unwrap();
            assert_eq!(tries, 0, "{how}: a try was made on a word from before the session was seen at work");
            let waits = w.of_run(1, "waits_because").await.unwrap();
            assert!(waits.starts_with("waits_for_the_turn_end: the session is idle, and nothing is known of its rest"), "{how}: {waits}");
        }
    }

    #[tokio::test]
    async fn why_a_message_waited_is_taken_off_when_none_waits_any_more() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "working"), of(1, What::Waits)]);
        // The hook takes it at the turn's end, and the session's record shows it. Nobody asked the runner again.
        assert_eq!(w.follow_ups.turn_end(&turn_end()).await.unwrap().unwrap().follow_up.tag, tag);
        w.writes(SESSIONS[0], &[feedback_row(SESSIONS[0], LATER, &reason(&tag))]);
        assert_eq!(w.tick().await, [message(1, &tag, "accepted"), of(1, What::Waits)]);
        assert_eq!(w.of_run(1, "waits_because").await, None);
        assert_eq!(w.tick().await, []);
    }

    #[tokio::test]
    async fn a_start_that_was_not_settled_is_settled_when_a_session_shows_under_its_name() {
        let w = World::new().await;
        // Task 2 was started; the launch's answer was lost, and no session showed.
        w.a_run(2, None).await;
        w.run("UPDATE runs SET launch_settings_path = '/x/runs/2/settings.json' WHERE id = 2").await;
        w.run("UPDATE tasks SET status = 'agreed' WHERE id = 2").await;
        w.run("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (2, 2, 'start', 'user', '{}', 'unknown', 'then')").await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.list.reads(), 1, "nothing under its name: nothing to ask");
        // Its session shows under the run's name: the runner looks again, and takes it.
        w.list.shows(vec![working(SESSIONS[0]), named(working(SESSIONS[1]), &name_of(2))]);
        assert_eq!(w.tick().await, [of(2, What::Start("started"))]);
        assert_eq!(w.of_run(2, "claude_session_id").await.as_deref(), Some(SESSIONS[1]));
        let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = 2").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(status, "running");
        let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(copies, 0, "the run's own session was written down as a stray");
        // From the next look on it is watched like any other.
        assert_eq!(w.tick().await, [sight(2, "working")]);

        // Two sessions under the name: neither is taken, and the runner is not asked at every look.
        let w = World::new().await;
        w.a_run(2, None).await;
        w.run("UPDATE runs SET launch_settings_path = '/x/runs/2/settings.json' WHERE id = 2").await;
        w.run("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (2, 2, 'start', 'user', '{}', 'unknown', 'then')").await;
        w.list.shows(vec![named(working(SESSIONS[0]), "another"), named(working(SESSIONS[1]), &name_of(2)), named(working("9fd2128a-c57b-4bb8-8c7c-fa10421260d2"), &name_of(2))]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(2, "claude_session_id").await, None);
        assert_eq!(w.list.reads(), 2, "the look's read, and the runner's own");
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads(), 3, "asked again with the same sessions under the name");

        // In time it is asked again all the same: an entry may become one that can be used. (Here, at once.)
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        w.a_run(2, None).await;
        w.run("UPDATE runs SET launch_settings_path = '/x/runs/2/settings.json' WHERE id = 2").await;
        w.run("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (2, 2, 'start', 'user', '{}', 'unknown', 'then')").await;
        w.list.shows(vec![working(SESSIONS[0]), named(working(SESSIONS[1]), &name_of(2)), named(working("9fd2128a-c57b-4bb8-8c7c-fa10421260d2"), &name_of(2))]);
        w.tick().await;
        w.tick().await;
        assert_eq!(w.list.reads(), 4);
    }

    #[tokio::test]
    async fn a_session_under_a_runs_name_that_is_not_the_runs_own_is_written_down_and_never_taken() {
        let w = World::new().await;
        // Run 2's start was given up by the user; run 3 has ended with its session known.
        w.a_run(2, None).await;
        w.a_run(3, Some("d71676b4-ebaf-429e-9f61-a718444ff370")).await;
        w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z' WHERE id IN (2, 3)").await;
        let late = named(alive(SESSIONS[1], "busy", "/x/native/pilot/checkout"), &name_of(2));
        // Under run 1's name: its own session, and another. Under run 3's: its own, still listed.
        let copy = named(working("9fd2128a-c57b-4bb8-8c7c-fa10421260d2"), &name_of(1));
        let rows = vec![named(working(SESSIONS[0]), &name_of(1)), copy, late, named(stopped("d71676b4-ebaf-429e-9f61-a718444ff370"), &name_of(3))];
        w.list.shows(rows);
        let stray = |run: i64, session: &str| of(run, What::Stray { session: session.to_string() });
        assert_eq!(w.tick().await, [sight(1, "working"), stray(1, "9fd2128a-c57b-4bb8-8c7c-fa10421260d2"), stray(2, SESSIONS[1])]);
        let written: Vec<(i64, String, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT run_id, claude_session_id, cwd, note FROM copies ORDER BY run_id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!((written[0].0, written[0].1.as_str(), written[0].2.as_deref()), (1, "9fd2128a-c57b-4bb8-8c7c-fa10421260d2", Some(CHECKOUT)));
        assert_eq!((written[1].0, written[1].1.as_str()), (2, SESSIONS[1]));
        assert!(written[1].3.as_deref().unwrap().contains("after the run had ended"), "{:?}", written[1].3);
        assert!(!written[0].3.as_deref().unwrap().contains("after the run had ended"));
        let first_seen: Option<String> = sqlx::query_scalar("SELECT first_seen_at FROM copies WHERE run_id = 2").fetch_one(w.db.pool()).await.unwrap();
        assert!(first_seen.is_some());
        // Never taken as the run's, and nothing was done to it.
        assert_eq!(w.of_run(2, "claude_session_id").await, None);
        assert_eq!(w.of_run(1, "claude_session_id").await.as_deref(), Some(SESSIONS[0]));
        assert_eq!(w.list.woken(), []);
        // Written down and said once.
        assert_eq!(w.tick().await, []);
        let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(copies, 2);
    }

    #[tokio::test]
    async fn the_list_is_read_for_a_while_after_the_last_run_ended() {
        // A worker from a given-up start can appear after the last run in its account ended.
        for folder in [None, Some("/accounts/second")] {
            let w = World::new().await;
            sqlx::query("UPDATE runs SET claude_session_id = NULL, short_id = NULL, ended_at = ?, account_dir = ?")
                .bind(now()).bind(folder).execute(w.db.pool()).await.unwrap();
            let late = named(working(SESSIONS[0]), &name_of(1));
            w.list.shows(vec![]);
            if let Some(folder) = folder {
                w.list.accounts.lock().unwrap().insert(folder.into(), vec![late]);
            } else {
                w.list.shows(vec![late]);
            }
            assert_eq!(w.tick().await, [of(1, What::Stray { session: SESSIONS[0].to_string() })], "{folder:?}");
            assert_eq!(w.of_run(1, "claude_session_id").await, None);
            let per_look = if folder.is_some() { 2 } else { 1 };
            assert_eq!(w.list.reads(), per_look);
            assert_eq!(w.tick().await, [], "the stray is reported once");
            assert_eq!(w.list.reads(), 2 * per_look);

            // After the grace period the idle watcher makes no list call.
            w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z'").await;
            assert_eq!(w.tick().await, []);
            assert_eq!(w.list.reads(), 2 * per_look);
        }
    }

    #[tokio::test]
    async fn a_recently_ended_account_is_observed_without_obscuring_an_active_one() {
        let w = World::new().await;
        w.a_run(2, None).await;
        sqlx::query("UPDATE runs SET account_dir = '/accounts/second', ended_at = ? WHERE id = 2")
            .bind(now()).execute(w.db.pool()).await.unwrap();
        w.list.shows(vec![working(SESSIONS[0])]);
        // The extra account's list is unavailable. The active account is still observable.
        assert_eq!(w.tick().await, [Change::List { readable: false }, sight(1, "working")]);
        assert_eq!(w.watcher.health().list_readable, Some(false));
        assert_eq!(w.list.reads(), 2);
        let late = named(working(SESSIONS[1]), &name_of(2));
        w.list.accounts.lock().unwrap().insert("/accounts/second".into(), vec![late]);
        assert_eq!(w.tick().await, [Change::List { readable: true }, of(2, What::Stray { session: SESSIONS[1].to_string() })]);
        assert_eq!(w.watcher.health().list_readable, Some(true));
        assert_eq!(w.list.reads(), 4);
        w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z' WHERE id = 2").await;
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads(), 5, "only the active account still needs a read");
    }

    /// A folder whose list cannot be read leaves what the other folders' lists show
    /// (`f560e60a`): the default folder's session is seen at work, and a session under its
    /// run's name is found there, while the account's session is not known, for that reason;
    /// that the lists could not all be read is said once. The same the other way round, with
    /// the default folder's list the one that cannot be read.
    #[tokio::test]
    async fn a_folder_whose_list_cannot_be_read_leaves_what_the_others_show() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.run("UPDATE runs SET account_dir = '/accounts/second' WHERE id = 2").await;
        let copy = "9fd2128a-c57b-4bb8-8c7c-fa10421260d2";
        w.list.shows(vec![working(SESSIONS[0]), named(working(copy), &name_of(1))]);
        assert_eq!(
            w.tick().await,
            [Change::List { readable: false }, sight(1, "working"), sight(2, "unknown"), of(1, What::Stray { session: copy.to_string() })]
        );
        assert_eq!(w.of_run(2, "unknown_because").await.as_deref(), Some("registry_unreadable: Claude Code's list of sessions could not be read"));
        assert_eq!(w.watcher.health().list_readable, Some(false));
        assert_eq!(w.tick().await, [], "said once, not at every look");
        w.list.cannot_be_read();
        w.list.accounts.lock().unwrap().insert("/accounts/second".into(), vec![working(SESSIONS[1])]);
        assert_eq!(w.tick().await, [sight(1, "unknown"), sight(2, "working")]);
    }

    /// Looks come soon while a session that can be seen is at work, whatever another folder's
    /// list does, and slow down once the lists could not all be read twice running and no
    /// session that can be seen has anything going on (EYES, plan review of `f560e60a`).
    #[tokio::test]
    async fn looks_come_soon_while_a_session_that_can_be_seen_is_at_work() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.run("UPDATE runs SET account_dir = '/accounts/second' WHERE id = 2").await;
        w.list.shows(vec![working(SESSIONS[0])]);
        for look in 0..3 {
            assert!(w.watcher.look().await.unwrap().busy, "look {look}: a session at work that can be seen was looked at less often");
        }
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert!(!w.watcher.look().await.unwrap().busy, "nothing that can be seen is going on");
        // The only session is under the folder that cannot be read: asked again soon once, and then not.
        let w = World::new().await;
        w.run("UPDATE runs SET account_dir = '/accounts/second'").await;
        w.list.shows(vec![]);
        assert!(w.watcher.look().await.unwrap().busy);
        assert!(!w.watcher.look().await.unwrap().busy);
        // A folder looked at only for a late worker slows nothing that works.
        let w = World::new().await;
        w.a_run(2, None).await;
        sqlx::query("UPDATE runs SET account_dir = '/accounts/second', ended_at = ? WHERE id = 2").bind(now()).execute(w.db.pool()).await.unwrap();
        w.list.shows(vec![working(SESSIONS[0])]);
        for look in 0..3 {
            assert!(w.watcher.look().await.unwrap().busy, "look {look}");
        }
    }

    /// Wait for `wanted` among what the watcher says, passing over the rest.
    async fn hear(heard: &mut broadcast::Receiver<Change>, wanted: Change) {
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if heard.recv().await.expect("the watcher is gone") == wanted {
                    return;
                }
            }
        })
        .await;
        assert!(found.is_ok(), "never said: {wanted:?}");
    }

    #[tokio::test]
    async fn a_watcher_that_runs_looks_again_and_again_until_it_is_stopped() {
        let w = World::new().await;
        let mut heard = w.watcher.changes();
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.watcher.health(), Health::default());
        let watching = w.watcher.clone().run();
        hear(&mut heard, sight(1, "working")).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        hear(&mut heard, sight(1, "idle")).await;
        let health = w.watcher.health();
        assert!(health.looked_at.is_some());
        assert_eq!((health.list_readable, health.trouble), (Some(true), None));

        assert_eq!(watching.stop(Duration::from_secs(20)).await, Ok(()));
        // Stopped: nothing is looked at any more.
        let reads = w.list.reads();
        w.list.shows(vec![stopped(SESSIONS[0])]);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(w.list.reads(), reads);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("idle"));
        // Asked again, a stopped watcher has stopped.
        assert_eq!(watching.stop(Duration::ZERO).await, Ok(()));

    }

    /// Finding 343781dd: letting go of the `Watching` is telling the watcher
    /// to stop. No look begins after it, and a look that was under way sets
    /// nothing to work.
    #[tokio::test]
    async fn a_watcher_whose_watching_is_let_go_begins_nothing_more() {
        // Let go of at once, before the looking has begun: no look at all.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        drop(w.watcher.clone().run());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(w.list.reads(), 0, "a look was made after the watcher was let go");
        assert_eq!(w.list.woken(), []);

        // Let go of while a look is held at its read of the list. The look goes on, and finds a session to wake.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.list_gate.lock().unwrap() = Some(gate.clone());
        let watching = w.watcher.clone().run();
        let held = tokio::time::timeout(Duration::from_secs(20), async {
            while w.list.reads() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(held.is_ok(), "no look was made");
        drop(watching);
        *w.list.list_gate.lock().unwrap() = None;
        gate.add_permits(100);
        // The look ends (what it saw is written down), and nothing is asked of the runner.
        let ended = tokio::time::timeout(Duration::from_secs(20), async {
            while w.of_run(1, "sight").await.as_deref() != Some("no_process") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(ended.is_ok(), "the look that was under way did not end");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.list.woken(), [], "a wake was made after the watcher was let go");
        assert_eq!(w.list.reads(), 1, "the runner was asked, or another look was made");
    }

    #[tokio::test]
    async fn a_look_does_not_wait_for_what_an_earlier_look_set_to_work_and_a_stop_does() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        // A wake that does not answer until the test lets it.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.wake_gate.lock().unwrap() = Some(gate.clone());
        // The other session works in a place of its own: the checkout itself is free for the wake.
        let own = format!("{CHECKOUT}/.claude/worktrees/bg-two");
        w.list.shows(vec![stopped(SESSIONS[0]), alive(SESSIONS[1], "busy", &own)]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        let mut heard = w.watcher.changes();
        let watching = w.watcher.clone().run();
        let asked = tokio::time::timeout(Duration::from_secs(20), async {
            while w.list.woken().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(asked.is_ok(), "the sleeping session was never woken");
        // The looking goes on beside it: what another session does is seen.
        w.list.shows(vec![stopped(SESSIONS[0]), alive(SESSIONS[1], "idle", &own)]);
        hear(&mut heard, sight(2, "idle")).await;
        // A stop waits for the wake, and says so when its wait runs out.
        assert_eq!(watching.stop(Duration::from_millis(100)).await, Err(StillWorking));
        let reads = w.list.reads();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(w.list.reads(), reads, "the looking went on after the stop");
        gate.add_permits(1);
        assert_eq!(watching.stop(Duration::from_secs(20)).await, Ok(()));
        // The wake was made once, and how it ended was said.
        assert_eq!(w.list.woken().len(), 1);
        let mut said = Vec::new();
        while let Ok(change) = heard.try_recv() {
            said.push(change);
        }
        assert!(said.contains(&of(1, What::Wake("woke"))), "{said:?}");
    }

    #[test]
    fn the_doubt_outlasts_the_turn_end_hook() {
        // The hook's own word that it never printed a message sends that
        // message back. It has to come before the watcher calls the message
        // uncertain, and the hook may take this long to say it.
        assert!(Pace::default().doubt > Duration::from_secs(crate::native::hook::HOOK_TIMEOUT_SECS));
    }

    #[tokio::test]
    async fn what_the_runner_is_being_asked_is_not_found_to_do_again_until_it_has_its_answer() {
        let w = World::new().await;
        let asking = w.watcher.due(Kind::Pump, 1, "as things stand", false).expect("never asked: due");
        assert!(w.watcher.under_way(Kind::Pump, 1));
        // The same thing, and things standing otherwise, and something that may change by itself: still being asked.
        assert!(w.watcher.due(Kind::Pump, 1, "as things stand", false).is_none());
        assert!(w.watcher.due(Kind::Pump, 1, "otherwise", false).is_none());
        assert!(w.watcher.due(Kind::Pump, 1, "as things stand", true).is_none());
        // Another run, and another thing to ask for the same run, are their own.
        assert!(w.watcher.due(Kind::Pump, 2, "as things stand", false).is_some());
        assert!(w.watcher.due(Kind::Start, 1, "as things stand", false).is_some());
        // Let go of, with or without an answer: it can be found to do again.
        drop(asking);
        assert!(!w.watcher.under_way(Kind::Pump, 1));
        assert!(w.watcher.due(Kind::Pump, 1, "as things stand", false).is_some());
    }

    #[tokio::test]
    async fn nothing_is_set_to_work_once_the_watcher_is_told_to_stop() {
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        // A look that is held at its read of the list.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.list_gate.lock().unwrap() = Some(gate.clone());
        let watching = w.watcher.clone().run();
        let looking = tokio::time::timeout(Duration::from_secs(20), async {
            while w.list.reads() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(looking.is_ok(), "no look was made");
        // Told to stop while that look is under way, and the stop's wait runs
        // out. Then the look goes on, and finds a session to wake.
        assert_eq!(watching.stop(Duration::from_millis(50)).await, Err(StillWorking));
        *w.list.list_gate.lock().unwrap() = None;
        gate.add_permits(100);
        // Nobody waits for the stop just now: only the word that was given keeps work from being set going.
        let ended = tokio::time::timeout(Duration::from_secs(20), async {
            while w.of_run(1, "sight").await.as_deref() != Some("no_process") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(ended.is_ok(), "the look that was under way did not end");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.list.woken(), [], "a wake was made after the stop was asked for");
        assert_eq!(watching.stop(Duration::from_secs(20)).await, Ok(()));
        assert_eq!(w.list.reads(), 1, "the runner was asked, or another look was made");
    }

    /// #216 (EYES c8b44dcf): a stop a project's Pause owes a run is asked
    /// at a look, and the runner's answer decides whether it stays owed —
    /// here the Pause it was owed for does not stand, so it is forgotten.
    #[tokio::test]
    async fn a_stop_a_pause_owes_is_asked_at_a_look() {
        let w = World::new().await;
        w.runner.owe_pause_for_test(1, 1, "pilot", "a pause that is gone");
        w.list.shows(vec![working(SESSIONS[0])]);
        let looked = w.watcher.look().await.unwrap();
        assert!(looked.to_do.asks.iter().any(|ask| ask.kind == Kind::PauseOwed && ask.run == 1 && ask.task == 1), "{:?}", looked.to_do.asks);
        w.watcher.act(looked.to_do).await;
        assert!(w.runner.owed_pause_runs().is_empty());
    }

    /// Finding 0b008ceb: each thing the runner is asked has its answer kept,
    /// said and its asking ended when THAT answer comes, not when the slowest
    /// of the things asked beside it has answered.
    #[tokio::test]
    async fn an_answer_is_kept_and_said_without_waiting_for_another_runs_answer() {
        // The runner is asked again at once here, so that only an asking that is still under way keeps a run from being asked again.
        let w = World::pacing(Pace { retry: Duration::ZERO, ..AT_ONCE }).await;
        // A run in another project: the two wakes do not wait for each other in the runner.
        let elsewhere = "/x/native/other/checkout";
        w.a_project("other", elsewhere).await;
        w.a_run_in("other", 2, Some(SESSIONS[1])).await;
        let asleep_elsewhere = || {
            let mut row = stopped(SESSIONS[1]);
            row["cwd"] = json!(elsewhere);
            row
        };
        // The first session's wake does not answer until the test lets it.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.wake_gate.lock().unwrap() = Some(gate.clone());
        *w.list.wake_gate_for.lock().unwrap() = Some(SESSIONS[0]);
        w.list.shows(vec![stopped(SESSIONS[0]), asleep_elsewhere()]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        let first = w.follow_ups.enqueue(2, TEXT, Sender::User).await.unwrap();
        let mut heard = w.watcher.changes();
        // One look finds both to do, and both are set to work together.
        let looked = w.watcher.look().await.unwrap();
        let both = tokio::spawn({
            let watcher = w.watcher.clone();
            async move { watcher.act(looked.to_do).await }
        });
        let other_woke = Change::Run { project: "other".into(), task: 2, run: 2, what: What::Wake("woke") };
        // The second session's wake is made, and said while the first's has not answered.
        hear(&mut heard, other_woke.clone()).await;
        assert!(!both.is_finished());
        // That session takes its message, does its turn and sleeps again; another message waits for it.
        w.writes(SESSIONS[1], &[prompt_row(SESSIONS[1], LATER, &reason(&first))]);
        w.list.shows(vec![stopped(SESSIONS[0]), asleep_elsewhere()]);
        let second = w.follow_ups.enqueue(2, TEXT, Sender::User).await.unwrap();
        // It goes, too: its run can be asked again, though the first run's asking is still under way.
        let looked = w.watcher.look().await.unwrap();
        assert_eq!(w.watcher.act(looked.to_do).await, [other_woke]);
        let prompts: Vec<String> = w.list.woken().into_iter().filter(|(session, _)| session == SESSIONS[1]).map(|(_, prompt)| prompt).collect();
        assert_eq!(prompts, [reason(&first), reason(&second)]);
        assert!(!both.is_finished());
        gate.add_permits(1);
        let said = tokio::time::timeout(Duration::from_secs(20), both).await.expect("the first wake never answered").unwrap();
        assert!(said.contains(&of(1, What::Wake("woke"))), "{said:?}");
    }

    #[tokio::test]
    async fn the_next_look_comes_soon_only_while_something_is_going_on() {
        let w = World::new().await;
        let busy = || async { w.watcher.look().await.unwrap().busy };
        // A list that cannot be read: asked again soon once, and then not, for nothing is learned sooner by asking.
        assert!(busy().await);
        assert!(!busy().await);
        // A session at work.
        w.list.shows(vec![working(SESSIONS[0])]);
        assert!(busy().await);
        // Asleep, and its record read as far as it goes.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert!(!busy().await);
        // A message that waits behind the task's own hold: asked once, then only a change is a reason to look soon.
        w.run("UPDATE tasks SET hold = 1").await;
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert!(busy().await, "there is something to ask the runner");
        w.tick().await;
        assert!(!busy().await);
        // A message that has left and has no record yet.
        w.run("UPDATE tasks SET hold = 0").await;
        assert_eq!(w.tick().await, [of(1, What::Wake("woke"))]);
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.state_of(&tag).await, "claimed");
        assert!(busy().await);
        // A start that is not settled.
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert!(!w.watcher.look().await.unwrap().busy);
        w.a_run(2, None).await;
        assert!(w.watcher.look().await.unwrap().busy);
        // No run at all.
        w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z'").await;
        assert!(!w.watcher.look().await.unwrap().busy);
    }

    #[tokio::test]
    async fn a_message_held_back_by_what_may_change_by_itself_has_the_next_look_come_soon() {
        // The user's local settings cannot be read as they are: the wake is held back, and may go once they are mended.
        let w = World::new().await;
        let repo = w.projects.path().join("user");
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::write(repo.join(".claude/settings.local.json"), "{ not json").unwrap();
        sqlx::query("UPDATE projects_native SET user_repo = ?").bind(repo.to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Waits)]);
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("local_settings_broken: "), "{:?}", w.of_run(1, "waits_because").await);
        assert!(w.watcher.look().await.unwrap().busy);
    }

    #[tokio::test]
    async fn how_the_watcher_is_doing_is_kept_for_whoever_shows_it() {
        let w = World::new().await;
        w.list.cannot_be_read();
        w.watcher.look().await.unwrap();
        let health = w.watcher.health();
        assert_eq!((health.list_readable, health.trouble.clone()), (Some(false), None));
        let first = health.looked_at.expect("when the look ended");
        // A look with no run to watch reads no list, and says so.
        w.run("UPDATE runs SET ended_at = '2020-01-01T00:00:00.000Z'").await;
        w.watcher.look().await.unwrap();
        assert_eq!(w.watcher.health().list_readable, None);
        // A look that fails says why, and when.
        w.db.close().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(w.watcher.look().await.is_err());
        let health = w.watcher.health();
        assert!(health.trouble.is_some());
        assert!(health.looked_at.unwrap() > first);
    }

    #[tokio::test]
    async fn looks_come_at_the_quiet_pace_when_nothing_is_going_on() {
        // A session asleep: after the first looks, the next is a long way off.
        let w = World::pacing(Pace { look: Duration::from_millis(5), quiet: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let watching = w.watcher.clone().run();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(w.list.reads() <= 3, "{} looks in 300 ms with nothing going on", w.list.reads());
        // And a stop does not wait for that pause to end.
        assert_eq!(tokio::time::timeout(Duration::from_secs(20), watching.stop(Duration::from_secs(20))).await, Ok(Ok(())));

        // A session at work: looks keep coming.
        let w = World::pacing(Pace { look: Duration::from_millis(5), quiet: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![working(SESSIONS[0])]);
        let watching = w.watcher.clone().run();
        let many = tokio::time::timeout(Duration::from_secs(20), async {
            while w.list.reads() < 10 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(many.is_ok(), "{} looks", w.list.reads());
        assert_eq!(watching.stop(Duration::from_secs(20)).await, Ok(()));
    }

    /// Findings 4b52cf2d and 21189fae, as the watcher meets them. A session
    /// was opened in a terminal, and what became of that opening's client is
    /// not known. A message for it is not sent with a wake when the watcher
    /// asks. And a look that sees the session running settles nothing of
    /// the opening: when the session has stopped again, it is still not
    /// woken.
    #[tokio::test]
    async fn a_session_that_an_opening_may_still_wake_is_not_woken_with_a_message() {
        let w = World::new().await;
        w.list.shows(vec![stopped(SESSIONS[0])]);
        // As the runner leaves it when the client of a view was ended. The run carries a mark as
        // well: something else of the session set it, and the look that sees the session running
        // takes it off.
        w.run("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 1, 'attach', 'user', 'unknown', 'then')").await;
        w.run("UPDATE runs SET set_going_at = '2026-11-11T03:00:00.000Z' WHERE id = 1").await;
        let tag = w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
        assert_eq!(w.tick().await, [sight(1, "no_process"), of(1, What::Waits)]);
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("operation_unsettled: "), "{:?}", w.of_run(1, "waits_because").await);
        assert_eq!(w.tick().await, []);
        assert_eq!((w.list.woken(), w.state_of(&tag).await.as_str()), (vec![], "queued"));
        // The list shows the session running. That says nothing of the opening's client.
        w.list.shows(vec![working(SESSIONS[0])]);
        let changes = w.tick().await;
        assert!(changes.contains(&sight(1, "working")), "{changes:?}");
        let state = || async { sqlx::query_scalar::<_, String>("SELECT state FROM ops WHERE kind = 'attach'").fetch_one(w.db.pool()).await.unwrap() };
        assert_eq!(w.of_run(1, "set_going_at").await, None, "the look was no sighting of the session");
        assert_eq!(state().await, "unknown", "a sighting of the session alive settled an opening");
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("waits_for_the_turn_end: "), "{:?}", w.of_run(1, "waits_because").await);
        // It has stopped again: still no wake.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let changes = w.tick().await;
        assert!(changes.contains(&sight(1, "no_process")), "{changes:?}");
        assert!(w.of_run(1, "waits_because").await.unwrap().starts_with("operation_unsettled: "), "{:?}", w.of_run(1, "waits_because").await);
        assert_eq!(state().await, "unknown");
        assert_eq!((w.list.woken(), w.state_of(&tag).await.as_str()), (vec![], "queued"));
    }

    /// A time `secs` seconds from now (before it, when negative), as rows and the database have it.
    fn from_now(secs: i64) -> String {
        (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    /// Run 1's turn ends: counted, and the receipts its counted hooks left.
    async fn turn_ends(w: &World) -> (i64, i64) {
        sqlx::query_as("SELECT turn_ends, (SELECT COUNT(*) FROM turn_end_receipts WHERE run_id = 1) FROM runs WHERE id = 1").fetch_one(w.db.pool()).await.unwrap()
    }

    /// A Codex worker's run is observed through its daemon at each look, never
    /// through the list: its turn end is counted once, whoever follows the
    /// task is told, its sight is written, and the Claude run beside it is
    /// looked at as before.
    #[tokio::test]
    async fn a_codex_runs_turn_end_is_counted_and_told_once_through_its_daemon() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        let (watcher, told) = telling_codex(&w, runner, w.follow_ups.clone());
        watcher.tick().await.unwrap();
        let sight = |run: i64| sqlx::query_scalar::<_, String>("SELECT sight FROM runs WHERE id = ?").bind(run).fetch_one(w.db.pool());
        assert_eq!(sight(2).await.unwrap(), "working");
        assert!(told.lock().unwrap().is_empty());
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(told.lock().unwrap().as_slice(), [2], "told once of the one turn end");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), 1);
        assert_eq!(sight(2).await.unwrap(), "idle");
        assert!(sqlx::query_scalar::<_, Option<String>>("SELECT rested_at FROM codex_runs WHERE run_id = 2").fetch_one(w.db.pool()).await.unwrap().is_some());
        // The list's word for a session never reaches the Codex run: it has none.
        assert_eq!(sqlx::query_scalar::<_, Option<String>>("SELECT unknown_because FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), None);
    }

    /// A Codex turn end that leaves a background terminal listed is held
    /// back, like a Claude turn end with work of its own in flight: told
    /// when the run comes to rest, or when the hold runs out, once. And a
    /// count committed but never told (the app stopped between the two) is
    /// told at the next look of the next watcher.
    #[tokio::test]
    async fn a_codex_turn_end_is_held_while_work_is_listed_and_a_count_left_untold_is_told_after_a_restart() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        let (watcher, told) = telling_codex(&w, runner.clone(), w.follow_ups.clone());
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), 1);
        assert!(told.lock().unwrap().is_empty(), "told while a terminal of the turn's was listed");
        assert_eq!(w.follow_ups.held_runs(), [2]);
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals.clear());
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(told.lock().unwrap().as_slice(), [2], "told once, at rest");
        assert!(w.follow_ups.held_runs().is_empty());

        // A hold that runs out says the count, once, though the terminal is still listed.
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        let (watcher, told) = telling_codex(&w, runner.clone(), w.follow_ups.clone().holding_for(Duration::ZERO));
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(told.lock().unwrap().as_slice(), [2], "the run-out hold was told once");

        // Counted by a watcher that told nobody (the app stopped before it said it): the next one says it.
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        daemons.daemon.end_turn(&thread, "completed");
        let silent = Watcher::new(w.db.clone(), w.list.clone(), runner.clone(), w.follow_ups.clone(), w.projects.path().join("records")).with_pace(AT_ONCE);
        silent.tick().await.unwrap();
        assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT turn_ends, told_turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), (1, 0));
        let (watcher, told) = telling_codex(&w, runner, w.follow_ups.clone());
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(told.lock().unwrap().as_slice(), [2], "the untold count was told at the next look, once");
        assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT turn_ends, told_turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), (1, 1));
    }

    /// Feedback #268: every look asks about a held Codex turn end again, and
    /// none of them moves its deadline. The second look's watcher would hold
    /// for no time at all: a hold begun at that look would have run out, and
    /// the run would be told.
    #[tokio::test]
    async fn a_look_at_a_held_codex_turn_end_does_not_begin_its_hold_anew() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        daemons.daemon.end_turn(&thread, "completed");
        let (first, told_first) = telling_codex(&w, runner.clone(), w.follow_ups.clone());
        first.tick().await.unwrap();
        assert_eq!(w.follow_ups.held_runs(), [2]);
        let (second, told_second) = telling_codex(&w, runner, w.follow_ups.clone().holding_for(Duration::ZERO));
        second.tick().await.unwrap();
        assert_eq!(w.follow_ups.held_runs(), [2], "the look began the hold anew");
        assert!(told_first.lock().unwrap().is_empty() && told_second.lock().unwrap().is_empty());
    }

    /// The app starts again with a Codex count committed and never told, and
    /// the worker's daemon does not answer (down, or its home signed out):
    /// the count is still told — at once when the run's rest was proven
    /// before, after the bounded hold when it was not — once.
    #[tokio::test]
    async fn a_codex_count_left_untold_is_told_after_a_restart_though_its_daemon_does_not_answer() {
        for rested in [false, true] {
            let w = World::new().await;
            let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
            let (runner, thread) = codex_run(&w, &daemons).await;
            if !rested {
                daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
            }
            daemons.daemon.end_turn(&thread, "completed");
            let silent = Watcher::new(w.db.clone(), w.list.clone(), runner.clone(), w.follow_ups.clone(), w.projects.path().join("records")).with_pace(AT_ONCE);
            silent.tick().await.unwrap();
            assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT turn_ends, told_turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), (1, 0));
            let rest: Option<String> = sqlx::query_scalar("SELECT rested_at FROM codex_runs WHERE run_id = 2").fetch_one(w.db.pool()).await.unwrap();
            assert_eq!(rest.is_some(), rested);
            *daemons.refuse_open.lock().unwrap() = Some(("daemon_down", "the worker daemon does not answer".into()));
            // The next app: a fresh queue with nothing held, and a hold that has run out at once.
            let follow_ups = FollowUps::new(w.db.clone()).holding_for(if rested { Duration::from_secs(600) } else { Duration::ZERO });
            let (watcher, told) = telling_codex(&w, runner, follow_ups);
            watcher.tick().await.unwrap();
            watcher.tick().await.unwrap();
            assert_eq!(told.lock().unwrap().as_slice(), [2], "rested {rested}: the untold count was told once");
            // At rest, its daemon not serving: nothing of it runs. Not at rest: not known.
            let sight = if rested { "no_process" } else { "unknown" };
            assert_eq!(sqlx::query_scalar::<_, String>("SELECT sight FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), sight);
        }
        // Not rested, and the hold has not run out: held, not told.
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        daemons.daemon.end_turn(&thread, "completed");
        Watcher::new(w.db.clone(), w.list.clone(), runner.clone(), w.follow_ups.clone(), w.projects.path().join("records")).with_pace(AT_ONCE).tick().await.unwrap();
        *daemons.refuse_open.lock().unwrap() = Some(("daemon_down", "the worker daemon does not answer".into()));
        let follow_ups = FollowUps::new(w.db.clone());
        let (watcher, told) = telling_codex(&w, runner, follow_ups.clone());
        watcher.tick().await.unwrap();
        assert!(told.lock().unwrap().is_empty());
        assert_eq!(follow_ups.held_runs(), [2], "the bounded hold was not armed from the saved count");
    }

    /// A turn that ended while no client was connected, on a thread its
    /// daemon let go: counted once from saved history; with no worktree
    /// proven the run's own, its thread is never resumed to prove its rest,
    /// and the count is held as for any run not at rest.
    #[tokio::test]
    async fn a_codex_turn_end_caught_up_without_a_proven_worktree_is_counted_and_held() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        let (watcher, told) = telling_codex(&w, runner, w.follow_ups.clone());
        daemons.daemon.end_turn(&thread, "completed");
        daemons.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "notLoaded");
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT turn_ends, told_turn_ends FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), (1, 0));
        assert!(told.lock().unwrap().is_empty(), "told with its rest unproven");
        assert_eq!(w.follow_ups.held_runs(), [2]);
        assert_eq!(daemons.daemon.calls_of("thread/resume"), 0, "resumed outside a proven worktree");
        assert!(sqlx::query_scalar::<_, Option<String>>("SELECT rested_at FROM codex_runs WHERE run_id = 2").fetch_one(w.db.pool()).await.unwrap().is_none());
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT sight FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), "no_process");
    }

    /// A Codex run's context reading is kept at every look, of a counted
    /// turn only: one heard after its turn was counted lands at the next
    /// look; one of a turn not counted yet, or under another thread, never
    /// stands for the run; an earlier turn's never replaces a later turn's;
    /// and the reading says when it is not of the run's newest counted turn.
    #[tokio::test]
    async fn a_codex_runs_context_reading_is_kept_for_its_counted_turns_only() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let (runner, thread) = codex_run(&w, &daemons).await;
        let (watcher, _told) = telling_codex(&w, runner, w.follow_ups.clone());
        let reading = |turn: &str, input: i64, seen: &str| crate::native::codex::workers::Usage { turn: turn.into(), window: Some(475_000), last_input: Some(input), total: Some(input * 2), seen_at: seen.into() };
        let context = || async {
            let board = crate::native::board::detail(&w.db, 2).await.unwrap().unwrap();
            board.runs.into_iter().find(|r| r.run.id == 2).unwrap().run.codex.unwrap().context
        };
        let first = daemons.daemon.thread(&thread).turns.last().unwrap().id.clone();
        // Heard while its turn is in flight: not counted, not kept.
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&first, 1_000, "t1")]));
        watcher.tick().await.unwrap();
        assert_eq!(context().await, None);
        // The turn ends and is counted at a look that hears no reading of it.
        daemons.daemon.with(|s| s.usage.clear());
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        assert_eq!(context().await, None);
        // A reading heard after the count, and one under another thread naming the same turn.
        daemons.daemon.with(|s| {
            s.usage.insert("another".into(), vec![reading(&first, 9_999, "t9")]);
            s.usage.insert(thread.clone(), vec![reading(&first, 2_000, "t2")]);
        });
        watcher.tick().await.unwrap();
        let kept = context().await.unwrap();
        assert_eq!((kept.turn.as_str(), kept.window, kept.last_input, kept.total, kept.seen_at.as_str(), kept.of_newest_turn), (first.as_str(), Some(475_000), Some(2_000), Some(4_000), "t2", true));
        // A later turn is counted with no reading of its own: the kept one is said to be of an earlier turn.
        daemons.daemon.push_turn(&thread, "completed", "fu-000000000001");
        let second = daemons.daemon.thread(&thread).turns.last().unwrap().id.clone();
        watcher.tick().await.unwrap();
        let kept = context().await.unwrap();
        assert_eq!((kept.turn.as_str(), kept.of_newest_turn), (first.as_str(), false));
        // Its reading lands; an earlier turn's heard after it never replaces it.
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&second, 3_000, "t3")]));
        watcher.tick().await.unwrap();
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&second, 3_000, "t3"), reading(&first, 5_000, "t5")]));
        watcher.tick().await.unwrap();
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&first, 5_500, "t7")]));
        watcher.tick().await.unwrap();
        let kept = context().await.unwrap();
        assert_eq!((kept.turn.as_str(), kept.last_input, kept.of_newest_turn), (second.as_str(), Some(3_000), true));
        // A later reading of the same turn replaces it.
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&second, 3_500, "t6")]));
        watcher.tick().await.unwrap();
        assert_eq!(context().await.unwrap().last_input, Some(3_500));
        // One heard in the same millisecond with other figures replaces it too.
        daemons.daemon.with(|s| s.usage.insert(thread.clone(), vec![reading(&second, 3_700, "t6")]));
        watcher.tick().await.unwrap();
        assert_eq!(context().await.unwrap().last_input, Some(3_700));
    }

    /// Run 2 of task 2 in `w`: a Codex run whose brief its daemon took on
    /// the thread returned, under a runner holding `daemons`.
    async fn codex_run(w: &World, daemons: &Arc<crate::native::codex::fake::FakeDaemons>) -> (Arc<Runner>, String) {
        let places = Places { native_dir: w.projects.path().join("native"), exe: PathBuf::from("/Applications/bot-hq"), data_dir: None, socket: w.projects.path().join("native/hook.sock") };
        let runner = Arc::new(Runner::new(w.db.clone(), w.list.clone(), Checkouts::with_env(std::iter::empty()), w.follow_ups.clone(), places).with_codex(daemons.clone()));
        sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (2, 'pilot', 2, 'tasks/2.md', 't', 'running', 'then', 'then')").execute(w.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, started_at, account_dir, worktree_path, runtime) VALUES (2, 2, 'run-2', 'then', '/h/worker', '/w/pilot/run-2', 'codex')").execute(w.db.pool()).await.unwrap();
        let mut tx = w.db.begin_writing().await.unwrap();
        crate::native::codex::runs::record(&mut tx, 2, Path::new("/h/worker"), None, None).await.unwrap();
        tx.commit().await.unwrap();
        let worker = crate::native::codex::runs::Worker { db: &w.db, call: &*daemons.daemon, generation: &|| Ok("100@boot/1.0".to_string()), fences: crate::native::codex::workers::Daemons::fences(&**daemons) };
        let crate::native::codex::runs::Started::Thread(thread) = worker.start_thread(2, Path::new("/w/pilot/run-2"), "m").await.unwrap() else { panic!() };
        worker.dispatch(2, &thread, "brief-run-2", "go", None).await.unwrap();
        (runner, thread)
    }

    /// A watcher over `w` telling whoever is told of counted turn ends as
    /// the app does: the told count moves up to the counted one, and the
    /// run is named only when it moved.
    fn telling_codex(w: &World, runner: Arc<Runner>, follow_ups: FollowUps) -> (Watcher, Arc<Mutex<Vec<i64>>>) {
        let told = Arc::new(Mutex::new(Vec::new()));
        let counted: Counted = {
            let (told, db) = (Arc::clone(&told), w.db.clone());
            Arc::new(move |run| {
                let (told, db) = (Arc::clone(&told), db.clone());
                Box::pin(async move {
                    let moved = sqlx::query("UPDATE runs SET told_turn_ends = turn_ends WHERE id = ? AND told_turn_ends < turn_ends").bind(run).execute(db.pool()).await.unwrap().rows_affected();
                    if moved == 1 {
                        told.lock().unwrap().push(run);
                    }
                })
            })
        };
        let watcher = Watcher::new(w.db.clone(), w.list.clone(), runner, follow_ups, w.projects.path().join("records")).with_pace(AT_ONCE).telling(Some(counted));
        (watcher, told)
    }

    /// A watcher over `w` that begins now (the app was started again) and
    /// says whom it tells of a counted turn end.
    fn telling(w: &World, pace: Pace) -> (Watcher, Arc<Mutex<Vec<i64>>>) {
        let told = Arc::new(Mutex::new(Vec::new()));
        let counted: Counted = {
            let told = Arc::clone(&told);
            Arc::new(move |run| {
                let told = Arc::clone(&told);
                Box::pin(async move { told.lock().unwrap().push(run) })
            })
        };
        (w.begun_again(pace).telling(Some(counted)), told)
    }

    /// The turn end that was lost on 2026-11-24: a session ended a turn
    /// while the app was not running, so no hook reached it. The session's
    /// own record has that turn's row; the first look that reads it counts
    /// it, says so, and tells whoever is told of counted turn ends. Once:
    /// not at a later look, and not by a watcher that begins anew (the next
    /// restart). A turn end a hook did report is not counted from its row,
    /// whether the row is read by the watcher that was there or by the next
    /// one (the app went away right after the hook).
    #[tokio::test]
    async fn a_turn_end_no_hook_reported_is_counted_from_the_record_once_and_said() {
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.run(&format!("UPDATE runs SET recovered_to = '{}' WHERE id = 1", from_now(-3600))).await;
        // The turn before the restart: reported by its hook, counted, and its row written.
        assert!(matches!(w.follow_ups.at_turn_end(&turn_end()).await.unwrap(), AtTurnEnd::Nothing { count: 1, .. }));
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(-1200), FIRST_PROMPT), turn_end_row(SESSIONS[0], &from_now(1))]);
        assert_eq!(turn_ends(&w).await, (1, 1));
        // The app is started again, and the session has ended one more turn meanwhile.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(2), "Go on."), turn_end_row(SESSIONS[0], &from_now(3))]);
        let (again, told) = telling(&w, AT_ONCE);
        let changes = again.tick().await.unwrap();
        assert!(changes.contains(&of(1, What::TurnEnds(1))), "{changes:?}");
        assert_eq!((turn_ends(&w).await, told.lock().unwrap().clone()), ((2, 0), vec![1]));
        // Nothing more at the next look, nor after the next restart, nor for the watcher that was there before.
        for watcher in [&again, &telling(&w, AT_ONCE).0, &*w.watcher] {
            let changes = watcher.tick().await.unwrap();
            assert!(!changes.iter().any(|change| matches!(change, Change::Run { what: What::TurnEnds(_), .. })), "{changes:?}");
        }
        assert_eq!((turn_ends(&w).await, told.lock().unwrap().clone()), ((2, 0), vec![1]));

        // While the app runs: a hook that does not reach it (its socket is gone), then a look.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(4), "And on."), turn_end_row(SESSIONS[0], &from_now(5))]);
        assert!(again.tick().await.unwrap().contains(&of(1, What::TurnEnds(1))));
        // And one that does: counted by the hook, then the app goes away; the next one reads the row.
        assert!(matches!(w.follow_ups.at_turn_end(&turn_end()).await.unwrap(), AtTurnEnd::Nothing { count: 4, .. }));
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(6), "Once more."), turn_end_row(SESSIONS[0], &from_now(7))]);
        let (third, told_then) = telling(&w, AT_ONCE);
        let changes = third.tick().await.unwrap();
        assert!(!changes.iter().any(|change| matches!(change, Change::Run { what: What::TurnEnds(_), .. })), "{changes:?}");
        assert_eq!((turn_ends(&w).await, told.lock().unwrap().clone(), told_then.lock().unwrap().clone()), ((4, 0), vec![1, 1], vec![]));
    }

    /// A record that is read a part at a look: every turn end in it that no
    /// hook reported is counted, each once, however the parts fall. And a
    /// run that ended is not judged.
    #[tokio::test]
    async fn turn_ends_are_counted_from_a_record_read_in_parts_each_once() {
        let w = World::pacing(Pace { look_bytes: 2_000, ..AT_ONCE }).await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.run(&format!("UPDATE runs SET recovered_to = '{}' WHERE id = 1", from_now(-3600))).await;
        let rows: Vec<String> = (0..17).flat_map(|nth| [prompt_row(SESSIONS[0], &from_now(-1700 + nth * 100), "Go on."), turn_end_row(SESSIONS[0], &from_now(-1650 + nth * 100))]).collect();
        assert!(rows.iter().map(String::len).sum::<usize>() > 6_000, "the record is read at one look");
        w.writes(SESSIONS[0], &rows);
        let (mut counted, mut looks) = (0, 0);
        for _ in 0..40 {
            let changes = w.tick().await;
            let now: u32 = changes.iter().map(|change| match change { Change::Run { what: What::TurnEnds(counted), .. } => *counted, _ => 0 }).sum();
            looks += usize::from(now > 0);
            counted += now;
        }
        assert_eq!((counted, turn_ends(&w).await), (17, (17, 0)));
        assert!(looks > 1, "the record was read at one look");

        // A run that has ended: its record says nothing any more.
        w.run("UPDATE runs SET ended_at = 'then' WHERE id = 1").await;
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(1), "Go on."), turn_end_row(SESSIONS[0], &from_now(2))]);
        w.tick().await;
        assert_eq!(turn_ends(&w).await, (17, 0));
    }

    /// A turn that an API error ended (2026-11-24: a task's session sat
    /// idle for hours after one, and nothing said so). Claude Code runs no
    /// `Stop` hook for it. The look that reads the record to its end writes
    /// it on the run, counts it as a turn's end, once, and tells whoever is
    /// told of counted turn ends. It is taken away when the session goes on;
    /// a later failure is another one.
    #[tokio::test]
    async fn a_turn_an_api_error_ended_is_written_on_its_run_and_counted_once() {
        use crate::native::transcript::recorded::api_error_row;
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let failed = || async { sqlx::query_as::<_, (Option<String>, Option<String>, i64, Option<String>)>("SELECT failed_turn_at, failed_turn_error, turn_ends, turn_end_at FROM runs WHERE id = 1").fetch_one(w.db.pool()).await.unwrap() };
        let (watcher, told) = telling(&w, AT_ONCE);
        let said_so = |changes: &[Change], stands: bool| changes.contains(&of(1, What::FailedTurn(stands)));
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("server_error"))]);
        let changes = watcher.tick().await.unwrap();
        assert!(said_so(&changes, true), "{changes:?}");
        let stands = (Some("2026-11-24T12:02:27.164Z".to_string()), Some("server_error".to_string()), 1, Some("2026-11-24T12:02:27.164Z".to_string()));
        assert_eq!((failed().await, told.lock().unwrap().clone()), (stands.clone(), vec![1]));
        // Nothing more at the next look, nor after a restart.
        for watcher in [&watcher, &telling(&w, AT_ONCE).0] {
            let changes = watcher.tick().await.unwrap();
            assert!(!changes.iter().any(|change| matches!(change, Change::Run { what: What::FailedTurn(_) | What::TurnEnds(_), .. })), "{changes:?}");
        }
        assert_eq!((failed().await, told.lock().unwrap().clone()), (stands, vec![1]));

        // The session is woken and goes on: no failed turn stands.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T15:10:21.453Z", "The connection is back.")]);
        let changes = watcher.tick().await.unwrap();
        assert!(said_so(&changes, false), "{changes:?}");
        assert_eq!(failed().await, (None, None, 1, Some("2026-11-24T12:02:27.164Z".to_string())));
        // It fails again: another one, counted.
        w.writes(SESSIONS[0], &[api_error_row(SESSIONS[0], "2026-11-24T15:13:30.000Z", json!("overloaded_error"))]);
        assert!(said_so(&watcher.tick().await.unwrap(), true));
        assert_eq!((failed().await, told.lock().unwrap().clone()), ((Some("2026-11-24T15:13:30.000Z".to_string()), Some("overloaded_error".to_string()), 2, Some("2026-11-24T15:13:30.000Z".to_string())), vec![1, 1]));
        // A failure that is not later than the last turn end counted is written, and not counted.
        w.run("UPDATE runs SET failed_turn_at = NULL, failed_turn_error = NULL, turn_end_at = '2026-11-24T16:00:00.000Z' WHERE id = 1").await;
        assert!(said_so(&telling(&w, AT_ONCE).0.tick().await.unwrap(), true));
        assert_eq!(failed().await, (Some("2026-11-24T15:13:30.000Z".to_string()), Some("overloaded_error".to_string()), 2, Some("2026-11-24T16:00:00.000Z".to_string())));
        assert_eq!(told.lock().unwrap().clone(), vec![1, 1]);
    }

    /// #189. A look that finds a failed turn whose check of whether the API
    /// answers again is due asks the runner to make it, with where it read
    /// the session's record; a check is not asked again before the next time
    /// of its schedule. Asked for a run with no message waiting, nothing is
    /// checked.
    #[tokio::test]
    async fn a_look_has_the_api_checked_when_a_check_of_a_failed_turn_is_due() {
        use crate::native::transcript::recorded::{api_error_row, turn_end_row};
        for answers in [false, true] {
            let w = World::new().await;
            w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
            w.list.probes_answer.store(answers, std::sync::atomic::Ordering::SeqCst);
            w.follow_ups.api_checks().set_unit(Duration::from_millis(1));
            let failed_at = from_now(-1000);
            // The app was running when the turn failed.
            w.follow_ups.api_checks().began_at(chrono::Utc::now() - chrono::Duration::seconds(1001));
            // The turn end before the failure said "at rest", for its prompt.
            let place = w.follow_ups.rests().asking(1);
            assert!(w.follow_ups.rests().publish_for(place, crate::native::rest::Word::AtRest, Some("33333333-0000-4000-8000-000000000000")));
            w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(-1200), FIRST_PROMPT), turn_end_row(SESSIONS[0], &from_now(-1100)), prompt_row(SESSIONS[0], &from_now(-1050), "Go on.")]);
            w.writes(SESSIONS[0], &[api_error_row(SESSIONS[0], &failed_at, json!("server_error"))]);
            // No message waits (none is queued by bot-hq for a task that is not running): nothing is checked.
            w.run("UPDATE tasks SET status = 'idea'").await;
            w.tick().await;
            assert!(w.list.probed.lock().unwrap().is_empty());
            w.run("UPDATE tasks SET status = 'running'").await;
            w.follow_ups.enqueue(1, TEXT, Sender::User).await.unwrap();
            let watcher = w.begun_again(AT_ONCE);
            let changes = watcher.tick().await.unwrap();
            assert_eq!(*w.list.probed.lock().unwrap(), ["default"]);
            let state: (String,) = sqlx::query_as("SELECT kind || ' ' || state || ' ' || COALESCE(outcome, '-') FROM ops WHERE kind = 'deliver_now'")
                .fetch_optional(w.db.pool())
                .await
                .unwrap()
                .unwrap_or_else(|| ("none".into(),));
            if answers {
                // Acted on with the record it read (this stand-in cannot stop a session).
                assert!(state.0.starts_with("deliver_now failed not_run:"), "{state:?} {changes:?}");
                assert!(changes.iter().any(|change| matches!(change, Change::Run { run: 1, what: What::Wake(_), .. })), "{changes:?}");
            } else {
                assert_eq!(state.0, "none");
                assert!(changes.iter().any(|change| matches!(change, Change::Run { run: 1, what: What::Waits, .. })), "{changes:?}");
            }
            watcher.tick().await.unwrap();
            assert_eq!(w.list.probed.lock().unwrap().len(), 1, "checked again before the next time of its schedule");
        }
    }

    /// EYES-2 6f5d2f46: the look that reads a failed turn takes away what was
    /// known of the session's rest from before it, and a claim on that word
    /// that a pump has made and not acted on yet. When the session goes on
    /// and its record no longer ends in the error, nothing of that old word
    /// comes back: only a turn end heard after the error says "at rest"
    /// again.
    #[tokio::test]
    async fn a_failed_turn_takes_away_what_was_known_of_the_sessions_rest_before_it() {
        use crate::native::rest::Word;
        use crate::native::transcript::recorded::api_error_row;
        let at_rest = |w: &World| {
            let rests = w.follow_ups.rests();
            let place = rests.asking(1);
            assert!(rests.publish(place, Word::AtRest));
            rests.standing(1)
        };
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        // A turn end said "at rest"; then, by something bot-hq did not see, another turn that an API error ended.
        at_rest(&w);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(1), FIRST_PROMPT), api_error_row(SESSIONS[0], &from_now(2), json!("server_error"))]);
        assert!(w.tick().await.contains(&of(1, What::FailedTurn(true))));
        assert_eq!(w.follow_ups.rests().standing(1).word, None);
        // The session goes on: the failed turn is taken off the run, and the old word does not come back.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(3), "The connection is back.")]);
        assert!(w.tick().await.contains(&of(1, What::FailedTurn(false))));
        assert_eq!(w.follow_ups.rests().standing(1).word, None);

        // A pump took the word a moment before the look read the error: its claim is gone, and its last asking fails.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let standing = at_rest(&w);
        let taken = w.follow_ups.rests().consume(1, standing.generation).expect("the word was there to take");
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(1), FIRST_PROMPT), api_error_row(SESSIONS[0], &from_now(2), json!("server_error"))]);
        w.tick().await;
        assert!(!w.follow_ups.rests().advance_if(1, taken), "a session whose last turn failed was stopped on a word from before it");

        // A turn end heard after the error is a newer turn's word, and is left: the record that
        // still ends in the error is behind it (the next look reads on).
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(-20), FIRST_PROMPT), api_error_row(SESSIONS[0], &from_now(-10), json!("server_error"))]);
        at_rest(&w);
        w.tick().await;
        assert_eq!(w.follow_ups.rests().standing(1).word, Some(Word::AtRest));
    }

    /// bot-hq's own continue: queued by the look that reads a failed turn of
    /// a kind that passes, once, and said. Nothing is stopped for it (the
    /// session may have a command running): it waits, and says why. It is
    /// the message a wake carries once the session has no process, told to
    /// the session as bot-hq's own. A task on hold gets it when the hold is
    /// taken off, though the failure was read long before.
    #[tokio::test]
    async fn bot_hqs_continue_is_queued_by_the_look_that_reads_a_failed_turn_and_stops_nothing() {
        use crate::native::transcript::recorded::api_error_row;
        let own = |w: &World| {
            let db = w.db.clone();
            async move { sqlx::query_as::<_, (String, String)>("SELECT tag, state FROM follow_ups WHERE by_bot_hq = 'continue_after_api_error' ORDER BY id").fetch_all(db.pool()).await.unwrap() }
        };
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("server_error"))]);
        let changes = w.tick().await;
        let queued = own(&w).await;
        assert_eq!(queued.iter().map(|(_, state)| state.as_str()).collect::<Vec<_>>(), ["queued"]);
        let tag = queued[0].0.clone();
        assert!(changes.contains(&message(1, &tag, "queued")), "{changes:?}");
        // It waits, with the reason; nothing was told to the session, at this look or the next ones.
        for _ in 0..3 {
            w.tick().await;
        }
        assert_eq!(own(&w).await, [(tag.clone(), "queued".to_string())]);
        assert!(w.list.woken().is_empty());
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ops").fetch_one(w.db.pool()).await.unwrap(), 0);
        let because = w.of_run(1, "waits_because").await.unwrap();
        assert!(because.starts_with("waits_for_the_turn_end: the session is idle: an API error (server_error) ended its last turn"), "{because}");
        // The session has no process (it was stopped, or retired and settled): woken with it, as bot-hq's own.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let changes = w.tick().await;
        assert!(changes.contains(&of(1, What::Wake("woke"))), "{changes:?}");
        let woken = w.list.woken();
        assert_eq!(woken.len(), 1);
        assert!(woken[0].1.starts_with(&format!("[follow-up {tag} from bot-hq itself, not the user] Your last turn was ended by an API error (server_error), not by you.")), "{}", woken[0].1);

        // EYES-2 becabf8d: the session goes on by itself while the continue still waits (work of
        // its own brought a turn). The look that reads that takes the failure off the run and the
        // continue back, in one change; nothing is queued for it again.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("server_error"))]);
        w.tick().await;
        let tag = own(&w).await[0].0.clone();
        w.writes(SESSIONS[0], &[said_row(SESSIONS[0], "2026-11-24T12:20:00.000Z", "The build finished; going on.")]);
        let changes = w.tick().await;
        assert!(changes.contains(&of(1, What::FailedTurn(false))), "{changes:?}");
        assert_eq!(own(&w).await, [(tag, "cancelled".to_string())]);
        w.tick().await;
        assert_eq!(own(&w).await.len(), 1);
        assert!(w.list.woken().is_empty());

        // A task on hold when its turn failed: nothing is queued, at any look, until the hold is taken off.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.run("UPDATE tasks SET hold = 1").await;
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("server_error"))]);
        for _ in 0..3 {
            w.tick().await;
        }
        assert_eq!(own(&w).await, []);
        w.run("UPDATE tasks SET hold = 0").await;
        w.tick().await;
        assert_eq!(own(&w).await.len(), 1);
        // An error that waiting does not cure queues nothing.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("authentication_failed"))]);
        w.tick().await;
        w.tick().await;
        assert_eq!((own(&w).await, w.of_run(1, "failed_turn_error").await.as_deref()), (vec![], Some("authentication_failed")));
    }

    /// Turn ends that were held back (their session kept work of its own in
    /// flight): when a hold has run out, the look says the run once. And a
    /// hold does not outlive what is no routine progress: a turn that an API
    /// error ended, or a turn end found in the record that no hook reported,
    /// releases it before the run is said (EYES-2, 2026-11-24).
    #[tokio::test]
    async fn a_hold_that_has_run_out_is_said_once_and_a_failure_releases_it_at_once() {
        use crate::native::transcript::recorded::api_error_row;
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let (watcher, told) = telling(&w, AT_ONCE);
        w.follow_ups.hold_turn_end(1, 1).await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!((w.follow_ups.held_runs(), told.lock().unwrap().clone()), (vec![1], vec![]));
        // Run out by the test's own hand, not by a clock that a busy machine can outrun: released,
        // and the same turn end, still untold, held anew for no time at all.
        w.follow_ups.release_hold(1);
        w.follow_ups.clone().holding_for(Duration::ZERO).hold_turn_end(1, 1).await.unwrap();
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!((w.follow_ups.held_runs(), told.lock().unwrap().clone()), (vec![], vec![1]), "its running out was not said, or said twice");

        // Held for long; then its turn fails. Released by the look that reads the failure, which says the run.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let (watcher, told) = telling(&w, AT_ONCE);
        w.follow_ups.hold_turn_end(1, 1).await.unwrap();
        assert_eq!(w.follow_ups.held_runs(), [1]);
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], "2026-11-24T11:11:00.000Z", FIRST_PROMPT), api_error_row(SESSIONS[0], "2026-11-24T12:02:27.164Z", json!("authentication_failed"))]);
        watcher.tick().await.unwrap();
        assert_eq!((w.follow_ups.held_runs(), told.lock().unwrap().clone()), (vec![], vec![1]));

        // The same for a turn end that no hook reported: nothing says what it left in flight.
        let w = World::new().await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        let (watcher, told) = telling(&w, AT_ONCE);
        w.run(&format!("UPDATE runs SET recovered_to = '{}' WHERE id = 1", from_now(-3600))).await;
        w.follow_ups.hold_turn_end(1, 1).await.unwrap();
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(-1200), FIRST_PROMPT), turn_end_row(SESSIONS[0], &from_now(-600))]);
        watcher.tick().await.unwrap();
        assert_eq!((w.follow_ups.held_runs(), told.lock().unwrap().clone()), (vec![], vec![1]));
    }

    /// EYES-2 33fab4ca: what a pause interrupted and a resume could not
    /// continue (the list did not tell of the session then) is asked about
    /// by the watcher at its looks, with no message waiting for the run. It
    /// says why it waits; once the list shows the session stopped it is
    /// continued with bot-hq's own message, once.
    #[tokio::test]
    async fn what_a_pause_interrupted_is_continued_by_a_look_once_its_session_is_seen_stopped() {
        let w = World::new().await;
        w.run("UPDATE runs SET resume_owed = 1 WHERE id = 1").await;
        w.run("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'stop', 'user', '{\"trigger\":\"pause\",\"was\":\"working\"}', 'succeeded', 'then')").await;
        w.list.shows(vec![unsaid(SESSIONS[0])]);
        for _ in 0..3 {
            w.tick().await;
        }
        assert!(w.list.woken().is_empty());
        let because = w.of_run(1, "waits_because").await.unwrap();
        assert!(because.starts_with("resume_owed: a pause interrupted this session, and it is not continued yet: "), "{because}");
        assert_eq!(w.of_run(1, "CAST(resume_owed AS TEXT)").await.as_deref(), Some("1"));
        // The list shows it stopped: continued, by bot-hq's own word.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        let changes = w.tick().await;
        assert!(changes.contains(&of(1, What::Wake("woke"))), "{changes:?}");
        let woken = w.list.woken();
        assert_eq!(woken.len(), 1);
        assert!(woken[0].1.contains("from bot-hq itself, not the user] The user paused this project while you were working, and has resumed it."), "{}", woken[0].1);
        assert_eq!(w.of_run(1, "CAST(resume_owed AS TEXT)").await.as_deref(), Some("0"));
        for _ in 0..3 {
            w.tick().await;
        }
        assert_eq!(w.list.woken().len(), 1);
        let own: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM follow_ups WHERE by_bot_hq = 'resume_after_pause'").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(own, 1);
    }

    /// Run `run` of a project as a registered one is, its checkout a folder
    /// of the area's own checkouts folder: the run's worktree stands there,
    /// with `report` in its root. Returns where that file is, and where the
    /// copy of it is kept.
    async fn a_run_with_a_report(w: &World, run: i64, session: Option<&str>, report: &str) -> (PathBuf, PathBuf) {
        let native = w.projects.path().join("native");
        let checkout = native.join("checkouts/kept");
        let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects_native WHERE project = 'kept'").fetch_one(w.db.pool()).await.unwrap();
        if known == 0 {
            w.a_project("kept", checkout.to_str().unwrap()).await;
        }
        w.a_run_in("kept", run, session).await;
        let file = checkout.join(".claude/worktrees").join(name_of(run)).join(crate::native::report::FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, report).unwrap();
        (file, native.join("runs").join(run.to_string()).join(crate::native::report::KEPT_FILE))
    }

    /// The text of a kept copy.
    fn kept_text(copy: &Path) -> String {
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(copy).expect("a copy is kept")).unwrap();
        kept["text"].as_str().unwrap().to_string()
    }

    /// A run's report is in its worktree, uncommitted, and goes with it. The
    /// look that finds a turn of the run ended keeps it as it stands then:
    /// a turn's end the hook reported, one counted from the record, and a
    /// turn an API error ended. A look that finds no turn ended keeps nothing.
    #[tokio::test]
    async fn a_runs_report_is_kept_by_the_look_that_finds_a_turn_of_it_ended() {
        use crate::native::transcript::recorded::api_error_row;
        let w = World::new().await;
        let (report, copy) = a_run_with_a_report(&w, 2, Some(SESSIONS[1]), "# Found\n").await;
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT), alive(SESSIONS[1], "idle", CHECKOUT)]);
        w.run(&format!("UPDATE runs SET recovered_to = '{}'", from_now(-3600))).await;
        // A turn is under way: nothing has ended, and nothing is kept.
        w.writes(SESSIONS[1], &[prompt_row(SESSIONS[1], &from_now(-1200), FIRST_PROMPT)]);
        w.tick().await;
        assert!(!copy.exists(), "a look that found no turn ended kept a report");

        // The hook reports the turn's end; the turn's own row follows, and the look that reads it keeps the report.
        let ended = TurnEnd { run: 2, session_id: SESSIONS[1].into(), ..turn_end() };
        assert!(matches!(w.follow_ups.at_turn_end(&ended).await.unwrap(), AtTurnEnd::Nothing { count: 1, .. }));
        w.writes(SESSIONS[1], &[turn_end_row(SESSIONS[1], &from_now(1))]);
        let changes = w.tick().await;
        assert!(!changes.iter().any(|change| matches!(change, Change::Run { what: What::TurnEnds(_), .. })), "the hook's turn end was counted again from its row: {changes:?}");
        assert_eq!(kept_text(&copy), "# Found\n");

        // A turn's end no hook reported, counted from the record: kept as the report stands by then.
        std::fs::write(&report, "# Found\n\nMore.\n").unwrap();
        w.writes(SESSIONS[1], &[prompt_row(SESSIONS[1], &from_now(2), "Go on."), turn_end_row(SESSIONS[1], &from_now(3))]);
        assert!(w.tick().await.contains(&Change::Run { project: "kept".into(), task: 2, run: 2, what: What::TurnEnds(1) }));
        assert_eq!(kept_text(&copy), "# Found\n\nMore.\n");

        // Between two turn ends a look keeps nothing: the copy is of a turn's end.
        std::fs::write(&report, "# Half written\n").unwrap();
        w.writes(SESSIONS[1], &[prompt_row(SESSIONS[1], &from_now(4), "And on.")]);
        w.tick().await;
        assert_eq!(kept_text(&copy), "# Found\n\nMore.\n");

        // A turn an API error ended: no hook runs for it, and it is a turn's end all the same.
        std::fs::write(&report, "# Found\n\nMore.\n\nThen the API failed.\n").unwrap();
        w.writes(SESSIONS[1], &[api_error_row(SESSIONS[1], &from_now(5), json!("server_error"))]);
        assert!(w.tick().await.contains(&Change::Run { project: "kept".into(), task: 2, run: 2, what: What::FailedTurn(true) }));
        assert_eq!(kept_text(&copy), "# Found\n\nMore.\n\nThen the API failed.\n");

        // A run whose project has no place bot-hq reads (run 1 here) ended turns meanwhile, or not: nothing breaks.
        w.writes(SESSIONS[0], &[prompt_row(SESSIONS[0], &from_now(1), FIRST_PROMPT), turn_end_row(SESSIONS[0], &from_now(2))]);
        assert!(w.tick().await.contains(&of(1, What::TurnEnds(1))));
    }

    /// Once the watching has begun, the report of every run is kept, the
    /// ended runs' too (a worktree stands until its session is removed):
    /// what earlier builds never copied, and what was written while the app
    /// was not running. Beside the looking, a few runs at a time.
    #[tokio::test]
    async fn every_runs_report_is_kept_once_the_watching_begins_a_few_at_a_time() {
        let w = World::pacing(Pace { keep_batch: 2, ..AT_ONCE }).await;
        w.list.shows(vec![]);
        let mut copies = Vec::new();
        for run in 2..=6 {
            copies.push(a_run_with_a_report(&w, run, None, &format!("# Run {run}\n")).await.1);
        }
        w.run("UPDATE runs SET ended_at = 'then' WHERE id IN (3, 4)").await;
        let watching = w.watcher.clone().run();
        let limit = Instant::now() + Duration::from_secs(20);
        while !copies.iter().all(|copy| copy.is_file()) {
            assert!(Instant::now() < limit, "not every run's report was kept: {:?}", copies.iter().map(|copy| copy.is_file()).collect::<Vec<_>>());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(copies.iter().map(|copy| kept_text(copy)).collect::<Vec<_>>(), ["# Run 2\n", "# Run 3\n", "# Run 4\n", "# Run 5\n", "# Run 6\n"]);
        assert_eq!(watching.stop(Duration::from_secs(5)).await, Ok(()));

        // Told to stop while it rests between two goes, it keeps no more and holds nobody up.
        let w = World::pacing(Pace { keep_batch: 1, keep_pause: HOUR, ..AT_ONCE }).await;
        w.list.shows(vec![]);
        let (_, older) = a_run_with_a_report(&w, 2, None, "# Older\n").await;
        let (_, newer) = a_run_with_a_report(&w, 3, None, "# Newer\n").await;
        let watching = w.watcher.clone().run();
        let limit = Instant::now() + Duration::from_secs(20);
        // The newest run first.
        while !newer.is_file() {
            assert!(Instant::now() < limit, "no report was kept");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(watching.stop(Duration::from_secs(5)).await, Ok(()), "the keeping held the stop up");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!older.exists(), "a report was kept after the word to stop");
    }
}
