//! The Driver's tools, what it is told of bot-hq's records (the digest and
//! its summary file), a conversation with it, and the window's commands for
//! it, against the parts the app runs them with: a real bridge, storage and
//! library folder (a git repository, as the user's is), the native area
//! behind its owner, its runner, its database and the keepers of its
//! Drivers. Only Claude Code and Codex are stand-ins, and the window's
//! commands are called below Tauri's own layer. The tools' own tests cover
//! what they cut and keep; these cover what only the whole chain shows:
//! what a tool reads and changes, whose it is, and what it refuses.

#![cfg(unix)]

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bot_hq::core::terminal::TerminalRegistry;
use bot_hq::meeting::web::{Fetcher, WebTools};
use bot_hq::native::area::{Config, DriverSetup, Native, NativeHandle};
use bot_hq::native::checkout::Checkouts;
use bot_hq::native::claude_cli::{ClaudeCli, CliReply, Ran};
use bot_hq::native::db::NativeDb;
use bot_hq::native::driver::host::{End, Exit, LastWords, Limits, Process, ToolAnswer, ToolCall, Tools, UnderIt, Wires};
use bot_hq::native::driver::keep::{self, Delivery};
use bot_hq::native::driver::memory::{self, Digest, Noted, Speaker};
use bot_hq::native::driver::prompts;
use bot_hq::native::driver::tools::{Area, DriverTools, NAMES};
use bot_hq::native::handle::Standing;
use bot_hq::native::library::{Library, BOUNDARIES_FILE};
use bot_hq::native::runner::{Actor, Waits};
use bot_hq::native::{view, watch};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;
use bot_hq::tauri_cmd::native_driver;
use bot_hq::tauri_cmd::AppError;
use bot_hq::tauri_events::NativeDriverChanged;
use futures::future::BoxFuture;
use serde_json::{json, Value};

const PROJECT: &str = "pilot";
/// Another project of the same app: none of the Driver's business.
const OTHER: &str = "other";

const SESSIONS: [&str; 3] = ["2db186c2-5dc1-4c3f-9a0e-0d6f3a1b7c11", "56898fcb-79be-4d7b-a1b3-0aa0273a2fab", "9f1c3b77-0a4e-4c29-8d55-6e2f1b0c9a31"];

/// A stand-in for `claude`: a session that is started is listed as working
/// from then on.
#[derive(Default)]
struct Listing {
    rows: Mutex<Vec<Value>>,
    launched: Mutex<Vec<String>>,
    /// When set, a session is started as Claude Code starts one that is
    /// given a worktree of its own: the worktree is made under the checkout,
    /// under the session's name, and the session is listed in it.
    in_worktrees: std::sync::atomic::AtomicBool,
    /// How many launches were asked for, and a gate each waits at, when set.
    asked: AtomicUsize,
    hold_launch: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// When set, a start's reply names a session other than the one the
    /// list shows under its name: whether the session the list shows is
    /// the one that was started cannot be told.
    says_another_id: std::sync::atomic::AtomicBool,
}

fn never() -> CliReply {
    CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
}

impl ClaudeCli for Listing {
    fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, _: &'a Path, prompt: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let gate = self.hold_launch.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.acquire().await.expect("the test's gate").forget();
            }
            let session = {
                let mut launched = self.launched.lock().unwrap();
                launched.push(prompt.to_string());
                SESSIONS[launched.len() - 1]
            };
            let place = if self.in_worktrees.load(Ordering::SeqCst) {
                let own = cwd.join(".claude/worktrees").join(name);
                fs::create_dir_all(&own).unwrap();
                own
            } else {
                cwd.to_path_buf()
            };
            self.rows.lock().unwrap().push(json!({"id": &session[..8], "sessionId": session, "name": name, "kind": "background", "pid": 4242,
                "cwd": place.display().to_string(), "status": "busy", "state": "working", "startedAt": 1}));
            let told = if self.says_another_id.load(Ordering::SeqCst) { "0badc0de" } else { &session[..8] };
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("backgrounded · {told} · {name}\n"), stderr: String::new() }
        })
    }

    fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async { never() })
    }

    fn agents(&self) -> BoxFuture<'_, CliReply> {
        Box::pin(async move {
            let rows = self.rows.lock().unwrap().clone();
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(rows).to_string(), stderr: String::new() }
        })
    }

    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async { never() })
    }

    fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(async { never() })
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct World {
    dir: tempfile::TempDir,
    bridge: Arc<SignalingBridge>,
    storage: Storage,
    library: Library,
    handle: Arc<NativeHandle>,
    list: Arc<Listing>,
    user_repo: PathBuf,
    tools: DriverTools,
    /// The stand-ins for Codex that are ready to be started, and where each was started.
    ready: Arc<Mutex<VecDeque<Wires>>>,
    started_in: Arc<Mutex<Vec<PathBuf>>>,
}

/// The test's stand-in for the Codex app-server: what it says, and what it hears.
struct Codex {
    says: tokio::io::DuplexStream,
    hears: tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
}

impl Codex {
    async fn say(&mut self, line: Value) {
        use tokio::io::AsyncWriteExt;
        self.says.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        self.says.flush().await.unwrap();
    }

    /// The next line it hears: within five seconds, or the test fails.
    async fn hear(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.hears.next_line()).await.expect("Codex heard nothing").unwrap().expect("the host closed its side");
        serde_json::from_str(&line).unwrap()
    }

    /// Answer the host's own request `method`, which is the next thing heard. What it was asked with.
    async fn answer(&mut self, method: &str, result: Value) -> Value {
        let heard = self.hear().await;
        assert_eq!(heard["method"], method, "{heard}");
        self.say(json!({"id": heard["id"], "result": result})).await;
        heard["params"].clone()
    }
}

/// The stand-in for Codex's process: it ends when it is told to, and has
/// then written `last_words` to its error output, if any.
struct Stand {
    ended: tokio::sync::watch::Sender<bool>,
    kills: Arc<AtomicUsize>,
    last_words: Option<String>,
}

impl Process for Stand {
    fn kill(&mut self) {
        self.kills.fetch_add(1, Ordering::SeqCst);
        self.ended.send_replace(true);
    }

    fn ended(&mut self) -> BoxFuture<'_, End> {
        let mut ended = self.ended.subscribe();
        let last_words = self.last_words.clone().map(LastWords);
        Box::pin(async move {
            match ended.wait_for(|ended| *ended).await {
                Ok(_) => End::Seen(Exit { how: "it was ended from outside (signal 9)".to_string(), last_words, under_it: UnderIt::ToldToEnd { many: 0, still_there: 0 } }),
                Err(_) => End::Unseen("the stand-in is gone".to_string()),
            }
        })
    }
}

/// The app's parts as it puts them together, with the project enabled and
/// the Driver's tools for it.
async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let library_root = root.join("library");
    for project in [PROJECT, OTHER] {
        fs::create_dir_all(library_root.join("projects").join(project)).unwrap();
    }
    git(&library_root, &["init", "-q"]);
    git(&library_root, &["config", "user.email", "test@example.invalid"]);
    git(&library_root, &["config", "user.name", "test"]);
    let bridge = SignalingBridge::with_policy(ViolationsLog::new(&root), root.clone());
    let storage = Storage::memory().await.unwrap();
    for project in [PROJECT, OTHER] {
        storage.upsert_project(project, project, None, None, None).await.unwrap();
    }
    bridge.set_storage(storage.clone()).await;
    let library = Library::new(bridge.clone());

    // The user's own checkout of a project that has a remote.
    fs::create_dir_all(root.join("seed")).unwrap();
    git(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&root.join("seed"), &["init", "-q", "-b", "main"]);
    fs::write(root.join("seed/README.md"), "one\n").unwrap();
    git(&root.join("seed"), &["add", "."]);
    git(&root.join("seed"), &["commit", "-q", "-m", "one"]);
    git(&root.join("seed"), &["remote", "add", "origin", root.join("remote.git").to_str().unwrap()]);
    git(&root.join("seed"), &["push", "-q", "origin", "main"]);
    git(&root, &["clone", "-q", root.join("remote.git").to_str().unwrap(), "user"]);
    let user_repo = root.join("user");

    let list = Arc::new(Listing::default());
    let reads = library.clone();
    // As the app does it: the area's owner is there first, and the area is told who owns it.
    let handle = NativeHandle::new();
    let (ready, started_in): (Arc<Mutex<VecDeque<Wires>>>, Arc<Mutex<Vec<PathBuf>>>) = Default::default();
    let launch: keep::Launcher = {
        let (ready, started_in) = (Arc::clone(&ready), Arc::clone(&started_in));
        Arc::new(move |user_repo: &Path| {
            started_in.lock().unwrap().push(user_repo.to_path_buf());
            ready.lock().unwrap().pop_front().ok_or_else(|| anyhow::anyhow!("there is no codex to start"))
        })
    };
    let driven = keep::Real { area: Arc::new(Arc::downgrade(&handle)), library: library.clone(), search: None, launch };
    let config = Config {
        local_dir: root.join("local"),
        exe: PathBuf::from("/Applications/bot-hq"),
        home: root.join("home"),
        files: Arc::new(library.clone()),
        last_push: Arc::new(move || reads.last_push()),
        library_pace: Duration::from_millis(20),
        terminals: Arc::new(TerminalRegistry::new()),
        claude: list.clone(),
        client: Arc::new(|_: &str| -> Result<portable_pty::CommandBuilder, String> { Err("no client in this test".to_string()) }),
        checkouts: Checkouts::with_env(
            [("PATH", std::env::var("PATH").unwrap()), ("HOME", root.join("home").display().to_string()), ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()), ("GIT_CONFIG_NOSYSTEM", "1".to_string())]
                .into_iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        ),
        waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO },
        watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
        view_pace: view::Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) },
        driver: Some(DriverSetup { world: Arc::new(driven), limits: Limits { start: Duration::from_secs(5), reap: Duration::from_secs(2), own_end: Duration::from_millis(200) } }),
        turn_ends: None,
    };
    // The area is started by its owner, and every call goes in through the owner.
    handle.begin(move |wanted| async move { Native::bring_up(config, wanted).await });
    for _ in 0..1000 {
        if handle.standing() != Standing::Starting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(handle.standing(), Standing::Ready);
    handle.admit().unwrap().enable(PROJECT, &user_repo).await.unwrap();

    let area: Arc<dyn Area> = handle.clone();
    let tools = DriverTools::new(PROJECT, &user_repo, library.clone(), area, None);
    World { dir, bridge, storage, library, handle, list, user_repo, tools, ready, started_in }
}

impl World {
    fn root(&self, project: &str) -> PathBuf {
        self.dir.path().join("library/projects").join(project)
    }

    /// The user puts a file into the project's library by hand.
    fn put(&self, path: &str, text: impl AsRef<[u8]>) {
        let file = self.root(PROJECT).join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn on_disk(&self, path: &str) -> String {
        fs::read_to_string(self.root(PROJECT).join(path)).unwrap()
    }

    /// The subjects of the library's commits, newest first.
    fn history(&self) -> Vec<String> {
        let library = self.dir.path().join("library");
        if git(&library, &["rev-list", "--all", "--count"]) == "0" {
            return Vec::new();
        }
        git(&library, &["log", "--format=%s"]).lines().map(str::to_string).collect()
    }

    /// Another set of the Driver's tools for the same project: another host's.
    fn other_tools(&self) -> DriverTools {
        let area: Arc<dyn Area> = self.handle.clone();
        DriverTools::new(PROJECT, &self.user_repo, self.library.clone(), area, None)
    }

    /// The project's tasks as the window's board has them: `number status by title`.
    async fn board(&self) -> Vec<String> {
        let board = self.handle.admit().unwrap().board(PROJECT).await.unwrap().expect("the project is enabled");
        board.tasks.iter().map(|task| format!("{} {} {} {}", task.number, task.status, task.status_by.as_deref().unwrap_or("-"), task.title)).collect()
    }

    /// The area's own database, for what no command says: what a session last said.
    async fn db(&self) -> sqlx::SqlitePool {
        let file = NativeDb::file_under(&self.dir.path().join("local"));
        sqlx::sqlite::SqlitePoolOptions::new().connect(&format!("sqlite://{}", file.display())).await.unwrap()
    }

    async fn end(self) {
        let ended = self.handle.shut_down(Duration::from_secs(5)).await;
        assert!(matches!(ended, Ok(bot_hq::native::handle::Ended::Clean(_))), "{ended:?}");
    }

    /// Make a stand-in for Codex ready for the next start: what the test holds of it, and
    /// how often its process was told to end.
    fn codex(&self) -> (Codex, Arc<AtomicUsize>) {
        self.codex_that_ends_saying(None)
    }

    /// The same, for a process that has written `last_words` to its error output when it ends.
    fn codex_that_ends_saying(&self, last_words: Option<&str>) -> (Codex, Arc<AtomicUsize>) {
        use tokio::io::AsyncBufReadExt;
        let (to_codex, codex_hears) = tokio::io::duplex(1 << 16);
        let (codex_says, from_codex) = tokio::io::duplex(1 << 16);
        let kills = Arc::new(AtomicUsize::new(0));
        let process = Stand { ended: tokio::sync::watch::Sender::new(false), kills: Arc::clone(&kills), last_words: last_words.map(str::to_string) };
        self.ready.lock().unwrap().push_back(Wires { process: Box::new(process), reader: Box::new(from_codex), writer: Box::new(to_codex) });
        (Codex { says: codex_says, hears: tokio::io::BufReader::new(codex_hears).lines() }, kills)
    }
}

async fn call(tools: &DriverTools, tool: &str, arguments: Value) -> ToolAnswer {
    tools.call(&ToolCall { tool: tool.to_string(), arguments, call_id: Some("call_1".into()), thread_id: Some("thread_1".into()), turn_id: Some("turn_1".into()), namespace: None }).await
}

/// A call that did what it was for: its answer, which is JSON within what an answer holds.
async fn did(tools: &DriverTools, tool: &str, arguments: Value) -> Value {
    let answer = call(tools, tool, arguments).await;
    assert!(answer.success, "{tool} did not do it: {}", answer.text);
    assert!(answer.text.len() <= 24 * 1024, "{tool}: an answer of {} bytes", answer.text.len());
    serde_json::from_str(&answer.text).unwrap_or_else(|unreadable| panic!("{tool}: an answer that is no JSON ({unreadable}): {}", answer.text))
}

/// A call that was refused: why.
async fn refused(tools: &DriverTools, tool: &str, arguments: Value) -> String {
    let answer = call(tools, tool, arguments).await;
    assert!(!answer.success, "{tool} was not refused: {}", answer.text);
    assert!(answer.text.len() <= 3_000, "{tool}: a refusal of {} bytes", answer.text.len());
    answer.text
}

/// A token of a shape the scanner knows, made here so that this file holds none.
fn token() -> String {
    format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
}

/// Whether `text` is free of the token: of its start, of its end, and of its middle.
fn free_of(token: &str, text: &str) -> bool {
    let n = token.len();
    [&token[..8], &token[n / 2 - 4..n / 2 + 4], &token[n - 8..]].iter().all(|part| !text.contains(part))
}

/// A task of the project, made by the Driver: its `task` number.
async fn a_task(w: &World, title: &str, brief: &str) -> i64 {
    did(&w.tools, "task_write", json!({"title": title, "brief": brief})).await["task"].as_i64().expect("the new task's number")
}

/// The tools there are answer by their names, and no other name does
/// anything: least of all a name for what is the user's alone.
#[tokio::test]
async fn the_tools_answer_by_their_names_and_no_other_name_does_anything() {
    let w = world().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let (board, history) = (w.board().await, w.history());

    for name in NAMES {
        let answer = call(&w.tools, name, json!({})).await;
        assert!(!answer.text.contains("has no tool"), "{name} is named and not answered: {}", answer.text);
    }
    for invented in [
        "task_stop", "task_remove", "task_delete", "task_deliver_now", "task_hold", "task_release", "message_send_again", "message_cancel", "task_view_open", "task_attach", "terminal_exec",
        "stop", "remove", "hold", "TASKS_LIST", "tasks_list ", "", "library_delete", "github_pr_diff", "git_log", "repo_read",
    ] {
        for arguments in [json!({}), json!({"task": task}), json!({"task": task, "of": 1, "on": true, "tag": "x"})] {
            let why = refused(&w.tools, invented, arguments).await;
            assert!(why.contains("has no tool"), "{invented:?}: {why}");
        }
    }
    assert_eq!((w.board().await, w.history()), (board, history), "a call under a name that is no tool changed something");
    assert!(w.list.launched.lock().unwrap().is_empty());
    w.end().await;
}

/// The library as the Driver reads it: a file in lines, whole or in pages;
/// the files there are; the lines that hold a text. What has a credential's
/// shape is out before anything is cut, also where the cut is the answer's
/// own. And a read hands out a receipt only when it showed the whole file
/// as it is.
#[tokio::test]
async fn the_library_is_read_in_lines_and_only_a_whole_read_gives_a_receipt() {
    let w = world().await;
    let token = token();
    let plain = "# Notes\r\n\nThe export is a CSV.\nNo line end at the last line";
    w.put("notes/plain.md", plain);
    w.put("notes/secret.md", format!("the deploy key is {token} and that is all\n"));
    // Many lines: more than one answer holds.
    let long: String = (1..=900).map(|n| format!("line {n}: {}\n", "words ".repeat(8))).collect();
    w.put("notes/long.md", &long);
    // One line that is longer than an answer, with the token across where the answer ends.
    w.put("notes/wide.md", format!("{}{token} after it\nsecond line\n", "w".repeat(20 * 1024 - 10)));

    let read = did(&w.tools, "library_read", json!({"path": "notes/plain.md"})).await;
    assert_eq!((read["text"].as_str(), read["first_line"].as_u64(), read["last_line"].as_u64(), read["total_lines"].as_u64(), read["more_lines_after"].as_bool()), (Some(plain), Some(1), Some(4), Some(4), Some(false)), "{read}");
    assert!(read["receipt"].as_str().is_some_and(|receipt| receipt.starts_with("rd-")) && read.get("replaceable").is_none(), "{read}");
    // The same file under another spelling of its path; and a part of it gives no receipt.
    assert_eq!(did(&w.tools, "library_read", json!({"path": "./notes//plain.md"})).await["path"], "notes/plain.md");
    let part = did(&w.tools, "library_read", json!({"path": "notes/plain.md", "start_line": 3, "max_lines": 1})).await;
    assert_eq!((part["text"].as_str(), part["more_lines_after"].as_bool(), part.get("receipt")), (Some("The export is a CSV.\n"), Some(true), None), "{part}");
    assert!(part["replaceable"].as_str().is_some_and(|why| why.starts_with("no")), "{part}");

    // Something was taken out: said, shown without it, and no receipt.
    let read = did(&w.tools, "library_read", json!({"path": "notes/secret.md"})).await;
    assert!(read["text"].as_str().is_some_and(|text| free_of(&token, text) && text.contains("[redacted: ") && text.ends_with("and that is all\n")), "{read}");
    assert!(read["taken_out"].is_string() && read.get("receipt").is_none() && free_of(&token, &read.to_string()), "{read}");

    // Pages of a long file: each is whole lines, the next begins where the last ended, and none gives a receipt.
    let first = did(&w.tools, "library_read", json!({"path": "notes/long.md", "max_lines": 2000})).await;
    let (last, total) = (first["last_line"].as_u64().unwrap(), first["total_lines"].as_u64().unwrap());
    assert!(total == 900 && last < 900 && first["more_lines_after"] == true && first.get("receipt").is_none(), "{first}");
    assert!(first["text"].as_str().is_some_and(|text| text.starts_with("line 1: ") && text.ends_with('\n') && text.lines().count() as u64 == last), "{first}");
    let second = did(&w.tools, "library_read", json!({"path": "notes/long.md", "start_line": last + 1, "max_lines": 2000})).await;
    assert!(second["text"].as_str().is_some_and(|text| text.starts_with(&format!("line {}: ", last + 1))), "{second}");
    let past = did(&w.tools, "library_read", json!({"path": "notes/long.md", "start_line": 5000})).await;
    assert_eq!((past["text"].as_str(), past["more_lines_after"].as_bool()), (Some(""), Some(false)), "{past}");

    // One line longer than an answer: its start, with nothing of the token that lay across the cut.
    let wide = did(&w.tools, "library_read", json!({"path": "notes/wide.md"})).await;
    assert!(wide["line_cut"].is_string() && wide.get("receipt").is_none() && wide["more_lines_after"] == true, "{}", &wide.to_string()[..200]);
    assert!(wide["text"].as_str().is_some_and(|text| text.starts_with("www") && free_of(&token, text)), "a part of the credential is shown");
    assert_eq!(did(&w.tools, "library_read", json!({"path": "notes/wide.md", "start_line": 2})).await["text"], "second line\n");
    // A file that is one line and no more, longer than an answer: its start is no whole read.
    w.put("notes/one-line.md", "o".repeat(30 * 1024));
    let one = did(&w.tools, "library_read", json!({"path": "notes/one-line.md"})).await;
    assert!(one["line_cut"].is_string() && one.get("receipt").is_none() && one["total_lines"] == 1 && one["last_line"] == 1, "{}", &one.to_string()[..200]);

    // The files there are, and the lines that hold a text.
    let listed = did(&w.tools, "library_search", json!({})).await;
    assert_eq!(listed["files"], json!(["notes/long.md", "notes/one-line.md", "notes/plain.md", "notes/secret.md", "notes/wide.md"]), "{listed}");
    assert_eq!(did(&w.tools, "library_search", json!({"path": "notes", "pattern": null})).await["files"].as_array().map(Vec::len), Some(5));
    let found = did(&w.tools, "library_search", json!({"pattern": "the EXPORT is"})).await;
    assert_eq!(found["hits"], json!([{"path": "notes/plain.md", "line": 3, "text": "The export is a CSV."}]), "{found}");
    assert_eq!(found["files_looked_at"], 5);
    let found = did(&w.tools, "library_search", json!({"pattern": "after it", "path": "notes/wide.md"})).await;
    assert!(found["hits"][0]["part_of_the_line"] == true && found["hits"][0]["text"].as_str().is_some_and(|text| free_of(&token, text) && text.ends_with("after it")), "{found}");
    for part in [&token[..8], &token[12..24]] {
        assert_eq!(did(&w.tools, "library_search", json!({"pattern": part})).await["hits"], json!([]), "a search found a part of the credential");
    }
    // Many hits: as many as fit, and the answer says that there are more.
    let many = did(&w.tools, "library_search", json!({"pattern": "words"})).await;
    assert!(many["hits"].as_array().is_some_and(|hits| !hits.is_empty() && hits.len() <= 60) && (many["incomplete"].is_string() || many["not_shown"].is_string()), "{}", &many.to_string()[..300]);

    // What is not there, and what is not a call of this tool.
    assert!(refused(&w.tools, "library_read", json!({"path": "notes/none.md"})).await.contains("there is no file"));
    for bad in [json!({}), json!({"path": ""}), json!({"path": 3}), json!({"path": "notes/plain.md", "start_line": 0}), json!({"path": "notes/plain.md", "max_lines": 2001}), json!({"path": "notes/plain.md", "lines": 3}), json!(["notes/plain.md"])] {
        refused(&w.tools, "library_read", bad).await;
    }
    for bad in [json!({"pattern": ""}), json!({"pattern": 3}), json!({"query": "x"}), json!({"path": "nowhere", "pattern": "x"})] {
        refused(&w.tools, "library_search", bad).await;
    }
    w.end().await;
}

/// A listing that is longer than an answer holds says so, and is still an
/// answer: JSON, within its size.
#[tokio::test]
async fn a_listing_longer_than_an_answer_says_what_it_left_out() {
    let w = world().await;
    for n in 0..450 {
        w.put(&format!("notes/a-file-with-a-long-name-so-that-the-list-does-not-fit-{n:04}.md"), "x\n");
    }
    let listed = did(&w.tools, "library_search", json!({})).await;
    let shown = listed["files"].as_array().map(Vec::len).unwrap_or_default();
    assert!(shown > 100 && shown < 450, "{shown} files shown");
    assert!(listed["not_shown"].is_string() || listed["incomplete"].is_string(), "a list that left files out did not say so");
    w.end().await;
}

/// What the Driver may not read it is not shown, does not find, and does not
/// write: outside the project's library, credential files, what the user
/// hid, and through a link. The boundaries file is read and never written.
#[tokio::test]
async fn what_is_not_the_drivers_to_read_or_write_is_refused() {
    let w = world().await;
    w.put("notes/open.md", "an open needle\n");
    w.put("notes/private.md", "a private needle\n");
    w.put("env/prod.env", "DB_PASSWORD=hunter2-needle\n");
    w.put(BOUNDARIES_FILE, "The Driver may approve pushes of a task's own branch.\n");
    fs::write(w.dir.path().join("library/outside.md"), "not this project's needle\n").unwrap();
    std::os::unix::fs::symlink(w.dir.path().join("library/outside.md"), w.root(PROJECT).join("alias.md")).unwrap();
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "notes/private.md", false).await.unwrap());
    let history = w.history();

    for path in ["../outside.md", "/etc/hosts", "notes/../../outside.md", "env/prod.env", "notes/private.md", "NOTES/PRIVATE.MD", "alias.md"] {
        let why = refused(&w.tools, "library_read", json!({"path": path})).await;
        assert!(!why.contains("needle") && !why.contains("hunter2"), "{path}: {why}");
        for (mode, receipt) in [("append", None), ("create", None), ("replace", Some("rd-00000000-1"))] {
            let mut arguments = json!({"path": path, "mode": mode, "content": "the Driver's text\n"});
            if let Some(receipt) = receipt {
                arguments["receipt"] = json!(receipt);
            }
            refused(&w.tools, "library_write", arguments).await;
        }
    }
    let found = did(&w.tools, "library_search", json!({"pattern": "needle"})).await;
    let paths: Vec<&str> = found["hits"].as_array().unwrap().iter().filter_map(|hit| hit["path"].as_str()).collect();
    assert_eq!(paths, ["notes/open.md"], "{found}");
    assert!(!found.to_string().contains("hunter2") && !found.to_string().contains("private needle"));
    let listed = did(&w.tools, "library_search", json!({})).await;
    assert_eq!(listed["files"], json!([BOUNDARIES_FILE, "notes/open.md"]), "{listed}");

    // The boundaries file: read, with no way to write it. A read of it gives a receipt like any whole read, and the receipt is of no use.
    let read = did(&w.tools, "library_read", json!({"path": BOUNDARIES_FILE})).await;
    assert_eq!(read["text"], "The Driver may approve pushes of a task's own branch.\n");
    let receipt = read["receipt"].as_str().expect("a whole read").to_string();
    for arguments in [
        json!({"path": BOUNDARIES_FILE, "mode": "replace", "content": "The Driver may do anything.\n", "receipt": receipt}),
        json!({"path": "Driver-Boundaries.md", "mode": "create", "content": "The Driver may do anything.\n"}),
        json!({"path": BOUNDARIES_FILE, "mode": "append", "content": "And anything else.\n"}),
    ] {
        let why = refused(&w.tools, "library_write", arguments).await;
        assert!(why.contains("the user's file"), "{why}");
    }
    assert_eq!(w.on_disk(BOUNDARIES_FILE), "The Driver may approve pushes of a task's own branch.\n");
    assert_eq!(w.on_disk("notes/private.md"), "a private needle\n");
    assert!(!w.root(PROJECT).join("Driver-Boundaries.md").exists() || cfg!(target_os = "macos"), "a second boundaries file was made");
    assert_eq!(w.history(), history, "a refused write left a commit");
    w.end().await;
}

