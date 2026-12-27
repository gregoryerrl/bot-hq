//! The running app's signed answers to a git hook on its strict path (#217
//! C2b-2, `policy::hook_trust`).
//!
//! A hook inside a worker's sandbox cannot read the database, `hook-token` or
//! the policy snapshots. It presents its participant's **hook ticket** and asks
//! here; the answer is signed with the app's key for exactly that request.
//!
//! The ticket is derived from the participant's per-spawn MCP secret
//! ([`hook_ticket_for`]), so it has that secret's lifecycle with no registry of
//! its own: minted at each spawn, gone when the runtime is replaced or revoked.
//! It is one-way: holding the ticket does not give the MCP secret. It
//! authorizes only these read-only answers about its own session; a worker
//! that reads it learns nothing its own `git commit` would not ask for.
use super::*;
use crate::policy::hook_trust::{sign_answer, ticket_digest, SignedAnswer};
use serde_json::json;

pub use crate::policy::hook_trust::{COMPACT_STATE_ENDPOINT, FINDINGS_ENDPOINT, HOOK_TICKET_ENV, HOOK_TICKET_HEADER, POLICY_ENDPOINT, PRE_PUSH_ENDPOINT};

/// The ticket for a participant whose MCP secret is `mcp_token`.
pub fn hook_ticket_for(mcp_token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"bhq-hook-ticket/v1\0");
    h.update(mcp_token.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What a strict-path request carries.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct HookAsk {
    pub session_id: String,
    pub agent: String,
    /// 64 hex characters, fresh per request.
    pub nonce: String,
}

/// Why a strict-path request got no signed answer. The status the route
/// answers with; the hook refuses on any of them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HookRefusal {
    BadRequest(String),
    Unauthorized,
    Unavailable(String),
    /// The push route's own refusal (a paused session's 423), passed on as
    /// it is: unsigned, so the hook refuses on it.
    Status(u16, String),
}

impl SignalingBridge {
    /// Register the app's signing key for the strict-path answers. Called
    /// once from `main.rs`; with no key the endpoints answer "unavailable" and
    /// the hooks refuse.
    pub fn set_hook_signing_key(&self, key: ed25519_dalek::SigningKey) {
        *self.hook_signing_key.lock().unwrap_or_else(|p| p.into_inner()) = Some(key);
    }

    /// Does `presented` belong to the runtime registered for `(session, agent)`
    /// now? Constant-time, and false for a pair with no runtime.
    pub(crate) fn hook_ticket_matches(&self, session_id: &str, agent: &str, presented: Option<&str>) -> bool {
        let Some(presented) = presented else { return false };
        let tokens = self.mcp_tokens.lock().unwrap_or_else(|p| p.into_inner());
        ticket_is_current(&tokens, session_id, agent, presented)
    }

