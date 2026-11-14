//! A live check of the native area against the real Claude Code and the real
//! Codex. It is run by hand, never by the suite: every test here is ignored,
//! and does nothing without `BOT_HQ_LIVE_DIR`.
//!
//! **It starts real sessions under the user's own logins.** A Claude Code
//! background session in a throwaway repository under `BOT_HQ_LIVE_DIR`, and
//! a Codex conversation in that repository's checkout, under the Codex home
//! the environment names (`CODEX_HOME`, which must be set). Nothing of a
//! real project is read or written: the data folder, the library, the
//! repository and its remote are all made under `BOT_HQ_LIVE_DIR`.
//!
//! Two steps, because Claude Code starts nothing in a folder it has not been
//! told to trust:
//!
//! 1. `BOT_HQ_LIVE=enable`: makes the fixture and enables the project; says
//!    where bot-hq's own checkout of it is. Whoever runs this then runs
//!    `claude` in that folder once and accepts the trust prompt.
//! 2. `BOT_HQ_LIVE=run`: a task is started, a message reaches it at the end
//!    of its turn, the Driver is talked to, and a turn's end is handed to
//!    the Driver. What was seen is printed; little is asserted, because what
//!    the real programs do is what this is run to find out.
//!
//! ```text
//! BOT_HQ_LIVE_DIR=/tmp/native-live/1 BOT_HQ_LIVE=enable CODEX_HOME=$HOME/.codex \
//!   cargo test --offline --test native_live_test -- --ignored --nocapture
//! ```

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bot_hq::core::terminal::TerminalRegistry;
use bot_hq::native::area::{Config, Native, NativeHandle};
use bot_hq::native::db::NativeDb;
use bot_hq::native::handle::Standing;
use bot_hq::native::library::Library;
use bot_hq::native::runner::Actor;
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;

const PROJECT: &str = "live-pilot";

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=Live", "-c", "user.email=live@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Live {
    dir: PathBuf,
    handle: Arc<NativeHandle>,
    user_repo: PathBuf,
    began: Instant,
    _bridge: Arc<SignalingBridge>,
    _storage: Storage,
}