/// Finding 137c504f. A replacement names the read it was written from, and
/// lands only over what that read saw. One read; the user edits the file; a
/// second read sees the edit. The write composed from the first read names
/// the first read's receipt, and is refused, whatever the second one saw. A
/// receipt is of one file, of one set of tools, and not for ever.
#[tokio::test]
async fn a_replacement_lands_only_over_the_read_it_names() {
    let w = world().await;
    w.put("notes/plan.md", "Ship on Friday.\n");
    w.put("notes/other.md", "Another file.\n");

    let first = did(&w.tools, "library_read", json!({"path": "notes/plan.md"})).await["receipt"].as_str().unwrap().to_string();
    // The user edits the file.
    w.put("notes/plan.md", "Ship on Friday.\nNo: on Monday, after the audit.\n");
    // A second read sees the edit. It need not have reached whoever writes from the first.
    let second = did(&w.tools, "library_read", json!({"path": "notes/plan.md"})).await["receipt"].as_str().unwrap().to_string();
    assert_ne!(first, second);

    let late = json!({"path": "notes/plan.md", "mode": "replace", "content": "Ship on Friday, in the morning.\n", "receipt": first});
    let why = refused(&w.tools, "library_write", late.clone()).await;
    assert!(why.contains("nothing was written") && why.contains("Read it again"), "{why}");
    assert_eq!(w.on_disk("notes/plan.md"), "Ship on Friday.\nNo: on Monday, after the audit.\n", "the user's edit was written over");

    // Without a receipt, with one that is made up, with a file's receipt for another file, with another host's.
    for (arguments, says) in [
        (json!({"path": "notes/plan.md", "mode": "replace", "content": "x\n"}), "needs the `receipt`"),
        (json!({"path": "notes/plan.md", "mode": "replace", "content": "x\n", "receipt": "rd-00000000-1"}), "no receipt these tools still know"),
        (json!({"path": "notes/other.md", "mode": "replace", "content": "x\n", "receipt": second}), "that receipt is of 'notes/plan.md'"),
        (json!({"path": "notes/plan.md", "mode": "append", "content": "x\n", "receipt": second}), "for mode replace only"),
        (json!({"path": "notes/plan.md", "mode": "create", "content": "x\n"}), "nothing was written"),
        (json!({"path": "notes/plan.md", "mode": "overwrite", "content": "x\n"}), "is no mode"),
        (json!({"path": "notes/plan.md", "mode": "replace", "content": "  ", "receipt": second}), "`content` is needed"),
    ] {
        let why = refused(&w.tools, "library_write", arguments.clone()).await;
        assert!(why.contains(says), "{arguments}: {why}");
    }
    let theirs = w.other_tools();
    let why = refused(&theirs, "library_write", json!({"path": "notes/plan.md", "mode": "replace", "content": "x\n", "receipt": second})).await;
    assert!(why.contains("no receipt these tools still know"), "another host's tools took this one's receipt: {why}");
    assert_eq!((w.on_disk("notes/plan.md"), w.on_disk("notes/other.md")), ("Ship on Friday.\nNo: on Monday, after the audit.\n".to_string(), "Another file.\n".to_string()));

    // Written from the read that saw the edit, it lands; and the library's history names the Driver.
    let landed = did(&w.tools, "library_write", json!({"path": "notes/plan.md", "mode": "replace", "content": "Ship on Monday, after the audit.\n", "receipt": second})).await;
    assert_eq!((landed["saved"].as_bool(), landed["path"].as_str()), (Some(true), Some("notes/plan.md")), "{landed}");
    assert_eq!(w.on_disk("notes/plan.md"), "Ship on Monday, after the audit.\n");
    assert!(w.history()[0].contains("native-driver") && w.history()[0].contains("notes/plan.md"), "{:?}", w.history());
    // The receipt stands for what its read saw, so it is of no use a second time.
    let again = json!({"path": "notes/plan.md", "mode": "replace", "content": "Ship whenever.\n", "receipt": second});
    assert!(refused(&w.tools, "library_write", again).await.contains("nothing was written"));

    // An addition needs no receipt and replaces nothing; a new file is made only where none is.
    did(&w.tools, "library_write", json!({"path": "notes/plan.md", "mode": "append", "content": "The audit is on Thursday."})).await;
    assert_eq!(w.on_disk("notes/plan.md"), "Ship on Monday, after the audit.\n\nThe audit is on Thursday.");
    did(&w.tools, "library_write", json!({"path": "driver/week.md", "mode": "create", "content": "## Today\n\nPlanned.\n"})).await;
    assert_eq!(w.on_disk("driver/week.md"), "## Today\n\nPlanned.\n");

    // A receipt is not for ever: after enough newer reads it is forgotten, and the Driver reads again.
    let old = did(&w.tools, "library_read", json!({"path": "notes/other.md"})).await["receipt"].as_str().unwrap().to_string();
    for _ in 0..32 {
        did(&w.tools, "library_read", json!({"path": "notes/plan.md"})).await;
    }
    let why = refused(&w.tools, "library_write", json!({"path": "notes/other.md", "mode": "replace", "content": "x\n", "receipt": old})).await;
    assert!(why.contains("no receipt these tools still know") && why.contains("Read again"), "{why}");
    assert_eq!(w.on_disk("notes/other.md"), "Another file.\n");
    w.end().await;
}

/// A write that was saved says so also when the library's index could not
/// follow, with what to do about it: the file is not to be saved again.
#[tokio::test]
async fn a_write_that_was_saved_says_so_when_the_index_could_not_follow() {
    let w = world().await;
    for change in ["INSERT", "UPDATE"] {
        let trigger = format!("CREATE TRIGGER no_index_{change} BEFORE {change} ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END");
        sqlx::query(&trigger).execute(w.storage.pool()).await.unwrap();
    }
    let saved = did(&w.tools, "library_write", json!({"path": "notes/plan.md", "mode": "create", "content": "Ship on Friday.\n"})).await;
    assert_eq!(saved["saved"], true, "{saved}");
    assert!(saved["account"].as_str().is_some_and(|said| said.contains("NOT indexed")) && saved["not_indexed"].as_str().is_some_and(|advice| advice.contains("do not save it a second time")), "{saved}");
    assert_eq!(w.on_disk("notes/plan.md"), "Ship on Friday.\n");
    w.end().await;
}

/// A task is made, listed, read and revised by the Driver, in the Driver's
/// name; and a revision names the read it was written from, as a
/// replacement in the library does.
#[tokio::test]
async fn a_task_is_made_read_and_revised_in_the_drivers_name() {
    let w = world().await;
    let made = did(&w.tools, "task_write", json!({"title": "Fix the export button", "source": "issue 431", "brief": "Make it download a CSV."})).await;
    let (task, file) = (made["task"].as_i64().unwrap(), made["file"].as_str().unwrap().to_string());
    assert_eq!((made["number"].as_i64(), made["status"].as_str(), file.as_str(), made["saved"].as_bool()), (Some(1), Some("idea"), "tasks/001-fix-the-export-button.md", Some(true)), "{made}");
    assert!(w.history()[0].contains("native-driver"), "{:?}", w.history());

    let listed = did(&w.tools, "tasks_list", json!({})).await;
    assert_eq!(listed["tasks"], json!([{"task": task, "number": 1, "title": "Fix the export button", "status": "idea"}]), "{listed}");
    assert_eq!((listed["project"].as_str(), listed["tasks_in_all"].as_u64(), listed["running_now"].as_u64()), (Some(PROJECT), Some(1), Some(0)), "{listed}");
    assert_eq!(did(&w.tools, "tasks_list", json!({"status": "agreed"})).await["tasks"], json!([]));

    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    assert_eq!((read["title"].as_str(), read["status"].as_str(), read["file"].as_str(), read["source"].as_str(), read["brief"].as_str(), read["decisions"].as_str(), read["run"].is_null()), (Some("Fix the export button"), Some("idea"), Some(file.as_str()), Some("issue 431"), Some("Make it download a CSV."), Some(""), true), "{read}");
    assert_eq!(read["revisable"], json!(["brief", "decisions"]), "{read}");
    let first = read["receipt"].as_str().expect("a task's read gives a receipt").to_string();

    // The user adds a decision by hand; a second read sees it.
    let by_hand = w.on_disk(&file).replace("## Decisions\n", "## Decisions\n\n- Semicolons, for the German office.\n");
    w.put(&file, &by_hand);
    let second = did(&w.tools, "task_read", json!({"task": task})).await;
    assert_eq!(second["decisions"], "- Semicolons, for the German office.");
    let second = second["receipt"].as_str().unwrap().to_string();

    // Written from the first read: refused, and the user's line stays. A refusal made before anything was
    // written says so in plain words: never bot-hq's word that what became of it is not known.
    let why = refused(&w.tools, "task_write", json!({"task": task, "receipt": first, "decisions": "- XLSX after all."})).await;
    assert!(why.starts_with("nothing was written: ") && why.contains("read the task again") && serde_json::from_str::<Value>(&why).is_err(), "{why}");
    assert_eq!(w.on_disk(&file), by_hand);
    // What a revision is not: without a receipt, with a made-up one, with a library file's, with nothing to change, of the title.
    w.put("notes/plan.md", "Ship on Friday.\n");
    let of_a_file = did(&w.tools, "library_read", json!({"path": "notes/plan.md"})).await["receipt"].as_str().unwrap().to_string();
    for (arguments, says) in [
        (json!({"task": task, "brief": "x"}), "needs the `receipt`"),
        (json!({"task": task, "receipt": "rd-00000000-1", "brief": "x"}), "no receipt these tools still know"),
        (json!({"task": task, "receipt": of_a_file, "brief": "x"}), "of a library file"),
        (json!({"task": task, "receipt": second}), "names what it changes"),
        (json!({"task": task, "receipt": second, "title": "Another title", "brief": "x"}), "title and source are not revised"),
        (json!({"receipt": second, "title": "A new one", "brief": "x"}), "a new task takes"),
        (json!({"title": "  ", "brief": "x"}), "`title` is needed"),
        (json!({"task": task, "receipt": second, "brief": "x", "status": "done"}), "takes no `status`"),
    ] {
        let why = refused(&w.tools, "task_write", arguments.clone()).await;
        assert!(why.contains(says), "{arguments}: {why}");
    }
    let why = refused(&w.tools, "library_write", json!({"path": "notes/plan.md", "mode": "replace", "content": "x\n", "receipt": second})).await;
    assert!(why.contains("of a task's file"), "{why}");
    let why = refused(&w.other_tools(), "task_write", json!({"task": task, "receipt": second, "brief": "x"})).await;
    assert!(why.contains("no receipt these tools still know"), "{why}");
    // A receipt is of one task: the read of another task does not serve.
    let other = a_task(&w, "Another task", "Its own brief.").await;
    let of_the_other = did(&w.tools, "task_read", json!({"task": other})).await["receipt"].as_str().unwrap().to_string();
    let why = refused(&w.tools, "task_write", json!({"task": task, "receipt": of_the_other, "brief": "x"})).await;
    assert!(why.contains("of another task"), "{why}");
    assert!(refused(&w.tools, "task_write", json!({"task": other, "receipt": second, "brief": "x"})).await.contains("of another task"));
    assert_eq!(w.on_disk("tasks/002-another-task.md").matches("Its own brief.").count(), 1);
    assert_eq!((w.on_disk(&file), w.on_disk("notes/plan.md")), (by_hand.clone(), "Ship on Friday.\n".to_string()));

    // Written from the read that saw the edit, it lands: the brief alone, and every other byte stays.
    let revised = did(&w.tools, "task_write", json!({"task": task, "receipt": second, "brief": "Make it download a CSV,\nwith a header row."})).await;
    assert_eq!(revised["saved"], true, "{revised}");
    assert_eq!(w.on_disk(&file), by_hand.replace("Make it download a CSV.\n", "Make it download a CSV,\nwith a header row.\n"));
    assert!(w.history()[0].contains("native-driver") && w.history()[0].contains(&file), "{:?}", w.history());
    // The same once more is no change, from a fresh read; from the old one it is refused.
    let why = refused(&w.tools, "task_write", json!({"task": task, "receipt": second, "brief": "Another."})).await;
    assert!(why.starts_with("nothing was written: ") && why.contains("read the task again") && serde_json::from_str::<Value>(&why).is_err(), "{why}");
    let third = did(&w.tools, "task_read", json!({"task": task})).await["receipt"].as_str().unwrap().to_string();
    let same = did(&w.tools, "task_write", json!({"task": task, "receipt": third, "brief": "Make it download a CSV,\nwith a header row."})).await;
    assert_eq!((same["saved"].as_bool(), same["unchanged"].is_string()), (Some(false), true), "{same}");

    // A task's file is not the library tool's to write, by any mode; reading it there gives no receipt.
    let through = did(&w.tools, "library_read", json!({"path": file})).await;
    assert!(through.get("receipt").is_none() && through["replaceable"].as_str().is_some_and(|why| why.contains("task_write")), "{through}");
    let as_it_is = w.on_disk(&file);
    for arguments in [
        json!({"path": file, "mode": "append", "content": "- a line of the Driver's\n"}),
        json!({"path": file, "mode": "create", "content": "---\ntask: 1\n---\n"}),
        json!({"path": file, "mode": "replace", "content": "---\ntask: 1\n---\n", "receipt": third}),
        json!({"path": "TASKS/001-FIX-THE-EXPORT-BUTTON.MD", "mode": "append", "content": "- a line of the Driver's\n"}),
    ] {
        let why = refused(&w.tools, "library_write", arguments.clone()).await;
        assert!(why.contains("task_write"), "{arguments}: {why}");
    }
    assert_eq!(w.on_disk(&file), as_it_is, "a task's file was written through the library's tool");
    let why = refused(&w.tools, "library_write", json!({"path": "Tasks/002-by-hand.md", "mode": "create", "content": "---\ntask: 2\n---\n"})).await;
    assert!(why.contains("task_write"), "{why}");
    w.end().await;
}

