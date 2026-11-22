//! The project's Context Library, as the native area uses it. This is the one
//! file in the area that touches the signaling bridge.
//!
//! **Writes go through the bridge's own guarded path**: its traversal guard,
//! size cap and shrink guard, the redaction of secret-shaped text, the atomic
//! write, the library's git snapshot, the index rescan and the push. Nothing
//! here writes a library file by hand.
//!
//! **A write says what its writer last saw** ([`Seen`]): the exact text it
//! read, or that there was no file. The bridge compares that with the file
//! under the same lock as the write, and refuses when they differ: a stale
//! copy never replaces a newer file, whoever holds it, and a file that was
//! renamed or removed is not written back. [`is_conflict`] tells that refusal
//! from the others; the caller reads again and redoes its change.
//!
//! **Reads refuse what the meeting's reads refuse**: a credential-class name
//! in any part of the path, and the files the user hid from agents
//! (`meeting::tools::cl_exclusion`), as the index has them at that call. They
//! also refuse anything that is not a regular file inside the project's
//! folder, and any path with a symlink on the way. What is read here can end
//! up in front of the Driver or inside a task's brief, so every read takes
//! the strict rule.
//!
//! **A file is read through the pinned reader** (`agents::helper_reads`) on
//! Unix: each part of the path is opened from its parent's own handle and
//! never through a symlink, so a folder that is swapped for a link between a
//! check and an open leads nowhere. One read gives the whole file or nothing:
//! a file over the library's cap is refused, not read in part.
//!
//! **What the Driver is shown is made safe before anything is cut**
//! ([`Library::shown`], [`Library::search`]): the whole text of a file has
//! everything of a recognised credential's shape taken out of it first, and
//! only then is a line, a window or a search's hit cut from it. A token that
//! lies across a cut would otherwise leave a part of itself that no longer
//! has its shape. The scanner knows the shapes of tokens and keys; an
//! arbitrary password is not one of them. A search looks at the text as it
//! is shown, so what was taken out cannot be searched for.
//!
//! **`driver-boundaries.md` is the user's.** It is read here and never
//! written: not under that name in any letter case, and not through another
//! name that leads to the same file.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};

#[cfg(unix)]
use crate::agents::helper_reads::Looked;
#[cfg(unix)]
use crate::agents::helper_reads::RepoReads;
use crate::meeting::tools::cl_exclusion;
use crate::signaling::LibraryPushKind;
use crate::signaling::LibraryPushSeen;
use crate::signaling::SignalingBridge;

/// The file in a project's library folder that says what the Driver may
/// answer on the user's behalf.
pub const BOUNDARIES_FILE: &str = "driver-boundaries.md";

/// The most a whole-file read returns; the library's own write cap.
const MAX_READ_BYTES: u64 = 1_048_576;

/// The most of a line a search shows: the stretch around what it found.
#[cfg_attr(not(unix), allow(dead_code))]
const HIT_CHARS: usize = 400;

/// How much of that stretch lies before what was found.
#[cfg_attr(not(unix), allow(dead_code))]
const HIT_LEAD_CHARS: usize = 100;

/// The most one search reads from disk.
#[cfg(unix)]
const SEARCH_BYTES: usize = 8 * 1024 * 1024;

/// The longest text a search looks for, in bytes.
const MAX_PATTERN_BYTES: usize = 1024;

/// The read rule as the pinned reader takes it: `true` for a path that is
/// not opened, listed or searched.
type Rule = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// A library file as it may be put in front of the Driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The whole text, with everything of a recognised credential's shape
    /// taken out of it. Nothing was cut before that was done; whoever shows
    /// a part of it cuts this text.
    pub text: String,
    /// Whether that took anything out. When it did not, `text` is the
    /// file's own text, byte for byte, as [`Library::read`] gives it: what a
    /// writer saw of the file ([`Seen::Text`]). An altered text is never
    /// that.
    pub altered: bool,
}

/// A file of a project's library by its name, with what the library's index
/// says it is about: see [`Library::described`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub path: String,
    /// The index's description, with everything of a recognised
    /// credential's shape taken out of the whole of it.
    pub about: String,
}

/// One line a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    /// The line's number in the text as it is shown ([`Shown::text`]): where
    /// a credential that ran over several lines was taken out, the lines
    /// after it count from there.
    pub line: usize,
    /// The line, or the stretch of a long one around what was found.
    pub text: String,
    /// Whether `text` is a part of its line only.
    pub cut: bool,
}

/// What a look through a project's library came to: [`Library::search`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The files that were looked at, as library paths in order. Of a
    /// listing: the files there are.
    pub files: Vec<String>,
    pub hits: Vec<Hit>,
    /// Files that could not be looked at whole, each with why. Nothing of
    /// them is shown.
    pub left_out: Vec<(String, String)>,
    /// Whether the look stopped before everything was looked at: the walk
    /// ran into one of its bounds, or the hits that were asked for are full.
    pub incomplete: bool,
}

/// Who is writing. The library's history names it on every snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// The project's Driver, through one of its tools.
    Driver,
    /// The planner screen, on the user's click.
    Planner,
}

impl Writer {
    fn label(self) -> &'static str {
        match self {
            Writer::Driver => "driver",
            Writer::Planner => "planner",
        }
    }

    /// The writer's lasting id in the library's history, beside its label.
    fn id(self) -> &'static str {
        match self {
            Writer::Driver => "native-driver",
            Writer::Planner => "native-planner",
        }
    }
}

/// What a writer last saw of the file it is about to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen<'a> {
    /// No file. The write creates it, and is refused if one has appeared.
    Nothing,
    /// This text, exactly as [`Library::read`] returned it. The write replaces
    /// it, and is refused if the file has changed, moved or gone since.
    Text(&'a str),
}

