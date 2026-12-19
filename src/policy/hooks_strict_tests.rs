//! The git hooks' strict path against a real app server and against a fake
//! one (#217 C2b-2). Included by `hooks.rs`.
use super::*;
use crate::policy::hook_strict::{ask, StrictContext};
use crate::policy::hook_trust::{ensure_probe, ensure_signing_key, sign_answer, ticket_digest, verify_key_path, FINDINGS_ENDPOINT, POLICY_ENDPOINT, PRE_PUSH_ENDPOINT};
use crate::signaling::{hook_ticket_for, HookRefusal, SignalingBridge};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

const SECRET: &str = "mcp-secret-s1";
const SHORT: Duration = Duration::from_millis(400);

/// A running app: a real bridge and server on their own runtime, its address
/// written where a hook reads it, a session `s1` with participant `hands`.
struct App {
    data: tempfile::TempDir,
    bridge: Arc<SignalingBridge>,
    rt: tokio::runtime::Runtime,
    _server: crate::signaling::SignalingServer,
}

impl App {
    fn start() -> Self {
        Self::start_signing(true)
    }

    /// `signing`: whether the app has its signing key (false: the key could
    /// not be set at launch).
    fn start_signing(signing: bool) -> Self {
        Self::start_with(signing, false)
    }

    /// `file_db`: a database file, whose writer a test can hold (an
    /// in-memory one otherwise).
    fn start_with(signing: bool, file_db: bool) -> Self {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join(".local")).unwrap();
        std::fs::create_dir_all(data.path().join("config")).unwrap();
        std::fs::write(
            data.path().join("config/general-policy.yaml"),
            "forbidden_in_commits:\n  - Zorblax\n",
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let dir = data.path().to_path_buf();
        let (bridge, server) = rt.block_on(async move {
            let bridge = SignalingBridge::new_with(None, Some(dir.clone()));
            let storage = if file_db {
                std::fs::create_dir_all(dir.join("db")).unwrap();
                crate::storage::Storage::file_for_test(&dir.join("db")).await
            } else {
                crate::storage::Storage::memory().await.unwrap()
            };
            storage.create_session("s1", "t", None).await.unwrap();
            storage.create_session("s2", "t", None).await.unwrap();
            bridge.set_storage(storage).await;
            let key = ensure_signing_key(&dir).unwrap();
            if signing {
                bridge.set_hook_signing_key(key);
            }
            bridge.register_mcp_token("s1", "hands", SECRET);
            let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
            (bridge, server)
        });
        std::fs::write(data.path().join(".local/signaling-addr"), server.local_addr.to_string()).unwrap();
        Self { data, bridge, rt, _server: server }
    }

    fn dir(&self) -> &Path {
        self.data.path()
    }

    fn add_blocking_finding(&self) {
        let bridge = Arc::clone(&self.bridge);
        self.rt.block_on(async move {
            let storage = bridge.storage_handle().await.unwrap();
            storage
                .insert_finding("s1", "f-strict", "eyes", crate::storage::FindingSeverity::Blocking, "a real bug", Some("src/x.rs:1"))
                .await
                .unwrap();
        });
    }
}

fn cx(session: &str, ticket: Option<String>) -> StrictContext {
    StrictContext { session_id: Some(session.into()), agent: Some("hands".into()), ticket }
}

fn valid() -> StrictContext {
    cx("s1", Some(hook_ticket_for(SECRET)))
}

/// A git repository with one staged file holding `text`.
fn staged_repo(text: &str) -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| assert!(crate::process::command("git").args(args).current_dir(repo.path()).output().unwrap().status.success());
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@test"]);
    git(&["config", "user.name", "test"]);
    std::fs::write(repo.path().join("a.txt"), text).unwrap();
    git(&["add", "a.txt"]);
    repo
}

fn message(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("msg");
    std::fs::write(&path, text).unwrap();
    path
}

#[derive(Clone, Copy, Debug)]
enum ProbeState {
    Absent,
    Changed,
    Unreadable,
    Readable,
}

