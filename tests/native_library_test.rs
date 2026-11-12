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
            assert!(f.library.append(PROJECT, name, theirs, by).await.is_err(), "{by:?} appended to {name}");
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

/// A token of a shape the scanner knows, made here so that this file holds none.
#[cfg(unix)]
fn token() -> String {
    format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
}

/// Whether `text` is free of the token: of its start, of its end, and of its middle.
#[cfg(unix)]
fn free_of(token: &str, text: &str) -> bool {
    let n = token.len();
    [&token[..8], &token[n / 2 - 4..n / 2 + 4], &token[n - 8..]].iter().all(|part| !text.contains(part))
}

/// The paths a search's hits are in, in order, each once.
#[cfg(unix)]
fn hit_paths(found: &library::Found) -> Vec<&str> {
    let mut paths: Vec<&str> = found.hits.iter().map(|hit| hit.path.as_str()).collect();
    paths.dedup();
    paths
}

/// What the Driver is shown of a library file is the whole text with every
/// recognised credential taken out of it BEFORE anything is cut: a token
/// that lies across a cut leaves no part of itself on either side. (Finding
/// d3fefe79: the older line tools cut a line at its 4,096th character and
/// made safe what was left, which no longer had the token's shape.) The
/// scanner knows the shapes of tokens; an arbitrary password is not one.
#[cfg(unix)]
#[tokio::test]
async fn what_the_driver_is_shown_of_a_file_has_its_credentials_taken_out_before_any_cut() {
    let f = fixture().await;
    let token = token();
    fs::create_dir_all(f.root().join("notes")).unwrap();
    // The token begins ten characters before the 4,096th of its line.
    let long = format!("{}{token} after-the-long-one\nsecond line\n", "a".repeat(4086));
    fs::write(f.root().join("notes/long.md"), &long).unwrap();
    // A match at the start of a line, and the token across the end of what is shown around it.
    let at_the_end = format!("needle-one {}{token} tail\n", "b".repeat(380));
    fs::write(f.root().join("notes/end.md"), &at_the_end).unwrap();
    // A match far into a line, and the token across the start of what is shown around it.
    let at_the_start = format!("{}{token} {}needle-two{}\n", "x".repeat(350), "y".repeat(69), "z".repeat(100));
    fs::write(f.root().join("notes/start.md"), &at_the_start).unwrap();
    let plain = "first\r\nsecond \u{e9}\n\nlast, with no line end";
    fs::write(f.root().join("notes/plain.md"), plain).unwrap();

    let shown = f.library.shown(PROJECT, "notes/long.md").await.unwrap().expect("the file is there");
    assert!(shown.altered, "a credential was taken out, and the text passes for the file's own");
    assert!(free_of(&token, &shown.text), "a part of the credential is shown");
    assert!(shown.text.ends_with("] after-the-long-one\nsecond line\n"), "what follows the credential went with it");
    assert_eq!(shown.text.matches("[redacted: ").count(), 1);

    // A file with nothing to take out is its own text, byte for byte: line ends, and no last one.
    let own = f.library.shown(PROJECT, "notes/plain.md").await.unwrap().expect("the file is there");
    assert_eq!((own.text.as_str(), own.altered), (plain, false));
    assert_eq!(f.library.shown(PROJECT, "notes/none.md").await.unwrap(), None);
    assert_eq!(f.library.shown(PROJECT, "nowhere/none.md").await.unwrap(), None);
    // The user's own read is the file as it is: it is what a save is compared with.
    assert_eq!(f.library.read(PROJECT, "notes/long.md").await.unwrap().as_deref(), Some(long.as_str()));

    // A search shows the part of a long line around what it found, cut after the credential is out.
    for (pattern, path) in [("AFTER-the-long-one", "notes/long.md"), ("needle-one", "notes/end.md"), ("Needle-Two", "notes/start.md")] {
        let found = f.library.search(PROJECT, None, Some(pattern), 50).await.unwrap();
        assert_eq!(hit_paths(&found), [path], "{pattern}: {found:?}");
        let hit = &found.hits[0];
        assert_eq!(hit.line, 1, "{pattern}");
        assert!(hit.cut, "{pattern}: a part of a long line is shown as the whole of it");
        assert!(hit.text.to_ascii_lowercase().contains(&pattern.to_ascii_lowercase()), "{pattern}: what was found is not in what is shown: {}", hit.text);
        assert!(hit.text.chars().count() <= 400, "{pattern}: {} characters", hit.text.chars().count());
        assert!(free_of(&token, &hit.text), "{pattern}: a part of the credential is shown: {}", hit.text);
    }
    // A short line is shown whole.
    let found = f.library.search(PROJECT, Some("notes"), Some("second line"), 50).await.unwrap();
    assert_eq!((found.hits.len(), found.hits[0].path.as_str(), found.hits[0].line, found.hits[0].text.as_str(), found.hits[0].cut), (1, "notes/long.md", 2, "second line", false));
    // What was taken out cannot be searched for: a search is no way to learn a credential letter by letter.
    for part in [&token[..8], &token[10..22], token.as_str()] {
        let found = f.library.search(PROJECT, None, Some(part), 50).await.unwrap();
        assert!(found.hits.is_empty(), "a search found a part of the credential: {found:?}");
    }
    // Every file was looked at, none was left out, and nothing stopped the search early.
    let found = f.library.search(PROJECT, None, Some("no such text anywhere"), 50).await.unwrap();
    assert_eq!((found.files.len(), found.left_out.len(), found.incomplete), (4, 0, false), "{found:?}");
}

