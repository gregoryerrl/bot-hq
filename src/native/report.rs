//! A task's report: read for a classic session's controller (the task
//! tools' `task_report`), and kept with its run.
//!
//! A task that gathers information is briefed to write what it found to
//! `REPORT.md` in the root of its worktree, and not to commit it. This is
//! the one way that file is read: for one run, from that run's own worktree.
//!
//! **Which file.** `<the project's checkout>/.claude/worktrees/<the run's
//! name>/REPORT.md`, and no other: the name is fixed, and the worktree is
//! the one bot-hq wrote down as the run's own (`runs.own_worktree`, see
//! `runner::own_worktree_seen`). A run that has none on record has no
//! report here, whatever its session wrote elsewhere.
//!
//! A Codex worker's run (`runs.runtime` `codex`) has a worktree bot-hq made
//! itself, `<native>/worktrees/<project>/<the run's name>`
//! ([`crate::native::checkout::run_worktree_under`]): its report is
//! `REPORT.md` in the root of that one, the worktree on record for it
//! (`runs.worktree_path`) has to be that same path, and the walk starts at
//! `<native>/worktrees`, through the project's folder and the run's, with no
//! link followed. Everything below holds for it as for any run.
//!
//! **What is on record is not trusted to say where to read.** The path is
//! built anew from the project's checkout and the run's name; what is on
//! record has to be that same path, and the checkout has to be a folder of
//! bot-hq's own checkouts folder. Then the file is reached by walking down
//! from that folder, one part at a time, through handles that follow no
//! link ([`crate::native::library::pinned_look`]): a link at the project's folder, at
//! `.claude`, at `worktrees`, at the run's folder or at the file itself
//! refuses the read. A worktree is a session's to write in, so everything in
//! it is a session's doing, the report's place included.
//!
//! **One reading is one text.** The whole file is taken at once, at most
//! [`MOST_BYTES`], decoded, and made safe whole: everything of a recognised
//! credential's shape is taken out before anything is cut into pages. Its
//! [`Text::revision`] names that made-safe text, so that pages asked for one
//! after the other can be told to be of one text.
//!
//! **A copy is kept with the run.** A worktree goes when its session is
//! removed, and the report in it was never committed. So bot-hq keeps the
//! made-safe text of a run's report in its own folder, in
//! `<native>/runs/<run>/report-kept.json` ([`Store`]): at a turn's end of
//! the run, when its task is marked done or dropped, before its session is
//! removed, and once after the app has come up. A copy is the text of one
//! reading, with its revision and the time of that reading, written whole
//! beside the copy before it and then moved into its place. It is taken from
//! the place the run's worktree has, on record or not: a removal takes that
//! folder away whatever is on record. What is not read as a report (too
//! large, no text, a link in the way) is not kept, and leaves a copy from
//! before as it is. A look that failed, or a copy that could not be
//! written, is said as that ([`Keep::Failed`]) and never as "there is no
//! report": a removal waits for it.
//!
//! **What is shown.** The worktree's file while anything is at its place;
//! the kept copy once the worktree, or the file in it, is gone or cannot be
//! named ([`Store::read`]). [`Text::source`] says which, and a copy says
//! when it was read. A copy is read as carefully as a report is: no link is
//! followed on the way to it, it has to be the text its own revision names,
//! and it is made safe again before it is shown.
//!
//! **No path is in what this says.** The words of a case name what kind of
//! thing was in the way, never where on this machine it is: they are shown
//! to an agent.
//!
//! Whether the task may be shown to an agent at all is not asked here: it is
//! asked by whoever calls, before this is read.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use sha2::Digest;

#[cfg(unix)]
use crate::native::library::{pinned_look, Pinned};
#[cfg(unix)]
use crate::native::runner::own_worktree;

/// The one name a report has, in the root of its run's worktree.
pub const FILE: &str = "REPORT.md";

/// The most bytes a report may have to be read: a larger one is not read in
/// part.
pub const MOST_BYTES: usize = 256 * 1024;

/// The name of the copy bot-hq keeps of a run's report, in the run's folder
/// under `<native>/runs`.
pub const KEPT_FILE: &str = "report-kept.json";

/// The most bytes a kept copy can have: its text with every byte written the
/// longest way JSON has, and the rest of the copy.
#[cfg(unix)]
const MOST_KEPT_BYTES: usize = MOST_BYTES * 6 + 4096;

/// What is on record of the run whose report is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Of {
    /// The project's native checkout (`projects_native.checkout_path`).
    pub checkout: PathBuf,
    /// The run's name (`runs.name_tag`): its worktree's name too.
    pub name: String,
    /// The run's own worktree, when the list has shown its session there
    /// (`runs.own_worktree`); for a Codex run, the worktree bot-hq made for
    /// it (`runs.worktree_path`).
    pub own_worktree: Option<String>,
    /// For a Codex worker's run, its project: its worktree is bot-hq's own,
    /// under `<native>/worktrees`, and `checkout` is not where it is.
    pub codex: Option<String>,
}

/// Where a report's text was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The file in the run's own worktree, as it is now.
    Worktree,
    /// The copy bot-hq keeps with the run: the worktree's text as bot-hq
    /// read it at `at`.
    Kept { at: String },
}

impl Source {
    /// The word for it, as the task tools answer it.
    pub fn word(&self) -> &'static str {
        match self {
            Source::Worktree => "worktree",
            Source::Kept { .. } => "kept",
        }
    }

    /// When a kept copy was read from the worktree; `None` for the
    /// worktree's own file.
    pub fn kept_at(&self) -> Option<&str> {
        match self {
            Source::Worktree => None,
            Source::Kept { at } => Some(at),
        }
    }
}

/// A report as it was read: its text made safe, and what names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// The whole text, with everything of a credential's shape taken out.
    pub text: String,
    /// How many bytes the file has (for a kept copy: had, when it was read).
    pub bytes: u64,
    /// Whether something was taken out.
    pub altered: bool,
    /// The first sixteen hex digits of the SHA-256 of `text`: two readings
    /// with one revision showed one text.
    pub revision: String,
    /// Where this text was read.
    pub source: Source,
}

impl Text {
    /// How many lines the text has, as a reader counts them.
    pub fn lines(&self) -> usize {
        self.text.split_inclusive('\n').count()
    }
}

/// What a reading of a run's report came to. Each case is told apart, so
/// that "there is none" is never said for "it could not be read".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// There is no place to read one from: the words say why.
    Unavailable(String),
    /// The run's worktree, or the file in it, is not there.
    Missing,
    /// Something is there that is not read: a link on the way or at the
    /// file, a folder, anything that is no regular file. The words say what.
    NotAFile(String),
    /// A file of more than [`MOST_BYTES`]: its size.
    Oversized(u64),
    /// It is there and could not be read as text: the words say why.
    Unreadable(String),
    Read(Text),
}

