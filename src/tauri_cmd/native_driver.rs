//! The window's doors to a project's Driver: a message for it, what was
//! said, where it stands, Codex's own requests to the user, and the two
//! words that stop it.
//!
//! **What comes in here is the user's.** A message handed in through
//! [`native_driver_send`] is saved as the user's, and an answer handed in
//! through [`native_driver_request_answer`] goes to Codex as the user's
//! answer. Nothing else in the app calls these: not the Driver, not a
//! task's session, not a tool.
//!
//! **A word names what it is for, and nothing is decided here.** A message
//! carries the id the window gave it and the conversation the user was
//! looking at; "stop the turn" and "end the conversation" carry the turn
//! and the conversation the window showed. Each is checked by the project's
//! keeper against what is there when it takes the word
//! (`native/driver/keep.rs`), and a refusal comes back in the keeper's own
//! words, as a conflict. A request of Codex's is named by its row, which no
//! other request ever has.
//!
//! **No command stays let into the area while a keeper is waited for.**
//! Each takes hold of the Drivers through the area's owner
//! ([`NativeHandle::drivers`]), which counts it out again at once. What a
//! keeper was handed is the keeper's own work, and the area's end waits for
//! the keeper, not for the command.
//!
//! **Live requests and records are two things.** A request that waits comes
//! from the live requests alone and can be answered. Below them the panel
//! shows records: the newest rows, with what became of each in words that
//! say no more than the row does (`Record::standing`). A row that still
//! waits is no record yet, and nothing is answered through a record.
//!
//! **What Codex last wrote to its error output** is in no view. It is given
//! only by [`native_driver_last_words`], for the conversation that is named.

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use specta::Type;
use tokio::sync::broadcast;

use crate::native::area::NativeHandle;
use crate::native::driver::host::{Thread, UnderIt};
use crate::native::driver::keep::{self, Activity, Refused, Said, Standing, StatusView, TurnRow, MESSAGE_CHARS};
use crate::native::driver::requests::{PendingView, Record, Refusal, Trouble};
use crate::tauri_cmd::error::AppError;
use crate::tauri_events::NativeDriverChanged;

/// How many of a project's newest request rows the panel is given as records.
pub const RECORDS: i64 = 20;

/// A message that was taken in.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverSaidView {
    /// Its row among the saved turns.
    pub turn: i64,
    /// The conversation it is for: the one that was named, or the one it began.
    pub conversation: String,
    /// What is on record of handing it to Codex: `waiting`, `handing`,
    /// `submitted`, `not_sent` or `unknown`.
    pub delivery: String,
    /// Its id was on record already. This is the row that was there, and
    /// nothing was handed over for it now.
    pub already: bool,
}

/// One saved turn of a conversation with the Driver.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverTurnView {
    pub id: i64,
    pub at: String,
    /// `user`, `driver`, `automated`, or `unknown` for a label this build
    /// does not know. Only `user` is something the user said.
    pub from: String,
    /// `chat`, `voice`, `telegram`, `automated` or `unknown`.
    pub over: String,
    pub text: String,
    /// The text is longer than a page shows.
    pub cut: bool,
    pub conversation: Option<String>,
    /// It began its conversation.
    pub opened: bool,
    pub turn_id: Option<String>,
    /// Codex's mark of the kind of a message of the Driver's: `commentary`,
    /// `partial_answer`, `final_answer`. `null`: no mark.
    pub phase: Option<String>,
    /// For a message of the user's, what became of handing it to Codex:
    /// `waiting`, `handing`, `submitted`, `not_sent` or `unknown`.
    /// `submitted` says that Codex took the request for a turn, not that
    /// the Driver read the message.
    pub delivery: Option<String>,
    pub delivery_note: Option<String>,
    /// It says `waiting` or `handing`, and no keeper holds it: nothing is
    /// handing it over. A `waiting` one was never handed to Codex; of a
    /// `handing` one it is not on record what became. Why nobody holds it
    /// is not said: an earlier run of the app may have left it, or this run
    /// could not write what became of it.
    pub left: bool,
}

/// A page of the saved turns, oldest first.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverHistoryView {
    pub turns: Vec<DriverTurnView>,
    /// There are older turns than these.
    pub more: bool,
}

/// What Codex reported of the conversation's thread when it began. These
/// are the user's own Codex settings: bot-hq set none of them. Each is as
/// Codex gave it, a text as it is and anything else as JSON; `null` for
/// what it did not report.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverThreadView {
    pub id: String,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub approval_policy: Option<String>,
    pub approvals_reviewer: Option<String>,
    pub sandbox: Option<String>,
    pub cwd: Option<String>,
    pub reasoning_effort: Option<String>,
}

/// Where the project's Driver stands.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverStandingView {
    /// `absent` (no conversation in this run of the app), `starting`,
    /// `running`, `ending`, `ended`, `not_started` (the last conversation
    /// could not be begun; no process of it is there) or `lost` (nothing
    /// saw its process end; the project's Driver takes no message until the
    /// app is started again).
    pub kind: String,
    /// Why it is ending, ended, was not started or is lost.
    pub why: Option<String>,
    /// What its end waits for, when that takes long.
    pub held_up: Option<String>,
    /// How its process ended, once that was seen.
    pub exit: Option<String>,
    /// What became of what hung under the process, once its end was seen.
    pub under_it: Option<String>,
    /// The thread, while it runs.
    pub thread: Option<DriverThreadView>,
}

