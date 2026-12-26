//! The accounts' addresses stay out of what a controller reads: every address
//! bot-hq knows of (`Storage::recorded_account_emails`) is masked in an
//! `app_control` reply and in a watch's wake row, wherever the text came from
//! (a billing notice in a history, a quoted line in a document). The folder an
//! account is signed in to names it there. Only these addresses are masked,
//! and only for controllers: the window shows them as before.
use crate::storage::Storage;
use anyhow::Result;
use serde_json::Value;

const MASK: &str = "[address]";

/// The recorded addresses, in ASCII lower case, the longest first.
pub(super) struct AccountMask(Vec<String>);

impl AccountMask {
    pub(super) async fn read(storage: &Storage) -> Result<Self> {
        let mut all: Vec<String> = storage.recorded_account_emails().await?.iter().map(|a| a.trim().to_ascii_lowercase()).filter(|a| a.contains('@')).collect();
        all.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        all.dedup();
        Ok(Self(all))
    }

    /// `text` without the addresses, or `None` when it holds none.
    pub(super) fn text(&self, text: &str) -> Option<String> {
        if self.0.is_empty() || !text.contains('@') {
            return None;
        }
        // Lowered byte for byte, so its positions are the text's own.
        let low = text.to_ascii_lowercase();
        let mut masked = String::new();
        let mut from = 0;
        for (at, _) in low.match_indices('@') {
            let found = self.0.iter().filter_map(|address| around(&low, at, address)).max_by_key(|(start, end)| end - start);
            if let Some((start, end)) = found.filter(|(start, _)| *start >= from) {
                masked.push_str(&text[from..start]);
                masked.push_str(MASK);
                from = end;
            }
        }
        (from > 0).then(|| masked + &text[from..])
    }

    /// Every string of `value`, masked in place. Names of fields stay.
    pub(super) fn value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some(masked) = self.text(text) {
                    *text = masked;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.value(v)),
            Value::Object(fields) => fields.values_mut().for_each(|v| self.value(v)),
            _ => {}
        }
    }
}

/// What an `app_control` call answers, with `mask` as it is read after the
/// call. When that can't be read the answer is not shown, since it may hold an
/// address: what is said instead is whether the request went through.
pub(super) fn masked(result: Result<Value>, mask: Result<AccountMask>) -> Result<Value> {
    const UNREAD: &str = "the accounts' addresses, which are masked in every answer, could not be read. \
                          Read the state before you send a change again";
    match (result, mask) {
        (Ok(mut reply), Ok(mask)) => {
            mask.value(&mut reply);
            Ok(reply)
        }
        (Err(error), Ok(mask)) => Err(match mask.text(&format!("{error:#}")) {
            Some(masked) => anyhow::Error::msg(masked),
            None => error,
        }),
        (result, Err(e)) => {
            tracing::warn!(?e, went_through = result.is_ok(), "an app_control answer is held back");
            match result {
                Ok(_) => anyhow::bail!("the request went through, but its answer is not shown: {UNREAD}"),
                Err(_) => anyhow::bail!("the request ended in an error, but the error is not shown: {UNREAD}"),
            }
        }
    }
}

/// `text` for a controller, before it is cut into pages: a page that ends
/// inside an address shows a half that no mask knows.
pub(super) async fn without_addresses(storage: &Storage, text: String) -> Result<String> {
    Ok(AccountMask::read(storage).await?.text(&text).unwrap_or(text))
}

/// Where `address` stands in `low` around the `@` at `at`: whole, or cut by
/// the text's own start or end — a page or a line ends where its size says,
/// and the half that shows would name the account all the same.
fn around(low: &str, at: usize, address: &str) -> Option<(usize, usize)> {
    let (name, domain) = address.split_once('@')?;
    let (before, after) = (&low[..at], &low[at + 1..]);
    let start = if before.ends_with(name) {
        at - name.len()
    } else if !before.is_empty() && name.ends_with(before) {
        0
    } else {
        return None;
    };
    if in_a_name(&before[..start]) {
        return None;
    }
    let shown = after.strip_suffix('…').unwrap_or(after);
    let end = if after.starts_with(domain) {
        at + 1 + domain.len()
    } else if domain.starts_with(shown) {
        at + 1 + shown.len()
    } else {
        return None;
    };
    let mut rest = low[end..].bytes();
    let longer = match rest.next() {
        Some(b'.') => rest.next().is_some_and(|b| b.is_ascii_alphanumeric()),
        Some(b) => b.is_ascii_alphanumeric() || b == b'-' || b == b'_',
        None => false,
    };
    (!longer).then_some((start, end))
}