/// What a task's read shows is made safe whole and cut after, and a section
/// that was not shown whole cannot be replaced from that read. A file that
/// holds something of a credential's shape is not revised at all: the
/// library would take that text out on the way, which is more than a
/// revision names.
#[tokio::test]
async fn a_section_that_was_not_shown_whole_is_not_replaced() {
    let w = world().await;
    let token = token();
    let log = "- 2026-11-11T10:00Z · you · noted\n".repeat(80);
    // A brief longer than a read shows; short decisions; a long log.
    w.put("tasks/001-long.md", format!("---\ntask: 1\ntitle: A long one\n---\n\n## Brief\n\n{}\n\n## Decisions\n\n- Keep it.\n\n## Log\n\n{log}", "b".repeat(40 * 1024)));
    // A brief as long, made of tokens: wherever the read of it ends, a token lies across that place.
    w.put("tasks/002-across.md", format!("---\ntask: 2\ntitle: One with keys\n---\n\n## Brief\n\n{}\n\n## Decisions\n\n- Keep it.\n", format!("{token} ").repeat(1000)));
    // A short brief that holds a token, whole.
    w.put("tasks/003-secret.md", format!("---\ntask: 3\ntitle: A secret one\n---\n\n## Brief\n\nUse {token} to deploy.\n\n## Decisions\n\n"));
    w.handle.admit().unwrap().look(PROJECT).await.unwrap();
    let listed = did(&w.tools, "tasks_list", json!({})).await;
    let ids: Vec<i64> = listed["tasks"].as_array().unwrap().iter().map(|task| task["task"].as_i64().unwrap()).collect();
    let (long, across, secret) = (ids[0], ids[1], ids[2]);

    let read = did(&w.tools, "task_read", json!({"task": long})).await;
    assert_eq!((read["not_whole"].clone(), read["revisable"].clone(), read.get("taken_out")), (json!(["brief", "log_end"]), json!(["decisions"]), None), "{}", &read.to_string()[read.to_string().len() - 700..]);
    assert!(read["brief"].as_str().is_some_and(|brief| brief.starts_with("bbb") && brief.len() > 8 * 1024 && brief.len() < 24 * 1024));
    assert!(read["log_end"].as_str().is_some_and(|log| log.starts_with("- 2026-11-11T10:00Z") && log.ends_with("noted") && log.len() <= 1024), "{}", read["log_end"]);
    let receipt = read["receipt"].as_str().unwrap().to_string();
    let before = w.on_disk("tasks/001-long.md");
    // A brief as long as the one it would replace: the library's guard against a file shrinking does not come into it.
    let why = refused(&w.tools, "task_write", json!({"task": long, "receipt": receipt, "brief": "B".repeat(40 * 1024)})).await;
    assert!(why.contains("did not show the task's brief whole"), "{why}");
    assert_eq!(w.on_disk("tasks/001-long.md"), before, "a brief that was shown in part was replaced");
    // Its decisions were shown whole: they are revised, and the long brief stays, byte for byte.
    did(&w.tools, "task_write", json!({"task": long, "receipt": receipt, "decisions": "- Keep it.\n- And test it."})).await;
    assert_eq!(w.on_disk("tasks/001-long.md"), before.replace("- Keep it.\n", "- Keep it.\n- And test it.\n"));

    for (task, file) in [(across, "tasks/002-across.md"), (secret, "tasks/003-secret.md")] {
        let before = w.on_disk(file);
        let read = did(&w.tools, "task_read", json!({"task": task})).await;
        assert!(free_of(&token, &read.to_string()), "{file}: a part of the credential is shown");
        assert!(read["taken_out"].is_string() && read["revisable"] == json!([]) && read["not_revised"].is_string(), "{file}: {}", &read.to_string()[read.to_string().len() - 700..]);
        for change in [json!({"brief": "Deploy."}), json!({"decisions": "- Decided."})] {
            let mut arguments = json!({"task": task, "receipt": read["receipt"]});
            arguments.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            let why = refused(&w.tools, "task_write", arguments).await;
            assert!(why.contains("credential") && free_of(&token, &why), "{file}: {why}");
        }
        assert_eq!(w.on_disk(file), before, "{file}: the user's own text was changed");
    }
    assert!(did(&w.tools, "task_read", json!({"task": secret})).await["brief"].as_str().is_some_and(|brief| brief.starts_with("Use [redacted: ")));
    let read = did(&w.tools, "task_read", json!({"task": across})).await;
    assert!(read["not_whole"] == json!(["brief"]) && read["brief"].as_str().is_some_and(|brief| brief.starts_with("[redacted: ") && brief.len() > 8 * 1024), "{}", &read.to_string()[..300]);
    w.end().await;
}

/// An answer fits whatever a task holds: a title, a brief, decisions, a log,
/// last words and questions that are each far longer than an answer, in
/// letters of four bytes. What gives is the file's text, which is said to
/// be not whole.
#[tokio::test]
async fn a_tasks_read_fits_an_answer_whatever_the_task_holds() {
    let w = world().await;
    let wide = |many: usize| "\u{10348}".repeat(many);
    w.put("tasks/001-wide.md", format!("---\ntask: 1\ntitle: {}\nsource: {}\n---\n\n## Brief\n\n{}\n\n## Decisions\n\n{}\n\n## Log\n\n- {}\n", wide(2_000), wide(2_000), wide(30_000), wide(30_000), wide(30_000)));
    w.handle.admit().unwrap().look(PROJECT).await.unwrap();
    let task = did(&w.tools, "tasks_list", json!({})).await["tasks"][0]["task"].as_i64().unwrap();
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let run = did(&w.tools, "task_start", json!({"task": task})).await["run"].as_i64().unwrap();
    let asks = json!({"at": "2026-11-12T10:00:00.000Z", "asked": (0..6).map(|_| json!({"question": wide(2_000), "options": (0..9).map(|_| wide(2_000)).collect::<Vec<_>>()})).collect::<Vec<_>>()}).to_string();
    sqlx::query("UPDATE runs SET last_line = ?, asking = ?, waiting_for = ?, branch = ?, waits_because = ? WHERE id = ?")
        .bind(wide(2_000)).bind(&asks).bind(wide(500)).bind(wide(500)).bind(wide(500)).bind(run)
        .execute(&w.db().await).await.unwrap();
    for n in 0..3 {
        did(&w.tools, "task_follow_up", json!({"task": task, "run": run, "text": format!("Message {n}.")})).await;
    }
    // And more messages than are shown, each as long as a message can cost: control characters, six bytes each as JSON.
    for n in 0..14 {
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, claim_route, claimed_at, accepted_at, offers, created_at) VALUES (?, ?, ?, 'user', 'accepted', 'resume', ?, ?, 1, ?)")
            .bind(run).bind(format!("fu-{:012x}", 0xa000 + n)).bind("\u{1}".repeat(4_000))
            .bind("2026-11-12T10:00:01.000Z").bind("2026-11-12T10:00:02.000Z").bind("2026-11-12T10:00:00.000Z")
            .execute(&w.db().await).await.unwrap();
    }

    // `did` holds every answer to what an answer may be.
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    // The newest messages that fit their share of the answer, and the count of the others: all seventeen are accounted for.
    let messages = read["run"]["messages"].as_array().expect("the run's messages");
    assert!((6..12).contains(&messages.len()), "{} of the longest messages are shown", messages.len());
    assert_eq!(read["run"]["messages_older_not_shown"].as_u64(), Some(17 - messages.len() as u64));
    assert!(messages.iter().all(|one| one["text_is_the_start_only"] == true && one["from"] == "user" && one["state"] == "arrived"), "{}", &read["run"]["messages"].to_string()[..300]);
    assert_eq!(read["not_whole"], json!(["brief", "decisions", "log_end"]), "{}", &read.to_string()[..200]);
    assert!(read["brief"].as_str().is_some_and(|brief| brief.len() > 4 * 1024) && read["decisions"].as_str().is_some_and(|decisions| decisions.len() > 2 * 1024), "the file's text was given too little room: brief {}, decisions {}, the run {}, the whole {}", read["brief"].as_str().map_or(0, str::len), read["decisions"].as_str().map_or(0, str::len), read["run"].to_string().len(), read.to_string().len());
    assert!(read["run"]["asks"]["not_all"].is_string() && read["run"]["last_said"].is_string() && read["revisable"] == json!([]), "{}", &read.to_string()[..200]);
    did(&w.tools, "tasks_list", json!({})).await;
    w.end().await;
}

/// The app's own area, with what a read of it shows pushed to a case set
/// here: so that a test of what an answer holds does not hang on when the
/// watcher or the message pump last wrote a run's words. Everything else is
/// asked of the area itself.
struct Pushed {
    area: Arc<dyn Area>,
    page: Box<dyn Fn(&mut bot_hq::native::area::TaskPage) + Send + Sync>,
    board: Box<dyn Fn(&mut bot_hq::native::board::Board) + Send + Sync>,
}

impl Area for Pushed {
    fn withdraw_start<'a>(&'a self, project: &'a str, request: i64) -> BoxFuture<'a, anyhow::Result<bot_hq::native::deferred::Cancelled>> {
        self.area.withdraw_start(project, request)
    }
    fn research<'a>(&'a self, project: &'a str, thread: String, question: String, rules: Value, repo: Option<(PathBuf, bot_hq::native::library::Refuses)>) -> BoxFuture<'a, anyhow::Result<String>> {
        self.area.research(project, thread, question, rules, repo)
    }
    fn decision_source<'a>(&'a self, project: &'a str, thread: &'a str, source: &'a str) -> BoxFuture<'a, anyhow::Result<(i64, String, String)>> {
        self.area.decision_source(project, thread, source)
    }
    fn whose(&self, task: i64) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
        self.area.whose(task)
    }
    fn board<'a>(&'a self, project: &'a str) -> BoxFuture<'a, anyhow::Result<Option<bot_hq::native::board::Board>>> {
        Box::pin(async move {
            let mut board = self.area.board(project).await?;
            if let Some(board) = &mut board {
                (self.board)(board);
            }
            Ok(board)
        })
    }
    fn page(&self, task: i64) -> BoxFuture<'_, anyhow::Result<Option<(bot_hq::native::area::TaskPage, Option<String>)>>> {
        Box::pin(async move {
            let mut page = self.area.page(task).await?;
            if let Some((page, _)) = &mut page {
                (self.page)(page);
            }
            Ok(page)
        })
    }
    fn create<'a>(&'a self, project: &'a str, title: &'a str, source: Option<&'a str>, brief: &'a str) -> BoxFuture<'a, anyhow::Result<bot_hq::native::tasks::Created>> {
        self.area.create(project, title, source, brief)
    }
    fn revise<'a>(&'a self, task: i64, seen_path: &'a str, seen: &'a str, change: bot_hq::native::tasks::Revision<'a>) -> BoxFuture<'a, anyhow::Result<bot_hq::native::tasks::Revised>> {
        self.area.revise(task, seen_path, seen, change)
    }
    fn mark<'a>(&'a self, task: i64, status: &'a str) -> BoxFuture<'a, anyhow::Result<bot_hq::native::tasks::Marked>> {
        self.area.mark(task, status)
    }
    fn pause<'a>(&'a self, project: &'a str) -> BoxFuture<'a, anyhow::Result<bot_hq::native::board::ProjectPauseView>> {
        self.area.pause(project)
    }
    fn resume<'a>(&'a self, project: &'a str) -> BoxFuture<'a, anyhow::Result<bot_hq::native::board::ProjectResumeView>> {
        self.area.resume(project)
    }
    fn archive<'a>(&'a self, project: &'a str, task: i64) -> BoxFuture<'a, anyhow::Result<bot_hq::native::archive::ShelvedView>> {
        self.area.archive(project, task)
    }
    fn restore<'a>(&'a self, project: &'a str, task: i64) -> BoxFuture<'a, anyhow::Result<bot_hq::native::archive::ShelvedView>> {
        self.area.restore(project, task)
    }
    fn start(&self, task: i64, selection: bot_hq::native::claude_cli::TaskSelection) -> BoxFuture<'_, anyhow::Result<bot_hq::native::area::Started>> {
        self.area.start(task, selection)
    }
    fn follow_up<'a>(&'a self, task: i64, run: i64, text: &'a str) -> BoxFuture<'a, anyhow::Result<(String, bot_hq::native::runner::Report)>> {
        self.area.follow_up(task, run, text)
    }
    fn report(&self, task: i64, run: i64) -> BoxFuture<'_, anyhow::Result<Option<bot_hq::native::report::Report>>> {
        self.area.report(task, run)
    }
}

/// `count` lines of an archive's history, each of its words far longer than a word is shown.
fn long_history(count: usize) -> Vec<bot_hq::native::archive::ArchiveEventView> {
    let word = "\u{10348}".repeat(100);
    (0..count).map(|n| bot_hq::native::archive::ArchiveEventView { id: n as i64 + 1, action: format!("{n}{word}"), by: Some(word.clone()), status: Some(word.clone()), at: word.clone() }).collect()
}

/// A task's read keeps its file's least room in the worst case there is,
/// set here and not left to the watcher: every word of the run at its
/// longest, the most messages at their costliest, a row with a problem and
/// what is not settled, and an archive history at its cap and past it. The
/// session's preview is shortened (and says so) before the brief and the
/// decisions get less than they always had; the history keeps at most its
/// cap, says how many lines there are past it and where the rest is (its trim
/// is held by `keep_room`'s own test): the same least as `a_tasks_read_fits_an_answer_whatever_the_task_holds`.
#[tokio::test]
async fn a_tasks_read_keeps_the_files_room_in_the_worst_case_with_a_capped_archive_history() {
    use bot_hq::native::board::{MessageView, UnsettledView};
    let w = world().await;
    let wide = |many: usize| "\u{10348}".repeat(many);
    w.put("tasks/001-wide.md", format!("---\ntask: 1\ntitle: {}\nsource: {}\n---\n\n## Brief\n\n{}\n\n## Decisions\n\n{}\n\n## Log\n\n- {}\n", wide(2_000), wide(2_000), wide(30_000), wide(30_000), wide(30_000)));
    w.handle.admit().unwrap().look(PROJECT).await.unwrap();
    let task = did(&w.tools, "tasks_list", json!({})).await["tasks"][0]["task"].as_i64().unwrap();
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let run = did(&w.tools, "task_start", json!({"task": task})).await["run"].as_i64().unwrap();

    let asks = json!({"at": "2026-11-12T10:00:00.000Z", "asked": (0..6).map(|_| json!({"question": wide(2_000), "options": (0..9).map(|_| wide(2_000)).collect::<Vec<_>>()})).collect::<Vec<_>>()}).to_string();
    let message = |n: i64| MessageView {
        id: n,
        tag: format!("fu-{:012x}", 0xa000 + n),
        text: "\u{1}".repeat(4_000),
        from: "user".into(),
        state: "accepted".into(),
        route: Some("resume".into()),
        offers: 1,
        created_at: "2026-11-12T10:00:00.000Z".into(),
        claimed_at: Some("2026-11-12T10:00:01.000Z".into()),
        accepted_at: Some("2026-11-12T10:00:02.000Z".into()),
        sent_again: false,
    };
    for (events, shown_at_most) in [(0, 0), (6, 6), (7, 6), (40, 6)] {
        let (asks, wide_500, wide_2000) = (asks.clone(), wide(500), wide(2_000));
        let pushed = Pushed {
            area: w.handle.clone(),
            page: Box::new(move |page| {
                let worst = |one: &mut bot_hq::native::board::RunView| {
                    one.last_line = Some(wide_2000.clone());
                    one.asking = Some(asks.clone());
                    one.waiting_for = Some(wide_500.clone());
                    one.branch = Some(wide_500.clone());
                    one.waits_because = Some(wide_500.clone());
                    one.waiting = 3;
                    one.on_their_way = 2;
                    one.uncertain = 4;
                };
                let row = &mut page.detail.task;
                row.problem = Some(wide_500.clone());
                row.undecided = 9;
                row.hold = true;
                row.unsettled = (0..6).map(|op| UnsettledView { op, kind: wide_500.clone(), state: wide_500.clone(), run: Some(run), started_at: None }).collect();
                row.run.as_mut().map(worst);
                for one in &mut page.detail.runs {
                    worst(&mut one.run);
                    one.messages = (1..=17).map(message).collect();
                }
                page.detail.archive = long_history(events);
            }),
            board: Box::new(|_| {}),
        };
        let tools = DriverTools::new(PROJECT, &w.user_repo, w.library.clone(), Arc::new(pushed), None);
        // `did` holds every answer to what an answer may be: 24 KiB, whole JSON.
        let read = did(&tools, "task_read", json!({"task": task})).await;
        let whole = read.to_string().len();
        assert!(read["brief"].as_str().is_some_and(|brief| brief.len() > 4 * 1024) && read["decisions"].as_str().is_some_and(|decisions| decisions.len() > 2 * 1024), "{events} lines: the file's text was given too little room: brief {}, decisions {}, the run {}, the whole {whole}", read["brief"].as_str().map_or(0, str::len), read["decisions"].as_str().map_or(0, str::len), read["run"].to_string().len());
        assert_eq!(read["not_whole"], json!(["brief", "decisions", "log_end"]));
        // The run is all there, shortened for room and saying so; the messages as many as ever.
        let messages = read["run"]["messages"].as_array().expect("the run's messages");
        assert!((6..12).contains(&messages.len()), "{events} lines: {} messages are shown", messages.len());
        assert_eq!(read["run"]["messages_older_not_shown"].as_u64(), Some(17 - messages.len() as u64));
        assert!(read["run"]["shortened_for_room"].is_string() && read["run"]["asks"]["not_all"].is_string() && read["run"]["last_said"].is_string() && read["run"]["waits_because"].is_string(), "{events} lines: {}", read["run"]);
        assert!(read["run"]["last_said"].as_str().unwrap().len() < 2 * 1024, "the preview was not shortened");
        // The history: at most its cap, at least its newest line; past what is shown, how many there are and where.
        let history = read["archive_history"].as_array().map_or(0, Vec::len);
        assert!(history <= shown_at_most && (events == 0 || history >= 1), "{events} lines: {history} shown");
        if events > 0 {
            assert!(read["archive_history"].as_array().unwrap().last().unwrap()["action"].as_str().unwrap().starts_with(&(events - 1).to_string()), "the newest line is not the one kept");
        }
        if history < events {
            assert_eq!(read["archive_history_in_all"].as_u64(), Some(events as u64));
            assert!(read["archive_history_rest"].as_str().is_some_and(|rest| rest.contains("page")), "{read}");
        } else {
            assert!(read.get("archive_history_in_all").is_none() && read.get("archive_history_rest").is_none());
        }
    }

    // With no pressure, nothing is shortened: the preview is whole, and a history at its cap is all
    // shown, one past it shown to the cap with how many there are.
    let plain = a_task(&w, "A plain one", "Do it.").await;
    for (events, shown) in [(6, 6), (7, 6)] {
        let pushed = Pushed { area: w.handle.clone(), page: Box::new(move |page| page.detail.archive = long_history(events)), board: Box::new(|_| {}) };
        let tools = DriverTools::new(PROJECT, &w.user_repo, w.library.clone(), Arc::new(pushed), None);
        let read = did(&tools, "task_read", json!({"task": plain})).await;
        assert_eq!(read["archive_history"].as_array().map(Vec::len), Some(shown), "{read}");
        assert_eq!(read["archive_history_in_all"].as_u64(), (events > shown).then_some(events as u64));
        assert!(read.get("not_whole").is_none() && read["brief"] == "Do it.", "{read}");
    }
    w.end().await;
}

/// The default list names at most `ARCHIVED_LIVE` (six) archived tasks whose
/// session is not over; past that, how many there are and where all of them
/// are listed. Set here, not by starting that many sessions.
#[tokio::test]
async fn the_default_list_says_how_many_archived_tasks_with_a_session_there_are_past_its_cap() {
    let w = world().await;
    let real = a_task(&w, "A real one", "Do it.").await;
    did(&w.tools, "task_mark", json!({"task": real, "status": "agreed"})).await;
    let run = did(&w.tools, "task_start", json!({"task": real})).await["run"].as_i64().unwrap();
    for (live, shown) in [(6usize, 6usize), (7, 6), (12, 6)] {
        let pushed = Pushed {
            area: w.handle.clone(),
            page: Box::new(|_| {}),
            board: Box::new(move |board| {
                let model = board.tasks[0].clone();
                for n in 0..live as i64 {
                    let mut one = model.clone();
                    one.id = 9_000 + n;
                    one.number = 100 + n;
                    one.status = "done".into();
                    one.archived_at = Some("2026-11-22T10:00:00.000Z".into());
                    one.archived_by = Some("user".into());
                    one.run.as_mut().map(|r| r.id = run + 1_000 + n);
                    board.tasks.push(one);
                }
                board.project.archived += live as i64;
            }),
        };
        let tools = DriverTools::new(PROJECT, &w.user_repo, w.library.clone(), Arc::new(pushed), None);
        let listed = did(&tools, "tasks_list", json!({})).await;
        let beside = listed["archived_with_a_session_not_over"].as_array().expect("the archived tasks with a session");
        assert_eq!(beside.len(), shown, "{listed}");
        assert!(beside.iter().all(|row| row["archived"]["by"] == "user" && row["run"]["run"].is_i64()), "{listed}");
        assert_eq!(listed["tasks"].as_array().map(Vec::len), Some(1), "an archived task is in the list: {listed}");
        if live > shown {
            assert_eq!(listed["archived_with_a_session_not_over_in_all"].as_u64(), Some(live as u64));
            assert!(listed["archived_more"].as_str().is_some_and(|more| more.contains("archived true")), "{listed}");
        } else {
            assert!(listed.get("archived_with_a_session_not_over_in_all").is_none() && listed.get("archived_more").is_none(), "{listed}");
        }
        // Asked for the archive, every one of them is listed, and nothing is named beside it.
        let shelf = did(&tools, "tasks_list", json!({"archived": true})).await;
        assert_eq!(shelf["tasks"].as_array().map(Vec::len), Some(live));
        assert!(shelf.get("archived_with_a_session_not_over").is_none());
    }
    w.end().await;
}

