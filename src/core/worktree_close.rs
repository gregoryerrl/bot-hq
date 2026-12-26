//! What a close does with the session's own worktree, and what it says of it.
//!
//! `git worktree remove` refuses a worktree with changed or untracked files,
//! and deletes the files git IGNORES without a word: a report, a log or an
//! environment file went with the build output. So the close reads first what
//! is ignored there:
//!
//! - only build output: the worktree goes, as before;
//! - any other ignored file: the build output goes, the worktree stays with
//!   the file in it;
//! - with the word of whoever decides the close ([`DeleteWord`]): the files
//!   go with the worktree. The user's word is for the list a dialog showed: a
//!   list that is another one by then deletes nothing;
//!   What could not be read in time was not shown for what it is: no word
//!   deletes it, and the worktree stays with it;
//! - changed or untracked files, a lock, a read that failed, or a path that is
//!   not the session's own worktree any more: nothing is touched.
//!
//! What is said is names and sizes, never contents. What counts as build
//! output is a short list of what a tool makes again ([`is_build_output`]);
//! everything else is somebody's file.
//!
//! Synchronous like `core::worktree`: call from `spawn_blocking`.

use crate::core::worktree::{remove_worktree_if_clean, RemoveOutcome};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use specta::Type;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How many names a card or a chat row shows before the rest is a count.
const SHOWN: usize = 10;
/// How many a controller's answer names.
const ANSWERED: usize = 200;
/// How long the entries of one list may take to read, together: one look at
/// each, and the names of one folder at a time.
const SIZING: Duration = Duration::from_secs(2);
/// The longest name that a card, a chat row or an answer shows whole.
const NAME_CHARS: usize = 160;

/// One ignored file or folder, as it is said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct NamedFile {
    /// Its path in the worktree; a folder ends in `/`.
    pub name: String,
    /// "12.0 KB", or that it was not read.
    pub size: String,
    #[serde(skip)]
    exact: Result<Extent, Unread>,
}

/// Why an entry has no [`Extent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unread {
    Late,
    Failed,
}

/// What is in a file or a folder: how much, and a seal over every entry of it.
/// A size alone, even an exact one, stays as it is when a file is replaced by
/// another of the same size.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Extent {
    bytes: u64,
    seal: String,
}

/// The first names of a list in one line, and how many more there are.
fn text(files: &[NamedFile]) -> String {
    let mut names: Vec<String> =
        files.iter().take(SHOWN).map(|f| format!("`{}` ({})", short(&f.name), f.size)).collect();
    if files.len() > SHOWN {
        names.push(format!("{} more", files.len() - SHOWN));
    }
    names.join(", ")
}

/// A list as a controller's answer names it.
fn answered(files: &[NamedFile]) -> Value {
    let named: Vec<Value> =
        files.iter().take(ANSWERED).map(|f| json!({"name": short(&f.name), "size": f.size})).collect();
    json!({"files": named, "more": files.len().saturating_sub(ANSWERED)})
}

/// The word of whoever decides a close on the ignored files that are no build
/// output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteWord {
    /// None was given: they stay, and the worktree with them.
    None,
    /// A controller's: they go, whatever is there that can be read.
    Unseen,
    /// The user's, for the list with this [`WorktreePreview::digest`].
    Shown(String),
}

/// What a close would do, for the card and the two dialogs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Type)]
pub struct WorktreePreview {
    /// The worktree stays as it is, and why.
    pub kept_whole: Option<String>,
    /// Ignored files that are no build output, all of them: they stay, in the
    /// worktree.
    pub files: Vec<NamedFile>,
    /// Build output, which goes.
    pub build: Vec<NamedFile>,
    /// Names this list: the files with their sizes, and the build output by
    /// name alone, because a build that runs changes its size all the time.
    /// The word to delete the files comes back with it. Empty when nothing
    /// is touched.
    // Empty too when none of the files could be read: there is no word for
    // them then, and the dialogs offer none.
    pub digest: String,
}

impl WorktreePreview {
    /// The close card's line; `None` when there is nothing to say.
    pub fn card_line(&self) -> Option<String> {
        if let Some(why) = &self.kept_whole {
            return Some(format!("Its worktree is kept whole: {why}."));
        }
        match (self.files.is_empty(), self.build.is_empty()) {
            (true, true) => None,
            (true, false) => Some(format!("Deleted with its worktree, as build output: {}.", text(&self.build))),
            (false, true) => Some(format!("Kept in its worktree: {}.", text(&self.files))),
            (false, false) => Some(format!(
                "Kept in its worktree: {}. Deleted as build output: {}.",
                text(&self.files),
                text(&self.build)
            )),
        }
    }
}

/// What became of the worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeFate {
    /// The session ran in no worktree of its own.
    None,
    /// It was gone already.
    Gone,
    Removed { deleted: Vec<NamedFile> },
    Kept { path: PathBuf, reason: String, files: Vec<NamedFile>, deleted: Vec<NamedFile> },
    /// Not decided by this call: the close-out turn runs first, or another
    /// close of the session is at it. The session's chat says it then.
    Later,
}

impl WorktreeFate {
    /// The controller's answer.
    pub fn json(&self) -> Value {
        match self {
            WorktreeFate::None => Value::Null,
            WorktreeFate::Gone => json!({"state": "gone"}),
            WorktreeFate::Removed { deleted } => json!({"state": "removed", "deleted": answered(deleted)}),
            WorktreeFate::Kept { reason, files, deleted, .. } => {
                json!({"state": "kept", "reason": reason, "kept": answered(files), "deleted": answered(deleted)})
            }
            WorktreeFate::Later => json!({
                "state": "later",
                "reason": "the close-out turn runs first, or another close of this session is at it; the \
                           session's chat says then what became of the worktree",
            }),
        }
    }

    /// The row in the session's chat; `None` when no file was kept or deleted.
    pub fn row(&self) -> Option<String> {
        match self {
            WorktreeFate::Removed { deleted } if !deleted.is_empty() => Some(format!(
                "[System: this session's worktree was removed. Files git ignores that went with it: {}.]",
                text(deleted)
            )),
            WorktreeFate::Kept { path, reason, files, deleted } => {
                let mut row = format!("[System: this session's worktree was kept, {}: {reason}.", path.display());
                if !files.is_empty() {
                    row.push_str(&format!(" Kept in it: {}.", text(files)));
                }
                if !deleted.is_empty() {
                    row.push_str(&format!(" Deleted from it: {}.", text(deleted)));
                }
                row.push(']');
                Some(row)
            }
            _ => None,
        }
    }
}

/// What git reports of a worktree that may be closed: its ignored entries,
/// a folder with nothing else in it as one.
#[derive(Debug, Default)]
struct Ignored {
    files: Vec<PathBuf>,
    build: Vec<PathBuf>,
}