/// Which way the last try to push the library went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushKind {
    /// It reached the remote.
    Pushed,
    /// The remote had everything already.
    UpToDate,
    /// The library has no remote: it is kept on this computer only.
    NoRemote,
    /// A credential-shaped file is tracked in the library. Nothing is pushed
    /// until it is taken out.
    Refused,
    /// git failed: offline, not allowed, or the remote has moved on.
    Failed,
    /// The try broke off: what became of it is not known.
    Broke,
}

/// What the last try to push the WHOLE library to its remote came to, in
/// this run of the app: see [`Library::last_push`].
///
/// It is the library's, not a write's: the try may have followed a write of
/// another project, or of a classic session, and a write made a moment ago
/// may not have been tried yet. It says how the library's backup stood
/// when it was last tried, and nothing about one file in particular.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSeen {
    /// When that try ended: UTC, RFC 3339.
    pub at: String,
    pub kind: PushKind,
    /// One line about it, bounded, with nothing of a credential's shape.
    pub summary: String,
}

/// Whether a write's account ([`Library::write`], [`Library::append`]) says
/// that the file was saved and the library's index could not be brought up
/// to date after. Read at the account's start, where the bridge's own word
/// for it stands, and never looked for inside it: a file's name stands
/// there too.
pub fn not_indexed(said: &str) -> bool {
    said.starts_with(SignalingBridge::CL_WRITTEN_NOT_INDEXED)
}

/// What to tell whoever saved a file whose account says [`not_indexed`].
pub const NOT_INDEXED_ADVICE: &str =
    "It is saved. The library's index did not take it up, so a search of the library may be stale: it may miss the file, or show what it held before. Have the library's folder read again (a rescan); do not save it a second time.";

/// Whether a write was refused because the file is not as its writer saw it.
/// The file is untouched; read it again and redo the change.
pub fn is_conflict(refusal: &anyhow::Error) -> bool {
    refusal.chain().any(|cause| cause.to_string().starts_with(SignalingBridge::CL_WRITE_CONFLICT))
}

/// A failure after which what became of a change is not known: nothing in
/// it shows that the change was not made. A library save marks its own
/// ([`made`]): a write whose task broke off. Every other failure of a save
/// (the library's own checks, the bridge's refusals before it writes, a
/// conflict) came before anything was saved, and carries no mark. Whoever
/// makes a change of another kind marks a failure of its own so
/// ([`unsettled`]): the Driver's tools answer a marked failure as bot-hq's
/// word `unknown`, and what is told to the voice of it says that it may have
/// happened.
///
/// It reads as the failure it holds, word for word, and keeps its causes;
/// [`not_known`] finds it under whatever words are put on it after.
#[derive(Debug)]
pub struct NotKnown(anyhow::Error);

impl std::fmt::Display for NotKnown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for NotKnown {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// The bridge's refusal of a write whose file is not as its writer saw it,
/// in the bridge's own words: for the tests of the native area, which
/// reaches the bridge only through the library.
#[cfg(test)]
pub(crate) fn a_conflict(words: &str) -> anyhow::Error {
    anyhow::anyhow!("{}: {words}", SignalingBridge::CL_WRITE_CONFLICT)
}

/// `failed`, marked as a failure after which what became of its change is
/// not known ([`NotKnown`]).
pub fn unsettled(failed: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(NotKnown(failed))
}

/// Whether `failed` carries the mark that what became of its change is not
/// known ([`NotKnown`]).
pub fn not_known(failed: &anyhow::Error) -> bool {
    failed.chain().any(|cause| cause.is::<NotKnown>())
}

/// The bridge's word about a push, as the area passes it on.
fn push_seen(theirs: LibraryPushSeen) -> PushSeen {
    let kind = match theirs.kind {
        LibraryPushKind::Pushed => PushKind::Pushed,
        LibraryPushKind::UpToDate => PushKind::UpToDate,
        LibraryPushKind::NoRemote => PushKind::NoRemote,
        LibraryPushKind::RefusedSecrets => PushKind::Refused,
        LibraryPushKind::Failed => PushKind::Failed,
        LibraryPushKind::Broke => PushKind::Broke,
    };
    PushSeen { at: theirs.at, kind, summary: theirs.summary }
}

/// A write's outcome as the area takes it. The bridge refuses a write that
/// it saved when it could not bring the library's index up to date after.
/// The file holds the new text all the same: that is a write that was made,
/// and its account says what was not done.
///
/// That account begins with the bridge's own word for it, whatever the
/// bridge wrapped around its refusal: [`not_indexed`] reads it there.
///
/// The bridge's write puts a temporary file down and renames it into place
/// as its last step that can fail, in a task of its own: nothing after the
/// rename can fail but by that task breaking off (`cl_write.rs`, `write_cl`).
/// So a failure of the write whose task broke off (its `JoinError`) may have
/// saved the file, and is marked [`NotKnown`]; every other failure of it,
/// its refusals and a conflict among them, was made before anything was
/// saved.
pub(crate) fn made(outcome: Result<String>) -> Result<String> {
    let refusal = match outcome {
        Ok(said) => return Ok(said),
        Err(refusal) => refusal,
    };
    let causes: Vec<String> = refusal.chain().map(|cause| cause.to_string()).collect();
    match causes.iter().position(|cause| cause.starts_with(SignalingBridge::CL_WRITTEN_NOT_INDEXED)) {
        Some(at) => Ok(causes[at..].join(": ")),
        None if refusal.chain().any(|cause| cause.is::<tokio::task::JoinError>()) => Err(unsettled(refusal)),
        None => Err(refusal),
    }
}

/// A library path as the area accepts it: relative, forward slashes, no `..`.
fn clean_rel(rel: &str) -> Result<PathBuf> {
    ensure!(!rel.contains('\\') && !rel.contains('\0'), "a library path uses forward slashes only: {rel:?}");
    ensure!(!rel.starts_with('/'), "a library path is relative to the project's folder: {rel:?}");
    let mut clean = PathBuf::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => bail!("a library path stays inside the project's folder: {rel:?}"),
            name => clean.push(name),
        }
    }
    ensure!(!rel.trim().is_empty() && clean.components().next().is_some(), "a library path names a file: {rel:?}");
    Ok(clean)
}

