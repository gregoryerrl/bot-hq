//! A session's transcript: the file Claude Code itself keeps of a session, one
//! JSON object per line, added to while the session runs.
//!
//! bot-hq never writes it. It reads it for four things:
//! - **the receipt of a follow-up**: Claude Code's own record that a message
//!   bot-hq handed over entered the session;
//! - **the end of a turn**;
//! - **what the session last said**, and whether it is asking something;
//! - **what the session runs on**: the model its newest reply that the API
//!   answered names, and the session's effort beside it (2.1.334: a reply's
//!   `message.model` and `effort`). A model id and an effort word, each
//!   only in its plain shape, and the reply's time: nothing of the text.
//!
//! **What counts as a receipt.** Not a tag somewhere in the text: a
//! follow-up's text also sits in rows that only record a hook's output or a
//! request to the model, and anybody can type the hook's words into a
//! session. A receipt is told by the shape Claude Code gave the row. It is a
//! row of type `user`, of the run's own session, in the session's main line,
//! whose message is the user's side (`role`) with its text as a plain
//! string, and:
//! - for a message that went out at a turn's end, the row Claude Code writes
//!   for a `Stop` hook's reason: marked as Claude Code's own (`isMeta`), it
//!   begins `Stop hook feedback:` and holds the message's mark
//!   (`[follow-up <tag> from …`);
//! - for a message that went out with a wake, the prompt's own row: not
//!   marked as Claude Code's own, it begins with that mark. A prompt typed
//!   into the session by hand has this same shape; the two cannot be told
//!   apart, and either way the text entered the session as a prompt.
//!
//! A row that has the words and not the shape is not a receipt of any kind.
//!
//! It also has to be dated at or after the claim. A copy of a session carries
//! the original's earlier rows under its own id, and an older row never
//! vouches for a newer claim.
//!
//! **A line still being written is not read.** A row counts once its newline
//! is there. A line that cannot be read is counted and passed over.
//!
//! **The file moves.** When a session enters a worktree, Claude Code moves
//! its transcript to that folder's place under `projects/`. [`Follow`] finds
//! it again: the path the turn-end hook was last given first, then where it
//! was last read, then a search by the session's id.
//!
//! **Reading on rests on evidence, not proof.** A look reads from where the
//! last one stopped when the file found is, as far as can be told cheaply,
//! the one that was being read: the same file (on Unix), beginning the same,
//! and unchanged in the last stretch before the place the reading stopped.
//! Otherwise it is read from its start. A change made
//! in place, without changing the length, further back than that stretch is
//! not noticed by a look. So nothing is concluded from a receipt's absence
//! by a reading that went on from an earlier one: whoever has to believe an
//! absence reads anew from the file's start. The watcher does, a bounded
//! part at a look (`watch.rs`). [`receipt_in_whole_file`] does it in one go,
//! for a caller that can read a whole file at once; nothing but this file's
//! tests calls it at present.
//!
//! The row shapes are those recorded from Claude Code 2.1.322.

use std::borrow::Cow;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::native::followups::{is_tag, Route};
use crate::native::hook::MARK_OPENS;

/// How Claude Code's row for a `Stop` hook's reason begins.
const HOOK_FEEDBACK: &str = "Stop hook feedback:";

/// The longest text kept of what a session last said.
const LAST_SAID_BYTES: usize = 8 * 1024;

/// The longest question, and the longest option, kept of what a session asked.
const ASKED_BYTES: usize = 2 * 1024;

/// The longest model id, and the longest effort, kept of what a session runs on.
const MODEL_BYTES: usize = 128;
const EFFORT_BYTES: usize = 32;

/// A row longer than this is passed over without being held in memory.
const LONGEST_ROW: usize = 16 * 1024 * 1024;

/// One look reads this much at most, and one row it can hold on top of it,
/// so a look at a long transcript, or at one very long row, does not hold
/// its caller for long. The next look goes on from there.
pub const LOOK_BYTES: u64 = 64 * 1024 * 1024;

/// How much of a file's beginning is kept to know the file again.
const HEAD_BYTES: usize = 256;

/// How much of what was read, just before the place the reading stopped, is
/// checked again at the next look.
const SEEN_BYTES: usize = 256 * 1024;

/// How a follow-up entered the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// As a `Stop` hook's reason, at a turn's end.
    HookFeedback,
    /// As a prompt, with a wake.
    Prompt,
}

/// Claude Code's record that a follow-up entered the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub tag: String,
    pub how: How,
    pub at: DateTime<Utc>,
}

/// One question the session put to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub question: String,
    pub options: Vec<String>,
}

/// Something the session asked and has no answer to yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// Claude Code's id of the asking.
    pub id: String,
    pub asked: Vec<Asked>,
    pub at: Option<DateTime<Utc>>,
}

/// What a session runs on, as one reply that the API answered says: the
/// model it answered with (`message.model`), the session's effort beside it
/// (the row's `effort`: none where the row names none that is a plain word),
/// and the reply's own time. Nothing else of the row is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunsOn {
    pub model: String,
    pub effort: Option<String>,
    pub at: DateTime<Utc>,
}

/// What has been read of one session's transcript.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    receipts: Vec<Receipt>,
    turn_ends: Vec<DateTime<Utc>>,
    /// Beside each of `turn_ends`: the prompt its turn answered, as the rows
    /// before it named it.
    turn_end_prompts: Vec<Option<String>>,
    /// The prompt the rows read last belong to: the `promptId` of the last
    /// row of the user's side, and none when that row named none.
    prompt: Option<String>,
    /// When a hook's reason entered the session: a turn that was at its end
    /// and went on. Every such row, whoever's hook it was.
    went_on: Vec<DateTime<Utc>>,
    /// The session's last turn was ended by an API error and nothing has
    /// been said to it or by it since: when, and Claude Code's word for the
    /// error.
    failed: Option<(DateTime<Utc>, String)>,
    last_said: Option<String>,
    asked: Vec<Question>,
    /// What the session runs on, as its newest reply that the API answered
    /// says, newest by the reply's own time.
    runs_on: Option<RunsOn>,
    /// Rows in the shape of a hook's reason, and of a prompt, whatever they
    /// held: how many of each were seen.
    hook_feedbacks: u64,
    prompts: u64,
    rows: u64,
    unread: u64,
}

/// What every row is asked first.
#[derive(Deserialize)]
struct Head<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    subtype: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(rename = "isSidechain")]
    sidechain: Option<bool>,
    /// Set on rows Claude Code writes into the conversation itself, a hook's
    /// reason among them. Absent on a prompt.
    #[serde(rename = "isMeta")]
    meta: Option<bool>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    /// The prompt a row belongs to: on a turn's own rows (seen on its user
    /// rows, 2.1.331), and the same id the turn's `Stop` hook is given.
    #[serde(rename = "promptId", borrow)]
    prompt_id: Option<Cow<'a, str>>,
    /// Set on the row Claude Code writes in the session's own name when a
    /// turn is ended by an API error, after its own retries (seen on
    /// 2.1.331: `type: assistant`, the model `<synthetic>`, the error's
    /// words as the text). No `turn_duration` row follows such a turn, and
    /// its `Stop` hooks are not run.
    #[serde(rename = "isApiErrorMessage")]
    api_error: Option<bool>,
    /// Claude Code's word for that error (`server_error` seen). Whatever
    /// else a row has under this name is passed over.
    error: Option<Word>,
}

/// A row's field that ought to be a word (an `error`, a model, an effort): a
/// word, or anything else, so that a field of another kind never makes the
/// row unreadable.
#[derive(Deserialize)]
#[serde(untagged)]
enum Word {
    Word(String),
    Other(serde::de::IgnoredAny),
}

/// The word kept for an API error: Claude Code's own when it is one short
/// plain word, and `unknown` for anything else.
fn error_word(given: Option<&Word>) -> String {
    match given {
        Some(Word::Word(word)) if (1..=64).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)) => word.clone(),
        _ => "unknown".to_string(),
    }
}

/// A row's word, when it is one: at most `most` bytes, each `allowed`, and
/// left as it is by what the transcript keeps of a text ([`kept`]: the
/// credential redactor, then the cut). Anything else is no word of it.
fn plain_word(given: Option<&Word>, most: usize, allowed: impl Fn(u8) -> bool) -> Option<String> {
    let Some(Word::Word(word)) = given else {
        return None;
    };
    ((1..=most).contains(&word.len()) && word.bytes().all(allowed) && kept(word, most) == word.as_str()).then(|| word.clone())
}

/// The model a reply names, when it is a model's id: letters, digits and
/// `. _ - : @ / [ ]`, as Anthropic's, Bedrock's and Vertex's ids are written.
/// Claude Code's `<synthetic>`, on the rows it writes itself, is none.
fn model_word(given: Option<&Word>) -> Option<String> {
    plain_word(given, MODEL_BYTES, |b| b.is_ascii_alphanumeric() || b"._-:@/[]".contains(&b))
}

/// The effort a reply names, when it is a plain word (`low` … `max`).
fn effort_word(given: Option<&Word>) -> Option<String> {
    plain_word(given, EFFORT_BYTES, |b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// What a row of the conversation is asked after that.
#[derive(Deserialize)]
struct Body {
    message: Option<Message>,
    /// The session's effort, on a reply (2.1.334: beside `perTurnEffort`,
    /// which is not read).
    effort: Option<Word>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    content: Option<Content>,
    /// The model the API answered a reply with.
    model: Option<Word>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    tool_use_id: Option<String>,
    input: Option<serde_json::Value>,
}

/// A time as Claude Code and bot-hq both write it.
fn time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|at| at.with_timezone(&Utc))
}

/// `text` cut to at most `most` bytes, at a character's edge.
fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What is kept of a text the session wrote, for a row and for whoever
/// reads the row (the planner, the Driver): what has a credential's shape
/// is taken out of the WHOLE text first, and only then is it cut to `most`
/// bytes. In the other order the first part of a credential that lies
/// across the cut would stay, for what is left of it is no longer
/// recognised. (Shapes that are recognised: a password in plain words is
/// not one.) Receipts are not read from this: they are matched on the
/// line as it was written.
fn kept(text: &str, most: usize) -> String {
    cut(&crate::meeting::external::clip_chars(text, usize::MAX), most).to_string()
}

/// The tag of the mark `text` begins with, when it begins with one.
fn mark_at(text: &str) -> Option<&str> {
    let (tag, after) = text.strip_prefix(MARK_OPENS)?.split_once(' ')?;
    (is_tag(tag) && after.starts_with("from ")).then_some(tag)
}

/// The tag of every mark in `text`.
fn marks(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices(MARK_OPENS).filter_map(|(at, _)| mark_at(&text[at..]))
}

/// The questions of one asking, as Claude Code's own tool takes them.
fn asked_in(input: &serde_json::Value) -> Option<Vec<Asked>> {
    let asked: Vec<Asked> = input
        .get("questions")?
        .as_array()?
        .iter()
        .take(8)
        .filter_map(|one| {
            let question = kept(one.get("question")?.as_str()?, ASKED_BYTES);
            let labels = one.get("options").and_then(|options| options.as_array()).into_iter().flatten();
            let options = labels.take(16).filter_map(|option| Some(kept(option.get("label")?.as_str()?, ASKED_BYTES))).collect();
            Some(Asked { question, options })
        })
        .collect();
    (!asked.is_empty()).then_some(asked)
}

impl Facts {
    /// Take in one whole line of the transcript of session `session_id`.
    pub fn take_line(&mut self, line: &str, session_id: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if self.took(line, session_id) {
            self.rows += 1;
        } else {
            self.unread += 1;
        }
    }

    /// Whether `line` was a row that could be read.
    fn took(&mut self, line: &str, session_id: &str) -> bool {
        if !line.starts_with('{') {
            return false;
        }
        let Ok(head) = serde_json::from_str::<Head>(line) else {
            return false;
        };
        let Some(kind) = head.kind.as_deref() else {
            return false;
        };
        // Only the session's own rows, in its main line, say anything here.
        if head.session_id.as_deref() != Some(session_id) || head.sidechain == Some(true) {
            return true;
        }
        let at = head.timestamp.as_deref().and_then(time);
        if kind == "user" {
            // Every row of the user's side names its turn's prompt (2.1.331: prompts, tool
            // results, a hook's reason). One that names none leaves the turn's prompt not known,
            // which is not the prompt of the turn before it.
            let named = head.prompt_id.as_deref().filter(|prompt| crate::native::hook::is_prompt_id(prompt));
            if self.prompt.as_deref() != named {
                self.prompt = named.map(str::to_string);
            }
        }
        // A turn an API error ended is the session's state only while that row is the last of
        // the conversation: anything said to the session or by it after that takes it away.
        match (kind, head.subtype.as_deref()) {
            ("assistant", _) if head.api_error == Some(true) => self.failed = at.map(|at| (at, error_word(head.error.as_ref()))),
            ("user" | "assistant", _) | ("system", Some("turn_duration")) => self.failed = None,
            _ => {}
        }
        match (kind, head.subtype.as_deref()) {
            ("user", _) => self.took_user(line, at, head.meta == Some(true)),
            ("assistant", _) => self.took_assistant(line, at, head.api_error == Some(true)),
            ("system", Some("turn_duration")) => {
                if at.is_some() {
                    self.turn_end_prompts.push(self.prompt.clone());
                }
                self.turn_ends.extend(at);
                // Whatever was asked in that turn is not being waited on now.
                self.asked.clear();
                true
            }
            _ => true,
        }
    }

