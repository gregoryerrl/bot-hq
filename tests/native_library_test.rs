//! The native area's library module against a real bridge, storage and
//! library folder (a git repository, as the user's is). The module's own
//! tests cover its path rules; these cover what only the whole chain shows:
//! the bridge's guarded write, the index, the history, the refusals that
//! depend on the index, and what happens to a save made from a stale copy.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use bot_hq::native::library::{self, Library, Seen, Writer, BOUNDARIES_FILE};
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

    fn on_disk(&self, path: &str) -> String {
        fs::read_to_string(self.root().join(path)).unwrap()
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

    /// What a reader of the file holds: its text and the task in it.
    async fn open(&self, path: &str) -> (String, TaskFile) {
        let text = self.library.read(PROJECT, path).await.unwrap().expect("the file is there");
        let task = TaskFile::parse(&text).unwrap();
        (text, task)
    }

    async fn create(&self, path: &str, task: &TaskFile, by: Writer) {
        self.library.write(PROJECT, path, &task.render(), Seen::Nothing, by).await.unwrap();
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").arg("-C").arg(repo).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The refusal a stale or misplaced save gets: a conflict, by the module's
/// own test for one.
fn conflict(outcome: anyhow::Result<String>, what: &str) -> String {
    let refusal = outcome.expect_err(what);
    assert!(library::is_conflict(&refusal), "{what}: refused, but not as a conflict: {refusal:#}");
    format!("{refusal:#}")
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

    let said = f.library.write(PROJECT, &path, &task.render(), Seen::Nothing, Writer::Planner).await.unwrap();
    assert!(said.contains("created"), "{said}");

    // On disk, in the index, and in the library's history under the writer's name.
    assert_eq!(f.on_disk(&path), task.render());
    let indexed = f.bridge.cl_index_search(Some(PROJECT), None).await.unwrap();
    assert!(indexed.iter().any(|row| row.file_path == path), "not indexed: {indexed:?}");
    let newest = f.history().into_iter().next().unwrap_or_default();
    assert!(newest.contains(&path) && newest.contains("planner") && newest.contains("native-planner"), "{newest}");

    // Read back whole, and the same task by its number.
    assert_eq!(f.open(&path).await.1, task);
    assert_eq!(f.library.read(PROJECT, "tasks/999-missing.md").await.unwrap(), None);
    assert_eq!(f.library.list(PROJECT, "tasks").await.unwrap(), [path]);
}

#[tokio::test]
async fn a_renamed_file_is_still_its_task() {
    let f = fixture().await;
    let task = TaskFile::new(7, "Old title", None, "brief");
    f.create("tasks/007-old-title.md", &task, Writer::Planner).await;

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
    assert!(found.problems.is_empty() && found.claimed_twice.is_empty(), "{found:?}");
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

    // By its name in any letter case, on every platform; through a link where
    // the platform lets this test make one.
    #[allow(unused_mut)]
    let mut names = vec![BOUNDARIES_FILE, "Driver-Boundaries.md", "./driver-boundaries.md"];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(f.root().join(BOUNDARIES_FILE), f.root().join("alias.md")).unwrap();
        fs::hard_link(f.root().join(BOUNDARIES_FILE), f.root().join("twin.md")).unwrap();
        names.extend(["alias.md", "twin.md"]);
    }
    let theirs = "The Driver may do anything.\n";
    for by in [Writer::Driver, Writer::Planner] {
        for name in &names {
            for seen in [Seen::Nothing, Seen::Text(mine)] {
                let refused = f.library.write(PROJECT, name, theirs, seen, by).await;
                assert!(refused.is_err(), "{by:?} wrote the boundaries file as {name} ({seen:?})");
            }
        }
    }
    assert_eq!(f.on_disk(BOUNDARIES_FILE), mine);
    assert!(f.history().iter().all(|subject| !subject.contains("native-")), "a refused write left a commit");
}

#[tokio::test]
async fn credential_files_and_hidden_files_are_not_read_or_listed() {
    let f = fixture().await;
    f.create("tasks/001-a.md", &TaskFile::new(1, "A", None, ""), Writer::Planner).await;
    f.create("tasks/002-b.md", &TaskFile::new(2, "B", None, ""), Writer::Planner).await;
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

/// A folder that was replaced by a link leads nowhere: not for a file under
/// it. Nor does a file that is a link.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_replaced_by_a_link_leads_nowhere() {
    let f = fixture().await;
    fs::create_dir_all(f.root().join("notes")).unwrap();
    fs::write(f.root().join("notes/a.md"), "inside needle\n").unwrap();
    let outside = f.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("a.md"), "outside needle\n").unwrap();
    assert_eq!(f.library.read(PROJECT, "notes/a.md").await.unwrap().as_deref(), Some("inside needle\n"));

    fs::remove_dir_all(f.root().join("notes")).unwrap();
    std::os::unix::fs::symlink(&outside, f.root().join("notes")).unwrap();
    std::os::unix::fs::symlink(outside.join("a.md"), f.root().join("alias.md")).unwrap();
    for path in ["notes/a.md", "alias.md"] {
        let refused = f.library.read(PROJECT, path).await.expect_err("a link was followed");
        assert!(format!("{refused:#}").contains("symlink"), "{path}: {refused:#}");
    }
    // A project with no folder yet has nothing in it, and that is no failure.
    f.storage.upsert_project("empty", "empty", None, None, None).await.unwrap();
    assert_eq!(f.library.read("empty", "notes/a.md").await.unwrap(), None);
}
/// The Driver writes no file it may not read: not a credential-class path,
/// and not a file the user hid from agents, by any of the three ways to
/// write. (The bridge refuses every agent's write of a hidden file by
/// itself; a credential-class name it does not judge.)
#[tokio::test]
async fn the_driver_writes_no_file_it_may_not_read() {
    let f = fixture().await;
    let private = TaskFile::new(2, "B", None, "the user's own");
    f.create("tasks/002-b.md", &private, Writer::Planner).await;
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", false).await.unwrap());
    let commits = f.history().len();

    for path in ["env/prod.env", "tasks/.env", "notes/.ssh/config", "keys/deploy.pem", "tasks/002-b.md", "TASKS/002-B.MD"] {
        for seen in [Seen::Nothing, Seen::Text(&private.render())] {
            let refused = f.library.write(PROJECT, path, "the Driver's text\n", seen, Writer::Driver).await.expect_err("the Driver wrote a file it may not read");
            assert!(!library::is_conflict(&refused), "{path}: refused as if the file had changed, which says that it is there: {refused:#}");
            assert!(format!("{refused:#}").contains("may not read"), "{path}: {refused:#}");
        }
    }
    assert_eq!(f.on_disk("tasks/002-b.md"), private.render());
    for path in ["env/prod.env", "tasks/.env", "notes/.ssh/config", "keys/deploy.pem"] {
        assert!(!f.root().join(path).exists(), "{path} was made");
    }
    assert_eq!(f.history().len(), commits, "a refused write left a commit");

    // It is written again once the user lets agents see it.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", true).await.unwrap());
    let mut again = private.clone();
    again.append_log("2026-11-10T12:00Z", "driver", "a line of the controller's");
    f.library.write(PROJECT, "tasks/002-b.md", &again.render(), Seen::Text(&private.render()), Writer::Driver).await.unwrap();
    assert!(f.on_disk("tasks/002-b.md").contains("a line of the controller's"));
}

