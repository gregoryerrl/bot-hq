//! What a Codex worker's run asks of the daemon, and how its answers are
//! read: pure builders and readers, apart from any connection, against the
//! app-server protocol of the pinned CLI (0.172.0; the shapes were taken from
//! its generated schema, `codex app-server generate-json-schema`).
//!
//! A reader takes only what it names and refuses an answer that lacks it:
//! an answer that cannot be read is never taken for an empty one.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

/// How many turns one page of `thread/turns/list` asks for.
pub const TURNS_PAGE: u32 = 10;
/// How many pages of one list are read at most, before the read is said to
/// be incomplete.
pub const MAX_PAGES: usize = 20;
/// How many pages of a thread's turns one observation reads at most: the
/// turns since the last one counted must all be read before any is counted.
pub const MAX_TURN_PAGES: usize = 100;

/// `thread/start`: the cwd and the model only. Everything else the run is
/// held to is the worker home's own configuration, attested before and
/// checked on the answer ([`super::daemon::check_thread`]).
pub fn thread_start(worktree: &Path, model: &str) -> Value {
    json!({"cwd": worktree, "model": model})
}

/// `thread/resume` of the run's own thread, in its own worktree (the daemon
/// echoes the cwd as given, so it is always the canonical worktree). Its
/// turns are not sent back with it: a long history is read in pages.
pub fn thread_resume(thread: &str, worktree: &Path) -> Value {
    json!({"threadId": thread, "cwd": worktree, "excludeTurns": true})
}

/// `turn/start` with one text input, marked with `tag` (kept by the daemon
/// as the user item's `clientId`), and the run's effort when it has one.
pub fn turn_start(thread: &str, text: &str, tag: &str, effort: Option<&str>) -> Value {
    let mut params = json!({
        "threadId": thread,
        "input": [{"type": "text", "text": text}],
        "clientUserMessageId": tag,
    });
    if let Some(effort) = effort {
        params["effort"] = json!(effort);
    }
    params
}

/// `thread/read` of the thread's metadata, without its turns.
pub fn thread_read(thread: &str) -> Value {
    json!({"threadId": thread, "includeTurns": false})
}

/// One page of `thread/turns/list`, newest first, with each turn's items.
pub fn turns_list(thread: &str, cursor: Option<&str>) -> Value {
    json!({"threadId": thread, "cursor": cursor, "limit": TURNS_PAGE, "sortDirection": "desc", "itemsView": "full"})
}

/// One page of the threads whose session cwd is `worktree`.
pub fn thread_list(worktree: &Path, cursor: Option<&str>) -> Value {
    json!({"cwd": worktree, "cursor": cursor, "limit": 50})
}

/// One page of `model/list`, hidden models included.
pub fn model_list(cursor: Option<&str>) -> Value {
    json!({"includeHidden": true, "cursor": cursor, "limit": 100})
}

/// One model of a `model/list` page: its `id` and `model` names, and the
/// efforts it lists (`supportedReasoningEfforts`; `None` when the answer
/// names none, which is never taken for an empty list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub names: Vec<String>,
    pub efforts: Option<Vec<String>>,
}