    fn took_user(&mut self, line: &str, at: Option<DateTime<Utc>>, claude_codes_own: bool) -> bool {
        let Ok(body) = serde_json::from_str::<Body>(line) else {
            return false;
        };
        let Some(message) = body.message else {
            return true;
        };
        let users_side = message.role.as_deref() == Some("user");
        match message.content {
            // The one shape both kinds of receipt were recorded in.
            Some(Content::Text(text)) if users_side => self.said_to_the_session(&text, at, claude_codes_own),
            Some(Content::Blocks(blocks)) => {
                for answered in blocks.iter().filter(|block| block.kind.as_deref() == Some("tool_result")) {
                    self.asked.retain(|question| Some(&question.id) != answered.tool_use_id.as_ref());
                }
            }
            _ => {}
        }
        true
    }

    /// A text that entered the session as the user's side of it, in a row
    /// that Claude Code marked as its own or did not.
    fn said_to_the_session(&mut self, text: &str, at: Option<DateTime<Utc>>, claude_codes_own: bool) {
        // A row with no time cannot be placed after a claim.
        let Some(at) = at else {
            return;
        };
        match (text.strip_prefix(HOOK_FEEDBACK), claude_codes_own) {
            // A hook's reason, in the row Claude Code writes for one.
            (Some(reasons), true) => {
                self.hook_feedbacks += 1;
                self.went_on.push(at);
                self.receipts.extend(marks(reasons).map(|tag| Receipt { tag: tag.to_string(), how: How::HookFeedback, at }));
            }
            // A prompt.
            (None, false) => {
                self.prompts += 1;
                if let Some(tag) = mark_at(text.trim_start()) {
                    self.receipts.push(Receipt { tag: tag.to_string(), how: How::Prompt, at });
                }
            }
            // The hook's words in a prompt, or a prompt's mark in a row of
            // Claude Code's own: the words without the shape.
            (Some(_), false) | (None, true) => {}
        }
    }

    fn took_assistant(&mut self, line: &str, at: Option<DateTime<Utc>>, api_error: bool) -> bool {
        let Ok(body) = serde_json::from_str::<Body>(line) else {
            return false;
        };
        let Some(message) = body.message else {
            return true;
        };
        // What the session runs on: from a reply the API answered (not an API error's row, not one
        // Claude Code wrote itself), placed in time, and newest by that time, not by its place in
        // the file; two at the same time, the one read later. Its model and effort go together:
        // a newer reply that names no effort leaves the effort not known.
        if let (false, Some(at), Some(model)) = (api_error, at, model_word(message.model.as_ref())) {
            if self.runs_on.as_ref().is_none_or(|seen| seen.at <= at) {
                self.runs_on = Some(RunsOn { model, effort: effort_word(body.effort.as_ref()), at });
            }
        }
        match message.content {
            Some(Content::Text(text)) => self.said(&text),
            Some(Content::Blocks(blocks)) => {
                for block in blocks {
                    match (block.kind.as_deref(), block.name.as_deref()) {
                        (Some("text"), _) => self.said(block.text.as_deref().unwrap_or_default()),
                        (Some("tool_use"), Some("AskUserQuestion")) => {
                            let asked = block.input.as_ref().and_then(asked_in);
                            if let (Some(id), Some(asked)) = (block.id, asked) {
                                self.asked.push(Question { id, asked, at });
                            }
                        }
                        _ => {}
                    }
                }
            }
            None => {}
        }
        true
    }

    fn said(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.last_said = Some(kept(text, LAST_SAID_BYTES));
        }
    }

    /// Whether Claude Code recorded that the message `tag`, claimed for
    /// `route` at `claimed_at`, entered the session.
    pub fn receipt(&self, tag: &str, route: Route, claimed_at: &str) -> bool {
        let Some(claimed) = time(claimed_at) else {
            return false;
        };
        let how = match route {
            Route::TurnEnd => How::HookFeedback,
            Route::Resume => How::Prompt,
        };
        self.receipts.iter().any(|receipt| receipt.tag == tag && receipt.how == how && receipt.at >= claimed)
    }

    /// When the first turn ended at or after `at`, if one has.
    pub fn turn_end_after(&self, at: &str) -> Option<DateTime<Utc>> {
        let at = time(at)?;
        self.turn_ends.iter().copied().filter(|ended| *ended >= at).min()
    }

    /// Every turn that ended (a `turn_duration` row), oldest first: when,
    /// and the prompt it answered where the rows before it named one. A
    /// turn that was handed a message at its end and went on has one such
    /// row, at its real end; a turn an API error ended has none.
    pub fn turn_ends(&self) -> impl Iterator<Item = (DateTime<Utc>, Option<&str>)> + '_ {
        self.turn_ends.iter().copied().zip(self.turn_end_prompts.iter().map(Option::as_deref))
    }

    /// The session's last turn was ended by an API error, and nothing was
    /// said to the session or by it since: when, and Claude Code's word for
    /// the error (`unknown` where it gave none that is one). Read from a
    /// record that was read to its end, this is how the session stands: it
    /// waits, with its process, and no `Stop` hook has run for that turn.
    pub fn failed_turn(&self) -> Option<(DateTime<Utc>, &str)> {
        self.failed.as_ref().map(|(at, error)| (*at, error.as_str()))
    }

    /// When a turn that was at its end went on, because a `Stop` hook (ours
    /// with a message, or one of the user's own) gave a reason: the times
    /// of the rows Claude Code wrote for those reasons, oldest first.
    pub fn went_on(&self) -> &[DateTime<Utc>] {
        &self.went_on
    }

    /// What the session last said, cut to a readable length.
    pub fn last_said(&self) -> Option<&str> {
        self.last_said.as_deref()
    }

    /// What the session is asking, if it asked and no answer or turn end
    /// followed.
    pub fn pending_question(&self) -> Option<&Question> {
        self.asked.last()
    }

    /// What the session runs on, as the newest reply that the API answered
    /// says (newest by the reply's own time, not by its place in the file):
    /// its model, the session's effort beside it, and the reply's time.
    /// `None` until such a reply has been read.
    pub fn runs_on(&self) -> Option<&RunsOn> {
        self.runs_on.as_ref()
    }

    /// Every receipt read so far, oldest first.
    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }

    /// How many rows in the shape of a hook's reason, and how many in the
    /// shape of a prompt, have been read, whatever they held. With no row of
    /// a shape at all, that shape may have changed since it was recorded.
    pub fn shapes_seen(&self) -> (u64, u64) {
        (self.hook_feedbacks, self.prompts)
    }

    /// How many rows have been read.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// How many whole lines could not be read as rows.
    pub fn unread(&self) -> u64 {
        self.unread
    }
}

/// Where Claude Code keeps transcripts, given the user's home folder.
pub fn projects_dir(home: &Path) -> PathBuf {
    home.join(".claude").join("projects")
}

/// Whether `text` has the shape of a session's id. It becomes a file name.
fn is_session_id(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(part, len)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A file, and not a link to one.
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_file())
}

/// The hook's path, when it is a file named `name` in a project's folder
/// under `projects_dir`.
fn hinted(projects_dir: &Path, name: &str, hint: Option<&Path>) -> Option<PathBuf> {
    let hint = hint?;
    if hint.file_name() != Some(std::ffi::OsStr::new(name)) || !is_plain_file(hint) {
        return None;
    }
    let under = hint.parent()?.parent()?;
    let there = under == projects_dir || matches!((under.canonicalize(), projects_dir.canonicalize()), (Ok(a), Ok(b)) if a == b);
    there.then(|| hint.to_path_buf())
}

/// The newest file named `name` in any project's folder under `projects_dir`.
fn search(projects_dir: &Path, name: &str) -> Option<PathBuf> {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for folder in std::fs::read_dir(projects_dir).ok()?.flatten() {
        let candidate = folder.path().join(name);
        let Ok(found) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if !found.is_file() {
            continue;
        }
        let changed = found.modified().unwrap_or(std::time::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(at, _)| changed > *at) {
            newest = Some((changed, candidate));
        }
    }
    newest.map(|(_, path)| path)
}

/// The transcript of `session_id` under `projects_dir`: the path the
/// turn-end hook was given, when that is this session's file in its place;
/// otherwise the newest file of that session in any project's folder.
pub fn locate(projects_dir: &Path, session_id: &str, hint: Option<&Path>) -> Option<PathBuf> {
    if !is_session_id(session_id) {
        return None;
    }
    let name = format!("{session_id}.jsonl");
    hinted(projects_dir, &name, hint).or_else(|| search(projects_dir, &name))
}

/// How a look at a transcript ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// Read. `caught_up` is false when there was more than one look takes:
    /// until it is true, a missing receipt proves nothing.
    Read { caught_up: bool },
    /// No transcript of this session was found.
    Missing,
    /// It is there and could not be read. Why, without its contents.
    Unreadable(String),
}

/// Which file it is, where the system can say: a file moved is still the
/// same file, a new file put in its place is not.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileId {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl FileId {
    fn of(found: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self { device: found.dev(), inode: found.ino() }
        }
        #[cfg(not(unix))]
        {
            let _ = found;
            Self {}
        }
    }
}

/// Where the reading stands, and what the file looked like there.
#[derive(Debug, Clone)]
struct Place {
    path: PathBuf,
    file: FileId,
    /// How the file began.
    head: Vec<u8>,
    /// A digest of the last stretch read, up to `offset`.
    seen: [u8; 32],
    /// How far the reading has got: the end of the last whole line read, or,
    /// while `passing_over`, a place inside a row too long to hold.
    offset: u64,
    /// Inside a row too long to hold, whose end has not been reached.
    passing_over: bool,
}

/// A digest of the up to [`SEEN_BYTES`] of `file` that end at `offset`.
fn seen_before(mut file: &std::fs::File, offset: u64) -> std::io::Result<[u8; 32]> {
    use sha2::Digest;
    let from = offset.saturating_sub(SEEN_BYTES as u64);
    file.seek(SeekFrom::Start(from))?;
    let mut stretch = Vec::with_capacity((offset - from) as usize);
    file.take(offset - from).read_to_end(&mut stretch)?;
    let mut digest = sha2::Sha256::new();
    digest.update((stretch.len() as u64).to_le_bytes());
    digest.update(&stretch);
    Ok(digest.finalize().into())
}

/// The next line of a transcript.
enum Next {
    /// A whole line, of `bytes` bytes with its newline.
    Line { bytes: u64, text: Vec<u8> },
    /// `bytes` bytes into the line there is still no newline, and more would
    /// not be held. The rest of it is to be passed over.
    TooLong { bytes: u64 },
    /// The file ends before the line does. Nothing of it counts as read.
    NotYet,
}

/// Read one line that can be held: at most `longest` bytes before its newline.
fn next_line(reader: &mut impl BufRead, longest: usize) -> std::io::Result<Next> {
    let (mut text, mut bytes) = (Vec::new(), 0u64);
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(Next::NotYet);
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        if text.len() + part.len() > longest {
            // What was taken so far is passed over; the rest is the caller's to pass over, within its bound.
            return Ok(Next::TooLong { bytes });
        }
        text.extend_from_slice(part);
        let taken = part.len() + usize::from(end.is_some());
        reader.consume(taken);
        bytes += taken as u64;
        if end.is_some() {
            return Ok(Next::Line { bytes, text });
        }
    }
}

/// Pass over at most `most` bytes of a row too long to hold. Returns how many
/// were passed over, and whether the row's end was among them.
fn pass_over(reader: &mut impl BufRead, most: u64) -> std::io::Result<(u64, bool)> {
    let mut bytes = 0u64;
    while bytes < most {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let within = &chunk[..chunk.len().min((most - bytes) as usize)];
        let end = within.iter().position(|byte| *byte == b'\n');
        let taken = end.map_or(within.len(), |at| at + 1);
        reader.consume(taken);
        bytes += taken as u64;
        if end.is_some() {
            return Ok((bytes, true));
        }
    }
    Ok((bytes, false))
}

/// The first bytes of `file`.
fn head_of(mut file: &std::fs::File) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut head = Vec::with_capacity(HEAD_BYTES);
    file.take(HEAD_BYTES as u64).read_to_end(&mut head)?;
    Ok(head)
}

/// Follows one session's transcript as it grows and moves.
#[derive(Debug, Clone)]
pub struct Follow {
    session_id: String,
    place: Option<Place>,
    facts: Facts,
    started_over: u64,
}

/// What a read of a whole transcript, from its start, says of one receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InWhole {
    Found,
    Absent,
    /// No transcript of the session was found.
    Missing,
    /// It could not be read to its end. Why, without its contents.
    Unreadable(String),
}

