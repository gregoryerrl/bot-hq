//! The native area's task list against a real bridge, storage and library
//! folder, as `native_library_test` has them: the task files are read through
//! the library, and the rows are the area's own database.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bot_hq::native::db::NativeDb;
use bot_hq::native::library::{self, Library, Seen, Writer};
use bot_hq::native::runner::Actor;
use bot_hq::native::tasks::{AtLaunch, FileRead, Files, Logged, Marked, Revised, Revision, Synced, Tasks};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;
use futures::future::BoxFuture;

const PROJECT: &str = "pilot";

/// Something a test wants done just before a write reaches the library. One
/// that gives a refusal back keeps that write from being made.
type Step = Box<dyn FnOnce() -> Option<anyhow::Error> + Send>;

/// The project's real library, as the task list is given it: with what a
/// test wants to happen meanwhile, and a count of the writes asked for.
struct Meanwhile {
    library: Library,
    /// Each waiting step is taken by one write, in order.
    before_a_write: Mutex<VecDeque<Step>>,
    writes: AtomicUsize,
    /// How many files the task list has asked the library to read.
    reads: AtomicUsize,
    listing_fails: AtomicBool,
    /// A file that is listed, and is not there when it is read.
    vanishing: Mutex<Option<String>>,
}

impl Files for Meanwhile {
    fn list<'a>(&'a self, project: &'a str, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            anyhow::ensure!(!self.listing_fails.load(Ordering::SeqCst), "the folder cannot be listed today");
            self.library.list(project, dir).await
        })
    }

    fn read<'a>(&'a self, project: &'a str, rel: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.vanishing.lock().unwrap().as_deref() == Some(rel) {
                return Ok(None);
            }
            self.library.read(project, rel).await
        })
    }

    fn write<'a>(&'a self, project: &'a str, rel: &'a str, content: &'a str, seen: Seen<'a>, by: Writer) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            self.writes.fetch_add(1, Ordering::SeqCst);
            let step = self.before_a_write.lock().unwrap().pop_front();
            if let Some(refusal) = step.and_then(|step| step()) {
                return Err(refusal);
            }
            self.library.write(project, rel, content, seen, by).await
        })
    }
}

struct Fixture {
    tasks: Tasks,
    files: Arc<Meanwhile>,
    db: NativeDb,
    storage: Storage,
    dir: tempfile::TempDir,
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").arg("-C").arg(repo).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let library_root = dir.path().join("library");
    fs::create_dir_all(library_root.join("projects").join(PROJECT)).unwrap();
    git(&library_root, &["init", "-q"]);
    git(&library_root, &["config", "user.email", "test@example.invalid"]);
    git(&library_root, &["config", "user.name", "test"]);
    let bridge = SignalingBridge::with_policy(ViolationsLog::new(dir.path()), dir.path().to_path_buf());
    let storage = Storage::memory().await.unwrap();
    storage.upsert_project(PROJECT, PROJECT, None, None, None).await.unwrap();
    bridge.set_storage(storage.clone()).await;
    let db = NativeDb::memory().await.unwrap();
    let files = Arc::new(Meanwhile { library: Library::new(bridge), before_a_write: Mutex::default(), writes: AtomicUsize::new(0), reads: AtomicUsize::new(0), listing_fails: AtomicBool::new(false), vanishing: Mutex::default() });
    Fixture { tasks: Tasks::new(db.clone(), files.clone()), files, db, storage, dir }
}

/// A task file as its author writes it.
fn file(number: i64, title: &str) -> String {
    format!("---\ntask: {number}\ntitle: {title}\n---\n\n## Brief\n\nDo {title}.\n")
}

impl Fixture {
    fn folder(&self) -> PathBuf {
        self.dir.path().join("library/projects").join(PROJECT).join("tasks")
    }

    /// The user, or the Driver, puts a file under `tasks/`.
    fn put(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::create_dir_all(self.folder()).unwrap();
        fs::write(self.folder().join(name), text).unwrap();
    }

    fn take_away(&self, name: &str) {
        fs::remove_file(self.folder().join(name)).unwrap();
    }

    async fn look(&self) -> Synced {
        self.tasks.sync(PROJECT).await.unwrap()
    }

    fn on_disk(&self, name: &str) -> String {
        fs::read_to_string(self.folder().join(name)).unwrap()
    }

    /// Just before the next write reaches the library, this happens. A
    /// second call is for the write after that.
    fn before_the_next_write(&self, step: impl FnOnce() -> Option<anyhow::Error> + Send + 'static) {
        self.files.before_a_write.lock().unwrap().push_back(Box::new(step));
    }

    /// How many writes the task list has asked the library for.
    fn writes(&self) -> usize {
        self.files.writes.load(Ordering::SeqCst)
    }

    /// How many reads of a file the task list has asked the library for.
    fn reads(&self) -> usize {
        self.files.reads.load(Ordering::SeqCst)
    }

    /// The status of task `number`, and who gave it.
    async fn status(&self, number: i64) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, status_by FROM tasks WHERE project = ? AND number = ?").bind(PROJECT).bind(number).fetch_one(self.db.pool()).await.unwrap()
    }

    /// The newest commit of the library's history.
    fn last_snapshot(&self) -> String {
        git(&self.dir.path().join("library"), &["log", "-1", "--format=%s"])
    }

    /// The row's id of task `number`.
    async fn id(&self, number: i64) -> i64 {
        sqlx::query_scalar("SELECT id FROM tasks WHERE project = ? AND number = ?").bind(PROJECT).bind(number).fetch_one(self.db.pool()).await.unwrap()
    }

    /// What task `number` would be started with now.
    async fn at_launch(&self, number: i64) -> AtLaunch {
        self.tasks.brief_at_launch(self.id(number).await).await.unwrap()
    }

    /// From now on the library's index takes no row: a write is saved, and
    /// then reported as not indexed.
    async fn the_index_takes_nothing(&self) {
        for change in ["INSERT", "UPDATE"] {
            let trigger = format!("CREATE TRIGGER no_index_{change} BEFORE {change} ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END");
            sqlx::query(&trigger).execute(self.storage.pool()).await.unwrap();
        }
    }

    /// The names of the files under `tasks/`, in order.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.folder()).map(|dir| dir.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        names.sort();
        names
    }

    /// Every row: `number status title @ file (problem)`.
    async fn rows(&self) -> Vec<String> {
        let rows: Vec<(i64, String, String, String, Option<String>)> =
            sqlx::query_as("SELECT number, status, title, file_path, problem FROM tasks WHERE project = ? ORDER BY number").bind(PROJECT).fetch_all(self.db.pool()).await.unwrap();
        rows.into_iter()
            .map(|(number, status, title, path, problem)| match problem {
                Some(problem) => format!("{number} {status} {title} @ {path} ({})", problem.split(':').next().unwrap()),
                None => format!("{number} {status} {title} @ {path}"),
            })
            .collect()
    }
}