/// One page of `model/list`: its models, and the cursor of the next page.
pub fn read_models(answer: &Value) -> Result<(Vec<Listed>, Option<String>)> {
    let data = answer.get("data").and_then(Value::as_array).context("model/list: no data list")?;
    let mut listed = Vec::new();
    for model in data {
        let names = ["id", "model"].iter().filter_map(|field| model.get(*field).and_then(Value::as_str)).map(str::to_owned).collect();
        let efforts = match model.get("supportedReasoningEfforts").and_then(Value::as_array) {
            None => None,
            Some(options) => Some(
                options
                    .iter()
                    .map(|option| option.get("reasoningEffort").and_then(Value::as_str).map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .context("model/list: an effort option names no reasoningEffort")?,
            ),
        };
        listed.push(Listed { names, efforts });
    }
    Ok((listed, next_cursor(answer)?))
}

/// `thread/list` of the archived threads, `thread` only.
pub fn archived_list(thread: &str) -> Value {
    json!({"archived": true, "includedThreadIds": [thread], "limit": 1})
}

/// Whether a `thread/list` answer lists `thread`.
pub fn lists_thread(answer: &Value, thread: &str) -> Result<bool> {
    let data = answer.get("data").and_then(Value::as_array).context("thread/list: no data list")?;
    Ok(data.iter().any(|listed| listed.get("id").and_then(Value::as_str) == Some(thread)))
}

/// One page of the thread's listed background terminals.
pub fn terminals_list(thread: &str, cursor: Option<&str>) -> Value {
    json!({"threadId": thread, "cursor": cursor, "limit": 50})
}

pub fn thread_unsubscribe(thread: &str) -> Value {
    json!({"threadId": thread})
}

/// `turn/interrupt` of the exact turn `turn`.
pub fn turn_interrupt(thread: &str, turn: &str) -> Value {
    json!({"threadId": thread, "turnId": turn})
}

/// `thread/backgroundTerminals/terminate` of one listed process.
pub fn terminal_terminate(thread: &str, process: &str) -> Value {
    json!({"threadId": thread, "processId": process})
}

/// `thread/archive`.
pub fn thread_archive(thread: &str) -> Value {
    json!({"threadId": thread})
}

/// A thread's status as `thread/read` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadStatus {
    NotLoaded,
    Idle,
    /// At work; `waiting` when it waits on an approval or an input it will
    /// never get from bot-hq (both are refused at once).
    Active { waiting: bool },
    SystemError,
}

impl ThreadStatus {
    pub fn word(&self) -> &'static str {
        match self {
            Self::NotLoaded => "notLoaded",
            Self::Idle => "idle",
            Self::Active { .. } => "active",
            Self::SystemError => "systemError",
        }
    }
}

/// The status in a `thread/read` answer, of the thread asked for.
pub fn read_status(answer: &Value, thread: &str) -> Result<ThreadStatus> {
    let found = answer.pointer("/thread/id").and_then(Value::as_str).context("thread/read: no thread id")?;
    if found != thread {
        bail!("thread/read answered for {found}, not {thread}");
    }
    let status = answer.pointer("/thread/status").context("thread/read: no status")?;
    Ok(match status.get("type").and_then(Value::as_str) {
        Some("notLoaded") => ThreadStatus::NotLoaded,
        Some("idle") => ThreadStatus::Idle,
        Some("systemError") => ThreadStatus::SystemError,
        Some("active") => {
            let flags = status.get("activeFlags").and_then(Value::as_array).context("thread/read: an active status with no flags list")?;
            ThreadStatus::Active { waiting: !flags.is_empty() }
        }
        other => bail!("thread/read: a status this build does not know: {other:?}"),
    })
}

/// How a turn stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatus {
    InProgress,
    Completed,
    Failed,
    Interrupted,
}

impl TurnStatus {
    /// The word `codex_turns.status` keeps; none for a turn not over.
    pub fn ended(self) -> Option<&'static str> {
        match self {
            Self::InProgress => None,
            Self::Completed => Some("completed"),
            Self::Failed => Some("failed"),
            Self::Interrupted => Some("interrupted"),
        }
    }
}

/// One turn, as much of it as a run needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub id: String,
    pub status: TurnStatus,
    /// The error's message, for a failed or interrupted turn that has one.
    pub error: Option<String>,
    /// The `clientId` of the turn's first user item that has one.
    pub client_id: Option<String>,
    /// The text of the turn's first user item: the fallback by which what
    /// bot-hq sent is known when the item has no `clientId`.
    pub text: Option<String>,
}

impl Turn {
    /// Whether this turn is the one bot-hq sent under `tag`: by the item's
    /// `clientId`, or, only when the item has none, by `mark` in its text.
    pub fn sent_as(&self, tag: &str, mark: &str) -> bool {
        match &self.client_id {
            Some(id) => id == tag,
            None => !mark.is_empty() && self.text.as_deref().is_some_and(|text| text.contains(mark)),
        }
    }
}

