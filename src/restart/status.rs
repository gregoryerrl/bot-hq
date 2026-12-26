//! Bounded reads of the durable restart record. A later alarm or delivery
//! milestone does not erase the already observed installation outcome.
use super::record::{read_json, Milestone, Recipient, Record};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::Path;

pub(crate) fn records(local: &Path) -> Result<Vec<Record>> {
    let root = local.join("restarts");
    let entries = match fs::read_dir(&root) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        root.symlink_metadata()?.is_dir(),
        "invalid restart history directory"
    );
    let mut runs = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if id.starts_with('r') && entry.file_type()?.is_dir() {
            runs.push(Record::open(local, &id)?);
        }
    }
    runs.sort_unstable_by(|a, b| b.id.cmp(&a.id));
    Ok(runs)
}

pub(crate) fn outcome(steps: &[Milestone]) -> Option<&Milestone> {
    let mut last = None;
    for event in steps {
        match event.step.as_str() {
            "cancelled"
            | "build-failed"
            | "candidate-refused"
            | "gave-up"
            | "handover-failed"
            | "stop-failed"
            | "restore-failed"
            | "old-gone"
            | "old-unready"
            | "old-replaced"
            | "window-passed"
            | "old-window-passed"
            | "old-ready-late"
            | "old-degraded"
            | "candidate-serving-unsupervised"
            | "crashed-after-window"
            | "ended-unfinished"
            | "schemas-unexpected"
            | "db-kept-for-decision" => last = Some(event),
            "supervisor-failed" if last.is_none() => last = Some(event),
            _ => (),
        }
    }
    last
}

pub(crate) fn settle_orphan(local: &Path, record: &Record) -> Result<()> {
    use super::record::Owner;
    // A legacy installer owns the installation: nothing to settle yet.
    if Owner::is_held(local)? || local.join("restart38.owner").try_exists()? {
        return Ok(());
    }
    let owner = match Owner::take(local) {
        Ok(owner) => owner,
        Err(_) if Owner::is_held(local)? => return Ok(()),
        Err(error) => return Err(error),
    };
    let steps = record.milestones()?;
    if outcome(&steps).is_none() && !super::handover::helpers_running(record)? {
        // Best effort: a cleanup that fails must not leave the record
        // unfinished, which would refuse every later restart.
        match super::build::reclaim_abandoned(record) {
            Ok(true) => (),
            Ok(false) => {
                let _ = record.mark(
                    "build-still-running",
                    "the abandoned build is not confirmed ended; its cache is kept until it is",
                );
            }
            Err(error) => {
                let _ = record.mark("reclaim-failed", &format!("{error:#}"));
            }
        }
        record.try_mark(
            "ended-unfinished",
            steps.last().map_or("unknown", |step| &step.step),
        )?;
    }
    // An independent watch holds no owner lock. Only its own evidence or
    // an explicit disarm ends it, including if the candidate just booted.
    owner.release()
}

/// A candidate whose supervisor is gone settles the record itself once it
/// serves, so the requester hears now, not when the watch expires, and new
/// restarts are admitted. Every condition is evidence this process holds:
/// it reported `ready` to this record's receipt (`announced`: the restart id
/// and receipt path it wrote, set only by a supervised launch), the receipt
/// still names it, the latest handover launched it as the candidate, its
/// executable is the candidate's, and no supervisor holds the installation
/// or still runs. The watch is not disarmed: it keeps observing.
/// The live schemas, read from a synchronous caller (the restart
/// housekeeping runs on a blocking thread): on a thread of its own, so no
/// runtime is entered twice.
fn live_schemas(local: &Path) -> Result<(i64, i64)> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(super::install::schemas(local))
            })
            .join()
            .map_err(|_| anyhow::anyhow!("the schema read panicked"))?
    })
}

