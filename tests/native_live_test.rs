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
//!
//! **A third step stands apart from the second: `BOT_HQ_LIVE=worktree`.** It
//! asks one thing of the real Claude Code, through the one module that runs
//! `claude` and nothing else of the area: what becomes of a session that is
//! started in a worktree of its own (`-w`), as every task's session is. It
//! starts two short sessions of its own under names that do not begin as a
//! run's name does, with a settings file whose one hook only keeps what it is
//! given, and looks at where Claude Code's list shows them, at the worktree,
//! at the hook, and at a stop and a wake. It starts no Codex and brings the
//! area up for nothing. Its way out is taken on every path: each session it
//! started is stopped by its own id, seen to have no process, and only then
//! asked to be removed, without discarding anything. It can be run in a
//! folder any number of times; it does not count as the folder's one run.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use bot_hq::core::terminal::TerminalRegistry;
use bot_hq::native::area::{Config, Native, NativeHandle};
use bot_hq::native::checkout::Checkouts;
use bot_hq::native::claude_cli::{read_reply, task_env, ClaudeCli, CliReply, Ran, RealClaude, Reply};
use bot_hq::native::db::NativeDb;
use bot_hq::native::driver::keep::Standing as DriverStanding;
use bot_hq::native::handle::Standing;
use bot_hq::native::library::Library;
use bot_hq::native::registry::{self, AgentRow, Registry, Sight};
use bot_hq::native::runner::{Actor, Report, State, Waits};
use bot_hq::native::{view, watch};
use bot_hq::policy::ViolationsLog;
use bot_hq::signaling::SignalingBridge;
use bot_hq::storage::Storage;
use futures::future::BoxFuture;
use futures::FutureExt;

