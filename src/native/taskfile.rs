//! A task's file in the project's library: `tasks/<number>-<name>.md`.
//!
//! The file is the user's and the Driver's: the title, where the task came
//! from, the brief, the decisions, a dated log. bot-hq keeps its own record of
//! the task elsewhere (status, runs, what it did). What ties the two together
//! is the `task:` number in the front matter, never the file's name or its
//! title, so renaming either changes nothing.
//!
//! ```text
//! ---
//! task: 12
//! title: Fix the export button
//! source: GitHub issue 431
//! ---
//!
//! ## Brief
//! ...
//! ## Decisions
//! ...
//! ## Log
//! - 2026-11-10T12:34Z · driver · started
//! ```
//!
//! **Nothing is lost by reading.** Front matter lines this module has no name
//! for, text before the first section, sections it does not know, line
//! endings: all are kept as written, and `parse(text).render() == text` for
//! every file that parses. A change touches only what it names. A section
//! that is added is put in at one place, and what stands before it is given
//! only what it lacks (a line end, a blank line, the closing of a code fence
//! left open): nothing that is there is taken away.
//!
//! **A file that does not parse is never rewritten.** `parse` says why, and
//! the caller shows that instead of guessing.

use std::collections::BTreeMap;
use std::fmt;

/// Why a file under `tasks/` is not a task file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreadable {
    /// The first line is not `---`.
    NoFrontMatter,
    /// No closing `---`.
    UnclosedFrontMatter,
    /// No `task:` line.
    NoNumber,
    /// A `task:` line whose value is not a whole number above zero.
    BadNumber(String),
    /// More than one `task:` line.
    TwoNumbers,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unreadable::NoFrontMatter => write!(f, "the file does not start with a `---` line"),
            Unreadable::UnclosedFrontMatter => write!(f, "the opening `---` has no closing `---`"),
            Unreadable::NoNumber => write!(f, "there is no `task:` line between the `---` lines"),
            Unreadable::BadNumber(value) => {
                write!(f, "`task: {value}` is not a whole number above zero")
            }
            Unreadable::TwoNumbers => write!(f, "there is more than one `task:` line"),
        }
    }
}

impl std::error::Error for Unreadable {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    /// The heading line as written, with its line ending.
    heading: String,
    /// Everything up to the next section, as written.
    body: String,
}

impl Section {
    fn name(&self) -> String {
        self.heading.trim().trim_start_matches('#').trim().trim_end_matches('#').trim().to_lowercase()
    }
}

/// A parsed task file. Every piece is kept as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFile {
    number: i64,
    /// The opening `---` line.
    open: String,
    /// The lines between the two `---` lines.
    front: Vec<String>,
    /// The closing `---` line.
    close: String,
    /// Text between the front matter and the first section.
    preamble: String,
    sections: Vec<Section>,
}

fn is_fence(line: &str) -> bool {
    line.trim_start_matches('\u{feff}').trim_end() == "---"
}

/// An open code fence: its character and how many of it opened the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fence {
    mark: char,
    len: usize,
}

/// The run of three or more fence characters `line` starts with, and what
/// follows the run.
fn fence_run(line: &str) -> Option<(Fence, &str)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = line.chars().take_while(|c| *c == mark).count();
    // Both marks are one byte, so `len` is also where the rest starts.
    (len >= 3).then(|| (Fence { mark, len }, &line[len..]))
}

/// Follow code fences across `line`. A run of three or more opens a block.
/// Only a run of the same character, at least as long as the opener and with
/// nothing after it, closes it: a longer block can show a shorter one.
fn step_fence(fence: &mut Option<Fence>, line: &str) {
    let Some((run, rest)) = fence_run(line) else {
        return;
    };
    match *fence {
        None => *fence = Some(run),
        Some(open) if run.mark == open.mark && run.len >= open.len && rest.trim().is_empty() => *fence = None,
        Some(_) => {}
    }
}

/// A line that starts a section when it is outside a code fence.
fn is_section_heading(line: &str) -> bool {
    line.starts_with("## ")
}

/// `key: value` of a front matter line, both trimmed. A pair of quotes around
/// the value is not part of it.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.trim_end_matches(['\n', '\r']).split_once(':')?;
    let value = value.trim();
    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .filter(|_| value.len() >= 2);
    Some((key.trim(), unquoted.unwrap_or(value)))
}

/// Whether a front matter line is the `key:` line, in any letter case.
fn is_key(line: &str, key: &str) -> bool {
    key_value(line).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))
}