/// Read the transcript of `session_id` from its start to its end, now, and
/// say whether it holds the receipt of `tag`.
///
/// A receipt's ABSENCE is concluded from this and not from a [`Follow`]: a
/// look reads on from where it stood and takes the earlier part as read.
pub fn receipt_in_whole_file(projects_dir: &Path, session_id: &str, hint: Option<&Path>, tag: &str, route: Route, claimed_at: &str) -> InWhole {
    let mut whole = Follow::new(session_id);
    // Each look takes a bounded part. A file that changes under the reading
    // makes it begin again; one that never stops doing so is not read.
    for _ in 0..10_000 {
        match whole.look(projects_dir, hint) {
            Look::Read { caught_up: false } => {}
            Look::Read { caught_up: true } if whole.facts.receipt(tag, route, claimed_at) => return InWhole::Found,
            Look::Read { caught_up: true } => return InWhole::Absent,
            Look::Missing => return InWhole::Missing,
            Look::Unreadable(why) => return InWhole::Unreadable(why),
        }
    }
    InWhole::Unreadable("it kept changing while it was read".to_string())
}

impl Follow {
    pub fn new(session_id: &str) -> Self {
        Self { session_id: session_id.to_string(), place: None, facts: Facts::default(), started_over: 0 }
    }

    /// How many times the reading began again at the file's start because
    /// the file was not, or could not be shown to be, the one being read.
    pub fn started_over(&self) -> u64 {
        self.started_over
    }

    /// What has been read so far.
    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    /// The file last read.
    pub fn path(&self) -> Option<&Path> {
        self.place.as_ref().map(|place| place.path.as_path())
    }

    /// How far into the file the reading has got, in bytes.
    pub fn read_to(&self) -> u64 {
        self.place.as_ref().map_or(0, |place| place.offset)
    }

    /// Read what the session has written since the last look. `hint` is the
    /// path the turn-end hook was last given, when there is one. What was
    /// read before is kept when the file is gone or cannot be read.
    pub fn look(&mut self, projects_dir: &Path, hint: Option<&Path>) -> Look {
        self.look_up_to(projects_dir, hint, LOOK_BYTES)
    }

    /// [`Self::look`], reading at most `bytes` this time, and one row on top
    /// of them.
    pub fn look_up_to(&mut self, projects_dir: &Path, hint: Option<&Path>, bytes: u64) -> Look {
        self.look_with(projects_dir, hint, LONGEST_ROW, bytes)
    }

    fn look_with(&mut self, projects_dir: &Path, hint: Option<&Path>, longest_row: usize, look_bytes: u64) -> Look {
        if !is_session_id(&self.session_id) {
            return Look::Missing;
        }
        let name = format!("{}.jsonl", self.session_id);
        let last_read = || self.place.as_ref().map(|place| place.path.clone()).filter(|path| is_plain_file(path));
        let Some(path) = hinted(projects_dir, &name, hint).or_else(last_read).or_else(|| search(projects_dir, &name)) else {
            return Look::Missing;
        };
        match self.read_on(path, longest_row, look_bytes) {
            Ok(caught_up) => Look::Read { caught_up },
            Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => Look::Missing,
            Err(other) => Look::Unreadable(other.kind().to_string()),
        }
    }

    /// Read `path` on from where the reading stands, or from its start when
    /// it cannot be shown to be the file that was being read. Returns whether
    /// the end of what is written was reached.
    fn read_on(&mut self, path: PathBuf, longest_row: usize, look_bytes: u64) -> std::io::Result<bool> {
        let file = std::fs::File::open(&path)?;
        let found = file.metadata()?;
        let (id, head) = (FileId::of(&found), head_of(&file)?);
        let read_before = match &self.place {
            // Each of these is cheap, and none alone says much. (A file
            // shorter than the place fails the last: its stretch is shorter.)
            Some(place) => place.file == id && head.starts_with(&place.head) && seen_before(&file, place.offset)? == place.seen,
            None => false,
        };
        let (began, mut passing_over) = match &self.place {
            Some(place) if read_before => (place.offset, place.passing_over),
            Some(_) => {
                self.started_over += 1;
                self.facts = Facts::default();
                (0, false)
            }
            // The first look, or the one after a look that could not keep its place.
            None => {
                self.facts = Facts::default();
                (0, false)
            }
        };
        (&file).seek(SeekFrom::Start(began))?;
        let mut reader = std::io::BufReader::with_capacity(64 * 1024, &file);
        let mut offset = began;
        let read = loop {
            let left = look_bytes.saturating_sub(offset - began);
            if left == 0 {
                // Enough for one look. Caught up only if nothing is left.
                break reader.fill_buf().map(|rest| rest.is_empty());
            }
            if passing_over {
                match pass_over(&mut reader, left) {
                    // The file ends inside the row: caught up with what is written.
                    Ok((0, false)) => break Ok(true),
                    Ok((bytes, ended)) => {
                        offset += bytes;
                        if ended {
                            passing_over = false;
                            self.facts.unread += 1;
                        }
                    }
                    Err(failed) => break Err(failed),
                }
                continue;
            }
            match next_line(&mut reader, longest_row) {
                Ok(Next::Line { bytes, text }) => {
                    offset += bytes;
                    match std::str::from_utf8(&text) {
                        Ok(line) => self.facts.take_line(line, &self.session_id),
                        Err(_) => self.facts.unread += 1,
                    }
                }
                Ok(Next::TooLong { bytes }) => {
                    offset += bytes;
                    passing_over = true;
                }
                Ok(Next::NotYet) => break Ok(true),
                Err(failed) => break Err(failed),
            }
        };
        // Whatever was read stays read, also when the reading then failed.
        // Without a digest of it, the next look cannot know it again, and
        // begins anew.
        self.place = seen_before(&file, offset).ok().map(|seen| Place { path, file: id, head, seen, offset, passing_over });
        read
    }
}

/// How much of a session's record [`failed_turn_stretch`] reads at most:
/// its end, where the failed turn and the turn end before it are.
pub const STRETCH_BYTES: u64 = 8 * 1024 * 1024;

/// What the record says of the turn an API error ended, read strictly
/// ([`failed_turn_stretch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stretch {
    /// From the last ordinary turn end to the error row, at the record's end,
    /// nothing but prompts, hook reasons and Claude Code's retry notes: no
    /// tool was used. `prompt` is that turn end's prompt; `error_at` and
    /// `error_uuid` name the error row.
    Clean { prompt: String, error_at: DateTime<Utc>, error_uuid: Option<String> },
    /// Anything else, and why: no stop may be made on it.
    Unknown(String),
}

/// Read the end of a session's record (at most [`STRETCH_BYTES`]) for the
/// turn an API error ended (#189), strictly, unlike [`Facts`]: the record
/// must end at that turn's error row; the last ordinary turn end before it
/// must be in what was read, its prompt known; and every row between the
/// two must be one of the shapes a turn that ran no tool leaves: the
/// session's own prompt or a hook's reason (a `user` row whose content is
/// text), Claude Code's note of a retry (`system`, `api_error`), or a file
/// snapshot that names no session. A tool's call or result, a subagent's
/// row, another session's row, a row of another shape, a row that cannot be
/// read, or bytes that are no UTF-8: [`Stretch::Unknown`].
pub fn failed_turn_stretch(path: &Path, session_id: &str) -> Stretch {
    use std::io::{Read, Seek, SeekFrom};
    let unknown = |why: &str| Stretch::Unknown(why.to_string());
    let Ok(mut file) = std::fs::File::open(path) else {
        return unknown("the session's record could not be opened");
    };
    let Ok(length) = file.seek(SeekFrom::End(0)) else {
        return unknown("the session's record could not be read");
    };
    let from = length.saturating_sub(STRETCH_BYTES);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err() || file.take(STRETCH_BYTES).read_to_end(&mut bytes).is_err() {
        return unknown("the session's record could not be read");
    }
    // A reading that begins inside the file begins inside a row: that row is not read.
    let start = if from > 0 { bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |at| at + 1) } else { 0 };
    let Ok(text) = std::str::from_utf8(&bytes[start..]) else {
        return unknown("the end of the session's record holds bytes that are no text");
    };
    if !text.ends_with('\n') {
        return unknown("the session's record ends inside a row");
    }
    let rows: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    // The prompt each turn end answered: the last of the session's own user rows since the turn
    // end before it. Never carried past a turn end, and lost at a row that cannot be read, which
    // could be anybody's prompt (EYES 99e86e4a): a turn end must have its own prompt to be bound.
    let mut prompt: Option<String> = None;
    let mut last_end: Option<(usize, Option<String>)> = None;
    for (at, row) in rows.iter().enumerate() {
        let Ok(head) = serde_json::from_str::<serde_json::Value>(row) else {
            prompt = None;
            continue;
        };
        let own = head["sessionId"].as_str() == Some(session_id) && head["isSidechain"].as_bool() != Some(true);
        if !own {
            continue;
        }
        match (head["type"].as_str(), head["subtype"].as_str()) {
            (Some("user"), _) => prompt = head["promptId"].as_str().filter(|id| crate::native::hook::is_prompt_id(id)).map(str::to_string),
            (Some("system"), Some("turn_duration")) => last_end = Some((at, prompt.take())),
            _ => {}
        }
    }
    let Some((end, Some(prompt))) = last_end else {
        return unknown("the last ordinary turn end before the error, with its prompt, is not in the end of the record that was read");
    };
    let stretch = &rows[end + 1..];
    let Some((last, before)) = stretch.split_last() else {
        return unknown("the record does not end in a turn an API error ended");
    };
    for row in before {
        let Ok(head) = serde_json::from_str::<serde_json::Value>(row) else {
            return unknown("a row of the failed turn could not be read");
        };
        if head["isSidechain"].as_bool() == Some(true) {
            return unknown("the failed turn holds a subagent's row");
        }
        match (head["sessionId"].as_str(), head["type"].as_str(), head["subtype"].as_str()) {
            (None, Some("file-history-snapshot"), _) => {}
            (Some(id), _, _) if id != session_id => return unknown("the failed turn holds another session's row"),
            (Some(_), Some("system"), Some("api_error")) => {}
            (Some(_), Some("user"), _) => {
                let content = &head["message"]["content"];
                let text_only = content.is_string() || content.as_array().is_some_and(|blocks| blocks.iter().all(|block| block["type"].as_str() == Some("text")));
                if head["message"]["role"].as_str() != Some("user") || !text_only {
                    return unknown("the failed turn holds a tool's call or result, or a row of a shape not recorded");
                }
            }
            _ => return unknown("the failed turn holds a row of a shape not recorded"),
        }
    }
    let Ok(error) = serde_json::from_str::<serde_json::Value>(last) else {
        return unknown("the record's last row could not be read");
    };
    let is_error = error["sessionId"].as_str() == Some(session_id) && error["type"].as_str() == Some("assistant") && error["isApiErrorMessage"].as_bool() == Some(true);
    let content_is_text = error["message"]["content"].as_array().is_some_and(|blocks| blocks.iter().all(|block| block["type"].as_str() == Some("text")));
    let Some(error_at) = error["timestamp"].as_str().and_then(time).filter(|_| is_error && content_is_text) else {
        return unknown("the record does not end in the row of an API error");
    };
    Stretch::Clean { prompt, error_at, error_uuid: error["uuid"].as_str().map(str::to_string) }
}

/// Rows shaped like the ones Claude Code 2.1.322 wrote, with made-up ids:
/// for the tests here, and for those of whoever reads a session's record.
#[cfg(test)]
pub(crate) mod recorded {
    use serde_json::json;

    pub(crate) fn base(session: &str, at: &str) -> serde_json::Value {
        json!({
            "parentUuid": "11111111-0000-4000-8000-000000000000", "isSidechain": false,
            "uuid": "22222222-0000-4000-8000-000000000000", "timestamp": at,
            "sessionKind": "bg", "userType": "external", "entrypoint": "cli",
            "cwd": "/work/repo/.claude/worktrees/a-task", "sessionId": session, "version": "2.1.322", "gitBranch": "worktree-a-task"
        })
    }

    pub(crate) fn with(mut row: serde_json::Value, more: serde_json::Value) -> String {
        for (key, value) in more.as_object().unwrap() {
            row[key] = value.clone();
        }
        row.to_string()
    }

    /// A prompt: the first one, one typed into the session, or a wake's.
    pub(crate) fn prompt_row(session: &str, at: &str, text: &str) -> String {
        with(
            base(session, at),
            json!({"promptId": "33333333-0000-4000-8000-000000000000", "type": "user", "message": {"role": "user", "content": text},
                   "permissionMode": "auto", "origin": {"kind": "human"}, "promptSource": "typed", "turnOrigin": "human",
                   "turnPosition": {"promptIndex": 2, "turnIndex": 2}}),
        )
    }

    /// The row Claude Code writes for a Stop hook's reason.
    pub(crate) fn feedback_row(session: &str, at: &str, reason: &str) -> String {
        with(
            base(session, at),
            json!({"promptId": "33333333-0000-4000-8000-000000000000", "type": "user",
                   "message": {"role": "user", "content": format!("Stop hook feedback:\n{reason}")}, "isMeta": true, "session_id": session}),
        )
    }

    /// The summary row written beside it.
    pub(crate) fn summary_row(session: &str, at: &str, reason: &str) -> String {
        with(
            base(session, at),
            json!({"type": "system", "subtype": "stop_hook_summary", "hookCount": 2, "hookErrors": [reason], "preventedContinuation": false,
                   "hasOutput": true, "level": "suggestion", "session_id": session}),
        )
    }

    pub(crate) fn turn_end_row(session: &str, at: &str) -> String {
        with(base(session, at), json!({"type": "system", "subtype": "turn_duration", "durationMs": 112849, "messageCount": 95, "isMeta": false}))
    }

