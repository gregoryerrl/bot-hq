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
//! One kind of caller must not be answered for like that: an owner that puts
//! such requests to its user. It takes the OWNER'S TRANSPORT
//! ([`CodexClient::start_for_owner`]): every server request is handed to it
//! as it came, with its envelope id, in the order the server sent things,
//! and nothing is answered by this client. The owner answers with
//! [`CodexClient::respond`], or not at all.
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

/// A request the server waits on, as it came. `id` is the envelope's own, in
/// its own JSON type (a number or a string): a reply names it, and so does
/// the server's later word that the request is resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerRequest {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

/// What an owner's transport hands its owner, in the order the server sent
/// it ([`CodexClient::start_for_owner`]).
#[derive(Debug, Clone, PartialEq)]
pub enum OwnerIncoming {
    Notification(Notification),
    /// A server request. Nothing has been answered for it.
    Request(ServerRequest),
    /// The writer could not write, and why: nothing more can be sent. The
    /// reader may still deliver what the server sends.
    WriteFailed(String),
    /// The server's stream ended, or the transport was closed. Nothing
    /// follows.
    Closed,
}

/// Wait until an owner's transport is closed: [`OwnerTasks::close`] was
/// called, or the `OwnerTasks` has been let go of (its end of this channel
/// is gone). Either ends the transport's tasks.
async fn closed(closing: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = closing.wait_for(|closed| *closed).await;
}

/// The two tasks of an owner's transport, and their end. Letting go of this
/// closes the transport, as [`Self::close`] does: neither task is left
/// behind.
pub struct OwnerTasks {
    close: tokio::sync::watch::Sender<bool>,
    /// The reader and the writer, each until it has been seen to end.
    running: Vec<tokio::task::JoinHandle<()>>,
}

impl OwnerTasks {
    /// Close the transport. Nothing more is queued or written: a `respond`,
    /// a `request` or a `notify` that waits for room in the queue fails at
    /// once, a write that is stalled is given up, and the reader stops.
    /// Said once or often, it is the same.
    pub fn close(&self) {
        self.close.send_replace(true);
    }

    /// Wait until both tasks have ended, `within` at most. `false`: one of
    /// them has not ended in that time; it can be asked again.
    pub async fn join(&mut self, within: Duration) -> bool {
        let until = tokio::time::Instant::now() + within;
        while let Some(task) = self.running.last_mut() {
            if tokio::time::timeout_at(until, task).await.is_err() {
                return false;
            }
            self.running.pop();
        }
        true
    }
}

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