/// Any text as one line: line breaks and runs of blanks become single spaces.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl TaskFile {
    /// A new task file in the layout this module writes. `number` is above zero.
    pub fn new(number: i64, title: &str, source: Option<&str>, brief: &str) -> Self {
        debug_assert!(number > 0, "a task number is above zero");
        let mut front = vec![format!("task: {number}\n"), format!("title: {}\n", one_line(title))];
        if let Some(source) = source.map(one_line).filter(|s| !s.is_empty()) {
            front.push(format!("source: {source}\n"));
        }
        let mut task = Self {
            number,
            open: "---\n".into(),
            front,
            close: "---\n".into(),
            preamble: "\n".into(),
            sections: vec![
                Section { heading: "## Brief\n".into(), body: String::new() },
                Section { heading: "## Decisions\n".into(), body: "\n".into() },
                Section { heading: "## Log\n".into(), body: String::new() },
            ],
        };
        task.sections[0].body = task.body_for(brief, false);
        task
    }

    pub fn parse(text: &str) -> Result<Self, Unreadable> {
        let mut lines = text.split_inclusive('\n');
        let open = lines.next().filter(|line| is_fence(line)).ok_or(Unreadable::NoFrontMatter)?;
        let mut front = Vec::new();
        let mut close = None;
        for line in lines.by_ref() {
            if is_fence(line) {
                close = Some(line);
                break;
            }
            front.push(line.to_string());
        }
        let close = close.ok_or(Unreadable::UnclosedFrontMatter)?;

        let mut numbers = front.iter().filter(|line| is_key(line, "task")).filter_map(|line| key_value(line));
        let (_, value) = numbers.next().ok_or(Unreadable::NoNumber)?;
        if numbers.next().is_some() {
            return Err(Unreadable::TwoNumbers);
        }
        let number = value
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| Unreadable::BadNumber(value.to_string()))?;

        let mut preamble = String::new();
        let mut sections: Vec<Section> = Vec::new();
        let mut fence = None;
        for line in lines {
            let heading = fence.is_none() && is_section_heading(line);
            step_fence(&mut fence, line);
            if heading {
                sections.push(Section { heading: line.to_string(), body: String::new() });
            } else if let Some(section) = sections.last_mut() {
                section.body.push_str(line);
            } else {
                preamble.push_str(line);
            }
        }
        Ok(Self { number, open: open.to_string(), front, close: close.to_string(), preamble, sections })
    }

    /// The file's text. For an unchanged file this is what was parsed, byte
    /// for byte.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.open);
        self.front.iter().for_each(|line| out.push_str(line));
        out.push_str(&self.close);
        out.push_str(&self.preamble);
        for section in &self.sections {
            out.push_str(&section.heading);
            out.push_str(&section.body);
        }
        out
    }

    /// The task's identity.
    pub fn number(&self) -> i64 {
        self.number
    }

    fn front_value(&self, key: &str) -> Option<&str> {
        self.front.iter().find(|line| is_key(line, key)).and_then(|line| key_value(line)).map(|(_, value)| value)
    }

    /// The `title:` line's value; empty when there is none.
    pub fn title(&self) -> &str {
        self.front_value("title").unwrap_or("")
    }

    /// The front matter line of `key` as it is written, and the place of its
    /// value in it, without the quotes around it.
    pub fn line_of(&self, key: &str) -> Option<(&str, std::ops::Range<usize>)> {
        let line = self.front.iter().find(|line| is_key(line, key))?;
        let (_, value) = key_value(line)?;
        // The value is a part of the line.
        let start = value.as_ptr() as usize - line.as_ptr() as usize;
        Some((line, start..start + value.len()))
    }

    /// The `source:` line's value: where the task came from.
    pub fn source(&self) -> Option<&str> {
        self.front_value("source").filter(|value| !value.is_empty())
    }

    fn position(&self, name: &str) -> Option<usize> {
        let wanted = name.trim().to_lowercase();
        self.sections.iter().position(|section| section.name() == wanted)
    }

    /// The text under `## <name>` (any letter case), trimmed. Empty when the
    /// section is missing or blank.
    pub fn section(&self, name: &str) -> &str {
        self.position(name).map(|at| self.sections[at].body.trim()).unwrap_or("")
    }

    pub fn brief(&self) -> &str {
        self.section("Brief")
    }

    pub fn decisions(&self) -> &str {
        self.section("Decisions")
    }

    pub fn log(&self) -> &str {
        self.section("Log")
    }

    /// The names of the sections, in the file's order, as written.
    pub fn section_names(&self) -> Vec<String> {
        self.sections
            .iter()
            .map(|s| s.heading.trim().trim_start_matches('#').trim().trim_end_matches('#').trim().to_string())
            .collect()
    }

    /// The file's own line ending, for lines this module adds.
    fn eol(&self) -> &'static str {
        if self.open.ends_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn set_front(&mut self, key: &str, value: &str) {
        let value = one_line(value);
        match self.front.iter().position(|line| is_key(line, key)) {
            Some(at) => {
                // The key keeps the spelling it was written with.
                let line = &self.front[at];
                let written = line.split_once(':').map_or(key, |(k, _)| k).to_string();
                let ending = line[line.trim_end_matches(['\n', '\r']).len()..].to_string();
                self.front[at] = format!("{written}: {value}{ending}");
            }
            None => {
                let after_number =
                    self.front.iter().position(|line| is_key(line, "task")).map_or(self.front.len(), |at| at + 1);
                self.front.insert(after_number, format!("{key}: {value}{}", self.eol()));
            }
        }
    }

    /// Change the `title:` line, or add one. Nothing else moves.
    pub fn set_title(&mut self, title: &str) {
        self.set_front("title", title);
    }

    /// Change the `source:` line, or add one. Nothing else moves.
    pub fn set_source(&mut self, source: &str) {
        self.set_front("source", source);
    }

    /// A section's body holding `text`: a blank line, the text, and a blank
    /// line before the next section. The text keeps the file's line endings,
    /// cannot start a section of its own (a `## ` line gets one more `#`), and
    /// cannot leave a code fence open over what follows.
    fn body_for(&self, text: &str, last: bool) -> String {
        let eol = self.eol();
        let mut fence = None;
        let mut lines = Vec::new();
        for line in text.trim().lines() {
            let heading = fence.is_none() && is_section_heading(line);
            step_fence(&mut fence, line);
            lines.push(if heading { format!("#{line}") } else { line.to_string() });
        }
        if let Some(open) = fence {
            lines.push(open.mark.to_string().repeat(open.len));
        }
        match (lines.is_empty(), last) {
            (true, true) => String::new(),
            (true, false) => eol.to_string(),
            (false, true) => format!("{eol}{}{eol}", lines.join(eol)),
            (false, false) => format!("{eol}{}{eol}{eol}", lines.join(eol)),
        }
    }

    /// Make room for a section before section `at`: what comes before it
    /// is given what it lacks to end with a blank line, after the closing of
    /// a code fence it left open. Nothing that is there is taken away or
    /// changed: blanks at a line's end and blank lines stay as they are.
    fn make_room_before(&mut self, at: usize) {
        let eol = self.eol();
        let mut fence = None;
        let before = self.preamble.lines().chain(self.sections[..at].iter().flat_map(|s| s.body.lines()));
        before.for_each(|line| step_fence(&mut fence, line));
        let closing = fence.map(|open| open.mark.to_string().repeat(open.len));

        let spaced = |piece: &str| {
            let mut content = piece.to_string();
            if let Some(closing) = &closing {
                if !content.is_empty() && !content.ends_with('\n') {
                    content.push_str(eol);
                }
                content.push_str(closing);
                content.push_str(eol);
            }
            // Nothing there: the line above (a heading, or the front matter's end) gets its blank line.
            if content.is_empty() {
                return eol.to_string();
            }
            if !content.ends_with('\n') {
                content.push_str(eol);
            }
            let ended = content.strip_suffix('\n').unwrap_or(&content);
            let ended = ended.strip_suffix('\r').unwrap_or(ended);
            let last_line_is_blank = ended.rsplit('\n').next().unwrap_or_default().trim().is_empty();
            if !last_line_is_blank {
                content.push_str(eol);
            }
            content
        };
        match at.checked_sub(1) {
            Some(previous) => {
                if !self.sections[previous].heading.ends_with('\n') {
                    self.sections[previous].heading.push_str(eol);
                }
                self.sections[previous].body = spaced(&self.sections[previous].body);
            }
            None => {
                if !self.close.ends_with('\n') {
                    self.close.push_str(eol);
                }
                self.preamble = spaced(&self.preamble);
            }
        }
    }

    /// The index of section `name`, added when missing: before the log, which
    /// stays last, or at the end.
    fn section_at(&mut self, name: &str) -> usize {
        if let Some(at) = self.position(name) {
            return at;
        }
        let at = self.position("log").unwrap_or(self.sections.len());
        self.make_room_before(at);
        let heading = format!("## {}{}", one_line(name), self.eol());
        self.sections.insert(at, Section { heading, body: String::new() });
        at
    }

    /// Replace the text under `## <name>`, adding the section when it is
    /// missing (before the log, which stays last). Nothing else moves.
    pub fn set_section(&mut self, name: &str, text: &str) {
        let eol = self.eol();
        let at = self.section_at(name);
        let last = at + 1 == self.sections.len();
        if !self.sections[at].heading.ends_with('\n') {
            self.sections[at].heading.push_str(eol);
        }
        self.sections[at].body = self.body_for(text, last);
    }

    /// Add one line at the end of the log: `- <when> · <who> · <what>`.
    /// `what` is flattened to a single line. Nothing outside the log moves.
    pub fn append_log(&mut self, when: &str, who: &str, what: &str) {
        let eol = self.eol();
        let line = format!("- {} · {} · {}", one_line(when), one_line(who), one_line(what));
        let at = self.section_at("Log");
        let last = at + 1 == self.sections.len();
        let section = &mut self.sections[at];
        if !section.heading.ends_with('\n') {
            section.heading.push_str(eol);
        }
        let written = section.body.trim_end();
        let mut body = if written.is_empty() { eol.to_string() } else { format!("{written}{eol}") };
        body.push_str(&line);
        body.push_str(eol);
        if !last {
            body.push_str(eol);
        }
        section.body = body;
    }
}

