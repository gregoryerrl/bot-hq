//! Permanent participant stops on Unix. The signal/panic reaper and the
//! host command registry are deliberately independent of this inventory.
use crate::restart::procs::{observe, Process};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::time::{sleep, timeout};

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

    pub(crate) async fn stop_children(&self) {
        let report = stop(vec![self.identity.clone()]).await;
        if report.incomplete || !report.left.is_empty() {
            tracing::warn!(
                pid = self.pid,
                remaining = report.left.len(),
                incomplete = report.incomplete,
                "could not confirm all participant descendants stopped"
            );
        }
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
async fn inventory(roots: Vec<Option<Process>>) -> Option<Report> {
    let mut report = Report::default();
    let mut live = Vec::new();
    for root in roots {
        match root {
            Some(p) if matches!(observe(p.pid), Ok(Some((ref now, parent))) if now.start == p.start && parent == std::process::id()) => {
                live.push(p)
            }
            _ => report.incomplete = true,
        }
    }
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
        while let Some(parent) = live.pop() {
            for pid in children.remove(&parent.pid).unwrap_or_default() {
                let child = match observe(pid) {
                    Ok(Some((p, owner))) if owner == parent.pid => p,
                    Ok(None) => continue,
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
        Some(report)
    })
    .await
    .ok()?
}

fn same(p: &Process) -> anyhow::Result<Option<Process>> {
    Ok(observe(p.pid)?
        .map(|(now, _)| now)
        .filter(|now| now.start == p.start))
}

impl Report {
    fn refresh(&mut self, signal: Option<i32>) {
        self.left.retain_mut(|p| {
            match same(p) {
                Ok(Some(now)) => {
                    if let Some(sig) = signal {
                        // SAFETY: observe checked a positive, signed-range pid
                        // with this exact birth. Never signal a group here.
                        unsafe {
                            libc::kill(p.pid as i32, sig);
                        }
                    }
                    *p = now;
                    true
                }
                Ok(None) => false,
                Err(_) => {
                    self.incomplete = true;
                    false
                }
            }
        });
    }
}

async fn stop(roots: Vec<Option<Process>>) -> Report {
    if roots.is_empty() {
        return Report::default();
    }
    finish(inventory(roots)).await
}

async fn finish(read: impl std::future::Future<Output = Option<Report>>) -> Report {
    let Ok(Some(mut report)) = timeout(Duration::from_millis(200), read).await else {
        return Report {
            incomplete: true,
            ..Report::default()
        };
    };
    report.refresh(Some(libc::SIGTERM));
    if !report.left.is_empty() {
        // One grace for the entire roster, not one per child or participant.
        sleep(Duration::from_millis(250)).await;
        report.refresh(Some(libc::SIGKILL));
        if !report.left.is_empty() {
            sleep(Duration::from_millis(40)).await;
            report.refresh(None);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let roots = inventory(vec![Some(stale.clone())]).await.unwrap();
        let mut leaves = Report {
            left: vec![stale],
            incomplete: false,
        };
        leaves.refresh(Some(libc::SIGKILL));
        sleep(Duration::from_millis(40)).await;
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(roots.incomplete && roots.left.is_empty());
        assert!(leaves.left.is_empty() && alive);
    }

    #[tokio::test(start_paused = true)]
    async fn unreadable_and_late_lists_do_not_reach_signalling() {
        let before = tokio::time::Instant::now();
        let failed = finish(async { None }).await;
        let late = finish(async {
            sleep(Duration::from_secs(20)).await;
            Some(Report::default())
        })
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
