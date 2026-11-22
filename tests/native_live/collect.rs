//! Isolated collecting trial. Pause the first successful report response so the
//! second task can end during a known live Driver turn. The response itself,
//! the processes, the hooks and the delivery records all come from production code.
use super::*;
use bot_hq::native::driver::{
    host::{ToolAnswer, ToolCall, Tools, Wires},
    keep::World,
    memory::{Digest, HandedOver, Startup, Turn},
};
use std::sync::Mutex;
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct Reports {
    // Task, run, Codex turn, report text from the real tool.
    reads: Mutex<Vec<(i64, i64, String, String)>>,
    release: Notify,
    timed_out: std::sync::atomic::AtomicBool,
}

pub(super) struct Observed {
    pub(super) inner: Arc<dyn World>,
    pub(super) trial: Arc<Reports>,
}

impl World for Observed {
    fn startup<'a>(&'a self, project: &'a str) -> BoxFuture<'a, Startup> {
        self.inner.startup(project)
    }
    fn user_repo<'a>(&'a self, project: &'a str) -> BoxFuture<'a, Result<Option<PathBuf>>> {
        self.inner.user_repo(project)
    }
    fn tools(&self, project: &str, repo: &Path) -> Arc<dyn Tools> {
        Arc::new(ObservedTools {
            inner: self.inner.tools(project, repo),
            trial: self.trial.clone(),
        })
    }
    fn digest<'a>(
        &'a self,
        project: &'a str,
        earlier: Result<Vec<Turn>, String>,
        at: &'a str,
        generation: u64,
        ended: Option<&'a HandedOver>,
    ) -> BoxFuture<'a, Digest> {
        self.inner.digest(project, earlier, at, generation, ended)
    }
    fn launch(&self, repo: &Path) -> Result<Wires> {
        self.inner.launch(repo)
    }
}

struct ObservedTools {
    inner: Arc<dyn Tools>,
    trial: Arc<Reports>,
}

impl Tools for ObservedTools {
    fn specs(&self) -> serde_json::Value {
        self.inner.specs()
    }