fn set_probe(dir: &Path, state: ProbeState) {
    let path = crate::policy::hook_trust::probe_path(dir);
    let _ = std::fs::remove_file(&path);
    match state {
        ProbeState::Absent => {}
        ProbeState::Changed => std::fs::write(&path, "not the app's probe\n").unwrap(),
        ProbeState::Unreadable => {
            ensure_probe(dir).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
        }
        ProbeState::Readable => ensure_probe(dir).unwrap(),
    }
}

/// Every probe state × every ticket against the running app: only a readable
/// probe takes today's path, and on the strict path only the current
/// runtime's own ticket gets an answer the hook acts on.
#[test]
fn only_a_readable_probe_is_lenient_and_only_a_valid_signed_answer_passes_strict() {
    let app = App::start();
    // Another runtime's ticket, and a runtime registered then revoked.
    app.bridge.register_mcp_token("s2", "hands", "mcp-secret-s2");
    app.bridge.register_mcp_token("s1", "eyes", "mcp-secret-eyes");
    assert!(app.bridge.revoke_mcp_token("s1", "eyes", "mcp-secret-eyes"));
    let tickets: [(&str, StrictContext); 6] = [
        ("absent", cx("s1", None)),
        ("invalid", cx("s1", Some("0".repeat(64)))),
        ("another session's", cx("s1", Some(hook_ticket_for("mcp-secret-s2")))),
        ("revoked", StrictContext { agent: Some("eyes".into()), ..cx("s1", Some(hook_ticket_for("mcp-secret-eyes"))) }),
        ("no session", StrictContext { session_id: None, ..valid() }),
        ("valid", valid()),
    ];
    let repo = staged_repo("clean\n");
    let msg = message(app.dir(), "a clean message\n");
    for probe in [ProbeState::Absent, ProbeState::Changed, ProbeState::Unreadable, ProbeState::Readable] {
        set_probe(app.dir(), probe);
        let place = hook_place(app.dir());
        #[cfg(unix)]
        if matches!(probe, ProbeState::Unreadable) && matches!(place, HookPlace::Lenient) {
            // Running as root: a mode-000 file is still readable. Not this case.
            continue;
        }
        // An unreadable probe is what a sandbox's read deny makes, and Claude
        // Code has no sandbox on Windows; nor can mode bits make the file
        // unreadable there, so this fixture has no such case on Windows.
        #[cfg(not(unix))]
        if matches!(probe, ProbeState::Unreadable) {
            continue;
        }
        assert_eq!(matches!(place, HookPlace::Lenient), matches!(probe, ProbeState::Readable), "{probe:?}");
        for (label, cx) in &tickets {
            let sid = cx.session_id.as_deref();
            let pre = pre_commit_at(&place, app.dir(), None, repo.path(), cx, sid).unwrap();
            let msg_code = commit_msg_at(&place, app.dir(), None, &msg, cx, sid).unwrap();
            // Today's path reads no ticket: no DB at this data dir is fail-open.
            let want = if matches!(place, HookPlace::Lenient) || *label == "valid" { 0 } else { 1 };
            assert_eq!((pre, msg_code), (want, want), "probe {probe:?}, ticket {label}");
        }
    }
    set_probe(app.dir(), ProbeState::Readable);
}

