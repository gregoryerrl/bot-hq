//! HTTP server hosting the MCP-subset endpoint.
//!
//! Listens on `127.0.0.1:<ephemeral>`. Endpoint shape:
//!
//! ```text
//! POST /sessions/<session_id>/<agent>/mcp     (JSON-RPC body)
//! ```
//!
//! Agents get a per-agent `mcp-config.json` from [`mcp_config_json`] pointing
//! at the agent-specific URL. The path carries the caller identity used to
//! attribute tool calls.

use crate::policy::ViolationKind;
use crate::signaling::bridge::{ApprovalContext, SignalingBridge};
use crate::signaling::bridge::hook_answers;
use crate::signaling::jsonrpc::{dispatch, CallerIdentity};
use crate::signaling::response::{
    decode_jsonrpc_body, dispatch_outcome_to_response, text_response,
};
use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::json;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

/// The header the hook subprocesses present on `/hooks/*` — this launch's
/// secret from `<data_dir>/.local/hook-token`. Shared with the client side in
/// `policy::hooks` so the two cannot drift.
pub const HOOK_TOKEN_HEADER: &str = "x-bot-hq-hook-token";
/// The header an MCP client may carry its per-agent secret in, instead of the
/// URL path (`/sessions/<id>/<agent>/mcp` + this header). The Codex connector
/// uses it: its MCP config is passed on the app-server's argv, which any local
/// `ps` reads, so the secret rides an env var the config names
/// (`env_http_headers`) rather than the URL. When the path carries a token
/// too, the path decides.
pub const MCP_TOKEN_HEADER: &str = "x-bot-hq-mcp-token";

/// Body of the 401 on `/hooks/*`. The common non-attack cause is a hook binary
/// older than the running app: a hook body bakes in the ABSOLUTE path of
/// whichever `bot-hq` installed it (`policy::hooks` uses `current_exe()` —
/// `target/release/bot-hq` on a source-run machine, the app bundle's binary
/// on an install), so a stale build at that path sends no header. The text
/// therefore points at that path — a bare "run `cargo build`" would rebuild
/// the debug binary and change nothing — rather than reading as a security
/// alert.
pub const HOOK_TOKEN_REFUSAL: &str = "unauthorized: missing or wrong X-Bot-Hq-Hook-Token. \
    If you just rebuilt or upgraded bot-hq, the hook binary predates this launch's hook token: \
    the hook runs the bot-hq path written inside .git/hooks/pre-push (or .bot-hq sidecar) — \
    rebuild THAT binary, or relaunch bot-hq and start a session (hooks are reinstalled at spawn, \
    pointing at the running binary). Otherwise something other than a bot-hq hook is calling \
    this route.";

pub struct SignalingServer {
    pub local_addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    pub bridge: Arc<SignalingBridge>,
    /// Path to the persisted `signaling-addr` file (set by `set_addr_file` at
    /// startup). Removed on clean shutdown so a stale file doesn't outlive the
    /// process. `None` in tests / when the addr was never persisted.
    addr_file: Option<PathBuf>,
    /// Path of the persisted `hook-token` file (see [`HOOK_TOKEN_HEADER`]);
    /// removed on clean shutdown like `addr_file`, and for the same reason.
    hook_token_file: Option<PathBuf>,
}

impl SignalingServer {
    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }

    /// Record the path of the persisted `signaling-addr` file so it can be
    /// removed when the server drops. Called from `main.rs` after the address
    /// has been written.
    pub fn set_addr_file(&mut self, path: PathBuf) {
        self.addr_file = Some(path);
    }

    /// Same for the `hook-token` file, written right after the address.
    pub fn set_hook_token_file(&mut self, path: PathBuf) {
        self.hook_token_file = Some(path);
    }
}

impl Drop for SignalingServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        // Best-effort cleanup of the persisted address. (Crash paths skip Drop;
        // the next startup overwrites the file, and the hook's HTTP path is
        // unreachable without a live session anyway, so a stale file is
        // self-correcting — this just keeps clean exits tidy.)
        if let Some(path) = self.addr_file.take() {
            let _ = std::fs::remove_file(path);
        }
        if let Some(path) = self.hook_token_file.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Bind an ephemeral port on `127.0.0.1` and start serving. Returns once the
/// listener is bound (NOT once it's accepted its first connection).
pub async fn start_signaling_server(bridge: Arc<SignalingBridge>) -> Result<SignalingServer> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("binding signaling HTTP listener")?;
    let local_addr = listener.local_addr().context("reading bound addr")?;
    let (sd_tx, sd_rx) = oneshot::channel::<()>();
    let bridge_for_loop = Arc::clone(&bridge);

    tokio::spawn(async move {
        info!(addr = %local_addr, "signaling server listening");
        let mut sd_rx = sd_rx;
        loop {
            tokio::select! {
                _ = &mut sd_rx => {
                    info!(addr = %local_addr, "signaling server shutting down");
                    break;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let io = TokioIo::new(stream);
                            let bridge_for_conn = Arc::clone(&bridge_for_loop);
                            tokio::spawn(async move {
                                let svc = service_fn(move |req| {
                                    let bridge = Arc::clone(&bridge_for_conn);
                                    async move { handle_request(req, bridge).await }
                                });
                                if let Err(err) = http1::Builder::new().serve_connection(io, svc).await {
                                    // A client that simply went away — a pre-push
                                    // hook killed with its `git push` mid-wait, a
                                    // tool call timed out — closes the socket mid
                                    // message; hyper reports that as an error on
                                    // OUR side. A client fact, not a server fault
                                    // (round 12 — the one WARN in a clean day's
                                    // log), so it stays at debug; anything else is
                                    // still loud.
                                    if err.is_incomplete_message() || err.is_canceled() || err.is_closed() {
                                        debug!(?err, "signaling connection closed by the client mid-request");
                                    } else {
                                        warn!(?err, "signaling connection error");
                                    }
                                }
                            });
                        }
                        Err(err) => {
                            warn!(?err, "accept failed");
                        }
                    }
                }
            }
        }
    });

    Ok(SignalingServer {
        local_addr,
        shutdown: Some(sd_tx),
        bridge,
        addr_file: None,
        hook_token_file: None,
    })
}