/// A file under `tasks/` is a task by being there: its row is made as an
/// idea. Looking again changes no status; a renamed or retitled file is
/// still its task.
#[tokio::test]
async fn a_task_file_becomes_a_task_and_a_look_never_changes_its_status() {
    let f = fixture().await;
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true }, "a project with no tasks folder");
    assert_eq!(f.rows().await, [] as [String; 0]);
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.put("notes.txt", "not a task file's name, and not looked at");
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true });
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-export.md", "2 idea Speed up the login @ tasks/002-login.md"]);
    // The user agrees task 1; then its file is renamed and retitled.
    sqlx::query("UPDATE tasks SET status = 'agreed', status_by = 'user' WHERE number = 1").execute(f.db.pool()).await.unwrap();
    f.take_away("001-export.md");
    f.put("001-export-as-csv.md", file(1, "Export as CSV"));
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true });
    assert_eq!(f.rows().await, ["1 agreed Export as CSV @ tasks/001-export-as-csv.md", "2 idea Speed up the login @ tasks/002-login.md"], "a look reset a status, or lost a renamed task");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks").fetch_one(f.db.pool()).await.unwrap(), 2);
}

/// A number that two files carry belongs to neither: its row says so, and
/// keeps what it was. When one of the files is gone, the other is the task
/// again. A file that is no task file is named, and a task whose file no
/// longer reads as one says that.
#[tokio::test]
async fn a_number_two_files_carry_and_a_file_that_is_no_task_file_are_problems() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.look().await;
    sqlx::query("UPDATE tasks SET status = 'agreed' WHERE number = 1").execute(f.db.pool()).await.unwrap();
    f.put("001-copy.md", file(1, "A copy"));
    f.put("003-new.md", file(3, "A third"));
    f.put("003-new-too.md", file(3, "A third, twice"));
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true });
    assert_eq!(f.rows().await, ["1 agreed Fix the export button @ tasks/001-export.md (two files carry task 1)", "3 idea A third, twice @ tasks/003-new-too.md (two files carry task 3)"], "a new number that two files carry is shown by the first of them in path order");
    f.take_away("001-copy.md");
    f.take_away("003-new-too.md");
    f.look().await;
    assert_eq!(f.rows().await, ["1 agreed Fix the export button @ tasks/001-export.md", "3 idea A third @ tasks/003-new.md"]);
    // The file of task 1 is broken; and a stray file that never was one.
    f.put("001-export.md", "no front matter here\n");
    f.put("zzz.md", "# notes\n");
    let found = f.look().await;
    assert!(found.complete);
    assert_eq!(found.problems.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(), ["tasks/001-export.md", "tasks/zzz.md"], "{found:?}");
    assert_eq!(f.rows().await, ["1 agreed Fix the export button @ tasks/001-export.md (its file is not a task file)", "3 idea A third @ tasks/003-new.md"]);
}

/// Only a whole look says that a file is gone. After one that could not
/// read a file, no row is said to have lost its file and no problem is
/// cleared: the file that was missed may be the one.
#[tokio::test]
async fn only_a_whole_look_says_that_a_file_is_gone() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.put("002-copy.md", file(2, "A copy"));
    f.look().await;
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-export.md", "2 idea A copy @ tasks/002-copy.md (two files carry task 2)"]);
    // Task 1's file is taken away, and so is one of the two of task 2; and a file cannot be read.
    f.take_away("001-export.md");
    f.take_away("002-copy.md");
    f.put("009-unreadable.md", [0xff, 0xfe, 0x00, 0xff]);
    let found = f.look().await;
    assert!(!found.complete, "{found:?}");
    assert_eq!(found.problems.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(), ["tasks/009-unreadable.md"]);
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-export.md", "2 idea Speed up the login @ tasks/002-login.md (two files carry task 2)"], "a look that missed a file said what only a whole look can say");
    // The file that could not be read is gone: now the look is whole.
    f.take_away("009-unreadable.md");
    assert!(f.look().await.complete);
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-export.md (its file is gone)", "2 idea Speed up the login @ tasks/002-login.md"]);
    // And when its file is back, so is the task.
    f.put("001-again.md", file(1, "Fix the export button"));
    f.look().await;
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-again.md", "2 idea Speed up the login @ tasks/002-login.md"]);
}

/// A new task gets the next number above every one a file or a row carries,
/// after a look of its own; its file in the library; and its row as an idea.
/// Two made at once get two numbers. And none is made while a file cannot
/// be read: which numbers are taken cannot be told then.
#[tokio::test]
async fn a_new_task_gets_a_number_nobody_has_and_its_file_and_its_row() {
    let f = fixture().await;
    f.put("004-old.md", file(4, "An old one"));
    f.look().await;
    f.take_away("004-old.md");
    f.put("006-other.md", file(6, "Another"));
    // Number 4 is a row's (its file is gone); number 6 a file's that no look has seen yet.
    let made = f.tasks.create(PROJECT, "Fix the export button", Some("issue 431"), "Make it download a CSV.", Actor::User).await.unwrap();
    assert_eq!((made.number, made.path.as_str()), (7, "tasks/007-fix-the-export-button.md"));
    let on_disk = f.on_disk("007-fix-the-export-button.md");
    assert!(on_disk.contains("task: 7") && on_disk.contains("title: Fix the export button") && on_disk.contains("source: issue 431") && on_disk.contains("Make it download a CSV."), "{on_disk}");
    assert!(f.rows().await.contains(&"7 idea Fix the export button @ tasks/007-fix-the-export-button.md".to_string()), "{:?}", f.rows().await);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT id FROM tasks WHERE number = 7").fetch_one(f.db.pool()).await.unwrap(), made.task);
    assert!(f.last_snapshot().contains("native-planner"), "{}", f.last_snapshot());
    // Two at once.
    let (a, b) = tokio::join!(f.tasks.create(PROJECT, "One", None, "Do one.", Actor::User), f.tasks.create(PROJECT, "Two", None, "Do two.", Actor::User));
    let mut numbers = [a.unwrap().number, b.unwrap().number];
    numbers.sort();
    assert_eq!(numbers, [8, 9], "two tasks made at once shared a number");
    // The Driver makes one: the library's history says whose it is.
    let made = f.tasks.create(PROJECT, "By the Driver", None, "Do it.", Actor::Driver).await.unwrap();
    assert_eq!(made.number, 10);
    assert!(f.last_snapshot().contains("native-driver"), "{}", f.last_snapshot());
    // A file cannot be read: no task is made.
    f.put("011-unreadable.md", [0xff, 0xfe, 0x00, 0xff]);
    let before = (f.rows().await, f.names());
    let refused = f.tasks.create(PROJECT, "Three", None, "Do three.", Actor::User).await.expect_err("a task was made while a file could not be read");
    assert!(format!("{refused:#}").contains("011-unreadable.md"), "{refused:#}");
    assert_eq!((f.rows().await, f.names()), before);
}