/// A file that cannot be looked at whole is left out and named, never shown
/// in part: one over the library's size cap, and one that is not text.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_looked_at_whole_is_left_out_and_named() {
    let f = fixture().await;
    let token = token();
    fs::create_dir_all(f.root().join("notes")).unwrap();
    // Over the cap by a little, with a token across the cap itself.
    let big = format!("{}{token} needle past the cap\n", "c".repeat(1_048_576 - 10));
    fs::write(f.root().join("notes/big.md"), &big).unwrap();
    fs::write(f.root().join("notes/binary.md"), [b'n', b'e', b'e', b'd', b'l', b'e', 0xff, 0xfe]).unwrap();
    fs::write(f.root().join("notes/small.md"), "a needle in reach\n").unwrap();

    assert!(f.library.shown(PROJECT, "notes/big.md").await.is_err(), "a file over the cap was shown");
    assert!(f.library.shown(PROJECT, "notes/binary.md").await.is_err(), "a file that is not text was shown");
    let found = f.library.search(PROJECT, None, Some("needle"), 50).await.unwrap();
    assert_eq!(hit_paths(&found), ["notes/small.md"], "{found:?}");
    let left_out: Vec<&str> = found.left_out.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(left_out, ["notes/big.md", "notes/binary.md"], "{found:?}");
    assert!(found.left_out.iter().all(|(_, why)| !why.is_empty() && free_of(&token, why)), "{found:?}");
    assert_eq!(found.files, ["notes/small.md"], "the files that were looked at");
    // A listing names every file there is, also those a search leaves out.
    let listed = f.library.search(PROJECT, None, None, 50).await.unwrap();
    assert_eq!(listed.files, ["notes/big.md", "notes/binary.md", "notes/small.md"]);
    assert!(listed.hits.is_empty() && listed.left_out.is_empty() && !listed.incomplete, "{listed:?}");
    // A search stops at the hits it was asked for, and says that it stopped.
    fs::write(f.root().join("notes/many.md"), "needle\n".repeat(30)).unwrap();
    let some = f.library.search(PROJECT, None, Some("needle"), 5).await.unwrap();
    assert_eq!((some.hits.len(), some.incomplete), (5, true), "{some:?}");
    assert!(f.library.search(PROJECT, None, Some(""), 5).await.is_err(), "a search for nothing");
}