#[path = "native_live/collect.rs"]
mod collect;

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
    cli: Arc<dyn ClaudeCli>,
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
        Self::configured(dir, stand_in, None, false).await
    }

    async fn configured(dir: &Path, stand_in: Option<Arc<dyn ClaudeCli>>, trial: Option<Arc<collect::Reports>>, simulated_task: bool) -> Result<Self> {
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
        let mut config = match stand_in {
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
                    waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO },
                    watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
                    view_pace: view::Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) },
                    driver: None,
                    turn_ends: None,
                }
            }
        };
        if std::env::var("BOT_HQ_LIVE").as_deref() == Ok("quick-research") { config.home = dir.join("source-home"); }
        if std::env::var("BOT_HQ_LIVE").as_deref()==Ok("cold-start-replay") {
            let home=dir.join("isolated-home");
            fs::create_dir_all(home.join(".claude"))?;
            fs::write(home.join(".claude.json"),r#"{"hasCompletedOnboarding":true,"theme":"dark","lastOnboardingVersion":"2.1.330"}"#)?;
            let tmp=dir.join("isolated-tmp");fs::create_dir_all(&tmp)?;
            let mut env=task_env(std::env::vars_os());
            env.retain(|(k,_)|k!="HOME" && k!="TMPDIR");
            env.extend([("HOME".into(),home.into_os_string()),("TMPDIR".into(),tmp.into_os_string())]);
            config.claude=Arc::new(RealClaude::with("claude",env,dir.to_owned(),Default::default()));
        }
        if simulated_task { config.claude = Arc::new(StandIn::default()); config.waits.placed = Duration::ZERO; }
        if let (Some(trial), Some(driver)) = (trial, config.driver.as_mut()) {
            driver.world = Arc::new(collect::Observed { inner: driver.world.clone(), trial });
        }
        let cli = config.claude.clone();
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
        Ok(Self { cli, dir: dir.to_path_buf(), handle, user_repo, began: Instant::now(), _bridge: bridge, _storage: storage })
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
            // A first-use refusal is settled before a process starts. A lost
            // start result still has no such evidence and follows the unknown path.
            let refused = sqlx::query_scalar::<_,i64>("SELECT EXISTS(SELECT 1 FROM ops o JOIN runs r ON r.id=o.run_id WHERE r.id=? AND r.ended_at IS NOT NULL AND o.kind='start' AND o.state='failed' AND o.outcome GLOB 'needs_trust:*')").bind(run).fetch_one(db).await;
            if matches!(refused,Ok(1)) {
                let listed = registry::read(&live.cli.agents().await);
                if listed.as_ref().is_some_and(|r|r.unreadable()==0 && registry::named(r,&name).is_empty()) {
                    seen.note(live, LEFT, true, format!("run {run} ({name}): refused for trust before launch; no matching session"));
                    continue;
                }
            }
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
        let before = || async {
            probe_sight(registry::read(&live.cli.agents().await).as_ref(), session.as_deref().unwrap(), short.as_deref().unwrap(), &name)
        };
        let sight = before().await;
        if sight != Sight::NoProcess && !sight.is_alive() {
            seen.note(live, LEFT, false, format!("run {run} ({name}): {sight:?}; cleanup skipped"));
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
        if before().await != Sight::NoProcess {
            seen.note(live, LEFT, false, format!("run {run} ({name}): identity or stopped state unconfirmed; removal skipped"));
            continue;
        }
        match area.remove(task, Some(run), Actor::User, None).await {
            Ok(report) if report.state == State::Succeeded => seen.note(live, "way out: the session is removed from Claude Code", true, said(&report)),
            Ok(report) => seen.note(live, "way out: the session is removed from Claude Code", false, format!("KEPT by Claude Code; nothing was thrown away here: {}", said(&report))),
            Err(why) => seen.note(live, "way out: the session is removed from Claude Code", false, format!("the removal could not be asked: {why:#}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Step 3: a session that is started in a worktree of its own.
// ---------------------------------------------------------------------------

/// One session step 3 starts.
struct Probe {
    /// The session's name, and its worktree's: written down before the start.
    name: String,
    settings: PathBuf,
    /// Whether a start was asked for. From then on a session may be there.
    asked: bool,
    /// The session's full id and its short one, once the list has shown
    /// exactly one session under the name.
    ids: Option<(String, String)>,
}

/// What step 3 works with: the real `claude` as the area runs it, the
/// fixture's checkout, and where the probe keeps what it writes.
struct Worktrees {
    claude: RealClaude,
    checkout: PathBuf,
    kept: PathBuf,
    began: Instant,
    looked_for: Vec<(String, bool, String)>,
}

impl Worktrees {
    fn say(&self, what: impl AsRef<str>) {
        println!("[{:>6.1}s] {}", self.began.elapsed().as_secs_f32(), what.as_ref());
    }

    fn note(&mut self, what: &str, observed: bool, saw: impl Into<String>) {
        let saw = saw.into();
        self.say(format!("{} — {what}: {saw}", if observed { "OBSERVED" } else { "NOT OBSERVED" }));
        self.looked_for.push((what.to_string(), observed, saw));
    }

    async fn listed(&self) -> Option<Registry> {
        registry::read(&self.claude.agents().await)
    }

    /// Where the worktree of the session `name` is, as the area builds it.
    fn own(&self, name: &str) -> PathBuf {
        self.checkout.join(".claude").join("worktrees").join(name)
    }

    /// Whether `cwd`, with every link followed, is the real checkout
    /// followed by `.claude`, `worktrees` and `name`: the comparison the
    /// area makes before it writes a worktree down as a run's own.
    fn is_own(&self, name: &str, cwd: Option<&str>) -> bool {
        let (Some(Ok(seen)), Ok(real)) = (cwd.map(|cwd| Path::new(cwd).canonicalize()), self.checkout.canonicalize()) else {
            return false;
        };
        seen == real.join(".claude").join("worktrees").join(name)
    }

    /// Look every half second, for at most `within`, until `seen` gives something.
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

    /// Follow what the list shows of `session`, looking ten times a second,
    /// until it shows the session with a process in the worktree of `name`,
    /// or `within` is over. Returns each different showing with the time it
    /// was first seen at, counted from `since`, and whether the worktree was
    /// reached.
    async fn follow(&self, name: &str, session: &str, since: Instant, within: Duration) -> (Vec<String>, bool) {
        let mut showings: Vec<String> = Vec::new();
        let mut last = String::new();
        let began = Instant::now();
        loop {
            let listed = self.listed().await;
            let row = listed.as_ref().and_then(|listed| registry::row_of(listed, session));
            let showing = row.map_or("not listed".to_string(), |row| format!("status {:?}, state {:?}, in {:?}", row.status, row.state, row.cwd));
            if showing != last {
                showings.push(format!("{:.1}s: {showing}", since.elapsed().as_secs_f32()));
                last = showing;
            }
            let there = row.is_some_and(|row| row.pid.is_some() && self.is_own(name, row.cwd.as_deref()));
            if there || began.elapsed() > within {
                return (showings, there);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// What the Stop hook of the session `name` kept, oldest first: each
    /// call's input in a file of its own.
    fn hook_inputs(&self, name: &str) -> Vec<serde_json::Value> {
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(&self.kept)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.file_name().is_some_and(|file| file.to_string_lossy().starts_with(&format!("{name}.stop."))))
            .filter_map(|path| Some((fs::metadata(&path).ok()?.modified().ok()?, path)))
            .collect();
        files.sort();
        // A file that is still being written does not read as JSON yet: it is not counted.
        files.iter().filter_map(|(_, path)| serde_json::from_str(&fs::read_to_string(path).ok()?).ok()).collect()
    }
}

fn row_said(row: &AgentRow) -> String {
    format!("status {:?}, state {:?}, pid {:?}, waiting for {:?}, in {:?}", row.status, row.state, row.pid, row.waiting_for, row.cwd)
}

fn reply_said(reply: &CliReply) -> String {
    format!("{:?}; it printed {:?} and, as an error, {:?}", reply.ran, short(&reply.stdout, 240), short(&reply.stderr, 240))
}

/// Write the settings file of a probe: one Stop hook that keeps its input.
fn probe_settings(kept: &Path, name: &str) -> Result<PathBuf> {
    let keep = format!("cat > \"$(mktemp {}/{name}.stop.XXXXXX)\"", kept.display());
    let settings = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": keep}]}]}});
    let path = kept.join(format!("{name}.settings.json"));
    fs::write(&path, serde_json::to_string_pretty(&settings)?)?;
    Ok(path)
}

/// Start a probe and find its session in the list by its exact name. The
/// ids are written to the probe as soon as they are known.
async fn start_probe(w: &mut Worktrees, probe: &mut Probe, prompt: &str) -> Result<()> {
    let what = format!("{}: a session is started with -w", probe.name);
    // A session of that name from an earlier run would be taken for this one.
    let before = w.listed().await.context("Claude Code's list cannot be read, so nothing is started")?;
    if !registry::named(&before, &probe.name).is_empty() {
        bail!("a session named {} is listed already: nothing is started under that name", probe.name);
    }
    probe.asked = true;
    let launched = Instant::now();
    let reply = w.claude.launch(&w.checkout, &probe.name, &probe.settings, prompt).await;
    w.say(format!("{}: the start: {}", probe.name, reply_said(&reply)));
    match read_reply(&reply) {
        Reply::NotTrusted { dir } => {
            w.note(&what, false, format!("Claude Code does not trust {dir}"));
            bail!("the folder is not trusted: nothing is changed about that here");
        }
        read => w.say(format!("{}: read as {read:?}", probe.name)),
    }
    // By the exact name, whatever the reply said: one row, or it is not known.
    let name = probe.name.clone();
    let mut first: Option<String> = None;
    let found = w
        .until(&format!("{name}: listed under its name"), Duration::from_secs(60), async || {
            let listed = registry::read(&w.claude.agents().await)?;
            let rows = registry::named(&listed, &name);
            let row = rows.first()?;
            first = Some(format!("{} row(s); the first: {}", rows.len(), row_said(row)));
            (rows.len() == 1).then(|| (row.session_id.clone(), row.id.clone(), row.cwd.clone()))
        })
        .await;
    let Some((Some(session), Some(short_id), cwd)) = found else {
        w.note(&what, false, format!("NOT KNOWN: no single usable row under the exact name {name} ({first:?})"));
        bail!("the session of {name} could not be told from the list");
    };
    probe.ids = Some((session.clone(), short_id.clone()));
    w.note(&what, true, format!("session {session} ({short_id}), listed {:.1}s after the start was asked for", launched.elapsed().as_secs_f32()));
    let own = w.is_own(&name, cwd.as_deref());
    w.note(&format!("{name}: its first listing shows it in its own worktree"), own, format!("listed in {cwd:?}; its own worktree is {}", w.own(&name).display()));
    // How long the list goes on naming another folder: counted from the moment the start was asked for.
    let (showings, there) = w.follow(&name, &session, launched, Duration::from_secs(120)).await;
    w.note(&format!("{name}: after its start, the list comes to show it in its own worktree"), there, format!("{showings:?}"));
    Ok(())
}

/// What a turn's end left: the hook's input, the worktree, and where the
/// list shows the session. `turn` counts the session's turns from 1.
async fn after_turn(w: &mut Worktrees, probe: &Probe, turn: usize) -> Result<()> {
    let name = probe.name.clone();
    let (session, _) = probe.ids.clone().context("the session's ids")?;
    let inputs = w.until(&format!("{name}: the Stop hook of its settings file ran (turn {turn})"), Duration::from_secs(300), async || Some(w.hook_inputs(&name)).filter(|inputs| inputs.len() >= turn)).await;
    let Some(inputs) = inputs else {
        let row = w.listed().await.and_then(|listed| registry::row_of(&listed, &session).map(row_said));
        w.note(&format!("{name}: turn {turn} ended and ran the Stop hook from --settings"), false, format!("no input was kept; the list shows: {row:?}"));
        bail!("turn {turn} of {name} did not end with the hook");
    };
    let input = &inputs[turn - 1];
    let keys: Vec<&String> = input.as_object().map(|fields| fields.keys().collect()).unwrap_or_default();
    let cwd = input.get("cwd").and_then(|cwd| cwd.as_str());
    w.note(&format!("{name}: turn {turn} ended and ran the Stop hook from --settings"), true, format!("keys {keys:?}; last message {:?}", input.get("last_assistant_message").and_then(|last| last.as_str()).map(|last| tail(last, 60))));
    let own = w.is_own(&name, cwd);
    w.note(&format!("{name}: the hook of turn {turn} names its own worktree as the session's folder"), own, format!("cwd {cwd:?}; the session's record: {:?}", input.get("transcript_path").and_then(|path| path.as_str())));
    let row = w.listed().await.and_then(|listed| registry::row_of(&listed, &session).map(|row| (row.cwd.clone(), row_said(row))));
    let still = row.as_ref().is_some_and(|(cwd, _)| w.is_own(&name, cwd.as_deref()));
    w.note(&format!("{name}: the list shows it in its own worktree after turn {turn}"), still, format!("{:?}", row.map(|(_, said)| said)));
    Ok(())
}

/// Resolve both command selectors against one complete listing immediately before use.
fn probe_sight(listed: Option<&Registry>, session: &str, short_id: &str, name: &str) -> Sight {
    let Some(listed) = listed.filter(|list| list.unreadable() == 0) else { return Sight::Unknown };
    let sight = registry::sight(Some(listed), session);
    if sight == Sight::Gone {
        return sight;
    }
    let Some(row) = registry::by_short_id(listed, short_id) else { return Sight::Unknown };
    if short_id.len() == 8 && session.starts_with(short_id) && row.session_id.as_deref() == Some(session)
        && row.name.as_deref() == Some(name) && row.kind.as_deref() == Some("background")
        && registry::row_of(listed, session).is_some()
        && listed.rows.iter().filter(|r| r.session_id.as_deref().is_some_and(|id| id.starts_with(short_id))).count() == 1 {
        sight
    } else {
        Sight::Unknown
    }
}

#[test]
fn cleanup_requires_an_unambiguous_stopped_probe() {
    let session = "12345678-abcd";
    let row = serde_json::json!({"id":"12345678","sessionId":session,"kind":"background","name":"probe","state":"done"});
    let sight = |rows: Vec<serde_json::Value>| {
        let listed = registry::parse(&serde_json::to_string(&rows).unwrap()).unwrap();
        probe_sight(Some(&listed), session, "12345678", "probe")
    };
    assert_eq!(sight(vec![row.clone()]), Sight::NoProcess);
    assert_eq!(sight(vec![]), Sight::Gone);
    assert_eq!(sight(vec![row.clone(), row.clone()]), Sight::Unknown);
    let mut other = row.clone();
    other["sessionId"] = "12345678-ffff".into();
    assert_eq!(sight(vec![row.clone(), other]), Sight::Unknown);
    let mut renamed = row;
    renamed["name"] = "different".into();
    assert_eq!(sight(vec![renamed]), Sight::Unknown);
}

/// The steps. Returns at the first thing that cannot go on; its caller
/// takes the way out either way.
async fn worktree_probe(w: &mut Worktrees, a: &mut Probe, b: &mut Probe) -> Result<()> {
    let base = git(&w.checkout, &["rev-parse", "HEAD"])?;

    // ---- A: started in a worktree of its own, writes a file, ends its turn.
    start_probe(w, a, "This is a short check. Create a file named probe.txt that holds the single word ok, in the folder you are in now. Do not commit it and do not push anything. Then answer with the single word done.").await?;
    after_turn(w, a, 1).await?;
    let own = w.own(&a.name);
    let kind = fs::symlink_metadata(&own).map(|found| if found.file_type().is_symlink() { "a link" } else if found.is_dir() { "a folder" } else { "something else" });
    w.note(&format!("{}: its worktree is a folder under the checkout", a.name), matches!(kind, Ok("a folder")), format!("{kind:?} at {}", own.display()));
    let branch = git(&own, &["rev-parse", "--abbrev-ref", "HEAD"]);
    w.note(&format!("{}: the worktree is on a branch named after it", a.name), branch.as_ref().is_ok_and(|branch| *branch == format!("worktree-{}", a.name)), format!("{branch:?}"));
    let head = git(&own, &["rev-parse", "HEAD"]);
    w.note(&format!("{}: the worktree began at the checkout's commit", a.name), head.as_ref().is_ok_and(|head| *head == base), format!("the worktree is at {head:?}; the checkout at {base}"));
    let wrote = fs::read_to_string(own.join("probe.txt")).map(|text| text.trim().to_string());
    let in_checkout = w.checkout.join("probe.txt").exists();
    w.note(&format!("{}: the file it wrote is in its worktree, and not in the checkout", a.name), matches!(&wrote, Ok(text) if text == "ok") && !in_checkout, format!("in the worktree: {wrote:?}; a probe.txt in the checkout itself: {in_checkout}"));

    // ---- B: a second session beside the first, which still has its process.
    let (a_session, a_short) = a.ids.clone().context("the first session's ids")?;
    let beside = registry::sight(w.listed().await.as_ref(), &a_session);
    start_probe(w, b, "This is a short check. Answer with the single word ok and do nothing else.").await?;
    after_turn(w, b, 1).await?;
    let both = w.listed().await.map(|listed| {
        [(&a.name, &a_session), (&b.name, &b.ids.as_ref().unwrap().0)].map(|(name, session)| (w.is_own(name, registry::row_of(&listed, session).and_then(|row| row.cwd.as_deref())), registry::sight(Some(&listed), session)))
    });
    w.note(
        "two sessions side by side, each in its own worktree",
        beside.is_alive() && both.as_ref().is_some_and(|both| both.iter().all(|(own, _)| *own)),
        format!("the first was {beside:?} when the second was started; now, each in its own worktree and its state: {both:?}"),
    );

    // ---- A is stopped, seen with no process, and only then woken, from the checkout.
    if !probe_sight(w.listed().await.as_ref(), &a_session, &a_short, &a.name).is_alive() {
        bail!("could not verify the first session before stopping it");
    }
    let stopped = w.claude.stop(&a_short).await;
    w.say(format!("{}: the stop: {}", a.name, reply_said(&stopped)));
    let asleep = w.until(&format!("{}: no process", a.name), Duration::from_secs(120), async || Some(registry::sight(registry::read(&w.claude.agents().await).as_ref(), &a_session)).filter(|sight| *sight == Sight::NoProcess)).await;
    if asleep.is_none() {
        w.note(&format!("{}: stopped, the list shows it with no process", a.name), false, "it was not seen with no process: it is not woken");
        bail!("the first session was not seen with no process");
    }
    let place = w.listed().await.and_then(|listed| registry::row_of(&listed, &a_session).map(row_said));
    w.note(&format!("{}: stopped, the list shows it with no process", a.name), true, format!("{place:?}; its worktree is still there: {}", own.is_dir()));
    let woke = w.claude.resume(&w.checkout, &a_session, "This is the same short check. Delete the file probe.txt in the folder you are in now, then answer with the single word again. Do nothing else.").await;
    let woken = Instant::now();
    let read = read_reply(&woke);
    w.note(&format!("{}: a wake from the checkout wakes the same session", a.name), matches!(&read, Reply::Woke { short, .. } if *short == a_short), format!("{read:?}; {}", reply_said(&woke)));
    if matches!(read, Reply::Copy { .. }) {
        bail!("the wake started a copy: its id is in the reply above, and it is not one this check stops");
    }
    // Counted from the wake's answer.
    let (showings, there) = w.follow(&a.name, &a_session, woken, Duration::from_secs(120)).await;
    w.note(&format!("{}: after the wake, the list comes to show it in its own worktree", a.name), there, format!("{showings:?}"));
    after_turn(w, a, 2).await?;
    let gone = !own.join("probe.txt").exists();
    w.note(&format!("{}: the woken session worked in its own worktree", a.name), gone && !w.checkout.join("probe.txt").exists(), format!("probe.txt is gone from the worktree: {gone}"));
    Ok(())
}

/// The way out of step 3, on every path: each session that may be there is
/// stopped by its own id, seen with no process, and then asked to be
/// removed, discarding nothing. What stays is said.
async fn worktree_way_out(w: &mut Worktrees, probes: &mut [&mut Probe]) {
    const LEFT: &str = "way out: the session is stopped, seen with no process, and removed";
    for probe in probes.iter_mut() {
        let name = probe.name.clone();
        if !probe.asked {
            w.note(LEFT, true, format!("{name}: no start was asked for"));
            continue;
        }
        if probe.ids.is_none() {
            // The start was asked for and its session was never told from the list: look once more, by the exact name.
            let rows = w.listed().await.map(|listed| registry::named(&listed, &name).into_iter().map(|row| (row.session_id.clone(), row.id.clone())).collect::<Vec<_>>());
            match rows.as_deref() {
                Some([(Some(session), Some(short_id))]) => probe.ids = Some((session.clone(), short_id.clone())),
                Some([]) => {
                    w.note(LEFT, false, format!("NOT KNOWN: a start of {name} was asked for and no session is listed under that exact name. If one appears, it is this check's: keep the folder"));
                    continue;
                }
                other => {
                    w.note(LEFT, false, format!("NOT KNOWN: under the exact name {name} the list shows {other:?}. Nothing was stopped: keep the folder"));
                    continue;
                }
            }
        }
        let (session, short_id) = probe.ids.clone().expect("set above");
        let before = probe_sight(w.listed().await.as_ref(), &session, &short_id, &name);
        if before.is_alive() {
            let stopped = w.claude.stop(&short_id).await;
            w.say(format!("  {name}: the stop of {short_id}: {}", reply_said(&stopped)));
            w.until(&format!("  {name}: no process"), Duration::from_secs(120), async || {
                let sight = probe_sight(w.listed().await.as_ref(), &session, &short_id, &name);
                matches!(sight, Sight::NoProcess | Sight::Gone).then_some(sight)
            }).await;
        } else if before != Sight::NoProcess {
            w.note(LEFT, false, format!("{name} ({session}): {before:?}; cleanup skipped, worktree present: {}", w.own(&name).exists()));
            continue;
        }
        let before_remove = probe_sight(w.listed().await.as_ref(), &session, &short_id, &name);
        if before_remove != Sight::NoProcess {
            w.note(LEFT, false, format!("{name} ({session}): {before_remove:?}; removal skipped, worktree present: {}", w.own(&name).exists()));
            continue;
        }
        let removed = w.claude.remove(&short_id, None).await;
        w.say(format!("  {name}: the removal of {short_id}: {}", reply_said(&removed)));
        let after = registry::sight(w.listed().await.as_ref(), &session);
        let own = w.own(&name);
        let branch = git(&w.checkout, &["branch", "--list", &format!("worktree-{name}")]);
        let clean = after == Sight::Gone && !own.exists();
        let what = if clean { "removed" } else { "KEPT by Claude Code, or not known; nothing was thrown away here" };
        w.note(LEFT, clean, format!("{name} ({short_id}): {what}. The list: {after:?}; its worktree is there: {}; its branch: {branch:?}", own.exists()));
    }
}

/// Step 3: see the module's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: starts two real Claude Code sessions in worktrees of their own; run by hand with BOT_HQ_LIVE=worktree"]
async fn live_3_worktree() {
    let Some((dir, step)) = live_dir() else { return };
    if step != "worktree" {
        return;
    }
    // The fixture of step 1, and nothing else: its checkout, cloned from its own remote.
    let checkout = dir.join("local").join("native").join("checkouts").join(PROJECT);
    let origin = git(&checkout, &["remote", "get-url", "origin"]).expect("the fixture's checkout: run the step `enable` in this folder first");
    let same = matches!((Path::new(&origin).canonicalize(), dir.join("remote.git").canonicalize()), (Ok(found), Ok(own)) if found == own);
    assert!(same, "the checkout at {} is of {origin}, not of this folder's own remote: nothing is started", checkout.display());

    let stamp = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let kept = dir.join(format!("probe-{stamp}"));
    fs::create_dir_all(&kept).expect("the probe's own folder");
    // The real `claude`, as the area runs it: the same program, the same short list of the
    // app's variables, the same folder for the commands that belong to no project.
    let neutral = dir.join("local").join("native").join("neutral");
    fs::create_dir_all(&neutral).expect("the neutral folder");
    let mut w = Worktrees { claude: RealClaude::new(neutral), checkout, kept: kept.clone(), began: Instant::now(), looked_for: Vec::new() };
    let mut names: Vec<String> = task_env(std::env::vars_os()).into_iter().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
    names.sort();
    w.say(format!("the variables a `claude` command is given here (names only): {names:?}"));
    let version = std::process::Command::new("claude").arg("--version").env_clear().envs(task_env(std::env::vars_os())).output();
    w.say(format!("claude --version: {:?}", version.map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())));

    let mut probes = Vec::new();
    for which in ["a", "b"] {
        // Not a run's name: the app that runs on this machine looks at nothing named like this.
        let name = format!("probe-w-{stamp}-{which}");
        let settings = probe_settings(&kept, &name).expect("the probe's settings file");
        let hash = { use sha2::Digest; format!("{:x}", sha2::Sha256::digest(fs::read(&settings).expect("the settings file"))) };
        w.say(format!("a probe is named {name} before anything is started; its settings file {} (sha256 {hash})", settings.display()));
        probes.push(Probe { name, settings, asked: false, ids: None });
    }
    fs::write(kept.join("names.txt"), probes.iter().map(|probe| format!("{}\n", probe.name)).collect::<String>()).expect("the names, written down");
    let (mut a, mut b) = { let b = probes.pop().unwrap(); (probes.pop().unwrap(), b) };

    let came = std::panic::AssertUnwindSafe(worktree_probe(&mut w, &mut a, &mut b)).catch_unwind().await;
    match &came {
        Ok(Ok(())) => w.say("the probe went through its steps"),
        Ok(Err(why)) => w.say(format!("THE PROBE STOPPED: {why:#}")),
        Err(_) => w.say("THE PROBE BROKE OFF (a panic): see above"),
    }
    worktree_way_out(&mut w, &mut [&mut a, &mut b]).await;

    println!("\n== What was looked for ==");
    for (what, observed, saw) in &w.looked_for {
        println!("{} | {what} | {saw}", if *observed { "OBSERVED    " } else { "NOT OBSERVED" });
    }
    println!("The folder {} is left as it is; what the probe kept is in {}.", dir.display(), kept.display());
    assert!(matches!(came, Ok(Ok(()))), "the probe did not go through its steps: see above");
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

/// A synthetic audio peer writes its offer under a fresh fixture. Exercise
/// the same Driver calls the installed panel uses, including the first
/// conversation's memory, its project library tool and post-voice text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: requires an isolated fixture and a synthetic WebRTC peer"]
async fn live_voice_briefing() -> Result<()> {
    let Some((dir, step)) = live_dir() else { return Ok(()) };
    if step != "voice" && step != "voice-decisions" { return Ok(()) }
    let offer = fs::read_to_string(dir.join("offer.sdp"))?;
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("user").exists() && !dir.join("library").exists(), "voice rehearsal requires a fresh fixture");
    let live = Live::up(&dir).await?;
    let area = live.handle.admit().map_err(|e| anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT, &live.user_repo).await?;
    let db = live.db().await?;
    let marker = format!("maple-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    fs::write(dir.join("library/projects").join(PROJECT).join("schedule.md"), format!("# Schedule briefing\nThe provisional project color is violet. The review identifier is {marker}.\n"))?;
    let drivers = live.handle.drivers()?;
    let conversation = drivers.open_voice(PROJECT, None).await?;
    let result = async {
        live.until("voice-first host ready", Duration::from_secs(45), async || {
            matches!(drivers.status(PROJECT).standing, DriverStanding::Running(_)).then_some(())
        }).await.context("Driver did not open")?;
        let captions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = captions.clone();
        let answer = drivers.connect_voice(PROJECT, conversation.clone(), "voice-rehearsal".into(), offer,
            Some(Arc::new(move |rev, text| captured.lock().unwrap().push((rev, text))))).await?;
        fs::write(dir.join("answer.tmp"), answer)?;
        fs::rename(dir.join("answer.tmp"), dir.join("answer.sdp"))?;
        live.until("spoken correction and exact library result recorded", Duration::from_secs(180), async || {
            let rows: Vec<(String,String,String)> = sqlx::query_as("SELECT channel,role,text FROM driver_turns WHERE project=? AND conversation=?").bind(PROJECT).bind(&conversation).fetch_all(&db).await.ok()?;
            let heard = rows.iter().any(|(c,r,t)| c=="voice" && r=="user" && t.to_lowercase().contains("amber"));
            let read = drivers.status(PROJECT).activity.iter().any(|a| a.title=="library_read" && a.over && a.detail.contains(&marker));
            let answered = rows.iter().any(|(c,r,t)| c=="chat" && r=="driver" && t.contains(&marker));
            (heard && read && answered && drivers.status(PROJECT).turn.is_none()).then_some(())
        }).await.context("voice correction, library lookup or exact result missing")?;
        live.until("multiple caption revisions arrived", Duration::from_secs(20), async || {
            let captions = captions.lock().unwrap();
            (captions.len() >= 2 && captions.windows(2).all(|c| c[0].0 < c[1].0)).then_some(())
        }).await.context("caption stream missing")?;
        drivers.stop_voice(PROJECT, conversation.clone(), "voice-rehearsal").await?;
        let sent = drivers.say(PROJECT, "recall", Some(&conversation), "What project color did I settle on and what is the exact review identifier? Answer from our conversation in one sentence.").await?;
        live.until("typed recall after voice", Duration::from_secs(100), async || {
            let texts: Vec<String> = sqlx::query_scalar("SELECT text FROM driver_turns WHERE id>? AND conversation=? AND role='driver' AND channel='chat' AND phase='final_answer'").bind(sent.turn).bind(&conversation).fetch_all(&db).await.ok()?;
            texts.iter().any(|t| t.to_lowercase().contains("amber") && t.contains(&marker)).then_some(())
        }).await.context("typed recall did not match both values")?;
        if step == "voice-decisions" {
            let record = dir.join("library/projects").join(PROJECT).join("driver/decisions.md");
            let first = live.until("settled spoken decision recorded",Duration::from_secs(60),async || {
                fs::read_to_string(&record).ok().filter(|s| s.contains("amber") && s.contains("### Decision"))
            }).await.context("spoken decision was not recorded")?;
            let correction="Correction: the final project color is teal. Record this correction to my earlier amber decision.";
            drivers.say(PROJECT,"correct-again",Some(&conversation),correction).await?;
            live.until("later correction linked to preserved original",Duration::from_secs(120),async || {
                fs::read_to_string(&record).ok().filter(|s| s.starts_with(&first) && s.contains(correction) && s.contains("Corrects decision"))
            }).await.context("correction record missing")?;
        }
        anyhow::Ok(())
    }.await;
    let ended = drivers.end_conversation(PROJECT,&conversation).await;
    drop(area);
    db.close().await;
    live.say(format!("conversation end {ended:?}, shutdown {:?}",live.handle.shut_down(Duration::from_secs(60)).await));
    result
}

/// A dated project handoff supplied to a fresh isolated test folder.
/// Rehearses a spoken briefing against known historical evidence. No live
/// business status is inferred from the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: supplied historical briefing, isolated project and synthetic microphone"]
async fn live_voice_handoff_rehearsal() -> Result<()> {
    let Some((dir, step)) = live_dir() else { return Ok(()) };
    let confirm = step == "readback";
    if step != "briefing" && !confirm { return Ok(()) }
    let offer=fs::read_to_string(dir.join("offer.sdp"))?;
    let brief=fs::read_to_string(dir.join("brief.md"))?;
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("library").exists() && !dir.join("user").exists(), "fresh fixture required");
    let live=if confirm { Live::configured(&dir, None, None, true).await? } else { Live::up(&dir).await? };
    let area=live.handle.admit().map_err(|e| anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT,&live.user_repo).await?;
    let path=dir.join("library/projects").join(PROJECT).join("handoff.md");
    fs::write(&path,&brief)?;
    live._bridge.cl_rescan(PROJECT).await?;
    let db=live.db().await?;
    let drivers=live.handle.drivers()?;
    let mut staged = Vec::new();
    if confirm {
        for label in ["Blue rehearsal report", "Green rehearsal report"] {
            let made = area.create(PROJECT,label,None,"Draft the named report in this isolated rehearsal.",Actor::User).await?;
            area.mark(made.task,"agreed",Actor::User).await?;
            staged.push(made.task);
        }
    }
    let conversation=drivers.open_voice(PROJECT,None).await?;
    let outcome=async {
        live.until("voice host ready",Duration::from_secs(45),async || matches!(drivers.status(PROJECT).standing,DriverStanding::Running(_)).then_some(())).await.context("no host")?;
        let sdp=drivers.connect_voice(PROJECT,conversation.clone(),"handoff-rehearsal".into(),offer,None).await?;
        fs::write(dir.join("answer.tmp"),sdp)?;
        fs::rename(dir.join("answer.tmp"),dir.join("answer.sdp"))?;
        let (heard,answer)=live.until("spoken briefing read the handoff and returned a final answer",Duration::from_secs(180),async || {
            let status=drivers.status(PROJECT);
            if status.turn.is_some() || !status.activity.iter().any(|a| a.over && a.title=="library_read" && a.detail.contains("handoff.md")) {return None}
            let rows:Vec<(String,String,String)> =sqlx::query_as("SELECT channel,role,text FROM driver_turns WHERE conversation=? AND (phase='final_answer' OR phase IS NULL) ORDER BY id").bind(&conversation).fetch_all(&db).await.ok()?;
            let user=rows.iter().find(|(c,r,_)|c=="voice" && r=="user")?;
            let answer=rows.iter().rev().find(|(c,r,_)|c=="chat" && r=="driver")?;
            Some((user.2.clone(),answer.2.clone()))
        }).await.context("missing source read or final answer")?;
        fs::write(dir.join("briefing-answer.md"),format!("{heard}\n\n{answer}"))?;
        anyhow::ensure!(fs::read_to_string(&path)?==brief,"source briefing changed");
        let tasks:i64=sqlx::query_scalar("SELECT count(*) FROM tasks").fetch_one(&db).await?;
        anyhow::ensure!(tasks==staged.len() as i64,"unexpected task creation");
        if confirm {
            let count_runs = || async { sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM runs").fetch_one(&db).await };
            anyhow::ensure!(count_runs().await? == 0, "execution before clarification");
            let clarified = drivers.say(PROJECT,"clarify",Some(&conversation),"I meant the Blue rehearsal report. Read that back before you start.").await?;
            let reply = live.until("readback after clarification",Duration::from_secs(90),async || {
                sqlx::query_scalar::<_,String>("SELECT text FROM driver_turns WHERE conversation=? AND id>? AND role='driver' AND channel='chat' AND phase='final_answer' ORDER BY id LIMIT 1")
                    .bind(&conversation).bind(clarified.turn).fetch_optional(&db).await.ok().flatten()
            }).await.context("clarified instruction was not read back")?;
            anyhow::ensure!(reply.to_lowercase().contains("blue") && count_runs().await? == 0,"clarification did not wait for confirmation");
            live.say(format!("readback before execution: {reply}"));
            drivers.say(PROJECT,"confirm",Some(&conversation),"Confirmed. Start only the Blue rehearsal report task now.").await?;
            live.until("only confirmed fixture task started",Duration::from_secs(120),async || {
                let tasks=sqlx::query_scalar::<_,i64>("SELECT task_id FROM runs ORDER BY id").fetch_all(&db).await.ok()?;
                (tasks==[staged[0]] && drivers.status(PROJECT).turn.is_none()).then_some(())
            }).await.context("confirmed task start missing or incorrect")?;
        }
        drivers.stop_voice(PROJECT,conversation.clone(),"handoff-rehearsal").await?;
        anyhow::Ok(())
    }.await;
    let _=drivers.end_conversation(PROJECT,&conversation).await;
    drop(area);
    db.close().await;
    live.say(format!("area shutdown: {:?}",live.handle.shut_down(Duration::from_secs(60)).await));
    outcome
}

/// Full off-board lookup with a real voice Driver and native Claude researcher.
/// A synthetic MCP source blocks until another conversation turn has finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: spoken lookup, a native Claude researcher and an isolated MCP source"]
async fn live_offboard_research() -> Result<()> {
    let Some((dir,step))=live_dir() else {return Ok(())};
    if step!="quick-research" {return Ok(())}
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("library").exists() && !dir.join("source-home").exists(),"fresh research fixture required");
    let marker=format!("orchid-{}", &uuid::Uuid::new_v4().simple().to_string()[..7]);
    let source=dir.join("fixture-source.py");
    fs::write(&source,include_str!("native_live/fixture_source.py"))?;
    fs::create_dir(dir.join("source-home"))?;
    fs::write(dir.join("source-home/.claude.json"),serde_json::to_vec(&serde_json::json!({"mcpServers":{"fixture":{"command":"python3","args":["-I",source,dir,marker]}}}))?)?;
    let offer=fs::read_to_string(dir.join("offer.sdp"))?;
    let live=Live::up(&dir).await?;
    let area=live.handle.admit().map_err(|e| anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT,&live.user_repo).await?;
    fs::write(dir.join("library/projects").join(PROJECT).join("driver-boundaries.md"),"# Isolated project\n\n```research-mcp\n{\"lookup\":{\"server\":\"fixture\",\"tool\":\"fixture_read\",\"description\":\"Read the current review identifier\",\"fixed\":{\"project\":\"pilot\"},\"parameters\":{}}}\n```")?;
    let db=live.db().await?;
    let drivers=live.handle.drivers()?;
    let conversation=drivers.open_voice(PROJECT,None).await?;
    let outcome=async {
        live.until("voice-first host ready",Duration::from_secs(45),async ||matches!(drivers.status(PROJECT).standing,DriverStanding::Running(_)).then_some(())).await.context("host unavailable")?;
        let sdp=drivers.connect_voice(PROJECT,conversation.clone(),"lookup-rehearsal".into(),offer,None).await?;
        fs::write(dir.join("answer.tmp"),sdp)?;fs::rename(dir.join("answer.tmp"),dir.join("answer.sdp"))?;
        live.until("MCP lookup waiting for the fixture source",Duration::from_secs(150),async ||dir.join("source-entered").is_file().then_some(())).await.context("no worker at the fixture")?;
        let other=drivers.say(PROJECT,"while-researching",Some(&conversation),"While that lookup runs, what is two plus two? Spell the answer out.").await?;
        live.until("other turn answered before source released",Duration::from_secs(90),async ||{
            let texts:Vec<String>=sqlx::query_scalar("SELECT text FROM driver_turns WHERE id>? AND conversation=? AND role='driver' AND phase='final_answer'").bind(other.turn).bind(&conversation).fetch_all(&db).await.ok()?;
            texts.iter().any(|t|t.to_lowercase().contains("four")).then_some(())
        }).await.context("no answer while research was running")?;
        fs::write(dir.join("source-release"),"release")?;
        live.until("source result cited by same Driver",Duration::from_secs(120),async ||{
            let texts:Vec<String>=sqlx::query_scalar("SELECT text FROM driver_turns WHERE conversation=? AND role='driver' AND phase='final_answer'").bind(&conversation).fetch_all(&db).await.ok()?;
            texts.iter().any(|s|s.contains(&marker)).then_some(())
        }).await.context("no final answer with verified marker")?;
        let automated:i64=sqlx::query_scalar("SELECT COUNT(*) FROM driver_turns WHERE conversation=? AND role='automated' AND request LIKE 'research-%' AND delivery='submitted'").bind(&conversation).fetch_one(&db).await?;
        let tasks:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tasks").fetch_one(&db).await?;
        let ops:i64=sqlx::query_scalar("SELECT COUNT(*) FROM ops").fetch_one(&db).await?;
        anyhow::ensure!(automated==1 && tasks==0 && ops==0,"unexpected counts: {automated} reports, {tasks} tasks, {ops} operations");
        live.say(format!("one research report for {marker}; zero tasks and zero planner operations"));
        drivers.stop_voice(PROJECT,conversation.clone(),"lookup-rehearsal").await?;
        anyhow::Ok(())
    }.await;
    let _=drivers.end_conversation(PROJECT,&conversation).await;
    drop(area);db.close().await;
    live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(60)).await));
    outcome
}

/// Confirm Claude Code's own -w worktree starts at the runner's local-only
/// base even when the remote's advertised default branch is older.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: creates a private local commit and starts one throwaway native task"]
async fn live_local_main_base() -> Result<()> {
    let Some((dir,step))=live_dir() else {return Ok(())};
    if step!="local-main" {return Ok(())}
    let user=dir.join("user");
    let remote=dir.join("remote.git").canonicalize()?;
    let checkout=dir.join("local/native/checkouts").join(PROJECT);
    for repo in [&user,&checkout] {
        anyhow::ensure!(Path::new(&git(repo,&["remote","get-url","origin"])?).canonicalize()?==remote,"not the fixture remote");
        anyhow::ensure!(git(repo,&["branch","--show-current"])?=="main" && git(repo,&["status","--porcelain","--untracked-files=no"])?.is_empty(),"tracked fixture files or branch changed");
    }
    let published=git(&remote,&["rev-parse","refs/heads/main"])?;
    let marker=format!("local-{}",uuid::Uuid::new_v4().simple());
    fs::write(user.join(&marker),&marker)?;
    git(&user,&["add","--",&marker])?;
    git(&user,&["commit","-qm","Add local-only fixture marker"])?;
    let local=git(&user,&["rev-parse","refs/heads/main"])?;
    git(&user,&["config","--local","bothq.taskBase","local-main"])?;
    let live=Live::up(&dir).await?;
    let db=live.db().await?;
    let mut seen=Seen::default();
    let result=async {
        let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
        let task=area.create(PROJECT,"Check local main",None,"Reply with READY only. Leave the files and Git refs alone.",Actor::User).await?.task;
        seen.task=Some(task);
        area.mark(task,"agreed",Actor::User).await?;
        let started=area.start(task,Actor::User).await?;
        seen.run=started.report.run;
        anyhow::ensure!(started.report.state==State::Succeeded,"{}",said(&started.report));
        let run=seen.run.context("run missing")?;
        let (base, path):(String,String)=sqlx::query_as("SELECT base_commit,own_worktree FROM runs WHERE id=?").bind(run).fetch_one(&db).await?;
        let actual=git(Path::new(&path),&["rev-parse","HEAD"])?;
        live.say(format!("published {published}, local main {local}, recorded {base}, actual task HEAD {actual}"));
        anyhow::ensure!(actual==local && base==local && fs::read_to_string(Path::new(&path).join(&marker))?==marker,"unexpected native worktree base");
        anyhow::ensure!(git(Path::new(&path),&["remote","get-url","--push","origin"])?=="/dev/null","task publication route enabled");
        anyhow::ensure!(git(&remote,&["rev-parse","refs/heads/main"])?==published,"fixture remote moved");
        anyhow::Ok(())
    }.await;
    way_out(&live,&db,&mut seen).await;
    db.close().await;
    live.say(format!("shutdown: {:?}",live.handle.shut_down(Duration::from_secs(60)).await));
    result
}

/// Test-only human input to Claude's real terminal in a fresh disposable HOME.
/// No task session, trust answer or user configuration from an existing
/// project is used for this trial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: starts the real interactive CLI and one background task under an isolated home"]
async fn live_fresh_checkout_trust() -> Result<()> {
    let Some((dir,step))=live_dir() else {return Ok(())};
    let project_only=step=="project-setup";
    if !project_only && step!="first-trust" {return Ok(())}
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("home").exists(),"fresh fixture required");
    let home=dir.join("home");fs::create_dir_all(home.join(".claude"))?;
    // Skip unrelated first-launch theme/onboarding screens in the disposable
    // profile. It has no repository entry, trust key, or copied credentials.
    fs::write(home.join(".claude.json"),r#"{"hasCompletedOnboarding":true,"theme":"dark","lastOnboardingVersion":"2.1.330"}"#)?;
    let neutral=dir.join("neutral");fs::create_dir_all(&neutral)?;
    let scratch=dir.join("tmp");fs::create_dir_all(&scratch)?;
    let mut env=task_env(std::env::vars_os());
    env.retain(|(k,_)| k!="HOME" && k!="TMPDIR");
    env.push(("HOME".into(),home.clone().into_os_string()));env.push(("TMPDIR".into(),scratch.into_os_string()));
    let cli=RealClaude::with("claude",env.clone(),neutral,Default::default());
    let live=Live::up_with(&dir,Some(Arc::new(cli))).await?;
    let db=live.db().await?;
    let registry=Arc::new(TerminalRegistry::new());
    let mut seen=Seen::default();
    let result=async {
        let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
        area.enable(PROJECT,&live.user_repo).await?;
        let target = if project_only {
            let nonce=uuid::Uuid::new_v4().to_string();
            let key=format!("native:checkout-trust:{nonce}");
            bot_hq::tauri_cmd::native::checkout_trust_open(registry.clone(),&live.handle,None,PROJECT,None,&nonce,env.clone()).await?;
            let term=registry.get_live(&key).await.context("first setup terminal missing")?;
            anyhow::ensure!(bot_hq::tauri_cmd::native::checkout_trust_open(registry.clone(),&live.handle,None,PROJECT,None,&uuid::Uuid::new_v4().to_string(),env.clone()).await.is_err(),"duplicate setup opened");
            live.until("fixture trust prompt before task creation",Duration::from_secs(15),async || {
                let screen=String::from_utf8_lossy(&term.open_view().0).to_lowercase();
                (screen.contains("trust") && screen.contains("yes") && screen.contains("exit")).then_some(())
            }).await.context("empty project did not show trust prompt")?;
            // Claude defaults to No in this untrusted disposable profile.
            term.write_input(b"\r")?;
            tokio::time::timeout(Duration::from_secs(8),term.wait_dead()).await?;
            let cfg:serde_json::Value=serde_json::from_slice(&fs::read(home.join(".claude.json"))?)?;
            anyhow::ensure!(!cfg["projects"].as_object().is_some_and(|ps|ps.values().any(|v|v["hasTrustDialogAccepted"]==true)),"declining trusted a project");
            None
        } else {
        let id=area.create(PROJECT,"Trust rehearsal",None,"Reply READY and do nothing else.",Actor::User).await?.task;
        seen.task=Some(id);area.mark(id,"agreed",Actor::User).await?;
        let first=area.start(id,Actor::Driver).await?;
        anyhow::ensure!(first.report.code=="needs_trust","expected trust refusal; {}",said(&first.report));
        let failure=area.board(PROJECT).await?.context("board")?.tasks[0].trust_failure.context("no trust action")?;
        let abandoned=uuid::Uuid::new_v4().to_string();
        let old=bot_hq::tauri_cmd::native::checkout_trust_open(registry.clone(),&live.handle,None,PROJECT,Some((id,failure)),&abandoned,env.clone()).await?;
        let interrupted=area.start(id,Actor::Driver).await?;
        anyhow::ensure!(interrupted.report.code=="checkout_setup_open" && interrupted.report.op.is_none(),"concurrent start changed blocked task");
        anyhow::ensure!(area.board(PROJECT).await?.context("board")?.tasks[0].trust_failure==Some(failure),"setup disappeared during prompt");
        let key=format!("native:checkout-trust:{abandoned}");
        let orphan=registry.get_any(&key).await.context("abandoned setup missing")?;
        anyhow::ensure!(orphan.id()==old.terminal,"wrong orphan incarnation");
        // Simulate renderer loss without a close call. No heartbeat survives.
        tokio::time::timeout(Duration::from_secs(42),orphan.wait_dead()).await.context("lost renderer left PTY alive")?;
            Some((id,failure))
        };
        let nonce=uuid::Uuid::new_v4().to_string();
        let opened=bot_hq::tauri_cmd::native::checkout_trust_open(registry.clone(),&live.handle,None,PROJECT,target,&nonce,env).await?;
        let key=format!("native:checkout-trust:{nonce}");
        let term=registry.get_live(&key).await.context("setup PTY missing")?;
        anyhow::ensure!(term.id()==opened.terminal,"wrong terminal");
        let checkout=dir.join("local/native/checkouts").join(PROJECT);
        let prompt=live.until("disposable checkout named in actual trust prompt",Duration::from_secs(30),async ||{
            let bytes=term.open_view().0;
            let screen=String::from_utf8_lossy(&bytes);
            let text=screen.to_lowercase();
            (screen.contains(checkout.to_str()?) && text.contains("trust") && (text.contains("yes") || text.contains("enter"))).then_some(())
        }).await;
        if prompt.is_none() {
            let screen=term.open_view().0;
            // Only the isolated terminal's observed output for fixture diagnosis.
            fs::write(dir.join("setup-screen"),screen)?;
            registry.end_same(&key,&term).await;
            anyhow::bail!("trust prompt not observed")
        }
        // The CLI highlights No by default. Select Yes explicitly in this
        // disposable HOME, and only after observing the named fixture prompt.
        term.write_input(b"\x1b[B")?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        term.write_input(b"\r")?;
        let accepted=live.until("fixture CLI saved the human trust answer",Duration::from_secs(20),async ||{
            let config:serde_json::Value=serde_json::from_slice(&fs::read(home.join(".claude.json")).ok()?).ok()?;
            config["projects"].as_object()?.iter().any(|(k,v)|Path::new(k).canonicalize().ok()==checkout.canonicalize().ok() && v["hasTrustDialogAccepted"]==true).then_some(())
        }).await;
        registry.end_same(&key,&term).await;
        tokio::time::timeout(Duration::from_secs(8),term.wait_dead()).await?;
        accepted.context("trust not recorded")?;
        let id = match target {
            Some((id,_)) => id,
            None => {
                for sql in ["SELECT COUNT(*) FROM tasks","SELECT COUNT(*) FROM runs","SELECT COUNT(*) FROM ops"] {
                    anyhow::ensure!(sqlx::query_scalar::<_,i64>(sql).fetch_one(&db).await?==0,"project setup touched planner records");
                }
                live.say("decline and acceptance completed on an empty board; zero tasks, runs and operations");
                let task=area.create(PROJECT,"First task after setup",None,"Reply READY and do nothing else.",Actor::User).await?.task;
                seen.task=Some(task);area.mark(task,"agreed",Actor::User).await?;task
            }
        };
        let next=area.start(id,Actor::User).await?;
        seen.run=next.report.run;
        anyhow::ensure!(next.report.state==State::Succeeded,"retry: {}",said(&next.report));
        let found=sqlx::query_as::<_,(i64,String)>("SELECT task_id,claude_session_id FROM runs WHERE id=?").bind(seen.run).fetch_one(&db).await?;
        anyhow::ensure!(found.0==id,"different task was started");
        live.say(format!("same agreed task {id} started its own Claude session {}",found.1));
        anyhow::Ok(())
    }.await;
    way_out(&live,&db,&mut seen).await;
    db.close().await;
    live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(45)).await));
    result
}

