//! Permanent participant stops on Unix. The signal/panic reaper and the
//! host command registry are deliberately independent of this inventory.
use crate::restart::procs::{observe, Process};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};

static ROOTS: LazyLock<Mutex<HashMap<u32, Option<Process>>>> = LazyLock::new(Default::default);

/// Installed while the connector owns an unreaped child. Keep unknown
/// identities visible as incomplete coverage, never as signal targets.
pub(crate) struct Participant {
    pid: u32,
    identity: Option<Process>,
}

impl Participant {
    pub(crate) fn register(pid: u32) -> Self {
        let identity = observe(pid)
            .ok()
            .flatten()
            .filter(|(_, parent)| *parent == std::process::id())
            .map(|(p, _)| p);
        ROOTS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(pid, identity.clone());
        Self { pid, identity }
    }

    /// Snapshot before the leader dies. Close and replacement can wait
    /// longer than the restart window for their one participant.
    pub(crate) async fn before_group(&self) -> Report {
        for_one(inventory(vec![self.identity.clone()], observe)).await
    }
}

impl Drop for Participant {
    fn drop(&mut self) {
        let mut roots = ROOTS.lock().unwrap_or_else(|p| p.into_inner());
        if roots.get(&self.pid) == Some(&self.identity) {
            roots.remove(&self.pid);
        }
    }
}

#[derive(Default)]
pub(crate) struct Report {
    incomplete: bool,
    left: Vec<Process>,
}

impl Report {
    pub(crate) fn incomplete(&self) -> bool {
        self.incomplete
    }

    /// The connector has reaped and unregistered the leader. Detached
    /// children can now have a new parent, but must have the same birth.
    pub(crate) async fn after_group(self) {
        let start = Instant::now();
        let report = signal_all(
            self,
            observe,
            start + Duration::from_secs(2),
            start + Duration::from_secs(5),
        )
        .await;
        if report.incomplete || !report.left.is_empty() {
            tracing::warn!(
                remaining = report.left.len(),
                incomplete = report.incomplete,
                "could not confirm all participant descendants stopped"
            );
        }
    }

    pub(crate) fn record(&self, record: &crate::restart::record::Record) {
        // The record masks each line before writing it. Use the executable
        // alone, never arguments, home paths or an address.
        for p in &self.left {
            let name = p
                .program
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.contains('@') && !n.chars().any(char::is_control))
                .unwrap_or("[masked]");
            let line = format!(
                "Still running at shutdown: pid {}, start {}, command {name}",
                p.pid, p.start
            );
            let _ = record.try_mark("background-survivor", &line);
        }
        if self.incomplete {
            let _ = record.try_mark(
                "background-unconfirmed",
                "Some background processes could not be checked at shutdown.",
            );
        }
    }
}

/// The incumbent calls this once, immediately before orderly shutdown.
pub(crate) async fn at_restart() -> Report {
    let roots = ROOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .cloned()
        .collect();
    stop(roots).await
}

// Never use a shell or parse free text as process identifiers. A late
// inventory has no side effects: signalling starts only after it returns.
type Inspect = fn(u32) -> anyhow::Result<Option<(Process, u32)>>;

async fn inventory(roots: Vec<Option<Process>>, inspect: Inspect) -> Option<Report> {
    let (report, live) = tokio::task::spawn_blocking(move || {
        let mut report = Report::default();
        let mut live = Vec::new();
        for root in roots {
            match root {
                Some(p) if matches!(inspect(p.pid), Ok(Some((ref now, parent))) if now.start == p.start && parent == std::process::id()) => {
                    live.push(p)
                }
                _ => report.incomplete = true,
            }
        }
        (report, live)
    }).await.ok()?;
    if live.is_empty() {
        return Some(report);
    }
    let out = crate::process::tokio_command("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for line in std::str::from_utf8(&out.stdout).ok()?.lines() {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let parent = fields.next()?.parse::<u32>().ok()?;
            if fields.next().is_some() {
                return None;
            }
            children.entry(parent).or_default().push(pid);
        }
        Some(walk_listed(children, live, report, inspect))
    })
    .await
    .ok()?
}