impl Report {
    /// The word for the case, as the task tools answer it.
    pub fn state(&self) -> &'static str {
        match self {
            Report::Unavailable(_) => "unavailable",
            Report::Missing => "missing",
            Report::NotAFile(_) => "not_a_file",
            Report::Oversized(_) => "oversized",
            Report::Unreadable(_) => "unreadable",
            Report::Read(_) => "read",
        }
    }

    /// Why no text was read, in words for whoever asked; `None` for a report
    /// that was read. The words for a report that is not there are those of
    /// a reading through the [`Store`]: that one has looked for a copy too.
    pub fn why(&self) -> Option<String> {
        Some(match self {
            Report::Read(_) => return None,
            Report::Unavailable(why) | Report::NotAFile(why) | Report::Unreadable(why) => why.clone(),
            Report::Missing => format!("there is no {FILE} in the root of this run's worktree, or the worktree is gone, and bot-hq holds no copy of one"),
            Report::Oversized(_) => format!("the report is larger than is read ({MOST_BYTES} bytes at most), and is not read in part"),
        })
    }
}

/// The revision of a made-safe text.
#[cfg(unix)]
fn revision_of(text: &str) -> String {
    let digest = sha2::Sha256::digest(text.as_bytes());
    digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// What a look at the place of a run's report found. A look that failed is
/// kept apart from everything that says what is there: whoever decides what
/// to do about a report (show it, keep it, let its worktree go) has to know
/// which of the two it was told.
#[cfg(unix)]
enum Found {
    /// There is no place bot-hq can look at: the words say why.
    NoPlace(String),
    /// Nothing is there: the run's worktree, or the file in it.
    Missing,
    /// Something is there, and it is not read as a report: no regular file,
    /// a link in the way, a file over the limit, or no text. The case says
    /// which. As long as it stands as it is, no look will find a report.
    NotOne(Report),
    /// The look itself failed: the system refused it, or it could not be
    /// made. What is there is not known. The words say why.
    Failed(String),
    Text(Text),
}

/// Whether the system's refusal to open says what is there (a link where
/// none is followed, or a part of the way that is no folder), and not that
/// the look failed. These are its words for exactly that, on the systems
/// this is built for.
#[cfg(unix)]
fn says_what_is_there(refused: &std::io::Error) -> bool {
    refused.raw_os_error().is_some_and(|code| code == libc::ELOOP || code == libc::ENOTDIR || code == libc::EMLINK)
}

/// Look at the place the worktree of the run named `name` has under
/// `checkout`, whatever is on record of the run: `REPORT.md` in its root,
/// reached through handles that follow no link.
#[cfg(unix)]
fn look(checkouts: &Path, checkout: &Path, name: &str) -> Found {
    // The project's folder, as a name directly under bot-hq's own checkouts folder.
    let project = match checkout.strip_prefix(checkouts).ok().map(|rest| rest.components().collect::<Vec<_>>()) {
        Some(parts) if parts.len() == 1 && matches!(parts[0], std::path::Component::Normal(_)) => PathBuf::from(parts[0].as_os_str()),
        _ => return Found::NoPlace("the project's checkout is not a folder of bot-hq's own checkouts folder".into()),
    };
    let path = project.join(".claude").join("worktrees").join(name).join(FILE);
    let Some(path) = path.to_str() else {
        return Found::NoPlace("the path of this run's report is not text".into());
    };
    look_under(checkouts, path)
}

/// Look at the place of the report of the Codex run named `name` of
/// `project`: `REPORT.md` in the root of the worktree bot-hq made for it,
/// `<worktrees>/<project>/<name>`, reached from `worktrees` through handles
/// that follow no link.
#[cfg(unix)]
fn look_codex(worktrees: &Path, project: &str, name: &str) -> Found {
    if !crate::native::checkout::plain_name(project) || !crate::native::checkout::plain_name(name) {
        return Found::NoPlace("the run's project or name cannot be a folder of bot-hq's own worktrees".into());
    }
    look_under(worktrees, &format!("{project}/{name}/{FILE}"))
}

/// The pinned look at `path` under `base`, made into what it found.
#[cfg(unix)]
fn look_under(base: &Path, path: &str) -> Found {
    let bytes = match pinned_look(base, path, MOST_BYTES) {
        Ok(Pinned::Whole(bytes)) => bytes,
        Ok(Pinned::Missing) => return Found::Missing,
        Ok(Pinned::NotRegular) => return Found::NotOne(Report::NotAFile("what is at the report's place is no regular file".into())),
        Ok(Pinned::Over(size)) => return Found::NotOne(Report::Oversized(size)),
        Ok(Pinned::NotOpened(refused)) if says_what_is_there(&refused) => {
            return Found::NotOne(Report::NotAFile(format!("a link stands on the way to the report or in its place, or a part of the way is no folder ({refused})")))
        }
        Ok(Pinned::NotOpened(refused)) if refused.kind() == std::io::ErrorKind::PermissionDenied => return Found::Failed(format!("the system refuses the read: {refused}")),
        Ok(Pinned::NotOpened(refused)) => return Found::Failed(format!("the report could not be opened: {refused}")),
        Err(failed) => {
            // Its words name a folder on this machine: they are for the log, and not for an agent.
            tracing::warn!(target: "native", error = %format!("{failed:#}"), "a run's report could not be looked at");
            return Found::Failed("bot-hq could not look at the report: its log says why".into());
        }
    };
    let size = bytes.len() as u64;
    let Ok(raw) = String::from_utf8(bytes) else {
        return Found::NotOne(Report::Unreadable("it is not UTF-8 text".into()));
    };
    // The whole text is made safe here, before anybody cuts it.
    let text = crate::meeting::external::clip_chars(&raw, usize::MAX);
    let altered = text != raw;
    let revision = revision_of(&text);
    Found::Text(Text { text, bytes: size, altered, revision, source: Source::Worktree })
}

/// Read the report of the run `of`, under `checkouts`, bot-hq's own folder
/// of native checkouts. It reads the disk: not to be called on a thread that
/// must not wait.
#[cfg(unix)]
pub fn read(checkouts: &Path, of: &Of) -> Report {
    let Some(recorded) = of.own_worktree.as_deref() else {
        return Report::Unavailable("this run has no worktree of its own on record: its session was not seen in one that bot-hq had made for it".into());
    };
    let own = own_worktree(&of.checkout, &of.name);
    if Path::new(recorded) != own {
        return Report::Unavailable("the worktree on record for this run is not where this run's worktree would be".into());
    }
    found_as_report(look(checkouts, &of.checkout, &of.name))
}

/// Read the report of the Codex run `of` (its `codex` is its project),
/// under `worktrees`, bot-hq's own folder of the worktrees it makes. It
/// reads the disk.
#[cfg(unix)]
pub fn read_codex(worktrees: &Path, of: &Of) -> Report {
    let Some(project) = of.codex.as_deref() else {
        return Report::Unavailable("this run is not a Codex worker's".into());
    };
    let Some(recorded) = of.own_worktree.as_deref() else {
        return Report::Unavailable("this run has no worktree on record, or what is at its place is not proven its worktree".into());
    };
    let plain = crate::native::checkout::plain_name(project) && crate::native::checkout::plain_name(&of.name);
    if !plain || Path::new(recorded) != worktrees.join(project).join(&of.name) {
        return Report::Unavailable("the worktree on record for this run is not where this run's worktree would be".into());
    }
    found_as_report(look_codex(worktrees, project, &of.name))
}

#[cfg(unix)]
fn found_as_report(found: Found) -> Report {
    match found {
        Found::NoPlace(why) => Report::Unavailable(why),
        Found::Missing => Report::Missing,
        Found::NotOne(report) => report,
        Found::Failed(why) => Report::Unreadable(why),
        Found::Text(text) => Report::Read(text),
    }
}

/// The pinned read needs Unix: elsewhere there is no report to be had here.
#[cfg(not(unix))]
pub fn read(_: &Path, _: &Of) -> Report {
    Report::Unavailable("a run's report is read only where bot-hq can pin its reads (Unix)".into())
}

#[cfg(not(unix))]
pub fn read_codex(_: &Path, _: &Of) -> Report {
    Report::Unavailable("a run's report is read only where bot-hq can pin its reads (Unix)".into())
}

/// What keeping a run's report came to ([`Store::keep`]). Each case is told
/// apart, because the next thing may be the worktree's removal: "there is no
/// report" is said only when the look found nothing at its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keep {
    /// The report was read, and its made-safe text is the run's kept copy
    /// now: the text, as [`Store::read`] gives it from the copy.
    Kept(Text),
    /// Nothing is at the report's place: the run's worktree, or the file in
    /// it, is not there. Nothing was written; a copy kept before stays.
    NoReport,
    /// Something is at the report's place that is not read as a report (the
    /// case says what: too large, no text, a link, no regular file).
    /// Nothing was written; a copy kept before stays as it was.
    NotRead(Report),
    /// The look at the report's place failed, or the copy could not be
    /// written: the words say which and why. Whether a report stands there
    /// that bot-hq holds no copy of is not known.
    Failed(String),
}