    pub(crate) fn assistant_row(session: &str, at: &str, content: serde_json::Value) -> String {
        with(
            base(session, at),
            json!({"type": "assistant", "message": {"model": "claude-haiku-5-5", "id": "msg_0", "type": "message", "role": "assistant",
                   "content": content, "stop_reason": "tool_use", "usage": {"input_tokens": 2, "output_tokens": 60}}}),
        )
    }

    /// The row Claude Code writes when an API error ends a turn (2.1.331).
    pub(crate) fn api_error_row(session: &str, at: &str, error: serde_json::Value) -> String {
        with(
            base(session, at),
            json!({"type": "assistant", "isApiErrorMessage": true, "error": error,
                   "message": {"model": "<synthetic>", "id": "msg_e", "type": "message", "role": "assistant", "stop_reason": "stop_sequence",
                               "content": [{"type": "text", "text": "API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)"}]}}),
        )
    }

    /// A reply the API answered, with what it ran on as Claude Code 2.1.334
    /// records it: `message.model` and `requestedModel`, and the session's
    /// `effort` beside `perTurnEffort` (none when `effort` is `None`).
    pub(crate) fn reply_row(session: &str, at: &str, model: &str, effort: Option<&str>, text: &str) -> String {
        let mut more = json!({"type": "assistant", "requestedModel": model,
                              "message": {"model": model, "id": "msg_1", "type": "message", "role": "assistant",
                                          "content": [{"type": "text", "text": text}], "stop_reason": "end_turn", "usage": {"input_tokens": 2, "output_tokens": 9}}});
        if let Some(effort) = effort {
            more["effort"] = json!(effort);
            more["perTurnEffort"] = json!(effort);
        }
        with(base(session, at), more)
    }

    pub(crate) fn said_row(session: &str, at: &str, text: &str) -> String {
        assistant_row(session, at, json!([{"type": "text", "text": text}]))
    }

    pub(crate) fn ask_row(session: &str, at: &str, id: &str, question: &str, options: &[&str]) -> String {
        let options: Vec<_> = options.iter().map(|label| json!({"label": label, "description": format!("Take {label}")})).collect();
        let input = json!({"questions": [{"question": question, "header": "Pick", "multiSelect": false, "options": options}]});
        assistant_row(session, at, json!([{"type": "tool_use", "id": id, "name": "AskUserQuestion", "input": input, "caller": {"type": "direct"}}]))
    }

