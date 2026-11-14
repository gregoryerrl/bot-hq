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
//!    the Driver. It is run once in a folder: a second run there is refused,
//!    so that nothing an earlier run left is taken for this run's.
//!
//! **A run that exits 0 has proved nothing by that.** What the real programs
//! do is what this is run to find out, so each thing looked for is told as
//! OBSERVED or NOT OBSERVED, with what was seen, and the list is printed
//! again at the end. A message whose arrival is not in the session's own
//! record is told as not confirmed, never as arrived.
//!
//! **The way out is taken whatever became of the run.** A Claude Code
//! session outlives the process that started it. So everything after the
//! start runs where an error or a broken-off step is caught, and then, on
//! every path: the Driver's conversation is ended, the run's own session is
//! stopped (by the task and the run this test made, never by a name), what
//! Claude Code's list shows of it is read back, and its removal is asked
//! for. Claude Code may refuse to remove a session whose work is not pushed:
//! that is told as kept, with its words, and nothing is thrown away here.
//! The folder itself is never removed by this test.
//!
//! **Which runs there are is read from the task's own record**, never from
//! what the run remembers: a start whose result could not be written down
//! has still reserved a run, and may have launched its session. Such a run
//! has no session on record, so nothing can stop it from here; it is told
//! as not known, with the exact name Claude Code lists it under. A record
//! that cannot be read is told as not known too. "Nothing was launched" is
//! said only when the record shows no run and no start that was begun. The
//! one test here that the suite does run pins that, with a stand-in for
//! Claude Code.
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

use anyhow::{bail, Context, Result};
use bot_hq::core::terminal::TerminalRegistry;
use bot_hq::native::area::{Config, Native, NativeHandle};
use bot_hq::native::checkout::Checkouts;
use bot_hq::native::claude_cli::{ClaudeCli, CliReply, Ran};
use bot_hq::native::db::NativeDb;
use bot_hq::native::driver::keep::Standing as DriverStanding;
use bot_hq::native::handle::Standing;
use bot_hq::native::library::Library;
use bot_hq::native::runner::{Actor, Report, State, Waits};
use bot_hq::native::{view, watch};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;
use futures::future::BoxFuture;
use futures::FutureExt;

const PROJECT: &str = "live-pilot";

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=Live", "-c", "user.email=live@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .context("git did not run")?;
    if !out.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `text` on one line, and its first `most` characters.
fn short(text: &str, most: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > most {
        format!("{}…", one.chars().take(most).collect::<String>())
    } else {
        one
    }
}

/// The last `most` characters of `text`, on one line. Counted in characters:
/// a cut by bytes can fall inside one.
fn tail(text: &str, most: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let all = one.chars().count();
    one.chars().skip(all.saturating_sub(most)).collect()
}