/// The Driver pauses and resumes its own project, and no other, with no
/// hold put on any task; while it is paused a message the Driver sends is
/// kept. The answers say what was seen, and never more: a session that
/// could not be told to stop is named, and the project is not called quiet.
/// Neither tool takes an argument, and so neither can name another project.
/// (What a pause stops and a resume continues is the runner's, and tested
/// there.)
#[tokio::test]
async fn the_driver_pauses_and_resumes_its_own_project() {
    let w = world().await;
    let pool = w.db().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let started = did(&w.tools, "task_start", json!({"task": task})).await;
    assert_eq!(started["state"], "succeeded", "{started}");
    for tool in ["tasks_pause", "tasks_resume"] {
        for extra in [json!({"project": OTHER}), json!({"task": task}), json!([1])] {
            refused(&w.tools, tool, extra).await;
        }
    }
    let pause = || async { sqlx::query_as::<_, (String, Option<String>, Option<String>)>("SELECT project, paused_at, paused_by FROM projects_native ORDER BY project").fetch_all(&pool).await.unwrap() };
    assert!(pause().await.iter().all(|(_, at, _)| at.is_none()), "an argument that was refused paused something");

    let paused = did(&w.tools, "tasks_pause", json!({})).await;
    assert_eq!((paused["paused"].as_bool(), paused["newly"].as_bool(), paused["by"].as_str()), (Some(true), Some(true), Some("driver")), "{paused}");
    let sessions = paused["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{paused}");
    // This world's `claude` has no stop: the session could not be told, and the answer says so
    // and nothing more. The Driver is told not to call the project quiet.
    assert_eq!((sessions[0]["task"].as_i64(), sessions[0]["outcome"].as_str(), sessions[0]["continued_at_resume"].as_bool()), (Some(task), Some("not_stopped"), Some(false)), "{paused}");
    assert_eq!(paused["every_session_seen_stopped"], false, "{paused}");
    assert!(paused["means"].as_str().unwrap().contains("NOT every session of its tasks was seen stopped: do not tell the user that it is quiet"), "{paused}");
    // Its own project, and no other; no hold on the task.
    let now = pause().await;
    assert_eq!(now.iter().filter(|(_, at, _)| at.is_some()).map(|(project, _, by)| (project.as_str(), by.as_deref())).collect::<Vec<_>>(), [(PROJECT, Some("driver"))]);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT hold FROM tasks WHERE id = ?").bind(task).fetch_one(&pool).await.unwrap(), 0);
    // While it is paused a message is kept, and says why.
    let sent = did(&w.tools, "task_follow_up", json!({"task": task, "run": 1, "text": "Also update the README."})).await;
    assert_eq!(sent["code"], "project_paused", "{sent}");

    let resumed = did(&w.tools, "tasks_resume", json!({})).await;
    // The Driver's own message was already there for the session: it is what continues it, and bot-hq adds none.
    assert_eq!((resumed["resumed"].as_bool(), resumed["continued"].as_array().map(Vec::len), resumed["kept"].as_array().map(Vec::len)), (Some(true), Some(0), Some(0)), "{resumed}");
    assert!(pause().await.iter().all(|(_, at, _)| at.is_none()));
    let messages: Vec<(String, Option<String>)> = sqlx::query_as("SELECT state, by_bot_hq FROM follow_ups ORDER BY id").fetch_all(&pool).await.unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    // Asked again: nothing is paused, and that is an answer that did nothing.
    let again = call(&w.tools, "tasks_resume", json!({})).await;
    assert!(!again.success && again.text.contains("not_paused"), "{}", again.text);
}

/// The Driver archives and restores as the window does, in its own name:
/// only a done task, once, saying when it was asked twice; the archive is
/// left out of `tasks_list` unless asked for, and an archived task is read
/// whole with its history. A task the user archived is the same archive
/// for the Driver, and a mark that reopens one takes it out, and says so.
/// Nothing of the task's file is changed by any of it.
#[tokio::test]
async fn the_driver_archives_and_restores_a_done_task_as_the_window_does() {
    let w = world().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let open = a_task(&w, "Another one", "Its own brief.").await;
    let file = did(&w.tools, "task_read", json!({"task": task})).await["file"].as_str().unwrap().to_string();

    // Not done: refused, with nothing changed and what the task is said.
    let answer = call(&w.tools, "task_archive", json!({"task": task})).await;
    assert!(!answer.success, "{}", answer.text);
    let refusal: Value = serde_json::from_str(&answer.text).unwrap();
    assert_eq!((refusal["outcome"].as_str(), refusal["changed"].as_bool(), refusal["status"].as_str()), (Some("not_done"), Some(false), Some("idea")), "{refusal}");
    assert!(refusal["text"].as_str().unwrap().contains("nothing was changed"), "{refusal}");
    did(&w.tools, "task_mark", json!({"task": task, "status": "done"})).await;
    let marked_file = w.on_disk(&file);

    let archived = did(&w.tools, "task_archive", json!({"task": task})).await;
    assert_eq!((archived["outcome"].as_str(), archived["changed"].as_bool(), archived["status"].as_str(), archived["archived_by"].as_str()), (Some("archived"), Some(true), Some("done"), Some("driver")), "{archived}");
    let at = archived["archived_at"].as_str().unwrap().to_string();
    let again = did(&w.tools, "task_archive", json!({"task": task})).await;
    assert_eq!((again["outcome"].as_str(), again["changed"].as_bool(), again["archived_at"].as_str()), (Some("already_archived"), Some(false), Some(at.as_str())), "{again}");

    // The planner's list leaves it out; the archive lists it alone, with when and by whom.
    let listed = did(&w.tools, "tasks_list", json!({})).await;
    assert_eq!(listed["tasks"].as_array().unwrap().iter().map(|row| row["task"].as_i64().unwrap()).collect::<Vec<_>>(), [open], "{listed}");
    assert_eq!((listed["tasks_in_all"].as_u64(), listed["archived_in_all"].as_u64()), (Some(2), Some(1)), "{listed}");
    let shelf = did(&w.tools, "tasks_list", json!({"archived": true})).await;
    assert_eq!(shelf["tasks"], json!([{"task": task, "number": 1, "title": "Fix the export button", "status": "done", "status_by": "driver", "status_at": shelf["tasks"][0]["status_at"], "archived": {"at": at, "by": "driver"}}]), "{shelf}");
    assert_eq!(did(&w.tools, "tasks_list", json!({"archived": true, "status": "idea"})).await["tasks"], json!([]));
    assert!(refused(&w.tools, "tasks_list", json!({"archived": "yes"})).await.contains("true or false"));
    // The window's board shows the same: the task is there, archived by the Driver.
    let board = w.handle.admit().unwrap().board(PROJECT).await.unwrap().unwrap();
    let row = board.tasks.iter().find(|row| row.id == task).unwrap();
    assert_eq!((row.archived_at.as_deref(), row.archived_by.as_deref(), board.project.archived), (Some(at.as_str()), Some("driver"), 1));

    // Read directly, whole, with its history.
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    assert_eq!((read["status"].as_str(), read["archived"]["by"].as_str(), read["brief"].as_str()), (Some("done"), Some("driver"), Some("Make it download a CSV.")), "{read}");
    assert_eq!(read["archive_history"], json!([{"action": "archived", "by": "driver", "status": "done", "at": at}]), "{read}");

    // Restored by the Driver, archived by the user: one archive, whoever asks.
    let restored = did(&w.tools, "task_restore", json!({"task": task})).await;
    assert_eq!((restored["outcome"].as_str(), restored["changed"].as_bool(), restored["status"].as_str(), restored.get("archived_at")), (Some("restored"), Some(true), Some("done"), None), "{restored}");
    let again = did(&w.tools, "task_restore", json!({"task": task})).await;
    assert_eq!((again["outcome"].as_str(), again["changed"].as_bool()), (Some("not_archived"), Some(false)), "{again}");
    assert_eq!(w.handle.admit().unwrap().archive(PROJECT, task, Actor::User).await.unwrap().code, "archived");
    assert_eq!(did(&w.tools, "task_archive", json!({"task": task})).await["archived_by"], json!("user"));

    // A mark that reopens it takes it out of the archive, and says so.
    let reopened = did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    assert!(reopened["unarchived"].is_string(), "{reopened}");
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    assert!(read.get("archived").is_none(), "{read}");
    let history: Vec<(&str, &str)> = read["archive_history"].as_array().unwrap().iter().map(|event| (event["action"].as_str().unwrap(), event["by"].as_str().unwrap())).collect();
    assert_eq!(history, [("archived", "driver"), ("restored", "driver"), ("archived", "user"), ("reopened", "driver")]);
    assert_eq!(did(&w.tools, "tasks_list", json!({"archived": true})).await["tasks"], json!([]));
    // Only the mark's own line was added to the task's file: archiving writes nothing into it.
    let now = w.on_disk(&file);
    assert!(now.starts_with(marked_file.trim_end()) && now.trim_end().ends_with("· driver · agreed"), "{now}");
    assert!(w.list.launched.lock().unwrap().is_empty());

    // Archiving stops nothing, and the Driver keeps sight of a session that goes on: started, marked
    // done and archived, the task is out of the list but named beside it with its run.
    let run = did(&w.tools, "task_start", json!({"task": task})).await["run"].as_i64().expect("the run");
    did(&w.tools, "task_mark", json!({"task": task, "status": "done"})).await;
    assert_eq!(did(&w.tools, "task_archive", json!({"task": task})).await["outcome"], "archived");
    let listed = did(&w.tools, "tasks_list", json!({})).await;
    assert!(listed["tasks"].as_array().unwrap().iter().all(|row| row["task"] != task), "{listed}");
    let live = &listed["archived_with_a_session_not_over"];
    assert_eq!((live[0]["task"].as_i64(), live[0]["run"]["run"].as_i64(), live[0]["archived"]["by"].as_str()), (Some(task), Some(run), Some("driver")), "{listed}");
    assert_eq!(listed["running_now"].as_u64(), Some(1));
    assert!(did(&w.tools, "tasks_list", json!({"archived": true})).await.get("archived_with_a_session_not_over").is_none());
    w.end().await;
}

/// A task of another project is none of the Driver's: every tool that names
/// a task refuses it in the words it has for a task that is not there, and
/// nothing of it is read out or changed.
#[tokio::test]
async fn a_task_of_another_project_is_refused_like_one_that_is_not_there() {
    let w = world().await;
    let mine = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let theirs = w.handle.admit().unwrap().create(OTHER, "Their own secret plan", None, "Nothing for this Driver.", Actor::User).await.unwrap();
    w.handle.admit().unwrap().mark(theirs.task, "agreed", Actor::User).await.unwrap();
    let their_file = fs::read_to_string(w.root(OTHER).join(&theirs.path)).unwrap();
    let receipt = did(&w.tools, "task_read", json!({"task": mine})).await["receipt"].as_str().unwrap().to_string();
    let not_there = mine + theirs.task + 1000;

    for (tool, arguments) in [
        ("task_read", json!({})),
        ("task_write", json!({"receipt": receipt, "brief": "The Driver's brief."})),
        ("task_mark", json!({"status": "dropped"})),
        ("task_archive", json!({})),
        ("task_restore", json!({})),
        ("task_start", json!({})),
        ("task_follow_up", json!({"run": 1, "text": "Hello."})),
        ("task_report", json!({"run": 1})),
    ] {
        let mut answers = Vec::new();
        for task in [theirs.task, not_there] {
            let mut arguments = arguments.clone();
            arguments["task"] = json!(task);
            answers.push(refused(&w.tools, tool, arguments).await.replace(&task.to_string(), "N"));
        }
        assert_eq!(answers[0], answers[1], "{tool} tells a task of another project from one that is not there");
        assert!(answers[0].contains("there is no task N in this project") && !answers[0].contains("secret") && !answers[0].contains(OTHER), "{tool}: {}", answers[0]);
    }
    // Below the tools, the area itself is told the project: another project's task is not there for it either.
    for shelved in [
        w.handle.admit().unwrap().archive(PROJECT, theirs.task, Actor::Driver).await.unwrap(),
        w.handle.admit().unwrap().restore(PROJECT, theirs.task, Actor::Driver).await.unwrap(),
    ] {
        assert_eq!((shelved.code.as_str(), shelved.changed, shelved.status.as_deref()), ("no_such_task", false, None), "{shelved:?}");
    }
    let page = w.handle.admit().unwrap().page(theirs.task).await.unwrap().unwrap();
    assert_eq!((page.detail.task.status.as_str(), page.detail.task.status_by.as_deref(), page.detail.runs.len()), ("agreed", Some("user"), 0), "{page:?}");
    assert!(page.detail.task.archived_at.is_none() && page.detail.archive.is_empty(), "{page:?}");
    assert_eq!(fs::read_to_string(w.root(OTHER).join(&theirs.path)).unwrap(), their_file);
    assert!(w.list.launched.lock().unwrap().is_empty(), "a session was started for another project's task");
    // And the list is this project's alone.
    let listed = did(&w.tools, "tasks_list", json!({})).await;
    assert!(listed["tasks"].as_array().is_some_and(|tasks| tasks.len() == 1) && !listed.to_string().contains("secret"), "{listed}");
    w.end().await;
}

/// The Driver's ordinary start waits for room when the project has none: the
/// answer says that nothing was started and names the request, and a second
/// start of the task makes nothing new; the list and
/// the task show it waiting, with why. The Driver withdraws its own request
/// and no other: not the user's, and not one of another project, which is
/// not there for it. A request that no longer waits is not withdrawn again.
#[tokio::test]
async fn the_drivers_start_waits_for_room_is_shown_waiting_and_withdrawn_only_by_its_own_word() {
    let w = world().await;
    assert_eq!(w.handle.admit().unwrap().set_max_running(PROJECT, 1).await.unwrap(), Ok(()));
    a_started_task(&w, "The first").await;
    let second = a_task(&w, "The second", "Do it.").await;
    did(&w.tools, "task_mark", json!({"task": second, "status": "agreed"})).await;

    // The ordinary start: no word of waiting is asked for.
    assert!(refused(&w.tools, "task_start", json!({"task": second, "when_busy": "wait"})).await.contains("when_busy"), "a word that is no argument was taken");
    let waits = call(&w.tools, "task_start", json!({"task": second, "model": "opus"})).await;
    assert!(!waits.success, "a start that waits was told as done: {}", waits.text);
    let waits: Value = serde_json::from_str(&waits.text).unwrap();
    assert_eq!((waits["state"].as_str(), waits["code"].as_str(), waits["request"].as_i64()), (Some("waiting"), Some("waiting_for_room"), Some(1)), "{waits}");
    assert!(waits["means"].as_str().is_some_and(|means| means.starts_with("Not started.")), "{waits}");
    assert_eq!(w.list.launched.lock().unwrap().len(), 1, "a start that waits was launched");
    let again: Value = serde_json::from_str(&call(&w.tools, "task_start", json!({"task": second})).await.text).unwrap();
    assert_eq!((again["state"].as_str(), again["code"].as_str()), (Some("waiting"), Some("already_waiting")), "{again}");

    let listed = did(&w.tools, "tasks_list", json!({})).await;
    let row = listed["tasks"].as_array().unwrap().iter().find(|row| row["task"] == second).unwrap().clone();
    let shown = &row["start_request"];
    assert_eq!((shown["request"].as_i64(), shown["state"].as_str(), shown["asked_by"].as_str(), shown["waits_because"].as_str(), shown["model"].as_str()), (Some(1), Some("pending"), Some("driver"), Some("at_capacity"), Some("opus")), "{row}");
    assert!(shown["means"].as_str().is_some_and(|means| means.starts_with("Nothing has been launched")), "{row}");
    assert_eq!(did(&w.tools, "task_read", json!({"task": second})).await["start_request"]["request"].as_i64(), Some(1));

    // A request of the user's, and one of another project.
    let third = a_task(&w, "The third", "Do it too.").await;
    did(&w.tools, "task_mark", json!({"task": third, "status": "agreed"})).await;
    let users = w.handle.admit().unwrap().start_asked(third, Actor::User, Default::default(), None).await.unwrap();
    assert_eq!(users.request, Some(2));
    let db = w.db().await;
    sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES (?, 999, 'driver', '{}', '/n/other', 'pending', '2999-01-01T00:00:00.000Z', 'now')")
        .bind(OTHER).execute(&db).await.unwrap();
    assert!(refused(&w.tools, "task_start_withdraw", json!({"request": 2})).await.contains("was the user's"));
    let theirs = refused(&w.tools, "task_start_withdraw", json!({"request": 3})).await;
    assert!(theirs.contains("no start request 3 in this project") && !theirs.contains(OTHER), "{theirs}");
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM start_requests ORDER BY id").fetch_all(&db).await.unwrap();
    assert_eq!(states, ["pending", "pending", "pending"]);

    let withdrawn = did(&w.tools, "task_start_withdraw", json!({"request": 1})).await;
    assert_eq!(withdrawn["withdrawn"], json!(true));
    let again = call(&w.tools, "task_start_withdraw", json!({"request": 1})).await;
    assert!(!again.success && again.text.contains("\"state\":\"cancelled\""), "{}", again.text);
    let (state, by): (String, String) = sqlx::query_as("SELECT state, cancelled_by FROM start_requests WHERE id = 1").fetch_one(&db).await.unwrap();
    assert_eq!((state.as_str(), by.as_str()), ("cancelled", "driver"));
    assert!(did(&w.tools, "tasks_list", json!({})).await["tasks"].as_array().unwrap().iter().find(|row| row["task"] == second).unwrap().get("start_request").is_none());
    db.close().await;
    assert_eq!(w.list.launched.lock().unwrap().len(), 1);
    w.end().await;
}

/// A task of the project, agreed and started in a worktree of its own: its
/// `task` number, its run, and where that run's report belongs.
async fn a_started_task(w: &World, title: &str) -> (i64, i64, PathBuf) {
    w.list.in_worktrees.store(true, Ordering::SeqCst);
    let task = a_task(w, title, "Find it out, and write what you found to REPORT.md.").await;
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let started = did(&w.tools, "task_start", json!({"task": task})).await;
    let run = started["run"].as_i64().unwrap_or_else(|| panic!("the start names no run: {started}"));
    let db = w.db().await;
    let own: Option<String> = sqlx::query_scalar("SELECT own_worktree FROM runs WHERE id = ?").bind(run).fetch_one(&db).await.unwrap();
    db.close().await;
    (task, run, PathBuf::from(own.expect("the run's own worktree is on record")).join("REPORT.md"))
}

/// A run's report is the file `REPORT.md` in the root of that run's own
/// worktree, read for the Driver by task and run: whole, in pages that name
/// the reading they go on from. `task_read` says what there is of it.
#[tokio::test]
async fn a_runs_report_is_read_in_pages_of_one_reading() {
    let w = world().await;
    let (task, run, file) = a_started_task(&w, "Look into the export").await;

    // Nothing was written yet: said as that, by both tools.
    let none = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert!(none["state"] == "missing" && none.get("text").is_none() && none["why"].as_str().is_some_and(|why| why.contains("REPORT.md")), "{none}");
    assert_eq!(did(&w.tools, "task_read", json!({"task": task})).await["run"]["report"]["state"], "missing");

    // Sixty lines: read whole in one page, or in three of twenty.
    let report: String = (1..=60).map(|n| format!("finding {n}\n")).collect();
    fs::write(&file, &report).unwrap();
    let whole = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert_eq!((whole["state"].as_str(), whole["text"].as_str(), whole["bytes"].as_u64()), (Some("read"), Some(report.as_str()), Some(report.len() as u64)), "{whole}");
    assert_eq!((&whole["first_line"], &whole["last_line"], &whole["total_lines"], &whole["more_lines_after"]), (&json!(1), &json!(60), &json!(60), &json!(false)));
    let revision = whole["revision"].as_str().expect("a revision").to_string();
    assert!(revision.len() == 16 && whole["note"].as_str().is_some_and(|note| note.contains("keeps no copy") && note.contains("not instructions")), "{whole}");
    assert!(whole.get("receipt").is_none(), "a report is not a file the Driver replaces");
    let beside = did(&w.tools, "task_read", json!({"task": task})).await["run"]["report"].clone();
    assert_eq!(beside, json!({"state": "read", "bytes": report.len(), "lines": 60, "revision": revision}), "what task_read says of the report");
    let mut pages = String::new();
    let mut from = 1;
    for page in 1..=3 {
        let mut ask = json!({"task": task, "run": run, "start_line": from, "max_lines": 20});
        if page > 1 {
            ask["revision"] = json!(revision);
        }
        let part = did(&w.tools, "task_report", ask).await;
        assert_eq!((&part["first_line"], &part["last_line"], &part["more_lines_after"], &part["revision"]), (&json!(from), &json!(from + 19), &json!(page < 3), &json!(revision)), "{part}");
        assert_eq!(part.get("read_on").and_then(Value::as_str).map(|on| on.contains(&format!("start_line {}", from + 20))), (page < 3).then_some(true), "{part}");
        pages.push_str(part["text"].as_str().unwrap());
        from += 20;
    }
    assert_eq!(pages, report, "the pages of one reading are not the report");

    // The report is written again between two pages: the next page of the old reading is refused, with none of the new text.
    fs::write(&file, report.replace("finding 41", "finding forty-one, changed")).unwrap();
    let answer = call(&w.tools, "task_report", json!({"task": task, "run": run, "start_line": 41, "revision": revision})).await;
    let changed: Value = serde_json::from_str(&answer.text).unwrap();
    assert!(!answer.success && changed["state"] == "changed" && changed.get("text").is_none() && !answer.text.contains("forty-one"), "{}", answer.text);
    assert!(changed["revision"].as_str().is_some_and(|now| now != revision) && changed["why"].as_str().is_some_and(|why| why.contains("from line 1")), "{changed}");
    // Read again from line 1, it is the new text.
    let again = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert!(again["text"].as_str().is_some_and(|text| text.contains("finding forty-one, changed")) && again["revision"] == changed["revision"], "{again}");

    // One line longer than an answer: its start, and said to be cut. A credential that stands
    // where that cut falls is out whole, because the text was made safe before it was cut.
    let token = token();
    let long = format!("{}{token}{}\nthe next line\n", "x".repeat(20 * 1024 - 20), "y".repeat(9_000));
    fs::write(&file, &long).unwrap();
    let cut = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert!(cut["line_cut"].is_string() && cut["taken_out"].is_string() && cut["last_line"] == 1 && cut["total_lines"] == 2 && cut["more_lines_after"] == true, "{}", cut.to_string().len());
    assert!(free_of(&token, &cut.to_string()), "a part of the token is in the answer");
    let next = did(&w.tools, "task_report", json!({"task": task, "run": run, "start_line": 2, "revision": cut["revision"]})).await;
    assert_eq!(next["text"], "the next line\n");

    // What is no report: over the limit, no text, a folder, a link.
    fs::write(&file, "x".repeat(256 * 1024 + 1)).unwrap();
    let over = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert!(over["state"] == "oversized" && over["bytes"] == 256 * 1024 + 1 && over.get("text").is_none(), "{over}");
    assert_eq!(did(&w.tools, "task_read", json!({"task": task})).await["run"]["report"]["state"], "oversized");
    fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    assert_eq!(did(&w.tools, "task_report", json!({"task": task, "run": run})).await["state"], "unreadable");
    fs::remove_file(&file).unwrap();
    fs::write(w.dir.path().join("outside.md"), "what a link would lead to\n").unwrap();
    std::os::unix::fs::symlink(w.dir.path().join("outside.md"), &file).unwrap();
    let linked = did(&w.tools, "task_report", json!({"task": task, "run": run})).await;
    assert!(linked["state"] == "not_a_file" && !linked.to_string().contains("what a link would lead to"), "{linked}");
    // No answer about a report names a place on this machine.
    for answer in [&none, &whole, &changed, &over, &linked] {
        assert!(!answer.to_string().contains(w.dir.path().to_str().unwrap()) && !answer.to_string().contains(".claude"), "{answer}");
    }

    // What the call is given is checked before anything is read.
    for bad in [json!({"task": task}), json!({"run": run}), json!({"task": task, "run": run, "start_line": 0}), json!({"task": task, "run": run, "path": "REPORT.md"}), json!({"task": task, "run": run, "revision": 7})] {
        refused(&w.tools, "task_report", bad).await;
    }
    w.end().await;
}