impl Ignored {
    /// What is in this list and was not in `before`, or as the other kind.
    fn beyond(self, before: &Self) -> Self {
        let new = |now: Vec<PathBuf>, then: &[PathBuf]| {
            let then: HashSet<&PathBuf> = then.iter().collect();
            now.into_iter().filter(|path| !then.contains(path)).collect()
        };
        Self { files: new(self.files, &before.files), build: new(self.build, &before.build) }
    }
}

fn git_out(worktree: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = crate::core::git::hardened(worktree)
        .args(args)
        .output()
        .with_context(|| format!("running git {args:?}"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

/// A path as git printed it with `-z`: its bytes, unquoted.
fn path_of(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(std::str::from_utf8(bytes).context("a file name that is not UTF-8")?))
    }
}

/// The folder git's answer to `asked` names, as the disk has it.
fn git_folder(at: &Path, asked: &str) -> Result<PathBuf> {
    let said = git_out(at, &["rev-parse", asked])?;
    let folder = at.join(path_of(said.strip_suffix(b"\n").unwrap_or(&said))?);
    folder.canonicalize().with_context(|| format!("no folder for {asked}"))
}

/// Why this path is not the worktree that `base_repo` has there, or `None`
/// when it is. bot-hq deletes files in it itself, where git would have looked:
/// the path is a stored one, and something else can stand there by now.
fn not_its_own(base_repo: &Path, worktree: &Path) -> Result<Option<&'static str>> {
    // The two folders that are the session's. Those above are the data
    // folder's, which may well stand on another disk.
    for own in [Some(worktree), worktree.parent()].into_iter().flatten() {
        if std::fs::symlink_metadata(own)?.is_symlink() {
            return Ok(Some("its path is a link to another folder"));
        }
    }
    if git_folder(worktree, "--git-common-dir")? != git_folder(base_repo, "--git-common-dir")? {
        return Ok(Some("a worktree of another repository stands at its path"));
    }
    // What git keeps of this worktree names the `.git` file it belongs to.
    let record = git_folder(worktree, "--git-dir")?;
    let of = std::fs::read(record.join("gitdir")).context("no worktree's record")?;
    let of = record.join(path_of(of.trim_ascii_end())?);
    let of = of.parent().and_then(|folder| folder.canonicalize().ok());
    Ok((of != Some(worktree.canonicalize()?)).then_some("git has another folder for the worktree at its path"))
}

/// The ignored entries, or why the worktree is kept whole.
fn look(base_repo: &Path, worktree: &Path) -> std::result::Result<Ignored, String> {
    let unread = |e: anyhow::Error| format!("its files could not be read ({e:#})");
    // A main checkout is never a session's own worktree: its `.git` is a folder.
    if !worktree.join(".git").is_file() {
        return Err("it is not a linked worktree".into());
    }
    if let Some(why) = not_its_own(base_repo, worktree).map_err(unread)? {
        return Err(why.into());
    }
    let lock = git_out(worktree, &["rev-parse", "--git-path", "locked"]).map_err(unread)?;
    let lock = path_of(lock.strip_suffix(b"\n").unwrap_or(&lock)).map_err(unread)?;
    if worktree.join(lock).exists() {
        return Err("it is locked".into());
    }
    let listed = git_out(
        worktree,
        &["status", "--porcelain=v1", "-z", "--untracked-files=normal", "--ignored=traditional"],
    )
    .map_err(unread)?;
    let mut changed = 0usize;
    let mut found = Ignored::default();
    let mut entries = listed.split(|b| *b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
        let (Some(code), Some(name)) = (entry.get(..2), entry.get(3..)) else {
            return Err(unread(anyhow::anyhow!("git's answer was not understood")));
        };
        if code != b"!!" {
            changed += 1;
            // A rename's or a copy's other name is an entry of its own.
            if code.iter().any(|c| matches!(c, b'R' | b'C')) {
                entries.next();
            }
            continue;
        }
        // Without git's trailing slash: a link behind it would be followed.
        let path = path_of(name.strip_suffix(b"/").unwrap_or(name)).map_err(unread)?;
        if is_build_output(&worktree.join(&path)) {
            found.build.push(path);
        } else {
            found.files.push(path);
        }
    }
    if changed > 0 {
        return Err(format!("{changed} uncommitted change{}", if changed == 1 { "" } else { "s" }));
    }
    Ok(found)
}

/// Folders that a tool fills and fills again, by name alone.
const BUILD_FOLDERS: [&str; 7] =
    ["node_modules", "dist", ".vite", ".next", ".turbo", "__pycache__", ".pytest_cache"];

/// Does a tool make this ignored entry again? Three names need more than the
/// name, because people use them too: `target` carries cargo's cache mark,
/// `vendor` Composer's loader, `gen` holds only Tauri's `schemas`. A link
/// under any of the names but `gen` is only a pointer. A log is no build
/// output: somebody may want to read it.
fn is_build_output(path: &Path) -> bool {
    let (Some(name), Ok(meta)) = (path.file_name().and_then(|n| n.to_str()), std::fs::symlink_metadata(path)) else {
        return false;
    };
    if meta.is_symlink() {
        return BUILD_FOLDERS.contains(&name) || matches!(name, "target" | "vendor");
    }
    if !meta.is_dir() {
        return name == ".DS_Store" || name.ends_with(".tsbuildinfo");
    }
    match name {
        "target" => has_cargos_mark(&path.join("CACHEDIR.TAG")),
        "vendor" => path.join("autoload.php").is_file(),
        "gen" => std::fs::read_dir(path).is_ok_and(|entries| {
            let names: Vec<_> = entries.map(|e| e.map(|e| e.file_name())).collect();
            names.len() == 1 && names.iter().all(|n| n.as_ref().is_ok_and(|n| n == "schemas"))
        }),
        other => BUILD_FOLDERS.contains(&other),
    }
}

/// Does this file begin as cargo's cache mark does? Anything can stand under
/// its name: only a regular file is opened, no link is followed, no pipe is
/// waited for, and no more is read than the mark has.
fn has_cargos_mark(tag: &Path) -> bool {
    const MARK: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    if !std::fs::symlink_metadata(tag).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // For one that took the file's place since.
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // The same there: a link is opened itself, and is no regular file.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        open.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let Ok(file) = open.open(tag) else { return false };
    let mut read = Vec::with_capacity(MARK.len());
    file.metadata().is_ok_and(|meta| meta.is_file()) && file.take(MARK.len() as u64).read_to_end(&mut read).is_ok() && read == MARK
}