/// One page of turns: the turns in the order given, and the cursor of the
/// next page.
pub fn read_turns(answer: &Value) -> Result<(Vec<Turn>, Option<String>)> {
    let data = answer.get("data").and_then(Value::as_array).context("thread/turns/list: no data list")?;
    let mut turns = Vec::with_capacity(data.len());
    for turn in data {
        let id = turn.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()).context("thread/turns/list: a turn with no id")?;
        let status = match turn.get("status").and_then(Value::as_str) {
            Some("inProgress") => TurnStatus::InProgress,
            Some("completed") => TurnStatus::Completed,
            Some("failed") => TurnStatus::Failed,
            Some("interrupted") => TurnStatus::Interrupted,
            other => bail!("thread/turns/list: turn {id} has a status this build does not know: {other:?}"),
        };
        let error = turn.pointer("/error/message").and_then(Value::as_str).map(str::to_owned);
        let items = turn.get("items").and_then(Value::as_array).context("thread/turns/list: a turn with no items list")?;
        let user = items.iter().find(|item| item.get("type").and_then(Value::as_str) == Some("userMessage"));
        let client_id = user.and_then(|item| item.get("clientId")).and_then(Value::as_str).map(str::to_owned);
        let text = user.and_then(|item| item.get("content")).and_then(Value::as_array).map(|inputs| {
            inputs
                .iter()
                .filter(|input| input.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|input| input.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        });
        turns.push(Turn { id: id.to_owned(), status, error, client_id, text });
    }
    Ok((turns, next_cursor(answer)?))
}

/// The text of the last agent message of `turn` in a `thread/turns/list`
/// page read with full items: a turn's final answer.
pub fn agent_text(page: &Value, turn: &str) -> Option<String> {
    let found = page.get("data")?.as_array()?.iter().find(|t| t.get("id").and_then(Value::as_str) == Some(turn))?;
    found
        .get("items")?
        .as_array()?
        .iter()
        .rev()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("agentMessage"))
        .and_then(|item| item.get("text").and_then(Value::as_str))
        .map(str::to_owned)
}

/// The turn a `turn/start` answer names.
pub fn started_turn(answer: &Value) -> Result<String> {
    answer.pointer("/turn/id").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned).context("turn/start: no turn id")
}

/// One page of `thread/list`: the ids of the threads whose cwd is exactly
/// `worktree`, and the next cursor.
pub fn read_threads_at(answer: &Value, worktree: &Path) -> Result<(Vec<String>, Option<String>)> {
    let data = answer.get("data").and_then(Value::as_array).context("thread/list: no data list")?;
    let mut ids = Vec::new();
    for thread in data {
        let id = thread.get("id").and_then(Value::as_str).context("thread/list: a thread with no id")?;
        let cwd = thread.get("cwd").and_then(Value::as_str).context("thread/list: a thread with no cwd")?;
        if Path::new(cwd) == worktree {
            ids.push(id.to_owned());
        }
    }
    Ok((ids, next_cursor(answer)?))
}

/// One listed background terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub process_id: String,
    pub command: String,
}

/// One page of `thread/backgroundTerminals/list`.
pub fn read_terminals(answer: &Value) -> Result<(Vec<Terminal>, Option<String>)> {
    let data = answer.get("data").and_then(Value::as_array).context("backgroundTerminals/list: no data list")?;
    let mut terminals = Vec::with_capacity(data.len());
    for terminal in data {
        let process_id = terminal.get("processId").and_then(Value::as_str).context("backgroundTerminals/list: a terminal with no process id")?;
        let command = terminal.get("command").and_then(Value::as_str).unwrap_or_default();
        terminals.push(Terminal { process_id: process_id.to_owned(), command: command.to_owned() });
    }
    Ok((terminals, next_cursor(answer)?))
}

/// Whether an error answer to a list of a thread's terminals says the thread
/// is not loaded (-32600 `thread not found`): not loaded, never "no jobs".
pub fn not_loaded(error: &super::rpc::RpcError) -> bool {
    error.code == -32600 && error.message.starts_with("thread not found")
}