/// A turn that Codex says is running.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverRunningTurnView {
    pub id: String,
    /// When bot-hq learnt of it.
    pub since: String,
}

/// What could not be written down, or done: how often since the app
/// started, and the last of it.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverTroubleView {
    pub count: u64,
    pub last: String,
    pub at: String,
}

/// One thing the Driver did, or that happened to its conversation. Kept in
/// memory only, for this run of the app.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverActivityView {
    pub seq: u64,
    pub at: String,
    /// `tool`, `command`, `files`, `mcp`, `web_search`, `sub_agent` or `note`.
    pub kind: String,
    /// Codex's own id of the item, when it is one.
    pub item: Option<String>,
    /// Whether it is over: an item that Codex reported as started only is
    /// under way.
    pub over: bool,
    /// The newest saved turn there was when this was noted.
    pub after_turn: Option<i64>,
    pub title: String,
    pub detail: String,
}

/// A request of Codex's that waits for the user: an approval, a grant or a
/// question. It is answered by its row ([`native_driver_request_answer`]),
/// and only once the window has said that it is before the user
/// ([`native_driver_request_shown`]).
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverRequestView {
    pub row: i64,
    /// Codex's own name of the request's kind.
    pub method: String,
    /// The request's own body, exactly as Codex sent it, as JSON text.
    pub body_json: String,
    /// The window has said that it is before the user.
    pub shown: bool,
}

/// What is written of a request that waits no more: a record. Nothing is
/// answered through it.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverRequestRecordView {
    pub row: i64,
    pub method: String,
    /// The request's body as it was written down, as JSON text.
    pub body_json: String,
    /// What became of it, in words, and only as far as it is written. That
    /// an answer was queued for Codex is not that Codex acted on it.
    pub standing: String,
    /// What is kept of the user's answer, as JSON text: for a request the
    /// user answered, and for no other.
    pub answer_json: Option<String>,
    /// Why it has no answer of the user's, as that was written down.
    pub why: Option<String>,
    pub at: String,
    pub answered_at: Option<String>,
}

/// A project's Driver, for its panel.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct DriverStatusView {
    /// The conversation that is there, or else the last one of this run of
    /// the app. A message, a stop and an end name it.
    pub conversation: Option<String>,
    pub standing: DriverStandingView,
    pub turn: Option<DriverRunningTurnView>,
    /// The user's messages that are saved and not yet handed over.
    pub waiting: u64,
    /// The number each of the digest's records carries. It begins at 1 with
    /// a conversation and rises when Codex reports that it replaced the
    /// conversation's context.
    pub generation: u64,
    /// How many of the host's tasks broke off.
    pub broken_work: u64,
    /// What the Driver's keeper could not write down, or do.
    pub trouble: Option<DriverTroubleView>,
    /// What of Codex's requests could not be written down.
    pub requests_trouble: Option<DriverTroubleView>,
    /// What the Driver did, oldest first.
    pub activity: Vec<DriverActivityView>,
    /// How many older entries were let go of.
    pub activity_dropped: u64,
    /// How many of Codex's notifications named another thread than the
    /// conversation's: they are not the conversation.
    pub other_threads: u64,
    /// Whether what Codex last wrote to its error output is there to be
    /// asked for. The words themselves are in no view.
    pub has_last_words: bool,
    /// Codex's requests that wait for the user, oldest first.
    pub requests: Vec<DriverRequestView>,
    /// The newest requests that wait no more, newest first.
    pub records: Vec<DriverRequestRecordView>,
    /// Why no records are given, when they could not be read.
    pub records_problem: Option<String>,
    /// The most characters one message has.
    pub message_chars: u64,
}

impl From<Said> for DriverSaidView {
    fn from(said: Said) -> Self {
        Self { turn: said.turn, conversation: said.conversation, delivery: said.delivery.word().to_string(), already: said.already }
    }
}

impl From<TurnRow> for DriverTurnView {
    fn from(turn: TurnRow) -> Self {
        Self {
            id: turn.id,
            at: turn.at,
            from: turn.from.word().to_string(),
            over: turn.over.word().to_string(),
            text: turn.text,
            cut: turn.cut,
            conversation: turn.conversation,
            opened: turn.opened,
            turn_id: turn.turn_id,
            phase: turn.phase,
            delivery: turn.delivery.map(|delivery| delivery.word().to_string()),
            delivery_note: turn.delivery_note,
            left: turn.left,
        }
    }
}