async fn handle_request(
    req: Request<Incoming>,
    bridge: Arc<SignalingBridge>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path().to_string();

    if method != Method::POST {
        return Ok(text_response(StatusCode::METHOD_NOT_ALLOWED, "POST only"));
    }

    // Nothing here is for a browser. A page that found the port sends a
    // cross-origin POST with `Origin` (and `Sec-Fetch-*`) it cannot suppress;
    // none of bot-hq's clients — the claude-code MCP client, the hook
    // subprocesses — send either. Refused before any route, so a browser can
    // neither reach a tool nor park a card (2026-09-06 sweep, S1). See
    // `core::loopback` for why the header test is sufficient.
    if crate::core::loopback::browser_originated(req.headers()) {
        warn!(%path, "request refused: browser-originated (Origin / Sec-Fetch-* present)");
        return Ok(text_response(StatusCode::FORBIDDEN, "not for browsers"));
    }

    // Dedicated routes for the hook subprocesses. They are NOT agents and have
    // no per-(session,agent) MCP identity, so they bypass the JSON-RPC +
    // capability gate — which until 1.0.5 meant they had no identity at all:
    // any local process that reached the port could park an approval card in
    // the user's tray under an agent's name, and an Approve would run it. Both
    // routes now require this launch's hook secret (minted by `main.rs`,
    // written 0600 to `<data_dir>/.local/hook-token`, read by the hook binary
    // at run time), checked BEFORE the body is read.
    // The git hooks' strict path (#217 C2b-2): a hook inside a worker's
    // sandbox cannot read `hook-token`, so these two read-only routes take the
    // participant's hook ticket instead, and answer signed for the exact
    // request (`bridge::hook_answers`). Anything but a signed answer makes the
    // hook refuse.
    // The push approval of a hook on the strict path (C2b-2d) goes the same
    // way: the ticket in place of `hook-token`, the user's decision on the
    // same card, the answer signed.
    if path == hook_answers::COMPACT_STATE_ENDPOINT || path == hook_answers::FINDINGS_ENDPOINT || path == hook_answers::POLICY_ENDPOINT || path == hook_answers::PRE_PUSH_ENDPOINT {
        let ticket = req
            .headers()
            .get(hook_answers::HOOK_TICKET_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = match req.into_body().collect().await {
            Ok(c) => c.to_bytes(),
            Err(e) => return Ok(text_response(StatusCode::BAD_REQUEST, &format!("body read failed: {e}"))),
        };
        return Ok(match bridge.hook_answer(&path, ticket.as_deref(), &bytes).await {
            Ok(answer) => text_response(StatusCode::OK, &serde_json::to_string(&answer).unwrap_or_default()),
            Err(hook_answers::HookRefusal::BadRequest(m)) => text_response(StatusCode::BAD_REQUEST, &m),
            Err(hook_answers::HookRefusal::Unauthorized) => {
                warn!(%path, presented = ticket.is_some(), "hook route refused: missing or wrong hook ticket");
                text_response(StatusCode::UNAUTHORIZED, "unauthorized: missing or wrong hook ticket for this session and participant")
            }
            Err(hook_answers::HookRefusal::Unavailable(m)) => text_response(StatusCode::SERVICE_UNAVAILABLE, &m),
            Err(hook_answers::HookRefusal::Status(code, m)) => {
                text_response(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), &m)
            }
        });
    }

    if path == "/hooks/pre-push" || path == "/hooks/tool-gate" || path == "/hooks/posture" || path == "/hooks/next-tool" {
        let presented = req
            .headers()
            .get(HOOK_TOKEN_HEADER)
            .and_then(|v| v.to_str().ok());
        if !bridge.hook_token_matches(presented) {
            warn!(%path, presented = presented.is_some(), "hook route refused: missing or wrong hook token");
            return Ok(text_response(StatusCode::UNAUTHORIZED, HOOK_TOKEN_REFUSAL));
        }
        // The git pre-push hook (push_gate=ask) calls `request_approval`
        // directly and blocks until the user picks.
        if path == "/hooks/pre-push" {
            return Ok(handle_pre_push(req.into_body(), bridge).await);
        }
        // The Codex PreToolUse hook asks which posture its caller holds before
        // it decides anything — on that connector the hook is the only
        // enforcer, so it refuses whenever this answer is missing.
        if path == "/hooks/posture" || path == "/hooks/next-tool" {
            return Ok(handle_posture(req.into_body(), bridge, path == "/hooks/next-tool").await);
        }
        // The PreToolUse Tool Gate hook parks the approval for the command it
        // just blocked, so the agent doesn't have to convert the refusal into
        // an `action_gate` call by hand (issues.md #29).
        return Ok(handle_tool_gate(req.into_body(), bridge).await);
    }

    let who = match parse_path(&path) {
        Some(c) => c,
        None => {
            return Ok(text_response(
                StatusCode::NOT_FOUND,
                "expected /sessions/<id>/<agent>/<token>/mcp",
            ));
        }
    };
    // Observation only, this release: the MCP client is expected to send
    // `application/json`, and once the log shows it always does, this becomes
    // a refusal (a second layer under the browser guard above — a browser
    // cannot send that content type without a preflight). Not enforced yet
    // because a wrong assumption here would cut every tool off at once.
    let content_type_ok = req
        .headers()
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_start().to_ascii_lowercase().starts_with("application/json"))
        .unwrap_or(false);
    if !content_type_ok {
        warn!(%path, "MCP request without an application/json content-type (observation only; not refused)");
    }

    // **Who you say you are is not who you are** (C1-1). Identity used to be the
    // URL path alone: any process that could reach this port — every agent, since
    // they all hold Bash — could POST to a PEER's URL and call tools its own
    // capabilities refuse. The (since-deleted) sibling external server had done
    // bearer + constant-time compare since it shipped; this one had nothing.
    //
    // The secret is minted per (session, agent) at spawn and written only into
    // that agent's own mcp-config, so possessing it IS being that agent — and
    // since 1.0.5 a pair with no secret registered is refused too, so an
    // invented pair gets nothing (`mcp_token_matches` says why that is safe).
    // The secret from the path, or — a session spawned on the Codex
    // connector — from the header; the path decides when both are present.
    let header_token = req
        .headers()
        .get(MCP_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let presented = who.token.clone().or(header_token);
    let Some(token_proof) = bridge.mcp_token_proof(&who.session_id, &who.agent, presented.as_deref()) else {
        warn!(
            session_id = %who.session_id,
            agent = %who.agent,
            "MCP request refused: wrong or missing per-agent secret"
        );
        return Ok(text_response(
            StatusCode::FORBIDDEN,
            "this session/agent pair does not match its registered secret",
        ));
    };
    // Resolve the caller's grants ONCE per request, here, so `jsonrpc::dispatch`
    // stays a pure function of its arguments (the reason it lives apart from
    // this module) and one request costs one roster read rather than one per
    // gate. A read failure is not fatal here — it resolves to `Unreadable`, and
    // the gate refuses every gated tool with the reason attached.
    let caller = CallerIdentity {
        token_proof: Some(token_proof),
        capabilities: crate::signaling::jsonrpc::resolve_caller_capabilities(
            &bridge,
            &who.session_id,
            &who.agent,
        )
        .await,
        session_id: who.session_id,
        agent: who.agent,
    };

    let rpc = match decode_jsonrpc_body(req.into_body()).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };

    debug!(method = %rpc.method, %caller.session_id, %caller.agent, "rpc");

    let id_for_err = rpc.id.clone().unwrap_or(json!(null));
    Ok(dispatch_outcome_to_response(
        dispatch(rpc, &caller, &bridge).await,
        id_for_err,
    ))
}

/// The end of a push card's question when a late Approve runs nothing.
pub(crate) const NO_LATE_PUSH: &str = "\n\nAnswer while the push waits: if it has ended by then, Approve pushes nothing. \
    bot-hq cannot run it again on its own, because it cannot tell that the push was the whole command, or cannot rebuild it.";

/// Handle `POST /hooks/pre-push` from the git pre-push hook subprocess. Body:
/// `{ "session_id", "agent", "branch"?, "remote"?, "updates"?: [PushRef],
/// "nonce"?, "whole_line"?: bool, "folder"? }`. Surfaces a `request_approval` (kind=push_gate) prompt and
/// blocks until the user picks, then replies `{ "approved": <bool> }`. The
/// hook maps `approved` → exit 0 (push proceeds) / not-approved → exit 1
/// (blocked). Reuses the same `PendingChoice` → `resolve_choice` → `PushGate`
/// violation path as the agent-facing `request_approval` MCP tool, without its
/// capability gate (the hook isn't an agent).
///
/// Round 12: `remote` + `updates` let the app rebuild the push for a LATE
/// approve (the hook died before the answer — the agent's Bash timeout killed
/// `git push`); the rebuilt, sha-pinned command rides the tray row and runs
/// through `maybe_run_gated` only when the hook's waiter is gone. A re-run the
/// app started presents `nonce` and gets redeem-or-refuse at once, never a
/// prompt. Feedback #166: it is rebuilt only when `whole_line` says that the
/// push was the whole command line; otherwise the card says that a late
/// Approve pushes nothing.
async fn handle_pre_push(body: Incoming, bridge: Arc<SignalingBridge>) -> Response<Full<Bytes>> {
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("body read failed: {e}")),
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("bad json: {e}")),
    };
    let (status, text) = pre_push_reply(&bridge, &v).await;
    text_response(status, &text)
}

/// The push hook's request `v` answered: the status and the body, the same
/// for the `hook-token` route ([`handle_pre_push`]) and the signed route of a
/// hook on the strict path (`hook_answers`, which signs a 200's body). A
/// re-run's nonce is redeemed or refused at once; otherwise the push is parked
/// for the user's decision, and the answer waits for it.
pub(crate) async fn pre_push_reply(bridge: &SignalingBridge, v: &serde_json::Value) -> (StatusCode, String) {
    pre_push_reply_for(bridge, v, None).await
}