fn next_cursor(answer: &Value) -> Result<Option<String>> {
    match answer.get("nextCursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cursor)) if !cursor.is_empty() => Ok(Some(cursor.clone())),
        Some(other) => bail!("a list answer with a cursor that is not one: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A model's efforts are read as the daemon lists them; a model that
    /// lists none says so, and an option without its word is refused.
    #[test]
    fn model_list_pages_are_read_with_each_models_efforts() {
        let page = json!({"data": [
            {"id": "a", "model": "a-1", "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "x"}, {"reasoningEffort": "ultra", "description": "y"}]},
            {"id": "b", "model": "b"}
        ], "nextCursor": "c2"});
        let (listed, next) = read_models(&page).unwrap();
        assert_eq!(next.as_deref(), Some("c2"));
        assert_eq!(listed[0], Listed { names: vec!["a".into(), "a-1".into()], efforts: Some(vec!["low".into(), "ultra".into()]) });
        assert_eq!(listed[1].efforts, None);
        assert!(read_models(&json!({"data": [{"id": "a", "supportedReasoningEfforts": [{"description": "x"}]}], "nextCursor": null})).is_err());
        assert!(read_models(&json!({"nextCursor": null})).is_err());
    }

    /// Every builder's parameters name only fields the pinned schema has,
    /// and every field it requires.
    #[test]
    fn builders_send_the_fields_the_pinned_protocol_names() {
        let wt = PathBuf::from("/w/tree");
        let cases: [(&str, Value, &[&str], &[&str]); 9] = [
            ("thread/start", thread_start(&wt, "m"), &[], &["cwd", "model"]),
            ("thread/resume", thread_resume("t", &wt), &["threadId"], &["cwd", "excludeTurns"]),
            ("turn/start", turn_start("t", "hi", "tag", Some("low")), &["input", "threadId"], &["clientUserMessageId", "effort"]),
            ("thread/read", thread_read("t"), &["threadId"], &["includeTurns"]),
            ("thread/turns/list", turns_list("t", Some("c")), &["threadId"], &["cursor", "limit", "sortDirection", "itemsView"]),
            ("thread/list", thread_list(&wt, None), &[], &["cwd", "cursor", "limit"]),
            ("thread/backgroundTerminals/list", terminals_list("t", None), &["threadId"], &["cursor", "limit"]),
            ("thread/unsubscribe", thread_unsubscribe("t"), &["threadId"], &[]),
            ("turn/start (no effort)", turn_start("t", "hi", "tag", None), &["input", "threadId"], &["clientUserMessageId"]),
        ];
        for (method, params, required, optional) in cases {
            let keys: Vec<&str> = params.as_object().unwrap().keys().map(String::as_str).collect();
            for key in &keys {
                assert!(required.contains(key) || optional.contains(key), "{method}: {key} is not a field of it");
            }
            for key in required {
                assert!(keys.contains(key), "{method}: {key} is required");
            }
        }
        assert_eq!(turn_start("t", "hi", "tag", None)["input"], json!([{"type": "text", "text": "hi"}]));
    }

    #[test]
    fn a_status_is_read_for_the_thread_asked_for_and_only_as_known() {
        let read = |status: Value| json!({"thread": {"id": "t1", "status": status}});
        assert_eq!(read_status(&read(json!({"type": "notLoaded"})), "t1").unwrap(), ThreadStatus::NotLoaded);
        assert_eq!(read_status(&read(json!({"type": "idle"})), "t1").unwrap(), ThreadStatus::Idle);
        assert_eq!(read_status(&read(json!({"type": "active", "activeFlags": []})), "t1").unwrap(), ThreadStatus::Active { waiting: false });
        assert_eq!(read_status(&read(json!({"type": "active", "activeFlags": ["waitingOnApproval"]})), "t1").unwrap(), ThreadStatus::Active { waiting: true });
        assert_eq!(read_status(&read(json!({"type": "systemError"})), "t1").unwrap(), ThreadStatus::SystemError);
        assert!(read_status(&read(json!({"type": "idle"})), "t2").is_err(), "another thread's status was taken");
        assert!(read_status(&read(json!({"type": "sleeping"})), "t1").is_err());
        assert!(read_status(&read(json!({"type": "active"})), "t1").is_err());
        assert!(read_status(&json!({"thread": {"id": "t1"}}), "t1").is_err());
    }

    #[test]
    fn turns_are_read_with_their_status_error_and_mark() {
        let page = json!({"data": [
            {"id": "u3", "status": "inProgress", "items": [{"type": "userMessage", "id": "i", "content": [], "clientId": "bhq-3"}]},
            {"id": "u2", "status": "failed", "error": {"message": "usage limit"}, "items": [{"type": "agentMessage", "id": "a"}, {"type": "userMessage", "id": "i2", "content": [{"type": "text", "text": "[follow-up fu-1 from x] go"}, {"type": "url", "url": "u"}]}]},
            {"id": "u1", "status": "completed", "items": []},
        ], "nextCursor": "next", "backwardsCursor": null});
        let (turns, next) = read_turns(&page).unwrap();
        assert_eq!(next.as_deref(), Some("next"));
        assert_eq!(turns[0], Turn { id: "u3".into(), status: TurnStatus::InProgress, error: None, client_id: Some("bhq-3".into()), text: Some(String::new()) });
        assert_eq!(turns[1], Turn { id: "u2".into(), status: TurnStatus::Failed, error: Some("usage limit".into()), client_id: None, text: Some("[follow-up fu-1 from x] go".into()) });
        assert_eq!(turns[2].text, None);
        // The mark is the fallback only where the item has no clientId.
        assert!(turns[0].sent_as("bhq-3", "anything"));
        assert!(!turns[0].sent_as("bhq-4", ""));
        assert!(!turns[0].sent_as("fu-1", "[follow-up fu-1 "), "a clientId that differs was overruled by the text");
        assert!(turns[1].sent_as("fu-1", "[follow-up fu-1 "));
        assert!(!turns[1].sent_as("fu-2", "[follow-up fu-2 "));
        assert!(!turns[1].sent_as("fu-1", ""), "an empty mark matched");
        assert!(!turns[2].sent_as("fu-1", "[follow-up fu-1 "));
        assert_eq!(turns[2].status.ended(), Some("completed"));
        assert_eq!(TurnStatus::InProgress.ended(), None);
        for broken in [
            json!({}),
            json!({"data": [{"status": "completed", "items": []}]}),
            json!({"data": [{"id": "u", "status": "paused", "items": []}]}),
            json!({"data": [{"id": "u", "status": "completed"}]}),
            json!({"data": [], "nextCursor": 7}),
        ] {
            assert!(read_turns(&broken).is_err(), "{broken} was read");
        }
    }

    #[test]
    fn threads_at_a_worktree_are_matched_exactly() {
        let wt = PathBuf::from("/w/tree");
        let page = json!({"data": [{"id": "a", "cwd": "/w/tree"}, {"id": "b", "cwd": "/w/tree2"}, {"id": "c", "cwd": "/w"}], "nextCursor": null});
        assert_eq!(read_threads_at(&page, &wt).unwrap(), (vec!["a".to_string()], None));
        assert!(read_threads_at(&json!({"data": [{"id": "a"}]}), &wt).is_err());
    }

    #[test]
    fn terminals_are_read_and_a_not_loaded_thread_is_known_by_its_error() {
        let page = json!({"data": [{"processId": "p1", "command": "sleep 9", "cwd": "/w", "itemId": "i"}], "nextCursor": "c2"});
        let (terminals, next) = read_terminals(&page).unwrap();
        assert_eq!(terminals, vec![Terminal { process_id: "p1".into(), command: "sleep 9".into() }]);
        assert_eq!(next.as_deref(), Some("c2"));
        assert!(read_terminals(&json!({"data": [{"command": "x"}]})).is_err());
        use super::super::rpc::RpcError;
        assert!(not_loaded(&RpcError { code: -32600, message: "thread not found: t1".into() }));
        assert!(!not_loaded(&RpcError { code: -32600, message: "invalid params".into() }));
        assert!(!not_loaded(&RpcError { code: -32603, message: "thread not found: t1".into() }));
        assert_eq!(started_turn(&json!({"turn": {"id": "u9", "status": "inProgress", "items": []}})).unwrap(), "u9");
        assert!(started_turn(&json!({"turn": {}})).is_err());
    }
}
