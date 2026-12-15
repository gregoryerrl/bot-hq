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
//! `-H '…'`); several of these in one quoted string, separated by a written
//! `\n`, `\r` or `\t` (`printf 'A_TOKEN=…\nB_TOKEN=…'`). An error message
//! quoting any of these is just text.
//!
//! # Stated limits
//!
//! * An UNQUOTED line value (YAML, spaced INI) is the value whatever it holds
//!   — words, spaces, a `(` — unless it reads as code: a call, an index or a
//!   generic (`getpass()`, `env["X"]`, `Option<String>,`), an attribute chain
//!   (`settings.API_KEY`), a lone name ending a field or statement
//!   (`String,`, `hunter;`), or a structure (`{ min: 12 };`). So a
//!   credential that is literally such a name is kept, and a prose line that
//!   starts `Password: …` is redacted.
//! * A reference is kept only whole: `${NAME}` (an expansion carrying a
//!   default, `${NAME:-value}`, goes), `$(…)`, `%NAME%`, `{{…}}`, a
//!   `<placeholder>`, and `$NAME` — unquoted, or quoted when NAME is an
//!   upper-case environment name. A credential that is literally an unquoted
//!   `true` or `$name` is kept; a quoted `"$ecret"` goes. A non-secret value
//!   under a plain credential key (`API_TOKEN=disabled`) is redacted.
//! * JSON in text stays JSON: under a credential key a bare number, array or
//!   object becomes one QUOTED marker (an array or object that never closes —
//!   a clipped answer — goes to the end of the text, unquoted). JSON quoted
//!   inside a string (`{\"key\": …}`) is read one escape level down, with an
//!   escaped marker. Valid whole JSON is still decoded and redacted by key
//!   ([`super::secret_scan::redact_json`]) where a caller holds the value.
//! * Short flags (`-p…`), a userinfo with no password (`https://tok@host`)
//!   and cookies are not covered.
//! * Inside a quoted string, a value ends at a written `\n`, `\r` or `\t`
//!   only when a key and its `=` or `:` follow it (the next record); any
//!   other written escape stays part of the value, as it does outside a
//!   quote. A credential that holds a written escape followed by text shaped
//!   like `NAME=` loses only its first part to the marker.

use super::secret_scan::SecretSpan;

/// The marker reason for a value assigned to a credential-named key.
pub const ASSIGNED: &str = "assigned secret";
/// A bare JSON scalar, array or object under a credential key: its marker is
/// written QUOTED (`"[redacted: assigned value]"`), so the JSON around it
/// stays valid ([`super::secret_scan`]'s span replacement).
pub const ASSIGNED_JSON: &str = "assigned value";
/// The same inside JSON quoted in a string: the marker's quotes escaped
/// (`\"[redacted: assigned value]\"`).
pub const ASSIGNED_JSON_ESCAPED: &str = "assigned value (escaped)";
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
    // A reference to where the value lives, not the value — in its complete
    // syntax only, so a literal that merely starts with `$` goes.
    if is_reference(v, quoted) {
        return true;
    }
    // A mask.
    v.len() >= 3 && v.chars().all(|c| matches!(c, '*' | 'x' | 'X' | '•'))
}

/// Whether `v` is a whole reference: `${…}`, `$(…)`, `%NAME%`, `{{…}}`, a
/// `<placeholder>`, or `$NAME` — the last unquoted, or quoted when NAME is an
/// environment variable's upper-case name (`"$DB_PASSWORD"`); a quoted
/// `"$ecret"` is a literal.
fn is_reference(v: &str, quoted: bool) -> bool {
    let ident = |s: &str, upper: bool| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c == '_' || if upper { c.is_ascii_uppercase() } else { c.is_ascii_alphabetic() })
            && chars.all(|c| c == '_' || c.is_ascii_digit() || if upper { c.is_ascii_uppercase() } else { c.is_ascii_alphabetic() })
    };
    // `${NAME}` only: an expansion with a default or an alternative
    // (`${NAME:-value}`, `${NAME:=value}`, `${NAME:+value}`) carries a value.
    if let Some(inner) = v.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        return ident(inner, false);
    }
    if let Some(inner) = v.strip_prefix("$(").and_then(|r| r.strip_suffix(')')) {
        return !inner.trim().is_empty();
    }
    if let Some(name) = v.strip_prefix('$') {
        return ident(name, quoted);
    }
    if let Some(name) = v.strip_prefix('%').and_then(|r| r.strip_suffix('%')) {
        return ident(name, false);
    }
    if let Some(inner) = v.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
        return !inner.trim().is_empty() && !inner.contains(['{', '}']);
    }
    if let Some(inner) = v.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        return inner.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && inner.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'));
    }
    false
}