/// A new task's row holds what its file holds, so the next look changes
/// nothing. A task without a title is not made.
#[tokio::test]
async fn a_new_tasks_row_is_as_its_file_has_it() {
    let f = fixture().await;
    f.tasks.create(PROJECT, "  Fix   the\nexport button ", None, "", Actor::User).await.unwrap();
    let made = f.rows().await;
    assert_eq!(made, ["1 idea Fix the export button @ tasks/001-fix-the-export-button.md"]);
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true });
    assert_eq!(f.rows().await, made, "the first look after a task was made changed its row");
    let refused = f.tasks.create(PROJECT, " \n ", None, "Do it.", Actor::User).await.expect_err("a task without a title was made");
    assert!(format!("{refused:#}").contains("title"), "{refused:#}");
    assert_eq!((f.rows().await, f.names()), (made, vec!["001-fix-the-export-button.md".to_string()]));
}

/// A task whose file was saved has its row, also when the library's index
/// could not follow: what the library said of that is passed on.
#[tokio::test]
async fn a_task_whose_file_was_saved_has_its_row_whatever_the_index_did() {
    let f = fixture().await;
    f.the_index_takes_nothing().await;
    let made = f.tasks.create(PROJECT, "Fix the export button", None, "Make it download a CSV.", Actor::User).await.expect("a task whose file was saved was reported as not made");
    assert!(made.said.contains("NOT indexed"), "{}", made.said);
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-fix-the-export-button.md"]);
    assert_eq!(f.names(), ["001-fix-the-export-button.md"]);
}

/// A task is started from its file as it is at that moment, found by its
/// number: with its title, where it came from, its brief, the decisions so
/// far, and the project's rule for git when it has one.
#[tokio::test]
async fn a_task_is_started_from_its_file_as_it_is_now() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.look().await;
    assert_eq!(f.at_launch(2).await, AtLaunch::Brief("Task 2: Speed up the login\n\nDo Speed up the login.".into()));
    // Since the last look the file of task 1 was renamed and rewritten.
    f.take_away("001-export.md");
    f.put(
        "001-export-as-csv.md",
        "---\ntask: 1\ntitle: Export as CSV\nsource: issue 431\n---\n\n## Brief\n\nMake it download a CSV.\n\nDone means: it opens in a spreadsheet.\n\n## Decisions\n\n- Keep the old endpoint.\n\n## Log\n\n- 2026-11-10T09:00Z · you · agreed\n",
    );
    let whole = "Task 1: Export as CSV\nSource: issue 431\n\nMake it download a CSV.\n\nDone means: it opens in a spreadsheet.\n\nDecisions so far:\n- Keep the old endpoint.";
    assert_eq!(f.at_launch(1).await, AtLaunch::Brief(whole.into()));
    assert_eq!(f.rows().await[0], "1 idea Export as CSV @ tasks/001-export-as-csv.md", "the look before a start is written down like any other");
    // The project has a rule for git: every task is started with it.
    sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, git_rule, created_at) VALUES (?, '/repo', '/checkout', 'remote', ?, '2026-11-10T00:00:00Z')")
        .bind(PROJECT)
        .bind("  push only this task's own branch; never merge. \n")
        .execute(f.db.pool())
        .await
        .unwrap();
    assert_eq!(f.at_launch(1).await, AtLaunch::Brief(format!("{whole}\n\nGit rule for this project: push only this task's own branch; never merge.")));
    assert_eq!(f.at_launch(2).await, AtLaunch::Brief("Task 2: Speed up the login\n\nDo Speed up the login.\n\nGit rule for this project: push only this task's own branch; never merge.".into()));
    assert!(f.tasks.brief_at_launch(999).await.is_err(), "a task that is not there has a brief");
}

/// A task is not started from a file that is not certainly its own, nor
/// with nothing to do: each refusal says why, in the runner's own words
/// where it has them.
#[tokio::test]
async fn a_task_is_not_started_from_a_file_that_is_not_certainly_its_own() {
    let word = |at: AtLaunch| match at {
        AtLaunch::Refused(code, why) => (code, why),
        AtLaunch::Brief(text) => panic!("it would be started with: {text}"),
    };
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.put("003-empty.md", "---\ntask: 3\ntitle: Nothing yet\n---\n\n## Brief\n\n## Log\n");
    f.look().await;
    // Nothing to do.
    let (code, why) = word(f.at_launch(3).await);
    assert_eq!(code, "no_brief");
    assert!(why.contains("task 3") && why.contains("tasks/003-empty.md"), "{why}");
    // A second file with task 1's number has appeared since the last look.
    f.put("001-copy.md", file(1, "A copy"));
    let (code, why) = word(f.at_launch(1).await);
    assert_eq!(code, "task_problem");
    assert!(why.contains("two files carry task 1") && why.contains("tasks/001-copy.md") && why.contains("tasks/001-export.md"), "{why}");
    // Both are gone.
    f.take_away("001-copy.md");
    f.take_away("001-export.md");
    let (code, why) = word(f.at_launch(1).await);
    assert_eq!((code, why.as_str()), ("task_problem", "its file is gone: it was tasks/001-export.md"));
    // Task 2's own file reads well, and another file cannot be read: it may carry the same number.
    assert!(matches!(f.at_launch(2).await, AtLaunch::Brief(_)));
    f.put("009-unreadable.md", [0xff, 0xfe, 0x00, 0xff]);
    let (code, why) = word(f.at_launch(2).await);
    assert_eq!(code, "task_files_unread");
    assert!(why.contains("task 2") && why.contains("tasks/009-unreadable.md"), "{why}");
}

/// The one line a log holds for `who` and `what`, with its time left out.
fn line_for(who: &str, what: &str) -> String {
    format!("Z · {who} · {what}\n")
}

