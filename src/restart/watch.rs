//! Independent alarm observer. It holds neither the installation lock nor
//! the app's launch environment. Unknown process state cannot trigger a send.
use super::alarm::{self, Pushover, Sender};
use super::handover::{Attempt, Verdict};
use super::procs::{installed_apps, Process};
use super::record::{file_hash, read_json, write_json, Record};
use anyhow::{ensure, Result};
use std::time::Duration;
use tokio::time::{sleep, Instant};

const DOWN_LIMIT: Duration = Duration::from_secs(1800);
const UP_LIMIT: Duration = Duration::from_secs(1800);

#[derive(Default)]
struct Monitor {
    down: Option<Instant>,
    up: Option<(Process, Instant)>,
    missing: u8,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Wait,
    Alarm,
    Finish,
}

impl Monitor {
    fn observe(
        &mut self,
        now: Instant,
        apps: Option<&[Process]>,
        supervisor_gone: Option<bool>,
        terminal_down: bool,
        passed: bool,
        deliberate: bool,
    ) -> Action {
        if deliberate {
            return Action::Finish;
        }
        let Some(apps) = apps else {
            *self = Self::default();
            return Action::Wait;
        };
        if let Some(app) = apps.first() {
            self.down = None;
            self.missing = 0;
            if passed {
                match &self.up {
                    Some((old, since)) if old == app && now.duration_since(*since) >= UP_LIMIT => {
                        return Action::Finish
                    }
                    Some((old, _)) if old == app => (),
                    _ => self.up = Some((app.clone(), now)),
                }
            }
            return Action::Wait;
        }
        self.up = None;
        let since = *self.down.get_or_insert(now);
        self.missing = if supervisor_gone == Some(true) {
            self.missing.saturating_add(1)
        } else {
            0
        };
        if terminal_down || self.missing >= 3 || now.duration_since(since) >= DOWN_LIMIT {
            Action::Alarm
        } else {
            Action::Wait
        }
    }
}

/// The one exception to "no alarm beside a running app": exactly the kept
/// build this attempt recorded as running without its planner (its pid,
/// birth and executable), and no other app of the installed executable.
fn degraded_alone(attempt: &Attempt, apps: &[Process]) -> bool {
    read_json::<Process>(&attempt.dir.join("degraded.json"))
        .is_ok_and(|kept| apps.len() == 1 && apps[0] == kept)
}

/// This attempt is still the record's latest handover and was not ended on purpose.
fn still_current(record: &Record, attempt: &Attempt, known: &[super::record::Milestone]) -> bool {
    let updated = record.milestones().ok();
    let latest = updated.as_deref().unwrap_or(known);
    latest
        .iter()
        .rposition(|e| e.step == "handover-prepared")
        .is_some_and(|i| {
            latest[i].detail == attempt.id
                && !latest[i..].iter().any(|e| e.step == "ended-deliberately")
        })
}

fn disarmed(record: &Record, attempt: &Attempt) -> Result<bool> {
    Ok(record.dir.join("disarm").try_exists()?
        || matches!(attempt.decision(), Ok(Some(Verdict::Abort))))
}

