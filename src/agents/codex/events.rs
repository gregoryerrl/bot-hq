//! app-server notifications → [`AgentEvent`]s: the Codex side of the seam
//! the pump reads, mapped onto the vocabulary claude-code's stream fills so
//! nothing past `AgentHandle` knows which connector it has.
//!
//! The names are claude's on purpose: a shell command is a `Bash` tool use
//! (the pump's atomic-command check and the Tool Gate's matcher key on it),
//! a file change is `Edit` (the edit-before-Apply nudge), an MCP tool is
//! `mcp__bot-hq-signaling__<tool>` (the pump's `__peer_ack` suffix match and
//! the frontend's running-tool label). The context reading rides each
//! `thread/tokenUsage/updated` as a mid-turn usage (of the running turn only,
//! `Translator::turn`) AND is remembered for the
//! turn's completion, where the meter reads it: `last.inputTokens` is the
//! prompt size of the LAST MODEL CALL (measured across a 4-call turn:
//! 14,603 → 14,911 while `total` summed to 59,082 — plan-eyes P4), so it is
//! the numerator and `total` never is.

use crate::agents::api_error::ApiErrorClass;
use crate::agents::spawn::{AgentEvent, ContextReport, ContextVerdict};
use serde_json::Value;

use super::client::{AnsweredRequest, Incoming, Notification, ServerAnswer};

/// The MCP server name bot-hq registers with Codex (a TOML key, so no
/// hyphen) and the name claude-code's config gives the same server — the
/// tool names the pump and the UI know are built from the latter.
pub const CODEX_MCP_SERVER_NAME: &str = "bot_hq";
pub const CLAUDE_MCP_SERVER_NAME: &str = "bot-hq-signaling";

/// Per-participant translation state.
#[derive(Debug, Default)]
pub struct Translator {
    /// The latest `thread/tokenUsage/updated`: (model call prompt size,
    /// context window), for the next turn completion's context report.
    usage: Option<(u64, Option<u64>)>,
    /// The turn that runs now: started in this process and not completed. A
    /// resumed thread replays the last turn's usage report before any turn
    /// runs, and only a running turn's report is a model call.
    turn: Option<String>,
    /// The model the thread runs (for the context report's label).
    pub model: String,
    /// The model row's context window, the one the spawn asked Codex to run
    /// (`model_context_window`); `None` leaves Codex's default unchecked.
    configured_window: Option<u64>,
    /// The clamp notice is said once per thread.
    clamp_said: bool,
    /// The last compaction signal heard, to tell a compaction's two signals
    /// from two compactions ([`Translator::compaction`]).
    last_compaction: Option<CompactionSignal>,
}

/// One of the two signals Codex 0.177 gives for a compaction: the deprecated
/// `thread/compacted` notification and its replacement, a completed item of
/// type `contextCompaction`. Which of them a version sends — one, the other
/// or both — is not documented, so each counts and a pair counts once.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompactionSignal {
    item: bool,
    turn: Option<String>,
    paired: bool,
}

impl Translator {
    pub fn new(model: impl Into<String>) -> Self {
        Self { usage: None, turn: None, model: model.into(), configured_window: None, clamp_said: false, last_compaction: None }
    }

    /// Codex answered `turn/start` with this id: the turn runs, whether or not
    /// a `turn/started` says so too.
    pub fn turn_runs(&mut self, turn: &str) {
        self.turn = Some(turn.to_string());
    }

    /// The window the row asked for, so a report below it can be named.
    pub fn with_configured_window(mut self, window: Option<u64>) -> Self {
        self.configured_window = window.filter(|w| *w > 0);
        self
    }

    /// Codex clamps a `model_context_window` above the model's maximum and
    /// says nothing, so the compaction point placed from the row
    /// (`spawn::config_overrides`) sits above the window it runs. The first
    /// report that shows it names the row value to use: the reported window is
    /// the usable share of the clamped one, so the maximum is its inverse.
    fn clamp_notice(&mut self, reported: u64) -> Option<String> {
        let configured = self.configured_window?;
        if self.clamp_said || reported == 0 || reported >= super::spawn::usable_window(configured) {
            return None;
        }
        self.clamp_said = true;
        let maximum = reported * 100 / super::spawn::USABLE_WINDOW_PERCENT;
        Some(format!(
            "{}: Codex runs this model at a {}-token window, less than the {} the model row asks for. A thread resumed from before the row changed keeps the window it was created with (a new session gets the row's); otherwise Codex capped it at the model's maximum — set the row to {} in that case. Until then the compaction point placed from the row may not be reached before the backend refuses a model call.",
            self.model,
            crate::core::pump::group_thousands(reported),
            crate::core::pump::group_thousands(configured),
            crate::core::pump::group_thousands(maximum),
        ))
    }