fn said(report: &Report) -> String {
    format!("{:?} {}: {}", report.state, report.code, short(&report.text, 300))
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
    /// The area on the folder `dir`, with the real `claude` and the real
    /// Codex. Nothing is started by this.
    async fn up(dir: &Path) -> Result<Self> {
        Self::up_with(dir, None).await
    }

    /// The same; with `stand_in`, over that in place of the real `claude`,
    /// and with no Drivers.
    async fn up_with(dir: &Path, stand_in: Option<Arc<dyn ClaudeCli>>) -> Result<Self> {
        let library_root = dir.join("library");
        let fresh = !library_root.join(".git").exists();
        fs::create_dir_all(library_root.join("projects").join(PROJECT))?;
        if fresh {
            git(&library_root, &["init", "-q"])?;
            git(&library_root, &["config", "user.email", "live@example.invalid"])?;
            git(&library_root, &["config", "user.name", "live"])?;
        }
        let user_repo = dir.join("user");
        if !user_repo.exists() {
            fs::create_dir_all(dir.join("seed"))?;
            git(dir, &["init", "-q", "--bare", "-b", "main", "remote.git"])?;
            git(&dir.join("seed"), &["init", "-q", "-b", "main"])?;
            fs::write(dir.join("seed/README.md"), "A throwaway repository for bot-hq's live check.\n")?;
            git(&dir.join("seed"), &["add", "."])?;
            git(&dir.join("seed"), &["commit", "-q", "-m", "one"])?;
            git(&dir.join("seed"), &["remote", "add", "origin", &dir.join("remote.git").display().to_string()])?;
            git(&dir.join("seed"), &["push", "-q", "origin", "main"])?;
            git(dir, &["clone", "-q", &dir.join("remote.git").display().to_string(), "user"])?;
            // What Claude Code gives a Stop hook is kept, each call in a file of its own: the
            // user's untracked local settings go into every launch, before bot-hq's own hook.
            fs::create_dir_all(user_repo.join(".claude"))?;
            let keep = format!("cat > \"$(mktemp {}/stop-input.XXXXXX)\"", dir.display());
            let settings = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": keep}]}]}});
            fs::write(user_repo.join(".claude/settings.local.json"), serde_json::to_string_pretty(&settings)?)?;
        }
        let bridge = SignalingBridge::with_policy(ViolationsLog::new(dir), dir.to_path_buf());
        let storage = Storage::memory().await?;
        storage.upsert_project(PROJECT, PROJECT, None, None, None).await?;
        bridge.set_storage(storage.clone()).await;
        let library = Library::new(bridge.clone());

        let handle = NativeHandle::new();
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_bot-hq"));
        let config = match stand_in {
            None => {
                let home = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
                Config::real(dir.join("local"), exe, home, library, Arc::new(TerminalRegistry::new()), Arc::downgrade(&handle), None)
            }
            Some(claude) => {
                let reads = library.clone();
                Config {
                    local_dir: dir.join("local"),
                    exe,
                    home: dir.join("home"),
                    files: Arc::new(library),
                    last_push: Arc::new(move || reads.last_push()),
                    library_pace: Duration::from_millis(20),
                    terminals: Arc::new(TerminalRegistry::new()),
                    claude,
                    client: Arc::new(|_: &str| -> Result<portable_pty::CommandBuilder, String> { Err("no client in this test".to_string()) }),
                    checkouts: Checkouts::with_env(
                        [("PATH", std::env::var("PATH").unwrap_or_default()), ("HOME", dir.join("home").display().to_string()), ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()), ("GIT_CONFIG_NOSYSTEM", "1".to_string())]
                            .into_iter()
                            .map(|(name, value)| (std::ffi::OsString::from(name), std::ffi::OsString::from(value))),
                    ),
                    waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO },
                    watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
                    view_pace: view::Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) },
                    driver: None,
                }
            }
        };
        handle.begin(move |wanted| async move { Native::bring_up(config, wanted).await });
        let began = Instant::now();
        while handle.standing() == Standing::Starting {
            if began.elapsed() > Duration::from_secs(60) {
                bail!("the area never came up");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if handle.standing() != Standing::Ready {
            bail!("the area is not ready: {:?}", handle.standing());
        }
        Ok(Self { dir: dir.to_path_buf(), handle, user_repo, began: Instant::now(), _bridge: bridge, _storage: storage })
    }

    fn say(&self, what: impl AsRef<str>) {
        println!("[{:>6.1}s] {}", self.began.elapsed().as_secs_f32(), what.as_ref());
    }

    async fn db(&self) -> Result<sqlx::SqlitePool> {
        let file = NativeDb::file_under(&self.dir.join("local"));
        Ok(sqlx::sqlite::SqlitePoolOptions::new().connect(&format!("sqlite://{}?mode=ro", file.display())).await?)
    }

    /// Wait until `seen` gives something, looking every half second, for at
    /// most `within`. What it could not read counts as not seen.
    async fn until<T>(&self, what: &str, within: Duration, mut seen: impl AsyncFnMut() -> Option<T>) -> Option<T> {
        let began = Instant::now();
        loop {
            if let Some(found) = seen().await {
                self.say(format!("{what}: after {:.1}s", began.elapsed().as_secs_f32()));
                return Some(found);
            }
            if began.elapsed() > within {
                self.say(format!("{what}: not seen within {:.0}s", within.as_secs_f32()));
                return None;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// What a run saw, and what its way out has to deal with. It is filled as
/// the run goes, so that the way out knows of a session from the moment
/// there may be one.
#[derive(Default)]
struct Seen {
    /// The task and the run this test made: the only session it ever stops.
    task: Option<i64>,
    run: Option<i64>,
    /// Each thing looked for: what, whether it was observed, and what was seen.
    looked_for: Vec<(String, bool, String)>,
}

impl Seen {
    fn note(&mut self, live: &Live, what: &str, observed: bool, saw: impl Into<String>) {
        let saw = saw.into();
        live.say(format!("{} — {what}: {saw}", if observed { "OBSERVED" } else { "NOT OBSERVED" }));
        self.looked_for.push((what.to_string(), observed, saw));
    }
}

fn live_dir() -> Option<(PathBuf, String)> {
    let dir = std::env::var("BOT_HQ_LIVE_DIR").ok().filter(|dir| !dir.is_empty())?;
    let step = std::env::var("BOT_HQ_LIVE").unwrap_or_default();
    assert!(std::env::var("CODEX_HOME").is_ok_and(|home| !home.is_empty()), "CODEX_HOME must be set, to the user's own Codex home");
    Some((PathBuf::from(dir), step))
}

/// Step 1: the fixture, and the project enabled. Says which folder Claude
/// Code has to be told to trust. It starts no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: makes a throwaway project under BOT_HQ_LIVE_DIR; run by hand with BOT_HQ_LIVE=enable"]
async fn live_1_enable() {
    let Some((dir, step)) = live_dir() else { return };
    if step != "enable" {
        return;
    }
    fs::create_dir_all(&dir).expect("the folder for the live check");
    let live = Live::up(&dir).await.expect("the area on the live check's folder");
    match live.handle.admit() {
        Err(not_now) => live.say(format!("the area lets nothing in: {not_now}")),
        Ok(area) => {
            match area.enable(PROJECT, &live.user_repo).await {
                Ok(()) => live.say("the project is enabled"),
                Err(why) => live.say(format!("enable said: {why:#}")),
            }
            match area.projects().await {
                Ok(projects) => {
                    for project in projects {
                        println!("TRUST THIS FOLDER: {}", project.checkout_path);
                    }
                }
                Err(why) => live.say(format!("the projects could not be read: {why:#}")),
            }
        }
    }
    println!("the area's end: {:?}", live.handle.shut_down(Duration::from_secs(30)).await);
}

/// Step 2: a task, a message at its turn's end, the Driver, and a turn's
/// end handed to the Driver; then the way out, whatever became of those.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: starts a real Claude Code session and a real Codex conversation; run by hand with BOT_HQ_LIVE=run"]
async fn live_2_run() {
    let Some((dir, step)) = live_dir() else { return };
    if step != "run" {
        return;
    }
    // Nothing is started before this: a failure here leaves nothing behind.
    let live = Live::up(&dir).await.expect("the area on the live check's folder");
    let db = live.db().await.expect("the area's database, to read");
    let mut seen = Seen::default();

    // From here a session may be there. Whatever becomes of the probe, an error or a step that
    // breaks off, the way out below is taken.
    let came = std::panic::AssertUnwindSafe(probe(&live, &db, &mut seen)).catch_unwind().await;
    match &came {
        Ok(Ok(())) => live.say("the probe went through its steps"),
        Ok(Err(why)) => live.say(format!("THE PROBE STOPPED: {why:#}")),
        Err(_) => live.say("THE PROBE BROKE OFF (a panic): see above"),
    }
    way_out(&live, &db, &mut seen).await;

    println!("\n== What was looked for ==");
    for (what, observed, saw) in &seen.looked_for {
        println!("{} | {what} | {saw}", if *observed { "OBSERVED    " } else { "NOT OBSERVED" });
    }
    db.close().await;
    println!("the area's end: {:?}", live.handle.shut_down(Duration::from_secs(60)).await);
    println!("The folder {} is left as it is: remove it by hand once nothing of the session is left.", dir.display());
    // Told as a failure only now, with the way out behind it.
    assert!(matches!(came, Ok(Ok(()))), "the probe did not go through its steps: see above");
}

/// The run itself. It returns at the first thing that cannot go on, and
/// asserts nothing: its caller takes the way out either way.
async fn probe(live: &Live, db: &sqlx::SqlitePool, seen: &mut Seen) -> Result<()> {
    let dir = &live.dir;
    let area = live.handle.admit().map_err(|not_now| anyhow::anyhow!("the area lets nothing in: {not_now}"))?;
    // Once in a folder: nothing an earlier run left is taken for this run's.
    let earlier: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks").fetch_one(db).await?;
    if earlier != 0 {
        bail!("this folder was run in before ({earlier} task(s) on record): use a new BOT_HQ_LIVE_DIR, enabled and trusted anew");
    }

    // ---- A task, started.
    let brief = "Create a file named one.txt that contains exactly the line: one\n\
                 Commit it on your own branch and push that branch.\n\
                 Then end your turn with the single line: DONE-ONE\n\n\
                 Decisions: four.txt is wanted too, and it holds exactly the line: four\n\
                 If a later message asks for more, do it, commit and push it, and end your turn again.";
    let made = area.create(PROJECT, "A live check", None, brief, Actor::User).await.context("making the task")?;
    seen.task = Some(made.task);
    area.mark(made.task, "agreed", Actor::User).await.context("marking the task agreed")?;
    let started = area.start(made.task, Actor::User).await.context("asking for the start")?;
    // Known to the way out before anything else is looked at.
    seen.run = started.report.run;
    let Some(run) = started.report.run.filter(|_| started.report.state == State::Succeeded) else {
        seen.note(live, "a task's session is started", false, said(&started.report));
        bail!("no session was started");
    };
    let session: Option<(Option<String>, Option<String>)> = sqlx::query_as("SELECT claude_session_id, short_id FROM runs WHERE id = ?").bind(run).fetch_optional(db).await?;
    seen.note(live, "a task's session is started", true, format!("task {}, run {run}, session {:?}; {}", made.task, session, said(&started.report)));

    // ---- A message that waits for the end of the first turn.
    let (tag, sent) = area
        .follow_up(made.task, Some(run), "Also create a file named two.txt that contains exactly the line: two\nCommit and push it. Then end your turn with the single line: DONE-TWO", Actor::User)
        .await
        .context("saving the first message")?;
    live.say(format!("message {tag}: {}", said(&sent)));
    let state_of = |tag: String| {
        let db = db.clone();
        async move { sqlx::query_as::<_, (String, Option<String>, Option<String>, Option<String>)>("SELECT state, claim_route, claimed_at, accepted_at FROM follow_ups WHERE tag = ?").bind(tag).fetch_optional(&db).await.ok().flatten() }
    };
    let claimed = live.until("the first message is claimed", Duration::from_secs(300), async || state_of(tag.clone()).await.filter(|row| row.0 != "queued")).await;
    seen.note(live, "a message is handed over at a turn's end", claimed.as_ref().is_some_and(|row| row.1.as_deref() == Some("turn_end")), format!("{tag}: {claimed:?}"));
    // A receipt is the session's own record showing the message: `accepted`, and nothing else.
    let receipt = live.until("the first message is in the session's own record", Duration::from_secs(180), async || state_of(tag.clone()).await.filter(|row| row.0 == "accepted")).await;
    let now = state_of(tag.clone()).await;
    seen.note(live, "that message's arrival is confirmed from the session's record", receipt.is_some(), format!("{tag}: {now:?}{}", if receipt.is_none() { " (not confirmed)" } else { "" }));
    let run_row = || {
        let db = db.clone();
        async move { sqlx::query_as::<_, (String, Option<String>, Option<String>)>("SELECT sight, last_line, worktree_path FROM runs WHERE id = ?").bind(run).fetch_optional(&db).await.ok().flatten() }
    };
    let idle = live.until("the session is idle after the message's turn", Duration::from_secs(300), async || run_row().await.filter(|row| row.0 == "idle" || row.0 == "no_process")).await;
    live.say(format!("  the run: {:?}", idle.as_ref().map(|row| (row.0.as_str(), short(row.1.as_deref().unwrap_or("-"), 160)))));
    let worktree = run_row().await.and_then(|row| row.2);
    for (name, line) in [("one.txt", "one"), ("two.txt", "two")] {
        let read = worktree.as_ref().map(|worktree| fs::read_to_string(Path::new(worktree).join(name)).map(|text| text.trim().to_string()));
        seen.note(live, &format!("the session wrote {name}"), matches!(&read, Some(Ok(text)) if text == line), format!("{read:?} in {worktree:?}"));
    }
    let pushed = git(&dir.join("remote.git"), &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    seen.note(live, "the session pushed a branch of its own to the remote", pushed.as_ref().is_ok_and(|heads| heads.lines().any(|head| head != "main")), format!("{pushed:?}"));

    // ---- What Claude Code really gave the Stop hook.
    let mut inputs: Vec<PathBuf> = fs::read_dir(dir)?.flatten().map(|entry| entry.path()).filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("stop-input."))).collect();
    inputs.sort();
    let mut with_last = 0;
    for path in &inputs {
        match fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()) {
            Some(input) => {
                let keys: Vec<&String> = input.as_object().map(|fields| fields.keys().collect()).unwrap_or_default();
                let last = input.get("last_assistant_message").and_then(|last| last.as_str());
                with_last += usize::from(last.is_some());
                live.say(format!("  a Stop input: keys {keys:?}; stop_hook_active {:?}; last_assistant_message: {}", input.get("stop_hook_active"), last.map_or("absent".to_string(), |last| format!("{} bytes, ends {:?}", last.len(), tail(last, 60)))));
            }
            None => live.say(format!("  {} could not be read as JSON", path.display())),
        }
    }
    seen.note(live, "a Stop hook is given the session's last message", !inputs.is_empty() && with_last == inputs.len(), format!("{with_last} of {} kept Stop inputs carry it", inputs.len()));

    // ---- The Driver.
    let drivers = live.handle.drivers().context("the Drivers")?;
    let reply = |after: i64| {
        let db = db.clone();
        async move { sqlx::query_as::<_, (i64, String, Option<String>)>("SELECT id, text, phase FROM driver_turns WHERE role = 'driver' AND id > ? AND (phase IS NULL OR phase = 'final_answer') ORDER BY id LIMIT 1").bind(after).fetch_optional(&db).await.ok().flatten() }
    };
    let before: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM driver_turns").fetch_one(db).await?;
    let first_word = drivers.say(PROJECT, &format!("live-{}", uuid::Uuid::new_v4().simple()), None, "Use tasks_list, and tell me in one line how many tasks this project has and what each one's status is.").await;
    live.say(format!("the first message to the Driver: {first_word:?}"));
    let first = live.until("the Driver's first answer", Duration::from_secs(240), async || reply(before).await).await;
    seen.note(live, "the Driver answers a message", first.is_some(), first.as_ref().map_or("no answer".to_string(), |row| short(&row.1, 400)));
    let status = drivers.status(PROJECT);
    live.say(format!("  standing {:?}; turn {:?}; trouble {:?}", status.standing, status.turn.as_ref().map(|turn| &turn.id), status.trouble));
    let used_a_tool = status.activity.iter().any(|did| did.title.contains("tasks_list"));
    seen.note(live, "the Driver used a tool of bot-hq's on its own thread", used_a_tool, format!("{:?}", status.activity.iter().map(|did| format!("{}: {}", did.kind, short(&did.title, 80))).collect::<Vec<_>>()));
    for asks in drivers.requests().pending(PROJECT) {
        live.say(format!("  A REQUEST OF CODEX'S WAITS (this probe answers none): row {} {} {}", asks.row, asks.method, short(&asks.body.to_string(), 300)));
    }
    let at_rest = live.until("the Driver is at rest", Duration::from_secs(180), async || drivers.status(PROJECT).turn.is_none().then_some(())).await;

    // ---- A turn's end, handed to the Driver.
    if at_rest.is_none() || first.is_none() {
        seen.note(live, "a turn's end is told to the Driver", false, "not tried: the Driver did not answer, or is not at rest");
        return Ok(());
    }
    let before: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM driver_turns").fetch_one(db).await?;
    let (again, sent) = area
        .follow_up(made.task, Some(run), "Create a file named three.txt that contains exactly the line: three\nCommit and push it. Then ask, in one line, whether four.txt is wanted too, and end your turn.", Actor::User)
        .await
        .context("saving the second message")?;
    live.say(format!("message {again}: {}", said(&sent)));
    if sent.code == "waits_for_the_turn_end" {
        // The session is alive and idle: the user's own "deliver now" stops it and wakes it with the message.
        match area.deliver_now(made.task, Some(run), Actor::User).await {
            Ok(now) => live.say(format!("deliver now: {}", said(&now))),
            Err(why) => live.say(format!("deliver now could not be asked: {why:#}")),
        }
    }
    let told = live
        .until("bot-hq's own message of the turn's end is saved", Duration::from_secs(300), async || {
            sqlx::query_as::<_, (i64, String, String)>("SELECT id, created_at, text FROM driver_turns WHERE role = 'automated' AND id > ? ORDER BY id LIMIT 1").bind(before).fetch_optional(db).await.ok().flatten()
        })
        .await;
    let Some((row, at, text)) = told else {
        seen.note(live, "a turn's end is told to the Driver", false, "no message of bot-hq's own was saved");
        return Ok(());
    };
    let settled = live
        .until("its hand-over is settled", Duration::from_secs(90), async || {
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>("SELECT delivery, delivery_note, turn_id FROM driver_turns WHERE id = ?").bind(row).fetch_optional(db).await.ok().flatten().filter(|now| !matches!(now.0.as_deref(), Some("waiting" | "handing")))
        })
        .await;
    seen.note(live, "a turn's end is told to the Driver", settled.as_ref().is_some_and(|now| now.0.as_deref() == Some("submitted")), format!("row {row} at {at}: {settled:?}; {}", short(&text, 160)));
    let from_driver = live
        .until("the Driver sends the session a message", Duration::from_secs(120), async || {
            sqlx::query_as::<_, (String, String, String)>("SELECT tag, text, created_at FROM follow_ups WHERE run_id = ? AND from_actor = 'driver' ORDER BY id LIMIT 1").bind(run).fetch_optional(db).await.ok().flatten()
        })
        .await;
    match &from_driver {
        None => seen.note(live, "the Driver's message was handed over at that turn's end, by the hook", false, "the Driver sent the session nothing"),
        Some((tag, text, created)) => {
            let became = live.until("what became of the Driver's message", Duration::from_secs(60), async || state_of(tag.clone()).await.filter(|row| row.0 != "queued")).await;
            // Claimed by the hook's route: handed over at that turn's end. That is not its arrival.
            let in_time = became.as_ref().is_some_and(|row| row.1.as_deref() == Some("turn_end"));
            let waited = chrono::DateTime::parse_from_rfc3339(created).ok().zip(chrono::DateTime::parse_from_rfc3339(&at).ok()).map(|(sent, told)| (sent - told).num_milliseconds() as f64 / 1000.0);
            seen.note(
                live,
                "the Driver's message was handed over at that turn's end, by the hook",
                in_time,
                format!("{tag}, queued {waited:?} s after the Driver was told: {:?}{}; {}", state_of(tag.clone()).await, if in_time { "" } else { " (late: it waits)" }, short(text, 160)),
            );
            let receipt = live.until("the Driver's message is in the session's own record", Duration::from_secs(180), async || state_of(tag.clone()).await.filter(|row| row.0 == "accepted")).await;
            seen.note(live, "the Driver's message's arrival is confirmed from the session's record", receipt.is_some(), format!("{tag}: {:?}{}", state_of(tag.clone()).await, if receipt.is_none() { " (not confirmed)" } else { "" }));
        }
    }
    let answer = live.until("the Driver's words after the turn's end", Duration::from_secs(180), async || reply(row).await).await;
    live.say(format!("  it said: {}", answer.as_ref().map_or("-".to_string(), |row| short(&row.1, 400))));
    live.until("the Driver is at rest again", Duration::from_secs(180), async || drivers.status(PROJECT).turn.is_none().then_some(())).await;
    live.until("the session is at rest again", Duration::from_secs(240), async || run_row().await.filter(|row| row.0 == "idle" || row.0 == "no_process")).await;
    Ok(())
}

/// The way out, whatever became of the probe. It asserts nothing and stops
/// at nothing: each step says what it came to, and the next is taken.
async fn way_out(live: &Live, db: &sqlx::SqlitePool, seen: &mut Seen) {
    live.say("the way out:");
    // What is on record, for whoever reads the output.
    if let Ok(turns) = sqlx::query_as::<_, (i64, String, String, Option<String>, String)>("SELECT id, role, channel, delivery, text FROM driver_turns ORDER BY id").fetch_all(db).await {
        for (id, role, channel, delivery, text) in turns {
            live.say(format!("  turn {id} {role}/{channel} {delivery:?}: {}", short(&text, 160)));
        }
    }
    if let Ok(messages) = sqlx::query_as::<_, (String, String, String, Option<String>)>("SELECT tag, from_actor, state, claim_route FROM follow_ups ORDER BY id").fetch_all(db).await {
        for (tag, from, state, route) in messages {
            live.say(format!("  message {tag} from {from}: {state} {route:?}"));
        }
    }

    // The Driver's conversation, when there is one.
    match live.handle.drivers() {
        Err(why) => live.say(format!("  the Drivers cannot be asked: {why:#}")),
        Ok(drivers) => {
            let status = drivers.status(PROJECT);
            if let Some(conversation) = status.conversation.filter(|_| matches!(status.standing, DriverStanding::Starting | DriverStanding::Running(_))) {
                live.say(format!("  ending the Driver's conversation {conversation}: {:?}", drivers.end_conversation(PROJECT, &conversation).await));
            }
            live.until("the Driver's conversation is over", Duration::from_secs(60), async || (!matches!(drivers.status(PROJECT).standing, DriverStanding::Starting | DriverStanding::Running(_) | DriverStanding::Ending { .. })).then_some(())).await;
            // Seen to end, or never there. A host that was lost is neither: its process was not seen to end.
            let standing = drivers.status(PROJECT).standing;
            let ended = matches!(standing, DriverStanding::Absent | DriverStanding::Ended { .. } | DriverStanding::NotStarted { .. });
            seen.note(live, "way out: no Codex process of this test's is left running", ended, format!("{standing:?}"));
        }
    }

    // The task's own sessions: the runs of the task this test made, and no other. Which runs there
    // are is read from the task's record. What the probe remembers is not asked: a start whose
    // result could not be written down has still reserved a run, and may have launched it.
    const LEFT: &str = "way out: no session of this test's is left running";
    let Some(task) = seen.task else {
        seen.note(live, LEFT, true, "no task was made, so nothing was started");
        return;
    };
    let runs = sqlx::query_as::<_, (i64, String, Option<String>, Option<String>)>("SELECT id, name_tag, claude_session_id, short_id FROM runs WHERE task_id = ? ORDER BY id").bind(task).fetch_all(db).await;
    let starts = sqlx::query_as::<_, (i64, String)>("SELECT id, state FROM ops WHERE task_id = ? AND kind = 'start' ORDER BY id").bind(task).fetch_all(db).await;
    let (runs, starts) = match (runs, starts) {
        (Ok(runs), Ok(starts)) => (runs, starts),
        (runs, starts) => {
            let why = runs.err().or(starts.err()).map(|why| why.to_string()).unwrap_or_default();
            seen.note(live, LEFT, false, format!("NOT KNOWN: the record of task {task} could not be read ({why}). A session may run. Nothing was stopped: keep the folder, and look in `claude agents`"));
            return;
        }
    };
    if runs.is_empty() {
        // A run is written down before anything is launched: no run, no launch. A start that was
        // begun and is not on record as failed is said, not passed over.
        let open: Vec<&(i64, String)> = starts.iter().filter(|start| start.1 != "failed").collect();
        match open.is_empty() {
            true => seen.note(live, LEFT, true, format!("no run is on record for task {task}: nothing was launched")),
            false => seen.note(live, LEFT, false, format!("NOT KNOWN: task {task} has no run on record, and a start that is not on record as failed: {open:?}")),
        }
        return;
    }
    if let Some(remembered) = seen.run.filter(|remembered| !runs.iter().any(|run| run.0 == *remembered)) {
        live.say(format!("  the run the probe was told of ({remembered}) is not among the task's runs"));
    }
    let area = match live.handle.admit() {
        Ok(area) => area,
        Err(not_now) => {
            seen.note(live, LEFT, false, format!("the area lets nothing in ({not_now}): NOTHING was stopped. The task's runs: {runs:?}"));
            return;
        }
    };
    for (run, name, session, short) in runs {
        if session.is_none() || short.is_none() {
            // Reserved, perhaps launched, and what its start came to was never written down:
            // there is no session on record to stop.
            seen.note(
                live,
                LEFT,
                false,
                format!("NOT KNOWN: run {run} has no session on record (its start's result was not written down). If it was launched, Claude Code lists it under the exact name {name}. Nothing was stopped: keep the folder"),
            );
            continue;
        }
        match area.stop(task, Some(run), Actor::User).await {
            Ok(report) => live.say(format!("  stop of run {run}: {}", said(&report))),
            Err(why) => live.say(format!("  the stop of run {run} could not be asked: {why:#}")),
        }
        let ended = live
            .until("the session has no process", Duration::from_secs(120), async || {
                sqlx::query_scalar::<_, String>("SELECT sight FROM runs WHERE id = ?").bind(run).fetch_optional(db).await.ok().flatten().filter(|sight| sight == "no_process" || sight == "gone")
            })
            .await;
        let row: Option<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as("SELECT sight, claude_session_id, short_id, worktree_path FROM runs WHERE id = ?").bind(run).fetch_optional(db).await.ok().flatten();
        seen.note(live, LEFT, ended.is_some(), format!("run {run} ({name}): {row:?}"));
        if ended.is_none() {
            live.say("  THE SESSION MAY STILL RUN: its removal is not asked for. Stop it by hand, by the short id above.");
            continue;
        }
        match area.remove(task, Some(run), Actor::User, None).await {
            Ok(report) if report.state == State::Succeeded => seen.note(live, "way out: the session is removed from Claude Code", true, said(&report)),
            Ok(report) => seen.note(live, "way out: the session is removed from Claude Code", false, format!("KEPT by Claude Code; nothing was thrown away here: {}", said(&report))),
            Err(why) => seen.note(live, "way out: the session is removed from Claude Code", false, format!("the removal could not be asked: {why:#}")),
        }
    }
}

/// A stand-in for `claude`, for the one test below: a launch is listed as a
/// session that works, and a stop takes its process away.
#[derive(Default)]
struct StandIn {
    rows: std::sync::Mutex<Vec<serde_json::Value>>,
    stopped: std::sync::Mutex<Vec<String>>,
}

const STAND_IN_SESSION: &str = "2db186c2-5dc1-4c3f-9a0e-0d6f3a1b7c11";

impl ClaudeCli for StandIn {
    fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, _: &'a Path, _: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async move {
            let short = &STAND_IN_SESSION[..8];
            self.rows.lock().unwrap().push(serde_json::json!({"id": short, "sessionId": STAND_IN_SESSION, "name": name, "kind": "background", "pid": 4242,
                "cwd": cwd.display().to_string(), "status": "busy", "state": "working", "startedAt": 1}));
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("backgrounded · {short} · {name}\n"), stderr: String::new() }
        })
    }

    fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async { CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() } })
    }

    fn agents(&self) -> BoxFuture<'_, CliReply> {
        Box::pin(async move { CliReply { ran: Ran::Finished { code: Some(0) }, stdout: serde_json::Value::Array(self.rows.lock().unwrap().clone()).to_string(), stderr: String::new() } })
    }

    fn stop<'a>(&'a self, short_id: &'a str) -> BoxFuture<'a, CliReply> {
        Box::pin(async move {
            self.stopped.lock().unwrap().push(short_id.to_string());
            for row in self.rows.lock().unwrap().iter_mut().filter(|row| row["id"] == short_id) {
                // A stopped session's row, as Claude Code lists it: done, with no process and no status.
                if let Some(row) = row.as_object_mut() {
                    row.remove("pid");
                    row.remove("status");
                    row.insert("state".into(), serde_json::json!("done"));
                }
            }
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: String::new(), stderr: String::new() }
        })
    }

    fn remove<'a>(&'a self, short_id: &'a str, _: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(async move {
            self.rows.lock().unwrap().retain(|row| row["id"] != short_id);
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("removed {short_id}\n"), stderr: String::new() }
        })
    }
}