/// A value Codex reported, for showing: a text as it is, nothing for what
/// was not reported, and anything else as JSON.
fn reported(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

impl From<&Thread> for DriverThreadView {
    fn from(thread: &Thread) -> Self {
        Self {
            id: thread.id.clone(),
            model: reported(&thread.model),
            model_provider: reported(&thread.model_provider),
            approval_policy: reported(&thread.approval_policy),
            approvals_reviewer: reported(&thread.approvals_reviewer),
            sandbox: reported(&thread.sandbox),
            cwd: reported(&thread.cwd),
            reasoning_effort: reported(&thread.reasoning_effort),
        }
    }
}

/// What became of what hung under a process that ended, in words. "Told to
/// end" is what was done: that each of them did end is said only by how
/// many were still there.
fn under_it(under: &UnderIt) -> String {
    match under {
        UnderIt::ToldToEnd { many: 0, .. } => "nothing was found under it".to_string(),
        UnderIt::ToldToEnd { many, still_there: 0 } => format!("what hung under it ({many}) was told to end as well, and none of it was still there when the process's own end was seen"),
        UnderIt::ToldToEnd { many, still_there } => format!("what hung under it ({many}) was told to end as well; {still_there} of it was still there when the process's own end was seen"),
        UnderIt::NotListed(why) => format!("what hung under it could not be listed ({why}): only the process itself was told to end"),
        UnderIt::NotLookedFor => "it ended by itself: nothing under it was looked for".to_string(),
    }
}

impl From<&Standing> for DriverStandingView {
    fn from(standing: &Standing) -> Self {
        let plain = |kind: &str| Self { kind: kind.to_string(), why: None, held_up: None, exit: None, under_it: None, thread: None };
        match standing {
            Standing::Absent => plain("absent"),
            Standing::Starting => plain("starting"),
            Standing::Running(thread) => Self { thread: Some(thread.into()), ..plain("running") },
            Standing::Ending { why, held_up } => Self { why: Some(why.clone()), held_up: held_up.clone(), ..plain("ending") },
            Standing::Ended { why, exit, under_it: under } => Self { why: Some(why.clone()), exit: Some(exit.clone()), under_it: Some(under_it(under)), ..plain("ended") },
            Standing::NotStarted { why } => Self { why: Some(why.clone()), ..plain("not_started") },
            Standing::Lost { why } => Self { why: Some(why.clone()), ..plain("lost") },
        }
    }
}

impl From<Trouble> for DriverTroubleView {
    fn from(trouble: Trouble) -> Self {
        Self { count: trouble.count, last: trouble.last, at: trouble.at }
    }
}

impl From<Activity> for DriverActivityView {
    fn from(entry: Activity) -> Self {
        Self { seq: entry.seq, at: entry.at, kind: entry.kind.to_string(), item: entry.item, over: entry.over, after_turn: entry.after_turn, title: entry.title, detail: entry.detail }
    }
}

impl From<PendingView> for DriverRequestView {
    fn from(request: PendingView) -> Self {
        Self { row: request.row, method: request.method, body_json: request.body.to_string(), shown: request.shown }
    }
}

/// A row as a record for the panel. `None` for a row that still waits and
/// that a live request holds: that is a request, shown as one, and no
/// record yet.
fn record_view(record: Record) -> Option<DriverRequestRecordView> {
    if record.state == "pending" && record.held {
        return None;
    }
    let standing = record.standing();
    let answered = record.state == "answered_by_user";
    let (answer_json, why) = match answered {
        true => (record.answer, None),
        false => (None, record.answer),
    };
    Some(DriverRequestRecordView { row: record.row, method: record.method, body_json: record.body, standing, answer_json, why, at: record.created_at, answered_at: record.answered_at })
}

/// A project's Driver for its panel, from what its keeper shows, the live
/// requests, and the rows read as records (or why those could not be read).
fn status_view(shown: StatusView, waiting: Vec<PendingView>, records: Result<Vec<Record>, String>, requests_trouble: Option<Trouble>) -> DriverStatusView {
    let (records, records_problem) = match records {
        Ok(records) => (records.into_iter().filter_map(record_view).collect(), None),
        Err(why) => (Vec::new(), Some(why)),
    };
    DriverStatusView {
        conversation: shown.conversation,
        standing: (&shown.standing).into(),
        turn: shown.turn.map(|turn| DriverRunningTurnView { id: turn.id, since: turn.since }),
        waiting: shown.waiting as u64,
        generation: shown.generation,
        broken_work: shown.broken_work,
        trouble: shown.trouble.map(Into::into),
        requests_trouble: requests_trouble.map(Into::into),
        activity: shown.activity.into_iter().map(Into::into).collect(),
        activity_dropped: shown.activity_dropped,
        other_threads: shown.other_threads,
        has_last_words: shown.has_last_words,
        requests: waiting.into_iter().map(Into::into).collect(),
        records,
        records_problem,
        message_chars: MESSAGE_CHARS as u64,
    }
}

/// What a keeper gave back instead of doing a word, in its own words. A
/// refusal is a conflict: the word did nothing. A word that was handed to a
/// keeper which went away without answering is no refusal: whether it was
/// done is not known, and it comes back as something that went wrong, never
/// as "nothing was done".
fn refused(refused: Refused) -> AppError {
    match refused.is_unknown() {
        true => AppError::Internal(refused.0),
        false => AppError::Conflict(refused.0),
    }
}

/// Why a word about a request did nothing.
fn not_taken(refusal: Refusal) -> AppError {
    match refusal {
        Refusal::NotWaiting => AppError::Conflict("this request waits no more: it was answered, cleared by Codex, refused or ended meanwhile. Nothing was done.".to_string()),
        Refusal::NotShown => AppError::Conflict("this request was not said to be before you yet, so no answer to it counts. Nothing was done.".to_string()),
        Refusal::TooLate => AppError::Conflict("the time to show this request had run out: it was refused as unattended, and nothing was answered.".to_string()),
        Refusal::Invalid(why) => AppError::Validation(format!("that is not an answer this request allows ({why}). Nothing was sent, and the request waits on.")),
    }
}

/// Pass what changes of the projects' Drivers on to the window, until what
/// is listened to is gone: `emit` is called once for each change, with the
/// project it was in. When more changes came than were kept, one "of any
/// project" is passed on in their place. It holds the receiver only.
pub fn forward_driver<T: Clone + Send + 'static>(mut changes: broadcast::Receiver<T>, project_of: fn(T) -> String, emit: impl Fn(NativeDriverChanged) + Send + 'static) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) => emit(NativeDriverChanged { project: Some(project_of(change)) }),
                Err(broadcast::error::RecvError::Lagged(_)) => emit(NativeDriverChanged { project: None }),
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Pass both kinds of change of the projects' Drivers on: of a Driver
/// itself, and of the requests Codex puts to it.
pub fn forward_driver_changes(
    (drivers, requests): (broadcast::Receiver<keep::Changed>, broadcast::Receiver<crate::native::driver::requests::Changed>),
    emit: impl Fn(NativeDriverChanged) + Send + Sync + 'static,
) {
    let emit = Arc::new(emit);
    forward_driver(drivers, |change| change.project, {
        let emit = Arc::clone(&emit);
        move |change| emit(change)
    });
    forward_driver(requests, |change| change.project, move |change| emit(change));
}