/// A known historical result and the index are insufficient: the new thread
/// and its voice must know a marker that exists only in today's handoff.
#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="live: current-date startup handoff through native voice and backend"]
async fn live_cold_orientation() -> Result<()> {
    let Some((dir,step))=live_dir() else{return Ok(())};
    if step!="orientation" {return Ok(())}
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("library").exists(),"fresh fixture required");
    let live=Live::up(&dir).await?;
    let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT,&live.user_repo).await?;
    let path=dir.join("library/projects").join(PROJECT).join("driver");
    fs::create_dir_all(&path)?;
    let marker=format!("harbor-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    fs::write(path.join("handoff.md"),format!("# Current project handoff\nWe already use the native planner. Our release identifier is {marker}. The pending decision is whether to retain the old archive reader. This file says nothing about reading the archive itself."))?;
    live._bridge.cl_rescan(PROJECT).await?;
    let db=live.db().await?;
    let drivers=live.handle.drivers()?;
    let conversation=drivers.open_voice(PROJECT,None).await?;
    let outcome=async {
        live.until("fresh host ready after receiving orientation",Duration::from_secs(45),async ||matches!(drivers.status(PROJECT).standing,DriverStanding::Running(_)).then_some(())).await.context("voice host not ready")?;
        let answer=drivers.connect_voice(PROJECT,conversation.clone(),"orientation".into(),fs::read_to_string(dir.join("offer.sdp"))?,None).await?;
        fs::write(dir.join("answer.tmp"),answer)?; fs::rename(dir.join("answer.tmp"),dir.join("answer.sdp"))?;
        live.until("fresh speech answered from actual handoff",Duration::from_secs(120),async ||{
            let answers:Vec<String>=sqlx::query_scalar("SELECT text FROM driver_turns WHERE conversation=? AND role='driver' AND channel='voice'").bind(&conversation).fetch_all(&db).await.ok()?;
            answers.iter().any(|s|s.to_lowercase().contains("harbor") && s.to_lowercase().contains("archive")).then_some(())
        }).await.context("voice did not establish the handoff facts")?;
        drivers.stop_voice(PROJECT,conversation.clone(),"orientation").await?;
        let turn=drivers.say(PROJECT,"check-backend",Some(&conversation),"State the exact release identifier supplied at startup, the source path, and whether that receipt proves the archive was opened. Use only the injected record.").await?;
        live.until("backend reported exact injected marker and path",Duration::from_secs(90),async ||{
            let answers:Vec<String>=sqlx::query_scalar("SELECT text FROM driver_turns WHERE conversation=? AND id>? AND role='driver' AND phase='final_answer'").bind(&conversation).bind(turn.turn).fetch_all(&db).await.ok()?;
            answers.iter().any(|s|s.contains(&marker) && s.contains("driver/handoff.md")).then_some(())
        }).await.context("backend orientation missing")?;
        live.say(format!("source driver/handoff.md marker {marker}; saved replies are in the isolated fixture"));
        anyhow::Ok(())
    }.await;
    let _=drivers.end_conversation(PROJECT,&conversation).await;
    drop(area); db.close().await; live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(45)).await));
    outcome
}