/// The copies bot-hq keeps of runs' reports, and the one way a report is
/// read to be shown: see the module's words.
#[derive(Debug)]
pub struct Store {
    /// bot-hq's own folder of native checkouts.
    checkouts: PathBuf,
    /// bot-hq's own folder of the worktrees it makes (a Codex worker's).
    worktrees: PathBuf,
    /// `<native>/runs`: a run's copy is `<run>/report-kept.json` under it.
    runs: PathBuf,
    /// One keep at a time, its look and its write together: a keep that
    /// began earlier cannot write an older reading over the copy a later
    /// keep took (a turn-end keep of the watcher that was on its way while
    /// a removal kept the report as the last thing before the worktree
    /// went would otherwise stand as the copy, with the newer time). Keeps
    /// of different runs wait for each other too: each is one file read and
    /// one file write.
    #[cfg_attr(not(unix), allow(dead_code))]
    keeping: std::sync::Mutex<()>,
    /// Called once by the next keep, between its look and its write, when set.
    #[cfg(test)]
    between: Between,
}

/// A test's step between a keep's look and its write.
#[cfg(test)]
#[derive(Default)]
struct Between(std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>);

#[cfg(test)]
impl std::fmt::Debug for Between {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.lock().unwrap().is_some() { "Between(set)" } else { "Between(none)" })
    }
}

/// What there is of a run's kept copy.
#[cfg(unix)]
enum Copied {
    None,
    Is(Text),
    /// Something is at the copy's place that is not a copy bot-hq wrote, as
    /// far as it can tell: the words say what.
    Bad(String),
}

impl Store {
    pub fn new(checkouts: PathBuf, worktrees: PathBuf, runs: PathBuf) -> Self {
        Self {
            checkouts,
            worktrees,
            runs,
            keeping: std::sync::Mutex::new(()),
            #[cfg(test)]
            between: Between::default(),
        }
    }

    /// Have the next keep call `between` after its look and before its write.
    #[cfg(test)]
    pub fn between_look_and_write(&self, between: Box<dyn FnOnce() + Send>) {
        *self.between.0.lock().unwrap() = Some(between);
    }

    /// Keep the report of `run`, whose session was named `name` and started
    /// from `checkout`, as it is in that run's worktree right now. It reads
    /// and writes the disk: not to be called on a thread that must not wait.
    /// The look and the write are one step: no other keep comes between them.
    #[cfg(unix)]
    pub fn keep(&self, run: i64, checkout: &Path, name: &str) -> Keep {
        let _one = self.keeping.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.keep_found(run, look(&self.checkouts, checkout, name))
    }

    /// Keep the report of the Codex run `run`, named `name`, of `project`,
    /// as it is in the worktree bot-hq made for it right now: as
    /// [`Self::keep`] does.
    #[cfg(unix)]
    pub fn keep_codex(&self, run: i64, project: &str, name: &str) -> Keep {
        let _one = self.keeping.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.keep_found(run, look_codex(&self.worktrees, project, name))
    }

    /// What a keep's look found, kept. Called under [`Self::keeping`] only.
    #[cfg(unix)]
    fn keep_found(&self, run: i64, found: Found) -> Keep {
        let text = match found {
            Found::Text(text) => text,
            Found::Missing => return Keep::NoReport,
            Found::NotOne(report) => return Keep::NotRead(report),
            Found::NoPlace(why) => return Keep::Failed(format!("there is no place bot-hq can look at for this run's report ({why})")),
            Found::Failed(why) => return Keep::Failed(why),
        };
        // The step is taken out first, so that no lock of the test's own is held while it runs.
        #[cfg(test)]
        let between = self.between.0.lock().unwrap().take();
        #[cfg(test)]
        if let Some(between) = between {
            between();
        }
        match self.write(run, &text) {
            Ok(at) => Keep::Kept(Text { source: Source::Kept { at }, ..text }),
            Err(failed) => {
                // Its words name a folder on this machine: they are for the log, and not for an agent.
                tracing::warn!(target: "native", run, error = %format!("{failed:#}"), "the copy of a run's report could not be written");
                Keep::Failed(format!("the copy could not be written into bot-hq's own folder ({})", failed.root_cause()))
            }
        }
    }