/// Hand a message of the user's to `project`'s Driver. See
/// [`native_driver_send`].
pub async fn send(native: &NativeHandle, project: &str, request: &str, conversation: Option<&str>, text: &str) -> Result<DriverSaidView, AppError> {
    let drivers = native.drivers()?;
    Ok(drivers.say(project, request, conversation, text).await.map_err(refused)?.into())
}

/// A page of `project`'s saved turns. See [`native_driver_history`].
pub async fn history(native: &NativeHandle, project: &str, before: Option<i64>) -> Result<DriverHistoryView, AppError> {
    let drivers = native.drivers()?;
    let (turns, more) = drivers.history(project, before).await?;
    Ok(DriverHistoryView { turns: turns.into_iter().map(Into::into).collect(), more })
}

/// Where `project`'s Driver stands. See [`native_driver_status`].
pub async fn status(native: &NativeHandle, project: &str) -> Result<DriverStatusView, AppError> {
    let drivers = native.drivers()?;
    let requests = drivers.requests();
    let shown = drivers.status(project);
    let waiting = requests.pending(project);
    // A reading of the records that fails takes nothing from the rest: a request that waits
    // is shown all the same, and the panel says why it has no records.
    let records = requests.recent(project, RECORDS).await.map_err(|failed| format!("{failed:#}"));
    Ok(status_view(shown, waiting, records, requests.trouble(project)))
}

/// The window's word that the request `row` is before the user. See
/// [`native_driver_request_shown`].
pub fn request_shown(native: &NativeHandle, row: i64) -> Result<(), AppError> {
    native.drivers()?.requests().shown(row).map_err(not_taken)
}

/// The user's answer to the request `row`. See
/// [`native_driver_request_answer`].
pub fn request_answer(native: &NativeHandle, row: i64, answer_json: &str) -> Result<(), AppError> {
    let answer: Value = serde_json::from_str(answer_json).map_err(|failed| AppError::Validation(format!("the answer is not JSON ({failed}). Nothing was sent, and the request waits on.")))?;
    native.drivers()?.requests().answer(row, &answer).map_err(not_taken)
}

/// Ask Codex to interrupt `turn` of `conversation`. See
/// [`native_driver_interrupt`].
pub async fn interrupt(native: &NativeHandle, project: &str, conversation: &str, turn: &str) -> Result<(), AppError> {
    let drivers = native.drivers()?;
    drivers.interrupt(project, conversation, turn).await.map_err(refused)
}

/// End `conversation` of `project`'s Driver. See [`native_driver_end`].
pub async fn end(native: &NativeHandle, project: &str, conversation: &str) -> Result<(), AppError> {
    let drivers = native.drivers()?;
    drivers.end_conversation(project, conversation).await.map_err(refused)
}

/// What Codex last wrote to its error output. See
/// [`native_driver_last_words`].
pub fn last_words(native: &NativeHandle, project: &str, conversation: &str) -> Result<Option<String>, AppError> {
    Ok(native.drivers()?.last_words(project, conversation))
}

#[tauri::command]
#[specta::specta]
pub async fn native_driver_connect_voice(window: tauri::WebviewWindow, native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: String, attempt: String, offer: String) -> Result<String, AppError> {
    use tauri::Emitter;
    let target = (project.clone(), conversation.clone(), attempt.clone());
    let captions = Arc::new(move |revision: u64, text: String| {
        let _ = window.emit_to(window.label(), "native:driver-caption", serde_json::json!({
            "project":target.0, "conversation":target.1, "attempt":target.2, "revision":revision, "text":text
        }));
    });
    native.drivers()?.connect_voice(&project, conversation, attempt, offer, Some(captions)).await.map_err(refused)
}

