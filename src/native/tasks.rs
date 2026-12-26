//! A project's tasks, as bot-hq keeps them: one row per task number, made
//! from the task files in the project's library (`tasks/*.md`).
//!
//! **The file is the user's and the Driver's; the row is bot-hq's.** A file
//! under `tasks/` becomes a task by being there: its row is made with the
//! status `idea`. Reading the files again never changes a status: that is
//! somebody's word about the task, and only [`Tasks::set_status`] and a
//! start change it.
//!
//! **A task is its number.** A file that is renamed or retitled is still
//! its task. A number that two files carry belongs to neither until the
//! user settles it: the row says so (`tasks.problem`), and nothing is
//! started for it.
//!
//! **Only a whole look says that something is gone.** A file that could not
//! be read may be the one a row is waiting for, or a second file with a
//! number that seems to be carried once. So after a look that missed a
//! file, problems are only added: none is cleared, and no row is said to
//! have lost its file.
//!
//! **A task is started from its file as it is at that moment**
//! ([`Tasks::brief_at_launch`]), and only when a whole look found its number
//! carried by one file alone.
//!
//! **A status is the row's; the log in the file is a note of it.**
//! [`Tasks::set_status`] changes the row, once, and then adds a line to the
//! task's log. A line that cannot be written takes nothing back: the status
//! holds, and why the line is missing is told beside it. A line is added to
//! the file as a look at that moment read it, and saved only over exactly
//! that text.
//!
//! **A revision is bound to the read it was written from**
//! ([`Tasks::revise`]). It replaces whole sections of the task's file (the
//! brief, the decisions) over exactly the text one read gave
//! ([`Tasks::read_with_text`]), and only when a whole look made now finds
//! that text, at that path, in the one file that carries the task's number.
//! Every other byte of the file stays. A revision written from an older read
//! is refused, and nothing is tried again from a newer text: whoever wrote it
//! has not seen what it would replace. A file that holds something of a
//! credential's shape is not revised at all ([`holds_a_credential`]): its
//! reviser may not have been shown that text, and the file is the user's to
//! edit. (A line for the log is still written into such a file, and the
//! library leaves the text there: it takes one out only of a line the file
//! does not hold yet.)
//!
//! One look, or one change, at a time in a project.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use futures::future::BoxFuture;

use crate::native::db::{now, NativeDb};
use crate::native::library::{is_conflict, Library, Seen, Writer};
use crate::native::runner::Actor;
use crate::native::taskfile;

/// The folder of a project's library that holds its task files.
pub const FOLDER: &str = "tasks";

/// What a look at a project's task files found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Synced {
    /// Files under `tasks/` that are no usable task file, or could not be
    /// read: each with why.
    pub problems: Vec<(String, String)>,
    /// Every file under `tasks/` was read.
    pub complete: bool,
}

/// A task's file as it is now, for the task's page: see [`Tasks::read`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    pub path: String,
    pub source: Option<String>,
    pub brief: String,
    pub decisions: String,
    pub log: String,
}

/// A task that [`Tasks::create`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub task: i64,
    pub number: i64,
    /// Its file's path in the library.
    pub path: String,
    /// What the library said of the write: shown as it is.
    pub said: String,
}

/// The sections of a task's file a revision replaces, each whole. `None`
/// leaves a section as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revision<'a> {
    pub brief: Option<&'a str>,
    pub decisions: Option<&'a str>,
}

/// What became of a revision: see [`Tasks::revise`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revised {
    /// The file holds it. What the library said of the write, shown as it is.
    Saved(String),
    /// The file holds what was asked for already: nothing was written.
    Unchanged,
}

/// What the task list needs of the project's library. [`Library`] is it.
pub trait Files: Send + Sync {
    /// [`Library::list`].
    fn list<'a>(&'a self, project: &'a str, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>>;
    /// [`Library::read`].
    fn read<'a>(&'a self, project: &'a str, rel: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
    /// [`Library::write`].
    fn write<'a>(&'a self, project: &'a str, rel: &'a str, content: &'a str, seen: Seen<'a>, by: Writer) -> BoxFuture<'a, Result<String>>;
}