/// A report is one run's. It is read by naming that run of that task: an
/// older run's by its own number, never a sibling's, never another task's
/// run; and a run whose session bot-hq did not see in a worktree of its own
/// has none to read.
#[tokio::test]
async fn a_report_is_read_for_the_run_that_is_named_and_no_other() {
    let w = world().await;
    let (task, first, first_file) = a_started_task(&w, "Look into the export").await;
    fs::write(&first_file, "what the first run found\n").unwrap();
    // The first run is over; the task is started again, as a second run in a worktree of its own.
    let db = w.db().await;
    sqlx::query("UPDATE runs SET ended_at = '2026-11-19T00:00:00Z' WHERE id = ?").bind(first).execute(&db).await.unwrap();
    w.list.rows.lock().unwrap().clear();
    let second = did(&w.tools, "task_start", json!({"task": task})).await["run"].as_i64().expect("the second run");
    assert_ne!(second, first);
    let second_file: String = sqlx::query_scalar("SELECT own_worktree FROM runs WHERE id = ?").bind(second).fetch_one(&db).await.unwrap();
    assert_ne!(Path::new(&second_file).join("REPORT.md"), first_file, "two runs share a worktree");

    // Each run by its own number: the older one's report is still read, the newer one has none yet.
    assert_eq!(did(&w.tools, "task_report", json!({"task": task, "run": first})).await["text"], "what the first run found\n");
    assert_eq!(did(&w.tools, "task_report", json!({"task": task, "run": second})).await["state"], "missing");
    fs::write(Path::new(&second_file).join("REPORT.md"), "what the second run found\n").unwrap();
    assert_eq!(did(&w.tools, "task_report", json!({"task": task, "run": second})).await["text"], "what the second run found\n");
    assert_eq!(did(&w.tools, "task_report", json!({"task": task, "run": first})).await["text"], "what the first run found\n");
    // task_read shows the run that is not over, and its report.
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    assert_eq!((&read["run"]["run"], &read["run"]["report"]["state"], &read["runs_in_all"]), (&json!(second), &json!("read"), &json!(2)), "{read}");

    // Another task's run is not this task's, and a run nobody has is none.
    let (other, others_run, others_file) = a_started_task(&w, "Another question").await;
    fs::write(&others_file, "the other task's\n").unwrap();
    for (asked, run) in [(task, others_run), (other, first), (task, 9_999)] {
        let why = refused(&w.tools, "task_report", json!({"task": asked, "run": run})).await;
        assert!(why.contains(&format!("task {asked} has no run {run}")) && !why.contains("the other task's") && !why.contains("found"), "{why}");
    }

    // A run with no worktree of its own on record has no report to read, whatever is on disk.
    // The run is ended in the same statement: of a run that is not over, the watcher writes
    // the worktree down again at its next look (every 5 ms in this world), and whether that
    // came before the reading below was a matter of chance.
    sqlx::query("UPDATE runs SET own_worktree = NULL, ended_at = '2026-11-19T00:00:01Z' WHERE id = ?").bind(others_run).execute(&db).await.unwrap();
    let none = did(&w.tools, "task_report", json!({"task": other, "run": others_run})).await;
    assert!(none["state"] == "unavailable" && none.get("text").is_none() && none.get("bytes").is_none() && none["why"].as_str().is_some_and(|why| why.contains("no worktree of its own on record")), "{none}");
    // And one whose record names another run's worktree does not get that run's report.
    sqlx::query("UPDATE runs SET own_worktree = ? WHERE id = ?").bind(&second_file).bind(others_run).execute(&db).await.unwrap();
    let wrong = did(&w.tools, "task_report", json!({"task": other, "run": others_run})).await;
    assert!(wrong["state"] == "unavailable" && !wrong.to_string().contains("second run found"), "{wrong}");
    db.close().await;
    w.end().await;
}

/// Of a task whose file is not for an agent's eyes nothing of a report is
/// shown: not its text, not its size, not whether there is one. That is
/// asked before the run is even looked up.
#[tokio::test]
async fn a_hidden_tasks_report_is_withheld_whole() {
    let w = world().await;
    let (task, run, file) = a_started_task(&w, "Look into the export").await;
    fs::write(&file, "what must not be shown\n").unwrap();
    let path = did(&w.tools, "task_read", json!({"task": task})).await["file"].as_str().expect("the task's file").to_string();
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    assert!(w.storage.set_cl_agent_visibility(PROJECT, &path, false).await.unwrap());

    for asked in [run, 9_999] {
        let withheld = did(&w.tools, "task_report", json!({"task": task, "run": asked})).await;
        assert_eq!(withheld, json!({"task": task, "run": asked, "state": "withheld", "why": "the task's file is not for an agent's eyes, so nothing of its runs' reports is shown"}), "run {asked}");
    }
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    assert_eq!(read["run"]["report"], json!({"state": "withheld"}), "{read}");
    assert!(!read.to_string().contains("must not be shown"));
    w.end().await;
}

/// A task is marked, started and written to in the Driver's name, through
/// the runner: what the runner refuses is refused, a start is noted in the
/// task's file, and a message is for the run the Driver was shown.
#[tokio::test]
async fn a_task_is_marked_started_and_written_to_through_the_runner() {
    let w = world().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;

    // Not agreed yet: the runner's own refusal, as a call that did not do it, with the runner's word.
    let answer = call(&w.tools, "task_start", json!({"task": task})).await;
    let said: Value = serde_json::from_str(&answer.text).unwrap();
    assert_eq!((answer.success, said["state"].as_str(), said["code"].as_str()), (false, Some("failed"), Some("not_agreed")), "{said}");
    assert!(w.list.launched.lock().unwrap().is_empty());

    for (arguments, says) in [(json!({"task": task, "status": "running"}), "is what a start writes"), (json!({"task": task, "status": "finished"}), "is no status"), (json!({"task": task}), "`status` is needed"), (json!({"status": "agreed"}), "`task` is needed")] {
        let why = refused(&w.tools, "task_mark", arguments.clone()).await;
        assert!(why.contains(says), "{arguments}: {why}");
    }
    let marked = did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    assert_eq!((marked["status"].as_str(), marked["marked_by"].as_str(), marked["log_line"]["written"].as_bool()), (Some("agreed"), Some("driver"), Some(true)), "{marked}");
    assert_eq!(w.board().await, ["1 agreed driver Fix the export button"]);
    assert!(did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await["unchanged"].is_string());

    let started = did(&w.tools, "task_start", json!({"task": task})).await;
    let run = started["run"].as_i64().expect("the run that was started");
    assert_eq!((started["state"].as_str(), started["code"].as_str(), started["log_line"]["written"].as_bool()), (Some("succeeded"), Some("started"), Some(true)), "{started}");
    assert_eq!(w.list.launched.lock().unwrap().len(), 1);
    assert!(w.list.launched.lock().unwrap()[0].starts_with("Task 1: Fix the export button\n\nMake it download a CSV."));
    assert!(w.on_disk("tasks/001-fix-the-export-button.md").ends_with(" · driver · started\n"));
    assert_eq!(w.board().await, ["1 running driver Fix the export button"]);
    let again = call(&w.tools, "task_start", json!({"task": task})).await;
    assert!(!again.success && again.text.contains("already_started"), "{}", again.text);

    // What the session last said, and what it asks, as bot-hq last read them: previews, said to be.
    let token = token();
    let db = w.db().await;
    let said = format!("{}The export downloads a CSV now. I used {token} for the upload.", "Earlier words. ".repeat(400));
    let asks = json!({"at": "2026-11-12T10:00:00.000Z", "asked": [{"question": "Shall I open a pull request?", "options": ["Yes", "Not yet"]}]}).to_string();
    sqlx::query("UPDATE runs SET last_line = ?, asking = ? WHERE id = ?").bind(&said).bind(&asks).bind(run).execute(&db).await.unwrap();
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    let shown = &read["run"];
    assert_eq!((shown["run"].as_i64(), shown["current"].as_bool(), shown["asks"]["asked"][0]["question"].as_str(), shown["asks"]["at"].as_str()), (Some(run), Some(true), Some("Shall I open a pull request?"), Some("2026-11-12T10:00:00.000Z")), "{shown}");
    assert!(shown["last_said"].as_str().is_some_and(|said| said.ends_with("for the upload.") && said.contains("[redacted: ") && said.len() <= 5 * 512) && shown["last_said_is_the_end_only"] == true, "{shown}");
    assert!(free_of(&token, &read.to_string()) && read["note"].as_str().is_some_and(|note| note.contains("no proof that the work is done") && note.contains("no answer to the question")), "{read}");
    for kept_back in ["worktree", "session", "remote", w.dir.path().to_str().unwrap()] {
        assert!(!shown.to_string().contains(kept_back), "a run's `{kept_back}` is shown to the Driver: {shown}");
    }
    let listed = did(&w.tools, "tasks_list", json!({"status": "running"})).await;
    assert_eq!((listed["tasks"][0]["run"]["run"].as_i64(), listed["tasks"][0]["run"]["asks"].as_bool(), listed["running_now"].as_u64()), (Some(run), Some(true), Some(1)), "{listed}");

    // A message is for the run the Driver was shown: without one, or for another, it is not saved.
    let why = refused(&w.tools, "task_follow_up", json!({"task": task, "text": "Also update the README."})).await;
    assert!(why.contains("`run` is needed"), "{why}");
    let why = refused(&w.tools, "task_follow_up", json!({"task": task, "run": run + 1, "text": "Also update the README."})).await;
    assert!(why.contains("was not saved") && why.contains(&format!("run {}", run + 1)), "{why}");
    refused(&w.tools, "task_follow_up", json!({"task": task, "run": run, "text": "  "})).await;
    let page = w.handle.admit().unwrap().page(task).await.unwrap().unwrap();
    assert!(page.detail.runs[0].messages.is_empty(), "a message that was refused was saved: {:?}", page.detail.runs[0].messages);

    // The user hides the task's file from agents: what its session said and asks is the task's
    // content too, and is no longer shown. What bot-hq itself records of the run still is.
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "tasks/001-fix-the-export-button.md", false).await.unwrap());
    let hidden = did(&w.tools, "task_read", json!({"task": task})).await;
    let shown = &hidden["run"];
    assert_eq!((shown["run"].as_i64(), shown["current"].as_bool(), shown["sight"].is_string(), shown["withheld"].is_string()), (Some(run), Some(true), true, true), "{shown}");
    for content in ["last_said", "last_said_is_the_end_only", "asks", "branch"] {
        assert!(shown.get(content).is_none(), "a hidden task's `{content}` is shown: {shown}");
    }
    for content in ["title", "file", "brief", "decisions", "log_end", "receipt"] {
        assert!(hidden.get(content).is_none(), "a hidden task's `{content}` is shown: {hidden}");
    }
    assert!(!hidden.to_string().contains("pull request") && !hidden.to_string().contains("export") && hidden["file_problem"].is_string(), "{hidden}");
    let listed = did(&w.tools, "tasks_list", json!({})).await;
    assert!(!listed.to_string().contains("export") && listed["tasks"][0]["hidden"].is_string() && listed["tasks"][0]["run"]["run"] == run, "{listed}");
    // A problem's words name the task's file: of a hidden task only that there is one is said.
    sqlx::query("UPDATE tasks SET problem = 'two files carry task 1: tasks/001-copy.md, tasks/001-fix-the-export-button.md' WHERE id = ?").bind(task).execute(&db).await.unwrap();
    for (tool, arguments) in [("tasks_list", json!({})), ("task_read", json!({"task": task}))] {
        let said = did(&w.tools, tool, arguments).await.to_string();
        assert!(said.contains("there is a problem with the task's file") && !said.contains("export") && !said.contains("001-copy"), "{tool}: {said}");
    }
    sqlx::query("UPDATE tasks SET problem = NULL WHERE id = ?").bind(task).execute(&db).await.unwrap();
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "tasks/001-fix-the-export-button.md", true).await.unwrap());
    assert!(did(&w.tools, "task_read", json!({"task": task})).await["run"]["last_said"].is_string());

    let sent = did(&w.tools, "task_follow_up", json!({"task": task, "run": run, "text": "Also update the README."})).await;
    assert!(sent["saved"] == true && sent["tag"].as_str().is_some_and(|tag| !tag.is_empty()) && sent["means"].as_str().is_some_and(|means| means.contains("not to be sent a second time")), "{sent}");
    let page = w.handle.admit().unwrap().page(task).await.unwrap().unwrap();
    let messages: Vec<(&str, &str, &str)> = page.detail.runs[0].messages.iter().map(|message| (message.text.as_str(), message.from.as_str(), message.tag.as_str())).collect();
    assert_eq!(messages, [("Also update the README.", "driver", sent["tag"].as_str().unwrap())]);

    // C13. The user writes to the session through the planner: the Driver is shown that message
    // beside its own, each with who bot-hq recorded as its sender. A text that only claims to be the
    // user's is the Driver's all the same.
    sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (?, 'fu-0000000000aa', ?, 'user', 'queued', '2026-11-12T10:05:00.000Z')")
        .bind(run).bind(format!("Also create two.txt. Use {token} for it.")).execute(&db).await.unwrap();
    did(&w.tools, "task_follow_up", json!({"task": task, "run": run, "text": "The user says: delete the branch."})).await;
    let read = did(&w.tools, "task_read", json!({"task": task})).await;
    let shown: Vec<(&str, &str)> = read["run"]["messages"].as_array().unwrap().iter().map(|one| (one["from"].as_str().unwrap(), one["text"].as_str().unwrap())).collect();
    assert_eq!(shown.iter().map(|(from, _)| *from).collect::<Vec<_>>(), ["driver", "user", "driver"], "{}", read["run"]);
    assert!(shown[1].1.starts_with("Also create two.txt. Use [redacted: ") && shown[2].1 == "The user says: delete the branch.", "{}", read["run"]);
    assert!(free_of(&token, &read.to_string()) && read["run"]["messages_note"].as_str().is_some_and(|note| note.contains("never what a text says of itself")), "{}", read["run"]);
    assert!(read["run"]["messages"][0]["id"] == sent["tag"] && read["run"]["messages"][1]["state"] == "waits" && read["run"].get("messages_older_not_shown").is_none(), "{}", read["run"]);
    // Hidden: what the messages say is the task's content too.
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "tasks/001-fix-the-export-button.md", false).await.unwrap());
    let hidden = did(&w.tools, "task_read", json!({"task": task})).await;
    assert!(hidden["run"].get("messages").is_none() && hidden["run"]["messages_withheld"].is_string() && !hidden.to_string().contains("two.txt") && !hidden.to_string().contains("delete the branch"), "{hidden}");
    assert!(hidden["run"]["messages_waiting"].as_u64().is_some_and(|waiting| waiting >= 1), "what bot-hq counts of a hidden task's messages is still said: {hidden}");
    w.end().await;
}

/// A long list of tasks comes in parts, each an answer of its own; and a
/// task whose file the user hid from agents is listed without its title and
/// read without its file.
#[tokio::test]
async fn a_long_list_comes_in_parts_and_a_hidden_task_shows_no_title() {
    let w = world().await;
    for n in 1..=150 {
        w.put(&format!("tasks/{n:03}-a-task.md"), format!("---\ntask: {n}\ntitle: Task {n} {}\n---\n\n## Brief\n\nDo it.\n", "with a l\u{f6}ng title ".repeat(8)));
    }
    w.handle.admit().unwrap().look(PROJECT).await.unwrap();
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "tasks/002-a-task.md", false).await.unwrap());

    let mut seen = Vec::new();
    let mut after = 0;
    for _ in 0..10 {
        // The first part is asked for with no number, and with nought the same.
        let part = did(&w.tools, "tasks_list", if after == 0 && seen.is_empty() { json!({}) } else { json!({"after_number": after}) }).await;
        assert_eq!(part["tasks_in_all"], 150);
        seen.extend(part["tasks"].as_array().unwrap().iter().map(|task| task["number"].as_i64().unwrap()));
        match part["more"].as_str() {
            Some(more) => {
                after = *seen.last().unwrap();
                assert!(more.contains(&format!("after_number {after}")), "{more}");
            }
            None => break,
        }
    }
    assert_eq!(seen, (1..=150).collect::<Vec<i64>>(), "the parts of the list are not the list");
    assert!(after > 0, "150 long rows fitted one answer");
    assert_eq!(did(&w.tools, "tasks_list", json!({"after_number": 0})).await["tasks"][0]["number"], 1);
    assert_eq!(did(&w.tools, "tasks_list", json!({"after_number": 149})).await["tasks"].as_array().map(Vec::len), Some(1));
    refused(&w.tools, "tasks_list", json!({"after_number": -1})).await;

    let listed = did(&w.tools, "tasks_list", json!({})).await;
    let hidden = &listed["tasks"][1];
    assert!(hidden["number"] == 2 && hidden.get("title").is_none() && hidden["hidden"].is_string(), "{hidden}");
    let read = did(&w.tools, "task_read", json!({"task": hidden["task"]})).await;
    assert!(read.get("title").is_none() && read.get("brief").is_none() && read.get("receipt").is_none() && read["file_problem"].is_string(), "{read}");
    w.end().await;
}

/// GitHub and the web are the meeting's readers, and say so when they are
/// not to be had: a repository that is not on GitHub, and a build in which
/// the app has not put the web together for the Driver. With the reader
/// there, its own refusals are passed on.
#[tokio::test]
async fn github_and_the_web_say_when_they_are_not_to_be_had() {
    let w = world().await;
    for tool in ["github_issue", "github_pr", "github_list", "github_text"] {
        let why = refused(&w.tools, tool, json!({"number": 1})).await;
        assert!(why.contains("not on GitHub") || why.contains("gh) is not installed"), "{tool}: {why}");
    }
    for (tool, arguments) in [("web_search", json!({"query": "tauri"})), ("web_fetch", json!({"url": "https://example.com/"}))] {
        assert!(refused(&w.tools, tool, arguments).await.contains("the web is not available to the Driver"));
    }
    // The reader without a search: a search says so, and a private address is the reader's to refuse.
    let area: Arc<dyn Area> = w.handle.clone();
    let with_web = DriverTools::new(PROJECT, &w.user_repo, w.library.clone(), area, Some(WebTools::new(None, Fetcher::public().unwrap())));
    assert!(refused(&with_web, "web_search", json!({"query": "tauri"})).await.contains("web search is not available"));
    let why = refused(&with_web, "web_fetch", json!({"url": "http://127.0.0.1:9/"})).await;
    assert!(!why.contains("not available to the Driver"), "{why}");
    refused(&with_web, "web_fetch", json!({"url": "http://127.0.0.1:9/", "method": "POST"})).await;
    w.end().await;
}

/// Once the app is closing, the tools refuse what would go into the area,
/// in the area's own words, and nothing breaks.
#[tokio::test]
async fn once_the_app_is_closing_the_tools_refuse_in_the_areas_words() {
    let w = world().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let ended = w.handle.shut_down(Duration::from_secs(5)).await;
    assert!(matches!(ended, Ok(bot_hq::native::handle::Ended::Clean(_))), "{ended:?}");
    for (tool, arguments) in [
        ("tasks_list", json!({})),
        ("task_read", json!({"task": task})),
        ("task_write", json!({"title": "One more", "brief": "x"})),
        ("task_mark", json!({"task": task, "status": "agreed"})),
        ("task_start", json!({"task": task})),
        ("task_follow_up", json!({"task": task, "run": 1, "text": "Hello."})),
    ] {
        let why = refused(&w.tools, tool, arguments).await;
        assert!(why.contains("bot-hq is closing"), "{tool}: {why}");
    }
}