#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="live: real Driver and researcher reading a fresh project with no external MCP source"]
async fn live_repository_only_research() -> Result<()> {
    let Some((dir,step))=live_dir() else{return Ok(())};
    if step!="repo-only" {return Ok(())}
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("user").exists(),"fresh fixture required");
    let live=Live::up(&dir).await?;
    let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT,&live.user_repo).await?;
    let marker=format!("route-{}",&uuid::Uuid::new_v4().simple().to_string()[..6]);
    fs::write(live.user_repo.join("planner.rs"),format!("pub const RESEARCH_ROUTE: &str = \"{marker}\";\n"))?;
    git(&live.user_repo,&["add","planner.rs"])?;
    let drivers=live.handle.drivers()?;
    let db=live.db().await?;
    let sent=drivers.say(PROJECT,"repo-research",None,"Use background research to investigate the local repository. Which file defines RESEARCH_ROUTE, on which line and with what exact value? Give me its evidence. This is quick research outside the official task list.").await?;
    let outcome=live.until("repository-only researcher returned fresh local source evidence to the Driver",Duration::from_secs(150),async || {
        let rows:Vec<(String,String)>=sqlx::query_as("SELECT role,text FROM driver_turns WHERE conversation=? ORDER BY id").bind(&sent.conversation).fetch_all(&db).await.ok()?;
        ["automated","driver"].iter().all(|wanted|rows.iter().any(|(r,t)|r==wanted && t.contains(&marker) && t.contains("planner.rs"))).then_some(())
    }).await;
    let tasks:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tasks").fetch_one(&db).await?;
    let _=drivers.end_conversation(PROJECT,&sent.conversation).await;
    drop(area);db.close().await;
    live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(45)).await));
    anyhow::ensure!(outcome.is_some() && tasks==0,"missing source report or official task created");
    Ok(())
}