/// A status is the row's: who gave it is kept with it, and a line for it
/// goes into the task's log, with nothing else in the file touched. Saying
/// what a task is already changes nothing. `running` is not given by hand.
#[tokio::test]
async fn a_status_is_the_rows_and_is_noted_in_the_tasks_log() {
    let f = fixture().await;
    let text = file(1, "Fix the export button");
    f.put("001-export.md", &text);
    f.look().await;
    let task = f.id(1).await;

    let marked = f.tasks.set_status(task, "agreed", Actor::User).await.unwrap();
    assert_eq!(marked.status, "agreed");
    assert!(matches!(&marked.logged, Some(Logged::Written(said)) if said.contains("replaced")), "{marked:?}");
    assert_eq!(f.status(1).await, ("agreed".to_string(), Some("user".to_string())));
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT status_at IS NOT NULL FROM tasks WHERE id = ?").bind(task).fetch_one(f.db.pool()).await.unwrap(), 1);
    let agreed = f.on_disk("001-export.md");
    let line = agreed.strip_prefix(&format!("{text}\n## Log\n\n")).unwrap_or_else(|| panic!("what was in the file was not kept as it was: {agreed}"));
    assert!(line.starts_with("- 2") && line.ends_with(&line_for("you", "agreed")) && line.len() == "- 2026-11-10T09:00Z · you · agreed\n".len(), "{line}");

    // It is agreed already: nothing changes, whoever says it.
    assert_eq!(f.tasks.set_status(task, "agreed", Actor::Driver).await.unwrap(), Marked { status: "agreed".into(), logged: None, unarchived: false, session: None });
    assert_eq!((f.status(1).await.1, f.on_disk("001-export.md"), f.writes()), (Some("user".to_string()), agreed.clone(), 1));

    // The Driver says it is done: its word, in the row, in the log, and in the library's history.
    let marked = f.tasks.set_status(task, "done", Actor::Driver).await.unwrap();
    assert!(matches!(&marked.logged, Some(Logged::Written(_))) && marked.status == "done", "{marked:?}");
    assert_eq!(f.status(1).await, ("done".to_string(), Some("driver".to_string())));
    let done = f.on_disk("001-export.md");
    let line = done.strip_prefix(&agreed).unwrap_or_else(|| panic!("{done}"));
    assert!(line.starts_with("- 2") && line.ends_with(&line_for("driver", "done")) && line.lines().count() == 1, "{line}");
    assert!(f.last_snapshot().contains("native-driver"), "{}", f.last_snapshot());

    // And back.
    f.tasks.set_status(task, "idea", Actor::User).await.unwrap();
    assert!(f.on_disk("001-export.md").ends_with(&line_for("you", "back to an idea")), "{}", f.on_disk("001-export.md"));
    assert!(f.last_snapshot().contains("native-planner"), "{}", f.last_snapshot());

    // What cannot be said.
    let before = (f.status(1).await, f.on_disk("001-export.md"), f.writes());
    let refused = f.tasks.set_status(task, "running", Actor::User).await.expect_err("a task was marked as running by hand");
    assert!(format!("{refused:#}").contains("start"), "{refused:#}");
    let refused = f.tasks.set_status(task, "finished", Actor::User).await.expect_err("a status nobody knows was written");
    assert!(format!("{refused:#}").contains("`finished` is no status of a task"), "{refused:#}");
    assert!(f.tasks.set_status(999, "done", Actor::User).await.is_err(), "a task that is not there was marked");
    assert_eq!((f.status(1).await, f.on_disk("001-export.md"), f.writes()), before);
}

/// A log line joins the file as it is when the line is written: what
/// somebody changed meanwhile is kept, and the line is there once.
#[tokio::test]
async fn a_log_line_joins_the_file_as_it_is_when_it_is_written() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.look().await;
    let edited = "---\ntask: 1\ntitle: Fix the export button\n---\n\n## Brief\n\nMake it download a CSV, not a PDF.\n";
    let path = f.folder().join("001-export.md");
    f.before_the_next_write(move || {
        fs::write(&path, edited).unwrap();
        None
    });
    let marked = f.tasks.set_status(f.id(1).await, "agreed", Actor::User).await.unwrap();
    assert!(matches!(marked.logged, Some(Logged::Written(_))), "{marked:?}");
    let now = f.on_disk("001-export.md");
    assert!(now.starts_with(edited), "what was changed meanwhile was lost: {now}");
    assert!(now.ends_with(&line_for("you", "agreed")) && now.matches(" · you · agreed").count() == 1, "{now}");
    assert_eq!(f.writes(), 2, "one write that the library refused, and one made from a fresh reading");
}

/// A log line goes only into the file that is the task's when the line is
/// written. A file that has become another task's gets nothing; a file that
/// was renamed is followed; and a file that keeps changing is given up
/// after the second try. The status holds each time.
#[tokio::test]
async fn a_log_line_goes_only_into_the_file_that_is_the_tasks_at_that_moment() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.put("003-search.md", file(3, "Search by name"));
    f.look().await;

    // The file of task 1 is replaced by another task's.
    let (path, other) = (f.folder().join("001-export.md"), file(7, "Another task"));
    let put = other.clone();
    f.before_the_next_write(move || {
        fs::write(&path, &put).unwrap();
        None
    });
    let marked = f.tasks.set_status(f.id(1).await, "agreed", Actor::User).await.unwrap();
    assert_eq!(marked, Marked { status: "agreed".into(), logged: Some(Logged::NotWritten("its file is gone: it was tasks/001-export.md".into())), unarchived: false, session: None });
    assert_eq!(f.on_disk("001-export.md"), other, "a line for task 1 was written into the file of task 7");
    assert_eq!((f.status(1).await.0.as_str(), f.writes()), ("agreed", 1));

    // The file of task 2 is renamed.
    let (from, to) = (f.folder().join("002-login.md"), f.folder().join("002-sign-in.md"));
    f.before_the_next_write(move || {
        fs::rename(&from, &to).unwrap();
        None
    });
    let marked = f.tasks.set_status(f.id(2).await, "agreed", Actor::User).await.unwrap();
    assert!(matches!(marked.logged, Some(Logged::Written(_))), "{marked:?}");
    assert!(f.on_disk("002-sign-in.md").ends_with(&line_for("you", "agreed")) && !f.folder().join("002-login.md").exists(), "{:?}", f.names());
    assert_eq!(f.writes(), 3);

    // The file of task 3 changes before each of the two tries.
    for round in ["once", "twice"] {
        let path = f.folder().join("003-search.md");
        f.before_the_next_write(move || {
            fs::write(&path, file(3, round)).unwrap();
            None
        });
    }
    let marked = f.tasks.set_status(f.id(3).await, "agreed", Actor::User).await.unwrap();
    assert!(matches!(&marked.logged, Some(Logged::NotWritten(why)) if why.contains("write conflict")), "{marked:?}");
    assert_eq!((f.on_disk("003-search.md"), f.status(3).await.0.as_str(), f.writes()), (file(3, "twice"), "agreed", 5), "a third try was made, or the file was written over");
}