    fn call<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolAnswer> {
        Box::pin(async move {
            let answer = self.inner.call(call).await;
            if call.tool == "task_report" && answer.success {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&answer.text) {
                    if let (Some(task), Some(run), Some(text), Some(turn)) = (
                        value["task"].as_i64(),
                        value["run"].as_i64(),
                        value["text"].as_str(),
                        call.turn_id.clone(),
                    ) {
                        let first = {
                            let mut reads = self.trial.reads.lock().unwrap();
                            reads.push((task, run, turn, text.to_string()));
                            reads.len() == 1
                        };
                        if first {
                            if tokio::time::timeout(
                                Duration::from_secs(300),
                                self.trial.release.notified(),
                            )
                            .await
                            .is_err()
                            {
                                self.trial
                                    .timed_out
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                    }
                }
            }
            answer
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: two Claude Code tasks and one Codex Driver in an isolated fixture"]
async fn live_collect() {
    let Some((dir, step)) = live_dir() else {
        return;
    };
    if step != "collect" {
        return;
    }
    let checkout = dir.join("local/native/checkouts").join(PROJECT);
    let remote = dir
        .join("remote.git")
        .canonicalize()
        .expect("enable the isolated fixture");
    assert_eq!(
        Path::new(&git(&checkout, &["remote", "get-url", "origin"]).unwrap())
            .canonicalize()
            .unwrap(),
        remote
    );
    let reports = Arc::new(Reports::default());
    let live = Live::configured(&dir, None, Some(reports.clone()), false)
        .await
        .unwrap();
    let db = live.db().await.unwrap();
    let mut tasks = [Seen::default(), Seen::default()];
    let outcome = std::panic::AssertUnwindSafe(collect(&live, &db, &reports, &mut tasks))
        .catch_unwind()
        .await;
    reports.release.notify_one();
    for seen in &mut tasks {
        way_out(&live, &db, seen).await;
    }
    for seen in &tasks {
        for (step, ok, detail) in &seen.looked_for {
            live.say(format!(
                "cleanup task {:?}, run {:?}, {step}: observed={ok}, {detail}",
                seen.task, seen.run
            ));
        }
    }
    db.close().await;
    live.say(format!(
        "area shutdown: {:?}",
        live.handle.shut_down(Duration::from_secs(60)).await
    ));
    outcome.expect("trial panicked").expect("collecting trial");
    assert!(
        tasks
            .iter()
            .all(|seen| seen.looked_for.iter().all(|(_, ok, _)| *ok)),
        "cleanup observations incomplete"
    );
}

async fn collect(
    live: &Live,
    db: &sqlx::SqlitePool,
    reports: &Reports,
    tasks: &mut [Seen; 2],
) -> Result<()> {
    let area = live
        .handle
        .admit()
        .map_err(|e| anyhow::anyhow!("area: {e}"))?;
    let drivers = live.handle.drivers()?;
    let wait = Duration::from_secs(180);
    let (checkout, user_repo, remote): (String, String, String) = sqlx::query_as(
        "SELECT checkout_path,user_repo,remote_url FROM projects_native WHERE project=?",
    )
    .bind(PROJECT)
    .fetch_one(db)
    .await?;
    let expected = live
        .dir
        .join("local/native/checkouts")
        .join(PROJECT)
        .canonicalize()?;
    anyhow::ensure!(
        Path::new(&checkout).canonicalize()? == expected
            && Path::new(&user_repo).canonicalize()? == live.user_repo.canonicalize()?
            && Path::new(&remote).canonicalize()? == live.dir.join("remote.git").canonicalize()?,
        "unexpected fixture project"
    );
    let earlier: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM tasks) + (SELECT COUNT(*) FROM driver_turns)",
    )
    .fetch_one(db)
    .await?;
    anyhow::ensure!(
        earlier == 0,
        "use a fresh enabled fixture; earlier work is present"
    );
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    let mut busy = None;
    for (index, seen) in tasks.iter_mut().enumerate() {
        let brief = "Create REPORT.md at your worktree root. Put a fresh UUID in it as its only line. Commit this file and push only your own branch to this fixture's local remote. End with just 'ready'.";
        let task = area
            .create(
                PROJECT,
                &format!("Collect report {}", index + 1),
                None,
                brief,
                Actor::User,
            )
            .await?
            .task;
        seen.task = Some(task);
        area.mark(task, "agreed", Actor::User).await?;
        let start = area.start(task, Actor::User).await?;
        seen.run = start.report.run;
        anyhow::ensure!(
            start.report.state == State::Succeeded,
            "start: {}",
            said(&start.report)
        );
        let run = seen.run.context("run id")?;
        let (path, name, session): (String, String, String) =
            sqlx::query_as("SELECT own_worktree,name_tag,claude_session_id FROM runs WHERE id=?")
                .bind(run)
                .fetch_one(db)
                .await?;
        let expected = live
            .dir
            .join("local/native/checkouts")
            .join(PROJECT)
            .join(".claude/worktrees")
            .join(&name);
        anyhow::ensure!(
            Path::new(&path).canonicalize()? == expected.canonicalize()? && !paths.contains(&path),
            "unexpected placement {path}"
        );
        live.say(format!(
            "owned worktree {task}/{run}: {path} session {session}"
        ));
        ids.push((task, run, session));
        paths.push(path);
        if index == 1 {
            let listed = registry::read(&live.cli.agents().await).context("unreadable registry")?;
            for ((_, _, sid), path) in ids.iter().zip(&paths) {
                let cwd = registry::row_of(&listed, sid)
                    .and_then(|r| r.cwd.as_deref())
                    .context("missing session cwd")?;
                anyhow::ensure!(
                    registry::sight(Some(&listed), sid).is_alive()
                        && Path::new(cwd).canonicalize()? == Path::new(path).canonicalize()?,
                    "both sessions must be live in their own worktrees"
                );
            }
            live.say("two live sessions observed together in their recorded worktrees");
        }
        live.until("task's hook counted", wait, async || {
            sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id=?")
                .bind(run)
                .fetch_one(db)
                .await
                .ok()
                .filter(|n| *n == 1)
        })
        .await
        .context("missing count")?;
        if index == 0 {
            let text = format!("Call task_report for task {task} and run {run}. Reply with its UUID. On later task end notifications, read each newly finished task's report with task_report and give the UUIDs. Keep tasks running and send no follow-ups.");
            drivers
                .say(PROJECT, &uuid::Uuid::new_v4().to_string(), None, &text)
                .await?;
            busy = live
                .until(
                    "first real report response held inside a running turn",
                    wait,
                    async || {
                        let turn = drivers.status(PROJECT).turn?;
                        reports
                            .reads
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|r| r.0 == task && r.1 == run && r.2 == turn.id)
                            .then_some(turn.id)
                    },
                )
                .await;
            anyhow::ensure!(
                busy.is_some(),
                "no live Driver turn waiting for first report"
            );
        } else {
            anyhow::ensure!(
                drivers.status(PROJECT).turn.map(|turn| turn.id) == busy,
                "busy turn ended before hook"
            );
            let told: i64 = sqlx::query_scalar("SELECT told_turn_ends FROM runs WHERE id=?")
                .bind(run)
                .fetch_one(db)
                .await?;
            anyhow::ensure!(told == 0, "second count already retired");
            anyhow::ensure!(
                !reports.timed_out.load(std::sync::atomic::Ordering::SeqCst),
                "first response already timed out"
            );
            reports.release.notify_one();
            let (row, carries, delivered_turn) = live.until("deferred notification submitted for the second run", wait, async || {
                let rows: Vec<(i64,String,String)> = sqlx::query_as("SELECT id,carries,turn_id FROM driver_turns WHERE role='automated' AND delivery='submitted' AND request GLOB 'turn-ends-*' AND carries IS NOT NULL AND turn_id IS NOT NULL").fetch_all(db).await.ok()?;
                rows.into_iter().find(|(_, v, turn)| Some(turn.as_str()) != busy.as_deref() && serde_json::from_str::<Vec<(i64,i64)>>(v).is_ok_and(|pairs| pairs.contains(&(run,1))))
            }).await.context("missing deferred delivery")?;
            live.say(format!(
                "kind=deferred submitted row {row}, carries {carries}, delivery turn {delivered_turn}, earlier busy turn {busy:?}"
            ));
        }
    }
    live.until("both reports read and answered", wait, async || {
        let reads = reports.reads.lock().unwrap().clone();
        let answers: Vec<String> = sqlx::query_scalar("SELECT text FROM driver_turns WHERE role='driver' AND (phase IS NULL OR phase='final_answer')").fetch_all(db).await.ok()?;
        ids.iter().all(|(t,r,_)| reads.iter().any(|(task,run,_,text)| task == t && run == r && uuid::Uuid::parse_str(text.trim()).is_ok() && answers.iter().any(|a| a.contains(text.trim())))).then_some(())
    }).await.context("missing report or final answer")?;
    for (task, run, turn, text) in reports.reads.lock().unwrap().iter() {
        live.say(format!(
            "task_report {task}/{run}, Codex turn {turn}, returned UUID {}",
            uuid::Uuid::parse_str(text.trim())?
        ));
    }
    let (task, run, session) = &ids[0];
    let (tag, _) = area
        .follow_up(
            *task,
            Some(*run),
            "Reply with just awake. Leave your report as it is.",
            Actor::User,
        )
        .await?;
    live.until("same session accepted wake", wait, async || {
        sqlx::query_scalar::<_,i64>("SELECT f.id FROM follow_ups f JOIN runs r ON r.id=f.run_id WHERE f.tag=? AND f.run_id=? AND f.claim_route='resume' AND f.state='accepted' AND r.claude_session_id=?")
            .bind(&tag).bind(run).bind(session).fetch_optional(db).await.ok().flatten()
    }).await.context("same-session wake receipt missing")?;
    Ok(())
}

/// Finish a collecting trial interrupted after report collection. Accept only the
/// two recorded session IDs and the single original follow-up in its own fixture.
/// The production watcher resumes the durable queue; the trial creates no message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: resume the collecting fixture's original wake and cleanup"]
async fn finish_collect_wake() -> Result<()> {
    let Some((dir, step)) = live_dir() else {
        return Ok(());
    };
    if step != "collect-finish" {
        return Ok(());
    }
    let expected = std::env::var("BOT_HQ_LIVE_SESSIONS")?;
    let file = NativeDb::file_under(&dir.join("local"));
    let db = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=ro", file.display())).await?;
    let rows: Vec<(i64, i64, String, String, String)> = sqlx::query_as("SELECT r.task_id,r.id,r.claude_session_id,t.title,t.project FROM runs r JOIN tasks t ON t.id=r.task_id ORDER BY r.id").fetch_all(&db).await?;
    anyhow::ensure!(
        rows.len() == 2
            && rows
                .iter()
                .map(|r| r.2.as_str())
                .collect::<Vec<_>>()
                .join(",")
                == expected,
        "fixture run IDs differ"
    );
    for (index, row) in rows.iter().enumerate() {
        anyhow::ensure!(
            row.3 == format!("Collect report {}", index + 1)
                && row.4 == PROJECT
                && uuid::Uuid::parse_str(&row.2).is_ok(),
            "unexpected fixture task"
        );
    }
    let checkout = dir.join("local/native/checkouts").join(PROJECT);
    let remote = dir.join("remote.git").canonicalize()?;
    let projects: Vec<(String, String, String)> =
        sqlx::query_as("SELECT checkout_path,user_repo,remote_url FROM projects_native")
            .fetch_all(&db)
            .await?;
    anyhow::ensure!(
        projects.len() == 1
            && Path::new(&projects[0].0).canonicalize()? == checkout.canonicalize()?
            && Path::new(&projects[0].1).canonicalize()? == dir.join("user").canonicalize()?
            && Path::new(&projects[0].2).canonicalize()? == remote
            && Path::new(&git(&checkout, &["remote", "get-url", "origin"])?).canonicalize()?
                == remote,
        "unexpected fixture paths"
    );
    let messages: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT tag,run_id,text FROM follow_ups")
            .fetch_all(&db)
            .await?;
    anyhow::ensure!(
        messages.len() == 1
            && messages[0].1 == rows[0].1
            && messages[0].2 == "Reply with just awake. Leave your report as it is.",
        "unexpected fixture queue"
    );
    let live = Live::up(&dir).await?;
    let accepted = live.until("original message accepted after same-session wake", Duration::from_secs(180), async || {
        sqlx::query_scalar::<_,String>("SELECT f.tag FROM follow_ups f JOIN runs r ON r.id=f.run_id WHERE f.tag=? AND f.claim_route='resume' AND f.state='accepted' AND r.claude_session_id=?")
            .bind(&messages[0].0).bind(&rows[0].2).fetch_optional(&db).await.ok().flatten()
    }).await;
    live.say(format!("wake receipt {accepted:?} for {}", rows[0].2));
    let mut clean = true;
    for (task, run, _, _, _) in rows {
        let mut seen = Seen {
            task: Some(task),
            run: Some(run),
            ..Seen::default()
        };
        way_out(&live, &db, &mut seen).await;
        for (step, ok, detail) in seen.looked_for {
            live.say(format!(
                "cleanup {task}/{run} {step}: observed={ok}, {detail}"
            ));
            clean &= ok;
        }
    }
    db.close().await;
    live.say(format!(
        "area shutdown: {:?}",
        live.handle.shut_down(Duration::from_secs(60)).await
    ));
    anyhow::ensure!(accepted.is_some() && clean, "wake or cleanup incomplete");
    Ok(())
}