    pub(crate) fn result_row(session: &str, at: &str, id: &str, text: &str) -> String {
        with(
            base(session, at),
            json!({"type": "user", "message": {"role": "user", "content": [{"tool_use_id": id, "type": "tool_result", "content": text, "is_error": false}]},
                   "toolUseResult": {"stdout": text, "stderr": "", "interrupted": false}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::recorded::*;
    use super::*;
    use crate::native::hook::{block_reason, FollowUp, Sender};
    use serde_json::json;

    const SESSION: &str = "0a1b2c3d-0000-4000-8000-000000000001";
    const OTHER: &str = "0a1b2c3d-0000-4000-8000-000000000002";
    const TAG: &str = "fu-0a1b2c3d4e5f";

    fn follow_up(tag: &str) -> FollowUp {
        FollowUp { tag: tag.into(), from: Sender::Driver, text: "Also add a test for the empty file.\nThen finish.".into() }
    }

    /// The rows that hold a hook's output or a request to the model, and so
    /// repeat a follow-up's text without being its receipt.
    fn echoes(session: &str, at: &str, text: &str) -> Vec<String> {
        vec![
            with(base(session, at), json!({"type": "attachment", "attachment": {"type": "hook_blocking_error", "hookEvent": "Stop", "content": text, "stdout": text}})),
            summary_row(session, at, text),
            json!({"type": "api-request-blob", "sessionId": session, "message": {"role": "user", "content": [{"type": "text", "text": text}]}}).to_string(),
            // Not a shape seen so far: a row of another type that has everything a receipt has but the type.
            with(base(session, at), json!({"type": "api-request-blob", "message": {"role": "user", "content": text}})),
            result_row(session, at, "toolu_echo", text),
            said_row(session, at, text),
        ]
    }

    /// What Claude Code writes around the conversation.
    fn housekeeping(session: &str) -> Vec<String> {
        vec![
            json!({"type": "last-prompt", "leafUuid": "44444444-0000-4000-8000-000000000000", "sessionId": session}).to_string(),
            json!({"type": "custom-title", "customTitle": "bhq-pilot-t1-r1-a1b2", "sessionId": session}).to_string(),
            json!({"type": "relocated", "sessionId": session, "relocatedCwd": "/work/repo/.claude/worktrees/a-task"}).to_string(),
            json!({"type": "file-history-snapshot", "messageId": "55555555-0000-4000-8000-000000000000", "snapshot": {}}).to_string(),
        ]
    }

    fn read(lines: &[String]) -> Facts {
        let mut facts = Facts::default();
        for line in lines {
            facts.take_line(line, SESSION);
        }
        facts
    }

    #[test]
    fn the_hooks_feedback_row_is_the_receipt_of_a_message_sent_at_a_turns_end() {
        let reason = block_reason(&follow_up(TAG));
        let mut lines = housekeeping(SESSION);
        lines.push(prompt_row(SESSION, "2026-11-10T08:44:28.904Z", "Create the file one.txt."));
        lines.push(said_row(SESSION, "2026-11-10T08:45:50.000Z", "one.txt is written."));
        lines.push(feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason));
        lines.push(summary_row(SESSION, "2026-11-10T08:45:54.084Z", &reason));
        let facts = read(&lines);

        // Claimed a moment before the hook printed it.
        assert!(facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.001Z"));
        // The same instant counts; the claim is written before anything leaves.
        assert!(facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.084Z"));
        assert_eq!(facts.receipts(), [Receipt { tag: TAG.into(), how: How::HookFeedback, at: time("2026-11-10T08:45:54.084Z").unwrap() }]);

        // Not for another message, not for the other route, not for a later claim.
        assert!(!facts.receipt("fu-ffffffffffff", Route::TurnEnd, "2026-11-10T08:45:54.001Z"));
        assert!(!facts.receipt(TAG, Route::Resume, "2026-11-10T08:45:54.001Z"));
        assert!(!facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.085Z"));
        // A claim time that cannot be read vouches for nothing.
        assert!(!facts.receipt(TAG, Route::TurnEnd, ""));
        assert!(!facts.receipt(TAG, Route::TurnEnd, "yesterday"));
    }

    #[test]
    fn a_wakes_own_prompt_row_is_the_receipt_of_a_message_sent_with_a_wake() {
        let prompt = block_reason(&follow_up(TAG));
        let facts = read(&[prompt_row(SESSION, "2026-11-10T07:05:59.467Z", &prompt)]);
        assert!(facts.receipt(TAG, Route::Resume, "2026-11-10T07:05:58.000Z"));
        assert!(!facts.receipt(TAG, Route::TurnEnd, "2026-11-10T07:05:58.000Z"));
        assert!(!facts.receipt(TAG, Route::Resume, "2026-11-10T07:06:00.000Z"));

        // A prompt that only mentions the mark is somebody talking about it.
        let mention = format!("Did this arrive? {prompt}");
        assert!(read(&[prompt_row(SESSION, "2026-11-10T07:05:59.467Z", &mention)]).receipts().is_empty());
    }

    /// Finding e6d35195: what a row says is not where it came from. A receipt
    /// is told by the shape Claude Code gave the row, as recorded: its hook
    /// feedback row is marked as its own (`isMeta`), a prompt is not.
    #[test]
    fn a_row_is_a_receipt_by_how_claude_code_marked_it_not_by_its_text() {
        let reason = block_reason(&follow_up(TAG));
        let feedback = format!("Stop hook feedback:\n{reason}");
        let at = "2026-11-10T08:45:54.084Z";
        let before = "2026-11-10T08:45:00.000Z";
        let none = |line: String, why: &str| {
            let facts = read(&[line]);
            assert_eq!(facts.receipts(), [], "{why}");
            assert!(!facts.receipt(TAG, Route::TurnEnd, before) && !facts.receipt(TAG, Route::Resume, before), "{why}");
        };
        let changed = |line: String, change: &dyn Fn(&mut serde_json::Value)| {
            let mut row: serde_json::Value = serde_json::from_str(&line).unwrap();
            change(&mut row);
            row.to_string()
        };

        // Somebody typed, or pasted, the hook's words into the session.
        none(prompt_row(SESSION, at, &feedback), "an ordinary prompt with the feedback's words");
        // The feedback's words in a row not marked as Claude Code's own.
        none(changed(feedback_row(SESSION, at, &reason), &|row| row["isMeta"] = json!(false)), "feedback not marked as Claude Code's own");
        none(changed(feedback_row(SESSION, at, &reason), &|row| drop(row.as_object_mut().unwrap().remove("isMeta"))), "feedback with no such mark at all");
        // A row of Claude Code's own that begins like a wake's prompt is not a prompt.
        none(changed(prompt_row(SESSION, at, &reason), &|row| row["isMeta"] = json!(true)), "a row of Claude Code's own that begins with the mark");
        // The user's side of the conversation is what both are; anything else is not the recorded shape.
        for role in [json!("assistant"), json!("system"), json!(null)] {
            none(changed(feedback_row(SESSION, at, &reason), &|row| row["message"]["role"] = role.clone()), "feedback in another role");
            none(changed(prompt_row(SESSION, at, &reason), &|row| row["message"]["role"] = role.clone()), "a prompt in another role");
        }
        none(changed(prompt_row(SESSION, at, &reason), &|row| drop(row["message"].as_object_mut().unwrap().remove("role"))), "a prompt with no role");
        // Both were recorded with their text as a plain string.
        none(changed(feedback_row(SESSION, at, &reason), &|row| row["message"]["content"] = json!([{"type": "text", "text": feedback}])), "feedback as a list");
        none(changed(prompt_row(SESSION, at, &reason), &|row| row["message"]["content"] = json!([{"type": "text", "text": reason}])), "a prompt as a list");

        // The two recorded shapes themselves, each for its own route only.
        let hooked = read(&[feedback_row(SESSION, at, &reason)]);
        assert!(hooked.receipt(TAG, Route::TurnEnd, before) && !hooked.receipt(TAG, Route::Resume, before));
        let woken = read(&[prompt_row(SESSION, at, &reason)]);
        assert!(woken.receipt(TAG, Route::Resume, before) && !woken.receipt(TAG, Route::TurnEnd, before));
        // Rows of each shape are counted whatever they hold, so that a shape
        // that is never seen can be noticed.
        assert_eq!((hooked.shapes_seen(), woken.shapes_seen()), ((1, 0), (0, 1)));
        let other_hook = read(&[feedback_row(SESSION, at, "Run the linter before you stop."), prompt_row(SESSION, at, "Create the file one.txt.")]);
        assert_eq!((other_hook.shapes_seen(), other_hook.receipts().len()), ((1, 1), 0));
    }

    #[test]
    fn a_follow_ups_text_elsewhere_in_the_transcript_is_not_its_receipt() {
        let reason = block_reason(&follow_up(TAG));
        let at = "2026-11-10T08:45:54.084Z";
        // Every row that repeats the text without being the record of its arrival.
        let mut lines = echoes(SESSION, at, &format!("Stop hook feedback:\n{reason}"));
        lines.extend(echoes(SESSION, at, &reason));
        // The record itself, in a side line of the session, and in another session's rows.
        lines.push(with(base(SESSION, at), json!({"type": "user", "isSidechain": true, "message": {"role": "user", "content": format!("Stop hook feedback:\n{reason}")}})));
        lines.push(feedback_row(OTHER, at, &reason));
        lines.push(prompt_row(OTHER, at, &reason));
        // The record with no time, or with no session.
        let mut timeless: serde_json::Value = serde_json::from_str(&feedback_row(SESSION, at, &reason)).unwrap();
        timeless.as_object_mut().unwrap().remove("timestamp");
        lines.push(timeless.to_string());
        let mut nobodys: serde_json::Value = serde_json::from_str(&feedback_row(SESSION, at, &reason)).unwrap();
        nobodys.as_object_mut().unwrap().remove("sessionId");
        lines.push(nobodys.to_string());
        // A mark whose tag is not a tag.
        lines.push(feedback_row(SESSION, at, "[follow-up fu-NOTATAG from the Driver] x"));
        lines.push(feedback_row(SESSION, at, "[follow-up fu-0a1b2c3d4e5f] no sender"));

        let facts = read(&lines);
        assert_eq!(facts.receipts(), [], "something other than the record was taken for it");
        assert!(!facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:00.000Z"));
        assert!(!facts.receipt(TAG, Route::Resume, "2026-11-10T08:45:00.000Z"));
    }

    #[test]
    fn a_row_from_before_the_claim_never_vouches_for_it() {
        // A copy of a session carries the original's rows under its own id,
        // with their old times.
        let reason = block_reason(&follow_up(TAG));
        let mut lines = vec![feedback_row(SESSION, "2026-11-10T07:05:04.188Z", &reason)];
        let claimed = "2026-11-10T07:30:00.000Z";
        assert!(!read(&lines).receipt(TAG, Route::TurnEnd, claimed));
        // Its own arrival, afterwards, does.
        lines.push(feedback_row(SESSION, "2026-11-10T07:30:02.500Z", &reason));
        assert!(read(&lines).receipt(TAG, Route::TurnEnd, claimed));
        // Times are compared as times: another zone's writing of the same instant.
        assert!(read(&lines).receipt(TAG, Route::TurnEnd, "2026-11-10T15:30:00.000+08:00"));
    }

    #[test]
    fn one_feedback_row_can_hold_several_reasons() {
        // Another hook's reason beside ours, in whatever way they are joined.
        let ours = block_reason(&follow_up(TAG));
        let joined = format!("- Run the linter before you stop.\n- {ours}");
        let facts = read(&[feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &joined)]);
        assert!(facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.000Z"));
    }

    #[test]
    fn a_turns_end_is_the_turn_duration_row() {
        let lines = vec![
            prompt_row(SESSION, "2026-11-10T07:03:41.614Z", "Create the file notes.txt."),
            said_row(SESSION, "2026-11-10T07:04:07.000Z", "Done."),
            summary_row(SESSION, "2026-11-10T07:04:08.100Z", ""),
            turn_end_row(SESSION, "2026-11-10T07:04:08.105Z"),
            prompt_row(SESSION, "2026-11-10T07:05:04.188Z", "Append one more line."),
            turn_end_row(SESSION, "2026-11-10T07:05:18.705Z"),
            turn_end_row(OTHER, "2026-11-10T07:09:00.000Z"),
        ];
        let facts = read(&lines);
        assert_eq!(facts.turn_end_after("2026-11-10T07:00:00.000Z"), time("2026-11-10T07:04:08.105Z"));
        assert_eq!(facts.turn_end_after("2026-11-10T07:04:08.105Z"), time("2026-11-10T07:04:08.105Z"));
        assert_eq!(facts.turn_end_after("2026-11-10T07:04:08.106Z"), time("2026-11-10T07:05:18.705Z"));
        assert_eq!(facts.turn_end_after("2026-11-10T07:05:18.706Z"), None, "another session's turn end was counted");
        assert_eq!(facts.turn_end_after("not a time"), None);
    }

    /// A row of the user's side as 2.1.331 writes it under prompt `prompt`.
    fn under(row: String, prompt: Option<&str>) -> String {
        let mut row: serde_json::Value = serde_json::from_str(&row).unwrap();
        match prompt {
            Some(prompt) => row["promptId"] = json!(prompt),
            None => {
                row.as_object_mut().unwrap().remove("promptId");
            }
        }
        row.to_string()
    }

    #[test]
    fn each_turn_end_has_the_prompt_its_turn_answered_and_a_turn_that_went_on_is_one_end() {
        const FIRST: &str = "f424e5bf-0000-4000-8000-000000000001";
        const SECOND: &str = "fe5787e4-0000-4000-8000-000000000002";
        let reason = block_reason(&follow_up(TAG));
        let lines = vec![
            under(prompt_row(SESSION, "2026-11-24T13:40:00.000Z", "Fix the report."), Some(FIRST)),
            under(result_row(SESSION, "2026-11-24T13:45:00.000Z", "toolu_1", "ok"), Some(FIRST)),
            said_row(SESSION, "2026-11-24T13:46:30.000Z", "Done."),
            summary_row(SESSION, "2026-11-24T13:46:31.000Z", ""),
            turn_end_row(SESSION, "2026-11-24T13:46:31.005Z"),
            // The next prompt: at its end a hook hands a message over, the turn goes on, and it
            // ends once (a task's record of 2026-11-24: two hook summaries, one turn's end).
            under(prompt_row(SESSION, "2026-11-24T14:30:00.000Z", "Revise it."), Some(SECOND)),
            said_row(SESSION, "2026-11-24T14:34:40.000Z", "Revised."),
            under(feedback_row(SESSION, "2026-11-24T14:34:42.000Z", &reason), Some(SECOND)),
            summary_row(SESSION, "2026-11-24T14:34:42.000Z", &reason),
            said_row(SESSION, "2026-11-24T14:35:10.000Z", "Taken in."),
            summary_row(SESSION, "2026-11-24T14:35:11.000Z", ""),
            turn_end_row(SESSION, "2026-11-24T14:35:17.000Z"),
            // A row of the user's side that names no prompt: the turn's prompt is not known, and
            // is not taken to be the one before.
            under(prompt_row(SESSION, "2026-11-24T15:00:00.000Z", "Once more."), None),
            turn_end_row(SESSION, "2026-11-24T15:02:47.000Z"),
            // What is no id is none; another session's rows and a helper's say nothing.
            under(prompt_row(SESSION, "2026-11-24T15:10:00.000Z", "And again."), Some("not an id")),
            under(prompt_row(OTHER, "2026-11-24T15:10:01.000Z", "Elsewhere."), Some(FIRST)),
            with(base(SESSION, "2026-11-24T15:10:02.000Z"), json!({"type": "user", "isSidechain": true, "promptId": FIRST, "message": {"role": "user", "content": "to a helper"}})),
            turn_end_row(SESSION, "2026-11-24T15:11:00.000Z"),
            // A turn's end with no time cannot be placed, and is no turn end here.
            with(json!({"sessionId": SESSION}), json!({"type": "system", "subtype": "turn_duration"})),
        ];
        let facts = read(&lines);
        let at = |text: &str| time(text).unwrap();
        assert_eq!(
            facts.turn_ends().collect::<Vec<_>>(),
            [
                (at("2026-11-24T13:46:31.005Z"), Some(FIRST)),
                (at("2026-11-24T14:35:17.000Z"), Some(SECOND)),
                (at("2026-11-24T15:02:47.000Z"), None),
                (at("2026-11-24T15:11:00.000Z"), None),
            ]
        );
        // The turn that went on, and when: the row of the hook's reason.
        assert_eq!(facts.went_on(), [at("2026-11-24T14:34:42.000Z")]);
        assert_eq!(Facts::default().turn_ends().count(), 0);
    }

    /// A turn that an API error ended: known while its row is the last of
    /// the conversation, with Claude Code's word for the error, and gone
    /// with whatever is said after it. It is no turn end of the other kind:
    /// no `turn_duration` row is written for it.
    #[test]
    fn a_turn_an_api_error_ended_is_known_while_nothing_follows_it() {
        let at = |text: &str| time(text).unwrap();
        let mut lines = vec![
            prompt_row(SESSION, "2026-11-24T11:11:00.000Z", "Fix the export."),
            assistant_row(SESSION, "2026-11-24T11:11:27.122Z", json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "git status"}}])),
            result_row(SESSION, "2026-11-24T11:11:27.190Z", "toolu_1", "## main"),
        ];
        assert_eq!(read(&lines).failed_turn(), None);
        lines.push(api_error_row(SESSION, "2026-11-24T12:02:27.164Z", json!("server_error")));
        let facts = read(&lines);
        assert_eq!(facts.failed_turn(), Some((at("2026-11-24T12:02:27.164Z"), "server_error")));
        assert_eq!(facts.turn_ends().count(), 0);
        assert_eq!(facts.last_said(), Some("API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)"));
        // What Claude Code writes around the conversation takes nothing away; nor does another
        // session's row, or a helper's.
        lines.extend(housekeeping(SESSION));
        lines.push(summary_row(SESSION, "2026-11-24T12:02:28.000Z", ""));
        lines.push(said_row(OTHER, "2026-11-24T12:03:00.000Z", "elsewhere"));
        lines.push(with(base(SESSION, "2026-11-24T12:03:01.000Z"), json!({"type": "assistant", "isSidechain": true, "message": {"role": "assistant", "content": [{"type": "text", "text": "a helper"}]}})));
        assert_eq!(read(&lines).failed_turn().map(|(_, error)| error), Some("server_error"));

        // Whatever follows in the conversation takes it away: a prompt (a wake), words, a turn's end.
        for next in [prompt_row(SESSION, "2026-11-24T15:10:21.453Z", "The connection is back."), said_row(SESSION, "2026-11-24T15:10:24.541Z", "hi"), turn_end_row(SESSION, "2026-11-24T15:10:26.440Z")] {
            let mut gone_on = lines.clone();
            gone_on.push(next);
            assert_eq!(read(&gone_on).failed_turn(), None);
        }
        // A second failure after a wake is that one.
        lines.push(prompt_row(SESSION, "2026-11-24T15:10:21.453Z", "The connection is back."));
        lines.push(api_error_row(SESSION, "2026-11-24T15:13:30.000Z", json!("overloaded_error")));
        assert_eq!(read(&lines).failed_turn(), Some((at("2026-11-24T15:13:30.000Z"), "overloaded_error")));

        // The word is Claude Code's when it is one plain word; anything else is `unknown`.
        // And a row under this name that is no word leaves every other row readable.
        for (given, word) in [(json!("rate_limit_error"), "rate_limit_error"), (json!(""), "unknown"), (json!("two words"), "unknown"), (json!({"type": "x"}), "unknown"), (json!(null), "unknown"), (json!(529), "unknown"), (json!("x".repeat(65)), "unknown")] {
            let facts = read(&[api_error_row(SESSION, "2026-11-24T12:02:27.164Z", given.clone())]);
            assert_eq!((facts.failed_turn().map(|(_, error)| error.to_string()), facts.unread()), (Some(word.to_string()), 0), "{given}");
        }
        let facts = read(&[with(base(SESSION, "2026-11-24T12:00:00.000Z"), json!({"type": "system", "subtype": "api_error", "error": {"status": 529}})), said_row(SESSION, "2026-11-24T12:00:01.000Z", "On it.")]);
        assert_eq!((facts.unread(), facts.last_said(), facts.failed_turn()), (0, Some("On it."), None));
        // With no time it cannot be placed, and is not taken for how the session stands.
        let untimed = with(json!({"sessionId": SESSION}), json!({"type": "assistant", "isApiErrorMessage": true, "error": "server_error", "message": {"role": "assistant", "content": []}}));
        assert_eq!(read(&[untimed]).failed_turn(), None);
    }

    #[test]
    fn what_the_session_last_said_is_its_last_text() {
        let mut lines = vec![
            said_row(SESSION, "2026-11-10T07:04:00.000Z", "I'll check the repo first."),
            assistant_row(SESSION, "2026-11-10T07:04:01.000Z", json!([{"type": "thinking", "thinking": "", "signature": "x"}])),
            assistant_row(SESSION, "2026-11-10T07:04:02.000Z", json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "git status"}}])),
            result_row(SESSION, "2026-11-10T07:04:03.000Z", "toolu_1", "## main"),
        ];
        assert_eq!(read(&lines).last_said(), Some("I'll check the repo first."));
        lines.push(said_row(SESSION, "2026-11-10T07:04:07.000Z", "BG-ONE-DONE"));
        lines.push(said_row(SESSION, "2026-11-10T07:04:07.500Z", "  \n"));
        lines.push(said_row(OTHER, "2026-11-10T07:04:08.000Z", "said in another session"));
        lines.push(with(base(SESSION, "2026-11-10T07:04:09.000Z"), json!({"type": "assistant", "isSidechain": true, "message": {"role": "assistant", "content": [{"type": "text", "text": "a helper's words"}]}})));
        assert_eq!(read(&lines).last_said(), Some("BG-ONE-DONE"));
        assert_eq!(Facts::default().last_said(), None);

