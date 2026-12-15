//! The second finder: a value ASSIGNED to a credential-named key (#217 Part B).
//!
//! [`super::secret_scan::find_secrets`] knows self-identifying shapes only (a
//! vendor prefix, a PEM header, a JWT). A worker printed a developer's
//! credentials in its tool output as plain assignments — `NAME_PASSWORD=…` —
//! which carry no shape at all. This finder reads the assignment instead: the
//! key says the value is a secret, and only the VALUE is replaced, so the
//! record still says what was there (`NAME_PASSWORD=[redacted: assigned
//! secret]`).
//!
//! **Used to redact, never to refuse.** The Context Library push refusal, the
//! outward-publish refusal and the restart repository check keep the
//! shape-only finder: prose about credentials is everywhere in a library, and
//! a refusal that fires on it would be bypassed (`secret_scan`'s module doc).
//!
//! # What counts
//!
//! * **The key, first.** Its words (split on `_ - .`, spaces and camelCase,
//!   lowercased) hold a credential word — `password passwd pwd pass
//!   passphrase secret token credential apikey privatekey pat`, or a word
//!   ending in one (`dbpassword`, `accesstoken`) — or the pair
//!   `<api|access|secret|private|auth|signing|encryption|client|master|session|app|account> key`.
//!   A key whose LAST word says it is about the secret rather than the secret
//!   (`password_min_length`, `token_ttl`, `password_file`, `token_hash`,
//!   `secret_name`), or that counts something (`max_tokens`), is metadata and
//!   keeps its value. `PWD` / `OLDPWD` are the shell's directories.
//! * **Then the value.** Under a credential key every value goes — a short
//!   one, a number, a quoted `"yes"` — except: nothing at all; an UNQUOTED
//!   `true false null none nil ~ yes no on off`; a reference (`$VAR`,
//!   `${VAR}`, `$(…)`, `%VAR%`, `{{…}}`, `<…>`); a mask (`***`, `xxxx`); a
//!   value already redacted.
//! * **`Authorization` / `Proxy-Authorization`** keep at most a recognized
//!   scheme word (`Bearer Basic Token Digest Negotiate`); a value with none is
//!   redacted whole.
//! * **A URL's userinfo password** (`scheme://user:PASSWORD@host`) wherever
//!   the URL stands; the user part stays.
//!
//! # Forms
//!
//! Shell and environment assignments (`export`, quotes, escapes, CRLF, no
//! final newline, mid-line `NAME=v cmd`, query strings, `;`-separated
//! connection strings); YAML `key: value` at the start of a line (list items
//! too) with block scalars; INI and TOML `key = value` with `"""`/`'''`
//! strings; quoted keys (`"key": "value"`, `'key': 'value'`) anywhere, which
//! is the JSON fragment inside free text; long flags (`--password=v`,
//! `--password v`); headers (`Authorization: …`, `X-Api-Key: …`, also inside a
//! `-H '…'`). An error message quoting any of these is just text.
//!
//! # Stated limits
//!
//! * An UNQUOTED line value (YAML, spaced INI) that holds a space or reads as
//!   code (`String,`, `parse(x);`) is kept as prose or code; quoted, it goes.
//! * A credential that is literally an unquoted `true` or `$…`-shaped is kept;
//!   a non-secret value under a plain credential key (`API_TOKEN=disabled`)
//!   is redacted.
//! * Short flags (`-p…`), a userinfo with no password (`https://tok@host`),
//!   cookies, and a JSON object or array under a credential key in TEXT are
//!   not covered here — the last is [`super::secret_scan::redact_json`]'s,
//!   on the decoded value.
//! * Text is not JSON: valid JSON is decoded and redacted by key before it is
//!   serialized; the quoted-key form here is the fallback for fragments.

use super::secret_scan::SecretSpan;