/// The strict path acts on what the app signs: an open blocking finding and
/// a forbidden word (in the message and in the staged lines) refuse.
#[test]
fn the_strict_path_refuses_on_signed_findings_and_forbidden_words() {
    let app = App::start();
    let strict = "test";
    let clean = staged_repo("clean\n");
    let dirty = staged_repo("Zorblax\n");
    assert_eq!(strict_pre_commit(strict, app.dir(), None, clean.path(), &valid(), SHORT), 0);
    assert_eq!(strict_pre_commit(strict, app.dir(), None, dirty.path(), &valid(), SHORT), 1);
    assert_eq!(strict_commit_msg(strict, app.dir(), None, &message(app.dir(), "fine\n"), &valid(), SHORT), 0);
    assert_eq!(strict_commit_msg(strict, app.dir(), None, &message(app.dir(), "say Zorblax\n"), &valid(), SHORT), 1);
    // A comment line is not part of the message, as on today's path.
    assert_eq!(strict_commit_msg(strict, app.dir(), None, &message(app.dir(), "fine\n# Zorblax\n"), &valid(), SHORT), 0);
    // No message file: refused, never let through.
    assert_eq!(strict_commit_msg(strict, app.dir(), None, &app.dir().join("no-such-msg"), &valid(), SHORT), 1);
    app.add_blocking_finding();
    assert_eq!(strict_pre_commit(strict, app.dir(), None, clean.path(), &valid(), SHORT), 1);
    let findings = hook_strict::block_on(hook_strict::open_findings(app.dir(), &valid(), SHORT)).unwrap();
    assert_eq!(findings, vec![("f-strict".to_string(), "a real bug".to_string(), Some("src/x.rs:1".to_string()))]);
}

/// The ticket of a runtime replaced after the hook started is refused.
#[test]
fn a_replaced_runtimes_ticket_is_refused_on_the_strict_path() {
    let app = App::start();
    let repo = staged_repo("clean\n");
    assert_eq!(strict_pre_commit("test", app.dir(), None, repo.path(), &valid(), SHORT), 0);
    app.bridge.register_mcp_token("s1", "hands", "mcp-secret-replacement");
    assert_eq!(strict_pre_commit("test", app.dir(), None, repo.path(), &valid(), SHORT), 1);
    let fresh = cx("s1", Some(hook_ticket_for("mcp-secret-replacement")));
    assert_eq!(strict_pre_commit("test", app.dir(), None, repo.path(), &fresh, SHORT), 0);
}

/// What a fake app on the address does with each request.
#[derive(Clone, Copy, Debug)]
enum Fake {
    /// Signs the right request with the given key, as the app does.
    Valid,
    /// Accepts and never answers.
    Silent,
    /// Signs the right request with a key that is not the app's.
    OtherKey,
    /// Signs with the app's key, for session `s2`.
    OtherSession,
    /// Signs with the app's key, for another nonce.
    OtherNonce,
    /// Signs with the app's key, for the other endpoint.
    OtherEndpoint,
    /// Signs with the app's key, with a payload the hook cannot read.
    BadPayload,
    /// Redirects to the fake's own address with a valid signed answer there
    /// would be; the hook must not follow.
    Redirect,
    /// A correctly signed answer padded past the hook's bound.
    Huge,
    /// An error page that repeats the ticket the hook sent.
    EchoTicket,
    /// Answers 200 with text that is not a signed answer.
    NotSigned,
    /// Answers 500.
    Error,
}