#[tauri::command]
#[specta::specta]
pub async fn native_driver_stop_voice(native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: String, attempt: String) -> Result<(), AppError> {
    native.drivers()?.stop_voice(&project, conversation, &attempt).await.map_err(refused)
}

/// Open the project Driver for voice without inventing an opening message.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_open_voice(native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: Option<String>) -> Result<String, AppError> {
    native.drivers()?.open_voice(&project, conversation).await.map_err(refused)
}

/// Send the project's Driver a message. It is saved first, as the user's,
/// and handed to Codex by the project's keeper; the answer says what is on
/// record of that so far.
///
/// `request` is the window's own id for this message (letters, digits, `-`
/// and `_`, at most 64 bytes). The same id with the same text and target
/// again is the same message: the answer is the row that is there
/// (`already`), and nothing is handed to Codex a second time, also in a
/// later run of the app. The same id with another text or target is
/// refused. The window keeps the id with the text until it has an answer.
///
/// `conversation` is the conversation the user was looking at, or `null`
/// when the message is to begin one. A message for a conversation that has
/// ended is refused and not saved; so is a message that is to begin a
/// conversation while one is there. The first message of a conversation
/// starts the project's Driver: its Codex process, under the user's own
/// Codex home, in the user's own checkout of the project.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_send(native: tauri::State<'_, Arc<NativeHandle>>, project: String, request: String, conversation: Option<String>, text: String) -> Result<DriverSaidView, AppError> {
    send(&native, &project, &request, conversation.as_deref(), &text).await
}

/// A page of the turns saved for the project's Driver: the newest before
/// the turn `before` (or the newest of all), oldest first, with whether
/// there are older ones.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_history(native: tauri::State<'_, Arc<NativeHandle>>, project: String, before: Option<i64>) -> Result<DriverHistoryView, AppError> {
    history(&native, &project, before).await
}

/// Where the project's Driver stands, what it did, the requests of Codex's
/// that wait for the user, and the newest records of those that wait no
/// more.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_status(native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<DriverStatusView, AppError> {
    status(&native, &project).await
}

/// Say that the request `row` is before the user: drawn in the panel of its
/// project, in a window that is to be seen. Only then does an answer to it
/// count, and from then on it waits for the user, however long. The window
/// says this for nothing it has not drawn where the user can see it: a
/// request nobody was shown within ten seconds of its arrival is refused as
/// unattended, and a word that comes later than that is refused here.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_request_shown(native: tauri::State<'_, Arc<NativeHandle>>, row: i64) -> Result<(), AppError> {
    request_shown(&native, row)
}

/// The user's answer to the request `row`, from their click on it:
/// `answer_json` is the answer in the shape the request's kind takes
/// (a decision, a grant of permissions with its scope, or the answers to
/// its questions). It counts only for a request that waits and was said to
/// be shown, and only when the request itself allows it; otherwise nothing
/// is sent and the request waits on. The first answer settles a request.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_request_answer(native: tauri::State<'_, Arc<NativeHandle>>, row: i64, answer_json: String) -> Result<(), AppError> {
    request_answer(&native, row, &answer_json)
}

/// Stop the turn: ask Codex to interrupt `turn` of `conversation`, as the
/// window showed them. Nothing is done when that is not the turn that runs.
/// An answer without an error says that Codex was asked; that the turn
/// ended is said by the turn's own end, in what the Driver did. A command
/// the Driver's shell had started may run on.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_interrupt(native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: String, turn: String) -> Result<(), AppError> {
    interrupt(&native, &project, &conversation, &turn).await
}

/// End the conversation: `conversation`'s Codex process is told to end,
/// with what hangs under it. Nothing is done when that is not the
/// conversation that is there. The next message begins a new conversation.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_end(native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: String) -> Result<(), AppError> {
    end(&native, &project, &conversation).await
}

