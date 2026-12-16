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
//! goes to the address the app wrote in the data folder, directly (no proxy,
//! which would see the ticket), and a process that answers there without the
//! app's key is refused.
use super::hook_trust::{
    nonce, read_verify_key, ticket_digest, verified_payload, FINDINGS_ENDPOINT, HOOK_TICKET_ENV, HOOK_TICKET_HEADER,
    POLICY_ENDPOINT,
};
use super::Policy;
use std::path::Path;
use std::time::Duration;

/// How long a strict hook waits for each answer.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(2);

/// Who the hook asks as: read once, in `hooks::run_cli`.
#[derive(Debug, Clone, Default)]
pub struct StrictContext {
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub ticket: Option<String>,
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
    let session = cx.session_id.as_deref().ok_or("this commit has no bot-hq session (BOT_HQ_SESSION_ID is not set)")?;
    let agent = cx.agent.as_deref().ok_or("this commit names no participant (BOT_HQ_AGENT is not set)")?;
    let ticket = cx.ticket.as_deref().ok_or_else(|| format!("this commit carries no hook ticket ({HOOK_TICKET_ENV} is not set)"))?;
    let key = read_verify_key(data_dir).map_err(|e| format!("the app's public key cannot be read: {e:#}"))?;
    let addr = crate::paths::read_signaling_addr(data_dir).ok_or("bot-hq is not running (no signaling address)")?;
    let nonce = nonce().map_err(|e| format!("no fresh nonce: {e:#}"))?;
    let body = serde_json::json!({
        "session_id": session,
        "agent": agent,
        "nonce": nonce.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    })
    .to_string();
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|e| format!("the request could not be prepared: {e}"))?;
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
                format!("the request to bot-hq failed: {e}")
            }
        })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| format!("bot-hq's answer could not be read: {e}"))?;
    if !status.is_success() {
        let said: String = text.chars().take(300).collect();
        return Err(format!("bot-hq answered {status}: {said}"));
    }
    verified_payload(&key, &nonce, session, &ticket_digest(ticket), endpoint, body.as_bytes(), &text)
        .map_err(|e| format!("{e:#}"))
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