/// Whether what follows `before` goes on with a name. The letter of an escape
/// does not count: in the text of a JSON value a line break is `\n`, and the
/// address that begins the next line stands right behind the `n`.
fn in_a_name(before: &str) -> bool {
    let escape = match before.as_bytes() {
        [.., b'\\', b'b' | b'f' | b'n' | b'r' | b't'] => true,
        [.., b'\\', b'u', a, b, c, d] => [a, b, c, d].iter().all(|x| x.is_ascii_hexdigit()),
        _ => false,
    };
    !escape && before.bytes().next_back().is_some_and(|b| b.is_ascii_alphanumeric() || b"._%+-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exactly_the_recorded_addresses_are_masked() {
        let mask = AccountMask(vec!["first.last@example.com".into(), "me@example.com".into()]);
        let masked = |text: &str| mask.text(text).unwrap_or_else(|| text.to_string());
        for (text, expected) in [
            ("signed in as Me@Example.com; it was first.last@example.com when", format!("signed in as {MASK}; it was {MASK} when")),
            ("<me@example.com>. Then ü me@example.com", format!("<{MASK}>. Then ü {MASK}")),
            ("bills me@example.com.", format!("bills {MASK}.")),
            // Behind an escape in the text of a JSON value, once or twice over.
            (r"a\nme@example.com\tme@example.com\u001bme@example.com", format!(r"a\n{MASK}\t{MASK}\u001b{MASK}")),
            (r"a\\nme@example.com", format!(r"a\\n{MASK}")),
            ("nme@example.com, u001bme@example.com", "nme@example.com, u001bme@example.com".into()),
            // Another's address, a longer one, one that only contains it.
            ("you@example.com", "you@example.com".into()),
            ("some@example.com", "some@example.com".into()),
            ("me@example.com.au", "me@example.com.au".into()),
            ("me@example.community", "me@example.community".into()),
            ("a @handle and @example.com", "a @handle and @example.com".into()),
            // Cut by the end or the start of the text shown.
            ("it was first.last@exam…", format!("it was {MASK}…")),
            ("it was first.last@", format!("it was {MASK}")),
            ("last@example.com when", format!("{MASK} when")),
            // Cut there, but not one of them.
            ("it was you@exam…", "it was you@exam…".into()),
            ("first.last@exam ple", "first.last@exam ple".into()),
        ] {
            assert_eq!(masked(text), expected, "{text}");
        }
        assert!(AccountMask(Vec::new()).text("me@example.com").is_none());

        let mut value = json!({"a": ["me@example.com", 4, null], "b": {"c": "[\"me@example.com\"]"}});
        mask.value(&mut value);
        assert_eq!(value, json!({"a": [MASK, 4, null], "b": {"c": format!("[\"{MASK}\"]")}}));
    }

    /// An answer whose mask can't be read is held back, and a change that went
    /// through is still told from a request that did not.
    #[test]
    fn an_answer_is_not_shown_without_its_mask() {
        let address = "me@example.com";
        let mask = || Ok(AccountMask(vec![address.into()]));
        assert_eq!(masked(Ok(json!({"a": address})), mask()).unwrap(), json!({"a": MASK}));
        assert_eq!(masked(Err(anyhow::anyhow!("no {address}")), mask()).unwrap_err().to_string(), format!("no {MASK}"));
        for (result, said) in [(Ok(json!({"a": address})), "the request went through"), (Err(anyhow::anyhow!("no {address}")), "the request ended in an error")] {
            let shown = format!("{:#}", masked(result, Err(anyhow::anyhow!("disk I/O error"))).unwrap_err());
            assert!(shown.starts_with(said) && !shown.contains('@') && !shown.contains("disk"), "{shown}");
        }
    }
}
