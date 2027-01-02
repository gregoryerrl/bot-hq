//! A delegated controller's way into the native planner: `app_control`,
//! action `native`. Who may call it is settled before anything here runs
//! (`application_control::app_control`: the `control_bot_hq` grant in the
//! participant's snapshot AND its live role, the caller not paused). A
//! change is admitted once more, immediately before the area is asked
//! (`authorize_control_effect`), so that the user's Pause and a revoked
//! grant win over a call that was already on its way.
//!
//! The area is asked as [`Actor::Controller`]: with the user's own powers,
//! and written down there under the word `driver`, never as the user's. The
//! area's records do not tell one controller from another, or from the
//! project Driver of earlier builds. That is this side's to say: every call
//! has its row in `application_control_audit` (who, `native_<operation>`),
//! and a change's row names what it made in the area (the operation's id,
//! the message's tag, the start request), so a row of the planner's can be
//! traced to the controller that asked for it.
//!
//! What a task's files and sessions say is read through the task tools
//! (`native::tools::TaskTools`): bounded answers, files "not for an agent's
//! eyes" withheld, credentials taken out, a receipt from a read before a
//! revision. One set of tools is kept for each controller participant and
//! project, so that a receipt lives from the read to the write.
use super::refused_accounts::Picked;
use super::*;
use crate::native::area::NativeHandle;
use crate::native::asked::StillMay;
use crate::native::library::Library;
use crate::native::runner::Actor;
use crate::native::tools::{ForController, TaskTools};
use crate::storage::{AuditedDirection, ControlActor};
use crate::tauri_cmd::native::{health_now, ReportView, SentAgainView};
use anyhow::Context;
use serde_json::{json, Map, Value};
use std::path::Path;

/// How an operation is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// It changes nothing: no ticket.
    Read,
    /// It can change something: admitted immediately before it is asked.
    Change,
}

/// Whether the task tools answer it, or this file does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Tools,
    Here,
}

/// Every operation there is: its name, the name of its audit row, what it
/// is, and who answers it. A name that is not here is refused.
const OPERATIONS: &[(&str, &str, Kind, By)] = &[
    ("health", "native_health", Kind::Read, By::Here),
    ("projects", "native_projects", Kind::Read, By::Here),
    ("tasks_list", "native_tasks_list", Kind::Read, By::Tools),
    ("task_read", "native_task_read", Kind::Read, By::Tools),
    ("task_report", "native_task_report", Kind::Read, By::Tools),
    ("task_write", "native_task_write", Kind::Change, By::Tools),
    ("task_mark", "native_task_mark", Kind::Change, By::Tools),
    ("task_archive", "native_task_archive", Kind::Change, By::Tools),
    ("task_restore", "native_task_restore", Kind::Change, By::Tools),
    ("task_start", "native_task_start", Kind::Change, By::Tools),
    ("task_start_withdraw", "native_task_start_withdraw", Kind::Change, By::Tools),
    ("task_follow_up", "native_task_follow_up", Kind::Change, By::Tools),
    ("tasks_pause", "native_tasks_pause", Kind::Change, By::Tools),
    ("tasks_resume", "native_tasks_resume", Kind::Change, By::Tools),
    ("task_deliver_now", "native_task_deliver_now", Kind::Change, By::Here),
    ("task_stop", "native_task_stop", Kind::Change, By::Here),
    ("task_hold", "native_task_hold", Kind::Change, By::Here),
    ("task_release", "native_task_release", Kind::Change, By::Here),
    ("task_commit", "native_task_commit", Kind::Change, By::Here),
    ("task_remove", "native_task_remove", Kind::Change, By::Here),
    ("review_start", "native_review_start", Kind::Change, By::Here),
    ("review_read", "native_review_read", Kind::Read, By::Here),
    ("review_deliver", "native_review_deliver", Kind::Change, By::Here),
    ("message_send_again", "native_message_send_again", Kind::Change, By::Here),
    ("message_cancel", "native_message_cancel", Kind::Change, By::Here),
    ("pause_all", "native_pause_all", Kind::Change, By::Here),
    ("resume_all", "native_resume_all", Kind::Change, By::Here),
    ("project_register", "native_project_register", Kind::Change, By::Here),
    ("project_enable", "native_project_enable", Kind::Change, By::Here),
    ("project_set_limit", "native_project_set_limit", Kind::Change, By::Here),
    ("project_set_git_rule", "native_project_set_git_rule", Kind::Change, By::Here),
    ("project_look", "native_project_look", Kind::Change, By::Here),
    ("terminal_open", "native_terminal_open", Kind::Change, By::Here),
    ("terminal_read", "native_terminal_read", Kind::Read, By::Here),
    ("terminal_type", "native_terminal_type", Kind::Change, By::Here),
    ("terminal_close", "native_terminal_close", Kind::Change, By::Here),
    ("setup_open", "native_setup_open", Kind::Change, By::Here),
    ("setup_read", "native_setup_read", Kind::Read, By::Here),
    ("setup_type", "native_setup_type", Kind::Change, By::Here),
    ("setup_close", "native_setup_close", Kind::Change, By::Here),
];

/// How much of a terminal a read shows: lines when none are asked for, the
/// most lines, and the most bytes (the newest are kept).
const SCREEN_LINES: usize = 60;
const SCREEN_MOST_LINES: usize = 400;
const SCREEN_BYTES: usize = 16 * 1024;
/// How long a typing waits for what the terminal prints back: until it has
/// been quiet this long, and at most this long in all.
const QUIET: std::time::Duration = std::time::Duration::from_millis(500);
const SETTLE_MOST: std::time::Duration = std::time::Duration::from_secs(4);
/// How long a controller's checkout-setup terminal is kept alive: it is ended
/// half a minute after the last sign of whoever opened it, and a controller
/// thinks longer than that between two calls.
const SETUP_KEPT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// The most a typing may hold.
const TYPED_BYTES: usize = 4_000;

/// The end of what a terminal shows, as its screen shows it
/// (`term_text::render_screen`: the cursor's moves are followed, so a prompt
/// that redraws in place reads as it stands, with its mark on the choice it
/// is on), and where the output that screen is made of ends.
///
/// Both are of ONE look at the terminal (`SessionTerminal::shown`, under
/// one lock): a typing that names this end is refused when the terminal has
/// printed anything since, so the screen a caller answers is the screen
/// that was shown. Read one after the other, a redraw between the two would
/// pair an old screen with a newer end, and a key could then answer a
/// choice its sender never saw (EYES-2 a24bae1b).
fn screen(term: &crate::core::terminal::SessionTerminal, lines: Option<i64>) -> (String, u64) {
    let shown = term.shown();
    (screen_of(&shown.snapshot, shown.cols, shown.rows, lines), shown.end)
}

fn screen_of(bytes: &[u8], cols: u16, rows: u16, lines: Option<i64>) -> String {
    let text = crate::core::term_text::render_screen(bytes, cols, rows);
    let many = lines.map_or(SCREEN_LINES, |lines| usize::try_from(lines).unwrap_or(1).clamp(1, SCREEN_MOST_LINES));
    let all: Vec<&str> = text.lines().collect();
    let tail = all[all.len().saturating_sub(many)..].join("\n");
    if tail.len() <= SCREEN_BYTES {
        return tail;
    }
    tail[crate::text::ceil_char_boundary(&tail, tail.len() - SCREEN_BYTES)..].to_string()
}

/// What a typing sends: `text` as it is (no line end is added), then each of
/// `keys` by its name. With it, what the audit and a repeat keep of it: how
/// many bytes of text and which keys, never the text itself. A prompt can
/// hide what is typed at it (a password, a token), and a record must not
/// keep what the terminal would not show (EYES-2 6febc49d).
fn keystrokes(args: &mut Map<String, Value>) -> Result<(Vec<u8>, String)> {
    let text = match args.remove("text") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text,
        Some(_) => anyhow::bail!("`text` is text"),
    };
    let keys = match args.remove("keys") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(keys)) => keys,
        Some(_) => anyhow::bail!("`keys` is a list of key names"),
    };
    anyhow::ensure!(!text.is_empty() || !keys.is_empty(), "`text`, `keys`, or both are needed");
    anyhow::ensure!(text.len() <= TYPED_BYTES, "`text` is at most {TYPED_BYTES} bytes");
    let mut bytes = text.clone().into_bytes();
    let mut named = Vec::new();
    for key in &keys {
        let name = key.as_str().context("a key is named in text")?;
        bytes.extend_from_slice(match name {
            "enter" => b"\r",
            "esc" => b"\x1b",
            "tab" => b"\t",
            "shift-tab" => b"\x1b[Z",
            "up" => b"\x1b[A",
            "down" => b"\x1b[B",
            "right" => b"\x1b[C",
            "left" => b"\x1b[D",
            "backspace" => b"\x7f",
            "space" => b" ",
            "ctrl-c" => b"\x03",
            "ctrl-d" => b"\x04",
            other => anyhow::bail!("there is no key `{}`: enter, esc, tab, shift-tab, up, down, left, right, backspace, space, ctrl-c, ctrl-d", &other[..crate::text::floor_char_boundary(other, 20)]),
        });
        named.push(name);
    }
    let kept = format!("{} bytes of text{}", text.len(), if named.is_empty() { String::new() } else { format!(" + keys {}", named.join(" ")) });
    Ok((bytes, kept))
}

/// Wait for a terminal to have printed what it prints after a typing: until
/// it has been quiet for [`QUIET`] after something came, and never longer
/// than [`SETTLE_MOST`].
async fn settled(term: &crate::core::terminal::SessionTerminal, from: u64) {
    let began = tokio::time::Instant::now();
    let (mut seen, mut quiet_since) = (term.current_offset(), began);
    while began.elapsed() < SETTLE_MOST {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let now = term.current_offset();
        if now != seen {
            (seen, quiet_since) = (now, tokio::time::Instant::now());
        } else if quiet_since.elapsed() >= QUIET && (now != from || began.elapsed() >= QUIET * 3) {
            break;
        }
    }
}

/// Which terminal a typing is for, as the caller read it: the terminal's own
/// number (`terminal`, from the open or the read it follows), and, when the
/// caller wants that too, how much the terminal had printed then (`at`).
struct Read {
    terminal: u64,
    at: Option<u64>,
}

impl Read {
    fn of(args: &mut Map<String, Value>) -> Result<Self> {
        let terminal = whole(args, "terminal")?.context("`terminal` is needed: the terminal's number, as the open or the read you are answering gave it. What is typed goes to that terminal and to no other")?;
        let at = match args.remove("at") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().context("`at` is the `end` a read gave")?),
        };
        Ok(Self { terminal: u64::try_from(terminal).unwrap_or(0), at })
    }
}

/// Type into the terminal the caller read, and show what it shows
/// afterwards. A terminal that has taken another's place under the same key
/// (the window closed the task's terminal and opened it again) has another
/// number, and is not typed into: a key meant for one prompt must not answer
/// another (EYES-2 f1fcaa88). Asked again whether the controller may,
/// immediately before the bytes go.
async fn typed(term: &crate::core::terminal::SessionTerminal, read: &Read, bytes: &[u8]) -> Result<(String, u64)> {
    anyhow::ensure!(term.id() == read.terminal, "terminal {} is no longer the one that is open (it is {} now): nothing was typed. Read it, then type for the terminal that read names", read.terminal, term.id());
    anyhow::ensure!(!term.is_dead(), "the terminal has ended: nothing was typed");
    crate::native::asked::still().await?;
    let from = term.current_offset();
    if let Some(at) = read.at {
        anyhow::ensure!(from == at, "the terminal has printed more since that read (it is at {from}, the read ended at {at}): nothing was typed. Read it again");
    }
    term.write_input(bytes)?;
    settled(term, from).await;
    Ok(screen(term, None))
}

pub(super) fn change_audit_names() -> impl Iterator<Item = &'static str> {
    OPERATIONS.iter().filter_map(|(_, name, kind, _)| (*kind == Kind::Change).then_some(*name))
}

/// The audit row's name for a request that names no operation there is.
const UNKNOWN: &str = "native_unknown";

fn operation_of(request: &Value) -> Option<&'static (&'static str, &'static str, Kind, By)> {
    let named = request.get("operation")?.as_str()?;
    OPERATIONS.iter().find(|one| one.0 == named)
}

/// The name of a request's audit row.
pub(super) fn audit_name(request: &Value) -> &'static str {
    operation_of(request).map_or(UNKNOWN, |one| one.1)
}

/// Whether a request can change something: it then needs a ticket.
pub(super) fn changes(request: &Value) -> bool {
    operation_of(request).is_some_and(|one| one.2 == Kind::Change)
}

/// The operations by name, for a refusal that says what there is.
fn names() -> String {
    OPERATIONS.iter().map(|one| one.0).collect::<Vec<_>>().join(", ")
}

/// A field of the request that has to be there, as text.
fn text(args: &mut Map<String, Value>, name: &str) -> Result<String> {
    match args.remove(name) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text),
        Some(Value::String(_)) | None | Some(Value::Null) => anyhow::bail!("`{name}` is needed"),
        Some(_) => anyhow::bail!("`{name}` is text"),
    }
}

/// A whole number of the request, when it is there.
fn whole(args: &mut Map<String, Value>, name: &str) -> Result<Option<i64>> {
    match args.remove(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(value.as_i64().filter(|number| *number >= 1).with_context(|| format!("`{name}` is a whole number from 1"))?)),
    }
}

fn needed(args: &mut Map<String, Value>, name: &str) -> Result<i64> {
    whole(args, name)?.with_context(|| format!("`{name}` is needed"))
}

/// What a review's target may be.
const TARGET_SHAPES: &str = "`target` is {\"kind\": \"range\", \"base\", \"head\"} (revisions of the project's native clone), {\"kind\": \"run\", \"task\", \"run\"} (what the run committed on its branch since it branched) or {\"kind\": \"file\", \"path\", \"rev\"?} (one file read whole)";

/// What a review's answer means.
const REVIEW_MEANS: &str = "A review on call: a reviewer model read the pinned commits in a read-only copy and answered findings bot-hq checked (each names a file, a side and lines of that copy; anchored false: outside the change). state: queued, preparing, dispatching, running, stopping, then completed, invalid_output (raw kept), snapshot_altered (the reviewer's copy changed: never delivered), failed, timed_out, interrupted or cancelled. native_review_done is journaled at its end. A review carries no merge or publication authority.";

/// The most of an open review's error that a read shows, as a reply is written.
const OPEN_ERROR_BYTES: usize = 200;

/// `answer` about a review with its `read`, and with the explanation once the
/// review has ended: an open one's read is short (`Runner::review_read`). Its
/// caller polls, and a daemon's error can have 256 KiB: only the start is
/// shown, with how long the whole is. The error is masked before it is cut: of
/// an address across the cut a half would stay that no mask knows. It is not
/// masked again (`account_mask::masked_review`).
fn with_review(mut answer: Value, mut read: Value, mask: &super::account_mask::AccountMask) -> Value {
    if read.get("ended_at").is_some() {
        answer["means"] = json!(REVIEW_MEANS);
    } else if let Some(error) = read["error"].as_str() {
        let error = mask.string(error).unwrap_or_else(|| error.to_string());
        let start = crate::native::tools::fit(&error, OPEN_ERROR_BYTES);
        let cut = (start.len() < error.len()).then(|| format!("{start}… [cut: {} bytes in all]", error.len()));
        read["error"] = json!(cut.unwrap_or(error));
    }
    answer["read"] = read;
    answer
}