/// Serve one request with `fake` on a fresh port, written as `data`'s app
/// address; `key` is what the fake calls the app's key.
fn fake_app(data: &Path, fake: Fake, key: &ed25519_dalek::SigningKey) -> std::thread::JoinHandle<()> {
    let key = key.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(data.join(".local/signaling-addr"), listener.local_addr().unwrap().to_string()).unwrap();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let (head_end, length) = loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0);
                break (i + 4, length);
            }
        };
        while buf.len() < head_end + length {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let endpoint = head.split_whitespace().nth(1).unwrap_or("").to_string();
        let ticket = head
            .lines()
            .find_map(|l| l.to_ascii_lowercase().starts_with("x-bot-hq-hook-ticket:").then(|| l.split_once(':').unwrap().1.trim().to_string()))
            .unwrap_or_default();
        let request = buf[head_end..head_end + length].to_vec();
        let ask: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let mut nonce = [0u8; 32];
        for (i, c) in ask["nonce"].as_str().unwrap().as_bytes().chunks(2).enumerate() {
            nonce[i] = u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap();
        }
        let payload = if endpoint == FINDINGS_ENDPOINT { r#"{"open":[]}"# } else { r#"{"policy":{}}"# }.to_string();
        let digest = ticket_digest(&ticket);
        let sign = |key: &ed25519_dalek::SigningKey, nonce: &[u8; 32], session: &str, endpoint: &str, payload: String| {
            serde_json::to_string(&sign_answer(key, nonce, session, &digest, endpoint, &request, payload)).unwrap()
        };
        let other_endpoint = if endpoint == FINDINGS_ENDPOINT { POLICY_ENDPOINT } else { FINDINGS_ENDPOINT };
        let mut extra = String::new();
        let (status, body) = match fake {
            Fake::Redirect => {
                extra = format!("location: http://127.0.0.1:9{endpoint}\r\n");
                (307, String::new())
            }
            Fake::Huge => (200, format!("{}{}", sign(&key, &nonce, "s1", &endpoint, payload), " ".repeat(hook_strict::MAX_ANSWER))),
            // The ticket starts where a 300-character clip would cut it.
            Fake::EchoTicket => (500, format!("{}{ticket}", "x".repeat(290))),
            Fake::Silent => {
                std::thread::sleep(Duration::from_secs(3));
                return;
            }
            Fake::Valid => (200, sign(&key, &nonce, "s1", &endpoint, payload)),
            Fake::OtherKey => (200, sign(&ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]), &nonce, "s1", &endpoint, payload)),
            Fake::OtherSession => (200, sign(&key, &nonce, "s2", &endpoint, payload)),
            Fake::OtherNonce => (200, sign(&key, &[9u8; 32], "s1", &endpoint, payload)),
            Fake::OtherEndpoint => (200, sign(&key, &nonce, "s1", other_endpoint, payload)),
            Fake::BadPayload => (200, sign(&key, &nonce, "s1", &endpoint, r#"{"open":"none"}"#.into())),
            Fake::NotSigned => (200, r#"{"open":[]}"#.to_string()),
            Fake::Error => (500, "boom".to_string()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    })
}

/// The request goes only to a loopback address, follows no redirect, reads a
/// bounded answer, and never shows the ticket (EYES's follow-up to C2b-2c).
#[test]
fn the_strict_ask_stays_on_loopback_and_keeps_the_ticket_to_itself() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join(".local")).unwrap();
    let key = ensure_signing_key(data.path()).unwrap();
    let ticket = valid().ticket.unwrap();
    // Not loopback, or not an address: refused before any connection.
    for (addr, why_part) in [("192.0.2.1:80", "not a loopback address"), ("[2001:db8::1]:80", "not a loopback address"), ("localhost:80", "not an IP address")] {
        std::fs::write(data.path().join(".local/signaling-addr"), addr).unwrap();
        let err = hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).unwrap_err();
        assert!(err.contains(why_part), "{addr}: {err}");
    }
    for (fake, why_part) in [(Fake::Redirect, "307"), (Fake::Huge, "larger than"), (Fake::EchoTicket, "500")] {
        let server = fake_app(data.path(), fake, &key);
        let err = hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).unwrap_err();
        assert!(err.contains(why_part), "{fake:?}: {err}");
        assert!(!err.contains(&ticket[..8]), "{fake:?}: the ticket, or a part of it, is shown: {err}");
        assert!(!err.contains("xxxx"), "{fake:?}: an unsigned body is repeated: {err}");
        let _ = server.join();
    }
    let shown = format!("{:?}", valid());
    assert!(!shown.contains(&ticket) && shown.contains("[hidden]"), "{shown}");
}

