//! What goes into the index, made the same way for the indexer and for the
//! reader: [`document`] and [`card`] mask a source's text and cut it. The index
//! keeps a part's NUMBER, so the reader makes the parts again and takes that
//! one; a stored offset could point into other text.
//!
//! Raise [`DERIVATION`] whenever the masking or the cutting changes: parts and
//! words indexed by the old rules are then made again. A test holds a digest of
//! one fixed sample and fails when the sample's form changes without it.

use super::{Mask, Who};
use std::ops::Range;

/// The version of masking and cutting together.
pub const DERIVATION: i64 = 1;

/// A part is cut before it passes this many bytes.
const PART_MAX: usize = 6_000;
/// A heading starts a new part once the part it would close holds this many.
const PART_MIN: usize = 1_200;

/// One part of a document: the heading it stands under, and its place in the
/// masked body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub heading: Option<String>,
    pub range: Range<usize>,
}

/// A document's masked body and its parts, in order. An empty body has none.
pub fn document(body: &str, mask: Mask) -> (String, Vec<Part>) {
    let text = mask(body).into_owned();
    let parts = split(&text);
    (text, parts)
}

/// The words part `n` is found by, and where the part begins in them: the first
/// part carries the document's name.
pub fn searched(slug: &str, text: &str, parts: &[Part], n: usize, mask: Mask) -> (usize, String) {
    let body = parts.get(n).and_then(|p| text.get(p.range.clone())).unwrap_or_default();
    if n == 0 { named(slug, body, mask) } else { (0, body.to_string()) }
}

/// A text with the document's name before it, as its first part is searched,
/// and where the text begins in that.
pub fn named(slug: &str, text: &str, mask: Mask) -> (usize, String) {
    let name = format!("{}\n\n", mask(slug));
    (name.len(), name + text)
}

fn heading_of(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = line.get(hashes..)?;
    (rest.starts_with([' ', '\t'])).then(|| rest.trim().trim_end_matches('#').trim_end()).filter(|h| !h.is_empty())
}

/// The most characters that are kept of a heading.
const HEADING_MAX: usize = 200;

/// A heading as each part under it keeps it. It can be one endless line: only
/// its beginning is kept, and the text itself holds all of it. The Library's
/// own index keeps its headings by the same bound. Only for text that is masked
/// already: what is left of a private value that was cut is not known as one.
pub fn bounded_heading(title: &str) -> String {
    match title.char_indices().nth(HEADING_MAX) {
        Some((end, _)) => format!("{}…", &title[..end]),
        None => title.to_string(),
    }
}

fn split(text: &str) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut start = 0;
    let mut heading: Option<String> = None;
    // The last blank line after `start`, where a long part is cut best.
    let mut blank: Option<usize> = None;
    let mut fence: Option<&str> = None;
    // The heading that stands at the last blank line's place or before it.
    let mut under: Option<String> = None;
    let mut at = 0;
    let mut close = |from: usize, to: usize, heading: &Option<String>| {
        if text.get(from..to).is_some_and(|t| !t.trim().is_empty()) {
            parts.push(Part { heading: heading.clone(), range: from..to });
        }
    };
    for line in text.split_inclusive('\n') {
        let bare = line.trim();
        let marker = ["```", "~~~"].into_iter().find(|m| bare.starts_with(m));
        let title = if fence.is_none() && marker.is_none() { heading_of(line.trim_end()) } else { None };
        if let Some(title) = title.map(bounded_heading) {
            if at - start >= PART_MIN || heading.is_none() {
                close(start, at, &heading);
                (start, blank) = (at, None);
                heading = Some(title.clone());
            }
            under = Some(title);
        }
        // Too long: cut after the last blank line, else before this line, else
        // inside it, where a character ends.
        while at + line.len() - start > PART_MAX {
            let cut = match blank.take().filter(|b| *b > start) {
                Some(blank) => blank,
                None if at > start => at,
                None => {
                    let mut cut = start + PART_MAX;
                    while !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    cut
                }
            };
            close(start, cut, &heading);
            start = cut;
            heading = under.clone();
        }
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(open), Some(m)) if open == m => fence = None,
            _ => {}
        }
        at += line.len();
        if bare.is_empty() && fence.is_none() {
            blank = Some(at);
        }
    }
    close(start, text.len(), &heading);
    parts
}

/// The fields of a card that are searched and shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct CardRow {
    pub id: i64,
    pub session_id: String,
    pub status: String,
    pub prompt: String,
    pub options_json: Option<String>,
    pub command_text: Option<String>,
    pub picked_option: Option<String>,
    pub urgent_reason: Option<String>,
    pub run_refusal: Option<String>,
    pub decision_actor_json: Option<String>,
    /// When it was answered, or asked while it was not, in ms.
    pub at: i64,
}