impl Files for Library {
    fn list<'a>(&'a self, project: &'a str, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(Library::list(self, project, dir))
    }

    fn read<'a>(&'a self, project: &'a str, rel: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Library::read(self, project, rel))
    }

    fn write<'a>(&'a self, project: &'a str, rel: &'a str, content: &'a str, seen: Seen<'a>, by: Writer) -> BoxFuture<'a, Result<String>> {
        Box::pin(Library::write(self, project, rel, content, seen, by))
    }
}

/// What became of a line for a task's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logged {
    /// The line is in the task's file. What the library said of the write,
    /// shown as it is.
    Written(String),
    /// The line is not in the file, and why. What it tells of holds all the
    /// same: the row is bot-hq's record, the log line is a note of it.
    NotWritten(String),
}

/// What became of a change of a task's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    /// The status the row has now.
    pub status: String,
    /// What became of the line for the task's log. `None` when the task had
    /// that status already: nothing was changed, and nothing written.
    pub logged: Option<Logged>,
    /// The task was archived, and this change of its status took it out of
    /// the archive, in the same statement (`archive.rs`).
    pub unarchived: bool,
    /// What became of the task's session when the task was dropped, in
    /// words: it is told to stop then (`Runner::stop_dropped`). `None` when
    /// nothing was asked of a session: the task was not dropped by this
    /// change, or had no session that runs.
    pub session: Option<String>,
}

/// What a task is started with, or why it is not to be started now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtLaunch {
    /// The text its session is started with.
    Brief(String),
    /// Not now: one fixed word, as the runner's reports have them, and why
    /// in words.
    Refused(&'static str, String),
}

/// A task's file as one look read it.
struct Read {
    path: String,
    /// Its text, exactly as the library gave it.
    text: String,
    file: taskfile::TaskFile,
}

/// What one look read, for whoever goes on from it under the same hold of
/// the project.
struct Looked {
    found: Synced,
    /// The files that could not be read, each with why: what keeps the look
    /// from being whole.
    unread: Vec<(String, String)>,
    /// The file of every number that one file alone carries.
    files: BTreeMap<i64, Read>,
}

impl Looked {
    /// The files that were missed, in words.
    fn missed(&self) -> String {
        self.unread.iter().map(|(path, why)| format!("{path}: {why}")).collect::<Vec<_>>().join("; ")
    }
}

/// A front matter value without what has a credential's shape: by itself, and
/// in the quotes that it stands in in the file.
fn masked_as_written(key: &str, quote: Option<char>, value: &str) -> String {
    let clean = |text: &str| crate::meeting::external::clip_chars(text, usize::MAX);
    let value = clean(value);
    let Some(quote) = quote else { return value };
    let line = clean(&format!("{key}: {quote}{value}{quote}"));
    let line = line.strip_prefix(&format!("{key}: ")).unwrap_or(&line);
    let line = line.strip_prefix(quote).unwrap_or(line);
    line.strip_suffix(quote).unwrap_or(line).to_string()
}

/// What a task's session is started with: the task's number and title, where
/// it came from, its brief, the decisions made so far, and the project's
/// rule for git when it has one. What of the file has a credential's shape is
/// taken out: the file itself keeps it, and a session, its command line and
/// its transcript are not given it.
///
/// It is looked for in the whole, and then again in the title and the source as
/// they stand in the file. A value's own quotes can be what tells it (a header
/// in a quoted title), and a label in front of it can hide it; here the quotes
/// are gone and the label is new. The second look comes last: it only takes out
/// more.
fn launch_text(number: i64, file: &taskfile::TaskFile, git_rule: Option<&str>) -> String {
    let mut text = match file.title() {
        "" => format!("Task {number}"),
        title => format!("Task {number}: {title}"),
    };
    if let Some(source) = file.source() {
        text.push_str(&format!("\nSource: {source}"));
    }
    text.push_str(&format!("\n\n{}", file.brief()));
    if !file.decisions().is_empty() {
        text.push_str(&format!("\n\nDecisions so far:\n{}", file.decisions()));
    }
    let text = crate::meeting::external::clip_chars(&text, usize::MAX);
    let mut lines: Vec<_> = text.split('\n').map(str::to_string).collect();
    for (line, label, key) in [(0, format!("Task {number}: "), "title"), (1, "Source: ".to_string(), "source")] {
        if let Some(value) = lines.get(line).and_then(|line| line.strip_prefix(&label)) {
            lines[line] = label + &masked_as_written(key, file.quote_of(key), value);
        }
    }
    let mut text = lines.join("\n");
    if let Some(rule) = git_rule.map(str::trim).filter(|rule| !rule.is_empty()) {
        text.push_str(&format!("\n\nGit rule for this project: {rule}"));
    }
    text
}