    /// The context report for a turn completing now. Its window is the room
    /// the backend serves (`spawn::room_of_reported`), not the window Codex
    /// reports: the pump places its context rows and its compaction point
    /// from it, and Codex compacts that reserve below the room.
    fn context_report(&self) -> ContextReport {
        match self.usage.map(|(used, window)| (used, window.map(super::spawn::room_of_reported))) {
            Some((used, Some(window))) if window > 0 => {
                // The same plausibility band the claude path applies: a
                // numerator far over the denominator means the window is
                // wrong, not the agent.
                let verdict = if used as f64 > window as f64 * 1.05 {
                    ContextVerdict::ImplausibleWindow
                } else {
                    ContextVerdict::Usable
                };
                ContextReport {
                    model: Some(self.model.clone()),
                    used_tokens: Some(used),
                    reported_window: Some(window),
                    verdict,
                }
            }
            Some((used, _)) => ContextReport {
                model: Some(self.model.clone()),
                used_tokens: Some(used),
                reported_window: None,
                verdict: ContextVerdict::NoWindow,
            },
            None => ContextReport::none(ContextVerdict::NoUsage),
        }
    }

    /// Translate one incoming message into the events it means (often none).
    pub fn translate(&mut self, incoming: &Incoming) -> Vec<AgentEvent> {
        match incoming {
            Incoming::Notification(n) => self.notification(n),
            Incoming::Answered(a) => answered(a),
            Incoming::Closed => Vec::new(),
        }
    }

