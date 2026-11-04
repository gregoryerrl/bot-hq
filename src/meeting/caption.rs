//! The live caption of what the meeting's voice is saying (slice 1b J; the
//! user, 2026-11-04 15:26Z: "see the caption WHILE the voice agent is
//! speaking, not AFTER").
//!
//! **Only what cannot be the start of a secret is shown** (EYES-2 42cf6c37,
//! d06ef04e; plan-eyes 15:35Z). A line still arriving could be partway
//! through a token the scanner recognises only when complete — a signed JWT
//! only at its third segment. Every shape `secret_scan::find_secrets` knows is
//! one unbroken run of non-space characters except a PEM block, so the
//! caption is the accumulated line up to its last whitespace (the word still
//! arriving is withheld), cut before any `-----BEGIN` with no `-----END` after
//! it, and redacted as a whole — so a secret split across deltas is caught as
//! one. Captions are never saved or logged; the completed, redacted row is the
//! record.

use crate::policy::secret_scan::redact;

/// The part of `line` — the voice's words so far — that may be shown now.
pub fn safe_caption(line: &str) -> String {
    let words = line.rfind(char::is_whitespace).map_or("", |at| &line[..at]);
    let mut shown = words;
    let mut from = 0;
    while let Some(begin) = shown[from..].find("-----BEGIN").map(|i| from + i) {
        if !shown[begin..].contains("-----END") {
            shown = &shown[..begin];
            break;
        }
        from = begin + "-----BEGIN".len();
    }
    redact(shown.trim_end()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic secrets of every family the scanner knows, each with a piece
    /// of its secret part that must never be shown.
    fn secrets() -> Vec<(String, String)> {
        let b = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        let body = |s: &str| s.chars().take(12).collect::<String>();
        vec![
            (format!("ghp_{b}"), body(b)),
            (format!("github_pat_{b}"), body(b)),
            (format!("sk-{b}"), body(b)),
            (format!("sk-ant-{b}"), body(b)),
            ("AKIAABCDEFGHIJKLMNOP".to_string(), "ABCDEFGHIJKL".to_string()),
            (format!("xoxb-{b}"), body(b)),
            (format!("eyJ{b}.eyJ{b}.{b}"), body(b)),
            (format!("1|{}cD", "Ab".repeat(20)), "AbAbAbAbAbAb".to_string()),
            (format!("aws_secret_access_key = {}", "Ab1/".repeat(10)), "Ab1/Ab1/Ab1/".to_string()),
            (format!("-----BEGIN PRIVATE KEY-----\nMII{b}\n{b}\n-----END PRIVATE KEY-----"), format!("MII{}", body(b))),
        ]
    }

    /// Fed one character at a time — every possible split point — no caption
    /// ever shows a piece of the secret's body, and the finished line shows
    /// it redacted.
    #[test]
    fn no_split_point_shows_part_of_a_secret() {
        for (secret, body) in secrets() {
            let line = format!("Here is the value {secret} and that is all.");
            let mut acc = String::new();
            for c in line.chars() {
                acc.push(c);
                let shown = safe_caption(&acc);
                assert!(!shown.contains(&body), "{secret}: showed {shown:?} of {acc:?}");
            }
            // Finished, the line shows the secret redacted (a PEM block's
            // redaction runs to the end of its END line).
            let finished = safe_caption(&format!("{line} "));
            assert!(finished.contains("[redacted:") && !finished.contains(&body), "{secret}: {finished}");
            assert!(finished.starts_with("Here is the value"), "{finished}");
        }
    }

    #[test]
    fn words_appear_as_they_complete() {
        assert_eq!(safe_caption("Slide"), "");
        assert_eq!(safe_caption("Slide 18 is"), "Slide 18");
        assert_eq!(safe_caption("Slide 18 is about scaling. "), "Slide 18 is about scaling.");
        assert_eq!(safe_caption("café crème au lait"), "café crème au");
        // An unclosed block withholds everything from its start.
        assert_eq!(safe_caption("Key: -----BEGIN RSA PRIVATE KEY-----\nMIIabc\nmore "), "Key:");
    }
}