/// A status holds when its line cannot be written, and why is said. A
/// write the library refuses for a reason of its own is not tried again;
/// and one that it saved is a line that was written, once.
#[tokio::test]
async fn a_status_holds_when_its_line_cannot_be_written() {
    let not_written = |marked: &Marked| match &marked.logged {
        Some(Logged::NotWritten(why)) => why.clone(),
        other => panic!("{other:?}"),
    };
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.look().await;
    let (one, two) = (f.id(1).await, f.id(2).await);

    // The task's own file cannot be read.
    f.put("001-export.md", [0xff, 0xfe, 0x00, 0xff]);
    let marked = f.tasks.set_status(one, "agreed", Actor::User).await.unwrap();
    let why = not_written(&marked);
    assert!(why.contains("task 1") && why.contains("tasks/001-export.md"), "{why}");
    assert_eq!((f.status(1).await.0.as_str(), f.writes()), ("agreed", 0));

    // Two files carry its number.
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("001-copy.md", file(1, "A copy"));
    let marked = f.tasks.set_status(one, "done", Actor::Driver).await.unwrap();
    assert!(not_written(&marked).starts_with("two files carry task 1"), "{marked:?}");
    assert_eq!((f.status(1).await.0.as_str(), f.writes()), ("done", 0));
    f.take_away("001-copy.md");

    // The library refuses the write for a reason of its own.
    f.before_the_next_write(|| Some(anyhow::anyhow!("the library is closed for the day")));
    let marked = f.tasks.set_status(one, "dropped", Actor::User).await.unwrap();
    assert!(not_written(&marked).contains("closed for the day"), "{marked:?}");
    assert_eq!((f.status(1).await.0.as_str(), f.writes(), f.on_disk("001-export.md")), ("dropped", 1, file(1, "Fix the export button")));

    // The task files cannot be listed.
    f.files.listing_fails.store(true, Ordering::SeqCst);
    let marked = f.tasks.set_status(two, "agreed", Actor::User).await.unwrap();
    assert!(not_written(&marked).contains("cannot be listed today"), "{marked:?}");
    assert_eq!((f.status(2).await.0.as_str(), f.writes()), ("agreed", 1));
    f.files.listing_fails.store(false, Ordering::SeqCst);

    // The library saves the line, and its index cannot follow.
    f.the_index_takes_nothing().await;
    let marked = f.tasks.set_status(two, "done", Actor::User).await.unwrap();
    assert!(matches!(&marked.logged, Some(Logged::Written(said)) if said.contains("NOT indexed")), "{marked:?}");
    assert_eq!((f.on_disk("002-login.md").matches(" · you · done").count(), f.writes()), (1, 2), "a line that was saved was written again, or not counted as written");
}

/// Anything can be noted in a task's log, by either of the two: the row is
/// not touched.
#[tokio::test]
async fn anything_can_be_noted_in_a_tasks_log() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.look().await;
    let task = f.id(1).await;
    let logged = f.tasks.log(task, Actor::Driver, "started").await.unwrap();
    assert!(matches!(logged, Logged::Written(_)), "{logged:?}");
    assert!(f.on_disk("001-export.md").ends_with(&line_for("driver", "started")), "{}", f.on_disk("001-export.md"));
    assert_eq!(f.status(1).await, ("idea".to_string(), None));
    assert!(f.tasks.log(999, Actor::User, "started").await.is_err(), "a task that is not there has a log");
}

/// A file that was listed and is not there when it is read was missed, like
/// one that cannot be read: the look is not whole. And a folder that cannot
/// be listed is an error that changes nothing.
#[tokio::test]
async fn a_file_that_went_missing_while_it_was_looked_for_was_not_read() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("002-login.md", file(2, "Speed up the login"));
    f.look().await;
    let rows = f.rows().await;
    *f.files.vanishing.lock().unwrap() = Some("tasks/002-login.md".into());
    let found = f.look().await;
    assert!(!found.complete, "{found:?}");
    assert_eq!(found.problems.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(), ["tasks/002-login.md"]);
    assert_eq!(f.rows().await, rows, "a file that was not read was said to be gone");
    *f.files.vanishing.lock().unwrap() = None;

    f.files.listing_fails.store(true, Ordering::SeqCst);
    f.take_away("002-login.md");
    let failed = f.tasks.sync(PROJECT).await.expect_err("a look that could not list the folder said what it found");
    assert!(format!("{failed:#}").contains("cannot be listed today"), "{failed:#}");
    assert!(f.tasks.create(PROJECT, "Three", None, "Do three.", Actor::User).await.is_err(), "a task was made without a look");
    assert!(f.tasks.brief_at_launch(f.id(1).await).await.is_err(), "a task had a brief to start from without a look");
    assert_eq!((f.rows().await, f.names()), (rows, vec!["001-export.md".to_string()]));
}

/// When no number is left above the highest one a task has, a new task is
/// refused: nothing is made, and the refusal names the task that holds it.
/// Giving that task's file another number frees nothing, because the number
/// stays with the task's record; a file with a free number can still be
/// added by hand. The refusal says both.
#[tokio::test]
async fn no_task_is_made_when_no_number_is_left() {
    let f = fixture().await;
    f.put("last.md", file(i64::MAX, "The last one"));
    let refused = f.tasks.create(PROJECT, "One more", None, "Do it.", Actor::User).await.expect_err("a task was made with a number that there is not");
    let said = format!("{refused:#}");
    assert!(said.contains(&format!("task {} (tasks/last.md)", i64::MAX)), "{said}");
    assert!(!said.contains("smaller number") && said.contains("keeps it also when its file gets another number") && said.contains("can still be added by hand"), "{said}");
    assert_eq!((f.rows().await.len(), f.names()), (1, vec!["last.md".to_string()]));
    // The file gets another number: the record keeps the old one, and the refusal says what became of its file.
    f.put("last.md", file(3, "The last one"));
    let refused = f.tasks.create(PROJECT, "One more", None, "Do it.", Actor::User).await.expect_err("a number was taken twice");
    let said = format!("{refused:#}");
    assert!(said.contains(&format!("task {} (its file is gone: it was tasks/last.md)", i64::MAX)), "{said}");
    // By hand, under a free number.
    f.put("004-by-hand.md", file(4, "By hand"));
    f.look().await;
    assert_eq!(f.rows().await[..2], ["3 idea The last one @ tasks/last.md", "4 idea By hand @ tasks/004-by-hand.md"]);
}