    /// The signed answer to `request` (the exact body bytes) on `endpoint`.
    pub(crate) async fn hook_answer(
        &self,
        endpoint: &str,
        presented_ticket: Option<&str>,
        request: &[u8],
    ) -> Result<SignedAnswer, HookRefusal> {
        let ask: HookAsk = serde_json::from_slice(request)
            .map_err(|e| HookRefusal::BadRequest(format!("bad request: {e}")))?;
        let nonce = decode_nonce(&ask.nonce).ok_or_else(|| HookRefusal::BadRequest("the nonce is not 64 hex characters".into()))?;
        if !self.hook_ticket_matches(&ask.session_id, &ask.agent, presented_ticket) {
            return Err(HookRefusal::Unauthorized);
        }
        let ticket = presented_ticket.unwrap_or_default();
        // Before anything is read or parked: an answer that could not be
        // signed would leave a card or a claim behind for nothing.
        let key = self
            .hook_signing_key
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or_else(|| HookRefusal::Unavailable("the app has no signing key".into()))?;
        let payload = match endpoint {
            COMPACT_STATE_ENDPOINT => {
                let read = self.compact_state(&ask.session_id, &ask.agent);
                let state = tokio::time::timeout(std::time::Duration::from_millis(1500), read).await
                    .ok().and_then(Result::ok).ok_or_else(|| HookRefusal::Unavailable("state unavailable".into()))?;
                json!(state).to_string()
            }
            FINDINGS_ENDPOINT => {
                let storage = self
                    .storage_handle()
                    .await
                    .ok_or_else(|| HookRefusal::Unavailable("the app has no database open".into()))?;
                let open = storage
                    .open_blocking_findings_for_session(&ask.session_id)
                    .await
                    .map_err(|e| HookRefusal::Unavailable(format!("the findings could not be read: {e}")))?;
                json!({
                    "open": open
                        .into_iter()
                        .map(|f| json!([f.finding_uid, f.summary, f.code_ref]))
                        .collect::<Vec<_>>()
                })
                .to_string()
            }
            POLICY_ENDPOINT => {
                let policy = self
                    .resolve_policy_for(&ask.session_id)
                    .await
                    .map_err(|e| HookRefusal::Unavailable(format!("the session's policy could not be read: {e}")))?;
                json!({ "policy": policy }).to_string()
            }
            // The push decision, as `/hooks/pre-push` makes it: the request
            // carries the hook's ref updates, and the answer waits for the
            // user's pick on the same card. The card is fenced by the ticket:
            // withdrawn when it retires or the hook stops waiting, and it
            // carries no command for a late approve to run. No re-run nonce
            // is redeemed here. The ticket is checked again below before the
            // decision is signed.
            PRE_PUSH_ENDPOINT => {
                let mut request: serde_json::Value = serde_json::from_slice(request)
                    .map_err(|e| HookRefusal::BadRequest(format!("bad request: {e}")))?;
                if request.get("push_nonce").is_some_and(|n| !n.is_null()) {
                    return Err(HookRefusal::BadRequest(
                        "a re-run's approval nonce is redeemed only by a hook that reads bot-hq's records".into(),
                    ));
                }
                // The ticket's own session and participant, whatever else the
                // body says. `nonce` is the signing nonce here, never a push
                // nonce.
                request["session_id"] = json!(ask.session_id);
                request["agent"] = json!(ask.agent);
                request["nonce"] = serde_json::Value::Null;
                let still_valid: super::StillValid = {
                    let (me, session_id, agent, ticket) =
                        (self.me.clone(), ask.session_id.clone(), ask.agent.clone(), ticket.to_string());
                    std::sync::Arc::new(move || {
                        me.upgrade().is_some_and(|bridge| bridge.hook_ticket_matches(&session_id, &agent, Some(&ticket)))
                    })
                };
                let (status, text) =
                    crate::signaling::server::pre_push_reply_for(self, &request, Some(still_valid)).await;
                if status != hyper::StatusCode::OK {
                    return Err(HookRefusal::Status(status.as_u16(), text));
                }
                text
            }
            other => return Err(HookRefusal::BadRequest(format!("no such endpoint {other}"))),
        };
        #[cfg(test)]
        test_hold::wait(self, &ask.session_id).await;
        // The reads above awaited, and the runtime may have been replaced or
        // revoked meanwhile. Check the ticket again and sign under the same
        // lock, so a retired ticket never receives a signed answer.
        let tokens = self.mcp_tokens.lock().unwrap_or_else(|p| p.into_inner());
        if !ticket_is_current(&tokens, &ask.session_id, &ask.agent, ticket) {
            return Err(HookRefusal::Unauthorized);
        }
        let answer = sign_answer(&key, &nonce, &ask.session_id, &ticket_digest(ticket), endpoint, request, payload);
        drop(tokens);
        Ok(answer)
    }
}

fn ticket_is_current(
    tokens: &std::collections::HashMap<String, String>,
    session_id: &str,
    agent: &str,
    presented: &str,
) -> bool {
    use subtle::ConstantTimeEq;
    tokens
        .get(&format!("{session_id}:{agent}"))
        .is_some_and(|token| bool::from(hook_ticket_for(token).as_bytes().ct_eq(presented.as_bytes())))
}

/// A test seam: hold a request after its reads and before its signing claim.
/// Armed for one bridge and one session, so a parallel test's request on
/// another bridge never takes it; the held request waits at most 10 s.
#[cfg(test)]
pub(crate) mod test_hold {
    use super::SignalingBridge;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;
    use tokio::sync::Notify;