/// A cleaned path with forward slashes, as the library's index keys it.
fn as_key(rel: &Path) -> String {
    rel.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// A library path as the library keys it: relative, with forward slashes,
/// and no `.` or `..` in it. Two spellings of one path have one key. (Letter
/// case is kept: whether `Notes.md` and `notes.md` are one file is the file
/// system's to say.)
pub fn key(rel: &str) -> Result<String> {
    Ok(as_key(&clean_rel(rel)?))
}

/// The read rule of one moment, for whoever has several paths to ask about:
/// see [`Library::refuses`].
pub struct Refuses(Rule);

impl Refuses {
    /// Whether `rel` is not for an agent's eyes: a credential-class path, a
    /// file the user hid, or no library path at all.
    pub fn path(&self, rel: &str) -> bool {
        clean_rel(rel).map_or(true, |rel| (self.0)(&rel))
    }
}

/// Where `rel` is under `root`, walking one part at a time and refusing a
/// symlink at any of them. `None` when the root or a part does not exist.
fn walk_inside(root: &Path, rel: &Path) -> Result<Option<PathBuf>> {
    let mut at = match root.canonicalize() {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening the library folder {}", root.display())),
    };
    for part in rel.components() {
        let Component::Normal(name) = part else {
            bail!("a library path stays inside the project's folder: {}", rel.display());
        };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!("'{}' is refused: a symlink is on the way", rel.display())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("looking at '{}'", rel.display())),
        }
    }
    Ok(Some(at))
}

/// `text` with everything of a recognised credential's shape taken out. The
/// whole text is looked at: a caller cuts afterwards, never before.
fn safe(text: &str) -> String {
    crate::meeting::external::clip_chars(text, usize::MAX)
}

/// The pinned reader over a project's folder, with the read rule: see
/// `agents::helper_reads`. `None`: the folder is not there.
#[cfg(unix)]
fn pinned(root: &Path, rule: Rule) -> Result<Option<RepoReads>> {
    match root.canonicalize() {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening the library folder {}", root.display())),
    }
    let reads = RepoReads::new(root).with_context(|| format!("opening the library folder {}", root.display()))?;
    Ok(Some(reads.with_exclusion(rule)))
}

/// What [`pinned_look`] found at a path: each thing its caller may have to
/// tell from the others, under a name of its own.
#[derive(Debug)]
pub enum Pinned {
    /// The root, or a part of the path under it, is not there.
    Missing,
    /// It could not be opened, and the system's own word says why: a link
    /// stands on the way or at its end, a part of the way is no folder, or
    /// the system refuses the read.
    NotOpened(std::io::Error),
    /// Something that is no regular file: a folder, a pipe, a device.
    NotRegular,
    /// A regular file of more bytes than were asked for: how many.
    Over(u64),
    /// The whole file, as its bytes are.
    Whole(Vec<u8>),
}

/// Look at the one file `rel` under the folder `root`, through the pinned
/// reader (`agents::helper_reads`): the walk goes down from `root` one part
/// at a time and follows no link, at the file or above it.
///
/// This is the area's one way to that reader beside the library's own
/// reads: for a file that is not the library's (a run's report, in its
/// worktree) and has to be reached as carefully. No rule about hidden or
/// credential-class files is asked here: whether the thing may be shown at
/// all is its caller's to ask first. It reads the disk.
#[cfg(unix)]
pub fn pinned_look(root: &Path, rel: &str, most: usize) -> Result<Pinned> {
    match root.canonicalize() {
        Ok(_) => {}
        Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(Pinned::Missing),
        Err(failed) => return Err(failed).with_context(|| format!("opening the folder {}", root.display())),
    }
    let reads = RepoReads::new(root).with_context(|| format!("opening the folder {}", root.display()))?;
    Ok(match reads.look(rel, most)? {
        Looked::Missing => Pinned::Missing,
        Looked::NotOpened(refused) => Pinned::NotOpened(refused),
        Looked::NotRegular => Pinned::NotRegular,
        Looked::Over(size) => Pinned::Over(size),
        Looked::Whole(bytes) => Pinned::Whole(bytes),
    })
}

/// The whole text of one file, from one pinned read: `None` when there is no
/// such file. A refusal says why, without the path.
#[cfg(unix)]
fn text_of(reads: &RepoReads, key: &str) -> Result<Option<String>> {
    let Some(bytes) = reads.snapshot(key, MAX_READ_BYTES as usize)? else {
        return Ok(None);
    };
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Some(text)),
        Err(_) => bail!("it is not UTF-8 text"),
    }
}

/// The whole text of the regular file `rel` under `root`; `None` when there is
/// no such file. A symlink anywhere on the way is refused.
fn read_whole(root: &Path, rel: &Path, rule: Rule) -> Result<Option<String>> {
    #[cfg(unix)]
    {
        let Some(reads) = pinned(root, rule)? else {
            return Ok(None);
        };
        text_of(&reads, &as_key(rel)).with_context(|| format!("'{}' is refused", rel.display()))
    }
    #[cfg(not(unix))]
    {
        // The pinned reader needs Unix: here each part is checked, then opened.
        let _ = rule;
        read_inside(root, rel)
    }
}