/// How much a file holds, or all in a folder, sealed ([`seal_entry`]); a link
/// counts as itself. Not when `late` says that the time is over, asked before
/// each entry and once more behind the last, nor when something in it cannot be
/// read. The entries are taken in the order of their names, so the order the
/// disk gives them in is no difference. No file is opened.
fn extent_of(path: &Path, late: &dyn Fn() -> bool) -> Result<Extent, Unread> {
    let failed = |_: std::io::Error| Unread::Failed;
    let in_time = || if late() { Err(Unread::Late) } else { Ok(()) };
    let mut bytes = 0u64;
    let mut seal = Sha256::new();
    let mut open = vec![path.to_path_buf()];
    while let Some(next) = open.pop() {
        in_time()?;
        let meta = std::fs::symlink_metadata(&next).map_err(failed)?;
        seal_entry(&mut seal, next.strip_prefix(path).unwrap_or(&next), &meta);
        if meta.is_dir() {
            let mut inside = vec![];
            for entry in std::fs::read_dir(&next).map_err(failed)? {
                in_time()?;
                inside.push(entry.map_err(failed)?.path());
            }
            inside.sort_unstable();
            open.append(&mut inside);
        } else {
            bytes = bytes.saturating_add(meta.len());
        }
    }
    // The last read may have been the slow one.
    in_time()?;
    Ok(Extent { bytes, seal: format!("{:x}", seal.finalize()) })
}

/// What tells one entry from another that took its place: its name, its kind,
/// its size and when it last changed. On Unix the time its inode changed too,
/// which nobody sets back: a file put there with an old time is another one.
fn seal_entry(seal: &mut Sha256, name: &Path, meta: &std::fs::Metadata) {
    let name = name.as_os_str().as_encoded_bytes();
    let kind = match meta.file_type() {
        kind if kind.is_symlink() => 'l',
        kind if kind.is_dir() => 'd',
        kind if kind.is_file() => 'f',
        _ => 'o',
    };
    seal.update(format!("{} ", name.len()));
    seal.update(name);
    seal.update(format!(" {kind} {} {:?}", meta.len(), meta.modified().ok()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        seal.update(format!(" {}.{}", meta.ctime(), meta.ctime_nsec()));
    }
    seal.update([0]);
}

fn size_text(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["bytes", "KB", "MB"] {
        if size < 1024.0 {
            return if unit == "bytes" { format!("{bytes} bytes") } else { format!("{size:.1} {unit}") };
        }
        size /= 1024.0;
    }
    format!("{size:.1} GB")
}

/// A name as it can stand in a line: no control character, no backquote that
/// would end its mark. A folder's ends in `/`.
fn shown_name(path: &Path, folder: bool) -> String {
    let mut name: String = path
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_control() || c == '`' { '\u{fffd}' } else { c })
        .collect();
    if folder {
        name.push('/');
    }
    name
}

/// A shown name that is not endless.
fn short(name: &str) -> String {
    let (whole, end) = name.strip_suffix('/').map_or((name, ""), |n| (n, "/"));
    match whole.char_indices().nth(NAME_CHARS) {
        Some((at, _)) => format!("{}…{end}", &whole[..at]),
        None => name.to_string(),
    }
}

/// `paths` with their sizes, as far as they can be read before `until`;
/// `unread` says of one that was not read what becomes of it.
fn named(worktree: &Path, paths: &[PathBuf], until: Instant, unread: fn(Unread) -> &'static str) -> Vec<NamedFile> {
    paths
        .iter()
        .map(|path| {
            let at = worktree.join(path);
            let folder = std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir());
            let exact = extent_of(&at, &|| Instant::now() >= until);
            let size = exact.as_ref().map_or_else(|why| unread(*why).to_string(), |e| size_text(e.bytes));
            NamedFile { name: shown_name(path, folder), size, exact }
        })
        .collect()
}

/// Somebody's files, each sealed or said to be kept.
fn named_files(worktree: &Path, found: &Ignored, sizing: Duration) -> Vec<NamedFile> {
    named(worktree, &found.files, Instant::now() + sizing, |why| match why {
        Unread::Late => "could not be read in time, kept",
        Unread::Failed => "could not be read, kept",
    })
}

/// Build output goes by its name, read or not.
fn named_build(worktree: &Path, found: &Ignored, sizing: Duration) -> Vec<NamedFile> {
    named(worktree, &found.build, Instant::now() + sizing, |_| "size not read")
}

