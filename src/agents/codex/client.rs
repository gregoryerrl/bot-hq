//! A JSON-RPC client over the app-server's stdio: newline-delimited JSON,
//! `"jsonrpc"` omitted on the wire (as Codex writes it), three message
//! shapes — a RESPONSE to one of our requests (`id` + `result`/`error`), a
//! NOTIFICATION (`method`, no `id`), and a SERVER REQUEST (`id` + `method`),
//! which the server waits on: an unanswered one hangs the turn, and the ring
//! with it (plan-eyes G4). So every server request is answered here, at once,
//! by [`answer_server_request`] — approvals declined, a user-input request
//! redirected at `ask_user_choice`, anything unknown refused with `-32601` —
//! and reported to the driver as a notification-shaped event so the
//! transcript shows it happened.
//!
//! One caller must not be answered for like that: an owner that puts such
//! requests to its user. It brings its own handler AND its own answer for
//! whatever the handler did not answer
//! ([`CodexClient::start_with_concurrent_handler_and_failure`]); for it,
//! [`answer_server_request`] is never called.
//!
//! The incoming stream is UNBOUNDED on purpose (EYES 4295ae7d): the reader
//! task routes responses AND notifications in order, so a reader blocked on
//! a full notification channel while the driver awaits a response is a
//! deadlock that only the request timeout ends — with the response lost and
//! a page of unknown fate. Memory is bounded by what one turn streams, and
//! the driver opts out of the delta notifications it never reads.
//!
//! Generic over the streams so the tests drive it through `tokio::io::duplex`
//! without a child process; the driver hands it the child's stdout/stdin.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// One line from the server that was not a response to us.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

/// A server request the client answered, reported for the transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct AnsweredRequest {
    pub method: String,
    pub params: Value,
    pub answer: ServerAnswer,
}

/// What a server request was answered with.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerAnswer {
    Result(Value),
    Error { code: i64, message: String },
}

/// A connector-owned handler, never supplied by the model. Managed helpers
/// use it for their bounded repository reads; ordinary participants use None.
pub type ServerRequestHandler = Arc<dyn Fn(&str, &Value) -> Option<ServerAnswer> + Send + Sync>;

/// What answers a server request its handler did not answer: the handler
/// returned `None`, panicked, or its worker failed. Connector-owned, like the
/// handler ([`CodexClient::start_with_concurrent_handler_and_failure`]).
pub type FailureAnswer = Arc<dyn Fn(&str, &Value) -> ServerAnswer + Send + Sync>;

/// Everything the server sends that the driver reads, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Notification(Notification),
    Answered(AnsweredRequest),
    /// The stream ended (the child exited or closed stdout).
    Closed,
}

/// A response's error half.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

/// Why a request produced no result — the three are not the same fact: the
/// server REFUSED (its error), the server is GONE, or nothing was heard in
/// time (the outcome is UNKNOWN: the server may have applied the request).
#[derive(Debug, Clone, PartialEq)]
pub enum RequestFailure {
    Rpc { method: String, error: RpcError },
    Closed { method: String },
    Timeout { method: String, after: Duration },
}

impl std::fmt::Display for RequestFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc { method, error } => write!(f, "{method}: {error}"),
            Self::Closed { method } => write!(f, "{method}: the app-server stream closed before it answered"),
            Self::Timeout { method, after } => write!(f, "{method}: no answer from the app-server within {after:?}"),
        }
    }
}

impl std::error::Error for RequestFailure {}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// The client: one writer, one reader task, the pending-response map.
pub struct CodexClient {
    out_tx: mpsc::Sender<String>,
    pending: Pending,
    next_id: AtomicU64,
    /// How long a request may wait for its response.
    pub timeout: Duration,
}

/// The text the model reads when it asks the user something through Codex's
/// own channel, which bot-hq does not surface.
pub const REQUEST_USER_INPUT_REDIRECT: &str =
    "Interactive questions are not available in this harness. Use the `ask_user_choice` MCP tool \
     to ask the user; it parks the question and the answer arrives as a message.";

