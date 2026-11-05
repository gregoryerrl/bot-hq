//! The meeting's own Codex app-server and one meeting's run: start, connect
//! (WebRTC realtime), typed text, end. Outside the turn ring entirely.
//!
//! **Posture** (plan rev 3 §C.1, EYES-1/EYES-2): a fresh EPHEMERAL thread per
//! meeting (0.163.0's `thread/resume` takes no `dynamicTools`), read-only
//! sandbox, approval `never`, no shell/code mode/hooks/web/apps/plugins/
//! memories/multi-agent/browser/images/in-app voice, a private text-only
//! catalog with no patch tool, `HOME` and the working directory in a scratch
//! folder, `includeStartupContext:false` (EYES-2 1012df80: the default sends a
//! tree of the real home folder and the home's recent threads), the
//! config-level talker prompt pinned empty so bot-hq's own rules are used.
//! Every check runs on the live thread before any audio connects.
//!
//! **Runs** (EYES-2 68a5d6bc): each Start allocates a run id under the
//! session's meeting lock; every later command and every event carries it,
//! and a stale run's late events are neither persisted nor shown.
//!
//! **Ownership** (EYES-2 2b389712): a run belongs to the Start request (the
//! dialog's attempt id) that created it. Another request never receives it;
//! connect, typed text and End must name its owner; a session's Starts and
//! Ends pass one lifecycle gate, so a replacement Start begins only after an
//! earlier run has fully stopped; and only the session's newest request may
//! start — an older or ended one stops before it creates or replaces
//! anything. The backend slot, not the dialog, is the coordinator, so it
//! survives the dialog's remounts.

use super::{prompts, store, tools, MeetingRegistry};
use crate::agents::codex::client::{CodexClient, Incoming, ServerAnswer, ServerRequestHandler};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use specta::Type;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// The voice model the meeting talks through (Codex realtime V3).
pub const VOICE_MODEL: &str = "gpt-live-1-codex";
/// How long a connect waits for the realtime answer SDP.
const SDP_WAIT: Duration = Duration::from_secs(60);
/// How long a Start may take to bring its process up. Each request already
/// has its own 60 s limit; this bounds their sum, so a stuck start cannot hold
/// the session's lifecycle gate.
const START_TIMEOUT: Duration = Duration::from_secs(90);

/// Features the meeting's app-server runs without. bot-hq's participant list
/// minus `realtime_conversation` (the meeting IS realtime), plus the tools a
/// read-only researcher must not have.
pub fn disabled_features() -> Vec<&'static str> {
    let mut list: Vec<&'static str> = crate::agents::codex::spawn::DISABLED_FEATURES
        .iter()
        .copied()
        .filter(|f| *f != "realtime_conversation")
        .collect();
    list.extend(["view_image", "shell_tool", "hooks"]);
    list
}

/// Features the live thread must report disabled before audio connects.
pub const MUST_BE_DISABLED: &[&str] = &[
    "shell_tool", "hooks", "apps", "plugins", "memories", "multi_agent", "multi_agent_v2",
    "computer_use", "browser_use", "image_generation", "view_image", "in_app_voice",
];

/// The `codex app-server` command for a meeting. Pure: tested on its argv.
pub fn command(codex_bin: &str, home: &Path, scratch: &Path, catalog: Option<&Path>) -> Result<tokio::process::Command> {
    let mut cmd = crate::process::tokio_command(codex_bin);
    crate::appimage_env::scrub_tokio(&mut cmd);
    for key in crate::agents::codex::spawn::CODEX_AUTH_ENV_SCRUB.iter().chain(crate::agents::codex::spawn::CODEX_SHELL_EXPORTS.iter()) {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("BOT_HQ_") || name.starts_with("CODEX_") || name.starts_with("OPENAI_") || name == "CLAUDECODE" {
            cmd.env_remove(key);
        }
    }
    cmd.env("CODEX_HOME", home)
        .env("HOME", scratch)
        .env("RUST_LOG", "warn")
        .current_dir(scratch)
        .args(["app-server", "--listen", "stdio://"]);
    for flag in disabled_features() {
        cmd.args(["--disable", flag]);
    }
    for value in [
        "approval_policy=\"never\"", "sandbox_mode=\"read-only\"", "agents.enabled=false",
        "features.code_mode.enabled=false", "tools.view_image=false", "web_search=\"disabled\"",
        "tools.web_search=false", "project_doc_max_bytes=0", "history.persistence=\"none\"",
        "memories.generate_memories=false", "memories.use_memories=false", "allow_login_shell=false",
        "experimental_realtime_ws_backend_prompt=\"\"",
    ] {
        cmd.args(["-c", value]);
    }
    if let Some(catalog) = catalog {
        cmd.arg("-c").arg(format!("model_catalog_json={}", serde_json::to_string(catalog)?));
    }
    Ok(cmd)
}

/// The `thread/realtime/start` parameters. Pure: the start contract is tested.
pub fn realtime_start_params(thread_id: &str, facts: &prompts::MachineFacts, offer_sdp: &str, briefing: &[Value],
                             history: &prompts::History) -> Result<Value> {
    let mut items = vec![prompts::developer_item(facts)];
    items.extend(briefing.iter().cloned());
    items.extend(history.items.iter().cloned());
    ensure!(prompts::within_budget(&items), "the meeting's opening items exceed the realtime budget");
    Ok(json!({
        "threadId": thread_id,
        "outputModality": "audio",
        "version": "v3",
        "model": VOICE_MODEL,
        "includeStartupContext": false,
        "prompt": prompts::MEETING_RULES,
        "initialItems": items,
        "transport": {"type": "webrtc", "sdp": offer_sdp},
    }))
}

/// One event for the dialog, always tagged with the run it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MeetingEvent {
    pub session_id: String,
    pub run_id: u64,
    /// The voice connection a realtime event belongs to; null for the
    /// meeting's own phases and the researcher's checks and results, which
    /// belong to the meeting, not to one call (EYES-2 f3ac1677).
    pub conn: Option<u64>,
    /// `phase` | `delta` | `final` | `check` | `research` | `researching`
    /// (a research turn `started` / `finished`, slice 1b E2) | `error` |
    /// `closed`.
    pub kind: String,
    pub role: Option<String>,
    pub text: Option<String>,
    /// The saved transcript row a row event shows (slice 1b I): the dialog
    /// paints exactly what was saved — its time, source, research turn and
    /// duration. Null for the meeting's other events.
    pub row: Option<store::TranscriptRow>,
    /// The research turn a `researching` / `orienting` event is about, so the
    /// dialog marks exactly that card as running.
    pub turn: Option<String>,
    /// A `caption` event's segment — the voice's line it belongs to, counted
    /// per run (slice 1b J): a caption of an older line never replaces a
    /// newer one.
    pub seq: Option<u64>,
}

/// Where the runtime sends dialog events (the app emits `meeting:event`).
pub type EventSink = Arc<dyn Fn(MeetingEvent) + Send + Sync>;

/// Where a meeting is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    Starting,
    Ready,
    Connecting,
    Live,
    Ending,
}

/// The live run of a session's meeting (inside `MeetingInner`).
pub struct ActiveRun {
    pub run_id: u64,
    pub meeting_no: u64,
    /// The Start request that created the run: only it may connect, type to
    /// or end it.
    pub owner: String,
    /// The current voice connection's number (0 = never connected); each
    /// connect takes the next. Shared with the pump, which tags realtime
    /// events with it.
    pub conn: Arc<AtomicU64>,
    /// The newest voice connection whose `thread/realtime/closed` the pump
    /// has OBSERVED (0 = none). A new connection starts only once this has
    /// caught up with `conn` (EYES-2 f3ac1677).
    pub closed: Arc<watch::Sender<u64>>,
    /// Changes at every pause and resume: Resume and `end_paused` name the
    /// state the dialog saw, and the idle timer the pause it was armed for.
    pub epoch: u64,
    /// Paused by its dialog (closed or left): no open connection, and only
    /// an explicit Resume (which transfers ownership) may connect it again.
    pub paused: bool,
    /// What the researcher was given — the repository, its history, the
    /// project Context Library, GitHub, the web: the voice is told its real
    /// reach (689f7195).
    pub sources: tools::Reach,
    pub phase: RunPhase,
    pub client: Option<Arc<CodexClient>>,
    pub thread_id: Option<String>,
    /// The pending answer of a connect, tagged with its connection: the pump
    /// hands an SDP or a close only to the connection it belongs to.
    sdp: Arc<std::sync::Mutex<Option<(u64, oneshot::Sender<String>)>>>,
    /// The research on the thread (slice 1b E): the turn running, set by the
    /// pump from `turn/started` to `turn/completed`, and the one a deadline
    /// is stopping.
    research: ResearchSlot,
    stop: Option<oneshot::Sender<()>>,
    pump: Option<tokio::task::JoinHandle<()>>,
}

/// Where a meeting's orientation stands (slice 1b F1): it runs once per
/// meeting, at Start, before the voice connects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    NotStarted,
    Running,
    /// The briefing was written.
    Complete,
    /// It ended without a briefing (stopped at its bound, or failed).
    Partial,
}

/// The research on a meeting's thread, by Codex turn id.
#[derive(Debug, Default)]
struct Research {
    /// The turn running now.
    active: Option<String>,
    /// The turn a deadline is stopping (EYES-2 67b4d900): its late output is
    /// not used.
    stopping: Option<String>,
    /// Set just before the orientation turn is started: the pump takes the
    /// next `turn/started` as that turn.
    orienting: bool,
    /// The orientation turn, while it runs.
    orientation_turn: Option<String>,
    /// Its final answer, once the pump has seen it.
    briefing: Option<String>,
    /// Sources it read (its tool calls).
    orient_checks: u32,
    /// Its tool calls that SUCCEEDED, by source (EYES-2 ef4d088a): the
    /// session's records, the Context Library, the code.
    orient_read: SourceReads,
    /// How its turn ended (`completed`, `interrupted`, `failed`).
    orient_turn_status: Option<String>,
    orient: Orientation,
    /// When each running research turn started (slice 1b I): its answer row
    /// says how long it took.
    started: std::collections::HashMap<String, std::time::Instant>,
    /// The user chose Deep answers (build 1): a longer bound, and the host's
    /// fixed DEEP note on each question.
    deep: bool,
    /// Research turns whose final answer was saved (build 1): a turn that
    /// ends without one gets an `unanswered` row, so its questions stay open.
    answered: std::collections::HashSet<String>,
}

/// The longest hand-off question saved, in characters.
const QUESTION_MAX_CHARS: usize = 600;

/// What a voice hand-off asked the researcher (build 1): Codex 0.163 wraps it
/// as `<realtime_delegation>…<input>…</input>…</realtime_delegation>`,
/// XML-escaped, in the turn's user message. None for any other input.
fn delegation_question(item: &Value) -> Option<String> {
    let text = item["content"].as_array()?.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
    let rest = &text[text.find("<realtime_delegation>")?..];
    let from = rest.find("<input>")? + "<input>".len();
    let to = from + rest[from..].find("</input>")?;
    let question = rest[from..to].trim().replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .replace("&apos;", "'").replace("&amp;", "&");
    // Redacted whole BEFORE it is shortened (EYES-2 069d6837): a cut inside a
    // token would leave a fragment no scanner recognises.
    let question = crate::policy::secret_scan::redact(&question).into_owned();
    (!question.is_empty()).then(|| clip_question(&question))
}

/// At most [`QUESTION_MAX_CHARS`] of an already-redacted question, marked
/// ` …` when shortened, and never cut inside a `[redacted: …]` marker (EYES-1).
fn clip_question(question: &str) -> String {
    let Some((cut, _)) = question.char_indices().nth(QUESTION_MAX_CHARS) else {
        return question.to_string();
    };
    let mut kept = &question[..cut];
    const MARKER: &str = "[redacted: ";
    if let Some(open) = kept.rfind('[') {
        let tail = &kept[open..];
        if !tail.contains(']') && (tail.starts_with(MARKER) || MARKER.starts_with(tail)) {
            kept = &kept[..open];
        }
    }
    format!("{} …", kept.trim_end())
}

/// Why a research turn is being stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopWhy {
    /// It ran past its bound.
    Deadline,
    /// The user cancelled it (build 1).
    User,
}

impl Research {
    /// Milliseconds since `turn` started, when it is known.
    fn ms_of(&self, turn: Option<&str>) -> Option<u64> {
        turn.and_then(|t| self.started.get(t)).map(|at| at.elapsed().as_millis() as u64)
    }
}

/// Successful reads by source.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SourceReads {
    session: u32,
    cl: u32,
    repo: u32,
}

impl SourceReads {
    fn count(&mut self, tool: &str) {
        if tool.starts_with("cl_") {
            self.cl += 1;
        } else if tool.starts_with("repo_") {
            self.repo += 1;
        } else if tool.starts_with("session_") || tool == "user_words" || tool == "meeting_history" {
            self.session += 1;
        }
    }
}

/// The answer to `meeting_orient`.
#[derive(Debug, Clone, Serialize, Type)]
pub struct OrientView {
    pub status: Orientation,
    /// How many sources the researcher read while orienting.
    pub checks: u32,
    pub briefing_chars: u32,
    /// What kept it from being complete, in fixed words (empty when complete).
    pub gaps: Vec<String>,
}

/// The orientation as the dialog is told it (EYES-2 ef4d088a): complete only
/// when its turn COMPLETED, it wrote a briefing, and it read — successfully —
/// the session's records and every attached source (the Context Library,
/// the code). Anything less is partial, with its gaps named.
fn orient_view(r: &Research, sources: tools::Reach) -> OrientView {
    let mut gaps = Vec::new();
    let briefing_chars = r.briefing.as_deref().map_or(0, |b| b.trim().chars().count()) as u32;
    if r.orient_turn_status.as_deref() != Some("completed") {
        gaps.push("the preparation did not finish".to_string());
    }
    if briefing_chars == 0 {
        gaps.push("no briefing was written".to_string());
    }
    if r.orient_read.session == 0 {
        gaps.push("nothing of this session was read".to_string());
    }
    if sources.cl && r.orient_read.cl == 0 {
        gaps.push("no Context Library file was read".to_string());
    }
    if sources.repo && r.orient_read.repo == 0 {
        gaps.push("no code was read".to_string());
    }
    let status = match r.orient {
        Orientation::Complete | Orientation::Partial if gaps.is_empty() => Orientation::Complete,
        Orientation::Complete | Orientation::Partial => Orientation::Partial,
        other => other,
    };
    OrientView { status, checks: r.orient_checks, briefing_chars, gaps }
}

type ResearchSlot = Arc<std::sync::Mutex<Research>>;

fn research_of(research: &ResearchSlot) -> std::sync::MutexGuard<'_, Research> {
    research.lock().unwrap_or_else(|e| e.into_inner())
}

fn research_is(research: &ResearchSlot, turn_id: &str) -> bool {
    research_of(research).active.as_deref() == Some(turn_id)
}

/// Whether `turn_id` is a turn being stopped, whose output is not used.
fn research_stopping(research: &ResearchSlot, turn_id: Option<&str>) -> bool {
    turn_id.is_some() && research_of(research).stopping.as_deref() == turn_id
}

impl ActiveRun {
    fn starting(run_id: u64, meeting_no: u64, owner: &str) -> Self {
        Self { run_id, meeting_no, owner: owner.to_string(), conn: Arc::new(AtomicU64::new(0)),
            closed: Arc::new(watch::Sender::new(0)), epoch: 0, paused: false, sources: tools::Reach::default(), phase: RunPhase::Starting,
            client: None, thread_id: None,
            sdp: Arc::new(std::sync::Mutex::new(None)), research: Arc::new(std::sync::Mutex::new(Research::default())), stop: None, pump: None }
    }
}

/// The process half of a Start: which binary, model and Codex home.
pub struct StartRequest {
    pub session_id: String,
    pub codex_bin: String,
    pub model_id: String,
    pub model_name: String,
    pub codex_home: PathBuf,
    pub context_window: Option<i64>,
}

/// A started meeting process, handed to its run.
pub(crate) struct Spawned {
    client: Arc<CodexClient>,
    incoming: mpsc::UnboundedReceiver<Incoming>,
    thread_id: String,
    stop: oneshot::Sender<()>,
}

/// The answer to a connect: the voice service's SDP and the connection's
/// number, which the dialog matches realtime events against.
#[derive(Debug, Clone, Serialize, Type)]
pub struct ConnectView {
    pub sdp: String,
    pub conn: u64,
    /// Rows of earlier conversation the voice was given, and how many of
    /// them were shortened (slice 1b C3: the dialog shows the boundary).
    pub restored: u32,
    pub shortened: u32,
}

/// The answer to a pause.
#[derive(Debug, Clone, Serialize, Type)]
pub struct PauseView {
    /// False when the meeting had to be ended instead: its last call could
    /// not be closed cleanly (EYES-2 f3ac1677), or it was already gone.
    pub paused: bool,
    pub epoch: Option<u64>,
}

/// The answer to a Start or a Resume.
#[derive(Debug, Clone, Serialize, Type)]
pub struct StartedView {
    pub run_id: u64,
    pub meeting_no: u64,
    /// Deep answers are on (build 1, EYES-2 9a32b716): the run keeps the
    /// user's choice through a pause, and a resumed dialog shows it.
    pub deep: bool,
    /// The lookup still running when a meeting is resumed.
    pub lookup: Option<LookupView>,
}

/// A research turn that is running, and for how long.
#[derive(Debug, Clone, Serialize, Type)]
pub struct LookupView {
    pub turn: String,
    pub ms: u64,
}

fn emit(sink: &EventSink, session_id: &str, run_id: u64, conn: Option<u64>, kind: &str, role: Option<&str>, text: Option<String>) {
    sink(MeetingEvent { session_id: session_id.into(), run_id, conn, kind: kind.into(), role: role.map(Into::into), text, row: None, turn: None, seq: None });
}

/// A research turn's start or end, naming the turn.
fn emit_turn(sink: &EventSink, session_id: &str, run_id: u64, kind: &str, text: &str, turn: Option<&str>) {
    sink(MeetingEvent { session_id: session_id.into(), run_id, conn: None, kind: kind.into(), role: None, text: Some(text.into()),
        row: None, turn: turn.map(Into::into), seq: None });
}

fn handler(ctx: Arc<tools::ToolContext>) -> ServerRequestHandler {
    Arc::new(move |method, params| {
        if method == "item/tool/requestUserInput" {
            return Some(ServerAnswer::Error { code: -32601, message: "The meeting backend cannot ask the user; say what is missing in your answer.".into() });
        }
        if method != "item/tool/call" {
            return None;
        }
        let result = (|| -> Result<Value> {
            ensure!(params.get("namespace").is_none_or(Value::is_null), "unknown tool namespace");
            let name = params["tool"].as_str().context("missing tool name")?;
            let args = match &params["arguments"] { Value::String(t) => serde_json::from_str(t)?, v => v.clone() };
            ctx.call(name, &args)
        })();
        let (success, text) = match result {
            Ok(v) => (true, v.to_string()),
            Err(e) => (false, format!("Read refused: {e:#}")),
        };
        Some(ServerAnswer::Result(json!({"success": success, "contentItems": [{"type": "inputText", "text": text}]})))
    })
}