/// See [`WorktreePreview::digest`]: over the names as the disk has them.
fn digest_of(found: &Ignored, files: &[NamedFile]) -> String {
    if !files.is_empty() && files.iter().all(|f| f.exact.is_err()) {
        return String::new();
    }
    let mut hash = Sha256::new();
    for (path, said) in found.files.iter().zip(files) {
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(said.exact.as_ref().map_or("kept", |e| &e.seal));
        hash.update([0]);
    }
    for path in &found.build {
        hash.update([1]);
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

/// What closing would do with this worktree now. `None` when there is none.
pub fn preview(base_repo: &Path, worktree: &Path) -> Option<WorktreePreview> {
    preview_within(base_repo, worktree, SIZING)
}

fn preview_within(base_repo: &Path, worktree: &Path, sizing: Duration) -> Option<WorktreePreview> {
    if !worktree.exists() {
        return None;
    }
    Some(match look(base_repo, worktree) {
        Err(why) => WorktreePreview { kept_whole: Some(why), ..Default::default() },
        Ok(found) => {
            let files = named_files(worktree, &found, sizing);
            WorktreePreview {
                kept_whole: None,
                digest: digest_of(&found, &files),
                build: named_build(worktree, &found, sizing),
                files,
            }
        }
    })
}

/// Delete one ignored entry; a link itself, never what it points to.
fn delete(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        // A link to a folder is a folder to Windows.
        std::fs::remove_file(path).or_else(|e| if meta.is_symlink() { std::fs::remove_dir(path) } else { Err(e) })
    }
}

/// Close the worktree: see the module's text. What is there is read here
/// again, whatever a card or a dialog showed before.
pub fn close_worktree(base_repo: &Path, worktree: &Path, word: &DeleteWord) -> WorktreeFate {
    close_within(base_repo, worktree, word, SIZING, |_| ())
}

/// `meanwhile` runs when the sizes are read (1) and when what is to go was read
/// a second time (2): a test stands there what happens in that time.
fn close_within(base_repo: &Path, worktree: &Path, word: &DeleteWord, sizing: Duration, meanwhile: impl Fn(u8)) -> WorktreeFate {
    if !worktree.exists() {
        remove_worktree_if_clean(base_repo, worktree); // prunes git's record of it
        return WorktreeFate::Gone;
    }
    let kept = |reason: String, files: Vec<NamedFile>, deleted: Vec<NamedFile>| WorktreeFate::Kept {
        path: worktree.to_path_buf(),
        reason,
        files,
        deleted,
    };
    let found = match look(base_repo, worktree) {
        Ok(found) => found,
        Err(why) => return kept(why, vec![], vec![]),
    };
    // The files last: what the word is held to is read as late as can be.
    let build = named_build(worktree, &found, sizing);
    let files = named_files(worktree, &found, sizing);
    if matches!(word, DeleteWord::Shown(shown) if *shown != digest_of(&found, &files)) {
        let there = files.into_iter().chain(build).collect();
        return kept("the files git ignores in it are not those that the dialog showed, so none was deleted".into(), there, vec![]);
    }
    let stays = |file: &NamedFile| *word == DeleteWord::None || file.exact.is_err();
    meanwhile(1);
    // git names a folder that is ignored whole by its own name alone, whatever
    // comes into it: those are read a second time. Before git's list, because
    // this too can take seconds.
    let going = found.files.iter().zip(&files).filter(|(_, said)| !stays(said));
    let (paths, sealed): (Vec<_>, Vec<_>) = going.map(|(path, said)| (path.clone(), &said.exact)).unzip();
    let going = Ignored { files: paths, build: vec![] };
    if named_files(worktree, &going, sizing).iter().map(|said| &said.exact).ne(sealed) {
        let mut there = named_files(worktree, &found, sizing);
        there.extend(build);
        return kept(
            "files that git ignores changed, or could not be read again, right before the deletion, so none was deleted".into(),
            there,
            vec![],
        );
    }
    // Reading the sizes took its time: is it still that list? What came
    // meanwhile would go with the worktree, and nobody would be told.
    meanwhile(2);
    let now = match look(base_repo, worktree) {
        Ok(now) => now,
        Err(why) => return kept(why, vec![], vec![]),
    };
    let came = now.beyond(&found);
    if !(came.files.is_empty() && came.build.is_empty()) {
        let mut there = named_files(worktree, &came, sizing);
        there.extend(named_build(worktree, &came, sizing));
        let first: HashSet<String> = there.iter().map(|f| f.name.clone()).collect();
        there.extend(files.into_iter().chain(build).filter(|f| !first.contains(&f.name)));
        return kept("files that git ignores came into it while it was read, so none was deleted".into(), there, vec![]);
    }
    if files.iter().any(stays) {
        // git would take the whole worktree: what goes is deleted here, one by one.
        let (mut there, mut deleted) = (vec![], vec![]);
        let files = found.files.iter().zip(files).map(|(path, said)| (path, stays(&said), said));
        for (path, stays, said) in files.chain(found.build.iter().zip(build).map(|(path, said)| (path, false, said))) {
            if stays {
                there.push(said);
                continue;
            }
            match delete(&worktree.join(path)) {
                Ok(()) => deleted.push(said),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(?e, path = %path.display(), "close: an ignored file was not deleted");
                    there.push(said);
                }
            }
        }
        let why = match word {
            DeleteWord::None => "it holds files git ignores that are no build output",
            _ => "it holds files git ignores that could not be read, and those are not deleted",
        };
        return kept(why.into(), there, deleted);
    }
    match remove_worktree_if_clean(base_repo, worktree) {
        RemoveOutcome::Removed => WorktreeFate::Removed { deleted: files.into_iter().chain(build).collect() },
        RemoveOutcome::Gone => WorktreeFate::Gone,
        // git stopped, perhaps half-way: say what is gone and what is not.
        RemoveOutcome::Kept(why) => {
            let paths = found.files.iter().chain(&found.build);
            let (there, gone): (Vec<_>, Vec<_>) = paths
                .zip(files.into_iter().chain(build))
                .partition(|(path, _)| std::fs::symlink_metadata(worktree.join(path)).is_ok());
            let said = |list: Vec<(&PathBuf, NamedFile)>| -> Vec<NamedFile> { list.into_iter().map(|(_, f)| f).collect() };
            kept(format!("git did not remove it ({why})"), said(there), said(gone))
        }
    }
}