/// A listed path as the library keys it: a walk from the folder itself
/// yields `./notes/x.md`.
#[cfg(unix)]
fn listed_key(listed: &str) -> String {
    let parts: PathBuf = Path::new(listed).components().filter(|part| matches!(part, Component::Normal(_))).collect();
    as_key(&parts)
}

/// What to show of `line` for a search that found `wanted` (ASCII letters in
/// lower case) in it: the whole line when it is short, else the stretch
/// around the first place it was found. `None` when it is not there. The line
/// is one of a text that is safe already: this is the cut that comes after.
#[cfg_attr(not(unix), allow(dead_code))]
fn hit_in(line: &str, wanted: &str) -> Option<(String, bool)> {
    // Lower-casing ASCII letters moves no byte, so the place found is a place in `line`.
    let at = line.to_ascii_lowercase().find(wanted)?;
    if line.chars().count() <= HIT_CHARS {
        return Some((line.to_string(), false));
    }
    let from = line[..at].char_indices().rev().nth(HIT_LEAD_CHARS - 1).map_or(0, |(byte, _)| byte);
    Some((line[from..].chars().take(HIT_CHARS).collect(), true))
}

/// [`Library::search`], on this thread.
#[cfg(unix)]
fn search_inside(root: &Path, dir: Option<&Path>, pattern: Option<&str>, most_hits: usize, rule: Rule) -> Result<Found> {
    let Some(reads) = pinned(root, rule)? else {
        return Ok(Found::default());
    };
    let from = dir.map_or_else(|| ".".to_string(), as_key);
    // The reader's own walk: the rule is asked before anything is opened, no
    // symlink is followed, and its bounds say when they ended it.
    let listed = reads
        .call("repo_list", &serde_json::json!({ "path": from }))
        .with_context(|| format!("'{}' cannot be looked into", dir.map_or_else(|| "the library".to_string(), as_key)))?;
    let paths: Vec<String> = listed["results"].as_array().into_iter().flatten().filter_map(|row| row["path"].as_str()).map(listed_key).collect();
    let mut found = Found { incomplete: listed["truncated"].as_bool().unwrap_or(true), ..Found::default() };
    let Some(pattern) = pattern else {
        found.files = paths;
        return Ok(found);
    };
    let wanted = pattern.to_ascii_lowercase();
    let mut read = 0usize;
    'files: for path in paths {
        if read >= SEARCH_BYTES {
            found.incomplete = true;
            break;
        }
        let raw = match text_of(&reads, &path) {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                found.left_out.push((path, "it was listed, and was not there when it was read".to_string()));
                continue;
            }
            Err(why) => {
                found.left_out.push((path, format!("{why:#}")));
                continue;
            }
        };
        read += raw.len();
        // The whole text is made safe first; lines and hits are cut from that.
        let text = safe(&raw);
        found.files.push(path.clone());
        for (at, line) in text.lines().enumerate() {
            let Some((shown, cut)) = hit_in(line, &wanted) else {
                continue;
            };
            if found.hits.len() >= most_hits {
                found.incomplete = true;
                break 'files;
            }
            found.hits.push(Hit { path: path.clone(), line: at + 1, text: shown, cut });
        }
    }
    Ok(found)
}

#[cfg(not(unix))]
fn search_inside(_: &Path, _: Option<&Path>, _: Option<&str>, _: usize, _: Rule) -> Result<Found> {
    bail!("the library cannot be searched on this system: its pinned reads need Unix")
}

/// The whole text of the regular file `rel` under `root`; `None` when there is
/// no such file. A symlink anywhere on the way is refused. Each part is
/// checked and then opened: where the pinned reader is not to be had.
#[cfg(not(unix))]
fn read_inside(root: &Path, rel: &Path) -> Result<Option<String>> {
    use std::io::Read;
    let Some(file) = walk_inside(root, rel)? else {
        return Ok(None);
    };
    let meta = std::fs::symlink_metadata(&file).with_context(|| format!("looking at '{}'", rel.display()))?;
    ensure!(meta.is_file(), "'{}' is not a regular file", rel.display());
    let opened = std::fs::File::open(&file).with_context(|| format!("opening '{}'", rel.display()))?;
    let mut bytes = Vec::new();
    opened.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes).with_context(|| format!("reading '{}'", rel.display()))?;
    ensure!(bytes.len() as u64 <= MAX_READ_BYTES, "'{}' is over the library's 1 MiB cap", rel.display());
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Some(text)),
        Err(_) => bail!("'{}' is not UTF-8 text", rel.display()),
    }
}

/// The regular files directly in `dir` under `root`, as library paths.
fn list_inside(root: &Path, dir: &Path) -> Result<Vec<String>> {
    let Some(folder) = walk_inside(root, dir)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&folder).with_context(|| format!("listing '{}'", dir.display()))? {
        let entry = entry.with_context(|| format!("listing '{}'", dir.display()))?;
        // `file_type` does not follow a symlink: a link is not a regular file.
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            found.push(as_key(&dir.join(entry.file_name())));
        }
    }
    found.sort();
    Ok(found)
}

/// Whether two existing paths are one file on disk.
fn same_file(a: &Path, b: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (a, b) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    {
        Ok(a.canonicalize()? == b.canonicalize()?)
    }
}

