//! The git hooks' strict path, the hook's side (#217 C2b-2).
//!
//! A hook that cannot read the app's boundary probe (`hook_trust::hook_place`)
//! does not read the database or the policy snapshots: it asks the running app
//! at `/hooks/findings` and `/hooks/policy` with its participant's ticket and a
//! fresh nonce, and acts only on an answer signed for exactly that request
//! (`hook_trust::verified_payload`). Every other outcome — no session, no
//! participant, no ticket, no public key, no app, no answer within
//! [`ASK_TIMEOUT`], another status, a bad signature, a malformed payload — is
//! an error here, and the hook refuses on it.
//!
//! The answer's authority is the signature, never the address: the request
//! goes to the address the app wrote in the data folder, only when it is a
//! loopback address, directly (no proxy, which would see the ticket, and no
//! redirect, which would carry it elsewhere), and a process that answers there
//! without the app's key is refused. At most [`MAX_ANSWER`] bytes of an answer
//! are read. The ticket is kept out of `Debug` and out of every error.
use super::hook_trust::{
    nonce, read_verify_key, ticket_digest, verified_payload, FINDINGS_ENDPOINT, HOOK_TICKET_ENV, HOOK_TICKET_HEADER,
    POLICY_ENDPOINT, PRE_PUSH_ENDPOINT,
};
use super::Policy;
use std::path::Path;
use std::time::Duration;

/// How long a strict hook waits for each answer.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(2);

/// The most of an answer a strict hook reads; a longer one is refused unread.
/// The app's signed answers are a few kilobytes (a policy, a findings list).
pub const MAX_ANSWER: usize = 256 * 1024;

/// Who the hook asks as: read once, in `hooks::run_cli`.
#[derive(Clone, Default)]
pub struct StrictContext {
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub ticket: Option<String>,
}

/// The ticket is never printed: a `{:?}` of the context names only whether
/// it has one.
impl std::fmt::Debug for StrictContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StrictContext")
            .field("session_id", &self.session_id)
            .field("agent", &self.agent)
            .field("ticket", &self.ticket.as_ref().map(|_| "[hidden]"))
            .finish()
    }
}

/// The app's address as the data folder holds it, accepted only when it is a
/// loopback address: the app listens on loopback, and the ticket goes nowhere
/// else.
fn loopback_addr(addr: &str) -> Result<std::net::SocketAddr, String> {
    let parsed: std::net::SocketAddr = addr.parse().map_err(|_| "bot-hq's address is not an IP address and port".to_string())?;
    if !parsed.ip().is_loopback() {
        return Err("bot-hq's address is not a loopback address".to_string());
    }
    Ok(parsed)
}