/// A search reads so much and no more: it stops, says that it stopped, and
/// has looked at fewer files than there are.
#[cfg(unix)]
#[tokio::test]
async fn a_search_reads_so_much_and_says_when_it_stopped() {
    let f = fixture().await;
    fs::create_dir_all(f.root().join("notes")).unwrap();
    for n in 0..10 {
        fs::write(f.root().join(format!("notes/{n:02}.md")), format!("{}\n", "filler line\n".repeat(83_000))).unwrap();
    }
    fs::write(f.root().join("notes/zz-last.md"), "the needle at the very end\n").unwrap();
    let found = f.library.search(PROJECT, None, Some("needle"), 50).await.unwrap();
    assert!(found.incomplete && found.hits.is_empty(), "the search read past its bound: {} files, {} hits", found.files.len(), found.hits.len());
    assert!(found.files.len() >= 8 && found.files.len() < 11, "{} files looked at", found.files.len());
    // Named alone, the last file is searched.
    let found = f.library.search(PROJECT, Some("notes/zz-last.md"), Some("needle"), 50).await.unwrap();
    assert_eq!((hit_paths(&found), found.incomplete), (vec!["notes/zz-last.md"], false));
}

/// A folder that was replaced by a link leads nowhere: not for a file under
/// it, not for a search, not for a listing. Nor does a file that is a link.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_replaced_by_a_link_leads_the_driver_nowhere() {
    let f = fixture().await;
    fs::create_dir_all(f.root().join("notes")).unwrap();
    fs::write(f.root().join("notes/a.md"), "inside needle\n").unwrap();
    fs::write(f.root().join("top.md"), "top needle\n").unwrap();
    let outside = f.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("a.md"), "outside needle\n").unwrap();
    assert_eq!(f.library.shown(PROJECT, "notes/a.md").await.unwrap().map(|shown| shown.text).as_deref(), Some("inside needle\n"));

    fs::remove_dir_all(f.root().join("notes")).unwrap();
    std::os::unix::fs::symlink(&outside, f.root().join("notes")).unwrap();
    std::os::unix::fs::symlink(outside.join("a.md"), f.root().join("alias.md")).unwrap();
    for path in ["notes/a.md", "alias.md"] {
        let refused = f.library.shown(PROJECT, path).await.expect_err("a link was followed");
        assert!(format!("{refused:#}").contains("symlink"), "{path}: {refused:#}");
        assert!(f.library.read(PROJECT, path).await.is_err(), "{path} was read through a link");
    }
    let found = f.library.search(PROJECT, None, Some("needle"), 50).await.unwrap();
    assert_eq!(hit_paths(&found), ["top.md"], "{found:?}");
    assert_eq!(f.library.search(PROJECT, None, None, 50).await.unwrap().files, ["top.md"]);
    // A search or a listing that starts at the link itself is refused.
    assert!(f.library.search(PROJECT, Some("notes"), Some("needle"), 50).await.is_err());
    assert!(f.library.search(PROJECT, Some("notes"), None, 50).await.is_err());
    // A project with no folder yet has nothing in it, and that is no failure.
    f.storage.upsert_project("empty", "empty", None, None, None).await.unwrap();
    assert_eq!(f.library.shown("empty", "notes/a.md").await.unwrap(), None);
    assert_eq!(f.library.read("empty", "notes/a.md").await.unwrap(), None);
    assert_eq!(f.library.search("empty", None, Some("needle"), 50).await.unwrap(), library::Found::default());
}

