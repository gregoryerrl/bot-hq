//! Whether a worker daemon's process is still the one a run recorded, and
//! what may still run of what a dead one started: the processes of its
//! session (a daemon is its session's leader, and what it runs keeps that
//! session when it is gone) and those whose working folder is inside the
//! run's worktree. A census is evidence, never proof: a process can leave
//! the session and the folder. Nothing here stops a process.
//!
//! macOS only, as the worker is (`proc_listallpids`, `proc_pidinfo`); the
//! restart tool's own process helpers are not imported.

use std::path::Path;

/// Whether the process a daemon generation names is alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alive {
    /// The pid is alive and began when the generation says.
    Yes,
    /// The pid is gone, ending, or another process that began later.
    No,
    /// It could not be told.
    Unknown,
}

/// A process the census found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Survivor {
    pub pid: u32,
    /// Its command line, as the kernel holds it (or why it could not be read).
    pub command: String,
}

/// How many survivors are named one by one ([`named`]).
pub const NAMED_AT_MOST: usize = 16;

/// The survivors as the texts and records name them: `pid N: command; …`,
/// or "none found" (never "none left"); past [`NAMED_AT_MOST`], how many
/// more were found and not named, said so.
pub fn named(survivors: &[Survivor]) -> String {
    if survivors.is_empty() {
        return "none found".into();
    }
    let mut said = survivors.iter().take(NAMED_AT_MOST).map(|s| format!("pid {}: {}", s.pid, s.command)).collect::<Vec<_>>().join("; ");
    if survivors.len() > NAMED_AT_MOST {
        said.push_str(&format!("; and {} more found, not named here", survivors.len() - NAMED_AT_MOST));
    }
    said
}

/// The pid and the start (`seconds.micros`) of a generation key
/// (`pid@boot/seconds.micros`, `daemon::Generation::key`).
pub fn parse_generation(key: &str) -> Option<(u32, String)> {
    let (pid, rest) = key.split_once('@')?;
    let (_, start) = rest.rsplit_once('/')?;
    Some((pid.parse().ok()?, start.to_string()))
}

/// Whether the daemon process of generation `key` is alive now.
pub fn alive(key: &str) -> Alive {
    let Some((pid, start)) = parse_generation(key) else { return Alive::Unknown };
    if pid == 0 {
        return Alive::Unknown;
    }
    alive_as(pid, &start)
}

#[cfg(target_os = "macos")]
fn alive_as(pid: u32, start: &str) -> Alive {
    // SAFETY: signal zero probes the positive pid.
    let probed = unsafe { libc::kill(pid as i32, 0) };
    if probed < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Alive::No,
            _ => Alive::Unknown,
        };
    }
    match bsd_info(pid) {
        Ok(info) if info.pbi_status == libc::SZOMB => Alive::No,
        Ok(info) => {
            if format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec) == start {
                Alive::Yes
            } else {
                Alive::No
            }
        }
        Err(Some(libc::ESRCH)) => Alive::No,
        Err(_) => Alive::Unknown,
    }
}

#[cfg(not(target_os = "macos"))]
fn alive_as(_: u32, _: &str) -> Alive {
    Alive::Unknown
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Result<libc::proc_bsdinfo, Option<i32>> {
    let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: proc_pidinfo receives precisely the size of its output buffer.
    let n = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, data.as_mut_ptr().cast(), size) };
    if n != size {
        return Err(std::io::Error::last_os_error().raw_os_error());
    }
    // SAFETY: the kernel wrote the whole structure.
    let data = unsafe { data.assume_init() };
    if data.pbi_pid != pid {
        return Err(None);
    }
    Ok(data)
}

/// The processes of session `session` (the dead daemon's pid) and those
/// whose working folder is `worktree` or inside it, this process excepted.
#[cfg(target_os = "macos")]
pub fn census(session: u32, worktree: &Path) -> Result<Vec<Survivor>, String> {
    let inside = worktree.canonicalize().unwrap_or_else(|_| worktree.to_path_buf());
    let me = std::process::id();
    let mut found = Vec::new();
    for pid in all_pids()? {
        if pid == 0 || pid == me {
            continue;
        }
        // SAFETY: getsid reads the session of a positive pid; an error is -1.
        let of_session = session != 0 && unsafe { libc::getsid(pid as i32) } == session as i32;
        let in_worktree = || working_directory(pid).is_some_and(|cwd| cwd.starts_with(&inside) || cwd.starts_with(worktree));
        if of_session || in_worktree() {
            found.push(Survivor { pid, command: command_line(pid).unwrap_or_else(|| "(its command line could not be read)".into()) });
        }
    }
    found.sort_by_key(|s| s.pid);
    Ok(found)
}

