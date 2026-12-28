//! Per-session scratch documents (the `session_doc_*` MCP tools). Thin
//! async wrappers over the storage layer; empty/None results when storage
//! isn't wired (test bridges built via `new()`).

use super::*;
use crate::storage::{not_its_to_retire, MarkRetired, MAX_UNTAGGED_DOC_ARCHIVES};
use anyhow::Context;

/// Resolve the storage slug for a doc write. Phase-tagged docs are keyed by
/// their phase, so there is exactly ONE rewritable doc per IPAV phase: an
/// agent that varies the slug across a phase (`plan-v1`, `plan-v2`) still
/// overwrites the single `plan` doc rather than accumulating versions.
/// Untagged scratch docs keep their caller-chosen slug (many allowed per
/// session).
/// Is `slug` a name a CUSTOM document may carry? The names the pane gives
/// other kinds of document are reserved: the four phase names, the `@<n>`
/// archive slots, the `<phase>-eyes` reviewer co-docs. Length bounded so a tab
/// label stays a label.
fn custom_slug_check(slug: &str) -> Result<()> {
    let s = slug.trim();
    if s.is_empty() || s != slug {
        anyhow::bail!("a document name cannot be empty or padded with spaces");
    }
    if s.chars().count() > 64 {
        anyhow::bail!("a document name is at most 64 characters");
    }
    let is_phase_name =
        |n: &str| matches!(n.to_ascii_lowercase().as_str(), "investigate" | "plan" | "apply" | "verify");
    if is_phase_name(s) {
        anyhow::bail!("`{s}` is a phase name — the I/P/A/V documents are the participants'");
    }
    if let Some((_, n)) = s.rsplit_once('@') {
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            anyhow::bail!("`{s}` looks like an archived version (`name@<n>`); pick another name");
        }
    }
    if let Some(base) = s.strip_suffix("-eyes") {
        if is_phase_name(base) {
            anyhow::bail!("`{s}` is a reviewer co-document name; pick another name");
        }
    }
    Ok(())
}

fn effective_slug<'a>(slug: &'a str, phase: Option<&'a str>) -> &'a str {
    phase.unwrap_or(slug)
}

/// Each phase keeps its newest fifty numbered versions.
const MAX_DOC_ARCHIVES: u32 = 50;

/// Is `slug` an archived version (`name@<n>`)?
pub(crate) fn is_archive_slug(slug: &str) -> bool {
    slug.rsplit_once('@')
        .is_some_and(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// The part of a document that a reader asks for: a section by its heading or a
/// line range, and in it the lines that match `grep`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DocPart<'a> {
    pub heading: Option<&'a str>,
    pub lines: Option<&'a str>,
    pub grep: Option<&'a str>,
}

impl DocPart<'_> {
    fn slug_echo(self, slug: &str) -> String {
        if self.grep.is_some() { super::control_halt::cut_to(slug, 120) } else { slug.into() }
    }

    pub(crate) fn add_slug(self, out: &mut serde_json::Value, slug: &str) {
        let echo = self.slug_echo(slug);
        if echo != slug {
            out["slug_cut"] = true.into();
        }
        out["slug"] = echo.into();
    }
}

/// How much of a document one reply takes, and whether that is counted as the
/// text's own bytes or as they are written in the JSON of the reply.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DocRoom {
    pub bytes: usize,
    pub encoded: bool,
}

impl DocRoom {
    /// A participant's read of its own session's documents.
    pub(crate) const OWN: Self = Self { bytes: DOC_REPLY_BUDGET_BYTES, encoded: false };
    /// A controller's: its whole reply is bounded at 48,000 bytes.
    pub(crate) const CONTROLLER: Self = Self { bytes: 40_000, encoded: true };

    fn text(self, text: &str) -> usize {
        if self.encoded { serde_json::json!(text).to_string().len() } else { text.len() }
    }
}

/// `part` of `body`, as `session_doc_read` and `app_control document` show it.
/// An error is the reader's to put right, and says how.
pub(crate) fn doc_part(slug: &str, body: &str, part: DocPart<'_>, room: DocRoom) -> anyhow::Result<serde_json::Value> {
    anyhow::ensure!(
        part.heading.is_none() || part.lines.is_none(),
        "pass `heading` or `lines`, not both — a heading already names a line range"
    );
    // Leave space for the wrapper (slug, timestamps and controller identity).
    let room = if part.grep.is_some() {
        let wrapper = 512 + serde_json::json!(part.slug_echo(slug)).to_string().len();
        DocRoom { bytes: 8192usize.saturating_sub(wrapper), encoded: true }
    } else { room };
    let Some(needle) = part.heading else {
        return doc_excerpt_within(body, part.grep, part.lines, room);
    };
    let Some((heading, from, to)) = doc_section(body, needle) else {
        anyhow::bail!("no heading in `{slug}` contains {needle:?}. Its headings: {}", heading_list(body));
    };
    let heading = if part.grep.is_some() { super::control_halt::cut_to(&heading.text, LISTED_HEADING_BYTES) } else { heading.text };
    let room = DocRoom { bytes: room.bytes.saturating_sub(if room.encoded { room.text(&heading) } else { 0 }), ..room };
    let mut excerpt = doc_excerpt_within(body, part.grep, Some(&format!("{from}-{to}")), room)?;
    excerpt["heading"] = serde_json::json!(heading);
    Ok(excerpt)
}

/// The headings that a refused `heading` is answered with: each to this size,
/// the list to that one.
const LISTED_HEADING_BYTES: usize = 120;
const HEADING_LIST_BYTES: usize = 2_000;

fn heading_list(body: &str) -> String {
    let headings = doc_headings(body);
    let mut list = String::new();
    let mut left_out = headings.len();
    for heading in &headings {
        let text = super::control_halt::cut_to(&heading.text, LISTED_HEADING_BYTES);
        let between = if list.is_empty() { "" } else { " | " };
        if list.len() + between.len() + text.len() > HEADING_LIST_BYTES {
            break;
        }
        list = list + between + &text;
        left_out -= 1;
    }
    match (list.is_empty(), left_out) {
        (true, _) => "(none)".to_string(),
        (_, 0) => list,
        (_, n) => format!("{list} | … and {n} more"),
    }
}

/// A matching line up to this size is shown whole by `grep`.
const GREP_LINE_BYTES: usize = 600;
/// Around each match of a longer one: this much before it and after it, and at
/// most this much of the match itself.
const GREP_AROUND_BYTES: usize = 200;
const GREP_PARTS: usize = 10;

/// `line` as `grep` shows it, where `needle` is in lower case; `None` when it
/// does not match. Of a long line: the parts around its matches.
fn grep_line(number: usize, line: &str, needle: &str, room: usize) -> Option<serde_json::Value> {
    let low = line.to_lowercase();
    if !low.contains(needle) {
        return None;
    }
    if line.len() <= GREP_LINE_BYTES {
        return Some(serde_json::json!({ "line": number, "text": line }));
    }
    // A letter may take more or fewer bytes in lower case: where each byte of
    // `low` comes from in `line`.
    let mut origin = Vec::with_capacity(low.len() + 1);
    for (at, c) in line.char_indices() {
        for l in c.to_lowercase() {
            origin.extend(std::iter::repeat_n((at, at + c.len_utf8()), l.len_utf8()));
        }
    }
    let place = |from: usize, to: usize| -> (usize, usize) {
        let start = origin.get(from).map_or(line.len(), |o| o.0);
        let end = if to > from { origin.get(to - 1).map_or(line.len(), |o| o.1) } else { start };
        let end = end.min(crate::text::floor_char_boundary(line, start + GREP_AROUND_BYTES).max(start));
        (
            crate::text::floor_char_boundary(line, start.saturating_sub(GREP_AROUND_BYTES)),
            crate::text::floor_char_boundary(line, end + GREP_AROUND_BYTES),
        )
    };
    let found: Vec<usize> = if needle.is_empty() { vec![0] } else { low.match_indices(needle).map(|(at, _)| at).collect() };
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut shown = 0;
    for &at in &found {
        let (start, end) = place(at, at + needle.len());
        let size: usize = parts.iter().map(|(a, b)| b - a).sum();
        let full = parts.len() == GREP_PARTS;
        match parts.last_mut() {
            Some(last) if start <= last.1 => {
                if size + end.saturating_sub(last.1) > GREP_PARTS * 3 * GREP_AROUND_BYTES {
                    break;
                }
                last.1 = last.1.max(end);
            }
            _ if full => break,
            _ => parts.push((start, end)),
        }
        shown += 1;
    }
    let mut text = parts.iter().map(|&(a, b)| &line[a..b]).collect::<Vec<_>>().join(" … ");
    // Escaped text can cost six bytes per character. If this line alone
    // overflows, show the first window. Count in the source, not in joined
    // excerpts (their separators could themselves contain the needle).
    if room != usize::MAX && serde_json::json!(text).to_string().len() + 128 > room {
        let (start, end) = place(found[0], found[0] + needle.len());
        text = line[start..end].to_owned();
        shown = if needle.is_empty() { 1 } else {
            found.partition_point(|&at| origin.get(at + needle.len() - 1).is_some_and(|o| o.1 <= end)).max(1)
        };
    }
    let mut entry = serde_json::json!({ "line": number, "text": text, "cut": true, "line_bytes": line.len() });
    if shown < found.len() {
        entry["more_in_line"] = serde_json::json!(found.len() - shown);
    }
    Some(entry)
}

/// `session_doc_read`'s selective views (feedback #37: every mechanical check
/// of a doc used to round-trip its whole body through the transcript):
/// `lines` = "a-b" / "a-" / "a" (1-based, inclusive; "a-" runs to the end)
/// narrows the body; `grep` then returns only the matching lines,
/// case-insensitively, with their numbers.
///
/// The open-ended form is what a cut handoff doc's footer tells a compacted
/// participant to call (`agents::handoff::render`: `lines: "N-"`). It used to
/// be refused, so the first step after a compaction returned an error (EYES'
/// advisory `d2ced691`).
#[cfg(test)]
fn doc_excerpt(
    body: &str,
    grep: Option<&str>,
    lines: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    doc_excerpt_within(body, grep, lines, DocRoom::OWN)
}

/// How many bytes of document BODY one session-doc reply carries at most
/// (feedback #75 / #77). A bare `session_doc_search` once returned 476,583
/// characters — every doc's whole body — which overflowed the tool result and
/// spilled to a one-line JSON file the agent then had to slice by hand; one
/// rewritable doc per phase means a long build's `plan` or `apply` grows
/// without bound. Past the budget a reply says what was left out and how to
/// read it, instead of spilling. About 12k tokens: room for an ordinary plan
/// whole, not for a day's appended slices.
pub(crate) const DOC_REPLY_BUDGET_BYTES: usize = 48_000;

/// Headings listed for a doc whose body is not returned.
const OUTLINE_MAX_HEADINGS: usize = 80;

/// One markdown heading of a doc: its 1-based line, level (1–6) and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocHeading {
    pub line: usize,
    pub level: usize,
    pub text: String,
}

/// The ATX headings of `body` (`#` … `######`, then a space), in order, with
/// fenced code skipped — a `# comment` inside a code block is not a section.
pub(crate) fn doc_headings(body: &str) -> Vec<DocHeading> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for (i, line) in body.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let hashes = line.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &line[hashes..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                out.push(DocHeading { line: i + 1, level: hashes, text: rest.trim().to_string() });
            }
        }
    }
    out
}

/// A doc's outline as JSON, for a reply that leaves the body out: up to
/// [`OUTLINE_MAX_HEADINGS`] headings, each `{line, level, text}`.
pub(crate) fn doc_outline(body: &str) -> Vec<serde_json::Value> {
    doc_headings(body)
        .into_iter()
        .take(OUTLINE_MAX_HEADINGS)
        .map(|h| serde_json::json!({ "line": h.line, "level": h.level, "text": h.text }))
        .collect()
}

/// Headings, and matching lines, a listed doc shows of itself.
const GLIMPSE_ROWS: usize = 12;
/// One such line is cut here.
const GLIMPSE_CHARS: usize = 120;

/// What a list without bodies says about what it left out.
pub(crate) const DOC_LIST_NOTE: &str = "bodies left out: session_doc_read(slug, heading | lines | grep) reads \
     one doc or a part of it; a search with `phase`, or with bodies: true, carries them";

/// A listed doc's glimpse: its first headings as `line: ## text` and, for a
/// `query`, the lines that hold it, each with a count of the ones not shown.
/// It is no read of the doc.
pub(crate) fn add_doc_glimpse(row: &mut serde_json::Value, body: &str, query: Option<&str>) {
    let mut add = |name: &str, lines: Vec<(usize, String)>| {
        if lines.is_empty() {
            return;
        }
        let shown: Vec<String> = lines
            .iter()
            .take(GLIMPSE_ROWS)
            .map(|(n, text)| format!("{n}: {}", crate::core::session::truncate_chars(text.trim(), GLIMPSE_CHARS)))
            .collect();
        row[name] = serde_json::json!(shown);
        if lines.len() > GLIMPSE_ROWS {
            row[format!("more_{name}")] = serde_json::json!(lines.len() - GLIMPSE_ROWS);
        }
    };
    add("headings", doc_headings(body).into_iter().map(|h| (h.line, format!("{} {}", "#".repeat(h.level), h.text))).collect());
    if let Some(q) = query.map(str::to_lowercase).filter(|q| !q.trim().is_empty()) {
        add(
            "matches",
            body.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&q)).map(|(i, l)| (i + 1, l.to_string())).collect(),
        );
    }
}

