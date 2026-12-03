//! Bounded reads of the durable restart record. A later alarm or delivery
//! milestone does not erase the already observed installation outcome.
use super::record::{read_json, Milestone, Recipient, Record};
use anyhow::{Context, Result};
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
            | "crashed-after-window"
            | "ended-unfinished"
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
        "review":request.revision.review,"phase":terminal.or_else(||steps.iter().rev().find(|s|
            !s.step.starts_with("alarm-") && !s.step.starts_with("wake-"))).map(|s|&s.step),
        "build_assets":super::retention::assets(&record,&steps).map(|assets|json!(assets)).unwrap_or_else(|_|json!({"unconfirmed":true})),
        "done":terminal.is_some(),"outcome":terminal.map(|s|&s.step),"fast_forward":source_move,
        "milestones":&steps[start..end],"milestone_count":steps.len(),"next_before_step":(start>0).then_some(start),
        "app_now":{"pid":std::process::id(),"build":crate::core::build_info::build_commit()},
        "wake":wake,"alarm":alarm(&record,request.alarm_env.is_some(),&steps)?,
        "logs":{"build":record.dir.join("build.log"),"supervisor":record.dir.join("supervisor.log"),"watch":record.dir.join("watch.log")},
        "recent":history.iter().take(5).map(recent).collect::<Vec<_>>() }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::{
        record::{Owner, Request},
        repository::Revision,
    };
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