/// No census is made on another system: said so, never "none found".
#[cfg(not(target_os = "macos"))]
pub fn census(_session: u32, _worktree: &Path) -> Result<Vec<Survivor>, String> {
    Err("a census of a worker daemon's processes is made on macOS only".into())
}

#[cfg(target_os = "macos")]
fn all_pids() -> Result<Vec<u32>, String> {
    // SAFETY: a null buffer asks for the count only.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Err(format!("the processes could not be listed ({})", std::io::Error::last_os_error()));
    }
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as i32;
    // SAFETY: the buffer is writable for `bytes` bytes.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if listed <= 0 {
        return Err(format!("the processes could not be listed ({})", std::io::Error::last_os_error()));
    }
    pids.truncate((listed as usize).min(pids.len()));
    Ok(pids.into_iter().filter(|pid| *pid > 0).map(|pid| pid as u32).collect())
}

#[cfg(target_os = "macos")]
fn working_directory(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
    // SAFETY: proc_pidinfo receives precisely the size of its output buffer.
    let n = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDVNODEPATHINFO, 0, info.as_mut_ptr().cast(), size) };
    if n != size {
        return None;
    }
    // SAFETY: the kernel wrote the whole structure.
    let info = unsafe { info.assume_init() };
    let bytes: Vec<u8> = info.pvi_cdir.vip_path.iter().flatten().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    (!bytes.is_empty()).then(|| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

/// How much of a command line is kept ([`command_line`]).
#[cfg(target_os = "macos")]
const COMMAND_BYTES: usize = 512;

/// The process's arguments (`KERN_PROCARGS2`), joined by spaces.
#[cfg(target_os = "macos")]
fn command_line(pid: u32) -> Option<String> {
    let mut max: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: the output is one c_int.
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&mut max as *mut libc::c_int).cast(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 || max <= 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    // SAFETY: the output allocation is writable for `size` bytes.
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    let rest = buf.get(4..size)?;
    // The executable's path, then the padding, then the arguments.
    let path_end = rest.iter().position(|b| *b == 0)?;
    let mut at = path_end;
    while rest.get(at) == Some(&0) {
        at += 1;
    }
    let args: Vec<String> = rest[at..].split(|b| *b == 0).take(argc.max(0) as usize).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
    if args.is_empty() {
        return None;
    }
    let joined = args.join(" ");
    if joined.len() <= COMMAND_BYTES {
        return Some(joined);
    }
    // Cut, and said to be.
    let end = crate::text::floor_char_boundary(&joined, COMMAND_BYTES);
    Some(format!("{}… (cut at {COMMAND_BYTES} bytes)", &joined[..end]))
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod tests {
    use super::*;

    /// This very process is alive as its own start says, and not as any
    /// other start; a pid that is gone is not alive.
    #[test]
    fn a_generation_is_alive_only_as_its_own_start() {
        let me = std::process::id();
        let info = bsd_info(me).unwrap();
        let start = format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec);
        assert_eq!(alive(&format!("{me}@boot/{start}")), Alive::Yes);
        assert_eq!(alive(&format!("{me}@boot/1.000001")), Alive::No);
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let gone = child.id();
        child.wait().unwrap();
        assert_eq!(alive(&format!("{gone}@boot/{start}")), Alive::No);
        assert_eq!(alive("not a generation"), Alive::Unknown);
    }

    /// A process whose working folder is inside the worktree is found by
    /// the census with its command line; one elsewhere is not.
    #[test]
    fn the_census_finds_a_process_working_in_the_worktree() {
        let inside = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut there = std::process::Command::new("/bin/sleep").arg("31").current_dir(inside.path()).spawn().unwrap();
        let mut away = std::process::Command::new("/bin/sleep").arg("32").current_dir(elsewhere.path()).spawn().unwrap();
        let found = census(0, inside.path()).unwrap();
        let _ = (there.kill(), away.kill(), there.wait(), away.wait());
        assert!(found.iter().any(|s| s.pid == there.id() && s.command == "/bin/sleep 31"), "{found:?}");
        assert!(!found.iter().any(|s| s.pid == away.id()), "{found:?}");
        assert_eq!(named(&[]), "none found");
        let many: Vec<Survivor> = (1..=NAMED_AT_MOST as u32 + 2).map(|pid| Survivor { pid, command: "x".into() }).collect();
        assert!(named(&many).ends_with("pid 16: x; and 2 more found, not named here"), "{}", named(&many));
    }
}