/// The answer for a server request, by method (G4). Approvals are declined
/// (the posture never asks for them: `approval_policy never`), permissions
/// are granted nothing, a user-input request gets the redirect text as the
/// answer to each of its questions, and every other method — token refresh,
/// attestation, forms, elicitation, anything newer than this build — is
/// refused with `-32601`.
pub fn answer_server_request(method: &str, params: &Value) -> ServerAnswer {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            ServerAnswer::Result(json!({ "decision": "decline" }))
        }
        "item/permissions/requestApproval" => {
            ServerAnswer::Result(json!({ "permissions": [], "scope": "turn" }))
        }
        "item/tool/requestUserInput" => {
            // One answer per question, keyed by the question's id, each the
            // redirect text; the model sees them as the user's reply.
            let answers: serde_json::Map<String, Value> = params
                .get("questions")
                .and_then(|q| q.as_array())
                .map(|qs| {
                    qs.iter()
                        .filter_map(|q| q.get("id").and_then(|id| id.as_str()))
                        .map(|id| (id.to_string(), json!({ "answers": [REQUEST_USER_INPUT_REDIRECT] })))
                        .collect()
                })
                .unwrap_or_default();
            ServerAnswer::Result(json!({ "answers": answers }))
        }
        _ => ServerAnswer::Error {
            code: -32601,
            message: format!("bot-hq does not answer {method}"),
        },
    }
}

/// What answers a server request that no handler answered.
#[derive(Clone)]
enum Fallback {
    /// [`answer_server_request`], called where it always was: what the three
    /// older constructors do.
    Legacy,
    /// The owner's own answer, and never that function's.
    Owner(FailureAnswer),
}

impl Fallback {
    async fn answer(&self, method: &str, params: &Value) -> ServerAnswer {
        match self {
            Self::Legacy => answer_server_request(method, params),
            Self::Owner(on_failure) => {
                // In a worker of its own, like the handler: it may write
                // something down. If it fails too, the request is still
                // answered, with an error of this client's own.
                let (on_failure, m, p) = (Arc::clone(on_failure), method.to_string(), params.clone());
                tokio::task::spawn_blocking(move || on_failure(&m, &p))
                    .await
                    .unwrap_or_else(|_| ServerAnswer::Error { code: -32603, message: format!("the host could not answer {method}") })
            }
        }
    }
}

/// The reply line to server request `id`.
fn reply_line(id: &Value, answer: &ServerAnswer) -> String {
    match answer {
        ServerAnswer::Result(r) => json!({ "id": id, "result": r }),
        ServerAnswer::Error { code, message } => json!({ "id": id, "error": { "code": code, "message": message } }),
    }
    .to_string()
}