/// Whether writing `rel` under `root` would write the boundaries file: by its
/// name in any letter case (in any folder, and whether or not it exists yet),
/// or because the path leads to the same file. A path with a symlink on the
/// way is an error, so the write is refused either way.
fn leads_to_boundaries(root: &Path, rel: &Path) -> Result<bool> {
    let named = rel.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(BOUNDARIES_FILE));
    if named {
        return Ok(true);
    }
    let Some(target) = walk_inside(root, rel)? else {
        return Ok(false); // a new file, under a name of its own
    };
    let boundaries = root.join(BOUNDARIES_FILE);
    match boundaries.try_exists() {
        Ok(true) => same_file(&target, &boundaries).context("comparing the target with the boundaries file"),
        Ok(false) => Ok(false),
        Err(e) => Err(e).context("looking for the boundaries file"),
    }
}

#[derive(Clone)]
pub struct Library {
    bridge: Arc<SignalingBridge>,
}

impl Library {
    pub fn new(bridge: Arc<SignalingBridge>) -> Self {
        Self { bridge }
    }

    /// What the last try to push the whole library came to: see
    /// [`PushSeen`]. `None`: none has been tried in this run of the app,
    /// which says nothing either way about the library's backup.
    pub fn last_push(&self) -> Option<PushSeen> {
        self.bridge.library_push_seen().map(push_seen)
    }

    /// The project's library folder.
    async fn root(&self, project: &str) -> Result<PathBuf> {
        ensure!(!project.trim().is_empty(), "a project is needed");
        // `_globals` is the library's cross-project part: system files, not a project.
        ensure!(project != "_globals", "the shared part of the library is not a project's");
        self.bridge.cl_project_root(project).await.context("this bot-hq has no library folder configured")
    }

    /// The meeting's read rule for this project: credential-class names, and
    /// the files the user hid from agents, as the index has them now. It is
    /// asked for at every call, and never kept: what the user hides a moment
    /// later is not there for the next one.
    async fn refusal(&self, project: &str) -> Result<Rule> {
        let rows = self.bridge.cl_index_search(Some(project), None).await.context("reading the library's index")?;
        let hidden: HashSet<PathBuf> =
            rows.into_iter().filter(|row| !row.agent_visible).map(|row| PathBuf::from(row.file_path)).collect();
        Ok(cl_exclusion(hidden))
    }

    /// The read rule as it stands now, to ask about several paths at once.
    /// Not to be kept: it is the rule of this moment.
    pub async fn refuses(&self, project: &str) -> Result<Refuses> {
        Ok(Refuses(self.refusal(project).await?))
    }