/// A new task whose file was saved and whose row could not be written is
/// not lost, and is not to be made a second time: the refusal says where
/// its file is, and the next look makes its row.
#[tokio::test]
async fn a_new_task_whose_row_could_not_be_written_is_made_by_the_next_look() {
    let f = fixture().await;
    sqlx::query("CREATE TRIGGER no_row BEFORE INSERT ON tasks WHEN NEW.number = 1 BEGIN SELECT RAISE(ABORT, 'test row unavailable'); END").execute(f.db.pool()).await.unwrap();
    let refused = f.tasks.create(PROJECT, "Fix the export button", None, "Make it download a CSV.", Actor::User).await.expect_err("a task without a row was reported as made");
    let said = format!("{refused:#}");
    assert!(said.contains("task 1") && said.contains("tasks/001-fix-the-export-button.md") && said.contains("test row unavailable"), "{said}");
    assert_eq!((f.rows().await.len(), f.names()), (0, vec!["001-fix-the-export-button.md".to_string()]));
    sqlx::query("DROP TRIGGER no_row").execute(f.db.pool()).await.unwrap();
    f.look().await;
    assert_eq!(f.rows().await, ["1 idea Fix the export button @ tasks/001-fix-the-export-button.md"]);
}

/// A problem on a task stands until a whole look takes it back. While it
/// stands the task gets no log line: of two files that carry its number,
/// the one that can still be read is not thereby the task's.
#[tokio::test]
async fn a_log_line_is_not_written_while_the_tasks_problem_stands() {
    let f = fixture().await;
    f.put("001-export.md", file(1, "Fix the export button"));
    f.put("001-copy.md", file(1, "A copy"));
    f.look().await;
    let task = f.id(1).await;
    // One of the two can no longer be read: the look is not whole, and the problem stays.
    f.put("001-copy.md", [0xff, 0xfe, 0x00, 0xff]);
    let marked = f.tasks.set_status(task, "agreed", Actor::User).await.unwrap();
    assert_eq!(marked.status, "agreed");
    assert!(matches!(&marked.logged, Some(Logged::NotWritten(why)) if why.starts_with("two files carry task 1")), "{marked:?}");
    let logged = f.tasks.log(task, Actor::Driver, "started").await.unwrap();
    assert!(matches!(&logged, Logged::NotWritten(why) if why.starts_with("two files carry task 1")), "{logged:?}");
    assert_eq!((f.on_disk("001-export.md"), f.writes()), (file(1, "Fix the export button"), 0), "the file that could still be read was taken for the task's");
}

/// A task's file is read for its page as it is at that moment, with no look
/// in between. What cannot be shown is said in its place: a file that is
/// gone, one that is no task file, one that carries another task's number.
#[tokio::test]
async fn a_tasks_file_is_read_for_its_page() {
    let f = fixture().await;
    f.put("001-export.md", "---\ntask: 1\ntitle: Fix the export button\nsource: https://example.invalid/issues/7\n---\n\n## Brief\n\nMake it download a CSV.\n\n## Decisions\n\n- CSV, not XLSX.\n\n## Log\n\n- 2026-11-11 10:00 · you · agreed\n");
    f.look().await;
    let task = f.id(1).await;
    let page = FileRead {
        path: "tasks/001-export.md".into(),
        source: Some("https://example.invalid/issues/7".into()),
        brief: "Make it download a CSV.".into(),
        decisions: "- CSV, not XLSX.".into(),
        log: "- 2026-11-11 10:00 · you · agreed".into(),
    };
    assert_eq!(f.tasks.read(task).await.unwrap(), Ok(page.clone()));

    // Changed since the last look: read as it is now. Nothing is looked at again, and nothing written.
    let (rows, writes) = (f.rows().await, f.writes());
    f.put("001-export.md", "---\ntask: 1\ntitle: Mend the export button\n---\n\n## Brief\n\nMake it download a CSV, with a header row.\n");
    let now = f.tasks.read(task).await.unwrap().expect("the file is there");
    assert_eq!((now.brief.as_str(), now.source, now.decisions.as_str(), now.log.as_str()), ("Make it download a CSV, with a header row.", None, "", ""));
    assert_eq!((f.rows().await, f.writes()), (rows, writes), "reading a task's file for its page looked at the files again, or wrote something");

    // No task file any more; another task's file; gone.
    f.put("001-export.md", "Just some notes.\n");
    let why = f.tasks.read(task).await.unwrap().expect_err("a file that is no task file was shown as one");
    assert!(why.contains("tasks/001-export.md") && why.contains("not a task file"), "{why}");
    f.put("001-export.md", file(2, "Another task"));
    let why = f.tasks.read(task).await.unwrap().expect_err("another task's file was shown as this task's");
    assert!(why.contains("carries task 2") && why.contains("task 1"), "{why}");
    f.take_away("001-export.md");
    let why = f.tasks.read(task).await.unwrap().expect_err("a file that is gone was shown");
    assert!(why.contains("is gone") && why.contains("tasks/001-export.md"), "{why}");
    assert!(f.tasks.read(99).await.is_err(), "a task that is not there has a page");
}


/// A task's file as an author with habits of their own writes it: a line in
/// the front matter this app has no name for, text before the first section,
/// and a section it does not know.
const OWN_WAYS: &str = "---\ntask: 1\ntitle: Fix the export button\nowner: someone\n---\n\nA line before any section.\n\n## Brief\n\nMake it download a CSV.\n\n## Notes\n\nkept as they are\n\n## Decisions\n\n- CSV, not XLSX.\n\n## Log\n\n- 2026-11-11T10:00Z · you · agreed\n";

impl Fixture {
    /// The task's file as one read gives it: what was read out of it, and its own text.
    async fn read_whole(&self, task: i64) -> (FileRead, String) {
        self.tasks.read_with_text(task).await.unwrap().expect("the task's file is there")
    }
}