pub(crate) fn settle_serving_candidate(
    local: &Path,
    record: &Record,
    announced: Option<&(String, std::path::PathBuf)>,
) -> Result<bool> {
    use super::admission::{ReadyReceipt, ReadyState};
    use super::handover::Attempt;
    use super::procs::Process;
    use super::record::{file_hash, Owner};
    let Some((id, receipt)) = announced else {
        return Ok(false);
    };
    if *id != record.id || local.join("restart38.owner").try_exists()? {
        return Ok(false);
    }
    let steps = record.milestones()?;
    let Some(start) = steps.iter().rposition(|e| e.step == "handover-prepared") else {
        return Ok(false);
    };
    let me = Process::current()?;
    let launched = steps[start..]
        .iter()
        .rev()
        .find(|e| e.step == "candidate-launched")
        .is_some_and(|e| e.detail == me.pid.to_string());
    let dir = record.dir.join(format!("attempt-{}", steps[start].detail));
    if outcome(&steps).is_some() || !launched || receipt.parent() != Some(dir.as_path()) {
        return Ok(false);
    }
    let ours = read_json::<ReadyReceipt>(receipt)
        .is_ok_and(|r| r.pid == me.pid && r.state() == ReadyState::Ready);
    if !ours {
        return Ok(false);
    }
    let Ok(owner) = Owner::take(local) else {
        return Ok(false);
    };
    let settled = (|| -> Result<bool> {
        let attempt = Attempt::open(
            record,
            &steps[start].detail,
            &file_hash(&dir.join("handover.json"))?,
        )?;
        let supervisor_gone =
            read_json::<Process>(&attempt.dir.join("supervisor.ready"))?.has_exited()?;
        if !supervisor_gone
            || file_hash(&me.program)? != attempt.handover.candidate_sha256
            || outcome(&record.milestones()?).is_some()
        {
            return Ok(false);
        }
        // A schema change settles only at the schemas it declared.
        if let Some(change) = record.request()?.schema_change {
            if live_schemas(local)? != change.after() {
                return Ok(false);
            }
        }
        record.try_mark(
            "candidate-serving-unsupervised",
            &format!(
                "pid {}: the new build serves; its supervisor ended before the startup window was observed",
                me.pid
            ),
        )?;
        Ok(true)
    })();
    owner.release()?;
    settled
}