/// Read at most [`MAX_ANSWER`] bytes of `resp`'s body.
async fn bounded_text(mut resp: reqwest::Response) -> Result<String, String> {
    if resp.content_length().is_some_and(|n| n > MAX_ANSWER as u64) {
        return Err(format!("bot-hq's answer is larger than {MAX_ANSWER} bytes"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("bot-hq's answer could not be read: {}", e.without_url()))? {
        if body.len() + chunk.len() > MAX_ANSWER {
            return Err(format!("bot-hq's answer is larger than {MAX_ANSWER} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| "bot-hq's answer is not text".to_string())
}

impl StrictContext {
    /// The session the hook was given, and the participant and ticket of the
    /// runtime whose `git` runs it.
    pub fn from_env(session_id: Option<&str>) -> Self {
        let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Self {
            session_id: session_id.map(str::to_string),
            agent: var("BOT_HQ_AGENT"),
            ticket: var(HOOK_TICKET_ENV),
        }
    }
}

/// An open blocking finding as the app lists it: (id, summary, code ref).
pub type OpenFinding = (String, String, Option<String>);

/// Ask `endpoint` and return its verified payload.
pub async fn ask(data_dir: &Path, endpoint: &str, cx: &StrictContext, timeout: Duration) -> Result<serde_json::Value, String> {
    ask_with(data_dir, endpoint, cx, serde_json::Map::new(), timeout).await
}

/// [`ask`] with more fields in the request (the push hook's ref updates); the
/// session, participant and signing nonce are always the hook's own.
pub async fn ask_with(
    data_dir: &Path,
    endpoint: &str,
    cx: &StrictContext,
    fields: serde_json::Map<String, serde_json::Value>,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let session = cx.session_id.as_deref().ok_or("this hook has no bot-hq session (BOT_HQ_SESSION_ID is not set)")?;
    let agent = cx.agent.as_deref().ok_or("this hook names no participant (BOT_HQ_AGENT is not set)")?;
    let ticket = cx.ticket.as_deref().ok_or_else(|| format!("this hook carries no hook ticket ({HOOK_TICKET_ENV} is not set)"))?;
    let key = read_verify_key(data_dir).map_err(|e| format!("the app's public key cannot be read: {e:#}"))?;
    let addr = crate::paths::read_signaling_addr(data_dir).ok_or("bot-hq is not running (no signaling address)")?;
    let addr = loopback_addr(&addr)?;
    let nonce = nonce().map_err(|e| format!("no fresh nonce: {e:#}"))?;
    let mut request = fields;
    request.insert("session_id".into(), session.into());
    request.insert("agent".into(), agent.into());
    request.insert("nonce".into(), nonce.iter().map(|b| format!("{b:02x}")).collect::<String>().into());
    let body = serde_json::Value::Object(request).to_string();
    // No proxy (it would see the ticket) and no redirect (the ticket would
    // follow it to another address).
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("the request could not be prepared: {}", e.without_url()))?;
    let hidden = |text: String| text.replace(ticket, "[ticket]");
    let resp = client
        .post(format!("http://{addr}{endpoint}"))
        .header("content-type", "application/json")
        .header(HOOK_TICKET_HEADER, ticket)
        .body(body.clone())
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("bot-hq did not answer within {} s", timeout.as_secs_f32())
            } else if e.is_connect() {
                "bot-hq could not be reached".to_string()
            } else {
                hidden(format!("the request to bot-hq failed: {}", e.without_url()))
            }
        })?;
    let status = resp.status();
    let text = bounded_text(resp).await.map_err(hidden)?;
    if !status.is_success() {
        // The status alone: an unsigned body is not repeated, so no part of
        // the ticket can come back in it (a clipped body could carry a prefix
        // the replacement would miss).
        return Err(format!("bot-hq answered {status}"));
    }
    verified_payload(&key, &nonce, session, &ticket_digest(ticket), endpoint, body.as_bytes(), &text)
        .map_err(|e| hidden(format!("{e:#}")))
}

/// The session's open blocking findings, as the app signs them.
pub async fn open_findings(data_dir: &Path, cx: &StrictContext, timeout: Duration) -> Result<Vec<OpenFinding>, String> {
    let payload = ask(data_dir, FINDINGS_ENDPOINT, cx, timeout).await?;
    let open = payload
        .get("open")
        .and_then(|v| v.as_array())
        .ok_or("the signed findings answer has no list")?;
    open.iter()
        .map(|row| match row.as_array().map(Vec::as_slice) {
            Some([uid, summary, code_ref]) => Ok((
                uid.as_str().ok_or("a finding without an id")?.to_string(),
                summary.as_str().ok_or("a finding without a summary")?.to_string(),
                match code_ref {
                    serde_json::Value::Null => None,
                    v => Some(v.as_str().ok_or("a finding whose reference is not text")?.to_string()),
                },
            )),
            _ => Err("a finding the hook cannot read".to_string()),
        })
        .collect()
}

/// The session's resolved policy, as the app signs it.
pub async fn policy(data_dir: &Path, cx: &StrictContext, timeout: Duration) -> Result<Policy, String> {
    let payload = ask(data_dir, POLICY_ENDPOINT, cx, timeout).await?;
    let policy = payload.get("policy").ok_or("the signed policy answer holds no policy")?;
    serde_json::from_value(policy.clone()).map_err(|e| format!("the signed policy cannot be read: {e}"))
}

/// How long a strict push waits for the user's decision, and for a re-run's
/// redemption: as the lenient hook waits.
pub const PUSH_WAIT: Duration = Duration::from_secs(1800);
pub const REDEEM_WAIT: Duration = Duration::from_secs(30);

/// The user's decision on a push, as the app signs it.
#[derive(Debug, PartialEq)]
pub struct PushAnswer {
    pub approved: bool,
    /// The pick as it was made (`Reject — <reason>`), when the app says.
    pub decision: Option<String>,
    /// Who made it, as the app attributes it.
    pub decided_by: Option<String>,
}

/// Ask for the push approval of `fields` (the ref updates, the remote, the
/// label; a re-run's `push_nonce`): the app parks the same card as for a
/// lenient hook and signs the decision when it is made.
pub async fn push_decision(
    data_dir: &Path,
    cx: &StrictContext,
    fields: serde_json::Map<String, serde_json::Value>,
    timeout: Duration,
) -> Result<PushAnswer, String> {
    let payload = ask_with(data_dir, PRE_PUSH_ENDPOINT, cx, fields, timeout).await?;
    let approved = payload
        .get("approved")
        .and_then(serde_json::Value::as_bool)
        .ok_or("the signed push answer says neither approved nor rejected")?;
    let text = |key: &str| payload.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Ok(PushAnswer { approved, decision: text("decision"), decided_by: text("decided_by") })
}

/// Run one of the above from a synchronous hook.
pub fn block_on<T>(fut: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("the hook could not start its runtime: {e}"))?
        .block_on(fut)
}

/// The body of a strict hook's refusal: where it runs, and why it has no
/// answer it can trust.
pub fn refusal_body(place: &str, why: &str) -> String {
    format!(
        "This hook runs where bot-hq's records cannot be read ({place}), so it asks the \
         running app and acts only on its signed answer. It has none: {why}.\n\
         \n\
         The commit is refused. Make sure bot-hq is running, then retry from the \
         participant's own shell. Do NOT bypass with --no-verify.\n"
    )
}

/// The body of a strict pre-push's refusal.
pub fn push_refusal_body(place: &str, why: &str) -> String {
    format!(
        "This hook runs where bot-hq's records cannot be read ({place}), so it asks the \
         running app and acts only on its signed answer. It has none: {why}.\n\
         \n\
         The push is refused. If the wait for the user ran out, the push card may still be \
         in the user's tray, and a later Approve runs this exact push itself: do NOT \
         re-issue it by another route. Otherwise make sure bot-hq is running and push again \
         from the participant's own shell. Do NOT bypass with --no-verify.\n"
    )
}
