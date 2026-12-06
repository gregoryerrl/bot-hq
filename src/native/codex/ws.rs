//! The least of RFC 6455 a client of the worker daemon's socket needs: the
//! opening handshake, and text messages in and out (masked out, as a client
//! must; fragments put together; ping answered; close ended on).
//!
//! The socket is the user's own (a file of mode 600 in a folder of mode 700,
//! measured 2026-12-06), so the server's `Sec-WebSocket-Accept` is not
//! checked: the status line and the `Upgrade` header are. A message larger
//! than [`MAX_MESSAGE`] ends the stream rather than growing without bound.

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest message read (the daemon's own unfragmented limit is 16 MiB,
/// `x-codex-websocket-max-unfragmented-message-bytes`), with room for a
/// fragmented one of the same size.
pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// The longest handshake answer read before it is refused.
const MAX_HEAD: usize = 16 * 1024;

/// The client's opening request. `key` is 16 bytes, base64.
pub fn opening_request(key: &str) -> String {
    format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
}

/// Whether a server's answer head (up to the blank line) accepts the upgrade.
pub fn accepts_upgrade(head: &str) -> bool {
    let mut lines = head.split("\r\n");
    let status_ok = lines.next().is_some_and(|status| {
        let mut parts = status.split_whitespace();
        parts.next().is_some_and(|v| v.starts_with("HTTP/1.1")) && parts.next() == Some("101")
    });
    let upgrade_ok = lines.any(|line| {
        let Some((name, value)) = line.split_once(':') else { return false };
        name.trim().eq_ignore_ascii_case("upgrade") && value.trim().eq_ignore_ascii_case("websocket")
    });
    status_ok && upgrade_ok
}

/// Open the connection: send the request and read the answer's head. Bytes
/// that came after the head are handed back, for the first frame.
pub async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
    stream.write_all(opening_request(&key).as_bytes()).await.context("writing the WebSocket opening")?;
    stream.flush().await.context("writing the WebSocket opening")?;
    let mut got = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).into_owned();
            if !accepts_upgrade(&head) {
                bail!("the daemon did not accept the WebSocket upgrade: {}", head.lines().next().unwrap_or(""));
            }
            return Ok(got[end + 4..].to_vec());
        }
        if got.len() > MAX_HEAD {
            bail!("the daemon's WebSocket answer has no end within {MAX_HEAD} bytes");
        }
        let n = stream.read(&mut chunk).await.context("reading the WebSocket answer")?;
        if n == 0 {
            bail!("the daemon closed the connection during the WebSocket opening");
        }
        got.extend_from_slice(&chunk[..n]);
    }
}

/// One frame's header and payload, as the reader sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

pub const TEXT: u8 = 1;
pub const BINARY: u8 = 2;
pub const CONTINUATION: u8 = 0;
pub const CLOSE: u8 = 8;
pub const PING: u8 = 9;
pub const PONG: u8 = 10;