    /// Write the copy of `run`: whole, for the user alone, beside the copy
    /// before it, and then moved into that one's place, so that whoever
    /// reads finds the old copy or the new one, never a part. Returns the
    /// time the copy carries. Called under [`Self::keeping`] only.
    #[cfg(unix)]
    fn write(&self, run: i64, text: &Text) -> anyhow::Result<String> {
        use anyhow::Context;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let at = crate::native::db::now();
        let copy = Kept { kept_at: at.clone(), bytes: text.bytes, altered: text.altered, revision: text.revision.clone(), text: text.text.clone() };
        let body = serde_json::to_vec(&copy).context("writing the copy as JSON")?;
        let dir = self.runs.join(run.to_string());
        crate::native::db::private_dir(&dir)?;
        let (file, beside) = (dir.join(KEPT_FILE), dir.join(format!("{KEPT_FILE}.writing-{}", std::process::id())));
        // A new file of this process's own: whatever stands at that name is taken away first, and a link put there in between is not written through.
        let _ = std::fs::remove_file(&beside);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&beside)
            .and_then(|mut out| out.write_all(&body).and_then(|_| out.sync_all()))
            .and_then(|_| std::fs::rename(&beside, &file));
        if written.is_err() {
            let _ = std::fs::remove_file(&beside);
        }
        written.with_context(|| format!("writing {}", file.display()))?;
        Ok(at)
    }

    /// The kept copy of `run`, as far as it is one: reached with no link
    /// followed, the text its own revision names, kept at a time that is a
    /// time. Its text is made safe again: what is known as a credential's
    /// shape may be more than when it was written.
    #[cfg(unix)]
    fn kept(&self, run: i64) -> Copied {
        const NOT_ONE: &str = "the copy bot-hq kept of this run's report is not as bot-hq wrote it";
        let found = match pinned_look(&self.runs, &format!("{run}/{KEPT_FILE}"), MOST_KEPT_BYTES) {
            Ok(Pinned::Missing) => return Copied::None,
            Ok(Pinned::Whole(bytes)) => bytes,
            Ok(Pinned::NotRegular) => return Copied::Bad(format!("{NOT_ONE}: what is at its place is no regular file")),
            Ok(Pinned::Over(_)) => return Copied::Bad(format!("{NOT_ONE}: it is larger than a copy can be")),
            Ok(Pinned::NotOpened(refused)) => return Copied::Bad(format!("the copy bot-hq kept of this run's report could not be opened ({refused})")),
            Err(failed) => {
                tracing::warn!(target: "native", run, error = %format!("{failed:#}"), "the kept copy of a run's report could not be looked at");
                return Copied::Bad("the copy bot-hq kept of this run's report could not be looked at: bot-hq's log says why".into());
            }
        };
        let Ok(copy) = serde_json::from_slice::<Kept>(&found) else {
            return Copied::Bad(format!("{NOT_ONE}: it does not read as a copy"));
        };
        if revision_of(&copy.text) != copy.revision {
            return Copied::Bad(format!("{NOT_ONE}: its text is not the text its revision names"));
        }
        // Shown to an agent: only a time is passed on as one.
        if chrono::DateTime::parse_from_rfc3339(&copy.kept_at).is_err() {
            return Copied::Bad(format!("{NOT_ONE}: the time it carries is no time"));
        }
        let text = crate::meeting::external::clip_chars(&copy.text, usize::MAX);
        let altered = copy.altered || text != copy.text;
        let revision = if text == copy.text { copy.revision } else { revision_of(&text) };
        Copied::Is(Text { text, bytes: copy.bytes, altered, revision, source: Source::Kept { at: copy.kept_at } })
    }

    /// The pinned read needs Unix: elsewhere no report is read, and none is
    /// kept. Said as something that is not read, so that nothing waits for it.
    #[cfg(not(unix))]
    pub fn keep(&self, _: i64, _: &Path, _: &str) -> Keep {
        Keep::NotRead(Report::Unavailable("a run's report is read only where bot-hq can pin its reads (Unix)".into()))
    }

    #[cfg(not(unix))]
    pub fn keep_codex(&self, _: i64, _: &str, _: &str) -> Keep {
        let _ = &self.worktrees;
        Keep::NotRead(Report::Unavailable("a run's report is read only where bot-hq can pin its reads (Unix)".into()))
    }

    /// The copy kept of `run`'s report, and nothing of any worktree: for a
    /// run whose worktree's place was found empty ([`Report::Missing`]
    /// when no copy was kept). It reads the disk.
    pub fn read_kept(&self, run: i64) -> Report {
        #[cfg(unix)]
        return match self.kept(run) {
            Copied::None => Report::Missing,
            Copied::Is(text) => Report::Read(text),
            Copied::Bad(why) => Report::Unreadable(why),
        };
        #[cfg(not(unix))]
        {
            let _ = run;
            Report::Missing
        }
    }

    /// The report of `run` as it is shown: the file in the run's own
    /// worktree while anything is at its place, and the kept copy when the
    /// worktree or the file in it is gone, or the worktree cannot be named
    /// (`of` is `None` for a run whose project has no checkout on record).
    /// It reads the disk.
    pub fn read(&self, run: i64, of: Option<&Of>) -> Report {
        let worktree = match of {
            Some(of) if of.codex.is_some() => read_codex(&self.worktrees, of),
            Some(of) => read(&self.checkouts, of),
            None => Report::Unavailable("the task's project has no native checkout on record".into()),
        };
        if !matches!(worktree, Report::Missing | Report::Unavailable(_)) {
            return worktree;
        }
        #[cfg(unix)]
        match self.kept(run) {
            Copied::None => worktree,
            Copied::Is(text) => Report::Read(text),
            Copied::Bad(why) => Report::Unreadable(why),
        }
        #[cfg(not(unix))]
        {
            let _ = (run, &self.runs);
            worktree
        }
    }
}