/// Whether an UNQUOTED line value reads as code rather than a value: a call,
/// an index or a generic (`getpass()`, `env["X"]`, `Option<String>,`), an
/// attribute chain (`settings.API_KEY`), a lone type or name ending a field
/// or statement (`String,`), or a structure that opens or holds a block
/// (`{ min: 12 };`, `{`). Anything else — words with spaces, a value with a
/// `(` in it — is the value, and goes.
fn reads_as_code(value: &str) -> bool {
    let v = value.trim();
    let body = v.trim_end_matches([',', ';']);
    let is_ident_start = |c: char| c == '_' || c.is_ascii_alphabetic();
    let is_path = |s: &str| s.chars().next().is_some_and(is_ident_start) && s.chars().all(|c| c == '_' || c == '.' || c == ':' || c.is_ascii_alphanumeric());
    if v.starts_with(['{', '[']) || v.ends_with(['{', '[']) {
        return true;
    }
    for (open, close) in [('(', ')'), ('[', ']'), ('<', '>')] {
        if let Some(at) = body.find(open) {
            if is_path(body[..at].trim_end()) && body.ends_with(close) {
                return true;
            }
        }
    }
    // `settings.API_KEY`, `self.password`
    if is_path(body) && body.contains('.') && body.split('.').all(|part| part.chars().next().is_some_and(is_ident_start)) {
        return true;
    }
    // `String,` / `x;` — a name ending a field or a statement.
    body.len() < v.len() && is_path(body)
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

/// Whether `pos` follows a written escape — `\n`, `\r` or `\t` as two
/// characters, as `printf` and `echo -e` take them: a key can start there.
fn after_written_escape(b: &[u8], pos: usize) -> bool {
    pos >= 2 && b[pos - 2] == b'\\' && matches!(b[pos - 1], b'n' | b'r' | b't')
}

/// Whether a written escape (`\n`, `\r`, `\t`) starts at `pos`.
fn written_escape_at(b: &[u8], pos: usize) -> bool {
    b[pos] == b'\\' && matches!(b.get(pos + 1), Some(b'n' | b'r' | b't'))
}

/// Whether a written escape at `pos` is a record boundary: after it (and any
/// written escapes that follow) comes a key and its `=` or `:` — the next
/// assignment or header. A written escape followed by anything else is part
/// of the value (EYES on `41735e5`: a credential may hold one).
fn record_boundary_at(b: &[u8], pos: usize) -> bool {
    let mut k = pos;
    while k < b.len() && written_escape_at(b, k) {
        k += 2;
    }
    if k == pos || !(k < b.len() && (b[k].is_ascii_alphabetic() || b[k] == b'_')) {
        return false;
    }
    while k < b.len() && is_key_char(b[k]) {
        k += 1;
    }
    while k < b.len() && matches!(b[k], b' ' | b'\t') {
        k += 1;
    }
    matches!(b.get(k), Some(b'=' | b':'))
}

/// The quote `pos` stands inside on its line, if any: single quotes take no
/// escapes, double quotes and the bare text take a backslash's.
fn open_quote_at(b: &[u8], pos: usize) -> Option<u8> {
    let mut open = None;
    let mut i = line_start(b, pos);
    while i < pos {
        match (open, b[i]) {
            (Some(b'\''), b'\'') | (Some(b'"'), b'"') => open = None,
            (None, q @ (b'\'' | b'"')) => open = Some(q),
            (None | Some(b'"'), b'\\') => i += 1,
            _ => {}
        }
        i += 1;
    }
    open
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
        // A key inside JSON quoted in a string: `\"key\": …`.
        if c == b'\\' && b.get(i + 1) == Some(&b'"') {
            if let Some(next) = escaped_key(text, i, out) {
                i = next;
                continue;
            }
            i += 2;
            continue;
        }
        // A quoted key: `"key":` / `'key':` / `"key" =`.
        if c == b'"' || c == b'\'' {
            if let Some(next) = quoted_key(text, i, out) {
                i = next;
                continue;
            }
            i += 1;
            continue;
        }
        if !(c.is_ascii_alphabetic() || c == b'_') || (i > 0 && !is_boundary(b[i - 1]) && !after_written_escape(b, i)) {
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
    // The quote the key stands just inside — or, for a key after a written
    // escape (`printf 'A=1\nB_TOKEN=2'`), the string it continues.
    let opener = key_start
        .checked_sub(1)
        .map(|q| b[q])
        .filter(|c| matches!(c, b'"' | b'\'' | b'`'))
        .or_else(|| after_written_escape(b, key_start).then(|| open_quote_at(b, key_start)).flatten());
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
    while e < b.len() && b[e] != quote && b[e] != b'\n' && e - q <= 192 {
        if b[e] == b'\\' {
            // A JSON escape in the key (`"pass\u0077ord"`): double quotes only.
            if quote != b'"' {
                return None;
            }
            e += 1;
        }
        e += 1;
    }
    if e >= b.len() || b[e] != quote {
        return None;
    }
    let raw = &text[q + 1..e];
    let decoded;
    let key = if raw.contains('\\') {
        decoded = decode_json_key(raw)?;
        decoded.as_str()
    } else {
        raw
    };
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

/// A key of JSON quoted inside a string, at `q` (its `\"`): on `:` and a
/// credential key, read the value one escape level down. Returns where to
/// resume, or `None` when this is no key.
fn escaped_key(text: &str, q: usize, out: &mut Vec<SecretSpan>) -> Option<usize> {
    let b = text.as_bytes();
    let start = q + 2;
    let close = escaped_string_end(b, start)?;
    let raw = &text[start..close];
    if raw.is_empty() || raw.len() > 192 || raw.contains(['\n', '"']) {
        return None;
    }
    // One escape level down, then the key's own JSON escapes.
    let mut once = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            once.extend(chars.next());
        } else {
            once.push(c);
        }
    }
    let decoded = if once.contains('\\') { decode_json_key(&once)? } else { once };
    let mut p = close + 2;
    while p < b.len() && matches!(b[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= b.len() || b[p] != b':' {
        return None;
    }
    let kind = key_kind(&decoded);
    let mut v = p + 1;
    while v < b.len() && matches!(b[v], b' ' | b'\t') {
        v += 1;
    }
    typed_value(text, v, kind, true, out);
    Some(close + 2)
}

/// A JSON string's inside with its escapes decoded (`pass\u0077ord` →
/// `password`), or `None` when they are not valid JSON escapes.
fn decode_json_key(inner: &str) -> Option<String> {
    serde_json::from_str::<String>(&format!("\"{inner}\"")).ok().filter(|k| k.len() <= 96)
}

/// Past the `}` that closes the brace at `open` (`${…}`), nested braces and
/// quoted parts inside it honoured; an unclosed one runs to the line's end.
fn brace_end(b: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut e = open;
    while e < b.len() {
        match b[e] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return e + 1;
                }
            }
            b'"' | b'\'' => match closing_quote(b, e) {
                Some(c) => e = c,
                None => return line_end_at(b, e),
            },
            b'\\' => e += 1,
            b'\n' | b'\r' => return e,
            _ => {}
        }
        e += 1;
    }
    b.len()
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

/// The value after a quoted key, at `v` — in JSON (or a quoted-key YAML or
/// TOML member), or, `escaped`, in JSON quoted inside a string
/// (`{\"token\": 1234}`). A string's inside goes; a bare scalar becomes a
/// QUOTED marker ([`ASSIGNED_JSON`]), so JSON stays JSON; an array or object
/// under the key goes whole, as one quoted marker when it closes and to the
/// end of the text when it does not (a clipped answer).
fn typed_value(text: &str, v: usize, kind: KeyKind, escaped: bool, out: &mut Vec<SecretSpan>) {
    let b = text.as_bytes();
    if v >= b.len() || text[v..].starts_with("[redacted: ") || kind == KeyKind::Plain {
        return;
    }
    if escaped && text[v..].starts_with("\\\"") {
        let body = v + 2;
        let end = escaped_string_end(b, body).unwrap_or_else(|| line_end_at(b, body));
        push(out, text, body, end, true, kind);
        return;
    }
    if matches!(b[v], b'{' | b'[') {
        match container_end(text, v, escaped) {
            Some(e) => out.push(SecretSpan { start: v, end: e, reason: if escaped { ASSIGNED_JSON_ESCAPED } else { ASSIGNED_JSON } }),
            None => out.push(SecretSpan { start: v, end: b.len(), reason: ASSIGNED }),
        }
        return;
    }
    let mut e = v;
    while e < b.len() && !matches!(b[e], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'\\') {
        e += 1;
    }
    if e == v || keeps_value(&text[v..e], false) {
        return;
    }
    if kind == KeyKind::Authorization {
        push(out, text, v, e, false, kind);
        return;
    }
    out.push(SecretSpan { start: v, end: e, reason: if escaped { ASSIGNED_JSON_ESCAPED } else { ASSIGNED_JSON } });
}

/// Where a string of JSON quoted inside a string ends: the index of its
/// closing `\"`, read one escape level down (`\\\"` is a quote inside it).
fn escaped_string_end(b: &[u8], body: usize) -> Option<usize> {
    let mut i = body;
    while i < b.len() {
        let (c, width) = if b[i] == b'\\' && i + 1 < b.len() { (b[i + 1], 2) } else { (b[i], 1) };
        if c == b'"' && width == 2 {
            return Some(i);
        }
        if c == b'\\' && width == 2 {
            // An escape inside the inner string: skip what it escapes.
            let next = i + 2;
            i = next + if b.get(next) == Some(&b'\\') { 2 } else { 1 };
            continue;
        }
        if c == b'\n' {
            return None;
        }
        i += width;
    }
    None
}

/// Where the JSON array or object opening at `v` closes (one past its last
/// byte), strings honoured; `escaped`, the text is JSON quoted inside a
/// string and is read one escape level down. `None` when it never closes.
fn container_end(text: &str, v: usize, escaped: bool) -> Option<usize> {
    let b = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut i = v;
    while i < b.len() {
        // One decoded character and the bytes it takes.
        let (c, width) = if escaped && b[i] == b'\\' && i + 1 < b.len() {
            (b[i + 1], 2)
        } else {
            (b[i], 1)
        };
        if in_string {
            if c == b'\\' {
                // An escape inside the string: skip the character it escapes.
                let next = i + width;
                let skip = if escaped && b.get(next) == Some(&b'\\') { 2 } else { 1 };
                i = next + skip;
                continue;
            }
            if c == b'"' {
                in_string = false;
            }
        } else {
            match c {
                b'"' => in_string = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i + width);
                    }
                }
                _ => {}
            }
        }
        i += width;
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
            // A command substitution is a reference whole, spaces and all.
            if text[v..].starts_with("$(") {
                let mut depth = 0usize;
                for (n, ch) in text[v + 1..].char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                if is_reference(&text[v..v + 2 + n], false) {
                                    return;
                                }
                                break;
                            }
                        }
                        '\n' => break,
                        _ => {}
                    }
                }
            }
            // One shell word: a braced expansion to its matching brace and a
            // quoted part to its closing quote are inside it, spaces and all
            // (`${X:-"two words"}`, `ab"c d"`; EYES `7fe69091`). The quote
            // that opened before the key (`"TOKEN=abc"`) closes it.
            let mut e = v;
            while e < b.len() {
                match b[e] {
                    b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b')' | b'`' | b'<' | b'>' => break,
                    q @ (b'"' | b'\'') if opener == Some(q) => break,
                    // Inside a quoted string, a written escape that the next
                    // assignment follows ends the value.
                    b'\\' if opener.is_some() && record_boundary_at(b, e) => break,
                    b'"' | b'\'' => e = closing_quote(b, e).map_or(line_end_at(b, e), |c| c + 1),
                    b'$' if b.get(e + 1) == Some(&b'{') => e = brace_end(b, e + 1),
                    b'\\' if e + 1 < b.len() && !matches!(b[e + 1], b'\n' | b'\r') => e += 2,
                    _ => e += 1,
                }
            }
            push(out, text, v, e.min(b.len()), false, kind);
        }
        Style::Typed => typed_value(text, v, kind, false, out),
        Style::Line => {
            let mut e = line_end_at(b, v);
            if let Some(q) = opener {
                if let Some(n) = text[v..e].find(q as char) {
                    e = v + n;
                }
                if let Some(n) = (v..e).find(|&n| record_boundary_at(b, n)) {
                    e = n;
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
            // Unquoted code stays (`reads_as_code`); words with spaces are
            // the value — the line's grammar says it is assigned.
            if kind != KeyKind::Authorization && reads_as_code(value) {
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
    /// A bare JSON value's marker, written quoted by the replacement.
    const J: &str = "[redacted: assigned value]";

    /// `text` redacted as the redaction path does it (both finders, merged,
    /// quoted markers for bare JSON values).
    fn full(text: &str) -> String {
        super::super::secret_scan::redact(text).into_owned()
    }

    /// Several assignments in ONE quoted string, separated by a written
    /// escape (`\n`, `\r`, `\t`) as `printf` and `echo -e` take them: each
    /// value ends at the escape and each later key is found, so the record of
    /// the command keeps every key and what follows the string (reported from
    /// the live check of install U, 2026-12-15).
    #[test]
    fn assignments_joined_by_a_written_newline_in_one_quoted_string_are_read_one_by_one() {
        let single = r"printf 'CANARY_DB_PASSWORD=canary-1\nCANARY_API_TOKEN=canary-2\nMAX_TOKENS=4096\nNOTE=plain' > f && cat f";
        assert_eq!(
            red(single),
            format!(r"printf 'CANARY_DB_PASSWORD={A}\nCANARY_API_TOKEN={A}\nMAX_TOKENS=4096\nNOTE=plain' > f && cat f")
        );
        let double = r#"echo -e "A_SECRET=canary-3\r\nB_TOKEN=canary-4\tC=keep" | tee f"#;
        assert_eq!(red(double), format!(r#"echo -e "A_SECRET={A}\r\nB_TOKEN={A}\tC=keep" | tee f"#));
        // A header after a written newline, inside the same string.
        let header = r"printf 'X-Api-Key: canary-5\nAccept: */*' | curl -H @- x";
        assert_eq!(red(header), format!(r"printf 'X-Api-Key: {A}\nAccept: */*' | curl -H @- x"));
        // A quote inside an earlier value does not close the string.
        let quoted = r#"printf 'A_TOKEN="canary-6"\nB_TOKEN=canary-7' > f"#;
        assert_eq!(red(quoted), format!(r#"printf 'A_TOKEN="{A}"\nB_TOKEN={A}' > f"#));
        // A written escape NOT followed by a key and `=`/`:` is part of the
        // value: the whole credential goes (EYES on `41735e5`).
        assert_eq!(red(r"printf 'A_TOKEN=abc\ndef-rest\n' > f"), format!(r"printf 'A_TOKEN={A}' > f"));
        assert_eq!(red(r#"echo -e "A_SECRET=x\t\ty z""#), format!(r#"echo -e "A_SECRET={A} z""#));
        assert_eq!(red(r"printf 'A_TOKEN=abc\n\nB_TOKEN=d'"), format!(r"printf 'A_TOKEN={A}\n\nB_TOKEN={A}'"));
        // Unchanged: an unquoted value keeps a written escape as part of it
        // (the shell reads `\n` there as `n`), and an escaped quote stays in.
        assert_eq!(red(r"A_TOKEN=canary\nrest next"), format!("A_TOKEN={A} next"));
        assert_eq!(red(r#""A_TOKEN=can\"ary" x"#), format!(r#""A_TOKEN={A}" x"#));
    }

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
        assert_eq!(full(r#"{"token": 1234}"#), format!(r#"{{"token": "{J}"}}"#));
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
            "commit 3158c57205219999b81638ecfb39252687bc3512 fixed the token refresh",
            "sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "session 6f1c2a9e-1d2b-4c3d-9e8f-0a1b2c3d4e5f",
            "see /etc/app/password/README.md",
            "    token: String,",
            "    password: Option<String>,",
            "let token = parse(input);",
            "token = os.environ.get(\"API_TOKEN\")",
            "password = getpass()",
            "api_key = settings.API_KEY",
            "secret = config[\"secret\"];",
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

    /// A line value is the value whatever it holds (EYES `21518b7e`): words
    /// with spaces and a `(` inside it go, in YAML and in INI alike; only a
    /// value that reads as code stays. A line-initial `Password: <sentence>`
    /// in prose is redacted too — the cost of reading the grammar.
    #[test]
    fn a_multiword_line_value_is_the_value() {
        assert_eq!(red("db:\n  password: correct horse canary staple\n"), format!("db:\n  password: {A}\n"));
        assert_eq!(red("[db]\npassword = canary value with spaces (old)\n"), format!("[db]\npassword = {A}\n"));
        assert_eq!(red("token: p(ss)canary-0001"), format!("token: {A}"));
        assert_eq!(red("api_key = canary words # rotate"), format!("api_key = {A} # rotate"));
        assert_eq!(red("Password: rotate it monthly and never commit it."), format!("Password: {A}"));
    }

    /// A reference is kept only in its complete syntax (EYES `21518b7e`): a
    /// quoted literal that starts with `$` is a value.
    #[test]
    fn a_quoted_literal_starting_with_a_dollar_is_a_value() {
        assert_eq!(red(r#"{"password": "$ecretCanary1"}"#), format!(r#"{{"password": "{A}"}}"#));
        assert_eq!(red("DB_PASSWORD=\"$ecretCanary1\""), format!("DB_PASSWORD=\"{A}\""));
        assert_eq!(red("password: \"$(canary\""), format!("password: \"{A}\""));
        assert_eq!(red("password: \"${unclosed\""), format!("password: \"{A}\""));
        assert_eq!(red("password: <canary<x>>"), format!("password: {A}"));
        for kept in [
            "DB_PASSWORD=\"$DB_PASSWORD\"",
            "DB_PASSWORD=$db_password",
            "password: \"${VAULT_DB_PASSWORD}\"",
            "DB_PASSWORD=$(vault read -field=pw db)",
            "password: %DB_PASSWORD%",
        ] {
            assert_eq!(red(kept), kept, "{kept}");
        }
    }

    /// JSON in text stays JSON (EYES `59d12b88`): a bare number under a
    /// credential key becomes a quoted marker, an array or object under one
    /// goes whole as one, and the result still parses.
    #[test]
    fn json_in_text_stays_valid_and_loses_bare_values_and_containers() {
        let text = r#"{"user": "a", "token": 1234, "client_secret": {"current": "canary-0001", "n": [1, {"x": "]"}]}, "n": 2}"#;
        let out = full(text);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        assert_eq!(v["token"], J);
        assert_eq!(v["client_secret"], J);
        assert_eq!((v["user"].as_str(), v["n"].as_i64()), (Some("a"), Some(2)));
        assert!(!out.contains("canary-0001") && !out.contains("1234"), "{out}");
        // A typed bool or null stays; so does a plain key's number.
        assert_eq!(full(r#"{"password": null, "token_count": 3}"#), r#"{"password": null, "token_count": 3}"#);
        // Idempotent.
        assert_eq!(full(&out), out);
        // A container that never closes (a clipped answer) goes to the end.
        assert_eq!(full(r#"{"summary": "s", "client_secret": {"current": "canary-0002", "#), format!(r#"{{"summary": "s", "client_secret": {A}"#));
    }

    /// JSON quoted inside a string (`{\"key\": …}`, a log line or a payload
    /// printed by a program) is read one escape level down: its keys count,
    /// its string values go, a bare value's marker has escaped quotes, and
    /// the outer string still parses.
    #[test]
    fn escaped_json_keys_are_read_and_the_outer_string_stays_valid() {
        let inner = r#"{"user":"a","password":"canary-value-0001","pin_token":1234,"api_key":"canary\"0002","n":1}"#;
        let printed = serde_json::to_string(inner).unwrap();
        let line = format!("payload={printed}");
        let out = full(&line);
        assert!(!out.contains("canary") && !out.contains("1234"), "{out}");
        let outer: String = serde_json::from_str(out.strip_prefix("payload=").unwrap()).unwrap_or_else(|e| panic!("{e}: {out}"));
        let v: serde_json::Value = serde_json::from_str(&outer).unwrap_or_else(|e| panic!("{e}: {outer}"));
        assert_eq!((v["password"].as_str(), v["pin_token"].as_str(), v["api_key"].as_str()), (Some(A), Some(J), Some(A)));
        assert_eq!((v["user"].as_str(), v["n"].as_i64()), (Some("a"), Some(1)));
        // An escaped container under a credential key goes whole, quoted.
        let nested = serde_json::to_string(r#"{"client_secret":{"a":"canary-0003"},"b":2}"#).unwrap();
        let out = full(&nested);
        let outer: String = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        let v: serde_json::Value = serde_json::from_str(&outer).unwrap();
        assert_eq!((v["client_secret"].as_str(), v["b"].as_i64()), (Some(J), Some(2)));
    }

    /// A credential key written with JSON escapes is the key it decodes to
    /// (EYES `2685bcc1`), in JSON in text, in JSON quoted in a string, and in
    /// a clipped reply.
    #[test]
    fn a_key_written_with_json_escapes_is_read_decoded() {
        // Built with an explicit backslash, so the committed bytes hold the
        // escapes themselves (`pass\u0077ord`, `client\u005fsecret`,
        // `api\u005Fkey`), never the decoded key. (A tool that writes this
        // file may decode a lone escape on the way; the backslash is built.)
        let bs = '\\';
        let text = format!(r#"{{"user": "a", "pass{bs}u0077ord": "canary-u-0001", "client{bs}u005fsecret": 42, "n": 1}}"#);
        assert!(text.contains(&format!("pass{bs}u0077ord")) && text.contains(&format!("client{bs}u005fsecret")) && !text.contains("password"), "{text}");
        let text = text.as_str();
        let out = full(text);
        assert!(!out.contains("canary-u-0001") && !out.contains("42,"), "{out}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        assert_eq!((v["password"].as_str(), v["client_secret"].as_str(), v["n"].as_i64()), (Some(A), Some(J), Some(1)));
        // One level down: JSON quoted in a string escapes the backslash too.
        let printed = serde_json::to_string(text).unwrap();
        assert!(printed.contains(r"pass\\u0077ord"), "{printed}");
        let out = full(&printed);
        assert!(!out.contains("canary-u-0001"), "{out}");
        let inner: String = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        let v: serde_json::Value = serde_json::from_str(&inner).unwrap_or_else(|e| panic!("{e}: {inner}"));
        assert_eq!((v["password"].as_str(), v["client_secret"].as_str()), (Some(A), Some(J)));
        let clipped = format!(r#"{{"summary": "s", "api{bs}u005Fkey": {{"current": "canary-u-0002", "#);
        assert!(clipped.contains(&format!("api{bs}u005Fkey")) && !clipped.contains("api_key"), "{clipped}");
        assert!(!full(&clipped).contains("canary-u-0002"), "{}", full(&clipped));
        // The clipped key one level down, as a reply quoted in a string.
        let clipped_printed = format!(r#"{{\"summary\": \"s\", \"api{bs}{bs}u005Fkey\": {{\"current\": \"canary-u-0004\", "#);
        assert!(clipped_printed.contains(r"api\\u005Fkey"), "{clipped_printed}");
        assert!(!full(&clipped_printed).contains("canary-u-0004"), "{}", full(&clipped_printed));
        // An escaped quote in a key is still that key.
        assert_eq!(red(r#"{"a\"b": "x", "token": "canary-u-0003"}"#), format!(r#"{{"a\"b": "x", "token": "{A}"}}"#));
    }

    /// A shell expansion that carries a default or an alternative carries a
    /// value (EYES `2eb206dc`); only a plain `${NAME}` is a reference.
    #[test]
    fn an_expansion_with_a_default_is_a_value() {
        assert_eq!(red("DB_PASSWORD=${DB_PASSWORD:-canary-default-0001}"), format!("DB_PASSWORD={A}"));
        assert_eq!(red("password: \"${VAULT_PW:=canary-default-0002}\""), format!("password: \"{A}\""));
        assert_eq!(red(r#"{"token": "${T:+canary-default-0003}"}"#), format!(r#"{{"token": "{A}"}}"#));
        // A quoted fallback is inside the expansion, spaces and all (EYES
        // `7fe69091`), and so is a quoted part of a word.
        assert_eq!(red(r#"DB_PASSWORD=${DB_PASSWORD:-"canary fallback 0004"} ls"#), format!("DB_PASSWORD={A} ls"));
        assert_eq!(red("export API_TOKEN=${T:-'canary fallback 0005'}; echo"), format!("export API_TOKEN={A}; echo"));
        assert_eq!(red(r#"SECRET=ab"canary part 0006" next"#), format!("SECRET={A} next"));
        // The quote that opened before the key still closes the value.
        assert_eq!(red(r#"sh -c "TOKEN=canary-0007" x"#), format!(r#"sh -c "TOKEN={A}" x"#));
        for kept in ["DB_PASSWORD=${DB_PASSWORD}", "password: \"${vault_db_password}\""] {
            assert_eq!(red(kept), kept, "{kept}");
        }
    }
}