/// A request that was asked for with [`CodexClient::request_if`] and was not
/// queued: by the time the queue had room for it, whoever asked no longer
/// wanted it. Nothing of it was written, and nothing will be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeverQueued;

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
        Self::start_inner(reader, writer, handler, false)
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
        Self::start_inner(reader, writer, Some(handler), true)
    }

    /// The owner's transport: see the top of this file. Every server
    /// request reaches the owner as [`OwnerIncoming::Request`], in the order
    /// the server sent it among its notifications, and this client answers
    /// none of them: [`answer_server_request`] is not on this path.
    pub fn start_for_owner<R, W>(reader: R, writer: W) -> (Self, mpsc::UnboundedReceiver<OwnerIncoming>, OwnerTasks)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let (events, owners) = mpsc::unbounded_channel::<OwnerIncoming>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (close, closing) = tokio::sync::watch::channel(false);

        // Writer: one line per message, flushed. It gives a write up when the
        // transport is closed (a server that reads nothing would hold it for
        // good), and tells the owner when a write fails. When it ends, by
        // either, the queue is closed with it: an answer waiting for room
        // fails, and so does every later one.
        let (writer_events, mut writer_closing) = (events.clone(), closing.clone());
        let writer = tokio::spawn(async move {
            let mut writer = writer;
            loop {
                let line = tokio::select! {
                    biased;
                    _ = closed(&mut writer_closing) => break,
                    line = out_rx.recv() => match line {
                        Some(line) => line,
                        None => break,
                    },
                };
                let wrote = tokio::select! {
                    biased;
                    _ = closed(&mut writer_closing) => break,
                    wrote = async {
                        writer.write_all(line.as_bytes()).await?;
                        writer.write_all(b"\n").await?;
                        writer.flush().await
                    } => wrote,
                };
                if let Err(failed) = wrote {
                    let _ = writer_events.send(OwnerIncoming::WriteFailed(failed.to_string()));
                    break;
                }
            }
        });

        // Reader: every line to the owner, in order. Nothing is answered.
        let (reader_pending, mut reader_closing) = (Arc::clone(&pending), closing);
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            loop {
                let line = tokio::select! {
                    biased;
                    _ = closed(&mut reader_closing) => break,
                    line = lines.next_line() => match line {
                        Ok(Some(line)) => line,
                        Ok(None) | Err(_) => break,
                    },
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
                let params = || v.get("params").cloned().unwrap_or(Value::Null);
                let passed = match (id, method) {
                    // A response to one of the owner's own requests.
                    (Some(id), None) => {
                        let Some(id) = id.as_u64() else { continue };
                        let waiter = reader_pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                        if let Some(tx) = waiter {
                            let outcome = match v.get("error") {
                                Some(err) => Err(RpcError {
                                    code: err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1),
                                    message: err.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error").to_string(),
                                }),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(outcome);
                        }
                        continue;
                    }
                    // A server request: the owner's, with its id as it came.
                    (Some(id), Some(method)) => OwnerIncoming::Request(ServerRequest { id, method, params: params() }),
                    (None, Some(method)) => OwnerIncoming::Notification(Notification { method, params: params() }),
                    (None, None) => continue,
                };
                if events.send(passed).is_err() {
                    break;
                }
            }
            // As the older reader does: every waiter is let go (its request
            // fails as `Closed`), and the owner is told that nothing follows.
            reader_pending.lock().unwrap_or_else(|p| p.into_inner()).clear();
            let _ = events.send(OwnerIncoming::Closed);
        });

        (
            Self { out_tx, pending, next_id: AtomicU64::new(1), timeout: Duration::from_secs(60) },
            owners,
            OwnerTasks { close, running: vec![reader, writer] },
        )
    }

    fn start_inner<R, W>(reader: R, writer: W, handler: Option<ServerRequestHandler>, concurrent: bool) -> (Self, mpsc::UnboundedReceiver<Incoming>)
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
                        let (out, events) = (reader_out.clone(), in_tx.clone());
                        tokio::spawn(async move {
                            let (m, p) = (method.clone(), params.clone());
                            let handled = tokio::task::spawn_blocking(move || handler(&m, &p)).await.ok().flatten();
                            let answer = handled.unwrap_or_else(|| answer_server_request(&method, &params));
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
                        let answer = handled.unwrap_or_else(|| answer_server_request(&method, &params));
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
        self.answered(id, method, rx).await
    }

    /// [`Self::request`], queued only if `still` says so at the moment the
    /// queue has room for it.
    ///
    /// A request may wait for room in the queue: the writer is behind, or
    /// the server reads nothing. What held when the request was asked for
    /// need not hold when there is room. So room is taken first, which may
    /// wait; then `still` is asked; and the request is queued with nothing
    /// waited for after the asking. `Err(NeverQueued)`: `still` said no.
    /// Nothing was queued, and nothing will be. Once it is queued it is a
    /// request like any other: its answer, the stream's end, or the timeout,
    /// which counts from the queueing.
    pub async fn request_if(&self, method: &str, params: Value, still: impl FnOnce() -> bool) -> Result<Result<Value, RequestFailure>, NeverQueued> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = json!({ "id": id, "method": method, "params": params }).to_string();
        let Ok(room) = self.out_tx.reserve().await else {
            return Ok(Err(RequestFailure::Closed { method: method.to_string() }));
        };
        if !still() {
            return Err(NeverQueued);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, tx);
        room.send(line);
        Ok(self.answered(id, method, rx).await)
    }

    /// Wait for the response to the request `id`, which is queued.
    async fn answered(&self, id: u64, method: &str, rx: oneshot::Receiver<Result<Value, RpcError>>) -> Result<Value, RequestFailure> {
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

    /// Queue the answer to the server request `id`, the id as it came
    /// ([`ServerRequest::id`]). `Ok` says the reply was taken into the queue
    /// for the writer: not that it was written, read, or acted on. `Err`: the
    /// transport is closed, and nothing was queued.
    pub async fn respond(&self, id: &Value, answer: &ServerAnswer) -> Result<()> {
        self.out_tx.send(reply_line(id, answer)).await.map_err(|_| anyhow!("the answer was not queued: the app-server's stdin is closed"))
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

    /// The owner's transport over two pipes of their own, so that one can
    /// fail or stall while the other lives: the client, what it hands its
    /// owner, its tasks, what the server reads, and what the server writes.
    #[allow(clippy::type_complexity)]
    fn owners(room: usize) -> (
        CodexClient,
        mpsc::UnboundedReceiver<OwnerIncoming>,
        OwnerTasks,
        tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        tokio::io::DuplexStream,
    ) {
        let (to_server, servers_in) = tokio::io::duplex(room);
        let (servers_out, from_server) = tokio::io::duplex(1 << 16);
        let (client, incoming, tasks) = CodexClient::start_for_owner(from_server, to_server);
        (client, incoming, tasks, BufReader::new(servers_in).lines(), servers_out)
    }

    async fn says(server: &mut tokio::io::DuplexStream, v: Value) {
        server.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        server.flush().await.unwrap();
    }

    /// The next line the server reads, or `None` when none comes in a
    /// moment.
    async fn reads(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> Option<Value> {
        match tokio::time::timeout(Duration::from_millis(150), lines.next_line()).await {
            Ok(Ok(Some(line))) => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }

    /// The owner's transport hands the owner every server request as it
    /// came: its envelope id in its own JSON type, in the order the server
    /// sent it among its notifications. And it answers none: not the three
    /// the older fallback answers in the user's name, not one it does not
    /// know. The owner's own answers go out under the id as it came.
    #[tokio::test]
    async fn an_owner_is_handed_every_server_request_as_it_came_and_none_is_answered_for_it() {
        let (client, mut incoming, _tasks, mut read, mut server) = owners(1 << 16);
        let questions = json!({"questions": [{"id": "q1", "header": "Which?", "question": "Which one?"}], "isBlocking": true, "itemId": "i1", "threadId": "t", "turnId": "u"});
        says(&mut server, json!({"method": "turn/started", "params": {"turn": {"id": "u"}}})).await;
        says(&mut server, json!({"id": 7, "method": "item/tool/requestUserInput", "params": questions})).await;
        says(&mut server, json!({"id": "7", "method": "item/commandExecution/requestApproval", "params": {"itemId": "i1", "command": "git push"}})).await;
        says(&mut server, json!({"method": "serverRequest/resolved", "params": {"threadId": "t", "requestId": 7}})).await;
        says(&mut server, json!({"id": 9, "method": "item/permissions/requestApproval", "params": {"permissions": {"network": {"enabled": true}}}})).await;
        says(&mut server, json!({"id": 10, "method": "something/new", "params": {}})).await;

        let mut got = Vec::new();
        for _ in 0..6 {
            got.push(tokio::time::timeout(Duration::from_secs(2), incoming.recv()).await.expect("the owner was handed less than the server sent").unwrap());
        }
        assert_eq!(got[0], OwnerIncoming::Notification(Notification { method: "turn/started".into(), params: json!({"turn": {"id": "u"}}) }));
        assert_eq!(got[1], OwnerIncoming::Request(ServerRequest { id: json!(7), method: "item/tool/requestUserInput".into(), params: questions }));
        assert_eq!(got[2], OwnerIncoming::Request(ServerRequest { id: json!("7"), method: "item/commandExecution/requestApproval".into(), params: json!({"itemId": "i1", "command": "git push"}) }));
        assert_eq!(got[3], OwnerIncoming::Notification(Notification { method: "serverRequest/resolved".into(), params: json!({"threadId": "t", "requestId": 7}) }));
        assert!(matches!(&got[4], OwnerIncoming::Request(r) if r.id == json!(9) && r.method == "item/permissions/requestApproval"));
        assert!(matches!(&got[5], OwnerIncoming::Request(r) if r.id == json!(10) && r.method == "something/new"));
        // Nothing was answered in the owner's place.
        assert_eq!(reads(&mut read).await, None, "the server was answered, and the owner had answered nothing");

        // The owner's own answers, under the ids as they came: the string and the number are two requests.
        client.respond(&json!("7"), &ServerAnswer::Result(json!({"decision": "accept"}))).await.unwrap();
        client.respond(&json!(7), &ServerAnswer::Error { code: -32000, message: "nobody was there".into() }).await.unwrap();
        assert_eq!(reads(&mut read).await, Some(json!({"id": "7", "result": {"decision": "accept"}})));
        assert_eq!(reads(&mut read).await, Some(json!({"id": 7, "error": {"code": -32000, "message": "nobody was there"}})));
        assert_eq!(reads(&mut read).await, None);
    }

    /// The owner's own requests are answered as any client's are.
    #[tokio::test]
    async fn an_owners_own_request_gets_its_response() {
        let (mut client, _incoming, _tasks, mut read, mut server) = owners(1 << 16);
        client.timeout = Duration::from_secs(2);
        let ask = tokio::spawn(async move { client.request("thread/start", json!({"cwd": "/repo"})).await });
        let req = reads(&mut read).await.expect("the request");
        assert_eq!((&req["method"], &req["params"]["cwd"]), (&json!("thread/start"), &json!("/repo")));
        says(&mut server, json!({"id": req["id"], "result": {"thread": {"id": "thr_1"}}})).await;
        assert_eq!(ask.await.unwrap().unwrap()["thread"]["id"], "thr_1");
    }

    /// A server that keeps its output open and reads nothing: the writer
    /// stalls, the queue fills, and an answer waits for room. Closing the
    /// transport frees that answer at once, ends both tasks, and takes
    /// nothing more. (An ending that waited for every answer first would
    /// wait for good.)
    #[tokio::test]
    async fn closing_an_owners_transport_frees_an_answer_that_waits_behind_a_stalled_writer() {
        // Room for a handful of bytes, and nobody reads them.
        let (client, mut incoming, mut tasks, _never_read, _server_keeps_its_output_open) = owners(16);
        let client = Arc::new(client);
        let answer = ServerAnswer::Result(json!({"text": "x".repeat(64)}));
        // The writer takes one line and stalls in it; the queue behind it takes 256.
        for n in 0..257u64 {
            tokio::time::timeout(Duration::from_secs(2), client.respond(&json!(n), &answer)).await.expect("the queue had room").unwrap();
        }
        let (waits, answer_of_the_waiting) = (Arc::clone(&client), answer.clone());
        let waiting = tokio::spawn(async move { waits.respond(&json!(999), &answer_of_the_waiting).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "an answer was taken though the queue was full");

        tasks.close();
        let freed = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("closing did not free the waiting answer").unwrap();
        assert!(freed.is_err(), "an answer was called queued after the transport had closed");
        assert!(tasks.join(Duration::from_secs(2)).await, "a task of the transport was left behind");
        assert!(tasks.join(Duration::from_millis(10)).await, "asking again, once both had ended, did not say so");
        assert!(client.respond(&json!(1000), &answer).await.is_err());
        // The owner is told that nothing follows.
        let mut last = None;
        while let Ok(Some(one)) = tokio::time::timeout(Duration::from_millis(200), incoming.recv()).await {
            last = Some(one);
        }
        assert_eq!(last, Some(OwnerIncoming::Closed));
    }

    /// A request that is queued only while it is still wanted. With the
    /// writer stalled and the queue full it waits for room, and nothing is
    /// asked meanwhile. When there is room and it is no longer wanted, it is
    /// never queued: the server, which then reads everything, never sees
    /// it. One that is still wanted is queued and answered like any other.
    #[tokio::test]
    async fn a_request_that_is_no_longer_wanted_when_the_queue_has_room_is_never_queued() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        // Room for a handful of bytes, and nobody reads them yet.
        let (mut client, _incoming, _tasks, mut read, mut server) = owners(16);
        client.timeout = Duration::from_secs(5);
        let client = Arc::new(client);
        let answer = ServerAnswer::Result(json!({"text": "x".repeat(64)}));
        // The writer takes one line and stalls in it; the queue behind it takes 256.
        for n in 0..257u64 {
            tokio::time::timeout(Duration::from_secs(2), client.respond(&json!(n), &answer)).await.expect("the queue had room").unwrap();
        }
        let (wanted, asked) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
        let waiting = {
            let (client, wanted, asked) = (Arc::clone(&client), Arc::clone(&wanted), Arc::clone(&asked));
            tokio::spawn(async move {
                client
                    .request_if("turn/start", json!({"threadId": "thr_1"}), move || {
                        asked.fetch_add(1, Ordering::SeqCst);
                        wanted.load(Ordering::SeqCst)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "a request was queued though the queue was full");
        assert_eq!(asked.load(Ordering::SeqCst), 0, "it was asked whether the request is wanted before there was room for it");

        // It is no longer wanted. Only now does the server read, and there is room.
        wanted.store(false, Ordering::SeqCst);
        let mut seen = Vec::new();
        while let Some(line) = reads(&mut read).await {
            seen.push(line);
        }
        let came = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("the request never came back").unwrap();
        assert_eq!(came, Err(NeverQueued));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(seen.len(), 257, "the server did not read every answer");
        assert!(seen.iter().all(|line| line.get("method").is_none()), "a request left for the server though it was no longer wanted");
        assert_eq!(reads(&mut read).await, None, "something was written after the request was given up");
        assert!(client.pending.lock().unwrap().is_empty(), "a request that was never queued is waited for");

        // Still wanted: queued, and answered like any request.
        let ask = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.request_if("turn/start", json!({"threadId": "thr_1"}), || true).await })
        };
        let req = reads(&mut read).await.expect("the request");
        assert_eq!((&req["method"], &req["params"]["threadId"]), (&json!("turn/start"), &json!("thr_1")));
        says(&mut server, json!({"id": req["id"], "result": {"turn": {"id": "t9"}}})).await;
        assert_eq!(ask.await.unwrap().unwrap().unwrap()["turn"]["id"], "t9");
    }

    /// A transport with nothing under way: closing it ends both tasks, the
    /// writer too, which waits for something to write. Until it is closed,
    /// asking whether both have ended says no, and can be asked again.
    #[tokio::test]
    async fn closing_an_idle_owners_transport_ends_both_tasks_and_not_before() {
        let (client, _incoming, mut tasks, _read, _server) = owners(1 << 16);
        assert!(!tasks.join(Duration::from_millis(50)).await, "the tasks were said to have ended, and nothing had closed them");
        tasks.close();
        assert!(tasks.join(Duration::from_secs(2)).await, "a task was left behind by the close");
        assert!(client.respond(&json!(1), &ServerAnswer::Result(json!({}))).await.is_err(), "an answer was taken after both tasks had ended");
    }

    /// A writer that fails says so to the owner, though the server's own
    /// stream is still open and has not ended: nothing more is taken to be
    /// sent, and the owner can act on it.
    #[tokio::test]
    async fn a_writer_that_fails_tells_the_owner_while_the_servers_stream_is_still_open() {
        let (client, mut incoming, _tasks, read, mut server) = owners(1 << 16);
        // The server no longer reads; its own output stays open.
        drop(read);
        client.respond(&json!(1), &ServerAnswer::Result(json!({}))).await.unwrap();
        let told = tokio::time::timeout(Duration::from_secs(2), incoming.recv()).await.expect("the owner was not told").unwrap();
        assert!(matches!(told, OwnerIncoming::WriteFailed(_)), "{told:?}");
        // The reader still delivers.
        says(&mut server, json!({"method": "turn/completed", "params": {}})).await;
        assert!(matches!(incoming.recv().await.unwrap(), OwnerIncoming::Notification(n) if n.method == "turn/completed"));
        // And nothing more is queued.
        let mut refused = false;
        for _ in 0..3 {
            refused |= client.respond(&json!(2), &ServerAnswer::Result(json!({}))).await.is_err();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refused, "answers were still taken after the writer had failed");
    }

    /// Letting go of the transport's tasks closes it, whoever still holds
    /// the client and what it hands over: the owner is told that nothing
    /// follows, and no answer is taken any more.
    #[tokio::test]
    async fn letting_go_of_an_owners_tasks_closes_its_transport() {
        let (client, mut incoming, tasks, _read, _server) = owners(1 << 16);
        drop(tasks);
        let told = tokio::time::timeout(Duration::from_secs(2), incoming.recv()).await.expect("the transport stayed open").unwrap();
        assert_eq!(told, OwnerIncoming::Closed);
        let mut refused = false;
        for _ in 0..50 {
            if client.respond(&json!(1), &ServerAnswer::Result(json!({}))).await.is_err() {
                refused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refused, "answers were still taken by a transport that was let go of");
    }

    /// Letting go of everything of an owner's transport leaves no task
    /// behind: the server sees its input end, and its own output refused.
    #[tokio::test]
    async fn letting_go_of_an_owners_transport_ends_both_of_its_tasks() {
        let (client, incoming, tasks, mut read, mut server) = owners(1 << 16);
        drop((client, incoming, tasks));
        // The writer has gone: the server's input ends.
        let ended = tokio::time::timeout(Duration::from_secs(2), read.next_line()).await.expect("the server's input did not end");
        assert!(matches!(ended, Ok(None)), "{ended:?}");
        // The reader has gone: what the server writes is taken by nobody.
        let mut refused = false;
        for _ in 0..50 {
            if server.write_all(b"{\"method\":\"turn/started\",\"params\":{}}\n").await.is_err() {
                refused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refused, "the reader of a transport that was let go of still reads");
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
