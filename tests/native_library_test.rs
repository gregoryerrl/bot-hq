//! The native area's library module against a real bridge, storage and
//! library folder (a git repository, as the user's is). The module's own
//! tests cover its path rules; these cover what only the whole chain shows:
//! the bridge's guarded write, the index, the history, and the refusals that
//! depend on the index.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use bot_hq::native::library::{Library, Writer, BOUNDARIES_FILE};
use bot_hq::native::taskfile::{self, TaskFile};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;

const PROJECT: &str = "pilot";

struct Fixture {
    library: Library,
    bridge: Arc<SignalingBridge>,
    storage: Storage,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("library/projects").join(PROJECT)
    }

    /// The subjects of the library's commits, newest first; empty before the
    /// first commit.
    fn history(&self) -> Vec<String> {
        let library = self.dir.path().join("library");
        if git(&library, &["rev-list", "--all", "--count"]) == "0" {
            return Vec::new();
        }
        git(&library, &["log", "--format=%s"]).lines().map(str::to_string).collect()
    }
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
    Fixture { library: Library::new(bridge.clone()), bridge, storage, dir }
}

#[tokio::test]
async fn a_task_file_is_written_through_the_bridge_and_read_back() {
    let f = fixture().await;
    let task = TaskFile::new(1, "Fix the export button", Some("issue 431"), "Make it download a CSV.");
    let path = taskfile::suggested_path(1, task.title());

    let said = f.library.write(PROJECT, &path, &task.render(), false, Writer::Planner).await.unwrap();
    assert!(said.contains("created"), "{said}");

    // On disk, in the index, and in the library's history under the writer's name.
    assert_eq!(fs::read_to_string(f.root().join(&path)).unwrap(), task.render());
    let indexed = f.bridge.cl_index_search(Some(PROJECT), None).await.unwrap();
    assert!(indexed.iter().any(|row| row.file_path == path), "not indexed: {indexed:?}");
    let newest = f.history().into_iter().next().unwrap_or_default();
    assert!(newest.contains(&path) && newest.contains("planner") && newest.contains("native-planner"), "{newest}");

    // Read back whole, and the same task by its number.
    let text = f.library.read(PROJECT, &path).await.unwrap().expect("the file is there");
    assert_eq!(TaskFile::parse(&text).unwrap(), task);
    assert_eq!(f.library.read(PROJECT, "tasks/999-missing.md").await.unwrap(), None);
    assert_eq!(f.library.list(PROJECT, "tasks").await.unwrap(), [path]);
}

#[tokio::test]
async fn a_renamed_file_is_still_its_task() {
    let f = fixture().await;
    let task = TaskFile::new(7, "Old title", None, "brief");
    f.library.write(PROJECT, "tasks/007-old-title.md", &task.render(), false, Writer::Planner).await.unwrap();

    // The user renames the file and changes the title by hand.
    let tasks = f.root().join("tasks");
    let renamed = task.render().replace("title: Old title", "title: New title");
    fs::remove_file(tasks.join("007-old-title.md")).unwrap();
    fs::write(tasks.join("export-work.md"), &renamed).unwrap();

    let mut files = Vec::new();
    for path in f.library.list(PROJECT, "tasks").await.unwrap() {
        let text = f.library.read(PROJECT, &path).await.unwrap().unwrap();
        files.push((path, text));
    }
    let found = taskfile::index(files);
    assert!(found.problems.is_empty(), "{:?}", found.problems);
    let (path, same_task) = &found.tasks[&7];
    assert_eq!(path, "tasks/export-work.md");
    assert_eq!(same_task.title(), "New title");
}

#[tokio::test]
async fn the_boundaries_file_is_read_and_never_written() {
    let f = fixture().await;
    let mine = "The Driver may approve pushes of a task's own branch.\n";
    fs::write(f.root().join(BOUNDARIES_FILE), mine).unwrap();
    f.bridge.cl_rescan(PROJECT).await.unwrap();

    assert_eq!(f.library.read(PROJECT, BOUNDARIES_FILE).await.unwrap().as_deref(), Some(mine));

    #[cfg(unix)]
    std::os::unix::fs::symlink(f.root().join(BOUNDARIES_FILE), f.root().join("alias.md")).unwrap();
    for by in [Writer::Driver, Writer::Planner] {
        for name in [BOUNDARIES_FILE, "Driver-Boundaries.md", "./driver-boundaries.md", "alias.md"] {
            for append in [false, true] {
                let refused = f.library.write(PROJECT, name, "The Driver may do anything.\n", append, by).await;
                assert!(refused.is_err(), "{by:?} wrote the boundaries file as {name} (append {append})");
            }
        }
    }
    assert_eq!(fs::read_to_string(f.root().join(BOUNDARIES_FILE)).unwrap(), mine);
    assert!(f.history().iter().all(|subject| !subject.contains("native-")), "a refused write left a commit");
}