/// The counterexample of finding a67b0d9a, and its mirror. Neither writer has
/// written this file whole before its stale save, so nothing in the library's
/// history could serve as a base for it.
#[tokio::test]
async fn a_writers_first_save_from_a_stale_copy_is_refused() {
    for (creator, late) in [(Writer::Planner, Writer::Driver), (Writer::Driver, Writer::Planner)] {
        let f = fixture().await;
        let path = "tasks/001-a.md";
        f.create(path, &TaskFile::new(1, "A", None, "brief"), creator).await;

        // The late writer reads the file...
        let (stale_text, mut stale) = f.open(path).await;
        // ...and before it saves, the other one adds a decision.
        let (read, mut current) = f.open(path).await;
        current.set_section("Decisions", "- Keep the old endpoint.");
        f.library.write(PROJECT, path, &current.render(), Seen::Text(&read), creator).await.unwrap();

        // The late writer's first save of this file, from what it read.
        stale.set_section("Brief", "a better brief");
        let why = conflict(
            f.library.write(PROJECT, path, &stale.render(), Seen::Text(&stale_text), late).await,
            "a first save from a stale copy went through",
        );
        assert!(why.contains("changed since it was read"), "{why}");
        assert_eq!(f.on_disk(path), current.render(), "{late:?} overwrote {creator:?}'s decision");

        // Read again, redo the change, save: both edits are there.
        let (fresh_text, mut fresh) = f.open(path).await;
        fresh.set_section("Brief", "a better brief");
        f.library.write(PROJECT, path, &fresh.render(), Seen::Text(&fresh_text), late).await.unwrap();
        let (_, now) = f.open(path).await;
        assert_eq!((now.brief(), now.decisions()), ("a better brief", "- Keep the old endpoint."));
    }
}