/// No app, no key, a slow app, or any answer not signed by the app for this
/// very request: refused.
#[test]
fn the_strict_path_refuses_without_the_app_or_a_trusted_answer() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join(".local")).unwrap();
    let repo = staged_repo("clean\n");
    let msg = message(data.path(), "fine\n");
    // Refused, with one of the reasons `why_parts` names.
    let refused = |why_parts: &[&str]| {
        let err = hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).unwrap_err();
        assert!(why_parts.iter().any(|why| err.contains(why)), "{why_parts:?}: {err}");
        assert_eq!(strict_commit_msg("test", data.path(), None, &msg, &valid(), SHORT), 1);
    };
    // No public key yet.
    refused(&["public key"]);
    let key = ensure_signing_key(data.path()).unwrap();
    // No address: the app is closed.
    refused(&["not running"]);
    // An address nobody listens on. The connection fails at once, or (as on
    // Windows, which retries a refused loopback connection for about a
    // second) the short wait ends first: refused either way. The wait's own
    // reason is pinned by the silent app below.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    std::fs::write(data.path().join(".local/signaling-addr"), closed.to_string()).unwrap();
    refused(&["could not be reached", "did not answer"]);
    // The fake itself is right: signed as the app signs, it is accepted.
    let server = fake_app(data.path(), Fake::Valid, &key);
    assert_eq!(strict_commit_msg("test", data.path(), None, &msg, &valid(), SHORT), 0);
    let _ = server.join();
    for (fake, why_part) in [
        (Fake::Silent, "did not answer"),
        (Fake::OtherKey, "not signed for this request"),
        (Fake::OtherSession, "not signed for this request"),
        (Fake::OtherNonce, "not signed for this request"),
        (Fake::OtherEndpoint, "not signed for this request"),
        (Fake::NotSigned, "not a signed answer"),
        (Fake::Error, "500"),
    ] {
        let server = fake_app(data.path(), fake, &key);
        let err = hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).unwrap_err();
        assert!(err.contains(why_part), "{fake:?}: {err}");
        let _ = server.join();
        // The same fake behind the pre-commit hook refuses the commit.
        let server = fake_app(data.path(), fake, &key);
        assert_eq!(strict_pre_commit("test", data.path(), None, repo.path(), &valid(), SHORT), 1, "{fake:?}");
        let _ = server.join();
    }
    // Correctly signed, but a payload the hook cannot read.
    let server = fake_app(data.path(), Fake::BadPayload, &key);
    let err = hook_strict::block_on(hook_strict::open_findings(data.path(), &valid(), SHORT)).unwrap_err();
    assert!(err.contains("no list"), "{err}");
    let _ = server.join();
    // The public key rolled over: answers under the old key are refused.
    let rolled = ed25519_dalek::SigningKey::from_bytes(&[3u8; 32]);
    let public: String = rolled.verifying_key().to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(verify_key_path(data.path()), format!("{public}\n")).unwrap();
    let server = fake_app(data.path(), Fake::Valid, &key);
    let err = hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).unwrap_err();
    assert!(err.contains("not signed for this request"), "{err}");
    let _ = server.join();
    let server = fake_app(data.path(), Fake::Valid, &rolled);
    assert!(hook_strict::block_on(ask(data.path(), FINDINGS_ENDPOINT, &valid(), SHORT)).is_ok());
    let _ = server.join();
}

/// One branch created: a fast-forward push.
fn new_branch() -> Vec<PushUpdate> {
    vec![PushUpdate {
        local_ref: "refs/heads/work".into(),
        local_oid: "a".repeat(40),
        remote_ref: "refs/heads/work".into(),
        remote_oid: "0".repeat(40),
    }]
}

impl App {
    fn set_policy(&self, yaml: &str) {
        std::fs::write(self.dir().join("config/general-policy.yaml"), yaml).unwrap();
    }

