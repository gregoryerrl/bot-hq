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

/// What `/proc` says of the processes, apart from the reading of it: its tests
/// run where there is no `/proc` too.
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
mod listed {
    use std::io;

    // Linux include/linux/sched.h clears PF_FORKNOEXEC at exec.
    const PF_FORKNOEXEC: u64 = 0x40;
    const CLONE_VM: u64 = 0x100;
    const CLONE_VFORK: u64 = 0x4000;
    // The low byte is the exit signal. Extra flags can change who the
    // child's parent is, so the observed parent-child link would be ambiguous.
    const VFORK_FLAGS: u64 = CLONE_VM | CLONE_VFORK | 0xff;

    pub(super) struct Process {
        pid: u32,
        parent: u32,
        group: u32,
        state: u8,
        flags: Option<u64>,
        threads: Option<usize>,
    }

    pub(super) enum Seen {
        Ended,
        Live(Process),
        /// A process that cannot be read, of this group; `None`: of any.
        Unread(Option<u32>),
    }

    /// One process, by its stat file or its group when that file cannot be read.
    /// A process that is hidden from this user may run.
    pub(super) fn seen(stat: io::Result<Vec<u8>>, group: impl FnOnce() -> io::Result<u32>) -> Seen {
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH);
        match stat.map(|stat| parse(&stat)) {
            Ok(Some(Process { state: b'Z' | b'X' | b'x', .. })) => Seen::Ended,
            Ok(Some(process)) => Seen::Live(process),
            Err(e) if gone(&e) => Seen::Ended,
            Ok(None) | Err(_) => match group() {
                Ok(group) => Seen::Unread(Some(group)),
                Err(e) if gone(&e) => Seen::Ended,
                Err(_) => Seen::Unread(None),
            },
        }
    }

    pub(super) fn states(
        all: &[Seen], groups: &[u32], vfork_wait: impl Fn(u32, usize) -> bool,
    ) -> Vec<Option<Vec<bool>>> {
        let of = |pgid: u32| {
            all.iter()
                .filter_map(|process| match process {
                    Seen::Ended => None,
                    Seen::Live(p) if p.group == pgid => {
                        Some(Some(matches!(p.state, b'T' | b't') || stopped_in_vfork(p, all, &vfork_wait)))
                    }
                    Seen::Live(_) => None,
                    Seen::Unread(group) => group.is_none_or(|group| group == pgid).then_some(None),
                })
                .collect()
        };
        groups.iter().map(|pgid| of(*pgid)).collect()
    }

    /// A vfork caller cannot finish its kernel wait while its child is
    /// stopped before exec. Check every possible awaited child so another
    /// child already at rest cannot hide one that is still running.
    fn stopped_in_vfork(parent: &Process, all: &[Seen], probe: &impl Fn(u32, usize) -> bool) -> bool {
        if parent.state != b'D' {
            return false;
        }
        let Some(threads) = parent.threads.filter(|threads| *threads > 0) else { return false };
        let mut found = false;
        for child in all.iter().filter_map(|seen| match seen {
            Seen::Live(child) if child.parent == parent.pid => Some(child),
            _ => None,
        }) {
            let Some(flags) = child.flags else { return false };
            if flags & PF_FORKNOEXEC == 0 {
                continue;
            }
            if child.group != parent.group || child.state != b'T' {
                return false;
            }
            found = true;
        }
        found && probe(parent.pid, threads)
    }

    /// Legacy clone exposes flags in its first argument on x86-64 and arm64.
    /// clone3 puts flags in target memory, so tools using that posix_spawn
    /// path (including make/ninja on current x86-64 glibc) retain the ordinary
    /// conservative readback.
    pub(super) fn vfork_syscall(text: &str, clone: i64, vfork: Option<i64>) -> bool {
        let mut fields = text.split_ascii_whitespace();
        let Some(number) = fields.next().and_then(|number| number.parse::<i64>().ok()) else { return false };
        vfork == Some(number) || (number == clone
            && fields.next().and_then(|flags| flags.strip_prefix("0x"))
                .and_then(|flags| u64::from_str_radix(flags, 16).ok())
                .is_some_and(|flags| flags & CLONE_VFORK != 0 && flags & !VFORK_FLAGS == 0))
    }

    pub(super) fn vfork_wait(path: &std::path::Path, pid: u32, threads: usize, clone: i64, vfork: Option<i64>) -> bool {
        use std::fs;
        // These files can be inaccessible or the kernel can hide its symbol.
        // Only positive evidence may settle a process that still reads D.
        let Ok(syscall) = fs::read_to_string(path.join("syscall")) else { return false };
        if !vfork_syscall(&syscall, clone, vfork) {
            return false;
        }
        let Ok(wait) = fs::read_to_string(path.join("wchan")) else { return false };
        if !matches!(wait.trim(), "kernel_clone" | "wait_for_vfork_done") {
            return false;
        }

        // A waiting leader says nothing about a worker thread. Require every
        // sibling to read stopped, and fail closed if the set changed.
        let Ok(entries) = fs::read_dir(path.join("task")) else { return false };
        let mut stopped = 0;
        let mut saw_leader = false;
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let Some(tid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else { return false };
            if tid == pid {
                saw_leader = true;
                continue;
            }
            if !fs::read(entry.path().join("stat")).is_ok_and(|stat| thread_stopped(&stat)) {
                return false;
            }
            stopped += 1;
        }
        saw_leader && stopped + 1 == threads
    }

    pub(super) fn thread_stopped(stat: &[u8]) -> bool {
        parse(stat).is_some_and(|p| p.state == b'T')
    }

    fn parse(stat: &[u8]) -> Option<Process> {
        // The name is in parentheses and may itself hold a closing parenthesis.
        let end = stat.iter().rposition(|b| *b == b')')?;
        let pid_end = stat.iter().position(|b| *b == b' ')?;
        let pid = std::str::from_utf8(&stat[..pid_end]).ok()?.parse().ok()?;
        let mut fields = std::str::from_utf8(&stat[end + 1..]).ok()?.split_ascii_whitespace();
        let state = *fields.next()?.as_bytes().first()?;
        let parent = fields.next()?.parse().ok()?;
        let group = fields.next()?.parse().ok()?;
        let flags = fields.nth(3).and_then(|flags| flags.parse().ok());
        let threads = fields.nth(10).and_then(|threads| threads.parse().ok());
        Some(Process { pid, parent, group, state, flags, threads })
    }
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
    use super::listed::{self, Seen};

    /// One pass over `/proc`, however many groups are asked about.
    pub(super) fn states(groups: &[u32]) -> Vec<Option<Vec<bool>>> {
        match processes() {
            Some(all) => listed::states(&all, groups, confirmed_vfork_wait),
            None => vec![None; groups.len()],
        }
    }

    fn processes() -> Option<Vec<Seen>> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(pid) = name.to_str().filter(|name| name.bytes().all(|b| b.is_ascii_digit())).and_then(|name| name.parse().ok()) else { continue };
            all.push(listed::seen(std::fs::read(entry.path().join("stat")), || group_of(pid)));
        }
        Some(all)
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn confirmed_vfork_wait(pid: u32, threads: usize) -> bool {
        let path = std::path::PathBuf::from("/proc").join(pid.to_string());
        #[cfg(target_arch = "x86_64")]
        let vfork = Some(libc::SYS_vfork);
        #[cfg(target_arch = "aarch64")]
        let vfork = None;
        listed::vfork_wait(&path, pid, threads, libc::SYS_clone, vfork)
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn confirmed_vfork_wait(_pid: u32, _threads: usize) -> bool {
        false
    }

    fn group_of(pid: i32) -> std::io::Result<u32> {
        // SAFETY: a plain system call without pointers.
        u32::try_from(unsafe { libc::getpgid(pid) }).map_err(|_| std::io::Error::last_os_error())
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

    /// A process that is hidden or cannot be read may run: its group does not
    /// read stopped, and when its group is not known none does. A process of
    /// another group says nothing, and one that is not there has ended.
    #[test]
    fn an_unread_process_is_not_taken_for_an_ended_one() {
        use super::listed::{seen, states, Seen};
        let failed = |code: i32| std::io::Error::from_raw_os_error(code);
        let stat = |line: &str| -> Seen { seen(Ok(line.as_bytes().to_vec()), || panic!("its file says its group")) };
        let stopped = || stat("41 (a) b) T 1 7 7 0");
        let read = |other: Seen| states(&[stopped(), other], &[7, 8], |_, _| false);
        assert_eq!(read(stat("42 (x) S 1 8 8 0")), [Some(vec![true]), Some(vec![false])]);
        assert_eq!(read(stat("42 (x) Z 1 7 7 0")), [Some(vec![true]), Some(vec![])]);
        for gone in [libc::ENOENT, libc::ESRCH] {
            assert_eq!(read(seen(Err(failed(gone)), || panic!("it has ended"))), [Some(vec![true]), Some(vec![])]);
        }
        for unread in [Err(libc::EACCES), Err(libc::EMFILE), Ok(b"cut".to_vec())] {
            let with = |group: Result<u32, i32>| read(seen(unread.clone().map_err(failed), || group.map_err(failed)));
            assert_eq!(with(Ok(7)), [None, Some(vec![])]);
            assert_eq!(with(Ok(9)), [Some(vec![true]), Some(vec![])]);
            assert_eq!(with(Err(libc::EPERM)), [None, None]);
            assert_eq!(with(Err(libc::ESRCH)), [Some(vec![true]), Some(vec![])]);
        }
    }

    #[test]
    fn a_vfork_wait_does_not_prevent_group_stop_confirmation() {
        use super::listed::{seen, states, thread_stopped, vfork_syscall};
        // Native arm64 LinuxKit ticker, round 16. The leader's wchan was
        // kernel_clone and the syscall was clone(0x4111, ...).
        const PARENT: &str = "7 (sh) D 1 7 7 0 -1 4194560 165 1286 1 0 0 0 1 0 20 0 1 0 28127 2387968 302 18446744073709551615 187650985623552 187650985742840 281474351370288 0 0 0 2147221247 6 65536 1 0 0 17 0 0 0 0 0 0 187650985814912 187650985820688 187651983904768 281474351374127 281474351374185 281474351374185 281474351374316 0";
        const CHILD: &str = "82 (sh) T 7 7 7 0 -1 4194368 0 0 0 0 0 0 0 0 20 0 1 0 28226 2387968 302 18446744073709551615 187650985623552 187650985742840 281474351370288 0 0 0 2147221247 6 65536 1 0 0 17 1 0 0 0 0 0 187650985814912 187650985820688 187651983904768 281474351374127 281474351374185 281474351374185 281474351374316 19";
        let stat = |line: &str| seen(Ok(line.as_bytes().to_vec()), || unreachable!());
        let observed = |pid, threads| pid == 7 && threads == 1 && vfork_syscall("220 0x4111", 220, None);
        assert_eq!(states(&[stat(PARENT), stat(CHILD)], &[7], observed), [Some(vec![true, true])]);
        assert_eq!(states(&[stat(PARENT), stat(CHILD)], &[7], |_, _| false), [Some(vec![false, true])]);
        assert_eq!(states(&[stat(PARENT)], &[7], observed), [Some(vec![false])]);
        // An executed child elsewhere is not the child blocking vfork.
        let other_group = stat("83 (worker) R 7 8 8 0 -1 4194304");
        assert_eq!(states(&[stat(PARENT), stat(CHILD), other_group], &[7], observed), [Some(vec![true, true])]);
        let other_new = stat("83 (worker) R 7 7 7 0 -1 4194368");
        assert_eq!(states(&[stat(PARENT), stat(CHILD), other_new], &[7], observed), [Some(vec![false, true, false])]);
        let unknown_flags = stat("83 (worker) T 7 7 7 0 -1");
        assert_eq!(states(&[stat(PARENT), stat(CHILD), unknown_flags], &[7], observed), [Some(vec![false, true, true])]);
        for child in [
            "82 (sh) T 7 7 7 0 -1 4194304", // exec cleared the bit
            "82 (sh) R 7 7 7 0 -1 4194368", // still running
            "82 (sh) T 9 7 7 0 -1 4194368", // another parent
            "82 (sh) T 7 8 7 0 -1 4194368", // another group
        ] {
            assert!(!states(&[stat(PARENT), stat(child)], &[7], observed)[0].as_ref().unwrap()[0], "{child}");
        }
        assert!(vfork_syscall("58 0x7f123456", 56, Some(58)));
        assert!(vfork_syscall("56 0x4111", 56, Some(58)));
        assert!(!vfork_syscall("56 0x111", 56, Some(58)));
        assert!(!vfork_syscall("56 0xc111", 56, Some(58))); // CLONE_PARENT
        assert!(!vfork_syscall("435 0x7f123456", 56, Some(58)));
        assert!(!vfork_syscall("running", 56, Some(58)));
        let two_threads = PARENT.replacen("20 0 1 0 28127", "20 0 2 0 28127", 1);
        let with_thread = |line: &str| {
            states(&[stat(&two_threads), stat(CHILD)], &[7], |_, threads| {
                threads == 2 && thread_stopped(line.as_bytes())
            })
        };
        assert_eq!(with_thread("8 (worker) T 1 7"), [Some(vec![true, true])]);
        assert_eq!(with_thread("8 (worker) R 1 7"), [Some(vec![false, true])]);
    }

    #[test]
    fn vfork_evidence_requires_kernel_wait_details_and_stopped_siblings() {
        use std::fs;
        let proc = tempfile::tempdir().unwrap();
        let pid = proc.path();
        fs::create_dir_all(pid.join("task/7")).unwrap();
        fs::create_dir_all(pid.join("task/8")).unwrap();
        fs::write(pid.join("syscall"), "58 0x7f123456\n").unwrap();
        fs::write(pid.join("wchan"), "kernel_clone\n").unwrap();
        let sibling = pid.join("task/8/stat");
        fs::write(&sibling, "8 (worker) T 1 7\n").unwrap();
        let check = || super::listed::vfork_wait(pid, 7, 2, 56, Some(58));
        assert!(check());
        fs::write(&sibling, "8 (worker) R 1 7\n").unwrap();
        assert!(!check());
        fs::write(&sibling, "8 (worker) T 1 7\n").unwrap();
        fs::write(pid.join("wchan"), "io_schedule\n").unwrap();
        assert!(!check());
        fs::write(pid.join("wchan"), "kernel_clone\n").unwrap();
        fs::remove_file(pid.join("syscall")).unwrap();
        assert!(!check());
    }

    #[test]
    fn a_group_reads_stopped_only_when_every_process_of_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = crate::agents::spawn::spawn_ticker(&dir.path().join("ticks"));
        let _reap = crate::agents::spawn::ReapGroup(child.id());
        let (pgid, leader) = (child.id(), child.id() as i32);
        assert!(!reads_stopped(pgid), "it runs");
        // This assertion continues the leader alone. If it was caught
        // waiting in vfork, its child must also continue before the leader
        // can run. Retry until we have an ordinary stopped leader instead.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            signal(-leader, libc::SIGSTOP);
            std::thread::sleep(std::time::Duration::from_millis(20));
            let status = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &leader.to_string()])
                .output().unwrap();
            if String::from_utf8_lossy(&status.stdout).trim_start().starts_with('T') && reads_stopped(pgid) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the leader never reached an ordinary stop");
            signal(-leader, libc::SIGCONT);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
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