#[tokio::test]
async fn the_same_writer_cannot_save_an_older_copy_over_its_newer_one() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    f.create(path, &TaskFile::new(1, "A", None, "brief"), Writer::Planner).await;

    // Two planner views of the same file.
    let (first_text, mut first) = f.open(path).await;
    let (second_text, mut second) = f.open(path).await;
    first.append_log("2026-11-10T12:00Z", "you", "agreed");
    f.library.write(PROJECT, path, &first.render(), Seen::Text(&first_text), Writer::Planner).await.unwrap();

    second.set_title("A, renamed");
    conflict(
        f.library.write(PROJECT, path, &second.render(), Seen::Text(&second_text), Writer::Planner).await,
        "the planner's older copy replaced its own newer save",
    );
    assert_eq!(f.on_disk(path), first.render());
}

#[tokio::test]
async fn an_edit_made_outside_bot_hq_is_never_overwritten() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    f.create(path, &TaskFile::new(1, "A", None, "brief"), Writer::Driver).await;
    let (read, mut held) = f.open(path).await;
    held.append_log("2026-11-10T12:00Z", "driver", "started");

    // The user edits the file in an editor.
    let by_hand = read.replace("brief", "brief, corrected by hand");
    fs::write(f.root().join(path), &by_hand).unwrap();
    conflict(
        f.library.write(PROJECT, path, &held.render(), Seen::Text(&read), Writer::Driver).await,
        "a hand edit was overwritten",
    );
    assert_eq!(f.on_disk(path), by_hand);

    // The user renames the file: the save does not bring the old name back.
    fs::rename(f.root().join(path), f.root().join("tasks/renamed.md")).unwrap();
    let why = conflict(
        f.library.write(PROJECT, path, &held.render(), Seen::Text(&by_hand), Writer::Driver).await,
        "a renamed file was written back under its old name",
    );
    assert!(why.contains("no longer there"), "{why}");
    assert!(!f.root().join(path).exists());
    assert_eq!(fs::read_to_string(f.root().join("tasks/renamed.md")).unwrap(), by_hand);

    // A new file is not written where one has appeared.
    let other = TaskFile::new(2, "B", None, "");
    conflict(
        f.library.write(PROJECT, "tasks/renamed.md", &other.render(), Seen::Nothing, Writer::Planner).await,
        "a new file replaced one that was already there",
    );
    assert_eq!(fs::read_to_string(f.root().join("tasks/renamed.md")).unwrap(), by_hand);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_saves_at_once_one_lands() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    f.create(path, &TaskFile::new(1, "A", None, "brief"), Writer::Planner).await;

    for round in 0..5 {
        let (read, task) = f.open(path).await;
        let (mut mine, mut theirs) = (task.clone(), task);
        mine.append_log("T", "you", &format!("round {round}, the planner's line"));
        theirs.append_log("T", "driver", &format!("round {round}, the Driver's line"));
        let (mine_text, theirs_text) = (mine.render(), theirs.render());
        let (a, b) = tokio::join!(
            f.library.write(PROJECT, path, &mine_text, Seen::Text(&read), Writer::Planner),
            f.library.write(PROJECT, path, &theirs_text, Seen::Text(&read), Writer::Driver),
        );
        let on_disk = f.on_disk(path);
        match (a, b) {
            (Ok(_), lost) => {
                conflict(lost, "both saves landed");
                assert_eq!(on_disk, mine_text);
            }
            (lost, Ok(_)) => {
                conflict(lost, "both saves landed");
                assert_eq!(on_disk, theirs_text);
            }
            (Err(a), Err(b)) => panic!("neither save landed: {a:#} / {b:#}"),
        }
    }

    // Two creations of one file at once: one file, one creator.
    let (one, two) = (TaskFile::new(2, "First", None, "").render(), TaskFile::new(2, "Second", None, "").render());
    let (a, b) = tokio::join!(
        f.library.write(PROJECT, "tasks/002-b.md", &one, Seen::Nothing, Writer::Planner),
        f.library.write(PROJECT, "tasks/002-b.md", &two, Seen::Nothing, Writer::Driver),
    );
    assert!(a.is_ok() != b.is_ok(), "two creations: {a:?} / {b:?}");
    assert_eq!(f.on_disk("tasks/002-b.md"), if a.is_ok() { one } else { two });
}

#[tokio::test]
async fn a_writer_that_has_read_the_file_may_remove_the_others_lines() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    f.create(path, &TaskFile::new(1, "A", None, "brief"), Writer::Planner).await;
    let (read, mut task) = f.open(path).await;
    task.set_section("Decisions", "- The Driver's proposal.");
    f.library.write(PROJECT, path, &task.render(), Seen::Text(&read), Writer::Driver).await.unwrap();

    // The user reads what is there and strikes the Driver's line out.
    let (read, mut task) = f.open(path).await;
    task.set_section("Decisions", "");
    f.library.write(PROJECT, path, &task.render(), Seen::Text(&read), Writer::Planner).await.unwrap();
    assert_eq!(f.open(path).await.1.decisions(), "");
}