/// The marker reason for a value assigned to a credential-named key.
pub const ASSIGNED: &str = "assigned secret";
/// The marker reason for the password of a URL's userinfo.
pub const URL_PASSWORD: &str = "password in a URL";
/// The marker reason for an `Authorization` header's credentials.
pub const AUTH_HEADER: &str = "authorization header";

/// Words that make a key a credential's on their own.
const CREDENTIAL_WORDS: &[&str] =
    &["password", "passwd", "pwd", "pass", "passphrase", "secret", "token", "credential", "apikey", "privatekey", "pat"];
/// A word ENDING in one of these is a credential word too (`dbpassword`,
/// `accesstoken`, `clientsecret`).
const CREDENTIAL_SUFFIXES: &[&str] =
    &["password", "passwd", "passphrase", "secret", "token", "apikey", "privatekey", "accesskey", "secretkey", "authkey"];
/// `<qualifier> key` is a credential pair; `key` alone is not (`sort_key`).
const KEY_QUALIFIERS: &[&str] =
    &["api", "access", "secret", "private", "auth", "signing", "encryption", "client", "master", "session", "app", "account"];
/// A LAST word that makes the key about the secret, not the secret.
const METADATA_LAST: &[&str] = &[
    "file", "files", "path", "paths", "dir", "directory", "url", "uri", "endpoint", "host", "hostname", "port",
    "length", "len", "size", "count", "min", "max", "ttl", "timeout", "expiry", "expires", "expiration", "lifetime",
    "age", "id", "ids", "type", "kind", "name", "names", "hash", "sha", "sha1", "sha256", "digest", "checksum",
    "fingerprint", "field", "header", "env", "var", "variable", "policy", "rotation", "ref", "arn", "prefix",
    "suffix", "format", "version", "enabled", "disabled", "required", "mode", "provider", "source", "location",
    "store", "backend", "method", "scheme", "algorithm", "alg", "strength", "rule", "rules", "hint", "label",
    "description", "help", "placeholder", "pattern", "regex", "user", "username", "login", "email",
];
/// A word anywhere that makes the key a count (`max_tokens`, `input_tokens`).
const COUNT_WORDS: &[&str] =
    &["max", "min", "num", "count", "limit", "total", "used", "remaining", "budget", "input", "output", "cache", "prompt", "completion"];
/// Unquoted words that are a typed boolean or nothing, never a credential.
const TYPED_LITERALS: &[&str] = &["true", "false", "null", "none", "nil", "~", "yes", "no", "on", "off"];
/// The scheme words an `Authorization` value keeps.
const AUTH_SCHEMES: &[&str] = &["bearer", "basic", "token", "digest", "negotiate"];

/// What a key is, for this finder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Not a credential's key, or a credential's metadata: the value stays.
    Plain,
    /// Its value is a secret.
    Credential,
    /// `Authorization` / `Proxy-Authorization`: the value keeps its scheme.
    Authorization,
}

/// The words of a key: split on anything not alphanumeric and on camelCase
/// (`XAuthToken` → `x auth token`, `APIKey` → `api key`), lowercased.
fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 1).copied();
        let lower_to_upper = c.is_ascii_uppercase() && prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit());
        let acronym_end = c.is_ascii_uppercase()
            && prev.is_some_and(|p| p.is_ascii_uppercase())
            && next.is_some_and(|n| n.is_ascii_lowercase());
        if (lower_to_upper || acronym_end) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Whether `name` is a credential's key, an authorization header, or neither.
pub fn key_kind(name: &str) -> KeyKind {
    let lower = name.to_ascii_lowercase();
    if lower == "authorization" || lower == "proxy-authorization" || lower == "proxy_authorization" {
        return KeyKind::Authorization;
    }
    if lower == "pwd" || lower == "oldpwd" {
        return KeyKind::Plain;
    }
    let ws = words(name);
    let Some(last) = ws.last() else { return KeyKind::Plain };
    if METADATA_LAST.contains(&last.as_str()) || ws.iter().any(|w| COUNT_WORDS.contains(&w.as_str())) {
        return KeyKind::Plain;
    }
    let credential = ws.iter().enumerate().any(|(i, w)| {
        CREDENTIAL_WORDS.contains(&w.as_str())
            || CREDENTIAL_SUFFIXES.iter().any(|s| w.len() > s.len() && w.ends_with(s))
            || ((w == "key" || w == "keys") && i > 0 && KEY_QUALIFIERS.contains(&ws[i - 1].as_str()))
    });
    if credential { KeyKind::Credential } else { KeyKind::Plain }
}