/// Start the app-server, the ephemeral thread and every posture check.
async fn spawn_process(req: &StartRequest, scratch: &Path, tool_ctx: Arc<tools::ToolContext>) -> Result<Spawned> {
    std::fs::create_dir_all(scratch)?;
    let catalog = crate::agents::codex::helpers::text_only_catalog(&req.codex_home, &req.model_name, req.context_window)?;
    let mut cmd = command(&req.codex_bin, &req.codex_home, scratch, Some(&catalog.path().join("model.json")))?;
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.as_std_mut().process_group(0);
    }
    let mut child = cmd.spawn().context("starting the meeting's Codex app-server")?;
    let pid = child.id();
    if let Some(pid) = pid {
        crate::agents::spawn::CHILD_PIDS.lock().unwrap_or_else(|e| e.into_inner()).insert(pid);
    }
    let stdin = child.stdin.take().context("meeting stdin missing")?;
    let stdout = child.stdout.take().context("meeting stdout missing")?;
    let stderr = child.stderr.take().context("meeting stderr missing")?;
    // Counted by level, never logged line by line (EYES-2 db1c0d8c).
    tokio::spawn(super::diag::count_stderr(stderr, req.session_id.clone()));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    // The process task owns the child and its private catalog until it ends.
    // Its end — stopped or exited — also stops the tools' external reads.
    let tools_of_run = Arc::clone(&tool_ctx);
    tokio::spawn(async move {
        let _catalog = catalog;
        tokio::select! {
            _ = stop_rx => {}
            _ = child.wait() => {}
        }
        tools_of_run.ended.send_replace(true);
        if let Some(pid) = pid {
            crate::process::kill_process_tree(pid);
            #[cfg(unix)]
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL); }
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
        if let Some(pid) = pid {
            crate::agents::spawn::CHILD_PIDS.lock().unwrap_or_else(|e| e.into_inner()).remove(&pid);
        }
    });
    // Tool calls are answered concurrently (slice 1b H): a lookup that waits
    // on GitHub or the web must not hold back a typed question's steer, a
    // Stop note's acknowledgment or an interrupted turn's end.
    let (client, incoming) = CodexClient::start_with_concurrent_handler(stdout, stdin, handler(Arc::clone(&tool_ctx)));
    let client = Arc::new(client);
    let started = async {
        client.request("initialize", json!({
            "clientInfo": {"name": "bot-hq-meeting", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true, "optOutNotificationMethods": crate::agents::codex::spawn::OPT_OUT_NOTIFICATIONS},
        })).await?;
        client.notify("initialized", json!({})).await?;
        let account = client.request("account/read", json!({})).await?;
        ensure!(account["account"]["type"] == "chatgpt",
            "the selected Codex home is not signed in with ChatGPT (realtime voice needs it); sign in to that home first");
        let servers = crate::agents::codex::helpers::disabled_mcp_config(&client, scratch).await?;
        let thread = client.request("thread/start", json!({
            "model": req.model_name, "cwd": scratch, "approvalPolicy": "never", "sandbox": "read-only",
            "ephemeral": true, "developerInstructions": prompts::BACKEND_INSTRUCTIONS,
            "dynamicTools": tools::tool_specs(tool_ctx.reach()),
            "config": {"mcp_servers": servers},
        })).await?;
        ensure!(thread["sandbox"]["type"] == "readOnly" && thread["approvalPolicy"] == "never",
            "the meeting thread's sandbox or approval policy was not installed");
        let thread_id = thread["thread"]["id"].as_str().context("meeting thread id missing")?.to_string();
        crate::agents::codex::helpers::check_features(&client, &thread_id, MUST_BE_DISABLED, &["realtime_conversation"]).await?;
        let status = client.request("mcpServerStatus/list", json!({"threadId": thread_id, "limit": 100})).await?;
        crate::agents::codex::helpers::validate_mcp_inventory(&status)?;
        Ok::<String, anyhow::Error>(thread_id)
    }.await;
    match started {
        Ok(thread_id) => Ok(Spawned { client, incoming, thread_id, stop: stop_tx }),
        Err(e) => {
            let _ = stop_tx.send(());
            Err(e)
        }
    }
}

/// Persist (when the run is still the session's latest) and show (when it is
/// live) one transcript row.
#[allow(clippy::too_many_arguments)]
fn record(registry: &MeetingRegistry, slot: &super::MeetingSlot, session_id: &str, run_id: u64, conn: Option<u64>, meeting_no: u64,
          role: &str, source: &str, text: &str, sink: &EventSink, kind: &str) {
    record_research(registry, slot, session_id, run_id, conn, meeting_no, role, source, text, sink, kind, None, None);
}

/// [`record`] for the researcher's rows, with the Codex turn they belong to
/// and how long it ran (slice 1b I).
#[allow(clippy::too_many_arguments)]
fn record_research(registry: &MeetingRegistry, slot: &super::MeetingSlot, session_id: &str, run_id: u64, conn: Option<u64>,
                   meeting_no: u64, role: &str, source: &str, text: &str, sink: &EventSink, kind: &str,
                   turn: Option<&str>, ms: Option<u64>) {
    let latest = slot.latest_run.load(Ordering::Acquire) == run_id;
    if !latest || text.trim().is_empty() {
        return;
    }
    let redacted = crate::policy::secret_scan::redact(text).into_owned();
    let row = store::TranscriptRow { meeting_no, run_id, role: role.into(), source: source.into(),
        text: redacted.clone(), item_id: None, conn, at: crate::storage::now_utc(), turn: turn.map(Into::into), ms };
    if let Err(e) = store::append_transcript(registry.data_dir(), session_id, &row) {
        tracing::warn!(session_id, error = %e, "meeting transcript row not saved");
    }
    if slot.live_run.load(Ordering::Acquire) == run_id {
        sink(MeetingEvent { session_id: session_id.into(), run_id, conn, kind: kind.into(), role: Some(role.into()),
            text: Some(redacted), row: Some(row), turn: None, seq: None });
    }
}

/// Read one run's app-server stream until it closes. Realtime (voice) events
/// are tagged with the voice connection current when they arrive; the
/// researcher's checks and results belong to the meeting (`conn` null). Each
/// notification is logged as metadata only ([`super::diag`]).
#[allow(clippy::too_many_arguments)]
async fn pump(registry: Arc<MeetingRegistry>, slot: Arc<super::MeetingSlot>, session_id: String, run_id: u64,
              meeting_no: u64, conn: Arc<AtomicU64>, closed: Arc<watch::Sender<u64>>,
              sdp: Arc<std::sync::Mutex<Option<(u64, oneshot::Sender<String>)>>>, research: ResearchSlot,
              mut incoming: mpsc::UnboundedReceiver<Incoming>, sink: EventSink) {
    let mut partial: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut deltas: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    // The voice's line being spoken (slice 1b J): its segment, and the
    // caption last shown of it.
    let mut caption_seq: u64 = 1;
    let mut caption_shown = String::new();
    // A line cut off by a close or the stream's end (EYES-2 089348f6): its
    // last word may be an unfinished secret no scanner can recognise yet, so
    // it keeps only what a caption could show — whole words, no unclosed
    // block — before it is saved or shown, for either speaker. A transport
    // ending is no proof a token became safe.
    let flush = |partial: &mut std::collections::HashMap<String, String>, voice: u64| {
        for (role, text) in partial.drain() {
            let kept = super::caption::safe_caption(&text);
            if kept.is_empty() {
                continue;
            }
            record(&registry, &slot, &session_id, run_id, Some(voice), meeting_no, &role, "speech",
                   &format!("{kept} [cut off]"), &sink, "final");
        }
    };
    while let Some(event) = incoming.recv().await {
        let Incoming::Notification(n) = event else {
            if event == Incoming::Closed {
                break;
            }
            continue;
        };
        let p = &n.params;
        let voice = conn.load(Ordering::Acquire);
        let live = slot.live_run.load(Ordering::Acquire) == run_id;
        let role_deltas = if n.method == "thread/realtime/transcript/done" {
            deltas.remove(p["role"].as_str().unwrap_or("assistant")).unwrap_or(0)
        } else {
            0
        };
        super::diag::log_notification(&session_id, run_id, voice, &n.method, p, role_deltas);
        match n.method.as_str() {
            "thread/realtime/sdp" => {
                let waiter = {
                    let mut pending = sdp.lock().unwrap_or_else(|e| e.into_inner());
                    if pending.as_ref().is_some_and(|(c, _)| *c == voice) { pending.take() } else { None }
                };
                if let (Some(answer), Some((_, tx))) = (p["sdp"].as_str(), waiter) {
                    let _ = tx.send(answer.to_string());
                }
            }
            "thread/realtime/transcript/delta" => {
                let role = p["role"].as_str().unwrap_or("assistant").to_string();
                let delta = p["delta"].as_str().unwrap_or_default();
                *deltas.entry(role.clone()).or_default() += 1;
                // Kept for the flush at close. The raw partial is NEVER shown:
                // it can carry the first characters of a secret before the
                // scanner can recognise it (EYES-2 42cf6c37, d06ef04e). The
                // voice's own line is captioned through `caption::safe_caption`
                // instead — whole words only, unfinished blocks withheld, the
                // rest redacted — and the caption is neither saved nor logged
                // (slice 1b J).
                let line = partial.entry(role.clone()).or_default();
                line.push_str(delta);
                if role == "assistant" && live {
                    let shown = super::caption::safe_caption(line);
                    if shown != caption_shown {
                        caption_shown = shown.clone();
                        sink(MeetingEvent { session_id: session_id.clone(), run_id, conn: Some(voice), kind: "caption".into(),
                            role: Some("assistant".into()), text: Some(shown), row: None, turn: None, seq: Some(caption_seq) });
                    }
                }
            }
            "thread/realtime/transcript/done" => {
                let role = p["role"].as_str().unwrap_or("assistant").to_string();
                partial.remove(&role);
                if role == "assistant" {
                    caption_seq += 1;
                    caption_shown.clear();
                }
                record(&registry, &slot, &session_id, run_id, Some(voice), meeting_no, &role, "speech",
                       p["text"].as_str().unwrap_or_default(), &sink, "final");
            }
            // A tool call that finished: an orientation read that succeeded
            // counts toward its coverage (EYES-2 ef4d088a), and a drafted
            // meeting-notes tells the dialog to show the draft (slice 1b G).
            "item/completed" if p["item"]["type"] == "dynamicToolCall"
                && !research_stopping(&research, p["turnId"].as_str()) => {
                let ok = p["item"]["success"].as_bool() == Some(true) && p["item"]["status"].as_str() != Some("failed");
                let tool = p["item"]["tool"].as_str().unwrap_or_default();
                {
                    let mut r = research_of(&research);
                    if ok && r.orientation_turn.is_some() && r.orientation_turn.as_deref() == p["turnId"].as_str() {
                        r.orient_read.count(tool);
                    }
                }
                if ok && tool == "draft_meeting_notes" && live {
                    emit(&sink, &session_id, run_id, None, "notes_draft", None, None);
                }
            }
            // A turn being stopped past its deadline: its late output is not
            // used (EYES-2 67b4d900). Logged as metadata only.
            "item/started" | "item/completed" if research_stopping(&research, p["turnId"].as_str()) => {
                tracing::info!(target: "meeting", session_id = %session_id, run_id, "a stopped lookup's late output was not used");
            }
            // A voice hand-off's question (build 1): saved with its turn, so
            // the dialog shows what each lookup is answering. While Deep is
            // on, the host's fixed note is steered into the same turn.
            "item/started" if p["item"]["type"] == "userMessage" => {
                if let (Some(question), Some(turn)) = (delegation_question(&p["item"]), p["turnId"].as_str()) {
                    record_research(&registry, &slot, &session_id, run_id, None, meeting_no, "ask", "voice", &question, &sink,
                        "check", Some(turn), None);
                    if research_of(&research).deep {
                        let run = slot.inner.lock().await.run.as_ref().filter(|r| r.run_id == run_id)
                            .and_then(|r| Some((Arc::clone(r.client.as_ref()?), r.thread_id.clone()?)));
                        if let Some((client, thread_id)) = run {
                            let params = json!({"threadId": thread_id, "expectedTurnId": turn,
                                "input": [{"type": "text", "text": prompts::DEEP_NOTE}]});
                            tokio::spawn(async move {
                                let _ = tokio::time::timeout(TYPED_BOUND, client.request("turn/steer", params)).await;
                            });
                        }
                    }
                }
            }
            "item/started" if p["item"]["type"] == "dynamicToolCall" => {
                // The orientation's checks say so (slice 1b I): its card is
                // the meeting's Preparation from its first check.
                let orienting = {
                    let mut r = research_of(&research);
                    let ours = r.orientation_turn.is_some() && r.orientation_turn.as_deref() == p["turnId"].as_str();
                    if ours {
                        r.orient_checks += 1;
                    }
                    ours
                };
                let tool = p["item"]["tool"].as_str().unwrap_or("a tool");
                let args = p["item"]["arguments"].to_string();
                let args: String = args.chars().take(160).collect();
                record_research(&registry, &slot, &session_id, run_id, None, meeting_no, "check",
                       if orienting { "orientation" } else { "tool" },
                       &format!("Checking: {tool} {args}"), &sink, "check", p["turnId"].as_str(), None);
            }
            "item/completed" if p["item"]["type"] == "agentMessage" && p["item"]["phase"] == "final_answer" => {
                let text = p["item"]["text"].as_str().unwrap_or_default();
                let turn = p["turnId"].as_str();
                let (briefing, ms) = {
                    let mut r = research_of(&research);
                    let ours = r.orientation_turn.is_some() && r.orientation_turn.as_deref() == turn;
                    if ours {
                        r.briefing = Some(text.to_string());
                    }
                    (ours, r.ms_of(turn))
                };
                // The orientation's answer is the briefing, saved when its
                // turn completes; any other final answer is a research row.
                if !briefing {
                    if let Some(t) = turn {
                        research_of(&research).answered.insert(t.to_string());
                    }
                    record_research(&registry, &slot, &session_id, run_id, None, meeting_no, "research", "tool", text, &sink,
                        "research", turn, ms);
                }
            }
            // A research turn — a voice hand-off or a typed question (slice
            // 1b E): shown while it runs, and bounded.
            "turn/started" => {
                if let Some(turn_id) = p["turn"]["id"].as_str() {
                    let orienting = {
                        let mut r = research_of(&research);
                        r.active = Some(turn_id.to_string());
                        r.started.insert(turn_id.to_string(), std::time::Instant::now());
                        let orienting = std::mem::take(&mut r.orienting);
                        if orienting {
                            r.orientation_turn = Some(turn_id.to_string());
                        }
                        orienting
                    };
                    let kind = if orienting { "orienting" } else { "researching" };
                    if live {
                        emit_turn(&sink, &session_id, run_id, kind, "started", Some(turn_id));
                    }
                    // The orientation has its own, longer bound (slice 1b F1);
                    // a Deep answer has one too (build 1).
                    let deep = research_of(&research).deep;
                    let bound = if orienting { registry.orient_bound } else if deep { registry.deep_bound } else { registry.research_bound };
                    tokio::spawn(research_deadline(Arc::clone(&registry), Arc::clone(&slot), session_id.clone(), run_id,
                        turn_id.to_string(), bound, Arc::clone(&research), Arc::clone(&sink)));
                }
            }
            "turn/completed" => {
                let turn_id = p["turn"]["id"].as_str();
                let (ended, briefing, ms, answered) = {
                    let mut r = research_of(&research);
                    let ours = r.active.is_some() && r.active.as_deref() == turn_id;
                    if ours {
                        r.active = None;
                    }
                    let ms = r.ms_of(turn_id);
                    let answered = turn_id.is_some_and(|t| r.answered.remove(t));
                    if let Some(t) = turn_id {
                        r.started.remove(t);
                    }
                    // The orientation ended: complete with its briefing, or
                    // partial without one (it was stopped, or failed).
                    let briefing = if r.orientation_turn.is_some() && r.orientation_turn.as_deref() == turn_id {
                        r.orientation_turn = None;
                        r.orient_turn_status = p["turn"]["status"].as_str().map(str::to_string);
                        let briefing = r.briefing.clone();
                        r.orient = if briefing.as_deref().is_some_and(|b| !b.trim().is_empty()) {
                            Orientation::Complete
                        } else {
                            Orientation::Partial
                        };
                        Some(briefing)
                    } else {
                        None
                    };
                    (ours, briefing, ms, answered)
                };
                // A lookup that ended without a saved answer (it failed, was
                // cancelled or stopped, or wrote none): its questions stay
                // open in the dialog, which offers to ask again (build 1).
                if ended && briefing.is_none() && !answered {
                    record_research(&registry, &slot, &session_id, run_id, None, meeting_no, "unanswered", "host",
                        UNANSWERED_ROW, &sink, "check", turn_id, ms);
                }
                if let Some(briefing) = &briefing {
                    if let Some(text) = briefing.as_deref().filter(|b| !b.trim().is_empty()) {
                        record_research(&registry, &slot, &session_id, run_id, None, meeting_no, "briefing", "orientation", text,
                            &sink, "final", turn_id, ms);
                    }
                }
                if ended && live {
                    let kind = if briefing.is_some() { "orienting" } else { "researching" };
                    emit_turn(&sink, &session_id, run_id, kind, "finished", turn_id);
                }
            }
            "thread/realtime/error" => {
                let message = p["message"].as_str().unwrap_or("realtime error").to_string();
                record(&registry, &slot, &session_id, run_id, Some(voice), meeting_no, "system", "host",
                       &format!("Voice error: {message}"), &sink, "error");
            }
            "thread/realtime/closed" => {
                // The connection boundary (EYES-2 f3ac1677): everything read
                // before this belonged to `voice`. Its cleanup is fenced to
                // `voice` and finished BEFORE the boundary is published, so a
                // waiter woken by it can never meet this connection's late
                // effects on the next one (EYES-2 a418be64).
                flush(&mut partial, voice);
                deltas.clear();
                // The next connection's first line is a new caption segment,
                // compared with nothing (EYES-2 7fb86ffe).
                caption_seq += 1;
                caption_shown.clear();
                {
                    // The call ended (remotely or by stop): the run can
                    // connect again with a fresh offer (EYES-2 37561221).
                    let mut inner = slot.inner.lock().await;
                    if let Some(run) = inner.run.as_mut()
                        .filter(|r| r.run_id == run_id && r.conn.load(Ordering::Acquire) == voice)
                    {
                        if matches!(run.phase, RunPhase::Live | RunPhase::Connecting) {
                            run.phase = RunPhase::Ready;
                        }
                    }
                }
                {
                    // A connect of `voice` still waiting for its answer gives up.
                    let mut pending = sdp.lock().unwrap_or_else(|e| e.into_inner());
                    if pending.as_ref().is_some_and(|(c, _)| *c == voice) {
                        pending.take();
                    }
                }
                if live {
                    emit(&sink, &session_id, run_id, Some(voice), "closed", None, p["reason"].as_str().map(Into::into));
                }
                closed.send_if_modified(|c| if *c < voice { *c = voice; true } else { false });
            }
            _ => {}
        }
    }
    let voice = conn.load(Ordering::Acquire);
    flush(&mut partial, voice);
    {
        let mut r = research_of(&research);
        r.active = None;
        if r.orient == Orientation::Running {
            r.orient = Orientation::Partial;
        }
    }
    // The process is gone: a dead run must not be handed to the next Start
    // (EYES-2 37561221).
    {
        let mut inner = slot.inner.lock().await;
        if inner.run.as_ref().is_some_and(|r| r.run_id == run_id && r.phase != RunPhase::Ending) {
            inner.run = None;
        }
    }
    // Published last, as for a close (EYES-2 a418be64).
    closed.send_if_modified(|c| if *c < voice { *c = voice; true } else { false });
    tracing::info!(target: "meeting", session_id = %session_id, run_id, "the meeting app-server stream closed");
    // The process ending ends the meeting, whichever connection (if any) was
    // open: a meeting-level event, so it reaches a dialog not yet connected.
    if slot.live_run.compare_exchange(run_id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        emit(&sink, &session_id, run_id, None, "closed", None, Some("the meeting process ended".into()));
    }
}

/// A Start whose request is no longer the session's newest — it was ended, or
/// a newer Start arrived — stops with this.
const SUPERSEDED: &str = "this Start was cancelled or replaced by a newer one";

/// A Start request's id (the dialog's attempt): 8–64 letters, digits, dashes
/// or underscores.
pub fn check_attempt(attempt: &str) -> Result<()> {
    ensure!((8..=64).contains(&attempt.len()) && attempt.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "a meeting request id must be 8–64 letters, digits, dashes or underscores");
    Ok(())
}

fn is_claim(claim: &watch::Receiver<Option<String>>, attempt: &str) -> bool {
    claim.borrow().as_deref() == Some(attempt)
}

/// How long stopping a voice connection may take before its close counts as
/// unobserved (EYES-2 f3ac1677).
const DRAIN_BOUND: Duration = Duration::from_secs(3);

/// How long a Stop waits for the app-server to take its note (EYES-2
/// a8622c92) before the meeting is ended instead.
const STOP_NOTE_BOUND: Duration = Duration::from_secs(3);

/// How long a typed question may wait for the app-server to start (or steer)
/// its research turn: it holds the lifecycle gate meanwhile.
const TYPED_BOUND: Duration = Duration::from_secs(10);

/// The transcript row a Stop saves (shown in the dialog; the replay reads
/// only that the row exists, never this text).
const STOP_ROW: &str = "You stopped the voice here; the rest of its reply was silenced.";

/// The research turn a deadline was armed for, if it still runs when the
/// bound passes, is stopped ([`MeetingRegistry::stop_research`]).
async fn research_deadline(registry: Arc<MeetingRegistry>, slot: Arc<super::MeetingSlot>, session_id: String,
                           run_id: u64, turn_id: String, bound: Duration, research: ResearchSlot, sink: EventSink) {
    tokio::time::sleep(bound).await;
    if research_is(&research, &turn_id) {
        registry.stop_research(&slot, &session_id, run_id, &turn_id, StopWhy::Deadline, &sink).await;
    }
}

/// What became of a fixed developer note to the live voice.
enum NoteSent {
    /// The app-server answered: the note was queued for the call that was
    /// the thread's call then.
    Taken,
    /// The app-server refused it: nothing was queued.
    Refused(anyhow::Error),
    /// No answer within [`STOP_NOTE_BOUND`]: it might still reach a later
    /// call, so the caller retires the meeting (EYES-2 a8622c92).
    Unknown,
}