/// Whether `request` answers with a review as [`with_review`] shows it.
pub(super) fn answers_a_review(request: &Value) -> bool {
    matches!(request["operation"].as_str(), Some("review_start" | "review_read"))
}

/// How long a call waits for a review to end: 0 (the default) to 110 000 ms.
fn wait_ms(args: &mut Map<String, Value>) -> Result<u64> {
    match args.remove("wait_ms") {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().filter(|ms| *ms <= 110_000).context("`wait_ms` is a whole number from 0 to 110000"),
    }
}

/// Nothing may be left of a request once its operation has taken what it
/// knows: a field that is not the operation's is a mistake to say, never
/// something to pass over.
fn nothing_left(args: &Map<String, Value>, operation: &str) -> Result<()> {
    if let Some(name) = args.keys().next() {
        anyhow::bail!("`{name}` is no field of {operation}");
    }
    Ok(())
}

/// What a change came to in the area, picked out of its answer for the
/// audit row: the ids by which the planner's own rows are found, and the
/// words that say whether it was done (an operation's `state` and `code`,
/// the tools' `did`, and the like), with the start of what was said of it.
/// An answer is no proof that a change was made: a stop that was not
/// confirmed and a removal that was refused are answers too, and a repeat
/// under the request's id has to say the same as the first call did
/// (EYES-2 a3b745e2). What the request itself named stands; the first of a
/// word that is found is kept, the answer's own before what it holds.
fn made(answer: &Value, into: &mut Map<String, Value>) {
    let Some(object) = answer.as_object() else { return };
    for (key, value) in object {
        match key.as_str() {
            "op" | "run" | "tag" | "request" | "task" | "number" | "view" | "terminal" | "commit" | "hash" | "review" if value.is_i64() || value.is_u64() || value.is_string() => {
                into.entry(key.clone()).or_insert_with(|| value.clone());
            }
            "state" | "code" | "outcome" | "status" | "typed" | "attempt" if value.is_string() => {
                into.entry(key.clone()).or_insert_with(|| value.clone());
            }
            "did" | "dropped" | "hold" | "saved" | "withdrawn" | "registered" | "enabled" | "resumed" | "paused" | "changed" | "every_session_seen_stopped" | "opened" | "closed" if value.is_boolean() => {
                into.entry(key.clone()).or_insert_with(|| value.clone());
            }
            "text" => {
                if let Some(text) = value.as_str() {
                    into.entry("said".to_string()).or_insert_with(|| json!(&text[..crate::text::floor_char_boundary(text, 400)]));
                }
            }
            _ => {}
        }
    }
    // After the answer's own words: what it holds of an operation.
    for inner in ["answer", "report", "sent_again", "commit"] {
        if let Some(inner) = object.get(inner) {
            made(inner, into);
        }
    }
}

/// Whether a call's record says that the change was made: the tools' own
/// word first, then a message sent again, then an operation's state, then a
/// message dropped. A record with none of them is of an operation that
/// answers only when it has done what was asked. A `task_write` of what the
/// task's file holds already is answered as done and has written nothing.
fn was_made(recorded: &Value) -> bool {
    if recorded["saved"] == false {
        return false;
    }
    if let Some(did) = recorded["did"].as_bool() {
        return did;
    }
    // A message sent again (`sent_again`): `queued` is the message waiting anew; `run_over` is none.
    if matches!(recorded["operation"].as_str(), Some("message_send_again")) {
        return recorded["outcome"] == "queued";
    }
    // An operation's state; a host-run commit's own word for one made is `committed`.
    if let Some(state) = recorded["state"].as_str() {
        return state == "succeeded" || state == "committed";
    }
    // A message dropped, a terminal opened or closed: each says so itself.
    ["dropped", "opened", "closed"].iter().find_map(|word| recorded[*word].as_bool()).unwrap_or(true)
}

/// The audit names of the changes that direct a planner task: its brief, its
/// start, and what is said to it. A hold directs nobody, as with a session.
const DIRECTS_A_TASK: [&str; 4] = ["native_task_write", "native_task_start", "native_task_follow_up", "native_review_deliver"];

/// The Driver each planner task stands under in Relay's radio, where that is
/// the one that directed it last: (project, task, the Driver's session), for
/// a Driver whose session is open and holds control still. Another task is
/// not in it and stands by its project.
pub async fn task_drivers(storage: &Storage) -> Result<Vec<(String, i64, String)>> {
    Ok(last_directed(storage.audited_directions(&DIRECTS_A_TASK).await?))
}

/// [`task_drivers`] of the audit's rows, the newest first. Of a row nothing is
/// taken but the project and the task's id. A refusal and a repeat under a
/// request_id already used are written down as `ok` too, and direct nothing.
fn last_directed(rows: Vec<AuditedDirection>) -> Vec<(String, i64, String)> {
    let mut seen = std::collections::BTreeMap::new();
    for row in rows {
        let Ok(recorded) = serde_json::from_str::<Value>(&row.detail) else { continue };
        let (Some(project), Some(task)) = (recorded["project"].as_str(), recorded["task"].as_i64()) else { continue };
        if was_made(&recorded) && recorded.get("repeat_of").is_none() {
            seen.entry((project.to_owned(), task)).or_insert(row.controls.then_some(row.source_session));
        }
    }
    seen.into_iter().filter_map(|((project, task), driver)| Some((project, task, driver?))).collect()
}

impl SignalingBridge {
    /// Give the bridge the native area's owner, once. Held weakly: the area
    /// is the app's to end.
    pub fn bind_native(self: &Arc<Self>, native: &Arc<NativeHandle>) {
        let _ = self.native.set((Arc::downgrade(native), Arc::downgrade(self)));
    }

    /// Say a native task's counted turn end to whoever listens to the bridge:
    /// the control-event journal keeps it for controllers' watches. It never
    /// waits, and nobody listening is no failure.
    pub fn native_turn_end(&self, seen: crate::native::area::TurnEndSeen) {
        let _ = self.event_tx.send(SignalingEvent::NativeTurnEnd {
            project: seen.project,
            task: seen.task,
            number: seen.number,
            run: seen.run,
            count: seen.count,
            from: seen.from,
            failed: seen.failed,
            first_check: seen.first_check,
        });
    }

    /// Say that the API answers again after a native task's failed turn and
    /// bot-hq may not deliver by itself, for controllers' watches
    /// (`native_api_answers`). It never waits.
    pub fn native_api_answers(&self, seen: crate::native::area::ApiAnswersSeen) {
        let _ = self.event_tx.send(SignalingEvent::NativeApiAnswers {
            project: seen.project,
            task: seen.task,
            number: seen.number,
            run: seen.run,
            failed_at: seen.failed_at,
            checked_at: seen.checked_at,
            model: seen.model,
            because: seen.because,
        });
    }

    pub(super) fn native_owner(&self) -> Result<Arc<NativeHandle>> {
        self.native.get().and_then(|(owner, _)| owner.upgrade()).context("the native planner is not part of this run of bot-hq")
    }

    /// The question a change is asked under: whether the controller that
    /// holds `claim` still holds the grant (its snapshot and its live role),
    /// is the same participant, and has not been paused, cancelled or
    /// replaced since the ticket was made.
    fn native_still_may(&self, claim: &crate::signaling::ControlClaim) -> Result<StillMay> {
        let bridge = self.native.get().and_then(|(_, bridge)| bridge.upgrade()).context("the native planner is not part of this run of bot-hq")?;
        let claim = claim.clone();
        Ok(Arc::new(move || {
            let (bridge, claim) = (Arc::clone(&bridge), claim.clone());
            Box::pin(async move {
                let now = bridge.controller_authority(&claim.actor.session_id, &claim.actor.slug).await?;
                anyhow::ensure!(now == claim.actor, "controller identity changed");
                claim.check(&bridge)
            })
        }))
    }