/// [`pre_push_reply`] with an optional `still_valid`, the strict route's
/// (`hook_answers`): its asker's ticket must stay current. A fenced request
/// redeems no re-run nonce (the app's own re-run runs where its hook reads
/// the records, on the `hook-token` route), its card carries no command for
/// a late approve to run, and the card is withdrawn when the ticket retires
/// or the hook stops waiting ([`SignalingBridge::request_gate_decision_while`]).
pub(crate) async fn pre_push_reply_for(
    bridge: &SignalingBridge,
    v: &serde_json::Value,
    still_valid: Option<crate::signaling::bridge::StillValid>,
) -> (StatusCode, String) {
    let reply = |status: StatusCode, text: &str| (status, text.to_string());
    let Some(session_id) = v.get("session_id").and_then(|s| s.as_str()) else {
        return reply(StatusCode::BAD_REQUEST, "missing session_id");
    };
    // The pushing participant, from `BOT_HQ_AGENT` (injected at spawn). The
    // fallback is a LABEL, not a roster lookup — it only names the tray entry
    // when the hook could not read the env, and rc3 D10's role-derived slugs
    // mean no fixed name would match a participant anyway.
    let agent = v
        .get("agent")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("an agent");
    let branch = v
        .get("branch")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // Round 12: the ref updates git handed the hook, and the remote NAME —
    // what the app needs to rebuild this push for a late approve — and, on a
    // re-run the app itself started, the nonce it redeems.
    let updates: Vec<crate::policy::PushRef> = v
        .get("updates")
        .cloned()
        .and_then(|u| serde_json::from_value(u).ok())
        .unwrap_or_default();
    let remote = v
        .get("remote")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty());
    if let Some(nonce) = v.get("nonce").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
        if still_valid.is_some() {
            return reply(
                StatusCode::BAD_REQUEST,
                "a re-run's approval nonce is redeemed only by a hook that reads bot-hq's records",
            );
        }
        // **Redeem or refuse, never ask** (EYES F9): a re-run presenting a
        // nonce gets an answer at once. The refspecs must be the approved set
        // (`redeem_push_nonce` compares `<oid>:<ref>` pairs, order-free) —
        // `push_refspecs` yields None for a shape that cannot be compared
        // (a delete, a non-token), which is a refusal too.
        let presented = crate::policy::push_refspecs(&updates).unwrap_or_default();
        let approved = match bridge.redeem_push_nonce(session_id, nonce, &presented) {
            Ok(pre) => {
                info!(%session_id, choice_id = %pre.choice_id, "pre-push: re-run nonce redeemed");
                true
            }
            Err(reason) => {
                warn!(%session_id, %reason, "pre-push: re-run nonce refused");
                false
            }
        };
        return reply(StatusCode::OK, &json!({ "approved": approved }).to_string());
    }

    // #216 A3: no push is asked for while the session is paused — the user
    // stopped it. (A re-run the user already approved, above, still runs.)
    let Some(fence) = bridge.pause_admission(session_id, false).await else {
        info!(%session_id, "pre-push: refused, the session is paused");
        return reply(StatusCode::LOCKED, crate::signaling::bridge::PAUSED_ACTION_REFUSAL);
    };
    let action = crate::policy::push_gate_action(branch.as_deref());
    let destination = crate::policy::push_preview::remote_label(remote, &v["preview"]);
    let mut question = match &branch {
        Some(b) => format!("Allow `git push` to `{b}` in this session's repo{destination}?"),
        None => format!("Allow `git push` in this session's repo{destination}?"),
    };
    crate::policy::push_preview::add_to(&mut question, &v["preview"]);
    // The command the app runs if this hook dies before the answer —
    // sha-pinned to what git reported, over the remote name. None when the
    // push cannot be rebuilt faithfully (an old hook body forwards no remote;
    // a delete), or when it was not known to be the whole command line
    // (feedback #166: what followed it on the line would be left undone) —
    // then a late approve runs nothing, and the card says so. Nor without the
    // folder the push was made in: the re-run would start in the session's.
    let whole_line = v.get("whole_line").and_then(|w| w.as_bool()) == Some(true);
    let folder = v.get("folder").and_then(|f| f.as_str()).filter(|_| whole_line && still_valid.is_none());
    let command = match (folder, remote) {
        (Some(folder), Some(remote)) => {
            let folder = std::path::PathBuf::from(folder);
            tokio::task::spawn_blocking(move || crate::policy::push_check::rerun_folder(&folder))
                .await
                .ok()
                .flatten()
                .and_then(|folder| crate::policy::push_rerun_in(&folder, remote, &updates))
        }
        _ => None,
    };
    let question = if still_valid.is_none() && command.is_none() {
        format!("{question}{NO_LATE_PUSH}")
    } else {
        question
    };
    let ctx = ApprovalContext {
        kind: ViolationKind::PushGate,
        action,
        detail: branch,
        command,
    };

    // The reply carries the decision as it was made and who made it (feedback
    // #140/#142): the hook prints both for the executor, whose `git push`
    // output used to say "rejected by the user" and nothing more — whatever
    // reason the user typed, and even when a delegated controller decided.
    // The card is written under the commit fence (EYES 31ada6d1); a refused
    // write is not approved, and git aborts.
    let options = vec!["Approve".to_string(), "Reject".to_string()];
    let decided = match still_valid {
        None => {
            crate::storage::with_commit_fence(
                fence,
                bridge.request_gate_decision(session_id.to_string(), agent.to_string(), question, options, ctx),
            )
            .await
        }
        Some(still_valid) => {
            crate::storage::with_commit_fence(
                fence,
                bridge.request_gate_decision_while(
                    session_id.to_string(),
                    agent.to_string(),
                    question,
                    options,
                    ctx,
                    still_valid,
                ),
            )
            .await
        }
    };
    match decided {
        Ok(decision) => reply(
            StatusCode::OK,
            &json!({
                "approved": decision.picked == "Approve",
                "decision": decision.picked,
                "decided_by": decision.decided_by(),
            })
            .to_string(),
        ),
        Err(e) => {
            // Canceled before the user picked (e.g. superseded). Treat as not
            // approved — the hook fail-closes and blocks the push.
            warn!(%session_id, error = %e, "pre-push request_approval did not resolve to a pick");
            reply(StatusCode::OK, &json!({ "approved": false }).to_string())
        }
    }
}

/// Handle `POST /hooks/posture` from the Codex PreToolUse hook. Body:
/// `{ "session_id": "...", "agent": "<slug>" }`. Replies `{ "edit_files":
/// <bool> }` from the roster — the same `resolve_caller_capabilities` the MCP
/// gate decides with, so the hook and the tools agree on what a participant
/// may do — or 404 when the roster does not know the caller (the hook fails
/// closed on anything but a 2xx carrying the bool).
async fn handle_posture(body: Incoming, bridge: Arc<SignalingBridge>, claim: bool) -> Response<Full<Bytes>> {
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("body read failed: {e}")),
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("bad json: {e}")),
    };
    let field = |name: &str| {
        v.get(name)
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (Some(session_id), Some(agent)) = (field("session_id"), field("agent")) else {
        return text_response(StatusCode::BAD_REQUEST, "missing session_id or agent");
    };
    if claim {
        let Some(runtime) = v["runtime"].as_u64().filter(|id| *id != 0) else {
            return text_response(StatusCode::BAD_REQUEST, "missing runtime");
        };
        let budget = v["budget"].as_u64().unwrap_or(0).min(9000) as usize;
        use crate::agents::turn_status::HookCall;
        let codex = field("codex_turn");
        let claude = field("claude_tool");
        let call = match (codex.as_deref(), claude.as_deref()) {
            (Some(id), None) => HookCall::Codex(id),
            (None, Some(id)) => HookCall::Claude(id),
            _ => return text_response(StatusCode::OK, ""),
        };
        let context = bridge.claim_lines(&session_id, &agent, runtime, budget, call).await;
        return text_response(StatusCode::OK, &context);
    }
    // #216 A3: while the session is paused the Codex hook refuses every tool.
    if bridge.session_paused(&session_id).await {
        return text_response(StatusCode::LOCKED, crate::signaling::bridge::PAUSED_ACTION_REFUSAL);
    }
    match crate::signaling::jsonrpc::resolve_caller_capabilities(&bridge, &session_id, &agent).await {
        crate::agents::ResolvedCapabilities::Known(set) => text_response(
            StatusCode::OK,
            &json!({ "edit_files": set.contains(crate::agents::Capability::EditFiles),
                "line_waiting": bridge.line_waiting(&session_id, &agent) }).to_string(),
        ),
        crate::agents::ResolvedCapabilities::Unreadable { reason } => text_response(
            StatusCode::NOT_FOUND,
            &format!("this caller's posture is unknown: {reason} (the session roster decides)"),
        ),
    }
}

/// Handle `POST /hooks/tool-gate` from the PreToolUse Tool Gate hook. Body:
/// `{ "session_id": "...", "agent": "<slug>"?, "command": "..." }`. Parks the
/// blocked command for the user's approval and replies at once with
/// `{ "gate_id": "...", "existing": <bool> }` — `existing` when an identical
/// command was already pending, which is how a retry can't stack a second card.
///
/// Deliberately calls [`SignalingBridge::park_gated_command`], NOT
/// `action_gate`: `action_gate` re-resolves the keyword list and EXECUTES the
/// command on an `auto_allow`/no-match result. Wiring this route to it would
/// run a command with no approval whenever its resolve disagreed with the
/// hook's — and would make this the first localhost route that can execute
/// anything (`/hooks/pre-push` only parks an approval). The hook already
/// matched; this route's only job is to park.
///
/// With `review_auto_allow: true`, an enabled edit-capable caller asks the
/// host to recheck live policy and review. It returns `allow: true` when the
/// original shell may proceed, or a queued/pending/claimed id with
/// `approval_required`. This route never executes the command. A lost or
/// malformed automatic response blocks; it never licenses a local retry.
///
/// The legacy hook treats any non-2xx / malformed reply as "not parked" and falls back
/// to telling the agent to call `action_gate` itself, so an error here costs
/// convenience, never safety — the command stays blocked either way.
async fn handle_tool_gate(body: Incoming, bridge: Arc<SignalingBridge>) -> Response<Full<Bytes>> {
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("body read failed: {e}")),
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return text_response(StatusCode::BAD_REQUEST, &format!("bad json: {e}")),
    };
    let session_id = v
        .get("session_id")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty());
    let Some(session_id) = session_id else {
        return text_response(StatusCode::BAD_REQUEST, "missing session_id");
    };
    let command = v
        .get("command")
        .and_then(|s| s.as_str())
        .filter(|s| !s.trim().is_empty());
    let Some(command) = command else {
        return text_response(StatusCode::BAD_REQUEST, "missing command");
    };
    // The participant running the gated command, from `BOT_HQ_AGENT`. Same as
    // above: the fallback is the tray LABEL, never a roster lookup.
    let agent = v
        .get("agent")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("an agent");

    // #216 A3: nothing is parked or queued while the session is paused; the
    // command stays blocked and the hook says why. Admitted, the card's row
    // is written under the commit fence: a Pause while it waits for the
    // database writer stops it there (EYES 31ada6d1).
    let Some(fence) = bridge.pause_admission(session_id, false).await else {
        info!(%session_id, agent, "tool-gate: refused, the session is paused");
        return text_response(StatusCode::LOCKED, crate::signaling::bridge::PAUSED_ACTION_REFUSAL);
    };
    let fenced_out = crate::storage::is_fenced_out;

    if v.get("review_auto_allow").and_then(|v| v.as_bool()) == Some(true) {
        use crate::signaling::bridge::{AutoPublishPreparation, ParkOutcome};
        return match crate::storage::with_commit_fence(fence, bridge.prepare_auto_publication(session_id, agent, command, None, None)).await {
            Ok(AutoPublishPreparation::Direct { .. }) => text_response(StatusCode::OK, &json!({"allow": true}).to_string()),
            Ok(AutoPublishPreparation::AlreadyClaimed { gate_id }) => text_response(StatusCode::OK,
                &json!({"gate_id": gate_id, "existing": true, "claimed": true, "approval_required": false}).to_string()),
            Ok(AutoPublishPreparation::Deferred { outcome, approval_required }) => {
                let queued = matches!(outcome, ParkOutcome::Queued { .. });
                let (gate_id, existing) = match outcome {
                    ParkOutcome::Queued { gate_id, existing, .. } | ParkOutcome::Parked { gate_id, existing, .. } => (gate_id, existing),
                };
                text_response(StatusCode::OK, &json!({"gate_id": gate_id, "existing": existing,
                    "queued": queued, "approval_required": approval_required}).to_string())
            }
            Err(error) if fenced_out(&error) => text_response(StatusCode::LOCKED, crate::storage::COMMIT_FENCE_REFUSAL),
            Err(error) => text_response(StatusCode::BAD_REQUEST, &format!("automatic publication held: {error}")),
        };
    }

    match crate::storage::with_commit_fence(fence, bridge.park_gated_command(session_id, agent, command)).await {
        Ok(crate::signaling::bridge::ParkOutcome::Parked { gate_id, existing, note }) => {
            text_response(
                StatusCode::OK,
                &json!({ "gate_id": gate_id, "existing": existing, "note": note }).to_string(),
            )
        }
        // 0080: the hook's refusal text must say QUEUED, not parked — the
        // agent must neither call `action_gate` again nor post the body.
        Ok(outcome @ crate::signaling::bridge::ParkOutcome::Queued { existing, .. }) => {
            let note = bridge.stalled_reviewer_note(session_id, agent, &outcome);
            text_response(
                StatusCode::OK,
                &json!({ "gate_id": outcome.gate_id(), "existing": existing, "queued": true, "note": note }).to_string(),
            )
        }
        Err(e) if fenced_out(&e) => {
            info!(%session_id, "tool-gate: the session was paused before the card was written");
            text_response(StatusCode::LOCKED, crate::storage::COMMIT_FENCE_REFUSAL)
        }
        Err(e) => {
            warn!(%session_id, error = %e, "tool-gate auto-park failed");
            text_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("park failed: {e}"),
            )
        }
    }
}