/// Send a FIXED developer note (never stored or provider text) to the voice.
/// The caller holds the lifecycle gate and has checked the call is live.
async fn send_developer_note(client: &CodexClient, thread_id: &str, text: &'static str) -> NoteSent {
    let note = json!({"threadId": thread_id, "text": text, "role": "developer"});
    match tokio::time::timeout(STOP_NOTE_BOUND, client.request("thread/realtime/appendText", note)).await {
        Ok(Ok(_)) => NoteSent::Taken,
        Ok(Err(e @ crate::agents::codex::client::RequestFailure::Rpc { .. })) => NoteSent::Refused(e.into()),
        _ => NoteSent::Unknown,
    }
}

/// The transcript row of a research turn ended at its deadline, written once
/// the end was SEEN (EYES-2 67b4d900).
const RESEARCH_STOPPED_ROW: &str = "A lookup ran past its time limit and was ended; its result, if any, was not used.";
/// The transcript row of a lookup the user cancelled (build 1).
const RESEARCH_CANCELLED_ROW: &str = "You cancelled a lookup; its result, if any, was not used.";
/// A research turn ended without a saved answer (build 1); the row names its
/// turn, so the dialog keeps that lookup's questions open.
const UNANSWERED_ROW: &str = "This lookup ended without an answer.";

/// The transcript row when the orientation could not even start.
const ORIENT_FAILED_ROW: &str = "The meeting's orientation could not start; the meeting continues without a briefing.";

/// The transcript row of an orientation ended at its bound.
const ORIENT_STOPPED_ROW: &str = "The meeting's orientation ran past its time limit and was ended; the meeting \
continues without a full briefing.";

/// The transcript row when a research turn past its deadline could not be
/// seen to end, so the meeting was ended instead.
const RESEARCH_UNSTOPPED_ROW: &str = "A lookup ran past its time limit and could not be ended cleanly, so the \
meeting was ended; its result, if any, was not used. The transcript and any work hold are kept.";

/// Stop an open voice connection and wait for the pump to observe its close.
/// False: the close was not observed within [`DRAIN_BOUND`], so the
/// connection boundary is uncertain and the caller retires the run.
async fn drain(client: &CodexClient, thread_id: &str, conn: u64, closed: &watch::Sender<u64>) -> bool {
    let mut seen = closed.subscribe();
    if *seen.borrow() >= conn {
        return true;
    }
    let deadline = tokio::time::Instant::now() + DRAIN_BOUND;
    let _ = tokio::time::timeout_at(deadline, client.request("thread/realtime/stop", json!({"threadId": thread_id}))).await;
    let observed = matches!(tokio::time::timeout_at(deadline, seen.wait_for(|c| *c >= conn)).await, Ok(Ok(_)));
    observed
}

type OpenCall = (Option<Arc<CodexClient>>, Option<String>, u64, Arc<watch::Sender<u64>>);

async fn drain_open((client, thread_id, conn, closed): OpenCall) -> bool {
    match (client, thread_id) {
        (Some(client), Some(thread_id)) => drain(&client, &thread_id, conn, &closed).await,
        _ => false,
    }
}

/// Stop a run already taken out of its slot: stop the voice, give the pump a
/// moment to save what was still being said, stop the process. Called with
/// the session's lifecycle gate held, so nothing new starts until it is done.
async fn retire(slot: &super::MeetingSlot, mut run: ActiveRun) {
    let was_live = matches!(run.phase, RunPhase::Live | RunPhase::Connecting);
    run.phase = RunPhase::Ending;
    if let (true, Some(client), Some(thread_id)) = (was_live, &run.client, &run.thread_id) {
        let _ = tokio::time::timeout(Duration::from_secs(3), client.request("thread/realtime/stop", json!({"threadId": thread_id}))).await;
    }
    if let Some(stop) = run.stop.take() {
        let _ = stop.send(());
    }
    if let Some(pump) = run.pump.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), pump).await;
    }
    // Only now: the pump has flushed into the transcript as the live run.
    let _ = slot.live_run.compare_exchange(run.run_id, 0, Ordering::AcqRel, Ordering::Acquire);
}

impl MeetingRegistry {
    /// Record a Start request as the session's newest, before its hold is
    /// written: claims follow the order the requests arrived, so an older
    /// request that reaches the lifecycle gate late stops instead of
    /// replacing the newer one's run (EYES-2 2b389712).
    pub fn claim_start(&self, session_id: &str, attempt: &str) -> Result<()> {
        check_attempt(attempt)?;
        self.slot(session_id)?.claim.send_replace(Some(attempt.to_string()));
        Ok(())
    }

    /// Start a meeting for the request `attempt`, claimed first with
    /// [`claim_start`](Self::claim_start).
    ///
    /// Ownership (EYES-2 2b389712): the run belongs to that request alone —
    /// another request never receives it, and only its owner may connect,
    /// type to or end it. A session's Starts and Ends pass its lifecycle gate
    /// one at a time, so a replacement Start waits until an earlier request's
    /// run has fully stopped and flushed before its own run exists. The
    /// request must still be the session's claim when it passes the gate,
    /// when its run is created and while its process starts: its End, or a
    /// newer Start, abandons the start at once and the half-started process
    /// is stopped. The run number is written to disk before the process
    /// starts.
    pub async fn start_run(self: &Arc<Self>, req: StartRequest, attempt: &str, tool_ctx: tools::ToolContext, sink: EventSink) -> Result<StartedView> {
        let scratch = store::meeting_dir(self.data_dir(), &req.session_id)?.join("run");
        let sources = tool_ctx.reach();
        let origin = Arc::clone(&tool_ctx.meeting_no);
        let spawn = spawn_process(&req, &scratch, Arc::new(tool_ctx));
        let started = self.start_with(&req.session_id, &req.model_id, attempt, sink, spawn).await?;
        origin.store(started.meeting_no, Ordering::Release);
        let slot = self.slot(&req.session_id)?;
        if let Some(run) = slot.inner.lock().await.run.as_mut().filter(|r| r.run_id == started.run_id && r.owner == attempt) {
            run.sources = sources;
        }
        Ok(started)
    }

    async fn start_with(self: &Arc<Self>, session_id: &str, model_id: &str, attempt: &str, sink: EventSink,
                        spawn: impl std::future::Future<Output = Result<Spawned>>) -> Result<StartedView> {
        check_attempt(attempt)?;
        let slot = self.slot(session_id)?;
        let mut claim = slot.claim.subscribe();
        let _gate = slot.lifecycle.lock().await;
        ensure!(is_claim(&claim, attempt), "{SUPERSEDED}");
        let earlier = {
            let mut inner = slot.inner.lock().await;
            match &inner.run {
                Some(run) if run.owner == attempt => return Ok(StartedView { run_id: run.run_id, meeting_no: run.meeting_no,
                    deep: research_of(&run.research).deep, lookup: None }),
                Some(_) => inner.run.take(),
                None => None,
            }
        };
        // An earlier request's run (its End was lost, or never sent) stops
        // and flushes before this one exists.
        if let Some(run) = earlier {
            retire(&slot, run).await;
        }
        let run_id = {
            let mut inner = slot.inner.lock().await;
            ensure!(is_claim(&claim, attempt), "{SUPERSEDED}");
            let mut next = inner.state.clone();
            next.version = store::STATE_VERSION;
            next.meeting_no += 1;
            next.last_started_at = Some(crate::storage::now_utc());
            next.model_id = Some(model_id.to_string());
            store::save(self.data_dir(), session_id, &next)?;
            inner.state = next;
            let run_id = inner.state.meeting_no;
            inner.run = Some(ActiveRun::starting(run_id, run_id, attempt));
            slot.latest_run.store(run_id, Ordering::Release);
            slot.live_run.store(run_id, Ordering::Release);
            run_id
        };
        emit(&sink, session_id, run_id, None, "phase", None, Some("starting".into()));
        let spawned = tokio::select! {
            spawned = tokio::time::timeout(START_TIMEOUT, spawn) => spawned
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the meeting did not start within {}s", START_TIMEOUT.as_secs()))),
            _ = claim.wait_for(|c| c.as_deref() != Some(attempt)) => Err(anyhow::anyhow!(SUPERSEDED)),
        };
        let mut inner = slot.inner.lock().await;
        let ours = inner.run.as_ref().is_some_and(|r| r.run_id == run_id && r.owner == attempt);
        match spawned {
            Ok(s) if ours && is_claim(&claim, attempt) => {
                let run = inner.run.as_mut().expect("checked ours");
                run.client = Some(s.client);
                run.thread_id = Some(s.thread_id);
                run.stop = Some(s.stop);
                run.phase = RunPhase::Ready;
                run.pump = Some(tokio::spawn(pump(Arc::clone(self), Arc::clone(&slot), session_id.to_string(), run_id,
                    run_id, Arc::clone(&run.conn), Arc::clone(&run.closed), Arc::clone(&run.sdp), Arc::clone(&run.research),
                    s.incoming, Arc::clone(&sink))));
                drop(inner);
                emit(&sink, session_id, run_id, None, "phase", None, Some("ready".into()));
                Ok(StartedView { run_id, meeting_no: run_id, deep: false, lookup: None })
            }
            outcome => {
                if ours {
                    inner.run = None;
                }
                drop(inner);
                let _ = slot.live_run.compare_exchange(run_id, 0, Ordering::AcqRel, Ordering::Acquire);
                match outcome {
                    Ok(s) => {
                        let _ = s.stop.send(());
                        bail!("{SUPERSEDED}")
                    }
                    Err(e) => {
                        if is_claim(&claim, attempt) {
                            emit(&sink, session_id, run_id, None, "error", None, Some(format!("{e:#}")));
                        }
                        Err(e)
                    }
                }
            }
        }
    }

    /// Connect the dialog's WebRTC offer to the request's run as a new voice
    /// connection and return the answer SDP with the connection's number.
    ///
    /// The voice starts with the session's saved conversation as history
    /// (slice 1b C). A new connection starts only after the previous one's
    /// close was observed (EYES-2 f3ac1677). The lock is released while the
    /// voice service answers; if the run changed meanwhile (End, Pause, a new
    /// Start) the answer is discarded. When the call may have opened but its
    /// answer never came, it is stopped and drained — or, if its close cannot
    /// be observed, the run is retired.
    pub async fn connect_run(&self, session_id: &str, run_id: u64, attempt: &str, offer_sdp: &str, facts: prompts::MachineFacts) -> Result<ConnectView> {
        let slot = self.slot(session_id)?;
        // Through the lifecycle gate, briefly (EYES-2 a8622c92): a call never
        // opens on the thread while a Stop's note for the previous call may
        // still be on its way, and its history holds every row saved before.
        let gate = slot.lifecycle.lock().await;
        let (rows, _) = store::read_transcript(self.data_dir(), session_id, 400)?;
        // This meeting's briefing (slice 1b F1), on every connection: a
        // resumed call is a new voice and needs it again.
        let briefing = prompts::briefing_items(rows.iter().rev()
            .find(|r| r.role == "briefing" && r.meeting_no == run_id).map(|r| r.text.as_str()));
        let briefing_chars: usize = briefing.iter().map(|i| i["text"].as_str().map_or(0, str::len)).sum();
        let rules_chars = prompts::developer_item(&facts)["text"].as_str().map_or(0, str::len);
        let history = prompts::history(&rows, rules_chars + briefing_chars);
        let (client, thread_id, params, rx, conn, closed) = {
            let mut inner = slot.inner.lock().await;
            let run = inner.run.as_mut().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            ensure!(!run.paused, "the meeting is paused; resume it first");
            ensure!(run.phase == RunPhase::Ready, "the meeting is {:?}, not ready to connect", run.phase);
            ensure!(*run.closed.borrow() >= run.conn.load(Ordering::Acquire), "the previous voice connection has not closed yet");
            let client = Arc::clone(run.client.as_ref().context("meeting process missing")?);
            let thread_id = run.thread_id.clone().context("meeting thread missing")?;
            // The voice states the researcher's real reach (689f7195).
            let mut facts = facts.clone();
            facts.reach = run.sources;
            let params = realtime_start_params(&thread_id, &facts, offer_sdp, &briefing, &history)?;
            let (tx, rx) = oneshot::channel();
            let conn = run.conn.fetch_add(1, Ordering::AcqRel) + 1;
            *run.sdp.lock().unwrap_or_else(|e| e.into_inner()) = Some((conn, tx));
            run.phase = RunPhase::Connecting;
            (client, thread_id, params, rx, conn, Arc::clone(&run.closed))
        };
        drop(gate);
        let items = params["initialItems"].as_array().map(Vec::len).unwrap_or(0);
        let est_tokens: usize = params["initialItems"].as_array().into_iter().flatten()
            .map(|i| i["text"].as_str().map(str::len).unwrap_or(0) / 3).sum();
        tracing::info!(target: "meeting", session_id, run_id, conn, items, est_tokens, restored = history.restored,
            shortened = history.shortened, "realtime start requested");
        // Err((why, whether the call may be open)). Only the app-server's own
        // refusal proves no call was opened: a start that timed out or lost
        // its stream may have opened one (EYES-2 bc76b5b1).
        let answer = match client.request("thread/realtime/start", params).await {
            Err(e @ crate::agents::codex::client::RequestFailure::Rpc { .. }) => Err((anyhow::Error::from(e), false)),
            Err(e) => Err((anyhow::Error::from(e), true)),
            Ok(_) => match tokio::time::timeout(SDP_WAIT, rx).await {
                Ok(Ok(sdp)) => Ok(sdp),
                Ok(Err(_)) => Err((anyhow::anyhow!("the meeting ended while connecting"), true)),
                Err(_) => Err((anyhow::anyhow!("the voice service did not answer within {}s", SDP_WAIT.as_secs()), true)),
            },
        };
        let (e, maybe_open) = match answer {
            Ok(sdp) => {
                let mut inner = slot.inner.lock().await;
                let Some(run) = inner.run.as_mut().filter(|r| r.run_id == run_id && r.owner == attempt) else {
                    bail!("the meeting ended while connecting");
                };
                ensure!(run.phase == RunPhase::Connecting && run.conn.load(Ordering::Acquire) == conn,
                    "the meeting is {:?}; the answer was discarded", run.phase);
                run.phase = RunPhase::Live;
                return Ok(ConnectView { sdp, conn, restored: history.restored as u32, shortened: history.shortened as u32 });
            }
            Err(failed) => failed,
        };
        self.settle_failed_connect(&slot, session_id, run_id, attempt, conn, maybe_open, &client, &thread_id, &closed).await;
        Err(e)
    }

    /// Settle a connect that failed. The cleanup passes the lifecycle gate
    /// and touches only its own connection — this request, this `conn`,
    /// still connecting: a Pause, Resume or End that took over meanwhile has
    /// already settled it, and a newer connection is left alone (EYES-2
    /// bc76b5b1). A call that may exist (`maybe_open`) is drained, or the run
    /// retired when its close is not observed; only a refused start counts
    /// as closed without one.
    #[allow(clippy::too_many_arguments)]
    async fn settle_failed_connect(&self, slot: &super::MeetingSlot, session_id: &str, run_id: u64, attempt: &str, conn: u64,
                                   maybe_open: bool, client: &CodexClient, thread_id: &str, closed: &watch::Sender<u64>) {
        let _gate = slot.lifecycle.lock().await;
        let ours = |r: &ActiveRun| r.run_id == run_id && r.owner == attempt && r.conn.load(Ordering::Acquire) == conn;
        let still_connecting = slot.inner.lock().await.run.as_ref().is_some_and(|r| ours(r) && r.phase == RunPhase::Connecting);
        if !still_connecting {
            return;
        }
        if maybe_open && !drain(client, thread_id, conn, closed).await {
            self.retire_now(slot, session_id, run_id, "a failed connect's call did not close in time").await;
            return;
        }
        {
            let mut inner = slot.inner.lock().await;
            if let Some(run) = inner.run.as_mut().filter(|r| ours(r)) {
                if run.phase == RunPhase::Connecting {
                    run.phase = RunPhase::Ready;
                }
                let mut pending = run.sdp.lock().unwrap_or_else(|e| e.into_inner());
                if pending.as_ref().is_some_and(|(c, _)| *c == conn) {
                    pending.take();
                }
            }
        }
        if !maybe_open {
            // The app-server refused the start: no call exists, so this
            // connection is closed as far as the boundary is concerned —
            // published last, after its cleanup (EYES-2 a418be64).
            closed.send_if_modified(|c| if *c < conn { *c = conn; true } else { false });
        }
    }

    /// Quick or Deep answers for the rest of this meeting (build 1). Only the
    /// run's owner may set it.
    pub async fn set_depth(&self, session_id: &str, run_id: u64, attempt: &str, deep: bool) -> Result<()> {
        let slot = self.slot(session_id)?;
        let inner = slot.inner.lock().await;
        let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
            .context("that meeting is no longer running")?;
        research_of(&run.research).deep = deep;
        Ok(())
    }

    /// The user's Cancel of the lookup running now (build 1): the voice is told
    /// first, then the turn is interrupted and only its observed end counts,
    /// as for a deadline. The meeting's preparation is not cancelled here.
    ///
    /// Only the lookup the user clicked (EYES-2 157a661b): the request names
    /// its turn, and the owner, the run and that turn are checked behind the
    /// lifecycle gate the stop itself holds, so a lookup that ended while the
    /// click travelled is left alone — no note, no interrupt — and a newer one
    /// is never touched. `Ok(false)` says exactly that: the lookup was no
    /// longer running (EYES-2 5fab5f49 — the dialog drops it only then, and
    /// keeps it, with its Cancel, after any other failure).
    pub async fn cancel_research(&self, session_id: &str, run_id: u64, attempt: &str, turn: &str, sink: &EventSink) -> Result<bool> {
        let slot = self.slot(session_id)?;
        let _gate = slot.lifecycle.lock().await;
        {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            let r = research_of(&run.research);
            ensure!(r.orientation_turn.as_deref() != Some(turn), "the meeting is still preparing; End it to stop that");
            if r.active.as_deref() != Some(turn) {
                return Ok(false);
            }
        }
        self.stop_research_gated(&slot, session_id, run_id, turn, StopWhy::User, sink).await;
        Ok(true)
    }