/// Credential files and the files the user hid from agents are not shown,
/// not searched and not listed, and the rule is asked at every call: a file
/// the user hides a moment later is no longer there for the next one.
#[cfg(unix)]
#[tokio::test]
async fn hidden_and_credential_files_are_not_shown_searched_or_listed_at_any_call() {
    let f = fixture().await;
    f.create("tasks/001-a.md", &TaskFile::new(1, "A", None, "the open needle"), Writer::Planner).await;
    f.create("tasks/002-b.md", &TaskFile::new(2, "B", None, "the private needle"), Writer::Planner).await;
    fs::create_dir_all(f.root().join("env")).unwrap();
    fs::create_dir_all(f.root().join("notes/.ssh")).unwrap();
    fs::write(f.root().join("env/prod.env"), "DB_PASSWORD=hunter2-needle\n").unwrap();
    fs::write(f.root().join("tasks/.env"), "TOKEN=needle\n").unwrap();
    fs::write(f.root().join("notes/.ssh/id_rsa"), "needle key\n").unwrap();

    // Before the user hides task 2 it is shown, found and listed.
    assert!(f.library.shown(PROJECT, "tasks/002-b.md").await.unwrap().is_some());
    let found = f.library.search(PROJECT, None, Some("needle"), 50).await.unwrap();
    assert_eq!(hit_paths(&found), ["tasks/001-a.md", "tasks/002-b.md"], "{found:?}");
    assert_eq!(f.library.search(PROJECT, None, None, 50).await.unwrap().files, ["tasks/001-a.md", "tasks/002-b.md"]);

    // The user hides it in the Library tab: the very next call goes by that.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", false).await.unwrap());
    for path in ["env/prod.env", "tasks/.env", "notes/.ssh/id_rsa", "tasks/002-b.md", "TASKS/002-B.MD"] {
        assert!(f.library.shown(PROJECT, path).await.is_err(), "{path} was shown");
    }
    for from in [None, Some("tasks"), Some("env")] {
        let found = f.library.search(PROJECT, from, Some("needle"), 50).await.unwrap();
        let expected: &[&str] = if from == Some("env") { &[] } else { &["tasks/001-a.md"] };
        assert_eq!(hit_paths(&found), expected, "from {from:?}: {found:?}");
        assert!(found.left_out.is_empty(), "a file that is not to be seen is named as left out: {found:?}");
    }
    assert_eq!(f.library.search(PROJECT, None, None, 50).await.unwrap().files, ["tasks/001-a.md"]);
    for from in ["notes/.ssh", "tasks/.env", "tasks/002-b.md"] {
        assert!(f.library.search(PROJECT, Some(from), None, 50).await.is_err(), "a listing started at {from}");
    }

    // And it is there again once the user lets agents see it.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", true).await.unwrap());
    assert!(f.library.shown(PROJECT, "tasks/002-b.md").await.unwrap().is_some());
    assert_eq!(hit_paths(&f.library.search(PROJECT, None, Some("private needle"), 50).await.unwrap()), ["tasks/002-b.md"]);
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
        let refused = f.library.append(PROJECT, path, "the Driver's line\n", Writer::Driver).await.expect_err("the Driver added to a file it may not read");
        assert!(format!("{refused:#}").contains("may not read"), "{path}: {refused:#}");
    }
    assert_eq!(f.on_disk("tasks/002-b.md"), private.render());
    for path in ["env/prod.env", "tasks/.env", "notes/.ssh/config", "keys/deploy.pem"] {
        assert!(!f.root().join(path).exists(), "{path} was made");
    }
    assert_eq!(f.history().len(), commits, "a refused write left a commit");

    // The Driver writes it again once the user lets agents see it.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "tasks/002-b.md", true).await.unwrap());
    f.library.append(PROJECT, "tasks/002-b.md", "A line of the Driver's.", Writer::Driver).await.unwrap();
    assert!(f.on_disk("tasks/002-b.md").ends_with("A line of the Driver's."));
}

