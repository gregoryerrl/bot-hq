//! The native area's task list against a real bridge, storage and library
//! folder, as `native_library_test` has them: the task files are read through
//! the library, and the rows are the area's own database.

use std::fs;
use std::path::{Path, PathBuf};

use bot_hq::native::db::NativeDb;
use bot_hq::native::library::Library;
use bot_hq::native::tasks::{AtLaunch, Synced, Tasks};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;

const PROJECT: &str = "pilot";

struct Fixture {
    tasks: Tasks,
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
    Fixture { tasks: Tasks::new(db.clone(), Library::new(bridge)), db, storage, dir }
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
/// its file in the library, and its row as an idea. Two made at once get two
/// numbers. And none is made while a file cannot be read: which numbers are
/// taken cannot be told then.
#[tokio::test]
async fn a_new_task_gets_a_number_nobody_has_and_its_file_and_its_row() {
    let f = fixture().await;
    f.put("004-old.md", file(4, "An old one"));
    f.look().await;
    f.take_away("004-old.md");
    f.put("002-other.md", file(2, "Another"));
    // Number 4 is a row's (its file is gone), number 2 a file's that no look has seen yet.
    let made = f.tasks.create(PROJECT, "Fix the export button", Some("issue 431"), "Make it download a CSV.").await.unwrap();
    assert_eq!((made.number, made.path.as_str()), (5, "tasks/005-fix-the-export-button.md"));
    let on_disk = fs::read_to_string(f.folder().join("005-fix-the-export-button.md")).unwrap();
    assert!(on_disk.contains("task: 5") && on_disk.contains("title: Fix the export button") && on_disk.contains("source: issue 431") && on_disk.contains("Make it download a CSV."), "{on_disk}");
    assert!(f.rows().await.contains(&"5 idea Fix the export button @ tasks/005-fix-the-export-button.md".to_string()), "{:?}", f.rows().await);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT id FROM tasks WHERE number = 5").fetch_one(f.db.pool()).await.unwrap(), made.task);
    // Two at once.
    let (a, b) = tokio::join!(f.tasks.create(PROJECT, "One", None, "Do one."), f.tasks.create(PROJECT, "Two", None, "Do two."));
    let mut numbers = [a.unwrap().number, b.unwrap().number];
    numbers.sort();
    assert_eq!(numbers, [6, 7], "two tasks made at once shared a number");
    // A file cannot be read: no task is made.
    f.put("009-unreadable.md", [0xff, 0xfe, 0x00, 0xff]);
    let refused = f.tasks.create(PROJECT, "Three", None, "Do three.").await.expect_err("a task was made while a file could not be read");
    assert!(format!("{refused:#}").contains("009-unreadable.md"), "{refused:#}");
    assert!(!f.folder().join("008-three.md").exists() && !f.folder().join("010-three.md").exists());
}

/// A new task's row holds what its file holds, so the next look changes
/// nothing. A task without a title is not made.
#[tokio::test]
async fn a_new_tasks_row_is_as_its_file_has_it() {
    let f = fixture().await;
    f.tasks.create(PROJECT, "  Fix   the\nexport button ", None, "").await.unwrap();
    let made = f.rows().await;
    assert_eq!(made, ["1 idea Fix the export button @ tasks/001-fix-the-export-button.md"]);
    assert_eq!(f.look().await, Synced { problems: vec![], complete: true });
    assert_eq!(f.rows().await, made, "the first look after a task was made changed its row");
    let refused = f.tasks.create(PROJECT, " \n ", None, "Do it.").await.expect_err("a task without a title was made");
    assert!(format!("{refused:#}").contains("title"), "{refused:#}");
    assert_eq!((f.rows().await, f.names()), (made, vec!["001-fix-the-export-button.md".to_string()]));
}

/// A task whose file was saved has its row, also when the library's index
/// could not follow: what the library said of that is passed on.
#[tokio::test]
async fn a_task_whose_file_was_saved_has_its_row_whatever_the_index_did() {
    let f = fixture().await;
    f.the_index_takes_nothing().await;
    let made = f.tasks.create(PROJECT, "Fix the export button", None, "Make it download a CSV.").await.expect("a task whose file was saved was reported as not made");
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