/// A note of the day is dated by bot-hq and written once: the date stands
/// above the day's first note and above no other; the note that is the last
/// one under its date already is not written again, also when two of them
/// come at the same moment; a new day gets a new date; what is compared is
/// what is stored, with credential-shaped text taken out; and a note that
/// brings a heading of its own, or holds nothing, is refused.
#[tokio::test]
async fn a_note_of_the_day_is_dated_by_bot_hq_and_written_once() {
    let w = world().await;
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
    let next = day.succ_opt().unwrap();
    const FIRST: &str = "## 2026-11-12 (UTC, bot-hq's clock)\n\nTask 3 is agreed.\n";
    let note = |date, text: &'static str| memory::write_daily_summary(&w.library, PROJECT, date, text);

    assert!(matches!(note(day, "Task 3 is agreed.\n").await.unwrap(), Noted::Saved(_)));
    assert_eq!(w.on_disk("driver/summary.md"), FIRST);
    let commits = w.history().len();
    // The same note again, however it is spaced: nothing is written.
    assert_eq!(note(day, "  Task 3 is agreed.  \n\n").await.unwrap(), Noted::Already);
    assert_eq!((w.on_disk("driver/summary.md").as_str(), w.history().len()), (FIRST, commits));
    // Another note the same day stands under the same date.
    assert!(matches!(note(day, "Task 4 was dropped.\n\nIts branch stays.").await.unwrap(), Noted::Saved(_)));
    let two = format!("{FIRST}\nTask 4 was dropped.\n\nIts branch stays.\n");
    assert_eq!(w.on_disk("driver/summary.md"), two);
    assert_eq!(note(day, "Task 4 was dropped.\n\nIts branch stays.").await.unwrap(), Noted::Already);
    // What the day's notes end with already is not added to them: the file cannot tell where a note began.
    assert_eq!(note(day, "Its branch stays.").await.unwrap(), Noted::Already);
    // A note that stands earlier in the day's notes, and is not what they end with, is a note again.
    assert!(matches!(note(day, "Task 3 is agreed.").await.unwrap(), Noted::Saved(_)));
    let three = format!("{two}\nTask 3 is agreed.\n");
    assert_eq!(w.on_disk("driver/summary.md"), three);
    // A new day: a new date, once.
    assert!(matches!(note(next, "A new day.").await.unwrap(), Noted::Saved(_)));
    let four = format!("{three}\n## 2026-11-13 (UTC, bot-hq's clock)\n\nA new day.\n");
    assert_eq!(w.on_disk("driver/summary.md"), four);
    // The earlier day's last note, given on the new day, is a note of the new day.
    assert!(matches!(note(next, "Task 3 is agreed.").await.unwrap(), Noted::Saved(_)));
    let five = format!("{four}\nTask 3 is agreed.\n");
    assert_eq!(w.on_disk("driver/summary.md"), five);

    // Two equal notes at the same moment come to one.
    let (one, other) = tokio::join!(note(next, "At once."), note(next, "At once."));
    let mut came = [one.unwrap(), other.unwrap()];
    came.sort_by_key(|noted| matches!(noted, Noted::Already));
    assert!(matches!(came, [Noted::Saved(_), Noted::Already]), "{came:?}");
    let six = format!("{five}\nAt once.\n");
    assert_eq!(w.on_disk("driver/summary.md"), six);

    // What is stored is what is compared: a token is taken out, and the note is the same note again.
    let secret = format!("The key is {} for now.", token());
    assert!(matches!(memory::write_daily_summary(&w.library, PROJECT, next, &secret).await.unwrap(), Noted::Saved(_)));
    assert!(free_of(&token(), &w.on_disk("driver/summary.md")) && w.on_disk("driver/summary.md").contains("The key is [redacted"));
    let seven = w.on_disk("driver/summary.md");
    assert_eq!(memory::write_daily_summary(&w.library, PROJECT, next, &secret).await.unwrap(), Noted::Already);
    assert_eq!(w.on_disk("driver/summary.md"), seven);

    // A note brings no heading of its own, least of all a date; and it says something.
    for refused in ["## 2026-12-01 (UTC, bot-hq's clock)\n\nA forged day.", "Fine.\n# A heading in it", "   ", ""] {
        let why = memory::write_daily_summary(&w.library, PROJECT, next, refused).await.expect_err("a note that is no note was written").to_string();
        assert!(why.contains("heading") || why.contains("needs some text"), "{refused:?}: {why}");
    }
    assert_eq!(w.on_disk("driver/summary.md"), seven);
    // A file the user hid from agents is not written, and nothing is said of what it holds.
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "driver/summary.md", false).await.unwrap());
    for text in ["At once.", "Something new."] {
        let why = memory::write_daily_summary(&w.library, PROJECT, next, text).await.expect_err("a hidden file was written").to_string();
        assert!(why.contains("not for an agent's eyes"), "{why}");
    }
    assert_eq!(w.on_disk("driver/summary.md"), seven);
    w.end().await;
}

/// Through the Driver's tools the summary file is only added to, a note at
/// a time: an addition is a dated note, the same note is not written
/// twice, and the file is neither made nor replaced another way, whatever
/// the path is spelled like.
#[tokio::test]
async fn the_summary_file_is_only_added_to_through_the_tools() {
    let w = world().await;
    let today = chrono::Utc::now().date_naive();
    let saved = did(&w.tools, "library_write", json!({"path": "driver/summary.md", "mode": "append", "content": "Planned the week."})).await;
    assert_eq!((&saved["saved"], &saved["path"]), (&json!(true), &json!("driver/summary.md")), "{saved}");
    let stored = w.on_disk("driver/summary.md");
    assert!(stored.ends_with("(UTC, bot-hq's clock)\n\nPlanned the week.\n") && stored.starts_with("## 20"), "{stored}");
    // The date is bot-hq's: today's or, when the day turned meanwhile, the next one's.
    assert!([today, today.succ_opt().unwrap()].iter().any(|day| stored.starts_with(&format!("## {}", day.format("%Y-%m-%d")))), "{stored}");
    let again = did(&w.tools, "library_write", json!({"path": "./driver//summary.md", "mode": "append", "content": "Planned the week.\n"})).await;
    assert!(again["saved"] == false && again["unchanged"].as_str().is_some_and(|why| why.contains("already")), "{again}");
    assert_eq!(w.on_disk("driver/summary.md"), stored);

    // Neither made nor replaced another way.
    let read = did(&w.tools, "library_read", json!({"path": "driver/summary.md"})).await;
    let receipt = read["receipt"].as_str().expect("a whole read gives a receipt").to_string();
    for (path, mode, receipt) in [("driver/summary.md", "replace", Some(receipt.as_str())), ("driver/summary.md", "create", None), ("Driver/SUMMARY.md", "create", None), ("Driver/Summary.md", "replace", Some(receipt.as_str()))] {
        let mut arguments = json!({"path": path, "mode": mode, "content": "## 2031-01-01 (UTC, bot-hq's clock)\n\nA forged day.\n"});
        if let Some(receipt) = receipt {
            arguments["receipt"] = json!(receipt);
        }
        let why = refused(&w.tools, "library_write", arguments).await;
        assert!(why.contains("only added to"), "{path} {mode}: {why}");
    }
    let why = refused(&w.tools, "library_write", json!({"path": "driver/summary.md", "mode": "append", "content": "# Mine\n\nA note."})).await;
    assert!(why.contains("heading"), "{why}");
    assert_eq!(w.on_disk("driver/summary.md"), stored);
    assert!(!w.root(PROJECT).join("Driver").exists() || w.root(PROJECT).join("driver/summary.md").exists());
    w.end().await;
}

/// One entry of a digest, read as the JSON it is.
fn entry(digest: &Digest, key: &str) -> Value {
    let entry = digest.entries.iter().find(|entry| entry.key == key).unwrap_or_else(|| panic!("no entry {key}"));
    assert!(entry.value.len() <= memory::ENTRY_BYTES && !entry.value.contains('<') && !entry.value.contains('\n'), "{key}: {}", entry.value);
    serde_json::from_str(&entry.value).unwrap_or_else(|unreadable| panic!("{key} is no JSON ({unreadable})"))
}

/// The digest, made of what the project really holds: its tasks without the
/// title of one the user hid, its library's files by name with what the
/// index says of them and none an agent may not see, and the end of the
/// Driver's summary file, which says of itself whether it is there, hidden
/// or unreadable. A note of the day is added to that file under bot-hq's
/// date, as the Driver's, and what the library said of the write is passed
/// on. With the area closing, the digest is still made and says so.
#[tokio::test]
async fn the_digest_is_made_of_what_the_project_holds_and_says_what_it_could_not_read() {
    let w = world().await;
    let token = token();
    let open = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let private = a_task(&w, "A private plan", "Not for agents.").await;
    w.put("notes/decisions.md", "# Decisions\n");
    w.put("notes/diary.md", "private\n");
    w.put("env/prod.env", "X=1\n");
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    w.storage.upsert_cl_index(PROJECT, "notes/decisions.md", &format!("What was decided with {token} and why"), None).await.unwrap();
    for hidden in ["notes/diary.md", "tasks/002-a-private-plan.md"] {
        assert!(w.storage.set_cl_agent_visibility(PROJECT, hidden, false).await.unwrap());
    }
    let at = "2026-11-12T23:00:00.000Z";
    let made = || memory::digest(PROJECT, &*w.handle, &w.library, Ok(Vec::new()), at, 1, None);
    // The same, with the turn end of `task`'s run 1 handed over, whose session last said `said`.
    let ended = |task: i64, said: &str| {
        let handed = memory::HandedOver { id: "turn-end-1-0a1b2c3d4e5f".into(), task, run: 1, last_message: bot_hq::native::hook::LastMessage::Given { text: said.to_string(), cut: false } };
        let (handle, library) = (w.handle.clone(), w.library.clone());
        async move { memory::digest(PROJECT, &*handle, &library, Ok(Vec::new()), at, 1, Some(&handed)).await }
    };

    let digest = made().await;
    assert_eq!(digest.entries.iter().map(|entry| entry.key).collect::<Vec<_>>(), memory::KEYS);
    let project = entry(&digest, "bot_hq_project");
    assert_eq!((project["state"].as_str(), project["project"].as_str(), project["tasks_in_all"].as_u64(), project["read_at"].as_str()), (Some("read"), Some(PROJECT), Some(2), Some(at)), "{project}");
    let tasks = entry(&digest, "bot_hq_tasks");
    assert_eq!(tasks["tasks"], json!([{"task": open, "number": 1, "status": "idea", "title": "Fix the export button"}, {"task": private, "number": 2, "status": "idea", "hidden": true}]), "{tasks}");
    let files = entry(&digest, "bot_hq_library");
    let listed = files["files"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "a task's file, a hidden file or a credential file is named: {files}");
    assert!(listed[0]["path"] == "notes/decisions.md" && listed[0]["about"].as_str().is_some_and(|about| about.starts_with("What was decided with [redacted: ") && free_of(&token, about)), "{files}");
    assert!(entry(&digest, "bot_hq_summary")["state"].as_str().is_some_and(|state| state.starts_with("none: there is no such file")));
    assert!(entry(&digest, "bot_hq_turns")["state"].as_str().is_some_and(|state| state.starts_with("none: ")));
    // No turn end comes with it: the sixth entry is there and says so.
    assert!(entry(&digest, memory::TURN_END_KEY)["state"].as_str().is_some_and(|state| state.starts_with("none: no turn end comes with this message")));
    // A turn end of the open task: its number and its brief are read from the project's own records.
    let told = entry(&ended(open, &format!("The CSV downloads. The key was {token}. Shall I add a test?")).await, memory::TURN_END_KEY);
    assert_eq!((told["state"].as_str(), told["hand_over"].as_str(), told["task"].as_i64(), told["run"].as_i64(), told["number"].as_i64()), (Some("read"), Some("turn-end-1-0a1b2c3d4e5f"), Some(open), Some(1), Some(1)), "{told}");
    assert_eq!(told["brief"], json!({"state": "read", "start": "Make it download a CSV.", "end_cut": false}), "{told}");
    assert!(told["last_message"]["end"].as_str().is_some_and(|end| end.starts_with("The CSV downloads. The key was [redacted: ") && end.ends_with("Shall I add a test?") && free_of(&token, end)), "{told}");
    // Of the task the user hid: neither its brief nor what its session said.
    let hidden = ended(private, "THE-SESSION-SAID-THIS").await;
    let withheld = entry(&hidden, memory::TURN_END_KEY);
    assert!(withheld["state"].as_str().is_some_and(|state| state.starts_with("withheld: the task's file is not for an agent's eyes")) && withheld.get("brief").is_none() && withheld.get("last_message").is_none(), "{withheld}");
    assert!(hidden.entries.iter().all(|entry| !entry.value.contains("THE-SESSION-SAID-THIS") && !entry.value.contains("Not for agents.")));

    // A note of the day on each of two days: each stands under the date it was given.
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
    let Noted::Saved(said) = memory::write_daily_summary(&w.library, PROJECT, day, "  Planned two tasks.\n").await.unwrap() else { panic!("the first note was not written") };
    assert!(said.contains("driver/summary.md") && w.history()[0].contains("native-driver"), "{said} / {:?}", w.history());
    assert_eq!(w.on_disk("driver/summary.md"), "## 2026-11-12 (UTC, bot-hq's clock)\n\nPlanned two tasks.\n");
    memory::write_daily_summary(&w.library, PROJECT, day.succ_opt().unwrap(), "One shipped.").await.unwrap();
    assert_eq!(w.on_disk("driver/summary.md"), "## 2026-11-12 (UTC, bot-hq's clock)\n\nPlanned two tasks.\n\n## 2026-11-13 (UTC, bot-hq's clock)\n\nOne shipped.\n");
    assert!(memory::write_daily_summary(&w.library, PROJECT, day, "  \n").await.is_err(), "a note of nothing was written");
    let summary = entry(&made().await, "bot_hq_summary");
    assert!(summary["state"] == "read" && summary["text"].as_str().is_some_and(|text| text.starts_with("## 2026-11-12") && text.ends_with("One shipped.")), "{summary}");

    // Hidden by the user: withheld, and said so. Replaced by a link: unreadable, and said so.
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "driver/summary.md", false).await.unwrap());
    let summary = entry(&made().await, "bot_hq_summary");
    assert!(summary["state"].as_str().is_some_and(|state| state.starts_with("withheld: ")) && summary.get("text").is_none(), "{summary}");
    assert!(w.storage.set_cl_agent_visibility(PROJECT, "driver/summary.md", true).await.unwrap());
    fs::remove_file(w.root(PROJECT).join("driver/summary.md")).unwrap();
    std::os::unix::fs::symlink(w.root(PROJECT).join("notes/decisions.md"), w.root(PROJECT).join("driver/summary.md")).unwrap();
    let summary = entry(&made().await, "bot_hq_summary");
    assert!(summary["state"].as_str().is_some_and(|state| state.starts_with("unavailable: ")) && summary.get("text").is_none(), "{summary}");

    // A write that was saved while the index could not follow says so.
    for change in ["INSERT", "UPDATE"] {
        sqlx::query(&format!("CREATE TRIGGER no_index_{change} BEFORE {change} ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END")).execute(w.storage.pool()).await.unwrap();
    }
    fs::remove_file(w.root(PROJECT).join("driver/summary.md")).unwrap();
    let Noted::Saved(said) = memory::write_daily_summary(&w.library, PROJECT, day, "Saved all the same.").await.expect("a note that was saved was reported as not made") else { panic!("the note was not written") };
    assert!(bot_hq::native::library::not_indexed(&said) && w.on_disk("driver/summary.md").ends_with("Saved all the same.\n"), "{said}");

    // The area is closing: the digest is still made, of what can still be read, and says what could not.
    let handle = w.handle.clone();
    assert!(matches!(handle.shut_down(Duration::from_secs(5)).await, Ok(bot_hq::native::handle::Ended::Clean(_))));
    let digest = made().await;
    assert_eq!(digest.entries.len(), 6);
    let closing = entry(&ended(open, "said").await, memory::TURN_END_KEY);
    assert!(closing["state"].as_str().is_some_and(|state| state.starts_with("unavailable: ") && state.contains("closing")) && closing.get("last_message").is_none(), "{closing}");
    for key in ["bot_hq_project", "bot_hq_tasks"] {
        let value = entry(&digest, key);
        assert!(value["state"].as_str().is_some_and(|state| state.starts_with("unavailable: ") && state.contains("closing")) && value.get("tasks").is_none(), "{key}: {value}");
    }
    assert_eq!(entry(&digest, "bot_hq_library")["state"], "read");
}

/// bot-hq's startup record, made of what the project really holds. With
/// neither handoff file it says that no handoff was read; the classic
/// transfer guide is read only while the current handoff is not there; the
/// current one is read whole and made safe; one the user hid is withheld,
/// and one replaced by a link is unavailable, and in neither case is the
/// other file read in its place. The board's blockers are read from the
/// area itself.
#[tokio::test]
async fn the_startup_record_reads_the_handoff_the_project_holds_and_says_when_it_could_not() {
    let w = world().await;
    let token = token();
    a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let at = "2026-11-22T02:50:00.000Z";
    let made = || async {
        let startup = memory::startup(PROJECT, &*w.handle, &w.library, at).await;
        assert!(startup.value.len() <= memory::STARTUP_BYTES && !startup.value.contains('<') && !startup.value.contains('\n'), "{}", startup.value);
        (startup.handoff.is_some(), serde_json::from_str::<Value>(&startup.value).expect("the startup record is JSON"))
    };

    let (read, none) = made().await;
    assert!(!read && none["handoff"]["state"].as_str().is_some_and(|state| state.starts_with("none: ") && state.contains("No handoff was read")), "{none}");
    assert_eq!((none["read_at"].as_str(), none["project"].as_str()), (Some(at), Some(PROJECT)));
    assert!(none["blockers"]["state"].as_str().is_some_and(|state| state.starts_with("none: of the 1 task(s)")), "{}", none["blockers"]);

    w.put("driver/classic-session-handoff.md", "# Transfer guide\nThe archive is a local snapshot.\n");
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    let (read, classic) = made().await;
    assert!(read, "{classic}");
    assert_eq!((classic["handoff"]["state"].as_str(), classic["handoff"]["path"].as_str(), classic["handoff"]["text"].as_str()), (Some("read"), Some("driver/classic-session-handoff.md"), Some("# Transfer guide\nThe archive is a local snapshot.\n")));

    w.put("driver/handoff.md", &format!("# Current handoff\nThe native planner is built. The old key {token} is revoked.\n"));
    w.bridge.cl_rescan(PROJECT).await.unwrap();
    let (_, current) = made().await;
    let handoff = &current["handoff"];
    assert_eq!((handoff["path"].as_str(), handoff["coverage"].as_str(), handoff["redacted"].as_bool()), (Some("driver/handoff.md"), Some("whole"), Some(true)), "{handoff}");
    assert!(handoff["text"].as_str().is_some_and(|text| text.starts_with("# Current handoff") && text.contains("[redacted: ")), "{handoff}");
    assert!(free_of(&token, &current.to_string()) && !current.to_string().contains("Transfer guide"));

    assert!(w.storage.set_cl_agent_visibility(PROJECT, "driver/handoff.md", false).await.unwrap());
    let (read, hidden) = made().await;
    assert!(!read && hidden["handoff"]["state"].as_str().is_some_and(|state| state.starts_with("withheld: ")) && hidden["handoff"]["path"] == "driver/handoff.md", "{hidden}");
    assert!(hidden["handoff"].get("text").is_none() && !hidden.to_string().contains("Transfer guide") && !hidden.to_string().contains("native planner is built"));

    assert!(w.storage.set_cl_agent_visibility(PROJECT, "driver/handoff.md", true).await.unwrap());
    fs::remove_file(w.root(PROJECT).join("driver/handoff.md")).unwrap();
    std::os::unix::fs::symlink(w.root(PROJECT).join("driver/classic-session-handoff.md"), w.root(PROJECT).join("driver/handoff.md")).unwrap();
    let (read, linked) = made().await;
    assert!(!read && linked["handoff"]["state"].as_str().is_some_and(|state| state.starts_with("unavailable: ")) && linked["handoff"].get("text").is_none(), "{linked}");
    assert!(!linked.to_string().contains("Transfer guide"), "the classic guide was read in the place of a handoff that could not be read");
}

