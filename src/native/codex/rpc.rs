//! JSON-RPC with a worker home's app-server daemon, one message per
//! WebSocket text frame ([`super::ws`]). The pattern is the classic
//! connector's (`agents/codex/client.rs`), copied and not imported: three
//! shapes come in — a RESPONSE to one of ours (`id` and `result`/`error`), a
//! NOTIFICATION (`method`, no `id`) and a SERVER REQUEST (`id` and
//! `method`), which the server waits on.
//!
//! **Every server request is answered at once, here, by
//! [`answer_server_request`]**: a worker has nobody to ask. Approvals are
//! declined (its approval policy is `never`, so none is expected), a
//! permission request is granted nothing, and everything else — a question
//! for the user, an elicitation, a tool call, a token refresh, anything newer
//! than this build — is refused with `-32601`. Each is also handed on as
//! [`Incoming::Answered`], so the record shows it happened.
//!
//! The incoming stream is unbounded on purpose (the classic connector's
//! lesson, EYES 4295ae7d): one reader routes responses and notifications in
//! order, and a reader stalled on a full channel while a caller waits on a
//! response would only end at the timeout.
//!
//! **What a failed request means.** A request whose frame never left the
//! queue is [`Failure::NotSent`] — known not done: when its caller stops
//! waiting, the frame is cancelled and the writer passes over it, so a
//! mutation given up on (behind a Pause, say) can never reach the daemon
//! later. A request whose frame was taken for writing and then had no answer
//! is [`Failure::Timeout`] or [`Failure::Closed`]: UNKNOWN, the daemon may
//! have done it.
//!
//! **Lifetime.** The [`Client`] owns its reader and writer tasks and ends
//! both when it is dropped, which closes the socket: the reader at once, the
//! writer once it has written what was already queued (at most [`DRAIN`]
//! later). A dropped [`Incoming`] receiver alone does not end the
//! connection. The opening handshake is
//! bounded by [`HANDSHAKE_TIMEOUT`], and a request's wait for room in the
//! outgoing queue counts against its own timeout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};

use crate::native::codex::ws;

/// What the server sent that was not a response to us.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

/// A server request, with what it was answered.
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

/// Everything the server sends that a caller reads, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Notification(Notification),
    Answered(AnsweredRequest),
    /// The connection ended (the daemon closed it, or it broke).
    Closed,
}

/// A response's error half.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// Why a request has no result: the server REFUSED it, it was NEVER SENT
/// (known not done), the connection is GONE after it was written, or nothing
/// was heard in time (UNKNOWN: it may have been done).
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Rpc { method: String, error: RpcError },
    NotSent { method: String },
    Closed { method: String },
    Timeout { method: String, after: Duration },
}

impl Failure {
    /// Whether the daemon may have done what was asked.
    pub fn outcome_unknown(&self) -> bool {
        matches!(self, Self::Closed { .. } | Self::Timeout { .. })
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc { method, error } => write!(f, "{method}: {} (code {})", error.message, error.code),
            Self::NotSent { method } => write!(f, "{method}: never sent to the daemon (the connection was gone or its queue did not move)"),
            Self::Closed { method } => write!(f, "{method}: the connection to the daemon ended before it answered"),
            Self::Timeout { method, after } => write!(f, "{method}: no answer from the daemon within {after:?}"),
        }
    }
}

impl std::error::Error for Failure {}

/// The answer to a server request, by its method.
pub fn answer_server_request(method: &str) -> ServerAnswer {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            ServerAnswer::Result(json!({ "decision": "decline" }))
        }
        "applyPatchApproval" | "execCommandApproval" => ServerAnswer::Result(json!({ "decision": "denied" })),
        // `PermissionsRequestApprovalResponse`: `permissions` is a
        // `GrantedPermissionProfile` object; the empty object grants nothing.
        "item/permissions/requestApproval" => ServerAnswer::Result(json!({ "permissions": {}, "scope": "turn" })),
        _ => ServerAnswer::Error { code: -32601, message: format!("a bot-hq worker does not answer {method}") },
    }
}

fn reply(id: &Value, answer: &ServerAnswer) -> String {
    match answer {
        ServerAnswer::Result(result) => json!({ "id": id, "result": result }),
        ServerAnswer::Error { code, message } => json!({ "id": id, "error": { "code": code, "message": message } }),
    }
    .to_string()
}