/// Whether a value found under a credential key stays as it is.
pub fn keeps_value(value: &str, quoted: bool) -> bool {
    let v = value.trim();
    if v.is_empty() || v.starts_with("[redacted: ") {
        return true;
    }
    if !quoted && TYPED_LITERALS.iter().any(|l| v.eq_ignore_ascii_case(l)) {
        return true;
    }
    // A reference to where the value lives, not the value.
    if v.starts_with('$')
        || (v.len() > 2 && v.starts_with('%') && v.ends_with('%'))
        || (v.starts_with("{{") && v.ends_with("}}"))
        || (v.len() > 2 && v.starts_with('<') && v.ends_with('>') && !v[1..v.len() - 1].contains(['<', '>']))
    {
        return true;
    }
    // A mask.
    v.len() >= 3 && v.chars().all(|c| matches!(c, '*' | 'x' | 'X' | '•'))
}

/// Every span of `text` this finder redacts, unsorted (the caller merges).
pub fn find_assigned(text: &str) -> Vec<SecretSpan> {
    let mut out = Vec::new();
    url_spans(text, &mut out);
    key_spans(text, &mut out);
    out
}

/// The spans of a DECODED member's string value under a key of `kind` (the
/// JSON path, [`super::secret_scan::redact_json`]): the whole value under a
/// credential key unless [`keeps_value`] keeps it; the credentials after a
/// recognized scheme under `Authorization`; nothing under a plain key.
pub fn member_spans(kind: KeyKind, value: &str) -> Vec<SecretSpan> {
    let mut out = Vec::new();
    if kind != KeyKind::Plain && !value.starts_with("[redacted: ") {
        push(&mut out, value, 0, value.len(), true, kind);
    }
    out
}

/// `scheme://user:PASSWORD@host` — the password only.
fn url_spans(text: &str, out: &mut Vec<SecretSpan>) {
    let b = text.as_bytes();
    for (at, _) in text.match_indices("://") {
        // The scheme: letters, digits, `+ - .`, starting with a letter.
        let mut s = at;
        while s > 0 && (b[s - 1].is_ascii_alphanumeric() || matches!(b[s - 1], b'+' | b'-' | b'.')) {
            s -= 1;
        }
        if s == at || !b[s].is_ascii_alphabetic() {
            continue;
        }
        let auth_start = at + 3;
        let mut end = auth_start;
        while end < b.len() && !matches!(b[end], b'/' | b'?' | b'#' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'`' | b'<' | b'>' | b')') {
            end += 1;
        }
        let authority = &text[auth_start..end];
        let Some(atsign) = authority.rfind('@') else { continue };
        let userinfo = &authority[..atsign];
        let Some(colon) = userinfo.find(':') else { continue };
        let password = &userinfo[colon + 1..];
        if keeps_value(password, false) || password.starts_with('*') {
            continue;
        }
        let start = auth_start + colon + 1;
        out.push(SecretSpan { start, end: start + password.len(), reason: URL_PASSWORD });
    }
}

fn is_key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')
}

/// A byte before a bare key that lets the key start there.
fn is_boundary(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b';' | b',' | b'&' | b'|' | b'(' | b'{' | b'[' | b'?' | b'"' | b'\'' | b'`' | b'-')
}

/// How the value after a separator is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// `NAME=value`: to whitespace or a shell delimiter.
    Shell,
    /// YAML / spaced INI: to the end of the line (or the opening quote).
    Line,
    /// After a quoted key: a quoted string, or a typed literal.
    Typed,
}

