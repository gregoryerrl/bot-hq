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

use super::{prompts, store, tools, MeetingRegistry};
use crate::agents::codex::client::{CodexClient, Incoming, ServerAnswer, ServerRequestHandler};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use specta::Type;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// The voice model the meeting talks through (Codex realtime V3).
pub const VOICE_MODEL: &str = "gpt-live-1-codex";
/// How long a connect waits for the realtime answer SDP.
const SDP_WAIT: Duration = Duration::from_secs(60);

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
pub fn realtime_start_params(thread_id: &str, facts: &prompts::MachineFacts, offer_sdp: &str) -> Result<Value> {
    let items = vec![prompts::developer_item(facts)];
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
    /// `phase` | `delta` | `final` | `check` | `research` | `error` | `closed`.
    pub kind: String,
    pub role: Option<String>,
    pub text: Option<String>,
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
    pub phase: RunPhase,
    pub client: Option<Arc<CodexClient>>,
    pub thread_id: Option<String>,
    sdp: Arc<std::sync::Mutex<Option<oneshot::Sender<String>>>>,
    stop: Option<oneshot::Sender<()>>,
    pump: Option<tokio::task::JoinHandle<()>>,
}

impl ActiveRun {
    fn starting(run_id: u64, meeting_no: u64) -> Self {
        Self { run_id, meeting_no, phase: RunPhase::Starting, client: None, thread_id: None,
            sdp: Arc::new(std::sync::Mutex::new(None)), stop: None, pump: None }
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

/// The answer to a Start.
#[derive(Debug, Clone, Serialize, Type)]
pub struct StartedView {
    pub run_id: u64,
    pub meeting_no: u64,
}

fn emit(sink: &EventSink, session_id: &str, run_id: u64, kind: &str, role: Option<&str>, text: Option<String>) {
    sink(MeetingEvent { session_id: session_id.into(), run_id, kind: kind.into(), role: role.map(Into::into), text });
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
async fn spawn_process(req: &StartRequest, scratch: &Path, tool_ctx: Arc<tools::ToolContext>) -> Result<(Arc<CodexClient>, mpsc::UnboundedReceiver<Incoming>, String, oneshot::Sender<()>)> {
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
    tokio::spawn(crate::agents::events::pump_stderr(stderr, format!("meeting:{}", req.session_id)));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    // The process task owns the child and its private catalog until it ends.
    tokio::spawn(async move {
        let _catalog = catalog;
        tokio::select! {
            _ = stop_rx => {}
            _ = child.wait() => {}
        }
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
    let (client, incoming) = CodexClient::start_with_handler(stdout, stdin, Some(handler(Arc::clone(&tool_ctx))));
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
            "dynamicTools": tools::tool_specs(tool_ctx.repo.is_some(), tool_ctx.cl.is_some()),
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
        Ok(thread_id) => Ok((client, incoming, thread_id, stop_tx)),
        Err(e) => {
            let _ = stop_tx.send(());
            Err(e)
        }
    }
}

/// Persist (when the run is still the session's latest) and show (when it is
/// live) one transcript row.
fn record(registry: &MeetingRegistry, slot: &super::MeetingSlot, session_id: &str, run_id: u64, meeting_no: u64,
          role: &str, source: &str, text: &str, sink: &EventSink, kind: &str) {
    let latest = slot.latest_run.load(Ordering::Acquire) == run_id;
    if !latest || text.trim().is_empty() {
        return;
    }
    let redacted = crate::policy::secret_scan::redact(text).into_owned();
    let row = store::TranscriptRow { meeting_no, run_id, role: role.into(), source: source.into(),
        text: redacted.clone(), item_id: None, at: crate::storage::now_utc() };
    if let Err(e) = store::append_transcript(registry.data_dir(), session_id, &row) {
        tracing::warn!(session_id, error = %e, "meeting transcript row not saved");
    }
    if slot.live_run.load(Ordering::Acquire) == run_id {
        emit(sink, session_id, run_id, kind, Some(role), Some(redacted));
    }
}

/// Read one run's app-server stream until it closes.
async fn pump(registry: Arc<MeetingRegistry>, slot: Arc<super::MeetingSlot>, session_id: String, run_id: u64,
              meeting_no: u64, sdp: Arc<std::sync::Mutex<Option<oneshot::Sender<String>>>>,
              mut incoming: mpsc::UnboundedReceiver<Incoming>, sink: EventSink) {
    let mut partial: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let flush = |partial: &mut std::collections::HashMap<String, String>| {
        for (role, text) in partial.drain() {
            record(&registry, &slot, &session_id, run_id, meeting_no, &role, "speech",
                   &format!("{} [cut off]", text.trim()), &sink, "final");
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
        let live = slot.live_run.load(Ordering::Acquire) == run_id;
        match n.method.as_str() {
            "thread/realtime/sdp" => {
                if let (Some(answer), Some(tx)) = (p["sdp"].as_str(), sdp.lock().unwrap_or_else(|e| e.into_inner()).take()) {
                    let _ = tx.send(answer.to_string());
                }
            }
            "thread/realtime/transcript/delta" => {
                let role = p["role"].as_str().unwrap_or("assistant").to_string();
                let delta = p["delta"].as_str().unwrap_or_default();
                let text = partial.entry(role.clone()).or_default();
                text.push_str(delta);
                // The WHOLE partial line is redacted and sent, never a chunk:
                // a secret split across chunks is caught (EYES-2 42cf6c37).
                if live {
                    emit(&sink, &session_id, run_id, "partial", Some(&role), Some(crate::policy::secret_scan::redact(text).into_owned()));
                }
            }
            "thread/realtime/transcript/done" => {
                let role = p["role"].as_str().unwrap_or("assistant").to_string();
                partial.remove(&role);
                record(&registry, &slot, &session_id, run_id, meeting_no, &role, "speech",
                       p["text"].as_str().unwrap_or_default(), &sink, "final");
            }
            "item/started" if p["item"]["type"] == "dynamicToolCall" => {
                let tool = p["item"]["tool"].as_str().unwrap_or("a tool");
                let args = p["item"]["arguments"].to_string();
                let args: String = args.chars().take(160).collect();
                record(&registry, &slot, &session_id, run_id, meeting_no, "check", "tool",
                       &format!("Checking: {tool} {args}"), &sink, "check");
            }
            "item/completed" if p["item"]["type"] == "agentMessage" && p["item"]["phase"] == "final_answer" => {
                record(&registry, &slot, &session_id, run_id, meeting_no, "research", "tool",
                       p["item"]["text"].as_str().unwrap_or_default(), &sink, "research");
            }
            "thread/realtime/error" => {
                let message = p["message"].as_str().unwrap_or("realtime error").to_string();
                record(&registry, &slot, &session_id, run_id, meeting_no, "system", "host",
                       &format!("Voice error: {message}"), &sink, "error");
            }
            "thread/realtime/closed" => {
                flush(&mut partial);
                // The call ended (remotely or by stop): the run can connect
                // again with a fresh offer (EYES-2 37561221).
                if let Some(run) = slot.inner.lock().await.run.as_mut().filter(|r| r.run_id == run_id) {
                    if matches!(run.phase, RunPhase::Live | RunPhase::Connecting) {
                        run.phase = RunPhase::Ready;
                    }
                }
                if live {
                    emit(&sink, &session_id, run_id, "closed", None, p["reason"].as_str().map(Into::into));
                }
            }
            _ => {}
        }
    }
    flush(&mut partial);
    // The process is gone: a dead run must not be handed to the next Start
    // (EYES-2 37561221).
    {
        let mut inner = slot.inner.lock().await;
        if inner.run.as_ref().is_some_and(|r| r.run_id == run_id && r.phase != RunPhase::Ending) {
            inner.run = None;
        }
    }
    if slot.live_run.compare_exchange(run_id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        emit(&sink, &session_id, run_id, "closed", None, Some("the meeting process ended".into()));
    }
}

impl MeetingRegistry {
    /// Start a meeting. A second Start while one is starting or live returns
    /// the same run (idempotent). The new run's number is written to disk
    /// before the process starts; the process starts OUTSIDE the lock, and an
    /// End that lands meanwhile wins: the late process is stopped.
    pub async fn start_run(self: &Arc<Self>, req: StartRequest, tool_ctx: tools::ToolContext, sink: EventSink) -> Result<StartedView> {
        let session_id = req.session_id.clone();
        let slot = self.slot(&session_id)?;
        let run_id = {
            let mut inner = slot.inner.lock().await;
            if let Some(run) = &inner.run {
                if run.phase != RunPhase::Ending {
                    return Ok(StartedView { run_id: run.run_id, meeting_no: run.meeting_no });
                }
            }
            let mut next = inner.state.clone();
            next.version = store::STATE_VERSION;
            next.meeting_no += 1;
            next.last_started_at = Some(crate::storage::now_utc());
            next.model_id = Some(req.model_id.clone());
            store::save(self.data_dir(), &session_id, &next)?;
            inner.state = next;
            let run_id = inner.state.meeting_no;
            inner.run = Some(ActiveRun::starting(run_id, run_id));
            slot.latest_run.store(run_id, Ordering::Release);
            slot.live_run.store(run_id, Ordering::Release);
            run_id
        };
        emit(&sink, &session_id, run_id, "phase", None, Some("starting".into()));
        let scratch = store::meeting_dir(self.data_dir(), &session_id)?.join("run");
        let spawned = spawn_process(&req, &scratch, Arc::new(tool_ctx)).await;
        let mut inner = slot.inner.lock().await;
        let current = inner.run.as_ref().is_some_and(|r| r.run_id == run_id && r.phase == RunPhase::Starting);
        match spawned {
            Ok((client, incoming, thread_id, stop)) if current => {
                let run = inner.run.as_mut().expect("checked current");
                run.client = Some(client);
                run.thread_id = Some(thread_id);
                run.stop = Some(stop);
                run.phase = RunPhase::Ready;
                run.pump = Some(tokio::spawn(pump(Arc::clone(self), Arc::clone(&slot), session_id.clone(), run_id,
                    run_id, Arc::clone(&run.sdp), incoming, Arc::clone(&sink))));
                drop(inner);
                emit(&sink, &session_id, run_id, "phase", None, Some("ready".into()));
                Ok(StartedView { run_id, meeting_no: run_id })
            }
            Ok((_, _, _, stop)) => {
                let _ = stop.send(());
                bail!("the meeting was ended before it finished starting")
            }
            Err(e) => {
                if current {
                    inner.run = None;
                    slot.live_run.store(0, Ordering::Release);
                }
                drop(inner);
                emit(&sink, &session_id, run_id, "error", None, Some(format!("{e:#}")));
                Err(e)
            }
        }
    }

    /// Connect the dialog's WebRTC offer to the run and return the answer
    /// SDP. The lock is released while the voice service answers; if the run
    /// changed meanwhile (End, a new Start) the answer is discarded.
    pub async fn connect_run(&self, session_id: &str, run_id: u64, offer_sdp: &str, facts: prompts::MachineFacts) -> Result<String> {
        let slot = self.slot(session_id)?;
        let (client, params, rx) = {
            let mut inner = slot.inner.lock().await;
            let run = inner.run.as_mut().filter(|r| r.run_id == run_id).context("that meeting is no longer running")?;
            ensure!(run.phase == RunPhase::Ready, "the meeting is {:?}, not ready to connect", run.phase);
            let client = Arc::clone(run.client.as_ref().context("meeting process missing")?);
            let thread_id = run.thread_id.clone().context("meeting thread missing")?;
            let params = realtime_start_params(&thread_id, &facts, offer_sdp)?;
            let (tx, rx) = oneshot::channel();
            *run.sdp.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            run.phase = RunPhase::Connecting;
            (client, params, rx)
        };
        let answer = async {
            client.request("thread/realtime/start", params).await.map_err(anyhow::Error::from)?;
            tokio::time::timeout(SDP_WAIT, rx).await
                .map_err(|_| anyhow::anyhow!("the voice service did not answer within {}s", SDP_WAIT.as_secs()))?
                .map_err(|_| anyhow::anyhow!("the meeting ended while connecting"))
        }.await;
        let mut inner = slot.inner.lock().await;
        let Some(run) = inner.run.as_mut().filter(|r| r.run_id == run_id) else {
            bail!("the meeting ended while connecting");
        };
        match answer {
            Ok(sdp) if run.phase == RunPhase::Connecting => {
                run.phase = RunPhase::Live;
                Ok(sdp)
            }
            Ok(_) => bail!("the meeting is {:?}; the answer was discarded", run.phase),
            Err(e) => {
                if run.phase == RunPhase::Connecting {
                    run.phase = RunPhase::Ready;
                }
                Err(e)
            }
        }
    }

    /// The user typed to the meeting: append it as realtime context (answered
    /// while audio is flowing — probe §8) and keep it in the transcript.
    pub async fn send_text(&self, session_id: &str, run_id: u64, text: &str, sink: &EventSink) -> Result<()> {
        let text = text.trim();
        ensure!(!text.is_empty() && text.len() <= 4000, "a typed message must be 1–4000 characters");
        let slot = self.slot(session_id)?;
        let (client, thread_id, meeting_no) = {
            let inner = slot.inner.lock().await;
            let run = inner.run.as_ref().filter(|r| r.run_id == run_id).context("that meeting is no longer running")?;
            ensure!(run.phase == RunPhase::Live, "the meeting is not connected");
            (Arc::clone(run.client.as_ref().context("meeting process missing")?), run.thread_id.clone().context("meeting thread missing")?, run.meeting_no)
        };
        client.request("thread/realtime/appendText", json!({"threadId": thread_id, "text": text})).await?;
        record(self, &slot, session_id, run_id, meeting_no, "user", "typed", text, sink, "final");
        Ok(())
    }

    /// End a run: stop the voice, give the pump a moment to save what was
    /// still being said, stop the process. The work hold is NOT touched —
    /// only Resume work releases it. Ending a run that is not current is a
    /// no-op (a stale End cannot stop a newer meeting).
    pub async fn end_run(&self, session_id: &str, run_id: u64) -> Result<()> {
        let slot = self.slot(session_id)?;
        let (client, thread_id, stop, pump, was_live) = {
            let mut inner = slot.inner.lock().await;
            let Some(run) = inner.run.as_mut().filter(|r| r.run_id == run_id) else { return Ok(()) };
            let was_live = matches!(run.phase, RunPhase::Live | RunPhase::Connecting);
            run.phase = RunPhase::Ending;
            let out = (run.client.clone(), run.thread_id.clone(), run.stop.take(), run.pump.take(), was_live);
            inner.run = None;
            out
        };
        if let (true, Some(client), Some(thread_id)) = (was_live, &client, &thread_id) {
            let _ = tokio::time::timeout(Duration::from_secs(3), client.request("thread/realtime/stop", json!({"threadId": thread_id}))).await;
        }
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
        if let Some(pump) = pump {
            let _ = tokio::time::timeout(Duration::from_secs(2), pump).await;
        }
        // Only now: the pump has flushed into the transcript as the live run.
        let _ = slot.live_run.compare_exchange(run_id, 0, Ordering::AcqRel, Ordering::Acquire);
        Ok(())
    }

    /// Session close/teardown: end whatever run the session has.
    pub async fn end_session(&self, session_id: &str) {
        let Ok(slot) = self.slot(session_id) else { return };
        let current = slot.inner.lock().await.run.as_ref().map(|r| r.run_id);
        if let Some(run_id) = current {
            let _ = self.end_run(session_id, run_id).await;
        }
    }

    /// The live run, for the dialog's first paint.
    pub async fn run_view(&self, session_id: &str) -> Result<Option<(u64, RunPhase)>> {
        let slot = self.slot(session_id)?;
        let inner = slot.inner.lock().await;
        Ok(inner.run.as_ref().map(|r| (r.run_id, r.phase)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> prompts::MachineFacts {
        prompts::MachineFacts {
            phase: None, work_held: false, hold_since: None, now: "2026-11-01T00:00:00Z".parse().unwrap(),
            participants: 2, documents: 0, earlier_meetings: 0, latest_meeting_at: None,
        }
    }

    fn note(method: &str, params: Value) -> Incoming {
        Incoming::Notification(crate::agents::codex::client::Notification { method: method.into(), params })
    }

    /// EYES-2 42cf6c37 and 37561221 through the real pump: a secret split
    /// across transcript chunks is redacted in the partial line shown; a
    /// remote close returns the run to Ready (it can connect again); the
    /// process ending clears the run so the next Start is fresh.
    #[tokio::test]
    async fn the_pump_redacts_whole_partials_and_clears_closed_runs() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let slot = reg.slot("s-1").unwrap();
        {
            let mut inner = slot.inner.lock().await;
            let mut run = ActiveRun::starting(1, 1);
            run.phase = RunPhase::Live;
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
        let pump = tokio::spawn(pump(Arc::clone(&reg), Arc::clone(&slot), "s-1".into(), 1, 1,
            Arc::new(std::sync::Mutex::new(None)), rx, sink));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let partials: Vec<String> = seen.lock().unwrap().iter().filter(|e| e.kind == "partial").filter_map(|e| e.text.clone()).collect();
        assert_eq!(partials.len(), 2);
        assert!(!partials[1].contains(&token), "the whole partial is redacted: {:?}", partials[1]);
        assert_eq!(slot.inner.lock().await.run.as_ref().map(|r| r.phase), Some(RunPhase::Ready), "a remote close can reconnect");
        drop(tx);
        pump.await.unwrap();
        assert!(slot.inner.lock().await.run.is_none(), "a dead run is not handed to the next Start");
        let rows = store::read_transcript(dir.path(), "s-1", 10).unwrap().0;
        assert!(rows.iter().all(|r| !r.text.contains(&token)), "{rows:?}");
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
        let p = realtime_start_params("t-1", &facts(), "v=0").unwrap();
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