/// The time as a log line shows it: UTC, to the minute.
pub fn log_stamp() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%MZ").to_string()
}

/// Where a new task's file goes: `tasks/012-fix-the-export-button.md`. Only a
/// suggestion for new files; an existing file is found by its number.
pub fn suggested_path(number: i64, title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(48); // ASCII only, so every index is a character boundary
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "task" } else { slug };
    format!("tasks/{number:03}-{slug}.md")
}

/// The files under `tasks/`, sorted out by the number each one carries.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Indexed {
    /// Task number → (the file's path, the parsed file), for every number
    /// exactly one file carries.
    pub tasks: BTreeMap<i64, (String, TaskFile)>,
    /// Numbers more than one file carries, each with every such file in path
    /// order. None of them is in `tasks`: which file is the task is for the
    /// user to settle, and until then the task has no brief to run from.
    pub claimed_twice: BTreeMap<i64, Vec<String>>,
    /// Files that are not usable task files, each with the reason.
    pub problems: Vec<(String, String)>,
}

/// Sort `(path, text)` pairs by the task number each file carries.
pub fn index(files: impl IntoIterator<Item = (String, String)>) -> Indexed {
    let mut files: Vec<(String, String)> = files.into_iter().collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Indexed::default();
    for (path, text) in files {
        let task = match TaskFile::parse(&text) {
            Ok(task) => task,
            Err(why) => {
                out.problems.push((path, format!("not a task file: {why}")));
                continue;
            }
        };
        let number = task.number();
        if let Some(claimants) = out.claimed_twice.get_mut(&number) {
            claimants.push(path);
        } else if let Some((holder, _)) = out.tasks.remove(&number) {
            out.claimed_twice.insert(number, vec![holder, path]);
        } else {
            out.tasks.insert(number, (path, task));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANONICAL: &str = "---\ntask: 12\ntitle: Fix the export button\nsource: GitHub issue 431\n---\n\n## Brief\n\nMake the export button download a CSV.\n\nDone means: the file opens in a spreadsheet.\n\n## Decisions\n\n- Keep the old endpoint.\n\n## Log\n\n- 2026-11-10T09:00Z · you · agreed\n";

    #[test]
    fn what_is_parsed_is_rendered_byte_for_byte() {
        let texts = [
            CANONICAL.to_string(),
            // Windows line endings.
            CANONICAL.replace('\n', "\r\n"),
            // No final newline.
            CANONICAL.trim_end().to_string(),
            // Lines and sections this module has no name for, and text before
            // the first section.
            "---\nowner: someone\ntask: 3\nnot a key line\ntitle:   Spaced   \n---\nA note before any section.\n\n## Risks\n\nNone yet.\n\n## Brief\nShort.\n## Log\n".to_string(),
            // Only a front matter.
            "---\ntask: 1\n---\n".to_string(),
            "---\ntask: 1\n---".to_string(),
            // Blank lines in odd places.
            "---\ntask: 7\n\n---\n\n\n\n## Brief\n\n\n\ntext\n\n\n".to_string(),
            // A heading inside a code fence is text.
            "---\ntask: 8\n---\n\n## Brief\n\n```md\n## not a section\n```\n\n~~~\n## nor this\n~~~\n\n## Log\n".to_string(),
        ];
        for text in texts {
            let task = TaskFile::parse(&text).unwrap_or_else(|e| panic!("{e}: {text:?}"));
            assert_eq!(task.render(), text);
        }
    }

    #[test]
    fn the_number_in_the_front_matter_is_the_identity() {
        let task = TaskFile::parse(CANONICAL).unwrap();
        assert_eq!(task.number(), 12);
        assert_eq!(task.title(), "Fix the export button");
        assert_eq!(task.source(), Some("GitHub issue 431"));

        // A title may hold a colon; a missing title or source is simply absent.
        let task = TaskFile::parse("---\ntask: 4\ntitle: Fix: the thing: again\n---\n").unwrap();
        assert_eq!(task.title(), "Fix: the thing: again");
        assert_eq!(task.source(), None);
        assert_eq!(TaskFile::parse("---\ntask: 4\n---\n").unwrap().title(), "");
        // Spaces around the number are fine.
        assert_eq!(TaskFile::parse("---\ntask:   41  \n---\n").unwrap().number(), 41);

        // Written by hand: keys in any letter case, a value in quotes.
        let mut task = TaskFile::parse("---\nTask: 6\nTITLE: \"Quoted: yes\"\nSource: 'a note'\n---\n").unwrap();
        assert_eq!((task.number(), task.title(), task.source()), (6, "Quoted: yes", Some("a note")));
        assert_eq!(TaskFile::parse("---\ntask: 6\ntitle: \"\n---\n").unwrap().title(), "\"", "one quote is just a character");
        task.set_title("Plain");
        assert_eq!(task.render(), "---\nTask: 6\nTITLE: Plain\nSource: 'a note'\n---\n", "the key keeps its spelling");
    }

    #[test]
    fn a_file_without_a_usable_number_is_refused_with_the_reason() {
        let cases = [
            ("## Brief\nno front matter\n", Unreadable::NoFrontMatter),
            ("", Unreadable::NoFrontMatter),
            ("---\ntask: 3\ntitle: never closed\n\n## Brief\n", Unreadable::UnclosedFrontMatter),
            ("---\ntitle: no number\n---\n", Unreadable::NoNumber),
            ("---\ntask: twelve\n---\n", Unreadable::BadNumber("twelve".into())),
            ("---\ntask: 0\n---\n", Unreadable::BadNumber("0".into())),
            ("---\ntask: -3\n---\n", Unreadable::BadNumber("-3".into())),
            ("---\ntask: 1.5\n---\n", Unreadable::BadNumber("1.5".into())),
            ("---\ntask:\n---\n", Unreadable::BadNumber("".into())),
            ("---\ntask: 1\ntask: 2\n---\n", Unreadable::TwoNumbers),
            ("---\ntask: 1\nTASK: 1\n---\n", Unreadable::TwoNumbers),
        ];
        for (text, why) in cases {
            assert_eq!(TaskFile::parse(text), Err(why.clone()), "{text:?}");
            assert!(!why.to_string().is_empty());
        }
    }

    #[test]
    fn sections_are_found_by_name_in_any_case_and_order() {
        let task = TaskFile::parse(CANONICAL).unwrap();
        assert_eq!(task.brief(), "Make the export button download a CSV.\n\nDone means: the file opens in a spreadsheet.");
        assert_eq!(task.decisions(), "- Keep the old endpoint.");
        assert_eq!(task.log(), "- 2026-11-10T09:00Z · you · agreed");
        assert_eq!(task.section_names(), ["Brief", "Decisions", "Log"]);

        let task = TaskFile::parse("---\ntask: 2\n---\n## LOG\n- x\n## Notes ##\nmine\n## brief\nb\n").unwrap();
        assert_eq!(task.log(), "- x");
        assert_eq!(task.brief(), "b");
        assert_eq!(task.section("notes"), "mine");
        assert_eq!(task.decisions(), "", "a missing section reads as empty");
        assert_eq!(task.section_names(), ["LOG", "Notes", "brief"]);
    }

    #[test]
    fn a_heading_inside_a_code_fence_is_not_a_section() {
        let text = "---\ntask: 8\n---\n\n## Brief\n\n```md\n## not a section\n```\n\n## Log\n";
        let task = TaskFile::parse(text).unwrap();
        assert_eq!(task.section_names(), ["Brief", "Log"]);
        assert!(task.brief().contains("## not a section"));
        // A deeper heading is part of its section too.
        let task = TaskFile::parse("---\ntask: 8\n---\n## Brief\n### Goal\ng\n").unwrap();
        assert_eq!(task.brief(), "### Goal\ng");
    }

    #[test]
    fn a_longer_fence_is_closed_only_by_one_as_long() {
        // A four-backtick block showing a three-backtick example with a
        // `## Log` in it. None of that is the task's log. (Read with "any run
        // of the same character closes", the inner fence ends the block and
        // the example's `## Log` becomes the first log.)
        let text = "---\ntask: 9\n---\n\n## Brief\n\n````md\n```md\n## Log\n- an example entry\n```\n````\n\n## Log\n\n- real\n\n## Notes\n\nkept\n";
        let mut task = TaskFile::parse(text).unwrap();
        assert_eq!(task.section_names(), ["Brief", "Log", "Notes"]);
        assert_eq!(task.log(), "- real");
        assert!(task.brief().contains("- an example entry"));

        task.append_log("T", "you", "added");
        assert_eq!(task.render(), text.replace("- real\n", "- real\n- T · you · added\n"));
        let reread = TaskFile::parse(&task.render()).unwrap();
        assert_eq!(reread.section_names(), ["Brief", "Log", "Notes"]);
        assert_eq!(reread.section("Notes"), "kept");

        // A fence line with text after it opens a block; it never closes one.
        let text = "---\ntask: 9\n---\n\n## Brief\n\n```\n```python\n## still code\n```\n\n## Log\n";
        assert_eq!(TaskFile::parse(text).unwrap().section_names(), ["Brief", "Log"]);
        // Tildes do not close backticks, and the other way round.
        let text = "---\ntask: 9\n---\n\n## Brief\n\n~~~\n```\n## still code\n~~~\n\n## Log\n";
        assert_eq!(TaskFile::parse(text).unwrap().section_names(), ["Brief", "Log"]);

        // An open four-backtick block in text given to a section is closed
        // with four, so the sections after it stay sections.
        let mut task = TaskFile::parse("---\ntask: 9\n---\n\n## Brief\n\nb\n\n## Log\n\n- a\n").unwrap();
        task.set_section("Brief", "````\n```\ninner\n```\n## Log");
        assert_eq!(task.brief(), "````\n```\ninner\n```\n## Log\n````");
        let reread = TaskFile::parse(&task.render()).unwrap();
        assert_eq!((reread.section_names(), reread.log()), (vec!["Brief".to_string(), "Log".to_string()], "- a"));

        // And one the user left open in the file is closed the same way
        // before a section is added after it.
        let mut task = TaskFile::parse("---\ntask: 9\n---\n\n## Brief\n\n````\n```\nopen\n").unwrap();
        task.append_log("T", "you", "first");
        assert_eq!(task.render(), "---\ntask: 9\n---\n\n## Brief\n\n````\n```\nopen\n````\n\n## Log\n\n- T · you · first\n");
    }

    #[test]
    fn a_log_line_goes_at_the_end_of_the_log_and_nothing_else_moves() {
        // The log is last.
        let mut task = TaskFile::parse(CANONICAL).unwrap();
        task.append_log("2026-11-10T12:34Z", "driver", "started the run");
        assert_eq!(task.render(), format!("{CANONICAL}- 2026-11-10T12:34Z · driver · started the run\n"));

        // The log is in the middle: one blank line stays before the next section.
        let text = "---\ntask: 5\n---\n\n## Log\n\n- a\n\n## Notes\n\nkeep me\n";
        let mut task = TaskFile::parse(text).unwrap();
        task.append_log("T", "you", "b");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Log\n\n- a\n- T · you · b\n\n## Notes\n\nkeep me\n");

        // The log is empty.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Log\n").unwrap();
        task.append_log("T", "you", "first");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Log\n\n- T · you · first\n");

        // There is no log yet, and the file has no final newline.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb").unwrap();
        task.append_log("T", "you", "first");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Log\n\n- T · you · first\n");

        // Only a front matter.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n").unwrap();
        task.append_log("T", "you", "first");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Log\n\n- T · you · first\n");

        // The log's heading is the file's last line, with no line ending.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Log").unwrap();
        task.append_log("T", "you", "first");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Log\n\n- T · you · first\n");

        // A code fence the user left open: closed first, so the log is found
        // again and the next line joins it instead of starting another log.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\n```\nunclosed\n").unwrap();
        task.append_log("T", "you", "first");
        let mut again = TaskFile::parse(&task.render()).unwrap();
        assert_eq!(again.section_names(), ["Brief", "Log"]);
        again.append_log("T", "you", "second");
        assert_eq!(again.render(), "---\ntask: 5\n---\n\n## Brief\n\n```\nunclosed\n```\n\n## Log\n\n- T · you · first\n- T · you · second\n");

        // The file's own line endings are kept.
        let mut task = TaskFile::parse("---\r\ntask: 5\r\n---\r\n\r\n## Log\r\n\r\n- a\r\n").unwrap();
        task.append_log("T", "you", "b");
        assert_eq!(task.render(), "---\r\ntask: 5\r\n---\r\n\r\n## Log\r\n\r\n- a\r\n- T · you · b\r\n");
    }

    #[test]
    fn a_log_line_is_one_line() {
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Log\n").unwrap();
        task.append_log("T", "driver", "  first line\nsecond line\r\n\n## Decisions\nthird  ");
        assert_eq!(task.log(), "- T · driver · first line second line ## Decisions third");
        assert_eq!(task.section_names(), ["Log"], "a log entry cannot start a section");
    }

    #[test]
    fn title_and_source_change_only_their_own_lines() {
        let mut task = TaskFile::parse(CANONICAL).unwrap();
        task.set_title("Export: download a CSV\nplease");
        task.set_source("you, 2026-11-10");
        assert_eq!(
            task.render(),
            CANONICAL
                .replace("title: Fix the export button", "title: Export: download a CSV please")
                .replace("source: GitHub issue 431", "source: you, 2026-11-10")
        );
        assert_eq!(task.number(), 12);

        // Missing lines are added after the number; a title cannot smuggle in a key.
        let mut task = TaskFile::parse("---\nowner: x\ntask: 9\n---\nbody\n").unwrap();
        task.set_source("s");
        task.set_title("t\ntask: 99");
        assert_eq!(task.render(), "---\nowner: x\ntask: 9\ntitle: t task: 99\nsource: s\n---\nbody\n");
        assert_eq!(TaskFile::parse(&task.render()).unwrap().number(), 9);
    }

    #[test]
    fn a_section_is_replaced_or_added_before_the_log() {
        let mut task = TaskFile::parse(CANONICAL).unwrap();
        task.set_section("decisions", "- Use the new endpoint.\n- Ship behind a flag.\n\n");
        assert_eq!(
            task.render(),
            CANONICAL.replace("- Keep the old endpoint.", "- Use the new endpoint.\n- Ship behind a flag.")
        );

        // Added: before the log, which stays last.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Log\n\n- a\n").unwrap();
        task.set_section("Decisions", "d");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Decisions\n\nd\n\n## Log\n\n- a\n");

        // Added at the end when there is no log; emptied when the text is blank.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb").unwrap();
        task.set_section("Decisions", "d");
        task.set_section("brief", "  ");
        assert_eq!(task.render(), "---\ntask: 5\n---\n\n## Brief\n\n## Decisions\n\nd\n");

        // The text cannot start a section of its own.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb\n").unwrap();
        task.set_section("Brief", "goal\n## Log\n- forged\n");
        assert_eq!(task.section_names(), ["Brief"]);
        assert_eq!(TaskFile::parse(&task.render()).unwrap().section_names(), ["Brief"]);
        assert_eq!(task.brief(), "goal\n### Log\n- forged");

        // Nor leave a code fence open over the sections that follow; a `## `
        // line inside a fence is left alone.
        let mut task = TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nb\n\n## Log\n\n- a\n").unwrap();
        task.set_section("Brief", "run:\n```sh\n## a comment\nmake");
        assert_eq!(task.brief(), "run:\n```sh\n## a comment\nmake\n```");
        let reread = TaskFile::parse(&task.render()).unwrap();
        assert_eq!(reread.section_names(), ["Brief", "Log"]);
        assert_eq!(reread.log(), "- a");
    }

    /// `after` is `before` with one piece put in at one place: every byte
    /// `before` had is still there, in its order.
    fn put_in_at_one_place(before: &str, after: &str) -> bool {
        let (before, after) = (before.as_bytes(), after.as_bytes());
        let head = before.iter().zip(after).take_while(|(a, b)| a == b).count();
        let tail = before[head..].iter().rev().zip(after[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        after.len() > before.len() && head + tail == before.len()
    }

    /// A section that is added moves nothing that is there (EYES-2's
    /// `61ce0ee5`): the blanks at a line's end, the blank lines and the line
    /// ends before it stay as they are, and what is added stands in one
    /// place. What goes before the new heading is only what it needs to
    /// stand on a line of its own after a blank one, and the closing of a
    /// code fence that was left open.
    #[test]
    fn a_section_that_is_added_moves_nothing_that_is_there() {
        for before in [
            // Blanks at the end of a line, and more blank lines than one.
            "---\ntask: 5\n---\n\n## Brief\n\nb  \n\n\n\n## Log\n\n- a\n",
            // No blank line before the log.
            "---\ntask: 5\n---\n\n## Brief\n\nb\n## Log\n\n- a\n",
            // No log, and blanks at the end of the last line.
            "---\ntask: 5\n---\n\n## Brief\n\nb\t \n",
            "---\ntask: 5\n---\n\n## Brief\n\nb   ",
            // A blank line of blanks only.
            "---\ntask: 5\n---\n\n## Brief\n\nb\n   \n## Log\n",
            // The file's own line ends.
            "---\r\ntask: 5\r\n---\r\n\r\n## Brief\r\n\r\nb \r\n\r\n\r\n## Log\r\n",
            // A code fence left open, with blank lines after it.
            "---\ntask: 5\n---\n\n## Brief\n\n```\nopen  \n\n\n## Log\n\n- a\n",
            // No section at all, and text before any.
            "---\ntask: 5\n---\nno blank line, then blanks   \n\n\n",
        ] {
            let mut task = TaskFile::parse(before).unwrap();
            task.set_section("Decisions", "- d");
            let after = task.render();
            assert!(put_in_at_one_place(before, &after), "something that was there moved:\n{before:?}\n{after:?}");
            let reread = TaskFile::parse(&after).unwrap();
            assert_eq!(reread.decisions(), "- d", "{after:?}");
            assert_eq!(reread.section_names().iter().filter(|name| name.as_str() == "Decisions").count(), 1, "{after:?}");
            // The new heading stands after a blank line.
            let at = after.find("## Decisions").unwrap();
            let above: Vec<&str> = after[..at].lines().collect();
            assert!(above.last().is_some_and(|line| line.trim().is_empty()), "no blank line above the new section: {after:?}");
        }
        // A log that is added, the same.
        for before in ["---\ntask: 5\n---\n\n## Brief\n\nb  \n\n\n", "---\ntask: 5\n---\n\n## Brief\n\nb \t", "---\ntask: 5\n---\n\n## Brief\n\n```\nopen\n\n"] {
            let mut task = TaskFile::parse(before).unwrap();
            task.append_log("T", "you", "first");
            let after = task.render();
            assert!(put_in_at_one_place(before, &after), "something that was there moved:\n{before:?}\n{after:?}");
            assert_eq!(TaskFile::parse(&after).unwrap().log(), "- T · you · first");
        }
    }

    #[test]
    fn a_new_task_file_has_the_usual_layout() {
        let task = TaskFile::new(12, "Fix the export button", Some("GitHub issue 431"), "Make it download a CSV.\n");
        let text = "---\ntask: 12\ntitle: Fix the export button\nsource: GitHub issue 431\n---\n\n## Brief\n\nMake it download a CSV.\n\n## Decisions\n\n## Log\n";
        assert_eq!(task.render(), text);
        assert_eq!(TaskFile::parse(text).unwrap(), task);

        let task = TaskFile::new(3, "No source\nyet", None, "");
        assert_eq!(task.render(), "---\ntask: 3\ntitle: No source yet\n---\n\n## Brief\n\n## Decisions\n\n## Log\n");
    }

    #[test]
    fn a_new_file_gets_a_readable_name() {
        assert_eq!(suggested_path(12, "Fix the export button"), "tasks/012-fix-the-export-button.md");
        assert_eq!(suggested_path(7, "  Añadir: CSV / Excel!!  "), "tasks/007-a-adir-csv-excel.md");
        assert_eq!(suggested_path(1234, ""), "tasks/1234-task.md");
        assert_eq!(suggested_path(5, "../../etc/passwd"), "tasks/005-etc-passwd.md");
        let long = suggested_path(5, &"word ".repeat(40));
        assert!(long.len() <= "tasks/005-".len() + 48 + ".md".len(), "{long}");
        assert!(!long.contains("-.md"), "{long}");
    }

    #[test]
    fn a_renamed_file_keeps_its_task_and_a_number_is_held_by_one_file() {
        let one = "---\ntask: 1\ntitle: One\n---\n".to_string();
        let two = "---\ntask: 2\ntitle: Two\n---\n".to_string();

        let before = index([("tasks/001-one.md".to_string(), one.clone()), ("tasks/002-two.md".to_string(), two.clone())]);
        assert!(before.problems.is_empty());
        assert_eq!(before.tasks[&1].0, "tasks/001-one.md");

        // Renamed, retitled and out of order: still task 1.
        let renamed = one.replace("title: One", "title: Something else");
        let after = index([("tasks/002-two.md".to_string(), two.clone()), ("tasks/zz-renamed.md".to_string(), renamed)]);
        assert!(after.problems.is_empty());
        assert_eq!(after.tasks[&1].0, "tasks/zz-renamed.md");
        assert_eq!(after.tasks[&1].1.title(), "Something else");
        assert_eq!(after.tasks.keys().copied().collect::<Vec<_>>(), [1, 2]);

        // A copy claiming the same number, and a file that is not a task file.
        // Neither claimant holds the number: which one is the task is the
        // user's call, never the order of two file names.
        let mixed = index([
            ("tasks/b-copy.md".to_string(), one.clone()),
            ("tasks/a-original.md".to_string(), one),
            ("tasks/002-two.md".to_string(), two),
            ("tasks/notes.md".to_string(), "just notes\n".to_string()),
        ]);
        assert!(!mixed.tasks.contains_key(&1), "a number two files claim was given to one of them");
        assert_eq!(mixed.claimed_twice[&1], ["tasks/a-original.md", "tasks/b-copy.md"]);
        assert_eq!(mixed.tasks.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(mixed.problems.len(), 1);
        assert!(mixed.problems.iter().any(|(path, why)| path == "tasks/notes.md" && why.contains("---")));

        // Three claimants are still one entry.
        let three = "---\ntask: 4\n---\n".to_string();
        let found = index([("c.md".to_string(), three.clone()), ("a.md".to_string(), three.clone()), ("b.md".to_string(), three)]);
        assert!(found.tasks.is_empty());
        assert_eq!(found.claimed_twice[&4], ["a.md", "b.md", "c.md"]);
    }

    #[test]
    fn the_log_stamp_is_utc_to_the_minute() {
        let stamp = log_stamp();
        assert_eq!(stamp.len(), "2026-11-10T12:34Z".len(), "{stamp}");
        assert!(stamp.ends_with('Z'));
    }
}