/// A supervisor writes `ended-deliberately` when its app exits cleanly, and
/// the watch then finishes. A candidate that settled its record itself
/// (`candidate-serving-unsupervised`) has no supervisor left to say so, so
/// it says so itself on a clean exit (a quit, a signal, the next restart's
/// handover): otherwise its watch would alarm about this record on the next
/// outage, beside that outage's own record. Only the record this process
/// reported `ready` to and settled under its own pid is marked; a crash
/// writes nothing and leaves the watch armed.
pub(crate) fn mark_deliberate_end(
    announced: Option<&(String, std::path::PathBuf)>,
) -> Result<bool> {
    let Some((id, receipt)) = announced else {
        return Ok(false);
    };
    let local = receipt
        .ancestors()
        .nth(4)
        .context("restart receipt is outside a data home")?;
    let record = Record::open(local, id)?;
    ensure!(
        receipt.ancestors().nth(2) == Some(record.dir.as_path()),
        "restart receipt is outside its record"
    );
    let me = std::process::id();
    let steps = record.milestones()?;
    let Some(at) = steps
        .iter()
        .rposition(|e| e.step == "candidate-serving-unsupervised")
    else {
        return Ok(false);
    };
    let settled_by_me = outcome(&steps).is_some_and(|o| std::ptr::eq(o, &steps[at]))
        && steps[at].detail.starts_with(&format!("pid {me}:"));
    if !settled_by_me || steps[at..].iter().any(|e| e.step == "ended-deliberately") {
        return Ok(false);
    }
    // Brief contention with the watch or housekeeping on the record's lock.
    let detail = format!("pid {me}: the new build that settled this restart exited cleanly");
    let mut tries = 0;
    loop {
        match record.try_mark("ended-deliberately", &detail) {
            Ok(()) => return Ok(true),
            Err(_) if tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The restore a person may choose, for the latest attempt that kept copies
/// of both databases: the exact command while the databases are kept for a
/// decision (or a restore failed), or what a chosen restore did.
fn restore_choice(record: &Record, steps: &[Milestone]) -> Option<Value> {
    use super::handover::Attempt;
    let id = &steps.iter().rev().find(|s| s.step == "handover-prepared")?.detail;
    let dir = record.dir.join(format!("attempt-{id}"));
    let hash = super::record::file_hash(&dir.join("handover.json")).ok()?;
    let attempt = Attempt::open(record, id, &hash).ok()?;
    if !super::restore::has_copies(record, &attempt) {
        return None;
    }
    // The newer of the two says where the restore stands: a failure after
    // an earlier success leaves the marker, and its resume command matters.
    let last = steps
        .iter()
        .rev()
        .find(|s| matches!(s.step.as_str(), "db-restored-by-choice" | "restore-failed"));
    if let Some(done) = last.filter(|s| s.step == "db-restored-by-choice") {
        return Some(json!({"state":"restored","at":done.at,"detail":done.detail}));
    }
    let pending = last.is_some()
        || matches!(
            outcome(steps).map(|m| m.step.as_str()),
            Some("db-kept-for-decision" | "restore-failed")
        );
    pending.then(|| {
        json!({"state":"offered","command":super::restore::command(record, &attempt),
            "before":super::restore::closed_warning(),
            "effect":"puts back both databases from the copies taken before the install; every change made to them since is discarded, and the files they replace are kept in the restart record"})
    })
}

fn alarm(record: &Record, enabled: bool, steps: &[Milestone]) -> Result<Value> {
    let last = steps.iter().rev().find(|e| e.step.starts_with("alarm-"));
    let state = match last.map(|e| e.step.as_str()) {
        Some("alarm-sent") => "sent",
        Some("alarm-failed") => "failed",
        Some("alarm-unknown" | "alarm-try") => "unknown",
        _ if !enabled => "disabled",
        _ if record.dir.join("alarm.claim").try_exists()? => "claimed",
        _ => "idle",
    };
    Ok(json!({"on":enabled,"state":state,"at":last.map(|e|&e.at)}))
}

fn wake(record: &Record, to: &Recipient, finished: bool) -> Result<Value> {
    let path = record
        .dir
        .join("wake")
        .join(format!("{}.json", to.participant));
    if path.try_exists()? {
        let saved: Value = read_json(&path)?;
        let state = saved["state"]
            .as_str()
            .filter(|s| matches!(*s, "owed" | "posted" | "delivered" | "dropped"))
            .unwrap_or("unknown");
        return Ok(
            json!({"session":to.session,"participant":to.participant,"slug":to.slug,"state":state,
            "effective_participant":saved["effective_participant"].as_i64(),
            "notice_message_id":saved["notice_message_id"].as_i64(),
            "no_turn":saved["no_turn"].as_str(),
            "delivered_at":saved["delivered_at"].as_str().and_then(|s|chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d|d.to_rfc3339())}),
        );
    }
    Ok(
        json!({"session":to.session,"participant":to.participant,"slug":to.slug,
        "state":if finished {"owed"} else {"after_outcome"}}),
    )
}

fn recent(r: &Record) -> Value {
    let Ok(request) = r.request() else {
        return json!({"restart_id":r.id,"outcome":"unreadable"});
    };
    match r.milestones() {
        Ok(s) => {
            json!({"restart_id":r.id,"commit":request.revision.commit,"outcome":outcome(&s).map(|m|&m.step),"at":s.first().map(|e|&e.at)})
        }
        Err(_) => json!({"restart_id":r.id,"outcome":"unreadable"}),
    }
}

/// How the last restart ended, where it did not end with the asked build
/// running and that says something to the user.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Trouble {
    /// When the outcome was recorded.
    pub at: String,
    /// In words: the outcome, never a path or a tool's output.
    pub what: String,
    /// bot-hq itself is short of something until a person acts. Otherwise it
    /// went on as before and the requester has been told.
    pub needs_you: bool,
}

/// What an outcome says to the user, and whether it leaves the process that
/// the restart launched short of something; `None` when it is no trouble.
fn said_of(outcome: &str) -> Option<(bool, &'static str)> {
    Some(match outcome {
        "window-passed" | "candidate-serving-unsupervised" | "cancelled" | "gave-up" => return None,
        // Nothing is started after it: a window that reads this stands on
        // what a person decided since.
        "db-kept-for-decision" => return None,
        "build-failed" => (false, "its build failed, and bot-hq went on with the build it ran"),
        "candidate-refused" => (false, "the new build did not pass its checks, and bot-hq went on with the build it ran"),
        "handover-failed" | "stop-failed" => (false, "bot-hq could not be stopped for it, and the new build was not started"),
        "old-window-passed" | "old-ready-late" => (false, "the new build did not start well, and the build before it runs again"),
        "old-degraded" => (true, "the build before it runs again, but without its planner: no planner task works"),
        "schemas-unexpected" => (true, "the new build runs, but its databases are not at the versions it declared"),
        "crashed-after-window" => (false, "the new build started, and then ended unexpectedly"),
        _ => (false, "it did not end with the new build running"),
    })
}

/// What the restart `id` left the process it launched short of, where its
/// record is there and says so.
fn left_short(local: &Path, id: &str) -> Option<Trouble> {
    let steps = Record::open(local, id).ok()?.milestones().ok()?;
    let end = outcome(&steps)?;
    let (short, what) = said_of(&end.step)?;
    short.then(|| Trouble { at: end.at.clone(), what: what.to_owned(), needs_you: true })
}

/// The [`Trouble`] of the restart whose supervisor launched this process
/// (`launched_by`) while it left bot-hq short of something: that is true of
/// this process whatever a newer restart came to, and of no later start.
/// Otherwise the newest restart's; `None` when it went well, was cancelled,
/// gave up waiting, still runs, or when there was none.
pub(crate) fn last_trouble(local: &Path, launched_by: Option<&str>) -> Result<Option<Trouble>> {
    if let Some(trouble) = launched_by.and_then(|id| left_short(local, id)) {
        return Ok(Some(trouble));
    }
    let Some(record) = records(local)?.into_iter().next() else { return Ok(None) };
    let steps = record.milestones()?;
    let Some(end) = outcome(&steps) else { return Ok(None) };
    let Some((short, what)) = said_of(&end.step) else { return Ok(None) };
    let needs_you = short && launched_by == Some(record.id.as_str());
    if short && !needs_you {
        return Ok(None);
    }
    Ok(Some(Trouble { at: end.at.clone(), what: what.to_owned(), needs_you }))
}

pub(crate) fn report(local: &Path, id: Option<&str>, before: Option<usize>) -> Result<Value> {
    let history = if id.is_none() {
        records(local)?
    } else {
        Vec::new()
    };
    let record = match id {
        Some(id) => Record::open(local, id)?,
        None => match history.first() {
            Some(r) => r.clone(),
            None => return Ok(json!({"status":"no_restarts","recent":[]})),
        },
    };
    let request = record
        .request()
        .context("restart request or its digest is unreadable")?;
    let steps = record.milestones()?;
    let end = before.unwrap_or(steps.len()).min(steps.len());
    let mut start = end;
    let mut size = 0;
    while start > 0 {
        let cost = serde_json::to_vec(&steps[start - 1])?.len() + 1;
        if size + cost > 24576 {
            break;
        }
        size += cost;
        start -= 1;
    }
    let terminal = outcome(&steps);
    let source_move = if steps.iter().any(|s| s.step == "main-moved") {
        "target_confirmed"
    } else if steps.iter().any(|s| s.step == "main-moving") {
        // A hook or the app may have stopped after Git updated the ref.
        "unconfirmed"
    } else {
        "not_claimed"
    };
    let wake = std::iter::once(&request.requested_by)
        .chain(request.also_wake.iter())
        .map(|to| wake(&record, to, terminal.is_some()))
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"restart_id":record.id,"commit":request.revision.commit,"from":request.running_build,"main_from":request.main_from,
        "requested_by":request.requested_by,"requested_at":steps.first().map(|s|&s.at),
        "review":request.revision.review,"schema_change":super::repository::schema_change_line(request.schema_change.as_ref()),"phase":terminal.or_else(||steps.iter().rev().find(|s|
            !s.step.starts_with("alarm-") && !s.step.starts_with("wake-"))).map(|s|&s.step),
        "build_assets":super::retention::assets(&record,&steps).map(|assets|json!(assets)).unwrap_or_else(|_|json!({"unconfirmed":true})),
        "done":terminal.is_some(),"outcome":terminal.map(|s|&s.step),
        "failure":super::failure::of(&record,&steps).map(|f|f.json()),"fast_forward":source_move,
        "milestones":&steps[start..end],"milestone_count":steps.len(),"next_before_step":(start>0).then_some(start),
        "app_now":{"pid":std::process::id(),"build":crate::core::build_info::build_commit()},
        "wake":wake,"alarm":alarm(&record,request.alarm_env.is_some(),&steps)?,"restore":restore_choice(&record,&steps),
        "logs":{"build":record.dir.join("build.log"),"supervisor":record.dir.join("supervisor.log"),"watch":record.dir.join("watch.log")},
        "recent":history.iter().take(5).map(recent).collect::<Vec<_>>() }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::record::write_json;
    use crate::restart::{
        record::{Owner, Request},
        repository::Revision,
    };
    /// A record whose supervisor died after launching this test process as
    /// its candidate; `serving` says whether the candidate reported ready.
    fn unsupervised_candidate(
        local: &Path,
    ) -> (
        Record,
        crate::restart::handover::Attempt,
        std::path::PathBuf,
    ) {
        unsupervised_candidate_changing(local, None)
    }

    fn unsupervised_candidate_changing(
        local: &Path,
        schema_change: Option<crate::restart::repository::SchemaChange>,
    ) -> (
        Record,
        crate::restart::handover::Attempt,
        std::path::PathBuf,
    ) {
        use crate::restart::{handover::Attempt, procs::Process, record::file_hash};
        let owner = Owner::take(local).unwrap();
        let record = owner
            .schedule(&crate::restart::record::Request {
                schema_change,
                ..crate::restart::record::tests::request()
            })
            .unwrap();
        let me = Process::current().unwrap();
        let attempt = Attempt::seal(
            &owner,
            &record,
            me.clone(),
            vec![],
            "b".repeat(64),
            file_hash(&me.program).unwrap(),
        )
        .unwrap();
        // The supervisor wrote its ready file, then died.
        let mut dead = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let supervisor = crate::restart::procs::observe(dead.id())
            .unwrap()
            .unwrap()
            .0;
        dead.kill().unwrap();
        dead.wait().unwrap();
        write_json(&attempt.dir.join("supervisor.ready"), &supervisor, true).unwrap();
        record.mark("swapped", "").unwrap();
        record
            .mark("candidate-launched", &me.pid.to_string())
            .unwrap();
        let receipt = attempt.dir.join("ready-candidate-1.json");
        write_json(
            &receipt,
            &crate::restart::admission::ReadyReceipt {
                pid: me.pid,
                image: me.program.clone(),
                commit: None,
                planner_schema: Some(8),
                signaling: Some("127.0.0.1:1".into()),
                state: Some(crate::restart::admission::ReadyState::Ready),
                why: None,
            },
            false,
        )
        .unwrap();
        owner.release().unwrap();
        (record, attempt, receipt)
    }

    #[test]
    fn a_serving_candidate_whose_supervisor_is_gone_settles_its_own_record() {
        let local = tempfile::tempdir().unwrap();
        let (record, _, receipt) = unsupervised_candidate(local.path());
        let announced = (record.id.clone(), receipt);
        assert!(settle_serving_candidate(local.path(), &record, Some(&announced)).unwrap());
        let steps = record.milestones().unwrap();
        assert_eq!(
            outcome(&steps).unwrap().step,
            "candidate-serving-unsupervised"
        );
        // Settled: a new restart is admitted, and nothing settles it twice.
        assert!(!Owner::is_held(local.path()).unwrap());
        assert!(!settle_serving_candidate(local.path(), &record, Some(&announced)).unwrap());
    }

    /// A candidate that changes a schema settles its record only once the
    /// live databases are at the schemas the change declared.
    #[tokio::test]
    async fn a_schema_changing_candidate_settles_only_at_the_declared_schemas() {
        use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, Executor};
        let local = tempfile::tempdir().unwrap();
        let change = crate::restart::repository::SchemaChange {
            classic_from: 118,
            classic_to: 119,
            added: vec![],
            planner_from: 7,
            planner_to: 8,
        };
        let (record, _, receipt) = unsupervised_candidate_changing(local.path(), Some(change));
        let announced = (record.id.clone(), receipt);
        fs::create_dir_all(local.path().join("native")).unwrap();
        let set = |classic: i64, planner: i64| {
            let local = local.path().to_owned();
            async move {
                for (path, sql) in [
                    ("bot-hq.db", format!("DROP TABLE IF EXISTS _sqlx_migrations; CREATE TABLE _sqlx_migrations(version INTEGER, success INTEGER); INSERT INTO _sqlx_migrations VALUES({classic},1)")),
                    ("native/native.db", format!("PRAGMA user_version={planner}")),
                ] {
                    let mut db = SqliteConnectOptions::new()
                        .filename(local.join(path))
                        .create_if_missing(true)
                        .connect()
                        .await
                        .unwrap();
                    db.execute(sql.as_str()).await.unwrap();
                    db.close().await.unwrap();
                }
            }
        };
        set(119, 7).await;
        assert!(!settle_serving_candidate(local.path(), &record, Some(&announced)).unwrap());
        assert!(outcome(&record.milestones().unwrap()).is_none());
        set(119, 8).await;
        assert!(settle_serving_candidate(local.path(), &record, Some(&announced)).unwrap());
    }

    #[test]
    fn a_candidate_settles_nothing_without_its_own_ready_report_or_beside_its_supervisor() {
        let local = tempfile::tempdir().unwrap();
        let (record, attempt, receipt) = unsupervised_candidate(local.path());
        let settles = |announced: Option<&(String, std::path::PathBuf)>| {
            let done = settle_serving_candidate(local.path(), &record, announced).unwrap();
            assert!(outcome(&record.milestones().unwrap()).is_none());
            done
        };
        // Never reported ready (serving, degraded, or not a supervised start).
        assert!(!settles(None));
        // Reported ready to another restart, or to another receipt.
        assert!(!settles(Some(&("r-other".into(), receipt.clone()))));
        assert!(!settles(Some(&(
            record.id.clone(),
            attempt.dir.join("ready-candidate-2.json")
        ))));
        let announced = (record.id.clone(), receipt.clone());
        // The receipt now names another process.
        let mut other: crate::restart::admission::ReadyReceipt = read_json(&receipt).unwrap();
        other.pid += 1;
        write_json(&receipt, &other, false).unwrap();
        assert!(!settles(Some(&announced)));
        other.pid -= 1;
        write_json(&receipt, &other, false).unwrap();
        // A live supervisor holds the installation.
        let held = Owner::take(local.path()).unwrap();
        assert!(!settles(Some(&announced)));
        held.release().unwrap();
        // A supervisor still running (its ready file names a live process).
        write_json(
            &attempt.dir.join("supervisor.ready"),
            &crate::restart::procs::Process::current().unwrap(),
            false,
        )
        .unwrap();
        assert!(!settles(Some(&announced)));
    }

    #[test]
    fn a_candidate_that_settled_its_record_marks_its_own_clean_end() {
        let local = tempfile::tempdir().unwrap();
        let (record, _, receipt) = unsupervised_candidate(local.path());
        let announced = (record.id.clone(), receipt);
        assert!(settle_serving_candidate(local.path(), &record, Some(&announced)).unwrap());
        assert!(mark_deliberate_end(Some(&announced)).unwrap());
        let steps = record.milestones().unwrap();
        let last = steps.last().unwrap();
        assert_eq!(last.step, "ended-deliberately");
        assert!(last.detail.contains(&format!("pid {}", std::process::id())));
        // The outcome stands; its watch now sees a deliberate end.
        assert_eq!(
            outcome(&steps).unwrap().step,
            "candidate-serving-unsupervised"
        );
        // Once only.
        assert!(!mark_deliberate_end(Some(&announced)).unwrap());
        let marks = record.milestones().unwrap();
        assert_eq!(marks.len(), steps.len());
    }

    #[test]
    fn a_clean_end_marks_only_a_record_this_process_settled_itself() {
        let local = tempfile::tempdir().unwrap();
        let (record, _, receipt) = unsupervised_candidate(local.path());
        let announced = (record.id.clone(), receipt);
        let unchanged = |record: &Record| {
            assert!(!record
                .milestones()
                .unwrap()
                .iter()
                .any(|s| s.step == "ended-deliberately"));
        };
        // Not a supervised launch that reported ready.
        assert!(!mark_deliberate_end(None).unwrap());
        // Not settled by itself: its supervisor ends the record.
        assert!(!mark_deliberate_end(Some(&announced)).unwrap());
        unchanged(&record);
        record.mark("window-passed", "1").unwrap();
        assert!(!mark_deliberate_end(Some(&announced)).unwrap());
        unchanged(&record);
        // Settled by another process.
        let local = tempfile::tempdir().unwrap();
        let (record, _, receipt) = unsupervised_candidate(local.path());
        record
            .mark(
                "candidate-serving-unsupervised",
                &format!("pid {}: the new build serves", std::process::id() + 1),
            )
            .unwrap();
        assert!(!mark_deliberate_end(Some(&(record.id.clone(), receipt))).unwrap());
        unchanged(&record);
    }

    /// Only the newest restart counts; one that went well, was given up or
    /// still runs is no trouble, and the words carry nothing of the detail.
    #[test]
    fn the_last_restart_is_trouble_only_when_it_did_not_end_as_asked() {
        let local = tempfile::tempdir().unwrap();
        assert_eq!(last_trouble(local.path(), None).unwrap(), None);
        let read = |steps: &[&str], launched_this: bool| {
            let local = tempfile::tempdir().unwrap();
            let owner = Owner::take(local.path()).unwrap();
            let record = owner.schedule(&crate::restart::record::tests::request()).unwrap();
            for step in steps {
                record.mark(step, "/a/path, and more").unwrap();
            }
            last_trouble(local.path(), launched_this.then_some(record.id.as_str())).unwrap().map(|t| {
                assert!(!t.what.contains("/a/path") && !steps.iter().any(|s| t.what.contains(s)), "{t:?}");
                t.needs_you
            })
        };
        let said = |steps: &[&str]| read(steps, true);
        assert_eq!(said(&["waiting"]), None);
        assert_eq!(said(&["window-passed"]), None);
        assert_eq!(said(&["gave-up"]), None);
        assert_eq!(said(&["build-failed"]), Some(false));
        assert_eq!(said(&["window-passed", "crashed-after-window"]), Some(false));
        assert_eq!(said(&["supervisor-failed"]), Some(false));
        assert_eq!(said(&["schemas-unexpected"]), Some(true));
        assert_eq!(read(&["old-degraded"], false), None, "a start since then is another process");
        assert_eq!(read(&["db-kept-for-decision"], false), None);
    }

    /// What a restart left the running process short of stands while that
    /// process runs, whatever a newer restart came to; a process that another
    /// restart launched is not short of it.
    #[test]
    fn what_this_process_is_short_of_outlasts_newer_restarts() {
        for left in ["old-degraded", "schemas-unexpected"] {
            let local = tempfile::tempdir().unwrap();
            let owner = Owner::take(local.path()).unwrap();
            let ended = |step: &str| {
                // Their ids are in the order of their milliseconds.
                std::thread::sleep(std::time::Duration::from_millis(3));
                let record = owner.schedule(&crate::restart::record::tests::request()).unwrap();
                record.mark(step, "").unwrap();
                record.id
            };
            let seen = |launched_by: &str| last_trouble(local.path(), Some(launched_by)).unwrap().map(|t| (t.needs_you, t.what));
            let launched = ended(left);
            let short = seen(&launched).unwrap();
            assert!(short.0);
            for (newer, of_that_one) in [("waiting", None), ("cancelled", None), ("build-failed", Some(false)), ("window-passed", None)] {
                let id = ended(newer);
                assert_eq!(seen(&launched).as_ref(), Some(&short), "{newer}");
                assert_eq!(seen(&id).map(|t| t.0), of_that_one, "{newer}");
            }
            assert_eq!(seen("r-gone"), None, "without its record the newest one is judged");
        }
    }

    #[test]
    fn an_orphan_is_left_alone_while_a_legacy_installer_owns_the_installation() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner
            .schedule(&crate::restart::record::tests::request())
            .unwrap();
        owner.release().unwrap();
        std::fs::create_dir(local.path().join("restart38.owner")).unwrap();
        settle_orphan(local.path(), &record).unwrap();
        assert!(outcome(&record.milestones().unwrap()).is_none());
    }

    #[test]
    fn reads_bounded_history_and_preserves_the_terminal_outcome_after_alarm_activity() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner
            .schedule(&Request {
                revision: Revision {
                    commit: "a".repeat(40),
                    branch: "test".into(),
                    review: "Accepted by fixture".into(),
                },
                main_repo: local.path().join("repo"),
                main_from: "b".repeat(40),
                running_build: "ccccccc".into(),
                requested_by: Recipient {
                    session: "s-test".into(),
                    participant: 1,
                    slug: "driver".into(),
                },
                also_wake: vec![],
                request_id: None,
                max_wait_secs: 60,
                alarm_env: Some(local.path().join("private")),
                schema_change: None,
            })
            .unwrap();
        for _ in 0..30 {
            record.mark("waiting", &"x".repeat(1024)).unwrap();
        }
        record.mark("main-moving", "").unwrap();
        assert_eq!(
            report(local.path(), Some(&record.id), None).unwrap()["fast_forward"],
            "unconfirmed"
        );
        record.mark("main-moved", &"a".repeat(40)).unwrap();
        record.mark("old-window-passed", "").unwrap();
        record.mark("alarm-sent", "provider accepted").unwrap();
        let latest = report(local.path(), None, None).unwrap();
        assert_eq!(latest["done"], true);
        assert_eq!(latest["from"], "ccccccc");
        assert_eq!(latest["main_from"], "b".repeat(40));
        assert_eq!(latest["outcome"], "old-window-passed");
        assert_eq!(latest["alarm"]["state"], "sent");
        assert_eq!(latest["wake"][0]["state"], "owed");
        assert_eq!(latest["recent"][0]["restart_id"], record.id);
        let trouble = last_trouble(local.path(), None).unwrap().unwrap();
        assert!(!trouble.needs_you && trouble.what.contains("the build before it runs again"), "{trouble:?}");
        assert!(serde_json::to_vec(&latest).unwrap().len() < 49152);
        let previous = report(
            local.path(),
            Some(&record.id),
            Some(latest["next_before_step"].as_u64().unwrap() as usize),
        )
        .unwrap();
        assert_eq!(previous["milestones"][0]["step"], "scheduled");
        assert!(report(local.path(), Some("../other"), None).is_err());
    }
}