/// A revision replaces whole sections of a task's file, the brief and the
/// decisions, over the text its reviser read, and every other byte stays as
/// it is. The library's history names who made it. Asking for what the file
/// holds already writes nothing, and a revision that names nothing is none.
#[tokio::test]
async fn a_revision_replaces_whole_sections_and_keeps_every_other_byte() {
    let f = fixture().await;
    f.put("001-export.md", OWN_WAYS);
    f.look().await;
    let task = f.id(1).await;
    let (read, text) = f.read_whole(task).await;
    assert_eq!((read.path.as_str(), text.as_str(), read.brief.as_str()), ("tasks/001-export.md", OWN_WAYS, "Make it download a CSV."));
    assert_eq!(f.tasks.read(task).await.unwrap(), Ok(read.clone()), "the page's read and the reviser's read differ");

    let brief = Revision { brief: Some("Make it download a CSV,\nwith a header row."), decisions: None };
    let reads = f.reads();
    let revised = f.tasks.revise(task, &read.path, &text, brief, Actor::Driver).await.unwrap();
    assert!(matches!(&revised, Revised::Saved(said) if !said.is_empty()), "{revised:?}");
    // What the write is compared with is the text its reviser named: the file is read once, by the
    // revision's own look, and not a second time for something newer to compare with.
    assert_eq!(f.reads() - reads, 1, "a revision read the task's file again");
    let with_header = OWN_WAYS.replace("Make it download a CSV.\n", "Make it download a CSV,\nwith a header row.\n");
    assert_eq!(f.on_disk("001-export.md"), with_header, "something other than the brief moved");
    assert!(f.last_snapshot().contains("native-driver"), "{}", f.last_snapshot());
    assert_eq!((f.writes(), f.status(1).await), (1, ("idea".to_string(), None)), "a revision is no word about the task's status");

    // Both sections at once, by the user this time.
    let (read, text) = f.read_whole(task).await;
    let both = Revision { brief: Some("  Export as CSV.  \n"), decisions: Some("- CSV, not XLSX.\n- A header row.") };
    assert!(matches!(f.tasks.revise(task, &read.path, &text, both, Actor::User).await.unwrap(), Revised::Saved(_)));
    let expected = with_header.replace("Make it download a CSV,\nwith a header row.\n", "Export as CSV.\n").replace("- CSV, not XLSX.\n", "- CSV, not XLSX.\n- A header row.\n");
    assert_eq!(f.on_disk("001-export.md"), expected);
    assert!(f.last_snapshot().contains("native-planner"), "{}", f.last_snapshot());

    // What the file holds already is not written again; a revision that names nothing is refused.
    let (read, text) = f.read_whole(task).await;
    assert_eq!(f.tasks.revise(task, &read.path, &text, both, Actor::Driver).await.unwrap(), Revised::Unchanged);
    assert!(f.tasks.revise(task, &read.path, &text, Revision::default(), Actor::Driver).await.is_err(), "a revision that names nothing was made");
    assert!(f.tasks.revise(999, &read.path, &text, both, Actor::Driver).await.is_err(), "a task that is not there was revised");
    assert_eq!((f.writes(), f.on_disk("001-export.md")), (2, expected.clone()));

    // The library's guard against losing more than half of a file is not the Driver's to waive.
    let long = Revision { brief: Some(&"A long brief the user and the Driver agreed on.\n".repeat(40)), decisions: None };
    f.tasks.revise(task, &read.path, &text, long, Actor::User).await.unwrap();
    let (read, text) = f.read_whole(task).await;
    let short = Revision { brief: Some("gone"), decisions: None };
    let refused = f.tasks.revise(task, &read.path, &text, short, Actor::Driver).await.expect_err("the Driver cut a task's file down to a fraction");
    assert!(!library::is_conflict(&refused), "{refused:#}");
    assert_eq!(f.on_disk("001-export.md"), text);
    assert!(matches!(f.tasks.revise(task, &read.path, &text, short, Actor::User).await.unwrap(), Revised::Saved(_)));
}

/// Finding 137c504f, at the task list: a revision is bound to the read it was
/// written from. One read; the user edits the file; a second read sees the
/// edit. The revision written from the first read is refused, whatever the
/// second one saw, and nothing is tried again from a newer text. An edit that
/// lands between the reviser's own look and its write is caught by the
/// library, once.
#[tokio::test]
async fn a_revision_written_from_an_older_read_is_refused_and_not_tried_again() {
    let f = fixture().await;
    f.put("001-export.md", OWN_WAYS);
    f.look().await;
    let task = f.id(1).await;
    let (first, first_text) = f.read_whole(task).await;

    // The user adds a decision by hand.
    let by_hand = OWN_WAYS.replace("- CSV, not XLSX.\n", "- CSV, not XLSX.\n- Semicolons, for the German office.\n");
    f.put("001-export.md", &by_hand);
    // A second read sees it. It need not have reached whoever writes from the first.
    let (second, second_text) = f.read_whole(task).await;
    assert_eq!(second_text, by_hand);

    let late = Revision { brief: None, decisions: Some("- XLSX after all.") };
    let refused = f.tasks.revise(task, &first.path, &first_text, late, Actor::Driver).await.expect_err("a revision from an older read replaced the user's edit");
    assert!(format!("{refused:#}").contains("read the task again"), "{refused:#}");
    assert_eq!((f.on_disk("001-export.md"), f.writes()), (by_hand.clone(), 0), "the user's edit was written over, or a write was asked for");

    // Written from the read that saw the edit, it lands.
    let kept = Revision { brief: None, decisions: Some("- CSV, not XLSX.\n- Semicolons, for the German office.\n- A header row.") };
    assert!(matches!(f.tasks.revise(task, &second.path, &second_text, kept, Actor::Driver).await.unwrap(), Revised::Saved(_)));
    let (third, third_text) = f.read_whole(task).await;
    assert!(third.decisions.ends_with("- A header row.") && third.decisions.contains("German office"), "{third:?}");

    // An edit between the reviser's own look and its write.
    let (path, last_minute) = (f.folder().join("001-export.md"), third_text.replace("Fix the export button", "Mend the export button"));
    let put = last_minute.clone();
    f.before_the_next_write(move || {
        fs::write(&path, &put).unwrap();
        None
    });
    let refused = f.tasks.revise(task, &third.path, &third_text, Revision { brief: Some("Another brief."), decisions: None }, Actor::Driver).await.expect_err("an edit made a moment before the write was written over");
    assert!(library::is_conflict(&refused), "{refused:#}");
    assert_eq!((f.on_disk("001-export.md"), f.writes()), (last_minute, 2), "the edit was written over, or the write was tried a second time");
}