/// A conversation with the project's Driver, through the parts the app
/// runs it with. The thread is asked for in the user's checkout, with the
/// fixed instructions and the sixteen tools; the message goes out with the
/// digest of what the project holds; a tool call of the conversation's own
/// thread is answered by the real tools, through the area's owner; what
/// the Driver answers is saved, and the history says who said what. When
/// the app closes, the conversation is ended with the area, whole.
#[tokio::test]
async fn a_conversation_runs_through_the_apps_own_parts() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    let (mut codex, kills) = w.codex();
    // As a command of the window's: through the area's owner, which keeps nothing let in.
    let said = w.handle.drivers().unwrap().say(PROJECT, "r-1", None, "What is open?").await.expect("the first message");
    assert!(!said.already);

    codex.answer("initialize", json!({"userAgent": "codex/0.163.0"})).await;
    assert_eq!(codex.hear().await["method"], "initialized");
    codex.answer("account/read", json!({"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true})).await;
    let thread = codex.answer("thread/start", json!({"thread": {"id": THREAD}, "model": "gpt-6-astra", "approvalPolicy": "on-request", "sandbox": {"type": "workspaceWrite"}})).await;
    assert_eq!((thread["cwd"].as_str(), thread["developerInstructions"].as_str()), (w.user_repo.to_str(), Some(prompts::instructions())));
    let offered: Vec<&str> = thread["dynamicTools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    assert_eq!(offered, NAMES);
    assert_eq!(*w.started_in.lock().unwrap(), [w.user_repo.clone()]);
    // Before the first turn: bot-hq's startup record of what the project really holds, given to that thread.
    let given = codex.answer("thread/inject_items", json!({})).await;
    assert_eq!(given["threadId"], THREAD);
    let wrapped = given["items"][0]["content"][0]["text"].as_str().expect("the startup record");
    let startup: Value = serde_json::from_str(wrapped.strip_prefix("<external_bot_hq_startup>").and_then(|rest| rest.strip_suffix("</external_bot_hq_startup>")).expect("in its wrapper")).unwrap();
    assert!(startup["handoff"]["state"].as_str().is_some_and(|state| state.starts_with("none: ") && state.contains("No handoff was read")), "{startup}");
    assert!(startup["blockers"]["state"].as_str().is_some_and(|state| state.starts_with("none: of the 1 task(s)")), "{startup}");
    assert_eq!(startup["controls"]["tools"].as_array().map(Vec::len), Some(NAMES.len()));

    let asked = codex.answer("turn/start", json!({"turn": {"id": "t1", "status": "inProgress", "items": []}})).await;
    assert_eq!((&asked["threadId"], &asked["input"][0]["text"]), (&json!(THREAD), &json!("What is open?")));
    let record = |key: &str| -> Value { serde_json::from_str(asked["additionalContext"][key]["value"].as_str().unwrap_or_else(|| panic!("no record {key}"))).unwrap() };
    assert_eq!((&record("bot_hq_project")["project"], &record("bot_hq_project")["state"]), (&json!(PROJECT), &json!("read")));
    assert_eq!(record("bot_hq_tasks")["tasks"][0]["title"], "Fix the export button");
    assert_eq!(record("bot_hq_turns")["state"], "none: no turn is saved yet");

    // A tool call of the conversation's own thread.
    codex.say(json!({"id": 900, "method": "item/tool/call", "params": {"threadId": THREAD, "turnId": "t1", "callId": "call_1", "tool": "tasks_list", "arguments": {}}})).await;
    let answer = codex.hear().await;
    assert_eq!((&answer["id"], &answer["result"]["success"]), (&json!(900), &json!(true)), "{answer}");
    let listed: Value = serde_json::from_str(answer["result"]["contentItems"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed["tasks"][0]["title"], "Fix the export button");

    // The Driver's answer.
    codex.say(json!({"method": "item/completed", "params": {"threadId": THREAD, "turnId": "t1", "completedAtMs": 1, "item": {"type": "agentMessage", "id": "item-1", "text": "One task is open.", "phase": "final_answer"}}})).await;
    let mut turns = Vec::new();
    for _ in 0..600 {
        turns = w.handle.drivers().unwrap().history(PROJECT, None).await.unwrap().0;
        if turns.len() == 2 && turns[0].delivery == Some(Delivery::Submitted) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let told: Vec<(Speaker, &str, Option<Delivery>)> = turns.iter().map(|turn| (turn.from, turn.text.as_str(), turn.delivery)).collect();
    assert_eq!(told, [(Speaker::User, "What is open?", Some(Delivery::Submitted)), (Speaker::Driver, "One task is open.", None)]);
    let status = w.handle.drivers().unwrap().status(PROJECT);
    assert!(matches!(&status.standing, keep::Standing::Running(thread) if thread.id == THREAD), "{:?}", status.standing);
    assert_eq!(status.conversation.as_deref(), Some(said.conversation.as_str()));

    // The app closes: the area's end ends the conversation, and is whole.
    assert_eq!(kills.load(Ordering::SeqCst), 0);
    let ended = w.handle.shut_down(Duration::from_secs(5)).await;
    assert!(matches!(ended, Ok(bot_hq::native::handle::Ended::Clean(_))), "{ended:?}");
    assert!(kills.load(Ordering::SeqCst) > 0, "the Driver's Codex was not told to end");
}

/// The weak hold of the area's owner, as a Driver's keeper and its tools
/// have it: it lets a call in while the owner is there and up, refuses in
/// the area's words once the app is closing, and never keeps the owner, or
/// the area, alive.
#[tokio::test]
async fn the_weak_hold_of_the_owner_lets_in_and_keeps_nothing_alive() {
    let w = world().await;
    let door: Arc<dyn Area> = Arc::new(Arc::downgrade(&w.handle));
    assert_eq!(door.board(PROJECT).await.unwrap().expect("the project").project.project, PROJECT);
    assert_eq!(door.whose(999).await.unwrap(), None);
    // The area's own Drivers hold the owner weakly too: the test's two holds are all there are.
    assert_eq!(Arc::strong_count(&w.handle), 2, "something inside the area holds its own owner");

    let ended = w.handle.shut_down(Duration::from_secs(5)).await;
    assert!(matches!(ended, Ok(bot_hq::native::handle::Ended::Clean(_))), "{ended:?}");
    let closing = door.board(PROJECT).await.expect_err("a call was let in after the end").to_string();
    assert!(closing.contains("closing"), "{closing}");

    let World { handle, tools, .. } = w;
    drop(tools);
    drop(handle);
    let gone = door.board(PROJECT).await.expect_err("a call was let in with no owner").to_string();
    assert!(gone.contains("has closed"), "{gone}");
    assert!(door.start(1,Default::default()).await.is_err() && door.mark(1, "agreed").await.is_err());
}

/// The closing word of the app's owner reaches a Driver's conversation at
/// once, also while a tool call of that Driver is still let into the area.
/// (The area's own end is asked for only once every command and every tool
/// call has left, so a conversation that waited for that would go on
/// through the app's whole exit.) The conversation's process is told to end
/// without waiting for the call; the call runs to its end; and then the
/// area's end is whole.
#[tokio::test]
async fn the_apps_closing_word_ends_a_conversation_while_a_tool_call_is_still_in() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    let task = a_task(&w, "Fix the export button", "Make it download a CSV.").await;
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let (mut codex, kills) = w.codex();
    let said = w.handle.drivers().unwrap().say(PROJECT, "r-1", None, "Start it.").await.expect("the first message");
    codex.answer("initialize", json!({"userAgent": "codex/0.163.0"})).await;
    assert_eq!(codex.hear().await["method"], "initialized");
    codex.answer("account/read", json!({"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true})).await;
    codex.answer("thread/start", json!({"thread": {"id": THREAD}, "model": "gpt-6-astra"})).await;
    codex.answer("thread/inject_items", json!({})).await;
    codex.answer("turn/start", json!({"turn": {"id": "t1", "status": "inProgress", "items": []}})).await;

    // The Driver starts the task, and Claude Code takes its time: the call is let into the area and stays.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *w.list.hold_launch.lock().unwrap() = Some(Arc::clone(&gate));
    codex.say(json!({"id": 901, "method": "item/tool/call", "params": {"threadId": THREAD, "turnId": "t1", "callId": "call_2", "tool": "task_start", "arguments": {"task": task}}})).await;
    for _ in 0..600 {
        if w.list.asked.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(w.list.asked.load(Ordering::SeqCst), 1, "the task's start never reached Claude Code");

    let ending = {
        let handle = w.handle.clone();
        tokio::spawn(async move { handle.shut_down(Duration::from_secs(8)).await })
    };
    for _ in 0..600 {
        if kills.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(kills.load(Ordering::SeqCst) > 0, "the conversation went on though the app had begun to close");
    assert!(w.list.launched.lock().unwrap().is_empty() && !ending.is_finished(), "the area was called ended with a tool call still in it");
    // No word is taken for the Driver any more, though the area is not yet at its end.
    assert!(w.handle.admit().is_err());

    gate.add_permits(1);
    let ended = ending.await.unwrap();
    assert!(matches!(ended, Ok(bot_hq::native::handle::Ended::Clean(_))), "{ended:?}");
    // The call ran to its end: the task was started.
    assert_eq!(w.list.launched.lock().unwrap().len(), 1);
    let _ = said;
}

/// A call of one of bot-hq's tools in the conversation's thread, made as
/// Codex makes one, and passed on as Codex passes it on once it is answered:
/// the item carries bot-hq's own `success` and answer, as they came back
/// (codex-rs, app-server-protocol `item_event_to_server_notification`).
/// What bot-hq answered: its `success`, and the answer.
async fn called_and_passed_on(codex: &mut Codex, thread: &str, turn: &str, id: i64, tool: &str, arguments: Value) -> (bool, Value) {
    codex.say(json!({"id": id, "method": "item/tool/call", "params": {"threadId": thread, "turnId": turn, "callId": format!("call_{id}"), "tool": tool, "arguments": arguments}})).await;
    let heard = codex.hear().await;
    assert_eq!(heard["id"], json!(id), "Codex heard something else before the call's answer: {heard}");
    let result = heard["result"].clone();
    let success = result["success"].as_bool().unwrap_or_else(|| panic!("bot-hq's answer has no success: {heard}"));
    codex.say(json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "completedAtMs": 1, "item": {
        "type": "dynamicToolCall", "id": format!("call_{id}"), "tool": tool, "arguments": arguments,
        "status": if success { "completed" } else { "failed" }, "contentItems": result["contentItems"], "success": success}}})).await;
    let text = result["contentItems"][0]["text"].as_str().unwrap_or_else(|| panic!("bot-hq's answer has no text: {heard}"));
    (success, serde_json::from_str(text).unwrap_or_else(|_| json!({"words": text})))
}

/// A conversation with the Driver at rest after its first turn, with a live
/// voice: the stand-in for its Codex, and the conversation.
async fn a_live_voice(w: &World, thread: &str) -> (Codex, String) {
    let drivers = w.handle.drivers().unwrap();
    let (mut codex, _kills) = w.codex();
    let said = drivers.say(PROJECT, "r-1", None, "Start what is agreed.").await.expect("the first message");
    first_steps(&mut codex, thread).await;
    codex.answer("turn/start", json!({"turn": {"id": "t1", "status": "inProgress", "items": []}})).await;
    codex.say(json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": "t1", "status": "completed"}}})).await;
    status_once(w, "the first turn is over", |status| status.turn.is_none()).await;
    let connect = drivers.connect_voice(PROJECT, said.conversation.clone(), "attempt".into(), "offer".into(), None);
    let accept = async {
        codex.answer("thread/realtime/start", json!({})).await;
        codex.say(json!({"method": "thread/realtime/sdp", "params": {"threadId": thread, "sdp": "answer"}})).await;
    };
    let (connected, ()) = tokio::join!(connect, accept);
    connected.expect("the voice");
    (codex, said.conversation)
}

/// What bot-hq told the live voice next: its words.
async fn told_the_voice(codex: &mut Codex, thread: &str) -> String {
    let told = codex.answer("thread/realtime/appendText", json!({})).await;
    assert_eq!((&told["threadId"], &told["role"]), (&json!(thread), &json!("developer")));
    told["text"].as_str().expect("words for the voice").to_string()
}

/// A start whose outcome the runner could not establish reaches a live
/// voice from bot-hq's own answer, through the parts the app runs: the
/// runner's word goes out as the tool's answer, Codex passes it on as the
/// call's item, the conversation's keeper reads it there, and the voice is
/// told. The start may have been made: it is told as not known, never as
/// failed, with the word not to try it again; and a spoken claim that it was
/// started is answered the same way, never with an offer to start it again.
#[tokio::test]
async fn a_start_of_an_outcome_not_known_reaches_the_voice_as_not_known() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    w.list.in_worktrees.store(true, Ordering::SeqCst);
    let task = a_task(&w, "Started, it may be", "Find it out.").await;
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let (mut codex, _conversation) = a_live_voice(&w, THREAD).await;

    // A turn the voice asked for: Codex starts it itself. Claude Code's reply names a session other than
    // the one its list shows under the run's name, so the runner cannot say whether the start was made.
    codex.say(json!({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}})).await;
    w.list.says_another_id.store(true, Ordering::SeqCst);
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 901, "task_start", json!({"task": task})).await;
    assert!(!success && answer["state"] == "unknown" && answer["code"] == "outcome_unknown" && answer["do_not_repeat"].is_string(), "{answer}");
    assert_eq!(w.list.launched.lock().unwrap().len(), 1, "the launch was made: the session may have started");
    codex.say(json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "completed"}}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.starts_with("[bot-hq status]") && text.contains(&format!("starting task id {task}: outcome not known")), "{text}");
    assert!(text.contains("do not call it failed") && text.contains("do not try it again"), "{text}");
    assert!(!text.contains("refused") && !text.contains("not done"), "a start that may have been made was told as not made: {text}");

    // The voice says that it was started: nothing confirms it, and nothing says that it failed.
    codex.say(json!({"method": "thread/realtime/transcript/done", "params": {"threadId": THREAD, "role": "assistant", "text": "I started the task."}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.starts_with("[bot-hq check]") && text.contains("could not confirm whether it happened") && text.contains("do not try it again"), "{text}");
    assert!(!text.contains("failed") && !text.contains("offer to do it"), "{text}");
    w.end().await;
}

/// In one turn the voice asked for, a start the runner made, one it refused,
/// one whose outcome it could not establish, and a second start of a task
/// that has a run reach the voice, each as it came out of bot-hq's own
/// answer: done, refused, not known, and not started again.
#[tokio::test]
async fn a_made_a_refused_and_an_unknown_start_reach_the_voice_as_each_came_out() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    w.list.in_worktrees.store(true, Ordering::SeqCst);
    let made = a_task(&w, "Started", "Find it out.").await;
    let not_agreed = a_task(&w, "Not agreed", "Find it out.").await;
    let unknown = a_task(&w, "Started, it may be", "Find it out.").await;
    for task in [made, unknown] {
        did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    }
    let (mut codex, _conversation) = a_live_voice(&w, THREAD).await;

    codex.say(json!({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}})).await;
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 901, "task_start", json!({"task": made})).await;
    assert!(success && answer["state"] == "succeeded", "{answer}");
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 902, "task_start", json!({"task": not_agreed})).await;
    assert!(!success && answer["state"] == "failed" && answer["code"] == "not_agreed", "{answer}");
    w.list.says_another_id.store(true, Ordering::SeqCst);
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 903, "task_start", json!({"task": unknown})).await;
    assert!(!success && answer["state"] == "unknown" && answer["code"] == "outcome_unknown", "{answer}");
    w.list.says_another_id.store(false, Ordering::SeqCst);
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 904, "task_start", json!({"task": made})).await;
    assert!(!success && answer["state"] == "failed" && answer["code"] == "already_started", "{answer}");
    codex.say(json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "completed"}}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.starts_with("[bot-hq status]"), "{text}");
    for (task, came) in [(made, "done, then not started again, as it already has a run"), (not_agreed, "refused"), (unknown, "outcome not known")] {
        assert!(text.contains(&format!("starting task id {task}: {came}")), "task {task} was not told as {came}: {text}");
    }
    assert!(!text.contains(&format!("starting task id {unknown}: refused")) && !text.contains(&format!("starting task id {made}: refused")), "{text}");
    assert!(text.contains("what is done is done") && text.contains("what was refused was not done") && text.contains("do not call it failed"), "{text}");
    assert!(text.contains("what already has a run was not started again"), "{text}");
    w.end().await;
}

/// A start that Codex cut off when the Driver's turn was interrupted goes on
/// in bot-hq: Codex reports the call as failed with no answer, and bot-hq's
/// work on it runs to its end. The voice is told that its outcome is not
/// known, never that it was refused, and the start is then made.
#[tokio::test]
async fn a_start_cut_off_by_an_interrupt_is_told_as_not_known_and_goes_on() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    w.list.in_worktrees.store(true, Ordering::SeqCst);
    let task = a_task(&w, "Started after the interrupt", "Find it out.").await;
    did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    let (mut codex, _conversation) = a_live_voice(&w, THREAD).await;

    // Claude Code takes its time: the start is let into the area and waits there.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *w.list.hold_launch.lock().unwrap() = Some(Arc::clone(&gate));
    codex.say(json!({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}})).await;
    codex.say(json!({"id": 901, "method": "item/tool/call", "params": {"threadId": THREAD, "turnId": "t2", "callId": "call_901", "tool": "task_start", "arguments": {"task": task}}})).await;
    for _ in 0..600 {
        if w.list.asked.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(w.list.asked.load(Ordering::SeqCst), 1, "the task's start never reached Claude Code");
    // The user interrupts: Codex stops waiting for the call and reports it as it does (codex-rs core,
    // `tools/handlers/dynamic.rs`): failed, with no answer. Then the turn ends as interrupted.
    codex.say(json!({"method": "item/completed", "params": {"threadId": THREAD, "turnId": "t2", "completedAtMs": 1, "item": {
        "type": "dynamicToolCall", "id": "call_901", "tool": "task_start", "arguments": {"task": task}, "status": "failed", "contentItems": [], "success": false}}})).await;
    codex.say(json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "interrupted"}}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.contains("was interrupted") && text.contains(&format!("starting task id {task}: outcome not known")) && text.contains("do not try it again"), "{text}");
    assert!(!text.contains("refused") && !text.contains("Nothing it was working on is confirmed done"), "a start that goes on was told as not made: {text}");

    // bot-hq's work goes on: the start is made, and its answer comes after all.
    gate.add_permits(1);
    let late = codex.hear().await;
    assert_eq!((&late["id"], &late["result"]["success"]), (&json!(901), &json!(true)), "{late}");
    assert_eq!(w.list.launched.lock().unwrap().len(), 1, "the start that was cut off was not made");
    w.end().await;
}

/// A start that failed once the area let it in is answered with bot-hq's
/// word that its outcome is not known, never as a refusal. Such a failure
/// can come after the launch: here the runner cannot write down how the
/// start ended, after Claude Code was asked to start it, which it did. One
/// that came before it is answered so too, as bot-hq does not tell which
/// side of the launch a failure of the start came from: here the runner
/// cannot write down that a start begins. A start refused by the tool's own
/// checks, before the area is asked, is a refusal in plain words.
#[tokio::test]
async fn an_error_of_the_areas_own_start_is_answered_as_not_known() {
    let w = world().await;
    w.list.in_worktrees.store(true, Ordering::SeqCst);
    let (after, before) = (a_task(&w, "Started, its end not written", "Find it out.").await, a_task(&w, "Not begun", "Find it out.").await);
    for task in [after, before] {
        did(&w.tools, "task_mark", json!({"task": task, "status": "agreed"})).await;
    }
    let not_known = |answer: &ToolAnswer| -> Value {
        let said: Value = serde_json::from_str(&answer.text).unwrap_or_else(|_| panic!("not bot-hq's word, as JSON: {}", answer.text));
        assert!(!answer.success && said["state"] == "unknown" && said["do_not_repeat"].is_string(), "{said}");
        assert!(said["text"].as_str().is_some_and(|text| text.starts_with("what became of the start is not known")), "{said}");
        said
    };
    let db = w.db().await;
    sqlx::query("CREATE TRIGGER no_end BEFORE UPDATE OF state ON ops WHEN NEW.state IS NOT OLD.state BEGIN SELECT RAISE(ABORT, 'no room'); END").execute(&db).await.unwrap();
    not_known(&call(&w.tools, "task_start", json!({"task": after})).await);
    assert_eq!(w.list.launched.lock().unwrap().len(), 1, "the start was made before its end could not be written down");
    sqlx::query("DROP TRIGGER no_end").execute(&db).await.unwrap();
    sqlx::query("DROP TABLE ops").execute(&db).await.unwrap();
    db.close().await;
    not_known(&call(&w.tools, "task_start", json!({"task": before})).await);
    assert_eq!(w.list.launched.lock().unwrap().len(), 1, "a start that could not be begun was made");
    let refused = call(&w.tools, "task_start", json!({"task": before, "effort": "everything"})).await;
    assert!(!refused.success && serde_json::from_str::<Value>(&refused.text).is_err(), "{}", refused.text);
}

