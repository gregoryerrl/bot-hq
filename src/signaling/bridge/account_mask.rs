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
#[derive(Clone, PartialEq)]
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

    /// `text` as a string of a reply: when it is a JSON array or object, by the
    /// strings in it. In its own letters a line break is `\n`, and that `n`
    /// reads as the first letter of the name behind it.
    pub(super) fn string(&self, text: &str) -> Option<String> {
        let nested = !self.0.is_empty() && text.trim_start().starts_with(['[', '{']) && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
        if !nested {
            return self.text(text);
        }
        let masked = self.in_json(text);
        (masked != text).then_some(masked)
    }

    /// The strings of `json`, which is valid JSON, masked as what they say, the
    /// names of its fields too. All else of it stays as it is written.
    pub(super) fn in_json(&self, json: &str) -> String {
        let (mut masked, mut rest) = (String::new(), json);
        while let Some(open) = rest.find('"') {
            let mut end = open + 1;
            while rest.as_bytes()[end] != b'"' {
                end += if rest.as_bytes()[end] == b'\\' { 2 } else { 1 };
            }
            let literal = &rest[open..=end];
            masked.push_str(&rest[..open]);
            match serde_json::from_str::<Said>(literal) {
                Ok(Said(text)) => match self.string(&text) {
                    Some(text) => masked.push_str(&Value::from(text).to_string()),
                    None => masked.push_str(literal),
                },
                // Not read as a string: masked by its letters.
                Err(_) => masked.push_str(self.text(literal).as_deref().unwrap_or(literal)),
            }
            rest = &rest[end + 1..];
        }
        masked + rest
    }

    /// Every string of `value`, masked in place. Names of fields stay.
    pub(super) fn value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some(masked) = self.string(text) {
                    *text = masked;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.value(v)),
            Value::Object(fields) => fields.values_mut().for_each(|v| self.value(v)),
            _ => {}
        }
    }
}

/// What a string in a JSON text says. Half of a surrogate pair (`\ud800`) is
/// valid there and no `String` can hold it, so it is read as `\u{fffd}`: the
/// rest of the string says what it says.
struct Said(String);

impl<'de> serde::Deserialize<'de> for Said {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        struct Bytes;
        impl serde::de::Visitor<'_> for Bytes {
            type Value = Said;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string")
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> std::result::Result<Said, E> {
                Ok(Said(String::from_utf8_lossy(bytes).into_owned()))
            }
        }
        from.deserialize_bytes(Bytes)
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

/// [`masked`] for pages cut from a text that `before` masked whole, by what its
/// strings say when it is JSON: `of` a card, a history, a document or events. Such a page read by
/// its letters would lose some of its escapes, so it is left as it is; with
/// another list of addresses by now the text is to be read again.
pub(super) fn masked_pages(mut result: Result<Value>, before: &AccountMask, after: Result<AccountMask>, of: &str) -> Result<Value> {
    let mut pages = Vec::new();
    if let (Ok(reply), Ok(after)) = (&mut result, &after) {
        anyhow::ensure!(after == before, "an account's address was recorded while this {of} was read: read the {of} again, from its start");
        pages = bodies(reply).into_iter().map(Value::take).collect();
    }
    let mut reply = masked(result, after)?;
    for (body, page) in bodies(&mut reply).into_iter().zip(pages) {
        *body = page;
    }
    Ok(reply)
}

/// [`masked`] for a review's answer. An open one's error is a start cut from
/// the text masked whole (`native_control::with_review`): read by its letters
/// it would lose an escape, so it is left as it is. With another list of
/// addresses by now that start may hold half of a new one, and is not shown.
/// The call itself is not refused: it may have started the review.
pub(super) fn masked_review(mut result: Result<Value>, before: &AccountMask, after: Result<AccountMask>) -> Result<Value> {
    const HELD: &str = "[not shown: an account's address was recorded meanwhile. Read the review again]";
    let mut error = None;
    if let (Ok(reply), Ok(after)) = (&mut result, &after) {
        error = open_error(reply).map(Value::take).map(|error| if after == before { error } else { HELD.into() });
    }
    let mut reply = masked(result, after)?;
    if let (Some(place), Some(error)) = (open_error(&mut reply), error) {
        *place = error;
    }
    Ok(reply)
}

/// The error of the review a reply reads, while that review is open.
fn open_error(reply: &mut Value) -> Option<&mut Value> {
    reply.pointer_mut("/result/read").filter(|read| read.get("ended_at").is_none())?.get_mut("error")
}

/// A reply's pages: a card's body or a document's, that of each record of a
/// history, the lines a search of a document found, and the text of an event.
fn bodies(reply: &mut Value) -> Vec<&mut Value> {
    let mut found = Vec::new();
    for (field, value) in reply.get_mut("result").and_then(Value::as_object_mut).into_iter().flatten() {
        match field.as_str() {
            "body" => found.push(value),
            "cards" => found.extend(value.as_array_mut().into_iter().flatten().filter_map(|card| card.get_mut("body"))),
            "events" | "markers" => found.extend(value.as_array_mut().into_iter().flatten().filter_map(|event| event.get_mut("detail"))),
            "records" => found.extend(value.as_array_mut().into_iter().flatten().filter_map(|record| record.get_mut("body"))),
            "matches" => found.extend(value.as_array_mut().into_iter().flatten().filter_map(|line| line.get_mut("text"))),
            _ => {}
        }
    }
    found
}