/// A revision is only for the file that is certainly the task's, at the path
/// its reviser read: not after a rename, not while two files carry the
/// task's number, not while a file under `tasks/` cannot be read, and not
/// when the file carries another number now. Nothing is written in any of
/// these, and once things are in order it lands.
#[tokio::test]
async fn a_revision_is_only_for_the_file_that_is_certainly_the_tasks() {
    let f = fixture().await;
    f.put("001-export.md", OWN_WAYS);
    f.put("002-login.md", file(2, "Speed up the login"));
    f.look().await;
    let task = f.id(1).await;
    let (read, text) = f.read_whole(task).await;
    let change = Revision { brief: Some("Another brief."), decisions: None };
    let refusal = |refused: anyhow::Result<Revised>, what: &str| format!("{:#}", refused.expect_err(what));

    // A file under `tasks/` cannot be read: it may carry the task's number.
    f.put("003-broken.md", [0xff, 0xfe, 0x00, 0xff]);
    let said = refusal(f.tasks.revise(task, &read.path, &text, change, Actor::Driver).await, "a task was revised while a file that may be its own could not be read");
    assert!(said.contains("cannot be read") && said.contains("tasks/003-broken.md"), "{said}");
    f.take_away("003-broken.md");

    // Renamed since: the path that was read is no longer the task's file.
    fs::rename(f.folder().join("001-export.md"), f.folder().join("001-csv.md")).unwrap();
    let said = refusal(f.tasks.revise(task, &read.path, &text, change, Actor::Driver).await, "a renamed file was revised under the name it had");
    assert!(said.contains("tasks/001-csv.md") && said.contains("read the task again"), "{said}");
    fs::rename(f.folder().join("001-csv.md"), f.folder().join("001-export.md")).unwrap();

    // Two files carry its number.
    f.put("001-copy.md", OWN_WAYS);
    let said = refusal(f.tasks.revise(task, &read.path, &text, change, Actor::Driver).await, "one of two files with the task's number was revised");
    assert!(said.contains("two files carry task 1"), "{said}");
    f.take_away("001-copy.md");

    // The file carries another task's number now.
    f.put("001-export.md", OWN_WAYS.replace("task: 1", "task: 9"));
    let said = refusal(f.tasks.revise(task, &read.path, &text, change, Actor::Driver).await, "another task's file was revised");
    assert!(said.contains("its file is gone"), "{said}");
    f.put("001-export.md", OWN_WAYS);

    assert_eq!((f.writes(), f.on_disk("001-export.md")), (0, OWN_WAYS.to_string()), "a refused revision wrote something");
    assert!(matches!(f.tasks.revise(task, &read.path, &text, change, Actor::Driver).await.unwrap(), Revised::Saved(_)));
    assert_eq!(f.on_disk("001-export.md"), OWN_WAYS.replace("Make it download a CSV.", "Another brief."));
}

/// A revision of a file that holds something of a credential's shape is
/// refused, whoever asks, and the file stays as it is: its reviser may never
/// have been shown that text. A line for the task's log is written all the
/// same, and the library leaves the text on the line it stood on (the user's
/// pick `0237d531`); one that a new line brings is taken out, as before.
#[tokio::test]
async fn a_revision_is_refused_for_a_file_that_holds_a_credentials_shape() {
    let f = fixture().await;
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let with_token = OWN_WAYS.replace("kept as they are\n", &format!("the deploy key is {token}\n"));
    f.put("001-export.md", &with_token);
    f.look().await;
    let task = f.id(1).await;
    let (read, text) = f.read_whole(task).await;
    assert_eq!(text, with_token);
    for by in [Actor::Driver, Actor::User] {
        let refused = f.tasks.revise(task, &read.path, &text, Revision { brief: Some("Another brief."), decisions: None }, by).await.expect_err("a revision changed a place it did not name");
        let said = format!("{refused:#}");
        assert!(said.contains("credential") && !said.contains(&token[..12]), "{said}");
    }
    assert_eq!((f.on_disk("001-export.md"), f.writes()), (with_token.clone(), 0));
    // A line for the log is written, and only what that line brings is taken out.
    f.tasks.log(task, Actor::User, &format!("noted {token}")).await.unwrap();
    let now = f.on_disk("001-export.md");
    assert!(now.contains(&format!("the deploy key is {token}\n")) && now.contains("noted [redacted: "), "{now}");
    assert_eq!(now.matches(&token).count(), 1, "{now}");
}

/// A session is started without what has a credential's shape in its task's
/// file, although the file keeps it: no status or log line takes it out
/// there. A value that only its key marks is one too.
#[tokio::test]
async fn a_session_is_not_started_with_a_credential_from_its_tasks_file() {
    let f = fixture().await;
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let typed = OWN_WAYS
        .replace("Make it download a CSV.", &format!("Make it download a CSV with {token} from the store."))
        .replace("- CSV, not XLSX.", "- CSV, not XLSX.\n- DB_PASSWORD=correct-horse-battery-staple");
    f.put("001-export.md", &typed);
    f.look().await;
    let task = f.id(1).await;
    f.tasks.set_status(task, "agreed", Actor::User).await.unwrap();
    assert!(f.on_disk("001-export.md").contains(&token), "the file keeps what the user typed");
    let AtLaunch::Brief(text) = f.at_launch(1).await else { panic!("the task is not started") };
    assert!(text.contains("Make it download a CSV with [redacted: ") && text.contains(" from the store.") && text.contains("- CSV, not XLSX."), "{text}");
    assert!(!text.contains(&token) && !text.contains("correct-horse"), "a session is started with a credential");
}

/// A revision that names a section the file does not have adds it, and moves
/// nothing that is there (EYES-2's `61ce0ee5`): the brief it did not name
/// keeps the blanks at its line's end and its blank lines.
#[tokio::test]
async fn a_revision_that_adds_a_missing_section_moves_nothing_that_is_there() {
    let f = fixture().await;
    let bare = "---\ntask: 1\ntitle: Fix the export button\n---\n\n## Brief\n\nMake it download a CSV.  \n\n\n\n## Log\n\n- 2026-11-11T10:00Z · you · agreed\n";
    f.put("001-export.md", bare);
    f.look().await;
    let task = f.id(1).await;
    let (read, text) = f.read_whole(task).await;
    assert_eq!((read.decisions.as_str(), text.as_str()), ("", bare));
    let revised = f.tasks.revise(task, &read.path, &text, Revision { brief: None, decisions: Some("- CSV, not XLSX.") }, Actor::Driver).await.unwrap();
    assert!(matches!(revised, Revised::Saved(_)), "{revised:?}");
    assert_eq!(f.on_disk("001-export.md"), bare.replace("\n\n\n\n## Log", "\n\n\n\n## Decisions\n\n- CSV, not XLSX.\n\n## Log"), "something that was there moved");
}