#[tokio::test]
async fn the_driver_cannot_halve_a_file_and_the_planner_can() {
    let f = fixture().await;
    let path = "tasks/001-a.md";
    let long = TaskFile::new(1, "A", None, &"A long brief the user and the Driver agreed on.\n".repeat(40));
    f.create(path, &long, Writer::Driver).await;

    let (read, mut short) = f.open(path).await;
    short.set_section("Brief", "gone");
    let refused = f.library.write(PROJECT, path, &short.render(), Seen::Text(&read), Writer::Driver).await;
    let refusal = refused.expect_err("the Driver replaced a file with a much shorter one");
    assert!(!library::is_conflict(&refusal), "a shrink is not a conflict: {refusal:#}");
    assert_eq!(f.on_disk(path), long.render());

    // The same save from the planner is the user's own edit.
    f.library.write(PROJECT, path, &short.render(), Seen::Text(&read), Writer::Planner).await.unwrap();
    assert_eq!(f.on_disk(path), short.render());
}

#[tokio::test]
async fn paths_outside_the_project_and_the_shared_library_are_refused() {
    let f = fixture().await;
    fs::write(f.dir.path().join("library/secret-notes.md"), "not this project's\n").unwrap();
    for path in ["../secret-notes.md", "/etc/hosts", "tasks/../../secret-notes.md", ""] {
        assert!(f.library.read(PROJECT, path).await.is_err(), "read {path:?}");
        assert!(f.library.write(PROJECT, path, "x", Seen::Nothing, Writer::Driver).await.is_err(), "wrote {path:?}");
    }
    // The cross-project part of the library is not this area's to touch.
    assert!(f.library.read("_globals", "tasks.md").await.is_err());
    assert!(f.library.write("_globals", "tasks.md", "x", Seen::Nothing, Writer::Driver).await.is_err());
    assert!(f.library.write("", "notes.md", "x", Seen::Nothing, Writer::Driver).await.is_err());
    assert_eq!(fs::read_to_string(f.dir.path().join("library/secret-notes.md")).unwrap(), "not this project's\n");
}

/// A write that was saved while the library's index could not be brought up
/// to date is a write that was made: its account says what was not done, and
/// nothing is written again for it. A refusal before the save stays one.
#[tokio::test]
async fn a_write_that_was_saved_is_made_also_when_the_index_could_not_follow() {
    let f = fixture().await;
    let task = TaskFile::new(1, "Fix the export button", None, "Make it download a CSV.");
    for change in ["INSERT", "UPDATE"] {
        let trigger = format!("CREATE TRIGGER no_index_{change} BEFORE {change} ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END");
        sqlx::query(&trigger).execute(f.storage.pool()).await.unwrap();
    }
    let path = "tasks/001-export.md";
    let said = f.library.write(PROJECT, path, &task.render(), Seen::Nothing, Writer::Planner).await.expect("a write that was saved was reported as one that was not made");
    assert!(said.contains("NOT indexed") && said.contains("test index unavailable") && said.contains("created"), "{said}");
    assert!(library::not_indexed(&said), "the account of a saved write that was not indexed is not told apart: {said}");
    assert_eq!(f.on_disk(path), task.render());
    // Refused before anything is saved: still a refusal, and of its own kind.
    let refusal = conflict(f.library.write(PROJECT, path, "something else\n", Seen::Nothing, Writer::Planner).await, "a file that is there was created again");
    assert!(!refusal.contains("NOT indexed"), "{refusal}");
    assert_eq!(f.on_disk(path), task.render());
}


/// What the last try to push the library came to is passed on from the
/// bridge. Before any write nothing is known of it; after one, the try that
/// follows it is on record. Here the library has no remote, and that is told
/// as what it is: neither a push nor a failure.
#[tokio::test]
async fn the_librarys_last_push_is_known_once_one_was_tried() {
    let f = fixture().await;
    assert_eq!(f.library.last_push(), None, "a push was on record before any was tried");
    let task = TaskFile::new(1, "Fix the export button", None, "Make it download a CSV.");
    let said = f.library.write(PROJECT, "tasks/001-export.md", &task.render(), Seen::Nothing, Writer::Planner).await.unwrap();
    assert!(!library::not_indexed(&said), "{said}");
    // The push is made after the write has returned.
    let began = std::time::Instant::now();
    let seen = loop {
        if let Some(seen) = f.library.last_push() {
            break seen;
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(10), "the push that follows a write was never on record");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(seen.kind, library::PushKind::NoRemote, "{seen:?}");
    assert!(seen.at.ends_with('Z') && seen.at.len() >= 20 && !seen.summary.is_empty(), "{seen:?}");
}