/// The section under the first heading whose text contains `needle`
/// (case-insensitive): its heading, and the 1-based inclusive line range from
/// that heading to the line before the next heading of the same or a higher
/// level — so a `##` section takes its `###` children with it.
pub(crate) fn doc_section(body: &str, needle: &str) -> Option<(DocHeading, usize, usize)> {
    let headings = doc_headings(body);
    let needle = needle.trim().to_lowercase();
    let at = headings.iter().position(|h| h.text.to_lowercase().contains(&needle))?;
    let start = headings[at].clone();
    let end = headings[at + 1..]
        .iter()
        .find(|h| h.level <= start.level)
        .map(|h| h.line - 1)
        .unwrap_or_else(|| body.lines().count().max(start.line));
    Some((start.clone(), start.line, end))
}

/// `grep` and `lines` of [`doc_part`], within `room`. A text counted by its own
/// bytes gives its first line however long it is; one counted as encoded is
/// refused then, with the place to read it from.
fn doc_excerpt_within(
    body: &str,
    grep: Option<&str>,
    lines: Option<&str>,
    room: DocRoom,
) -> anyhow::Result<serde_json::Value> {
    let all: Vec<&str> = body.lines().collect();
    let total = all.len();
    let (from, to) = match lines {
        None => (1, total.max(1)),
        Some(spec) => {
            let spec = spec.trim();
            let parse = |n: &str| {
                n.trim().parse::<usize>().map_err(|_| {
                    anyhow::anyhow!("`lines` must be \"a-b\", \"a-\" or \"a\" (1-based), got {spec:?}")
                })
            };
            let (a, b) = match spec.split_once('-') {
                // "a-": from line a to the end of the doc.
                Some((a, b)) if b.trim().is_empty() => (parse(a)?, usize::MAX),
                Some((a, b)) => (parse(a)?, parse(b)?),
                None => {
                    let a = parse(spec)?;
                    (a, a)
                }
            };
            if a == 0 || b < a {
                anyhow::bail!("`lines` must be \"a-b\" with 1 <= a <= b, got {spec:?}");
            }
            (a, b.min(total.max(1)))
        }
    };
    let window = || all.iter().enumerate().skip(from - 1).take(to.saturating_sub(from - 1));
    let budget = room.bytes;
    let too_long = |i: usize, l: &str| {
        anyhow::anyhow!(
            "line {} is {} bytes long, too long for one reply. Read it in pages, from offset_bytes {}",
            i + 1,
            l.len(),
            l.as_ptr() as usize - body.as_ptr() as usize
        )
    };
    match grep {
        Some(pattern) => {
            let needle = pattern.to_lowercase();
            // Count the JSON keys, both bounds, omission count and continuation.
            let mut remaining = budget.saturating_sub(256);
            let mut matches = Vec::new();
            let mut left_out = 0usize;
            let mut oldest = to;
            for (i, l) in window().rev() {
                // Stop at the first miss on space. Including a smaller, older
                // match would leave a hole when paging back with next_lines.
                if left_out != 0 {
                    left_out += usize::from(l.to_lowercase().contains(&needle));
                    continue;
                }
                let room = if matches.is_empty() { remaining } else { usize::MAX };
                let Some(entry) = grep_line(i + 1, l, &needle, room) else { continue };
                let size = entry.to_string().len() + 1;
                anyhow::ensure!(!matches.is_empty() || size <= remaining, "too little room for a grep result");
                if size > remaining {
                    left_out += 1;
                    continue;
                }
                remaining -= size;
                oldest = i + 1;
                matches.push(entry);
            }
            matches.reverse();
            let mut out = serde_json::json!({ "total_lines": total, "matches": matches });
            if left_out > 0 {
                let earlier = format!("{from}-{}", oldest - 1);
                out["left_out"] = left_out.into();
                out["next_lines"] = serde_json::json!(earlier);
                out["note"] = serde_json::json!(format!("{left_out} earlier matching line(s) left out. Continue with lines \"{earlier}\"."));
            }
            Ok(out)
        }
        None => {
            // Whole lines up to the budget. The first line of the window is
            // always returned, however long, so the reply is never empty.
            let mut text = String::new();
            let mut last = from.saturating_sub(1);
            let mut spent = 0usize;
            for (i, l) in window() {
                // Its quotes are the line break before it.
                let size = room.text(l) + if room.encoded { 0 } else { usize::from(last >= from) };
                if spent + size > budget {
                    if last >= from {
                        break;
                    }
                    if room.encoded {
                        return Err(too_long(i, l));
                    }
                }
                spent += size;
                if last >= from {
                    text.push('\n');
                }
                text.push_str(l);
                last = i + 1;
            }
            let shown_to = if last >= from { last } else { to };
            let mut out = serde_json::json!({
                "total_lines": total,
                "lines": format!("{from}-{shown_to}"),
                "body": text,
            });
            if last >= from && last < to {
                out["note"] = serde_json::json!(format!(
                    "cut at the reply budget ({budget} bytes): lines {from}-{last} of the \
                     {from}-{to} asked for. Continue with lines: \"{}-\"",
                    last + 1
                ));
            }
            Ok(out)
        }
    }
}

/// What a reviewer's co-doc write did (`session_doc_write_eyes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodocWrite {
    pub id: i64,
    /// The doc that was written: `<phase>-eyes`.
    pub slug: String,
    /// The writer had a standing phase vote and this write withdrew it.
    pub vote_withdrawn: bool,
    /// Where a replace kept the earlier body.
    pub previous: Option<String>,
}

/// What an in-place edit of a session doc did (`session_doc_edit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEdit {
    pub id: i64,
    pub slug: String,
    /// The doc's phase tag, unchanged by the edit.
    pub phase: Option<String>,
    pub occurrences: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
    /// Where the body as it was before the edit is kept (`<slug>@<n>`).
    pub archived_as: Option<String>,
    /// The edit took the document's FOR YOU mark off.
    pub retired: bool,
}

/// How the "review notes landed" row opens, for `who` and one co-doc. The
/// dedupe below looks for exactly this, so the two cannot drift.
fn codoc_notice_opening(who: &str, slug: &str) -> String {
    format!("[System: {who} wrote review notes to `{slug}`")
}

/// Has the "review notes landed" row for this co-doc already been posted in
/// the writer's CURRENT run — its unbroken stretch of rows at the end of the
/// channel? Host rows do not break a run; another participant's row or the
/// user's message does, and the next write after one posts a fresh row.
///
/// Read from the stored rows rather than kept in memory, so it needs no
/// turn-boundary signal and survives a relaunch. A failed read answers
/// `false`: an extra row is the cheaper mistake. Only the last 200 rows are
/// read, so a run longer than that since its notice posts a second one —
/// harmless, and cheaper than an unbounded scan on every co-doc write.
async fn codoc_noticed_this_run(
    storage: &crate::storage::Storage,
    session_id: &str,
    author_slug: &str,
    opening: &str,
) -> bool {
    use crate::storage::MessageKind;
    let Ok(tail) = storage.messages_tail(session_id, None, 200).await else {
        return false;
    };
    for row in tail.iter().rev() {
        let host_row = row.kind == MessageKind::SystemNotice.as_str()
            || row.kind == MessageKind::PhaseChange.as_str();
        if host_row {
            if row.content.starts_with(opening) {
                return true;
            }
            continue;
        }
        if row.author != author_slug {
            return false;
        }
    }
    false
}

/// The writer a user's save in the doc's tab is stamped with (0094).
pub const USER_WRITER: &str = "user";

enum ActionMark {
    Keep,
    Add,
    Retire,
}

/// What a participant has seen of a session doc (feedback #102): the version,
/// and how many leading lines of it were read in ranges — `usize::MAX` once it
/// has been seen whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSeen {
    pub version: String,
    pub covered_to: usize,
}

/// A session's whole views as stored: participant → slug → `doc_version`.
type KeptDocSeen = std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>;

/// The `app_settings` row that keeps a session's whole views.
fn doc_seen_key(session_id: &str) -> String {
    format!("doc_seen:{session_id}")
}

/// Is the Context Library missing this doc's current content: never promoted,
/// or changed after it was (`promoted_at` before `updated_at`, both RFC3339-Z
/// from `now_utc`, so a string compare is a time compare)?
pub fn doc_promotion_stale(doc: &crate::storage::SessionDocument) -> bool {
    match (&doc.promoted_to, &doc.promoted_at) {
        (Some(_), Some(at)) => *at < doc.updated_at,
        _ => true,
    }
}

/// The version of a doc the seen-map compares: its `updated_at` AND its
/// body's hash — two writes inside one millisecond share the timestamp, and
/// a changed body must never read as already seen.
pub fn doc_version(doc: &crate::storage::SessionDocument) -> String {
    format!("{}#{}", doc.updated_at, super::action_gate::sha256_hex(&doc.body))
}

impl SignalingBridge {
    /// How one participant of a session is NAMED (rc3 D10's display rule), or
    /// `None` when storage isn't wired, the roster has no such slug, or the read
    /// failed. Every one of those is a reason to write an unattributed heading
    /// rather than to guess a name or to fail the write.
    /// Is `slug` a participant of `session_id`? `false` on a missing storage or
    /// a failed read: the caller uses this to REFUSE a write, and a refusal
    /// must never come from a read that did not happen.
    pub(crate) async fn is_session_participant(&self, session_id: &str, slug: &str) -> bool {
        let Some(storage) = self.storage.lock().await.clone() else {
            return false;
        };
        matches!(storage.participant_by_slug(session_id, slug).await, Ok(Some(_)))
    }