fn walk_listed(
    mut children: HashMap<u32, Vec<u32>>,
    mut live: Vec<Process>,
    mut report: Report,
    inspect: Inspect,
) -> Report {
    while let Some(parent) = live.pop() {
        for pid in children.remove(&parent.pid).unwrap_or_default() {
            let child = match inspect(pid) {
                Ok(Some((p, owner))) if owner == parent.pid => p,
                Ok(None) => {
                    // A vanished leaf is finished. A vanished parent
                    // breaks the only link to its listed children.
                    report.incomplete |= children.contains_key(&pid);
                    continue;
                }
                _ => {
                    report.incomplete = true;
                    continue;
                }
            };
            // The parent must still be the one already linked to this
            // participant AFTER observing the child's actual parent.
            if !matches!(same(&parent), Ok(Some(_))) {
                report.incomplete = true;
                break;
            }
            live.push(child.clone());
            report.left.push(child);
        }
    }
    report.left.reverse();
    report
}

fn same(p: &Process) -> anyhow::Result<Option<Process>> {
    Ok(observe(p.pid)?
        .map(|(now, _)| now)
        .filter(|now| now.start == p.start))
}

impl Report {
    /// Only this waiting task may send signals. A blocking read that
    /// finishes after cancellation can only return a discarded observation.
    async fn refresh(&mut self, signal: Option<i32>, inspect: Inspect, end: Instant) {
        for p in std::mem::take(&mut self.left) {
            if Instant::now() >= end {
                self.incomplete = true;
                break;
            }
            let pid = p.pid;
            let read = tokio::task::spawn_blocking(move || inspect(pid));
            let now = match timeout_at(end, read).await {
                Ok(Ok(Ok(Some((now, _))))) if now.start == p.start => now,
                Ok(Ok(Ok(_))) => continue,
                _ => {
                    self.incomplete = true;
                    continue;
                }
            };
            // A ready future can win even when the timer expired in the
            // same poll. Never send a signal on that late result.
            if Instant::now() >= end {
                self.incomplete = true;
                break;
            }
            if let Some(sig) = signal {
                // SAFETY: observe checked a positive, signed-range pid
                // with this exact birth. Never signal a group here.
                unsafe {
                    libc::kill(pid as i32, sig);
                }
            }
            self.left.push(now);
        }
    }
}

async fn stop(roots: Vec<Option<Process>>) -> Report {
    if roots.is_empty() {
        return Report::default();
    }
    finish(inventory(roots, observe), observe).await
}

pub(crate) async fn for_one(read: impl std::future::Future<Output = Option<Report>>) -> Report {
    let end = Instant::now() + Duration::from_secs(2);
    match timeout_at(end, read).await {
        Ok(Some(report)) if Instant::now() < end => report,
        _ => Report {
            incomplete: true,
            ..Report::default()
        },
    }
}

async fn finish(
    read: impl std::future::Future<Output = Option<Report>>,
    inspect: Inspect,
) -> Report {
    // One wall-clock budget across the entire roster. This includes the
    // identity reads before each signal and the final survivor check.
    let start = Instant::now();
    let end = start + Duration::from_millis(850);
    let listed = start + Duration::from_millis(200);
    let uncertain = || Report {
        incomplete: true,
        ..Report::default()
    };
    let Ok(Some(report)) = timeout_at(listed, read).await else {
        return uncertain();
    };
    if Instant::now() >= listed {
        return uncertain();
    }
    signal_all(report, inspect, start + Duration::from_millis(350), end).await
}

