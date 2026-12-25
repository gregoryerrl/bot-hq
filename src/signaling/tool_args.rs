//! Shared JSON-RPC argument-extraction helpers for the `jsonrpc::call_tool`
//! dispatch table. "Shared" is now historical: the second caller was
//! `external_jsonrpc::call_external_tool`, deleted with the external driver
//! (2026-08-17).

use crate::signaling::protocol::JsonRpcError;
use serde_json::Value;

/// Extract a required string argument. Returns INVALID_PARAMS if absent or non-string.
pub(super) fn arg_required_str(args: &Value, key: &str) -> Result<String, JsonRpcError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| match args.get(key) {
            Some(other) if !other.is_null() => JsonRpcError::new(JsonRpcError::INVALID_PARAMS, format!("{key} must be a string, and it came as {}", kind_of(other))),
            _ => JsonRpcError::new(JsonRpcError::INVALID_PARAMS, format!("missing {key}{}", arrived(args))),
        })
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// What a refusal for a missing argument adds: the names that did arrive, so
/// a caller that sent the value under another key sees which (feedback #153).
/// Names only, never a value.
pub(super) fn arrived(args: &Value) -> String {
    const NAMES: usize = 12;
    let Some(object) = args.as_object() else {
        return format!("; the arguments came as {}, not as an object", kind_of(args));
    };
    if object.is_empty() {
        return "; the call carried no arguments".into();
    }
    let names: Vec<String> = object.keys().take(NAMES).map(|k| crate::core::session::truncate_chars(k, 40)).collect();
    let more = object.len().saturating_sub(NAMES);
    format!("; the call carried: {}{}", names.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })
}

/// The field a serde refusal says is missing.
pub(super) fn missing_field(error: &str) -> Option<&str> {
    error.strip_prefix("missing field `")?.split('`').next()
}

/// Extract an optional string argument. None if absent or non-string.
pub(super) fn arg_opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Extract a required array-of-strings argument. Returns INVALID_PARAMS if absent or
/// non-array; non-string entries are silently dropped.
pub(super) fn arg_required_str_array(
    args: &Value,
    key: &str,
) -> Result<Vec<String>, JsonRpcError> {
    let arr = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| JsonRpcError::new(JsonRpcError::INVALID_PARAMS, format!("missing {key}")))?;
    Ok(arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

/// A feedback row's id: a JSON number, or a string an agent copied from the
/// queue (`"99"`, `"#99"`). INVALID_PARAMS if absent or not a row number.
pub(super) fn arg_feedback_id(args: &Value) -> Result<i64, JsonRpcError> {
    let v = args
        .get("id")
        .ok_or_else(|| JsonRpcError::new(JsonRpcError::INVALID_PARAMS, "missing id"))?;
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().trim_start_matches('#').parse().ok()))
        .ok_or_else(|| {
            JsonRpcError::new(
                JsonRpcError::INVALID_PARAMS,
                format!("id must be a feedback row number (got {v})"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_missing_argument_is_refused_with_the_names_that_arrived() {
        let said = |args: Value| arg_required_str(&args, "body").unwrap_err().message;
        let other = said(json!({"slug": "plan", "content": "a private text"}));
        assert!(other.starts_with("missing body; the call carried: ") && other.contains("slug") && other.contains("content") && !other.contains("private"), "{other}");
        assert_eq!(said(json!({})), "missing body; the call carried no arguments");
        assert_eq!(said(json!({"body": null})), "missing body; the call carried: body");
        assert_eq!(said(json!({"body": {"text": "x"}})), "body must be a string, and it came as an object");
        assert_eq!(said(json!("text")), "missing body; the arguments came as a string, not as an object");
        let many: serde_json::Map<String, Value> = (10..30).map(|i| (format!("k{i}"), json!(1))).collect();
        assert!(said(Value::Object(many)).ends_with(" and 8 more"));
    }

    #[test]
    fn a_feedback_id_is_a_number_or_a_copied_reference() {
        assert_eq!(arg_feedback_id(&json!({"id": 99})).unwrap(), 99);
        assert_eq!(arg_feedback_id(&json!({"id": "99"})).unwrap(), 99);
        assert_eq!(arg_feedback_id(&json!({"id": " #99 "})).unwrap(), 99);
        assert!(arg_feedback_id(&json!({"id": "ninety-nine"})).is_err());
        assert!(arg_feedback_id(&json!({})).is_err());
    }
}