pub(super) async fn run(record: &Record, attempt: &Attempt) -> Result<()> {
    let request = record.request()?;
    let kept = record.dir.join("bot-hq");
    let me = Process::current()?;
    ensure!(
        me.program.canonicalize()? == kept.canonicalize()?
            && file_hash(&kept)? == attempt.handover.kept_sha256,
        "restart watch must run from the verified kept executable"
    );
    let transport = request
        .alarm_env
        .as_ref()
        .map(|_| Pushover::new())
        .transpose()?;
    write_json(&attempt.dir.join("watch.ready"), &me, true)?;
    record.mark("watch-ready", &me.pid.to_string())?;
    let mut monitor = Monitor::default();
    let mut sender = Sender::default();
    let began = Instant::now();
    let mut steps = record.milestones()?;
    loop {
        if disarmed(record, attempt).unwrap_or(false) {
            return Ok(());
        }
        if began.elapsed() >= Duration::from_secs(8 * 3600) {
            record.mark("watch-expired", "")?;
            return Ok(());
        }
        if let Ok(updated) = record.milestones() {
            steps = updated;
        }
        let Some(start) = steps.iter().rposition(|e| e.step == "handover-prepared") else {
            anyhow::bail!("watch has no recorded handover")
        };
        if steps[start].detail != attempt.id {
            return Ok(());
        }
        let current = &steps[start..];
        let has = |name: &str| current.iter().any(|s| s.step == name);
        let apps = installed_apps(&request.main_repo).ok();
        if has("old-degraded") && apps.as_deref().is_some_and(|a| degraded_alone(attempt, a)) {
            let (Some(path), Some(transport)) = (&request.alarm_env, &transport) else {
                record.mark("alarm-disabled", "running without its planner")?;
                return Ok(());
            };
            let eligible = || -> Result<bool> {
                Ok(!disarmed(record, attempt).unwrap_or(true)
                    && still_current(record, attempt, &steps)
                    && installed_apps(&request.main_repo)
                        .is_ok_and(|a| degraded_alone(attempt, &a)))
            };
            if sender
                .send(
                    record,
                    path,
                    transport,
                    &alarm::degraded_message(record, &steps),
                    Duration::from_secs(30),
                    eligible,
                )
                .await?
            {
                return Ok(());
            }
            sleep(Duration::from_secs(2)).await;
            continue;
        }
        let gone = read_json::<Process>(&attempt.dir.join("supervisor.ready"))
            .ok()
            .filter(|p| {
                p.program == kept
                    || p.program
                        .canonicalize()
                        .ok()
                        .zip(kept.canonicalize().ok())
                        .is_some_and(|(a, b)| a == b)
            })
            .and_then(|p| p.has_exited().ok());
        let terminal = [
            "restore-failed",
            "old-gone",
            "old-unready",
            "old-replaced",
            "crashed-after-window",
            "db-kept-for-decision",
            "supervisor-failed",
        ]
        .iter()
        .any(|s| has(s));
        let action = monitor.observe(
            Instant::now(),
            apps.as_deref(),
            gone,
            terminal,
            has("window-passed")
                // The new build runs, at schemas a person must look at.
                || has("schemas-unexpected")
                || has("old-window-passed")
                || has("old-ready-late")
                || has("candidate-serving-unsupervised"),
            has("ended-deliberately")
                || (has("stop-failed") && apps.as_ref().is_some_and(|a| !a.is_empty())),
        );
        match action {
            Action::Finish => return Ok(()),
            Action::Alarm => {
                let (Some(path), Some(transport)) = (&request.alarm_env, &transport) else {
                    record.mark("alarm-disabled", "no running application observed")?;
                    return Ok(());
                };
                let eligible = || -> Result<bool> {
                    Ok(!disarmed(record, attempt).unwrap_or(true)
                        && still_current(record, attempt, &steps)
                        && installed_apps(&request.main_repo).is_ok_and(|apps| apps.is_empty()))
                };
                if sender
                    .send(
                        record,
                        path,
                        transport,
                        &alarm::message(record, attempt, &steps),
                        Duration::from_secs(30),
                        eligible,
                    )
                    .await?
                {
                    return Ok(());
                }
            }
            Action::Wait => (),
        }
        sleep(Duration::from_secs(2)).await;
    }
}

/// After supervision ends: a failure, or a crash the supervisor's own
/// monitor saw, leaves bot-hq down; its stand-in alarms if the watch is gone.
pub(super) async fn after_supervision(
    record: &Record,
    attempt: &Attempt,
    failed: bool,
    transport: impl FnOnce() -> Result<Pushover>,
) -> Result<()> {
    let outcome = record
        .milestones()
        .ok()
        .and_then(|steps| super::status::outcome(&steps).map(|m| m.step.clone()));
    let crashed = outcome.as_deref() == Some("crashed-after-window");
    let degraded = outcome.as_deref() == Some("old-degraded");
    if failed || crashed || degraded {
        stand_in(record, attempt, &transport()?).await?;
    }
    Ok(())
}