    /// Run the strict pre-push on its own thread; the card it parks, if any,
    /// and its exit code.
    fn push(&self, cx: StrictContext, push_nonce: Option<&str>, wait: Duration) -> (Option<String>, std::thread::JoinHandle<i32>) {
        let mut events = self.bridge.subscribe();
        let dir = self.dir().to_path_buf();
        let nonce = push_nonce.map(str::to_string);
        let hook = std::thread::spawn(move || strict_pre_push("test", &dir, Some("origin"), nonce.as_deref(), &cx, &new_branch, wait));
        // A card, or the hook's end without one (then nothing was parked).
        let card = self.rt.block_on(async {
            for _ in 0..100 {
                match tokio::time::timeout(Duration::from_millis(50), events.recv()).await {
                    Ok(Ok(crate::signaling::SignalingEvent::PendingChoice(row))) => return Some(row.choice_id),
                    Ok(Ok(_)) => continue,
                    Ok(Err(_)) => return None,
                    Err(_) if hook.is_finished() => return None,
                    Err(_) => continue,
                }
            }
            None
        });
        (card, hook)
    }

    fn answer(&self, card: &str, pick: &str) {
        let bridge = Arc::clone(&self.bridge);
        let (card, pick) = (card.to_string(), pick.to_string());
        self.rt.block_on(async move { bridge.resolve_choice(&card, pick).await.unwrap() });
    }

    fn open_cards(&self) -> usize {
        let bridge = Arc::clone(&self.bridge);
        self.rt.block_on(async move { bridge.list_pending_tray_open().await.unwrap().len() })
    }
}

/// A push on the strict path parks the same card as a lenient hook and acts
/// on the signed decision: Approve pushes, Reject refuses with the decision
/// as made.
#[test]
fn a_strict_push_waits_for_the_users_signed_decision() {
    let app = App::start();
    app.set_policy("push_gate: ask\n");
    let (card, hook) = app.push(valid(), None, Duration::from_secs(20));
    let card = card.expect("the push parked a card");
    app.answer(&card, "Approve");
    assert_eq!(hook.join().unwrap(), 0, "approved");

    let (card, hook) = app.push(valid(), None, Duration::from_secs(20));
    app.answer(&card.expect("a second card"), "Reject — wait for the review");
    assert_eq!(hook.join().unwrap(), 1, "rejected");
}

/// No card is parked, and the push is refused, when the session has an open
/// blocking finding or the hook's ticket is not its participant's; with
/// `push_gate: auto` it goes without a card.
#[test]
fn a_strict_push_is_refused_before_any_card_without_a_clean_session_and_a_ticket() {
    let app = App::start();
    app.set_policy("push_gate: auto\n");
    let (card, hook) = app.push(valid(), None, SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 0), "auto: no card");

    app.set_policy("push_gate: ask\n");
    let (card, hook) = app.push(cx("s1", Some("0".repeat(64))), None, SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 1), "a wrong ticket");
    let (card, hook) = app.push(cx("s1", None), None, SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 1), "no ticket");

    app.add_blocking_finding();
    let (card, hook) = app.push(valid(), None, SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 1), "an open blocking finding");
    assert_eq!(app.open_cards(), 0);
}

impl App {
    /// The signed push route asked directly, with `ticket` and `extra` fields.
    fn ask_push(&self, ticket: &str, extra: serde_json::Value) -> Result<(), HookRefusal> {
        let ask = self.spawn_push(ticket, extra);
        self.rt
            .block_on(async move { tokio::time::timeout(Duration::from_secs(5), ask).await })
            .expect("the push route answered at once")
            .unwrap()
    }