/// How long the WebSocket opening may take.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A queued frame's state, shared by its sender and the writer: the writer
/// takes it only from QUEUED, and a caller that stops waiting cancels it only
/// from QUEUED — so exactly one of "written" and "never sent" is true.
const QUEUED: u8 = 0;
const TAKEN: u8 = 1;
const CANCELLED: u8 = 2;

enum Out {
    Text(String, Option<Arc<AtomicU8>>),
    Pong(Vec<u8>),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// One connection to a daemon: a writer task, a reader task, the requests
/// that wait for their answers. Dropping it ends both tasks and the socket.
pub struct Client {
    out: mpsc::Sender<Out>,
    pending: Pending,
    next_id: AtomicU64,
    tasks: [tokio::task::JoinHandle<()>; 2],
    /// How long a request waits for room in the queue and for its answer.
    pub timeout: Duration,
}

/// How long a dropped client's writer may go on writing what was already
/// queued (an `initialized` sent just before the drop) before it is ended.
const DRAIN: Duration = Duration::from_secs(5);

/// A request's frame while its caller still waits. Dropped by any path —
/// including the caller's future being dropped mid-wait — it forgets the
/// waiter and cancels the frame if the writer has not taken it, so a request
/// nobody waits for can never reach the daemon later.
struct Unsent<'a> {
    pending: &'a Pending,
    id: u64,
    state: Arc<AtomicU8>,
}

impl Unsent<'_> {
    /// Forget the waiter; true when the frame was still queued and is now
    /// cancelled (known never sent).
    fn cancel(&self) -> bool {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.id);
        self.state.compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

impl Drop for Unsent<'_> {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // The reader ends now. The writer ends by itself once the queue is
        // empty and every sender is gone (this one goes as the drop ends, the
        // reader's with the reader), or at `DRAIN` if the peer does not read.
        let [writing, reading] = &self.tasks;
        reading.abort();
        let writer = writing.abort_handle();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    tokio::time::sleep(DRAIN).await;
                    writer.abort();
                });
            }
            Err(_) => writer.abort(),
        }
    }
}