/// `text` for a controller, before it is cut into pages: a page that ends
/// inside an address shows a half that no mask knows.
pub(super) async fn without_addresses(storage: &Storage, text: String) -> Result<String> {
    Ok(AccountMask::read(storage).await?.string(&text).unwrap_or(text))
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
    if before[..start].bytes().next_back().is_some_and(in_a_name) {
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

fn in_a_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"._%+-".contains(&b)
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

    /// In a JSON text the strings are read as what they say, at any depth, and
    /// what is no address of ours keeps every letter, a line break's `n` too.
    #[test]
    fn a_json_text_is_masked_by_what_its_strings_say() {
        let mask = AccountMask(vec!["name@example.com".into(), "me@example.com".into()]);
        let inner = |line: &str| json!({"b": 1, "a": [format!("x\nme@example.com\t\"\\{line}")]}).to_string();
        let masked_inner = |line: &str| json!({"b": 1, "a": [format!("x\n{MASK}\t\"\\{line}")]}).to_string();
        for (line, shown) in [("me@example.com", MASK), ("name@example.com", MASK), ("ame@example.com", "ame@example.com")] {
            let row = json!({"z": format!("x\n{line}"), "me@example.com": "y", "nested": inner(&format!("\n{line}"))}).to_string();
            let expected = json!({"z": format!("x\n{shown}"), (MASK): "y", "nested": masked_inner(&format!("\n{shown}"))});
            assert_eq!(serde_json::from_str::<Value>(&mask.in_json(&row)).unwrap(), expected);
            let mut value = json!({"row": row, "half": "[\"me@example.com"});
            mask.value(&mut value);
            assert_eq!(serde_json::from_str::<Value>(value["row"].as_str().unwrap()).unwrap(), expected);
            assert_eq!(value["half"], format!("[\"{MASK}"));
        }
        // Order, spaces and escapes of the rest are kept.
        let text = r#"{ "z" : "\u00fc\/\n", "a":[1.50, "me@example.com"] }"#;
        assert_eq!(mask.in_json(text), text.replace("me@example.com", MASK));
    }

    /// Half of a surrogate pair in a string hides no address in it, in a card's
    /// row and in a string of a reply alike; without an address the string stays
    /// as it is written.
    #[test]
    fn a_string_that_is_no_text_is_masked_too() {
        let mask = AccountMask(vec!["me@example.com".into()]);
        for half in [r"\ud800", r"\udc00", r"\ud800\n", r"\ud800\ud800"] {
            let nested = |line: &str| format!(r#"{{"a":"x\n{line} {half}","b":"{half}"}}"#);
            assert!(serde_json::from_str::<Value>(&nested("")).is_err(), "{half}");
            let hidden = |text: &str| !text.contains("example") && text.contains(MASK) && text.ends_with(&format!(r#","b":"{half}"}}"#));
            let card = json!({"options": nested("me@example.com")}).to_string();
            let shown: Value = serde_json::from_str(&mask.in_json(&card)).unwrap();
            assert!(hidden(shown["options"].as_str().unwrap()), "{shown}");
            let mut reply = json!([nested("me@example.com"), nested("you@example.com")]);
            mask.value(&mut reply);
            assert!(hidden(reply[0].as_str().unwrap()), "{reply}");
            assert_eq!(reply[1], nested("you@example.com"));
        }
    }

    /// A page is shown as it was made, or not at all when an address came to
    /// the list since: masked again it could be no JSON any more.
    #[test]
    fn a_page_of_a_card_or_a_history_is_not_masked_a_second_time() {
        let list = |all: &[&str]| AccountMask(all.iter().map(|a| a.to_string()).collect());
        let page = r#"x\name@example.com"}"#;
        let reply = || Ok(json!({"result": {"body": page, "notes": ["name@example.com"]}}));
        let before = list(&["name@example.com"]);
        let shown = masked_pages(reply(), &before, Ok(list(&["name@example.com"])), "card").unwrap();
        assert_eq!(shown, json!({"result": {"body": page, "notes": [MASK]}}));
        let history = |author: &str| json!({"result": {"records": [{"author": author, "body": page}, {"author": "a", "body": "b"}], "note": "n"}});
        assert_eq!(masked_pages(Ok(history("name@example.com")), &before, Ok(list(&["name@example.com"])), "history").unwrap(), history(MASK));
        let events = |ref_id: &str| json!({"result": {"events": [{"ref_id": ref_id, "detail": page}, {"detail": null}], "markers": [{"detail": page}]}});
        assert_eq!(masked_pages(Ok(events("name@example.com")), &before, Ok(list(&["name@example.com"])), "page of events").unwrap(), events(MASK));
        let refused = masked_pages(reply(), &before, Ok(list(&["other@example.com", "name@example.com"])), "card").unwrap_err().to_string();
        assert!(refused.contains("read the card again") && !refused.contains('@'), "{refused}");
        assert!(masked_pages(reply(), &before, Err(anyhow::anyhow!("disk I/O error")), "card").is_err());
        let error = masked_pages(Err(anyhow::anyhow!("no name@example.com")), &before, Ok(list(&["name@example.com"])), "card").unwrap_err();
        assert_eq!(error.to_string(), format!("no {MASK}"));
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