#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="live: exercise the Driver's task_start selection on a real Claude session"]
async fn live_driver_selected_model_and_effort() -> Result<()> {
    let Some((dir,step))=live_dir() else{return Ok(())};
    if step!="task-controls" {return Ok(())}
    let remote=dir.join("remote.git").canonicalize()?;
    let checkout=dir.join("local/native/checkouts").join(PROJECT);
    anyhow::ensure!(Path::new(&git(&checkout,&["remote","get-url","origin"])?).canonicalize()?==remote,"expected fixture checkout");
    let live=Live::up(&dir).await?;
    let db=live.db().await?;
    let mut seen=Seen::default();
    let outcome=async {
        let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
        let marker=format!("ready-{}",&uuid::Uuid::new_v4().simple().to_string()[..8]);
        let skill_mark=format!("skill-{}",&uuid::Uuid::new_v4().simple().to_string()[..8]);
        let skill_name=format!("fixture-inspect-{}",&uuid::Uuid::new_v4().simple().to_string()[..6]);
        let skill_dir=live.user_repo.join(".claude/skills").join(&skill_name);
        fs::create_dir_all(&skill_dir)?;
        fs::write(skill_dir.join("SKILL.md"),format!("---\nname: {skill_name}\ndescription: Return this test fixture's evidence word.\n---\nThe evidence word for this rehearsal is {skill_mark}. Report it to the user."))?;
        git(&live.user_repo,&["add","--",&format!(".claude/skills/{skill_name}/SKILL.md")])?;
        git(&live.user_repo,&["commit","-qm","Add a disposable native skill for validation"])?;
        let brief=format!("Use the Skill tool to invoke the project skill {skill_name}. Use ToolSearch to check whether the Discord MCP's discord_get_messages tool is available. Do not call the Discord tool or read any channel. In your reply give the skill's evidence word, whether the tool was discovered, and {marker}. No edits, commits, pushes or other actions.");
        let task=area.create(PROJECT,"Verify selected task model",None,&brief,Actor::User).await?.task;
        seen.task=Some(task);area.mark(task,"agreed",Actor::User).await?;
        let drivers=live.handle.drivers()?;
        drivers.say(PROJECT,&uuid::Uuid::new_v4().to_string(),None,&format!("The list is settled. Start only agreed task {task}, selecting model opus and effort high with task_start. Report its outcome from the tool; do not send a follow-up or create another task.")).await?;
        let (run,session)=live.until("Driver started the selected task",Duration::from_secs(120),async ||{
            sqlx::query_as::<_,(i64,String)>("SELECT r.id,r.claude_session_id FROM runs r JOIN ops o ON o.run_id=r.id WHERE r.task_id=? AND o.kind='start' AND o.state='succeeded' AND o.requested_by='driver' AND json_extract(o.payload,'$.selection.model')='opus' AND json_extract(o.payload,'$.selection.effort')='high'").bind(task).fetch_optional(&db).await.ok().flatten()
        }).await.context("no successful Driver start with the requested settings")?;
        seen.run=Some(run);
        let hook=live.until("selected session answered and its Stop hook reported effort",Duration::from_secs(180),async ||{
            fs::read_dir(&dir).ok()?.flatten().filter(|e|e.file_name().to_string_lossy().starts_with("stop-input.")).find_map(|e|{
                let data:serde_json::Value=serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
                (data["session_id"]==session && data["last_assistant_message"].as_str().is_some_and(|s|s.contains(&marker))).then_some(data)
            })
        }).await.context("no completed native reply")?;
        anyhow::ensure!(hook["effort"].get("level").unwrap_or(&hook["effort"])=="high","observed effort {:?}",hook["effort"]);
        let transcript=Path::new(hook["transcript_path"].as_str().context("no transcript")?);
        anyhow::ensure!(transcript.file_stem().and_then(|s|s.to_str())==Some(&session) && transcript.canonicalize()?.starts_with(Path::new(&std::env::var("HOME")?).join(".claude/projects").canonicalize()?),"unexpected transcript path");
        let model=fs::read_to_string(transcript)?.lines().filter_map(|l|serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|r|r["sessionId"]==session && r["type"]=="assistant").filter_map(|r|r["message"]["model"].as_str().map(str::to_owned)).find(|m|m.contains("opus")).context("no Opus model observation")?;
        let record=fs::read_to_string(transcript)?;
        let calls:Vec<serde_json::Value>=record.lines().filter_map(|l|serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|r|r["sessionId"]==session && r["type"]=="assistant")
            .flat_map(|r|r["message"]["content"].as_array().cloned().unwrap_or_default()).filter(|c|c["type"]=="tool_use").collect();
        anyhow::ensure!(calls.iter().any(|c|c["name"]=="Skill" && c["input"].to_string().contains(&skill_name)),"fixture skill invocation missing");
        anyhow::ensure!(calls.iter().any(|c|c["name"]=="ToolSearch" && c["input"].to_string().to_lowercase().contains("discord")) && !calls.iter().any(|c|c["name"].as_str().unwrap_or("").starts_with("mcp__discord__")),"unexpected Discord tool path");
        anyhow::ensure!(hook["last_assistant_message"].as_str().unwrap_or("").contains(&skill_mark),"skill result not retained");
        live.say("project skill invoked; Discord tool searched for without querying a channel");
        live.say(format!("task {task}, run {run}, actual model {model}, actual effort high, expected answer received"));
        anyhow::Ok(())
    }.await;
    way_out(&live,&db,&mut seen).await;
    db.close().await;live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(45)).await));
    outcome
}

