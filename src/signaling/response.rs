//! Shared HTTP response builders for the signaling HTTP servers, plus the
//! `result_json` helper that shapes tool-call payloads for both JSON-RPC
//! dispatchers (internal and external).

use crate::signaling::protocol::{
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, ToolCallResult,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Response, StatusCode};
use serde_json::json;
use tracing::warn;

/// Wrap a serializable value as `ToolCallResult::text` with a JSON-string body.
/// `fallback` is the literal returned if serialization fails ("[]" for arrays,
/// "{}" for objects). It was the single source of truth shared with
/// `signaling::external_jsonrpc` until that was deleted with the external
/// driver (2026-08-17); `signaling::jsonrpc` is the remaining caller.
pub(super) fn result_json<T: serde::Serialize>(value: &T, fallback: &str) -> ToolCallResult {
    ToolCallResult::text(serde_json::to_string(value).unwrap_or_else(|_| fallback.into()))
}

/// `cl_retrieve`'s text: each atom under its `## file > heading`. The budget
/// covers what is printed — heading and staleness line too, both known only
/// here — so `atoms` is cut to the ones that fit; the first always stays.
pub(super) fn render_atoms(atoms: &mut Vec<crate::storage::RetrievedAtom>, project: &str, budget_tokens: i64) -> String {
    let (mut out, mut used, mut kept) = (String::new(), 0, 0);
    for atom in atoms.iter() {
        // Two flag flavors (issues.md #23): code-drift (repo-backed, hash
        // mismatch) vs age (repo-less fallback) — worded differently so the
        // reader knows whether drift was DETECTED or the claim is merely old
        // and unverifiable.
        let flag = match (atom.stale, atom.stale_age_days) {
            (false, _) => String::new(),
            (true, Some(d)) => format!("⚠ possibly stale (no repo to verify against; last updated {d}d ago) — date-check before trusting.\n"),
            (true, None) => "⚠ possibly stale (cited code changed since indexed) — verify against the source.\n".to_string(),
        };
        // Cross-scope rows announce their origin so `[_globals] eod.md` can't
        // be mistaken for a project file (display only — nothing parses
        // rendered headings).
        let scope = if atom.project_id != project { format!("[{}] ", atom.project_id) } else { String::new() };
        let block = format!("## {scope}{} > {}\n{flag}{}\n\n", atom.file_path, atom.heading_path, atom.body);
        used += crate::storage::estimate_tokens(&block);
        if kept > 0 && used > budget_tokens {
            break;
        }
        out.push_str(&block);
        kept += 1;
    }
    atoms.truncate(kept);
    out.trim_end().to_string()
}

/// Build a JSON-RPC INTERNAL_ERROR with no op prefix — just the error's
/// `Display` text. Used by internal jsonrpc.rs's dispatch, where the
/// surrounding match arm already names which bridge method ran.
pub(super) fn internal_err_no_prefix(e: impl std::fmt::Display) -> JsonRpcError {
    JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, e.to_string())
}

pub(super) fn text_response(status: StatusCode, body: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain")
        .body(Full::new(Bytes::from(body.to_owned())))
        .expect("static response")
}

pub(super) fn json_response<T: serde::Serialize>(
    status: StatusCode,
    body: &T,
) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .expect("static response")
}

/// Collect the HTTP body and parse it as a JSON-RPC request. On success
/// returns the parsed `JsonRpcRequest`; on failure returns a fully-formed
/// `Response` ready to bubble out of the handler — either a 400 for body-read
/// errors or a 200 wrapping a JSON-RPC PARSE_ERROR (-32700) envelope.
///
/// Extracted at F4 because `signaling::server` and the since-deleted `signaling::external_server`
/// held identical copies. `external_server` was deleted with the external
/// driver (2026-08-17), so `signaling::server` is the only caller now.
pub(super) async fn decode_jsonrpc_body(
    body: Incoming,
) -> Result<JsonRpcRequest, Response<Full<Bytes>>> {
    let body_bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(err) => {
            warn!(?err, "read body");
            return Err(text_response(StatusCode::BAD_REQUEST, "body read error"));
        }
    };
    match serde_json::from_slice(&body_bytes) {
        Ok(rpc) => Ok(rpc),
        Err(err) => {
            warn!(?err, "json-rpc parse");
            Err(json_response(
                StatusCode::OK,
                &JsonRpcResponse::err(
                    json!(null),
                    JsonRpcError::new(JsonRpcError::PARSE_ERROR, "invalid JSON"),
                ),
            ))
        }
    }
}

/// Shape a dispatcher's outcome into the HTTP response both servers return:
/// notifications (`Ok(None)`) → 202 ACCEPTED with empty body; results
/// (`Ok(Some)`) → 200 with the JSON-RPC envelope; errors → 200 wrapping a
/// JSON-RPC error envelope using `id_for_err` (which should be the request's
/// original id or `null` if absent).
pub(super) fn dispatch_outcome_to_response(
    outcome: Result<Option<JsonRpcResponse>, JsonRpcError>,
    id_for_err: serde_json::Value,
) -> Response<Full<Bytes>> {
    match outcome {
        Ok(None) => text_response(StatusCode::ACCEPTED, ""),
        Ok(Some(resp)) => json_response(StatusCode::OK, &resp),
        Err(err) => json_response(StatusCode::OK, &JsonRpcResponse::err(id_for_err, err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{estimate_tokens, RetrievedAtom};

    fn atom(project: &str, heading: &str, body: &str, stale: bool) -> RetrievedAtom {
        RetrievedAtom {
            project_id: project.into(),
            file_path: "notes.md".into(),
            heading_path: heading.into(),
            body: body.into(),
            code_hash: None,
            stale,
            mtime: None,
            stale_age_days: None,
        }
    }

    /// Bodies alone fill a 3,500-token budget; what is printed used to come to
    /// 5,757 tokens with the headings and staleness lines, and now stays
    /// within the budget.
    #[test]
    fn the_budget_covers_headings_and_staleness_lines() {
        let found: Vec<_> = (0..35).map(|_| atom("p", &"h".repeat(160), &"b".repeat(400), true)).collect();
        assert_eq!(found.iter().map(|a| estimate_tokens(&a.body)).sum::<i64>(), 3500);
        let before = estimate_tokens(&render_atoms(&mut found.clone(), "p", i64::MAX));
        let mut kept = found.clone();
        let after = estimate_tokens(&render_atoms(&mut kept, "p", 3500));
        assert_eq!((before, after, kept.len()), (5757, 3454, 21), "tokens before, after, and atoms kept");
        // The first atom always stays, whole; an atom of another scope says so.
        let mut one = vec![atom("_globals", "a", &"b".repeat(400), false), found[0].clone()];
        assert_eq!(render_atoms(&mut one, "p", 1), format!("## [_globals] notes.md > a\n{}", "b".repeat(400)));
        assert_eq!(one.len(), 1);
    }
}
