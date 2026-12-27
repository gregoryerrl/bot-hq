//! What the CLI itself says a failed request failed on, by class instead of by
//! wording: Claude Code names it in the `error` field of the messages it
//! writes itself, Codex in `codexErrorInfo`. The word lists of the pump stay
//! for a line without a class; a wording that is in no list used to pass as
//! any other failed turn.

use serde_json::Value;

use crate::text::floor_char_boundary;

/// The longest refusal shown; the CLI's own are one sentence.
const LINE_MAX: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiErrorClass {
    /// The provider refuses the account or its key: signed out, unpaid, not
    /// allowed. No later try helps before somebody acts.
    Refused,
    /// A limit, or only too many requests at once: the line tells them apart.
    RateLimit,
    /// The provider failed, or was not reached.
    Server,
    Other,
}

impl ApiErrorClass {
    /// Claude Code's word (`error` on its `<synthetic>` messages).
    pub fn of_claude(word: &str) -> Self {
        match word {
            "oauth_org_not_allowed" | "billing_error" | "authentication_failed" => Self::Refused,
            "rate_limit" => Self::RateLimit,
            "server_error" => Self::Server,
            _ => Self::Other,
        }
    }

    /// Codex's `codexErrorInfo`: a word, or an object named by one.
    pub fn of_codex(info: &Value) -> Self {
        let word = info.as_str().or_else(|| info.as_object()?.keys().next().map(String::as_str));
        match word.unwrap_or_default() {
            "unauthorized" => Self::Refused,
            "usageLimitExceeded" | "rateLimitExceeded" => Self::RateLimit,
            "serverOverloaded" | "flexUnavailable" | "internalServerError" | "httpConnectionFailed"
            | "responseStreamConnectionFailed" | "responseStreamDisconnected" | "responseTooManyFailedAttempts" => Self::Server,
            _ => Self::Other,
        }
    }
}

/// The CLI's words as a mark, an event or the window shows them: one line,
/// without secrets, addresses and the home folder, then cut. A refusal's is
/// made once, where it is read.
pub fn shown_line(text: &str) -> String {
    let home = directories::BaseDirs::new().map(|d| d.home_dir().display().to_string());
    line_without(text, home.as_deref())
}

/// The last line of `text` that says something, as [`shown_line`] shows it: a
/// secret of several lines is found in the whole.
pub fn last_shown_line(text: &str) -> String {
    let masked = crate::policy::secret_scan::redact(text);
    masked.lines().rev().find(|l| !l.trim().is_empty()).map(shown_line).unwrap_or_default()
}

fn line_without(text: &str, home: Option<&str>) -> String {
    // Secrets first: the scanner reads the text's own line ends.
    let masked = crate::policy::secret_scan::redact(text);
    let line = masked.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = without_addresses(&crate::core::telemetry::redact_home(&line, home));
    let cut = floor_char_boundary(&line, LINE_MAX);
    if cut == line.len() {
        line
    } else {
        format!("{}…", line[..cut].trim_end())
    }
}

/// Every mail address in `text` as `[address]`, known to bot-hq or not.
fn without_addresses(text: &str) -> String {
    let local = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_alphanumeric() || ".-".contains(c);
    let (mut shown, mut from) = (String::new(), 0);
    for (at, _) in text.match_indices('@') {
        let start = text[from..at].rfind(|c| !local(c)).map_or(from, |i| {
            let i = from + i;
            i + text[i..].chars().next().map_or(0, char::len_utf8)
        });
        let behind = &text[at + 1..];
        let end = behind.find(|c| !domain(c)).unwrap_or(behind.len());
        let name = behind[..end].trim_end_matches(['.', '-']);
        if start == at || !name.contains('.') {
            continue;
        }
        shown.push_str(&text[from..start]);
        shown.push_str("[address]");
        from = at + 1 + name.len();
    }
    shown + &text[from..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_harness_names_its_refusals_and_its_limits() {
        for (word, class) in [
            ("oauth_org_not_allowed", ApiErrorClass::Refused),
            ("billing_error", ApiErrorClass::Refused),
            ("authentication_failed", ApiErrorClass::Refused),
            ("rate_limit", ApiErrorClass::RateLimit),
            ("server_error", ApiErrorClass::Server),
            ("invalid_request", ApiErrorClass::Other),
            ("a word of a later version", ApiErrorClass::Other),
        ] {
            assert_eq!(ApiErrorClass::of_claude(word), class, "{word}");
        }
        for (info, class) in [
            (json!("unauthorized"), ApiErrorClass::Refused),
            (json!("usageLimitExceeded"), ApiErrorClass::RateLimit),
            (json!("rateLimitExceeded"), ApiErrorClass::RateLimit),
            (json!("serverOverloaded"), ApiErrorClass::Server),
            (json!({"httpConnectionFailed": {"httpStatusCode": 502}}), ApiErrorClass::Server),
            (json!("contextWindowExceeded"), ApiErrorClass::Other),
            (json!("other"), ApiErrorClass::Other),
            (Value::Null, ApiErrorClass::Other),
        ] {
            assert_eq!(ApiErrorClass::of_codex(&info), class, "{info}");
        }
    }

    #[test]
    fn a_refusals_line_holds_no_address_no_home_folder_and_no_secret() {
        let shown = |text: &str| line_without(text, Some("/Users/someone"));
        assert_eq!(shown("Your plan has ended.\n  Renew it."), "Your plan has ended. Renew it.");
        assert_eq!(
            shown("first.last+work@mail.example.com can't use /Users/someone/.claude-2; ask (admin@example.org)."),
            "[address] can't use ~/.claude-2; ask ([address])."
        );
        assert_eq!(shown("é.b@example.com. Next"), "[address]. Next");
        assert_eq!(shown("at 5 @ noon, @someone, a@b"), "at 5 @ noon, @someone, a@b", "no address");
        assert_eq!(line_without(r"see C:\Users\someone\.claude-2", Some(r"C:\Users\someone")), r"see ~\.claude-2");
        let key = format!("sk-ant-api03-{}", "a1B2".repeat(20));
        assert!(!shown(&format!("invalid key {key}")).contains("a1B2a1B2"));
        // The scanner finds the end of a cut-short key by its lines.
        let header = format!("-----BEGIN RSA {}-----", "PRIVATE KEY");
        assert_eq!(shown(&format!("bad key:\n{header}\nMIIEfake+/line==\nMIIEfake2\nask the user")), "bad key: [redacted: a PEM private key block] ask the user");
        // Also when the text's last line is asked for: it is the key's own.
        assert_eq!(last_shown_line(&format!("bad key:\n{header}\nMIIEfake+/line==\n\n")), "[redacted: a PEM private key block]");
        assert_eq!(last_shown_line("one\n two \n \n"), "two");
        // Masked before it is cut: no half of an address is left at the end.
        let long = format!("{} someone@example.com and more words behind it", "x".repeat(190));
        let line = shown(&long);
        assert!(line.ends_with('…') && line.len() <= LINE_MAX + '…'.len_utf8(), "{line}");
        assert!(!line.contains("some"), "{line}");
        assert_eq!(shown(&"é".repeat(150)).chars().filter(|c| *c == 'é').count(), 100, "cut between letters");
    }
}
