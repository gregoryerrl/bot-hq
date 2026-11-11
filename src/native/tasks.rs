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
//! One look, or one change, at a time in a project.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

use crate::native::db::{now, NativeDb};
use crate::native::library::{Library, Seen, Writer};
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

pub struct Tasks {
    db: NativeDb,
    library: Library,
    projects: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Tasks {
    pub fn new(db: NativeDb, library: Library) -> Self {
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
        self.sync_held(project).await
    }

    /// Make a new task: its file in the library, and its row. Its number is
    /// the next one above every number a file or a row of the project
    /// carries. Refused while a file under `tasks/` cannot be read: which
    /// numbers are taken cannot be told then. And refused without a title.
    pub async fn create(&self, project: &str, title: &str, source: Option<&str>, brief: &str) -> Result<Created> {
        anyhow::ensure!(!title.trim().is_empty(), "a task needs a title");
        let _one = self.one_at_a_time(project).await;
        let (found, highest_in_files) = self.sync_looked(project).await?;
        if !found.complete {
            // The files that were missed say so in their reason ("it could not be read", "it was listed …");
            // one that is only no task file does not keep a task from being made.
            let missed: Vec<String> = found.problems.iter().filter(|(_, why)| why.starts_with("it ")).map(|(path, why)| format!("{path}: {why}")).collect();
            anyhow::bail!("which task numbers are taken cannot be told while a file under `{FOLDER}/` cannot be read: {}", missed.join("; "));
        }
        let highest_in_rows: Option<i64> = sqlx::query_scalar("SELECT MAX(number) FROM tasks WHERE project = ?").bind(project).fetch_one(self.db.pool()).await?;
        let number = highest_in_files.max(highest_in_rows.unwrap_or(0)) + 1;
        let path = taskfile::suggested_path(number, title);
        let file = taskfile::TaskFile::new(number, title, source, brief);
        // The file first: one that is saved without its row is found by the next look.
        let said = self.library.write(project, &path, &file.render(), Seen::Nothing, Writer::Planner).await?;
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
            .await?
            .last_insert_rowid();
        Ok(Created { task, number, path, said })
    }

    /// [`Self::sync`], for whoever holds the project already.
    async fn sync_held(&self, project: &str) -> Result<Synced> {
        Ok(self.sync_looked(project).await?.0)
    }

    /// [`Self::sync_held`], and with it the highest number any file carries
    /// (0 when none does), also one that two files carry.
    async fn sync_looked(&self, project: &str) -> Result<(Synced, i64)> {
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
        // Each file's title, from this one reading: nothing is read again once the writing has begun.
        let titles: HashMap<String, String> =
            files.iter().filter_map(|(path, text)| taskfile::TaskFile::parse(text).ok().map(|file| (path.clone(), file.title().to_string()))).collect();
        let found = taskfile::index(files);
        // The files that are no task files, by path: a row that points at one says so.
        let broken: BTreeMap<&str, &str> = found.problems.iter().map(|(path, why)| (path.as_str(), why.as_str())).collect();

        let at = now();
        let mut writing = self.db.pool().begin().await?;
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
            let title = titles.get(&paths[0]).cloned().unwrap_or_default();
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
        problems.extend(unread);
        problems.sort();
        let highest = found.tasks.keys().chain(found.claimed_twice.keys()).copied().max().unwrap_or(0);
        Ok((Synced { problems, complete }, highest))
    }
}