/// A frame's bytes. `mask` is the client's mask (a client always masks);
/// `None` writes an unmasked frame, as a server does (the tests' stand-in).
pub fn encode(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let masked = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(masked | n as u8),
        n if n < 65536 => {
            out.push(masked | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(masked | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(mask) => {
            out.extend_from_slice(&mask);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// A fresh client mask.
pub fn new_mask() -> [u8; 4] {
    let id = uuid::Uuid::new_v4();
    let b = id.as_bytes();
    [b[0], b[1], b[2], b[3]]
}

/// Reads frames off a stream, starting with bytes already read.
pub struct Reader<R> {
    inner: R,
    buffered: Vec<u8>,
    /// A fragmented message begun and not yet ended. It is kept here, not on
    /// [`Reader::message`]'s stack, because a control frame (a ping) may come
    /// between two fragments and is handed on before the message ends.
    partial: Option<Vec<u8>>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(inner: R, buffered: Vec<u8>) -> Self {
        Self { inner, buffered, partial: None }
    }

    async fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.buffered.len() < n {
            let mut chunk = vec![0u8; (n - self.buffered.len()).clamp(1024, 64 * 1024)];
            let got = self.inner.read(&mut chunk).await.context("reading from the daemon")?;
            if got == 0 {
                bail!("the daemon closed the connection");
            }
            self.buffered.extend_from_slice(&chunk[..got]);
        }
        let rest = self.buffered.split_off(n);
        Ok(std::mem::replace(&mut self.buffered, rest))
    }

    /// The next frame, whole.
    pub async fn frame(&mut self) -> Result<Frame> {
        let head = self.take(2).await?;
        let (fin, opcode, masked) = (head[0] & 0x80 != 0, head[0] & 0x0f, head[1] & 0x80 != 0);
        let len = match head[1] & 0x7f {
            126 => u16::from_be_bytes(self.take(2).await?.try_into().expect("two bytes")) as u64,
            127 => u64::from_be_bytes(self.take(8).await?.try_into().expect("eight bytes")),
            n => n as u64,
        };
        if len > MAX_MESSAGE as u64 {
            bail!("a frame of {len} bytes from the daemon is over the limit");
        }
        let mask = if masked { Some(self.take(4).await?) } else { None };
        let mut payload = self.take(len as usize).await?;
        if let Some(mask) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Ok(Frame { fin, opcode, payload })
    }
}

/// What the reader hands on: a whole text message, a ping to answer, or the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Ping(Vec<u8>),
    Closed,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    /// The next message: fragments put together, pongs passed over. A ping
    /// that comes between fragments is handed on at once; the message it
    /// interrupted is kept and goes on with the next call.
    pub async fn message(&mut self) -> Result<Message> {
        loop {
            let frame = self.frame().await?;
            let whole = match (frame.opcode, self.partial.take()) {
                (PING, partial) => {
                    self.partial = partial;
                    return Ok(Message::Ping(frame.payload));
                }
                (PONG, partial) => {
                    self.partial = partial;
                    continue;
                }
                (CLOSE, _) => return Ok(Message::Closed),
                (TEXT | BINARY, None) => frame.payload,
                (CONTINUATION, Some(mut whole)) => {
                    whole.extend_from_slice(&frame.payload);
                    whole
                }
                (other, _) => bail!("an unexpected frame (opcode {other}) from the daemon"),
            };
            if whole.len() > MAX_MESSAGE {
                bail!("a message from the daemon is over the limit");
            }
            if !frame.fin {
                self.partial = Some(whole);
                continue;
            }
            return String::from_utf8(whole).map(Message::Text).context("a message from the daemon is not UTF-8");
        }
    }
}

/// Write one client frame.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, opcode: u8, payload: &[u8]) -> Result<()> {
    writer.write_all(&encode(opcode, payload, Some(new_mask()))).await.context("writing to the daemon")?;
    writer.flush().await.context("writing to the daemon")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upgrade_is_accepted_only_on_101_with_the_websocket_header() {
        assert!(accepts_upgrade("HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade\r\nupgrade: websocket"));
        assert!(!accepts_upgrade("HTTP/1.1 400 Bad Request\r\nupgrade: websocket"));
        assert!(!accepts_upgrade("HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade"));
        assert!(!accepts_upgrade(""));
    }

    #[test]
    fn a_masked_frame_reads_back_whatever_its_length() {
        for len in [0usize, 5, 125, 126, 65535, 65536, 70000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let bytes = encode(TEXT, &payload, Some([1, 2, 3, 4]));
            let frame = tokio_test_block(async move { Reader::new(&bytes[..], Vec::new()).frame().await.unwrap() });
            assert_eq!(frame, Frame { fin: true, opcode: TEXT, payload }, "length {len}");
        }
    }

    #[tokio::test]
    async fn fragments_make_one_message_and_pongs_are_passed_over() {
        let mut bytes = Vec::new();
        let mut first = encode(TEXT, b"{\"a\":", None);
        first[0] &= 0x7f; // not the last fragment
        bytes.extend(first);
        bytes.extend(encode(PONG, b"", None));
        bytes.extend(encode(CONTINUATION, b"1}", None));
        bytes.extend(encode(PING, b"hi", None));
        bytes.extend(encode(CLOSE, b"", None));
        let mut reader = Reader::new(&bytes[..], Vec::new());
        assert_eq!(reader.message().await.unwrap(), Message::Text("{\"a\":1}".into()));
        assert_eq!(reader.message().await.unwrap(), Message::Ping(b"hi".to_vec()));
        assert_eq!(reader.message().await.unwrap(), Message::Closed);
        assert!(reader.message().await.is_err(), "the stream has ended");
    }

    #[tokio::test]
    async fn a_ping_between_fragments_keeps_the_message_it_interrupted() {
        let mut bytes = Vec::new();
        let mut first = encode(TEXT, b"{\"a\":", None);
        first[0] &= 0x7f;
        bytes.extend(first);
        bytes.extend(encode(PING, b"mid", None));
        let mut middle = encode(CONTINUATION, b"[1,", None);
        middle[0] &= 0x7f;
        bytes.extend(middle);
        bytes.extend(encode(CONTINUATION, b"2]}", None));
        let mut reader = Reader::new(&bytes[..], Vec::new());
        assert_eq!(reader.message().await.unwrap(), Message::Ping(b"mid".to_vec()));
        assert_eq!(reader.message().await.unwrap(), Message::Text("{\"a\":[1,2]}".into()));
    }

    #[tokio::test]
    async fn a_continuation_with_nothing_begun_ends_the_stream() {
        let bytes = encode(CONTINUATION, b"x", None);
        assert!(Reader::new(&bytes[..], Vec::new()).message().await.is_err());
    }

    #[tokio::test]
    async fn bytes_read_with_the_head_are_the_first_frames_start() {
        let frame = encode(TEXT, b"ok", None);
        let mut reader = Reader::new(&frame[1..], frame[..1].to_vec());
        assert_eq!(reader.message().await.unwrap(), Message::Text("ok".into()));
    }

    #[tokio::test]
    async fn a_frame_over_the_limit_ends_the_stream() {
        let mut bytes = vec![0x81, 127];
        bytes.extend_from_slice(&((MAX_MESSAGE as u64) + 1).to_be_bytes());
        assert!(Reader::new(&bytes[..], Vec::new()).frame().await.is_err());
    }

    #[tokio::test]
    async fn the_handshake_keeps_what_follows_the_head() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let serve = tokio::spawn(async move {
            let mut got = vec![0u8; 1024];
            let n = server.read(&mut got).await.unwrap();
            let request = String::from_utf8_lossy(&got[..n]).into_owned();
            let mut answer = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n".to_vec();
            answer.extend(encode(TEXT, b"first", None));
            server.write_all(&answer).await.unwrap();
            request
        });
        let rest = handshake(&mut client).await.unwrap();
        let request = serve.await.unwrap();
        assert!(request.starts_with("GET / HTTP/1.1\r\n") && request.contains("Sec-WebSocket-Version: 13"), "{request}");
        let mut reader = Reader::new(client, rest);
        assert_eq!(reader.message().await.unwrap(), Message::Text("first".into()));
    }

    #[tokio::test]
    async fn a_refused_upgrade_is_an_error() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut got = vec![0u8; 1024];
            let _ = server.read(&mut got).await;
            server.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await.unwrap();
        });
        let err = handshake(&mut client).await.unwrap_err();
        assert!(format!("{err:#}").contains("403"), "{err:#}");
    }

    fn tokio_test_block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }
}