async fn signal_all(
    mut report: Report,
    inspect: Inspect,
    term_end: Instant,
    end: Instant,
) -> Report {
    report.refresh(Some(libc::SIGTERM), inspect, term_end).await;
    if !report.left.is_empty() {
        // One grace for the entire roster, not one per child or participant.
        sleep(Duration::from_millis(250)).await;
        report
            .refresh(
                Some(libc::SIGKILL),
                inspect,
                end - Duration::from_millis(80),
            )
            .await;
        if !report.left.is_empty() {
            sleep(Duration::from_millis(40)).await;
            report.refresh(None, inspect, end).await;
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vanished_parent_leaves_its_listed_children_unconfirmed() {
        for subtree in [false, true] {
            let mut children = HashMap::from([(40, vec![41])]);
            if subtree {
                children.insert(41, vec![42]);
            }
            let owner = Process {
                pid: 40,
                start: "first".into(),
                program: "owner".into(),
            };
            let report = walk_listed(children, vec![owner], Report::default(), |pid| {
                assert_eq!(pid, 41, "never follow a broken parent link");
                Ok(None)
            });
            assert!(report.left.is_empty());
            assert_eq!(report.incomplete, subtree);
        }
    }

    // A mismatched start on a live pid is as good as a different process.
    // Even a broken check can reach only this test's own unreaped child.
    #[tokio::test]
    async fn a_reused_pid_is_neither_an_owner_nor_a_signal_target() {
        let mut child = crate::process::command("/bin/sleep")
            .arg("10")
            .spawn()
            .unwrap();
        let (mut stale, _) = observe(child.id()).unwrap().unwrap();
        stale.start.push('!');
        let roots = inventory(vec![Some(stale.clone())], observe).await.unwrap();
        let mut leaves = Report {
            left: vec![stale],
            incomplete: false,
        };
        leaves
            .refresh(
                Some(libc::SIGKILL),
                observe,
                Instant::now() + Duration::from_secs(1),
            )
            .await;
        sleep(Duration::from_millis(40)).await;
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(roots.incomplete && roots.left.is_empty());
        assert!(leaves.left.is_empty() && alive);
    }

    #[tokio::test]
    async fn a_slow_identity_read_cannot_delay_the_stop_or_signal_later() {
        fn slow(pid: u32) -> anyhow::Result<Option<(Process, u32)>> {
            std::thread::sleep(Duration::from_millis(1400));
            observe(pid)
        }
        let mut child = crate::process::command("/bin/sleep")
            .arg("12")
            .spawn()
            .unwrap();
        let (owned, _) = observe(child.id()).unwrap().unwrap();
        let before = std::time::Instant::now();
        let roots = finish(inventory(vec![Some(owned.clone())], slow), observe).await;
        let elapsed = before.elapsed();
        let before = std::time::Instant::now();
        let leaves = finish(
            async {
                Some(Report {
                    incomplete: false,
                    left: vec![owned],
                })
            },
            slow,
        )
        .await;
        let check = before.elapsed();
        // A detached blocking reader has had time to return a valid birth.
        sleep(Duration::from_millis(1500)).await;
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            elapsed < Duration::from_secs(1),
            "root read took {elapsed:?}"
        );
        assert!(
            check < Duration::from_secs(1),
            "signal check took {check:?}"
        );
        assert!(roots.incomplete && leaves.incomplete && alive);
    }

    #[tokio::test(start_paused = true)]
    async fn unreadable_and_late_lists_do_not_reach_signalling() {
        let before = tokio::time::Instant::now();
        let failed = finish(async { None }, observe).await;
        let late = finish(
            async {
                sleep(Duration::from_secs(20)).await;
                Some(Report::default())
            },
            observe,
        )
        .await;
        assert!(failed.incomplete && late.incomplete);
        assert!(before.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_survivor_milestone_names_the_process_without_exposing_its_path_or_secret() {
        let dir = tempfile::tempdir().unwrap();
        let record = crate::restart::record::Record {
            id: "restart".into(),
            dir: dir.path().into(),
        };
        std::fs::write(record.dir.join("state"), "[]").unwrap();
        let p = Process {
            pid: 42,
            start: "321.456".into(),
            program: dir
                .path()
                .join(crate::policy::secret_scan::CANARY_ASSIGNMENT),
        };
        Report {
            incomplete: true,
            left: vec![p],
        }
        .record(&record);
        let rows = record.milestones().unwrap();
        assert_eq!(rows[0].step, "background-survivor");
        assert!(rows[0].detail.contains("pid 42, start 321.456, command "));
        assert!(!rows[0]
            .detail
            .contains(crate::policy::secret_scan::CANARY_VALUE));
        assert!(!rows[0].detail.contains(&*dir.path().to_string_lossy()));
        assert_eq!(rows[1].step, "background-unconfirmed");
    }
}