    /// The signed push route asked on the app's runtime: its task.
    fn spawn_push(&self, ticket: &str, extra: serde_json::Value) -> tokio::task::JoinHandle<Result<(), HookRefusal>> {
        let mut body = serde_json::json!({
            "session_id": "s1",
            "agent": "hands",
            "nonce": "ab".repeat(32),
            "remote": "origin",
            "updates": new_branch(),
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let bridge = Arc::clone(&self.bridge);
        let ticket = ticket.to_string();
        self.rt.spawn(async move {
            let bytes = serde_json::to_vec(&body).unwrap();
            bridge.hook_answer(PRE_PUSH_ENDPOINT, Some(&ticket), &bytes).await.map(|_| ())
        })
    }

    /// Hold the database writer (a file database) until the returned
    /// transaction is committed.
    fn hold_writer(&self) -> sqlx::Transaction<'static, sqlx::Sqlite> {
        let bridge = Arc::clone(&self.bridge);
        self.rt.block_on(async move { bridge.storage_handle().await.unwrap().hold_writer().await })
    }

    /// Wait up to 5 s for the tray to hold no open card.
    fn cards_drain(&self) -> bool {
        for _ in 0..100 {
            if self.open_cards() == 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

/// A re-run's nonce is never redeemed on the strict path: the hook refuses
/// it before asking, the signed route refuses it without a card, and an
/// approval nonce the app holds stays unclaimed for the app's own re-run.
#[test]
fn a_strict_rerun_nonce_is_never_redeemed_or_carded() {
    let app = App::start();
    app.set_policy("push_gate: ask\n");
    let updates: Vec<crate::policy::PushRef> = serde_json::from_value(serde_json::json!(new_branch())).unwrap();
    let refspecs = crate::policy::push_refspecs(&updates).unwrap();
    let nonce = app.bridge.mint_push_nonce("s1", "c1", refspecs.clone());

    let (card, hook) = app.push(valid(), Some(&nonce), SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 1), "the hook refuses a nonce");
    let refused = app.ask_push(&hook_ticket_for(SECRET), serde_json::json!({ "push_nonce": nonce }));
    assert!(matches!(refused, Err(HookRefusal::BadRequest(_))), "{refused:?}");
    assert_eq!(app.open_cards(), 0);
    assert!(app.bridge.redeem_push_nonce("s1", &nonce, &refspecs).is_ok(), "the nonce was not claimed");
}

/// With no signing key, the signed push route answers "unavailable" before
/// it parks a card or reads anything.
#[test]
fn a_strict_push_without_a_signer_parks_nothing() {
    let app = App::start_signing(false);
    app.set_policy("push_gate: ask\n");
    let refused = app.ask_push(&hook_ticket_for(SECRET), serde_json::json!({}));
    assert!(
        matches!(&refused, Err(HookRefusal::Unavailable(why)) if why.contains("signing key")),
        "{refused:?}"
    );
    let (card, hook) = app.push(valid(), None, SHORT);
    assert_eq!((card, hook.join().unwrap()), (None, 1));
    assert_eq!(app.open_cards(), 0);
}

/// A participant replaced while its push card waits: the card is withdrawn
/// at once (it never stays actionable for a retired ticket) and the hook gets
/// no signed decision.
#[test]
fn a_strict_push_card_is_withdrawn_when_its_participant_is_replaced() {
    let app = App::start();
    app.set_policy("push_gate: ask\n");
    let (card, hook) = app.push(valid(), None, Duration::from_secs(20));
    card.expect("the push parked a card");
    assert_eq!(app.open_cards(), 1);
    app.bridge.register_mcp_token("s1", "hands", "mcp-secret-s1-replacement");
    assert!(app.cards_drain(), "the card was withdrawn");
    assert_eq!(hook.join().unwrap(), 1, "the old ticket's push is not approved");
}

/// A hook that stops waiting (its bound ran out, or it was killed) leaves no
/// card behind: there is nothing for a late Approve to run.
#[test]
fn a_strict_push_card_is_withdrawn_when_the_hook_stops_waiting() {
    let app = App::start();
    app.set_policy("push_gate: ask\n");
    let (card, hook) = app.push(valid(), None, Duration::from_secs(1));
    card.expect("the push parked a card");
    assert_eq!(hook.join().unwrap(), 1, "no decision within the bound");
    assert!(app.cards_drain(), "the card was withdrawn");
}

/// A strict push admitted with a current ticket, then kept waiting for the
/// database writer while its participant is replaced, writes no card and
/// supersedes nothing: the ticket is checked under the writer, at the same
/// write that would retire the same participant's pending push card.
#[test]
fn a_strict_push_retired_behind_the_writer_parks_nothing_and_supersedes_nothing() {
    let app = App::start_with(true, true);
    app.set_policy("push_gate: ask\n");
    // The same participant's pending push card, as its new runtime's
    // lenient hook parks it (same question: no branch label).
    let bridge = Arc::clone(&app.bridge);
    let kept = app.rt.spawn(async move {
        bridge
            .request_gate_decision(
                "s1".into(),
                "hands".into(),
                "Allow `git push` in this session's repo?".into(),
                vec!["Approve".into(), "Reject".into()],
                crate::signaling::ApprovalContext {
                    kind: crate::policy::ViolationKind::PushGate,
                    action: crate::policy::push_gate_action(None),
                    detail: None,
                    command: None,
                },
            )
            .await
    });
    let mut kept_card = None;
    for _ in 0..100 {
        let bridge = Arc::clone(&app.bridge);
        if let Some(row) = app.rt.block_on(async move { bridge.list_pending_tray_open().await.unwrap() }).first() {
            kept_card = Some(row.choice_id.clone());
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let kept_card = kept_card.expect("the kept card was parked");

    let writer = app.hold_writer();
    let old = app.spawn_push(&hook_ticket_for(SECRET), serde_json::json!({}));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!old.is_finished(), "admitted, it waits for the writer");
    app.bridge.register_mcp_token("s1", "hands", "mcp-secret-s1-replacement");
    app.rt.block_on(writer.commit()).unwrap();
    let refused = app.rt.block_on(async move { tokio::time::timeout(Duration::from_secs(5), old).await }).unwrap().unwrap();
    assert!(refused.is_err(), "{refused:?}");

    let bridge = Arc::clone(&app.bridge);
    let card = kept_card.clone();
    assert!(app.rt.block_on(async move { bridge.has_pending_choice(&card).await }), "the kept card was not superseded");
    let open = {
        let bridge = Arc::clone(&app.bridge);
        app.rt.block_on(async move { bridge.list_pending_tray_open().await.unwrap() })
    };
    assert_eq!(open.iter().map(|r| r.choice_id.as_str()).collect::<Vec<_>>(), [kept_card.as_str()]);
    assert!(!kept.is_finished(), "the kept card still waits for its decision");
}

/// A strict push whose wait is dropped before its card exists in the tray
/// (here while its write waits for the database writer) leaves nothing
/// parked: the withdrawal is armed before the in-memory park.
#[test]
fn a_strict_push_dropped_before_its_card_was_written_leaves_nothing_parked() {
    let app = App::start_with(true, true);
    app.set_policy("push_gate: ask\n");
    let writer = app.hold_writer();
    let ask = app.spawn_push(&hook_ticket_for(SECRET), serde_json::json!({}));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!ask.is_finished(), "admitted, it waits for the writer");
    let in_memory = |app: &App| {
        let bridge = Arc::clone(&app.bridge);
        app.rt.block_on(async move { bridge.pending_choice_count().await })
    };
    assert_eq!(in_memory(&app), 1, "parked in memory, not yet written");
    ask.abort();
    app.rt.block_on(writer.commit()).unwrap();
    for _ in 0..100 {
        if in_memory(&app) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(in_memory(&app), 0, "the in-memory park was withdrawn");
    assert_eq!(app.open_cards(), 0, "no card in the tray");
}

/// A person's commit with the app closed and the probe readable: today's
/// path, which needs no app.
#[test]
fn a_persons_commit_with_the_app_closed_and_a_readable_probe_passes() {
    let data = tempfile::tempdir().unwrap();
    ensure_probe(data.path()).unwrap();
    let place = hook_place(data.path());
    assert_eq!(place, HookPlace::Lenient);
    let repo = staged_repo("clean\n");
    let msg = message(data.path(), "fine\n");
    let none = StrictContext::default();
    assert_eq!(pre_commit_at(&place, data.path(), None, repo.path(), &none, None).unwrap(), 0);
    assert_eq!(commit_msg_at(&place, data.path(), None, &msg, &none, None).unwrap(), 0);
}