fn key_spans(text: &str, out: &mut Vec<SecretSpan>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // A quoted key: `"key":` / `'key':` / `"key" =`.
        if c == b'"' || c == b'\'' {
            if let Some(next) = quoted_key(text, i, out) {
                i = next;
                continue;
            }
            i += 1;
            continue;
        }
        if !(c.is_ascii_alphabetic() || c == b'_') || (i > 0 && !is_boundary(b[i - 1])) {
            i += 1;
            continue;
        }
        let mut k = i;
        while k < b.len() && is_key_char(b[k]) && k - i < 96 {
            k += 1;
        }
        // A key never ends on `-` / `.` (`--x-` is no key).
        let mut key_end = k;
        while key_end > i && matches!(b[key_end - 1], b'-' | b'.') {
            key_end -= 1;
        }
        let key = &text[i..key_end];
        let kind = key_kind(key);
        if kind != KeyKind::Plain {
            bare_key(text, i, key_end, kind, out);
        }
        i = k.max(i + 1);
    }
}

/// The line `pos` sits on starts at.
fn line_start(b: &[u8], pos: usize) -> usize {
    b[..pos].iter().rposition(|&c| c == b'\n').map_or(0, |n| n + 1)
}

/// Whether only indentation (and a YAML `- ` list marker) stands between the
/// line's start and `pos`.
fn starts_line(b: &[u8], pos: usize) -> bool {
    let ls = line_start(b, pos);
    let lead = &b[ls..pos];
    let trimmed: Vec<u8> = lead.iter().copied().filter(|c| !matches!(c, b' ' | b'\t')).collect();
    trimmed.is_empty() || trimmed == b"-"
}

fn bare_key(text: &str, key_start: usize, key_end: usize, kind: KeyKind, out: &mut Vec<SecretSpan>) {
    let b = text.as_bytes();
    let mut p = key_end;
    while p < b.len() && matches!(b[p], b' ' | b'\t') {
        p += 1;
    }
    let spaced_before = p > key_end;
    let flag = key_start >= 2 && &b[key_start - 2..key_start] == b"--";
    let opener = key_start.checked_sub(1).map(|q| b[q]).filter(|c| matches!(c, b'"' | b'\'' | b'`'));
    if p < b.len() && b[p] == b'=' {
        // Not a comparison (`==`, `!=`, `<=`, `>=`).
        if b.get(p + 1) == Some(&b'=') || (p > 0 && matches!(b[p - 1], b'!' | b'<' | b'>')) {
            return;
        }
        let mut v = p + 1;
        while v < b.len() && matches!(b[v], b' ' | b'\t') {
            v += 1;
        }
        let spaced = spaced_before || v > p + 1;
        let style = if spaced { Style::Line } else { Style::Shell };
        value_span(text, v, style, kind, opener, key_start, out);
    } else if p < b.len() && b[p] == b':' && !spaced_before {
        // YAML / a header: the key starts a line, or stands just inside a
        // quote (`-H "Authorization: …"`).
        let after = b.get(p + 1).copied();
        if !matches!(after, None | Some(b' ' | b'\t' | b'\r' | b'\n')) {
            return;
        }
        if !(starts_line(b, key_start) || opener.is_some()) {
            return;
        }
        let mut v = p + 1;
        while v < b.len() && matches!(b[v], b' ' | b'\t') {
            v += 1;
        }
        value_span(text, v, Style::Line, kind, opener, key_start, out);
    } else if flag && spaced_before && p < b.len() && !matches!(b[p], b'-' | b'\r' | b'\n') {
        value_span(text, p, Style::Shell, kind, opener, key_start, out);
    }
}