/// Which field of a card a section shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Question,
    Option,
    Command,
    Pick,
    Urgent,
    Refusal,
}

impl CardRow {
    pub fn columns() -> String {
        format!(
            "id, session_id, status, prompt, options_json, command_text, picked_option, urgent_reason, run_refusal, decision_actor_json, {} AS at",
            super::build::millis("COALESCE(answered_at, asked_at)")
        )
    }

    /// How much text a card's row holds.
    pub const BYTES: &'static str = "octet_length(prompt) + COALESCE(octet_length(options_json), 0) + COALESCE(octet_length(command_text), 0) \
         + COALESCE(octet_length(picked_option), 0) + COALESCE(octet_length(urgent_reason), 0) + COALESCE(octet_length(run_refusal), 0) \
         + COALESCE(octet_length(decision_actor_json), 0)";

    /// The state the index was made from: any field that is shown or that says
    /// who decided changes it.
    pub fn state(&self) -> i64 {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        let fields = [
            Some(self.session_id.as_str()),
            Some(self.status.as_str()),
            Some(self.prompt.as_str()),
            self.options_json.as_deref(),
            self.command_text.as_deref(),
            self.picked_option.as_deref(),
            self.urgent_reason.as_deref(),
            self.run_refusal.as_deref(),
            self.decision_actor_json.as_deref(),
        ];
        for field in fields {
            // Length first, so that text cannot move from one field to the next.
            hash.update(field.map_or(-1, |f| f.len() as i64).to_le_bytes());
            hash.update(field.unwrap_or_default());
        }
        hash.update(self.at.to_le_bytes());
        let digest = hash.finalize();
        i64::from_le_bytes(digest[..8].try_into().expect("eight bytes"))
    }

    /// The user answered it: no controller's record stands on it
    /// (`storage::tray_decider`; a test compares the two).
    pub fn decided_by_the_user(&self) -> bool {
        self.status == "answered" && self.decision_actor_json.is_none()
    }

    /// Who decided it, or the participant who asks while nobody has.
    pub fn who(&self) -> Who {
        match self.status.as_str() {
            "answered" if self.decided_by_the_user() => Who::User,
            "answered" => Who::Driver,
            _ => Who::Agent,
        }
    }

    /// Its text by field, masked. A pick stands as written only where the user
    /// typed it: he decided the card, and it is none of the options.
    pub fn sections(&self, mask: Mask) -> Vec<(Field, String)> {
        // None when they cannot be read: then nobody can say that the pick is
        // not one of them.
        let options: Option<Vec<String>> = self.options_json.as_deref().map_or(Some(Vec::new()), |o| serde_json::from_str(o).ok());
        let mut out = vec![(Field::Question, mask(&self.prompt).into_owned())];
        out.extend(options.iter().flatten().map(|o| (Field::Option, mask(o).into_owned())));
        out.extend(self.command_text.as_deref().map(|c| (Field::Command, mask(c).into_owned())));
        out.extend(self.picked_option.as_ref().map(|p| {
            let typed = self.decided_by_the_user() && options.as_ref().is_some_and(|o| !o.contains(p));
            (Field::Pick, if typed { p.clone() } else { mask(p).into_owned() })
        }));
        out.extend(self.urgent_reason.as_deref().map(|r| (Field::Urgent, mask(r).into_owned())));
        out.extend(self.run_refusal.as_deref().map(|r| (Field::Refusal, mask(r).into_owned())));
        out.retain(|(_, text)| !text.trim().is_empty());
        out
    }
}

/// A card's sections as one text, and where each stands in it.
pub fn card(row: &CardRow, mask: Mask) -> (String, Vec<(Field, Range<usize>)>) {
    let mut text = String::new();
    let mut places = Vec::new();
    for (field, section) in row.sections(mask) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let from = text.len();
        text.push_str(&section);
        places.push((field, from..text.len()));
    }
    (text, places)
}

/// A file of the Library, put together from the sections the Library's own index
/// keeps of it (`cl_atoms`: the headings above a section, joined by ` > `, and
/// its text). The words and their order are the file's; the empty lines, and a
/// heading with nothing under it, are not. It is masked and cut as a document
/// is, whole, so that a value that spans two sections is seen. Another form
/// makes other parts: raise [`DERIVATION`] with it.
pub fn library(sections: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut above: Vec<&str> = Vec::new();
    for (path, body) in sections {
        let here: Vec<&str> = if path == "(intro)" { Vec::new() } else { path.split(" > ").collect() };
        if here != above {
            // What it shares with the section before is written; its own
            // heading always is.
            let shared = here.iter().zip(&above).take_while(|(a, b)| a == b).count().min(here.len().saturating_sub(1));
            for (level, heading) in here.iter().enumerate().skip(shared) {
                out += &format!("{} {heading}\n\n", "#".repeat((level + 1).min(6)));
            }
            above = here;
        }
        out += body;
        out += "\n\n";
    }
    out
}