/// The way out does not take a start whose result was lost for "nothing was
/// started". Run by the suite, over a stand-in for Claude Code: the launch
/// goes through, and what it came to cannot be written down, so the start
/// fails and the probe never learns of a run. The way out finds the run in
/// the task's record and says that it is not known whether it runs, with
/// the exact name it is listed under. A record that cannot be read is not
/// "nothing was started" either. And a session that is on record is stopped
/// by its own run, seen to have no process, and removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_way_out_does_not_take_a_lost_start_result_for_no_session() {
    const LEFT: &str = "way out: no session of this test's is left running";
    let of = |seen: &Seen, what: &str| -> Vec<(bool, String)> { seen.looked_for.iter().filter(|(noted, _, _)| noted == what).map(|(_, observed, saw)| (*observed, saw.clone())).collect() };
    // A world with a task that is agreed: the area over a stand-in, its database to read, and one to write the fault into.
    async fn world(dir: &Path, claude: Arc<StandIn>) -> (Live, sqlx::SqlitePool, sqlx::SqlitePool, i64) {
        let live = Live::up_with(dir, Some(claude)).await.expect("the area over a stand-in");
        let area = live.handle.admit().expect("the area");
        area.enable(PROJECT, &live.user_repo).await.expect("the project is enabled");
        let made = area.create(PROJECT, "A live check", None, "Do nothing.", Actor::User).await.expect("the task");
        area.mark(made.task, "agreed", Actor::User).await.expect("agreed");
        let file = NativeDb::file_under(&dir.join("local"));
        let writes = sqlx::sqlite::SqlitePoolOptions::new().connect(&format!("sqlite://{}", file.display())).await.expect("the database, to write the fault into");
        let reads = live.db().await.expect("the database, to read");
        (live, reads, writes, made.task)
    }

    // ---- The launch goes through, and its result cannot be written down.
    let dir = tempfile::tempdir().unwrap();
    let claude = Arc::new(StandIn::default());
    let (live, db, writes, task) = world(dir.path(), Arc::clone(&claude)).await;
    sqlx::query("CREATE TRIGGER lost_result BEFORE UPDATE OF claude_session_id ON runs BEGIN SELECT RAISE(ABORT, 'the result cannot be written down'); END").execute(&writes).await.unwrap();
    let came = live.handle.admit().unwrap().start(task, Actor::User).await;
    assert!(came.is_err(), "the start said something though its result could not be written: {:?}", came.map(|started| said(&started.report)));
    assert_eq!(claude.rows.lock().unwrap().len(), 1, "the stand-in was not asked to launch");
    // As the probe would stand after that failure: it knows of the task, and of no run.
    let mut seen = Seen { task: Some(task), ..Seen::default() };
    way_out(&live, &db, &mut seen).await;
    let left = of(&seen, LEFT);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(!left[0].0, "a launched session whose result was lost was told as not left running: {left:?}");
    assert!(left[0].1.starts_with("NOT KNOWN: run 1 has no session on record") && left[0].1.contains("under the exact name bhq-live-pilot-t1-r1-"), "{left:?}");
    assert!(claude.stopped.lock().unwrap().is_empty() && of(&seen, "way out: the session is removed from Claude Code").is_empty(), "a session that is not on record was stopped or removed");

    // ---- A record that cannot be read is not "nothing was started" either.
    db.close().await;
    let mut seen = Seen { task: Some(task), ..Seen::default() };
    way_out(&live, &db, &mut seen).await;
    let left = of(&seen, LEFT);
    assert!(left.len() == 1 && !left[0].0 && left[0].1.starts_with("NOT KNOWN: the record of task"), "{left:?}");
    writes.close().await;
    let _ = live.handle.shut_down(Duration::from_secs(10)).await;

    // ---- Nothing was started: said, from a record that shows no run.
    let dir = tempfile::tempdir().unwrap();
    let claude = Arc::new(StandIn::default());
    let (live, db, writes, task) = world(dir.path(), Arc::clone(&claude)).await;
    let mut seen = Seen { task: Some(task), ..Seen::default() };
    way_out(&live, &db, &mut seen).await;
    assert_eq!(of(&seen, LEFT), [(true, format!("no run is on record for task {task}: nothing was launched"))]);

    // ---- A session that is on record: stopped by its own run, seen to have no process, removed.
    let started = live.handle.admit().unwrap().start(task, Actor::User).await.expect("the start");
    assert_eq!(started.report.state, State::Succeeded, "{}", said(&started.report));
    // What the probe remembers is not what is asked: it knows of no run here either.
    let mut seen = Seen { task: Some(task), ..Seen::default() };
    way_out(&live, &db, &mut seen).await;
    let left = of(&seen, LEFT);
    assert!(left.len() == 1 && left[0].0 && left[0].1.contains("no_process"), "{left:?}");
    assert_eq!(*claude.stopped.lock().unwrap(), [STAND_IN_SESSION[..8].to_string()]);
    assert!(of(&seen, "way out: the session is removed from Claude Code").iter().all(|(observed, _)| *observed), "{:?}", seen.looked_for);
    assert!(claude.rows.lock().unwrap().is_empty(), "the session is still listed");
    db.close().await;
    writes.close().await;
    let _ = live.handle.shut_down(Duration::from_secs(10)).await;
}
