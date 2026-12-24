//! Does a process group read as stopped? A `SIGSTOP` that lands while a
//! process executes another program in its place is lost, although `kill`
//! reports success (feedback #250): only the processes' own state says that a
//! Pause's stop took.

/// Those of `groups` that do not read stopped: a live process of the group
/// runs, or the group could not be read.
pub(super) fn running(groups: &[u32]) -> Vec<u32> {
    let states = platform::states(groups);
    let running = |states: Option<Vec<bool>>| states.is_none_or(|states| states.contains(&false));
    groups.iter().zip(states).filter_map(|(pgid, states)| running(states).then_some(*pgid)).collect()
}

/// For each group, whether each live process of it is stopped. A zombie and a
/// process that ended during the read are left out; `None` when one cannot be
/// read.
#[cfg(target_os = "macos")]
mod platform {
    pub(super) fn states(groups: &[u32]) -> Vec<Option<Vec<bool>>> {
        groups.iter().map(|pgid| members(*pgid)?.into_iter().filter_map(state).collect()).collect()
    }

    fn members(pgid: u32) -> Option<Vec<i32>> {
        let mut pids = vec![0i32; 64];
        loop {
            let bytes = i32::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
            // SAFETY: errno is this thread's own; the call writes at most
            // `bytes` into the buffer. It returns 0 both for a group with no
            // process and for a failure, which errno tells apart.
            let n = unsafe {
                *libc::__error() = 0;
                libc::proc_listpgrppids(pgid as i32, pids.as_mut_ptr().cast(), bytes)
            };
            if n == 0 && !matches!(std::io::Error::last_os_error().raw_os_error(), Some(0 | libc::ESRCH)) {
                return None;
            }
            let n = usize::try_from(n).ok()?;
            // A full buffer may have left some out.
            if n < pids.len() {
                pids.truncate(n);
                pids.retain(|pid| *pid > 0);
                return Some(pids);
            }
            pids.resize(pids.len() * 2, 0);
        }
    }

    /// `None`: no live process (ended, a zombie). `Some(None)`: not readable.
    fn state(pid: i32) -> Option<Option<bool>> {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: proc_pidinfo receives precisely the size of its output buffer.
        let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
        if n != size {
            let ended = std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            return if ended { None } else { Some(None) };
        }
        // SAFETY: the kernel wrote the whole structure.
        match unsafe { info.assume_init() }.pbi_status {
            libc::SZOMB => None,
            status => Some(Some(status == libc::SSTOP)),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    /// One pass over `/proc`, however many groups are asked about.
    pub(super) fn states(groups: &[u32]) -> Vec<Option<Vec<bool>>> {
        let processes = processes();
        let of = |pgid: u32| processes.as_ref().map(|all| all.iter().filter(|(group, _)| *group == pgid).map(|(_, stopped)| *stopped).collect());
        groups.iter().map(|pgid| of(*pgid)).collect()
    }

    /// Every live process: its group, and whether it is stopped.
    fn processes() -> Option<Vec<(u32, bool)>> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            if !entry.file_name().to_str().is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            // One that ended since the listing has no file.
            let Ok(stat) = std::fs::read(entry.path().join("stat")) else { continue };
            let (state, group) = parse(&stat)?;
            if !matches!(state, b'Z' | b'X' | b'x') {
                all.push((group, matches!(state, b'T' | b't')));
            }
        }
        Some(all)
    }

    /// The state letter and the process group of a `/proc/<pid>/stat` line.
    fn parse(stat: &[u8]) -> Option<(u8, u32)> {
        // The name is in parentheses and may itself hold spaces or ')'.
        let end = stat.iter().rposition(|b| *b == b')')?;
        let mut fields = std::str::from_utf8(&stat[end + 1..]).ok()?.split_ascii_whitespace();
        let state = *fields.next()?.as_bytes().first()?;
        Some((state, fields.nth(1)?.parse().ok()?))
    }
}

/// No process stop (Windows), or no reader for this system: never "stopped".
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    pub(super) fn states(groups: &[u32]) -> Vec<Option<Vec<bool>>> {
        vec![None; groups.len()]
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    fn signal(pid: i32, signal: i32) {
        // SAFETY: a signal to this test's own child, or to its group.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }

    fn reads_stopped(pgid: u32) -> bool {
        running(&[pgid]).is_empty()
    }

    /// Read until it says `want`: a signal is applied a moment after `kill`.
    fn becomes(pgid: u32, want: bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if reads_stopped(pgid) == want {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_group_reads_stopped_only_when_every_process_of_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = crate::agents::spawn::spawn_ticker(&dir.path().join("ticks"));
        let _reap = crate::agents::spawn::ReapGroup(child.id());
        let (pgid, leader) = (child.id(), child.id() as i32);
        assert!(!reads_stopped(pgid), "it runs");
        signal(-leader, libc::SIGSTOP);
        assert!(becomes(pgid, true));
        signal(leader, libc::SIGCONT);
        assert!(becomes(pgid, false), "one of the group runs");
        // SAFETY: getpgrp has no failure and touches nothing.
        let own = unsafe { libc::getpgrp() } as u32;
        assert_eq!(running(&[own, pgid]), [own, pgid], "each group is read for itself");
        signal(-leader, libc::SIGKILL);
        assert!(becomes(pgid, true), "a zombie does not run");
        child.wait().unwrap();
        assert!(reads_stopped(pgid), "nothing is left to run");
    }
}