/// A quoted key at `q`: parse it; on `:`/`=` and a credential key, read the
/// value. Returns where to resume, or `None` when this quote is no key.
fn quoted_key(text: &str, q: usize, out: &mut Vec<SecretSpan>) -> Option<usize> {
    let b = text.as_bytes();
    let quote = b[q];
    let mut e = q + 1;
    while e < b.len() && b[e] != quote && b[e] != b'\n' && e - q <= 96 {
        if b[e] == b'\\' {
            return None;
        }
        e += 1;
    }
    if e >= b.len() || b[e] != quote {
        return None;
    }
    let key = &text[q + 1..e];
    let mut p = e + 1;
    while p < b.len() && matches!(b[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= b.len() || !matches!(b[p], b':' | b'=') || b.get(p + 1) == Some(&b'=') {
        return None;
    }
    let kind = key_kind(key);
    if kind == KeyKind::Plain {
        return Some(e + 1);
    }
    let mut v = p + 1;
    while v < b.len() && matches!(b[v], b' ' | b'\t') {
        v += 1;
    }
    value_span(text, v, Style::Typed, kind, None, q, out);
    Some(e + 1)
}

/// The end of a quoted string starting at `v` (the opening quote), honouring
/// backslash escapes in `"…"`: the index of the closing quote, if any.
fn closing_quote(b: &[u8], v: usize) -> Option<usize> {
    let quote = b[v];
    let mut e = v + 1;
    while e < b.len() {
        match b[e] {
            b'\\' if quote == b'"' => e += 2,
            c if c == quote => return Some(e),
            _ => e += 1,
        }
    }
    None
}

fn line_end_at(b: &[u8], from: usize) -> usize {
    let mut e = from;
    while e < b.len() && !matches!(b[e], b'\n' | b'\r') {
        e += 1;
    }
    e
}

fn push(out: &mut Vec<SecretSpan>, text: &str, start: usize, end: usize, quoted: bool, kind: KeyKind) {
    if start >= end {
        return;
    }
    let value = &text[start..end];
    if kind == KeyKind::Authorization {
        // Keep a recognized scheme word; the rest is the credential.
        let lead = value.len() - value.trim_start().len();
        let trimmed = value.trim_start();
        let word_end = trimmed.find([' ', '\t']).unwrap_or(trimmed.len());
        let word = &trimmed[..word_end];
        if AUTH_SCHEMES.iter().any(|s| word.eq_ignore_ascii_case(s)) {
            let rest = &trimmed[word_end..];
            let gap = rest.len() - rest.trim_start().len();
            let cred_start = start + lead + word_end + gap;
            let cred = text[cred_start..end].trim_end();
            if !cred.is_empty() && !keeps_value(cred, true) {
                out.push(SecretSpan { start: cred_start, end: cred_start + cred.len(), reason: AUTH_HEADER });
            }
            return;
        }
        if !keeps_value(value, quoted) {
            let v = value.trim();
            let s = start + (value.len() - value.trim_start().len());
            out.push(SecretSpan { start: s, end: s + v.len(), reason: AUTH_HEADER });
        }
        return;
    }
    if keeps_value(value, quoted) {
        return;
    }
    out.push(SecretSpan { start, end, reason: ASSIGNED });
}

#[allow(clippy::too_many_arguments)]
fn value_span(text: &str, v: usize, style: Style, kind: KeyKind, opener: Option<u8>, key_start: usize, out: &mut Vec<SecretSpan>) {
    let b = text.as_bytes();
    if v >= b.len() {
        return;
    }
    let c = b[v];
    // Already redacted: idempotent.
    if text[v..].starts_with("[redacted: ") {
        return;
    }
    // Triple-quoted (TOML): to the closing triple.
    if (c == b'"' || c == b'\'') && b.get(v..v + 3).is_some_and(|t| t[0] == c && t[1] == c && t[2] == c) {
        let delim = &text[v..v + 3];
        let body = v + 3;
        let end = text[body..].find(delim).map_or(b.len(), |n| body + n);
        push(out, text, body, end, true, kind);
        return;
    }
    // Quoted: the inside, escapes honoured; unterminated runs to the line's end.
    if c == b'"' || c == b'\'' {
        match closing_quote(b, v) {
            Some(e) => push(out, text, v + 1, e, true, kind),
            None => push(out, text, v + 1, line_end_at(b, v + 1), true, kind),
        }
        return;
    }
    match style {
        Style::Shell => {
            let mut e = v;
            while e < b.len() {
                match b[e] {
                    b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b')' | b'"' | b'\'' | b'`' | b'<' | b'>' => break,
                    b'\\' if e + 1 < b.len() && !matches!(b[e + 1], b'\n' | b'\r') => e += 2,
                    _ => e += 1,
                }
            }
            push(out, text, v, e.min(b.len()), false, kind);
        }
        Style::Typed => {
            if matches!(c, b'{' | b'[') {
                return; // structure: the decoded path's (`redact_json`)
            }
            let mut e = v;
            while e < b.len() && !matches!(b[e], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                e += 1;
            }
            push(out, text, v, e, false, kind);
        }
        Style::Line => {
            let mut e = line_end_at(b, v);
            if let Some(q) = opener {
                if let Some(n) = text[v..e].find(q as char) {
                    e = v + n;
                }
            }
            let raw = &text[v..e];
            let trimmed = raw.trim_end();
            let value_end = v + trimmed.len();
            // A block scalar: the more-indented lines that follow.
            if trimmed.len() <= 3 && (trimmed.starts_with('|') || trimmed.starts_with('>'))
                && trimmed[1..].chars().all(|c| matches!(c, '-' | '+' | '0'..='9'))
            {
                let key_indent = key_start - line_start(b, key_start);
                let mut start = None;
                let mut end = value_end;
                let mut pos = line_end_at(b, v);
                while pos < b.len() {
                    // Skip the line break.
                    pos += if b[pos] == b'\r' && b.get(pos + 1) == Some(&b'\n') { 2 } else { 1 };
                    if pos >= b.len() {
                        break;
                    }
                    let le = line_end_at(b, pos);
                    let line = &text[pos..le];
                    if line.trim().is_empty() {
                        pos = le;
                        continue;
                    }
                    let indent = line.len() - line.trim_start().len();
                    if indent <= key_indent {
                        break;
                    }
                    start.get_or_insert(pos + indent);
                    end = le;
                    pos = le;
                }
                if let Some(s) = start {
                    push(out, text, s, end, true, kind);
                }
                return;
            }
            // A YAML / INI comment after the value.
            let value = match trimmed.find(" #") {
                Some(n) => &trimmed[..n],
                None => trimmed,
            };
            let value_end = v + value.trim_end().len();
            let value = &text[v..value_end];
            // Unquoted prose or code stays (module doc, stated limits) —
            // except an authorization header, whose value has a space.
            if kind != KeyKind::Authorization
                && (value.contains([' ', '\t', '(']) || value.ends_with([',', ';', '{']))
            {
                return;
            }
            push(out, text, v, value_end, false, kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with this finder's spans replaced, for readable assertions.
    fn red(text: &str) -> String {
        let mut spans = find_assigned(text);
        spans.sort_by_key(|s| s.start);
        let mut out = String::new();
        let mut at = 0;
        for s in spans {
            if s.start < at {
                continue;
            }
            out.push_str(&text[at..s.start]);
            out.push_str(&format!("[redacted: {}]", s.reason));
            at = s.end;
        }
        out.push_str(&text[at..]);
        out
    }

    const A: &str = "[redacted: assigned secret]";

    #[test]
    fn a_keys_words_decide_whether_it_holds_a_credential() {
        for key in [
            "CANARY_DB_PASSWORD", "db_pass", "DB_PWD", "passphrase", "client_secret", "clientSecret", "API_KEY",
            "apiKey", "APIKey", "x-api-key", "X-Auth-Token", "accessToken", "githubtoken", "aws_secret_access_key",
            "spring.datasource.password", "private_key", "signingKey", "credential", "GITHUB_PAT", "mysqlpassword",
        ] {
            assert_eq!(key_kind(key), KeyKind::Credential, "{key}");
        }
        for key in [
            "password_min_length", "token_ttl", "PASSWORD_FILE", "token_hash", "secret_name", "max_tokens",
            "input_tokens", "cache_read_input_tokens", "sort_key", "primary_key", "key", "PWD", "OLDPWD",
            "DATABASE_URL", "token_type", "access_key_id", "username", "tokenizer", "bypass", "compass",
            "secrets", "credentials", "require_password_hint", "keyboard", "monkey",
        ] {
            assert_eq!(key_kind(key), KeyKind::Plain, "{key}");
        }
        assert_eq!(key_kind("Authorization"), KeyKind::Authorization);
        assert_eq!(key_kind("proxy-authorization"), KeyKind::Authorization);
    }

    #[test]
    fn environment_and_shell_assignments_keep_the_key_and_lose_the_value() {
        assert_eq!(red("CANARY_DB_PASSWORD=canary-value-0001"), format!("CANARY_DB_PASSWORD={A}"));
        assert_eq!(red("export CANARY_API_TOKEN=canary-value-0003\n"), format!("export CANARY_API_TOKEN={A}\n"));
        assert_eq!(red("CANARY_DB_PASSWORD='canary value 0001'"), format!("CANARY_DB_PASSWORD='{A}'"));
        assert_eq!(red("CANARY_DB_PASSWORD=\"canary\\\"value\"\nNEXT=1"), format!("CANARY_DB_PASSWORD=\"{A}\"\nNEXT=1"));
        // CRLF, and no final newline.
        assert_eq!(red("A=1\r\nDB_PASSWORD=canary-value-0001\r\nB=2"), format!("A=1\r\nDB_PASSWORD={A}\r\nB=2"));
        // Mid-line, before a command; in a connection string; in a query.
        assert_eq!(red("DB_PASSWORD=canary-value-0001 npm test"), format!("DB_PASSWORD={A} npm test"));
        assert_eq!(red("Server=db;User=app;Password=canary-value-0001;Port=5432"), format!("Server=db;User=app;Password={A};Port=5432"));
        assert_eq!(red("GET /x?user=a&token=canary-value-0001&page=2"), format!("GET /x?user=a&token={A}&page=2"));
        // An escaped character never splits the value.
        assert_eq!(red("DB_PASSWORD=canary\\ value-0001 next"), format!("DB_PASSWORD={A} next"));
    }

    #[test]
    fn yaml_ini_and_toml_members_lose_their_value() {
        assert_eq!(red("db:\n  password: canary-value-0001\n  host: x\n"), format!("db:\n  password: {A}\n  host: x\n"));
        assert_eq!(red("- api_key: \"canary-value-0002\""), format!("- api_key: \"{A}\""));
        assert_eq!(red("[db]\npassword = canary-value-0001\n"), format!("[db]\npassword = {A}\n"));
        assert_eq!(red("password = \"canary-value-0001\" # prod"), format!("password = \"{A}\" # prod"));
        assert_eq!(red("token: canary-value-0001 # rotate"), format!("token: {A} # rotate"));
        // A TOML multi-line string and a YAML block scalar.
        assert_eq!(red("secret = \"\"\"\ncanary-line-1\ncanary-line-2\"\"\"\nx = 1"), format!("secret = \"\"\"{A}\"\"\"\nx = 1"));
        assert_eq!(
            red("cfg:\n  private_key: |\n    canary-line-1\n    canary-line-2\n  name: x\n"),
            format!("cfg:\n  private_key: |\n    {A}\n  name: x\n")
        );
    }

    #[test]
    fn quoted_keys_flags_urls_and_headers() {
        assert_eq!(red(r#"{"user":"a","password":"canary-value-0001","n":2}"#), format!(r#"{{"user":"a","password":"{A}","n":2}}"#));
        assert_eq!(red(r#"{'client_secret': 'canary-value-0002'}"#), format!(r#"{{'client_secret': '{A}'}}"#));
        assert_eq!(red("mysql --password=canary-value-0001 db"), format!("mysql --password={A} db"));
        assert_eq!(red("tool --api-key canary-value-0002 --verbose"), format!("tool --api-key {A} --verbose"));
        assert_eq!(
            red("postgres://app:canary-value-0001@db.example.invalid:5432/x"),
            "postgres://app:[redacted: password in a URL]@db.example.invalid:5432/x"
        );
        assert_eq!(
            red("curl -H \"Authorization: Bearer canary-value-0001\" https://x.invalid"),
            "curl -H \"Authorization: Bearer [redacted: authorization header]\" https://x.invalid"
        );
        assert_eq!(red("Authorization: canary-value-0001"), "Authorization: [redacted: authorization header]");
        assert_eq!(red("X-Api-Key: canary-value-0002"), format!("X-Api-Key: {A}"));
        assert_eq!(red(r#""Authorization": "Basic canary-value-0003""#), r#""Authorization": "Basic [redacted: authorization header]""#);
    }

    #[test]
    fn short_numeric_and_quoted_values_under_a_credential_key_are_redacted() {
        assert_eq!(red("PIN_PASSWORD=1234"), format!("PIN_PASSWORD={A}"));
        assert_eq!(red(r#"{"token": 1234}"#), format!(r#"{{"token": {A}}}"#));
        assert_eq!(red(r#"{"password": "yes"}"#), format!(r#"{{"password": "{A}"}}"#));
        assert_eq!(red(r#"{"password": "30s"}"#), format!(r#"{{"password": "{A}"}}"#));
        assert_eq!(red("DB_PASS=x"), format!("DB_PASS={A}"));
    }

    #[test]
    fn plainly_non_secret_values_and_metadata_keys_stay() {
        for text in [
            "password_min_length=12",
            "token_ttl: 30s",
            "PASSWORD_FILE=/run/secrets/db",
            "token_hash: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "require_password: true",
            r#"{"require_password": false, "token": null}"#,
            "REQUIRE_TOKEN=off",
            "DB_PASSWORD=",
            "DB_PASSWORD=$DB_PASSWORD_FROM_VAULT",
            "DB_PASSWORD=${DB_PASSWORD}",
            "password: \"{{ vault_db_password }}\"",
            "password: <your-password>",
            "password: ********",
            "DB_PASSWORD=[redacted: assigned secret]",
            r#"{"max_tokens": 1000, "input_tokens": 12, "output_tokens": 7}"#,
            "if token == expected { }",
            "PWD=/Users/someone/project",
        ] {
            assert_eq!(red(text), text, "{text}");
        }
    }

    #[test]
    fn prose_code_and_identifiers_stay() {
        for text in [
            "The password is kept in the team vault; ask for access.",
            "Password: rotate it monthly and never commit it.",
            "commit 3158c57205219999b81638ecfb39252687bc3512 fixed the token refresh",
            "sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "session 6f1c2a9e-1d2b-4c3d-9e8f-0a1b2c3d4e5f",
            "see /etc/app/password/README.md",
            "    token: String,",
            "    password: Option<String>,",
            "let token = parse(input);",
            "export const PASSWORD_RULES = { min: 12 };",
            "https://user@example.invalid/x",
        ] {
            assert_eq!(red(text), text, "{text}");
        }
    }

    #[test]
    fn an_error_quoting_an_assignment_is_redacted_inside_it() {
        assert_eq!(
            red("Error: invalid line `DB_PASSWORD=canary-value-0001` in .env (line 3)"),
            format!("Error: invalid line `DB_PASSWORD={A}` in .env (line 3)")
        );
    }

    #[test]
    fn spans_are_on_char_boundaries_with_non_ascii_text() {
        let text = "café DB_PASSWORD=canary-välue-0001 ünd mehr";
        assert_eq!(red(text), format!("café DB_PASSWORD={A} ünd mehr"));
    }
}