    fn notification(&mut self, n: &Notification) -> Vec<AgentEvent> {
        let p = &n.params;
        match n.method.as_str() {
            "item/started" => item_started(&p["item"]),
            "item/completed" if p["item"]["type"] == "contextCompaction" => self.compaction(true, p),
            "item/completed" => item_completed(&p["item"]),
            "account/rateLimits/updated" => {
                let readings = crate::core::provider_limits::codex_readings(p);
                if readings.is_empty() { Vec::new() } else { vec![AgentEvent::Meters(readings)] }
            }
            "turn/started" => {
                if let Some(id) = p["turn"]["id"].as_str() {
                    self.turn_runs(id);
                }
                Vec::new()
            }
            "thread/tokenUsage/updated" => {
                let usage = &p["tokenUsage"];
                let used = usage["last"]["inputTokens"].as_u64();
                let window = usage["modelContextWindow"].as_u64();
                match used {
                    Some(used) => {
                        self.usage = Some((used, window));
                        // A report of any other turn (the one a resumed
                        // thread replays) is a reading, not a model call: the
                        // pump would take it for a turn that never ends.
                        // One that names no turn counts while a turn runs: a real
                        // call missed would hide it from a Pause.
                        let running = self.turn.as_deref().is_some_and(|turn| p["turnId"].as_str().is_none_or(|of| of == turn));
                        let mut out = Vec::new();
                        if running {
                            out.push(AgentEvent::AssistantUsage { used_tokens: used });
                        }
                        out.extend(window.and_then(|w| self.clamp_notice(w)).map(AgentEvent::Notice));
                        out
                    }
                    None => Vec::new(),
                }
            }
            "thread/compacted" => self.compaction(false, p),
            "turn/completed" => self.turn_completed(&p["turn"]),
            "error" => {
                // Codex also announces a failing turn's error here, before
                // `turn/completed`; a transient one it will retry itself.
                if p["willRetry"].as_bool() == Some(true) {
                    return Vec::new();
                }
                vec![error_event(&p["error"])]
            }
            "hook/completed" => {
                let run = &p["run"];
                let is_gate = run["eventName"].as_str() == Some("preToolUse");
                if is_gate && run["status"].as_str() == Some("failed") {
                    let detail = run["entries"]
                        .as_array()
                        .map(|es| es.iter().filter_map(|e| e["text"].as_str()).collect::<Vec<_>>().join(" "))
                        .unwrap_or_default();
                    vec![AgentEvent::Notice(format!(
                        "bot-hq's gate hook FAILED to run in this participant's Codex home ({}){} — Codex lets a \
                         call through when its hook fails, so this participant is unguarded until the hook runs.",
                        run["sourcePath"].as_str().unwrap_or("?"),
                        if detail.is_empty() { String::new() } else { format!(": {detail}") }
                    ))]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// One compaction signal: a `Compacted` event, unless it is the other
    /// half of the pair the previous signal began (the other kind, the same
    /// turn, not yet paired). Two signals of one kind are two compactions.
    fn compaction(&mut self, item: bool, p: &Value) -> Vec<AgentEvent> {
        let turn = p["turnId"].as_str().map(str::to_string);
        if let Some(last) = &mut self.last_compaction {
            if last.item != item && last.turn == turn && !last.paired {
                last.paired = true;
                return Vec::new();
            }
        }
        self.last_compaction = Some(CompactionSignal { item, turn, paired: false });
        vec![AgentEvent::Compacted { trigger: Some("auto".into()), pre_tokens: None, post_tokens: None }]
    }

    fn turn_completed(&mut self, turn: &Value) -> Vec<AgentEvent> {
        self.turn = None;
        let status = turn["status"].as_str().unwrap_or("completed").to_string();
        let failed = status == "failed";
        let mut out = Vec::new();
        let mut api_error_status = None;
        if failed {
            let err = &turn["error"];
            api_error_status = transient_status(&err["codexErrorInfo"]);
            out.push(error_event(err));
        }
        out.push(AgentEvent::TurnComplete {
            stop_reason: Some(status.clone()),
            subtype: Some(status),
            is_error: failed,
            api_error_status,
            context: self.context_report(),
        });
        out
    }
}

/// The HTTP status the supervisor's transient-retry ladder understands, for
/// the Codex errors that are transient: a rate limit (429), an overloaded
/// server (529, the Anthropic "Overloaded" code the ladder was built on), a
/// connection or stream failure (503, or the status Codex saw).
fn transient_status(info: &Value) -> Option<u16> {
    match info.as_str() {
        Some("rateLimitExceeded") => Some(429),
        Some("serverOverloaded") | Some("flexUnavailable") => Some(529),
        Some("internalServerError") => Some(500),
        Some(_) => None,
        None => {
            let obj = info.as_object()?;
            let (kind, body) = obj.iter().next()?;
            match kind.as_str() {
                "httpConnectionFailed" | "responseStreamConnectionFailed" | "responseStreamDisconnected" => {
                    Some(body["httpStatusCode"].as_u64().map(|c| c as u16).unwrap_or(503))
                }
                _ => None,
            }
        }
    }
}

/// What a failed turn posts: Codex's message with its class, prefixed so the
/// pump's limit detector (which keys on claude's wording) recognises a usage
/// limit.
fn error_event(err: &Value) -> AgentEvent {
    let message = err["message"].as_str().unwrap_or("Codex reported an error").trim().to_string();
    let info = &err["codexErrorInfo"];
    let text = match info.as_str().unwrap_or("") {
        "usageLimitExceeded" => {
            // Codex writes a typographic apostrophe; the detector a plain one.
            let message = message.replacen('\u{2019}', "'", 1);
            if message.starts_with("You've hit your") {
                message
            } else {
                format!("You've hit your usage limit. {message}")
            }
        }
        "unauthorized" => format!("{message} — the Codex home is no longer signed in"),
        "contextWindowExceeded" => format!("{message} — the context window is full; the participant needs a compaction or a fresh thread."),
        _ => message,
    };
    // `{"httpConnectionFailed": {"httpStatusCode": 502}}`; a word has none.
    let status = info.as_object().and_then(|o| o.values().next()?["httpStatusCode"].as_u64()).and_then(|s| u16::try_from(s).ok());
    AgentEvent::api_error(ApiErrorClass::of_codex(info), status, text)
}

/// A started item: the tool uses the transcript shows while they run.
fn item_started(item: &Value) -> Vec<AgentEvent> {
    let id = item["id"].as_str().unwrap_or("").to_string();
    match item["type"].as_str() {
        Some("commandExecution") => vec![AgentEvent::ToolUse {
            id,
            name: "Bash".into(),
            input: serde_json::json!({ "command": item["command"].as_str().unwrap_or("") }),
        }],
        Some("mcpToolCall") => vec![AgentEvent::ToolUse {
            id,
            name: mcp_tool_name(item["server"].as_str().unwrap_or(""), item["tool"].as_str().unwrap_or("")),
            input: item["arguments"].clone(),
        }],
        Some("fileChange") => vec![AgentEvent::ToolUse {
            id,
            name: "Edit".into(),
            input: serde_json::json!({ "changes": changed_paths(item) }),
        }],
        _ => Vec::new(),
    }
}

/// A completed item: the tool results, the model's own text, a notice.
fn item_completed(item: &Value) -> Vec<AgentEvent> {
    let id = item["id"].as_str().unwrap_or("").to_string();
    match item["type"].as_str() {
        Some("agentMessage") => {
            let text = item["text"].as_str().unwrap_or("").trim();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::Text(text.to_string())]
            }
        }
        Some("commandExecution") => {
            let status = item["status"].as_str().unwrap_or("completed");
            let exit = item["exitCode"].as_i64();
            let is_error = matches!(status, "failed" | "declined") || exit.is_some_and(|c| c != 0);
            let mut content = item["aggregatedOutput"].as_str().unwrap_or("").to_string();
            if status == "declined" {
                content = format!("(declined){}", if content.is_empty() { String::new() } else { format!("\n{content}") });
            } else if let Some(code) = exit.filter(|c| *c != 0) {
                content = format!("{content}\n(exit code {code})").trim_start().to_string();
            }
            vec![AgentEvent::ToolResult { tool_use_id: id, content, is_error }]
        }
        Some("mcpToolCall") => {
            let is_error = item["status"].as_str() == Some("failed") || !item["error"].is_null();
            let content = if let Some(msg) = item["error"]["message"].as_str() {
                msg.to_string()
            } else {
                mcp_result_text(&item["result"])
            };
            vec![AgentEvent::ToolResult { tool_use_id: id, content, is_error }]
        }
        Some("fileChange") => {
            let status = item["status"].as_str().unwrap_or("completed");
            let paths = changed_paths(item);
            let is_error = matches!(status, "failed" | "declined");
            let content = if is_error {
                format!("file change {status}: {}", paths.join(", "))
            } else {
                format!("{} file(s) changed: {}", paths.len(), paths.join(", "))
            };
            vec![AgentEvent::ToolResult { tool_use_id: id, content, is_error }]
        }
        Some("error") => item["message"]
            .as_str()
            .map(|m| vec![AgentEvent::Notice(m.to_string())])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The transcript line for a server request bot-hq answered on the
/// participant's behalf — an approval it declined, a question it redirected.
fn answered(a: &AnsweredRequest) -> Vec<AgentEvent> {
    let what = match a.method.as_str() {
        "item/commandExecution/requestApproval" => format!(
            "Codex asked to approve a command (`{}`); bot-hq declined it — approvals are never \
             asked for in this harness, the Tool Gate decides.",
            a.params["command"].as_str().unwrap_or("?")
        ),
        "item/fileChange/requestApproval" => "Codex asked to approve a file change; bot-hq declined it.".to_string(),
        "item/tool/requestUserInput" => "Codex's own user-input request was answered with a redirect to `ask_user_choice`.".to_string(),
        _ => match &a.answer {
            ServerAnswer::Error { .. } => format!("Codex sent `{}`, which bot-hq does not answer; refused.", a.method),
            ServerAnswer::Result(_) => return Vec::new(),
        },
    };
    vec![AgentEvent::Notice(what)]
}

/// `mcp__<server>__<tool>`, with bot-hq's own server under the name claude's
/// config gives it so the pump's and the UI's matching keep working.
fn mcp_tool_name(server: &str, tool: &str) -> String {
    let server = if server == CODEX_MCP_SERVER_NAME { CLAUDE_MCP_SERVER_NAME } else { server };
    format!("mcp__{server}__{tool}")
}

/// An MCP result's text: its text blocks joined, else the JSON.
fn mcp_result_text(result: &Value) -> String {
    let blocks = result["content"].as_array();
    match blocks {
        Some(blocks) => {
            let texts: Vec<&str> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
            if texts.is_empty() {
                result.to_string()
            } else {
                texts.join("\n")
            }
        }
        None if result.is_null() => String::new(),
        None => result.to_string(),
    }
}

fn changed_paths(item: &Value) -> Vec<String> {
    item["changes"]
        .as_array()
        .map(|cs| cs.iter().filter_map(|c| c["path"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn note(method: &str, params: Value) -> Incoming {
        Incoming::Notification(Notification { method: method.into(), params })
    }

    /// Fixtures are the shapes measured on 0.163.0 (s-de77e2f0).
    #[test]
    fn a_command_is_a_bash_tool_use_and_its_output_the_result() {
        let mut t = Translator::new("gpt-6.1-sol");
        let started = t.translate(&note("item/started", json!({"item": {"type": "commandExecution", "id": "exec-1", "command": "/bin/zsh -lc 'echo plain-probe'", "cwd": "/tmp", "status": "inProgress"}})));
        assert!(matches!(&started[..], [AgentEvent::ToolUse { id, name, input }] if id == "exec-1" && name == "Bash" && input["command"] == "/bin/zsh -lc 'echo plain-probe'"));
        let done = t.translate(&note("item/completed", json!({"item": {"type": "commandExecution", "id": "exec-1", "command": "/bin/zsh -lc 'echo plain-probe'", "aggregatedOutput": "plain-probe\n", "exitCode": 0, "status": "completed"}})));
        assert!(matches!(&done[..], [AgentEvent::ToolResult { tool_use_id, content, is_error: false }] if tool_use_id == "exec-1" && content == "plain-probe\n"));
        let failed = t.translate(&note("item/completed", json!({"item": {"type": "commandExecution", "id": "exec-2", "command": "false", "aggregatedOutput": "", "exitCode": 1, "status": "failed"}})));
        assert!(matches!(&failed[..], [AgentEvent::ToolResult { is_error: true, content, .. }] if content.contains("exit code 1")));
        let declined = t.translate(&note("item/completed", json!({"item": {"type": "commandExecution", "id": "exec-3", "command": "rm", "aggregatedOutput": null, "exitCode": null, "status": "declined"}})));
        assert!(matches!(&declined[..], [AgentEvent::ToolResult { is_error: true, content, .. }] if content.starts_with("(declined)")));
    }

    #[test]
    fn an_mcp_call_keeps_claudes_tool_name_so_the_pump_still_matches_it() {
        let mut t = Translator::default();
        let started = t.translate(&note("item/started", json!({"item": {"type": "mcpToolCall", "id": "call_1", "server": "bot_hq", "tool": "peer_ack", "arguments": {"final": true}, "status": "inProgress"}})));
        assert!(matches!(&started[..], [AgentEvent::ToolUse { name, input, .. }] if name == "mcp__bot-hq-signaling__peer_ack" && input["final"] == true));
        let other = t.translate(&note("item/started", json!({"item": {"type": "mcpToolCall", "id": "call_2", "server": "discord", "tool": "whoami", "arguments": {}}})));
        assert!(matches!(&other[..], [AgentEvent::ToolUse { name, .. }] if name == "mcp__discord__whoami"));
        let done = t.translate(&note("item/completed", json!({"item": {"type": "mcpToolCall", "id": "call_1", "server": "bot_hq", "tool": "peer_ack", "result": {"content": [{"type": "text", "text": "acked"}, {"type": "text", "text": "done"}]}, "error": null, "status": "completed"}})));
        assert!(matches!(&done[..], [AgentEvent::ToolResult { tool_use_id, content, is_error: false }] if tool_use_id == "call_1" && content == "acked\ndone"));
        let err = t.translate(&note("item/completed", json!({"item": {"type": "mcpToolCall", "id": "call_3", "server": "bot_hq", "tool": "x", "result": null, "error": {"message": "user cancelled MCP tool call"}, "status": "failed"}})));
        assert!(matches!(&err[..], [AgentEvent::ToolResult { is_error: true, content, .. }] if content == "user cancelled MCP tool call"));
    }

    #[test]
    fn a_file_change_is_an_edit_and_the_models_text_is_speech() {
        let mut t = Translator::default();
        let started = t.translate(&note("item/started", json!({"item": {"type": "fileChange", "id": "fc-1", "changes": [{"path": "src/a.rs", "kind": {"type": "update"}, "diff": "..."}], "status": "inProgress"}})));
        assert!(matches!(&started[..], [AgentEvent::ToolUse { name, input, .. }] if name == "Edit" && input["changes"][0] == "src/a.rs"));
        let done = t.translate(&note("item/completed", json!({"item": {"type": "fileChange", "id": "fc-1", "changes": [{"path": "src/a.rs", "kind": {"type": "update"}, "diff": "..."}], "status": "completed"}})));
        assert!(matches!(&done[..], [AgentEvent::ToolResult { is_error: false, content, .. }] if content == "1 file(s) changed: src/a.rs"));
        let text = t.translate(&note("item/completed", json!({"item": {"type": "agentMessage", "id": "m", "text": "Step 1: done.\n", "phase": "final_answer"}})));
        assert!(matches!(&text[..], [AgentEvent::Text(s)] if s == "Step 1: done."));
        assert!(t.translate(&note("item/completed", json!({"item": {"type": "agentMessage", "id": "m", "text": "  ", "phase": "commentary"}}))).is_empty());
        assert!(t.translate(&note("item/completed", json!({"item": {"type": "reasoning", "id": "r", "summary": ["thinking"]}}))).is_empty());
        assert!(t.translate(&note("item/started", json!({"item": {"type": "userMessage", "id": "u", "content": []}}))).is_empty());
        assert!(t.translate(&note("item/agentMessage/delta", json!({"delta": "x"}))).is_empty());
    }

    /// A row asking for more than Codex allows the model: Codex clamps the
    /// window to the model's maximum and says nothing, so the compaction point
    /// bot-hq placed from the row (`spawn::config_overrides`) sits above the
    /// window Codex actually runs. The first report that shows the clamp says
    /// so once, naming the value to put on the row.
    #[test]
    fn a_window_codex_clamped_below_the_row_is_said_once_with_the_row_value_to_use() {
        let usage = |window: u64| {
            note("thread/tokenUsage/updated", json!({"threadId": "x", "turnId": "y", "tokenUsage": {"total": {"totalTokens": 100, "inputTokens": 90, "cachedInputTokens": 0, "outputTokens": 10, "reasoningOutputTokens": 0}, "last": {"totalTokens": 100, "inputTokens": 90, "cachedInputTokens": 0, "outputTokens": 10, "reasoningOutputTokens": 0}, "modelContextWindow": window}}))
        };
        let mut t = Translator::new("gpt-6.1-sol").with_configured_window(Some(1_050_000));
        t.translate(&turn_started());
        let events = t.translate(&usage(828_400));
        let [AgentEvent::AssistantUsage { used_tokens: 90 }, AgentEvent::Notice(notice)] = &events[..] else {
            panic!("{events:?}");
        };
        assert!(notice.contains("828,400") && notice.contains("1,050,000") && notice.contains("872,000"), "{notice}");
        assert!(matches!(&t.translate(&usage(828_400))[..], [AgentEvent::AssistantUsage { .. }]), "said once");
        // The row at Codex's maximum: the report is exactly its 95%, nothing to say.
        let mut t = Translator::new("gpt-6-astra").with_configured_window(Some(872_000));
        t.translate(&turn_started());
        assert!(matches!(&t.translate(&usage(828_400))[..], [AgentEvent::AssistantUsage { .. }]));
        // No window on the row: Codex's default, nothing to compare.
        let mut t = Translator::new("gpt-6-astra");
        t.translate(&turn_started());
        assert!(matches!(&t.translate(&usage(258_400))[..], [AgentEvent::AssistantUsage { .. }]));
    }

    fn turn_started() -> Incoming {
        note("turn/started", json!({"threadId": "x", "turn": {"id": "y"}}))
    }

    /// Feedback #239: a resumed thread replays the last turn's usage report
    /// before any turn runs (measured on Codex 0.177.4), and a report can
    /// trail its turn's completion. Neither is a model call; both feed the
    /// meter and the clamp notice.
    #[test]
    fn a_usage_report_of_no_running_turn_is_a_reading_and_not_a_model_call() {
        let report = |turn: &str, input: u64| {
            note("thread/tokenUsage/updated", json!({"threadId": "x", "turnId": turn, "tokenUsage": {"last": {"inputTokens": input}, "modelContextWindow": 475_000}}))
        };
        let mut t = Translator::new("gpt-6.1-sol").with_configured_window(Some(872_000));
        assert!(matches!(&t.translate(&report("before", 700))[..], [AgentEvent::Notice(_)]), "the replay keeps the clamp notice");
        t.translate(&turn_started());
        assert!(t.translate(&report("before", 700)).is_empty(), "another turn's report");
        assert!(matches!(&t.translate(&report("y", 800))[..], [AgentEvent::AssistantUsage { used_tokens: 800 }]));
        let unnamed = || note("thread/tokenUsage/updated", json!({"threadId": "x", "tokenUsage": {"last": {"inputTokens": 800}, "modelContextWindow": 475_000}}));
        assert!(matches!(&t.translate(&unnamed())[..], [AgentEvent::AssistantUsage { .. }]), "it names no turn, and one runs");
        let done = note("turn/completed", json!({"turn": {"id": "y", "status": "completed"}}));
        let used = |events: &[AgentEvent]| match events {
            [AgentEvent::TurnComplete { context, .. }] => context.usable().map(|u| u.used_tokens),
            _ => panic!("{events:?}"),
        };
        assert_eq!(used(&t.translate(&done)), Some(800));
        assert!(t.translate(&unnamed()).is_empty() && t.translate(&report("y", 900)).is_empty(), "a report after its turn's end");
        assert_eq!(used(&t.translate(&done)), Some(900), "still the latest reading");
        t.turn_runs("z");
        assert!(matches!(&t.translate(&report("z", 950))[..], [AgentEvent::AssistantUsage { .. }]), "known by the answer to its start alone");
    }

    /// P4: the meter's numerator is the LAST model call's prompt size, never
    /// the turn's running total, and the window is the reported one. Three
    /// updates in one turn (the 4-call fixture's shape) must leave the last.
    #[test]
    fn token_usage_feeds_the_meter_per_model_call_and_the_turn_report() {
        let mut t = Translator::new("gpt-6.1-sol");
        t.translate(&turn_started());
        let mut update = |last_input: u64, total_input: u64| {
            t.translate(&note("thread/tokenUsage/updated", json!({"threadId": "x", "turnId": "y", "tokenUsage": {"total": {"totalTokens": total_input + 100, "inputTokens": total_input, "cachedInputTokens": 0, "outputTokens": 100, "reasoningOutputTokens": 0}, "last": {"totalTokens": last_input + 20, "inputTokens": last_input, "cachedInputTokens": 14_000, "outputTokens": 20, "reasoningOutputTokens": 0}, "modelContextWindow": 475_000}})))
        };
        assert!(matches!(&update(14_603, 14_603)[..], [AgentEvent::AssistantUsage { used_tokens: 14_603 }]));
        assert!(matches!(&update(14_742, 29_345)[..], [AgentEvent::AssistantUsage { used_tokens: 14_742 }]));
        assert!(matches!(&update(14_911, 59_082)[..], [AgentEvent::AssistantUsage { used_tokens: 14_911 }]));
        let done = t.translate(&note("turn/completed", json!({"threadId": "x", "turn": {"id": "y", "status": "completed", "items": [], "error": null}})));
        let [AgentEvent::TurnComplete { is_error: false, api_error_status: None, context, stop_reason, .. }] = &done[..] else {
            panic!("{done:?}");
        };
        assert_eq!(stop_reason.as_deref(), Some("completed"));
        let usage = context.usable().expect("a usable reading");
        // The window is the room the backend serves: 85 % of the 500,000 that
        // reports 475,000.
        assert_eq!((usage.used_tokens, usage.context_window, usage.model.as_str()), (14_911, 425_000, "gpt-6.1-sol"));
        assert_ne!(usage.used_tokens, 59_082, "the running total is not the numerator");
        // No usage yet → no reading, and the pump records why.
        let mut fresh = Translator::new("gpt-6-astra");
        let done = fresh.translate(&note("turn/completed", json!({"turn": {"id": "y", "status": "completed"}})));
        assert!(matches!(&done[..], [AgentEvent::TurnComplete { context, .. }] if context.verdict == ContextVerdict::NoUsage));
    }

    #[test]
    fn a_failed_turn_is_an_error_with_a_notice_and_the_limit_wording_the_pump_knows() {
        let mut t = Translator::new("gpt-6-astra");
        let limit = t.translate(&note("turn/completed", json!({"turn": {"id": "y", "status": "failed", "error": {"message": "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at Oct 9th, 2026 11:19 PM.", "codexErrorInfo": "usageLimitExceeded"}}})));
        assert!(matches!(&limit[..], [AgentEvent::ApiError { class: ApiErrorClass::RateLimit, status: None, text: n }, AgentEvent::TurnComplete { is_error: true, api_error_status: None, .. }] if n.starts_with("You've hit your usage limit")));
        let curly = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "You\u{2019}ve hit your usage limit. Try again at 11:19 PM.", "codexErrorInfo": "usageLimitExceeded"}}})));
        assert!(matches!(&curly[..], [AgentEvent::ApiError { text: n, .. }, ..] if n == "You've hit your usage limit. Try again at 11:19 PM."), "said once: {curly:?}");
        let limit2 = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "Usage exhausted", "codexErrorInfo": "usageLimitExceeded"}}})));
        assert!(matches!(&limit2[..], [AgentEvent::ApiError { text: n, .. }, ..] if n.starts_with("You've hit your usage limit. Usage exhausted")));
        let rate = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "slow down", "codexErrorInfo": "rateLimitExceeded"}}})));
        assert!(matches!(&rate[..], [AgentEvent::ApiError { class: ApiErrorClass::RateLimit, .. }, AgentEvent::TurnComplete { is_error: true, api_error_status: Some(429), .. }]));
        let over = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "busy", "codexErrorInfo": "serverOverloaded"}}})));
        assert!(matches!(&over[..], [AgentEvent::ApiError { class: ApiErrorClass::Server, status: None, .. }, AgentEvent::TurnComplete { api_error_status: Some(529), .. }]));
        let conn = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "no route", "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 502}}}}})));
        assert!(matches!(&conn[..], [AgentEvent::ApiError { class: ApiErrorClass::Server, status: Some(502), .. }, AgentEvent::TurnComplete { api_error_status: Some(502), .. }]));
        let auth = t.translate(&note("turn/completed", json!({"turn": {"status": "failed", "error": {"message": "401 Unauthorized", "codexErrorInfo": "unauthorized"}}})));
        // The pump's row says how to sign in again, with the folder's name.
        assert!(matches!(&auth[..], [AgentEvent::ApiError { class: ApiErrorClass::Refused, text: n, .. }, AgentEvent::TurnComplete { is_error: true, api_error_status: None, .. }] if n == "401 Unauthorized — the Codex home is no longer signed in"), "{auth:?}");
        let interrupted = t.translate(&note("turn/completed", json!({"turn": {"status": "interrupted", "error": null}})));
        assert!(matches!(&interrupted[..], [AgentEvent::TurnComplete { is_error: false, stop_reason: Some(s), .. }] if s == "interrupted"));
        // Codex's own `error` notification: a retry it handles is silent; a
        // final one is told (the turn/completed after it carries the same
        // message again — the pump posts one row for both).
        assert!(t.translate(&note("error", json!({"error": {"message": "stream reset"}, "willRetry": true}))).is_empty());
        assert!(matches!(&t.translate(&note("error", json!({"error": {"message": "stream reset"}, "willRetry": false})))[..], [AgentEvent::ApiError { class: ApiErrorClass::Other, text: n, .. }] if n == "stream reset"));
    }

    #[test]
    fn compaction_hook_failure_and_answered_requests_become_notices() {
        let mut t = Translator::default();
        assert!(matches!(&t.translate(&note("thread/compacted", json!({"threadId": "x", "turnId": "y"})))[..], [AgentEvent::Compacted { .. }]));
        let failed_hook = t.translate(&note("hook/completed", json!({"run": {"eventName": "preToolUse", "status": "failed", "sourcePath": "/h/hooks.json", "entries": [{"kind": "stderr", "text": "No such file"}]}})));
        assert!(matches!(&failed_hook[..], [AgentEvent::Notice(n)] if n.contains("FAILED") && n.contains("No such file")));
        assert!(t.translate(&note("hook/completed", json!({"run": {"eventName": "preToolUse", "status": "blocked", "sourcePath": "/h/hooks.json"}}))).is_empty(), "a block is the gate working");
        assert!(t.translate(&note("hook/completed", json!({"run": {"eventName": "preToolUse", "status": "completed"}}))).is_empty());
        let answered = t.translate(&Incoming::Answered(AnsweredRequest { method: "item/commandExecution/requestApproval".into(), params: json!({"command": "rm -rf x"}), answer: ServerAnswer::Result(json!({"decision": "decline"})) }));
        assert!(matches!(&answered[..], [AgentEvent::Notice(n)] if n.contains("rm -rf x") && n.contains("declined")));
        let refused = t.translate(&Incoming::Answered(AnsweredRequest { method: "attestation/generate".into(), params: json!({}), answer: ServerAnswer::Error { code: -32601, message: "no".into() } }));
        assert!(matches!(&refused[..], [AgentEvent::Notice(n)] if n.contains("attestation/generate")));
        assert!(t.translate(&Incoming::Closed).is_empty());
        for quiet in ["turn/started", "thread/started", "thread/status/changed", "account/rateLimits/updated", "mcpServer/startupStatus/updated", "item/reasoning/textDelta", "hook/started", "remoteControl/status/changed"] {
            assert!(t.translate(&note(quiet, json!({}))).is_empty(), "{quiet}");
        }
    }

    /// Codex 0.177 marks `thread/compacted` deprecated in favour of a
    /// completed `contextCompaction` item: either signal is a compaction, the
    /// two of one compaction count once in either order, and two of one kind
    /// are two compactions.
    #[test]
    fn either_compaction_signal_counts_and_a_pair_counts_once() {
        let mut t = Translator::default();
        let item = |turn: &str| note("item/completed", json!({"threadId": "x", "turnId": turn, "item": {"type": "contextCompaction", "id": "c"}}));
        let compacted = |turn: &str| note("thread/compacted", json!({"threadId": "x", "turnId": turn}));
        let count = |t: &mut Translator, n: &Incoming| t.translate(n).iter().filter(|e| matches!(e, AgentEvent::Compacted { .. })).count();
        assert_eq!(count(&mut t, &item("a")), 1, "the item alone");
        assert_eq!(count(&mut t, &compacted("a")), 0, "its deprecated twin");
        assert_eq!(count(&mut t, &compacted("a")), 1, "a second compaction in the same turn");
        assert_eq!(count(&mut t, &item("a")), 0, "and its twin, the other way round");
        assert_eq!(count(&mut t, &item("b")), 1);
        assert_eq!(count(&mut t, &item("b")), 1, "two items are two compactions");
        assert_eq!(count(&mut t, &compacted("c")), 1, "another turn's signal is its own");
        assert!(t.translate(&note("item/completed", json!({"item": {"type": "agentMessage", "id": "m", "text": "hi"}}))).iter().all(|e| !matches!(e, AgentEvent::Compacted { .. })));
    }
}