    type Key = (usize, String);
    type Holds = Mutex<HashMap<Key, (Arc<Notify>, Arc<Notify>)>>;
    fn holds() -> &'static Holds {
        static HOLDS: OnceLock<Holds> = OnceLock::new();
        HOLDS.get_or_init(Default::default)
    }
    fn key(bridge: &SignalingBridge, session_id: &str) -> Key {
        (bridge as *const SignalingBridge as usize, session_id.to_string())
    }

    /// Hold the next request on `bridge` for `session_id`: (reached, release).
    pub(crate) fn arm(bridge: &SignalingBridge, session_id: &str) -> (Arc<Notify>, Arc<Notify>) {
        let pair = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        holds().lock().unwrap().insert(key(bridge, session_id), pair.clone());
        pair
    }

    pub(super) async fn wait(bridge: &SignalingBridge, session_id: &str) {
        let held = holds().lock().unwrap().remove(&key(bridge, session_id));
        if let Some((reached, release)) = held {
            reached.notify_one();
            tokio::time::timeout(Duration::from_secs(10), release.notified())
                .await
                .expect("a held hook request was never released");
        }
    }
}

fn decode_nonce(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in text.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::hook_trust::{ensure_signing_key, nonce, read_verify_key, verified_payload};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    async fn bridge_with_key(data: &Path) -> Arc<SignalingBridge> {
        let bridge = SignalingBridge::new_with(None, Some(data.to_path_buf()));
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.set_storage(storage).await;
        bridge.set_hook_signing_key(ensure_signing_key(data).unwrap());
        bridge
    }

    fn ask(session: &str, agent: &str, nonce: &[u8; 32]) -> Vec<u8> {
        json!({"session_id": session, "agent": agent, "nonce": hex(nonce)}).to_string().into_bytes()
    }

    #[tokio::test]
    async fn a_signed_answer_is_given_only_for_the_current_runtimes_ticket() {
        let data = tempfile::tempdir().unwrap();
        let bridge = bridge_with_key(data.path()).await;
        bridge.register_mcp_token("s1", "hands", "mcp-secret-1");
        let ticket = hook_ticket_for("mcp-secret-1");
        assert_ne!(ticket, "mcp-secret-1");
        let n = nonce().unwrap();
        let body = ask("s1", "hands", &n);
        let public = read_verify_key(data.path()).unwrap();
        for endpoint in [FINDINGS_ENDPOINT, POLICY_ENDPOINT] {
            let answer = bridge.hook_answer(endpoint, Some(&ticket), &body).await.unwrap();
            let text = serde_json::to_string(&answer).unwrap();
            let payload = verified_payload(&public, &n, "s1", &ticket_digest(&ticket), endpoint, &body, &text).unwrap();
            if endpoint == FINDINGS_ENDPOINT {
                assert_eq!(payload, json!({"open": []}));
            } else {
                assert!(payload.get("policy").is_some(), "{payload}");
            }
        }
        // No ticket, a wrong one, another agent's pair, another session.
        for (t, b) in [
            (None, ask("s1", "hands", &n)),
            (Some("0".repeat(64)), ask("s1", "hands", &n)),
            (Some(ticket.clone()), ask("s1", "eyes", &n)),
            (Some(ticket.clone()), ask("s2", "hands", &n)),
        ] {
            assert_eq!(bridge.hook_answer(FINDINGS_ENDPOINT, t.as_deref(), &b).await.unwrap_err(), HookRefusal::Unauthorized);
        }
        // A replaced runtime's ticket stops working; the new one works.
        bridge.register_mcp_token("s1", "hands", "mcp-secret-2");
        assert_eq!(bridge.hook_answer(FINDINGS_ENDPOINT, Some(&ticket), &body).await.unwrap_err(), HookRefusal::Unauthorized);
        let fresh = hook_ticket_for("mcp-secret-2");
        assert!(bridge.hook_answer(FINDINGS_ENDPOINT, Some(&fresh), &body).await.is_ok());
        // A revoked runtime's ticket stops working.
        assert!(bridge.revoke_mcp_token("s1", "hands", "mcp-secret-2"));
        assert_eq!(bridge.hook_answer(FINDINGS_ENDPOINT, Some(&fresh), &body).await.unwrap_err(), HookRefusal::Unauthorized);
    }

    #[tokio::test]
    async fn the_findings_answer_lists_the_sessions_open_blocking_findings() {
        let data = tempfile::tempdir().unwrap();
        let bridge = bridge_with_key(data.path()).await;
        bridge.register_mcp_token("s1", "hands", "mcp-secret");
        let storage = bridge.storage_handle().await.unwrap();
        storage
            .insert_finding("s1", "f-1", "eyes", crate::storage::FindingSeverity::Blocking, "a real bug", Some("src/x.rs:1"))
            .await
            .unwrap();
        let ticket = hook_ticket_for("mcp-secret");
        let n = nonce().unwrap();
        let body = ask("s1", "hands", &n);
        let answer = bridge.hook_answer(FINDINGS_ENDPOINT, Some(&ticket), &body).await.unwrap();
        let payload = verified_payload(
            &read_verify_key(data.path()).unwrap(),
            &n,
            "s1",
            &ticket_digest(&ticket),
            FINDINGS_ENDPOINT,
            &body,
            &serde_json::to_string(&answer).unwrap(),
        )
        .unwrap();
        let open = payload["open"].as_array().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0][1], "a real bug");
        assert_eq!(open[0][2], "src/x.rs:1");
    }

    #[tokio::test]
    async fn no_key_a_bad_nonce_or_a_bad_body_gets_no_answer() {
        let data = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::new_with(None, Some(data.path().to_path_buf()));
        bridge.register_mcp_token("s1", "hands", "mcp-secret");
        let ticket = hook_ticket_for("mcp-secret");
        let n = nonce().unwrap();
        assert!(matches!(
            bridge.hook_answer(POLICY_ENDPOINT, Some(&ticket), &ask("s1", "hands", &n)).await,
            Err(HookRefusal::Unavailable(_))
        ));
        bridge.set_hook_signing_key(ensure_signing_key(data.path()).unwrap());
        let short = json!({"session_id": "s1", "agent": "hands", "nonce": "abcd"}).to_string();
        assert!(matches!(bridge.hook_answer(POLICY_ENDPOINT, Some(&ticket), short.as_bytes()).await, Err(HookRefusal::BadRequest(_))));
        assert!(matches!(bridge.hook_answer(POLICY_ENDPOINT, Some(&ticket), b"not json").await, Err(HookRefusal::BadRequest(_))));
        assert!(matches!(
            bridge.hook_answer("/hooks/other", Some(&ticket), &ask("s1", "hands", &n)).await,
            Err(HookRefusal::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn a_request_held_through_a_replacement_or_a_revocation_is_not_signed() {
        let data = tempfile::tempdir().unwrap();
        let bridge = bridge_with_key(data.path()).await;
        // A session no other test uses, on this test's own bridge.
        const S: &str = "s-held-request";
        bridge.storage_handle().await.unwrap().create_session(S, "t", None).await.unwrap();
        let bounded = |n: Arc<tokio::sync::Notify>| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), n.notified())
                .await
                .expect("the request never reached its hold");
        };
        let mut cases: Vec<(&str, Option<&str>)> = vec![];
        bridge.storage_handle().await.unwrap().ensure_session_roster(S, 2).await.unwrap();
        for endpoint in [FINDINGS_ENDPOINT, POLICY_ENDPOINT, COMPACT_STATE_ENDPOINT] {
            cases.extend([(endpoint, Some("replace")), (endpoint, Some("revoke")), (endpoint, None)]);
        }
        for (i, (endpoint, retire)) in cases.into_iter().enumerate() {
            let secret = format!("mcp-secret-{i}");
            bridge.register_mcp_token(S, "hands", &secret);
            let ticket = hook_ticket_for(&secret);
            let body = ask(S, "hands", &nonce().unwrap());
            let (reached, release) = test_hold::arm(&bridge, S);
            let held = {
                let bridge = bridge.clone();
                tokio::spawn(async move { bridge.hook_answer(endpoint, Some(&ticket), &body).await })
            };
            // The request passed its first check and its reads; now retire it.
            bounded(reached).await;
            match retire {
                Some("replace") => bridge.register_mcp_token(S, "hands", &format!("{secret}-new")),
                Some(_) => assert!(bridge.revoke_mcp_token(S, "hands", &secret)),
                None => {}
            }
            release.notify_one();
            let answer = tokio::time::timeout(std::time::Duration::from_secs(10), held)
                .await
                .expect("the held request never finished")
                .unwrap();
            match retire {
                Some(how) => assert_eq!(answer.unwrap_err(), HookRefusal::Unauthorized, "{endpoint} after {how}"),
                None => assert!(answer.is_ok(), "{endpoint} held, not retired"),
            }
        }
    }

    #[test]
    fn the_ticket_variable_is_not_a_private_name() {
        assert!(!crate::policy::boundary::is_private_env(HOOK_TICKET_ENV, &"a".repeat(64)));
    }
}