impl CodexClient {
    /// Wire a client onto `reader` (the server's stdout) and `writer` (its
    /// stdin). Returns the client and the stream of everything the server
    /// sends that is not a response.
    pub fn start<R, W>(reader: R, writer: W) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_with_handler(reader, writer, None)
    }

    pub fn start_with_handler<R, W>(reader: R, writer: W, handler: Option<ServerRequestHandler>) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_inner(reader, writer, handler, false, Fallback::Legacy)
    }

    /// [`Self::start_with_handler`], but each server request the handler
    /// takes is answered in its own task, so the reader keeps routing while
    /// it runs (the meeting, slice 1b H). A tool that waits on the network
    /// would otherwise hold back every response and notification behind it:
    /// a typed question's `turn/steer`, the Stop note's `appendText`, the
    /// observed end of a `turn/interrupt` — each bounded in seconds. Its
    /// `Incoming::Answered` may then arrive after later notifications.
    pub fn start_with_concurrent_handler<R, W>(reader: R, writer: W, handler: ServerRequestHandler) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_inner(reader, writer, Some(handler), true, Fallback::Legacy)
    }

    /// [`Self::start_with_concurrent_handler`], for an owner that answers
    /// every server request itself, and in whose name nothing may be
    /// answered by [`answer_server_request`]: that function declines an
    /// approval, grants no permission and answers a question put to the user
    /// with a text of its own. When `handler` returns `None`, panics, or its
    /// worker fails, `on_failure` gives the answer instead.
    pub fn start_with_concurrent_handler_and_failure<R, W>(reader: R, writer: W, handler: ServerRequestHandler, on_failure: FailureAnswer) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_inner(reader, writer, Some(handler), true, Fallback::Owner(on_failure))
    }

    fn start_inner<R, W>(reader: R, writer: W, handler: Option<ServerRequestHandler>, concurrent: bool, fallback: Fallback) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Incoming>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

        // Writer: one line per message, flushed.
        tokio::spawn(async move {
            let mut writer = writer;
            while let Some(line) = out_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if writer.write_all(b"\n").await.is_err() {
                    break;
                }
                if writer.flush().await.is_err() {
                    break;
                }
            }
        });

        // Reader: route each line.
        let reader_pending = Arc::clone(&pending);
        let reader_out = out_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            loop {
                let line = match lines.next_line().await {
                    Ok(Some(l)) => l,
                    Ok(None) | Err(_) => break,
                };
                if line.trim().is_empty() {
                    continue;
                }
                let v: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::debug!(%e, line = %line.chars().take(200).collect::<String>(), "codex: unparseable line");
                        continue;
                    }
                };
                let id = v.get("id").cloned();
                let method = v.get("method").and_then(|m| m.as_str()).map(str::to_string);
                match (id, method) {
                    // A response to one of ours.
                    (Some(id), None) => {
                        let Some(id) = id.as_u64() else { continue };
                        let waiter = reader_pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                        if let Some(tx) = waiter {
                            let outcome = match v.get("error") {
                                Some(err) => Err(RpcError {
                                    code: err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1),
                                    message: err
                                        .get("message")
                                        .and_then(|m| m.as_str())
                                        .unwrap_or("unknown error")
                                        .to_string(),
                                }),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(outcome);
                        }
                    }
                    // A server request the handler answers in its own task.
                    (Some(id), Some(method)) if concurrent && handler.is_some() => {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        let handler = handler.clone().expect("checked");
                        let (out, events, fallback) = (reader_out.clone(), in_tx.clone(), fallback.clone());
                        tokio::spawn(async move {
                            let (m, p) = (method.clone(), params.clone());
                            let handled = tokio::task::spawn_blocking(move || handler(&m, &p)).await.ok().flatten();
                            let answer = match handled {
                                Some(answer) => answer,
                                None => fallback.answer(&method, &params).await,
                            };
                            let _ = out.send(reply_line(&id, &answer)).await;
                            let _ = events.send(Incoming::Answered(AnsweredRequest { method, params, answer }));
                        });
                    }
                    // A server request: answer it, then report it.
                    (Some(id), Some(method)) => {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        let handled = if let Some(handler) = handler.clone() {
                            let method = method.clone(); let params = params.clone();
                            tokio::task::spawn_blocking(move || handler(&method, &params)).await.ok().flatten()
                        } else { None };
                        let answer = match handled {
                            Some(answer) => answer,
                            None => fallback.answer(&method, &params).await,
                        };
                        let _ = reader_out.send(reply_line(&id, &answer)).await;
                        if in_tx.send(Incoming::Answered(AnsweredRequest { method, params, answer })).is_err() {
                            break;
                        }
                    }
                    // A notification.
                    (None, Some(method)) => {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        if in_tx.send(Incoming::Notification(Notification { method, params })).is_err() {
                            break;
                        }
                    }
                    (None, None) => {}
                }
            }
            // The stream ended: drop every waiter (its request then fails as
            // `Closed`, which is what happened — not a server error), and
            // tell the driver.
            reader_pending.lock().unwrap_or_else(|p| p.into_inner()).clear();
            let _ = in_tx.send(Incoming::Closed);
        });

        (
            Self { out_tx, pending, next_id: AtomicU64::new(1), timeout: Duration::from_secs(60) },
            in_rx,
        )
    }

    /// Send a request and wait for its response (or the timeout).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RequestFailure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, tx);
        let line = json!({ "id": id, "method": method, "params": params }).to_string();
        if self.out_tx.send(line).await.is_err() {
            self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            return Err(RequestFailure::Closed { method: method.to_string() });
        }
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(error))) => Err(RequestFailure::Rpc { method: method.to_string(), error }),
            Ok(Err(_)) => Err(RequestFailure::Closed { method: method.to_string() }),
            Err(_) => {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                Err(RequestFailure::Timeout { method: method.to_string(), after: self.timeout })
            }
        }
    }

    /// Send a notification (no response expected).
    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let line = json!({ "method": method, "params": params }).to_string();
        self.out_tx
            .send(line)
            .await
            .map_err(|_| anyhow!("{method}: the app-server's stdin is closed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake server end of a duplex pair: reads what the client wrote,
    /// writes lines at it.
    struct FakeServer {
        lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    }

    fn pair() -> (CodexClient, mpsc::UnboundedReceiver<Incoming>, FakeServer) {
        let (client_side, server_side) = tokio::io::duplex(1 << 16);
        let (c_read, c_write) = tokio::io::split(client_side);
        let (s_read, s_write) = tokio::io::split(server_side);
        let (client, incoming) = CodexClient::start(c_read, c_write);
        let server = FakeServer { lines: BufReader::new(s_read).lines(), writer: s_write };
        (client, incoming, server)
    }

    impl FakeServer {
        async fn read(&mut self) -> Value {
            let line = self.lines.next_line().await.unwrap().expect("a line from the client");
            serde_json::from_str(&line).unwrap()
        }
        async fn write(&mut self, v: Value) {
            self.writer.write_all(format!("{v}\n").as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_request_is_answered_by_id_and_an_error_is_an_err() {
        let (client, _incoming, mut server) = pair();
        let ask = tokio::spawn(async move { client.request("thread/start", json!({"model": "gpt-6-astra"})).await });
        let req = server.read().await;
        assert_eq!(req["method"], "thread/start");
        assert_eq!(req["params"]["model"], "gpt-6-astra");
        assert!(req.get("jsonrpc").is_none(), "the header is omitted on the wire, as Codex writes it");
        let id = req["id"].as_u64().unwrap();
        // An unrelated response first: ignored, not confused with ours.
        server.write(json!({"id": id + 100, "result": {"nope": true}})).await;
        server.write(json!({"id": id, "result": {"thread": {"id": "thr_1"}}})).await;
        let got = ask.await.unwrap().unwrap();
        assert_eq!(got["thread"]["id"], "thr_1");

        let (client, _incoming, mut server) = pair();
        let ask = tokio::spawn(async move { client.request("turn/start", json!({})).await });
        let req = server.read().await;
        server
            .write(json!({"id": req["id"], "error": {"code": -32001, "message": "busy"}}))
            .await;
        let err = ask.await.unwrap().unwrap_err();
        assert!(matches!(&err, RequestFailure::Rpc { error, .. } if error.code == -32001 && error.message == "busy"), "{err}");
    }

    #[tokio::test]
    async fn notifications_arrive_in_order_and_the_close_is_reported() {
        let (_client, mut incoming, mut server) = pair();
        server.write(json!({"method": "turn/started", "params": {"turn": {"id": "t1"}}})).await;
        server.write(json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "text": "hi"}}})).await;
        server.write(json!({"method": "remoteControl/status/changed", "params": {"status": "disabled"}, "emittedAtMs": 1})).await;
        let first = incoming.recv().await.unwrap();
        assert_eq!(first, Incoming::Notification(Notification { method: "turn/started".into(), params: json!({"turn": {"id": "t1"}}) }));
        let second = incoming.recv().await.unwrap();
        assert!(matches!(second, Incoming::Notification(n) if n.method == "item/completed"));
        let third = incoming.recv().await.unwrap();
        assert!(matches!(third, Incoming::Notification(n) if n.method == "remoteControl/status/changed"));
        drop(server);
        assert_eq!(incoming.recv().await.unwrap(), Incoming::Closed);
    }

    /// G4: a server request never goes unanswered, whatever it is. The reply
    /// goes out at once with the server's id; the driver sees what was
    /// answered.
    #[tokio::test]
    async fn every_server_request_is_answered_at_once() {
        let (_client, mut incoming, mut server) = pair();
        server
            .write(json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"itemId": "x", "command": "rm -rf /"}}))
            .await;
        let reply = server.read().await;
        assert_eq!(reply, json!({"id": 7, "result": {"decision": "decline"}}));
        assert!(matches!(incoming.recv().await.unwrap(), Incoming::Answered(a) if a.method == "item/commandExecution/requestApproval" && a.answer == ServerAnswer::Result(json!({"decision": "decline"}))));

        server.write(json!({"id": 8, "method": "item/fileChange/requestApproval", "params": {}})).await;
        assert_eq!(server.read().await, json!({"id": 8, "result": {"decision": "decline"}}));
        let _ = incoming.recv().await;

        server.write(json!({"id": 9, "method": "item/permissions/requestApproval", "params": {}})).await;
        assert_eq!(server.read().await, json!({"id": 9, "result": {"permissions": [], "scope": "turn"}}));
        let _ = incoming.recv().await;

        server
            .write(json!({"id": 10, "method": "item/tool/requestUserInput", "params": {"questions": [{"id": "q1", "header": "Which?"}, {"id": "q2", "header": "Sure?"}]}}))
            .await;
        let reply = server.read().await;
        assert_eq!(reply["id"], 10);
        assert_eq!(reply["result"]["answers"]["q1"]["answers"][0], REQUEST_USER_INPUT_REDIRECT);
        assert_eq!(reply["result"]["answers"]["q2"]["answers"][0], REQUEST_USER_INPUT_REDIRECT);
        let _ = incoming.recv().await;

        for method in ["account/chatgptAuthTokens/refresh", "attestation/generate", "openai/form", "mcpServer/elicitation/request", "something/new"] {
            server.write(json!({"id": 11, "method": method, "params": {}})).await;
            let reply = server.read().await;
            assert_eq!(reply["id"], 11);
            assert_eq!(reply["error"]["code"], -32601, "{method}");
            let _ = incoming.recv().await;
        }
    }

    /// EYES 4295ae7d: a flood of notifications nobody is draining must not
    /// hold up the response behind them — the reader never blocks, so the
    /// request answers at once and the pages' fate is never left to a timeout.
    #[tokio::test]
    async fn a_response_behind_an_undrained_notification_flood_still_arrives() {
        let (mut client, _incoming_never_drained, mut server) = pair();
        client.timeout = Duration::from_secs(2);
        let ask = tokio::spawn(async move { client.request("turn/steer", json!({})).await });
        let req = server.read().await;
        for i in 0..5000 {
            server.write(json!({"method": "item/agentMessage/delta", "params": {"delta": format!("chunk {i}")}})).await;
        }
        server.write(json!({"id": req["id"], "result": {"turnId": "t1"}})).await;
        let got = ask.await.unwrap().expect("answered despite 5000 undrained notifications");
        assert_eq!(got["turnId"], "t1");
    }

    /// Slice 1b H: with the concurrent handler, a tool call that takes its
    /// time does not hold back the response to one of our own requests, nor
    /// a notification; its own answer still goes out with its id.
    #[tokio::test]
    async fn a_slow_concurrent_handler_does_not_hold_back_a_response() {
        let (client_side, server_side) = tokio::io::duplex(1 << 16);
        let (c_read, c_write) = tokio::io::split(client_side);
        let (s_read, s_write) = tokio::io::split(server_side);
        let handler: ServerRequestHandler = Arc::new(|method, _| {
            (method == "item/tool/call").then(|| {
                std::thread::sleep(Duration::from_millis(1500));
                ServerAnswer::Result(json!({"slow": true}))
            })
        });
        let (mut client, mut incoming) = CodexClient::start_with_concurrent_handler(c_read, c_write, handler);
        client.timeout = Duration::from_millis(800);
        let mut server = FakeServer { lines: BufReader::new(s_read).lines(), writer: s_write };
        server.write(json!({"id": 50, "method": "item/tool/call", "params": {"tool": "web_search"}})).await;
        let ask = tokio::spawn(async move { client.request("turn/steer", json!({})).await });
        let req = server.read().await;
        assert_eq!(req["method"], "turn/steer");
        server.write(json!({"method": "turn/started", "params": {"turn": {"id": "t2"}}})).await;
        server.write(json!({"id": req["id"], "result": {"turnId": "t1"}})).await;
        let got = ask.await.unwrap().expect("answered while the tool call was still running");
        assert_eq!(got["turnId"], "t1");
        assert!(matches!(incoming.recv().await.unwrap(), Incoming::Notification(n) if n.method == "turn/started"));
        assert_eq!(server.read().await, json!({"id": 50, "result": {"slow": true}}));
        assert!(matches!(incoming.recv().await.unwrap(), Incoming::Answered(a) if a.method == "item/tool/call"));
    }

    /// A client whose owner answers for itself: `handler`, and `on_failure`
    /// for what the handler did not answer.
    fn owned(handler: ServerRequestHandler, on_failure: FailureAnswer) -> (CodexClient, mpsc::UnboundedReceiver<Incoming>, FakeServer) {
        let (client_side, server_side) = tokio::io::duplex(1 << 16);
        let (c_read, c_write) = tokio::io::split(client_side);
        let (s_read, s_write) = tokio::io::split(server_side);
        let (client, incoming) = CodexClient::start_with_concurrent_handler_and_failure(c_read, c_write, handler, on_failure);
        (client, incoming, FakeServer { lines: BufReader::new(s_read).lines(), writer: s_write })
    }

    /// The owner's own word for a request it could not handle, and a note of
    /// each time it was asked for.
    fn could_not(asked: Arc<Mutex<Vec<String>>>) -> FailureAnswer {
        Arc::new(move |method, _| {
            asked.lock().unwrap().push(method.to_string());
            ServerAnswer::Error { code: -32000, message: format!("the host could not handle {method}") }
        })
    }

    /// The three requests the older fallback answers IN THE USER'S NAME, as
    /// the server would send them.
    fn asked_of_the_user() -> [(&'static str, Value); 3] {
        [
            ("item/tool/requestUserInput", json!({"questions": [{"id": "q1", "header": "Which?"}]})),
            ("item/commandExecution/requestApproval", json!({"itemId": "x", "command": "git push"})),
            ("item/permissions/requestApproval", json!({"permissions": ["network"]})),
        ]
    }

    /// What the server read back must be an error and nothing else: with no
    /// `result` there is no decision, no grant and no answer in the user's
    /// place, and no byte of the older fallback's text for the user.
    fn assert_nothing_was_answered_for_the_owner(reply: &Value, id: u64, method: &str) {
        assert_eq!(reply["id"], id, "{method}");
        let mut fields: Vec<&str> = reply.as_object().unwrap().keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["error", "id"], "{method}: {reply}");
        assert!(!reply.to_string().contains(REQUEST_USER_INPUT_REDIRECT), "{method}: {reply}");
    }

    /// The owner's refusal, exactly.
    fn assert_only_the_owners_refusal(reply: &Value, id: u64, method: &str) {
        assert_nothing_was_answered_for_the_owner(reply, id, method);
        assert_eq!(reply["error"], json!({"code": -32000, "message": format!("the host could not handle {method}")}), "{method}");
    }

    /// C5. An owner that answers for itself is never answered FOR: what its
    /// handler leaves (it returns `None`) is answered by the owner's own
    /// `on_failure`, and the server reads no decision, no grant and no text
    /// in the user's place.
    #[tokio::test]
    async fn what_an_owners_handler_leaves_is_answered_by_the_owner_and_never_by_the_older_fallback() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let handler: ServerRequestHandler = Arc::new(|_, _| None);
        let (_client, mut incoming, mut server) = owned(handler, could_not(Arc::clone(&asked)));
        for (n, (method, params)) in asked_of_the_user().into_iter().enumerate() {
            let id = 20 + n as u64;
            server.write(json!({"id": id, "method": method, "params": params})).await;
            let reply = server.read().await;
            assert_only_the_owners_refusal(&reply, id, method);
            match incoming.recv().await.unwrap() {
                Incoming::Answered(a) => assert_eq!((a.method.as_str(), &a.answer), (method, &ServerAnswer::Error { code: -32000, message: format!("the host could not handle {method}") })),
                other => panic!("{method}: {other:?}"),
            }
        }
        assert_eq!(*asked.lock().unwrap(), ["item/tool/requestUserInput", "item/commandExecution/requestApproval", "item/permissions/requestApproval"]);
    }

    /// C5. The same when the handler does not return at all: it panics. Its
    /// worker has failed, and the owner's `on_failure` answers. What the
    /// handler does answer is still its own answer.
    #[tokio::test]
    async fn a_handler_that_panics_is_answered_for_by_its_owner() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let handler: ServerRequestHandler = Arc::new(|method, _| match method {
            "item/tool/call" => Some(ServerAnswer::Result(json!({"success": true}))),
            other => panic!("the handler broke on {other}"),
        });
        let (_client, _incoming, mut server) = owned(handler, could_not(Arc::clone(&asked)));
        for (n, (method, params)) in asked_of_the_user().into_iter().enumerate() {
            let id = 30 + n as u64;
            server.write(json!({"id": id, "method": method, "params": params})).await;
            assert_only_the_owners_refusal(&server.read().await, id, method);
        }
        server.write(json!({"id": 40, "method": "item/tool/call", "params": {"tool": "tasks_list"}})).await;
        assert_eq!(server.read().await, json!({"id": 40, "result": {"success": true}}));
        assert_eq!(asked.lock().unwrap().len(), 3, "the owner was asked for what its handler had answered");
    }

    /// C5. And when the owner's own answer fails too, the request is still
    /// answered, with an error of the client's own: never left hanging, and
    /// never handed to the older fallback.
    #[tokio::test]
    async fn an_owner_whose_own_answer_fails_is_still_not_answered_for() {
        let handler: ServerRequestHandler = Arc::new(|_, _| None);
        let on_failure: FailureAnswer = Arc::new(|method, _| panic!("the owner broke on {method}"));
        let (_client, mut incoming, mut server) = owned(handler, on_failure);
        for (n, (method, params)) in asked_of_the_user().into_iter().enumerate() {
            let id = 50 + n as u64;
            server.write(json!({"id": id, "method": method, "params": params})).await;
            let reply = server.read().await;
            assert_nothing_was_answered_for_the_owner(&reply, id, method);
            assert_eq!(reply["error"], json!({"code": -32603, "message": format!("the host could not answer {method}")}), "{method}");
            assert!(matches!(incoming.recv().await.unwrap(), Incoming::Answered(a) if a.method == method));
        }
    }

    /// The three older constructors answer as they always have when no
    /// handler takes a request: approvals declined, no permission granted, a
    /// question to the user answered with the redirect. (Their callers, the
    /// participants' connector, the helpers and the meeting, rely on it.)
    #[tokio::test]
    async fn the_older_constructors_still_fall_back_as_they_did() {
        fn wired(which: usize) -> (CodexClient, mpsc::UnboundedReceiver<Incoming>, FakeServer) {
            let (client_side, server_side) = tokio::io::duplex(1 << 16);
            let (c_read, c_write) = tokio::io::split(client_side);
            let (s_read, s_write) = tokio::io::split(server_side);
            let leaves_it: ServerRequestHandler = Arc::new(|_, _| None);
            let (client, incoming) = match which {
                0 => CodexClient::start(c_read, c_write),
                1 => CodexClient::start_with_handler(c_read, c_write, Some(leaves_it)),
                _ => CodexClient::start_with_concurrent_handler(c_read, c_write, leaves_it),
            };
            (client, incoming, FakeServer { lines: BufReader::new(s_read).lines(), writer: s_write })
        }
        for which in 0..3 {
            let (_client, _incoming, mut server) = wired(which);
            server.write(json!({"id": 1, "method": "item/tool/requestUserInput", "params": {"questions": [{"id": "q1"}]}})).await;
            assert_eq!(server.read().await["result"]["answers"]["q1"]["answers"][0], REQUEST_USER_INPUT_REDIRECT, "constructor {which}");
            server.write(json!({"id": 2, "method": "item/commandExecution/requestApproval", "params": {}})).await;
            assert_eq!(server.read().await, json!({"id": 2, "result": {"decision": "decline"}}), "constructor {which}");
            server.write(json!({"id": 3, "method": "item/permissions/requestApproval", "params": {}})).await;
            assert_eq!(server.read().await, json!({"id": 3, "result": {"permissions": [], "scope": "turn"}}), "constructor {which}");
            server.write(json!({"id": 4, "method": "something/new", "params": {}})).await;
            assert_eq!(server.read().await["error"]["code"], -32601, "constructor {which}");
        }
    }

    #[tokio::test]
    async fn a_closed_stream_fails_the_waiting_request() {
        let (mut client, _incoming, mut server) = pair();
        client.timeout = Duration::from_secs(5);
        let ask = tokio::spawn(async move { client.request("thread/start", json!({})).await });
        let _ = server.read().await;
        drop(server);
        let err = ask.await.unwrap().unwrap_err();
        assert!(matches!(err, RequestFailure::Closed { .. }), "{err}");
    }

    #[tokio::test]
    async fn a_silent_server_times_the_request_out() {
        let (mut client, _incoming, mut server) = pair();
        client.timeout = Duration::from_millis(50);
        let err = tokio::join!(client.request("hooks/list", json!({})), server.read()).0.unwrap_err();
        assert!(matches!(err, RequestFailure::Timeout { .. }), "{err}");
    }
}