impl Client {
    /// Open the connection on `stream` (the WebSocket handshake first).
    /// Returns the client and everything the server sends that is not a
    /// response.
    pub async fn over<S>(mut stream: S) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let rest = tokio::time::timeout(HANDSHAKE_TIMEOUT, ws::handshake(&mut stream))
            .await
            .map_err(|_| anyhow::anyhow!("the daemon did not finish the WebSocket opening within {HANDSHAKE_TIMEOUT:?}"))??;
        let (read_half, write_half) = tokio::io::split(stream);
        Ok(Self::start(ws::Reader::new(read_half, rest), write_half))
    }

    /// Connect to a daemon's socket.
    #[cfg(unix)]
    pub async fn connect(socket: &std::path::Path) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)> {
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .with_context(|| format!("connecting to the Codex daemon at {}", socket.display()))?;
        Self::over(stream).await
    }

    fn start<R, W>(mut reader: ws::Reader<R>, mut writer: W) -> (Self, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, mut out_rx) = mpsc::channel::<Out>(256);
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Incoming>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

        let failed = Arc::clone(&pending);
        let writing = tokio::spawn(async move {
            while let Some(next) = out_rx.recv().await {
                let sent = match next {
                    Out::Text(text, state) => {
                        let taken = state.as_ref().is_none_or(|state| {
                            state.compare_exchange(QUEUED, TAKEN, Ordering::AcqRel, Ordering::Acquire).is_ok()
                        });
                        if !taken {
                            continue; // its caller gave up before it was sent
                        }
                        ws::write_frame(&mut writer, ws::TEXT, text.as_bytes()).await
                    }
                    Out::Pong(data) => ws::write_frame(&mut writer, ws::PONG, &data).await,
                };
                if sent.is_err() {
                    break;
                }
            }
            // A broken writer fails every request still waiting as `Closed`.
            failed.lock().unwrap_or_else(|p| p.into_inner()).clear();
        });

        let routed = Arc::clone(&pending);
        let answers = out.clone();
        let reading = tokio::spawn(async move {
            loop {
                let text = match reader.message().await {
                    Ok(ws::Message::Text(text)) => text,
                    Ok(ws::Message::Ping(data)) => {
                        let _ = answers.send(Out::Pong(data)).await;
                        continue;
                    }
                    Ok(ws::Message::Closed) | Err(_) => break,
                };
                let Ok(message) = serde_json::from_str::<Value>(&text) else {
                    tracing::debug!(text = %text.chars().take(200).collect::<String>(), "codex worker: unreadable message");
                    continue;
                };
                let id = message.get("id").cloned();
                let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
                match (id, method) {
                    (Some(id), None) => {
                        let Some(id) = id.as_u64() else { continue };
                        let waiter = routed.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                        if let Some(waiter) = waiter {
                            let outcome = match message.get("error") {
                                Some(error) => Err(RpcError {
                                    code: error.get("code").and_then(Value::as_i64).unwrap_or(-1),
                                    message: error.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned(),
                                }),
                                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = waiter.send(outcome);
                        }
                    }
                    (Some(id), Some(method)) => {
                        let params = message.get("params").cloned().unwrap_or(Value::Null);
                        let answer = answer_server_request(&method);
                        let _ = answers.send(Out::Text(reply(&id, &answer), None)).await;
                        // Nobody reading the stream does not end the connection:
                        // responses still route while the `Client` lives.
                        let _ = in_tx.send(Incoming::Answered(AnsweredRequest { method, params, answer }));
                    }
                    (None, Some(method)) => {
                        let params = message.get("params").cloned().unwrap_or(Value::Null);
                        let _ = in_tx.send(Incoming::Notification(Notification { method, params }));
                    }
                    (None, None) => {}
                }
            }
            // Every request still waiting fails as `Closed`: it was not answered.
            routed.lock().unwrap_or_else(|p| p.into_inner()).clear();
            let _ = in_tx.send(Incoming::Closed);
        });

        let client = Self {
            out,
            pending,
            next_id: AtomicU64::new(1),
            tasks: [writing, reading],
            timeout: Duration::from_secs(60),
        };
        (client, in_rx)
    }

    /// Send a request and wait for its answer, or the timeout (which counts
    /// the wait for room in the queue too). However the wait ends — an
    /// answer, the timeout, or the caller's own future dropped (an aborted
    /// task) — a frame the writer has not taken is cancelled ([`Unsent`]).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, tx);
        let unsent = Unsent { pending: &self.pending, id, state: Arc::new(AtomicU8::new(QUEUED)) };
        let text = json!({ "id": id, "method": method, "params": params }).to_string();
        let deadline = tokio::time::Instant::now() + self.timeout;
        let not_sent = || Failure::NotSent { method: method.to_owned() };
        match tokio::time::timeout_at(deadline, self.out.send(Out::Text(text, Some(Arc::clone(&unsent.state))))).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => return Err(not_sent()),
        }
        let outcome = tokio::time::timeout_at(deadline, &mut rx).await;
        match outcome {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(Failure::Rpc { method: method.to_owned(), error }),
            Ok(Err(_)) | Err(_) => {
                if unsent.cancel() {
                    return Err(not_sent());
                }
                match outcome {
                    Err(_) => Err(Failure::Timeout { method: method.to_owned(), after: self.timeout }),
                    _ => Err(Failure::Closed { method: method.to_owned() }),
                }
            }
        }
    }

    /// Send a notification. It is either queued whole or not at all; one
    /// that cannot be queued within the timeout is [`Failure::NotSent`].
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Failure> {
        let text = json!({ "method": method, "params": params }).to_string();
        match tokio::time::timeout(self.timeout, self.out.send(Out::Text(text, None))).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(Failure::NotSent { method: method.to_owned() }),
        }
    }

    /// Whether the connection is over: its reader ended (the daemon closed
    /// it or went away) or its writer did.
    pub fn is_closed(&self) -> bool {
        self.out.is_closed() || self.tasks.iter().any(|task| task.is_finished())
    }

    /// The protocol's opening: `initialize`, then `initialized`. Asks for the
    /// experimental methods (thread reads, background terminals) and opts out
    /// of the streaming deltas nothing here reads.
    pub async fn initialize(&self, version: &str) -> Result<Value, Failure> {
        let answer = self
            .request(
                "initialize",
                json!({
                    "clientInfo": { "name": "bot-hq-planner", "version": version },
                    "capabilities": { "experimentalApi": true, "optOutNotificationMethods": OPT_OUT },
                }),
            )
            .await?;
        self.notify("initialized", json!({})).await?;
        Ok(answer)
    }
}