    /// The tools of one controller for one project: made at its first call,
    /// and kept, for a read's receipt has to be known at the write.
    async fn native_tools(&self, actor: &ControlActor, project: &str, owner: &Arc<NativeHandle>) -> Result<Arc<TaskTools>> {
        let key = (actor.session_id.clone(), actor.participant_id, project.to_string());
        if let Some(tools) = self.native_tools.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
            return Ok(Arc::clone(tools));
        }
        owner.admit()?.board(project).await?.with_context(|| format!("the project `{project}` is not enabled for native tasks (operation `projects` lists those that are; `project_enable` enables one)"))?;
        // The library is the bridge's own guarded one.
        let bridge = self.native.get().and_then(|(_, bridge)| bridge.upgrade()).context("the native planner is not part of this run of bot-hq")?;
        let library = Library::new(bridge);
        let tools = Arc::new(TaskTools::new(project, library, Arc::new(ForController(Arc::clone(owner)))));
        Ok(Arc::clone(self.native_tools.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(key).or_insert(tools)))
    }

    /// One call of `app_control`'s action `native`. `claim` is there for a
    /// change (`changes`), and is checked here immediately before the area
    /// is asked.
    pub(super) async fn control_native(&self, storage: &Storage, actor: &ControlActor, request: Value, claim: Option<&crate::signaling::ControlClaim>, audit: i64) -> Result<Value> {
        let Value::Object(mut args) = request else {
            anyhow::bail!("`request` is an object: {{\"operation\": …, \"project\": …, …}}. The operations: {}", names());
        };
        let named = match args.remove("operation") {
            Some(Value::String(named)) => named,
            _ => anyhow::bail!("`operation` is needed. The operations: {}", names()),
        };
        let &(operation, _, kind, by) = OPERATIONS.iter().find(|one| one.0 == named).with_context(|| format!("there is no native operation `{}`. The operations: {}", &named[..crate::text::floor_char_boundary(&named, 60)], names()))?;
        let owner = self.native_owner()?;
        let may = match kind {
            Kind::Read => None,
            // No ticket, no change: `app_control` makes one for every operation `changes` names.
            Kind::Change => Some(self.native_still_may(claim.context("a native change needs its ticket")?)?),
        };
        let mut detail = Map::new();
        detail.insert("operation".into(), json!(operation));
        // A change may be asked under an id of the caller's own: asked again under it, it is not
        // made again. Only a change takes one; on a read the field is no field of the operation.
        let request_id = match (kind, args.get("request_id")) {
            // A review's request id is the planner's own: a retry that waits another while is the
            // same request, and answers the review as it stands (`review_start`).
            _ if operation == "review_start" => None,
            (Kind::Read, _) | (Kind::Change, None | Some(Value::Null)) => None,
            (Kind::Change, Some(Value::String(id))) if !id.is_empty() && id.len() <= 120 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte)) => Some(id.clone()),
            (Kind::Change, Some(_)) => anyhow::bail!("`request_id` is 1 to 120 characters of letters, digits and - _ . :"),
        };
        if let Some(id) = &request_id {
            args.remove("request_id");
            // What was asked, apart from the id: the same id with something else is another request.
            let asked: std::collections::BTreeMap<&String, &Value> = args.iter().collect();
            let sha = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(&(operation, &asked))?));
            detail.insert("request_id".into(), json!(id));
            detail.insert("request_sha".into(), json!(sha));
        }
        if let Some(may) = &may {
            may().await?;
        }
        if let Some(id) = &request_id {
            // One step for the look and this call's own word: of two calls under one id at once,
            // the second finds the first.
            let _one = self.native_requests.lock().await;
            if let Some((first, outcome, first_detail)) = storage.control_audit_first_under(actor, audit_name(&json!({"operation": operation})), id, audit).await? {
                let first_detail: Value = first_detail.as_deref().and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
                anyhow::ensure!(first_detail["request_sha"] == detail["request_sha"], "`request_id` {id} was used for another {operation} (audit {first}): a request_id names one request. Nothing was done; ask under a new id");
                detail.insert("repeat_of".into(), json!(first));
                let _ = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'").bind(Value::Object(detail).to_string()).bind(audit).execute(storage.pool()).await;
                // What the first call recorded of itself, as it is: its ids and the words of its outcome.
                let mut recorded = first_detail.as_object().cloned().unwrap_or_default();
                for own in ["request_id", "request_sha", "error", "driver_reason", "driver_outcome"] {
                    recorded.remove(own);
                }
                let first_made = (outcome == "ok").then(|| was_made(&first_detail));
                let means = match (outcome.as_str(), first_made) {
                    ("ok", Some(true)) => "This request was asked before under this request_id, and its record says the change was made: it was NOT made again. `first_result` holds the ids of what it made in the planner; read the task for what became of it.",
                    ("ok", _) => "This request was asked before under this request_id and was ANSWERED, but its record does NOT say the change was made (`first_result`: an operation whose state is not `succeeded`, a refusal, or a wait). It was NOT asked again. Read the task and the operation `first_result` names, then ask under a new request_id if it is still wanted.",
                    ("failed", _) => "This request was asked before under this request_id and failed with `error`: it was NOT asked again. If the error says that nothing was changed, ask under a new request_id; otherwise read the task first.",
                    _ => "This request was asked before under this request_id and no end of it is on record: it may be under way still, or bot-hq was stopped while it ran. It was NOT asked again. Read the task to see what became of it before asking under a new request_id.",
                };
                return Ok(json!({"repeated": true, "request_id": id, "first_audit_id": first, "first_outcome": outcome, "first_made": first_made, "first_result": recorded, "error": first_detail.get("error"), "means": means}));
            }
            // This call is the first under its id: said before anything is asked of the area, and
            // not asked at all when that cannot be said.
            sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'").bind(Value::Object(detail.clone()).to_string()).bind(audit).execute(storage.pool()).await.context("the request's id could not be written down: nothing was asked")?;
        }
        let (asked_under, owner_of) = (may.clone(), &owner);
        if let Some(claim) = claim { claim.attempting(); }
        let asking = async move {
            let answered = match by {
                By::Tools => self.native_by_tools(actor, operation, args, owner_of, &mut detail, asked_under.as_ref()).await,
                By::Here => self.native_here(storage, operation, args, owner_of, &mut detail).await,
            };
            (answered, detail)
        };
        // A change is asked under the controller's ticket: admitted here, and again by the area
        // on its way in and each time it has waited for a lock (`native::asked`), so that a
        // Pause, a replaced runtime or a grant taken back during such a wait wins (EYES-2
        // 69ef4cc7).
        let (answered, mut detail) = match &may {
            None => asking.await,
            Some(may) => crate::native::asked::under(Arc::clone(may), asking).await,
        };
        // What was asked and what it made, beside who asked: written whatever the answer was,
        // for a change that failed half-way has its rows in the planner too. A failure's own
        // words are added to this row as its `error` when the audit is finished.
        if let Ok(answer) = &answered {
            made(answer, &mut detail);
        }
        if let Err(failed) = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'").bind(Value::Object(detail).to_string()).bind(audit).execute(storage.pool()).await {
            tracing::warn!(audit, "a native control's audit detail was not written: {failed:#}");
        }
        answered
    }

    /// One task as `since` reads it (B3.3): the planner's own `task_read`,
    /// asked as the controller, read-only and outside any audit of its own.
    pub(super) async fn native_task_for_since(&self, actor: &ControlActor, project: &str, task: i64) -> Result<Value> {
        let owner = self.native_owner()?;
        let mut args = Map::new();
        args.insert("project".into(), json!(project));
        args.insert("task".into(), json!(task));
        self.native_by_tools(actor, "task_read", args, &owner, &mut Map::new(), None).await
    }

    /// An operation the task tools answer, asked as the controller. A
    /// refusal of theirs is an answer here, with `did` false:
    /// it says what the task is and what to do, which an error's one line
    /// would lose (a start that waits for room is one).
    async fn native_by_tools(&self, actor: &ControlActor, operation: &'static str, mut args: Map<String, Value>, owner: &Arc<NativeHandle>, detail: &mut Map<String, Value>, may: Option<&StillMay>) -> Result<Value> {
        let project = text(&mut args, "project")?;
        detail.insert("project".into(), json!(project));
        if let Some(task) = args.get("task").and_then(Value::as_i64) {
            detail.insert("task".into(), json!(task));
        }
        let tools = self.native_tools(actor, &project, owner).await?;
        let row = args.get("model_id").and_then(Value::as_str).map(str::to_owned);
        let answer = tools.call(operation, &Value::Object(args)).await;
        // The tools answer a refusal in words. One that came of the controller's own standing is
        // no answer of theirs: it is this call's failure, and is audited as one.
        if let (false, Some(may)) = (answer.success, may) {
            may().await?;
        }
        let said = serde_json::from_str::<Value>(&answer.text).unwrap_or(Value::String(answer.text));
        let starts = operation == "task_start" && (answer.success || said["state"] == "waiting");
        let answer = json!({"project": project, "did": answer.success, "answer": said});
        let storage = self.storage.lock().await.clone();
        match storage.filter(|_| starts) {
            Some(storage) => {
                let picked = row.as_deref().map_or(Picked::Default, Picked::Row);
                Ok(self.with_refusal_warning(&storage, picked, answer).await)
            }
            None => Ok(answer),
        }
    }

    /// The task is the project's: asked before anything is done to a task.
    /// One of another project is refused like one that is not there.
    async fn native_task_of(&self, owner: &Arc<NativeHandle>, project: &str, task: i64) -> Result<()> {
        match owner.admit()?.whose(task).await? {
            Some(whose) if whose == project => Ok(()),
            _ => anyhow::bail!("there is no task {task} in `{project}`. A task is named by the `task` id that tasks_list shows"),
        }
    }

    /// An operation that is the window's own: what the user does in the
    /// planner beyond the task tools.
    async fn native_here(&self, storage: &Storage, operation: &'static str, mut args: Map<String, Value>, owner: &Arc<NativeHandle>, detail: &mut Map<String, Value>) -> Result<Value> {
        let by = Actor::Controller;
        match operation {
            "health" => {
                nothing_left(&args, operation)?;
                return Ok(serde_json::to_value(health_now(owner))?);
            }
            "projects" => {
                nothing_left(&args, operation)?;
                return Ok(json!({"projects": owner.admit()?.projects().await?, "note": "The projects that are enabled for native tasks. A project of bot-hq's that is not here is enabled with project_enable; a checkout that is no project of bot-hq's yet is registered with project_register first."}));
            }
            "pause_all" => {
                nothing_left(&args, operation)?;
                let paused = owner.admit()?.pause_all_as(by).await?;
                let quiet = paused.iter().all(|one| one.quiet);
                return Ok(json!({"projects": paused, "every_session_seen_stopped": quiet, "means": "Every enabled project is paused: nothing in them is started, woken or handed a message until resume_all (or tasks_resume for one). `every_session_seen_stopped` is true only when each session of each project's tasks was seen with no process; it is of native tasks only, not of classic sessions."}));
            }
            "resume_all" => {
                nothing_left(&args, operation)?;
                return Ok(json!({"projects": owner.admit()?.resume_all_as(by).await?, "means": "Every project that pause_all paused is resumed; one that was paused by itself stays paused (tasks_resume resumes it)."}));
            }
            _ => {}
        }
        let project = text(&mut args, "project")?;
        detail.insert("project".into(), json!(project));
        match operation {
            "project_register" => {
                let repo = text(&mut args, "repo_path")?;
                let description = match args.remove("description") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(text),
                    Some(_) => anyhow::bail!("`description` is text"),
                };
                nothing_left(&args, operation)?;
                let core = self.app_state.get().and_then(std::sync::Weak::upgrade);
                let _project_guard = match &core {
                    Some(core) => Some(core.project_driver_gate.lock().await),
                    None => None,
                };
                let path = Path::new(&repo);
                anyhow::ensure!(path.is_absolute(), "`repo_path` is the absolute path of an existing checkout");
                let found = tokio::fs::symlink_metadata(path).await.with_context(|| format!("`{repo}` could not be read"))?;
                anyhow::ensure!(found.is_dir(), "`{repo}` is no folder");
                anyhow::ensure!(tokio::fs::symlink_metadata(path.join(".git")).await.is_ok(), "`{repo}` is no git checkout (it has no .git)");
                if let Some(other) = storage.project_by_repo_path(path).await?.filter(|other| *other != project) {
                    anyhow::bail!("`{repo}` is the repository of the project `{other}` already");
                }
                let same = |there: &str| std::fs::canonicalize(there).ok().is_some_and(|there| std::fs::canonicalize(path).ok() == Some(there));
                let next = "project_enable makes its native checkout (from the repository's remote) and puts it on the planner.";
                // The name is claimed in one statement: of two registrations of it one makes the
                // project, and the other is answered from the row the winner made.
                let registered = match crate::tauri_cmd::cl::create_project(storage, self, &project, Some(&repo), description.as_deref()).await {
                    Ok(()) => true,
                    Err(refused) => match storage.get_project(&project).await?.map(|row| row.working_repo_path.filter(|there| !there.trim().is_empty())) {
                        // Not this name's doing (a name that is not allowed, a failure of the library's).
                        None => anyhow::bail!("{refused}"),
                        // A project of this name with this very checkout: a registration that broke
                        // off after its row, or one asked twice. Its library folder is finished.
                        Some(Some(there)) if same(&there) => {
                            crate::tauri_cmd::cl::seed_project(self, &project).await.map_err(|failed| anyhow::anyhow!("{failed}"))?;
                            false
                        }
                        Some(Some(there)) => anyhow::bail!("the project `{project}` is registered with another repository (`{there}`): nothing was changed"),
                        // A project that is only a library folder so far gets its repository, if it
                        // still has none when this lands.
                        Some(None) => {
                            storage.set_project_working_repo_path_if_unset(&project, &repo).await?;
                            let now = storage.get_project(&project).await?.and_then(|row| row.working_repo_path).unwrap_or_default();
                            anyhow::ensure!(same(&now), "the project `{project}` was given another repository meanwhile (`{now}`): nothing was changed");
                            crate::tauri_cmd::cl::seed_project(self, &project).await.map_err(|failed| anyhow::anyhow!("{failed}"))?;
                            true
                        }
                    },
                };
                storage.mark_project_registered(&project).await?;
                if let Some(core) = &core {
                    core.reconcile_project_drivers_locked().await;
                }
                if let Some(app) = self.app_handle.get() {
                    crate::tauri_cmd::cl::emit_project_and_cl_changed(app, &project);
                }
                Ok(json!({"registered": registered, "already_registered": !registered, "project": project, "repo_path": repo, "next": next}))
            }
            "project_enable" => {
                nothing_left(&args, operation)?;
                // The repository is read from the project's own row, never taken from the request.
                let row = storage.get_project(&project).await?.with_context(|| format!("bot-hq has no project `{project}`: register its checkout first (project_register, with repo_path)"))?;
                let repo = row.working_repo_path.filter(|path| !path.trim().is_empty()).with_context(|| format!("the project `{project}` has no repository set"))?;
                owner.admit()?.enable(&project, Path::new(&repo)).await?;
                Ok(json!({"enabled": true, "project": project, "note": "Its first task's start may be refused until Claude Code trusts the native checkout: that is an interactive prompt of Claude Code's own, answered by the user in the planner (the task's page offers it). It cannot be answered from here."}))
            }
            "project_set_limit" => {
                let most = needed(&mut args, "most")?;
                nothing_left(&args, operation)?;
                match owner.admit()?.set_max_running(&project, most).await? {
                    Ok(()) => Ok(json!({"project": project, "may_run_at_once": most, "note": "Lowering it stops nothing."})),
                    Err(refused) => anyhow::bail!("{}. Nothing was changed.", refused.0),
                }
            }
            "project_set_git_rule" => {
                let rule = match args.remove("rule") {
                    Some(Value::String(rule)) => rule,
                    _ => anyhow::bail!("`rule` is needed, as text (blank: the project's tasks are told nothing about git)"),
                };
                nothing_left(&args, operation)?;
                owner.admit()?.set_git_rule(&project, &rule).await?;
                Ok(json!({"project": project, "git_rule_set": true}))
            }
            "setup_open" | "setup_read" | "setup_type" | "setup_close" => self.native_setup(operation, &project, args, owner).await,
            "project_look" => {
                nothing_left(&args, operation)?;
                let found = owner.admit()?.look(&project).await?;
                Ok(json!({"project": project, "complete": found.complete, "problems": found.problems.into_iter().map(|(path, why)| json!({"path": path, "why": why})).collect::<Vec<_>>()}))
            }
            "review_start" => {
                let request_id = text(&mut args, "request_id")?;
                anyhow::ensure!(request_id.len() <= 120 && request_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte)), "`request_id` is 1 to 120 characters of letters, digits and - _ . :");
                detail.insert("request_id".into(), json!(request_id));
                let target: crate::native::review::Target = serde_json::from_value(args.remove("target").context(TARGET_SHAPES)?).map_err(|e| anyhow::anyhow!("{TARGET_SHAPES} ({e})"))?;
                let model_id = text(&mut args, "model_id")?;
                let effort = match args.remove("effort") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(effort)) => Some(effort),
                    Some(_) => anyhow::bail!("`effort` is text"),
                };
                let prior_review_id = whole(&mut args, "prior_review_id")?;
                let deadline_secs = whole(&mut args, "deadline_secs")?.map(|secs| u32::try_from(secs).unwrap_or(u32::MAX));
                let wait = wait_ms(&mut args)?;
                nothing_left(&args, operation)?;
                let ask = crate::native::runner::ReviewAsk { request_id, target, model_id, effort, prior_review_id, deadline_secs };
                // Before the start: a read that fails after it would lose the answer of a review that runs.
                let mask = super::account_mask::AccountMask::read(storage).await?;
                match owner.admit()?.review_start(&project, ask, wait, by).await? {
                    Ok(read) => Ok(with_review(json!({"did": true, "project": project, "review": read["review"], "state": read["state"], "again": read["again"]}), read, &mask)),
                    Err((code, text)) => Ok(json!({"did": false, "project": project, "code": code, "text": text})),
                }
            }
            "review_read" => {
                let review = needed(&mut args, "review")?;
                let wait = wait_ms(&mut args)?;
                let at = |found: Option<i64>, name: &str| -> Result<usize> {
                    usize::try_from(found.unwrap_or(0)).with_context(|| format!("`{name}` is a whole number from 0"))
                };
                let page = crate::native::runner::ReviewPage { offset: at(whole(&mut args, "offset")?, "offset")?, raw_offset: at(whole(&mut args, "raw_offset")?, "raw_offset")? };
                nothing_left(&args, operation)?;
                let read = owner.admit()?.review_read(&project, review, page, wait).await?.with_context(|| format!("there is no review {review} of `{project}`"))?;
                Ok(with_review(json!({"project": project, "review": review}), read, &super::account_mask::AccountMask::read(storage).await?))
            }
            "review_deliver" => {
                let review = needed(&mut args, "review")?;
                let task = needed(&mut args, "task")?;
                let run = needed(&mut args, "run")?;
                nothing_left(&args, operation)?;
                detail.insert("task".into(), json!(task));
                self.native_task_of(owner, &project, task).await?;
                match owner.admit()?.review_deliver(&project, review, task, run, by).await? {
                    Ok((tag, report)) => Ok(json!({"did": true, "project": project, "review": review, "task": task, "run": run, "tag": tag, "report": ReportView::from(report), "means": "The review's findings were queued for the run as a follow-up (tag), handed over as any follow-up is."})),
                    Err((code, text)) => Ok(json!({"did": false, "project": project, "review": review, "code": code, "text": text})),
                }
            }
            _ => {
                let task = needed(&mut args, "task")?;
                detail.insert("task".into(), json!(task));
                self.native_task_of(owner, &project, task).await?;
                self.native_of_a_task(operation, &project, task, args, owner, by).await
            }
        }
    }

    /// What a host-run commit is screened by: the project's policy as its
    /// git hooks resolve it (the commit-message words, the content words of
    /// the lines it adds, the committed append-only files). The override
    /// `BOTHQ_ALLOW_IMMUTABLE_EDIT` is not read: no commit of bot-hq's edits
    /// a committed migration.
    fn commit_screens(&self, project: &str) -> Result<crate::native::checkout::Screens> {
        let data = self.data_dir().context("the data directory is unavailable, so the project's policy cannot be read; nothing was committed")?;
        let policy = std::sync::Arc::new(crate::policy::Policy::resolve(data, Some(project), None)?);
        let (message, content) = (policy.clone(), policy);
        Ok(crate::native::checkout::Screens {
            message: Box::new(move |text| message.first_forbidden_word(text).map(str::to_string)),
            content: Box::new(move |text| content.first_forbidden_word_in_content(text).map(str::to_string)),
            immutable: Box::new(crate::policy::hooks::immutable_violations),
        })
    }

    /// What is asked of one task of the project, the user's way.
    async fn native_of_a_task(&self, operation: &'static str, project: &str, task: i64, mut args: Map<String, Value>, owner: &Arc<NativeHandle>, by: Actor) -> Result<Value> {
        let report = |report: crate::native::runner::Report| -> Result<Value> { Ok(json!({"project": project, "task": task, "report": ReportView::from(report)})) };
        match operation {
            "task_hold" => {
                let on = match args.remove("on") {
                    Some(Value::Bool(on)) => on,
                    _ => anyhow::bail!("`on` is needed: true puts the task on hold, false takes it off"),
                };
                nothing_left(&args, operation)?;
                owner.admit()?.hold(task, on, by).await?;
                Ok(json!({"project": project, "task": task, "hold": on, "means": "While a task is on hold none of its messages is delivered and nothing wakes its session."}))
            }
            "task_deliver_now" | "task_stop" | "task_release" => {
                let run = whole(&mut args, "run")?;
                nothing_left(&args, operation)?;
                let area = owner.admit()?;
                report(match operation {
                    "task_deliver_now" => area.deliver_now(task, run, by).await?,
                    "task_stop" => area.stop(task, run, by).await?,
                    _ => area.release(task, run, by).await?,
                })
            }
            "task_commit" => {
                let run = needed(&mut args, "run")?;
                let message = match args.remove("message") {
                    Some(Value::String(message)) => message,
                    _ => anyhow::bail!("`message` is needed, as text: the commit's message"),
                };
                nothing_left(&args, operation)?;
                let screens = self.commit_screens(project)?;
                let answer = owner.admit()?.commit(task, run, &message, by, &screens).await?;
                Ok(json!({"project": project, "task": task, "run": run, "commit": answer, "means": "A commit bot-hq made on the run's own branch in its worktree, as the project's checkout commits (author and committer), screened by the project's policy first; never pushed. `state`: committed, refused or failed (nothing changed), or unknown (the next task_commit of the run settles it)."}))
            }
            "task_remove" => {
                let run = whole(&mut args, "run")?;
                let discard = match args.remove("discard") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(word)) => Some(word),
                    Some(_) => anyhow::bail!("`discard` is Claude Code's own word for throwing away work that was not pushed, as a refused removal's text gives it"),
                };
                nothing_left(&args, operation)?;
                report(owner.admit()?.remove(task, run, by, discard.as_deref()).await?)
            }
            "message_send_again" | "message_cancel" => {
                let tag = text(&mut args, "tag")?;
                nothing_left(&args, operation)?;
                let area = owner.admit()?;
                // The message is one of this task's: read from the task's own page.
                let page = area.page(task).await?.with_context(|| format!("there is no task {task} in `{project}`"))?;
                anyhow::ensure!(page.detail.runs.iter().any(|run| run.messages.iter().any(|message| message.tag == tag)), "task {task} has no message `{}`: a message is named by the `id` task_read shows", &tag[..crate::text::floor_char_boundary(&tag, 40)]);
                if operation == "message_cancel" {
                    let dropped = area.cancel(&tag, by).await?;
                    return Ok(json!({"project": project, "task": task, "tag": tag, "dropped": dropped, "means": if dropped { "The message is closed: it is no longer offered." } else { "Nothing was dropped: the message has left, has arrived, or was dropped before." }}));
                }
                Ok(json!({"project": project, "task": task, "sent_again": SentAgainView::from(area.send_again(&tag, by).await?)}))
            }
            "terminal_open" => {
                let run = needed(&mut args, "run")?;
                nothing_left(&args, operation)?;
                match owner.admit()?.view_open(task, Some(run), self.app_handle.get().cloned()).await? {
                    Ok(opened) => {
                        // The client has only just been started: what it draws first is waited for.
                        let shows = match self.terminal_registry() {
                            Some(registry) => match registry.get_any(&crate::native::view::key(opened.run)).await {
                                Some(term) => {
                                    settled(&term, 0).await;
                                    screen(&term, None)
                                }
                                None => (String::new(), opened.end),
                            },
                            None => (String::new(), opened.end),
                        };
                        Ok(json!({"project": project, "task": task, "run": opened.run, "view": opened.view, "terminal": opened.terminal, "end": shows.1, "opened": true, "woke_the_session": opened.wakes, "screen": shows.0,
                        "means": "The task's session is open in a terminal: Claude Code's own client, attached to it. terminal_read shows it, terminal_type {terminal, …} types into the terminal of that number and no other, terminal_close {view} closes it. While it is open none of the task's waiting messages is delivered, and a session that had no process was woken by the opening: close it as soon as you are done. What is typed there reaches the session as typed at its terminal, with no sender named: say who you are in any words you type, and use task_follow_up for instructions."}))
                    }
                    Err(report) => Ok(json!({"project": project, "task": task, "opened": false, "report": ReportView::from(report)})),
                }
            }
            "terminal_read" | "terminal_type" => {
                let run = needed(&mut args, "run")?;
                let lines = if operation == "terminal_read" { whole(&mut args, "lines")? } else { None };
                let typing = if operation == "terminal_type" { Some((Read::of(&mut args)?, keystrokes(&mut args)?)) } else { None };
                nothing_left(&args, operation)?;
                // The run is one of this task's: its terminal is kept under the run.
                let page = owner.admit()?.page(task).await?.with_context(|| format!("there is no task {task} in `{project}`"))?;
                anyhow::ensure!(page.detail.runs.iter().any(|one| one.run.id == run), "task {task} has no run {run}: a run is named by the `run` task_read shows");
                let registry = self.terminal_registry().context("the app's terminals are not there yet")?;
                let term = registry.get_any(&crate::native::view::key(run)).await.with_context(|| format!("the terminal of task {task}'s run {run} is not open: terminal_open opens it"))?;
                match typing {
                    None => {
                        let (shows, end) = screen(&term, lines);
                        Ok(json!({"project": project, "task": task, "run": run, "terminal": term.id(), "end": end, "ended": term.is_dead(), "screen": shows}))
                    }
                    Some((read, (bytes, kept))) => {
                        let (shows, end) = typed(&term, &read, &bytes).await?;
                        Ok(json!({"project": project, "task": task, "run": run, "terminal": term.id(), "end": end, "typed": kept, "screen": shows}))
                    }
                }
            }
            "terminal_close" => {
                let view = needed(&mut args, "view")?;
                nothing_left(&args, operation)?;
                let closed = owner.admit()?.view_close(task, u64::try_from(view).unwrap_or(0)).await?;
                Ok(json!({"project": project, "task": task, "view": view, "closed": closed, "means": if closed { "The terminal is closed: the task's waiting messages are delivered again." } else { "Nothing was closed: that is not the task's newest terminal. terminal_open names the view it opened." }}))
            }
            other => anyhow::bail!("the native operation `{other}` has no answer here"),
        }
    }

    /// The environment a checkout's setup terminal is started with: the
    /// app's own.
    fn native_setup_env(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        #[cfg(test)]
        if let Some(env) = self.native_setup_env.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() {
            return env;
        }
        std::env::vars_os().collect()
    }

    /// The checkout's setup terminal of a project: Claude Code itself,
    /// started in the project's native checkout, where it asks whether the
    /// folder is trusted. The planner opens the same terminal for the user
    /// (`tauri_cmd::native::checkout_trust_open`); a controller reads and
    /// answers it through here.
    async fn native_setup(&self, operation: &'static str, project: &str, mut args: Map<String, Value>, owner: &Arc<NativeHandle>) -> Result<Value> {
        let registry = Arc::clone(self.terminal_registry().context("the app's terminals are not there yet")?);
        if operation == "setup_open" {
            let (task, failure) = (whole(&mut args, "task")?, whole(&mut args, "failure")?);
            let model_id = if args.get("model_id").is_some_and(|value| !value.is_null()) {
                Some(text(&mut args, "model_id")?)
            } else {
                args.remove("model_id");
                None
            };
            anyhow::ensure!(task.is_none() || model_id.is_none(), "a failed start already identifies its config folder; give model_id only for project setup");
            nothing_left(&args, operation)?;
            anyhow::ensure!(task.is_some() == failure.is_some(), "`task` and `failure` go together: the task whose start was refused for the checkout's trust, and the operation id (`op`) of that refused start. Neither, to prepare a project before any task is started in it");
            let attempt = uuid::Uuid::new_v4().to_string();
            let opened = crate::tauri_cmd::native::checkout_setup_open(Arc::clone(&registry), owner, self.app_handle.get().cloned(), project, task.zip(failure), model_id.as_deref(), &attempt, self.native_setup_env()).await.map_err(|refused| anyhow::anyhow!("{refused}"))?;
            // Kept alive for the controller, which is no window that says so every few seconds.
            let (weak, of, id) = (Arc::downgrade(owner), project.to_string(), opened.terminal);
            tokio::spawn(async move {
                let until = tokio::time::Instant::now() + SETUP_KEPT;
                while tokio::time::Instant::now() < until {
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    let alive = weak.upgrade().and_then(|owner| owner.admit().ok().map(|area| area.runner.setup_ping(&of, id)));
                    if alive != Some(true) {
                        break;
                    }
                }
            });
            let key = crate::tauri_cmd::native::setup_terminal_key(&attempt).map_err(|refused| anyhow::anyhow!("{refused}"))?;
            let (shows, end) = match registry.get_any(&key).await {
                Some(term) => {
                    settled(&term, 0).await;
                    screen(&term, None)
                }
                None => (String::new(), opened.end),
            };
            return Ok(json!({"project": project, "attempt": attempt, "terminal": opened.terminal, "end": end, "opened": true, "screen": shows,
                "means": "Claude Code is running in the project's native checkout. First-run setup questions may appear before the trust prompt. Where it asks whether the folder is trusted, setup_type {attempt, terminal, keys: [\"enter\"]} takes the choice it highlights (read the screen first: setup_read). Once it is past that prompt the checkout is trusted: setup_close {attempt} ends it, and the task's start is asked again (task_start). It is ended by itself after fifteen minutes. No task is started while it is open."}));
        }
        let attempt = text(&mut args, "attempt")?;
        let key = crate::tauri_cmd::native::setup_terminal_key(&attempt).map_err(|refused| anyhow::anyhow!("{refused}"))?;
        let term = registry.get_any(&key).await.context("there is no setup terminal under that `attempt` (setup_open gives one)")?;
        // It is this project's: the project's own record of its setup terminal says so, and a
        // terminal that has ended is no longer on it.
        let its_own = owner.admit()?.runner.setup_ping(project, term.id());
        match operation {
            "setup_read" => {
                let lines = whole(&mut args, "lines")?;
                nothing_left(&args, operation)?;
                anyhow::ensure!(its_own || term.is_dead(), "that setup terminal is not `{project}`'s");
                let (shows, end) = screen(&term, lines);
                Ok(json!({"project": project, "attempt": attempt, "terminal": term.id(), "end": end, "ended": term.is_dead(), "screen": shows}))
            }
            "setup_type" => {
                let (read, (bytes, kept)) = (Read::of(&mut args)?, keystrokes(&mut args)?);
                nothing_left(&args, operation)?;
                anyhow::ensure!(its_own, "that setup terminal is not `{project}`'s, or has ended: nothing was typed");
                let (shows, end) = typed(&term, &read, &bytes).await?;
                Ok(json!({"project": project, "attempt": attempt, "terminal": term.id(), "end": end, "typed": kept, "screen": shows}))
            }
            _ => {
                nothing_left(&args, operation)?;
                anyhow::ensure!(its_own || term.is_dead(), "that setup terminal is not `{project}`'s");
                if !term.is_dead() {
                    term.kill();
                }
                let ended = tokio::time::timeout(std::time::Duration::from_secs(5), term.wait_dead()).await.is_ok();
                if ended {
                    registry.end_same(&key, &term).await;
                }
                Ok(json!({"project": project, "attempt": attempt, "closed": ended, "means": if ended { "The setup terminal has ended. A task of the project can be started." } else { "It was told to end and has not ended yet: ask again." }}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation has its own audit name, and only a change asks for a
    /// ticket: a read needs none, and a name that is not there is neither.
    #[test]
    fn every_operation_has_one_audit_name_and_its_kind() {
        let mut seen = std::collections::BTreeSet::new();
        for (name, audit, _, _) in OPERATIONS {
            assert_eq!(*audit, format!("native_{name}"));
            assert!(seen.insert(*name), "{name} is listed twice");
            assert_eq!(audit_name(&json!({"operation": name})), *audit);
        }
        const READS: [&str; 8] = ["health", "projects", "tasks_list", "task_read", "task_report", "terminal_read", "setup_read", "review_read"];
        for read in READS {
            assert!(!changes(&json!({"operation": read})), "{read} asked for a ticket");
        }
        for change in OPERATIONS.iter().filter(|one| !READS.contains(&one.0)) {
            assert!(changes(&json!({"operation": change.0})), "{} is a change without a ticket", change.0);
        }
        for odd in [json!({"operation": "task_explode"}), json!({"operation": 7}), json!({}), json!("task_stop")] {
            assert_eq!((audit_name(&odd), changes(&odd)), (UNKNOWN, false), "{odd}");
        }
        // The task tools answer exactly their own names, and every one of them is an operation.
        for (name, _, _, by) in OPERATIONS {
            assert_eq!(*by == By::Tools, crate::native::tools::NAMES.contains(name), "{name}");
        }
        for name in crate::native::tools::NAMES {
            assert!(OPERATIONS.iter().any(|one| one.0 == name), "the task tool {name} is no operation");
        }
    }

    /// What a change came to is picked out of its answer, wherever the
    /// answer keeps it: the ids, the words of its outcome and the start of
    /// what was said. What the request named stands, the answer's own word
    /// goes before what it holds, and nothing else is kept.
    #[test]
    fn what_a_change_came_to_is_named_for_the_audit() {
        let mut into = Map::new();
        made(&json!({"project": "pilot", "did": true, "answer": {"op": 41, "run": 9, "tag": "fu-0123456789ab", "state": "nothing_to_do", "code": "waits_for_the_turn_end", "text": "x".repeat(900), "means": "…", "did": false}}), &mut into);
        assert_eq!(into.remove("said").unwrap().as_str().unwrap().len(), 400);
        assert_eq!(Value::Object(into), json!({"did": true, "op": 41, "run": 9, "tag": "fu-0123456789ab", "state": "nothing_to_do", "code": "waits_for_the_turn_end"}));
        let mut into = Map::new();
        into.insert("task".into(), json!(3));
        made(&json!({"task": 4, "report": {"op": 7, "run": null, "state": "failed", "code": "run_changed", "text": "Nothing was done"}}), &mut into);
        assert_eq!(Value::Object(into), json!({"task": 3, "op": 7, "state": "failed", "code": "run_changed", "said": "Nothing was done"}), "what the request named stands, and a null is no id");
        let mut into = Map::new();
        made(&json!({"project": "pilot", "task": 4, "run": 9, "commit": {"state": "committed", "code": "committed", "text": "committed abc on bhq/x", "commit": 2, "hash": "abc", "branch": "bhq/x"}}), &mut into);
        assert_eq!(Value::Object(into), json!({"task": 4, "run": 9, "state": "committed", "code": "committed", "said": "committed abc on bhq/x", "commit": 2, "hash": "abc"}), "a commit's row and hash are named");
    }

    /// Whether a call's record says its change was made. An answer alone
    /// never does: an operation that did not succeed, a refusal of the
    /// tools', a message that was not dropped and one that could not be sent
    /// again are records of a change that was NOT made.
    #[test]
    fn a_record_says_a_change_was_made_only_when_its_own_words_do() {
        for (recorded, made) in [
            (json!({"operation": "task_stop", "op": 7, "state": "succeeded", "code": "stopped"}), true),
            (json!({"operation": "task_stop", "op": 7, "state": "unknown", "code": "stop_not_confirmed"}), false),
            (json!({"operation": "task_remove", "op": 8, "state": "failed", "code": "remove_refused"}), false),
            (json!({"operation": "task_start", "did": false, "state": "waiting", "request": 3}), false),
            (json!({"operation": "task_write", "did": true, "saved": true, "task": 4}), true),
            (json!({"operation": "task_write", "did": true, "saved": false, "task": 4}), false),
            // The tools' word goes first: a message that was saved is saved, whatever became of sending it on.
            (json!({"operation": "task_follow_up", "did": true, "state": "nothing_to_do", "tag": "fu-0123456789ab"}), true),
            (json!({"operation": "message_cancel", "dropped": false}), false),
            (json!({"operation": "message_cancel", "dropped": true}), true),
            (json!({"operation": "message_send_again", "outcome": "queued", "state": "nothing_to_do"}), true),
            (json!({"operation": "message_send_again", "outcome": "run_over"}), false),
            (json!({"operation": "task_hold", "hold": true}), true),
            (json!({"operation": "project_set_limit"}), true),
            (json!({"operation": "task_commit", "commit": 3, "state": "committed", "code": "committed", "hash": "abc"}), true),
            (json!({"operation": "task_commit", "commit": 3, "state": "unknown", "code": "outcome_unknown"}), false),
            (json!({"operation": "task_commit", "state": "refused", "code": "forbidden_word"}), false),
        ] {
            assert_eq!(was_made(&recorded), made, "{recorded}");
        }
    }

    /// A task's Driver is the last to direct it, and none when that one's
    /// session is closed: an earlier Driver does not get it back.
    #[test]
    fn the_last_call_that_directed_a_task_names_its_driver() {
        for name in DIRECTS_A_TASK {
            assert!(OPERATIONS.iter().any(|(_, audit, kind, _)| *audit == name && matches!(kind, Kind::Change)), "{name}");
        }
        let row = |session: &str, controls: bool, detail: Value| AuditedDirection { source_session: session.into(), controls, detail: detail.to_string() };
        let of = |project: &str, task: i64| json!({"operation": "task_follow_up", "project": project, "task": task, "did": true});
        let rows = vec![
            row("second", true, json!({"operation": "task_start", "project": "p", "task": 1, "did": false, "state": "waiting"})),
            row("second", true, json!({"operation": "task_follow_up", "project": "p", "task": 1, "request_id": "r", "repeat_of": 3})),
            row("second", true, json!({"operation": "task_write", "project": "p", "task": 1, "did": true, "saved": false})),
            row("first", true, of("p", 1)),
            row("gone", false, of("p", 2)),
            row("first", true, of("p", 2)),
            row("second", true, of("q", 1)),
            row("second", true, json!({"operation": "task_write", "project": "p", "did": true})),
            AuditedDirection { source_session: "second".into(), controls: true, detail: "cut {".into() },
            row("second", true, of("p", 1)),
        ];
        assert_eq!(last_directed(rows), [("p".to_string(), 1, "first".to_string()), ("q".to_string(), 1, "second".to_string())]);
    }
}

/// The whole chain, with the parts the app runs it with: a real bridge,
/// storage and library folder, the native area behind its owner with its
/// runner and database. Only Claude Code is a stand-in.
#[cfg(all(test, unix))]
mod chain {
    use super::super::application_control::AppControlRequest;
    use super::*;
    use crate::core::terminal::TerminalRegistry;
    use crate::native::area::{Config, Native};
    use crate::native::checkout::Checkouts;
    use crate::native::claude_cli::{ClaudeCli, CliReply, Ran};
    use crate::native::db::NativeDb;
    use crate::native::handle::Standing;
    use crate::native::runner::Waits;
    use crate::native::{view, watch};
    use futures::future::BoxFuture;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    const SESSIONS: [&str; 2] = ["2db186c2-5dc1-4c3f-9a0e-0d6f3a1b7c11", "56898fcb-79be-4d7b-a1b3-0aa0273a2fab"];

    /// A stand-in for `claude`: a session that is started is listed as
    /// working from then on; nothing else of it runs.
    #[derive(Default)]
    struct Listing {
        rows: std::sync::Mutex<Vec<Value>>,
        launched: std::sync::Mutex<Vec<String>>,
        /// A gate every launch waits at, when set: a start that is held
        /// here holds its task and its project's turn.
        hold: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    }

    fn never() -> CliReply {
        CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
    }

    impl ClaudeCli for Listing {
        fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, _: &'a Path, prompt: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                let gate = self.hold.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.expect("the test's gate").forget();
                }
                let session = {
                    let mut launched = self.launched.lock().unwrap();
                    launched.push(prompt.to_string());
                    SESSIONS[launched.len() - 1]
                };
                let own = cwd.join(".claude/worktrees").join(name);
                fs::create_dir_all(&own).unwrap();
                self.rows.lock().unwrap().push(json!({"id": &session[..8], "sessionId": session, "name": name, "kind": "background", "pid": 4242,
                    "cwd": own.display().to_string(), "status": "busy", "state": "working", "startedAt": 1}));
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("backgrounded · {} · {name}\n", &session[..8]), stderr: String::new() }
            })
        }
        /// A start that names a model or an effort launches as any start does here.
        fn launch_selected<'a>(&'a self, cwd: &'a Path, name: &'a str, settings: &'a Path, prompt: &'a str, _: &'a crate::native::claude_cli::TaskSelection, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            self.launch(cwd, name, settings, prompt, account)
        }
        fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn agents<'a>(&'a self, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move { CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(self.rows.lock().unwrap().clone()).to_string(), stderr: String::new() } })
        }
        fn stop<'a>(&'a self, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
    }

    fn git(cwd: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    struct World {
        dir: tempfile::TempDir,
        bridge: Arc<SignalingBridge>,
        storage: Storage,
        owner: Arc<NativeHandle>,
        list: Arc<Listing>,
        proof: Option<McpTokenProof>,
        tracker: Arc<crate::core::activity::ActivityTracker>,
    }

    /// The app's parts, with `pilot` enabled for native tasks, `other`
    /// registered and not enabled, and a session `s1` whose participant
    /// `hands` holds the application-control grant in its snapshot and its
    /// role, with a live runtime.
    async fn world() -> World {
        world_with(None).await
    }

    /// The same, with what a task's terminal client runs: a `/bin/sh`
    /// script. `None`: no client can be made.
    async fn world_with(client: Option<&'static str>) -> World {
        world_of(client, None).await
    }

    /// The same, with the Codex worker daemons the area starts a saved
    /// Codex row with.
    async fn world_of(client: Option<&'static str>, codex: Option<Arc<dyn crate::native::codex::workers::Daemons>>) -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let library_root = root.join("library");
        fs::create_dir_all(library_root.join("projects/pilot")).unwrap();
        git(&library_root, &["init", "-q"]);
        git(&library_root, &["config", "user.email", "test@example.invalid"]);
        git(&library_root, &["config", "user.name", "test"]);
        let bridge = SignalingBridge::with_policy(crate::policy::ViolationsLog::new(&root), root.clone());
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let library = Library::new(bridge.clone());

        // The user's own checkouts: two clones of one remote.
        fs::create_dir_all(root.join("seed")).unwrap();
        git(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        git(&root.join("seed"), &["init", "-q", "-b", "main"]);
        fs::write(root.join("seed/README.md"), "one\n").unwrap();
        git(&root.join("seed"), &["add", "."]);
        git(&root.join("seed"), &["commit", "-q", "-m", "one"]);
        git(&root.join("seed"), &["remote", "add", "origin", root.join("remote.git").to_str().unwrap()]);
        git(&root.join("seed"), &["push", "-q", "origin", "main"]);
        for clone in ["user", "second", "third"] {
            git(&root, &["clone", "-q", root.join("remote.git").to_str().unwrap(), clone]);
        }
        storage.upsert_project("pilot", "pilot", Some(root.join("user").to_str().unwrap()), None, None).await.unwrap();

        let reads = library.clone();
        // One set of terminals, the app's: the area's views and the bridge's reads are of the same.
        let terminals = Arc::new(TerminalRegistry::new());
        bridge.set_terminal_registry(Arc::clone(&terminals));
        let list = Arc::new(Listing::default());
        let owner = NativeHandle::new();
        let config = Config {
            local_dir: root.join("local"),
            watched_pool: |pool| pool,
            exe: PathBuf::from("/Applications/bot-hq"),
            home: root.join("home"),
            files: Arc::new(library),
            last_push: Arc::new(move || reads.last_push()),
            library_pace: Duration::from_millis(20),
            terminals: Arc::clone(&terminals),
            models: Arc::new(storage.clone()),
            claude: list.clone(),
            client: Arc::new(move |short: &str, _account: Option<&str>| -> std::result::Result<portable_pty::CommandBuilder, String> {
                let script = client.ok_or("no client in this test")?;
                let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
                cmd.args(["-c", script, "client", short]);
                Ok(cmd)
            }),
            checkouts: Checkouts::with_env(
                [("PATH", std::env::var("PATH").unwrap()), ("HOME", root.join("home").display().to_string()), ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()), ("GIT_CONFIG_NOSYSTEM", "1".to_string())]
                    .into_iter()
                    .map(|(name, value)| (OsString::from(name), OsString::from(value))),
            ),
            waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO },
            watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
            view_pace: view::Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) },
            turn_ends: None,
            journal: None,
            api_answers: None,
            codex,
            policy_roots: None,
        };
        owner.begin(move |wanted| async move { Native::bring_up(config, wanted).await });
        for _ in 0..1000 {
            if owner.standing() != Standing::Starting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(owner.standing(), Standing::Ready);
        owner.admit().unwrap().enable("pilot", &root.join("user")).await.unwrap();

        storage.create_session("s1", "the controller's", None).await.unwrap();
        storage.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 's1' AND slug = 'hands'").execute(storage.pool()).await.unwrap();
        bridge.register_mcp_token("s1", "hands", "secret-token");
        let proof = bridge.mcp_token_proof("s1", "hands", Some("secret-token"));
        let tracker = crate::core::activity::ActivityTracker::new("s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()]);
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        World { dir, bridge, storage, owner, list, proof, tracker }
    }

    impl World {
        /// One call of the controller's, as `hands` of `s1`.
        async fn ask(&self, request: Value) -> Result<Value> {
            self.ask_as("hands", request).await
        }

        async fn ask_as(&self, slug: &str, request: Value) -> Result<Value> {
            let request: AppControlRequest = serde_json::from_value(json!({"action": "native", "request": request}))?;
            self.bridge.app_control("s1", slug, request, self.proof.as_ref()).await.map(|reply| reply["result"].clone())
        }

        /// What an opened setup terminal shows once `needle` is on it: the
        /// open's own screen, or a `setup_read` after it. The open waits a
        /// bounded time for the program's first draw and may answer before
        /// it, as it may for a controller (#224): a test reads on, bounded.
        async fn setup_shows(&self, opened: &Value, needle: &str) -> String {
            let mut shown = opened["screen"].as_str().unwrap_or_default().to_string();
            let until = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            while !shown.contains(needle) && tokio::time::Instant::now() < until {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let read = self.ask(json!({"operation": "setup_read", "project": "pilot", "attempt": opened["attempt"]})).await.unwrap();
                shown = read["screen"].as_str().unwrap_or_default().to_string();
            }
            shown
        }

        /// The same call, in a task of its own: for one that has to wait.
        fn asking(&self, request: Value) -> tokio::task::JoinHandle<Result<Value>> {
            let (bridge, proof) = (Arc::clone(&self.bridge), self.proof.clone());
            tokio::spawn(async move {
                let request: AppControlRequest = serde_json::from_value(json!({"action": "native", "request": request}))?;
                bridge.app_control("s1", "hands", request, proof.as_ref()).await.map(|reply| reply["result"].clone())
            })
        }

        /// An agreed task of `pilot` whose start, asked by the user, is held
        /// at its launch: the start has the task and the project's turn. The
        /// task, the start, and the gate that lets it go on.
        async fn a_start_held_at_its_launch(&self, title: &str) -> (i64, tokio::task::JoinHandle<()>, Arc<tokio::sync::Semaphore>) {
            let made = self.owner.admit().unwrap().create("pilot", title, None, "Do it.", Actor::User).await.unwrap();
            self.owner.admit().unwrap().mark(made.task, "agreed", Actor::User).await.unwrap();
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.list.hold.lock().unwrap() = Some(Arc::clone(&gate));
            let (owner, task) = (Arc::clone(&self.owner), made.task);
            let starting = tokio::spawn(async move {
                let started = owner.admit().unwrap().start_asked(task, Actor::User, Default::default(), None).await.unwrap();
                assert_eq!(started.report.code, "started", "{started:?}");
            });
            // Up to twenty seconds: with many tests at once a start takes its time to its launch.
            for _ in 0..4000 {
                if gate.available_permits() == 0 && Arc::strong_count(&gate) > 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // The launch has the gate (it is the third holder of it), so the start holds its locks.
            assert!(Arc::strong_count(&gate) > 2, "the start never reached its launch");
            (made.task, starting, gate)
        }

        /// The planner's own database.
        async fn planner(&self) -> sqlx::SqlitePool {
            let file = NativeDb::file_under(&self.dir.path().join("local"));
            sqlx::sqlite::SqlitePoolOptions::new().connect(&format!("sqlite://{}", file.display())).await.unwrap()
        }

        /// The newest audit row: its operation, how it ended, and its detail.
        async fn audited(&self) -> (String, String, Value) {
            let (operation, outcome, detail): (String, String, Option<String>) =
                sqlx::query_as("SELECT operation, outcome, detail FROM application_control_audit ORDER BY id DESC LIMIT 1").fetch_one(self.storage.pool()).await.unwrap();
            let detail = detail.unwrap_or_default();
            (operation, outcome, serde_json::from_str(&detail).unwrap_or(Value::String(detail)))
        }
    }

    /// An open review is answered in under 1,000 bytes with the longest values
    /// it can have, in the shape an ended one has; that one brings the
    /// explanation and its whole error.
    #[tokio::test]
    async fn an_open_review_is_answered_short() {
        let mask = super::super::account_mask::AccountMask::read(&Storage::memory().await.unwrap()).await.unwrap();
        let error = "\u{1}\"é".repeat(60_000);
        let mut read = json!({"review": i64::MAX, "project": "p".repeat(100), "request_id": "r".repeat(120), "state": "dispatching", "because": "deadline_stop_unconfirmed",
            "error": error, "created_at": "2026-01-02T03:04:05.678Z", "deadline_at": "2026-01-02T03:14:05.678Z", "again": false});
        let started = json!({"did": true, "project": read["project"], "review": read["review"], "state": read["state"], "again": false});
        let answer = with_review(started.clone(), read.clone(), &mask);
        let bytes = answer.to_string().len();
        assert!((800..1_000).contains(&bytes) && answer.get("means").is_none(), "{bytes} bytes: {answer}");
        let shown = answer["read"]["error"].as_str().unwrap();
        assert!(shown.starts_with("\u{1}\"é\u{1}") && shown.ends_with("… [cut: 240000 bytes in all]"), "{shown}");
        read["error"] = json!("a command runs on");
        let answer = with_review(started.clone(), read.clone(), &mask);
        assert_eq!((&answer["did"], &answer["read"]), (&json!(true), &read), "a short error is whole");
        read["error"] = json!(error);
        read["ended_at"] = json!("2026-01-02T03:09:05.678Z");
        let answer = with_review(started, read.clone(), &mask);
        assert_eq!((&answer["read"], &answer["means"]), (&read, &json!(REVIEW_MEANS)));
    }

    /// An address that an open review's error names across the cut leaves no
    /// half of itself, also in an error that is JSON.
    #[tokio::test]
    async fn an_open_reviews_error_is_masked_before_it_is_cut() {
        let storage = Storage::memory().await.unwrap();
        storage.note_account_address("me@example.com").await.unwrap();
        let mask = super::super::account_mask::AccountMask::read(&storage).await.unwrap();
        for before in 160..205 {
            let plain = format!("{} me@example.com {}", "-".repeat(before), "-".repeat(300));
            let written = json!({"m": format!("{}\nme@example.com {}", "-".repeat(before - 8), "-".repeat(300))}).to_string();
            for error in [plain, written] {
                let answer = with_review(json!({}), json!({"state": "stopping", "error": error}), &mask);
                let shown = answer["read"]["error"].as_str().unwrap();
                assert!(shown.contains("… [cut: ") && !shown.contains("me@") && !shown.contains("me…"), "{before}: {shown}");
            }
        }
    }

    /// The same through the whole call. The cut error is not masked again, so
    /// an escape in it stays; and an address that is first recorded while the
    /// call waits leaves no half of itself, in the answer of a start too,
    /// which stands and starts nothing twice.
    #[tokio::test]
    async fn an_open_reviews_error_keeps_out_an_address_recorded_meanwhile() {
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let w = world_of(None, Some(daemons.clone() as Arc<dyn crate::native::codex::workers::Daemons>)).await;
        w.bridge.bind_native(&w.owner);
        let home = w.dir.path().join("worker");
        fs::create_dir(&home).unwrap();
        sqlx::query("INSERT INTO models (id, display_name, model_name, claude_config_dir, runtime) VALUES ('worker', 'worker', 'gpt-6.2-sol', ?, 'codex')")
            .bind(home.to_str()).execute(w.storage.pool()).await.unwrap();
        let start = |wait: u64| json!({"operation": "review_start", "project": "pilot", "request_id": "q1", "model_id": "worker", "wait_ms": wait,
            "target": {"kind": "file", "path": "README.md"}});
        let started = w.ask(start(0)).await.unwrap();
        assert_eq!((&started["did"], &started["again"]), (&json!(true), &json!(false)), "{started}");
        let review = started["review"].as_i64().unwrap();
        let planner = w.planner().await;
        let fails_with = |error: String| sqlx::query("UPDATE reviews SET error = ? WHERE id = ?").bind(error).bind(review).execute(&planner);
        let read = |wait: u64| json!({"operation": "review_read", "project": "pilot", "review": review, "wait_ms": wait});

        // Written, the break is `\n`, and its `n` before `me@…` reads as the recorded address.
        w.storage.note_account_address("nme@example.com").await.unwrap();
        fails_with(json!({"m": format!("a\nme@example.com {}", "-".repeat(300))}).to_string()).await.unwrap();
        for asked in [read(0), start(0)] {
            let shown = w.ask(asked).await.unwrap()["read"]["error"].as_str().unwrap().to_string();
            assert!(shown.starts_with(r#"{"m":"a\nme@example.com -"#), "{shown}");
        }

        for (n, asked) in [read(1_500), start(1_500)].into_iter().enumerate() {
            let address = format!("late{n}@example.com");
            fails_with(format!("{} {address} {}", "-".repeat(190), "-".repeat(300))).await.unwrap();
            let before: i64 = sqlx::query_scalar("SELECT MAX(id) FROM application_control_audit").fetch_one(w.storage.pool()).await.unwrap();
            let waiting = w.asking(asked);
            let newest = || sqlx::query_scalar::<_, i64>("SELECT MAX(id) FROM application_control_audit").fetch_one(w.storage.pool());
            while newest().await.unwrap() == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            w.storage.note_account_address(&address).await.unwrap();
            let answer = waiting.await.unwrap().unwrap();
            assert_eq!(answer["review"], review, "{answer}");
            assert!(!answer.to_string().contains("late"), "{answer}");
            assert!(answer["read"]["error"].as_str().unwrap().starts_with("[not shown:"), "{answer}");
            let again = w.ask(read(0)).await.unwrap();
            assert!(again["read"]["error"].as_str().unwrap().contains("- [address]… [cut: "), "{again}");
        }
        let reviews: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reviews").fetch_one(&planner).await.unwrap();
        assert_eq!((reviews, daemons.daemon.calls_of("turn/start")), (1, 1));
    }

    fn refused(answer: Result<Value>) -> String {
        format!("{:#}", answer.expect_err("it was not refused"))
    }

    /// `since` on a native project (B3.3): the tasks its journal rows name
    /// since the mark, as the journal's own writer words them, each read
    /// through the planner's `task_read`.
    #[tokio::test]
    async fn since_reads_the_tasks_a_native_projects_journal_names() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let made = w.ask(json!({"operation": "task_write", "project": "pilot", "title": "a task", "brief": "fixture"})).await.unwrap();
        let task = made["answer"]["task"].as_i64().unwrap();
        let journal = w.bridge.control_event_journal_for_tests();
        let mark = w.storage.last_control_event().await.unwrap().map_or(0, |e| e.0);
        journal
            .record(&SignalingEvent::NativeTurnEnd { project: "pilot".into(), task, number: 1, run: 5, count: 1, from: 1, failed: None, first_check: None })
            .await;
        let request: AppControlRequest = serde_json::from_value(json!({"action": "since", "session_id": "native:pilot", "since_id": mark})).unwrap();
        let read = w.bridge.app_control("s1", "hands", request, w.proof.as_ref()).await.unwrap()["result"].clone();
        assert_eq!(read["events"], json!({"native_turn_end": 1}), "{read}");
        assert_eq!((read["tasks"][0]["task"].clone(), read["tasks"][0]["status"].clone()), (json!(task), made["answer"]["status"].clone()), "{read}");
        assert!(read["tasks"][0]["status"].is_string(), "{read}");
        assert!(serde_json::to_vec(&read).unwrap().len() <= super::super::control_since::SINCE_MAX_BYTES);
    }

    #[tokio::test]
    async fn machine_state_reads_held_tasks_via_the_admitted_planner() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        sqlx::query("UPDATE models SET claude_config_dir=?").bind(w.dir.path().join("absent").to_str()).execute(w.storage.pool()).await.unwrap();
        let made=w.ask(json!({"operation":"task_write","project":"pilot","title":"private native title","brief":"private native brief"})).await.unwrap();
        let task=made["answer"]["task"].as_i64().unwrap();
        w.ask(json!({"operation":"project_set_limit","project":"pilot","most":1})).await.unwrap();
        w.ask(json!({"operation":"task_mark","project":"pilot","task":task,"status":"agreed"})).await.unwrap();
        let started=w.ask(json!({"operation":"task_start","project":"pilot","task":task,"model":"opus","effort":"low"})).await.unwrap();
        assert_eq!(started["answer"]["code"],"started");
        let snapshot = w.bridge.compact_state("s1", "hands").await.unwrap();
        assert!(snapshot.contains(&format!("pilot task {task} run ")) && !snapshot.contains("private native"), "{snapshot}");
        // The planner's own id is what a call's row names, of a new task too.
        let under=|task:i64| ("pilot".to_string(),task,"s1".to_string());
        assert_eq!(task_drivers(&w.storage).await.unwrap(),[under(task)]);
        assert_eq!(w.ask(json!({"operation":"task_hold","project":"pilot","task":task,"on":true})).await.unwrap()["hold"],true);
        // What its session's record says it runs on, as the watcher writes it down: not what was asked.
        sqlx::query("UPDATE runs SET model_seen='claude-haiku-5-5', effort_seen='max', model_seen_at='2026-12-02T10:01:00.000Z' WHERE task_id=?")
            .bind(task).execute(&w.planner().await).await.unwrap();
        let another=w.ask(json!({"operation":"task_write","project":"pilot","title":"second","brief":"fixture"})).await.unwrap();
        let waiting=another["answer"]["task"].as_i64().unwrap();
        assert_eq!(task_drivers(&w.storage).await.unwrap(),[under(task),under(waiting)]);
        w.ask(json!({"operation":"task_mark","project":"pilot","task":waiting,"status":"agreed"})).await.unwrap();
        w.ask(json!({"operation":"task_start","project":"pilot","task":waiting})).await.unwrap();
        let reply=w.bridge.app_control("s1","hands",AppControlRequest::MachineState{brief:true,whole:true},w.proof.as_ref()).await.unwrap();
        assert_eq!(reply["result"]["app"]["planner_schema"]["value"],crate::native::db::SCHEMA_VERSION);
        let projects=reply["result"]["native"]["value"]["items"].as_array().unwrap();
        let tasks=projects[0]["tasks"]["value"]["items"].as_array().unwrap();
        let held=tasks.iter().find(|r|r["task"]==task).unwrap();
        assert_eq!(held["held"],true);
        assert!(held["run"]["id"].as_i64().is_some());
        assert_eq!(held["run"]["model"],json!({"asked":"opus","effort_asked":"low","runs_on":{"model":"claude-haiku-5-5","effort":"max","seen_at":"2026-12-02T10:01:00.000Z"}}));
        assert_eq!(tasks.iter().find(|r|r["task"]==waiting).unwrap()["start"]["state"],"pending");
        assert!(!reply.to_string().contains("private native"));
        let brief=w.bridge.app_control("s1","hands",AppControlRequest::MachineState{brief:true,whole:false},w.proof.as_ref()).await.unwrap();
        assert_eq!(brief["result"]["native"],json!([{"project":"pilot","tasks":{"held":1,"starting":1}}]));
        assert!(!brief.to_string().contains("private native"));
    }

    /// A controller starts a task with a saved Codex row (`model_id`): the
    /// run is a Codex worker's, in a worktree bot-hq made, its brief sent on
    /// a checked thread; the task's read says so, and a stop reaches it. A
    /// row whose model the worker daemon does not offer starts nothing.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_controller_starts_a_task_with_a_saved_codex_row() {
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let w = world_of(None, Some(daemons.clone() as Arc<dyn crate::native::codex::workers::Daemons>)).await;
        w.bridge.bind_native(&w.owner);
        let home = w.dir.path().join("worker");
        fs::create_dir(&home).unwrap();
        for (id, model) in [("worker", "gpt-6.2-sol"), ("unlisted", "gpt-0-none")] {
            sqlx::query("INSERT INTO models (id, display_name, model_name, claude_config_dir, runtime) VALUES (?, ?, ?, ?, 'codex')")
                .bind(id).bind(id).bind(model).bind(home.to_str()).execute(w.storage.pool()).await.unwrap();
        }
        let made = w.ask(json!({"operation": "task_write", "project": "pilot", "title": "Look around", "brief": "Write REPORT.md."})).await.unwrap();
        let task = made["answer"]["task"].as_i64().unwrap();
        w.ask(json!({"operation": "task_mark", "project": "pilot", "task": task, "status": "agreed"})).await.unwrap();
        let refused = w.ask(json!({"operation": "task_start", "project": "pilot", "task": task, "model_id": "unlisted"})).await.unwrap();
        assert_eq!(refused["answer"]["code"], "model_not_listed", "{refused}");
        assert_eq!(daemons.daemon.calls_of("thread/start"), 0);
        // An effort the model does not list is refused; one only Codex has (not Claude's) is taken.
        let refused = w.ask(json!({"operation": "task_start", "project": "pilot", "task": task, "model_id": "worker", "effort": "max"})).await.unwrap();
        assert_eq!(refused["answer"]["code"], "effort_not_offered", "{refused}");
        assert_eq!(daemons.daemon.calls_of("thread/start"), 0);
        assert_eq!(refused.get("warning"), None);
        w.storage.set_account_mark(home.to_str().unwrap(), "", "", None, None, "Signed out").await.unwrap();
        let refused = w.ask(json!({"operation": "task_start", "project": "pilot", "task": task, "model_id": "worker", "effort": "max"})).await.unwrap();
        assert_eq!(refused.get("warning"), None, "nothing was started: {refused}");
        let started = w.ask(json!({"operation": "task_start", "project": "pilot", "task": task, "model_id": "worker", "effort": "ultra"})).await.unwrap();
        assert_eq!((started["did"].clone(), started["answer"]["code"].clone()), (json!(true), json!("started")), "{started}");
        assert!(started["warning"].as_str().is_some_and(|line| line.contains("\"Signed out\"")), "started, and told that the provider refuses it: {started}");
        let calls = daemons.daemon.with(|s| s.calls.clone());
        assert_eq!(calls.iter().filter(|(m, _)| m == "turn/start").count(), 1);
        assert!(calls.iter().any(|(m, p)| m == "turn/start" && p["effort"] == "ultra"));
        assert!(calls.iter().any(|(m, p)| m == "thread/start" && p["model"] == "gpt-6.2-sol"));
        let read = w.ask(json!({"operation": "task_read", "project": "pilot", "task": task})).await.unwrap();
        let run = &read["answer"]["run"];
        assert_eq!((run["runtime"].clone(), run["codex"]["dispatch"].clone()), (json!("codex"), json!("accepted")), "{read}");
        assert!(run["codex"]["thread"].as_str().is_some_and(|thread| thread.starts_with("th-")), "{read}");
        let stopped = w.ask(json!({"operation": "task_stop", "project": "pilot", "task": task})).await.unwrap();
        assert_eq!(stopped["report"]["code"], "stopped", "{stopped}");
        assert_eq!(daemons.daemon.calls_of("turn/interrupt"), 1);
    }

    /// A controller makes a task, agrees it, starts it, reads it, sends its
    /// session a message, drops that message, holds and stops the task: all
    /// of it written down in the planner as a Driver's, none as the user's,
    /// and each change's audit row names what it made there.
    #[tokio::test]
    async fn a_controller_runs_a_task_from_its_making_to_its_stop_and_none_of_it_is_the_users() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let planner = w.planner().await;

        let listed = w.ask(json!({"operation": "projects"})).await.unwrap();
        assert_eq!(listed["projects"].as_array().unwrap().iter().map(|one| one["project"].as_str().unwrap()).collect::<Vec<_>>(), ["pilot"]);
        assert_eq!(w.audited().await, ("native_projects".to_string(), "ok".to_string(), json!({"operation": "projects"})));


        let made = w.ask(json!({"operation": "task_write", "project": "pilot", "title": "Fix the export button", "brief": "Make it download a CSV."})).await.unwrap();
        assert_eq!(made["did"], true, "{made}");
        let task = made["answer"]["task"].as_i64().expect("the new task's id");
        let (operation, outcome, detail) = w.audited().await;
        assert_eq!((operation.as_str(), outcome.as_str()), ("native_task_write", "ok"));
        assert_eq!((detail["project"].clone(), detail["did"].clone(), detail["task"].clone(), detail["number"].clone(), detail["status"].clone()), (json!("pilot"), json!(true), json!(task), json!(1), json!("idea")), "{detail}");

        let marked = w.ask(json!({"operation": "task_mark", "project": "pilot", "task": task, "status": "agreed"})).await.unwrap();
        assert_eq!((marked["did"].clone(), marked["answer"]["status"].clone()), (json!(true), json!("agreed")), "{marked}");
        let started = w.ask(json!({"operation": "task_start", "project": "pilot", "task": task})).await.unwrap();
        assert_eq!((started["did"].clone(), started["answer"]["code"].clone()), (json!(true), json!("started")), "{started}");
        let (operation, outcome, detail) = w.audited().await;
        let (op, run): (i64, i64) = sqlx::query_as("SELECT id, run_id FROM ops WHERE kind = 'start'").fetch_one(&planner).await.unwrap();
        assert_eq!((operation.as_str(), outcome.as_str()), ("native_task_start", "ok"));
        assert_eq!((detail["op"].clone(), detail["run"].clone(), detail["task"].clone()), (json!(op), json!(run), json!(task)), "the audit row does not name the planner's own rows: {detail}");

        let read = w.ask(json!({"operation": "task_read", "project": "pilot", "task": task})).await.unwrap();
        assert_eq!((read["did"].clone(), read["answer"]["status"].clone(), read["answer"]["run"]["run"].clone()), (json!(true), json!("running"), json!(run)), "{read}");

        let sent = w.ask(json!({"operation": "task_follow_up", "project": "pilot", "task": task, "run": run, "text": "Also update the README."})).await.unwrap();
        let tag = sent["answer"]["tag"].as_str().expect("the message's tag").to_string();
        assert_eq!(w.audited().await.2["tag"], json!(tag));
        // What only the user may do in the planner is the controller's too.
        let dropped = w.ask(json!({"operation": "message_cancel", "project": "pilot", "task": task, "tag": tag})).await.unwrap();
        assert_eq!(dropped["dropped"], true, "{dropped}");
        assert!(refused(w.ask(json!({"operation": "message_cancel", "project": "pilot", "task": task, "tag": "fu-ffffffffffff"})).await).contains("has no message"));
        let held = w.ask(json!({"operation": "task_hold", "project": "pilot", "task": task, "on": true})).await.unwrap();
        assert_eq!(held["hold"], true);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT hold FROM tasks").fetch_one(&planner).await.unwrap(), 1);
        let stopped = w.ask(json!({"operation": "task_stop", "project": "pilot", "task": task, "run": run})).await.unwrap();
        assert_ne!(stopped["report"]["code"], "users_only", "{stopped}");
        let stop: i64 = sqlx::query_scalar("SELECT id FROM ops WHERE kind = 'stop'").fetch_one(&planner).await.expect("the stop is on record");
        assert_eq!((stopped["report"]["op"].clone(), w.audited().await.2["op"].clone()), (json!(stop), json!(stop)));

        // Nothing of it is the user's in the planner's own records, or in the task's file.
        let by: Vec<String> = sqlx::query_scalar("SELECT requested_by FROM ops UNION ALL SELECT from_actor FROM follow_ups UNION ALL SELECT status_by FROM tasks").fetch_all(&planner).await.unwrap();
        assert!(by.len() >= 4 && by.iter().all(|who| who == "driver"), "{by:?}");
        let file = fs::read_to_string(w.dir.path().join("library/projects/pilot/tasks/001-fix-the-export-button.md")).unwrap();
        assert!(file.contains(" · driver · agreed") && !file.contains(" · you · "), "{file}");
        // And each call is the controller's in the audit, by its name.
        let rows: Vec<(String, String, String)> = sqlx::query_as("SELECT source_session, source_slug, operation FROM application_control_audit ORDER BY id").fetch_all(w.storage.pool()).await.unwrap();
        assert!(rows.iter().all(|(session, slug, operation)| session == "s1" && slug == "hands" && operation.starts_with("native_")), "{rows:?}");

        // The controller's tools for the project are kept (a receipt lives from a read to the
        // write), and go with its session, not with another's.
        let kept = || w.bridge.native_tools.lock().unwrap().len();
        assert_eq!(kept(), 1);
        w.bridge.unregister_session("another").await;
        assert_eq!(kept(), 1);
        w.bridge.unregister_session("s1").await;
        assert_eq!(kept(), 0);
    }

    /// What is refused, and that a refusal changes nothing: a caller without
    /// the grant, a task named under another project, a field that is not
    /// the operation's, an operation there is not, a limit out of range; and
    /// a change of a controller that the user paused, or whose grant was
    /// taken back, while its reads go on only with the grant.
    #[tokio::test]
    async fn what_a_controller_is_refused_changes_nothing() {
        let w = world().await;
        // Before the app has made the area's owner known: said, and audited as failed.
        assert!(refused(w.ask(json!({"operation": "projects"})).await).contains("not part of this run"));
        assert_eq!(w.audited().await.1, "failed");
        w.bridge.bind_native(&w.owner);
        let planner = w.planner().await;

        assert!(refused(w.ask_as("eyes", json!({"operation": "projects"})).await).contains("not granted"));
        let made = w.ask(json!({"operation": "task_write", "project": "pilot", "title": "One", "brief": "Do it."})).await.unwrap();
        let task = made["answer"]["task"].as_i64().unwrap();
        w.storage.upsert_project("other", "other", None, None, None).await.unwrap();
        for wrong in [
            json!({"operation": "task_hold", "project": "other", "task": task, "on": true}),
            json!({"operation": "task_stop", "project": "other", "task": task}),
            json!({"operation": "task_hold", "project": "pilot", "task": task, "on": true, "also": 1}),
            json!({"operation": "task_hold", "project": "pilot", "task": task}),
            json!({"operation": "task_explode", "project": "pilot", "task": task}),
            json!({"project": "pilot", "task": task}),
            json!({"operation": "project_set_limit", "project": "pilot", "most": 99}),
            json!({"operation": "project_enable", "project": "nowhere"}),
        ] {
            let said = refused(w.ask(wrong.clone()).await);
            assert!(!said.is_empty(), "{wrong}");
            assert_eq!(w.audited().await.1, "failed", "{wrong}: {said}");
        }
        assert_eq!(w.audited().await.0, "native_project_enable");
        let other = w.ask(json!({"operation": "task_read", "project": "other", "task": task})).await;
        assert!(refused(other).contains("not enabled"));
        assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT hold FROM tasks), (SELECT COUNT(*) FROM ops)").fetch_one(&planner).await.unwrap(), (0, 0));
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT max_running FROM projects_native").fetch_one(&planner).await.unwrap(), 3);
        w.ask(json!({"operation": "project_set_limit", "project": "pilot", "most": 5})).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT max_running FROM projects_native").fetch_one(&planner).await.unwrap(), 5);

        // The user's Pause of the controller's session stops its changes at once.
        w.tracker.set_paused(true);
        assert!(refused(w.ask(json!({"operation": "task_hold", "project": "pilot", "task": task, "on": true})).await).contains("paused"));
        w.tracker.set_paused(false);
        w.ask(json!({"operation": "task_hold", "project": "pilot", "task": task, "on": true})).await.unwrap();
        // A grant taken back from the role stops everything, reads too.
        sqlx::query("UPDATE roles SET capabilities = '[]' WHERE slug = 'hands'").execute(w.storage.pool()).await.unwrap();
        for request in [json!({"operation": "task_hold", "project": "pilot", "task": task, "on": false}), json!({"operation": "projects"})] {
            assert!(refused(w.ask(request).await).contains("revoked"));
        }
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT hold FROM tasks").fetch_one(&planner).await.unwrap(), 1, "a controller without its grant took a hold off");
    }

    /// A change that is admitted and then waits for a task's turn is asked
    /// again when it has the turn: the user's Pause of the controller's
    /// session during that wait wins, and nothing is saved or stopped. The
    /// same wait without a Pause ends in the change (EYES-2 69ef4cc7).
    #[tokio::test]
    async fn a_change_that_waited_for_its_turn_is_refused_when_its_controller_was_paused_meanwhile() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let planner = w.planner().await;
        let message = |task: i64| json!({"operation": "task_follow_up", "project": "pilot", "task": task, "run": task, "text": "Go on."});

        // Without a Pause: the message waits for the start, and is saved once the start is through.
        let (first, starting, gate) = w.a_start_held_at_its_launch("One").await;
        let waiting = w.asking(message(first));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!waiting.is_finished(), "the message did not wait for the task's turn");
        gate.add_permits(1);
        starting.await.unwrap();
        let sent = waiting.await.unwrap().unwrap();
        assert_eq!(sent["did"], true, "{sent}");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM follow_ups").fetch_one(&planner).await.unwrap(), 1);

        // With one: both changes that waited are refused, and none of them took effect.
        let (second, starting, gate) = w.a_start_held_at_its_launch("Two").await;
        let (message, stop) = (w.asking(message(second)), w.asking(json!({"operation": "task_stop", "project": "pilot", "task": second})));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!message.is_finished() && !stop.is_finished(), "the changes did not wait for the task's turn");
        w.tracker.set_paused(true);
        gate.add_permits(1);
        starting.await.unwrap();
        for refused_one in [message.await.unwrap(), stop.await.unwrap()] {
            let said = refused(refused_one);
            assert!(said.contains("paused"), "{said}");
        }
        assert_eq!(sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT COUNT(*) FROM follow_ups), (SELECT COUNT(*) FROM ops WHERE kind <> 'start')").fetch_one(&planner).await.unwrap(), (1, 0), "a change of a paused controller took effect");
        let outcomes: Vec<String> = sqlx::query_scalar("SELECT outcome FROM application_control_audit ORDER BY id DESC LIMIT 2").fetch_all(w.storage.pool()).await.unwrap();
        assert_eq!(outcomes, ["failed", "failed"]);
    }

    /// A change asked under a `request_id` is made once: asked again under
    /// it (a reply that was lost), it is answered from the first call's
    /// record and nothing is done; two at once make one; the same id with
    /// another request is refused; a first call that failed is not tried
    /// again under its id, and says what it failed with.
    #[tokio::test]
    async fn a_change_asked_again_under_its_request_id_is_not_made_again() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let planner = w.planner().await;
        let (task, starting, gate) = w.a_start_held_at_its_launch("One").await;
        gate.add_permits(1);
        starting.await.unwrap();
        let messages = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM follow_ups").fetch_one(&planner).await.unwrap() };
        let message = |id: &str, text: &str| json!({"operation": "task_follow_up", "project": "pilot", "task": task, "run": 1, "text": text, "request_id": id});

        let with_reason = |request: Value, why: &str| {
            let request: AppControlRequest = serde_json::from_value(json!({"action":"native","request":request,"why":why})).unwrap();
            w.bridge.app_control("s1", "hands", request, w.proof.as_ref())
        };
        let first = with_reason(message("m-1", "Go on."), "first attempt").await.unwrap()["result"].clone();
        let tag = first["answer"]["tag"].as_str().expect("the message's tag").to_string();
        let (_, _, detail) = w.audited().await;
        assert_eq!((detail["request_id"].clone(), detail["tag"].clone()), (json!("m-1"), json!(tag)), "{detail}");
        let first_audit: i64 = sqlx::query_scalar("SELECT MAX(id) FROM application_control_audit").fetch_one(w.storage.pool()).await.unwrap();
        // The same fields in another order are the same request.
        let again = with_reason(json!({"request_id": "m-1", "text": "Go on.", "run": 1, "task": task, "project": "pilot", "operation": "task_follow_up"}), "retry reason").await.unwrap()["result"].clone();
        let log = w.storage.session_document_by_slug("s1", "driver-log").await.unwrap().unwrap().body;
        assert!(log.contains("first attempt") && log.contains("retry reason") && log.contains("repeat"), "{log}");
        assert!(!again.to_string().contains("first attempt"));
        assert_eq!((again["repeated"].clone(), again["first_audit_id"].clone(), again["first_outcome"].clone(), again["first_made"].clone(), again["first_result"]["tag"].clone()), (json!(true), json!(first_audit), json!("ok"), json!(true), json!(tag)), "{again}");
        assert_eq!(messages().await, 1, "a repeated request was made again");
        assert_eq!(w.audited().await.2["repeat_of"], json!(first_audit));
        // Another request under the same id is refused, and one under no id is made as ever.
        assert!(refused(w.ask(message("m-1", "Stop.")).await).contains("names one request"));
        assert_eq!(messages().await, 1);
        w.ask(json!({"operation": "task_follow_up", "project": "pilot", "task": task, "run": 1, "text": "Go on."})).await.unwrap();
        assert_eq!(messages().await, 2);
        // Two at once under one id: one message. A third call follows the call that made it,
        // whichever of the two has the lower audit id.
        let (a, b) = tokio::join!(w.ask(message("m-2", "And this.")), w.ask(message("m-2", "And this.")));
        let (a, b) = (a.unwrap(), b.unwrap());
        let (made_it, repeat) = if a["repeated"] == true { (&b, &a) } else { (&a, &b) };
        assert_eq!((repeat["repeated"].clone(), made_it["repeated"].clone(), messages().await), (json!(true), Value::Null, 3));
        let third = w.ask(message("m-2", "And this.")).await.unwrap();
        assert_eq!((third["first_audit_id"].clone(), third["first_result"]["tag"].clone(), third["first_made"].clone()), (repeat["first_audit_id"].clone(), made_it["answer"]["tag"].clone(), json!(true)), "{third}");
        assert_eq!(messages().await, 3);
        // A first call that failed is not tried again under its id, and its failure is said.
        let failing = json!({"operation": "task_follow_up", "project": "pilot", "task": task, "run": 99, "text": "Go on.", "request_id": "m-3"});
        let failed = w.ask(failing.clone()).await.unwrap();
        assert_eq!(failed["did"], false, "{failed}");
        let again = w.ask(failing).await.unwrap();
        assert_eq!((again["repeated"].clone(), again["first_made"].clone(), again["first_result"]["did"].clone()), (json!(true), json!(false), json!(false)), "{again}");
        assert!(again["means"].as_str().unwrap().contains("does NOT say the change was made"), "{again}");
        // A stop that Claude Code did not confirm, and a removal it did not make: each is an
        // answer, with its operation in the planner, and neither is a change that was made. A
        // repeat says exactly that, by the same operation (EYES-2 a3b745e2).
        for (operation, id) in [("task_stop", "x-1"), ("task_remove", "x-2")] {
            let asked = json!({"operation": operation, "project": "pilot", "task": task, "request_id": id});
            let first = w.ask(asked.clone()).await.unwrap();
            let (state, op) = (first["report"]["state"].as_str().unwrap().to_string(), first["report"]["op"].as_i64().expect("the operation's id"));
            assert_ne!(state, "succeeded", "the stand-in for Claude Code did this after all: {first}");
            let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops").fetch_one(&planner).await.unwrap();
            let again = w.ask(asked).await.unwrap();
            assert_eq!((again["repeated"].clone(), again["first_outcome"].clone(), again["first_made"].clone()), (json!(true), json!("ok"), json!(false)), "{operation}: {again}");
            assert_eq!((again["first_result"]["state"].clone(), again["first_result"]["code"].clone(), again["first_result"]["op"].clone()), (json!(state), first["report"]["code"].clone(), json!(op)), "{operation}: {again}");
            assert!(again["means"].as_str().unwrap().contains("does NOT say the change was made"), "{again}");
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ops").fetch_one(&planner).await.unwrap(), before, "{operation} was asked of the area again");
        }
        let failing = json!({"operation": "task_stop", "project": "pilot", "task": 999, "request_id": "s-1"});
        assert!(refused(w.ask(failing.clone()).await).contains("no task 999"));
        let (_, outcome, detail) = w.audited().await;
        assert_eq!((outcome.as_str(), detail["request_id"].clone()), ("failed", json!("s-1")), "a failure took the request's id out of its record: {detail}");
        let again = w.ask(failing).await.unwrap();
        assert_eq!((again["repeated"].clone(), again["first_outcome"].clone()), (json!(true), json!("failed")), "{again}");
        assert!(again["error"].as_str().is_some_and(|error| error.contains("no task 999")), "{again}");
        // An id is the caller's own word: a malformed one is refused, and a read takes none.
        assert!(refused(w.ask(json!({"operation": "task_stop", "project": "pilot", "task": task, "request_id": "has spaces"})).await).contains("request_id"));
        let read = w.ask(json!({"operation": "task_read", "project": "pilot", "task": task, "request_id": "r-1"})).await.unwrap();
        assert_eq!(read["did"], false, "a read took a request id: {read}");
    }

    /// A stand-in for Claude Code's client, and for Claude Code at its trust
    /// prompt: it says that it is there, and says back each line it is given.
    const ECHOES: &str = "echo ready; while IFS= read -r line; do echo \"got:$line\"; done";

    /// A controller opens a task's terminal, reads it, types into it and
    /// closes it: what it types reaches the client, and the terminal of a
    /// run that is not the task's, or that is not open, is not reached.
    #[tokio::test]
    async fn a_controller_opens_reads_types_into_and_closes_a_tasks_terminal() {
        let w = world_with(Some(ECHOES)).await;
        w.bridge.bind_native(&w.owner);
        let (task, starting, gate) = w.a_start_held_at_its_launch("One").await;
        gate.add_permits(1);
        starting.await.unwrap();
        let at = |operation: &str| json!({"operation": operation, "project": "pilot", "task": task, "run": 1});
        assert!(refused(w.ask(at("terminal_read")).await).contains("is not open"));
        let opened = w.ask(at("terminal_open")).await.unwrap();
        assert_eq!(opened["opened"], true, "{opened}");
        assert!(opened["screen"].as_str().unwrap().contains("ready"), "the opening did not wait for what the client draws first: {opened}");
        let view = opened["view"].as_i64().expect("the view's number");
        let read = w.ask(at("terminal_read")).await.unwrap();
        assert!(read["screen"].as_str().unwrap().contains("ready") && read["ended"] == false, "{read}");
        let terminal = read["terminal"].as_u64().expect("the terminal's number");
        assert_eq!(opened["terminal"], json!(terminal));
        let mut typing = at("terminal_type");
        typing["terminal"] = json!(terminal);
        typing["at"] = read["end"].clone();
        typing["text"] = json!("hello there");
        typing["keys"] = json!(["enter"]);
        let typed = w.ask(typing).await.unwrap();
        assert!(typed["screen"].as_str().unwrap().contains("got:hello there"), "{typed}");
        // The audit keeps who, where, how much and which keys: never the text (a prompt may hide it).
        let (_, _, detail) = w.audited().await;
        assert_eq!((detail["typed"].clone(), detail["run"].clone(), detail["terminal"].clone()), (json!("11 bytes of text + keys enter"), json!(1), json!(terminal)), "{detail}");
        assert!(!detail.to_string().contains("hello"), "the audit kept what was typed: {detail}");
        // Another run, another terminal than the one that is open, a read the terminal has printed
        // past, a key there is not, no terminal named and nothing to type: refused, and nothing
        // reaches the client.
        for (wrong, why) in [
            (json!({"run": 9, "terminal": terminal, "text": "x"}), "has no run 9"),
            (json!({"run": 1, "terminal": terminal + 1, "text": "x", "keys": ["enter"]}), "is no longer the one that is open"),
            (json!({"run": 1, "terminal": terminal, "at": read["end"], "text": "x", "keys": ["enter"]}), "has printed more since that read"),
            (json!({"run": 1, "terminal": terminal, "keys": ["f13"]}), "no key"),
            (json!({"run": 1, "text": "x"}), "`terminal` is needed"),
            (json!({"run": 1, "terminal": terminal}), "are needed"),
        ] {
            let mut asked = at("terminal_type");
            for (key, value) in wrong.as_object().unwrap() {
                asked[key] = value.clone();
            }
            let said = refused(w.ask(asked).await);
            assert!(said.contains(why), "{said}");
        }
        assert!(!w.ask(at("terminal_read")).await.unwrap()["screen"].as_str().unwrap().contains("got:x"));
        let closed = w.ask(json!({"operation": "terminal_close", "project": "pilot", "task": task, "view": view})).await.unwrap();
        assert_eq!(closed["closed"], true, "{closed}");
    }

    /// The screen a read shows and the end it names are of one look at the
    /// terminal. The stand-in prints numbered lines of twelve bytes as fast as
    /// it can, without end; in every read the last whole line on the screen is the line
    /// the end falls in or just after. Read one after the other, the end
    /// would run ahead of the screen (EYES-2 a24bae1b).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_read_shows_the_screen_and_its_end_from_one_look() {
        let w = world_with(Some("i=0; while :; do i=$((i+1)); printf 'L%09d\\n' $i; done")).await;
        w.bridge.bind_native(&w.owner);
        let (task, starting, gate) = w.a_start_held_at_its_launch("One").await;
        gate.add_permits(1);
        starting.await.unwrap();
        let at = |operation: &str| json!({"operation": operation, "project": "pilot", "task": task, "run": 1});
        assert_eq!(w.ask(at("terminal_open")).await.unwrap()["opened"], true);
        let (mut reads, mut moving) = (0, 0);
        let mut before = 0;
        while reads < 150 {
            let read = w.ask(at("terminal_read")).await.unwrap();
            let (end, screen) = (read["end"].as_u64().unwrap(), read["screen"].as_str().unwrap().to_string());
            let Some(last) = screen.lines().rev().find_map(|line| line.strip_prefix('L').filter(|digits| digits.len() == 9).and_then(|digits| digits.parse::<u64>().ok())) else { continue };
            reads += 1;
            // Line n ends at byte 12n (its `\r\n` from the terminal included): the end is in the
            // line after the last one with all its digits, or at its start. That line's digits can
            // be on the screen before its `\r\n` has come, so the end may also be 1 or 2 bytes
            // short of 12n (seen on Linux: 12n - 2).
            assert!((12 * last - 2..12 * (last + 1)).contains(&end), "the screen ends with line {last}, and its end is said to be {end}");
            moving += usize::from(end != before);
            before = end;
        }
        assert!(moving > 20, "the terminal stood still in {reads} reads: nothing was shown by this");
    }

    #[tokio::test]
    async fn saved_model_setup_uses_the_selected_or_failed_starts_account() {
        use std::os::unix::fs::PermissionsExt;
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let bin = w.dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(bin.join("claude"), r#"#!/bin/sh
echo started >> "$0.started"
echo "account=${CLAUDE_CONFIG_DIR-unset}"
sleep 30
"#).unwrap();
        fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
        *w.bridge.native_setup_env.lock().unwrap() = Some(vec![
            ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()).into()),
            ("CLAUDE_CONFIG_DIR".into(), "app-account".into()),
        ]);
        let folder = w.dir.path().join("account");
        fs::create_dir(&folder).unwrap();
        sqlx::query("INSERT INTO models (id, display_name, model_name, claude_config_dir) VALUES ('builder', 'Builder', 'opus', ?)")
            .bind(folder.to_str()).execute(w.storage.pool()).await.unwrap();
        let task = w.owner.admit().unwrap().create("pilot", "Setup", None, "Check.", Actor::User).await.unwrap().task;
        let planner = w.planner().await;
        let failure = sqlx::query("INSERT INTO ops (task_id, kind, requested_by, payload, state, outcome) VALUES (?, 'start', 'driver', ?, 'failed', 'needs_trust: checkout')")
            .bind(task).bind(json!({"selection":{"model_id":"builder"}, "chosen":{"account_dir":folder}}).to_string())
            .execute(&planner).await.unwrap().last_insert_rowid();
        for request in [json!({"model_id":"builder"}), json!({"task":task, "failure":failure})] {
            let mut request = request;
            request["operation"] = json!("setup_open");
            request["project"] = json!("pilot");
            let opened = w.ask(request).await.unwrap();
            let account = format!("account={}", folder.display());
            assert!(w.setup_shows(&opened, &account).await.contains(&account), "{opened}");
            w.ask(json!({"operation":"setup_close", "project":"pilot", "attempt":opened["attempt"]})).await.unwrap();
            sqlx::query("DELETE FROM models WHERE id = 'builder'").execute(w.storage.pool()).await.unwrap();
        }
        let starts = bin.join("claude.started");
        let before = fs::read_to_string(&starts).unwrap();
        assert_eq!(before.lines().count(), 2);
        fs::remove_dir(&folder).unwrap();
        let retry = json!({"operation":"setup_open", "project":"pilot", "task":task, "failure":failure});
        // The absolute folder the failed start used has disappeared. "." exists, but is relative.
        for recorded in [folder.to_str().unwrap(), "."] {
            sqlx::query("UPDATE ops SET payload = json_set(payload, '$.chosen.account_dir', ?) WHERE id = ?")
                .bind(recorded).bind(failure).execute(&planner).await.unwrap();
            let reply = w.ask(retry.clone()).await;
            let registered = w.owner.admit().unwrap().runner.setup_live("pilot");
            if let Ok(opened) = &reply {
                w.ask(json!({"operation":"setup_close", "project":"pilot", "attempt":opened["attempt"]})).await.unwrap();
            }
            assert_eq!(fs::read_to_string(&starts).unwrap(), before, "Claude was started for {recorded}");
            assert!(!registered, "setup was registered for {recorded}");
            assert!(refused(reply).contains("account_folder_missing"));
        }
        // Schema-7 starts have no recorded account. Setup uses the default even when the app has its own folder.
        sqlx::query("UPDATE ops SET payload = ? WHERE id = ?")
            .bind(json!({"selection":{"model":"opus"}}).to_string()).bind(failure).execute(&planner).await.unwrap();
        let opened = w.ask(retry).await.unwrap();
        assert!(w.setup_shows(&opened, "account=unset").await.contains("account=unset"), "{opened}");
        w.ask(json!({"operation":"setup_close", "project":"pilot", "attempt":opened["attempt"]})).await.unwrap();
    }

    /// A controller opens the checkout's setup terminal of a project, reads
    /// Claude Code's prompt there, answers it and ends it; while it is open
    /// the project's record names it, and afterwards it does not.
    #[tokio::test]
    async fn a_controller_answers_the_checkouts_setup_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        // A stand-in for `claude` on the PATH the terminal is started with.
        let bin = w.dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("claude"), "#!/bin/sh\necho 'Do you trust the files in this folder?'\nIFS= read -r answer\necho \"answered:[$answer]\"\nsleep 30\n").unwrap();
        fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
        *w.bridge.native_setup_env.lock().unwrap() = Some(vec![("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()).into()), ("HOME".into(), w.dir.path().join("home").into_os_string())]);

        assert!(refused(w.ask(json!({"operation": "setup_open", "project": "pilot", "task": 1})).await).contains("go together"));
        let opened = w.ask(json!({"operation": "setup_open", "project": "pilot"})).await.unwrap();
        let attempt = opened["attempt"].as_str().expect("the attempt").to_string();
        assert!(w.setup_shows(&opened, "Do you trust the files in this folder?").await.contains("Do you trust the files in this folder?"), "{opened}");
        assert!(w.owner.admit().unwrap().runner.setup_live("pilot"));
        assert!(refused(w.ask(json!({"operation": "setup_open", "project": "pilot"})).await).contains("already open"));
        // Of another project it is not reached.
        w.storage.upsert_project("other", "other", None, None, None).await.unwrap();
        assert!(refused(w.ask(json!({"operation": "setup_type", "project": "other", "attempt": attempt, "terminal": opened["terminal"], "keys": ["enter"]})).await).contains("is not `other`'s"));
        let terminal = opened["terminal"].clone();
        assert!(refused(w.ask(json!({"operation": "setup_type", "project": "pilot", "attempt": attempt, "terminal": 999_999, "keys": ["enter"]})).await).contains("is no longer the one that is open"));
        let typed = w.ask(json!({"operation": "setup_type", "project": "pilot", "attempt": attempt, "terminal": terminal, "text": "1", "keys": ["enter"]})).await.unwrap();
        assert!(typed["screen"].as_str().unwrap().contains("answered:[1]"), "{typed}");
        let read = w.ask(json!({"operation": "setup_read", "project": "pilot", "attempt": attempt, "lines": 5})).await.unwrap();
        assert!(read["screen"].as_str().unwrap().contains("answered:[1]") && read["ended"] == false, "{read}");
        let closed = w.ask(json!({"operation": "setup_close", "project": "pilot", "attempt": attempt})).await.unwrap();
        assert_eq!(closed["closed"], true, "{closed}");
        for _ in 0..200 {
            if !w.owner.admit().unwrap().runner.setup_live("pilot") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!w.owner.admit().unwrap().runner.setup_live("pilot"), "the project still has a setup terminal on record");
        assert!(refused(w.ask(json!({"operation": "setup_read", "project": "pilot", "attempt": attempt})).await).contains("no setup terminal"));
    }

    /// Two registrations of one name with two checkouts, at once: one makes
    /// the project and its checkout stands; the other changes nothing. The
    /// winner's own call again finishes what a broken registration left,
    /// and is no second project (EYES-2 cb696892).
    #[tokio::test]
    async fn of_two_registrations_of_one_name_one_wins_and_keeps_its_checkout() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let root = w.dir.path();
        let register = |clone: &str| json!({"operation": "project_register", "project": "planner", "repo_path": root.join(clone).to_str().unwrap()});
        let (second, third) = tokio::join!(w.ask(register("second")), w.ask(register("third")));
        let (won, lost) = match (second, third) {
            (Ok(_), Err(lost)) => ("second", lost),
            (Err(lost), Ok(_)) => ("third", lost),
            (a, b) => panic!("not exactly one registration won: {a:?} / {b:?}"),
        };
        assert!(format!("{lost:#}").contains("another repository"), "{lost:#}");
        let bound = |storage: Storage| async move { storage.get_project("planner").await.unwrap().unwrap().working_repo_path };
        assert_eq!(bound(w.storage.clone()).await.as_deref(), root.join(won).to_str());
        // Its library folder lost a file, as after a registration that broke off: the same call puts it back.
        let starter = root.join("library/projects/planner/conventions.md");
        fs::remove_file(&starter).unwrap();
        let again = w.ask(register(won)).await.unwrap();
        assert_eq!((again["registered"].clone(), again["already_registered"].clone(), starter.exists()), (json!(false), json!(true), true), "{again}");
        assert_eq!(bound(w.storage.clone()).await.as_deref(), root.join(won).to_str());
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE name = 'planner'").fetch_one(w.storage.pool()).await.unwrap(), 1);
    }

    /// A checkout that is no project of bot-hq's yet is registered, enabled
    /// and paused with every other project, from the controller's side; a
    /// folder that is no git checkout, and one that is another project's,
    /// are refused.
    #[tokio::test]
    async fn a_controller_registers_and_enables_a_project_and_pauses_them_all() {
        let w = world().await;
        w.bridge.bind_native(&w.owner);
        let planner = w.planner().await;
        let root = w.dir.path();
        fs::create_dir_all(root.join("plain")).unwrap();
        for (name, path, why) in [("plain", root.join("plain"), "no git checkout"), ("again", root.join("user"), "already"), ("gone", root.join("nowhere"), "could not be read")] {
            let said = refused(w.ask(json!({"operation": "project_register", "project": name, "repo_path": path.to_str().unwrap()})).await);
            assert!(said.contains(why), "{name}: {said}");
            assert!(w.storage.get_project(name).await.unwrap().is_none(), "{name} was registered all the same");
        }
        let second = root.join("second");
        let registered = w.ask(json!({"operation": "project_register", "project": "planner", "repo_path": second.to_str().unwrap(), "description": "The planner."})).await.unwrap();
        assert_eq!(registered["registered"], true);
        assert_eq!(w.storage.get_project("planner").await.unwrap().unwrap().working_repo_path.as_deref(), second.to_str());
        assert!(root.join("library/projects/planner/conventions.md").exists(), "a registered project got no library folder");
        w.ask(json!({"operation": "project_enable", "project": "planner"})).await.unwrap();
        let listed = w.ask(json!({"operation": "projects"})).await.unwrap();
        assert_eq!(listed["projects"].as_array().unwrap().len(), 2, "{listed}");
        let made = w.ask(json!({"operation": "task_write", "project": "planner", "title": "First", "brief": "Do it."})).await.unwrap();
        assert_eq!(made["did"], true, "{made}");

        let paused = w.ask(json!({"operation": "pause_all"})).await.unwrap();
        assert_eq!((paused["projects"].as_array().unwrap().len(), paused["every_session_seen_stopped"].clone()), (2, json!(true)), "{paused}");
        let by: Vec<Option<String>> = sqlx::query_scalar("SELECT paused_by FROM projects_native").fetch_all(&planner).await.unwrap();
        assert_eq!(by, [Some("driver:all".to_string()), Some("driver:all".to_string())]);
        let resumed = w.ask(json!({"operation": "resume_all"})).await.unwrap();
        assert_eq!(resumed["projects"].as_array().unwrap().len(), 2, "{resumed}");
        let one = w.ask(json!({"operation": "tasks_pause", "project": "planner"})).await.unwrap();
        assert_eq!((one["did"].clone(), one["answer"]["by"].clone()), (json!(true), json!("driver")), "{one}");
        assert_eq!(w.ask(json!({"operation": "resume_all"})).await.unwrap()["projects"].as_array().unwrap().len(), 0, "a project paused by itself was resumed with the others");
    }
}