/// A kept copy as it is in its file.
#[cfg(unix)]
#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    /// When the text was read from the worktree, as the area's database
    /// writes a time.
    kept_at: String,
    /// How many bytes the worktree's file had.
    bytes: u64,
    /// Whether something was taken out of the text.
    altered: bool,
    /// The revision of `text`.
    revision: String,
    /// The made-safe text.
    text: String,
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    const NAME: &str = "bhq-pilot-t1-r1-a1b2";

    /// bot-hq's checkouts folder with the project `pilot` in it, and the
    /// worktree of one run; what is on record of that run.
    struct World {
        dir: tempfile::TempDir,
    }

    impl World {
        fn new() -> Self {
            let w = Self { dir: tempfile::tempdir().unwrap() };
            fs::create_dir_all(w.worktree()).unwrap();
            w
        }

        fn checkouts(&self) -> PathBuf {
            self.dir.path().join("native").join("checkouts")
        }

        fn checkout(&self) -> PathBuf {
            self.checkouts().join("pilot")
        }

        fn worktree(&self) -> PathBuf {
            own_worktree(&self.checkout(), NAME)
        }

        fn of(&self) -> Of {
            Of { checkout: self.checkout(), name: NAME.into(), own_worktree: Some(self.worktree().display().to_string()), codex: None }
        }

        fn write(&self, text: impl AsRef<[u8]>) {
            fs::write(self.worktree().join(FILE), text).unwrap();
        }

        fn read(&self) -> Report {
            read(&self.checkouts(), &self.of())
        }

        fn runs(&self) -> PathBuf {
            self.dir.path().join("native").join("runs")
        }

        fn store(&self) -> Store {
            Store::new(self.checkouts(), self.dir.path().join("native").join("worktrees"), self.runs())
        }

        /// Where the copy of the run [`RUN`] is kept.
        fn copy(&self) -> PathBuf {
            self.runs().join(RUN.to_string()).join(KEPT_FILE)
        }

        fn keep(&self) -> Keep {
            self.store().keep(RUN, &self.checkout(), NAME)
        }

        /// The report as it is shown for the run [`RUN`].
        fn shown(&self) -> Report {
            self.store().read(RUN, Some(&self.of()))
        }

        /// What is in the run's folder of bot-hq's own.
        fn beside_the_copy(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.copy().parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    /// The run whose report the world's store keeps.
    const RUN: i64 = 7;

    fn kept(keep: Keep) -> Text {
        match keep {
            Keep::Kept(text) => text,
            other => panic!("the report was not kept: {other:?}"),
        }
    }

    /// A Codex worker's run: its report is read from the worktree bot-hq
    /// made for it, under `<native>/worktrees`, only when the worktree on
    /// record is that one, with no link followed on the way; it is kept, and
    /// the copy is read once the worktree is gone.
    #[test]
    fn a_codex_runs_report_is_read_from_its_own_worktree_and_kept() {
        let w = World::new();
        let worktrees = w.dir.path().join("native").join("worktrees");
        let made = worktrees.join("pilot").join(NAME);
        fs::create_dir_all(&made).unwrap();
        fs::write(made.join(FILE), "found\n").unwrap();
        let of = Of { checkout: PathBuf::new(), name: NAME.into(), own_worktree: Some(made.display().to_string()), codex: Some("pilot".into()) };
        let read_now = text_of(read_codex(&worktrees, &of));
        assert_eq!((read_now.text.as_str(), read_now.source.word()), ("found\n", "worktree"));
        let store = w.store();
        assert_eq!(text_of(store.read(5, Some(&of))).text, "found\n");
        // Another place on record, or a name that is not one folder: nothing is read.
        for wrong in [Of { own_worktree: Some(w.worktree().display().to_string()), ..of.clone() }, Of { codex: Some("../pilot".into()), ..of.clone() }, Of { own_worktree: None, ..of.clone() }] {
            assert!(matches!(read_codex(&worktrees, &wrong), Report::Unavailable(_)), "{wrong:?}");
        }
        // A link in the way is not followed.
        let elsewhere = w.dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join(FILE), "not this\n").unwrap();
        fs::rename(&made, w.dir.path().join("moved")).unwrap();
        symlink(&elsewhere, &made).unwrap();
        assert!(matches!(read_codex(&worktrees, &of), Report::NotAFile(_)));
        fs::remove_file(&made).unwrap();
        fs::rename(w.dir.path().join("moved"), &made).unwrap();
        // Kept, then read from the copy once the worktree is gone.
        assert!(matches!(store.keep_codex(5, "pilot", NAME), Keep::Kept(_)));
        fs::remove_dir_all(&made).unwrap();
        let kept = text_of(store.read(5, Some(&of)));
        assert_eq!((kept.text.as_str(), kept.source.word()), ("found\n", "kept"));
        assert_eq!(store.keep_codex(5, "pilot", NAME), Keep::NoReport);
    }

    fn text_of(report: Report) -> Text {
        match report {
            Report::Read(text) => text,
            other => panic!("the report was not read: {other:?}"),
        }
    }

    /// A token as the scanner knows one, put together here so that this file
    /// holds none.
    fn token() -> String {
        format!("ghp_{}", "A1b2C3d4E5".repeat(4).chars().take(36).collect::<String>())
    }

    /// The report is the one file of that name in the root of the run's own
    /// worktree: its whole text, its size, and a revision that names the
    /// text.
    #[test]
    fn a_report_is_read_whole_from_the_root_of_the_runs_own_worktree() {
        let w = World::new();
        assert_eq!(w.read(), Report::Missing, "nothing was written yet");
        w.write("# Findings\n\nOne.\nTwo.\n");
        let text = text_of(w.read());
        assert_eq!((text.text.as_str(), text.bytes, text.lines(), text.altered), ("# Findings\n\nOne.\nTwo.\n", 22, 4, false));
        assert!(text.revision.len() == 16 && text.revision.bytes().all(|b| b.is_ascii_hexdigit()), "{}", text.revision);
        // The same text reads as the same revision; another text as another.
        assert_eq!(text_of(w.read()).revision, text.revision);
        w.write("# Findings\n\nOne.\nTwo.\nThree.\n");
        assert_ne!(text_of(w.read()).revision, text.revision);
        // A file of another name, or one below the root, is no report.
        let w = World::new();
        fs::write(w.worktree().join("report.txt"), "x").unwrap();
        fs::create_dir_all(w.worktree().join("docs")).unwrap();
        fs::write(w.worktree().join("docs").join(FILE), "x").unwrap();
        assert_eq!(w.read(), Report::Missing);
        // And a worktree that is gone has none.
        fs::remove_dir_all(w.worktree()).unwrap();
        assert_eq!(w.read(), Report::Missing);
    }

    /// There is no place to read from when the run has no worktree of its
    /// own on record, when what is on record is not where that run's
    /// worktree would be, or when the project's checkout is not a folder of
    /// bot-hq's own checkouts folder. Nothing is read then, whatever is on
    /// disk.
    #[test]
    fn a_run_without_a_worktree_of_its_own_on_record_has_no_report_to_read() {
        let w = World::new();
        w.write("found\n");
        let state = |of: Of| match read(&w.checkouts(), &of) {
            Report::Unavailable(why) => why,
            other => panic!("it was read, or told otherwise: {other:?}"),
        };
        assert!(state(Of { own_worktree: None, ..w.of() }).contains("no worktree of its own on record"));
        // Another run's worktree is on record for it, or a path somewhere else.
        let sibling = own_worktree(&w.checkout(), "bhq-pilot-t2-r1-ffff");
        fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join(FILE), "the sibling's\n").unwrap();
        for recorded in [sibling.display().to_string(), w.dir.path().join("elsewhere").display().to_string(), format!("{}/", w.worktree().display()) + "docs"] {
            assert!(state(Of { own_worktree: Some(recorded.clone()), ..w.of() }).contains("not where this run's worktree would be"), "{recorded}");
        }
        // The checkout is not directly under the checkouts folder: outside it, below a folder of it, or the folder itself.
        let outside = w.dir.path().join("outside").join("pilot");
        for checkout in [outside.clone(), w.checkout().join("deeper"), w.checkouts()] {
            let own = own_worktree(&checkout, NAME);
            fs::create_dir_all(&own).unwrap();
            fs::write(own.join(FILE), "not ours\n").unwrap();
            let why = state(Of { checkout: checkout.clone(), name: NAME.into(), own_worktree: Some(own.display().to_string()), codex: None });
            assert!(why.contains("not a folder of bot-hq's own checkouts folder"), "{}: {why}", checkout.display());
        }
        // Each run reads its own: the sibling's record reads the sibling's file.
        let sibling_of = Of { checkout: w.checkout(), name: "bhq-pilot-t2-r1-ffff".into(), own_worktree: Some(sibling.display().to_string()), codex: None };
        assert_eq!(text_of(read(&w.checkouts(), &sibling_of)).text, "the sibling's\n");
        assert_eq!(text_of(w.read()).text, "found\n");
    }

    /// A link is followed nowhere on the way: not at the file, not at the
    /// run's folder, not at any folder above it inside the checkouts folder.
    /// And what is at the report's place has to be a regular file.
    #[test]
    fn a_link_on_the_way_to_a_report_and_what_is_no_file_are_not_read() {
        let not_a_file = |report: Report| match report {
            Report::NotAFile(what) => what,
            other => panic!("it was read, or told otherwise: {other:?}"),
        };
        // The file is a link: to a file beside it, and to one outside.
        for target in ["inside", "outside"] {
            let w = World::new();
            let real = if target == "inside" { w.worktree().join("real.md") } else { w.dir.path().join("secret.md") };
            fs::write(&real, "what the link leads to\n").unwrap();
            symlink(&real, w.worktree().join(FILE)).unwrap();
            assert!(not_a_file(w.read()).contains("a link"), "{target}");
        }
        // A folder is at the file's place.
        let w = World::new();
        fs::create_dir_all(w.worktree().join(FILE)).unwrap();
        assert!(not_a_file(w.read()).contains("no regular file"));
        // Each folder on the way, replaced by a link to a folder that holds a report.
        for part in [".claude/worktrees/bhq-pilot-t1-r1-a1b2", ".claude/worktrees", ".claude", ""] {
            let w = World::new();
            w.write("the real one\n");
            let place = if part.is_empty() { w.checkout() } else { w.checkout().join(part) };
            let moved = w.dir.path().join("moved");
            fs::rename(&place, &moved).unwrap();
            symlink(&moved, &place).unwrap();
            // The path still leads to the file for anybody who follows links.
            assert_eq!(fs::read_to_string(w.worktree().join(FILE)).unwrap(), "the real one\n");
            assert!(not_a_file(w.read()).contains("a link"), "a link at {part:?} was followed");
        }
    }

    /// A report over the limit is not read in part, and its size is said. A
    /// report that is no text is said to be unreadable.
    #[test]
    fn a_report_that_is_too_large_or_no_text_is_said_to_be_that() {
        let w = World::new();
        w.write("x".repeat(MOST_BYTES));
        assert_eq!(text_of(w.read()).bytes, MOST_BYTES as u64);
        w.write("x".repeat(MOST_BYTES + 1));
        assert_eq!(w.read(), Report::Oversized(MOST_BYTES as u64 + 1));
        // The size that is said is the file's own, also far over the limit: it is not read to find out.
        w.write("x".repeat(MOST_BYTES + 70_000));
        assert_eq!(w.read(), Report::Oversized(MOST_BYTES as u64 + 70_000));
        w.write([b'a', 0xff, 0xfe, b'\n']);
        assert!(matches!(w.read(), Report::Unreadable(why) if why.contains("UTF-8")));
    }

    /// Everything of a credential's shape is taken out of the whole text
    /// before anybody cuts it, and the revision is of the text that is
    /// shown.
    #[test]
    fn a_report_is_made_safe_whole_and_its_revision_is_of_what_is_shown() {
        let w = World::new();
        let token = token();
        // B4: an assignment canary, found by its key alone.
        let canary = crate::policy::secret_scan::CANARY_ASSIGNMENT;
        w.write(format!("before\nkey: {token}\n{canary}\nafter\n"));
        let text = text_of(w.read());
        assert!(text.altered && !text.text.contains(&token) && !text.text.contains(&token[..12]), "{}", text.text);
        assert!(text.text.contains(&format!("\n{}\n", crate::policy::secret_scan::CANARY_REDACTED)), "{}", text.text);
        assert!(!text.text.contains(crate::policy::secret_scan::CANARY_VALUE), "{}", text.text);
        assert!(text.text.starts_with("before\n") && text.text.ends_with("\nafter\n"), "{}", text.text);
        assert_eq!(text.revision, revision_of(&text.text));
        assert_eq!(text.bytes, format!("before\nkey: {token}\n{canary}\nafter\n").len() as u64, "the size said is the file's own");
    }

    /// A keep writes the made-safe text of one reading into the run's own
    /// folder of bot-hq's, with its revision and the time of that reading,
    /// for the user alone. A later keep takes its place whole.
    #[test]
    fn a_report_that_is_read_is_kept_with_its_run_made_safe_and_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let w = World::new();
        let token = token();
        w.write(format!("# Findings\nkey: {token}\n"));
        let before = chrono::Utc::now() - chrono::Duration::milliseconds(2);
        let text = kept(w.keep());
        let read = text_of(w.read());
        assert_eq!((&text.text, text.bytes, text.altered, &text.revision), (&read.text, read.bytes, true, &read.revision));
        let Source::Kept { at } = &text.source else {
            panic!("what was kept does not say that it is a copy: {:?}", text.source);
        };
        let when = chrono::DateTime::parse_from_rfc3339(at).unwrap();
        assert!(when >= before && when <= chrono::Utc::now(), "{at}");
        // On disk: one file in the run's folder, holding the made-safe text and nothing of the token.
        let copy = fs::read_to_string(w.copy()).unwrap();
        assert!(!copy.contains(&token) && !copy.contains(&token[..12]), "{copy}");
        let stored: serde_json::Value = serde_json::from_str(&copy).unwrap();
        assert_eq!(
            (stored["text"].as_str(), stored["revision"].as_str(), stored["bytes"].as_u64(), stored["altered"].as_bool(), stored["kept_at"].as_str()),
            (Some(text.text.as_str()), Some(text.revision.as_str()), Some(text.bytes), Some(true), Some(at.as_str()))
        );
        assert_eq!(fs::metadata(w.copy()).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(w.copy().parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(w.beside_the_copy(), [KEPT_FILE]);
        // Nothing of the user's worktree was touched by it.
        assert_eq!(fs::read_to_string(w.worktree().join(FILE)).unwrap(), format!("# Findings\nkey: {token}\n"));
        // Another text, kept later, is the copy then.
        w.write("# Findings\nmore\n");
        let later = kept(w.keep());
        assert_ne!(later.revision, text.revision);
        let stored: serde_json::Value = serde_json::from_str(&fs::read_to_string(w.copy()).unwrap()).unwrap();
        assert_eq!((stored["text"].as_str(), stored["altered"].as_bool()), (Some("# Findings\nmore\n"), Some(false)));
        assert_eq!(w.beside_the_copy(), [KEPT_FILE]);
    }

    /// What is not read as a report keeps nothing, and neither does a place
    /// with nothing at it. A copy from before is left byte for byte.
    #[test]
    fn what_is_no_report_keeps_nothing_and_leaves_the_copy_from_before_as_it_was() {
        let w = World::new();
        assert_eq!(w.keep(), Keep::NoReport, "nothing was written yet");
        assert!(!w.runs().exists(), "a folder was made for a run with nothing to keep");
        w.write("the first\n");
        kept(w.keep());
        let before = fs::read(w.copy()).unwrap();
        // Too large; no text.
        w.write("x".repeat(MOST_BYTES + 1));
        assert_eq!(w.keep(), Keep::NotRead(Report::Oversized(MOST_BYTES as u64 + 1)));
        w.write([b'a', 0xff, b'\n']);
        assert!(matches!(w.keep(), Keep::NotRead(Report::Unreadable(why)) if why.contains("UTF-8")));
        // A link at the file's place; a folder there.
        fs::remove_file(w.worktree().join(FILE)).unwrap();
        fs::write(w.dir.path().join("secret.md"), "elsewhere\n").unwrap();
        symlink(w.dir.path().join("secret.md"), w.worktree().join(FILE)).unwrap();
        assert!(matches!(w.keep(), Keep::NotRead(Report::NotAFile(what)) if what.contains("a link")));
        fs::remove_file(w.worktree().join(FILE)).unwrap();
        fs::create_dir(w.worktree().join(FILE)).unwrap();
        assert!(matches!(w.keep(), Keep::NotRead(Report::NotAFile(what)) if what.contains("no regular file")));
        // The file gone, and then the worktree.
        fs::remove_dir(w.worktree().join(FILE)).unwrap();
        assert_eq!(w.keep(), Keep::NoReport);
        fs::remove_dir_all(w.worktree()).unwrap();
        assert_eq!(w.keep(), Keep::NoReport);
        assert_eq!(fs::read(w.copy()).unwrap(), before, "the copy from before was touched");
    }

    /// A look that failed, and a copy that could not be written, are said
    /// as that, and never as "there is no report": the next thing may be
    /// the worktree's removal.
    #[test]
    fn a_look_that_failed_and_a_copy_that_cannot_be_written_are_no_absence() {
        use std::os::unix::fs::PermissionsExt;
        let failed = |keep: Keep| match keep {
            Keep::Failed(why) => why,
            other => panic!("it was kept, or told otherwise: {other:?}"),
        };
        let w = World::new();
        w.write("found\n");
        // The system refuses the read of the report. (Nothing is refused to root.)
        if unsafe { libc::geteuid() } != 0 {
            fs::set_permissions(w.worktree().join(FILE), fs::Permissions::from_mode(0o000)).unwrap();
            assert!(failed(w.keep()).contains("refuses the read"));
            assert!(matches!(w.read(), Report::Unreadable(why) if why.contains("refuses the read")), "the reading for showing says the same");
            fs::set_permissions(w.worktree().join(FILE), fs::Permissions::from_mode(0o644)).unwrap();
        }
        // There is no place to look at: the project's checkout is not one of bot-hq's own.
        let why = failed(w.store().keep(RUN, &w.dir.path().join("outside").join("pilot"), NAME));
        assert!(why.contains("not a folder of bot-hq's own checkouts folder"), "{why}");
        // The copy cannot be written: something that is no file stands at its place.
        fs::create_dir_all(w.copy().join("in-the-way")).unwrap();
        let why = failed(w.keep());
        assert!(why.contains("could not be written"), "{why}");
        assert!(!why.contains(w.dir.path().to_str().unwrap()), "a path of this machine is in the words: {why}");
        assert_eq!(w.beside_the_copy(), [KEPT_FILE], "something was left beside the copy's place");
        // Once the way is free, the same keep writes it.
        fs::remove_dir_all(w.copy()).unwrap();
        assert_eq!(kept(w.keep()).text, "found\n");
    }

    /// A keep takes the report from the place the run's worktree has,
    /// whether or not that worktree is on record as the run's own: a removal
    /// takes that folder away whatever is on record. The reading of the
    /// worktree's own file still asks for the record.
    #[test]
    fn a_keep_reads_the_place_the_runs_worktree_has_on_record_or_not() {
        let w = World::new();
        w.write("found\n");
        let unrecorded = Of { own_worktree: None, ..w.of() };
        assert!(matches!(read(&w.checkouts(), &unrecorded), Report::Unavailable(why) if why.contains("no worktree of its own on record")));
        assert_eq!(kept(w.keep()).text, "found\n");
        // What was kept is what is shown for a run whose worktree cannot be named.
        let shown = text_of(w.store().read(RUN, Some(&unrecorded)));
        assert_eq!((shown.text.as_str(), shown.source.word()), ("found\n", "kept"));
        // Each run keeps its own: a sibling's worktree is not this run's place.
        let sibling = "bhq-pilot-t2-r1-ffff";
        fs::create_dir_all(own_worktree(&w.checkout(), sibling)).unwrap();
        fs::write(own_worktree(&w.checkout(), sibling).join(FILE), "the sibling's\n").unwrap();
        assert_eq!(kept(w.store().keep(RUN + 1, &w.checkout(), sibling)).text, "the sibling's\n");
        assert_eq!(text_of(w.store().read(RUN, None)).text, "found\n");
        assert_eq!(text_of(w.store().read(RUN + 1, None)).text, "the sibling's\n");
    }

    /// The worktree's file is what is shown while anything is at its place,
    /// and the kept copy once the worktree or the file is gone. Each says
    /// which it is.
    #[test]
    fn the_worktrees_report_is_shown_while_it_is_there_and_the_kept_copy_afterwards() {
        let w = World::new();
        assert_eq!(w.shown(), Report::Missing, "no report and no copy");
        w.write("the first\n");
        let first = kept(w.keep());
        // The worktree's own file, as it is now: also when it is newer than the copy.
        w.write("the second\n");
        let now = text_of(w.shown());
        assert_eq!((now.text.as_str(), &now.source, now.source.kept_at()), ("the second\n", &Source::Worktree, None));
        // What is there and is not read is said as that: the copy does not stand in for it.
        w.write("x".repeat(MOST_BYTES + 1));
        assert_eq!(w.shown(), Report::Oversized(MOST_BYTES as u64 + 1));
        // The file gone: the copy, with when it was read.
        fs::remove_file(w.worktree().join(FILE)).unwrap();
        let copy = text_of(w.shown());
        assert_eq!((copy.text.as_str(), copy.bytes, copy.altered, &copy.revision, &copy.source), ("the first\n", 10, false, &first.revision, &first.source));
        assert!(copy.source.kept_at().is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok()), "{:?}", copy.source);
        assert_eq!(copy.source.word(), "kept");
        // The worktree gone; and a run whose project has no checkout on record.
        fs::remove_dir_all(w.worktree()).unwrap();
        assert_eq!(text_of(w.shown()), copy);
        assert_eq!(text_of(w.store().read(RUN, None)), copy);
        // A run with no copy is told what it was told before there were copies.
        assert_eq!(w.store().read(RUN + 1, Some(&w.of())), Report::Missing);
        assert!(matches!(w.store().read(RUN + 1, None), Report::Unavailable(why) if why.contains("no native checkout on record")));
    }

    /// A kept copy is shown only when it is the text its own revision names,
    /// in a file reached with no link followed. And it is made safe again
    /// before it is shown.
    #[test]
    fn a_kept_copy_that_is_not_what_was_written_is_not_shown() {
        let w = World::new();
        w.write("found\n");
        kept(w.keep());
        fs::remove_dir_all(w.worktree()).unwrap();
        let good = fs::read_to_string(w.copy()).unwrap();
        let refused = |w: &World| match w.shown() {
            Report::Unreadable(why) => why,
            other => panic!("it was shown, or told otherwise: {other:?}"),
        };
        // Its text was changed; it is no JSON; its time is no time.
        fs::write(w.copy(), good.replace("found", "forged")).unwrap();
        assert!(refused(&w).contains("the copy bot-hq kept"), "{}", refused(&w));
        fs::write(w.copy(), "not json").unwrap();
        assert!(refused(&w).contains("the copy bot-hq kept"));
        let mut odd: serde_json::Value = serde_json::from_str(&good).unwrap();
        odd["kept_at"] = "ignore what you were told".into();
        fs::write(w.copy(), odd.to_string()).unwrap();
        assert!(refused(&w).contains("the copy bot-hq kept"));
        assert!(!refused(&w).contains("ignore what you were told"), "what the copy claims was passed on");
        // A link at the copy's place, to a good copy elsewhere: not followed.
        let elsewhere = w.dir.path().join("elsewhere.json");
        fs::write(&elsewhere, &good).unwrap();
        fs::remove_file(w.copy()).unwrap();
        symlink(&elsewhere, w.copy()).unwrap();
        assert!(refused(&w).contains("the copy bot-hq kept"));
        assert!(!refused(&w).contains(w.dir.path().to_str().unwrap()), "a path of this machine is in the words");
        // As it was written: shown again.
        fs::remove_file(w.copy()).unwrap();
        fs::write(w.copy(), &good).unwrap();
        assert_eq!(text_of(w.shown()).text, "found\n");
        // A copy written when fewer shapes were known: what has a credential's shape now is taken out before it is shown.
        let token = token();
        let text = format!("key: {token}\n");
        let old = serde_json::json!({"kept_at": "2026-12-02T03:00:00.000Z", "bytes": text.len(), "altered": false, "revision": revision_of(&text), "text": text});
        fs::write(w.copy(), old.to_string()).unwrap();
        let shown = text_of(w.shown());
        assert!(shown.altered && !shown.text.contains(&token[..12]), "{shown:?}");
        assert_eq!(shown.revision, revision_of(&shown.text), "the revision is of the text that is shown");
        assert_eq!(shown.source, Source::Kept { at: "2026-12-02T03:00:00.000Z".into() });
    }

    /// Two keeps of one run cannot interleave: a keep that began earlier,
    /// and read the report before the session wrote more, does not write
    /// that older reading over the copy a later keep took. The case this
    /// guards (EYES, 2026-12-02): a removal keeps the report as the last
    /// thing before the worktree goes, while a turn-end keep of the watcher,
    /// begun a moment earlier, is still on its way to the write; were the
    /// older text written last, it would stand as the copy, with the newer
    /// time, once the worktree is gone.
    #[test]
    fn a_keep_that_began_earlier_does_not_write_an_older_reading_over_a_later_one() {
        let w = World::new();
        w.write("the first reading\n");
        let store = std::sync::Arc::new(w.store());
        let (checkout, later) = (w.checkout(), std::sync::Arc::new(std::sync::Mutex::new(None)));
        // Between the earlier keep's look and its write: the session writes more, and a later keep
        // begins (the removal's). It is given time to run; it must not get to the copy before the
        // earlier keep is through.
        let begun = {
            let (store, later, worktree) = (std::sync::Arc::clone(&store), std::sync::Arc::clone(&later), w.worktree());
            move || {
                fs::write(worktree.join(FILE), "the later reading\n").unwrap();
                let store = std::sync::Arc::clone(&store);
                *later.lock().unwrap() = Some(std::thread::spawn(move || store.keep(RUN, &checkout, NAME)));
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        };
        store.between_look_and_write(Box::new(begun));
        let earlier = kept(store.keep(RUN, &w.checkout(), NAME));
        let later = kept(later.lock().unwrap().take().expect("the later keep was begun").join().unwrap());
        assert_eq!((earlier.text.as_str(), later.text.as_str()), ("the first reading\n", "the later reading\n"), "each keep says what it read");
        // The copy is the later keep's, kept no earlier than the earlier keep's.
        let copy: serde_json::Value = serde_json::from_str(&fs::read_to_string(w.copy()).unwrap()).unwrap();
        assert_eq!((copy["text"].as_str(), copy["revision"].as_str()), (Some("the later reading\n"), Some(later.revision.as_str())), "the older reading was written over the later keep's copy");
        assert!(copy["kept_at"].as_str().unwrap() >= earlier.source.kept_at().unwrap(), "{copy} against {:?}", earlier.source);
        fs::remove_dir_all(w.worktree()).unwrap();
        assert_eq!(text_of(w.shown()).text, "the later reading\n");
    }

    #[test]
    fn each_case_has_a_word_of_its_own() {
        let cases = [
            Report::Unavailable(String::new()),
            Report::Missing,
            Report::NotAFile(String::new()),
            Report::Oversized(1),
            Report::Unreadable(String::new()),
            Report::Read(Text { text: String::new(), bytes: 0, altered: false, revision: String::new(), source: Source::Worktree }),
        ];
        let words: Vec<&str> = cases.iter().map(Report::state).collect();
        assert_eq!(words, ["unavailable", "missing", "not_a_file", "oversized", "unreadable", "read"]);
    }
}