/// The notifications a worker's client never reads: the text, reasoning and
/// command output as they stream. What a turn did is read from the thread's
/// own record instead.
pub const OPT_OUT: &[&str] = &[
    "item/agentMessage/delta",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/summaryPartAdded",
    "item/reasoning/textDelta",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "command/exec/outputDelta",
    "process/outputDelta",
];

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};

    /// The server side of a connection, for the tests: answers the opening,
    /// then reads the client's masked frames and writes unmasked ones.
    struct Server {
        reader: ws::Reader<ReadHalf<DuplexStream>>,
        writer: WriteHalf<DuplexStream>,
    }

    impl Server {
        async fn accept(mut stream: DuplexStream) -> Self {
            let mut got = Vec::new();
            let mut chunk = [0u8; 512];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                got.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let (r, w) = tokio::io::split(stream);
            Self { reader: ws::Reader::new(r, Vec::new()), writer: w }
        }

        async fn read(&mut self) -> Value {
            match self.reader.message().await.unwrap() {
                ws::Message::Text(text) => serde_json::from_str(&text).unwrap(),
                other => panic!("expected text, got {other:?}"),
            }
        }

        async fn send(&mut self, value: Value) {
            self.writer.write_all(&ws::encode(ws::TEXT, value.to_string().as_bytes(), None)).await.unwrap();
        }
    }

    async fn pair() -> (Client, mpsc::UnboundedReceiver<Incoming>, Server) {
        let (client_end, server_end) = tokio::io::duplex(1 << 16);
        let accepting = tokio::spawn(Server::accept(server_end));
        let (client, incoming) = Client::over(client_end).await.unwrap();
        (client, incoming, accepting.await.unwrap())
    }

    #[tokio::test]
    async fn a_request_gets_its_own_answer_whatever_the_order() {
        let (client, _incoming, mut server) = pair().await;
        let client = Arc::new(client);
        let (a, b) = (Arc::clone(&client), Arc::clone(&client));
        let first = tokio::spawn(async move { a.request("thread/read", json!({"threadId": "t1"})).await });
        let one = server.read().await;
        let second = tokio::spawn(async move { b.request("thread/read", json!({"threadId": "t2"})).await });
        let two = server.read().await;
        server.send(json!({"id": two["id"], "result": {"n": 2}})).await;
        server.send(json!({"id": one["id"], "error": {"code": -32600, "message": "no such thread"}})).await;
        assert_eq!(second.await.unwrap().unwrap(), json!({"n": 2}));
        let refused = first.await.unwrap().unwrap_err();
        assert!(!refused.outcome_unknown(), "a refusal is known: {refused}");
        assert!(refused.to_string().contains("no such thread"), "{refused}");
    }

    #[tokio::test]
    async fn a_server_request_is_answered_at_once_and_reported() {
        let (_client, mut incoming, mut server) = pair().await;
        for (id, method, expected) in [
            (7, "item/commandExecution/requestApproval", json!({"id": 7, "result": {"decision": "decline"}})),
            (8, "item/permissions/requestApproval", json!({"id": 8, "result": {"permissions": {}, "scope": "turn"}})),
            (9, "item/tool/requestUserInput", json!({"id": 9, "error": {"code": -32601, "message": "a bot-hq worker does not answer item/tool/requestUserInput"}})),
            (10, "account/chatgptAuthTokens/refresh", json!({"id": 10, "error": {"code": -32601, "message": "a bot-hq worker does not answer account/chatgptAuthTokens/refresh"}})),
        ] {
            server.send(json!({"id": id, "method": method, "params": {"x": 1}})).await;
            assert_eq!(server.read().await, expected, "{method}");
            match incoming.recv().await.unwrap() {
                Incoming::Answered(answered) => assert_eq!(answered.method, method),
                other => panic!("{method}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn notifications_come_in_order_and_the_end_is_told() {
        let (client, mut incoming, mut server) = pair().await;
        for n in 0..3 {
            server.send(json!({"method": "turn/started", "params": {"n": n}})).await;
        }
        for n in 0..3 {
            assert_eq!(incoming.recv().await.unwrap(), Incoming::Notification(Notification { method: "turn/started".into(), params: json!({"n": n}) }));
        }
        let waiting = tokio::spawn(async move { client.request("thread/read", json!({})).await });
        let _ = server.read().await;
        server.writer.write_all(&ws::encode(ws::CLOSE, b"", None)).await.unwrap();
        assert_eq!(incoming.recv().await.unwrap(), Incoming::Closed);
        let ended = waiting.await.unwrap().unwrap_err();
        assert!(matches!(ended, Failure::Closed { .. }) && ended.outcome_unknown(), "{ended}");
    }

    #[tokio::test]
    async fn a_ping_is_answered_with_its_pong() {
        let (_client, _incoming, mut server) = pair().await;
        server.writer.write_all(&ws::encode(ws::PING, b"beat", None)).await.unwrap();
        let frame = server.reader.frame().await.unwrap();
        assert_eq!((frame.opcode, frame.payload), (ws::PONG, b"beat".to_vec()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_with_no_answer_times_out_as_unknown() {
        let (mut client, _incoming, mut server) = pair().await;
        client.timeout = Duration::from_secs(5);
        let asked = tokio::spawn(async move { client.request("turn/start", json!({})).await });
        let _ = server.read().await;
        let failed = asked.await.unwrap().unwrap_err();
        assert!(matches!(failed, Failure::Timeout { .. }) && failed.outcome_unknown(), "{failed}");
    }

    #[tokio::test]
    async fn the_opening_asks_for_the_experimental_methods_and_says_initialized() {
        let (client, _incoming, mut server) = pair().await;
        let opening = tokio::spawn(async move { client.initialize("9.9.9").await });
        let init = server.read().await;
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["clientInfo"]["name"], "bot-hq-planner");
        assert_eq!(init["params"]["capabilities"]["experimentalApi"], true);
        server.send(json!({"id": init["id"], "result": {"codexHome": "/h"}})).await;
        assert_eq!(server.read().await, json!({"method": "initialized", "params": {}}));
        assert_eq!(opening.await.unwrap().unwrap(), json!({"codexHome": "/h"}));
    }

    /// The server requests of Codex 0.172.0 and the answer shapes its schema
    /// accepts (`codex app-server generate-json-schema --experimental`,
    /// `ServerRequest.json` and each `*Response.json`, read 2026-12-06). The
    /// answers are checked against these facts, not against this file's own
    /// table.
    #[test]
    fn every_answer_has_the_shape_the_pinned_schema_requires() {
        const DECLINES: &[(&str, &str, &[&str])] = &[
            // (method, the decision field's schema, its allowed string values)
            ("item/commandExecution/requestApproval", "CommandExecutionApprovalDecision", &["accept", "acceptForSession", "decline", "cancel"]),
            ("item/fileChange/requestApproval", "FileChangeApprovalDecision", &["accept", "acceptForSession", "decline", "cancel"]),
            ("applyPatchApproval", "ReviewDecision", &["approved", "approved_for_session", "denied", "timed_out", "abort"]),
            ("execCommandApproval", "ReviewDecision", &["approved", "approved_for_session", "denied", "timed_out", "abort"]),
        ];
        const REFUSED: &[&str] = &[
            "item/tool/requestUserInput",
            "mcpServer/elicitation/request",
            "item/tool/call",
            "account/chatgptAuthTokens/refresh",
            "attestation/generate",
        ];
        for (method, schema, allowed) in DECLINES {
            let ServerAnswer::Result(answer) = answer_server_request(method) else { panic!("{method} is answered") };
            let decision = answer["decision"].as_str().unwrap_or_else(|| panic!("{method}: {schema} is a string here"));
            assert!(allowed.contains(&decision), "{method}: {decision} is not a {schema}");
            assert!(!decision.starts_with("accept") && !decision.starts_with("approved"), "{method} must refuse");
        }
        // PermissionsRequestApprovalResponse: required `permissions`, a
        // GrantedPermissionProfile OBJECT (`fileSystem`, `network`, both
        // optional); `scope` is "turn" or "session".
        let ServerAnswer::Result(granted) = answer_server_request("item/permissions/requestApproval") else { panic!() };
        assert_eq!(granted["permissions"], json!({}), "an empty grant object, never an array");
        assert!(["turn", "session"].contains(&granted["scope"].as_str().unwrap()));
        for method in REFUSED {
            assert!(matches!(answer_server_request(method), ServerAnswer::Error { code: -32601, .. }), "{method}");
        }
    }

    #[tokio::test]
    async fn dropping_a_quiet_client_closes_the_socket() {
        let (client, incoming, mut server) = pair().await;
        drop(client);
        drop(incoming);
        let ended = tokio::time::timeout(Duration::from_secs(5), server.reader.message()).await;
        assert!(matches!(ended, Ok(Err(_))), "the peer reads the end of the stream: {ended:?}");
    }

    #[tokio::test]
    async fn a_dropped_stream_of_notifications_does_not_end_the_connection() {
        let (client, incoming, mut server) = pair().await;
        drop(incoming);
        server.send(json!({"method": "turn/started", "params": {}})).await;
        let client = Arc::new(client);
        let asking = Arc::clone(&client);
        let asked = tokio::spawn(async move { asking.request("thread/read", json!({})).await });
        let request = server.read().await;
        server.send(json!({"id": request["id"], "result": {"ok": true}})).await;
        assert_eq!(asked.await.unwrap().unwrap(), json!({"ok": true}));
    }

    #[tokio::test]
    async fn a_ping_between_fragments_reaches_the_client_whole() {
        let (_client, mut incoming, mut server) = pair().await;
        let text = json!({"method": "turn/completed", "params": {"n": 1}}).to_string();
        let (head, tail) = text.as_bytes().split_at(10);
        let mut first = ws::encode(ws::TEXT, head, None);
        first[0] &= 0x7f;
        server.writer.write_all(&first).await.unwrap();
        server.writer.write_all(&ws::encode(ws::PING, b"mid", None)).await.unwrap();
        server.writer.write_all(&ws::encode(ws::CONTINUATION, tail, None)).await.unwrap();
        let pong = server.reader.frame().await.unwrap();
        assert_eq!((pong.opcode, pong.payload), (ws::PONG, b"mid".to_vec()));
        assert_eq!(
            incoming.recv().await.unwrap(),
            Incoming::Notification(Notification { method: "turn/completed".into(), params: json!({"n": 1}) })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_given_up_on_in_the_queue_is_never_sent() {
        // A pipe too small for the first request: the writer stalls on it,
        // and the second waits in the queue until both callers give up.
        let (client_end, server_end) = tokio::io::duplex(512);
        let accepting = tokio::spawn(Server::accept(server_end));
        let (mut client, _incoming) = Client::over(client_end).await.unwrap();
        let mut server = accepting.await.unwrap();
        client.timeout = Duration::from_secs(5);
        let client = Arc::new(client);
        let (a, b) = (Arc::clone(&client), Arc::clone(&client));
        let big = "x".repeat(4096);
        let stalled = tokio::spawn(async move { a.request("thread/read", json!({ "pad": big })).await });
        tokio::task::yield_now().await;
        let queued = tokio::spawn(async move { b.request("turn/start", json!({"threadId": "t"})).await });
        let stalled = stalled.await.unwrap().unwrap_err();
        let queued = queued.await.unwrap().unwrap_err();
        assert!(matches!(stalled, Failure::Timeout { .. }) && stalled.outcome_unknown(), "{stalled}");
        assert!(matches!(queued, Failure::NotSent { .. }) && !queued.outcome_unknown(), "{queued}");
        // The server now drains: the first request arrives, the cancelled one
        // never does, and the next frame is whatever is sent after it.
        assert_eq!(server.read().await["method"], "thread/read");
        client.notify("initialized", json!({})).await.unwrap();
        assert_eq!(server.read().await, json!({"method": "initialized", "params": {}}));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_whose_caller_is_aborted_in_the_queue_is_never_sent() {
        let (client_end, server_end) = tokio::io::duplex(512);
        let accepting = tokio::spawn(Server::accept(server_end));
        let (client, _incoming) = Client::over(client_end).await.unwrap();
        let mut server = accepting.await.unwrap();
        let client = Arc::new(client);
        let (a, b) = (Arc::clone(&client), Arc::clone(&client));
        let big = "x".repeat(4096);
        let stalled = tokio::spawn(async move { a.request("thread/read", json!({ "pad": big })).await });
        tokio::task::yield_now().await;
        let queued = tokio::spawn(async move { b.request("turn/start", json!({"threadId": "t"})).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        queued.abort();
        assert!(queued.await.unwrap_err().is_cancelled());
        // The server drains: the stalled request arrives, the aborted one
        // never does, and the next frame is what is sent after it.
        let first = server.read().await;
        assert_eq!(first["method"], "thread/read");
        server.send(json!({"id": first["id"], "result": {}})).await;
        assert_eq!(stalled.await.unwrap().unwrap(), json!({}));
        client.notify("initialized", json!({})).await.unwrap();
        assert_eq!(server.read().await, json!({"method": "initialized", "params": {}}));
    }
}