/// Is `slug` an archived version of a document (`name@<n>`)? The same rule as
/// `signaling::bridge`'s; a test compares the two.
pub fn is_archive(slug: &str) -> bool {
    slug.rsplit_once('@').is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn plain(text: &str) -> Cow<'_, str> {
        Cow::Borrowed(text)
    }

    /// Parts follow each other, hold all of the text but white space, and none
    /// is longer than it may be.
    fn cut(text: &str) -> Vec<(Option<String>, &str)> {
        let (masked, parts) = document(text, plain);
        assert_eq!(masked, text);
        let mut at = 0;
        for part in &parts {
            assert!(text[at..part.range.start].trim().is_empty());
            assert!(part.range.len() <= PART_MAX && !part.range.is_empty());
            at = part.range.end;
        }
        assert!(text[at..].trim().is_empty());
        parts.into_iter().map(|p| (p.heading, &text[p.range])).collect()
    }

    #[test]
    fn a_document_is_cut_at_headings_then_paragraphs_then_lines() {
        assert!(cut("").is_empty() && cut(" \n\n").is_empty());
        assert_eq!(cut("just a line"), [(None, "just a line")]);
        // Short sections stay together; a long one ends its part.
        let long = "word ".repeat(300);
        let text = format!("intro\n\n# One\n\nshort\n\n## Two ##\n\n{long}\n\n# Three\n\nend");
        let parts = cut(&text);
        assert_eq!(parts.iter().map(|p| p.0.as_deref()).collect::<Vec<_>>(), [None, Some("One"), Some("Three")]);
        assert!(parts[1].1.contains("## Two") && parts[2].1.starts_with("# Three"));
        // Paragraphs, without a cut inside one.
        let paragraphs = format!("{}\n\n", "p".repeat(2_500)).repeat(5);
        let parts = cut(&paragraphs);
        assert_eq!(parts.iter().map(|p| p.1.trim().len()).collect::<Vec<_>>(), [5_002, 5_002, 2_500]);
        // Lines without a blank one between them, and one endless line of
        // characters that are longer than a byte.
        assert!(cut(&"a line\n".repeat(3_000)).iter().all(|p| p.1.ends_with('\n')));
        assert!(cut(&"é🔔".repeat(5_000)).len() > 4);
    }

    #[test]
    fn a_file_of_the_library_is_put_together_from_its_sections() {
        let section = |path: &str, body: &str| (path.to_string(), body.to_string());
        let made = library(&[
            section("(intro)", "before"),
            section("A", "one"),
            // A long section is kept in pieces.
            section("A > B > C", "two"),
            section("A > B > C", "three"),
            section("A > D", "four"),
            section("E", "five"),
        ]);
        assert_eq!(made, "before\n\n# A\n\none\n\n## B\n\n### C\n\ntwo\n\nthree\n\n## D\n\nfour\n\n# E\n\nfive\n\n");
        // A shorter path after a longer one is a heading of its own.
        assert_eq!(library(&[section("A > B", "x"), section("A", "y")]), "# A\n\n## B\n\nx\n\n# A\n\ny\n\n");
        assert_eq!(library(&[]), "");
    }

    /// A heading can be one endless line. Each part under it names its
    /// beginning, and the parts together still hold all of the text.
    #[test]
    fn a_part_keeps_the_beginning_of_an_endless_heading() {
        let title = "é🔔".repeat(50_000);
        let text = format!("# {title}\n\nend\n");
        let parts = cut(&text);
        assert_eq!(parts.iter().map(|p| p.1).collect::<String>().trim_end(), text.trim_end());
        assert!(parts.len() > 40, "{}", parts.len());
        let kept: usize = parts.iter().filter_map(|p| p.0.as_ref()).map(String::len).sum();
        assert!(kept < 100_000, "the headings of {} parts hold {kept} bytes", parts.len());
        let shown = format!("{}…", "é🔔".repeat(100));
        assert!(parts[1..].iter().all(|p| p.0.as_deref() == Some(shown.as_str())));
        // One that is just short enough stands as it is.
        let whole = "é".repeat(200);
        assert_eq!(cut(&format!("# {whole}\n\nend"))[0].0.as_deref(), Some(whole.as_str()));
    }

    #[test]
    fn a_heading_in_a_code_block_is_none() {
        let long = "x\n".repeat(700);
        let text = format!("# One\n\n```\n{long}# a comment\n{long}```\n\n#no heading\n# Two\n\nend");
        assert_eq!(cut(&text).iter().map(|p| p.0.as_deref()).collect::<Vec<_>>(), [Some("One"), Some("Two")]);
    }

    #[test]
    fn a_cards_state_changes_with_each_field() {
        let some = |s: &str| Some(s.to_string());
        let base = CardRow { prompt: "ab".into(), options_json: some("c"), ..Default::default() };
        let others = [
            CardRow { prompt: "abc".into(), options_json: some(""), ..Default::default() },
            CardRow { status: "answered".into(), ..base.clone() },
            CardRow { command_text: some(""), ..base.clone() },
            CardRow { picked_option: some("x"), ..base.clone() },
            CardRow { urgent_reason: some("x"), ..base.clone() },
            CardRow { run_refusal: some("x"), ..base.clone() },
            CardRow { decision_actor_json: some("x"), ..base.clone() },
            CardRow { at: 1, ..base.clone() },
        ];
        let mut states: Vec<i64> = others.iter().chain([&base]).map(CardRow::state).collect();
        states.sort();
        states.dedup();
        assert_eq!(states.len(), 9);
    }

    /// What he typed into a card stands as typed; what an option says, or may
    /// say, does not.
    #[test]
    fn a_pick_stands_as_typed_only_when_it_is_no_option() {
        fn masked(_: &str) -> std::borrow::Cow<'_, str> {
            "masked".into()
        }
        let pick = |options: Option<&str>| {
            let card = CardRow {
                status: "answered".into(),
                options_json: options.map(Into::into),
                picked_option: Some("yes".into()),
                ..Default::default()
            };
            card.sections(masked).into_iter().find(|(f, _)| *f == Field::Pick).unwrap().1
        };
        assert_eq!(pick(None), "yes");
        assert_eq!(pick(Some(r#"["no"]"#)), "yes");
        assert_eq!(pick(Some(r#"["no", "yes"]"#)), "masked");
        assert_eq!(pick(Some(r#"[{"label": "yes"}]"#)), "masked");
    }

    /// **The masking or the cutting changed: raise [`DERIVATION`]**, then put
    /// the new digest here. The index holds words and part numbers made by the
    /// old rules until it is made again.
    ///
    /// The second digest is over the source of the masking rules, because a new
    /// rule can be one the sample holds no value for. When a change there does
    /// not touch what is masked, put its digest here and leave the version.
    #[test]
    fn new_rules_of_masking_or_cutting_raise_the_version() {
        use sha2::{Digest, Sha256};
        let made = format!("gh{}_{}", "p", "A1b2C3d4E5f6".repeat(3));
        let line = |n: usize| format!("line {n} with API_TOKEN=value{n}value and https://user:pass{n}@host.example/x\n");
        let mut text = format!("intro {made}\n\n");
        for n in 0..12 {
            text += &format!("# Heading {n}\n\n{}\n```\n# not one\nexport DB_PASSWORD='q{n}w{n}e{n}r{n}'\n```\n\n", (0..n * 9).map(line).collect::<String>());
            text += &format!("Authorization: Bearer {made}{n}\n{{\"client_secret\": \"s{n}cr3t{n}\"}}\n\n");
        }
        text += &"no blank line here\n".repeat(700);
        text += &"é".repeat(9_000);
        let (masked, parts) = document(&text, crate::policy::secret_scan::redact);
        assert!(!masked.contains(&made) && parts.len() > 8);
        let mut hash = Sha256::new();
        for part in &parts {
            hash.update(format!("{:?} {:?}\n{}\n", part.heading, part.range, &masked[part.range.clone()]));
        }
        let mut rules = Sha256::new();
        for source in [include_str!("../../policy/secret_scan.rs"), include_str!("../../policy/assigned_secrets.rs")] {
            let source = source.replace('\r', "");
            rules.update(source.split("\n#[cfg(test)]\nmod tests").next().unwrap());
        }
        assert_eq!(format!("{:x}", rules.finalize()), "8ceb9824862f806c707e694816dbacfe1b7f58d3108b5ce52a7ae2d19c96a4cd");
        assert_eq!((DERIVATION, format!("{:x}", hash.finalize()).as_str()), (1, "239c2a22a31aadb073cd1e6f74e5d7d579231441ae21b9f2d86cb66209de5248"));
    }
}