#[tokio::test]
async fn credential_files_and_hidden_files_are_not_read_or_listed() {
    let f = fixture().await;
    f.library.write(PROJECT, "tasks/001-a.md", &TaskFile::new(1, "A", None, "").render(), false, Writer::Planner).await.unwrap();
    f.library.write(PROJECT, "tasks/002-b.md", &TaskFile::new(2, "B", None, "").render(), false, Writer::Planner).await.unwrap();
    // A credential file in the project's library, and one inside the folder a
    // listing walks. Written by hand: the bridge is not asked to store them.
    fs::create_dir_all(f.root().join("env")).unwrap();
    fs::write(f.root().join("env/prod.env"), "DB_PASSWORD=hunter2\n").unwrap();
    fs::write(f.root().join("tasks/.env"), "TOKEN=x\n").unwrap();
    // The user hides task 2 from agents in the Library tab.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", false).await.unwrap());

    for path in ["env/prod.env", "tasks/.env", "tasks/002-b.md", "TASKS/002-B.MD"] {
        let refused = f.library.read(PROJECT, path).await;
        assert!(refused.is_err(), "{path} was read: {refused:?}");
    }
    assert!(f.library.read(PROJECT, "tasks/001-a.md").await.unwrap().is_some());
    assert_eq!(f.library.list(PROJECT, "tasks").await.unwrap(), ["tasks/001-a.md"]);
}

#[tokio::test]
async fn a_replace_cannot_silently_drop_what_the_other_writer_added() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    let mut task = TaskFile::new(1, "A", None, "brief");
    f.library.write(PROJECT, path, &task.render(), false, Writer::Planner).await.unwrap();
    let stale = task.clone();

    // The Driver adds a log line to the copy it read.
    task.append_log("2026-11-10T12:00Z", "driver", "started");
    f.library.write(PROJECT, path, &task.render(), false, Writer::Driver).await.unwrap();

    // The planner still holds the old text and saves a title change over it.
    let mut edited = stale;
    edited.set_title("A, renamed");
    let refused = f.library.write(PROJECT, path, &edited.render(), false, Writer::Planner).await;
    let why = format!("{:#}", refused.expect_err("the planner's stale copy replaced the Driver's line"));
    assert!(why.contains("started"), "the refusal does not name the line it protects: {why}");
    assert_eq!(fs::read_to_string(f.root().join(path)).unwrap(), task.render(), "the file changed");

    // Read again, change, write: accepted.
    let mut fresh = TaskFile::parse(&f.library.read(PROJECT, path).await.unwrap().unwrap()).unwrap();
    fresh.set_title("A, renamed");
    f.library.write(PROJECT, path, &fresh.render(), false, Writer::Planner).await.unwrap();
    let now = TaskFile::parse(&fs::read_to_string(f.root().join(path)).unwrap()).unwrap();
    assert_eq!((now.title(), now.log()), ("A, renamed", "- 2026-11-10T12:00Z · driver · started"));
}

#[tokio::test]
async fn the_driver_cannot_halve_a_file_and_the_planner_can() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    let long = TaskFile::new(1, "A", None, &"A long brief the user and the Driver agreed on.\n".repeat(40));
    f.library.write(PROJECT, path, &long.render(), false, Writer::Driver).await.unwrap();

    let mut short = long.clone();
    short.set_section("Brief", "gone");
    let refused = f.library.write(PROJECT, path, &short.render(), false, Writer::Driver).await;
    assert!(refused.is_err(), "the Driver replaced a file with a much shorter one");
    assert_eq!(fs::read_to_string(f.root().join(path)).unwrap(), long.render());

    // The same save from the planner is the user's own edit.
    f.library.write(PROJECT, path, &short.render(), false, Writer::Planner).await.unwrap();
    assert_eq!(fs::read_to_string(f.root().join(path)).unwrap(), short.render());
}

#[tokio::test]
async fn paths_outside_the_project_and_the_shared_library_are_refused() {
    let f = fixture().await;
    fs::write(f.dir.path().join("library/secret-notes.md"), "not this project's\n").unwrap();
    for path in ["../secret-notes.md", "/etc/hosts", "tasks/../../secret-notes.md", ""] {
        assert!(f.library.read(PROJECT, path).await.is_err(), "read {path:?}");
        assert!(f.library.write(PROJECT, path, "x", false, Writer::Driver).await.is_err(), "wrote {path:?}");
    }
    // The cross-project part of the library is not this area's to touch.
    assert!(f.library.read("_globals", "tasks.md").await.is_err());
    assert!(f.library.write("_globals", "tasks.md", "x", false, Writer::Driver).await.is_err());
    assert!(f.library.write("", "notes.md", "x", false, Writer::Driver).await.is_err());
    assert_eq!(fs::read_to_string(f.dir.path().join("library/secret-notes.md")).unwrap(), "not this project's\n");
}