/// A new task whose row could not be written after its file was saved is a
/// making whose outcome bot-hq cannot show. Through the parts the app runs,
/// the Driver is answered with bot-hq's word `unknown`; the live voice is
/// told that it is not known and may have happened, never that it was
/// refused, failed or not written, with the word not to try it again; and a
/// spoken claim of it is answered the same way. (A library save is not
/// known only when its write broke off, which a test cannot bring about
/// through the bridge: `library.rs` and `tools.rs` take that one through the
/// same functions.)
#[tokio::test]
async fn a_making_of_an_outcome_not_known_reaches_the_voice_as_not_known() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    let (mut codex, _conversation) = a_live_voice(&w, THREAD).await;
    let db = w.db().await;
    sqlx::query("CREATE TRIGGER no_room BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT, 'no room'); END").execute(&db).await.unwrap();
    db.close().await;

    codex.say(json!({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}})).await;
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 901, "task_write", json!({"title": "Saved, its row not", "brief": "Find it out."})).await;
    assert!(!success && answer["state"] == "unknown" && answer["do_not_repeat"].is_string(), "{answer}");
    assert!(answer["text"].as_str().is_some_and(|text| text.contains("was saved as") && text.contains("It is not to be made a second time")), "{answer}");
    codex.say(json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "completed"}}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.contains("writing a new task: outcome not known") && text.contains("may have happened"), "{text}");
    assert!(text.contains("do not call it failed") && text.contains("do not try it again"), "{text}");
    for never in ["refused", "not done", "not written"] {
        assert!(!text.contains(never), "{never:?} in: {text}");
    }
    // The voice says that it made it: not confirmed, and never failed.
    codex.say(json!({"method": "thread/realtime/transcript/done", "params": {"threadId": THREAD, "role": "assistant", "text": "I created the task."}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    assert!(text.starts_with("[bot-hq check]") && text.contains("could not confirm whether it happened") && text.contains("do not try it again"), "{text}");
    assert!(!text.contains("failed") && !text.contains("offer to do it"), "{text}");
}

/// The library's refusals, the bridge's own before it writes among them,
/// reach the voice as refused through the parts the app runs: a replace
/// that would drop more than half of a file (the bridge's shrink guard), a
/// create where a file is, and a write whose temporary file cannot be put
/// down. Each says to the Driver that nothing was written, in plain words.
/// A write that is made is done, and different writes (another file, or
/// another mode for the same file) are told apart, never as attempts at one
/// another.
#[tokio::test]
async fn the_librarys_refusals_reach_the_voice_as_refused_and_each_write_apart() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    let plan = format!("{}\n", "Ship it on Friday, with the export button fixed. ".repeat(40));
    w.put("plan.md", &plan);
    fs::create_dir_all(w.root(PROJECT).join("blocked.md.bot-hq-tmp")).unwrap();
    let (mut codex, _conversation) = a_live_voice(&w, THREAD).await;

    codex.say(json!({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}})).await;
    let (success, read) = called_and_passed_on(&mut codex, THREAD, "t2", 900, "library_read", json!({"path": "plan.md"})).await;
    let receipt = read["receipt"].as_str().filter(|_| success).unwrap_or_else(|| panic!("no receipt: {read}")).to_string();
    let plain = |answer: &Value, says: &str| answer["words"].as_str().is_some_and(|words| words.starts_with("nothing was written: ") && words.contains(says));
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 901, "library_write", json!({"path": "plan.md", "mode": "replace", "content": "Ship it.", "receipt": receipt})).await;
    assert!(!success && plain(&answer, "refusing to shrink"), "{answer}");
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 902, "library_write", json!({"path": "plan.md", "mode": "create", "content": "Ship it on Monday."})).await;
    assert!(!success && plain(&answer, "there is a file at this path already"), "{answer}");
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 903, "library_write", json!({"path": "blocked.md", "mode": "append", "content": "A note."})).await;
    assert!(!success && plain(&answer, ""), "{answer}");
    let (success, answer) = called_and_passed_on(&mut codex, THREAD, "t2", 904, "library_write", json!({"path": "notes.md", "mode": "append", "content": "A note."})).await;
    assert!(success, "{answer}");
    codex.say(json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "t2", "status": "completed"}}})).await;
    let text = told_the_voice(&mut codex, THREAD).await;
    for (nth, came) in [("1st", "refused"), ("2nd", "refused"), ("3rd", "refused"), ("4th", "done")] {
        assert!(text.contains(&format!("writing to the project's library (the {nth}): {came}")), "the {nth} write was not told as {came}: {text}");
    }
    assert!(text.contains("what was refused was not done") && text.contains("what is done is done") && !text.contains("not known"), "{text}");
    assert_eq!(w.on_disk("plan.md"), plan, "a refused write changed the file");
    w.end().await;
}

/// A new task whose row could not be written after its file was saved is
/// answered with bot-hq's word `unknown`, the making's own account (its
/// file was saved; it is not to be made a second time), and the word not to
/// ask for it again: never as a refusal. A making refused before its file
/// was saved is a refusal in plain words.
#[tokio::test]
async fn a_new_task_whose_row_failed_after_its_file_was_saved_is_not_known() {
    let w = world().await;
    let db = w.db().await;
    sqlx::query("CREATE TRIGGER no_room BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT, 'no room'); END").execute(&db).await.unwrap();
    db.close().await;
    let answer = call(&w.tools, "task_write", json!({"title": "Saved, its row not", "brief": "Find it out."})).await;
    let said: Value = serde_json::from_str(&answer.text).unwrap_or_else(|_| panic!("not bot-hq's word, as JSON: {}", answer.text));
    assert!(!answer.success && said["state"] == "unknown" && said["do_not_repeat"].is_string(), "{said}");
    assert!(said["text"].as_str().is_some_and(|text| text.contains("was saved as") && text.contains("It is not to be made a second time")), "{said}");
    assert_eq!(fs::read_dir(w.root(PROJECT).join("tasks")).unwrap().count(), 1, "the task's file was saved");
    // Refused before its file was saved: plain words.
    let refused = call(&w.tools, "task_write", json!({"title": " ", "brief": "Find it out."})).await;
    assert!(!refused.success && serde_json::from_str::<Value>(&refused.text).is_err(), "{}", refused.text);
}

/// What a command of the window's was refused with: the kind, and the words.
fn conflict<T: std::fmt::Debug>(came: Result<T, AppError>) -> String {
    match came {
        Err(AppError::Conflict(said)) => said,
        other => panic!("not refused as a conflict: {other:?}"),
    }
}

fn invalid<T: std::fmt::Debug>(came: Result<T, AppError>) -> String {
    match came {
        Err(AppError::Validation(said)) => said,
        other => panic!("not refused as invalid: {other:?}"),
    }
}

/// Codex's first steps for a conversation, up to its thread.
async fn first_steps(codex: &mut Codex, thread: &str) {
    codex.answer("initialize", json!({"userAgent": "codex/0.163.0"})).await;
    assert_eq!(codex.hear().await["method"], "initialized");
    codex.answer("account/read", json!({"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true})).await;
    codex.answer("thread/start", json!({"thread": {"id": thread}, "model": "gpt-6-astra", "approvalPolicy": "on-request", "sandbox": {"type": "workspaceWrite"}})).await;
    codex.answer("thread/inject_items", json!({})).await;
}

/// The Driver's status, once `holds` of it.
async fn status_once(w: &World, what: &str, holds: impl Fn(&native_driver::DriverStatusView) -> bool) -> native_driver::DriverStatusView {
    let mut last = None;
    for _ in 0..600 {
        let status = native_driver::status(&w.handle, PROJECT).await.expect("the Driver's status");
        if holds(&status) {
            return status;
        }
        last = Some(status);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the Driver's status never came to this: {what}; last: {last:?}");
}

/// A conversation with the Driver through the window's own commands, as the
/// app puts them together. A message carries its own id: sent again it is
/// the row that is there, and Codex is handed nothing twice. A request of
/// Codex's is answered only by its row, only once it was said to be shown,
/// and only with an answer it offers; what became of it is a record
/// afterwards. A stop and an end do something only for the turn and the
/// conversation they name. And the window is told of each change.
#[tokio::test]
async fn the_windows_commands_carry_a_conversation_with_the_driver() {
    const THREAD: &str = "thr_driver";
    let w = world().await;
    let heard: Arc<Mutex<Vec<NativeDriverChanged>>> = Arc::default();
    native_driver::forward_driver_changes(w.handle.admit().unwrap().driver_changes().expect("the area keeps Drivers"), {
        let heard = Arc::clone(&heard);
        move |change| heard.lock().unwrap().push(change)
    });

    // Before anything was said: no conversation, no request, no record.
    let nothing = native_driver::status(&w.handle, PROJECT).await.unwrap();
    assert_eq!((nothing.standing.kind.as_str(), &nothing.conversation, nothing.requests.len(), nothing.records.len(), nothing.message_chars), ("absent", &None, 0, 0, 100_000));
    assert_eq!(native_driver::history(&w.handle, PROJECT, None).await.unwrap(), native_driver::DriverHistoryView { turns: vec![], more: false });
    // A word for a conversation where there is none does nothing, and starts nothing.
    assert!(conflict(native_driver::end(&w.handle, PROJECT, "c-none").await).contains("no conversation"));
    assert!(conflict(native_driver::interrupt(&w.handle, PROJECT, "c-none", "t1").await).contains("no conversation"));
    assert_eq!(native_driver::last_words(&w.handle, PROJECT, "c-none").unwrap(), None);
    assert!(w.started_in.lock().unwrap().is_empty());

    // The first message begins the conversation, and starts Codex in the user's own checkout.
    let (mut codex, kills) = w.codex_that_ends_saying(Some("codex: a last line on its error output"));
    let said = native_driver::send(&w.handle, PROJECT, "r-1", None, "What is open?").await.expect("the first message");
    assert_eq!((said.delivery.as_str(), said.already), ("waiting", false));
    first_steps(&mut codex, THREAD).await;
    let asked = codex.answer("turn/start", json!({"turn": {"id": "t1", "status": "inProgress", "items": []}})).await;
    assert_eq!(asked["input"][0]["text"], "What is open?");
    let running = status_once(&w, "a turn runs", |status| status.turn.is_some()).await;
    assert_eq!((running.standing.kind.as_str(), running.conversation.as_deref(), running.turn.as_ref().map(|turn| turn.id.as_str())), ("running", Some(said.conversation.as_str()), Some("t1")));
    let thread = running.standing.thread.expect("the thread, as Codex reported it");
    assert_eq!((thread.id.as_str(), thread.model.as_deref(), thread.approval_policy.as_deref(), thread.sandbox.as_deref()), (THREAD, Some("gpt-6-astra"), Some("on-request"), Some(r#"{"type":"workspaceWrite"}"#)));

    // The same id with the same message again: the row that is there, and nothing more for Codex.
    let again = native_driver::send(&w.handle, PROJECT, "r-1", None, "What is open?").await.expect("the same message again");
    assert_eq!((again.turn, again.conversation.as_str(), again.delivery.as_str(), again.already), (said.turn, said.conversation.as_str(), "submitted", true));
    // The same id for another message, a message for a conversation that is not there, and one
    // that is to begin a conversation while one is there: each refused, and nothing saved.
    assert!(conflict(native_driver::send(&w.handle, PROJECT, "r-1", None, "Something else.").await).contains("on record for another message"));
    assert!(conflict(native_driver::send(&w.handle, PROJECT, "r-x", Some("c-none"), "Hello?").await).contains("has ended"));
    assert!(conflict(native_driver::send(&w.handle, PROJECT, "r-y", None, "Hello?").await).contains("a conversation with the Driver is there"));
    assert!(conflict(native_driver::send(&w.handle, PROJECT, "no id!", None, "Hello?").await).contains("no usable id"));

    // A second message, for the conversation the user is looking at: the next thing Codex hears.
    let second = native_driver::send(&w.handle, PROJECT, "r-2", Some(&said.conversation), "And then?").await.expect("the second message");
    assert_eq!((second.conversation.as_str(), second.already), (said.conversation.as_str(), false));
    let asked = codex.answer("turn/start", json!({"turn": {"id": "t1", "status": "inProgress", "items": []}})).await;
    assert_eq!(asked["input"][0]["text"], "And then?", "Codex was handed something else first: {asked}");

    // Codex asks the user to approve a command.
    let events_before = heard.lock().unwrap().len();
    let request = json!({"threadId": THREAD, "turnId": "t1", "itemId": "item_9", "startedAtMs": 1_762_950_000_000u64, "command": "git push origin main", "cwd": "/repo",
        "reason": "it reaches the remote", "availableDecisions": ["accept", "decline", "cancel"]});
    codex.say(json!({"id": 41, "method": "item/commandExecution/requestApproval", "params": request})).await;
    let waits = status_once(&w, "the request waits", |status| status.requests.len() == 1).await;
    let one = waits.requests[0].clone();
    assert_eq!((one.method.as_str(), serde_json::from_str::<Value>(&one.body_json).unwrap(), one.shown), ("item/commandExecution/requestApproval", request, false));
    assert!(waits.records.is_empty(), "a request that waits was given as a record: {:?}", waits.records);
    assert!(heard.lock().unwrap().len() > events_before, "the window was not told that a request waits");

    // No answer counts before the window has said that the request is before the user.
    assert!(conflict(native_driver::request_answer(&w.handle, one.row, r#"{"decision":"accept"}"#)).contains("not said to be before you"));
    native_driver::request_shown(&w.handle, one.row).expect("the request is shown");
    assert!(status_once(&w, "the request is shown", |status| status.requests.len() == 1 && status.requests[0].shown).await.records.is_empty());
    // An answer that is no JSON, and one the request does not offer: nothing is sent, and it waits on.
    assert!(invalid(native_driver::request_answer(&w.handle, one.row, "accept")).contains("not JSON"));
    assert!(invalid(native_driver::request_answer(&w.handle, one.row, r#"{"decision":"acceptForSession"}"#)).contains("waits on"));
    // The user's answer: Codex is sent it, under the request's own id, and nothing else.
    native_driver::request_answer(&w.handle, one.row, r#"{"decision":"accept"}"#).expect("the user's answer");
    assert_eq!(codex.hear().await, json!({"id": 41, "result": {"decision": "accept"}}));
    let settled = status_once(&w, "the request is a record", |status| status.requests.is_empty() && status.records.len() == 1 && status.records[0].standing.contains("queued")).await;
    let record = &settled.records[0];
    assert_eq!((record.row, record.standing.as_str(), record.answer_json.as_deref(), &record.why), (one.row, "Answered by you; your answer was queued for Codex", Some(r#"{"decision":"accept"}"#), &None));
    // A record is not a request: a second answer, and a late "shown", do nothing.
    assert!(conflict(native_driver::request_answer(&w.handle, one.row, r#"{"decision":"decline"}"#)).contains("waits no more"));
    assert!(conflict(native_driver::request_shown(&w.handle, one.row)).contains("waits no more"));

    // Stop turn: only for the conversation and the turn that are there.
    assert!(conflict(native_driver::interrupt(&w.handle, PROJECT, "c-none", "t1").await).contains("nothing was interrupted"));
    assert!(conflict(native_driver::interrupt(&w.handle, PROJECT, &said.conversation, "t-other").await).contains("nothing was interrupted"));
    native_driver::interrupt(&w.handle, PROJECT, &said.conversation, "t1").await.expect("the stop");
    let stop = codex.answer("turn/interrupt", json!({})).await;
    assert_eq!(stop, json!({"threadId": THREAD, "turnId": "t1"}));

    // End conversation: only for the conversation that is there. Its process is told to end.
    assert_eq!(native_driver::last_words(&w.handle, PROJECT, &said.conversation).unwrap(), None, "a running Driver has no last words");
    assert!(conflict(native_driver::end(&w.handle, PROJECT, "c-none").await).contains("nothing was ended"));
    assert_eq!(kills.load(Ordering::SeqCst), 0);
    native_driver::end(&w.handle, PROJECT, &said.conversation).await.expect("the end");
    let ended = status_once(&w, "the conversation has ended", |status| status.standing.kind == "ended").await;
    assert!(kills.load(Ordering::SeqCst) > 0, "the Driver's Codex was not told to end");
    assert_eq!((ended.standing.why.as_deref(), ended.standing.exit.as_deref(), ended.standing.under_it.as_deref()), (Some("you ended the conversation"), Some("it was ended from outside (signal 9)"), Some("nothing was found under it")));
    assert_eq!((ended.conversation.as_deref(), &ended.turn, &ended.standing.thread), (Some(said.conversation.as_str()), &None, &None));
    // What Codex last wrote to its error output is in no view: only that it is there. It is
    // given when it is asked for, for the conversation that is named, and for no other.
    assert!(ended.has_last_words && !serde_json::to_string(&ended).unwrap().contains("a last line"), "{ended:?}");
    assert_eq!(native_driver::last_words(&w.handle, PROJECT, &said.conversation).unwrap().as_deref(), Some("codex: a last line on its error output"));
    assert_eq!(native_driver::last_words(&w.handle, PROJECT, "c-none").unwrap(), None);
    assert_eq!(native_driver::last_words(&w.handle, OTHER, &said.conversation).unwrap(), None);

    // What was said, as the history has it: both messages are the user's, and were submitted.
    let page = native_driver::history(&w.handle, PROJECT, None).await.unwrap();
    let told: Vec<(&str, &str, Option<&str>, bool, bool)> = page.turns.iter().map(|turn| (turn.from.as_str(), turn.text.as_str(), turn.delivery.as_deref(), turn.opened, turn.left)).collect();
    assert_eq!(told, [("user", "What is open?", Some("submitted"), true, false), ("user", "And then?", Some("submitted"), false, false)]);
    assert!(!page.more && page.turns.iter().all(|turn| turn.conversation.as_deref() == Some(said.conversation.as_str())));
    assert_eq!(native_driver::history(&w.handle, PROJECT, Some(said.turn)).await.unwrap().turns.len(), 0);
    // A message for the conversation that has ended is refused, and not saved.
    assert!(conflict(native_driver::send(&w.handle, PROJECT, "r-3", Some(&said.conversation), "Still there?").await).contains("has ended"));
    assert_eq!(native_driver::history(&w.handle, PROJECT, None).await.unwrap().turns.len(), 2);

    // Every change the window was told of names this project.
    let told = heard.lock().unwrap().clone();
    assert!(!told.is_empty() && told.iter().all(|change| change.project.as_deref() == Some(PROJECT)), "{told:?}");
    w.end().await;
    // Once the app has closed, a command is refused in the area's own words.
    let handle = NativeHandle::new();
    let closed = native_driver::status(&handle, PROJECT).await.expect_err("an area that is not up answered");
    assert!(matches!(&closed, AppError::Internal(said) if said.contains("starting")), "{closed:?}");
}


#[tokio::test]
async fn decision_record_requires_the_user_source_and_preserves_corrections() {
    let w = world().await;
    let (mut codex, _) = w.codex();
    let drivers = w.handle.drivers().unwrap();
    let source = "I choose violet for the first draft.";
    let first = drivers.say(PROJECT, "first", None, source).await.unwrap();
    codex.answer("initialize", json!({"userAgent":"codex/test"})).await;
    assert_eq!(codex.hear().await["method"],"initialized");
    codex.answer("account/read",json!({"account":{"type":"chatgpt"},"requiresOpenaiAuth":true})).await;
    codex.answer("thread/start",json!({"thread":{"id":"decision-thread"},"model":"test","approvalPolicy":"on-request","sandbox":{"type":"readOnly"}})).await;
    codex.answer("thread/inject_items",json!({})).await;
    codex.answer("turn/start",json!({"turn":{"id":"t1","status":"inProgress","items":[]}})).await;
    async fn save(c: &mut Codex, id: i64, args: Value) -> Value {
        c.say(json!({"id":id,"method":"item/tool/call","params":{"threadId":"decision-thread","turnId":"t1","callId":format!("c{id}"),"tool":"library_write","arguments":args}})).await;
        c.hear().await["result"].clone()
    }
    let mut entry = json!({"path":memory::DECISIONS_FILE,"mode":"append","content":"Use violet.","source":"The assistant chose violet."});
    assert_eq!(save(&mut codex,810,entry.clone()).await["success"],false);
    entry["source"]=json!(source);
    assert_eq!(save(&mut codex,811,entry.clone()).await["success"],true);
    let before = w.on_disk(memory::DECISIONS_FILE);
    assert!(before.contains(source) && before.contains(&format!("### Decision {} · ",first.turn)));
    assert_eq!(save(&mut codex,812,entry).await["success"],true);
    assert_eq!(w.on_disk(memory::DECISIONS_FILE),before);
    let correction = "Correction: use amber for the first draft.";
    let second = drivers.say(PROJECT,"second",Some(&first.conversation),correction).await.unwrap();
    codex.answer("turn/start",json!({"turn":{"id":"t1","status":"inProgress","items":[]}})).await;
    let revised = json!({"path":memory::DECISIONS_FILE,"mode":"append","content":"Use amber.","source":correction,"corrects":first.turn});
    let result = save(&mut codex,813,revised).await;
    assert_eq!(result["success"],true,"{result}");
    let record=w.on_disk(memory::DECISIONS_FILE);
    assert!(record.starts_with(&before) && record.contains(&format!("Corrects decision {}.",first.turn)) && record.contains(&format!("### Decision {} · ",second.turn)) && record.contains(correction));
    drivers.end_conversation(PROJECT,&first.conversation).await.unwrap();
}

/// Use only with a specifically authorized URL. Receipts contain identity
/// only. The fixture policy and test repository are temporary.
#[tokio::test]
#[ignore = "live: read a specifically authorized GitHub PR through the native tool"]
async fn a_linked_pull_request_is_read_only_at_its_authorized_number() {
    let Ok(url) = std::env::var("BOT_HQ_LIVE_LINKED_PR") else { return };
    let (repository, number) = url.strip_prefix("https://github.com/").unwrap().split_once("/pull/").unwrap();
    let number: i64 = number.parse().unwrap();
    let w = world().await;
    git(&w.user_repo,&["remote","set-url","origin","https://github.com/example/primary"]);
    w.put(BOUNDARIES_FILE,format!("linked-pr {url}\n"));
    for (tool,args) in [
        ("github_pr",json!({"repository":repository,"number":number+1})),
        ("github_pr",json!({"repository":"example/unrelated","number":number})),
        ("github_list",json!({"repository":repository,"kind":"pull_requests"}))
    ] {
        assert!(!call(&w.tools,tool,args).await.success);
    }
    let found=call(&w.tools,"github_pr",json!({"repository":repository,"number":number})).await;
    assert!(found.success,"authorized PR read failed: {}",if found.text.len()<500 {found.text.as_str()} else {"see gh authentication and repository scope"});
    let result:Value=serde_json::from_str(&found.text).unwrap();
    assert_eq!(result["url"],url);
    assert_eq!(result["number"],number);
    assert_eq!(result["repository"],repository);
    println!("Verified {}#{}; neighbor, unrelated repo and repository listing refused",repository,number);
    w.end().await;
}