    /// The project's library by its files' names, each with what the index
    /// says it is about, in the order of their paths: this project's rows
    /// and no other's, and none that an agent may not see (a credential-class
    /// path, a file the user hid), by the rule of this moment.
    ///
    /// This asks the index, not the folder: a description is what the index
    /// holds, and no proof that the file is still there or still says so.
    pub async fn described(&self, project: &str) -> Result<Vec<Described>> {
        self.root(project).await?;
        let mut rows = self.bridge.cl_index_search(Some(project), None).await.context("reading the library's index")?;
        // The index was asked for this project. A row of another is not passed on, whatever it answered.
        rows.retain(|row| row.project_id == project);
        let hidden: HashSet<PathBuf> = rows.iter().filter(|row| !row.agent_visible).map(|row| PathBuf::from(&row.file_path)).collect();
        let refused = cl_exclusion(hidden);
        let mut files: Vec<Described> = rows
            .into_iter()
            .filter(|row| clean_rel(&row.file_path).is_ok_and(|path| !refused(&path)))
            .map(|row| Described { about: safe(&row.description), path: row.file_path })
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// The whole text of a library file as it is, or `None` when it does not
    /// exist: what a save is compared with ([`Seen::Text`]). For the Driver's
    /// eyes there is [`Self::shown`].
    pub async fn read(&self, project: &str, rel: &str) -> Result<Option<String>> {
        let rel = clean_rel(rel)?;
        let root = self.root(project).await?;
        let refused = self.refusal(project).await?;
        ensure!(
            !refused(&rel),
            "'{}' is not read: it is a credential-class file or one hidden from agents",
            rel.display()
        );
        tokio::task::spawn_blocking(move || read_whole(&root, &rel, refused)).await.context("the read did not finish")?
    }

    /// A library file as the Driver may be shown it, or `None` when it does
    /// not exist: the whole text of one read, with every recognised
    /// credential taken out before anything of it is cut.
    pub async fn shown(&self, project: &str, rel: &str) -> Result<Option<Shown>> {
        let rel = clean_rel(rel)?;
        let root = self.root(project).await?;
        let refused = self.refusal(project).await?;
        ensure!(
            !refused(&rel),
            "'{}' is not read: it is a credential-class file or one hidden from agents",
            rel.display()
        );
        let shown = move || -> Result<Option<Shown>> {
            Ok(read_whole(&root, &rel, refused)?.map(|raw| {
                let text = safe(&raw);
                let altered = text != raw;
                Shown { text, altered }
            }))
        };
        tokio::task::spawn_blocking(shown).await.context("the read did not finish")?
    }

    /// Look through the files under a library folder (the whole project's,
    /// when no folder is named), its subfolders too. With a `pattern`: the
    /// lines that hold that text, the case of ASCII letters aside, `most_hits`
    /// of them at most. Without one: the files there are.
    ///
    /// Each file is read whole and made safe before a line of it is looked
    /// at, so a hit is a line of the text as [`Self::shown`] gives it, and
    /// what was taken out is not found. A file that cannot be read whole is
    /// named in [`Found::left_out`] and not looked into.
    pub async fn search(&self, project: &str, dir: Option<&str>, pattern: Option<&str>, most_hits: usize) -> Result<Found> {
        let dir = dir.map(clean_rel).transpose()?;
        if let Some(pattern) = pattern {
            ensure!(!pattern.trim().is_empty(), "a search needs some text to look for");
            ensure!(pattern.len() <= MAX_PATTERN_BYTES, "a search looks for {MAX_PATTERN_BYTES} bytes of text at most");
        }
        let root = self.root(project).await?;
        let refused = self.refusal(project).await?;
        if let Some(dir) = &dir {
            ensure!(!refused(dir), "'{}' is not looked into: it is a credential-class or hidden place", dir.display());
        }
        let pattern = pattern.map(str::to_string);
        tokio::task::spawn_blocking(move || search_inside(&root, dir.as_deref(), pattern.as_deref(), most_hits, refused))
            .await
            .context("the search did not finish")?
    }

    /// The readable files directly in a library folder (not its subfolders),
    /// as library paths in order.
    pub async fn list(&self, project: &str, dir: &str) -> Result<Vec<String>> {
        let dir = clean_rel(dir)?;
        let root = self.root(project).await?;
        let refused = self.refusal(project).await?;
        ensure!(!refused(&dir), "'{}' is not listed: it is a credential-class or hidden folder", dir.display());
        let found =
            tokio::task::spawn_blocking(move || list_inside(&root, &dir)).await.context("the listing did not finish")??;
        Ok(found.into_iter().filter(|path| !refused(Path::new(path))).collect())
    }

    /// The checks every write passes before the bridge is asked: a clean path
    /// inside a real project, and not the boundaries file. The Driver, beside
    /// that, writes no file it may not read: it could not see what it
    /// replaces or adds to, and a credential-class file in the library stops
    /// the library's push. Returns the path as the library keys it.
    async fn writable(&self, project: &str, rel: &str, by: Writer) -> Result<String> {
        let rel = clean_rel(rel)?;
        let root = self.root(project).await?;
        if by == Writer::Driver {
            let refused = self.refusal(project).await?;
            ensure!(
                !refused(&rel),
                "'{}' is not written: it is a file the Driver may not read (a credential-class path, or one hidden from agents)",
                rel.display()
            );
        }
        let target = rel.clone();
        let protected = tokio::task::spawn_blocking(move || leads_to_boundaries(&root, &target))
            .await
            .context("the check before the write did not finish")??;
        ensure!(!protected, "`{BOUNDARIES_FILE}` is the user's file: it is read here and never written");
        Ok(as_key(&rel))
    }

    /// Create a library file, or replace the one the writer read, through the
    /// bridge's guarded write. Refused, with nothing written, when the file is
    /// not as `seen` says ([`is_conflict`]). Returns the bridge's account of
    /// the write. `Ok` is "the file holds it", also when the library's index
    /// could not be brought up to date after (the account then says so). An
    /// `Err` is a refusal made before anything was saved (the library's own
    /// checks, the bridge's, or a conflict), or, marked [`NotKnown`], a write
    /// whose task broke off: what became of the file is not known ([`made`]).
    ///
    /// What lands can differ from `content`: secret-shaped text is redacted on
    /// the way. Read the file again before writing it again.
    ///
    /// The planner writes on the user's own click, so it may shrink a file;
    /// the Driver keeps the bridge's guard against a replace that loses more
    /// than half of one.
    pub async fn write(&self, project: &str, rel: &str, content: &str, seen: Seen<'_>, by: Writer) -> Result<String> {
        let path = self.writable(project, rel, by).await?;
        let expected = match seen {
            Seen::Nothing => None,
            Seen::Text(text) => Some(text.to_string()),
        };
        let outcome = self
            .bridge
            .cl_write_file_if_unchanged(
                by.id().to_string(),
                by.label().to_string(),
                project.to_string(),
                path,
                content.to_string(),
                expected,
                matches!(by, Writer::Planner),
            )
            .await;
        made(outcome)
    }

    /// Add `addition` to the end of a library file, after a blank line,
    /// creating the file when it is missing. The bridge joins it to the file
    /// as it is at that moment, so an addition never replaces anything and
    /// needs no [`Seen`]. Its failures are as [`Self::write`]'s.
    pub async fn append(&self, project: &str, rel: &str, addition: &str, by: Writer) -> Result<String> {
        let path = self.writable(project, rel, by).await?;
        let outcome = self
            .bridge
            .cl_write_file(
                by.id().to_string(),
                by.label().to_string(),
                project.to_string(),
                path,
                addition.to_string(),
                true,
                false,
            )
            .await;
        made(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The bridge's write ends with renaming its temporary file into place,
    /// and nothing after that can fail but by its task breaking off. So a
    /// write whose task broke off (its `JoinError`, as the bridge wraps it)
    /// may have saved the file: it carries the mark that what became of the
    /// file is not known, and reads exactly as it did. Any other failure of
    /// the bridge's write, its own refusals and a conflict among them, came
    /// before anything was saved, and carries no mark.
    #[tokio::test]
    async fn only_a_write_that_broke_off_is_marked_not_known() {
        let broke_off = || async {
            let cut = tokio::spawn(std::future::pending::<()>());
            cut.abort();
            Err::<String, _>(cut.await.expect_err("ended from outside")).context("CL write task panicked")
        };
        let failed = broke_off().await;
        let said = failed.as_ref().map_err(|failed| (format!("{failed}"), format!("{failed:#}"))).expect_err("it broke off");
        let marked = made(failed).expect_err("a write that broke off was told as made");
        assert!(not_known(&marked), "{marked:#}");
        assert_eq!((format!("{marked}"), format!("{marked:#}")), said, "the mark changed what the failure says");
        assert!(not_known(&marked.context("nothing is known to have been written")), "the mark is lost under further words");
        for refused in [
            anyhow::anyhow!("Is a directory (os error 21)").context("writing temp file notes.md.bot-hq-tmp"),
            anyhow::anyhow!("refusing to shrink 'notes.md' from 2000 to 600 bytes (more than half of it would go)"),
            anyhow::anyhow!("'notes.md' holds content that was never versioned, and snapshotting it failed: nothing was written"),
        ] {
            let refused = made(Err(refused)).expect_err("a refusal was told as made");
            assert!(!not_known(&refused), "{refused:#}");
        }
        let conflict = made(Err(anyhow::anyhow!("{}: 'notes.md' changed since it was read", SignalingBridge::CL_WRITE_CONFLICT))).expect_err("a conflict was told as made");
        assert!(is_conflict(&conflict) && !not_known(&conflict), "{conflict:#}");
        assert!(!not_known(&anyhow::anyhow!("'notes.md' is not written: it is a file the Driver may not read")));
        // Anything else that may have been made after all can be marked so too, and reads as it did.
        let row = unsettled(anyhow::anyhow!("database is locked").context("the file of task 4 was saved as tasks/004-a.md, and its row could not be written"));
        assert!(not_known(&row) && format!("{row:#}") == "the file of task 4 was saved as tasks/004-a.md, and its row could not be written: database is locked", "{row:#}");
    }

    /// A write that was saved while the index could not follow is told as
    /// made, and its account begins with the bridge's own word for that,
    /// whatever the bridge wrapped around it. That word is read at the
    /// account's start only.
    #[test]
    fn an_account_of_a_saved_write_that_was_not_indexed_begins_with_that() {
        let mark = SignalingBridge::CL_WRITTEN_NOT_INDEXED;
        let plain = made(Err(anyhow::anyhow!("{mark}: created 'tasks/001-a.md'. Indexing failed: no room."))).expect("a saved write was told as not made");
        assert!(plain.starts_with(mark) && plain.ends_with("no room.") && not_indexed(&plain), "{plain}");
        let wrapped = made(Err(anyhow::anyhow!("{mark}: created 'tasks/001-a.md'.").context("writing for the planner"))).expect("a saved write was told as not made");
        assert_eq!((wrapped.as_str(), not_indexed(&wrapped)), (format!("{mark}: created 'tasks/001-a.md'.").as_str(), true));
        // A write that was indexed, also one of a file with that word in its name.
        for said in ["created 'tasks/001-a.md' (12 lines)".to_string(), format!("created 'tasks/{mark}.md' (3 lines)")] {
            assert_eq!((made(Ok(said.clone())).unwrap(), not_indexed(&said)), (said.clone(), false));
        }
        // Any other refusal stays a refusal.
        assert!(made(Err(anyhow::anyhow!("write conflict: 'tasks/001-a.md' has changed"))).is_err());
        // What to do about it: read the folder again, never save again. And no more is said of
        // the search than is known: it may be behind, it need not find nothing.
        assert!(NOT_INDEXED_ADVICE.contains("do not save it a second time") && NOT_INDEXED_ADVICE.contains("may be stale") && !NOT_INDEXED_ADVICE.contains("does not find"), "{NOT_INDEXED_ADVICE}");
    }

    /// The bridge's word about the library's last push, as the area passes
    /// it on: each kind stays itself.
    #[test]
    fn the_last_push_is_passed_on_with_its_own_kind() {
        use LibraryPushKind as Theirs;
        for (theirs, ours) in [
            (Theirs::Pushed, PushKind::Pushed),
            (Theirs::UpToDate, PushKind::UpToDate),
            (Theirs::NoRemote, PushKind::NoRemote),
            (Theirs::RefusedSecrets, PushKind::Refused),
            (Theirs::Failed, PushKind::Failed),
            (Theirs::Broke, PushKind::Broke),
        ] {
            let passed_on = push_seen(LibraryPushSeen { at: "2026-11-11T23:00:00.000Z".into(), kind: theirs, summary: "one line".into() });
            assert_eq!(passed_on, PushSeen { at: "2026-11-11T23:00:00.000Z".into(), kind: ours, summary: "one line".into() });
        }
    }

    #[test]
    fn a_library_path_is_relative_and_stays_inside() {
        for (given, clean) in [
            ("notes.md", "notes.md"),
            ("tasks/001-a.md", "tasks/001-a.md"),
            ("./tasks//001-a.md", "tasks/001-a.md"),
            ("tasks/./a.md", "tasks/a.md"),
        ] {
            assert_eq!(clean_rel(given).unwrap(), PathBuf::from(clean), "{given}");
        }
        for bad in ["", "  ", ".", "./", "/etc/passwd", "../notes.md", "tasks/../../x", "tasks\\a.md", "a\0b", "C:\\x"] {
            assert!(clean_rel(bad).is_err(), "{bad:?} was accepted");
        }
    }

    /// A rule that refuses nothing: the path rules are what these tests are about.
    fn any() -> Rule {
        Arc::new(|_: &Path| false)
    }

    #[test]
    fn a_whole_file_is_read_only_from_inside_and_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join("tasks")).unwrap();
        fs::write(root.join("tasks/a.md"), "text\n").unwrap();
        fs::write(dir.path().join("outside.md"), "private\n").unwrap();
        let read_inside = |root: &Path, rel: &Path| read_whole(root, rel, any());

        assert_eq!(read_inside(&root, Path::new("tasks/a.md")).unwrap().as_deref(), Some("text\n"));
        assert_eq!(read_inside(&root, Path::new("tasks/missing.md")).unwrap(), None);
        assert_eq!(read_inside(&root, Path::new("nowhere/a.md")).unwrap(), None);
        assert_eq!(read_inside(&dir.path().join("no-project"), Path::new("a.md")).unwrap(), None);
        assert!(read_inside(&root, Path::new("tasks")).is_err(), "a folder is not a file");
        assert!(read_inside(&root, Path::new("tasks/a.md/deeper")).is_err(), "a file is no folder to look into");
        // The rule is the reader's too: what it names is not opened, whoever asked first.
        let refused = read_whole(&root, Path::new("tasks/a.md"), Arc::new(|path: &Path| path.ends_with("a.md"))).unwrap_err();
        assert!(format!("{refused:#}").contains("'tasks/a.md' is refused"), "{refused:#}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.path().join("outside.md"), root.join("link.md")).unwrap();
            symlink(root.join("tasks/a.md"), root.join("inner-link.md")).unwrap();
            symlink(dir.path(), root.join("up")).unwrap();
            for through in ["link.md", "inner-link.md", "up/outside.md"] {
                let refused = read_inside(&root, Path::new(through)).unwrap_err();
                assert!(format!("{refused:#}").contains("symlink"), "{through}: {refused:#}");
            }
        }

        fs::write(root.join("big.md"), vec![b'a'; MAX_READ_BYTES as usize + 1]).unwrap();
        assert!(read_inside(&root, Path::new("big.md")).is_err(), "a file over the cap");
        fs::write(root.join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_inside(&root, Path::new("binary.md")).is_err(), "a file that is not text");
    }

    /// A search shows a short line whole, and of a long one the stretch
    /// around the first place it found: a hundred characters before it, four
    /// hundred in all, cut between characters and never inside one.
    #[test]
    fn a_hit_is_its_line_or_the_stretch_of_a_long_one_around_what_was_found() {
        assert_eq!(hit_in("a short line with a Needle in it", "needle"), Some(("a short line with a Needle in it".to_string(), false)));
        assert_eq!(hit_in("nothing of the kind", "needle"), None);
        // Exactly the most that is shown whole.
        let just = format!("needle{}", "a".repeat(HIT_CHARS - 6));
        assert_eq!(hit_in(&just, "needle"), Some((just.clone(), false)));
        // Far into a long line, with letters of several bytes before and after.
        let long = format!("{}needle{}", "\u{e9}".repeat(600), "\u{fc}".repeat(600));
        let (shown, cut) = hit_in(&long, "needle").unwrap();
        assert!(cut);
        assert_eq!(shown, format!("{}needle{}", "\u{e9}".repeat(HIT_LEAD_CHARS), "\u{fc}".repeat(HIT_CHARS - HIT_LEAD_CHARS - 6)));
        // Near the start of a long line: what is before it is all there is.
        let early = format!("abc needle{}", "z".repeat(600));
        let (shown, cut) = hit_in(&early, "needle").unwrap();
        assert_eq!((shown.as_str(), cut), (&early[..HIT_CHARS], true));
        // Letters outside ASCII are matched as they are written.
        assert!(hit_in("\u{c9}t\u{e9}", "\u{e9}t\u{e9}").is_none() && hit_in("\u{e9}T\u{e9}", "\u{e9}t\u{e9}").is_some());
    }

    #[test]
    fn a_folder_lists_its_own_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join("tasks/sub")).unwrap();
        for name in ["tasks/b.md", "tasks/a.md", "tasks/sub/deep.md", "top.md"] {
            fs::write(root.join(name), "x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("top.md"), root.join("tasks/link.md")).unwrap();

        assert_eq!(list_inside(&root, Path::new("tasks")).unwrap(), ["tasks/a.md", "tasks/b.md"]);
        assert!(list_inside(&root, Path::new("missing")).unwrap().is_empty());
        assert!(list_inside(&dir.path().join("no-project"), Path::new("tasks")).unwrap().is_empty());
    }

    #[test]
    fn the_boundaries_file_is_recognised_by_name_and_by_where_a_path_leads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join("tasks")).unwrap();