    /// The user typed to the meeting: the question goes straight to the
    /// researcher as a turn on the meeting's thread (slice 1b E1, EYES-2
    /// 7dcc0029). Codex mirrors the researcher's answer to the live voice,
    /// which reads it out; the transcript keeps the typed row and the
    /// answer. In the user's real meeting the voice, given typed text,
    /// said it was checking and never handed it off — 0 hand-offs in 48
    /// minutes. A turn already running is steered with the new text
    /// instead; one that ended meanwhile refuses the steer, and a new turn
    /// starts.
    pub async fn send_text(&self, session_id: &str, run_id: u64, attempt: &str, text: &str, sink: &EventSink) -> Result<()> {
        let text = text.trim();
        ensure!(!text.is_empty() && text.len() <= 4000, "a typed message must be 1–4000 characters");
        let slot = self.slot(session_id)?;
        // Through the lifecycle gate, like Stop (EYES-2 67b4d900): no typed
        // question starts a turn while a deadline is stopping one.
        let _gate = slot.lifecycle.lock().await;
        let (client, thread_id, meeting_no, conn, research) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            ensure!(run.phase == RunPhase::Live, "the meeting is not connected");
            (Arc::clone(run.client.as_ref().context("meeting process missing")?), run.thread_id.clone().context("meeting thread missing")?,
             run.meeting_no, run.conn.load(Ordering::Acquire), Arc::clone(&run.research))
        };
        // Deep answers (build 1): the host's fixed note goes before the
        // question the researcher reads; the saved row is the user's words.
        let asked = if research_of(&research).deep { format!("{}\n\n{text}", prompts::DEEP_NOTE) } else { text.to_string() };
        let input = json!([{"type": "text", "text": asked}]);
        let running = research_of(&research).active.clone();
        let bounded = |method: &'static str, params: Value| {
            let client = Arc::clone(&client);
            async move {
                tokio::time::timeout(TYPED_BOUND, client.request(method, params)).await
                    .map_err(|_| anyhow::anyhow!("the researcher did not take the question within {}s", TYPED_BOUND.as_secs()))
            }
        };
        let mut turn: Option<String> = None;
        let steered = match running {
            Some(turn_id) => match bounded("turn/steer", json!({"threadId": thread_id, "expectedTurnId": turn_id, "input": input})).await? {
                Ok(_) => {
                    turn = Some(turn_id);
                    true
                }
                Err(crate::agents::codex::client::RequestFailure::Rpc { .. }) => false,
                Err(e) => return Err(e.into()),
            },
            None => false,
        };
        if !steered {
            let started = bounded("turn/start", json!({"threadId": thread_id, "input": input})).await??;
            turn = started["turn"]["id"].as_str().map(str::to_string);
        }
        tracing::info!(target: "meeting", session_id, run_id, steered, "typed question sent to the researcher");
        // With its research turn (build 1): its card shows this question.
        record_research(self, &slot, session_id, run_id, Some(conn), meeting_no, "user", "typed", text, sink, "final",
            turn.as_deref(), None);
        Ok(())
    }

    /// Orient the meeting's researcher (slice 1b F1; the user, 2026-11-03
    /// 00:45Z: "It should be oriented on meeting start"): once per meeting,
    /// before the voice connects. A new meeting starts the fixed
    /// [`prompts::ORIENT_PROMPT`] as the first turn on its thread — the
    /// researcher keeps what it read for the rest of the meeting, and its
    /// answer becomes the briefing every voice connection is given. A resumed
    /// meeting returns at once, or waits for an orientation still running.
    /// The wait is bounded by the orientation's own deadline (the pump stops
    /// it at [`MeetingRegistry::orient_bound`] like any research turn, by an
    /// observed end); an End or a dead process ends the wait with an error.
    pub async fn orient_run(&self, session_id: &str, run_id: u64, attempt: &str, sink: &EventSink) -> Result<OrientView> {
        let slot = self.slot(session_id)?;
        let research = {
            let _gate = slot.lifecycle.lock().await;
            let (client, thread_id, research, meeting_no, sources) = {
                let inner = slot.inner.lock().await;
                let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                    .context("that meeting is no longer running")?;
                ensure!(!run.paused, "the meeting is paused; resume it first");
                ensure!(matches!(run.phase, RunPhase::Ready | RunPhase::Live), "the meeting is {:?}, not ready to orient", run.phase);
                (Arc::clone(run.client.as_ref().context("meeting process missing")?), run.thread_id.clone().context("meeting thread missing")?,
                 Arc::clone(&run.research), run.meeting_no, run.sources)
            };
            let start = {
                let mut r = research_of(&research);
                let start = r.orient == Orientation::NotStarted;
                if start {
                    r.orient = Orientation::Running;
                    r.orienting = true;
                }
                start
            };
            if start {
                let input = json!([{"type": "text", "text": prompts::ORIENT_PROMPT}]);
                let sent = tokio::time::timeout(TYPED_BOUND, client.request("turn/start", json!({"threadId": thread_id, "input": input}))).await;
                if matches!(sent, Ok(Ok(_))) {
                    tracing::info!(target: "meeting", session_id, run_id, "orientation started");
                } else {
                    {
                        let mut r = research_of(&research);
                        r.orienting = false;
                        r.orient = Orientation::Partial;
                    }
                    tracing::warn!(target: "meeting", session_id, run_id, "the orientation could not be started");
                    record(self, &slot, session_id, run_id, None, meeting_no, "system", "host", ORIENT_FAILED_ROW, sink, "error");
                }
            }
            (research, sources)
        };
        let (research, sources) = research;
        let limit = tokio::time::Instant::now() + self.orient_bound + self.research_stop_wait + STOP_NOTE_BOUND * 2;
        loop {
            {
                let r = research_of(&research);
                if matches!(r.orient, Orientation::Complete | Orientation::Partial) {
                    return Ok(orient_view(&r, sources));
                }
            }
            let alive = slot.inner.lock().await.run.as_ref().is_some_and(|r| r.run_id == run_id);
            ensure!(alive, "the meeting ended while it was orienting");
            if tokio::time::Instant::now() >= limit {
                let r = research_of(&research);
                let mut view = orient_view(&r, sources);
                view.status = Orientation::Partial;
                return Ok(view);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The dialog's Prepare notes button (slice 1b G): the fixed
    /// [`prompts::NOTES_PROMPT`] goes to the researcher as a typed question
    /// does, and the transcript says the user asked. The draft it makes waits
    /// for the user's Save.
    pub async fn prepare_notes(&self, session_id: &str, run_id: u64, attempt: &str, sink: &EventSink) -> Result<()> {
        let slot = self.slot(session_id)?;
        let _gate = slot.lifecycle.lock().await;
        let (client, thread_id, meeting_no, research) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            ensure!(!run.paused, "the meeting is paused; resume it first");
            (Arc::clone(run.client.as_ref().context("meeting process missing")?), run.thread_id.clone().context("meeting thread missing")?,
             run.meeting_no, Arc::clone(&run.research))
        };
        let input = json!([{"type": "text", "text": prompts::NOTES_PROMPT}]);
        let running = research_of(&research).active.clone();
        let steered = match running {
            Some(turn_id) => matches!(tokio::time::timeout(TYPED_BOUND, client.request("turn/steer",
                json!({"threadId": thread_id, "expectedTurnId": turn_id, "input": input}))).await, Ok(Ok(_))),
            None => false,
        };
        if !steered {
            tokio::time::timeout(TYPED_BOUND, client.request("turn/start", json!({"threadId": thread_id, "input": input}))).await
                .map_err(|_| anyhow::anyhow!("the researcher did not take the request within {}s", TYPED_BOUND.as_secs()))??;
        }
        record(self, &slot, session_id, run_id, None, meeting_no, "system", "notes", "You asked for this meeting's notes.", sink, "final");
        Ok(())
    }

    /// A research turn ran past [`MeetingRegistry::research_bound`] (slice 1b
    /// E2; EYES-2 7dcc0029, 67b4d900). Through the lifecycle gate, like Stop,
    /// and so serialized with typed questions:
    /// 1. its output stops being used (`stopping`);
    /// 2. the live voice is told FIRST — the interrupted turn's completion
    ///    would otherwise read to it as an empty result — with a note that
    ///    names no lookup and claims no outcome; a note not taken ends the
    ///    meeting rather than reach a later call;
    /// 3. if the turn still runs, it is interrupted, and only its completion,
    ///    SEEN within [`MeetingRegistry::research_stop_wait`], ends it — an
    ///    acknowledgement, a refusal or silence does not: then the meeting is
    ///    ended, which ends the turn with the process (transcript and hold
    ///    kept);
    /// 4. the transcript says which of the two happened, once it is known.
    async fn stop_research(&self, slot: &super::MeetingSlot, session_id: &str, run_id: u64, turn_id: &str, why: StopWhy, sink: &EventSink) {
        let _gate = slot.lifecycle.lock().await;
        self.stop_research_gated(slot, session_id, run_id, turn_id, why, sink).await;
    }

    /// [`stop_research`](Self::stop_research) for a caller already holding
    /// the slot's lifecycle gate.
    async fn stop_research_gated(&self, slot: &super::MeetingSlot, session_id: &str, run_id: u64, turn_id: &str, why: StopWhy,
                                 sink: &EventSink) {
        let (live, client, thread_id, meeting_no, research) = {
            let inner = slot.inner.lock().await;
            let Some(run) = inner.run.as_ref().filter(|r| r.run_id == run_id && research_is(&r.research, turn_id)) else {
                return;
            };
            (run.phase == RunPhase::Live, run.client.clone(), run.thread_id.clone(), run.meeting_no, Arc::clone(&run.research))
        };
        let (Some(client), Some(thread_id)) = (client, thread_id) else { return };
        let orientation = {
            let mut r = research_of(&research);
            r.stopping = Some(turn_id.to_string());
            r.orientation_turn.as_deref() == Some(turn_id)
        };
        match why {
            StopWhy::Deadline => tracing::warn!(target: "meeting", session_id, run_id, live, "a research turn ran past its time limit; ending it"),
            StopWhy::User => tracing::info!(target: "meeting", session_id, run_id, live, "the user cancelled a research turn"),
        }
        let unstopped = |why: &'static str| async move {
            record(self, slot, session_id, run_id, None, meeting_no, "system", "host", RESEARCH_UNSTOPPED_ROW, sink, "error");
            self.retire_now(slot, session_id, run_id, why).await;
        };
        if live {
            let note = if why == StopWhy::User { prompts::RESEARCH_CANCELLED_NOTE } else { prompts::RESEARCH_STOPPED_NOTE };
            match send_developer_note(&client, &thread_id, note).await {
                NoteSent::Taken => {}
                // The refusal's text is the provider's: never logged (EYES-2 a8660fea).
                NoteSent::Refused(_) => tracing::warn!(target: "meeting", session_id, run_id,
                    "the app-server refused the note that a lookup was ended"),
                NoteSent::Unknown => return unstopped("a lookup-ended note was not taken in time").await,
            }
        }
        // It may have finished on its own while the note went out.
        if research_is(&research, turn_id) {
            let interrupt = json!({"threadId": thread_id, "turnId": turn_id});
            let _ = tokio::time::timeout(STOP_NOTE_BOUND, client.request("turn/interrupt", interrupt)).await;
            let deadline = tokio::time::Instant::now() + self.research_stop_wait;
            while research_is(&research, turn_id) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if research_is(&research, turn_id) {
                return unstopped("a lookup past its time limit was not seen to end").await;
            }
        }
        let row = if orientation { ORIENT_STOPPED_ROW } else if why == StopWhy::User { RESEARCH_CANCELLED_ROW } else { RESEARCH_STOPPED_ROW };
        record(self, slot, session_id, run_id, None, meeting_no, "system", "host", row, sink, "error");
        let mut r = research_of(&research);
        if r.stopping.as_deref() == Some(turn_id) {
            r.stopping = None;
        }
    }

    /// The user pressed Stop (slice 1b D1): the dialog has already silenced
    /// the voice locally. The Stop is saved first, whatever happens to the
    /// note (EYES-2 5825c0f7): from that row the next voice's history marks the
    /// stopped reply as possibly not heard in full. Then, while the call is still live, the
    /// voice is told with the fixed developer note. The provider's generation
    /// is not cancelled — Codex offers no such method — so this is honest
    /// about what it stops. Only the run's owner, for its current connection.
    ///
    /// The whole Stop passes the lifecycle gate (EYES-2 a8622c92): no Pause,
    /// Resume or new connection can move the thread to another call between
    /// the check and the note. The app-server's answer means the note was
    /// queued while this call was the thread's call; without an answer within
    /// [`STOP_NOTE_BOUND`] it might still reach a later call, so the meeting
    /// is ended instead (its transcript stays).
    pub async fn stop_talking(&self, session_id: &str, run_id: u64, attempt: &str, conn: u64, sink: &EventSink) -> Result<()> {
        let slot = self.slot(session_id)?;
        let _gate = slot.lifecycle.lock().await;
        let (live, client, thread_id, meeting_no) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            ensure!(conn > 0 && run.conn.load(Ordering::Acquire) == conn, "that voice connection has ended");
            (run.phase == RunPhase::Live, run.client.clone(), run.thread_id.clone(), run.meeting_no)
        };
        tracing::info!(target: "meeting", session_id, run_id, conn, live, "the user stopped the voice");
        record(self, &slot, session_id, run_id, Some(conn), meeting_no, "system", store::STOP_SOURCE, STOP_ROW, sink, "final");
        if !live {
            // The call has already closed: there is no voice left to tell.
            return Ok(());
        }
        let (Some(client), Some(thread_id)) = (client, thread_id) else { bail!("the meeting process is missing") };
        match send_developer_note(&client, &thread_id, prompts::STOP_NOTE).await {
            NoteSent::Taken => Ok(()),
            // Refused: nothing was queued, so nothing can arrive later.
            NoteSent::Refused(e) => Err(e.context("the voice is silenced, but it could not be told that you stopped it")),
            NoteSent::Unknown => {
                self.retire_now(&slot, session_id, run_id, "a Stop note was not taken in time").await;
                bail!("the voice is silenced, but the meeting did not take the Stop note in time, so the meeting was ended \
                       to keep that note from reaching a later call; start a new one (its transcript is kept)")
            }
        }
    }

    /// One diagnostics sample from the dialog: accepted only from the run's
    /// owner, for its current voice connection, within bounds; logged as
    /// metadata ([`super::diag`]).
    pub async fn diag(&self, session_id: &str, run_id: u64, attempt: &str, conn: u64, sample: &super::diag::MeetingDiagSample) -> Result<()> {
        sample.validate()?;
        let slot = self.slot(session_id)?;
        {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt)
                .context("that meeting is no longer running")?;
            ensure!(run.conn.load(Ordering::Acquire) == conn, "that voice connection has ended");
        }
        super::diag::log_sample(session_id, run_id, conn, sample);
        Ok(())
    }

    /// Pause the request's meeting (its dialog closed, or the user left the
    /// session): stop the open voice connection — which ends voice billing —
    /// and wait for its observed close, keeping the app-server, its thread
    /// and the hold. A close that cannot be observed within the bound ends
    /// the meeting instead (EYES-2 f3ac1677); its transcript stays.
    pub async fn pause_run(self: &Arc<Self>, session_id: &str, run_id: u64, attempt: &str) -> Result<PauseView> {
        let slot = self.slot(session_id)?;
        // Withdraw the request first, as End does: a Resume of it that has
        // not yet taken the meeting over then stops at the gate and leaves
        // the meeting paused as it was; one that already took it over is
        // paused here, after it (EYES-2, the pending-Resume case).
        slot.claim.send_if_modified(|c| {
            let mine = c.as_deref() == Some(attempt);
            if mine {
                *c = None;
            }
            mine
        });
        let _gate = slot.lifecycle.lock().await;
        let open = {
            let inner = slot.inner.lock().await;
            let Some(run) = inner.run.as_ref().filter(|r| r.run_id == run_id && r.owner == attempt) else {
                return Ok(PauseView { paused: false, epoch: None });
            };
            matches!(run.phase, RunPhase::Connecting | RunPhase::Live).then(|| {
                (run.client.clone(), run.thread_id.clone(), run.conn.load(Ordering::Acquire), Arc::clone(&run.closed))
            })
        };
        if let Some(open) = open {
            if !drain_open(open).await {
                self.retire_now(&slot, session_id, run_id, "a paused meeting's call did not close in time").await;
                return Ok(PauseView { paused: false, epoch: None });
            }
        }
        let epoch = {
            let mut inner = slot.inner.lock().await;
            let Some(run) = inner.run.as_mut().filter(|r| r.run_id == run_id) else {
                return Ok(PauseView { paused: false, epoch: None });
            };
            run.phase = RunPhase::Ready;
            run.paused = true;
            run.epoch += 1;
            run.epoch
        };
        tracing::info!(target: "meeting", session_id, run_id, epoch, "meeting paused");
        self.arm_idle(session_id, run_id, epoch);
        Ok(PauseView { paused: true, epoch: Some(epoch) })
    }

    /// Resume a meeting for a reopened dialog's request `attempt` (claimed
    /// first with [`claim_start`](Self::claim_start)). The run must still be
    /// the one the dialog saw (`epoch`). A call still open — a lost pause, a
    /// reloaded webview — is stopped and drained first. Ownership moves to the
    /// new request under the lifecycle gate, so the old owner's late calls
    /// fail the owner check; then the dialog connects as usual.
    pub async fn resume_run(self: &Arc<Self>, session_id: &str, run_id: u64, epoch: u64, attempt: &str) -> Result<StartedView> {
        check_attempt(attempt)?;
        let slot = self.slot(session_id)?;
        let claim = slot.claim.subscribe();
        let _gate = slot.lifecycle.lock().await;
        ensure!(is_claim(&claim, attempt), "{SUPERSEDED}");
        let open = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id)
                .context("that meeting has ended; start a new one")?;
            ensure!(run.phase != RunPhase::Starting, "that meeting is still starting");
            ensure!(run.epoch == epoch, "that meeting changed since the dialog opened; reopen it");
            matches!(run.phase, RunPhase::Connecting | RunPhase::Live).then(|| {
                (run.client.clone(), run.thread_id.clone(), run.conn.load(Ordering::Acquire), Arc::clone(&run.closed))
            })
        };
        if let Some(open) = open {
            if !drain_open(open).await {
                self.retire_now(&slot, session_id, run_id, "a resumed meeting's old call did not close in time").await;
                bail!("the meeting's last call could not be closed cleanly, so it was ended; start a new one (its transcript is kept)");
            }
        }
        let mut inner = slot.inner.lock().await;
        let run = inner.run.as_mut().filter(|r| r.run_id == run_id)
            .context("that meeting has ended; start a new one")?;
        run.owner = attempt.to_string();
        run.epoch += 1;
        run.paused = false;
        run.phase = RunPhase::Ready;
        slot.live_run.store(run_id, Ordering::Release);
        tracing::info!(target: "meeting", session_id, run_id, epoch = run.epoch, "meeting resumed");
        let (deep, lookup) = {
            let r = research_of(&run.research);
            let lookup = r.active.as_ref().filter(|t| r.orientation_turn.as_ref() != Some(*t))
                .map(|t| LookupView { turn: t.clone(), ms: r.ms_of(Some(t)).unwrap_or(0) });
            (r.deep, lookup)
        };
        Ok(StartedView { run_id, meeting_no: run.meeting_no, deep, lookup })
    }

    /// End a paused meeting from a reopened dialog, which does not own it:
    /// only while it still has no open call, at the `epoch` the dialog saw
    /// (EYES-2). A meeting with an open call, or one that changed, is refused.
    pub async fn end_paused(&self, session_id: &str, run_id: u64, epoch: u64) -> Result<()> {
        let slot = self.slot(session_id)?;
        let _gate = slot.lifecycle.lock().await;
        let run = {
            let mut inner = slot.inner.lock().await;
            let Some(run) = inner.run.as_ref().filter(|r| r.run_id == run_id) else { return Ok(()) };
            // Ready = no open call: paused, or left behind by a dialog that is
            // gone. A run with an open call has an owner that can End it.
            ensure!(run.epoch == epoch && run.phase == RunPhase::Ready,
                "that meeting changed since the dialog opened; reopen it");
            inner.run.take()
        };
        if let Some(run) = run {
            retire(&slot, run).await;
        }
        Ok(())
    }

    /// Retire a run now, whoever owns it (the caller holds the gate).
    async fn retire_now(&self, slot: &super::MeetingSlot, session_id: &str, run_id: u64, why: &'static str) {
        let run = {
            let mut inner = slot.inner.lock().await;
            if inner.run.as_ref().is_some_and(|r| r.run_id == run_id) { inner.run.take() } else { None }
        };
        if let Some(run) = run {
            tracing::warn!(target: "meeting", session_id, run_id, "{why}; the meeting was ended");
            retire(slot, run).await;
        }
    }

    /// A paused meeting idle for [`MeetingRegistry::idle`] is retired; its
    /// transcript stays. A Resume, an End or a newer pause changes the epoch
    /// first, so this timer then does nothing.
    fn arm_idle(self: &Arc<Self>, session_id: &str, run_id: u64, epoch: u64) {
        let (registry, session_id, idle) = (Arc::clone(self), session_id.to_string(), self.idle);
        tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            let Ok(slot) = registry.slot(&session_id) else { return };
            let _gate = slot.lifecycle.lock().await;
            let run = {
                let mut inner = slot.inner.lock().await;
                let idle_run = inner.run.as_ref()
                    .is_some_and(|r| r.run_id == run_id && r.epoch == epoch && r.paused && r.phase == RunPhase::Ready);
                if idle_run { inner.run.take() } else { None }
            };
            if let Some(run) = run {
                tracing::info!(target: "meeting", session_id = %session_id, run_id, "a paused meeting reached its idle limit and was ended");
                retire(&slot, run).await;
            }
        });
    }

    /// End the request's meeting (the dialog's End, its close, a session
    /// switch, a cancelled Start's late reply). The request is withdrawn
    /// first, so a Start of it that has not finished stops and creates
    /// nothing; then, through the lifecycle gate, the run it still owns —
    /// matching `run_id` when one is given — is retired. Another request's
    /// run is never touched, so a stale End cannot stop a newer meeting. The
    /// work hold is NOT touched — only Resume work releases it.
    pub async fn end_run(&self, session_id: &str, run_id: Option<u64>, attempt: &str) -> Result<()> {
        let slot = self.slot(session_id)?;
        slot.claim.send_if_modified(|c| {
            let mine = c.as_deref() == Some(attempt);
            if mine {
                *c = None;
            }
            mine
        });
        let _gate = slot.lifecycle.lock().await;
        let run = {
            let mut inner = slot.inner.lock().await;
            let owned = inner.run.as_ref().is_some_and(|r| r.owner == attempt && run_id.is_none_or(|id| id == r.run_id));
            if owned { inner.run.take() } else { None }
        };
        if let Some(run) = run {
            retire(&slot, run).await;
        }
        Ok(())
    }

    /// Session close/teardown: withdraw any Start in progress and retire the
    /// session's run, whichever request owns it.
    pub async fn end_session(&self, session_id: &str) {
        let Ok(slot) = self.slot(session_id) else { return };
        slot.claim.send_replace(None);
        let _gate = slot.lifecycle.lock().await;
        let run = slot.inner.lock().await.run.take();
        if let Some(run) = run {
            retire(&slot, run).await;
        }
    }

    /// The live run, for the dialog's first paint: its id, phase and epoch
    /// (Resume and `end_paused` name the epoch they saw).
    pub async fn run_view(&self, session_id: &str) -> Result<Option<(u64, RunPhase, u64)>> {
        let slot = self.slot(session_id)?;
        let inner = slot.inner.lock().await;
        Ok(inner.run.as_ref().map(|r| (r.run_id, r.phase, r.epoch)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> prompts::MachineFacts {
        prompts::MachineFacts {
            phase: None, work_held: false, hold_since: None, now: "2026-11-01T00:00:00Z".parse().unwrap(),
            participants: 2, documents: 0, earlier_meetings: 0, latest_meeting_at: None,
            reach: tools::Reach::default(),
        }
    }

    fn note(method: &str, params: Value) -> Incoming {
        Incoming::Notification(crate::agents::codex::client::Notification { method: method.into(), params })
    }

    /// EYES-2 42cf6c37, d06ef04e and 37561221 through the real pump: no
    /// partial transcript text leaves the backend, so a secret split across
    /// chunks is never shown and the stored row is redacted whole; a remote
    /// close returns the run to Ready (it can connect again); the process
    /// ending clears the run so the next Start is fresh.
    #[tokio::test]
    async fn the_pump_redacts_whole_partials_and_clears_closed_runs() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let slot = reg.slot("s-1").unwrap();
        {
            let mut inner = slot.inner.lock().await;
            let mut run = ActiveRun::starting(1, 1, "attempt-a1");
            run.phase = RunPhase::Live;
            run.conn.store(1, Ordering::Release);
            inner.run = Some(run);
        }
        slot.latest_run.store(1, Ordering::Release);
        slot.live_run.store(1, Ordering::Release);
        let seen = Arc::new(std::sync::Mutex::new(Vec::<MeetingEvent>::new()));
        let sink: EventSink = { let seen = Arc::clone(&seen); Arc::new(move |e| seen.lock().unwrap().push(e)) };
        let (tx, rx) = mpsc::unbounded_channel();
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        tx.send(note("thread/realtime/transcript/delta", json!({"role": "user", "delta": format!("my token {}", &token[..10])}))).unwrap();
        tx.send(note("thread/realtime/transcript/delta", json!({"role": "user", "delta": &token[10..]}))).unwrap();
        tx.send(note("thread/realtime/closed", json!({"reason": "remote"}))).unwrap();
        let (conn, closed) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().unwrap();
            (Arc::clone(&run.conn), Arc::clone(&run.closed))
        };
        let pump = tokio::spawn(pump(Arc::clone(&reg), Arc::clone(&slot), "s-1".into(), 1, 1, conn,
            Arc::clone(&closed), Arc::new(std::sync::Mutex::new(None)), Arc::new(std::sync::Mutex::new(Research::default())), rx, sink));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(seen.lock().unwrap().iter().all(|e| e.kind != "partial" && !e.text.as_deref().unwrap_or("").contains("ghp_")),
            "no partial text leaves the backend: {:?}", seen.lock().unwrap());
        assert_eq!(slot.inner.lock().await.run.as_ref().map(|r| r.phase), Some(RunPhase::Ready), "a remote close can reconnect");
        drop(tx);
        pump.await.unwrap();
        assert!(slot.inner.lock().await.run.is_none(), "a dead run is not handed to the next Start");
        let rows = store::read_transcript(dir.path(), "s-1", 10).unwrap().0;
        assert!(rows.iter().all(|r| !r.text.contains(&token)), "{rows:?}");
    }

    /// Slice 1b J: the voice's line is captioned while it is spoken — whole
    /// words only, a split secret never shown, the caption never saved — and
    /// each line has its own segment; the user's own speech is not captioned.
    #[tokio::test]
    async fn the_voices_line_is_captioned_safely_while_it_is_spoken() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let slot = reg.slot("s-1").unwrap();
        {
            let mut inner = slot.inner.lock().await;
            let mut run = ActiveRun::starting(1, 1, "attempt-a1");
            run.phase = RunPhase::Live;
            run.conn.store(1, Ordering::Release);
            inner.run = Some(run);
        }
        slot.latest_run.store(1, Ordering::Release);
        slot.live_run.store(1, Ordering::Release);
        let (seen, sink) = sink();
        let (tx, rx) = mpsc::unbounded_channel();
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        for delta in ["Slide 18 ", "uses ", &format!("key {}", &token[..9]), &token[9..], " here.", " Done"] {
            tx.send(note("thread/realtime/transcript/delta", json!({"role": "assistant", "delta": delta}))).unwrap();
        }
        tx.send(note("thread/realtime/transcript/delta", json!({"role": "user", "delta": "my own words "}))).unwrap();
        tx.send(note("thread/realtime/transcript/done", json!({"role": "assistant", "text": format!("Slide 18 uses key {token} here. Done")}))).unwrap();
        tx.send(note("thread/realtime/transcript/delta", json!({"role": "assistant", "delta": "Next line "}))).unwrap();
        let (conn, closed) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().unwrap();
            (Arc::clone(&run.conn), Arc::clone(&run.closed))
        };
        let pump = tokio::spawn(pump(Arc::clone(&reg), Arc::clone(&slot), "s-1".into(), 1, 1, conn,
            Arc::clone(&closed), Arc::new(std::sync::Mutex::new(None)), Arc::new(std::sync::Mutex::new(Research::default())), rx, sink));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let captions: Vec<(u64, String)> = seen.lock().unwrap().iter().filter(|e| e.kind == "caption")
            .map(|e| (e.seq.unwrap(), e.text.clone().unwrap())).collect();
        assert!(captions.iter().all(|(_, t)| !t.contains("ghp_") && !t.contains("a1B2")), "{captions:?}");
        assert_eq!(captions.first(), Some(&(1, "Slide 18".to_string())), "{captions:?}");
        assert!(captions.iter().any(|(seq, t)| *seq == 1 && t.contains("[redacted:") && t.ends_with("here.")), "{captions:?}");
        assert_eq!(captions.last(), Some(&(2, "Next line".to_string())), "a new line is a new segment: {captions:?}");
        assert!(seen.lock().unwrap().iter().filter(|e| e.kind == "caption").all(|e| e.conn == Some(1) && e.role.as_deref() == Some("assistant")));
        assert!(captions.iter().all(|(_, t)| !t.contains("my own words")), "the user is not captioned");
        drop(tx);
        pump.await.unwrap();
        let rows = store::read_transcript(dir.path(), "s-1", 10).unwrap().0;
        assert!(rows.iter().all(|r| !r.text.contains(&token)), "{rows:?}");
        assert!(rows.iter().all(|r| r.text != "Slide 18"), "no caption is saved: {rows:?}");
    }

    /// EYES-2 089348f6: a line cut off mid-secret — by a remote close or the
    /// stream's end, for either speaker — keeps only its whole words; the
    /// unfinished fragment is neither saved nor shown. EYES-2 7fb86ffe: the
    /// next connection's first line is a new caption segment.
    #[tokio::test]
    async fn a_line_cut_off_mid_secret_keeps_only_its_whole_words() {
        let jwt_head = format!("eyJ{}.eyJ{}", "Q".repeat(30), "R".repeat(30));
        let pem = format!("-----BEGIN PRIVATE KEY-----\nMII{}", "S".repeat(40));
        for (role, fragment) in [("assistant", format!("sk-{}", "T".repeat(31))), ("user", jwt_head.clone()), ("assistant", pem.clone())] {
            for by_close in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
                let slot = reg.slot("s-1").unwrap();
                {
                    let mut inner = slot.inner.lock().await;
                    let mut run = ActiveRun::starting(1, 1, "attempt-a1");
                    run.phase = RunPhase::Live;
                    run.conn.store(1, Ordering::Release);
                    inner.run = Some(run);
                }
                slot.latest_run.store(1, Ordering::Release);
                slot.live_run.store(1, Ordering::Release);
                let (seen, sink) = sink();
                let (tx, rx) = mpsc::unbounded_channel();
                tx.send(note("thread/realtime/transcript/delta", json!({"role": role, "delta": format!("Hello there, the value is {fragment}")}))).unwrap();
                if by_close {
                    tx.send(note("thread/realtime/closed", json!({"reason": "transport_closed"}))).unwrap();
                }
                let (conn, closed) = {
                    let inner = slot.inner.lock().await;
                    let run = inner.run.as_ref().unwrap();
                    (Arc::clone(&run.conn), Arc::clone(&run.closed))
                };
                let pump = tokio::spawn(pump(Arc::clone(&reg), Arc::clone(&slot), "s-1".into(), 1, 1, Arc::clone(&conn),
                    Arc::clone(&closed), Arc::new(std::sync::Mutex::new(None)), Arc::new(std::sync::Mutex::new(Research::default())), rx, sink));
                if by_close {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    // A resumed connection opening with the same words gets
                    // its caption at once, as a new segment.
                    conn.store(2, Ordering::Release);
                    tx.send(note("thread/realtime/transcript/delta", json!({"role": "assistant", "delta": "Hello there, "}))).unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                drop(tx);
                pump.await.unwrap();
                let piece: String = fragment.chars().skip(3).take(12).collect();
                let rows = store::read_transcript(dir.path(), "s-1", 10).unwrap().0;
                let cut = rows.iter().find(|r| r.role == role).unwrap_or_else(|| panic!("{role}/{by_close}: {rows:?}"));
                assert_eq!(cut.text, "Hello there, the value is [cut off]", "{role}/{by_close}");
                let events = seen.lock().unwrap().clone();
                assert!(events.iter().all(|e| !e.text.as_deref().unwrap_or("").contains(&piece)
                    && !e.row.as_ref().is_some_and(|r| r.text.contains(&piece))), "{role}/{by_close}: {events:?}");
                if by_close {
                    let last = events.iter().rev().find(|e| e.kind == "caption").unwrap();
                    assert_eq!((last.conn, last.text.as_deref()), (Some(2), Some("Hello there,")), "{events:?}");
                    assert_eq!(last.seq, Some(2), "the close began a new segment: {events:?}");
                }
            }
        }
    }

    fn sink() -> (Arc<std::sync::Mutex<Vec<MeetingEvent>>>, EventSink) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<MeetingEvent>::new()));
        let sink: EventSink = { let seen = Arc::clone(&seen); Arc::new(move |e| seen.lock().unwrap().push(e)) };
        (seen, sink)
    }

    fn flag() -> Arc<std::sync::atomic::AtomicBool> {
        Arc::new(std::sync::atomic::AtomicBool::new(false))
    }

    /// A stand-in for the meeting's app-server: a client over an in-memory
    /// pipe whose far end closes (ending the pump) when the run is stopped.
    fn fake_spawned(stopped: Arc<std::sync::atomic::AtomicBool>) -> Spawned {
        let (near, far) = tokio::io::duplex(1024);
        let (reader, writer) = tokio::io::split(near);
        let (client, incoming) = CodexClient::start(reader, writer);
        let (stop, stop_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = stop_rx.await;
            stopped.store(true, Ordering::Release);
            drop(far);
        });
        Spawned { client: Arc::new(client), incoming, thread_id: "thread-1".into(), stop }
    }

    /// Sets its flag when dropped: a start abandoned mid-way drops its spawn.
    struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    /// A spawn that never finishes on its own.
    fn stuck(dropped: Arc<std::sync::atomic::AtomicBool>) -> impl std::future::Future<Output = Result<Spawned>> {
        async move {
            let _guard = DropFlag(dropped);
            std::future::pending::<Result<Spawned>>().await
        }
    }

    async fn ready(reg: &Arc<MeetingRegistry>, session: &str, attempt: &str, stopped: Arc<std::sync::atomic::AtomicBool>) -> StartedView {
        reg.claim_start(session, attempt).unwrap();
        reg.start_with(session, "m1", attempt, sink().1, async move { Ok(fake_spawned(stopped)) }).await.unwrap()
    }

    async fn until_starting(reg: &MeetingRegistry, session: &str) {
        for _ in 0..200 {
            if matches!(reg.run_view(session).await.unwrap(), Some((_, RunPhase::Starting, _))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the start never created its run");
    }

    /// EYES-2 2b389712, the reproducer: view A's Start is still starting when
    /// A unmounts; a remounted view B starts. A's End (with no run yet)
    /// abandons A's start, and A's late End — by B's number or none — and a
    /// stale Start of A cannot stop B's meeting.
    #[tokio::test]
    async fn a_cancelled_start_is_abandoned_and_its_late_calls_cannot_stop_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let dropped = flag();
        reg.claim_start("s-1", "attempt-a1").unwrap();
        let a = {
            let (reg, dropped) = (Arc::clone(&reg), Arc::clone(&dropped));
            tokio::spawn(async move { reg.start_with("s-1", "m1", "attempt-a1", sink().1, stuck(dropped)).await })
        };
        until_starting(&reg, "s-1").await;
        reg.end_run("s-1", None, "attempt-a1").await.unwrap();
        let a = tokio::time::timeout(Duration::from_secs(5), a).await.expect("the withdrawn start stops at once");
        assert!(a.unwrap().unwrap_err().to_string().contains("cancelled or replaced"));
        assert!(dropped.load(Ordering::Acquire), "the half-started process is dropped");
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);

        let stopped_b = flag();
        let b = ready(&reg, "s-1", "attempt-b1", Arc::clone(&stopped_b)).await;
        reg.end_run("s-1", Some(b.run_id), "attempt-a1").await.unwrap();
        reg.end_run("s-1", None, "attempt-a1").await.unwrap();
        let stale = reg.start_with("s-1", "m1", "attempt-a1", sink().1, async { bail!("a stale Start must not spawn") }).await;
        assert!(stale.unwrap_err().to_string().contains("cancelled or replaced"));
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| (v.0, v.1)), Some((b.run_id, RunPhase::Ready)));
        assert!(!stopped_b.load(Ordering::Acquire), "B's meeting still runs");
    }

    /// A newer Start abandons an older request still starting (its End was
    /// lost): the older one stops before creating or replacing anything.
    #[tokio::test]
    async fn a_newer_claim_abandons_an_older_start_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let dropped = flag();
        reg.claim_start("s-1", "attempt-a1").unwrap();
        let a = {
            let (reg, dropped) = (Arc::clone(&reg), Arc::clone(&dropped));
            tokio::spawn(async move { reg.start_with("s-1", "m1", "attempt-a1", sink().1, stuck(dropped)).await })
        };
        until_starting(&reg, "s-1").await;
        let b = tokio::time::timeout(Duration::from_secs(5), ready(&reg, "s-1", "attempt-b1", flag())).await
            .expect("the newer Start does not wait for the abandoned one's process");
        assert!(a.await.unwrap().is_err());
        assert!(dropped.load(Ordering::Acquire));
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| (v.0, v.1)), Some((b.run_id, RunPhase::Ready)));
    }

    /// A replacement Start retires the earlier request's run — stopped, its
    /// pump flushed — before its own process is started.
    #[tokio::test]
    async fn a_replacement_start_waits_for_the_earlier_run_to_retire() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let stopped_a = flag();
        let a = ready(&reg, "s-1", "attempt-a1", Arc::clone(&stopped_a)).await;
        reg.claim_start("s-1", "attempt-b1").unwrap();
        let seen_at_spawn = flag();
        let spawn_b = {
            let (stopped_a, seen_at_spawn) = (Arc::clone(&stopped_a), Arc::clone(&seen_at_spawn));
            async move {
                seen_at_spawn.store(stopped_a.load(Ordering::Acquire), Ordering::Release);
                Ok(fake_spawned(flag()))
            }
        };
        let b = reg.start_with("s-1", "m1", "attempt-b1", sink().1, spawn_b).await.unwrap();
        assert!(seen_at_spawn.load(Ordering::Acquire), "A was stopped before B's process started");
        assert!(b.run_id > a.run_id);
        reg.end_run("s-1", Some(a.run_id), "attempt-a1").await.unwrap();
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| (v.0, v.1)), Some((b.run_id, RunPhase::Ready)));
    }

    /// Only the owning request connects, types to or ends a run; a request
    /// withdrawn before it reached the gate creates nothing.
    #[tokio::test]
    async fn only_the_owning_request_uses_its_run() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let stopped = flag();
        let a = ready(&reg, "s-1", "attempt-a1", Arc::clone(&stopped)).await;
        let err = reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0", facts()).await.unwrap_err();
        assert!(err.to_string().contains("no longer running"), "{err:#}");
        assert!(reg.send_text("s-1", a.run_id, "attempt-b1", "hello", &sink().1).await.is_err());
        reg.end_run("s-1", Some(a.run_id), "attempt-b1").await.unwrap();
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| (v.0, v.1)), Some((a.run_id, RunPhase::Ready)));
        reg.end_run("s-1", Some(a.run_id), "attempt-a1").await.unwrap();
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);
        assert!(stopped.load(Ordering::Acquire));

        reg.claim_start("s-2", "attempt-c1").unwrap();
        reg.end_run("s-2", None, "attempt-c1").await.unwrap();
        let late = reg.start_with("s-2", "m1", "attempt-c1", sink().1, async { bail!("must not spawn") }).await;
        assert!(late.unwrap_err().to_string().contains("cancelled or replaced"));
        assert_eq!(reg.run_view("s-2").await.unwrap(), None);
        assert!(reg.claim_start("s-2", "short").is_err(), "request ids are checked");
    }

    /// Run numbers repeat across sessions; ownership is per session and
    /// request, so one session's End never reaches the other's run.
    #[tokio::test]
    async fn equal_run_numbers_in_two_sessions_stay_apart() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let one = ready(&reg, "s-1", "attempt-a1", flag()).await;
        let two = ready(&reg, "s-2", "attempt-b1", flag()).await;
        assert_eq!(one.run_id, two.run_id);
        reg.end_run("s-1", Some(one.run_id), "attempt-b1").await.unwrap();
        reg.end_run("s-2", Some(two.run_id), "attempt-a1").await.unwrap();
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| (v.0, v.1)), Some((one.run_id, RunPhase::Ready)));
        assert_eq!(reg.run_view("s-2").await.unwrap().map(|v| (v.0, v.1)), Some((two.run_id, RunPhase::Ready)));
        reg.end_session("s-1").await;
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);
        assert_eq!(reg.run_view("s-2").await.unwrap().map(|v| (v.0, v.1)), Some((two.run_id, RunPhase::Ready)));
    }

    /// A scripted meeting app-server over an in-memory pipe (slice 1b
    /// tests). It answers every request with `{}`; `thread/realtime/start`
    /// is followed by an SDP notification and `thread/realtime/stop` by a
    /// `closed` — unless the test says otherwise — and the test can inject
    /// any notification at any moment, such as an old call's late events
    /// (EYES-2 f3ac1677).
    struct FakeServer {
        inject: mpsc::UnboundedSender<String>,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        close_on_stop: Arc<std::sync::atomic::AtomicBool>,
        answer_start: Arc<std::sync::atomic::AtomicBool>,
        /// How `thread/realtime/start` is answered: 0 = `{}`, 1 = an RPC
        /// error (a refusal), 2 = never (a lost acknowledgement).
        start_reply: Arc<std::sync::atomic::AtomicU8>,
        /// The developer item of the latest `thread/realtime/start`.
        last_rules: Arc<std::sync::Mutex<Option<String>>>,
        /// Every initial item of the latest `thread/realtime/start`.
        last_items: Arc<std::sync::Mutex<Option<Value>>>,
        /// The params of the latest `thread/realtime/appendText`.
        last_append: Arc<std::sync::Mutex<Option<Value>>>,
        /// How `thread/realtime/appendText` is answered, as `start_reply`.
        append_reply: Arc<std::sync::atomic::AtomicU8>,
        /// While set, an appendText is taken — routed to the thread's call of
        /// that moment and answered — only at `append_release`; the server
        /// reads and answers everything else meanwhile, the stricter model.
        hold_append: Arc<std::sync::atomic::AtomicBool>,
        append_release: Arc<tokio::sync::Notify>,
        /// The call (1, 2, … by start; 0 = none) each appendText reached when
        /// it was taken, as Codex's `text_in` routes it.
        note_calls: Arc<std::sync::Mutex<Vec<u64>>>,
        /// Every request in arrival order, with its params.
        calls: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
        /// How `turn/steer` is answered, as `start_reply`.
        steer_reply: Arc<std::sync::atomic::AtomicU8>,
        /// How `turn/interrupt` is answered, as `start_reply`.
        interrupt_reply: Arc<std::sync::atomic::AtomicU8>,
        /// How `turn/start` is answered, as `start_reply`.
        turn_start_reply: Arc<std::sync::atomic::AtomicU8>,
        /// Whether an interrupt is followed by its turn's `turn/completed`.
        complete_on_interrupt: Arc<std::sync::atomic::AtomicBool>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl FakeServer {
        fn notify(&self, method: &str, params: Value) {
            let _ = self.inject.send(json!({"method": method, "params": params}).to_string());
        }
        fn requests(&self, method: &str) -> usize {
            self.requests.lock().unwrap().iter().filter(|m| *m == method).count()
        }
    }

    fn fake_server() -> (Spawned, FakeServer) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (near, far) = tokio::io::duplex(1 << 16);
        let (reader, writer) = tokio::io::split(near);
        let (mut client, incoming) = CodexClient::start(reader, writer);
        client.timeout = Duration::from_millis(400);
        let (inject, mut injected) = mpsc::unbounded_channel::<String>();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let start_reply = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let last_rules = Arc::new(std::sync::Mutex::new(None));
        let last_items = Arc::new(std::sync::Mutex::new(None));
        let last_append = Arc::new(std::sync::Mutex::new(None));
        let append_reply = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let hold_append = flag();
        let append_release = Arc::new(tokio::sync::Notify::new());
        let note_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let current_call = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let steer_reply = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let interrupt_reply = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let turn_start_reply = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let complete_on_interrupt = flag();
        let close_on_stop = flag();
        close_on_stop.store(true, Ordering::Release);
        let answer_start = flag();
        answer_start.store(true, Ordering::Release);
        let stopped = flag();
        let (stop, mut stop_rx) = oneshot::channel::<()>();
        {
            let (requests, close_on_stop, answer_start, stopped, inject) = (Arc::clone(&requests), Arc::clone(&close_on_stop),
                Arc::clone(&answer_start), Arc::clone(&stopped), inject.clone());
            let start_reply = Arc::clone(&start_reply);
            let last_rules = Arc::clone(&last_rules);
            let last_items = Arc::clone(&last_items);
            let last_append = Arc::clone(&last_append);
            let (append_reply, hold_append, append_release) =
                (Arc::clone(&append_reply), Arc::clone(&hold_append), Arc::clone(&append_release));
            let (note_calls, current_call) = (Arc::clone(&note_calls), Arc::clone(&current_call));
            let (calls, steer_reply) = (Arc::clone(&calls), Arc::clone(&steer_reply));
            let (interrupt_reply, complete_on_interrupt) = (Arc::clone(&interrupt_reply), Arc::clone(&complete_on_interrupt));
            let turn_start_reply = Arc::clone(&turn_start_reply);
            tokio::spawn(async move {
                let (far_read, mut far_write) = tokio::io::split(far);
                let mut lines = BufReader::new(far_read).lines();
                loop {
                    tokio::select! {
                        line = lines.next_line() => {
                            let Ok(Some(line)) = line else { break };
                            let Ok(q) = serde_json::from_str::<Value>(&line) else { continue };
                            let method = q["method"].as_str().unwrap_or_default().to_string();
                            requests.lock().unwrap().push(method.clone());
                            calls.lock().unwrap().push((method.clone(), q["params"].clone()));
                            if method == "thread/realtime/start" {
                                *last_rules.lock().unwrap() = q["params"]["initialItems"][0]["text"].as_str().map(str::to_string);
                                *last_items.lock().unwrap() = Some(q["params"]["initialItems"].clone());
                            }
                            if method == "thread/realtime/appendText" {
                                *last_append.lock().unwrap() = Some(q["params"].clone());
                                if hold_append.load(Ordering::Acquire) {
                                    let (release, inject, note_calls, current_call) = (Arc::clone(&append_release),
                                        inject.clone(), Arc::clone(&note_calls), Arc::clone(&current_call));
                                    let reply = q.get("id").map(|id| json!({"id": id, "result": {}}).to_string());
                                    tokio::spawn(async move {
                                        release.notified().await;
                                        note_calls.lock().unwrap().push(current_call.load(Ordering::Acquire));
                                        if let Some(reply) = reply {
                                            let _ = inject.send(reply);
                                        }
                                    });
                                    continue;
                                }
                                note_calls.lock().unwrap().push(current_call.load(Ordering::Acquire));
                            }
                            let mode = match method.as_str() {
                                "thread/realtime/start" => start_reply.load(Ordering::Acquire),
                                "thread/realtime/appendText" => append_reply.load(Ordering::Acquire),
                                "turn/steer" => steer_reply.load(Ordering::Acquire),
                                "turn/interrupt" => interrupt_reply.load(Ordering::Acquire),
                                "turn/start" => turn_start_reply.load(Ordering::Acquire),
                                _ => 0,
                            };
                            if let (Some(id), true) = (q.get("id"), mode != 2) {
                                let reply = if mode == 1 {
                                    // Provider text that must never reach the log (EYES-2 a8660fea).
                                    json!({"id": id, "error": {"code": -32000, "message": format!("refused: {} {}",
                                        super::super::diag::tests::SECRET, super::super::diag::tests::PRIVATE)}})
                                } else if method == "turn/start" {
                                    json!({"id": id, "result": {"turn": {"id": "turn-typed"}}})
                                } else {
                                    json!({"id": id, "result": {}})
                                }.to_string() + "\n";
                                if far_write.write_all(reply.as_bytes()).await.is_err() { break; }
                            }
                            if method == "thread/realtime/start" && mode == 0 {
                                let calls = requests.lock().unwrap().iter().filter(|m| *m == "thread/realtime/start").count();
                                current_call.store(calls as u64, Ordering::Release);
                            }
                            if method == "thread/realtime/stop" {
                                current_call.store(0, Ordering::Release);
                            }
                            if method == "turn/interrupt" && complete_on_interrupt.load(Ordering::Acquire) {
                                let _ = inject.send(json!({"method": "turn/completed", "params": {"threadId": "t",
                                    "turn": {"id": q["params"]["turnId"].clone(), "items": [], "status": "interrupted"}}}).to_string());
                            }
                            if method == "thread/realtime/start" && mode == 0 && answer_start.load(Ordering::Acquire) {
                                let _ = inject.send(json!({"method": "thread/realtime/sdp", "params": {"threadId": "t", "sdp": "v=0 answer"}}).to_string());
                            }
                            if method == "thread/realtime/stop" && close_on_stop.load(Ordering::Acquire) {
                                let _ = inject.send(json!({"method": "thread/realtime/closed", "params": {"threadId": "t", "reason": "requested"}}).to_string());
                            }
                        }
                        Some(note) = injected.recv() => {
                            if far_write.write_all((note + "\n").as_bytes()).await.is_err() { break; }
                        }
                        _ = &mut stop_rx => { stopped.store(true, Ordering::Release); break; }
                    }
                }
            });
        }
        (Spawned { client: Arc::new(client), incoming, thread_id: "t".into(), stop },
         FakeServer { inject, requests, close_on_stop, answer_start, start_reply, last_rules, last_items, last_append,
                      append_reply, hold_append, append_release, note_calls, calls, steer_reply, interrupt_reply,
                      turn_start_reply, complete_on_interrupt, stopped })
    }

    async fn live(reg: &Arc<MeetingRegistry>, session: &str, attempt: &str, sink: EventSink) -> (StartedView, FakeServer, ConnectView) {
        let (spawned, server) = fake_server();
        reg.claim_start(session, attempt).unwrap();
        let started = reg.start_with(session, "m1", attempt, sink, async move { Ok(spawned) }).await.unwrap();
        let view = reg.connect_run(session, started.run_id, attempt, "v=0 offer", facts()).await.unwrap();
        (started, server, view)
    }

    async fn until<F: Fn() -> bool>(what: &str, f: F) {
        for _ in 0..400 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Slice 1b B1/B3/B6: a pause stops the call and waits for its close;
    /// Resume moves ownership to the new request, after which the old
    /// owner's late End, Pause and connect do nothing; the resumed meeting
    /// connects again as connection 2.
    #[tokio::test]
    async fn pause_keeps_the_meeting_and_resume_moves_it_to_the_new_request() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, first) = live(&reg, "s-1", "attempt-a1", sink).await;
        assert_eq!((first.conn, first.restored), (1, 0));
        let paused = reg.pause_run("s-1", a.run_id, "attempt-b1").await.unwrap();
        assert!(!paused.paused, "only the owner pauses");
        let paused = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap();
        assert!(paused.paused);
        assert_eq!(server.requests("thread/realtime/stop"), 1, "the call was stopped");
        let (run_id, phase, epoch) = reg.run_view("s-1").await.unwrap().unwrap();
        assert_eq!((run_id, phase, Some(epoch)), (a.run_id, RunPhase::Ready, paused.epoch));
        assert!(reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0", facts()).await.is_err(), "a paused meeting is resumed, not reconnected");

        reg.claim_start("s-1", "attempt-b1").unwrap();
        assert!(reg.resume_run("s-1", a.run_id, epoch + 7, "attempt-b1").await.is_err(), "a stale epoch is refused");
        let resumed = reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await.unwrap();
        assert_eq!(resumed.run_id, a.run_id);
        reg.end_run("s-1", Some(a.run_id), "attempt-a1").await.unwrap();
        assert!(!reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().paused);
        assert!(reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0", facts()).await.is_err());
        let second = reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        assert_eq!(second.conn, 2);
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Live));
        assert!(!server.stopped.load(Ordering::Acquire), "the process lived through the pause");
        drop(seen);
    }

    /// EYES-2 f3ac1677: the old connection's tail — a final transcript line
    /// and its close, delivered while the pause waits — stays attributed to
    /// connection 1, and the resumed call's lines to connection 2. Codex
    /// sends nothing of a conversation after its `closed`, so the observed
    /// close is the boundary; nothing is assigned by arrival time.
    #[tokio::test]
    async fn the_old_connections_tail_stays_with_it_across_a_resume() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        server.close_on_stop.store(false, Ordering::Release);
        let pause = {
            let reg = Arc::clone(&reg);
            tokio::spawn(async move { reg.pause_run("s-1", a.run_id, "attempt-a1").await })
        };
        until("the stop request", || server.requests("thread/realtime/stop") == 1).await;
        server.notify("thread/realtime/transcript/done", json!({"threadId": "t", "role": "assistant", "text": "old tail"}));
        server.notify("thread/realtime/closed", json!({"threadId": "t", "reason": "requested"}));
        let paused = pause.await.unwrap().unwrap();
        assert!(paused.paused, "the close was observed within the bound");
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, paused.epoch.unwrap(), "attempt-b1").await.unwrap();
        let second = reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        assert_eq!((second.conn, second.restored), (2, 1), "the old tail is now history for the new voice");
        server.notify("thread/realtime/transcript/done", json!({"threadId": "t", "role": "user", "text": "after resume"}));
        until("the resumed row", || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some("after resume"))).await;
        let conn_of = |text: &str| seen.lock().unwrap().iter().find(|e| e.text.as_deref() == Some(text)).map(|e| e.conn);
        assert_eq!(conn_of("old tail"), Some(Some(1)));
        assert_eq!(conn_of("after resume"), Some(Some(2)));
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        let saved = |text: &str| rows.iter().find(|r| r.text == text).map(|r| r.conn);
        assert_eq!((saved("old tail"), saved("after resume")), (Some(Some(1)), Some(Some(2))));
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Live), "the resumed call runs on");
    }

    /// A pause whose call never reports its close within the bound ends the
    /// meeting instead of reusing an ambiguous state (f3ac1677 fallback);
    /// a later Start begins clean.
    #[tokio::test]
    async fn a_close_that_never_comes_ends_the_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        server.close_on_stop.store(false, Ordering::Release);
        let paused = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap();
        assert!(!paused.paused, "an unobserved close ends the meeting");
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);
        until("the process stopped", || server.stopped.load(Ordering::Acquire)).await;
    }

    /// The closing paths of a paused meeting: End from a reopened dialog
    /// needs the epoch it saw; the idle limit retires an untouched pause, and
    /// a Resume that came first wins over its stale timer.
    #[tokio::test]
    async fn a_paused_meeting_ends_by_epoch_or_by_its_idle_limit() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_idle(Duration::from_millis(150)));
        let (_seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();
        assert!(reg.end_paused("s-1", a.run_id, epoch + 1).await.is_err(), "a changed meeting is not ended blind");
        reg.end_paused("s-1", a.run_id, epoch).await.unwrap();
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);
        until("the process stopped", || server.stopped.load(Ordering::Acquire)).await;

        let (b, server_b, _) = live(&reg, "s-2", "attempt-b1", sink.clone()).await;
        reg.pause_run("s-2", b.run_id, "attempt-b1").await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(reg.run_view("s-2").await.unwrap(), None, "the idle limit ended it");
        until("the idle meeting's process stopped", || server_b.stopped.load(Ordering::Acquire)).await;

        let (c, server_c, _) = live(&reg, "s-3", "attempt-c1", sink).await;
        let epoch = reg.pause_run("s-3", c.run_id, "attempt-c1").await.unwrap().epoch.unwrap();
        reg.claim_start("s-3", "attempt-c2").unwrap();
        reg.resume_run("s-3", c.run_id, epoch, "attempt-c2").await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(reg.run_view("s-3").await.unwrap().is_some(), "the resumed meeting outlives the old timer");
        assert!(!server_c.stopped.load(Ordering::Acquire));
    }

    /// Slice 1b C: each connect seeds the saved conversation (and only it)
    /// as history, and reports how much it restored.
    #[tokio::test]
    async fn a_connect_restores_the_saved_conversation() {
        let dir = tempfile::tempdir().unwrap();
        for (role, text) in [("user", "The codename is Bluebird."), ("check", "Checking: x"), ("assistant", "Noted: Bluebird.")] {
            store::append_transcript(dir.path(), "s-1", &store::TranscriptRow { turn: None, ms: None,
                meeting_no: 1, run_id: 1, role: role.into(), source: "speech".into(), text: text.into(),
                item_id: None, conn: Some(1), at: "2026-11-02T00:00:00Z".into(),
            }).unwrap();
        }
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (_, server, view) = live(&reg, "s-1", "attempt-a1", sink).await;
        assert_eq!((view.restored, view.shortened), (2, 0));
        assert_eq!(server.requests("thread/realtime/start"), 1);
    }

    /// EYES-2 a418be64: a close is published as the connection boundary only
    /// after its own cleanup has run. While that cleanup cannot proceed
    /// (the meeting lock is held), the boundary stays where it was; once it
    /// runs, a resumed second connection keeps its answer and its phase.
    #[tokio::test]
    async fn the_close_boundary_is_published_only_after_its_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        let slot = reg.slot("s-1").unwrap();
        let closed = Arc::clone(&slot.inner.lock().await.run.as_ref().unwrap().closed);
        let observed = closed.subscribe();
        {
            let _held = slot.inner.lock().await;
            server.notify("thread/realtime/closed", json!({"threadId": "t", "reason": "transport_closed"}));
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(*observed.borrow(), 0, "not reusable before its cleanup ran");
        }
        until("the published boundary", || *observed.borrow() >= 1).await;
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Ready));
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await.unwrap();
        let second = reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        assert_eq!((second.conn, second.sdp.as_str()), (2, "v=0 answer"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Live), "no late effect of connection 1");
    }

    /// EYES-2 bc76b5b1, the stale failure: connection 1's failed connect,
    /// settled only after connection 2 has started (still waiting for its
    /// answer), touches nothing — no stop, no close, no phase change —
    /// whether it names the old owner or the new one; connection 2 then
    /// completes normally.
    #[tokio::test]
    async fn a_stale_connect_failure_leaves_the_newer_connection_alone() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await.unwrap();
        server.answer_start.store(false, Ordering::Release);
        let second = {
            let reg = Arc::clone(&reg);
            tokio::spawn(async move { reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await })
        };
        until("connection 2 connecting", || server.requests("thread/realtime/start") == 2).await;
        let stops = server.requests("thread/realtime/stop");
        let slot = reg.slot("s-1").unwrap();
        let (client, closed) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().unwrap();
            assert_eq!(run.phase, RunPhase::Connecting);
            (Arc::clone(run.client.as_ref().unwrap()), Arc::clone(&run.closed))
        };
        for owner in ["attempt-a1", "attempt-b1"] {
            reg.settle_failed_connect(&slot, "s-1", a.run_id, owner, 1, true, &client, "t", &closed).await;
            reg.settle_failed_connect(&slot, "s-1", a.run_id, owner, 1, false, &client, "t", &closed).await;
        }
        assert_eq!(server.requests("thread/realtime/stop"), stops, "no stop for a connection that is gone");
        assert_eq!(*closed.borrow(), 1, "connection 2 is not marked closed");
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Connecting), "connection 2 still connecting");
        server.notify("thread/realtime/sdp", json!({"threadId": "t", "sdp": "v=0 late answer"}));
        let second = second.await.unwrap().unwrap();
        assert_eq!((second.conn, second.sdp.as_str()), (2, "v=0 late answer"));
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Live));
    }

    /// EYES-2 bc76b5b1, the unknown result: a start whose acknowledgement
    /// never arrives may have opened a call, so it is drained — and when its
    /// close is never observed, the meeting is retired rather than reused. A
    /// start the app-server refused opened nothing and can be retried.
    #[tokio::test]
    async fn a_start_without_an_answer_is_drained_and_a_refused_one_is_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (spawned, server) = fake_server();
        reg.claim_start("s-1", "attempt-a1").unwrap();
        let a = reg.start_with("s-1", "m1", "attempt-a1", sink.clone(), async move { Ok(spawned) }).await.unwrap();

        server.start_reply.store(1, Ordering::Release);
        assert!(reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0", facts()).await.is_err());
        assert_eq!(server.requests("thread/realtime/stop"), 0, "a refusal opened nothing to stop");
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Ready));
        server.start_reply.store(0, Ordering::Release);
        let retried = reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0 offer", facts()).await.unwrap();
        assert_eq!(retried.conn, 2, "the refused connection counted as closed");
        reg.end_run("s-1", Some(a.run_id), "attempt-a1").await.unwrap();

        let (spawned, server) = fake_server();
        reg.claim_start("s-2", "attempt-b1").unwrap();
        let b = reg.start_with("s-2", "m1", "attempt-b1", sink, async move { Ok(spawned) }).await.unwrap();
        server.start_reply.store(2, Ordering::Release);
        server.close_on_stop.store(false, Ordering::Release);
        assert!(reg.connect_run("s-2", b.run_id, "attempt-b1", "v=0", facts()).await.is_err());
        // The drain's stop, then the retirement's own clean stop.
        assert!(server.requests("thread/realtime/stop") >= 1, "a start without an answer is stopped");
        assert_eq!(reg.run_view("s-2").await.unwrap(), None, "an unobserved close retires the meeting");
        until("the process stopped", || server.stopped.load(Ordering::Acquire)).await;
    }

    /// EYES-2, the pending Resume: a Pause of the Resume's own request that
    /// lands before the Resume took the meeting over cancels the Resume — the
    /// meeting stays paused as it was; one that lands after pauses it again.
    #[tokio::test]
    async fn a_pause_cancels_or_follows_a_pending_resume_of_its_request() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, _server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();

        reg.claim_start("s-1", "attempt-b1").unwrap();
        assert!(!reg.pause_run("s-1", a.run_id, "attempt-b1").await.unwrap().paused, "not the owner yet");
        let late = reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await;
        assert!(late.unwrap_err().to_string().contains("cancelled or replaced"));
        let (_, phase, now) = reg.run_view("s-1").await.unwrap().unwrap();
        assert_eq!((phase, now), (RunPhase::Ready, epoch), "still paused as it was");

        reg.claim_start("s-1", "attempt-c1").unwrap();
        reg.resume_run("s-1", a.run_id, epoch, "attempt-c1").await.unwrap();
        let again = reg.pause_run("s-1", a.run_id, "attempt-c1").await.unwrap();
        assert!(again.paused);
        assert_eq!(again.epoch, Some(epoch + 2));
    }

    /// EYES-1 689f7195: the voice is told the researcher's real reach — the
    /// sources the run was started with, not a guess — on every connect.
    #[tokio::test]
    async fn the_voice_is_told_which_project_sources_its_researcher_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink).await;
        let rules = server.last_rules.lock().unwrap().clone().unwrap();
        assert!(rules.contains("project repository not attached; its git history not attached; project Context Library not attached; \
the project's GitHub issues and pull requests not attached; the public web not available."), "{rules}");
        assert!(rules.contains("You cannot edit files"), "{rules}");
        let slot = reg.slot("s-1").unwrap();
        slot.inner.lock().await.run.as_mut().unwrap().sources = tools::Reach { repo: true, cl: true, history: true, github: true, web: true };
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await.unwrap();
        reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        let rules = server.last_rules.lock().unwrap().clone().unwrap();
        assert!(rules.contains("project repository readable; its git history readable; project Context Library readable; \
the project's GitHub issues and pull requests readable; the public web readable."), "{rules}");
    }

    /// The voice's (or the user's) completed line on the current call,
    /// waited for until the pump has saved it, so rows land in a known order.
    async fn said(server: &FakeServer, seen: &Arc<std::sync::Mutex<Vec<MeetingEvent>>>, role: &str, text: &str) {
        server.notify("thread/realtime/transcript/done", json!({"threadId": "t", "role": role, "text": text}));
        until(text, || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(text))).await;
    }

    /// The (role, text) of every initial item of the latest realtime start.
    fn opening_items(server: &FakeServer) -> Vec<(String, String)> {
        let items = server.last_items.lock().unwrap().clone().unwrap_or_default();
        items.as_array().into_iter().flatten()
            .map(|i| (i["role"].as_str().unwrap_or_default().to_string(), i["text"].as_str().unwrap_or_default().to_string()))
            .collect()
    }

    /// Whether `text` was replayed as an assistant item followed by the stop
    /// note (`Some(true)`), without it (`Some(false)`), or not at all.
    fn replayed_noted(items: &[(String, String)], text: &str) -> Option<bool> {
        let at = items.iter().position(|(role, t)| role == "assistant" && t == text)?;
        Some(items.get(at + 1).is_some_and(|(role, t)| role == "developer" && t == prompts::HISTORY_STOPPED))
    }

    fn stop_rows(dir: &Path) -> Vec<store::TranscriptRow> {
        store::read_transcript(dir, "s-1", 100).unwrap().0.into_iter().filter(store::TranscriptRow::is_stop).collect()
    }

    /// Slice 1b D1: Stop is saved, then the voice is told with the fixed
    /// developer note; only the owner, for its current connection. A Stop
    /// that arrives after its call closed is still saved, and tells no one.
    #[tokio::test]
    async fn stop_is_saved_and_told_to_its_own_call() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, view) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-b1", view.conn, &sink).await.is_err(), "not the owner");
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn + 1, &sink).await.is_err(), "not its connection");
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-a1", 0, &sink).await.is_err(), "no connection");
        assert!(server.last_append.lock().unwrap().is_none());
        assert!(stop_rows(dir.path()).is_empty(), "a refused Stop saves nothing");
        reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await.unwrap();
        let sent = server.last_append.lock().unwrap().clone().unwrap();
        assert_eq!((sent["role"].as_str(), sent["text"].as_str()), (Some("developer"), Some(prompts::STOP_NOTE)));
        let stops = stop_rows(dir.path());
        assert_eq!(stops.len(), 1);
        assert_eq!((stops[0].role.as_str(), stops[0].conn, stops[0].text.as_str()), ("system", Some(view.conn), STOP_ROW));
        assert!(seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(STOP_ROW) && e.conn == Some(view.conn)));

        server.notify("thread/realtime/closed", json!({"threadId": "t", "reason": "remote"}));
        until("the remote close", || seen.lock().unwrap().iter().any(|e| e.kind == "closed")).await;
        reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await.unwrap();
        assert_eq!(server.requests("thread/realtime/appendText"), 1, "a closed call is not told");
        assert_eq!(stop_rows(dir.path()).len(), 2, "but the Stop is saved");
    }

    /// EYES-2 a8622c92: a Stop whose note the app-server has not yet taken
    /// holds back the Pause behind it, so the note is queued while ITS call
    /// is the thread's call; the resumed call never receives it, and the old
    /// request's late Stops reach nothing. EYES-2 5825c0f7: the resumed voice
    /// is told which reply the user stopped.
    #[tokio::test]
    async fn a_stop_note_reaches_its_own_call_and_never_the_resumed_one() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, view) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        said(&server, &seen, "user", "Tell me about DNS.").await;
        said(&server, &seen, "assistant", "DNS turns names into addresses, and").await;
        server.hold_append.store(true, Ordering::Release);
        let stop = {
            let (reg, sink) = (Arc::clone(&reg), sink.clone());
            tokio::spawn(async move { reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await })
        };
        until("the note", || server.requests("thread/realtime/appendText") == 1).await;
        let pause = {
            let reg = Arc::clone(&reg);
            tokio::spawn(async move { reg.pause_run("s-1", a.run_id, "attempt-a1").await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(server.requests("thread/realtime/stop"), 0, "the Pause waits for the Stop");
        assert!(!pause.is_finished());
        server.append_release.notify_one();
        stop.await.unwrap().unwrap();
        let paused = pause.await.unwrap().unwrap();
        assert!(paused.paused);
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, paused.epoch.unwrap(), "attempt-b1").await.unwrap();
        // The old request's Stops — its own number, or the new call's — are refused.
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await.is_err());
        let second = reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        assert_eq!(second.conn, 2);
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-a1", second.conn, &sink).await.is_err());
        assert!(reg.stop_talking("s-1", a.run_id, "attempt-b1", view.conn, &sink).await.is_err(), "the new owner, the old call");
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests, ["thread/realtime/start", "thread/realtime/appendText", "thread/realtime/stop", "thread/realtime/start"],
            "the note went to the first call, before it was stopped, and nothing after");
        assert_eq!(*server.note_calls.lock().unwrap(), [1], "the note reached call 1 only");
        assert_eq!(stop_rows(dir.path()).len(), 1, "stale Stops save nothing");
        let items = opening_items(&server);
        assert_eq!(replayed_noted(&items, "DNS turns names into addresses, and"), Some(true), "{items:?}");
    }

    /// EYES-2 a8622c92: a note the app-server never answers might still reach
    /// a later call on the thread, so the meeting is ended; the Stop itself
    /// was saved first (EYES-2 5825c0f7).
    #[tokio::test]
    async fn a_stop_note_without_an_answer_ends_the_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_seen, sink) = sink();
        let (a, server, view) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.append_reply.store(2, Ordering::Release);
        let err = reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await.unwrap_err();
        assert!(err.to_string().contains("the meeting was ended"), "{err:#}");
        assert_eq!(stop_rows(dir.path()).len(), 1);
        assert_eq!(reg.run_view("s-1").await.unwrap(), None);
        until("the process stop", || server.stopped.load(Ordering::Acquire)).await;
        reg.claim_start("s-1", "attempt-b1").unwrap();
        assert!(reg.resume_run("s-1", a.run_id, 0, "attempt-b1").await.is_err(), "nothing is left to resume");
        assert_eq!(server.requests("thread/realtime/start"), 1);
    }

    /// EYES-2 5825c0f7: a note the app-server refuses leaves the meeting
    /// running and the Stop saved; what the voice went on to say is replayed
    /// with the stop note after a Resume and after a restart, and the reply
    /// to the user's next line without it.
    #[tokio::test]
    async fn a_refused_stop_note_still_marks_the_reply_for_later_calls() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, view) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        said(&server, &seen, "user", "Explain caching.").await;
        server.append_reply.store(1, Ordering::Release);
        let err = reg.stop_talking("s-1", a.run_id, "attempt-a1", view.conn, &sink).await.unwrap_err();
        assert!(format!("{err:#}").contains("could not be told"), "{err:#}");
        assert_eq!(reg.run_view("s-1").await.unwrap().map(|v| v.1), Some(RunPhase::Live), "a refusal ends nothing");
        said(&server, &seen, "assistant", "Caching keeps answers nearby, so").await;
        said(&server, &seen, "user", "Wait, nearby where?").await;
        said(&server, &seen, "assistant", "In memory, close to you.").await;
        let paused = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, paused.epoch.unwrap(), "attempt-b1").await.unwrap();
        reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        let resumed = opening_items(&server);
        assert_eq!(replayed_noted(&resumed, "Caching keeps answers nearby, so"), Some(true), "{resumed:?}");
        assert_eq!(replayed_noted(&resumed, "In memory, close to you."), Some(false), "{resumed:?}");
        reg.end_run("s-1", Some(a.run_id), "attempt-b1").await.unwrap();

        // A restart: a new registry over the same files.
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (_, restarted, _) = live(&reg, "s-1", "attempt-c1", sink).await;
        let items = opening_items(&restarted);
        assert_eq!(replayed_noted(&items, "Caching keeps answers nearby, so"), Some(true), "{items:?}");
        assert_eq!(replayed_noted(&items, "In memory, close to you."), Some(false), "{items:?}");
    }

    /// The params of every request of `method`, in arrival order.
    fn calls_of(server: &FakeServer, method: &str) -> Vec<Value> {
        server.calls.lock().unwrap().iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
    }

    /// Slice 1b E1 (EYES-2 7dcc0029): a typed question is a research turn on
    /// the thread — never a note to the voice — and a turn already running
    /// is steered with it; a steer the app-server refuses (the turn just
    /// ended) falls back to a new turn. The pump shows the turn while it runs.
    #[tokio::test]
    async fn a_typed_question_starts_a_research_turn_or_steers_the_running_one() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, view) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        reg.send_text("s-1", a.run_id, "attempt-a1", "What are the day tasks?", &sink).await.unwrap();
        assert_eq!(server.requests("thread/realtime/appendText"), 0, "typed text never goes to the voice");
        let starts = calls_of(&server, "turn/start");
        assert_eq!(starts.len(), 1);
        assert_eq!((starts[0]["threadId"].as_str(), starts[0]["input"][0]["text"].as_str()), (Some("t"), Some("What are the day tasks?")));

        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-1"}}));
        until("research shown", || seen.lock().unwrap().iter().any(|e| e.kind == "researching" && e.text.as_deref() == Some("started"))).await;
        reg.send_text("s-1", a.run_id, "attempt-a1", "and the second one?", &sink).await.unwrap();
        let steers = calls_of(&server, "turn/steer");
        assert_eq!(steers.len(), 1);
        assert_eq!((steers[0]["expectedTurnId"].as_str(), steers[0]["input"][0]["text"].as_str()), (Some("turn-1"), Some("and the second one?")));
        assert_eq!(calls_of(&server, "turn/start").len(), 1, "a running turn is steered, not restarted");

        server.steer_reply.store(1, Ordering::Release);
        reg.send_text("s-1", a.run_id, "attempt-a1", "third", &sink).await.unwrap();
        assert_eq!(calls_of(&server, "turn/start").len(), 2, "a refused steer starts a new turn");

        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-1"}}));
        until("research ended", || seen.lock().unwrap().iter().any(|e| e.kind == "researching" && e.text.as_deref() == Some("finished"))).await;
        reg.send_text("s-1", a.run_id, "attempt-a1", "fourth", &sink).await.unwrap();
        assert_eq!((calls_of(&server, "turn/steer").len(), calls_of(&server, "turn/start").len()), (2, 3), "no turn runs: a new one");
        let typed: Vec<String> = store::read_transcript(dir.path(), "s-1", 20).unwrap().0.into_iter()
            .filter(|r| r.source == "typed").map(|r| r.text).collect();
        assert_eq!(typed, ["What are the day tasks?", "and the second one?", "third", "fourth"]);
        assert!(seen.lock().unwrap().iter().all(|e| e.kind != "researching" || e.conn.is_none()), "research belongs to the meeting");
        drop(view);
    }

    /// Slice 1b E2 (EYES-2 7dcc0029): a research turn still running at its
    /// bound is stopped — the transcript says so, the live voice is told
    /// BEFORE the interrupt, so the turn's completion cannot read to it as an
    /// empty answer — and a turn that finished in time is left alone. With
    /// no live call, there is no voice to tell.
    #[tokio::test]
    async fn a_research_turn_past_its_bound_is_stopped_after_the_voice_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_research_bound(Duration::from_millis(300)));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.complete_on_interrupt.store(true, Ordering::Release);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-quick"}}));
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-quick"}}));
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-slow"}}));
        until("the interrupt", || server.requests("turn/interrupt") == 1).await;
        let order: Vec<String> = server.calls.lock().unwrap().iter().map(|(m, _)| m.clone())
            .filter(|m| m == "thread/realtime/appendText" || m == "turn/interrupt").collect();
        assert_eq!(order, ["thread/realtime/appendText", "turn/interrupt"], "the voice is told first");
        let note = calls_of(&server, "thread/realtime/appendText").remove(0);
        assert_eq!((note["role"].as_str(), note["text"].as_str()), (Some("developer"), Some(prompts::RESEARCH_STOPPED_NOTE)));
        assert_eq!(calls_of(&server, "turn/interrupt")[0]["turnId"], "turn-slow");
        until("the stopped row", || seen.lock().unwrap().iter().any(|e| e.kind == "error" && e.text.as_deref() == Some(RESEARCH_STOPPED_ROW))).await;
        let rows = store::read_transcript(dir.path(), "s-1", 20).unwrap().0;
        assert!(rows.iter().any(|r| (r.role.as_str(), r.source.as_str(), r.text.as_str()) == ("system", "host", RESEARCH_STOPPED_ROW)), "{rows:?}");
        assert!(reg.run_view("s-1").await.unwrap().is_some(), "a turn seen to end leaves the meeting running");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(server.requests("turn/interrupt"), 1, "the quick turn was never interrupted");

        // Paused: no call to tell, the turn is still stopped.
        let paused = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap();
        assert!(paused.paused);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-paused"}}));
        until("the second interrupt", || server.requests("turn/interrupt") == 2).await;
        assert_eq!(server.requests("thread/realtime/appendText"), 1, "no live call, no note");
        assert_eq!(calls_of(&server, "turn/interrupt")[1]["turnId"], "turn-paused");
    }

    async fn row_texts(dir: &Path) -> Vec<String> {
        store::read_transcript(dir, "s-1", 50).unwrap().0.into_iter().map(|r| r.text).collect()
    }

    /// EYES-2 67b4d900: an interrupt that is refused, never answered, or
    /// acknowledged without the turn ending does not count as stopped — the
    /// meeting is ended (the turn ends with the process), the transcript
    /// says so, and never "was ended" for a turn not seen to end.
    #[tokio::test]
    async fn a_lookup_not_seen_to_end_ends_the_meeting() {
        for (case, mode) in [("refused", 1u8), ("never answered", 2), ("acknowledged only", 0)] {
            let dir = tempfile::tempdir().unwrap();
            let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf())
                .with_research_bound(Duration::from_millis(200)).with_research_stop_wait(Duration::from_millis(300)));
            let (_seen, sink) = sink();
            let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
            server.interrupt_reply.store(mode, Ordering::Release);
            server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-stuck"}}));
            until(case, || server.stopped.load(Ordering::Acquire)).await;
            assert_eq!(reg.run_view("s-1").await.unwrap(), None, "{case}: the meeting was ended");
            let rows = row_texts(dir.path()).await;
            assert!(rows.iter().any(|t| t == RESEARCH_UNSTOPPED_ROW), "{case}: {rows:?}");
            assert!(!rows.iter().any(|t| t == RESEARCH_STOPPED_ROW), "{case}: never 'ended' unseen");
            assert_eq!(server.requests("turn/interrupt"), 1, "{case}");
        }
    }

    /// EYES-2 67b4d900: output the stopped turn produces after its deadline
    /// is not used, and a lookup that ended — and a new one that began —
    /// while the voice was being told is neither interrupted nor labelled:
    /// the new turn keeps running.
    #[tokio::test]
    async fn a_stopped_lookups_late_output_is_not_used_and_a_new_lookup_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_research_bound(Duration::from_millis(200)));
        let (seen, sink) = sink();
        let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.hold_append.store(true, Ordering::Release);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-old"}}));
        until("the held note", || server.requests("thread/realtime/appendText") == 1).await;
        // While the note is held: the old turn's late answer, its own end,
        // and a new lookup.
        server.notify("item/completed", json!({"threadId": "t", "turnId": "turn-old",
            "item": {"type": "agentMessage", "phase": "final_answer", "text": "late answer"}}));
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-old"}}));
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-new"}}));
        until("the new lookup", || seen.lock().unwrap().iter().filter(|e| e.kind == "researching" && e.text.as_deref() == Some("started")).count() == 2).await;
        server.append_release.notify_one();
        until("the stopped row", || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(RESEARCH_STOPPED_ROW))).await;
        assert_eq!(server.requests("turn/interrupt"), 0, "the old turn had ended; the new one is not touched");
        let rows = row_texts(dir.path()).await;
        assert!(!rows.iter().any(|t| t == "late answer"), "{rows:?}");
        let slot = reg.slot("s-1").unwrap();
        let research = Arc::clone(&slot.inner.lock().await.run.as_ref().unwrap().research);
        assert!(research_is(&research, "turn-new"), "the new lookup runs on");
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-new"}}));
    }

    /// EYES-2 67b4d900: a typed question waits at the lifecycle gate while a
    /// deadline is ending a lookup, so it cannot start a turn the stop's note
    /// or interrupt would then be taken to be about.
    #[tokio::test]
    async fn a_typed_question_waits_while_a_lookup_is_being_ended() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_research_bound(Duration::from_millis(200)));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.hold_append.store(true, Ordering::Release);
        server.complete_on_interrupt.store(true, Ordering::Release);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-old"}}));
        until("the held note", || server.requests("thread/realtime/appendText") == 1).await;
        let typed = {
            let (reg, sink) = (Arc::clone(&reg), sink.clone());
            tokio::spawn(async move { reg.send_text("s-1", a.run_id, "attempt-a1", "next question", &sink).await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!typed.is_finished());
        assert_eq!((server.requests("turn/start"), server.requests("turn/steer")), (0, 0), "nothing starts while a lookup is being ended");
        server.append_release.notify_one();
        typed.await.unwrap().unwrap();
        until("the stopped row", || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(RESEARCH_STOPPED_ROW))).await;
        let order: Vec<String> = server.calls.lock().unwrap().iter().map(|(m, _)| m.clone())
            .filter(|m| m.starts_with("turn/")).collect();
        assert_eq!(order, ["turn/interrupt", "turn/start"], "the old turn is ended before the new one starts");
    }

    /// EYES-2 a8660fea: the app-server's refusal of the note carries provider
    /// text; the log gets a fixed sentence and never that text.
    #[tokio::test]
    async fn a_refused_lookup_note_logs_no_provider_text() {
        let (captured, _guard) = crate::meeting::diag::tests::capture();
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_research_bound(Duration::from_millis(200)));
        let (seen, sink) = sink();
        let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.append_reply.store(1, Ordering::Release);
        server.complete_on_interrupt.store(true, Ordering::Release);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-1"}}));
        until("the stopped row", || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(RESEARCH_STOPPED_ROW))).await;
        let text = captured.text();
        assert!(text.contains("the app-server refused the note that a lookup was ended"), "{text}");
        assert!(!text.contains(crate::meeting::diag::tests::SECRET) && !text.contains(crate::meeting::diag::tests::PRIVATE), "{text}");
    }

    #[test]
    fn a_hand_offs_question_is_read_from_its_delegation() {
        let item = json!({"type": "userMessage", "content": [{"type": "text",
            "text": "<realtime_delegation>\n  <input>Rate slide 18 &amp; say why &lt;briefly&gt;</input>\n  <transcript_delta>user: x</transcript_delta>\n</realtime_delegation>"}]});
        assert_eq!(delegation_question(&item).as_deref(), Some("Rate slide 18 & say why <briefly>"));
        assert_eq!(delegation_question(&json!({"type": "userMessage", "content": [{"type": "text", "text": "a typed question"}]})), None);
        // A token straddling the 600-character cut is redacted, not cut.
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let long = format!("<realtime_delegation><input>{}{token} rest</input></realtime_delegation>", "x".repeat(590));
        let q = delegation_question(&json!({"content": [{"type": "text", "text": long}]})).unwrap();
        assert!(!q.contains("ghp_a1B2"), "{q}");
    }

    /// Build 1: a hand-off's question is saved with its turn; with Deep on,
    /// the host's note is steered into that turn and a typed question carries
    /// it; the typed row names its turn; a Cancel tells the voice first and
    /// ends the lookup only when its end is seen.
    #[tokio::test]
    async fn questions_carry_their_turn_deep_adds_the_note_and_cancel_ends_a_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        reg.set_depth("s-1", a.run_id, "attempt-a1", true).await.unwrap();
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "h1"}}));
        server.notify("item/started", json!({"threadId": "t", "turnId": "h1", "item": {"type": "userMessage",
            "content": [{"type": "text", "text": "<realtime_delegation>\n  <input>Rate slide 18</input>\n</realtime_delegation>"}]}}));
        until("the ask row", || seen.lock().unwrap().iter().any(|e| e.row.as_ref().is_some_and(|r| r.role == "ask"))).await;
        until("the deep steer", || server.requests("turn/steer") == 1).await;
        assert_eq!(calls_of(&server, "turn/steer")[0]["input"][0]["text"], prompts::DEEP_NOTE);
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        let ask = rows.iter().find(|r| r.role == "ask").unwrap();
        assert_eq!((ask.text.as_str(), ask.turn.as_deref(), ask.source.as_str()), ("Rate slide 18", Some("h1"), "voice"));
        // A Cancel: note first, then the interrupt; the end, once seen, is the row.
        server.complete_on_interrupt.store(true, Ordering::Release);
        assert!(!reg.cancel_research("s-1", a.run_id, "attempt-a1", "another-turn", &sink).await.unwrap(), "only the clicked lookup");
        assert_eq!(server.requests("turn/interrupt"), 0);
        assert!(reg.cancel_research("s-1", a.run_id, "attempt-a1", "h1", &sink).await.unwrap());
        assert!(calls_of(&server, "thread/realtime/appendText").iter().any(|n| n["text"] == prompts::RESEARCH_CANCELLED_NOTE));
        assert_eq!(server.requests("turn/interrupt"), 1);
        until("the cancelled row", || seen.lock().unwrap().iter().any(|e| e.text.as_deref() == Some(RESEARCH_CANCELLED_ROW))).await;
        assert!(!reg.cancel_research("s-1", a.run_id, "attempt-a1", "h1", &sink).await.unwrap(), "nothing left to cancel");
        // A typed question with Deep on: the note before it, the row is the user's words with its turn.
        reg.send_text("s-1", a.run_id, "attempt-a1", "Why 18?", &sink).await.unwrap();
        let start = calls_of(&server, "turn/start").last().cloned().unwrap();
        assert_eq!(start["input"][0]["text"], format!("{}\n\nWhy 18?", prompts::DEEP_NOTE));
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        let typed = rows.iter().find(|r| r.source == "typed").unwrap();
        assert_eq!((typed.text.as_str(), typed.turn.as_deref()), ("Why 18?", Some("turn-typed")));
        assert!(reg.set_depth("s-1", a.run_id, "another", false).await.is_err(), "only the owner sets the depth");
    }

    /// Build 1 (EYES-2 069d6837, EYES-1): a long hand-off is redacted whole,
    /// then shortened with a marker, never inside a `[redacted: …]`.
    #[test]
    fn a_long_question_is_redacted_whole_then_clipped_with_a_marker() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let straddling = clip_question(&crate::policy::secret_scan::redact(&format!("{}{token} rest", "x".repeat(590))));
        assert_eq!(straddling, format!("{} …", "x".repeat(590)), "the cut fell in the marker: it goes before it");
        let before = clip_question(&crate::policy::secret_scan::redact(&format!("{}{token} {}", "x".repeat(10), "y".repeat(700))));
        assert!(before.starts_with(&format!("{}[redacted: ", "x".repeat(10))) && before.ends_with(" …"), "{before}");
        assert_eq!(before.matches('[').count(), before.matches(']').count(), "{before}");
        assert_eq!(clip_question("Rate slide 18"), "Rate slide 18");
        let exact = "z".repeat(QUESTION_MAX_CHARS);
        assert_eq!(clip_question(&exact), exact, "a question of exactly the limit is kept whole");
        // A long JWT whose signature lies past the cut is redacted whole first.
        let b = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        let jwt = format!("eyJ{b}.eyJ{b}.{b}");
        let q = clip_question(&crate::policy::secret_scan::redact(&format!("{}{jwt} tail", "w ".repeat(280))));
        assert!(!q.contains("eyJ") && !q.contains("AbCdEf"), "{q}");
    }

    /// Build 1 (EYES-2 157a661b): Cancel names its lookup. A click on lookup
    /// A that arrives after A ended and B started is refused with no note to
    /// the voice and no interrupt, and B keeps running; a non-owner's Cancel
    /// is refused too.
    #[tokio::test]
    async fn a_cancel_of_an_ended_lookup_never_touches_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-a"}}));
        until("lookup A", || seen.lock().unwrap().iter().any(|e| e.kind == "researching" && e.turn.as_deref() == Some("turn-a"))).await;
        // The user clicks A's Cancel; before it is processed, A ends and B starts.
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-a", "status": "completed"}}));
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-b"}}));
        until("lookup B", || seen.lock().unwrap().iter().any(|e| e.kind == "researching" && e.turn.as_deref() == Some("turn-b")
            && e.text.as_deref() == Some("started"))).await;
        assert!(!reg.cancel_research("s-1", a.run_id, "attempt-a1", "turn-a", &sink).await.unwrap(), "A was no longer running");
        assert!(reg.cancel_research("s-1", a.run_id, "attempt-other", "turn-b", &sink).await.is_err(), "only the owner cancels");
        assert_eq!(server.requests("turn/interrupt"), 0);
        assert!(calls_of(&server, "thread/realtime/appendText").iter().all(|n| n["text"] != prompts::RESEARCH_CANCELLED_NOTE));
        let slot = reg.slot("s-1").unwrap();
        let research = Arc::clone(&slot.inner.lock().await.run.as_ref().unwrap().research);
        assert!(research_is(&research, "turn-b"), "B still runs");
    }

    /// Build 1 (EYES-2 9a32b716): Deep survives a pause, and the Resume
    /// answer says so — with the lookup still running and its age — so the
    /// reopened dialog shows the backend's state; a new meeting starts Quick.
    #[tokio::test]
    async fn a_resume_reports_the_depth_and_the_running_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        assert!(!a.deep && a.lookup.is_none());
        reg.set_depth("s-1", a.run_id, "attempt-a1", true).await.unwrap();
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-r"}}));
        until("the lookup", || seen.lock().unwrap().iter().any(|e| e.kind == "researching" && e.turn.as_deref() == Some("turn-r"))).await;
        let epoch = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap().epoch.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        let resumed = reg.resume_run("s-1", a.run_id, epoch, "attempt-b1").await.unwrap();
        assert!(resumed.deep, "Deep is kept and reported");
        assert_eq!(resumed.lookup.as_ref().map(|l| l.turn.as_str()), Some("turn-r"));
        reg.set_depth("s-1", a.run_id, "attempt-b1", false).await.unwrap();
        let slot = reg.slot("s-1").unwrap();
        let research = Arc::clone(&slot.inner.lock().await.run.as_ref().unwrap().research);
        assert!(!research_of(&research).deep, "the new owner's Quick reaches the backend");
    }

    /// Build 1: a lookup that ends without a saved answer leaves an
    /// `unanswered` row naming its turn; one with an answer leaves none.
    #[tokio::test]
    async fn a_lookup_without_an_answer_leaves_an_unanswered_row() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-ok"}}));
        server.notify("item/completed", json!({"threadId": "t", "turnId": "turn-ok",
            "item": {"type": "agentMessage", "phase": "final_answer", "text": "Slide 18 scales the columns."}}));
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-ok", "status": "completed"}}));
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-none"}}));
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "turn-none", "status": "failed"}}));
        until("the unanswered row", || seen.lock().unwrap().iter().any(|e| e.row.as_ref().is_some_and(|r| r.role == "unanswered"))).await;
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        let open: Vec<_> = rows.iter().filter(|r| r.role == "unanswered").map(|r| r.turn.as_deref()).collect();
        assert_eq!(open, vec![Some("turn-none")]);
        assert_eq!(rows.iter().find(|r| r.role == "unanswered").unwrap().text, UNANSWERED_ROW);
    }

    /// Build 1 (EYES-2 069d6837): the saved and emitted ask row of a long
    /// hand-off with a key across the cut shows no part of the key.
    #[tokio::test]
    async fn a_long_hand_off_is_saved_and_shown_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let b = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        let jwt = format!("eyJ{b}.eyJ{b}.{b}");
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "turn-long"}}));
        for secret in [&token, &jwt] {
            let text = format!("<realtime_delegation>\n  <input>{}{secret} rest</input>\n</realtime_delegation>", "q".repeat(580));
            server.notify("item/started", json!({"threadId": "t", "turnId": "turn-long", "item": {"type": "userMessage",
                "content": [{"type": "text", "text": text}]}}));
        }
        until("both ask rows", || seen.lock().unwrap().iter().filter(|e| e.row.as_ref().is_some_and(|r| r.role == "ask")).count() == 2).await;
        let shown: Vec<_> = seen.lock().unwrap().iter().filter_map(|e| e.row.clone()).filter(|r| r.role == "ask").collect();
        let saved: Vec<_> = store::read_transcript(dir.path(), "s-1", 50).unwrap().0.into_iter().filter(|r| r.role == "ask").collect();
        assert_eq!(saved.len(), 2);
        for row in shown.iter().chain(&saved) {
            for fragment in ["ghp_", "a1B2c3", "eyJ", "AbCdEf"] {
                assert!(!row.text.contains(fragment), "{fragment} in {}", row.text);
            }
            assert!(row.text.ends_with(" …"), "{}", row.text);
        }
    }

    /// A started (not yet connected) meeting on the scripted app-server.
    async fn started(reg: &Arc<MeetingRegistry>, attempt: &str, sink: EventSink) -> (StartedView, FakeServer) {
        let (spawned, server) = fake_server();
        reg.claim_start("s-1", attempt).unwrap();
        let started = reg.start_with("s-1", "m1", attempt, sink, async move { Ok(spawned) }).await.unwrap();
        (started, server)
    }

    /// Slice 1b F1 (the user, 00:45Z: "It should be oriented on meeting
    /// start"): a new meeting's first turn is the fixed orientation prompt;
    /// its sources show as checks, its answer becomes the briefing — not a
    /// research row — and its own bound is not the lookup bound. Every voice
    /// connection, the first and a resumed one, is given the briefing as one
    /// prefixed reference item; a second orient, and a Resume, start nothing.
    #[tokio::test]
    async fn a_new_meeting_orients_once_and_every_connection_gets_its_briefing() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf())
            .with_research_bound(Duration::from_millis(150)).with_orient_bound(Duration::from_secs(10)));
        let (seen, sink) = sink();
        let (a, server) = started(&reg, "attempt-a1", sink.clone()).await;
        let orient = {
            let (reg, sink) = (Arc::clone(&reg), sink.clone());
            tokio::spawn(async move { reg.orient_run("s-1", a.run_id, "attempt-a1", &sink).await })
        };
        until("the orientation turn", || server.requests("turn/start") == 1).await;
        assert_eq!(calls_of(&server, "turn/start")[0]["input"][0]["text"], prompts::ORIENT_PROMPT);
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "orient-1"}}));
        until("orienting shown", || seen.lock().unwrap().iter().any(|e| e.kind == "orienting" && e.text.as_deref() == Some("started"))).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(server.requests("turn/interrupt"), 0, "the lookup bound does not cut an orientation");
        server.notify("item/started", json!({"threadId": "t", "turnId": "orient-1",
            "item": {"type": "dynamicToolCall", "tool": "cl_read", "arguments": {"path": "map.md"}}}));
        for tool in ["session_overview", "cl_read"] {
            server.notify("item/completed", json!({"threadId": "t", "turnId": "orient-1",
                "item": {"type": "dynamicToolCall", "tool": tool, "status": "completed", "success": true}}));
        }
        server.notify("item/completed", json!({"threadId": "t", "turnId": "orient-1",
            "item": {"type": "agentMessage", "phase": "final_answer", "text": "The project is demo; today it fixes the guard scan."}}));
        server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "orient-1", "status": "completed"}}));
        let view = orient.await.unwrap().unwrap();
        assert_eq!((view.status, view.checks, view.gaps.len()), (Orientation::Complete, 1, 0), "{:?}", view.gaps);
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        let briefing: Vec<_> = rows.iter().filter(|r| r.role == "briefing").collect();
        assert_eq!(briefing.len(), 1);
        assert_eq!((briefing[0].source.as_str(), briefing[0].text.as_str()), ("orientation", "The project is demo; today it fixes the guard scan."));
        assert!(rows.iter().all(|r| r.role != "research"), "the briefing is not a research row");
        assert!(rows.iter().any(|r| r.role == "check" && r.text.contains("cl_read")), "the sources it read show");
        // Slice 1b I: its checks and its briefing name their turn, and the
        // briefing how long the turn ran; the event carries the saved row.
        assert!(rows.iter().filter(|r| r.role == "check" || r.role == "briefing").all(|r| r.turn.as_deref() == Some("orient-1")), "{rows:?}");
        assert!(rows.iter().filter(|r| r.role == "check").all(|r| r.source == "orientation"), "{rows:?}");
        assert!(seen.lock().unwrap().iter().any(|e| e.kind == "orienting" && e.turn.as_deref() == Some("orient-1")));
        assert!(briefing[0].ms.is_some_and(|ms| ms >= 400), "{:?}", briefing[0].ms);
        let shown = seen.lock().unwrap().iter().find(|e| e.role.as_deref() == Some("briefing")).and_then(|e| e.row.clone()).unwrap();
        assert_eq!(&shown, briefing[0]);

        reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0 offer", facts()).await.unwrap();
        let items = opening_items(&server);
        assert_eq!(items[1], ("developer".to_string(), prompts::BRIEFING_OPENING.to_string()), "{items:?}");
        assert_eq!(items[2], ("user".to_string(), "[BACKEND BRIEFING] The project is demo; today it fixes the guard scan.".to_string()));
        assert!(items.iter().filter(|(role, _)| role == "developer").all(|(_, t)| !t.contains("guard scan")), "never developer text");
        assert_eq!(reg.orient_run("s-1", a.run_id, "attempt-a1", &sink).await.unwrap().status, Orientation::Complete);
        assert_eq!(server.requests("turn/start"), 1, "oriented once");

        let paused = reg.pause_run("s-1", a.run_id, "attempt-a1").await.unwrap();
        reg.claim_start("s-1", "attempt-b1").unwrap();
        reg.resume_run("s-1", a.run_id, paused.epoch.unwrap(), "attempt-b1").await.unwrap();
        assert_eq!(reg.orient_run("s-1", a.run_id, "attempt-b1", &sink).await.unwrap().status, Orientation::Complete);
        assert_eq!(server.requests("turn/start"), 1, "a Resume does not re-orient");
        reg.connect_run("s-1", a.run_id, "attempt-b1", "v=0 offer", facts()).await.unwrap();
        let resumed = opening_items(&server);
        assert!(resumed.iter().any(|(role, t)| role == "user" && t.starts_with(prompts::BRIEFING_PREFIX)), "{resumed:?}");
    }

    /// EYES-2 ef4d088a: "complete" means the turn COMPLETED, wrote a
    /// briefing, and successfully read the session and every attached source.
    /// A briefing alone — with no reads, only refused reads, a failed turn,
    /// or a missing attached source — is partial, with its gaps named.
    #[tokio::test]
    async fn an_orientation_is_complete_only_with_successful_reads_of_every_source() {
        async fn orient_with(reads: &[(&str, bool)], status: &str, (repo, cl): (bool, bool)) -> OrientView {
            let sources = tools::Reach { repo, cl, ..Default::default() };
            let dir = tempfile::tempdir().unwrap();
            let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
            let (_seen, sink) = sink();
            let (a, server) = started(&reg, "attempt-a1", sink.clone()).await;
            if let Some(run) = reg.slot("s-1").unwrap().inner.lock().await.run.as_mut() {
                run.sources = sources;
            }
            let orient = {
                let (reg, sink) = (Arc::clone(&reg), sink.clone());
                tokio::spawn(async move { reg.orient_run("s-1", a.run_id, "attempt-a1", &sink).await })
            };
            until("the orientation turn", || server.requests("turn/start") == 1).await;
            server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "o"}}));
            for (tool, ok) in reads {
                server.notify("item/completed", json!({"threadId": "t", "turnId": "o",
                    "item": {"type": "dynamicToolCall", "tool": tool, "status": if *ok { "completed" } else { "failed" }, "success": ok}}));
            }
            server.notify("item/completed", json!({"threadId": "t", "turnId": "o",
                "item": {"type": "agentMessage", "phase": "final_answer", "text": "A briefing."}}));
            server.notify("turn/completed", json!({"threadId": "t", "turn": {"id": "o", "status": status}}));
            orient.await.unwrap().unwrap()
        }
        let full = orient_with(&[("session_messages", true), ("cl_search", true), ("repo_read", true)], "completed", (true, true)).await;
        assert_eq!((full.status, full.gaps.clone()), (Orientation::Complete, Vec::<String>::new()));
        let none = orient_with(&[], "completed", (false, false)).await;
        assert_eq!(none.status, Orientation::Partial);
        assert!(none.gaps.iter().any(|g| g == "nothing of this session was read"), "{:?}", none.gaps);
        let refused = orient_with(&[("session_overview", false), ("cl_read", false)], "completed", (false, true)).await;
        assert_eq!(refused.status, Orientation::Partial);
        assert!(refused.gaps.iter().any(|g| g == "no Context Library file was read"), "{:?}", refused.gaps);
        let failed = orient_with(&[("session_overview", true)], "failed", (false, false)).await;
        assert_eq!(failed.status, Orientation::Partial);
        assert!(failed.gaps.iter().any(|g| g == "the preparation did not finish"), "{:?}", failed.gaps);
        let no_code = orient_with(&[("session_overview", true), ("cl_read", true)], "completed", (true, true)).await;
        assert_eq!((no_code.status, no_code.gaps.clone()), (Orientation::Partial, vec!["no code was read".to_string()]));
    }

    /// Slice 1b G: a drafted meeting-notes tells the dialog to show the draft.
    #[tokio::test]
    async fn a_drafted_set_of_notes_is_announced_to_the_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (seen, sink) = sink();
        let (_a, server, _) = live(&reg, "s-1", "attempt-a1", sink.clone()).await;
        server.notify("item/completed", json!({"threadId": "t", "turnId": "x",
            "item": {"type": "dynamicToolCall", "tool": "draft_meeting_notes", "status": "failed", "success": false}}));
        server.notify("item/completed", json!({"threadId": "t", "turnId": "x",
            "item": {"type": "dynamicToolCall", "tool": "draft_meeting_notes", "status": "completed", "success": true}}));
        until("the draft event", || seen.lock().unwrap().iter().any(|e| e.kind == "notes_draft")).await;
        assert_eq!(seen.lock().unwrap().iter().filter(|e| e.kind == "notes_draft").count(), 1, "a failed draft announces nothing");
    }

    /// Slice 1b F1: an orientation past its own bound is ended like any
    /// lookup — only by its observed end — and the meeting goes on, partly
    /// oriented, with a row that says so and no briefing; one that cannot
    /// start is partial at once; an End while it runs ends the wait.
    #[tokio::test]
    async fn an_orientation_that_overruns_fails_or_is_ended_is_reported_partial() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()).with_orient_bound(Duration::from_millis(300)));
        let (_seen, sink) = sink();
        let (a, server) = started(&reg, "attempt-a1", sink.clone()).await;
        server.complete_on_interrupt.store(true, Ordering::Release);
        let orient = {
            let (reg, sink) = (Arc::clone(&reg), sink.clone());
            tokio::spawn(async move { reg.orient_run("s-1", a.run_id, "attempt-a1", &sink).await })
        };
        until("the orientation turn", || server.requests("turn/start") == 1).await;
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "orient-1"}}));
        let view = tokio::time::timeout(Duration::from_secs(5), orient).await.expect("bounded").unwrap().unwrap();
        assert_eq!(view.status, Orientation::Partial);
        assert_eq!(server.requests("turn/interrupt"), 1);
        // The row follows the observed end, which the view may beat to it.
        let path = dir.path().to_path_buf();
        until("the stopped orientation's row", || {
            store::read_transcript(&path, "s-1", 50).unwrap().0.iter().any(|r| r.text == ORIENT_STOPPED_ROW)
        }).await;
        reg.connect_run("s-1", a.run_id, "attempt-a1", "v=0 offer", facts()).await.unwrap();
        assert!(opening_items(&server).iter().all(|(_, t)| t != prompts::BRIEFING_OPENING), "no briefing to give");

        // One that cannot start.
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (b, server) = started(&reg, "attempt-b1", sink.clone()).await;
        server.turn_start_reply.store(1, Ordering::Release);
        assert_eq!(reg.orient_run("s-1", b.run_id, "attempt-b1", &sink).await.unwrap().status, Orientation::Partial);
        assert!(row_texts(dir.path()).await.iter().any(|t| t == ORIENT_FAILED_ROW));

        // An End while it runs.
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let (c, server) = started(&reg, "attempt-c1", sink.clone()).await;
        let orient = {
            let (reg, sink) = (Arc::clone(&reg), sink.clone());
            tokio::spawn(async move { reg.orient_run("s-1", c.run_id, "attempt-c1", &sink).await })
        };
        until("the orientation turn", || server.requests("turn/start") == 1).await;
        server.notify("turn/started", json!({"threadId": "t", "turn": {"id": "orient-1"}}));
        reg.end_run("s-1", Some(c.run_id), "attempt-c1").await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), orient).await.expect("the wait ends").unwrap();
        assert!(ended.is_err() || ended.unwrap().status == Orientation::Partial);
        assert!(server.stopped.load(Ordering::Acquire));
    }

    #[test]
    fn the_command_keeps_realtime_and_removes_everything_that_executes() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = command("codex", Path::new("/homes/codex"), dir.path(), Some(Path::new("/tmp/cat.json"))).unwrap();
        let std = cmd.as_std();
        let args: Vec<String> = std.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let joined = args.join(" ");
        for off in ["shell_tool", "hooks", "apps", "plugins", "memories", "multi_agent", "computer_use", "browser_use", "in_app_voice", "view_image", "image_generation"] {
            assert!(joined.contains(&format!("--disable {off}")), "{off} must be disabled: {joined}");
        }
        assert!(!joined.contains("--disable realtime_conversation"), "the meeting IS realtime");
        for cfg in ["approval_policy=\"never\"", "sandbox_mode=\"read-only\"", "experimental_realtime_ws_backend_prompt=\"\"", "project_doc_max_bytes=0"] {
            assert!(args.iter().any(|a| a == cfg), "{cfg}: {joined}");
        }
        let env: std::collections::HashMap<String, String> = std.get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))).collect();
        assert_eq!(env.get("CODEX_HOME").map(String::as_str), Some("/homes/codex"));
        assert_eq!(env.get("HOME").map(String::as_str), Some(dir.path().to_str().unwrap()), "the real home is hidden");
    }

    /// EYES-2 1012df80 and the probe's §8 lesson, pinned on the request.
    #[test]
    fn the_realtime_start_sends_no_startup_context_and_carries_the_rules_as_a_developer_item() {
        let p = realtime_start_params("t-1", &facts(), "v=0", &[], &prompts::history(&[], 0)).unwrap();
        assert_eq!(p["includeStartupContext"], false);
        assert_eq!(p["version"], "v3");
        assert_eq!(p["model"], VOICE_MODEL);
        assert_eq!(p["transport"], json!({"type": "webrtc", "sdp": "v=0"}));
        let items = p["initialItems"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["role"], "developer");
        assert!(items[0]["text"].as_str().unwrap().starts_with(prompts::MEETING_RULES));
        assert_eq!(p["prompt"], prompts::MEETING_RULES);
    }
}