/// The (session, agent) pair a request URL names, before the roster has been
/// consulted. Deliberately NOT a [`CallerIdentity`]: that type now carries the
/// caller's capability snapshot, and a value that could be built without one
/// would let a future call site dispatch with an unresolved gate by accident.
struct CallerPath {
    session_id: String,
    agent: String,
    /// The per-(session, agent) secret from the URL, when the caller's config
    /// carries one. `None` is a session whose mcp-config predates C1-1.
    token: Option<String>,
}

fn parse_path(path: &str) -> Option<CallerPath> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    // `/sessions/<id>/<agent>/mcp` (no token — a session spawned before C1-1) or
    // `/sessions/<id>/<agent>/<token>/mcp`. Both parse; whether a missing token
    // is ACCEPTED is `bridge.mcp_token_matches`'s decision (in `handle`), not
    // this function's.
    match parts.as_slice() {
        ["sessions", session_id, agent, "mcp"] => Some(CallerPath {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            token: None,
        }),
        ["sessions", session_id, agent, token, "mcp"] => Some(CallerPath {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            token: Some(token.to_string()),
        }),
        _ => None,
    }
}

/// Render the mcp-config.json content claude-code expects for one agent.
///
/// `bot-hq-signaling` (HTTP transport, per-agent URL) is always included.
/// `extra_servers` is merged on top — typically the user's own
/// `~/.claude/settings.json` `mcpServers` map, loaded by
/// [`load_user_mcp_servers`]. The agent runs with `--strict-mcp-config`, so
/// without this merge the subagent has no access to chrome-devtools /
/// brave-devtools / playwright / etc. that the parent claude-code session
/// has. The user's explicit intent when configuring those MCPs is that
/// their claude sessions can use them — spawned bot-hq subagents are part
/// of that intent.
///
/// `bot-hq-signaling` always wins on key collision (the user's settings
/// could in principle contain a key by that name; ours is load-bearing).
pub fn mcp_config_json(
    server_addr: SocketAddr,
    session_id: &str,
    agent: &str,
    token: Option<&str>,
    extra_servers: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let url = match token {
        Some(token) => format!(
            "http://{}/sessions/{}/{}/{}/mcp",
            server_addr, session_id, agent, token
        ),
        None => format!(
            "http://{}/sessions/{}/{}/mcp",
            server_addr, session_id, agent
        ),
    };
    let mut servers = serde_json::Map::new();
    for (name, val) in extra_servers {
        servers.insert(name.clone(), val.clone());
    }
    servers.insert(
        "bot-hq-signaling".to_string(),
        json!({ "type": "http", "url": url, "timeout": super::MCP_TOOL_TIMEOUT_SECS * 1000 }),
    );
    serde_json::to_string_pretty(&json!({ "mcpServers": servers })).unwrap_or_else(|_| "{}".into())
}

/// Read the user's claude-code MCP server config (across both locations
/// claude-code uses) and return the merged `mcpServers` map so spawned
/// subagents inherit the same MCP surface as the user's own claude-code
/// sessions.
///
/// `paths` are searched in order; entries from later paths win on key
/// collision. Production order: `~/.claude/settings.json` (older
/// per-user config) then `~/.claude.json` (the live config that
/// claude-code maintains). claude-code's live config takes precedence
/// because it's the source-of-truth claude-code itself uses — the
/// `settings.json` copy is often stale (e.g. an older `--browser-url`
/// port).
///
/// Filters out any entry whose key is in [`super::RESERVED_MCP_KEYS`] — see
/// that constant for the rationale.
///
/// Missing files / parse errors / missing `mcpServers` keys are tolerated
/// silently (with a debug log). We never fail spawn on this; the subagent
/// just falls back to `bot-hq-signaling` only.
pub fn load_user_mcp_servers(
    paths: &[std::path::PathBuf],
) -> serde_json::Map<String, serde_json::Value> {
    let mut merged: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for path in paths {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                debug!(path = %path.display(), %e, "user MCP settings absent");
                continue;
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                warn!(path = %path.display(), %e, "user MCP settings unparseable — skipping");
                continue;
            }
        };
        let Some(map) = parsed.get("mcpServers").and_then(|v| v.as_object()) else {
            continue;
        };
        for (k, v) in map {
            if super::RESERVED_MCP_KEYS.contains(&k.as_str()) {
                continue;
            }
            merged.insert(k.clone(), v.clone());
        }
    }
    merged
}