/// The project's library by its files' names and what the index says each
/// is about: this project's rows and no other's, without the files an agent
/// may not see, and with every recognised credential out of a description.
#[cfg(unix)]
#[tokio::test]
async fn the_librarys_files_are_named_with_what_the_index_says_of_them() {
    let f = fixture().await;
    let token = token();
    f.storage.upsert_project("other", "other", None, None, None).await.unwrap();
    for (project, path, about) in [
        (PROJECT, "notes/b.md", "How the export is built"),
        (PROJECT, "notes/a.md", "Decisions about the CSV"),
        (PROJECT, "notes/key.md", &format!("Deploys with {token} since March")[..]),
        (PROJECT, "notes/private.md", "The user's own diary"),
        (PROJECT, "env/prod.env", "Production settings"),
        (PROJECT, "notes/.ssh/config", "Hosts"),
        ("other", "notes/theirs.md", "Another project's plan"),
        ("_globals", "tasks.md", "Everyone's tasks"),
    ] {
        f.storage.upsert_cl_index(project, path, about, None).await.unwrap();
    }
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "notes/private.md", false).await.unwrap());

    let described = f.library.described(PROJECT).await.unwrap();
    let listed: Vec<(&str, &str)> = described.iter().map(|file| (file.path.as_str(), file.about.as_str())).collect();
    assert_eq!(listed[..2], [("notes/a.md", "Decisions about the CSV"), ("notes/b.md", "How the export is built")], "{listed:?}");
    assert_eq!(listed.len(), 3, "a file that is not this project's, or not for an agent's eyes, is named: {listed:?}");
    assert!(listed[2].0 == "notes/key.md" && listed[2].1.starts_with("Deploys with [redacted: ") && listed[2].1.ends_with(" since March") && free_of(&token, listed[2].1), "{listed:?}");

    // The rule of the moment: a file the user lets agents see again is named again.
    assert!(f.storage.set_cl_agent_visibility(PROJECT, "notes/private.md", true).await.unwrap());
    assert_eq!(f.library.described(PROJECT).await.unwrap().len(), 4);
    // The other project's are its own; the shared part of the library is no project's.
    let theirs = f.library.described("other").await.unwrap();
    assert_eq!(theirs.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(), ["notes/theirs.md"]);
    assert!(f.library.described("_globals").await.is_err() && f.library.described("").await.is_err());
    assert!(f.library.described("nobody").await.unwrap().is_empty());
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
async fn an_addition_joins_the_file_as_it_is_and_replaces_nothing() {
    let f = fixture().await;
    let path = "driver/summary.md";
    f.library.append(PROJECT, path, "## 2026-11-10\n\nPlanned three tasks.", Writer::Driver).await.unwrap();
    // Someone else changes the file; the next addition is joined to that.
    fs::write(f.root().join(path), "## 2026-11-10\n\nPlanned three tasks. (Two, in the end.)\n").unwrap();
    f.library.append(PROJECT, path, "## 2026-11-11\n\nOne shipped.", Writer::Driver).await.unwrap();
    assert_eq!(
        f.on_disk(path),
        "## 2026-11-10\n\nPlanned three tasks. (Two, in the end.)\n\n## 2026-11-11\n\nOne shipped."
    );
}

#[tokio::test]
async fn paths_outside_the_project_and_the_shared_library_are_refused() {
    let f = fixture().await;
    fs::write(f.dir.path().join("library/secret-notes.md"), "not this project's\n").unwrap();
    for path in ["../secret-notes.md", "/etc/hosts", "tasks/../../secret-notes.md", ""] {
        assert!(f.library.read(PROJECT, path).await.is_err(), "read {path:?}");
        assert!(f.library.write(PROJECT, path, "x", Seen::Nothing, Writer::Driver).await.is_err(), "wrote {path:?}");
        assert!(f.library.append(PROJECT, path, "x", Writer::Driver).await.is_err(), "appended to {path:?}");
    }
    // The cross-project part of the library is not this area's to touch.
    assert!(f.library.read("_globals", "tasks.md").await.is_err());
    assert!(f.library.write("_globals", "tasks.md", "x", Seen::Nothing, Writer::Driver).await.is_err());
    assert!(f.library.append("_globals", "tasks.md", "x", Writer::Driver).await.is_err());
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
    let said = f.library.append(PROJECT, "driver/summary.md", "One line.", Writer::Driver).await.expect("an addition that was saved was reported as one that was not made");
    assert!(said.contains("NOT indexed") && library::not_indexed(&said), "{said}");
    assert_eq!(f.on_disk("driver/summary.md").matches("One line.").count(), 1);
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