/// The supervisor's stand-in when its supervision failed and the watch of
/// this attempt is gone: one emergency, under the same single-sender claim.
pub(super) async fn stand_in(
    record: &Record,
    attempt: &Attempt,
    transport: &Pushover,
) -> Result<()> {
    let watch = read_json::<Process>(&attempt.dir.join("watch.ready")).ok();
    if watch.is_some_and(|w| !matches!(w.has_exited(), Ok(true))) {
        return Ok(()); // the watch alarms by itself
    }
    let request = record.request()?;
    let Some(path) = &request.alarm_env else {
        return Ok(());
    };
    record.mark("watch-stand-in", "the watch of this attempt is gone")?;
    let steps = record.milestones().unwrap_or_default();
    let degraded = super::status::outcome(&steps).is_some_and(|m| m.step == "old-degraded");
    let eligible = || -> Result<bool> {
        Ok(!disarmed(record, attempt).unwrap_or(true)
            && installed_apps(&request.main_repo).is_ok_and(|apps| {
                if degraded {
                    degraded_alone(attempt, &apps)
                } else {
                    apps.is_empty()
                }
            }))
    };
    let body = if degraded {
        alarm::degraded_message(record, &steps)
    } else {
        alarm::message(record, attempt, &steps)
    };
    Sender::default()
        .send(
            record,
            path,
            transport,
            &body,
            Duration::from_secs(30),
            eligible,
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_recorded_kept_build_running_alone_may_be_alarmed_as_degraded() {
        use crate::restart::record::{tests::request, Owner};
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let attempt = Attempt::seal(
            &owner,
            &record,
            Process::current().unwrap(),
            vec![],
            "b".repeat(64),
            "a".repeat(64),
        )
        .unwrap();
        let kept = Process::current().unwrap();
        assert!(
            !degraded_alone(&attempt, std::slice::from_ref(&kept)),
            "nothing recorded"
        );
        write_json(&attempt.dir.join("degraded.json"), &kept, true).unwrap();
        assert!(degraded_alone(&attempt, std::slice::from_ref(&kept)));
        assert!(
            !degraded_alone(&attempt, &[]),
            "it is down: the usual alarm"
        );
        let other = Process {
            pid: kept.pid + 1,
            ..kept.clone()
        };
        assert!(!degraded_alone(&attempt, &[kept.clone(), other.clone()]));
        assert!(!degraded_alone(&attempt, &[other]));
        let reborn = Process {
            start: "another birth".into(),
            ..kept.clone()
        };
        assert!(!degraded_alone(&attempt, &[reborn]));
        owner.release().unwrap();
    }
    #[test]
    fn an_unqualified_candidate_cannot_disarm_the_watch_after_supervisor_loss() {
        use crate::restart::{
            record::{tests::request, Owner},
            status,
        };
        use std::process::{Command, Stdio};

        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let attempt = Attempt::seal(
            &owner,
            &record,
            Process::current().unwrap(),
            vec![],
            "b".repeat(64),
            "a".repeat(64),
        )
        .unwrap();
        attempt.decide(&owner, &record, Verdict::Go).unwrap();
        let stand_in = || {
            Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut watch = stand_in();
        let mut candidate = stand_in();
        let process = |id| crate::restart::procs::observe(id).unwrap().unwrap().0;
        write_json(&attempt.dir.join("watch.ready"), &process(watch.id()), true).unwrap();
        record.mark("swapped", "").unwrap();
        record
            .mark("candidate-launched", &candidate.id().to_string())
            .unwrap();
        owner.release().unwrap(); // the supervisor died during the window

        status::settle_orphan(local.path(), &record).unwrap();
        assert!(status::outcome(&record.milestones().unwrap()).is_none());
        assert!(!disarmed(&record, &attempt).unwrap());
        let mut monitor = Monitor::default();
        let now = Instant::now();
        assert_eq!(
            monitor.observe(
                now,
                Some(&[process(candidate.id())]),
                Some(true),
                false,
                false,
                false
            ),
            Action::Wait
        );
        drop(candidate.stdin.take());
        candidate.wait().unwrap();
        for action in [Action::Wait, Action::Wait, Action::Alarm] {
            assert_eq!(
                monitor.observe(now, Some(&[]), Some(true), false, false, false),
                action
            );
        }
        drop(watch.stdin.take());
        watch.wait().unwrap();
        status::settle_orphan(local.path(), &record).unwrap();
        assert_eq!(
            status::outcome(&record.milestones().unwrap()).unwrap().step,
            "ended-unfinished"
        );
        assert!(!disarmed(&record, &attempt).unwrap());
    }

    #[tokio::test]
    async fn the_supervisor_stands_in_for_a_watch_that_is_gone() {
        use crate::restart::alarm::tests::{receiver, Bench};
        let b = Bench::new();
        std::fs::create_dir_all(b.record.request().unwrap().main_repo).unwrap();
        b.record.mark("supervisor-failed", "fixture").unwrap();
        // A live watch sends its own alarm.
        let me = Process::current().unwrap();
        let ready = b.attempt.dir.join("watch.ready");
        write_json(&ready, &me, true).unwrap();
        let (quiet, unused) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        stand_in(&b.record, &b.attempt, &quiet).await.unwrap();
        unused.abort();
        assert!(
            unused.await.is_err(),
            "nothing was posted beside a live watch"
        );
        // With the watch gone, the stand-in posts the one emergency.
        std::fs::remove_file(&ready).unwrap();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        stand_in(&b.record, &b.attempt, &transport).await.unwrap();
        let posts = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(posts.len(), 1);
        let steps = b.record.milestones().unwrap();
        assert!(steps.iter().any(|s| s.step == "watch-stand-in"));
        assert!(steps.iter().any(|s| s.step == "alarm-sent"));
    }

    #[tokio::test]
    async fn a_crash_inside_the_supervisors_monitor_gets_the_stand_in_too() {
        use crate::restart::alarm::tests::{receiver, Bench};
        let alarms = |record: &Record| {
            record
                .milestones()
                .unwrap()
                .iter()
                .filter(|s| s.step == "watch-stand-in" || s.step.starts_with("alarm-"))
                .count()
        };
        let serving = Bench::new();
        std::fs::create_dir_all(serving.record.request().unwrap().main_repo).unwrap();
        serving.record.mark("window-passed", "").unwrap();
        let (transport, unused) = receiver(vec![]).await;
        after_supervision(&serving.record, &serving.attempt, false, || Ok(transport))
            .await
            .unwrap();
        unused.abort();
        assert_eq!(alarms(&serving.record), 0);

        let crashed = Bench::new();
        std::fs::create_dir_all(crashed.record.request().unwrap().main_repo).unwrap();
        crashed.record.mark("window-passed", "").unwrap();
        crashed
            .record
            .mark("crashed-after-window", "exit status: 1")
            .unwrap();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        after_supervision(&crashed.record, &crashed.attempt, false, || Ok(transport))
            .await
            .unwrap();
        let posts = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(posts.len(), 1);
        assert!(crashed
            .record
            .milestones()
            .unwrap()
            .iter()
            .any(|s| s.step == "alarm-sent"));
    }

    #[test]
    fn three_confirmed_absences_or_continuous_downtime_are_required() {
        let start = Instant::now();
        let mut m = Monitor::default();
        for _ in 0..2 {
            assert_eq!(
                m.observe(start, Some(&[]), Some(true), false, false, false),
                Action::Wait
            );
        }
        assert_eq!(
            m.observe(start, None, Some(true), true, false, false),
            Action::Wait
        );
        for _ in 0..2 {
            assert_eq!(
                m.observe(start, Some(&[]), Some(true), false, false, false),
                Action::Wait
            );
        }
        assert_eq!(
            m.observe(start, Some(&[]), Some(true), false, false, false),
            Action::Alarm
        );
        let app = Process {
            pid: 1,
            start: "birth".into(),
            program: "/fixture/bot-hq".into(),
        };
        assert_eq!(
            m.observe(
                start,
                Some(std::slice::from_ref(&app)),
                Some(true),
                true,
                true,
                false
            ),
            Action::Wait
        );
        assert_eq!(
            m.observe(
                start + UP_LIMIT,
                Some(&[app]),
                Some(true),
                true,
                true,
                false
            ),
            Action::Finish
        );
        let mut m = Monitor::default();
        assert_eq!(
            m.observe(start, Some(&[]), None, false, false, false),
            Action::Wait
        );
        assert_eq!(
            m.observe(start + DOWN_LIMIT, Some(&[]), None, false, false, false),
            Action::Alarm
        );
        assert_eq!(
            m.observe(start, Some(&[]), None, true, false, true),
            Action::Finish
        );
    }
}