/// What the Codex process of `conversation` last wrote to its error output,
/// when it has ended and wrote something: `null` otherwise. It is Codex's
/// own text and can hold anything; it is given to the user who asks for it,
/// and is kept in memory only.
#[tauri::command]
#[specta::specta]
pub async fn native_driver_last_words(native: tauri::State<'_, Arc<NativeHandle>>, project: String, conversation: String) -> Result<Option<String>, AppError> {
    last_words(&native, &project, &conversation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::driver::keep::{Delivery, RunningTurn};
    use crate::native::driver::memory::{Channel, Speaker};
    use serde_json::json;

    fn thread() -> Thread {
        Thread {
            id: "thr_1".into(),
            model: json!("gpt-6-astra"),
            model_provider: json!("openai"),
            approval_policy: json!("on-request"),
            approvals_reviewer: Value::Null,
            sandbox: json!({"type": "workspaceWrite", "networkAccess": false}),
            cwd: json!("/repo"),
            reasoning_effort: Value::Null,
        }
    }

    /// A message that was taken in, and a saved turn, in the words the
    /// window reads.
    #[test]
    fn a_message_and_a_saved_turn_are_passed_on_in_words() {
        let said = DriverSaidView::from(Said { turn: 7, conversation: "c0123456789ab".into(), delivery: Delivery::Waiting, already: false });
        assert_eq!(serde_json::to_value(&said).unwrap(), json!({"turn": 7, "conversation": "c0123456789ab", "delivery": "waiting", "already": false}));
        for (delivery, word) in [(Delivery::Waiting, "waiting"), (Delivery::Handing, "handing"), (Delivery::Submitted, "submitted"), (Delivery::NotSent, "not_sent"), (Delivery::Unknown, "unknown")] {
            assert_eq!(DriverSaidView::from(Said { turn: 1, conversation: "c".into(), delivery, already: true }).delivery, word);
        }

        let row = TurnRow {
            id: 3,
            at: "2026-11-13T04:00:00.000Z".into(),
            from: Speaker::User,
            over: Channel::Chat,
            text: "What is open?".into(),
            cut: false,
            conversation: Some("c0123456789ab".into()),
            opened: true,
            turn_id: Some("t1".into()),
            phase: None,
            delivery: Some(Delivery::Handing),
            delivery_note: Some("bot-hq ended first".into()),
            left: true,
        };
        assert_eq!(
            serde_json::to_value(DriverTurnView::from(row.clone())).unwrap(),
            json!({"id": 3, "at": "2026-11-13T04:00:00.000Z", "from": "user", "over": "chat", "text": "What is open?", "cut": false, "conversation": "c0123456789ab", "opened": true,
                "turn_id": "t1", "phase": null, "delivery": "handing", "delivery_note": "bot-hq ended first", "left": true})
        );
        // Who said it is passed on as it was read: a label this build does not know stays unknown.
        for (from, word) in [(Speaker::User, "user"), (Speaker::Driver, "driver"), (Speaker::Automated, "automated"), (Speaker::Unknown, "unknown")] {
            assert_eq!(DriverTurnView::from(TurnRow { from, ..row.clone() }).from, word);
        }
        let heard = DriverTurnView::from(TurnRow { from: Speaker::Driver, over: Channel::Voice, phase: Some("final_answer".into()), delivery: None, delivery_note: None, left: false, ..row });
        assert_eq!((heard.over.as_str(), heard.phase.as_deref(), heard.delivery, heard.left), ("voice", Some("final_answer"), None, false));
    }

    /// Where the Driver stands, each way under a word of its own, with
    /// what goes with it and nothing else.
    #[test]
    fn where_the_driver_stands_is_said_in_one_word_with_what_goes_with_it() {
        let view = |standing: Standing| serde_json::to_value(DriverStandingView::from(&standing)).unwrap();
        let empty = json!({"kind": "absent", "why": null, "held_up": null, "exit": null, "under_it": null, "thread": null});
        assert_eq!(view(Standing::Absent), empty);
        assert_eq!(view(Standing::Starting)["kind"], "starting");

        let running = view(Standing::Running(thread()));
        assert_eq!(running["kind"], "running");
        // What Codex reported: a text as it is, an object as JSON, and nothing for what it did not report.
        assert_eq!(
            running["thread"],
            json!({"id": "thr_1", "model": "gpt-6-astra", "model_provider": "openai", "approval_policy": "on-request", "approvals_reviewer": null,
                "sandbox": r#"{"networkAccess":false,"type":"workspaceWrite"}"#, "cwd": "/repo", "reasoning_effort": null})
        );

        let ending = view(Standing::Ending { why: "you ended the conversation".into(), held_up: Some("its process has not ended".into()) });
        assert_eq!((&ending["kind"], &ending["why"], &ending["held_up"], &ending["thread"]), (&json!("ending"), &json!("you ended the conversation"), &json!("its process has not ended"), &Value::Null));

        let ended = view(Standing::Ended { why: "you ended the conversation".into(), exit: "it was ended from outside (signal 9)".into(), under_it: UnderIt::ToldToEnd { many: 2, still_there: 1 } });
        assert_eq!((&ended["kind"], &ended["exit"]), (&json!("ended"), &json!("it was ended from outside (signal 9)")));
        assert_eq!(ended["under_it"], "what hung under it (2) was told to end as well; 1 of it was still there when the process's own end was seen");

        let not_started = view(Standing::NotStarted { why: "there is no codex to start".into() });
        assert_eq!((&not_started["kind"], &not_started["why"], &not_started["exit"]), (&json!("not_started"), &json!("there is no codex to start"), &Value::Null));
        let lost = view(Standing::Lost { why: "its work broke off".into() });
        assert_eq!((&lost["kind"], &lost["why"]), (&json!("lost"), &json!("its work broke off")));
    }

    /// What became of what hung under a process: only what was done and
    /// seen. Nothing is called ended that was only told to end.
    #[test]
    fn what_hung_under_a_process_is_told_as_far_as_it_was_seen() {
        assert_eq!(under_it(&UnderIt::ToldToEnd { many: 0, still_there: 0 }), "nothing was found under it");
        let all_gone = under_it(&UnderIt::ToldToEnd { many: 3, still_there: 0 });
        assert!(all_gone.contains("(3)") && all_gone.contains("none of it was still there"), "{all_gone}");
        let one_left = under_it(&UnderIt::ToldToEnd { many: 3, still_there: 1 });
        assert!(one_left.contains("(3)") && one_left.contains("1 of it was still there"), "{one_left}");
        let unlisted = under_it(&UnderIt::NotListed("ps could not be run".into()));
        assert!(unlisted.contains("could not be listed (ps could not be run)") && unlisted.contains("only the process itself"), "{unlisted}");
        assert_eq!(under_it(&UnderIt::NotLookedFor), "it ended by itself: nothing under it was looked for");
    }

    fn record(row: i64, state: &str, answer: Option<&str>, sent: Option<&str>, held: bool) -> Record {
        Record {
            row,
            method: "item/commandExecution/requestApproval".into(),
            body: r#"{"command":"git push"}"#.into(),
            state: state.into(),
            answer: answer.map(str::to_string),
            sent: sent.map(str::to_string),
            created_at: "then".into(),
            shown_at: Some("shown".into()),
            answered_at: Some("later".into()),
            held,
        }
    }

    /// A row as a record: what the user answered apart from why there is
    /// no answer of theirs, and its standing in the record's own words. A
    /// row that still waits and is held by a live request is no record.
    #[test]
    fn a_row_is_a_record_only_once_it_waits_no_more() {
        assert_eq!(record_view(record(1, "pending", None, None, true)), None, "a request that waits was given as a record");

        let left = record_view(record(2, "pending", None, None, false)).expect("a row that nothing holds");
        assert_eq!(left.standing, record(2, "pending", None, None, false).standing());
        assert!(left.standing.starts_with("Not on record"), "{}", left.standing);
        assert_eq!((left.answer_json, left.why), (None, None));

        let answered = record_view(record(3, "answered_by_user", Some(r#"{"decision":"accept"}"#), Some("queued"), false)).unwrap();
        assert_eq!(
            serde_json::to_value(&answered).unwrap(),
            json!({"row": 3, "method": "item/commandExecution/requestApproval", "body_json": r#"{"command":"git push"}"#, "standing": "Answered by you; your answer was queued for Codex",
                "answer_json": r#"{"decision":"accept"}"#, "why": null, "at": "then", "answered_at": "later"})
        );
        // An answer that is being sent is still held by its request, and is a record all the same.
        let sending = record_view(record(4, "answered_by_user", Some("{}"), Some("sending"), true)).unwrap();
        assert_eq!(sending.standing, "Answered by you; your answer is being sent to Codex");

        // Every other row's word is why there is no answer of the user's: never an answer.
        for state in ["refused_unattended", "unsupported", "withdrawn"] {
            let view = record_view(record(5, state, Some("Codex cleared the request before it was answered"), None, false)).unwrap();
            assert_eq!((view.answer_json.as_deref(), view.why.as_deref()), (None, Some("Codex cleared the request before it was answered")), "{state}");
        }
    }

    /// The panel's whole reading: what the keeper shows, the requests that
    /// wait, and the records. Records that could not be read take nothing
    /// from the rest: the panel is told why it has none.
    #[test]
    fn a_drivers_status_is_put_together_from_its_three_sources() {
        let shown = StatusView {
            conversation: Some("c0123456789ab".into()),
            standing: Standing::Running(thread()),
            turn: Some(RunningTurn { id: "t1".into(), since: "2026-11-13T04:00:00.000Z".into() }),
            waiting: 2,
            generation: 3,
            broken_work: 1,
            trouble: Some(Trouble { count: 2, last: "a message of the Driver's could not be saved".into(), at: "t".into() }),
            activity: vec![Activity { seq: 9, at: "t".into(), kind: "tool", item: Some("item-1".into()), over: true, after_turn: Some(4), title: "tasks_list".into(), detail: "{}".into() }],
            activity_dropped: 5,
            other_threads: 6,
            has_last_words: true,
        };
        let waiting = vec![PendingView { row: 11, method: "item/fileChange/requestApproval".into(), body: json!({"reason": null, "itemId": "item_2"}), shown: true }];
        let records = vec![record(11, "pending", None, None, true), record(10, "withdrawn", Some("you ended the conversation"), None, false)];
        let requests_trouble = Some(Trouble { count: 1, last: "a request could not be written down".into(), at: "t2".into() });
        let view = serde_json::to_value(status_view(shown.clone(), waiting.clone(), Ok(records), requests_trouble)).unwrap();
        assert_eq!(
            view,
            json!({
                "conversation": "c0123456789ab",
                "standing": serde_json::to_value(DriverStandingView::from(&Standing::Running(thread()))).unwrap(),
                "turn": {"id": "t1", "since": "2026-11-13T04:00:00.000Z"},
                "waiting": 2,
                "generation": 3,
                "broken_work": 1,
                "trouble": {"count": 2, "last": "a message of the Driver's could not be saved", "at": "t"},
                "requests_trouble": {"count": 1, "last": "a request could not be written down", "at": "t2"},
                "activity": [{"seq": 9, "at": "t", "kind": "tool", "item": "item-1", "over": true, "after_turn": 4, "title": "tasks_list", "detail": "{}"}],
                "activity_dropped": 5,
                "other_threads": 6,
                "has_last_words": true,
                // The request as Codex sent it, as JSON text; and the one record, for the row that waits is none.
                "requests": [{"row": 11, "method": "item/fileChange/requestApproval", "body_json": r#"{"itemId":"item_2","reason":null}"#, "shown": true}],
                "records": [{"row": 10, "method": "item/commandExecution/requestApproval", "body_json": r#"{"command":"git push"}"#, "standing": "Withdrawn", "answer_json": null,
                    "why": "you ended the conversation", "at": "then", "answered_at": "later"}],
                "records_problem": null,
                "message_chars": 100_000,
            })
        );

        let unread = status_view(shown, waiting, Err("the Driver's requests changed while their records were read".into()), None);
        assert_eq!((unread.requests.len(), unread.records.len(), unread.records_problem.as_deref()), (1, 0, Some("the Driver's requests changed while their records were read")));
    }

    /// A refusal comes back in words, as a conflict: the word did nothing.
    /// Only an answer the request does not allow is the window's own
    /// mistake.
    #[test]
    fn a_refusal_says_that_nothing_was_done() {
        assert!(matches!(refused(Refused("that conversation has ended: the message was not saved or sent.".into())), AppError::Conflict(said) if said.contains("has ended")));
        // A word whose keeper went away without answering was not refused: it is not a conflict.
        let unanswered = Refused("It is not known whether this was done: the Driver's keeper went away before it answered".into());
        assert!(unanswered.is_unknown(), "the keeper's word for an unanswered ask has changed: this test no longer shows its mapping");
        assert!(matches!(refused(unanswered), AppError::Internal(said) if said.contains("not known")));
        for refusal in [Refusal::NotWaiting, Refusal::NotShown, Refusal::TooLate] {
            let said = match not_taken(refusal.clone()) {
                AppError::Conflict(said) => said,
                other => panic!("{refusal:?} came back as {other:?}"),
            };
            assert!(said.contains("Nothing was done") || said.contains("nothing was answered"), "{refusal:?}: {said}");
        }
        assert!(matches!(not_taken(Refusal::TooLate), AppError::Conflict(said) if said.contains("unattended")));
        assert!(matches!(not_taken(Refusal::Invalid("the decision is none it offers".into())), AppError::Validation(said) if said.contains("the decision is none it offers") && said.contains("waits on")));
    }

    /// Each change of a project's Driver is passed on to the window once,
    /// under its project; more changes than were kept become one "of any
    /// project"; and the passing on ends with what it listens to.
    #[tokio::test]
    async fn what_changes_of_a_driver_is_passed_on_to_the_window() {
        let (said, changes) = broadcast::channel::<keep::Changed>(2);
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let passing_on = forward_driver(changes, |change| change.project, {
            let heard = Arc::clone(&heard);
            move |change| heard.lock().unwrap().push(change)
        });
        let settled = |want: usize| {
            let heard = Arc::clone(&heard);
            async move {
                let began = std::time::Instant::now();
                while heard.lock().unwrap().len() < want {
                    assert!(began.elapsed() < std::time::Duration::from_secs(5), "only {:?} was passed on", heard.lock().unwrap());
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
        };
        said.send(keep::Changed { project: "pilot".into() }).unwrap();
        settled(1).await;
        assert_eq!(*heard.lock().unwrap(), [NativeDriverChanged { project: Some("pilot".into()) }]);
        assert_eq!(NativeDriverChanged::EVENT_NAME, "native:driver");

        heard.lock().unwrap().clear();
        for project in ["a", "b", "c"] {
            said.send(keep::Changed { project: project.into() }).unwrap();
        }
        settled(3).await;
        let passed: Vec<Option<String>> = heard.lock().unwrap().iter().map(|change| change.project.clone()).collect();
        assert_eq!(passed, [None, Some("b".to_string()), Some("c".to_string())]);

        drop(said);
        tokio::time::timeout(std::time::Duration::from_secs(5), passing_on).await.expect("the passing on went on after the Drivers were gone").unwrap();
    }

    /// Both kinds of change reach the window under the one event: of a
    /// Driver itself, and of the requests Codex puts to it.
    #[tokio::test]
    async fn a_drivers_own_changes_and_its_requests_changes_are_one_event() {
        use crate::native::driver::requests::Changed as RequestChanged;
        let (driver_said, driver_changes) = broadcast::channel::<keep::Changed>(8);
        let (request_said, request_changes) = broadcast::channel::<RequestChanged>(8);
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        forward_driver_changes((driver_changes, request_changes), {
            let heard = Arc::clone(&heard);
            move |change| heard.lock().unwrap().push(change.project)
        });
        driver_said.send(keep::Changed { project: "pilot".into() }).unwrap();
        request_said.send(RequestChanged { project: "other".into() }).unwrap();
        let began = std::time::Instant::now();
        while heard.lock().unwrap().len() < 2 {
            assert!(began.elapsed() < std::time::Duration::from_secs(5), "only {:?} was passed on", heard.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let mut passed = heard.lock().unwrap().clone();
        passed.sort();
        assert_eq!(passed, [Some("other".to_string()), Some("pilot".to_string())]);
    }
}