        // By name, whether or not the file exists yet, in any letter case and
        // in any folder.
        for name in [BOUNDARIES_FILE, "Driver-Boundaries.md", "DRIVER-BOUNDARIES.MD", "tasks/driver-boundaries.md"] {
            assert!(leads_to_boundaries(&root, Path::new(name)).unwrap(), "{name}");
        }
        for other in ["notes.md", "tasks/001-a.md", "driver-boundaries.md.bak", "my-driver-boundaries.md"] {
            assert!(!leads_to_boundaries(&root, Path::new(other)).unwrap(), "{other}");
        }

        // By where the path leads.
        fs::write(root.join(BOUNDARIES_FILE), "mine\n").unwrap();
        fs::write(root.join("notes.md"), "notes\n").unwrap();
        assert!(!leads_to_boundaries(&root, Path::new("notes.md")).unwrap());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join(BOUNDARIES_FILE), root.join("alias.md")).unwrap();
            fs::hard_link(root.join(BOUNDARIES_FILE), root.join("twin.md")).unwrap();
            std::os::unix::fs::symlink(&root, root.join("tasks/loop")).unwrap();
            for sneaky in ["alias.md", "twin.md", "tasks/loop/notes.md"] {
                assert!(leads_to_boundaries(&root, Path::new(sneaky)).is_ok_and(|yes| yes) || leads_to_boundaries(&root, Path::new(sneaky)).is_err(), "{sneaky} was let through");
            }
        }
    }

    #[test]
    fn each_writer_has_its_own_name_in_the_history() {
        assert_eq!((Writer::Driver.label(), Writer::Driver.id()), ("driver", "native-driver"));
        assert_eq!((Writer::Planner.label(), Writer::Planner.id()), ("planner", "native-planner"));
    }
}