/// Whether a task file's text holds something the library would take out of
/// it if it were newly written: a recognised credential's shape. The
/// scanner knows the shapes of tokens and keys, and no arbitrary password.
pub fn holds_a_credential(text: &str) -> bool {
    crate::meeting::external::clip_chars(text, usize::MAX) != text
}

/// Under whose name the library keeps what `by` writes.
fn writer_of(by: Actor) -> Writer {
    match by {
        Actor::User => Writer::Planner,
        Actor::Driver | Actor::Controller => Writer::Driver,
    }
}

pub struct Tasks {
    db: NativeDb,
    library: Arc<dyn Files>,
    projects: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Tasks {
    pub fn new(db: NativeDb, library: Arc<dyn Files>) -> Self {
        Self { db, library, projects: Mutex::default() }
    }

    /// Wait to be the one look, or change, in `project`.
    async fn one_at_a_time(&self, project: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.projects.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(project.to_string()).or_default().clone();
        lock.lock_owned().await
    }

    /// Read the project's task files and bring its rows in line with them.
    ///
    /// - A number that one file carries: its row is made as an `idea`, or
    ///   its title and path are brought up to date. Its status is never
    ///   touched.
    /// - A number that two files carry: its row (made if there is none)
    ///   says so, and keeps the path and title it had.
    /// - A row whose number no file carries: its file is gone, or no longer
    ///   reads as a task file, and the row says which.
    ///
    /// A problem is cleared, and a file is said to be gone, only by a look
    /// that read every file. A failed listing is an error, and changes
    /// nothing.
    pub async fn sync(&self, project: &str) -> Result<Synced> {
        let _one = self.one_at_a_time(project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        Ok(self.sync_looked(project).await?.found)
    }

    /// Make a new task: its file in the library, and its row. Its number is
    /// the next one above every number a file or a row of the project
    /// carries, after a look of its own. Refused while a file under `tasks/`
    /// cannot be read: which numbers are taken cannot be told then. Refused
    /// without a title, and when no number is left.
    ///
    /// An error after the file was saved says so, with the file's path: the
    /// task is then made by the next look, and not by a second call. The
    /// library's history names who made it.
    pub async fn create(&self, project: &str, title: &str, source: Option<&str>, brief: &str, by: Actor) -> Result<Created> {
        anyhow::ensure!(!title.trim().is_empty(), "a task needs a title");
        let _one = self.one_at_a_time(project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let looked = self.sync_looked(project).await?;
        // A file that is only no task file does not keep a task from being made; one that was not read does.
        anyhow::ensure!(looked.found.complete, "which task numbers are taken cannot be told while a file under `{FOLDER}/` cannot be read: {}", looked.missed());
        // The look has given every number a file carries its row, so the rows hold every number that is taken.
        let highest: Option<(i64, String, Option<String>)> = sqlx::query_as("SELECT number, file_path, problem FROM tasks WHERE project = ? ORDER BY number DESC LIMIT 1").bind(project).fetch_optional(self.db.pool()).await?;
        let number = match &highest {
            None => 1,
            // The number stays with the task's row, whatever becomes of its file: no file edit frees it.
            Some((highest, path, problem)) => highest.checked_add(1).with_context(|| {
                let about = problem.as_deref().unwrap_or(path);
                format!("no number is left for a new task: task {highest} ({about}) has the highest there is, and keeps it also when its file gets another number. A task file with a free number can still be added by hand")
            })?,
        };
        let path = taskfile::suggested_path(number, title);
        let file = taskfile::TaskFile::new(number, title, source, brief);
        // The file first: one that is saved without its row is found by the next look.
        let said = self.library.write(project, &path, &file.render(), Seen::Nothing, writer_of(by)).await?;
        let at = now();
        let task = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES (?, ?, ?, ?, 'idea', ?, ?)")
            .bind(project)
            .bind(number)
            .bind(&path)
            // The title as the file has it, which is what the next look reads.
            .bind(file.title())
            .bind(&at)
            .bind(&at)
            .execute(self.db.pool())
            .await
            .with_context(|| format!("the file of task {number} was saved as {path}, and its row could not be written. The task is not lost: the next look at the project's tasks makes its row. It is not to be made a second time"))
            // After the file was saved: what became of the making is not known to whoever asked for it.
            .map_err(crate::native::library::unsettled)?
            .last_insert_rowid();
        Ok(Created { task, number, path, said })
    }

    /// What the task's session is started with, from its file as it is at
    /// this moment: the project's files are looked at first, and the brief
    /// is the one that look read. Refused when the look was not whole (a
    /// file that was missed may carry the task's number), when the task's
    /// number is not carried by one file alone, and when there is nothing
    /// under `## Brief`.
    pub async fn brief_at_launch(&self, task: i64) -> Result<AtLaunch> {
        let (project, number) = self.row(task).await?;
        let _one = self.one_at_a_time(&project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let looked = self.sync_looked(&project).await?;
        if !looked.found.complete {
            let why = format!("task {number} is not started while a file under `{FOLDER}/` cannot be read, because that file may carry its number: {}", looked.missed());
            return Ok(AtLaunch::Refused("task_files_unread", why));
        }
        let Some(Read { path, file, .. }) = looked.files.get(&number) else {
            // A whole look has just written down why no file is the task's.
            let problem: Option<String> = sqlx::query_scalar("SELECT problem FROM tasks WHERE id = ?").bind(task).fetch_one(self.db.pool()).await?;
            return Ok(AtLaunch::Refused("task_problem", problem.unwrap_or_else(|| format!("no file under `{FOLDER}/` carries task {number}"))));
        };
        if file.brief().is_empty() {
            return Ok(AtLaunch::Refused("no_brief", format!("task {number} has nothing under `## Brief` in {path}: a session is not started with nothing to do")));
        }
        let git_rule: Option<String> = sqlx::query_scalar("SELECT git_rule FROM projects_native WHERE project = ?").bind(&project).fetch_optional(self.db.pool()).await?.flatten();
        Ok(AtLaunch::Brief(launch_text(number, file, git_rule.as_deref())))
    }

    /// A row's project and number. Neither ever changes, so they may be
    /// read before the project is held.
    async fn row(&self, task: i64) -> Result<(String, i64)> {
        sqlx::query_as("SELECT project, number FROM tasks WHERE id = ?").bind(task).fetch_optional(self.db.pool()).await?.with_context(|| format!("there is no task {task}"))
    }

    /// The task's file as it is at this moment, for the task's page. It is
    /// read at the path the last look found it under; no look is made here,
    /// and nothing is written. `Err` in the answer is what to show in its
    /// place: the file is gone, cannot be read, is no task file, or carries
    /// another task's number now. A look at the project's task files puts
    /// the task's row right.
    pub async fn read(&self, task: i64) -> Result<Result<FileRead, String>> {
        Ok(self.read_with_text(task).await?.map(|(file, _)| file))
    }

    /// [`Self::read`], with the file's own text beside what was read out of
    /// it: both from the one read. For whoever may revise the task, and has
    /// to say what it saw of the file ([`Self::revise`]).
    pub async fn read_with_text(&self, task: i64) -> Result<Result<(FileRead, String), String>> {
        let row: Option<(String, i64, String)> = sqlx::query_as("SELECT project, number, file_path FROM tasks WHERE id = ?").bind(task).fetch_optional(self.db.pool()).await?;
        let (project, number, path) = row.with_context(|| format!("there is no task {task}"))?;
        let again = "Look at the project's task files again";
        let text = match self.library.read(&project, &path).await {
            Ok(Some(text)) => text,
            Ok(None) => return Ok(Err(format!("the task's file is gone: it was {path}. {again}"))),
            Err(why) => return Ok(Err(format!("the task's file {path} could not be read: {why:#}"))),
        };
        let file = match taskfile::TaskFile::parse(&text) {
            Ok(file) => file,
            Err(why) => return Ok(Err(format!("{path} is not a task file: {why}. {again}"))),
        };
        if file.number() != number {
            return Ok(Err(format!("{path} carries task {} now, and this is task {number}. {again}", file.number())));
        }
        let read = FileRead { path, source: file.source().map(str::to_string), brief: file.brief().to_string(), decisions: file.decisions().to_string(), log: file.log().to_string() };
        Ok(Ok((read, text)))
    }

    /// Replace whole sections of the task's file: its brief, its decisions.
    ///
    /// `seen_path` and `seen` say what the reviser was shown of the file: the
    /// path and the whole text of one read ([`Self::read_with_text`]). The
    /// file is revised only when a whole look made now finds the task's
    /// number carried by one file alone, at that path, holding exactly that
    /// text; and the library compares it once more with the file as it is
    /// when the write lands. Every byte outside the named sections stays. A
    /// file that holds a credential's shape is refused, whoever asks.
    ///
    /// A refusal changes nothing, and nothing is tried again from a newer
    /// text: the reviser has not seen what it would replace. It reads the
    /// task again and redoes its change. The task's status and its log are
    /// not a revision's to touch; the library's history names who made it.
    pub async fn revise(&self, task: i64, seen_path: &str, seen: &str, change: Revision<'_>, by: Actor) -> Result<Revised> {
        anyhow::ensure!(change.brief.is_some() || change.decisions.is_some(), "a revision names what it changes: the brief, the decisions, or both");
        let (project, number) = self.row(task).await?;
        let _one = self.one_at_a_time(&project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let looked = self.sync_looked(&project).await?;
        // As for a start: a file that was missed may carry the task's number.
        anyhow::ensure!(looked.found.complete, "task {number} is not revised while a file under `{FOLDER}/` cannot be read, because that file may carry its number: {}", looked.missed());
        let problem: Option<String> = sqlx::query_scalar("SELECT problem FROM tasks WHERE id = ?").bind(task).fetch_one(self.db.pool()).await?;
        if let Some(problem) = problem {
            anyhow::bail!("task {number} is not revised: {problem}");
        }
        let read = looked.files.get(&number).with_context(|| format!("no file under `{FOLDER}/` carries task {number}"))?;
        anyhow::ensure!(read.path == seen_path, "the file of task {number} is {} now, and what was read was {seen_path}: read the task again", read.path);
        anyhow::ensure!(read.text == seen, "{} has changed since it was read for this revision: read the task again, and redo the change over what it holds now", read.path);
        // Its reviser may not have been shown that text.
        anyhow::ensure!(!holds_a_credential(seen), "{} holds something of a credential's shape, and bot-hq revises no such file. The file is the user's to edit", read.path);
        // From here on `read.file` is what `seen` parses to: the look read that very text.
        let mut revised = read.file.clone();
        if let Some(brief) = change.brief {
            revised.set_section("Brief", brief);
        }
        if let Some(decisions) = change.decisions {
            revised.set_section("Decisions", decisions);
        }
        let text = revised.render();
        if text == seen {
            return Ok(Revised::Unchanged);
        }
        // Over exactly what was read. A refusal is passed on as it is: no second try.
        let said = self.library.write(&project, &read.path, &text, Seen::Text(seen), writer_of(by)).await?;
        Ok(Revised::Saved(said))
    }

    /// Say what the task is now: an `idea`, `agreed`, `done` or `dropped`.
    /// (`running` is written by a start.) The row is bot-hq's record and is
    /// changed first, once; then a line for it goes into the task's log.
    /// What became of that line is told beside the status: a line that could
    /// not be written takes nothing back. A task that has the status already
    /// is left as it is.
    ///
    /// **No task goes back to an idea while a run of it has not ended**,
    /// whatever its session was last seen doing: a session that is idle,
    /// asleep, not seen, or not yet seen to start is still the run's. The
    /// refusal writes nothing. The run's end is the one that settles it, and
    /// is tested in the same statement that writes the status, so a start
    /// that reserves its run at the same moment is either seen here or sees
    /// the idea itself (the runner asks again, as it reserves, whether the
    /// task is an idea).
    /// A task that is an idea already, with a run that has not ended (from
    /// before this rule), is left as it is: it is put right by marking it
    /// agreed, done or dropped, which touches no run.
    ///
    /// **A task that leaves done leaves the archive.** An archived task that
    /// is given any other status is no longer archived, in the same write
    /// (`Marked::unarchived`); nothing of its runs is touched by that either.
    pub async fn set_status(&self, task: i64, status: &str, by: Actor) -> Result<Marked> {
        let what = match status {
            "idea" => "back to an idea",
            "agreed" | "done" | "dropped" => status,
            "running" => anyhow::bail!("`running` is what a start writes: it is not given by hand"),
            other => anyhow::bail!("`{other}` is no status of a task: it is an idea, agreed, done or dropped"),
        };
        let (project, number) = self.row(task).await?;
        let _one = self.one_at_a_time(&project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // Read and written in the writer's place: what the task had, archive included, is what the
        // write changes. The database takes an archived task out of the archive in the same statement
        // when its status leaves done (`archive.rs`).
        let mut writing = self.db.begin_writing().await?;
        let (had, archived): (String, Option<String>) = sqlx::query_as("SELECT status, archived_at FROM tasks WHERE id = ?").bind(task).fetch_one(&mut *writing).await?;
        if had == status {
            writing.rollback().await?;
            return Ok(Marked { status: had, logged: None, unarchived: false, session: None });
        }
        let at = now();
        // Back to an idea only while no run of the task is unended: tested where it is written, in one
        // statement, so that no run reserved meanwhile is missed.
        let written = sqlx::query(
            "UPDATE tasks SET status = ?1, status_by = ?2, status_at = ?3, updated_at = ?3 WHERE id = ?4
               AND (?1 <> 'idea' OR NOT EXISTS (SELECT 1 FROM runs WHERE runs.task_id = tasks.id AND runs.ended_at IS NULL))",
        )
        .bind(status)
        .bind(by.word())
        .bind(&at)
        .bind(task)
        .execute(&mut *writing)
        .await?
        .rows_affected();
        if written == 1 {
            writing.commit().await?;
        } else {
            writing.rollback().await?;
        }
        if written == 0 {
            let unended: Option<String> = sqlx::query_scalar("SELECT name_tag FROM runs WHERE task_id = ? AND ended_at IS NULL ORDER BY id DESC LIMIT 1").bind(task).fetch_optional(self.db.pool()).await?;
            let run = unended.map(|name| format!("its run {name}")).unwrap_or_else(|| "a run of it".to_string());
            anyhow::bail!(
                "task {number} is not put back to an idea while {run} has not ended, whatever its session was last seen doing: nothing was changed. It can still be marked agreed, done or dropped, and can go back to an idea once the run has ended"
            );
        }
        let logged = self.log_held(&project, task, number, by, what).await;
        Ok(Marked { status: status.to_string(), logged: Some(logged), unarchived: archived.is_some() && status != "done", session: None })
    }

    /// Add a line to the task's log: who, and what.
    pub async fn log(&self, task: i64, by: Actor, what: &str) -> Result<Logged> {
        let (project, number) = self.row(task).await?;
        let _one = self.one_at_a_time(&project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        Ok(self.log_held(&project, task, number, by, what).await)
    }

    /// [`Self::log`], for whoever holds the project already.
    ///
    /// The line is added to the file that carries the task's number in a
    /// look made now, and saved over exactly the text that look read. A
    /// task with a problem gets none, whatever the look could read. When
    /// the library says the file is no longer that text, the whole of it is
    /// done once more from a fresh look: the file is found by the number
    /// again, and the line is added to what it holds then. Nothing that was
    /// read before is written. No other refusal is tried again.
    async fn log_held(&self, project: &str, task: i64, number: i64, by: Actor, what: &str) -> Logged {
        let who = match by {
            Actor::User => "you",
            Actor::Driver | Actor::Controller => "driver",
        };
        let writer = writer_of(by);
        let when = taskfile::log_stamp();
        let mut tried_before = false;
        loop {
            let looked = match self.sync_looked(project).await {
                Ok(looked) => looked,
                Err(failed) => return Logged::NotWritten(format!("{failed:#}")),
            };
            // A problem on the row stands until a whole look takes it back. While it stands, a file
            // that can be read is not thereby the task's: of two that carry its number, the other
            // may be the one that was missed.
            let problem: Option<String> = match sqlx::query_scalar("SELECT problem FROM tasks WHERE id = ?").bind(task).fetch_one(self.db.pool()).await {
                Ok(problem) => problem,
                Err(failed) => return Logged::NotWritten(format!("whether task {number} has a problem could not be read: {failed}")),
            };
            if let Some(problem) = problem {
                return Logged::NotWritten(problem);
            }
            let Some(read) = looked.files.get(&number) else {
                // No problem and no file: the file that is the task's is one the look could not read.
                return Logged::NotWritten(format!("no file under `{FOLDER}/` that could be read carries task {number} ({})", looked.missed()));
            };
            let mut with_line = read.file.clone();
            with_line.append_log(&when, who, what);
            match self.library.write(project, &read.path, &with_line.render(), Seen::Text(&read.text), writer).await {
                Ok(said) => return Logged::Written(said),
                Err(refused) if is_conflict(&refused) && !tried_before => tried_before = true,
                Err(refused) => return Logged::NotWritten(format!("{refused:#}")),
            }
        }
    }

    /// [`Self::sync`], for whoever holds the project already: what the look
    /// found, with what it read.
    async fn sync_looked(&self, project: &str) -> Result<Looked> {
        let listed = self.library.list(project, FOLDER).await.with_context(|| format!("listing the task files of `{project}`"))?;
        let mut files = Vec::new();
        let mut unread = Vec::new();
        for path in listed.into_iter().filter(|path| path.ends_with(".md")) {
            match self.library.read(project, &path).await {
                Ok(Some(text)) => files.push((path, text)),
                // Listed a moment ago: what became of it is not known, so the look is not whole.
                Ok(None) => unread.push((path, "it was listed, and was not there when it was read".to_string())),
                Err(why) => unread.push((path, format!("it could not be read: {why:#}"))),
            }
        }
        let complete = unread.is_empty();
        // Each file's text, from this one reading: nothing is read again once the writing has begun.
        let mut texts: HashMap<String, String> = files.iter().cloned().collect();
        let found = taskfile::index(files);
        // The files that are no task files, by path: a row that points at one says so.
        let broken: BTreeMap<&str, &str> = found.problems.iter().map(|(path, why)| (path.as_str(), why.as_str())).collect();

        let at = now();
        let mut writing = self.db.begin_writing().await?;
        for (number, (path, file)) in &found.tasks {
            // One file carries it. Its problem is cleared only by a whole look: a file that was
            // missed may carry the same number.
            sqlx::query(
                "INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'idea', ?5, ?5)
                 ON CONFLICT (project, number) DO UPDATE SET file_path = excluded.file_path, title = excluded.title,
                        problem = CASE WHEN ?6 THEN NULL ELSE problem END, updated_at = excluded.updated_at",
            )
            .bind(project)
            .bind(number)
            .bind(path)
            .bind(file.title())
            .bind(&at)
            .bind(complete)
            .execute(&mut *writing)
            .await?;
        }
        for (number, paths) in &found.claimed_twice {
            let problem = format!("two files carry task {number}: {}", paths.join(", "));
            // A row that is there keeps its path and title: which file is the task is not settled.
            let title = texts.get(&paths[0]).and_then(|text| taskfile::TaskFile::parse(text).ok()).map(|file| file.title().to_string()).unwrap_or_default();
            sqlx::query(
                "INSERT INTO tasks (project, number, file_path, title, status, problem, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'idea', ?5, ?6, ?6)
                 ON CONFLICT (project, number) DO UPDATE SET problem = excluded.problem, updated_at = excluded.updated_at",
            )
            .bind(project)
            .bind(number)
            .bind(&paths[0])
            .bind(title)
            .bind(&problem)
            .bind(&at)
            .execute(&mut *writing)
            .await?;
        }
        // Rows whose number no file carries.
        let rows: Vec<(i64, i64, String)> = sqlx::query_as("SELECT id, number, file_path FROM tasks WHERE project = ?").bind(project).fetch_all(&mut *writing).await?;
        for (id, number, path) in rows {
            if found.tasks.contains_key(&number) || found.claimed_twice.contains_key(&number) {
                continue;
            }
            let problem = match broken.get(path.as_str()) {
                Some(why) => format!("its file is not a task file: {path}: {why}"),
                // Only a whole look says that a file is gone.
                None if complete => format!("its file is gone: it was {path}"),
                None => continue,
            };
            sqlx::query("UPDATE tasks SET problem = ?, updated_at = ? WHERE id = ?").bind(problem).bind(&at).bind(id).execute(&mut *writing).await?;
        }
        writing.commit().await?;
        let mut problems = found.problems;
        problems.extend(unread.iter().cloned());
        problems.sort();
        let files = found.tasks.into_iter().filter_map(|(number, (path, file))| texts.remove(&path).map(|text| (number, Read { path, text, file }))).collect();
        Ok(Looked { found: Synced { problems, complete }, unread, files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file without a title, and a rule for git that says nothing, add no
    /// line of their own.
    #[test]
    fn a_task_without_a_title_and_a_blank_git_rule_add_nothing() {
        let file = taskfile::TaskFile::parse("---\ntask: 5\n---\n\n## Brief\n\nDo it.\n").unwrap();
        assert_eq!(launch_text(5, &file, Some("  \n")), "Task 5\n\nDo it.");
        assert_eq!(launch_text(5, &file, None), "Task 5\n\nDo it.");
    }

    /// A credential the scanner knows in the file is not in the launch text
    /// either: the quotes around a title or a source are what it was known by,
    /// and they are gone there.
    #[test]
    fn a_credential_known_by_its_quotes_is_not_launched() {
        const VALUE: &str = "canary-value-0001";
        for (title, source) in [
            (format!("\"Authorization: Bearer {VALUE}\""), "an issue".to_string()),
            ("Fix it".into(), format!("'Authorization: Basic {VALUE}'")),
            (format!("\"password: {VALUE}\""), "an issue".into()),
            ("Fix it".into(), format!("'password: {VALUE}'")),
            ("Fix it".into(), format!("\"curl -H 'X-Api-Key: {VALUE}'\"")),
            // Unquoted there: a label is all that stands before it.
            (format!("password: {VALUE}"), "an issue".into()),
        ] {
            let written = format!("---\ntask: 5\ntitle: {title}\nsource: {source}\n---\n\n## Brief\n\nDo it.\n\n## Decisions\n\nNone yet.\n");
            let file = taskfile::TaskFile::parse(&written).unwrap();
            let text = launch_text(5, &file, None);
            assert!(!text.contains(VALUE), "{written}{text}");
            assert!(text.contains("[redacted: ") && text.ends_with("\n\nDo it.\n\nDecisions so far:\nNone yet."), "{text}");
        }
    }

    /// What was taken out of the whole before is taken out still, wherever it
    /// stands, also where taking it out leaves another file than it was.
    #[test]
    fn a_credential_in_a_section_is_taken_out_as_before() {
        const VALUE: &str = "canary-value-0001";
        let key = |inside: &str| format!("-----BEGIN {kind}-----\nMIIcanary\n{inside}-----END {kind}-----", kind = "RSA PRIVATE KEY");
        for (brief, decisions) in [
            (format!("Use it.\nCANARY_DB_PASSWORD={VALUE}"), "None yet.".to_string()),
            ("Use it.".into(), format!("password: {VALUE}")),
            (key(VALUE), "None yet.".into()),
            // Its end stands in the next section: the heading between them goes with it.
            (key(&format!("{VALUE}\n\n## Decisions\n\n")), "None yet.".into()),
        ] {
            let file = taskfile::TaskFile::parse(&format!("---\ntask: 5\ntitle: Fix it\n---\n\n## Brief\n\n{brief}\n\n## Decisions\n\n{decisions}\n")).unwrap();
            let text = launch_text(5, &file, None);
            assert!(!text.contains(VALUE) && text.contains("[redacted: ") && text.starts_with("Task 5: Fix it\n\n"), "{text}");
        }
    }
}