        // A very long report is cut, at a character's edge.
        let long = "é".repeat(LAST_SAID_BYTES);
        let cut = read(&[said_row(SESSION, "2026-11-10T07:04:10.000Z", &long)]);
        let kept = cut.last_said().unwrap();
        assert!(kept.len() <= LAST_SAID_BYTES && kept.len() > LAST_SAID_BYTES - 4 && long.starts_with(kept));
    }

    /// What is kept of a session's words is made safe BEFORE it is cut: a
    /// credential that lies across the cut is taken out whole, and no part
    /// of it is kept. (Taken out after the cut, its first part would stay:
    /// what is left of it is no longer recognised.)
    #[test]
    fn a_credential_across_the_cut_of_what_is_kept_leaves_no_part_of_itself() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let (head, tail) = token.split_at(20);
        // The last thing said: the token begins twenty bytes before the cut.
        let said = format!("{}{token} and so on", "x".repeat(LAST_SAID_BYTES - 20));
        let facts = read(&[said_row(SESSION, "2026-11-10T07:04:10.000Z", &said)]);
        let kept = facts.last_said().unwrap();
        assert!(!kept.contains(head) && !kept.contains(tail), "a part of a credential was kept of what the session said: …{}", &kept[kept.len().saturating_sub(60)..]);
        assert!(kept.len() <= LAST_SAID_BYTES);
        // A question, and an option of it.
        let question = format!("{}{token}?", "q".repeat(ASKED_BYTES - 20));
        let option = format!("{}{token}", "o".repeat(ASKED_BYTES - 20));
        let facts = read(&[ask_row(SESSION, "2026-11-10T07:05:00.000Z", "toolu_ask", &question, &[&option, "plain"])]);
        let asked = &facts.pending_question().expect("the question").asked[0];
        for kept in [&asked.question, &asked.options[0]] {
            assert!(!kept.contains(head) && !kept.contains(tail), "a part of a credential was kept of what the session asked: …{}", &kept[kept.len().saturating_sub(60)..]);
            assert!(kept.len() <= ASKED_BYTES);
        }
        assert_eq!(asked.options[1], "plain");
        // One that lies wholly before the cut is taken out too, and says so.
        let facts = read(&[said_row(SESSION, "2026-11-10T07:06:00.000Z", &format!("the key is {token}, keep it"))]);
        let kept = facts.last_said().unwrap();
        assert!(kept.contains("[redacted") && !kept.contains(&token), "{kept}");
    }

    /// What the session runs on is read from its newest reply that the API
    /// answered: the model it answered with, the session's effort beside it,
    /// and that reply's own time. Newest by that time, not by the row's place
    /// in the file; and the three are always one reply's.
    #[test]
    fn what_a_session_runs_on_is_its_newest_reply_that_the_api_answered() {
        let at = |text: &str| time(text).unwrap();
        let seen = |facts: &Facts| facts.runs_on().map(|seen| (seen.model.clone(), seen.effort.clone(), seen.at));
        let mut lines = vec![prompt_row(SESSION, "2026-12-02T10:00:00.000Z", "Start.")];
        assert_eq!(seen(&read(&lines)), None);
        assert_eq!(Facts::default().runs_on(), None);
        lines.push(reply_row(SESSION, "2026-12-02T10:00:05.000Z", "claude-haiku-5-5", Some("low"), "First words."));
        lines.push(reply_row(SESSION, "2026-12-02T10:01:00.000Z", "claude-sonnet-5-5", Some("max"), "Second words."));
        let newest = Some(("claude-sonnet-5-5".to_string(), Some("max".to_string()), at("2026-12-02T10:01:00.000Z")));
        assert_eq!(seen(&read(&lines)), newest);

        // Placed later, with an earlier time: not the newest.
        lines.push(reply_row(SESSION, "2026-12-02T10:00:30.000Z", "claude-opus-5-5", Some("high"), "Late row."));
        // No reply the API answered: an API error's row, and another of Claude Code's own.
        lines.push(api_error_row(SESSION, "2026-12-02T10:02:00.000Z", json!("server_error")));
        lines.push(with(base(SESSION, "2026-12-02T10:02:30.000Z"), json!({"type": "assistant", "effort": "low", "message": {"model": "<synthetic>", "role": "assistant", "content": [{"type": "text", "text": "No response requested."}]}})));
        // Not the session's own main line: a helper's row, and another session's.
        lines.push(with(base(SESSION, "2026-12-02T10:03:00.000Z"), json!({"type": "assistant", "isSidechain": true, "effort": "low", "message": {"model": "claude-haiku-5-5", "role": "assistant", "content": [{"type": "text", "text": "a helper"}]}})));
        lines.push(reply_row(OTHER, "2026-12-02T10:04:00.000Z", "claude-haiku-5-5", Some("low"), "Another session."));
        assert_eq!(seen(&read(&lines)), newest);

        // A newer reply that names no effort: that reply's effort is not known, whatever an older one said.
        lines.push(reply_row(SESSION, "2026-12-02T10:06:00.000Z", "claude-opus-5-5", None, "Newest."));
        assert_eq!(seen(&read(&lines)), Some(("claude-opus-5-5".to_string(), None, at("2026-12-02T10:06:00.000Z"))));
        // Two at the same time: the one read later.
        lines.push(reply_row(SESSION, "2026-12-02T10:06:00.000Z", "claude-fable-5-1", Some("high"), "Same time."));
        assert_eq!(seen(&read(&lines)), Some(("claude-fable-5-1".to_string(), Some("high".to_string()), at("2026-12-02T10:06:00.000Z"))));
    }

    /// Only a model that is a plain id, and an effort that is a plain word,
    /// is taken, and only what the transcript's own keeping (the credential
    /// redactor, then the cut) leaves as it is: never a text, never what has
    /// a credential's shape, never from a row that cannot be placed in time.
    /// The row's words are read all the same, and nothing of them is kept
    /// with what the session runs on.
    #[test]
    fn what_a_session_runs_on_is_taken_only_in_the_shape_of_a_model_and_an_effort() {
        let first = reply_row(SESSION, "2026-12-02T10:00:00.000Z", "claude-haiku-5-5", Some("low"), "First.");
        let after = |line: String| {
            let facts = read(&[first.clone(), line]);
            (facts.runs_on().map(|seen| (seen.model.clone(), seen.effort.clone())), facts.last_said().map(str::to_string))
        };
        let reply = |model: serde_json::Value, effort: serde_json::Value| {
            with(base(SESSION, "2026-12-02T10:01:00.000Z"), json!({"type": "assistant", "effort": effort, "message": {"model": model, "role": "assistant", "content": [{"type": "text", "text": "Words."}]}}))
        };
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let earlier = Some(("claude-haiku-5-5".to_string(), Some("low".to_string())));
        for model in [json!("claude haiku"), json!("m".repeat(129)), json!(""), json!("claude-opus-5-5\n"), json!({"id": "claude-opus-5-5"}), json!(7), json!(token)] {
            assert_eq!(after(reply(model.clone(), json!("max"))), (earlier.clone(), Some("Words.".to_string())), "the model {model}");
        }
        for effort in [json!("very high"), json!("e".repeat(33)), json!({"level": "max"}), json!(token)] {
            assert_eq!(after(reply(json!("claude-opus-5-5"), effort.clone())), (Some(("claude-opus-5-5".to_string(), None)), Some("Words.".to_string())), "the effort {effort}");
        }
        // The longest id that is taken, with every mark an id is written with.
        let long = format!("arn:aws:bedrock:us-east-1:0:inference-profile/us.anthropic.claude-opus-5-5@v1[1m]_{}", "x".repeat(46));
        assert_eq!(long.len(), 128);
        assert_eq!(after(reply(json!(long), json!("x_high-2"))).0, Some((long.clone(), Some("x_high-2".to_string()))));
        // With no time a row cannot be placed: nothing is taken from it.
        let untimed = json!({"type": "assistant", "sessionId": SESSION, "effort": "max", "message": {"model": "claude-opus-5-5", "role": "assistant", "content": [{"type": "text", "text": "Untimed."}]}});
        assert_eq!(after(untimed.to_string()).0, earlier);
        // What is kept holds nothing of what the session said.
        let facts = read(&[reply_row(SESSION, "2026-12-02T10:00:00.000Z", "claude-haiku-5-5", Some("low"), "A private sentence.")]);
        assert!(!format!("{:?}", facts.runs_on()).contains("private"));
    }

    #[test]
    fn a_question_waits_until_it_is_answered_or_the_turn_ends() {
        let ask = ask_row(SESSION, "2026-11-10T08:05:53.534Z", "toolu_ask1", "Which color do you prefer?", &["red", "blue"]);
        let asked = read(&[ask.clone()]);
        let question = asked.pending_question().expect("a question is waiting");
        assert_eq!(question.id, "toolu_ask1");
        assert_eq!(question.asked, [Asked { question: "Which color do you prefer?".into(), options: vec!["red".into(), "blue".into()] }]);
        assert_eq!(question.at, time("2026-11-10T08:05:53.534Z"));

        // Answered.
        let answer = result_row(SESSION, "2026-11-10T08:06:20.000Z", "toolu_ask1", "Your questions have been answered: \"Which color do you prefer?\"=\"blue\".");
        assert_eq!(read(&[ask.clone(), answer.clone()]).pending_question(), None);
        // Another tool's result is not its answer.
        let other = result_row(SESSION, "2026-11-10T08:06:00.000Z", "toolu_other", "ok");
        assert!(read(&[ask.clone(), other]).pending_question().is_some());
        // A second question after the first was answered: that one waits.
        let second = ask_row(SESSION, "2026-11-10T08:08:04.764Z", "toolu_ask2", "Which shape do you prefer?", &["circle", "square"]);
        assert_eq!(read(&[ask.clone(), answer, second.clone()]).pending_question().unwrap().id, "toolu_ask2");
        // The turn ended with the question never answered: it waits no more.
        assert_eq!(read(&[ask.clone(), turn_end_row(SESSION, "2026-11-10T08:09:00.000Z")]).pending_question(), None);
        // Another session's question, and another tool's call, are not this session asking.
        let theirs = ask_row(OTHER, "2026-11-10T08:05:53.534Z", "toolu_ask3", "Theirs?", &["a"]);
        let bash = assistant_row(SESSION, "2026-11-10T08:05:53.534Z", json!([{"type": "tool_use", "id": "toolu_b", "name": "Bash", "input": {"questions": "none"}}]));
        assert_eq!(read(&[theirs, bash]).pending_question(), None);
    }

    #[test]
    fn lines_that_are_not_rows_are_counted_and_passed_over() {
        let reason = block_reason(&follow_up(TAG));
        let lines = vec![
            "".to_string(),
            "   ".to_string(),
            "not json".to_string(),
            "[1, 2]".to_string(),
            "\"a string\"".to_string(),
            "{\"type\": 5, \"sessionId\": \"x\"}".to_string(),
            // A row of the conversation whose message is not the shape known.
            with(base(SESSION, "2026-11-10T08:45:00.000Z"), json!({"type": "user", "message": {"role": "user", "content": 7}})),
            feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason),
        ];
        let facts = read(&lines);
        assert!(facts.receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.000Z"), "a bad line hid the rows after it");
        assert_eq!((facts.rows(), facts.unread()), (1, 5));
    }

    /// Advisory be5d786c: a file that begins the same is not thereby the
    /// same file, read on.
    #[test]
    fn a_transcript_rewritten_behind_the_reading_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let claimed = "2026-11-10T08:45:00.000Z";
        let first = said_row(SESSION, "2026-11-10T08:44:00.000Z", &"The plan, at length. ".repeat(40));
        let second = said_row(SESSION, "2026-11-10T08:44:30.000Z", "Working on it.");
        let last = said_row(SESSION, "2026-11-10T08:46:00.000Z", "All done.");
        let receipt = feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason);

        // Longer, beginning the same, with a row put in before the place the reading had reached.
        write(&file, &[first.clone(), second.clone(), last.clone()]);
        let mut follow = Follow::new(SESSION);
        follow.look(&projects, None);
        assert_eq!((follow.facts().rows(), follow.started_over()), (3, 0));
        write(&file, &[first.clone(), receipt.clone(), second.clone(), last.clone()]);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().unread(), follow.started_over()), (4, 0, 1));
        assert!(follow.facts().receipt(TAG, Route::TurnEnd, claimed), "a row put in behind the reading was never read");

        // The same length and the same beginning, with the last row changed in place.
        let changed = said_row(SESSION, "2026-11-10T08:46:00.000Z", "All gone.");
        assert_eq!(changed.len(), last.len());
        write(&file, &[first.clone(), receipt.clone(), second.clone(), changed]);
        follow.look(&projects, None);
        assert_eq!((follow.facts().last_said(), follow.started_over()), (Some("All gone."), 2), "a change in place just behind the reading was not noticed");

        // Adding to the file is not rewriting it: the reading goes on.
        add(&file, &format!("{}\n", turn_end_row(SESSION, "2026-11-10T08:47:00.000Z")));
        follow.look(&projects, None);
        assert_eq!((follow.facts().rows(), follow.started_over()), (5, 2));
        follow.look(&projects, None);
        assert_eq!((follow.facts().rows(), follow.started_over()), (5, 2), "a look with nothing new began again");
    }

    /// The same advisory, and its limit: a look takes what it has read as
    /// read. A change made in place, far behind the reading and without
    /// changing the length, is not noticed by a look. A read of the whole
    /// file is what says a receipt is absent.
    #[test]
    fn a_change_far_behind_the_reading_is_settled_by_reading_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let claimed = "2026-11-10T08:45:00.000Z";
        let first = said_row(SESSION, "2026-11-10T08:44:00.000Z", &"The plan, at length. ".repeat(40));
        let receipt = feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason);
        // A row exactly as long as the receipt, to be replaced by it in place.
        let empty = said_row(SESSION, "2026-11-10T08:44:30.000Z", "");
        let plain = said_row(SESSION, "2026-11-10T08:44:30.000Z", &"x".repeat(receipt.len() - empty.len()));
        assert_eq!(plain.len(), receipt.len());
        // More after it than a look checks again.
        let filler = said_row(SESSION, "2026-11-10T08:46:00.000Z", &"Step done. ".repeat(400));
        let after: Vec<String> = std::iter::repeat_n(filler, SEEN_BYTES / 4000 + 8).collect();
        assert!(after.iter().map(String::len).sum::<usize>() > SEEN_BYTES);
        let before = [vec![first.clone(), plain], after.clone()].concat();
        let rewritten = [vec![first, receipt], after].concat();

        write(&file, &before);
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!(receipt_in_whole_file(&projects, SESSION, None, TAG, Route::TurnEnd, claimed), InWhole::Absent);

        // Rewritten in place: same file, same length, same beginning, same end.
        write(&file, &rewritten);
        assert_eq!(receipt_in_whole_file(&projects, SESSION, None, TAG, Route::TurnEnd, claimed), InWhole::Found);
        assert_eq!(receipt_in_whole_file(&projects, SESSION, None, "fu-ffffffffffff", Route::TurnEnd, claimed), InWhole::Absent);
        assert_eq!(receipt_in_whole_file(&projects, SESSION, None, TAG, Route::Resume, claimed), InWhole::Absent);
        assert_eq!(receipt_in_whole_file(&projects, OTHER, None, TAG, Route::TurnEnd, claimed), InWhole::Missing);
        // The limit, said in a test: the look that reads on does not see it.
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.started_over(), follow.facts().receipt(TAG, Route::TurnEnd, claimed)), (0, false));
        // A change to the file's beginning, as far back as can be, it does see.
        let mut bytes = std::fs::read(&file).unwrap();
        let at = bytes.windows(4).position(|w| w == b"plan").unwrap();
        bytes[at..at + 4].copy_from_slice(b"PLAN");
        assert!(at < HEAD_BYTES && bytes.len() > SEEN_BYTES + HEAD_BYTES);
        std::fs::write(&file, bytes).unwrap();
        follow.look(&projects, None);
        assert_eq!((follow.started_over(), follow.facts().receipt(TAG, Route::TurnEnd, claimed)), (1, true));

        #[cfg(unix)]
        {
            // Rewritten as careful tools do it, a new file moved into place: that a look does see.
            let beside = file.with_extension("writing");
            write(&beside, &before);
            std::fs::rename(&beside, &file).unwrap();
            let mut follow = Follow::new(SESSION);
            follow.look(&projects, None);
            write(&beside, &rewritten);
            std::fs::rename(&beside, &file).unwrap();
            follow.look(&projects, None);
            assert_eq!((follow.started_over(), follow.facts().receipt(TAG, Route::TurnEnd, claimed)), (1, true));
        }
    }

    /// The folder Claude Code keeps a project's transcripts in.
    fn project(projects: &Path, name: &str) -> PathBuf {
        let dir = projects.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, lines: &[String]) {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(path, text).unwrap();
    }

    fn add(path: &Path, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
    }

    fn older(path: &Path, seconds: u64) {
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(then).unwrap();
    }

    #[test]
    fn the_hooks_path_comes_first_then_the_newest_file_of_that_session() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let name = format!("{SESSION}.jsonl");
        let at_root = project(&projects, "-work-repo").join(&name);
        let in_worktree = project(&projects, "-work-repo--claude-worktrees-a-task").join(&name);
        write(&at_root, &housekeeping(SESSION));
        write(&in_worktree, &housekeeping(SESSION));
        older(&at_root, 600);
        // Another session's file, and things that are not files.
        write(&project(&projects, "-work-other").join(format!("{OTHER}.jsonl")), &housekeeping(OTHER));
        std::fs::create_dir_all(project(&projects, "-work-odd").join(&name)).unwrap();
        std::fs::write(projects.join("a-file-not-a-folder"), "x").unwrap();

        // No hint: the newest file of the session.
        assert_eq!(locate(&projects, SESSION, None), Some(in_worktree.clone()));
        // The hook's path, when it is this session's file under `projects`.
        assert_eq!(locate(&projects, SESSION, Some(&at_root)), Some(at_root.clone()));
        // A hint that is gone, is another session's file, or lies elsewhere, is not followed.
        let gone = project(&projects, "-work-gone").join(&name);
        let elsewhere = dir.path().join("elsewhere").join("folder").join(&name);
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        write(&elsewhere, &housekeeping(SESSION));
        let theirs = projects.join("-work-other").join(format!("{OTHER}.jsonl"));
        for hint in [&gone, &elsewhere, &theirs, &projects.join("-work-repo")] {
            assert_eq!(locate(&projects, SESSION, Some(hint)), Some(in_worktree.clone()), "{}", hint.display());
        }
        #[cfg(unix)]
        {
            // A link is not a transcript, as a hint or as a find.
            let linked = project(&projects, "-work-linked").join(&name);
            std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
            assert_eq!(locate(&projects, SESSION, Some(&linked)), Some(in_worktree.clone()));
        }

        // Nothing of an unknown session; an id that is not an id reaches no file.
        assert_eq!(locate(&projects, "0a1b2c3d-0000-4000-8000-00000000ffff", None), None);
        // The third of these would reach the first project's file from any other folder.
        for not_an_id in ["", "..", &format!("../-work-repo/{SESSION}"), "0a1b2c3d", &format!("{SESSION}/..")] {
            assert_eq!(locate(&projects, not_an_id, None), None, "{not_an_id:?}");
            assert_eq!(Follow::new(not_an_id).look(&projects, None), Look::Missing, "{not_an_id:?}");
        }
        assert_eq!(locate(&dir.path().join("no-such-folder"), SESSION, None), None);
        assert_eq!(projects_dir(Path::new("/Users/someone")), Path::new("/Users/someone/.claude/projects"));
    }

    #[test]
    fn a_line_still_being_written_is_not_read_until_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let row = feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason);
        let claimed = "2026-11-10T08:45:54.000Z";

        write(&file, &housekeeping(SESSION));
        let (half, rest) = row.split_at(row.len() / 2);
        add(&file, half);
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!(follow.facts().rows(), 4);
        assert!(!follow.facts().receipt(TAG, Route::TurnEnd, claimed), "half a row was read");
        // Looked at again with nothing new: nothing changes, nothing is read twice.
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().unread()), (4, 0));

        // The rest of the row, still without its newline.
        add(&file, rest);
        follow.look(&projects, None);
        assert!(!follow.facts().receipt(TAG, Route::TurnEnd, claimed), "a row without its newline was read");
        // Whole now.
        add(&file, "\n");
        follow.look(&projects, None);
        assert!(follow.facts().receipt(TAG, Route::TurnEnd, claimed));
        assert_eq!((follow.facts().rows(), follow.facts().unread(), follow.facts().receipts().len()), (5, 0, 1));
        assert_eq!(follow.path(), Some(file.as_path()));
    }

    #[test]
    fn a_transcript_that_moves_is_followed_and_nothing_is_counted_twice() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let name = format!("{SESSION}.jsonl");
        let at_root = project(&projects, "-work-repo").join(&name);
        let reason = block_reason(&follow_up(TAG));

        let mut lines = housekeeping(SESSION);
        lines.push(feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason));
        write(&at_root, &lines);
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, Some(&at_root)), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (5, 1));

        // The session enters a worktree: Claude Code moves the file, and writes on.
        let in_worktree = project(&projects, "-work-repo--claude-worktrees-a-task").join(&name);
        std::fs::rename(&at_root, &in_worktree).unwrap();
        add(&in_worktree, &format!("{}\n", turn_end_row(SESSION, "2026-11-10T08:46:21.474Z")));
        // The hook's old path is stale now; the file is found by the session's id.
        assert_eq!(follow.look(&projects, Some(&at_root)), Look::Read { caught_up: true });
        assert_eq!(follow.path(), Some(in_worktree.as_path()));
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (6, 1), "rows were read twice after the move");
        assert!(follow.facts().turn_end_after("2026-11-10T08:45:54.084Z").is_some());

        // A different file in its place (a copy, not the moved file): read from its start.
        let copy = project(&projects, "-work-copy").join(&name);
        std::fs::copy(&in_worktree, &copy).unwrap();
        std::fs::remove_file(&in_worktree).unwrap();
        add(&copy, &format!("{}\n", said_row(SESSION, "2026-11-10T08:47:00.000Z", "Both files are in place.")));
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (7, 1));
        assert_eq!(follow.facts().last_said(), Some("Both files are in place."));

        // The same file, cut short and written anew: read from its start.
        write(&copy, &[said_row(SESSION, "2026-11-10T08:48:00.000Z", "Starting over.")]);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (1, 0));

        // Another file in its place that is longer than what was read: it
        // begins differently, so it too is read from its start.
        let mut another = vec![feedback_row(SESSION, "2026-11-10T09:00:00.000Z", &reason)];
        another.extend(housekeeping(SESSION));
        another.push(said_row(SESSION, "2026-11-10T09:00:05.000Z", "A different file."));
        write(&copy, &another);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (6, 1), "a different file was read on from the old place");
    }

    #[test]
    fn a_transcript_cut_back_to_its_beginning_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        // A first row longer than what is kept to know the file again.
        let first = said_row(SESSION, "2026-11-10T08:44:00.000Z", &"The plan, at length. ".repeat(40));
        assert!(first.len() > HEAD_BYTES);
        write(&file, &[first.clone(), feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason), turn_end_row(SESSION, "2026-11-10T08:46:21.474Z")]);
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (3, 1));

        // The file begins the same and is shorter than what was read: what
        // was read of the part that is gone no longer stands.
        write(&file, &[first]);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().receipts().len()), (1, 0), "rows that are no longer in the file were kept");
        assert_eq!(follow.facts().turn_end_after("2026-11-10T08:00:00.000Z"), None);
    }

    #[test]
    fn a_transcript_that_is_gone_or_cannot_be_read_is_said_to_be_so() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, None), Look::Missing, "no projects folder at all");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        assert_eq!(follow.look(&projects, None), Look::Missing);

        let reason = block_reason(&follow_up(TAG));
        write(&file, &[feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason)]);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        // Gone again: what was read is kept, and the look says so.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(follow.look(&projects, None), Look::Missing);
        assert_eq!(follow.facts().receipts().len(), 1);
        // A session id that is not an id is never looked for.
        assert_eq!(Follow::new("../x").look(&projects, None), Look::Missing);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write(&file, &[feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason)]);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            // An administrator can read any file; then there is nothing to check here.
            if std::fs::File::open(&file).is_err() {
                let look = follow.look(&projects, None);
                assert!(matches!(look, Look::Unreadable(_)), "{look:?}");
                assert_eq!(follow.facts().receipts().len(), 1, "what was read before was dropped");
            }
        }
    }

    #[test]
    fn a_row_too_long_to_hold_is_passed_over_and_a_long_file_is_read_in_parts() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let long = said_row(SESSION, "2026-11-10T08:45:00.000Z", &"x".repeat(5000));
        let lines = vec![
            said_row(SESSION, "2026-11-10T08:44:00.000Z", "short"),
            long.clone(),
            feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason),
        ];
        write(&file, &lines);

        // Rows of at most 2000 bytes are held.
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look_with(&projects, None, 2000, LOOK_BYTES), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().unread()), (2, 1));
        assert_eq!(follow.facts().last_said(), Some("short"));
        assert!(follow.facts().receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.000Z"), "the row after the long one was lost");

        // One look takes a bounded amount: here a first row, then the rest.
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look_with(&projects, None, LONGEST_ROW, 10), Look::Read { caught_up: false });
        assert_eq!(follow.facts().rows(), 1);
        assert_eq!(follow.look_with(&projects, None, LONGEST_ROW, 10), Look::Read { caught_up: false });
        assert_eq!(follow.look_with(&projects, None, LONGEST_ROW, 10), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().unread(), follow.facts().receipts().len()), (3, 0, 1));
        assert_eq!(follow.look_with(&projects, None, LONGEST_ROW, 10), Look::Read { caught_up: true });
        assert_eq!(follow.facts().rows(), 3);
    }

    /// Not a check against a fixture: a look at real transcripts, for a new
    /// Claude Code version or a first real task.
    /// `BOT_HQ_TRANSCRIPTS=<a projects folder> cargo test --lib native::transcript -- --ignored --nocapture`
    /// prints what the reader made of each file: counts, never text.
    #[test]
    #[ignore = "reads the transcripts under $BOT_HQ_TRANSCRIPTS and prints counts"]
    fn read_what_is_really_there() {
        let Some(projects) = std::env::var_os("BOT_HQ_TRANSCRIPTS").map(PathBuf::from) else {
            return;
        };
        let mut files: Vec<PathBuf> = std::fs::read_dir(&projects)
            .unwrap()
            .flatten()
            .flat_map(|folder| std::fs::read_dir(folder.path()).into_iter().flatten().flatten().map(|file| file.path()))
            .filter(|file| file.extension().is_some_and(|ext| ext == "jsonl"))
            .collect();
        files.sort();
        for file in files {
            let session = file.file_stem().unwrap().to_string_lossy().to_string();
            let mut follow = Follow::new(&session);
            let look = follow.look(&projects, Some(&file));
            let facts = follow.facts();
            println!(
                "{} {look:?}: {} rows, {} unread, {:?} hook feedbacks and prompts, {} receipts, {} turn ends (last {:?}), last said {} bytes, asking: {:?}",
                &session[..session.len().min(8)],
                facts.rows(),
                facts.unread(),
                facts.shapes_seen(),
                facts.receipts().len(),
                facts.turn_ends.len(),
                facts.turn_ends.last().map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
                facts.last_said().map_or(0, str::len),
                facts.pending_question().map(|question| (question.asked.len(), question.asked.iter().map(|asked| asked.options.len()).collect::<Vec<_>>())),
            );
        }
    }

    /// Advisory e6b57cbf: what one look reads is bounded inside a row too.
    #[test]
    fn a_row_longer_than_a_look_takes_is_passed_over_a_part_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let (longest_row, look_bytes) = (2000, 3000);
        // One look reads at most its bound, and one row it can hold on top of that.
        let most = look_bytes + longest_row as u64 + 1;
        let big = said_row(SESSION, "2026-11-10T08:45:00.000Z", &"x".repeat(20_000));
        write(&file, &[said_row(SESSION, "2026-11-10T08:44:00.000Z", "short"), big, feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason)]);
        let length = std::fs::metadata(&file).unwrap().len();

        let mut follow = Follow::new(SESSION);
        let mut looks = 0;
        loop {
            let before = follow.read_to();
            let look = follow.look_with(&projects, None, longest_row, look_bytes);
            looks += 1;
            let read = follow.read_to() - before;
            assert!(read <= most, "look {looks} read {read} bytes");
            match look {
                Look::Read { caught_up: true } => break,
                Look::Read { caught_up: false } => assert!(read > 0 && looks < 50, "look {looks} made no way"),
                other => panic!("{other:?}"),
            }
        }
        assert!(looks >= 5, "{looks} looks for {length} bytes");
        assert_eq!((follow.read_to(), follow.facts().rows(), follow.facts().unread(), follow.started_over()), (length, 2, 1, 0));
        assert_eq!(follow.facts().last_said(), Some("short"));
        assert!(follow.facts().receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.000Z"), "the row after the long one was lost");
    }

    /// The same advisory: a look that stops inside a long row goes on inside
    /// it at the next look. What is left of the row is never read as a row,
    /// whatever it looks like.
    #[test]
    fn what_is_left_of_a_long_row_is_never_read_as_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let (longest_row, look_bytes) = (2000, 3000);
        let short = said_row(SESSION, "2026-11-10T08:44:00.000Z", "short");
        let lookalike = feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason);
        assert!(lookalike.len() < longest_row);
        // One long line that is not a row, made so that the first look stops
        // exactly where a whole receipt, to the line's end, begins.
        let padding = "x".repeat(look_bytes as usize - (short.len() + 1));
        write(&file, &[short, format!("{padding}{lookalike}")]);

        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look_with(&projects, None, longest_row, look_bytes), Look::Read { caught_up: false });
        assert_eq!(follow.read_to(), look_bytes);
        assert_eq!(follow.look_with(&projects, None, longest_row, look_bytes), Look::Read { caught_up: true });
        assert_eq!((follow.facts().rows(), follow.facts().unread()), (1, 1));
        assert_eq!(follow.facts().receipts(), [], "the end of a long row was read as a row of its own");
    }

    /// The same advisory, for a row still being written: what has been
    /// passed over is not read again at every look.
    #[test]
    fn a_long_row_still_being_written_is_not_read_again_at_every_look() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let reason = block_reason(&follow_up(TAG));
        let (longest_row, look_bytes) = (2000, 3000);
        let most = look_bytes + longest_row as u64 + 1;
        let big = said_row(SESSION, "2026-11-10T08:45:00.000Z", &"x".repeat(25_000));
        let (written, to_come) = big.split_at(20_000);
        write(&file, &[said_row(SESSION, "2026-11-10T08:44:00.000Z", "short")]);
        add(&file, written);
        let length = std::fs::metadata(&file).unwrap().len();

        let mut follow = Follow::new(SESSION);
        let until_caught_up = |follow: &mut Follow| {
            for look in 1..50 {
                let before = follow.read_to();
                let seen = follow.look_with(&projects, None, longest_row, look_bytes);
                assert!(follow.read_to() - before <= most, "look {look} read {} bytes", follow.read_to() - before);
                if seen == (Look::Read { caught_up: true }) {
                    return look;
                }
                assert_eq!(seen, Look::Read { caught_up: false });
            }
            panic!("never caught up");
        };
        // Passed over as far as it is written; the row is not counted yet.
        assert!(until_caught_up(&mut follow) >= 5);
        assert_eq!((follow.read_to(), follow.facts().rows(), follow.facts().unread()), (length, 1, 0));
        // Nothing new: nothing is read, and the place stays.
        assert_eq!(until_caught_up(&mut follow), 1);
        assert_eq!(follow.read_to(), length);

        // The rest of the row arrives, and a receipt after it.
        add(&file, &format!("{to_come}\n{}\n", feedback_row(SESSION, "2026-11-10T08:45:54.084Z", &reason)));
        until_caught_up(&mut follow);
        assert_eq!((follow.facts().rows(), follow.facts().unread(), follow.started_over()), (2, 1, 0));
        assert!(follow.facts().receipt(TAG, Route::TurnEnd, "2026-11-10T08:45:54.000Z"));
        assert_eq!(follow.read_to(), std::fs::metadata(&file).unwrap().len());
    }

    /// C1, end to end with the queue: a claim is accepted from the record,
    /// also when the app went away between the arrival and its noting.
    #[tokio::test]
    async fn a_claim_is_accepted_from_the_transcript_after_a_restart() {
        use crate::native::db::NativeDb;
        use crate::native::followups::FollowUps;
        let dir = tempfile::tempdir().unwrap();
        let db_file = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&db_file).await.unwrap();
        sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 1, 'tasks/001.md', 't', 'running', 'now', 'now')")
            .execute(db.pool())
            .await
            .unwrap();
        let run = sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id) VALUES (1, 'bhq-pilot-t1-r1-a1b2', ?)")
            .bind(SESSION)
            .execute(db.pool())
            .await
            .unwrap()
            .last_insert_rowid();
        let queue = FollowUps::new(db.clone());
        let tag = queue.enqueue(run, "Also update the README.", Sender::User).await.unwrap();
        let out = queue.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        db.close().await; // the app goes away with the claim open

        // Meanwhile the task got it: Claude Code wrote its record.
        let projects = dir.path().join("projects");
        let file = project(&projects, "-work-repo").join(format!("{SESSION}.jsonl"));
        let arrived = (Utc::now() + chrono::Duration::milliseconds(40)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        write(&file, &[feedback_row(SESSION, &arrived, &block_reason(&out.follow_up))]);

        let db = NativeDb::open(&db_file).await.unwrap();
        let queue = FollowUps::new(db.clone());
        let mut follow = Follow::new(SESSION);
        assert_eq!(follow.look(&projects, None), Look::Read { caught_up: true });
        for open in queue.open_claims().await.unwrap() {
            let route = if open.route.as_deref() == Some("resume") { Route::Resume } else { Route::TurnEnd };
            if follow.facts().receipt(&open.tag, route, open.claimed_at.as_deref().unwrap()) {
                assert!(queue.accept(&open.tag).await.unwrap());
            }
        }
        let stored = queue.for_run(run).await.unwrap();
        assert_eq!(stored.iter().map(|m| (m.tag.as_str(), m.state.as_str())).collect::<Vec<_>>(), [(tag.as_str(), "accepted")]);
        db.close().await;
    }

    /// #189. The end of a record that a turn an API error ended, read
    /// strictly: clean only when nothing but prompts, hook reasons and retry
    /// notes lie between the last ordinary turn end and the error row, which
    /// is the record's last; anything else is unknown, with why.
    #[test]
    fn a_failed_turn_is_clean_only_when_its_record_shows_no_tool_and_ends_at_the_error() {
        const PROMPT: &str = "33333333-0000-4000-8000-000000000000";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.jsonl");
        let read = |rows: &[String], tail: &str| {
            std::fs::write(&path, format!("{}\n{tail}", rows.join("\n"))).unwrap();
            failed_turn_stretch(&path, SESSION)
        };
        let retry = with(base(SESSION, "2026-11-24T12:02:10.000Z"), json!({"type": "system", "subtype": "api_error", "retryAttempt": 1, "maxRetries": 10}));
        let snapshot = json!({"type": "file-history-snapshot", "messageId": "m", "snapshot": {}, "isSnapshotUpdate": false}).to_string();
        let error = api_error_row(SESSION, "2026-11-24T12:02:27.164Z", json!("server_error"));
        let before = vec![prompt_row(SESSION, "2026-11-24T11:00:00.000Z", "Do the task."), said_row(SESSION, "2026-11-24T11:30:00.000Z", "Done."), turn_end_row(SESSION, "2026-11-24T11:30:01.000Z")];
        let turn = |middle: &[String]| [before.clone(), vec![prompt_row(SESSION, "2026-11-24T12:00:00.000Z", "Go on.")], middle.to_vec(), vec![error.clone()]].concat();
        let at = time("2026-11-24T12:02:27.164Z").unwrap();
        let clean = Stretch::Clean { prompt: PROMPT.into(), error_at: at, error_uuid: Some("22222222-0000-4000-8000-000000000000".into()) };
        assert_eq!(read(&turn(&[retry.clone(), snapshot.clone()]), ""), clean);
        assert_eq!(read(&turn(&[feedback_row(SESSION, "2026-11-24T12:01:00.000Z", "a hook's reason")]), ""), clean);
        let unknown = |rows: &[String], tail: &str| match read(rows, tail) {
            Stretch::Unknown(why) => why,
            clean => panic!("taken as clean: {clean:?}"),
        };
        // A tool's call, or its result, in the failed turn.
        let call = ask_row(SESSION, "2026-11-24T12:01:00.000Z", "toolu_1", "Which?", &["A", "B"]);
        assert!(unknown(&turn(&[call]), "").contains("row of a shape not recorded"));
        let result = result_row(SESSION, "2026-11-24T12:01:00.000Z", "toolu_1", "done");
        assert!(unknown(&turn(&[result]), "").contains("a tool's call or result"));
        // A reply the API answered within the turn: no shape of a turn that ran no tool.
        assert!(unknown(&turn(&[said_row(SESSION, "2026-11-24T12:01:00.000Z", "Working.")]), "").contains("shape not recorded"));
        // Another session's row, and a subagent's.
        assert!(unknown(&turn(&[prompt_row("another", "2026-11-24T12:01:00.000Z", "Hi.")]), "").contains("another session's row"));
        let side = with(base(SESSION, "2026-11-24T12:01:00.000Z"), json!({"isSidechain": true, "type": "user", "message": {"role": "user", "content": "Hi."}}));
        assert!(unknown(&turn(&[side]), "").contains("subagent"));
        // The record goes on after the error, or ends inside a row, or holds bytes that are no text.
        let mut after = turn(&[]);
        after.push(prompt_row(SESSION, "2026-11-24T12:05:00.000Z", "Another prompt."));
        // (The error row is then inside the stretch, where an assistant's row is no shape of it.)
        assert!(unknown(&after, "").contains("shape not recorded"));
        let mut ends_elsewhere = turn(&[]);
        ends_elsewhere.pop();
        ends_elsewhere.push(retry.clone());
        assert!(unknown(&ends_elsewhere, "").contains("does not end in the row of an API error"));
        std::fs::write(&path, format!("{}\n{{\"type\":", turn(&[]).join("\n"))).unwrap();
        assert!(matches!(failed_turn_stretch(&path, SESSION), Stretch::Unknown(why) if why.contains("ends inside a row")));
        let mut bytes = format!("{}\n", turn(&[]).join("\n")).into_bytes();
        bytes.splice(0..0, b"\xff\xfe\n".iter().copied());
        std::fs::write(&path, bytes).unwrap();
        assert!(matches!(failed_turn_stretch(&path, SESSION), Stretch::Unknown(why) if why.contains("no text")));
        // EYES 99e86e4a. A turn whose prompt cannot be read, that ran a tool and ended with no hook
        // heard, between the turn end said "at rest" and the failed turn: the later turn end has
        // no prompt of its own, and the earlier one's is not carried over to it.
        let gap = [
            before.clone(),
            vec![
                "{\"type\":\"user\",\"promptId\":".to_string(),
                ask_row(SESSION, "2026-11-24T11:40:00.000Z", "toolu_9", "Which?", &["A", "B"]),
                turn_end_row(SESSION, "2026-11-24T11:45:00.000Z"),
                prompt_row(SESSION, "2026-11-24T12:00:00.000Z", "Go on."),
                error.clone(),
            ],
        ]
        .concat();
        assert!(unknown(&gap, "").contains("last ordinary turn end"));
        // So too with the unreadable row's place taken by a prompt naming no prompt id.
        let unnamed = with(base(SESSION, "2026-11-24T11:39:00.000Z"), json!({"type": "user", "message": {"role": "user", "content": "Run it."}}));
        let gap = [before.clone(), vec![unnamed, ask_row(SESSION, "2026-11-24T11:40:00.000Z", "toolu_9", "Which?", &["A", "B"]), turn_end_row(SESSION, "2026-11-24T11:45:00.000Z"), prompt_row(SESSION, "2026-11-24T12:00:00.000Z", "Go on."), error.clone()]].concat();
        assert!(unknown(&gap, "").contains("last ordinary turn end"));
        // No ordinary turn end before the error.
        let alone = vec![prompt_row(SESSION, "2026-11-24T12:00:00.000Z", "Go on."), error.clone()];
        assert!(unknown(&alone, "").contains("last ordinary turn end"));
        // A record longer than what is read: the row the reading begins inside is not read, and
        // what is read from there on decides.
        let long = prompt_row(SESSION, "2026-11-24T10:00:00.000Z", &"x".repeat(STRETCH_BYTES as usize));
        assert_eq!(read(&[vec![long], turn(&[])].concat(), ""), clean);
        // A turn end beyond what is read cannot be found.
        let far = [before.clone(), vec![prompt_row(SESSION, "2026-11-24T12:00:00.000Z", &"y".repeat(STRETCH_BYTES as usize)), error.clone()]].concat();
        assert!(unknown(&far, "").contains("last ordinary turn end"));
    }
}
