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
//! response would only end at the timeout. A request that times out has an
//! UNKNOWN outcome ([`Failure::Timeout`]): the daemon may have done it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Why a request has no result: the server REFUSED it, the connection is
/// GONE (it was never answered), or nothing was heard in time (UNKNOWN: it
/// may have been done).
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Rpc { method: String, error: RpcError },
    Closed { method: String },
    Timeout { method: String, after: Duration },
}

impl Failure {
    /// Whether the daemon may have done what was asked.
    pub fn outcome_unknown(&self) -> bool {
        !matches!(self, Self::Rpc { .. })
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc { method, error } => write!(f, "{method}: {} (code {})", error.message, error.code),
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
        "item/permissions/requestApproval" => ServerAnswer::Result(json!({ "permissions": [], "scope": "turn" })),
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

enum Out {
    Text(String),
    Pong(Vec<u8>),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// One connection to a daemon: a writer task, a reader task, the requests
/// that wait for their answers.
pub struct Client {
    out: mpsc::Sender<Out>,
    pending: Pending,
    next_id: AtomicU64,
    /// How long a request waits for its answer.
    pub timeout: Duration,
}

impl Client {
    /// Open the connection on `stream` (the WebSocket handshake first).
    /// Returns the client and everything the server sends that is not a
    /// response.
    pub async fn over<S>(mut stream: S) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let rest = ws::handshake(&mut stream).await?;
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

        tokio::spawn(async move {
            while let Some(next) = out_rx.recv().await {
                let sent = match next {
                    Out::Text(text) => ws::write_frame(&mut writer, ws::TEXT, text.as_bytes()).await,
                    Out::Pong(data) => ws::write_frame(&mut writer, ws::PONG, &data).await,
                };
                if sent.is_err() {
                    break;
                }
            }
        });

        let routed = Arc::clone(&pending);
        let answers = out.clone();
        tokio::spawn(async move {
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
                        let _ = answers.send(Out::Text(reply(&id, &answer))).await;
                        if in_tx.send(Incoming::Answered(AnsweredRequest { method, params, answer })).is_err() {
                            break;
                        }
                    }
                    (None, Some(method)) => {
                        let params = message.get("params").cloned().unwrap_or(Value::Null);
                        if in_tx.send(Incoming::Notification(Notification { method, params })).is_err() {
                            break;
                        }
                    }
                    (None, None) => {}
                }
            }
            // Every request still waiting fails as `Closed`: it was not answered.
            routed.lock().unwrap_or_else(|p| p.into_inner()).clear();
            let _ = in_tx.send(Incoming::Closed);
        });

        (Self { out, pending, next_id: AtomicU64::new(1), timeout: Duration::from_secs(60) }, in_rx)
    }

    /// Send a request and wait for its answer, or the timeout.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, tx);
        let text = json!({ "id": id, "method": method, "params": params }).to_string();
        if self.out.send(Out::Text(text)).await.is_err() {
            self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            return Err(Failure::Closed { method: method.to_owned() });
        }
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(Failure::Rpc { method: method.to_owned(), error }),
            Ok(Err(_)) => Err(Failure::Closed { method: method.to_owned() }),
            Err(_) => {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                Err(Failure::Timeout { method: method.to_owned(), after: self.timeout })
            }
        }
    }

    /// Send a notification.
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Failure> {
        let text = json!({ "method": method, "params": params }).to_string();
        self.out.send(Out::Text(text)).await.map_err(|_| Failure::Closed { method: method.to_owned() })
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
            (8, "item/permissions/requestApproval", json!({"id": 8, "result": {"permissions": [], "scope": "turn"}})),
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
}