/// Default locations for the user's claude-code MCP config, in
/// least-to-most-trusted order. Later entries win on key collision.
/// `~/.claude.json` is the live config claude-code maintains (most
/// trusted); `~/.claude/settings.json` is the older per-user config
/// (often a stale snapshot, so it gets seeded first then overwritten).
pub fn default_user_settings_paths() -> Vec<std::path::PathBuf> {
    // `paths::home_dir()`, not a raw `HOME` read: HOME is UNSET in the native
    // Windows environment (USERPROFILE carries it), so this returned an empty
    // Vec and EVERY agent spawned with no user MCP servers forwarded —
    // silently, with no error anywhere. `claude_config::reader` already used
    // the portable helper; these were missed when paths.rs:393 consolidated
    // this exact class.
    let Ok(home) = crate::paths::home_dir() else {
        return Vec::new();
    };
    vec![
        home.join(".claude/settings.json"),
        home.join(".claude.json"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hook secret the hook-route tests register and present.
    const HOOK_SECRET: &str = "hook-secret-for-tests";

    #[test]
    fn parse_path_ok() {
        let p = parse_path("/sessions/abc-123/hands/mcp").unwrap();
        assert_eq!(p.session_id, "abc-123");
        assert_eq!(p.agent, "hands");
    }

    #[test]
    fn parse_path_reject() {
        assert!(parse_path("/").is_none());
        assert!(parse_path("/sessions/abc/hands").is_none());
        assert!(parse_path("/other/abc/hands/mcp").is_none());
    }

    /// #217 C2b-2: the strict-path routes over a real socket. A signed answer
    /// for the current ticket only; the hook token is not a ticket.
    #[tokio::test]
    async fn the_strict_path_routes_answer_signed_for_the_ticket_only() {
        use crate::policy::hook_trust::{ensure_signing_key, nonce, read_verify_key, ticket_digest, verified_payload};
        let data = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::new_with(None, Some(data.path().to_path_buf()));
        bridge.set_hook_token(HOOK_SECRET);
        bridge.set_hook_signing_key(ensure_signing_key(data.path()).unwrap());
        bridge.register_mcp_token("s1", "hands", "mcp-secret");
        let ticket = crate::signaling::hook_ticket_for("mcp-secret");
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let n = nonce().unwrap();
        let body = json!({"session_id": "s1", "agent": "hands", "nonce": n.iter().map(|b| format!("{b:02x}")).collect::<String>()}).to_string();
        let post = |endpoint: &'static str, header: Option<(&'static str, String)>| {
            let mut req = client
                .post(format!("http://{}{endpoint}", server.local_addr))
                .header("content-type", "application/json")
                .body(body.clone());
            if let Some((name, value)) = header {
                req = req.header(name, value);
            }
            req.send()
        };
        let resp = post(hook_answers::POLICY_ENDPOINT, Some((hook_answers::HOOK_TICKET_HEADER, ticket.clone()))).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let text = resp.text().await.unwrap();
        let payload = verified_payload(
            &read_verify_key(data.path()).unwrap(),
            &n,
            "s1",
            &ticket_digest(&ticket),
            hook_answers::POLICY_ENDPOINT,
            body.as_bytes(),
            &text,
        )
        .unwrap();
        assert!(payload.get("policy").is_some());
        for header in [None, Some((HOOK_TOKEN_HEADER, HOOK_SECRET.to_string())), Some((hook_answers::HOOK_TICKET_HEADER, "0".repeat(64)))] {
            let resp = post(hook_answers::FINDINGS_ENDPOINT, header).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn pre_push_route_approve_then_reject() {
        use crate::policy::ViolationsLog;
        use crate::signaling::SignalingEvent;

        let data = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(data.path());
        // with_policy already returns Arc<Self> (matches the action_gate tests).
        let bridge = SignalingBridge::with_policy(log, data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/pre-push", server.local_addr);
        let client = reqwest::Client::new();

        // Approve → {"approved": true}. reqwest here lacks the `json` feature,
        // so send a raw body + parse the response text.
        let mut sub = bridge.subscribe();
        let url_a = url.clone();
        let client_a = client.clone();
        let call = tokio::spawn(async move {
            let body =
                json!({ "session_id": "s1", "agent": "hands", "branch": "main" }).to_string();
            let resp = client_a
                .post(&url_a)
                .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            let txt = resp.text().await.unwrap();
            serde_json::from_str::<serde_json::Value>(&txt).unwrap()
        });
        let cid = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        bridge.resolve_choice(&cid, "Approve".into()).await.unwrap();
        let resp = call.await.unwrap();
        assert_eq!(resp["approved"], json!(true), "approve → approved:true");
        // Feedback #140/#142: the reply names the decision and who made it.
        assert_eq!(resp["decision"], json!("Approve"));
        assert_eq!(resp["decided_by"], json!("the user"));

        // Reject → {"approved": false, "decision": <the pick verbatim>, …}:
        // the typed reason reaches the hook, which prints it for the executor.
        // Also covers the no-branch body shape.
        let mut sub = bridge.subscribe();
        let call = tokio::spawn(async move {
            let body = json!({ "session_id": "s1", "agent": "hands" }).to_string();
            let resp = client
                .post(&url)
                .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            let txt = resp.text().await.unwrap();
            serde_json::from_str::<serde_json::Value>(&txt).unwrap()
        });
        let cid = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        bridge
            .resolve_choice(&cid, "Reject — EYES has not read 978d03ac; re-issue after its read".into())
            .await
            .unwrap();
        let resp = call.await.unwrap();
        assert_eq!(resp["approved"], json!(false), "reject → approved:false");
        assert_eq!(
            resp["decision"],
            json!("Reject — EYES has not read 978d03ac; re-issue after its read"),
            "the typed reason travels verbatim"
        );
        assert_eq!(resp["decided_by"], json!("the user"));
    }

    #[tokio::test]
    async fn pre_push_route_replaces_a_changed_preview_and_releases_only_its_latch() {
        check_push_retries(false).await;
    }

    #[tokio::test]
    async fn pre_push_route_keeps_separate_cards_for_each_remote() {
        check_push_retries(true).await;
    }

    async fn check_push_retries(different_remotes: bool) {
        use crate::core::sequencer::SequencerCommand::{GateOpened, GateResolved};
        use crate::signaling::SignalingEvent;
        let data = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::with_policy(crate::policy::ViolationsLog::new(data.path()), data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/pre-push", server.local_addr);
        let post = |branch: &str, remote: Option<&str>, preview: serde_json::Value| {
            let mut events = bridge.subscribe();
            let request = reqwest::Client::new().post(&url)
                .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
                .body(json!({"session_id":"s1","agent":"hands","branch":branch,"remote":remote,"preview":preview}).to_string());
            async move {
                let call = tokio::spawn(async move {
                    let reply = request.send().await.unwrap().text().await.unwrap();
                    serde_json::from_str::<serde_json::Value>(&reply).unwrap()
                });
                let id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        if let SignalingEvent::PendingChoice(p) = events.recv().await.unwrap() {
                            break p.choice_id;
                        }
                    }
                }).await.unwrap();
                (id, call)
            }
        };
        let pending = || async {
            storage.tray_entries_for_session("s1").await.unwrap().into_iter().filter(|r| r.status == "pending").count()
        };
        if different_remotes {
            let unavailable = json!({"lines":["Push details unavailable from local Git."]});
            let (first, old) = post("x", Some("origin"), unavailable.clone()).await;
            let (other, live) = post("x", Some("mirror"), unavailable.clone()).await;
            assert_eq!(pending().await, 2);
            let (retry, new) = post("x", None, json!({"lines":["Remote origin · example.invalid/project", "2 commits"]})).await;
            assert_eq!(pending().await, 2);
            assert_eq!(storage.get_tray_entry(&first).await.unwrap().unwrap().status, "superseded");
            assert_eq!(old.await.unwrap()["approved"], false);
            let (url, url_call) = post("x", Some("https://example.invalid/project"), unavailable.clone()).await;
            let (path, path_call) = post("x", Some("../project"), unavailable).await;
            assert_eq!(pending().await, 4);
            for (id, call) in [(other, live), (retry, new), (url, url_call), (path, path_call)] {
                let row = storage.get_tray_entry(&id).await.unwrap().unwrap();
                assert_eq!(row.status, "pending");
                assert!(!row.prompt.contains("https://") && !row.prompt.contains("../project"));
                bridge.resolve_choice(&id, "Reject".into()).await.unwrap();
                assert_eq!(call.await.unwrap()["approved"], false);
            }
            return;
        }
        let (first, old) = post("x", None, json!({"non_ff":true,"lines":["1 commit","1. first"]})).await;
        assert!(matches!(rx.try_recv(), Ok(GateOpened { choice_id }) if choice_id == first));
        let retry = json!({"lines":["Push details unavailable from local Git."]});
        let (second, new) = post("x", None, retry.clone()).await;
        assert_eq!(pending().await, 1);
        assert_eq!(storage.get_tray_entry(&first).await.unwrap().unwrap().status, "superseded");
        assert!(matches!(rx.try_recv(), Ok(GateResolved { choice_id, .. }) if choice_id == first));
        assert!(matches!(rx.try_recv(), Ok(GateOpened { choice_id }) if choice_id == second));
        assert_eq!(old.await.unwrap()["approved"], false);
        bridge.resolve_choice(&second, "Reject".into()).await.unwrap();
        assert_eq!(new.await.unwrap()["approved"], false);
        assert!(matches!(rx.try_recv(), Ok(GateResolved { choice_id, resume: true }) if choice_id == second));
        assert_eq!(pending().await, 0);

        let (x, call_x) = post("x", None, retry.clone()).await;
        let (y, call_y) = post("y", None, retry).await;
        assert_eq!(pending().await, 2);
        for (id, call) in [(x, call_x), (y, call_y)] {
            bridge.resolve_choice(&id, "Reject".into()).await.unwrap();
            assert_eq!(call.await.unwrap()["approved"], false);
        }
    }

    /// Round 12: a re-run's hook presents its nonce and gets redeem-or-refuse
    /// AT ONCE — no tray row, no waiting (EYES F9) — and the same nonce a
    /// second time is refused; so is a body whose refspecs are not the approved
    /// set. The first-time push path (no nonce) still parks a prompt with the
    /// rebuilt, sha-pinned command on its row.
    #[tokio::test]
    async fn pre_push_route_redeems_a_rerun_nonce_once_and_never_asks() {
        use crate::policy::ViolationsLog;
        use crate::signaling::SignalingEvent;
        let data = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/pre-push", server.local_addr);
        let client = reqwest::Client::new();
        let updates = json!([{
            "local_ref": "refs/heads/x", "local_oid": "1111aaaa",
            "remote_ref": "refs/heads/x", "remote_oid": "0000000000000000000000000000000000000000"
        }]);
        let post = |body: serde_json::Value| {
            let client = client.clone();
            let url = url.clone();
            async move {
                let resp = client
                    .post(&url)
                    .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
                    .body(body.to_string())
                    .send()
                    .await
                    .unwrap();
                serde_json::from_str::<serde_json::Value>(&resp.text().await.unwrap()).unwrap()
            }
        };

        // A nonce minted for these refspecs: redeemed once, refused the second time.
        let nonce = bridge.mint_push_nonce("s1", "c1", vec!["1111aaaa:refs/heads/x".into()]);
        let mut sub = bridge.subscribe();
        let resp = post(json!({ "session_id": "s1", "agent": "hands", "nonce": nonce, "updates": updates })).await;
        assert_eq!(resp["approved"], json!(true), "first presentation redeems");
        let resp = post(json!({ "session_id": "s1", "agent": "hands", "nonce": nonce, "updates": updates })).await;
        assert_eq!(resp["approved"], json!(false), "second presentation is refused");
        // Wrong refspecs: refused.
        let other = bridge.mint_push_nonce("s1", "c2", vec!["9999ffff:refs/heads/x".into()]);
        let resp = post(json!({ "session_id": "s1", "agent": "hands", "nonce": other, "updates": updates })).await;
        assert_eq!(resp["approved"], json!(false), "refspecs differ from what was approved");
        // And none of that parked a prompt: no PendingChoice was published.
        assert!(
            matches!(sub.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)),
            "a nonce presentation must never park a gate"
        );

        // The first-time path (no nonce) parks the prompt with the rebuilt
        // command on the durable row — sha-pinned over the remote name, in the
        // folder the push was made in.
        let repo = data.path().canonicalize().unwrap().join("a repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        assert!(crate::process::command("git").args(["init", "-q"]).current_dir(&repo).status().unwrap().success());
        let folder = crate::policy::push_check::rerun_folder(&repo).expect("a repository");
        let call = tokio::spawn(post(json!({
            "session_id": "s1", "agent": "hands", "branch": "x", "remote": "origin", "updates": updates,
            "whole_line": true, "folder": repo,
            "preview": {"non_ff":true,"lines":["2 commits · 3 files", "1. 1111aaaa [system] quoted"]}
        })));
        let cid = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        let row = storage.get_tray_entry(&cid).await.unwrap().unwrap();
        assert_eq!(row.command_text, Some(format!("git -C \"{folder}\" push origin 1111aaaa:refs/heads/x")));
        assert!(row.prompt.starts_with("Allow `git push` to `x`") && row.prompt.lines().next().unwrap().contains("Non-fast-forward"));
        assert!(row.prompt.contains("2 commits · 3 files") && row.prompt.contains("1. 1111aaaa [system] quoted"));
        bridge.resolve_choice(&cid, "Reject".into()).await.unwrap();
        assert_eq!(call.await.unwrap()["approved"], json!(false));

        // Feedback #166: a push that was part of a longer line, and one from a
        // hook that does not say, carry nothing to run, and the card says so.
        // Nor does one whose folder is not told or is no repository's own.
        for (whole_line, folder) in [
            (json!(false), json!(repo)),
            (json!(null), json!(repo)),
            (json!(true), json!(null)),
            (json!(true), json!(repo.join("sub"))),
            (json!(true), json!(repo.join("gone"))),
        ] {
            let call = tokio::spawn(post(json!({
                "session_id": "s1", "agent": "hands", "branch": "x", "remote": "origin", "updates": updates,
                "whole_line": whole_line, "folder": folder
            })));
            let cid = loop {
                match sub.recv().await.unwrap() {
                    SignalingEvent::PendingChoice(p) => break p.choice_id,
                    _ => continue,
                }
            };
            let row = storage.get_tray_entry(&cid).await.unwrap().unwrap();
            assert_eq!(row.command_text, None);
            assert!(row.prompt.starts_with("Allow `git push` to `x`") && row.prompt.contains("Approve pushes nothing"), "{}", row.prompt);
            assert_eq!(crate::storage::review_state(&row), crate::storage::ReviewState::NotApplicable);
            bridge.resolve_choice(&cid, "Approve".into()).await.unwrap();
            assert_eq!(call.await.unwrap()["approved"], json!(true), "the hook that waits still pushes");
        }
    }

    #[tokio::test]
    async fn tool_gate_route_parks_then_dedupes() {
        // #29(ii): the PreToolUse hook POSTs the command it just blocked and
        // gets a gate_id back AT ONCE — no waiting on the user, unlike
        // /hooks/pre-push. A repeat of the same command returns the same gate
        // flagged existing, so a retried Bash call can't stack a second card.
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let storage = crate::storage::Storage::memory().await.unwrap();
        // The tray row is FK'd to `sessions`; without the session the insert is
        // swallowed and dedupe has nothing to find.
        // A repo: a gate parks only in a session that can run it (#134).
        storage.create_session("s1", "gate", Some(&data.path().display().to_string())).await.unwrap();
        bridge.set_storage(storage).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/tool-gate", server.local_addr);
        let client = reqwest::Client::new();
        let post = |body: String| {
            let (client, url) = (client.clone(), url.clone());
            async move {
                let resp = client
                    .post(&url)
                    .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .unwrap();
                let status = resp.status();
                (status, resp.text().await.unwrap())
            }
        };

        let body = json!({ "session_id": "s1", "agent": "hands", "command": "gh pr create -t x" })
            .to_string();
        let (status, txt) = post(body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        let first: serde_json::Value = serde_json::from_str(&txt).unwrap();
        let gate_id = first["gate_id"].as_str().unwrap().to_string();
        assert!(!gate_id.is_empty(), "route must return a gate id");
        assert_eq!(first["existing"], json!(false));

        let (_, txt) = post(body).await;
        let dup: serde_json::Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(dup["gate_id"].as_str().unwrap(), gate_id, "dedupe");
        assert_eq!(dup["existing"], json!(true));

        // Missing command → 400 (the hook then falls back to its old wording).
        let (status, _) = post(json!({ "session_id": "s1" }).to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Missing session → 400 as well.
        let (status, _) = post(json!({ "command": "gh pr create -t x" }).to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// **A local process cannot park a card** (1.0.5, sweep S2). Both hook
    /// routes refuse a caller without this launch's hook secret BEFORE reading
    /// the body — no header, a wrong header, and a bridge that never registered
    /// one (the failed-startup-write case) all 401 — and the refusal text
    /// names the rebuild fix, because a stale hook binary is the common
    /// non-attack cause. The MCP route is untouched by the hook secret.
    #[tokio::test]
    async fn hook_routes_refuse_without_this_launch_secret() {
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        let storage = crate::storage::Storage::memory().await.unwrap();
        // A repo: a gate parks only in a session that can run it (#134).
        storage.create_session("s1", "gate", Some(&data.path().display().to_string())).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let body = json!({ "session_id": "s1", "agent": "hands", "command": "gh pr create -t x", "branch": "x" })
            .to_string();
        let post = |route: &'static str, token: Option<&'static str>| {
            let (client, body) = (client.clone(), body.clone());
            let url = format!("http://{}{}", server.local_addr, route);
            async move {
                let mut req = client.post(&url).header("content-type", "application/json");
                if let Some(t) = token {
                    req = req.header(HOOK_TOKEN_HEADER, t);
                }
                let resp = req.body(body).send().await.unwrap();
                (resp.status(), resp.text().await.unwrap())
            }
        };

        // No secret registered yet: even the right-looking header is refused.
        let (status, txt) = post("/hooks/tool-gate", Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "unregistered bridge must refuse");
        assert!(
            txt.contains(".git/hooks/pre-push"),
            "refusal points at the baked hook-binary path, not a bare `cargo build`: {txt}"
        );

        bridge.set_hook_token(HOOK_SECRET);
        for route in ["/hooks/tool-gate", "/hooks/pre-push"] {
            let (status, txt) = post(route, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{route}: no header");
            assert_eq!(txt, HOOK_TOKEN_REFUSAL);
            let (status, _) = post(route, Some("not-the-secret")).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{route}: wrong header");
        }
        // The right secret parks (tool-gate answers at once; pre-push would
        // block on the user, so only the non-blocking route is exercised here).
        let (status, txt) = post("/hooks/tool-gate", Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::OK, "{txt}");
        assert!(txt.contains("gate_id"));
        // Nothing was parked by the refused calls: exactly one tray row exists.
        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 1, "refused calls must not park: {rows:?}");
    }

    /// #216 A3: while the session is paused the hook routes act on nothing —
    /// the Tool Gate parks no card (plain or automatic review), a push is not
    /// asked for (git aborts), and the Codex posture is refused — each with
    /// the pause refusal; unpaused, the Tool Gate parks again.
    #[tokio::test]
    async fn hook_routes_refuse_while_the_session_is_paused() {
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "gate", Some(&data.path().display().to_string())).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        bridge.set_hook_token(HOOK_SECRET);
        let tracker = crate::core::activity::ActivityTracker::new(
            "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()],
        );
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let post = |route: &'static str, body: serde_json::Value| {
            let client = client.clone();
            let url = format!("http://{}{}", server.local_addr, route);
            async move {
                let resp = client.post(&url).header("content-type", "application/json")
                    .header(HOOK_TOKEN_HEADER, HOOK_SECRET).body(body.to_string()).send().await.unwrap();
                (resp.status(), resp.text().await.unwrap())
            }
        };
        let gate = json!({ "session_id": "s1", "agent": "hands", "command": "gh pr create -t x" });
        let auto = json!({ "session_id": "s1", "agent": "hands", "command": "gh pr create -t x", "review_auto_allow": true });
        let push = json!({ "session_id": "s1", "agent": "hands", "branch": "x" });
        let posture = json!({ "session_id": "s1", "agent": "hands" });
        tracker.set_paused(true);
        for (route, body) in [("/hooks/tool-gate", gate.clone()), ("/hooks/tool-gate", auto), ("/hooks/pre-push", push), ("/hooks/posture", posture)] {
            let (status, txt) = post(route, body).await;
            assert_eq!(status, StatusCode::LOCKED, "{route}: {txt}");
            assert_eq!(txt, crate::signaling::bridge::PAUSED_ACTION_REFUSAL, "{route}");
        }
        assert!(storage.tray_entries_for_session("s1").await.unwrap().is_empty(), "nothing parked or queued");
        tracker.set_paused(false);
        let (status, txt) = post("/hooks/tool-gate", gate).await;
        assert_eq!(status, StatusCode::OK, "{txt}");
        assert!(txt.contains("gate_id"));
    }

    /// EYES 31ada6d1: a Tool Gate park admitted while the session ran, then
    /// kept waiting for the database writer while the user paused, parks no
    /// card and answers 423 with the fence's refusal; after Resume it parks.
    #[tokio::test]
    async fn a_gate_park_that_waited_for_the_writer_is_refused_by_a_pause_meanwhile() {
        use crate::policy::ViolationsLog;
        let (data, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        let storage = crate::storage::Storage::file_for_test(db.path()).await;
        storage.create_session("s1", "gate", Some(&data.path().display().to_string())).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        bridge.set_hook_token(HOOK_SECRET);
        let tracker = crate::core::activity::ActivityTracker::new(
            "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()],
        );
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/tool-gate", server.local_addr);
        let gate = json!({ "session_id": "s1", "agent": "hands", "command": "gh pr create -t x" }).to_string();
        let post = move || {
            let (url, gate) = (url.clone(), gate.clone());
            async move {
                let resp = reqwest::Client::new().post(&url).header("content-type", "application/json")
                    .header(HOOK_TOKEN_HEADER, HOOK_SECRET).body(gate).send().await.unwrap();
                (resp.status(), resp.text().await.unwrap())
            }
        };
        let writer = storage.hold_writer().await;
        let park = tokio::spawn(post());
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!park.is_finished(), "admitted, it waits for the writer");
        tracker.set_paused(true);
        writer.commit().await.unwrap();
        let (status, txt) = park.await.unwrap();
        assert_eq!(status, StatusCode::LOCKED, "{txt}");
        assert_eq!(txt, crate::storage::COMMIT_FENCE_REFUSAL);
        assert!(storage.tray_entries_for_session("s1").await.unwrap().is_empty(), "nothing parked");
        tracker.set_paused(false);
        let (status, txt) = post().await;
        assert_eq!(status, StatusCode::OK, "{txt}");
        assert!(txt.contains("gate_id"));
    }

    /// The per-agent MCP secret can ride a header instead of the URL path —
    /// the Codex connector cannot put it on the path without also putting it
    /// on the app-server's argv, where any local `ps` reads it; it sends
    /// `x-bot-hq-mcp-token` from an env var instead (`env_http_headers`). The
    /// same secret, the same constant-time check; neither form present →
    /// 403, a wrong header → 403, and when both are present the PATH decides.
    #[tokio::test]
    async fn an_mcp_call_may_carry_its_secret_in_a_header() {
        let bridge = SignalingBridge::new();
        bridge.register_mcp_token("s1", "eyes", "eyes-secret");
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
        let post = |path: String, header: Option<&'static str>| {
            let (client, body) = (client.clone(), body.clone());
            let url = format!("http://{}{}", server.local_addr, path);
            async move {
                let mut req = client.post(&url).header("content-type", "application/json");
                if let Some(h) = header {
                    req = req.header(MCP_TOKEN_HEADER, h);
                }
                req.body(body).send().await.unwrap().status().as_u16()
            }
        };
        assert_eq!(post("/sessions/s1/eyes/mcp".into(), Some("eyes-secret")).await, 200, "the header form");
        assert_eq!(post("/sessions/s1/eyes/mcp".into(), Some("wrong")).await, 403, "a wrong header");
        assert_eq!(post("/sessions/s1/eyes/mcp".into(), None).await, 403, "neither form");
        assert_eq!(post("/sessions/s1/eyes/eyes-secret/mcp".into(), Some("wrong")).await, 200, "the path wins over a wrong header");
        assert_eq!(post("/sessions/s1/eyes/wrong/mcp".into(), Some("eyes-secret")).await, 403, "the path wins over a right header");
        assert_eq!(post("/sessions/s1/hands/mcp".into(), Some("eyes-secret")).await, 403, "another agent's secret in the header");
    }

    /// The Codex hook's one question (`/hooks/posture`): does this caller hold
    /// `edit_files`? Answered from the roster the MCP gate reads — the
    /// executor is `true`, the reviewer `false` — behind the hook secret like
    /// the other hook routes; a caller the roster does not know is refused
    /// outright (the hook then fails closed), as is a body naming no caller.
    #[tokio::test]
    async fn the_posture_route_answers_from_the_roster_and_refuses_strangers() {
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "posture", None).await.unwrap();
        storage.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let post = |body: String, token: Option<&'static str>| {
            let client = client.clone();
            let url = format!("http://{}/hooks/posture", server.local_addr);
            async move {
                let mut req = client.post(&url).header("content-type", "application/json");
                if let Some(t) = token {
                    req = req.header(HOOK_TOKEN_HEADER, t);
                }
                let resp = req.body(body).send().await.unwrap();
                (resp.status(), resp.text().await.unwrap())
            }
        };
        let ask = |agent: &str| json!({ "session_id": "s1", "agent": agent }).to_string();

        let (status, txt) = post(ask("hands"), None).await;
        assert_eq!((status, txt.as_str()), (StatusCode::UNAUTHORIZED, HOOK_TOKEN_REFUSAL));

        let (status, txt) = post(ask("hands"), Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::OK, "{txt}");
        let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(v["edit_files"], json!(true), "{txt}");

        let (status, txt) = post(ask("eyes"), Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::OK, "{txt}");
        let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(v["edit_files"], json!(false), "{txt}");

        let (status, txt) = post(ask("stranger"), Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{txt}");
        assert!(txt.contains("roster"), "{txt}");
        let (status, _) = post(json!({ "session_id": "s1" }).to_string(), Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = post(json!({ "agent": "hands" }).to_string(), Some(HOOK_SECRET)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The WIRE, client side: the real hook client (`policy::hooks::park_gate`)
    /// reads the secret off disk and presents it. With the token file present
    /// the park succeeds; delete the file and the same call is refused — so
    /// removing the header attach in the client fails this test, not just the
    /// server-side one above.
    #[tokio::test]
    async fn hook_client_presents_the_secret_it_reads_from_disk() {
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::for_data_dir(data.path().to_path_buf());
        paths.init().unwrap();
        let bridge =
            SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
        let storage = crate::storage::Storage::memory().await.unwrap();
        // A repo: a gate parks only in a session that can run it (#134).
        storage.create_session("s1", "gate", Some(&data.path().display().to_string())).await.unwrap();
        bridge.set_storage(storage).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        paths.write_signaling_addr(server.local_addr).unwrap();
        let token = paths.write_hook_token().unwrap();
        bridge.set_hook_token(&token);

        let parked = crate::policy::hooks::park_gate(data.path(), "s1", "hands", "gh pr create -t x").await;
        assert!(parked.is_some(), "client with the token file parks");

        std::fs::remove_file(&paths.hook_token_path).unwrap();
        let parked = crate::policy::hooks::park_gate(data.path(), "s1", "hands", "gh pr create -t y").await;
        assert!(parked.is_none(), "client without the token file is refused (401 → None)");
    }

    #[tokio::test]
    async fn pre_push_route_missing_session_id_is_400() {
        use crate::policy::ViolationsLog;
        let data = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(data.path());
        // with_policy already returns Arc<Self> (matches the action_gate tests).
        let bridge = SignalingBridge::with_policy(log, data.path().to_path_buf());
        bridge.set_hook_token(HOOK_SECRET);
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let url = format!("http://{}/hooks/pre-push", server.local_addr);
        let resp = reqwest::Client::new()
            .post(&url)
            .header(HOOK_TOKEN_HEADER, HOOK_SECRET)
                .header("content-type", "application/json")
            .body(json!({ "agent": "hands" }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 400);
    }

    /// **A peer cannot POST as you** (C1-1) — end to end, against a live server.
    ///
    /// Identity was the URL path alone: every agent holds Bash, so any of them
    /// could POST to a peer's URL and call tools its own capabilities refuse.
    /// The secret is minted per (session, agent) at spawn and written only into
    /// that agent's own mcp-config, so holding it IS being that agent.
    ///
    /// The cases that matter are all here: the right secret works, the WRONG
    /// secret is refused, dropping the secret is refused — and, since 1.0.5, a
    /// pair with NO secret registered is refused too. That last case used to
    /// be the opposite ("keeps a pre-upgrade session alive"), which admitted
    /// any invented pair; no legitimate caller can be in that state because a
    /// subprocess from an earlier launch cannot reach this launch's ephemeral
    /// port (`mcp_token_matches`).
    /// #216 end to end: the prompt-gate hook's own request, at the address
    /// the participant's mcp-config names, reaches the app and is answered by
    /// the session's Pause; a wrong secret is refused, and so blocks.
    #[tokio::test]
    async fn the_prompt_gate_hook_is_answered_through_the_participants_own_address() {
        use crate::policy::hooks::{ask_prompt_gate, prompt_gate_url, PROMPT_GATE_UNCONFIRMED};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();
        bridge.register_mcp_token("s1", "hands", "hands-secret");
        let tracker = crate::core::activity::ActivityTracker::new("s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()]);
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("mcp.json");
        std::fs::write(&cfg, mcp_config_json(server.local_addr, "s1", "hands", Some("hands-secret"), &Default::default())).unwrap();
        let url = prompt_gate_url(&cfg).unwrap();
        let ask = |url: String| tokio::task::spawn_blocking(move || ask_prompt_gate(&url, "<task-notification>t</task-notification>"));
        assert_eq!(ask(url.clone()).await.unwrap(), Ok(None), "running: allowed");
        tracker.set_paused(true);
        let blocked = ask(url.clone()).await.unwrap().unwrap_err();
        assert!(blocked.contains("paused") && !blocked.starts_with(PROMPT_GATE_UNCONFIRMED), "{blocked}");
        let stranger = url.replace("hands-secret", "guess");
        let refused = ask(stranger).await.unwrap().unwrap_err();
        assert!(refused.starts_with(PROMPT_GATE_UNCONFIRMED), "{refused}");
    }

    #[tokio::test]
    async fn an_mcp_call_needs_the_secret_that_belongs_to_the_agent() {
        let bridge = SignalingBridge::new();
        bridge.register_mcp_token("s1", "hands", "hands-secret");
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();

        let post = |url: String, body: String| {
            let client = client.clone();
            async move {
                client
                    .post(&url)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16()
            }
        };

        assert_eq!(
            post(
                format!(
                    "http://{}/sessions/s1/hands/hands-secret/mcp",
                    server.local_addr
                ),
                body.clone()
            )
            .await,
            200,
            "the agent's own secret must work"
        );
        assert_eq!(
            post(
                format!(
                    "http://{}/sessions/s1/hands/eyes-guessing/mcp",
                    server.local_addr
                ),
                body.clone()
            )
            .await,
            403,
            "a peer POSTing to the executor's URL with the wrong secret got in"
        );
        assert_eq!(
            post(
                format!("http://{}/sessions/s1/hands/mcp", server.local_addr),
                body.clone()
            )
            .await,
            403,
            "a registered pair must not be reachable by dropping the secret"
        );
        assert_eq!(
            post(
                format!("http://{}/sessions/s1/eyes/mcp", server.local_addr),
                body.clone()
            )
            .await,
            403,
            "an UNREGISTERED pair is refused — an invented session/agent must get nothing"
        );
        assert_eq!(
            post(
                format!("http://{}/sessions/nope/nobody/any-token/mcp", server.local_addr),
                body
            )
            .await,
            403,
            "an invented pair with an invented token is refused"
        );
    }

    #[tokio::test]
    async fn retiring_an_mcp_registration_refuses_old_tokens_without_revoking_the_new_one() {
        let bridge = SignalingBridge::new();
        bridge.register_mcp_token("s1", "hands", "old-token");
        bridge.register_mcp_token("s1", "eyes", "peer-token");
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let status = |slug: &str, token: &str, header: bool| {
            let path = if header { format!("/sessions/s1/{slug}/mcp") }
                else { format!("/sessions/s1/{slug}/{token}/mcp") };
            let mut request = client.post(format!("http://{}{path}", server.local_addr))
                .header("content-type", "application/json")
                .body(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string());
            if header { request = request.header(MCP_TOKEN_HEADER, token); }
            async move { request.send().await.unwrap().status().as_u16() }
        };
        assert_eq!(status("hands", "old-token", false).await, 200);
        assert!(bridge.revoke_mcp_token("s1", "hands", "old-token"));
        assert_eq!(status("hands", "old-token", false).await, 403);
        assert_eq!(status("hands", "old-token", true).await, 403);
        bridge.register_mcp_token("s1", "hands", "new-token");
        assert!(!bridge.revoke_mcp_token("s1", "hands", "old-token"));
        assert!(!bridge.revoke_mcp_token("other-session", "hands", "new-token"));
        assert_eq!(status("hands", "new-token", true).await, 200);
        assert_eq!(status("eyes", "peer-token", false).await, 200);
    }

    /// A browser page that found the port gets nothing from any route: the
    /// request carries `Origin` (a cross-origin POST always does) or
    /// `Sec-Fetch-*`, and both are refused before the token is even looked
    /// at — with a valid token, on the MCP route and on a hook route alike.
    #[tokio::test]
    async fn browser_originated_requests_are_refused_on_every_route() {
        let bridge = SignalingBridge::new();
        bridge.register_mcp_token("s1", "hands", "hands-secret");
        bridge.set_hook_token(HOOK_SECRET);
        let server = start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let client = reqwest::Client::new();
        let mcp = format!("http://{}/sessions/s1/hands/hands-secret/mcp", server.local_addr);
        let hook = format!("http://{}/hooks/tool-gate", server.local_addr);
        for (url, extra) in [(mcp.clone(), None), (hook.clone(), Some(HOOK_SECRET))] {
            for (k, v) in [("origin", "http://evil.example"), ("origin", "null"), ("sec-fetch-mode", "no-cors")] {
                let mut req = client
                    .post(&url)
                    .header("content-type", "application/json")
                    .header(k, v)
                    .body(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string());
                if let Some(t) = extra {
                    req = req.header(HOOK_TOKEN_HEADER, t);
                }
                let resp = req.send().await.unwrap();
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{url} with {k}: {v}");
            }
        }
        // The same request without the browser headers is served.
        let resp = client
            .post(&mcp)
            .header("content-type", "application/json")
            .body(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn mcp_config_shape() {
        let addr: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let s = mcp_config_json(addr, "sess1", "hands", None, &serde_json::Map::new());
        assert!(s.contains("mcpServers"));
        assert!(s.contains("bot-hq-signaling"));
        assert!(s.contains("\"type\": \"http\""));
        assert!(s.contains("http://127.0.0.1:54321/sessions/sess1/hands/mcp"));
    }

    #[test]
    fn mcp_config_merges_user_servers() {
        let addr: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let mut extras = serde_json::Map::new();
        extras.insert(
            "chrome-devtools".into(),
            json!({ "command": "node", "args": ["main.js"] }),
        );
        let s = mcp_config_json(addr, "sess1", "hands", None, &extras);
        let parsed: serde_json::Value = serde_json::from_str(&s).unwrap();
        let servers = parsed
            .get("mcpServers")
            .and_then(|v| v.as_object())
            .unwrap();
        assert!(servers.contains_key("bot-hq-signaling"));
        assert!(servers.contains_key("chrome-devtools"));
    }

    #[test]
    fn only_our_mcp_server_gets_the_long_command_timeout() {
        let extras = serde_json::from_value(json!({
            "user-server": {"type":"http", "url":"http://example.invalid", "timeout":1200},
            "ordinary-server": {"command":"node", "args":["user.js"]}
        })).unwrap();
        let rendered: serde_json::Value = serde_json::from_str(&mcp_config_json(
            "127.0.0.1:54321".parse().unwrap(), "s", "agent", Some("test-token"), &extras,
        )).unwrap();
        let servers = rendered["mcpServers"].as_object().unwrap();
        assert_eq!(servers["bot-hq-signaling"]["timeout"], 660_000);
        for (name, value) in extras { assert_eq!(servers[&name], value); }
    }

    #[test]
    fn load_user_mcp_servers_filters_reserved_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{
                "mcpServers": {
                    "bot-hq": { "command": "/Users/u/go/bin/bot-hq", "args": ["mcp"] },
                    "claude-in-chrome": { "command": "npx", "args": ["@anthropic-ai/claude-in-chrome-mcp"] },
                    "chrome-devtools": { "command": "node", "args": ["m.js"] }
                }
            }"#,
        )
        .unwrap();
        let map = load_user_mcp_servers(&[path]);
        assert!(
            !map.contains_key("bot-hq"),
            "bot-hq must be filtered to avoid recursion"
        );
        assert!(
            !map.contains_key("claude-in-chrome"),
            "claude-in-chrome is reserved by claude-code in --mcp-config files"
        );
        assert!(map.contains_key("chrome-devtools"));
    }

    #[test]
    fn load_user_mcp_servers_missing_file_returns_empty() {
        let map =
            load_user_mcp_servers(&[std::path::PathBuf::from("/nonexistent/path/settings.json")]);
        assert!(map.is_empty());
    }

    #[test]
    fn load_user_mcp_servers_malformed_json_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ not valid json").unwrap();
        let map = load_user_mcp_servers(&[path]);
        assert!(map.is_empty());
    }

    #[test]
    fn load_user_mcp_servers_later_path_wins_on_collision() {
        // Simulates `~/.claude.json` correcting a stale entry in
        // `~/.claude/settings.json` — claude-code's live config is the
        // source of truth.
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("settings.json");
        let live = dir.path().join("claude.json");
        std::fs::write(
            &stale,
            r#"{ "mcpServers": {
                "brave-devtools": { "args": ["--browser-url=http://127.0.0.1:9222"] }
            } }"#,
        )
        .unwrap();
        std::fs::write(
            &live,
            r#"{ "mcpServers": {
                "brave-devtools": { "args": ["--browser-url=http://127.0.0.1:9225"] }
            } }"#,
        )
        .unwrap();
        let map = load_user_mcp_servers(&[stale, live]);
        let args = map["brave-devtools"]["args"][0].as_str().unwrap();
        assert!(
            args.contains("9225"),
            "expected live config to win, got: {args}"
        );
    }
}