    async fn participant_display_name(&self, session_id: &str, slug: &str) -> Option<String> {
        let storage = self.storage.lock().await.clone()?;
        match storage.participant_by_slug(session_id, slug).await {
            Ok(Some(p)) => Some(storage.display_name_of(&p).await),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(%session_id, %slug, ?e, "naming the doc's author failed");
                None
            }
        }
    }

    /// Agent-callable: upsert a per-session scratch document. Phase-tagged
    /// writes are keyed by phase (one rewritable doc per IPAV phase — see
    /// `effective_slug`); untagged writes are keyed by `slug`.
    ///
    /// `append` adds to the existing body instead of replacing it, under a
    /// timestamped separator. One rewritable doc per phase is right for linear
    /// work, but a phase that ships several slices had only two options: rewrite
    /// the whole doc each time (so it silently went stale when nobody did) or
    /// spawn a second doc (which the phase key forbids). Appending makes a
    /// multi-slice phase additive. Nothing is archived on an append — nothing is
    /// superseded. Filed from a live session as feedback #3, where an apply doc
    /// still cited figures three slices out of date and was the first artifact
    /// the reviewer pulled.
    #[cfg(test)]
    pub async fn session_doc_write(
        &self,
        session_id: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        append: bool,
    ) -> Result<i64> {
        // Test convenience: no writer identity, so no stamp and no replace
        // guard (feedback #102) — the production path is `session_doc_write_as`.
        self.session_doc_write_as(session_id, "", slug, body, phase, append).await.map(|(id, _)| id)
    }

    /// Names reach tabs and journal identifiers. Refuse an unsafe one
    /// instead of storing it under a different name.
    pub(crate) fn check_agent_doc_name(name: &str, writer: &str) -> Result<()> {
        // The role determines this name. Only its own writer can use the
        // longer name, and the mask still applies to the entire name.
        anyhow::ensure!(name.chars().nth(64).is_none() || crate::agents::handoff::participant_of(name) == Some(writer),
            "a document name is at most 64 characters except for your own handoff");
        anyhow::ensure!(crate::policy::secret_scan::find_redactable(name).is_empty(),
            "the document name contains text that would be masked. Choose another name.");
        Ok(())
    }

    /// [`Self::session_doc_write`] as `writer` (a participant's slug): the row
    /// is stamped with the writer, the writer's view of the doc is marked
    /// current, and a REPLACE of a doc that someone else — a peer or the user
    /// — changed since this writer last saw it whole is refused (feedback
    /// #102: an executor's rewrite buried the twelve answers the user had typed
    /// into `decisions-needed`). An empty `writer` is the unguarded test path.
    /// Returns the row's id and, for a replace, the slug its earlier body is
    /// kept under (feedback #246).
    pub async fn session_doc_write_as(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        append: bool,
    ) -> Result<(i64, Option<String>)> {
        self.write_doc(session_id, writer, slug, body, phase, append, ActionMark::Keep).await.map(|(id, previous, _)| (id, previous))
    }

    /// The same, taking the FOR YOU mark off in the step that stores the body
    /// (`kind: "none"`). The third says whether the document had one.
    pub(crate) async fn session_doc_write_and_retire(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        append: bool,
    ) -> Result<(i64, Option<String>, bool)> {
        self.write_doc(session_id, writer, slug, body, phase, append, ActionMark::Retire).await
    }

    pub(crate) async fn session_doc_write_for_user(
        &self, session: &str, writer: &str, slug: &str, body: &str, append: bool,
    ) -> Result<(i64, Option<String>, bool)> {
        self.write_doc(session, writer, slug, body, None, append, ActionMark::Add).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_doc(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        body: &str,
        phase: Option<&str>,
        append: bool,
        mark: ActionMark,
    ) -> Result<(i64, Option<String>, bool)> {
        Self::check_agent_doc_name(slug, writer)?;
        if let Some(key) = phase {
            Self::check_agent_doc_name(key, writer)?;
        }
        anyhow::ensure!(!is_archive_slug(effective_slug(slug, phase)), "an archived version is read-only");
        let retire = matches!(mark, ActionMark::Retire);
        let require_custom = matches!(mark, ActionMark::Add);
        // **F10: what an AGENT writes is redacted, before anything else sees it**
        // — before an append composes `{prev}` + new (so a prefix the user
        // typed into a custom doc stays as written) and before the archive
        // step. The user's own save, `save_custom_from`, is not.
        let body = crate::policy::secret_scan::redact(body);
        let body: &str = &body;
        let Some(storage) = self.storage.lock().await.clone() else {
            return Err(anyhow::anyhow!("storage not configured"));
        };
        let (id, previous, retired, stored) = if append {
            let key = effective_slug(slug, phase);
            let seen = self.doc_seen_version(session_id, writer, key).await;
            self.reached("before document append");
            let (before, written, retired) = storage
                .append_session_document(session_id, key, body, phase, writer, retire.then_some(USER_WRITER), require_custom)
                .await?;
            // An append is no whole read. Only carry a view of the version
            // we actually appended to, never of a later concurrent write.
            if !writer.is_empty() && before.as_ref().is_none_or(|d| seen.as_ref() == Some(&doc_version(d))) {
                self.note_doc_seen_whole(session_id, writer, &written).await;
            }
            (written.id, None, retired, key.to_string())
        } else {
            // **A phase doc keeps its phase when the caller omits one** (round
            // 13, found live: an executor's `mode=append` without `phase` on
            // the `apply` doc nulled the tag through `phase = excluded.phase`,
            // and the doc vanished from the A tab and every
            // `session_doc_search(phase=…)` — the reviewer read "[]" over a
            // 7 KB changelog). An untagged write whose SLUG lands on an
            // existing phase-tagged row adopts that row's phase instead of
            // stripping it; genuinely untagged scratch (no such row) is
            // unchanged.
            //
            // **An ADOPTED phase keys on the row's OWN slug** (EYES' advisory
            // `9a1602f1`, s-d43b3630). The adoption used to feed
            // `effective_slug`, which keys on the PHASE — so an untagged write
            // to `plan-eyes` (a row tagged `plan`) landed in the `plan` doc:
            // the reviewer extending its own co-doc appended into the
            // executor's plan, and the reply still named `plan-eyes`. The row
            // the slug names is the row to write; only an EXPLICIT phase
            // re-keys. The round-13 case is unchanged — `apply` keys `apply`
            // either way.
            let key = effective_slug(slug, phase);
            let current = storage.session_document_by_slug(session_id, key).await?;
            let phase = phase.or_else(|| current.as_ref()?.phase.as_deref());
            // replace_document_if_current checks the phase again under the writer lock.
            anyhow::ensure!(!require_custom || phase.is_none(), "user_action requires an untagged doc");
            if !writer.is_empty() {
                if let Some(current) = &current {
                    if let Some(refusal) = self.replace_refusal(session_id, writer, key, current).await {
                        anyhow::bail!(super::refused_body::RefusedReplace(refusal));
                    }
                }
            }
            let cap = if phase.is_some() { MAX_DOC_ARCHIVES } else { MAX_UNTAGGED_DOC_ARCHIVES };
            self.reached("before guarded document write");
            let Some((written, previous, retired)) = storage.replace_document_if_current(
                session_id, key, current.as_ref(), body, phase, writer, retire.then_some(USER_WRITER), Some(cap),
            ).await? else {
                anyhow::bail!(super::refused_body::RefusedReplace(format!(
                    "Document `{key}` changed during the replace. Read it again. Nothing was changed."
                )));
            };
            if !writer.is_empty() {
                self.note_doc_seen_whole(session_id, writer, &written).await;
            }
            (written.id, previous, retired, key.to_string())
        };
        // Notify the UI so the doc pane refreshes without a manual tab-switch.
        let _ = self.event_tx.send(SignalingEvent::DocChanged {
            session_id: session_id.to_string(),
            slug: Some(stored.clone()),
        });
        if retired {
            self.tell_user_action(session_id, &stored, writer, UserActionChange::Retired);
        }
        Ok((id, previous, retired))
    }

    /// Mark the row this caller just wrote. An archive can free its slug
    /// between the body write and the mark, even for the same participant.
    pub(crate) async fn mark_written_as_action(&self, session: &str, slug: &str, writer: &str, id: i64) -> Result<()> {
        self.reached("before action mark");
        let storage = self.storage_handle().await.ok_or_else(|| anyhow::anyhow!("storage unavailable, document not marked"))?;
        storage.mark_written_as_action(session, slug, writer, id).await?;
        self.notify_doc_changed(session, None);
        Ok(())
    }

    /// Tell controllers that a `user_action` document was written (Stage B
    /// (d)): read AFTER the write and its kind are stored, so the event names
    /// a document that is already there and already marked. An ordinary doc,
    /// or an archived version, says nothing.
    pub(crate) async fn note_user_action_write(&self, session_id: &str, slug: &str, writer: &str) {
        if is_archive_slug(slug) {
            return;
        }
        let Some(storage) = self.storage.lock().await.clone() else { return };
        let Ok(Some(doc)) = storage.session_document_by_slug(session_id, slug).await else { return };
        if doc.kind.as_deref() != Some(crate::storage::DOC_KIND_USER_ACTION) {
            return;
        }
        self.tell_user_action(session_id, slug, writer, UserActionChange::Written);
    }

    fn tell_user_action(&self, session_id: &str, slug: &str, by: &str, change: UserActionChange) {
        let _ = self.event_tx.send(SignalingEvent::UserActionChanged {
            session_id: session_id.to_string(),
            slug: slug.to_string(),
            by: by.to_string(),
            change,
        });
    }

    /// Why `writer` may not take the FOR YOU mark off `slug` (feedback #249),
    /// or `None` when it may: a phase document or an archived version carries
    /// no mark, and a document another participant wrote last is that one's to
    /// retire. The user's own save in between does not make it the user's.
    async fn retire_refusal(
        &self,
        storage: &crate::storage::Storage,
        session_id: &str,
        writer: &str,
        slug: &str,
    ) -> Result<Option<String>> {
        if is_archive_slug(slug) {
            return Ok(Some(format!("`{slug}` is an archived version; it is on nobody's list")));
        }
        let Some(doc) = storage.session_document_by_slug(session_id, slug).await? else { return Ok(None) };
        if let Some(phase) = doc.phase {
            return Ok(Some(format!("`{slug}` is the {phase} phase's document, never one of the user's action items")));
        }
        let last = storage.session_document_participant_writer(session_id, slug, USER_WRITER).await?;
        Ok(last.filter(|last| last != writer).map(|last| not_its_to_retire(slug, &last)))
    }

    /// [`Self::retire_refusal`] as an error, for a write that asks for
    /// `kind: "none"`: checked before the body is stored.
    pub(crate) async fn ensure_may_retire(&self, session_id: &str, writer: &str, slug: &str) -> Result<()> {
        let Some(storage) = self.storage.lock().await.clone() else { anyhow::bail!("storage not configured") };
        match self.retire_refusal(&storage, session_id, writer, slug).await? {
            Some(why) => anyhow::bail!("{why}"),
            None => Ok(()),
        }
    }

    /// The writer takes its own FOR YOU mark back (`kind: "none"`, feedback
    /// #249): the document stays as it is, the mark and any Done go. Returns
    /// the document's id and whether it was marked.
    pub(crate) async fn retire_user_action(&self, session_id: &str, writer: &str, slug: &str) -> Result<(i64, bool)> {
        self.ensure_may_retire(session_id, writer, slug).await?;
        let Some(storage) = self.storage.lock().await.clone() else { anyhow::bail!("storage not configured") };
        match storage.retire_session_document_mark(session_id, slug, writer, USER_WRITER).await? {
            MarkRetired::NoDocument => anyhow::bail!("no session doc `{slug}`"),
            MarkRetired::Refused { last } => anyhow::bail!("{}", not_its_to_retire(slug, &last)),
            MarkRetired::Done { id, marked } => {
                if marked {
                    self.notify_doc_changed(session_id, None);
                    self.tell_user_action(session_id, slug, writer, UserActionChange::Retired);
                }
                Ok((id, marked))
            }
        }
    }

    /// A settlement changes only the list, never the session's direction or ring.
    pub(super) async fn control_settle_document(
        &self, claim: &super::control_claim::ControlClaim, audit: i64, id: Option<i64>,
        slug: &str, updated_at: &str, why: &str,
    ) -> Result<serde_json::Value> {
        use crate::storage::DirectedBy;
        anyhow::ensure!(
            !why.trim().is_empty() && why.chars().count() <= 300
                && !why.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "give one line of 1 to 300 characters saying why"
        );
        let storage = self.storage_handle().await.context("storage unavailable")?;
        let addresses = super::account_mask::AccountMask::read(&storage).await?;
        let masked = |text: String| {
            let clean = crate::policy::secret_scan::redact_string(text);
            addresses.string(&clean).unwrap_or(clean)
        };
        let why = masked(why.trim().into());
        let (session, actor) = (claim.target(), &claim.actor);
        // A custom name is data, even when it looks like a second chat row.
        // Use the exact slug only as the document key.
        let shown = masked(slug.into())
            .replace(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'), " ")
            .replace(['“', '”'], "\"");
        let notice = masked(format!("Driver {} of {} took “{shown}” off the user's list: {why}. The user can put it back for seven days.",
            actor.slug, actor.session_id));
        let mut tx = self.begin_session_control(claim, session).await?;
        if session != actor.session_id {
            anyhow::ensure!(!Storage::session_holds_controller_on(&mut tx, session).await?,
                "the session holds a controller of its own");
            anyhow::ensure!(Storage::session_directed_by_on(&mut tx, session).await? == DirectedBy::Controller(actor.session_id.clone()),
                "only the Driver that directs this session can take a document off the list");
        }
        Storage::settle_document_on(&mut tx, session, slug, id, updated_at, &why, audit).await?;
        let message = sqlx::query("INSERT INTO messages (session_id, origin, kind, content, author, created_at) VALUES (?, 'system', 'system_notice', ?, 'user', ?)")
            .bind(session).bind(notice).bind(crate::storage::now_utc()).execute(&mut *tx).await?.last_insert_rowid();
        claim.check(self)?;
        tx.commit().await?;
        self.notify_message_persisted(Arc::from(session), message);
        self.notify_doc_changed(session, None);
        self.tell_user_action(session, slug, &actor.slug, UserActionChange::Settled { source: actor.session_id.clone(), why });
        Ok(serde_json::json!({"status":"settled", "session_id":session, "slug":slug}))
    }

    /// The user's own press, available only through the window.
    pub async fn put_document_back(&self, id: i64, audit_id: i64) -> Result<()> {
        let storage = self.storage_handle().await.context("storage unavailable")?;
        let (session, slug) = storage.restore_settled_document(id, audit_id).await?;
        self.notify_doc_changed(&session, None);
        self.tell_user_action(&session, &slug, USER_WRITER, UserActionChange::Restored);
        Ok(())
    }

    /// The USER's Done, or Not done, on a FOR YOU document (Relay's Day);
    /// `read` is the revision Done is said of. The window's command is the one
    /// caller: no agent tool and no controller action reaches it.
    pub async fn set_user_action_done(&self, id: i64, done: bool, read: Option<&str>) -> Result<()> {
        let Some(storage) = self.storage.lock().await.clone() else { anyhow::bail!("storage not configured") };
        if let Some((session_id, slug)) = storage.set_user_action_done(id, done, read).await? {
            self.notify_doc_changed(&session_id, None);
            let change = if done { UserActionChange::Done } else { UserActionChange::NotDone };
            self.tell_user_action(&session_id, &slug, USER_WRITER, change);
        }
        Ok(())
    }

    /// Tell the UI a session's documents changed — the doc pane refetches —
    /// when the change did not come through the bridge's own document write.
    /// `slug` names the document unless only its FOR YOU mark changed.
    pub fn notify_doc_changed(&self, session_id: &str, slug: Option<&str>) {
        let _ = self.event_tx.send(SignalingEvent::DocChanged {
            session_id: session_id.to_string(),
            slug: slug.map(str::to_string),
        });
    }

    /// Why `writer`'s replace of `current` is refused, or `None` when it may
    /// go ahead: the doc's last writer is someone else and the writer has not
    /// seen the current version whole since.
    async fn replace_refusal(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        current: &crate::storage::SessionDocument,
    ) -> Option<String> {
        // A row nobody is recorded for (written before 0094) cannot be
        // attributed and is never refused. There is no "its own last write"
        // shortcut (EYES 85ae55a4): the writer's last write may have been a
        // blind append onto the user's answers, and only having SEEN the
        // version counts.
        let last_writer = current.last_writer.as_deref()?;
        let seen = self.doc_seen_version(session_id, writer, slug).await;
        if seen.as_deref() == Some(doc_version(current).as_str()) {
            return None;
        }
        let last_seen = seen.map(|v| v.split('#').next().unwrap_or(&v).to_string());
        let what = if last_writer == writer {
            // The writer's own blind append or edit sits on top of a version it
            // never saw whole (EYES): say so, rather than "changed by you".
            match &last_seen {
                Some(at) => format!(
                    "`{slug}` was last changed by your own append or edit at {}, on a version someone else \
                     had changed after the one you last saw whole ({at})",
                    current.updated_at
                ),
                None => format!(
                    "`{slug}` was last written by you at {}, and bot-hq has no record that you have seen that \
                     version whole",
                    current.updated_at
                ),
            }
        } else {
            let who = if last_writer == USER_WRITER { "the user".to_string() } else { format!("`{last_writer}`") };
            match &last_seen {
                Some(at) => format!(
                    "`{slug}` was changed by {who} at {} — after the version you last saw whole ({at})",
                    current.updated_at
                ),
                None => format!(
                    "`{slug}` was changed by {who} at {}, and bot-hq has no record that you have read it whole \
                     since",
                    current.updated_at
                ),
            }
        };
        Some(format!(
            "{what}. Nothing was changed. Read it whole first (session_doc_read with no lines, grep or \
             heading; a too-long doc is read whole in line ranges from 1 to its end), then write again — \
             or change only your part with session_doc_edit, or add to it with mode: \"append\".",
        ))
    }

    /// `participant` has seen `doc` whole — a whole read, a search reply that
    /// carried the body, or its own write.
    pub async fn note_doc_seen_whole(&self, session_id: &str, participant: &str, doc: &crate::storage::SessionDocument) {
        let version = doc_version(doc);
        let mut seen = self.doc_seen.lock().await;
        self.keep_doc_seen(session_id, participant, &doc.slug, &version).await;
        seen.insert(
            (session_id.to_string(), participant.to_string(), doc.slug.clone()),
            DocSeen { version, covered_to: usize::MAX },
        );
    }

    /// The whole views of a session as stored, by participant and slug, so
    /// that they outlive a restart of bot-hq (feedback #254). A missing or
    /// unreadable row is no view at all: the replace is then refused, never
    /// let through.
    async fn kept_doc_seen(&self, storage: &crate::storage::Storage, session_id: &str) -> KeptDocSeen {
        match storage.get_setting(&doc_seen_key(session_id)).await {
            Ok(Some(row)) => serde_json::from_str(&row).unwrap_or_else(|e| {
                tracing::warn!(?e, session_id, "a session's stored document views do not parse; they count as none");
                KeptDocSeen::default()
            }),
            Ok(None) => KeptDocSeen::default(),
            Err(e) => {
                tracing::warn!(?e, session_id, "reading a session's stored document views");
                KeptDocSeen::default()
            }
        }
    }

    /// Store that `participant` has seen `version` of `slug` whole. Called
    /// with `doc_seen` locked, so no two of these read-then-writes cross. An
    /// archived version is never replaced, so its view is not kept.
    async fn keep_doc_seen(&self, session_id: &str, participant: &str, slug: &str, version: &str) {
        if is_archive_slug(slug) {
            return;
        }
        let Some(storage) = self.storage.lock().await.clone() else { return };
        let mut kept = self.kept_doc_seen(&storage, session_id).await;
        let of = kept.entry(participant.to_string()).or_default();
        if of.insert(slug.to_string(), version.to_string()).as_deref() == Some(version) {
            return;
        }
        let row = serde_json::to_string(&kept).expect("maps of strings serialize");
        if let Err(e) = storage.set_setting(&doc_seen_key(session_id), &row).await {
            tracing::warn!(?e, session_id, slug, "storing that a session document was seen whole");
        }
    }

    /// Put the stored view of `key` back into memory when memory has none.
    async fn recall_doc_seen(&self, seen: &mut HashMap<(String, String, String), DocSeen>, key: &(String, String, String)) {
        if seen.contains_key(key) {
            return;
        }
        let Some(storage) = self.storage.lock().await.clone() else { return };
        let kept = self.kept_doc_seen(&storage, &key.0).await;
        if let Some(version) = kept.get(&key.1).and_then(|of| of.get(&key.2)) {
            seen.insert(key.clone(), DocSeen { version: version.clone(), covered_to: usize::MAX });
        }
    }

    /// Remove a closed session's stored views. The caller holds `doc_seen`, so
    /// no writer stores them again in between.
    pub(super) async fn forget_stored_doc_views(&self, session_id: &str) {
        let Some(storage) = self.storage.lock().await.clone() else { return };
        if let Err(e) = storage.delete_setting(&doc_seen_key(session_id)).await {
            tracing::warn!(?e, session_id, "removing a closed session's document views");
        }
    }

    /// `participant` read lines `from..=to` of `doc` (1-based, inclusive).
    /// Ranges read in order from line 1 add up to a whole read; a gap starts
    /// the count over from that range.
    pub async fn note_doc_seen_lines(
        &self,
        session_id: &str,
        participant: &str,
        doc: &crate::storage::SessionDocument,
        from: usize,
        to: usize,
    ) {
        let total = doc.body.lines().count();
        let version = doc_version(doc);
        let key = (session_id.to_string(), participant.to_string(), doc.slug.clone());
        let mut seen = self.doc_seen.lock().await;
        self.recall_doc_seen(&mut seen, &key).await;
        let entry = seen.entry(key).or_insert(DocSeen { version: String::new(), covered_to: 0 });
        if entry.version != version {
            *entry = DocSeen { version, covered_to: 0 };
        }
        if entry.covered_to == usize::MAX {
            return;
        }
        if from <= entry.covered_to + 1 && to > entry.covered_to {
            entry.covered_to = to;
        } else if from > entry.covered_to + 1 {
            // A gap: only a run that starts within the covered prefix extends it.
            return;
        }
        if entry.covered_to >= total {
            entry.covered_to = usize::MAX;
            let version = entry.version.clone();
            self.keep_doc_seen(session_id, participant, &doc.slug, &version).await;
        }
    }

    /// Record that `slug` was promoted to the Context Library as `to` (0095,
    /// feedback #73). Best-effort: the CL write already landed.
    pub async fn mark_session_doc_promoted(&self, doc: &crate::storage::SessionDocument, to: &str) {
        let Some(storage) = self.storage.lock().await.clone() else { return };
        if let Err(e) = storage.mark_session_document_promoted(doc, to).await {
            tracing::warn!(?e, session_id = doc.session_id, slug = doc.slug, "marking a session doc promoted");
        }
    }

    /// The session's CUSTOM documents whose content is not in the Context
    /// Library (feedback #73): untagged (a user action item included: it
    /// archives with the session too), not an archive (`@n`), not a reviewer
    /// co-doc, not a handoff doc
    /// (per-session by design — the user declined
    /// carrying handoffs over, #74 step 4), not empty, and either never
    /// promoted or CHANGED since they were (`updated_at` past `promoted_at` —
    /// EYES: the library copy is then out of date). Oldest first.
    pub async fn unpromoted_custom_docs(&self, session_id: &str) -> Vec<crate::storage::SessionDocument> {
        let Some(storage) = self.storage.lock().await.clone() else { return Vec::new() };
        let mut docs: Vec<_> = storage
            .session_documents_for(session_id, None, None)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|d| {
                d.phase.is_none()
                    && !is_archive_slug(&d.slug)
                    && crate::storage::reviewer_codoc_phase(&d.slug).is_none()
                    && crate::agents::handoff::participant_of(&d.slug).is_none()
                    && !d.body.trim().is_empty()
                    && doc_promotion_stale(d)
            })
            .collect();
        // Oldest first; `created_at` is millisecond-resolution and a fast
        // runner writes several docs in one millisecond, so the id (insertion
        // order) breaks the tie — the card's order was otherwise the query's.
        docs.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        docs
    }

    /// The version (`doc_version`) of `slug` that `participant` has seen WHOLE,
    /// if any.
    pub async fn doc_seen_version(&self, session_id: &str, participant: &str, slug: &str) -> Option<String> {
        let key = (session_id.to_string(), participant.to_string(), slug.to_string());
        let mut seen = self.doc_seen.lock().await;
        self.recall_doc_seen(&mut seen, &key).await;
        seen.get(&key)
            .filter(|s| s.covered_to == usize::MAX)
            .map(|s| s.version.clone())
    }

    #[cfg(test)]
    pub(crate) async fn session_doc_save_custom(&self, session: &str, slug: &str, body: &str) -> Result<()> {
        let storage = self.storage.lock().await.clone().unwrap();
        let opened = storage.session_document_by_slug(session, slug).await?.map(|d| (d.id, d.updated_at, d.body));
        self.save_custom_from(session, slug, body, opened).await.map(|_| ())
    }

    /// The USER's save of a CUSTOM document (round 12 — `ideas.md`: custom
    /// session documents editable and creatable by the user; the I/P/A/V docs
    /// stay the agents'). Creates or replaces the untagged doc `slug`. Refused
    /// for a slug that is, or would collide with, something that is not a
    /// custom document: empty / over 64 chars, a phase name, an archive slot
    /// (`name@3`), a reviewer co-doc (`plan-eyes`), or an existing PHASE-tagged
    /// doc under that slug — an upsert would silently turn a phase doc into a
    /// custom one. Emits `DocChanged` like every other write.
    pub async fn save_custom_from(
        &self, session_id: &str, slug: &str, body: &str, opened: Option<(i64, String, String)>,
    ) -> Result<Option<(String, Option<String>, String)>> {
        custom_slug_check(slug)?;
        // F10: stored exactly as the user typed it. The next agent replace must read it first.
        let Some(storage) = self.storage.lock().await.clone() else {
            anyhow::bail!("storage not configured");
        };
        let kept = storage.save_session_document_as_user(
            session_id, slug, body, USER_WRITER, opened, MAX_UNTAGGED_DOC_ARCHIVES,
        ).await?;
        let _ = self.event_tx.send(SignalingEvent::DocChanged {
            session_id: session_id.to_string(),
            slug: Some(slug.to_string()),
        });
        self.note_user_action_write(session_id, slug, USER_WRITER).await;
        Ok(kept)
    }

    /// The USER's delete of a CUSTOM document (round 12). A phase doc is
    /// refused with a reason; an unknown slug is a no-op `false`. Emits
    /// `DocChanged` when a row went.
    pub async fn session_doc_delete_custom(&self, session_id: &str, slug: &str) -> Result<bool> {
        anyhow::ensure!(!is_archive_slug(slug), "an archived version is read-only");
        let deleted = {
            let Some(storage) = self.storage.lock().await.clone() else {
                return Err(anyhow::anyhow!("storage not configured"));
            };
            if let Some(existing) = storage.session_document_by_slug(session_id, slug).await? {
                if existing.phase.is_some() {
                    anyhow::bail!(
                        "`{slug}` is a phase document ({}); phase documents cannot be deleted",
                        existing.phase.as_deref().unwrap_or("?")
                    );
                }
            }
            storage.delete_session_document(session_id, slug).await?
        };
        if deleted {
            let _ = self.event_tx.send(SignalingEvent::DocChanged {
                session_id: session_id.to_string(),
                slug: Some(slug.to_string()),
            });
        }
        Ok(deleted)
    }

    /// Reviewer-callable: contribute findings to a phase WITHOUT clobbering the
    /// executor's single per-phase doc. A plain `session_doc_write` overwrites
    /// the whole body on each upsert, so appending a review section into that
    /// doc would be lost the next time it is rewritten. Instead this writes a
    /// co-located, attributed doc keyed by `<phase>-eyes` and tagged with the
    /// SAME `phase`, so it renders in the same IPAV tab alongside the executor's
    /// doc. Rewritable (the reviewer owns this slug — repeated writes overwrite
    /// its own doc, no header spam) and clobber-proof in both directions.
    /// Returns the row id + slug.
    ///
    /// The `<phase>-eyes` SLUG is fixed: migration 0049's role prose promises it
    /// by name (`e.g. plan-eyes`) and migrations are immutable, so renaming it
    /// here would make a shipped prompt lie.
    ///
    /// `author_slug` is the writing participant, used only for the header.
    /// **rc3 D10: the header is a roster fact, not the constant `(Rain)`.** It
    /// resolves through [`Storage::display_name_of`], so a third role reviewing
    /// is attributed as itself instead of as somebody else; an unreadable roster
    /// degrades to an unattributed header rather than to a wrong name.
    ///
    /// `append` means the same thing it means on [`Self::session_doc_write`]:
    /// the new body lands under a timestamped separator below the existing
    /// review doc, nothing is archived. Round 9: this path took no `append` at
    /// all, so a reviewer's `mode:"append"` — the mode the descriptor sells to
    /// every caller — silently REPLACED its own findings; the participant the
    /// `<phase>-eyes` redirect exists to protect was the one it destroyed for.
    ///
    /// **A co-doc write does not move the phase-vote fingerprint** (feedback
    /// #70 / #95 — see `Storage::phase_artifact_fingerprint`), so the other
    /// participants' votes stand. Two things replace what the invalidation
    /// used to do:
    /// - the WRITER's own vote is withdrawn, so a reviewer that records a new
    ///   objection has to vote again before the phase can move;
    /// - one system row per co-doc per run of the writer's turn tells the
    ///   others that review notes landed (a reviewer appending five slices
    ///   posts one row, not five).
    pub async fn session_doc_write_eyes(
        &self,
        session_id: &str,
        phase: &str,
        body: &str,
        author_slug: &str,
        append: bool,
    ) -> Result<CodocWrite> {
        // F10: the reviewer's text is redacted like any agent write — first,
        // before the append composes it under the existing review.
        let body = crate::policy::secret_scan::redact(body);
        let body: &str = &body;
        let slug = format!("{phase}-eyes");
        Self::check_agent_doc_name(&slug, author_slug)?;
        let author = self.participant_display_name(session_id, author_slug).await;
        let heading = match &author {
            Some(name) => format!("### Review findings — {name}"),
            None => "### Review findings".to_string(),
        };
        let storage = self.storage.lock().await.clone().ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        let mut attempts = 0;
        let (id, previous) = loop {
            attempts += 1;
            let current = storage.session_document_by_slug(session_id, &slug).await?;
            let mark_seen = match (&current, append) {
                (Some(c), true) => self.doc_seen_version(session_id, author_slug, &slug).await == Some(doc_version(c)),
                _ => true,
            };
            let existing = if append { current.as_ref().map(|d| &d.body) } else { None };
            let composed = match existing {
                // The heading is already at the top of the existing doc; an
                // appended slice goes under the separator, not under a second
                // heading.
                Some(prev) => format!(
                    "{prev}\n\n---\n_appended {}_\n\n{body}",
                    crate::storage::now_utc()
                ),
                None => format!("{heading}\n\n{body}"),
            };
            self.reached("before review document write");
            let Some((written, previous, _)) = storage.replace_document_if_current(
                session_id, &slug, current.as_ref(), &composed, Some(phase), author_slug, None,
                (!append).then_some(MAX_DOC_ARCHIVES),
            ).await? else {
                if !append {
                    anyhow::bail!(super::refused_body::RefusedReplace(format!(
                        "Review document `{slug}` changed during the write. Read it again. Nothing was changed."
                    )));
                }
                anyhow::ensure!(attempts < 3, "Review document `{slug}` changed during the write. Read it again. Nothing was changed.");
                continue;
            };
            if mark_seen {
                self.note_doc_seen_whole(session_id, author_slug, &written).await;
            }
            break (written.id, previous);
        };
        let _ = self.event_tx.send(SignalingEvent::DocChanged {
            session_id: session_id.to_string(),
            slug: Some(slug.clone()),
        });
        let vote_withdrawn = self
            .after_codoc_write(&storage, session_id, author_slug, author.as_deref(), &slug)
            .await;
        Ok(CodocWrite { id, slug, vote_withdrawn, previous })
    }

    /// [`Self::after_codoc_write`] for a caller that holds only the session and
    /// the writer's slug — the in-place edit's handler. `false` when storage
    /// is not wired.
    pub(crate) async fn after_session_codoc_write(
        &self,
        session_id: &str,
        author_slug: &str,
        slug: &str,
    ) -> bool {
        let Some(storage) = self.storage.lock().await.clone() else {
            return false;
        };
        let name = self.participant_display_name(session_id, author_slug).await;
        self.after_codoc_write(&storage, session_id, author_slug, name.as_deref(), slug)
            .await
    }

    /// What every write to a reviewer co-doc ends with — a write, an append or
    /// an in-place edit: the writer's OWN phase vote is withdrawn, and the
    /// "review notes landed" row is posted once per co-doc per run. Returns
    /// whether a vote was withdrawn.
    ///
    /// Best-effort throughout: a failed retraction leaves the vote standing,
    /// which is the pre-existing state for every other participant, and
    /// neither it nor a notice that did not post may fail the doc write.
    pub(crate) async fn after_codoc_write(
        &self,
        storage: &crate::storage::Storage,
        session_id: &str,
        author_slug: &str,
        author_name: Option<&str>,
        slug: &str,
    ) -> bool {
        let vote_withdrawn = match storage.participant_by_slug(session_id, author_slug).await {
            Ok(Some(writer)) => match storage.retract_phase_votes(writer.id).await {
                Ok(withdrawn) => withdrawn > 0,
                Err(e) => {
                    tracing::warn!(%session_id, %author_slug, ?e, "withdrawing the co-doc writer's vote failed");
                    false
                }
            },
            _ => false,
        };
        let who = author_name.unwrap_or(author_slug);
        let opening = codoc_notice_opening(who, slug);
        if !codoc_noticed_this_run(storage, session_id, author_slug, &opening).await {
            let notice = format!(
                "{opening} (read them with session_doc_read). They are notes on the work, not \
                 a change to it: the other participants' phase votes stand.]"
            );
            if crate::core::post_system_notice(
                storage,
                Some(self),
                session_id,
                crate::storage::MessageKind::SystemNotice,
                notice,
                None,
            )
            .await
            .is_none()
            {
                tracing::warn!(%session_id, %slug, "the review-notes notice was not posted");
            }
        }
        vote_withdrawn
    }

    /// Agent-callable: correct a passage of an EXISTING session doc in place
    /// (feedback #58 / #77) — `cl_edit_file`'s contract on a session doc:
    /// exactly `expect` non-overlapping occurrences of `old` become `new`, or
    /// nothing changes and the error names the count found.
    ///
    /// The two ways to change a doc used to be replace and append. On a 121 KB
    /// plan that meant re-emitting the whole body to fix one table, or
    /// appending "corrected: replaces the table above" under the wrong one —
    /// the stale-claim-above-its-correction shape the rules warn against.
    ///
    /// **It archives, like a replace** (EYES, plan point 4): an edit destroys
    /// `old`, and the archive exists to preserve a body about to be replaced
    /// (feedback #37 — a correction silently reverted with no earlier revision
    /// to diff against). Append is exempt only because it removes nothing.
    ///
    /// The doc keeps its phase tag. `new` is redacted like any agent write
    /// (F10); `old` is matched against the stored — already redacted — text.
    /// An archived version (`name@<n>`) is read-only.
    pub async fn session_doc_edit(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        old: &str,
        new: &str,
        expect: usize,
    ) -> Result<DocEdit> {
        self.edit_doc(session_id, writer, slug, old, new, expect, false).await
    }

    /// [`Self::session_doc_edit`]; with `retire` it takes the FOR YOU mark off
    /// in the step that stores the edited body.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn edit_doc(
        &self,
        session_id: &str,
        writer: &str,
        slug: &str,
        old: &str,
        new: &str,
        expect: usize,
        retire: bool,
    ) -> Result<DocEdit> {
        if old.is_empty() {
            anyhow::bail!("old_string is empty — give the exact text to replace");
        }
        if old == new {
            anyhow::bail!("old_string and new_string are identical — nothing to change");
        }
        if expect == 0 {
            anyhow::bail!("expect_occurrences must be at least 1");
        }
        if is_archive_slug(slug) {
            anyhow::bail!("`{slug}` is an archived version — it is the record of an earlier body and is not edited");
        }
        let new = crate::policy::secret_scan::redact(new);
        let Some(storage) = self.storage.lock().await.clone() else {
            anyhow::bail!("storage not configured");
        };
        let mut attempts = 0;
        let (id, doc_phase, before, after, archived_as, retired) = loop {
            attempts += 1;
            let Some(doc) = storage.session_document_by_slug(session_id, slug).await? else {
                anyhow::bail!(
                    "no session doc `{slug}` — session_doc_edit corrects an existing doc; create \
                     it with session_doc_write"
                );
            };
            let edited = super::util::replace_exactly(&doc.body, old, &new, expect).map_err(|m| {
                anyhow::anyhow!(
                    "found {} occurrence(s) of old_string in `{slug}`, expected {expect} — {}",
                    m.found,
                    m.hint
                )
            })?;
            let cap = if doc.phase.is_some() { MAX_DOC_ARCHIVES } else { MAX_UNTAGGED_DOC_ARCHIVES };
            let mark_seen = self.doc_seen_version(session_id, writer, slug).await == Some(doc_version(&doc));
            self.reached("before guarded document write");
            let Some((written, archived_as, retired)) = storage.replace_document_if_current(
                session_id, slug, Some(&doc), &edited, doc.phase.as_deref(), writer, retire.then_some(USER_WRITER), Some(cap),
            ).await? else {
                anyhow::ensure!(attempts < 3, "Document `{slug}` kept changing during the edit. Nothing was changed.");
                continue;
            };
            if !writer.is_empty() && mark_seen {
                self.note_doc_seen_whole(session_id, writer, &written).await;
            }
            break (written.id, doc.phase, doc.body.len(), edited.len(), archived_as, retired);
        };
        let _ = self.event_tx.send(SignalingEvent::DocChanged {
            session_id: session_id.to_string(),
            slug: Some(slug.to_string()),
        });
        if retired {
            self.tell_user_action(session_id, slug, writer, UserActionChange::Retired);
        } else if !writer.is_empty() {
            self.note_user_action_write(session_id, slug, writer).await;
        }
        Ok(DocEdit {
            id,
            slug: slug.to_string(),
            phase: doc_phase,
            occurrences: expect,
            bytes_before: before,
            bytes_after: after,
            archived_as,
            retired,
        })
    }

    pub async fn session_doc_list(&self, session: &str) -> Result<Vec<crate::storage::SessionDocumentSummary>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(Vec::new());
        };
        storage.session_document_list(session).await
    }

    /// Window compatibility command and plugins include archived versions.
    pub async fn session_doc_search(
        &self,
        session_id: &str,
        query: Option<&str>,
        phase: Option<&str>,
    ) -> Result<Vec<crate::storage::SessionDocument>> {
        self.search_session_documents(session_id, query, phase, true).await
    }

    pub(crate) async fn search_session_documents(
        &self, session_id: &str, query: Option<&str>, phase: Option<&str>, include_archives: bool,
    ) -> Result<Vec<crate::storage::SessionDocument>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(Vec::new());
        };
        storage.search_session_documents(session_id, query, phase, include_archives).await
    }

    /// Each input has its own fenced transaction. A refusal or a write error
    /// on one name leaves the following inputs eligible.
    pub(crate) async fn archive_documents(&self, session: &str, writer: &str, slugs: &[&str]) -> Result<String> {
        use serde_json::json;
        let storage = self.storage.lock().await.clone().ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::with_capacity(slugs.len());
        for (index, &slug) in slugs.iter().enumerate() {
            let result = if !seen.insert(slug) {
                Err("duplicate slug in this request")
            } else if is_archive_slug(slug) {
                Err("already an archive")
            } else if crate::storage::phase_doc_slug(slug).is_some() || slug.ends_with("-eyes")
                || slug.starts_with("handoff-") || slug == "driver-log" {
                Err("reserved document")
            } else {
                match storage.archive_candidate(session, slug).await {
                    Err(_) => Err("document could not be read"),
                    Ok(None) => Err("no such document in this session"),
                    Ok(Some(doc)) if doc.phase.is_some() => Err("phase document"),
                    Ok(Some(doc)) if writer.is_empty() || writer == USER_WRITER || doc.last_writer.as_deref() != Some(writer) =>
                        Err("you were not the last writer"),
                    Ok(Some(doc)) if doc.kind.as_deref() == Some(crate::storage::DOC_KIND_USER_ACTION) =>
                        Err("still on the user's list, first use session_doc_edit with kind: \"none\""),
                    Ok(Some(doc)) => {
                        self.reached("before document archive");
                        match storage.archive_document_if_current(&doc, writer).await {
                            Ok(result) => result,
                            Err(e) if crate::storage::is_fenced_out(&e) => Err("not archived because the session was paused"),
                            Err(_) => Err("archive write unconfirmed, read the document before retrying"),
                        }
                    }
                }
            };
            // Never shorten the lookup. For an oversized identifier, refer
            // back to its position and give the exact suffix to append.
            let mut row = json!({"index":index + 1});
            let echo = serde_json::to_string(slug)?.len() <= 360;
            if echo { row["slug"] = json!(slug); } else { row["slug_cut"] = json!(true); }
            match result {
                Ok(n) => {
                    self.notify_doc_changed(session, Some(slug));
                    self.reached("after document archive");
                    row["version"] = json!(n);
                    if echo { row["archived_as"] = json!(format!("{slug}@{n}")); }
                    else { row["suffix"] = json!(format!("@{n}")); }
                }
                Err(reason) => row["reason"] = json!(reason),
            }
            rows.push(row.to_string());
        }
        Ok(format!("[{}]", rows.join(",\n")))
    }

    /// Agent-callable: read one session doc by slug.
    pub async fn session_doc_read(
        &self,
        session_id: &str,
        slug: &str,
    ) -> Result<Option<crate::storage::SessionDocument>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(None);
        };
        storage.document_for_read(session_id, slug).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_tagged_writes_collapse_to_one_slug_per_phase() {
        // Varying the slug within a phase still resolves to the phase name,
        // so repeated writes overwrite one row instead of versioning.
        assert_eq!(effective_slug("plan-v1", Some("plan")), "plan");
        assert_eq!(effective_slug("plan-v2", Some("plan")), "plan");
        assert_eq!(effective_slug("findings-x", Some("investigate")), "investigate");
    }

    #[test]
    fn untagged_scratch_keeps_caller_slug() {
        assert_eq!(effective_slug("findings-broadcast", None), "findings-broadcast");
        assert_eq!(effective_slug("notes", None), "notes");
    }

    const SECTIONS: &str = "# Plan\nintro\n## A. Compaction\na1\n### A1. Detect\na1 detail\n```\n# not a heading\n```\n## B. Tools\nb1\n#nospace\n#### B deep\nb deep\n# Risks\nr1";

    /// The outline a reply carries in place of a body it leaves out: ATX
    /// headings of every level, in order, with fenced code and `#tag` lines
    /// left alone.
    #[test]
    fn doc_headings_reads_every_level_and_skips_fenced_code() {
        let got: Vec<(usize, usize, String)> =
            doc_headings(SECTIONS).into_iter().map(|h| (h.line, h.level, h.text)).collect();
        assert_eq!(
            got,
            vec![
                (1, 1, "Plan".to_string()),
                (3, 2, "A. Compaction".to_string()),
                (5, 3, "A1. Detect".to_string()),
                (10, 2, "B. Tools".to_string()),
                (13, 4, "B deep".to_string()),
                (15, 1, "Risks".to_string()),
            ]
        );
        assert_eq!(doc_outline(SECTIONS)[1], serde_json::json!({"line": 3, "level": 2, "text": "A. Compaction"}));
        assert!(doc_headings("no headings here\njust prose").is_empty());
    }

    /// A section is its heading down to the line before the next heading of
    /// the same or a higher level — sub-sections ride with it — matched by a
    /// case-insensitive substring of the heading's text, first match wins.
    #[test]
    fn doc_section_takes_its_subsections_and_stops_at_a_sibling() {
        let (h, from, to) = doc_section(SECTIONS, "compaction").unwrap();
        assert_eq!((h.text.as_str(), from, to), ("A. Compaction", 3, 9), "takes A1 and the code block");
        let (h, from, to) = doc_section(SECTIONS, "a1.").unwrap();
        assert_eq!((h.text.as_str(), from, to), ("A1. Detect", 5, 9));
        let (h, from, to) = doc_section(SECTIONS, "B. TOOLS").unwrap();
        assert_eq!((h.text.as_str(), from, to), ("B. Tools", 10, 14), "its deeper heading rides along");
        let (_, from, to) = doc_section(SECTIONS, "risks").unwrap();
        assert_eq!((from, to), (15, 16), "the last section runs to the end");
        let (h, from, to) = doc_section(SECTIONS, "plan").unwrap();
        assert_eq!((h.text.as_str(), from, to), ("Plan", 1, 14), "an H1 runs to the next H1");
        assert!(doc_section(SECTIONS, "no such heading").is_none());
        assert!(doc_section(SECTIONS, "not a heading").is_none(), "code is not a heading");
    }

    /// Feedback #77: a range that does not fit the reply is cut on a LINE and
    /// the note names where to continue; an open-ended range runs to the end;
    /// a single line longer than the budget is still returned.
    #[test]
    fn an_excerpt_over_the_budget_is_cut_on_a_line_and_says_where_to_continue() {
        let body: String = (1..=20).map(|i| format!("line {i:02} ........\n")).collect();
        let v = doc_excerpt_within(&body, None, Some("3-"), own(60)).unwrap();
        assert_eq!(v["lines"], "3-5", "three 16-byte lines and two newlines are 50 bytes; a fourth would be 67: {v}");
        assert_eq!(v["body"], "line 03 ........\nline 04 ........\nline 05 ........");
        assert!(
            v["note"].as_str().unwrap().contains("Continue with lines: \"6-\""),
            "the note names the next line: {v}"
        );
        // Within the budget: no note, and "a-" reaches the last line.
        let v = doc_excerpt_within(&body, None, Some("18-"), own(60)).unwrap();
        assert_eq!(v["lines"], "18-20");
        assert!(v.get("note").is_none(), "{v}");
        // One line over the budget is returned whole rather than nothing.
        let v = doc_excerpt_within("a very long single line that is over budget\nnext", None, Some("1-2"), own(10)).unwrap();
        assert_eq!(v["lines"], "1-1");
        assert_eq!(v["body"], "a very long single line that is over budget");
        // grep: matches past the budget are counted, not silently dropped.
        let v = doc_excerpt_within(&body, Some("line"), None, own(340)).unwrap();
        assert_eq!(v["matches"].as_array().unwrap().len(), 2, "{v}");
        assert!(v["note"].as_str().unwrap().starts_with("18 earlier matching line(s)"), "{v}");
    }

    /// The bridge half of EYES' advisory `9a1602f1`: an untagged write whose
    /// slug names a phase-TAGGED row adopts that row's phase and writes THAT
    /// row. It used to re-key on the adopted phase, so `plan-eyes` (tagged
    /// `plan`) resolved to the `plan` doc. Feeding the adopted phase back into
    /// `effective_slug` turns this red.
    #[tokio::test]
    async fn an_adopted_phase_keys_on_the_rows_own_slug() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.upsert_session_document("s1", "plan", "THE PLAN", Some("plan")).await.unwrap();
        storage.upsert_session_document("s1", "plan-eyes", "the review", Some("plan")).await.unwrap();

        bridge.session_doc_write("s1", "plan-eyes", "one more point", None, true).await.unwrap();

        let plan = storage.session_document_by_slug("s1", "plan").await.unwrap().unwrap();
        assert_eq!(plan.body, "THE PLAN", "the executor's doc is not the row that slug names");
        let review = storage.session_document_by_slug("s1", "plan-eyes").await.unwrap().unwrap();
        assert!(review.body.starts_with("the review") && review.body.contains("one more point"), "{}", review.body);
        assert_eq!(review.phase.as_deref(), Some("plan"), "and it keeps its phase tag");
    }

    #[test]
    fn a_second_grep_cut_counts_only_the_matches_still_visible() {
        let body = format!("{}\n{}", "\u{1}".repeat(9000), format!("{}hit", "\u{1}".repeat(700)).repeat(30));
        for (needle, count) in [("\u{1}", 9000), ("hit", 30)] {
            for room in [DocRoom::OWN, DocRoom::CONTROLLER] {
                let lines = if needle == "hit" { "2" } else { "1" };
                let page = doc_part("log", &body, DocPart { grep: Some(needle), lines: Some(lines), heading: None }, room).unwrap();
                let hit = &page["matches"][0];
                let shown = hit["text"].as_str().unwrap().matches(needle).count();
                assert!(shown > 0 && page.to_string().len() <= 8192);
                assert_eq!(hit["more_in_line"], count - shown);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_review_write_checks_the_version_it_composed_from() {
        for append in [true, false] {
            let bridge = SignalingBridge::new();
            let storage = crate::storage::Storage::memory().await.unwrap();
            bridge.set_storage(storage.clone()).await;
            storage.create_session("s1", "t", None).await.unwrap();
            bridge.session_doc_write_eyes("s1", "plan", "first", "eyes", false).await.unwrap();
            let seen = bridge.doc_seen_version("s1", "eyes", "plan-eyes").await;
            let other = storage.clone();
            bridge.at("before review document write", move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(
                        other.write_session_document("s1", "plan-eyes", "new review", Some("plan"), Some("another"))
                    ).unwrap();
                });
            });
            let write = bridge.session_doc_write_eyes("s1", "plan", "second", "eyes", append).await;
            let row = storage.session_document_by_slug("s1", "plan-eyes").await.unwrap().unwrap();
            if append {
                assert!(write.unwrap().previous.is_none());
                assert!(row.body.starts_with("new review\n") && row.body.ends_with("\nsecond"), "{}", row.body);
            } else {
                assert!(write.unwrap_err().to_string().contains("changed"));
                assert_eq!(row.body, "new review");
            }
            assert_eq!(bridge.doc_seen_version("s1", "eyes", "plan-eyes").await, seen);
            assert!(storage.session_document_by_slug("s1", "plan-eyes@1").await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn the_review_doc_survives_the_executors_rewrite() {
        // The justification for the co-located design over read-append-write: a
        // plain `session_doc_write` overwrites the whole doc body, so a review
        // section appended INTO the executor's doc would be lost on its next
        // rewrite. The `<phase>-eyes` doc is a separate row — it survives the
        // executor rewriting its plan, and that doc survives the reviewer
        // rewriting its own. Clobber-proof both ways.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "plan", "executor v1", Some("plan"), false)
            .await
            .unwrap();
        let eyes_slug = bridge
            .session_doc_write_eyes("s1", "plan", "the reviewer's notes", "eyes", false)
            .await
            .unwrap()
            .slug;
        assert_eq!(eyes_slug, "plan-eyes");

        // The executor rewrites its plan doc — the review must survive.
        bridge
            .session_doc_write("s1", "plan", "executor v2", Some("plan"), false)
            .await
            .unwrap();

        let docs = bridge
            .session_doc_search("s1", None, Some("plan"))
            .await
            .unwrap();
        assert_eq!(docs.len(), 2, "the plan doc and plan-eyes both persist");
        let eyes = docs
            .iter()
            .find(|d| d.slug == "plan-eyes")
            .expect("review doc survives the executor's rewrite");
        assert!(
            eyes.body.contains("the reviewer's notes"),
            "the review survives the executor's rewrite"
        );
        // No roster on this session, so the author cannot be named — the
        // heading degrades to the unattributed form rather than guessing.
        assert!(eyes.body.contains("### Review findings"));
        let plan = docs.iter().find(|d| d.slug == "plan").unwrap();
        assert_eq!(
            plan.body, "executor v2",
            "the executor's doc updated, not clobbered by the review"
        );
    }

    /// The review doc's heading is a ROSTER FACT (rc3 D10), not the constant
    /// `(Rain)` it used to be — it is whatever the writing participant is
    /// displayed as, `role · model`.
    ///
    /// The join under test is `author slug → participant row → role + model →
    /// heading`. Every link is real here: a migrated database, a roster seeded
    /// from the roles table, and the same `display_name_of` the spawn path uses
    /// to name peers in the prompt. Asserting a literal heading string instead
    /// would pass just as happily with the name hardcoded back.
    #[tokio::test]
    async fn the_review_heading_names_the_writer_by_role_and_model() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();
        storage.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        let reviewer = storage
            .participants_for_session("s1")
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "eyes")
            .expect("the seeded roster carries the EYES role");
        let expected = storage.display_name_of(&reviewer).await;

        bridge
            .session_doc_write_eyes("s1", "plan", "the review", "eyes", false)
            .await
            .unwrap();

        let doc = bridge
            .session_doc_read("s1", "plan-eyes")
            .await
            .unwrap()
            .expect("the review doc");
        assert!(
            doc.body.contains(&format!("### Review findings — {expected}")),
            "heading must name the writer as the roster displays it ({expected}); got: {}",
            doc.body.lines().next().unwrap_or("")
        );
    }

    #[tokio::test]
    async fn phase_doc_rewrite_archives_superseded_body() {
        // 2026-07-27 archive study: four batch rewrites of the `apply` doc
        // destroyed a 23-finding audit. A phase-keyed rewrite must archive the
        // old body as an untagged `{slug}@{n}` scratch doc first.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "apply", "the 23-finding audit", Some("apply"), false)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "batch B changelog", Some("apply"), false)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "batch C changelog", Some("apply"), false)
            .await
            .unwrap();

        let v1 = bridge.session_doc_read("s1", "apply@1").await.unwrap();
        let v2 = bridge.session_doc_read("s1", "apply@2").await.unwrap();
        let head = bridge.session_doc_read("s1", "apply").await.unwrap().unwrap();
        assert_eq!(v1.expect("first archive").body, "the 23-finding audit");
        assert_eq!(v2.expect("second archive").body, "batch B changelog");
        assert_eq!(head.body, "batch C changelog");

        // Archives are untagged: invisible to phase-filtered search (IPAV tabs)…
        let phase_docs = bridge.session_doc_search("s1", None, Some("apply")).await.unwrap();
        assert!(
            phase_docs.iter().all(|d| !d.slug.contains('@')),
            "archives must not surface in phase-filtered searches"
        );
        // …but reachable by plain search.
        let all = bridge.session_doc_search("s1", Some("apply@"), None).await.unwrap();
        assert_eq!(all.len(), 2, "both archives discoverable via plain search");
    }

    #[tokio::test]
    async fn append_accumulates_slices_instead_of_replacing() {
        // Feedback #3: a phase that ships several slices had only bad options —
        // rewrite the whole doc each time (so it goes stale when nobody does) or
        // open a second doc (which the phase key forbids). Append makes the
        // multi-slice case additive.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "apply", "slice 1: canaries", Some("apply"), false)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "slice 2: url_clicks fix", Some("apply"), true)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "slice 3: segment rename", Some("apply"), true)
            .await
            .unwrap();

        let head = bridge.session_doc_read("s1", "apply").await.unwrap().unwrap();
        // Every slice survives — the staleness in the report came from earlier
        // slices being replaced by later ones.
        assert!(head.body.contains("slice 1: canaries"));
        assert!(head.body.contains("slice 2: url_clicks fix"));
        assert!(head.body.contains("slice 3: segment rename"));
        assert_eq!(head.body.matches("_appended ").count(), 2, "one marker per append");

        // An append supersedes nothing, so it must not archive — otherwise each
        // slice would duplicate the whole accumulated prefix into an archive.
        let archives = bridge.session_doc_search("s1", Some("apply@"), None).await.unwrap();
        assert!(archives.is_empty(), "append must not archive; got {archives:?}");
    }

    #[tokio::test]
    async fn an_untagged_write_to_a_phase_docs_slug_adopts_its_phase() {
        // Round 13, observed live in s-9bbff909: three `apply`-doc appends
        // without `phase` nulled the tag (`phase = excluded.phase`), so
        // `session_doc_search(phase="apply")` returned [] over a written
        // changelog. The write must adopt the existing row's phase, for
        // append AND replace alike — and stay findable by phase.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "apply", "changelog v1", Some("apply"), false)
            .await
            .unwrap();
        // The live failure: an append that omits phase.
        bridge
            .session_doc_write("s1", "apply", "batch 2 landed", None, true)
            .await
            .unwrap();
        let doc = storage
            .session_document_by_slug("s1", "apply")
            .await
            .unwrap()
            .expect("the apply doc exists");
        assert_eq!(doc.phase.as_deref(), Some("apply"), "append kept the tag");
        assert!(doc.body.contains("changelog v1") && doc.body.contains("batch 2 landed"));

        // Replace without phase adopts too (and still archives the old body).
        bridge
            .session_doc_write("s1", "apply", "changelog v2", None, false)
            .await
            .unwrap();
        let doc = storage
            .session_document_by_slug("s1", "apply")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(doc.phase.as_deref(), Some("apply"), "replace kept the tag");

        // The retrieval the reviewer actually ran.
        let found = bridge
            .session_doc_search("s1", None, Some("apply"))
            .await
            .unwrap();
        assert!(
            found.iter().any(|d| d.slug == "apply"),
            "phase-filtered search finds the doc again: {found:?}"
        );

        // A genuinely untagged scratch doc is untouched by the adoption rule.
        bridge
            .session_doc_write("s1", "scratch", "notes", None, false)
            .await
            .unwrap();
        let doc = storage
            .session_document_by_slug("s1", "scratch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(doc.phase, None, "scratch stays untagged");
    }

    #[tokio::test]
    async fn append_to_a_missing_doc_is_just_a_write() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "verify", "first ever", Some("verify"), true)
            .await
            .unwrap();
        let head = bridge.session_doc_read("s1", "verify").await.unwrap().unwrap();
        assert_eq!(head.body, "first ever", "no separator with nothing to separate");
    }

    #[tokio::test]
    async fn replace_still_archives_after_an_append() {
        // Append and replace have to coexist: a slice-appended doc that is then
        // deliberately rewritten must still preserve the accumulated body.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write("s1", "apply", "slice 1", Some("apply"), false)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "slice 2", Some("apply"), true)
            .await
            .unwrap();
        bridge
            .session_doc_write("s1", "apply", "full rewrite", Some("apply"), false)
            .await
            .unwrap();

        let archived = bridge.session_doc_read("s1", "apply@1").await.unwrap();
        let body = archived.expect("the rewrite archives the accumulated body").body;
        assert!(body.contains("slice 1") && body.contains("slice 2"));
        let head = bridge.session_doc_read("s1", "apply").await.unwrap().unwrap();
        assert_eq!(head.body, "full rewrite");
    }

    #[tokio::test]
    async fn same_body_rewrite_and_untagged_docs_do_not_archive() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        // Identical-body rewrite: no archive row.
        bridge.session_doc_write("s1", "plan", "same", Some("plan"), false).await.unwrap();
        bridge.session_doc_write("s1", "plan", "same", Some("plan"), false).await.unwrap();
        assert!(bridge.session_doc_read("s1", "plan@1").await.unwrap().is_none());

        // Untagged (custom) docs archive on replace too (feedback #37): a
        // correction reverted by a later rewrite must stay detectable.
        bridge.session_doc_write("s1", "scratch", "v1", None, false).await.unwrap();
        bridge.session_doc_write("s1", "scratch", "v2", None, false).await.unwrap();
        assert_eq!(
            bridge.session_doc_read("s1", "scratch@1").await.unwrap().map(|d| d.body).as_deref(),
            Some("v1")
        );
        // …at the lower cap, keeping the NEWEST ten: v1..v18 were superseded,
        // so @9..@18 still mean v9..v18. A citation never moves.
        for i in 3..20 {
            bridge.session_doc_write("s1", "scratch", &format!("v{i}"), None, false).await.unwrap();
        }
        let body = |n: u32| {
            let bridge = &bridge;
            async move {
                bridge.session_doc_read("s1", &format!("scratch@{n}")).await.unwrap().map(|d| d.body)
            }
        };
        let missing = bridge.session_doc_read("s1", "scratch@1").await.unwrap_err().to_string();
        assert!(missing.contains("dropped") && missing.contains("scratch@9"), "{missing}");
        assert_eq!(body(9).await.as_deref(), Some("v9"));
        assert_eq!(body(10).await.as_deref(), Some("v10"));
        assert_eq!(body(18).await.as_deref(), Some("v18"));
        assert!(body(19).await.is_none());
    }

    #[tokio::test]
    async fn phase_archive_numbers_survive_the_cap_and_never_fill_a_hole() {
        let b = SignalingBridge::new();
        let s = crate::storage::Storage::memory().await.unwrap();
        b.set_storage(s.clone()).await;
        s.create_session("s1", "test", None).await.unwrap();
        for n in 1..=52 {
            b.session_doc_write("s1", "apply", &format!("v{n}"), Some("apply"), false).await.unwrap();
        }
        assert_eq!(s.session_document_archive_slots("s1","apply").await.unwrap(), (2..=51).collect::<Vec<_>>());
        assert_eq!(b.session_doc_read("s1","apply@2").await.unwrap().unwrap().body, "v2");
        assert!(b.session_doc_delete_custom("s1", "apply@51").await.is_err());
        for append in [false, true] {
            assert!(b.session_doc_write("s1", "apply@51", "other", None, append).await.is_err());
        }
        assert_eq!(b.session_doc_read("s1","apply@51").await.unwrap().unwrap().body, "v51");
        s.upsert_session_document("s1", "name@home@12", "kept", None).await.unwrap();
        b.session_doc_write("s1", "name@home", "first", None, false).await.unwrap();
        let (_, prior) = b.session_doc_write_as("s1", "", "name@home", "next", None, false).await.unwrap();
        assert_eq!(prior.as_deref(), Some("name@home@13"));
    }

    fn own(bytes: usize) -> DocRoom {
        DocRoom { bytes, ..DocRoom::OWN }
    }

    /// A long matching line costs the parts around its matches; `lines` reads
    /// it whole. Positions hold where a letter's lower case has another length.
    #[test]
    fn a_grep_shows_the_parts_of_a_long_line() {
        let entry = |line: &str, needle: &str| grep_line(7, line, needle, usize::MAX).unwrap();
        let line = format!("{}NEEDLE one{}Needle two{}", "a".repeat(1_000), "b".repeat(3_000), "c".repeat(980));
        let shown = entry(&line, "needle");
        assert_eq!((line.len(), &shown["line"], &shown["cut"], &shown["line_bytes"]), (5_000, &serde_json::json!(7), &serde_json::json!(true), &serde_json::json!(5_000)));
        let text = shown["text"].as_str().unwrap();
        assert_eq!(text, format!("{}NEEDLE one{} … {}Needle two{}", "a".repeat(200), "b".repeat(196), "b".repeat(200), "c".repeat(196)));
        assert!(text.len() < 1_000 && shown.get("more_in_line").is_none(), "{shown}");
        let whole = format!("needle{}", "x".repeat(594));
        assert_eq!(entry(&whole, "needle"), serde_json::json!({"line": 7, "text": whole}));

        // 'İ' is two bytes and three in lower case, 'ẞ' three and two.
        for (before, needle, shown) in [("İ", "needle", "NEEDLE"), ("ẞ", "needle", "NEEDLE"), ("é", "i\u{307}n", "İN"), ("é", "ßn", "ẞN")] {
            let line = format!("{}{shown}{}", before.repeat(700), "z".repeat(700));
            let entry = entry(&line, needle);
            let text = entry["text"].as_str().unwrap();
            assert!(text.contains(shown) && text.ends_with(&"z".repeat(200)) && !text.ends_with(&"z".repeat(201)), "{before} {needle}: {text}");
            assert!((200..=203).contains(&text.find(shown).unwrap()), "{before} {needle}: {text}");
        }

        // Far more matches than parts, matches that touch, and an empty one.
        let many = format!("{}hit", "y".repeat(500)).repeat(30);
        let shown = entry(&many, "hit");
        assert_eq!((shown["text"].as_str().unwrap().matches("hit").count(), &shown["more_in_line"]), (10, &serde_json::json!(20)));
        let dense = "a".repeat(100_000);
        for needle in ["a", "", &"a".repeat(50_000)] {
            let shown = entry(&dense, needle);
            assert!((200..=6_000).contains(&shown["text"].as_str().unwrap().len()), "{needle:.3}");
        }
        assert!(grep_line(1, &dense, "b", usize::MAX).is_none());
    }

    /// A controller's part is counted as it is written in the reply: letters
    /// that take six bytes there, and many short lines with their names.
    #[test]
    fn a_controllers_part_stays_inside_its_reply() {
        let part = |body: &str, part: DocPart| doc_part("plan", body, part, DocRoom::CONTROLLER);
        let lines = "\u{1}\u{1}\u{1}\"\n".repeat(30_000);
        for ask in [DocPart { lines: Some("1-"), ..Default::default() }, DocPart { grep: Some(""), ..Default::default() }] {
            let shown = part(&lines, ask).unwrap();
            let expected = if ask.grep.is_some() { 7000..8193 } else { 38_000..41_000 };
            assert!(expected.contains(&shown.to_string().len()), "{}", shown.to_string().len());
            assert!(shown["note"].as_str().is_some(), "{ask:?}");
        }
        let body = format!("# Top\n{}\r\n## Long\n{}\nlast", "é".repeat(10), "\u{1}".repeat(9_000));
        let refused = part(&body, DocPart { lines: Some("4"), ..Default::default() }).unwrap_err().to_string();
        let at = body.find('\u{1}').unwrap();
        assert!(refused.contains("line 4 is 9000 bytes") && refused.ends_with(&format!("offset_bytes {at}")), "{refused}");
        // Under its heading the lines before it still come.
        let shown = part(&body, DocPart { heading: Some("long"), ..Default::default() }).unwrap();
        assert_eq!((&shown["heading"], &shown["lines"], &shown["body"]), (&serde_json::json!("Long"), &serde_json::json!("3-3"), &serde_json::json!("## Long")));
        let shown = part(&body, DocPart { grep: Some("\u{1}"), ..Default::default() }).unwrap();
        assert_eq!(shown["matches"][0]["cut"], serde_json::json!(true));
        assert!(shown.to_string().len() <= 8192);
        let both = part(&body, DocPart { heading: Some("long"), lines: Some("1"), grep: None }).unwrap_err().to_string();
        assert!(both.contains("not both"), "{both}");
        assert!(part(&body, DocPart { heading: Some("nope"), ..Default::default() }).unwrap_err().to_string().contains("Its headings: Top | Long"));
    }

    /// A document of long headings refuses an unknown one in a bounded answer
    /// that counts what it leaves out; a short list stands whole.
    #[test]
    fn a_refused_heading_names_the_others_within_bounds() {
        let refused = |body: &str| doc_part("log", body, DocPart { heading: Some("nope"), ..Default::default() }, DocRoom::CONTROLLER).unwrap_err().to_string();
        let long: Vec<String> = (0..60).map(|n| format!("{n:02} {}", "é".repeat(120))).collect();
        let said = refused(&long.iter().map(|text| format!("## {text}\n")).collect::<String>());
        let list = said.split_once("Its headings: ").unwrap().1;
        let shown: Vec<&str> = list.split(" | ").collect();
        assert!(list.len() <= HEADING_LIST_BYTES + 30, "{}", list.len());
        assert_eq!(shown.last().unwrap(), &format!("… and {} more", 60 - (shown.len() - 1)));
        for (n, text) in shown[..shown.len() - 1].iter().enumerate() {
            assert!(text.len() <= LISTED_HEADING_BYTES && text.starts_with(&format!("{n:02} é")) && text.ends_with('…'), "{text}");
        }
        assert!(refused("# One\n## Two").ends_with("Its headings: One | Two"));
        assert!(refused("prose").ends_with("Its headings: (none)"));
    }

    #[test]
    fn doc_excerpt_greps_and_slices_without_the_whole_body() {
        let body = "one\nTwo alpha\nthree\nfour ALPHA\nfive";
        let g = doc_excerpt(body, Some("alpha"), None).unwrap();
        assert_eq!(g["total_lines"], 5);
        assert_eq!(g["matches"][0]["line"], 2);
        assert_eq!(g["matches"][1]["line"], 4);
        let l = doc_excerpt(body, None, Some("2-3")).unwrap();
        assert_eq!(l["body"], "Two alpha\nthree");
        let both = doc_excerpt(body, Some("alpha"), Some("3-5")).unwrap();
        assert_eq!(both["matches"].as_array().unwrap().len(), 1, "grep runs inside the window");
        assert!(doc_excerpt(body, None, Some("4-2")).is_err());
        assert!(doc_excerpt(body, None, Some("x")).is_err());
        assert!(is_archive_slug("plan@3") && !is_archive_slug("notes@home") && !is_archive_slug("plan"));
    }

    #[tokio::test]
    async fn eyes_phase_doc_rewrite_archives_too() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge.session_doc_write_eyes("s1", "verify", "verdict v1", "eyes", false).await.unwrap();
        bridge.session_doc_write_eyes("s1", "verify", "verdict v2", "eyes", false).await.unwrap();

        let archived = bridge
            .session_doc_read("s1", "verify-eyes@1")
            .await
            .unwrap()
            .expect("superseded eyes verdict archived");
        assert!(archived.body.contains("verdict v1"));
        assert!(archived.phase.is_none(), "archive is untagged");
    }

    /// Round 9: `mode:"append"` reached the reviewer branch and was DROPPED —
    /// `session_doc_write_eyes` took no `append`, archived, and replaced. A
    /// reviewer appending its second slice of findings destroyed the first,
    /// which is precisely the participant the co-located doc exists to serve.
    /// RED before the fix: the second body replaced the first.
    #[tokio::test]
    async fn a_reviewers_append_keeps_the_earlier_findings() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();

        bridge
            .session_doc_write_eyes("s1", "investigate", "E1 the wire is unpinned", "eyes", false)
            .await
            .unwrap();
        bridge
            .session_doc_write_eyes("s1", "investigate", "E2 a stray doc line", "eyes", true)
            .await
            .unwrap();

        let doc = bridge
            .session_doc_read("s1", "investigate-eyes")
            .await
            .unwrap()
            .expect("the review doc exists");
        assert!(doc.body.contains("E1 the wire is unpinned"), "first slice lost: {}", doc.body);
        assert!(doc.body.contains("E2 a stray doc line"), "second slice missing: {}", doc.body);
        assert!(doc.body.contains("_appended "), "no separator: {}", doc.body);
        assert_eq!(doc.body.matches("### Review findings").count(), 1, "one heading, not two");
        assert_eq!(doc.phase.as_deref(), Some("investigate"));
        // An append supersedes nothing — no archive row.
        assert!(bridge.session_doc_read("s1", "investigate-eyes@1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn user_save_keeps_the_displaced_text() {
        let b = SignalingBridge::new();
        let s = crate::storage::Storage::memory().await.unwrap();
        b.set_storage(s.clone()).await;
        s.create_session("s1", "t", None).await.unwrap();
        let id = s.write_session_document("s1", "draft", "agent", None, Some("hands")).await.unwrap();
        let at = s.session_document_by_slug("s1", "draft").await.unwrap().unwrap().updated_at;
        // A duplicate New has no baseline, even if it would save an empty string.
        let kept = b.save_custom_from("s1", "draft", "", None).await.unwrap().unwrap();
        assert_eq!(kept, ("draft@1".into(), Some("hands".into()), at));
        assert_eq!(s.session_document_by_slug("s1", "draft@1").await.unwrap().unwrap().body, "agent");
        assert_eq!(s.session_document_by_slug("s1", "draft").await.unwrap().unwrap().body, "");
        for (n, opened_id, text) in [(2, id, "older"), (3, id + 100, "agent"), (4, id, "agent")] {
            s.write_session_document("s1", "draft", "agent", None, Some("hands")).await.unwrap();
            let at = s.session_document_by_slug("s1", "draft").await.unwrap().unwrap().updated_at;
            let base = Some((opened_id, at, text.into()));
            let kept = b.save_custom_from("s1", "draft", "mine", base).await.unwrap();
            assert_eq!(kept.map(|k| k.0), (n != 4).then(|| format!("draft@{n}")));
            assert_eq!(s.session_document_by_slug("s1", "draft").await.unwrap().unwrap().body, "mine");
        }
    }

    /// Round 12: the user's save/delete of CUSTOM documents. The reserved
    /// names are refused, a phase doc under the slug is neither overwritten
    /// nor deleted, and every real write/delete tells the UI.
    #[tokio::test]
    async fn the_user_saves_and_deletes_custom_documents_only() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.upsert_session_document("s1", "plan", "the plan", Some("plan")).await.unwrap();
        let mut sub = bridge.subscribe();

        // Reserved names.
        for bad in ["", "  ", "plan", "Apply", "notes@3", "plan-eyes", &"x".repeat(65)] {
            assert!(
                bridge.session_doc_save_custom("s1", bad, "body").await.is_err(),
                "`{bad}` must be refused"
            );
        }
        // A phase doc under the slug is not silently converted.
        assert!(bridge.session_doc_save_custom("s1", "plan", "hijack").await.is_err());
        assert_eq!(
            storage.session_document_by_slug("s1", "plan").await.unwrap().unwrap().body,
            "the plan"
        );
        assert!(!matches!(sub.try_recv(), Ok(SignalingEvent::DocChanged { .. })), "refusals emit nothing");

        // Create, then edit, then delete — each a DocChanged.
        bridge.session_doc_save_custom("s1", "checklist", "- [ ] a").await.unwrap();
        assert!(matches!(sub.try_recv(), Ok(SignalingEvent::DocChanged { .. })));
        bridge.session_doc_save_custom("s1", "checklist", "- [x] a").await.unwrap();
        assert!(matches!(sub.try_recv(), Ok(SignalingEvent::DocChanged { .. })));
        let doc = storage.session_document_by_slug("s1", "checklist").await.unwrap().unwrap();
        assert_eq!(doc.body, "- [x] a");
        assert!(doc.phase.is_none(), "a custom doc stays untagged");
        assert!(bridge.session_doc_delete_custom("s1", "checklist").await.unwrap());
        assert!(matches!(sub.try_recv(), Ok(SignalingEvent::DocChanged { .. })));
        assert!(storage.session_document_by_slug("s1", "checklist").await.unwrap().is_none());
        // Deleting again: no-op, no event. Deleting a phase doc: refused.
        assert!(!bridge.session_doc_delete_custom("s1", "checklist").await.unwrap());
        assert!(!matches!(sub.try_recv(), Ok(SignalingEvent::DocChanged { .. })));
        assert!(bridge.session_doc_delete_custom("s1", "plan").await.is_err());
        assert!(storage.session_document_by_slug("s1", "plan").await.unwrap().is_some());
    }

    /// Feedback #254: a restart of bot-hq (a new bridge over the same store)
    /// neither refuses a writer its own document nor lets a replace over what
    /// it has not seen; a close, or a row that does not parse, leaves no view.
    #[tokio::test]
    async fn a_whole_view_outlives_a_restart_and_a_blind_one_does_not_become_whole() {
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();
        storage.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        let restarted = || async {
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            bridge
        };
        let replace = |bridge: Arc<SignalingBridge>, who: &'static str, body: &'static str| async move {
            bridge.session_doc_write_as("s1", who, "notes", body, None, false).await.map_err(|e| e.to_string())
        };
        let live = || async { storage.session_document_by_slug("s1", "notes").await.unwrap().unwrap() };

        replace(restarted().await, "hands", "one").await.unwrap();
        replace(restarted().await, "hands", "two").await.expect("its own document, after a restart");

        // A part read after a restart takes nothing from the stored view.
        let bridge = restarted().await;
        bridge.note_doc_seen_lines("s1", "hands", &live().await, 5, 9).await;
        replace(bridge, "hands", "three").await.expect("a part read does not undo a whole view");

        // The user's save, a peer's write and an own blind append in between.
        restarted().await.session_doc_save_custom("s1", "notes", "three, and mine").await.unwrap();
        let refused = replace(restarted().await, "hands", "four").await.unwrap_err();
        assert!(refused.contains("was changed by the user at ") && refused.contains("the version you last saw whole"), "{refused}");
        restarted().await.session_doc_write_as("s1", "hands", "notes", "more", None, true).await.unwrap();
        let refused = replace(restarted().await, "hands", "four").await.unwrap_err();
        assert!(refused.contains("your own append or edit"), "{refused}");
        assert!(live().await.body.contains("and mine"));

        // Read whole in ranges: stored as a whole view.
        let doc = live().await;
        let bridge = restarted().await;
        bridge.note_doc_seen_lines("s1", "hands", &doc, 1, 2).await;
        bridge.note_doc_seen_lines("s1", "hands", &doc, 3, 99).await;
        replace(restarted().await, "hands", "four").await.expect("read whole before the restart");

        // Another participant has no view of it, and says so truly.
        let refused = replace(restarted().await, "eyes", "five").await.unwrap_err();
        assert!(refused.contains("no record that you have read it whole since"), "{refused}");

        // An unreadable row is no view; a close removes the row.
        storage.set_setting(&doc_seen_key("s1"), "{").await.unwrap();
        let refused = replace(restarted().await, "hands", "five").await.unwrap_err();
        assert!(refused.contains("was last written by you at ") && refused.contains("no record"), "{refused}");
        let bridge = restarted().await;
        bridge.note_doc_seen_whole("s1", "hands", &live().await).await;
        assert!(storage.get_setting(&doc_seen_key("s1")).await.unwrap().is_some());
        bridge.unregister_session("s1").await;
        assert_eq!(storage.get_setting(&doc_seen_key("s1")).await.unwrap(), None);
    }

    /// F10 (plan C4b): what an AGENT writes to a session doc is redacted —
    /// a phase doc, an append, the reviewer's co-doc — while a custom doc the
    /// USER saves is stored exactly as typed, and an agent's append to it
    /// leaves the user's text as written.
    #[tokio::test]
    async fn an_agents_doc_is_redacted_and_the_users_own_text_is_not() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "test", None).await.unwrap();
        let token = format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF");
        let marker = "[redacted: a GitHub access token]";
        let body = |s: &str| {
            let storage = storage.clone();
            let slug = s.to_string();
            async move {
                storage.session_document_by_slug("s1", &slug).await.unwrap().unwrap().body
            }
        };

        bridge
            .session_doc_write("s1", "plan", &format!("run with {token} {}", crate::policy::secret_scan::CANARY_ASSIGNMENT), Some("plan"), false)
            .await
            .unwrap();
        // B4: the assignment canary too, by its key alone.
        assert_eq!(body("plan").await, format!("run with {marker} {}", crate::policy::secret_scan::CANARY_REDACTED));

        bridge
            .session_doc_write_eyes("s1", "plan", &format!("the plan prints {token} {}", crate::policy::secret_scan::CANARY_ASSIGNMENT), "eyes", false)
            .await
            .unwrap();
        let review = body("plan-eyes").await;
        assert!(review.ends_with(&format!("the plan prints {marker} {}", crate::policy::secret_scan::CANARY_REDACTED)), "{review}");
        assert!(!review.contains(&token));

        let typed = format!("my deploy token: {token}");
        bridge.session_doc_save_custom("s1", "notes", &typed).await.unwrap();
        assert_eq!(body("notes").await, typed, "the user's save is verbatim");

        bridge
            .session_doc_write("s1", "notes", &format!("agent adds {token}"), None, true)
            .await
            .unwrap();
        let notes = body("notes").await;
        assert!(notes.starts_with(&typed), "the user's text stays as written: {notes}");
        assert!(notes.ends_with(&format!("agent adds {marker}")), "{notes}");
        assert_eq!(notes.matches(&token).count(), 1, "{notes}");
    }
}