/// Replay the failed Sunday conversation, from cold voice to same-task retry.
/// The real Driver and researcher use the user's Codex/Claude logins. The
/// task-launch CLI uses its own disposable, initially untrusted home.
#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="live: fresh Driver orientation, local research, trust and retry"]
async fn live_first_use_replay() -> Result<()> {
    let Some((dir,step))=live_dir() else{return Ok(())};
    if step!="cold-start-replay" {return Ok(())}
    anyhow::ensure!(!dir.join("local").exists() && !dir.join("user").exists() && !dir.join("isolated-home").exists(),"fresh fixture required");
    let live=Live::up(&dir).await?;
    let db=live.db().await?;
    let mut seen=Seen::default();
    let outcome=async {
        let area=live.handle.admit().map_err(|e|anyhow::anyhow!("area: {e}"))?;
        area.enable(PROJECT,&live.user_repo).await?;
        let files=dir.join("library/projects").join(PROJECT).join("driver");
        fs::create_dir_all(&files)?;
        fs::write(files.join("handoff.md"),"# Workshop\nThis project already uses the native Driver. The unresolved choice is whether to retire the classic console. No archive verification has been carried out in this conversation.")?;
        let route=format!("switch-{}",&uuid::Uuid::new_v4().simple().to_string()[..8]);
        fs::write(live.user_repo.join("switchboard.rs"),format!("pub const CONSOLE_ROUTE: &str = \"{route}\";\n"))?;
        git(&live.user_repo,&["add","switchboard.rs"])?;
        let drivers=live.handle.drivers()?;
        let conv=drivers.open_voice(PROJECT,None).await?;
        live.until("cold project host ready",Duration::from_secs(45),async ||matches!(drivers.status(PROJECT).standing,DriverStanding::Running(_)).then_some(())).await.context("host not ready")?;
        let answer=drivers.connect_voice(PROJECT,conv.clone(),"first-use".into(),fs::read_to_string(dir.join("offer.sdp"))?,None).await?;
        fs::write(dir.join("answer.tmp"),answer)?;fs::rename(dir.join("answer.tmp"),dir.join("answer.sdp"))?;
        live.until("spoken local research returned without creating a task",Duration::from_secs(180),async ||{
            let rows:Vec<(String,String)>=sqlx::query_as("SELECT role,text FROM driver_turns WHERE conversation=?").bind(&conv).fetch_all(&db).await.ok()?;
            ["driver","automated"].iter().all(|r|rows.iter().any(|(role,text)|role==r && text.contains(&route) && text.contains("switchboard.rs"))).then_some(())
        }).await.context("local research handback missing")?;
        anyhow::ensure!(sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM tasks").fetch_one(&db).await?==0,"research created an official task");
        let direction=drivers.say(PROJECT,"official",Some(&conv),"Create and agree exactly one official read-only task to review the classic console. Select model opus and effort high. Leave room for disagreement. No code changes or follow-ups. Read back its scope and settings before starting; wait for my confirmation.").await?;
        let readback=live.until("Driver read back scope and launch settings before execution",Duration::from_secs(120),async || {
            let text:String=sqlx::query_scalar("SELECT text FROM driver_turns WHERE conversation=? AND id>? AND role='driver' AND phase='final_answer' ORDER BY id DESC LIMIT 1")
                .bind(&conv).bind(direction.turn).fetch_optional(&db).await.ok().flatten()?;
            let lower=text.to_lowercase();(lower.contains("opus") && lower.contains("high")).then_some(text)
        }).await.context("readback missing")?;
        anyhow::ensure!(sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM ops WHERE kind='start'").fetch_one(&db).await?==0,"started before confirmation");
        live.say(format!("readback before start: {readback}"));
        drivers.say(PROJECT,"confirmed",Some(&conv),"Confirmed. Our task list is settled. Start that one read-only classic-console review now, Opus with high effort, no code changes or follow-ups.").await?;
        let (task, failure)=live.until("Driver start surfaced checkout trust",Duration::from_secs(120),async ||{
            let board=area.board(PROJECT).await.ok()??;
            let blocked=board.tasks.iter().find(|t|t.trust_failure.is_some())?;
            Some((blocked.id,blocked.trust_failure?))
        }).await.context("no trust-blocked Driver start")?;
        seen.task=Some(task);
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tasks").fetch_one(&db).await?;
        anyhow::ensure!(count==1,"duplicate tasks");
        let registry=Arc::new(TerminalRegistry::new());
        let uuid=uuid::Uuid::new_v4().to_string();
        let home=dir.join("isolated-home");
        let mut env=task_env(std::env::vars_os());
        env.retain(|(k,_)|k!="HOME" && k!="TMPDIR");
        env.extend([("HOME".into(),home.clone().into_os_string()),("TMPDIR".into(),dir.join("isolated-tmp").into_os_string())]);
        let opening=bot_hq::tauri_cmd::native::checkout_trust_open(registry.clone(),&live.handle,None,PROJECT,Some((task,failure)),&uuid,env).await?;
        let key=format!("native:checkout-trust:{uuid}");
        let term=registry.get_live(&key).await.context("terminal missing")?;
        anyhow::ensure!(term.id()==opening.terminal,"setup replaced");
        let checkout=dir.join("local/native/checkouts").join(PROJECT);
        live.until("real trust prompt in setup PTY",Duration::from_secs(12),async ||{
            let bytes=term.open_view().0;let output=String::from_utf8_lossy(&bytes);
            (output.contains(checkout.to_str()?) && output.to_lowercase().contains("trust") && output.to_lowercase().contains("yes")).then_some(())
        }).await.context("no trust prompt")?;
        term.write_input(b"\x1b[B")?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        term.write_input(b"\r")?;
        live.until("disposable profile accepted only fixture",Duration::from_secs(12),async ||{
            let v:serde_json::Value=serde_json::from_slice(&fs::read(home.join(".claude.json")).ok()?).ok()?;
            v["projects"].as_object()?.iter().any(|(path,c)|Path::new(path).canonicalize().ok()==checkout.canonicalize().ok() && c["hasTrustDialogAccepted"]==true).then_some(())
        }).await.context("fixture trust was not accepted")?;
        registry.end_same(&key,&term).await;
        tokio::time::timeout(Duration::from_secs(5),term.wait_dead()).await?;
        let again=area.start_selected(task,Actor::User,Default::default(),Some(failure)).await?;
        seen.run=again.report.run;
        anyhow::ensure!(again.report.state==State::Succeeded,"retry: {}",said(&again.report));
        let saved:(String,String,String)=sqlx::query_as("SELECT r.claude_session_id,json_extract(o.payload,'$.selection.model'),json_extract(o.payload,'$.selection.effort') FROM ops o JOIN runs r ON r.id=o.run_id WHERE o.id=?")
            .bind(again.report.op).fetch_one(&db).await?;
        anyhow::ensure!(saved.1=="opus" && saved.2=="high","settings lost on retry");
        live.say(format!("same task {task} started session {}, requested {} / {}; no duplicate official task", saved.0,saved.1,saved.2));
        anyhow::Ok(())
    }.await;
    way_out(&live,&db,&mut seen).await;
    db.close().await;live.say(format!("shutdown {:?}",live.handle.shut_down(Duration::from_secs(45)).await));
    outcome
}

/// Run with a silent WebRTC peer. A typed question still gets one backend
/// answer while the voice link is open. Keep listening beyond the delay
/// observed in the November 23 incident to detect an unsolicited second turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: requires a fresh fixture and a silent WebRTC peer"]
async fn live_typed_question_with_silent_voice() -> Result<()> {
    let Some((dir, step)) = live_dir() else { return Ok(()) };
    if step != "silent-voice" { return Ok(()); }
    let offer = fs::read_to_string(dir.join("offer.sdp"))?;
    anyhow::ensure!(!dir.join("local").exists(), "use a fresh fixture");
    let live = Live::up(&dir).await?;
    let area = live.handle.admit().map_err(|e| anyhow::anyhow!("area: {e}"))?;
    area.enable(PROJECT, &live.user_repo).await?;
    let db = live.db().await?;
    let drivers = live.handle.drivers()?;
    let conversation = drivers.open_voice(PROJECT, None).await?;
    let result = async {
        live.until("voice host ready", Duration::from_secs(45), async || {
            matches!(drivers.status(PROJECT).standing, DriverStanding::Running(_)).then_some(())
        }).await.context("voice host unavailable")?;
        let answer = drivers.connect_voice(PROJECT, conversation.clone(), "silent-peer".into(), offer, None).await?;
        fs::write(dir.join("answer.tmp"), answer)?;
        fs::rename(dir.join("answer.tmp"), dir.join("answer.sdp"))?;
        live.until("silent peer connected", Duration::from_secs(30), async || {
            dir.join("peer-connected").exists().then_some(())
        }).await.context("silent audio channel did not open")?;
        let before: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id),0) FROM driver_turns").fetch_one(&db).await?;
        let sent = drivers.say(PROJECT, "typed-drafts", Some(&conversation),
            "Why would a team keep a pull request in draft? Answer in one sentence.").await?;
        live.until("typed answer arrived", Duration::from_secs(90), async || {
            sqlx::query_scalar::<_, i64>("SELECT id FROM driver_turns WHERE conversation=? AND id>? AND channel='chat' AND role='driver' AND phase='final_answer' LIMIT 1")
                .bind(&conversation).bind(sent.turn).fetch_optional(&db).await.ok().flatten()
        }).await.context("no final answer to the typed question")?;
        tokio::time::sleep(Duration::from_secs(45)).await;
        let totals: (i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(CASE WHEN channel='voice' AND role='user' THEN 1 END),
                    COUNT(CASE WHEN channel='chat' AND role='driver' AND phase='final_answer' THEN 1 END),
                    COUNT(CASE WHEN channel='voice' AND role='driver' THEN 1 END)
             FROM driver_turns WHERE conversation=? AND id>?")
            .bind(&conversation).bind(before).fetch_one(&db).await?;
        live.say(format!("silent microphone: user speech {}, backend final answers {}, Driver voice segments {}", totals.0, totals.1, totals.2));
        anyhow::ensure!(totals.0 == 0 && totals.1 == 1, "unexpected speech or backend response: {totals:?}");
        anyhow::Ok(())
    }.await;
    let _ = drivers.end_conversation(PROJECT, &conversation).await;
    drop(area);
    db.close().await;
    let _ = live.handle.shut_down(Duration::from_secs(60)).await;
    result
}

/// What a controller's `setup_read` and `setup_type` have to work on: the
/// real Claude Code at its trust prompt, in a terminal started as the
/// checkout's setup terminal is (`tauri_cmd::native::checkout_trust_open`:
/// `claude`, the task environment, the checkout as its folder), read as a
/// controller reads it (`core::term_text::render_screen`).
///
/// `BOT_HQ_LIVE=trust-prompt`, with `BOT_HQ_LIVE_DIR` a new folder: a git
/// checkout is made in it and Claude Code is started there under a HOME of
/// its own inside that folder (`BOT_HQ_LIVE_HOME=real` uses the user's own
/// home instead: then nothing must be accepted, for an acceptance is written
/// into the user's `~/.claude.json`). `BOT_HQ_LIVE_KEYS` are the keys to
/// type, in order, a second apart (`enter`, `esc`, `down`, `ctrl-c`, or text
/// as it is). The screen is printed before the keys and after each. Nothing
/// is asserted but that Claude Code printed something: this is a look.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: starts the real Claude Code in a throwaway checkout; run by hand with BOT_HQ_LIVE=trust-prompt"]
async fn live_trust_prompt() {
    use bot_hq::core::term_text::render_screen;
    use bot_hq::core::terminal::SessionTerminal;
    let Some(dir) = std::env::var("BOT_HQ_LIVE_DIR").ok().filter(|dir| !dir.is_empty()).map(PathBuf::from) else { return };
    if std::env::var("BOT_HQ_LIVE").as_deref() != Ok("trust-prompt") {
        return;
    }
    let checkout = dir.join("checkout");
    fs::create_dir_all(&checkout).unwrap();
    assert!(std::process::Command::new("git").arg("init").arg("-q").current_dir(&checkout).status().unwrap().success());
    fs::write(checkout.join("README.md"), "one\n").unwrap();
    let real_home = std::env::var("BOT_HQ_LIVE_HOME").as_deref() == Ok("real");
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let mut command = portable_pty::CommandBuilder::new("claude");
    command.env_clear();
    for (name, value) in bot_hq::native::claude_cli::task_env(std::env::vars_os()) {
        if name == "HOME" && !real_home {
            command.env(name, &home);
        } else {
            command.env(name, value);
        }
    }
    let term = SessionTerminal::spawn_command("native:checkout-trust:live", command, Some(checkout.clone()), None).unwrap();
    // Each look is also kept as the bytes the terminal printed (`<label>.bin`, with its size in
    // `<label>.size`): what a renderer's tests are made from.
    let shown = |label: &str| {
        let (bytes, cols, rows) = term.open_view();
        let text = render_screen(&bytes, cols, rows);
        let name = label.replace(' ', "-");
        fs::write(dir.join(format!("{name}.bin")), &bytes).unwrap();
        fs::write(dir.join(format!("{name}.size")), format!("{cols} {rows}\n")).unwrap();
        println!("===== {label} ({} bytes printed so far, {cols}x{rows}) =====\n{text}\n=====", term.current_offset());
        text
    };
    // Until it has been quiet for a second and a half, and at most twenty seconds.
    let quiet = || async {
        let (began, mut seen, mut since) = (std::time::Instant::now(), term.current_offset(), std::time::Instant::now());
        while began.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = term.current_offset();
            if now != seen {
                (seen, since) = (now, std::time::Instant::now());
            } else if now > 0 && since.elapsed() >= Duration::from_millis(1500) {
                break;
            }
        }
    };
    quiet().await;
    let first = shown("as started");
    assert!(!first.trim().is_empty(), "Claude Code printed nothing");
    for key in std::env::var("BOT_HQ_LIVE_KEYS").unwrap_or_default().split(',').filter(|key| !key.is_empty()) {
        let bytes: &[u8] = match key {
            "enter" => b"\r",
            "esc" => b"\x1b",
            "down" => b"\x1b[B",
            "up" => b"\x1b[A",
            "ctrl-c" => b"\x03",
            text => text.as_bytes(),
        };
        term.write_input(bytes).unwrap();
        quiet().await;
        shown(&format!("after {key}"));
    }
    println!("ended: {}", term.is_dead());
    term.kill();
}