impl Live {
    /// The area on the folder `dir`, with the real `claude` and the real Codex.
    async fn up(dir: &Path) -> Self {
        let library_root = dir.join("library");
        let fresh = !library_root.join(".git").exists();
        fs::create_dir_all(library_root.join("projects").join(PROJECT)).unwrap();
        if fresh {
            git(&library_root, &["init", "-q"]);
            git(&library_root, &["config", "user.email", "live@example.invalid"]);
            git(&library_root, &["config", "user.name", "live"]);
        }
        let user_repo = dir.join("user");
        if !user_repo.exists() {
            fs::create_dir_all(dir.join("seed")).unwrap();
            git(dir, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
            git(&dir.join("seed"), &["init", "-q", "-b", "main"]);
            fs::write(dir.join("seed/README.md"), "A throwaway repository for bot-hq's live check.\n").unwrap();
            git(&dir.join("seed"), &["add", "."]);
            git(&dir.join("seed"), &["commit", "-q", "-m", "one"]);
            git(&dir.join("seed"), &["remote", "add", "origin", dir.join("remote.git").to_str().unwrap()]);
            git(&dir.join("seed"), &["push", "-q", "origin", "main"]);
            git(dir, &["clone", "-q", dir.join("remote.git").to_str().unwrap(), "user"]);
            // What Claude Code gives a Stop hook is kept, each call in a file of its own: the
            // user's untracked local settings go into every launch, before bot-hq's own hook.
            fs::create_dir_all(user_repo.join(".claude")).unwrap();
            let keep = format!("cat > \"$(mktemp {}/stop-input.XXXXXX)\"", dir.display());
            let settings = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": keep}]}]}});
            fs::write(user_repo.join(".claude/settings.local.json"), serde_json::to_string_pretty(&settings).unwrap()).unwrap();
        }
        let bridge = SignalingBridge::with_policy(ViolationsLog::new(dir), dir.to_path_buf());
        let storage = Storage::memory().await.unwrap();
        storage.upsert_project(PROJECT, PROJECT, None, None, None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let library = Library::new(bridge.clone());

        let handle = NativeHandle::new();
        let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_bot-hq"));
        let config = Config::real(dir.join("local"), exe, home, library, Arc::new(TerminalRegistry::new()), Arc::downgrade(&handle), None);
        handle.begin(move |wanted| async move { Native::bring_up(config, wanted).await });
        let began = Instant::now();
        while handle.standing() == Standing::Starting {
            assert!(began.elapsed() < Duration::from_secs(60), "the area never came up");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(handle.standing(), Standing::Ready, "the area is not ready");
        Self { dir: dir.to_path_buf(), handle, user_repo, began: Instant::now(), _bridge: bridge, _storage: storage }
    }

    fn say(&self, what: impl AsRef<str>) {
        println!("[{:>6.1}s] {}", self.began.elapsed().as_secs_f32(), what.as_ref());
    }

    async fn db(&self) -> sqlx::SqlitePool {
        let file = NativeDb::file_under(&self.dir.join("local"));
        sqlx::sqlite::SqlitePoolOptions::new().connect(&format!("sqlite://{}?mode=ro", file.display())).await.unwrap()
    }

    /// Wait until `seen` gives something, looking every half second, for at most `within`.
    async fn until<T>(&self, what: &str, within: Duration, mut seen: impl AsyncFnMut() -> Option<T>) -> Option<T> {
        let began = Instant::now();
        loop {
            if let Some(found) = seen().await {
                self.say(format!("{what}: after {:.1}s", began.elapsed().as_secs_f32()));
                return Some(found);
            }
            if began.elapsed() > within {
                self.say(format!("{what}: NOT SEEN within {:.0}s", within.as_secs_f32()));
                return None;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

fn live_dir() -> Option<(PathBuf, String)> {
    let dir = std::env::var("BOT_HQ_LIVE_DIR").ok().filter(|dir| !dir.is_empty())?;
    let step = std::env::var("BOT_HQ_LIVE").unwrap_or_default();
    assert!(std::env::var("CODEX_HOME").is_ok_and(|home| !home.is_empty()), "CODEX_HOME must be set, to the user's own Codex home");
    Some((PathBuf::from(dir), step))
}

fn short(text: &str, most: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > most {
        format!("{}…", one.chars().take(most).collect::<String>())
    } else {
        one
    }
}

/// Step 1: the fixture, and the project enabled. Says which folder Claude
/// Code has to be told to trust.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: makes a throwaway project under BOT_HQ_LIVE_DIR; run by hand with BOT_HQ_LIVE=enable"]
async fn live_1_enable() {
    let Some((dir, step)) = live_dir() else { return };
    if step != "enable" {
        return;
    }
    fs::create_dir_all(&dir).unwrap();
    let live = Live::up(&dir).await;
    let area = live.handle.admit().unwrap();
    match area.enable(PROJECT, &live.user_repo).await {
        Ok(()) => live.say("the project is enabled"),
        Err(said) => live.say(format!("enable said: {said:#}")),
    }
    for project in area.projects().await.unwrap() {
        live.say(format!("project `{}`: bot-hq's own checkout is {}", project.project, project.checkout_path));
        println!("TRUST THIS FOLDER: {}", project.checkout_path);
    }
    drop(area);
    println!("the area's end: {:?}", live.handle.shut_down(Duration::from_secs(30)).await);
}

/// Step 2: a task, a message at its turn's end, the Driver, and a turn's
/// end handed to the Driver.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: starts a real Claude Code session and a real Codex conversation; run by hand with BOT_HQ_LIVE=run"]
async fn live_2_run() {
    let Some((dir, step)) = live_dir() else { return };
    if step != "run" {
        return;
    }
    let live = Live::up(&dir).await;
    let db = live.db().await;
    let area = live.handle.admit().unwrap();

    // ---- A task, started.
    let brief = "Create a file named one.txt that contains exactly the line: one\n\
                 Do not commit and do not push anything.\n\
                 Then end your turn with the single line: DONE-ONE\n\n\
                 Decisions: four.txt is wanted too, and it holds exactly the line: four\n\
                 If a later message asks you to do more, do it and end your turn again.";
    let made = area.create(PROJECT, "A live check", None, brief, Actor::User).await.expect("the task is made");
    live.say(format!("task {} (number {}) at {}", made.task, made.number, made.path));
    area.mark(made.task, "agreed", Actor::User).await.expect("the task is agreed");
    let started = area.start(made.task, Actor::User).await.expect("the start is asked");
    live.say(format!("start: {:?} {} — {}", started.report.state, started.report.code, short(&started.report.text, 300)));
    let Some(run) = started.report.run else {
        println!("NO RUN: the live check ends here.");
        drop(area);
        println!("the area's end: {:?}", live.handle.shut_down(Duration::from_secs(30)).await);
        return;
    };

    // ---- A message that waits for the end of the first turn.
    let (tag, sent) = area.follow_up(made.task, Some(run), "Also create a file named two.txt that contains exactly the line: two\nThen end your turn with the single line: DONE-TWO", Actor::User).await.expect("the message is saved");
    live.say(format!("message {tag}: {:?} {} — {}", sent.state, sent.code, short(&sent.text, 200)));
    let state_of = |tag: String| {
        let db = db.clone();
        async move { sqlx::query_as::<_, (String, Option<String>, Option<String>, Option<String>)>("SELECT state, claim_route, claimed_at, accepted_at FROM follow_ups WHERE tag = ?").bind(tag).fetch_optional(&db).await.ok().flatten() }
    };
    let claimed = live.until("the message is claimed", Duration::from_secs(300), async || state_of(tag.clone()).await.filter(|row| row.0 != "queued")).await;
    live.say(format!("  as: {claimed:?}"));
    let accepted = live.until("the message is seen in the session's record", Duration::from_secs(120), async || state_of(tag.clone()).await.filter(|row| row.0 == "accepted" || row.0 == "uncertain")).await;
    live.say(format!("  as: {accepted:?}"));
    let idle = live
        .until("the session is idle after the message's turn", Duration::from_secs(300), async || {
            sqlx::query_as::<_, (String, Option<String>, Option<String>)>("SELECT sight, last_line, worktree_path FROM runs WHERE id = ?").bind(run).fetch_optional(&db).await.ok().flatten().filter(|row| row.0 == "idle" || row.0 == "no_process")
        })
        .await;
    if let Some((sight, last_line, worktree)) = &idle {
        live.say(format!("  sight {sight}; last line: {}", short(last_line.as_deref().unwrap_or("-"), 200)));
        if let Some(worktree) = worktree {
            for name in ["one.txt", "two.txt"] {
                live.say(format!("  {name}: {:?}", fs::read_to_string(Path::new(worktree).join(name)).map(|text| text.trim().to_string())));
            }
        }
    }

    // ---- What Claude Code really gave the Stop hook.
    let mut inputs: Vec<PathBuf> = fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.path()).filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("stop-input."))).collect();
    inputs.sort();
    live.say(format!("Stop hook inputs kept: {}", inputs.len()));
    for path in &inputs {
        match fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()) {
            Some(input) => {
                let keys: Vec<&String> = input.as_object().map(|fields| fields.keys().collect()).unwrap_or_default();
                let last = input.get("last_assistant_message").and_then(|last| last.as_str());
                live.say(format!("  keys {keys:?}; stop_hook_active {:?}; last_assistant_message: {}", input.get("stop_hook_active"), last.map_or("ABSENT".to_string(), |last| format!("{} bytes, ends {:?}", last.len(), short(&last[last.len().saturating_sub(60)..], 60)))));
            }
            None => live.say(format!("  {} could not be read as JSON", path.display())),
        }
    }

    // ---- The Driver.
    let drivers = live.handle.drivers().expect("the Drivers");
    let said = drivers.say(PROJECT, "live-1", None, "Use tasks_list, and tell me in one line how many tasks this project has and what each one's status is.").await;
    live.say(format!("the first message: {said:?}"));
    let reply = |after: i64| {
        let db = db.clone();
        async move { sqlx::query_as::<_, (i64, String, Option<String>)>("SELECT id, text, phase FROM driver_turns WHERE role = 'driver' AND id > ? AND (phase IS NULL OR phase = 'final_answer') ORDER BY id LIMIT 1").bind(after).fetch_optional(&db).await.ok().flatten() }
    };
    let first = live.until("the Driver's first answer", Duration::from_secs(240), async || reply(0).await).await;
    live.say(format!("  it said: {}", first.as_ref().map_or("-".to_string(), |row| short(&row.1, 400))));
    let status = drivers.status(PROJECT);
    live.say(format!("  standing {:?}; turn {:?}; trouble {:?}", status.standing, status.turn.as_ref().map(|turn| &turn.id), status.trouble));
    for did in &status.activity {
        live.say(format!("  did: {} — {}", did.kind, short(&did.title, 120)));
    }
    for asks in drivers.requests().pending(PROJECT) {
        live.say(format!("  A REQUEST WAITS: row {} {} {}", asks.row, asks.method, short(&asks.body.to_string(), 300)));
    }
    let at_rest = live.until("the Driver is at rest", Duration::from_secs(180), async || drivers.status(PROJECT).turn.is_none().then_some(())).await;

    // ---- A turn's end, handed to the Driver.
    if at_rest.is_some() && first.is_some() {
        let before: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM driver_turns").fetch_one(&db).await.unwrap();
        let (again, sent) = area
            .follow_up(made.task, Some(run), "Create a file named three.txt that contains exactly the line: three\nThen ask, in one line, whether four.txt is wanted too, and end your turn.", Actor::User)
            .await
            .expect("the second message is saved");
        live.say(format!("message {again}: {:?} {} — {}", sent.state, sent.code, short(&sent.text, 160)));
        if sent.code == "waits_for_the_turn_end" {
            let now = area.deliver_now(made.task, Some(run), Actor::User).await;
            live.say(format!("deliver now: {:?}", now.map(|report| format!("{:?} {} — {}", report.state, report.code, short(&report.text, 200)))));
        }
        let told = live
            .until("bot-hq's own message of the turn's end is saved", Duration::from_secs(300), async || {
                sqlx::query_as::<_, (i64, String, String, Option<String>, Option<String>)>("SELECT id, created_at, text, delivery, delivery_note FROM driver_turns WHERE role = 'automated' AND id > ? ORDER BY id LIMIT 1").bind(before).fetch_optional(&db).await.ok().flatten()
            })
            .await;
        if let Some((row, at, text, _, _)) = &told {
            live.say(format!("  row {row} at {at}: {}", short(text, 200)));
            let settled = live
                .until("its hand-over is settled", Duration::from_secs(60), async || {
                    sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>("SELECT delivery, delivery_note, turn_id FROM driver_turns WHERE id = ?").bind(row).fetch_optional(&db).await.ok().flatten().filter(|now| !matches!(now.0.as_deref(), Some("waiting" | "handing")))
                })
                .await;
            live.say(format!("  as: {settled:?}"));
            let from_driver = live
                .until("the Driver sends the session a message", Duration::from_secs(120), async || {
                    sqlx::query_as::<_, (String, String, String, Option<String>, Option<String>, String)>("SELECT tag, text, state, claim_route, claimed_at, created_at FROM follow_ups WHERE run_id = ? AND from_actor = 'driver' ORDER BY id LIMIT 1").bind(run).fetch_optional(&db).await.ok().flatten()
                })
                .await;
            match &from_driver {
                Some((tag, text, _, _, _, created)) => {
                    live.say(format!("  the Driver's message {tag}, queued at {created} (the turn's end was told at {at}): {}", short(text, 200)));
                    let became = live.until("what became of it", Duration::from_secs(60), async || state_of(tag.clone()).await.filter(|row| row.0 != "queued")).await;
                    live.say(format!("  as: {became:?} (claimed by `turn_end`: in time. Still queued: late.)"));
                }
                None => live.say("  the Driver sent the session nothing"),
            }
            let answer = live.until("the Driver's words after the turn's end", Duration::from_secs(180), async || reply(*row).await).await;
            live.say(format!("  it said: {}", answer.as_ref().map_or("-".to_string(), |row| short(&row.1, 400))));
        }
        live.until("the Driver is at rest again", Duration::from_secs(180), async || drivers.status(PROJECT).turn.is_none().then_some(())).await;
    }

    // ---- What is on record at the end, and the way out.
    for (id, role, channel, delivery, text) in sqlx::query_as::<_, (i64, String, String, Option<String>, String)>("SELECT id, role, channel, delivery, text FROM driver_turns ORDER BY id").fetch_all(&db).await.unwrap() {
        live.say(format!("turn {id} {role}/{channel} {delivery:?}: {}", short(&text, 160)));
    }
    for (tag, from, state, route) in sqlx::query_as::<_, (String, String, String, Option<String>)>("SELECT tag, from_actor, state, claim_route FROM follow_ups ORDER BY id").fetch_all(&db).await.unwrap() {
        live.say(format!("message {tag} from {from}: {state} {route:?}"));
    }
    let status = drivers.status(PROJECT);
    live.say(format!("the Driver at the end: {:?}; trouble {:?}", status.standing, status.trouble));
    if let Some(conversation) = status.conversation {
        live.say(format!("ending the conversation: {:?}", drivers.end_conversation(PROJECT, &conversation).await));
    }
    let stopped = area.stop(made.task, Some(run), Actor::User).await;
    live.say(format!("stop: {:?}", stopped.map(|report| format!("{:?} {} — {}", report.state, report.code, short(&report.text, 200)))));
    let removed = area.remove(made.task, Some(run), Actor::User, None).await;
    live.say(format!("remove: {:?}", removed.map(|report| format!("{:?} {} — {}", report.state, report.code, short(&report.text, 300)))));
    db.close().await;
    drop(area);
    println!("the area's end: {:?}", live.handle.shut_down(Duration::from_secs(60)).await);
}