/// A repository and a session's worktree of it that holds an ignored report
/// and cargo's output: the tests of the close paths outside this module.
#[cfg(test)]
pub(crate) fn worktree_with_a_report(at: &Path, session: &str) -> (PathBuf, PathBuf) {
    let base = at.join("myproject");
    if !base.exists() {
        std::fs::create_dir_all(&base).unwrap();
        let git = |args: &[&str]| {
            let named = ["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "commit.gpgsign=false"];
            let out = crate::process::command("git").arg("-C").arg(&base).args(named).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(base.join(".gitignore"), "target\nREPORT.md\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
    }
    let wt = crate::core::worktree::session_worktree_path(at, session, &base).unwrap();
    crate::core::worktree::ensure_worktree(&base, &wt, &crate::core::worktree::branch_for_session(session)).unwrap();
    std::fs::create_dir(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();
    std::fs::write(wt.join("REPORT.md"), "what I found").unwrap();
    (base, wt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::worktree::{branch_for_session, ensure_worktree, session_worktree_path};
    use tempfile::TempDir;

    const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# made by cargo\n";

    struct Fixture {
        _base: TempDir,
        _data: TempDir,
        base: PathBuf,
        wt: PathBuf,
    }

    impl Fixture {
        /// A repository that ignores what this one's worktrees do, and a
        /// session's worktree of it.
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let base = dir.path().join("myproject");
            std::fs::create_dir(&base).unwrap();
            let git = |args: &[&str]| {
                let out = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&base)
                    .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "commit.gpgsign=false"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            };
            git(&["init", "-q", "-b", "main"]);
            std::fs::write(
                base.join(".gitignore"),
                "target\nnode_modules\ndist\nvendor\ngen\n*.tsbuildinfo\n.DS_Store\n.env\n*.log\nREPORT.md\nnotes/\n",
            )
            .unwrap();
            std::fs::create_dir(base.join("web")).unwrap();
            std::fs::write(base.join("web/page.ts"), "1\n").unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", "init"]);
            let data = TempDir::new().unwrap();
            let wt = session_worktree_path(data.path(), "s-1", &base).unwrap();
            ensure_worktree(&base, &wt, &branch_for_session("s-1")).unwrap();
            Self { _base: dir, _data: data, base, wt }
        }

        fn put(&self, path: &str, text: &str) {
            let at = self.wt.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        }

        fn build_output(&self) {
            self.put("target/CACHEDIR.TAG", CARGO_TAG);
            self.put("target/debug/app", "binary");
            self.put("web/node_modules/a/index.js", "js");
            self.put("web/dist/index.html", "html");
            self.put("web/tsconfig.tsbuildinfo", "{}");
            self.put("vendor/autoload.php", "<?php");
            self.put("gen/schemas/desktop.json", "{}");
            self.put(".DS_Store", "x");
        }

        fn close(&self, word: DeleteWord) -> WorktreeFate {
            close_worktree(&self.base, &self.wt, &word)
        }
    }

    fn names(files: &[NamedFile]) -> Vec<&str> {
        let mut names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    const BUILD: [&str; 7] = [
        ".DS_Store",
        "gen/",
        "target/",
        "vendor/",
        "web/dist/",
        "web/node_modules/",
        "web/tsconfig.tsbuildinfo",
    ];

    /// The defect: an ignored report went with the worktree and nobody was
    /// told. It stays now, the build output beside it goes, and both are named.
    #[test]
    fn an_ignored_report_keeps_the_worktree_and_the_build_output_goes() {
        let f = Fixture::new();
        f.build_output();
        f.put("REPORT.md", "what I found");
        f.put("web/run.log", "a log is somebody's file");
        let card = preview(&f.base, &f.wt).unwrap().card_line().unwrap();
        let fate = f.close(DeleteWord::None);
        let WorktreeFate::Kept { files, deleted, .. } = &fate else { panic!("{fate:?}") };
        assert_eq!(names(files), ["REPORT.md", "web/run.log"]);
        assert_eq!(names(deleted), BUILD);
        assert_eq!(std::fs::read_to_string(f.wt.join("REPORT.md")).unwrap(), "what I found");
        for gone in ["target", "web/node_modules", "web/dist", "vendor", "gen", "web/tsconfig.tsbuildinfo"] {
            assert!(!f.wt.join(gone).exists(), "{gone} is build output");
        }
        assert!(f.wt.join("web/page.ts").exists());
        for said in [card, fate.row().unwrap()] {
            assert!(said.contains("Kept in it") && said.contains("`REPORT.md` (12 bytes)") && said.contains("`target/` ("), "{said}");
        }
        assert_eq!(fate.json()["state"], "kept");
        assert_eq!(fate.json()["kept"]["files"][0]["size"], "12 bytes");
        // Closed again after a reopen: the same answer, nothing more to delete.
        let WorktreeFate::Kept { deleted, .. } = f.close(DeleteWord::None) else { panic!() };
        assert!(deleted.is_empty());
    }

    /// Only build output: the worktree goes, as before, and what went is named.
    #[test]
    fn a_worktree_with_only_build_output_is_removed() {
        let f = Fixture::new();
        f.build_output();
        let card = preview(&f.base, &f.wt).unwrap().card_line().unwrap();
        assert!(card.starts_with("Deleted with its worktree, as build output: "), "{card}");
        let fate = f.close(DeleteWord::None);
        let WorktreeFate::Removed { deleted } = &fate else { panic!("{fate:?}") };
        assert_eq!(names(deleted), BUILD);
        assert!(!f.wt.exists());
        assert!(fate.row().unwrap().contains("`target/`"));

        let f = Fixture::new();
        assert_eq!(preview(&f.base, &f.wt).unwrap().card_line(), None, "nothing ignored: nothing to say");
        let fate = f.close(DeleteWord::None);
        assert_eq!(fate, WorktreeFate::Removed { deleted: vec![] });
        assert_eq!(fate.row(), None);
        assert_eq!(f.close(DeleteWord::None), WorktreeFate::Gone);
        assert_eq!(preview(&f.base, &f.wt), None);
    }

    /// The word of whoever decides the close: the files go too, and are named.
    #[test]
    fn the_word_to_delete_takes_the_ignored_files_along_and_names_them() {
        let f = Fixture::new();
        f.put("REPORT.md", "what I found");
        f.put(".env", "KEY=value");
        let fate = f.close(DeleteWord::Unseen);
        let WorktreeFate::Removed { deleted } = &fate else { panic!("{fate:?}") };
        assert_eq!(names(deleted), [".env", "REPORT.md"]);
        assert!(!f.wt.exists());
        assert!(!format!("{fate:?}{:?}{}", fate.row(), fate.json()).contains("KEY="), "never a file's text");
    }

    /// Uncommitted work, a lock or a read that failed: nothing is touched,
    /// also with the word to delete.
    #[test]
    fn a_worktree_that_is_kept_whole_loses_nothing() {
        for case in ["changed", "untracked", "locked", "unread"] {
            let f = Fixture::new();
            f.build_output();
            f.put("REPORT.md", "what I found");
            let git = |args: &[&str]| assert!(crate::core::git::hardened(&f.base).args(args).status().unwrap().success());
            let mut dot_git = String::new();
            match case {
                "changed" => f.put("web/page.ts", "2\n"),
                "untracked" => f.put("new.rs", "fn wip() {}\n"),
                "locked" => git(&["worktree", "lock", f.wt.to_str().unwrap()]),
                _ => {
                    dot_git = std::fs::read_to_string(f.wt.join(".git")).unwrap();
                    f.put(".git", "gitdir: /nowhere/at/all\n");
                }
            }
            for word in [DeleteWord::None, DeleteWord::Unseen, DeleteWord::Shown(String::new())] {
                let fate = f.close(word);
                let WorktreeFate::Kept { reason, files, deleted, .. } = &fate else { panic!("{case}: {fate:?}") };
                let want = match case {
                    "changed" | "untracked" => "1 uncommitted change",
                    "locked" => "it is locked",
                    _ => "its files could not be read",
                };
                assert!(reason.starts_with(want), "{case}: {reason}");
                assert!(files.is_empty() && deleted.is_empty(), "{case}");
                assert!(f.wt.join("target/debug/app").exists() && f.wt.join("REPORT.md").exists(), "{case}: whole");
                assert_eq!(preview(&f.base, &f.wt).unwrap().kept_whole.as_ref(), Some(reason), "{case}: said before too");
            }
            if !dot_git.is_empty() {
                f.put(".git", &dot_git);
            }
        }
    }

    /// The names people use too are build output only with the tool's own
    /// mark, and a log never is.
    #[test]
    fn a_name_alone_does_not_make_build_output() {
        for (path, text) in [
            ("target/plan.md", "a folder somebody named target"),
            ("vendor/list.txt", "of vendors"),
            ("gen/schemas/a.json", "{}"),
            ("notes/today.md", "n"),
            ("build.log", "l"),
        ] {
            let f = Fixture::new();
            f.put(path, text);
            if path.starts_with("gen/") {
                f.put("gen/mine.txt", "beside the schemas");
            }
            let fate = f.close(DeleteWord::None);
            assert!(matches!(&fate, WorktreeFate::Kept { deleted, .. } if deleted.is_empty()), "{path}: {fate:?}");
            assert_eq!(std::fs::read_to_string(f.wt.join(path)).unwrap(), text);
        }
    }

    /// A linked `node_modules` or `target`: the link goes, what it points to
    /// is neither sized nor touched.
    #[cfg(unix)]
    #[test]
    fn a_link_is_never_followed() {
        let elsewhere = TempDir::new().unwrap();
        std::fs::write(elsewhere.path().join("shared.js"), "x".repeat(5000)).unwrap();
        for keep in [true, false] {
            let f = Fixture::new();
            for link in ["node_modules", "target", "web/dist"] {
                std::os::unix::fs::symlink(elsewhere.path(), f.wt.join(link)).unwrap();
            }
            if keep {
                f.put("REPORT.md", "r");
            }
            let fate = f.close(DeleteWord::None);
            let (WorktreeFate::Kept { deleted, .. } | WorktreeFate::Removed { deleted }) = &fate else { panic!("{fate:?}") };
            assert_eq!(names(deleted), ["node_modules", "target", "web/dist"], "keep {keep}");
            assert!(deleted.iter().all(|f| f.size.ends_with(" bytes") && f.size != "5000 bytes"), "{deleted:?}");
            assert!(f.wt.join("node_modules").symlink_metadata().is_err());
            assert_eq!(f.wt.exists(), keep);
            assert!(elsewhere.path().join("shared.js").exists());
        }
        // Somebody's own link counts as a file of theirs, and stays.
        let f = Fixture::new();
        std::os::unix::fs::symlink(elsewhere.path(), f.wt.join("run.log")).unwrap();
        assert!(matches!(f.close(DeleteWord::None), WorktreeFate::Kept { .. }));
        assert!(f.wt.join("run.log").symlink_metadata().is_ok());
    }

    /// The user's word is for the list that was shown. A file that came, grew
    /// or went since, or build output of a new name, makes it another list:
    /// nothing is deleted then, and what is there is named.
    #[test]
    fn the_word_for_a_shown_list_deletes_that_list_only() {
        let shown = |f: &Fixture| DeleteWord::Shown(preview(&f.base, &f.wt).unwrap().digest);
        let fresh = || {
            let f = Fixture::new();
            f.build_output();
            f.put("REPORT.md", "what I found");
            f.put("web/run.log", "l");
            f.put("notes/a", &"n".repeat(20_480));
            f
        };
        for (case, path, text) in [
            ("another file", "late.log", "written after the dialog"),
            ("a file that grew", "REPORT.md", "what I found, and more"),
            ("one more file in a folder, its size shown as before", "notes/b", "x"),
            ("an empty one", "notes/empty", ""),
            ("other build output", "node_modules/a.js", "js"),
        ] {
            let f = fresh();
            let word = shown(&f);
            f.put(path, text);
            let fate = f.close(word);
            let WorktreeFate::Kept { reason, files, deleted, .. } = &fate else { panic!("{case}: {fate:?}") };
            assert!(reason.contains("not those that the dialog showed"), "{case}: {reason}");
            assert!(deleted.is_empty() && f.wt.join("target/debug/app").exists(), "{case}: nothing is deleted");
            assert_eq!(std::fs::read_to_string(f.wt.join(path)).unwrap(), text, "{case}");
            assert!(names(files).contains(&"REPORT.md") && names(files).contains(&"target/"), "{case}: {files:?}");
        }
        let f = fresh();
        let word = shown(&f);
        std::fs::remove_file(f.wt.join("web/run.log")).unwrap();
        assert!(matches!(f.close(word), WorktreeFate::Kept { .. }), "a file that went");
        assert!(f.wt.join("REPORT.md").exists());

        // The same list, though a build ran on meanwhile: it goes as shown.
        let f = fresh();
        let word = shown(&f);
        f.put("target/debug/more", "of the same build output");
        let fate = f.close(word);
        let WorktreeFate::Removed { deleted } = &fate else { panic!("{fate:?}") };
        assert!(names(deleted).contains(&"REPORT.md") && names(deleted).contains(&"web/run.log"));
        assert!(!f.wt.exists());
    }

    /// The size of all in a folder is no word on what is in it: a file that was
    /// replaced by one of the same size, or that has another name, is another
    /// list. What nobody touched is the same one, however often it is read.
    #[test]
    fn a_file_replaced_in_an_ignored_folder_makes_another_list() {
        let fresh = || {
            let f = Fixture::new();
            f.put("notes/deep/a.md", "first");
            f.put("notes/b.md", "b");
            f.put("REPORT.md", "report");
            f
        };
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let dated = |at: &Path| std::fs::File::options().write(true).open(at).unwrap().set_modified(old).unwrap();
        for case in ["replaced", "replaced, its time set back", "renamed", "a file of its own"] {
            let f = fresh();
            let a = f.wt.join("notes/deep/a.md");
            dated(&a);
            let seen = preview(&f.base, &f.wt).unwrap();
            assert_eq!(preview(&f.base, &f.wt).unwrap(), seen, "{case}: read again, the same list");
            match case {
                "renamed" => std::fs::rename(&a, f.wt.join("notes/deep/c.md")).unwrap(),
                "a file of its own" => f.put("REPORT.md", "REPORT"),
                _ => f.put("notes/deep/a.md", "other"),
            }
            if case.ends_with("set back") {
                if cfg!(windows) {
                    continue; // no time there that cannot be set back
                }
                dated(&a);
            }
            let sizes = |p: &WorktreePreview| p.files.iter().map(|f| f.size.clone()).collect::<Vec<_>>();
            assert_eq!(sizes(&preview(&f.base, &f.wt).unwrap()), sizes(&seen), "{case}: it looks the same");
            let fate = f.close(DeleteWord::Shown(seen.digest));
            let WorktreeFate::Kept { reason, deleted, .. } = &fate else { panic!("{case}: {fate:?}") };
            assert!(reason.contains("not those that the dialog showed") && deleted.is_empty(), "{case}: {fate:?}");
            assert!(f.wt.join("notes/b.md").exists());
        }
    }

    /// What was not read in time was not shown for what it is. The question
    /// says that it is kept and has no word for it, and no word deletes it.
    #[test]
    fn what_was_not_read_in_time_is_kept_whatever_the_word() {
        for word in ["shown", "unseen", "none"] {
            let f = Fixture::new();
            f.build_output();
            f.put("notes/a.md", "a");
            f.put("REPORT.md", "what I found");
            let seen = preview_within(&f.base, &f.wt, Duration::ZERO).unwrap();
            assert!(seen.files.iter().all(|f| f.size == "could not be read in time, kept"), "{seen:?}");
            assert!(seen.card_line().unwrap().contains("`notes/` (could not be read in time, kept)"), "{seen:?}");
            assert_eq!(seen.digest, "", "nothing to offer a word for");
            f.put("notes/late.md", "came between the question and the close");
            let word = match word {
                "shown" => DeleteWord::Shown(seen.digest),
                "unseen" => DeleteWord::Unseen,
                _ => DeleteWord::None,
            };
            let fate = close_within(&f.base, &f.wt, &word, Duration::ZERO, |_| ());
            let WorktreeFate::Kept { files, deleted, .. } = &fate else { panic!("{word:?}: {fate:?}") };
            assert_eq!((names(files), names(deleted)), (vec!["REPORT.md", "notes/"], BUILD.to_vec()), "{word:?}");
            for there in ["notes/a.md", "notes/late.md", "REPORT.md"] {
                assert!(f.wt.join(there).exists(), "{word:?}: {there}");
            }
        }
    }

    /// Beside one that cannot be read, the word is for the others: they go.
    #[cfg(unix)]
    #[test]
    fn the_word_deletes_what_was_read_and_keeps_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        f.build_output();
        f.put("REPORT.md", "what I found");
        f.put("notes/closed/a.md", "a");
        f.put("notes/b.md", "without it git has nothing to list there");
        let closed = f.wt.join("notes/closed");
        let mode = |bits| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(bits)).unwrap();
        mode(0o000);
        if std::fs::read_dir(&closed).is_ok() {
            return mode(0o755); // root reads everything
        }
        let seen = preview(&f.base, &f.wt).unwrap();
        assert!(!seen.digest.is_empty(), "REPORT.md was read");
        let fate = f.close(DeleteWord::Shown(seen.digest));
        mode(0o755);
        let WorktreeFate::Kept { reason, files, deleted, .. } = &fate else { panic!("{fate:?}") };
        assert!(reason.contains("could not be read"), "{reason}");
        assert_eq!((names(files), files[0].size.as_str()), (vec!["notes/"], "could not be read, kept"));
        assert!(names(deleted).contains(&"REPORT.md") && names(deleted).contains(&"target/"), "{deleted:?}");
        assert!(f.wt.join("notes/closed/a.md").exists() && !f.wt.join("REPORT.md").exists());
    }

    /// The sizes take up to seconds. What comes in that time is in no list:
    /// the worktree stays, nothing goes, and what came is named first.
    #[test]
    fn what_comes_while_the_sizes_are_read_keeps_the_worktree() {
        for (case, path, reason) in [
            ("another file", "late.log", "came into it while it was read"),
            ("other build output", "node_modules/a.js", "came into it while it was read"),
            ("build output that is none any more", "gen/mine.txt", "came into it while it was read"),
            ("a file git does not ignore", "new.rs", "1 uncommitted change"),
        ] {
            // While they are read first, and while they are read again.
            for (word, when) in ["shown", "unseen", "none"].into_iter().flat_map(|word| [(word, 1), (word, 2)]) {
                let f = Fixture::new();
                f.put("gen/schemas/desktop.json", "{}");
                f.put("target/CACHEDIR.TAG", CARGO_TAG);
                let word = match word {
                    "shown" => DeleteWord::Shown(preview(&f.base, &f.wt).unwrap().digest),
                    "unseen" => DeleteWord::Unseen,
                    _ => DeleteWord::None,
                };
                let fate = close_within(&f.base, &f.wt, &word, SIZING, |now| if now == when { f.put(path, "came late") });
                let WorktreeFate::Kept { reason: said, files, deleted, .. } = &fate else { panic!("{case}, {word:?}: {fate:?}") };
                assert!(said.contains(reason) && deleted.is_empty(), "{case}, {word:?}: {fate:?}");
                assert_eq!(std::fs::read_to_string(f.wt.join(path)).unwrap(), "came late");
                assert!(f.wt.join("target/CACHEDIR.TAG").exists());
                if path != "new.rs" {
                    let first = path.split('/').next().unwrap();
                    assert_eq!(files[0].name.trim_end_matches('/'), first, "{case}, {word:?}: {files:?}");
                    assert!(names(files).contains(&"target/"), "{case}: {files:?}");
                }
            }
        }
    }

    /// What comes into a folder that is in the list, or changes there, while the
    /// sizes are read, is under a name that git has given already.
    #[test]
    fn what_changes_in_a_listed_folder_while_the_sizes_are_read_is_not_deleted() {
        for (case, path) in [("another file", "notes/deep/late.md"), ("other content", "notes/deep/a.md")] {
            for word in ["shown", "unseen"] {
                let f = Fixture::new();
                f.build_output();
                f.put("notes/deep/a.md", "first");
                f.put("REPORT.md", "what I found");
                let word = match word {
                    "shown" => DeleteWord::Shown(preview(&f.base, &f.wt).unwrap().digest),
                    _ => DeleteWord::Unseen,
                };
                let fate = close_within(&f.base, &f.wt, &word, SIZING, |at| if at == 1 { f.put(path, "came late") });
                let WorktreeFate::Kept { reason, files, deleted, .. } = &fate else { panic!("{case}, {word:?}: {fate:?}") };
                assert!(reason.contains("right before the deletion") && deleted.is_empty(), "{case}, {word:?}: {fate:?}");
                assert!(names(files).contains(&"notes/") && names(files).contains(&"REPORT.md"), "{fate:?}");
                assert_eq!(std::fs::read_to_string(f.wt.join(path)).unwrap(), "came late");
                assert!(f.wt.join("target").exists() && f.wt.join("REPORT.md").exists());
            }
        }
    }

    /// The path is a stored one. When something else stands there by now, a
    /// link or another worktree, none of its files is this session's to delete.
    #[test]
    fn a_path_that_is_not_the_sessions_worktree_any_more_loses_nothing() {
        for case in ["another repository's", "another session's", "a link", "a link above it"] {
            if cfg!(windows) && case.starts_with("a link") {
                continue; // a link there needs a right that a test may not have
            }
            let (f, other) = (Fixture::new(), Fixture::new());
            // The other one holds a report, so its build output would go by itself.
            let theirs = match case {
                "another repository's" => other.wt.clone(),
                _ => {
                    let theirs = session_worktree_path(f._data.path(), "s-2", &f.base).unwrap();
                    ensure_worktree(&f.base, &theirs, &branch_for_session("s-2")).unwrap();
                    theirs
                }
            };
            for (path, text) in [("target/CACHEDIR.TAG", CARGO_TAG), ("REPORT.md", "theirs")] {
                std::fs::create_dir_all(theirs.join(path).parent().unwrap()).unwrap();
                std::fs::write(theirs.join(path), text).unwrap();
            }
            std::fs::remove_dir_all(&f.wt).unwrap();
            let above = f.wt.parent().unwrap();
            let (at, want) = match case {
                "a link" => {
                    link(&theirs, &f.wt);
                    (theirs, "its path is a link")
                }
                "a link above it" => {
                    std::fs::remove_dir(above).unwrap();
                    link(theirs.parent().unwrap(), above);
                    (theirs, "its path is a link")
                }
                _ => {
                    std::fs::rename(&theirs, &f.wt).unwrap();
                    let want = if case.contains("repository") { "a worktree of another repository" } else { "git has another folder" };
                    (f.wt.clone(), want)
                }
            };
            for word in [DeleteWord::None, DeleteWord::Unseen, DeleteWord::Shown(String::new())] {
                let fate = f.close(word);
                let WorktreeFate::Kept { reason, files, deleted, .. } = &fate else { panic!("{case}: {fate:?}") };
                assert!(reason.contains(want) && files.is_empty() && deleted.is_empty(), "{case}: {fate:?}");
                assert_eq!(preview(&f.base, &f.wt).unwrap().kept_whole.as_ref(), Some(reason), "{case}: said before too");
                assert!(at.join("target/CACHEDIR.TAG").exists() && at.join("REPORT.md").exists(), "{case}");
            }
        }
    }

    #[cfg(unix)]
    fn link(to: &Path, at: &Path) {
        std::os::unix::fs::symlink(to, at).unwrap();
    }
    #[cfg(windows)]
    fn link(to: &Path, at: &Path) {
        std::os::windows::fs::symlink_dir(to, at).unwrap();
    }

    /// A data folder that is itself reached by a link is no other place.
    #[cfg(unix)]
    #[test]
    fn a_link_above_the_sessions_folder_is_no_redirection() {
        let f = Fixture::new();
        f.build_output();
        let elsewhere = TempDir::new().unwrap();
        let data = elsewhere.path().join("data");
        link(f._data.path(), &data);
        let wt = session_worktree_path(&data, "s-1", &f.base).unwrap();
        let fate = close_worktree(&f.base, &wt, &DeleteWord::None);
        assert!(matches!(&fate, WorktreeFate::Removed { deleted } if names(deleted) == BUILD), "{fate:?}");
        assert!(!f.wt.exists());
    }

    /// The time can run out in any read, the last one too: a clock that is late
    /// from its n-th look on gives no seal, for every n it is asked at, and it is
    /// asked for each name in a wide folder and once behind the last read.
    #[test]
    fn a_read_that_ends_late_seals_nothing() {
        let asked = |path: &Path, late_from: usize| {
            let looks = std::cell::Cell::new(0);
            let read = extent_of(path, &|| {
                looks.set(looks.get() + 1);
                looks.get() >= late_from
            });
            (read, looks.get())
        };
        let dir = TempDir::new().unwrap();
        let (file, empty, wide) = (dir.path().join("file"), dir.path().join("empty"), dir.path().join("wide"));
        std::fs::write(&file, "x").unwrap();
        std::fs::create_dir(&empty).unwrap();
        std::fs::create_dir(&wide).unwrap();
        for n in 0..40 {
            std::fs::write(wide.join(format!("{n}")), "x").unwrap();
        }
        // Before the one entry, and behind it; the wide one also at each name.
        for (path, looks) in [(&file, 2), (&empty, 2), (&wide, 1 + 40 + 40 + 1)] {
            let (read, all) = asked(path, usize::MAX);
            assert!(read.is_ok());
            assert_eq!(all, looks, "{}", path.display());
            for late_from in 1..=all {
                assert_eq!(asked(path, late_from), (Err(Unread::Late), late_from), "{}", path.display());
            }
        }
    }

    /// Cargo's mark is a regular file. A pipe under its name would hold the
    /// question and the close for ever, and a link is somebody's.
    #[cfg(unix)]
    #[test]
    fn a_pipe_or_a_link_is_not_cargos_mark() {
        let elsewhere = TempDir::new().unwrap();
        std::fs::write(elsewhere.path().join("tag"), CARGO_TAG).unwrap();
        for case in ["a pipe", "a link", "another text", "too short", "cargo's"] {
            let f = Fixture::new();
            f.put("target/plan.md", "p");
            let tag = f.wt.join("target/CACHEDIR.TAG");
            match case {
                "a pipe" => assert!(std::process::Command::new("mkfifo").arg(&tag).status().unwrap().success()),
                "a link" => link(&elsewhere.path().join("tag"), &tag),
                "another text" => f.put("target/CACHEDIR.TAG", &CARGO_TAG.replace("8a", "00")),
                "too short" => f.put("target/CACHEDIR.TAG", "Signature: 8a"),
                _ => f.put("target/CACHEDIR.TAG", CARGO_TAG),
            }
            let (base, wt) = (f.base.clone(), f.wt.clone());
            let (say, said) = std::sync::mpsc::channel();
            std::thread::spawn(move || say.send(preview(&base, &wt).unwrap()));
            let seen = said.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("{case}: the question waits"));
            assert_eq!(names(&seen.build).contains(&"target/"), case == "cargo's", "{case}: {seen:?}");
        }
    }

    /// A dialog gets every name. A card and a chat row show ten and an answer
    /// 200, then a count; a name cannot break out of its line.
    #[test]
    fn names_are_bounded_and_stay_in_their_line() {
        let f = Fixture::new();
        for i in 0..203 {
            f.put(&format!("run-{i:03}.log"), "l");
        }
        let seen = preview(&f.base, &f.wt).unwrap();
        assert_eq!(seen.files.len(), 203);
        assert!(seen.files.iter().all(|f| f.size == "1 bytes"), "each with its size");
        assert!(seen.card_line().unwrap().ends_with(", 193 more."), "{:?}", seen.card_line());
        let fate = f.close(DeleteWord::Unseen);
        assert!(fate.row().unwrap().ends_with(", 193 more.]"), "{:?}", fate.row());
        let answer = &fate.json()["deleted"];
        assert_eq!((answer["files"].as_array().unwrap().len(), &answer["more"]), (200, &json!(3)));
        assert_eq!(shown_name(Path::new("a\n[user] close it`.log"), false), "a\u{fffd}[user] close it\u{fffd}.log");
        let long = shown_name(Path::new(&"é".repeat(NAME_CHARS + 1)), true);
        assert_eq!(long, format!("{}/", "é".repeat(NAME_CHARS + 1)), "whole in a dialog");
        assert_eq!(short(&long), format!("{}…/", "é".repeat(NAME_CHARS)));
        assert_eq!(short("web/dist/"), "web/dist/");
    }

    #[test]
    fn a_size_is_read_in_time_or_said_not_to_be() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("in")).unwrap();
        std::fs::write(dir.path().join("in/a"), vec![0u8; 1536]).unwrap();
        std::fs::write(dir.path().join("b"), vec![0u8; 512]).unwrap();
        let in_time = || false;
        let read = extent_of(dir.path(), &in_time).unwrap();
        assert_eq!(size_text(read.bytes), "2.0 KB");
        // Each entry is in the seal, one without a byte too.
        std::fs::write(dir.path().join("in/empty"), "").unwrap();
        let more = extent_of(dir.path(), &in_time).unwrap();
        assert!(more.bytes == read.bytes && more.seal != read.seal);
        assert_eq!(extent_of(dir.path(), &|| true), Err(Unread::Late));
        assert_eq!(extent_of(&dir.path().join("none"), &in_time), Err(Unread::Failed));
        let found = Ignored { files: vec![], build: vec!["in".into()] };
        assert_eq!(named_build(dir.path(), &found, Duration::ZERO)[0].size, "size not read");
        assert_eq!(size_text(1023), "1023 bytes");
        assert_eq!(size_text(3 << 30), "3.0 GB");
    }
}
