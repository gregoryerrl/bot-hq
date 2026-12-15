//! Process identity used at handover. An unreadable process is an error.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub start: String,
    pub program: PathBuf,
}

struct Details {
    start: String,
    parent: u32,
    zombie: bool,
}

fn gone(pid: u32) -> bool {
    // SAFETY: signal zero probes the positive, validated PID.
    unsafe {
        libc::kill(pid as i32, 0) < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}

#[cfg(target_os = "macos")]
fn details(pid: u32) -> Result<Details> {
    let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: proc_pidinfo receives precisely the size of its output buffer.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            data.as_mut_ptr().cast(),
            size,
        )
    };
    if n <= 0 {
        // Keep the kernel's reason: ESRCH for a live pid means it is ending.
        return Err(anyhow::Error::new(io::Error::last_os_error())
            .context(format!("could not read process {pid}'s birth and parent")));
    }
    ensure!(n == size, "could not read process {pid}'s birth and parent");
    let data = unsafe { data.assume_init() };
    ensure!(data.pbi_pid == pid, "process identity changed during read");
    Ok(Details {
        start: format!("{}.{:06}", data.pbi_start_tvsec, data.pbi_start_tvusec),
        parent: data.pbi_ppid,
        zombie: data.pbi_status == libc::SZOMB,
    })
}

#[cfg(target_os = "macos")]
fn program(pid: u32) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the output allocation is writable for the given byte count.
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return Err(anyhow::Error::new(io::Error::last_os_error())
            .context(format!("could not read process {pid}'s executable")));
    }
    let end = buf
        .iter()
        .position(|b| *b == 0)
        .context("unterminated process path")?;
    let path = Path::new(std::ffi::OsStr::from_bytes(&buf[..end]));
    ensure!(
        path.is_absolute(),
        "process executable is not an absolute path"
    );
    Ok(path.to_owned())
}

/// The path the process was last exec'd from, still readable after the file
/// (or its folder) was deleted: the head of `KERN_PROCARGS2`, after the
/// argument count. A relative exec is recorded resolved; an absolute one as
/// it was given (`/var/…`, not `/private/var/…`). The kernel places it in the
/// process's own memory at exec, so the process itself could alter it; only
/// a path equal to an installed target makes it count as running.
#[cfg(target_os = "macos")]
fn exec_path(pid: u32) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut max: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: the output is one c_int and `size` says so.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&mut max as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    ensure!(rc == 0 && max > 0, "could not read the argument size limit");
    let mut buf = vec![0u8; max as usize];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    // SAFETY: the output allocation is writable for `size` bytes.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(anyhow::Error::new(io::Error::last_os_error())
            .context(format!("could not read process {pid}'s exec path")));
    }
    let head = buf
        .get(std::mem::size_of::<libc::c_int>()..size)
        .context("incomplete process arguments")?;
    let end = head
        .iter()
        .position(|b| *b == 0)
        .context("unterminated exec path")?;
    let path = Path::new(std::ffi::OsStr::from_bytes(&head[..end]));
    ensure!(path.is_absolute(), "exec path is not an absolute path");
    Ok(path.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn exec_path(pid: u32) -> Result<PathBuf> {
    anyhow::bail!("cannot read process {pid}'s exec path on this platform")
}

#[cfg(target_os = "linux")]
fn details(pid: u32) -> Result<Details> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    // comm is parenthesized and may itself contain spaces or ')'.
    let end = stat
        .iter()
        .rposition(|b| *b == b')')
        .context("incomplete process stat")?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])?.split_ascii_whitespace();
    let state = fields.next().context("missing process state")?;
    let parent = fields.next().context("missing process parent")?.parse()?;
    let ticks: u64 = fields
        .nth(17)
        .context("missing process start ticks")?
        .parse()?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(Details {
        start: format!("{}/{ticks}", boot.trim()),
        parent,
        zombie: state == "Z" || state == "X",
    })
}

#[cfg(target_os = "linux")]
fn program(pid: u32) -> Result<PathBuf> {
    Ok(std::fs::read_link(format!("/proc/{pid}/exe"))?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn details(_: u32) -> Result<Details> {
    anyhow::bail!("this platform cannot verify restart process identity")
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn program(_: u32) -> Result<PathBuf> {
    anyhow::bail!("this platform cannot verify restart executable paths")
}

pub fn observe(pid: u32) -> Result<Option<(Process, u32)>> {
    ensure!((1..=i32::MAX as u32).contains(&pid), "invalid process id");
    let observation = (|| {
        let before = details(pid)?;
        if before.zombie {
            return Ok(None);
        }
        // On macOS a deleted executable (ENOENT) is identified by the path
        // it was started from; birth is checked on both sides of either
        // read. Linux names it `<path> (deleted)`, and ENOENT there means gone.
        let program = match program(pid) {
            Err(error) if cfg!(target_os = "macos") && unlinked_image(&error) => {
                exec_path(pid).map(|p| real_prefix(&p)).with_context(|| {
                    format!(
                        "process {pid}'s executable was deleted and the path it was \
                         started from could not be read, so it could not be identified"
                    )
                })?
            }
            other => other?,
        };
        let after = details(pid)?;
        if after.zombie {
            return Ok(None);
        }
        ensure!(
            before.start == after.start,
            "process changed while reading its executable"
        );
        Ok(Some((
            Process {
                pid,
                start: after.start,
                program,
            },
            after.parent,
        )))
    })();
    match observation {
        Err(_) if gone(pid) || details(pid).is_ok_and(|d| d.zombie) => Ok(None),
        Err(error) if no_such_process(&error) && ending(pid) => Ok(None),
        other => other,
    }
}

/// `path` with its longest existing ancestor made canonical: the recorded
/// exec path is as given to exec (`/var/…`, not `/private/var/…`), and its
/// file, perhaps its folders too, no longer exist.
fn real_prefix(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = ancestor.canonicalize() {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_owned()
}

fn unlinked_image(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.raw_os_error() == Some(libc::ENOENT))
    })
}

fn no_such_process(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.raw_os_error() == Some(libc::ESRCH))
    })
}

/// On macOS a process that is exiting, or a zombie, still answers signal
/// zero while `proc_pidinfo` and `proc_pidpath` refuse it with ESRCH. Only
/// the kernel's own state confirms that: `ps` marks it `Z` (zombie) or with
/// the `E` flag (trying to exit, `?E` while it tears down). A pid `ps` no
/// longer lists is gone. Anything else, including a failed `ps`, stays
/// unconfirmed.
#[cfg(target_os = "macos")]
fn ending(pid: u32) -> bool {
    let Ok(out) = crate::process::command("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .output()
    else {
        return false;
    };
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    if out.status.success() {
        ending_state(stat)
    } else {
        stat.is_empty() && gone(pid)
    }
}

/// A `ps -o stat=` value: a state letter, then flag letters. A zombie
/// (`Z…`) or the `E` flag (trying to exit, as in `?E` during teardown).
fn ending_state(stat: &str) -> bool {
    stat.starts_with('Z') || stat.chars().skip(1).any(|c| c == 'E')
}

#[cfg(not(target_os = "macos"))]
fn ending(_: u32) -> bool {
    false
}

impl Process {
    pub fn current() -> Result<Self> {
        Ok(observe(std::process::id())?
            .context("running process is missing")?
            .0)
    }

    /// An exec by the same process is still alive. Only exit or reuse of
    /// its PID proves the originally recorded process has gone away.
    pub fn has_exited(&self) -> Result<bool> {
        Ok(!observe(self.pid)?.is_some_and(|(p, _)| p.start == self.start))
    }
}

/// First filter on the kernel's command name, then ask for each candidate's
/// actual executable. A hook using the installed binary can delay a swap.
/// A copied supervisor under the restart record is a different executable.
pub fn installed_apps(repo: &Path) -> Result<Vec<Process>> {
    let root = repo.canonicalize()?;
    let targets = ["debug", "release"].map(|profile| {
        let path = root.join("target").join(profile).join("bot-hq");
        path.canonicalize().unwrap_or(path)
    });
    running_images(&targets)
}

pub(super) fn running_images(targets: &[PathBuf]) -> Result<Vec<Process>> {
    let out = crate::process::command("/bin/ps")
        .args(["-axww", "-o", "pid=,comm="])
        .env("LC_ALL", "C")
        .output()?;
    ensure!(
        out.status.success(),
        "cannot check running application processes"
    );
    let mut apps = Vec::new();
    for row in out
        .stdout
        .split(|b| *b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|r| !r.is_empty())
    {
        let end = row
            .iter()
            .position(u8::is_ascii_whitespace)
            .context("incomplete application process list")?;
        let name = row[end..].trim_ascii();
        let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
        if name.rsplit(|b| *b == b'/').next() != Some(&b"bot-hq"[..]) {
            continue;
        }
        let pid = std::str::from_utf8(&row[..end])?.parse()?;
        if let Some((p, _)) = observe(pid)? {
            let path = p.program.as_os_str().as_bytes();
            let path = path.strip_suffix(b" (deleted)").unwrap_or(path);
            if targets.iter().any(|t| t.as_os_str().as_bytes() == path) {
                apps.push(p);
            }
        }
    }
    Ok(apps)
}

fn relaunch_wrapper(process: &Process, repo: &Path) -> Result<bool> {
    let out = crate::process::command("/bin/ps")
        .args(["-ww", "-p", &process.pid.to_string(), "-o", "command="])
        .output()?;
    ensure!(
        out.status.success(),
        "cannot inspect ancestor {}",
        process.pid
    );
    let line = out.stdout.trim_ascii();
    let script = repo.join("scripts/relaunch.sh");
    let contains_name = line
        .windows(b"relaunch.sh".len())
        .any(|w| w == b"relaunch.sh");
    if !contains_name {
        return Ok(false);
    }
    let bash = process
        .program
        .file_name()
        .is_some_and(|name| name == "bash");
    let rest = line
        .strip_prefix(b"bash ")
        .or_else(|| {
            line.strip_prefix(process.program.as_os_str().as_bytes())?
                .strip_prefix(b" ")
        })
        .or_else(|| started_through_a_link(line, &process.program))
        .and_then(|s| s.strip_prefix(script.as_os_str().as_bytes()))
        .and_then(|s| s.strip_prefix(b" --detached"));
    ensure!(
        bash && rest.is_some_and(|s| s.is_empty() || s.starts_with(b" ")),
        "ancestor {} names relaunch.sh in an unrecognized invocation",
        process.pid
    );
    ensure!(
        observe(process.pid)?.is_some_and(|(p, _)| p == *process),
        "ancestor changed during inspection"
    );
    Ok(true)
}

/// The rest of `line` after its first word, when that word is an absolute
/// path to `program` itself by another name: bash started through a link.
/// Linux names a process's executable by its real path, and a merged-/usr
/// system (Ubuntu since 20.04) starts `/bin/bash` as `/usr/bin/bash`, so the
/// command line and the executable no longer read alike. The first word was
/// already taken at its word as plain `bash`; this asks more of it, not less.
fn started_through_a_link<'a>(line: &'a [u8], program: &Path) -> Option<&'a [u8]> {
    let end = line.iter().position(|b| *b == b' ')?;
    let word = Path::new(std::ffi::OsStr::from_bytes(&line[..end]));
    let same = word.is_absolute()
        && word.canonicalize().ok()? == program.canonicalize().ok()?;
    same.then(|| &line[end + 1..])
}

pub fn legacy_ancestors(repo: &Path, app: &Process) -> Result<Vec<Process>> {
    let (current, mut parent) = observe(app.pid)?.context("incumbent is gone")?;
    ensure!(current == *app, "incumbent process changed");
    let mut found = Vec::new();
    for _ in 0..64 {
        if parent <= 1 {
            return Ok(found);
        }
        let (p, next) = observe(parent)?.context("ancestor exited during inspection")?;
        if relaunch_wrapper(&p, repo)? {
            found.push(p);
        }
        parent = next;
    }
    anyhow::bail!("could not identify the complete ancestor chain")
}

/// The legacy installer can spend its quiet wait before it creates an
/// owner directory. Identify that shell invocation without logging argv.
pub(super) fn legacy_install_active(local: &Path) -> Result<bool> {
    let out = crate::process::command("/bin/ps")
        .args(["-axww", "-o", "command="])
        .output()?;
    ensure!(
        out.status.success(),
        "could not check legacy restart processes"
    );
    let prefix = local.join("restart");
    for row in out.stdout.split(|b| *b == b'\n').map(<[u8]>::trim_ascii) {
        let Some((shell, rest)) = row
            .iter()
            .position(u8::is_ascii_whitespace)
            .map(|i| (&row[..i], row[i..].trim_ascii_start()))
        else {
            continue;
        };
        if shell.rsplit(|b| *b == b'/').next() != Some(&b"bash"[..]) {
            continue;
        }
        let Some(tail) = rest.strip_prefix(prefix.as_os_str().as_bytes()) else {
            continue;
        };
        let digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && tail.get(digits) == Some(&b'-')
            && tail[digits + 1..]
                .split(|b| b.is_ascii_whitespace())
                .next()
                .is_some_and(|s| s.ends_with(b".sh"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What `./start` runs that writes the installed executable or its
/// frontend: the launcher itself (a shell running `./start` or the
/// checkout's `start`), `cargo`, `rustc`, `npm run`, and `node` running
/// `tsc`, `vite` or the import-cycle check. Other node and npm processes
/// (MCP servers, Codex) are not builds.
fn checkout_build(command: &str, repo: &Path) -> bool {
    let words: Vec<&str> = command.split_ascii_whitespace().collect();
    let Some(first) = words.first() else {
        return false;
    };
    let base = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
    let start = repo.join("start");
    match base(first).as_str() {
        "cargo" | "rustc" => true,
        "npm" => words.get(1) == Some(&"run"),
        "node" => words[1..].iter().any(|w| {
            w.ends_with("/tsc") || w.ends_with("/vite") || base(w) == "check-import-cycles.mjs"
        }),
        "bash" | "sh" | "zsh" => words[1..]
            .iter()
            .any(|w| *w == "./start" || Path::new(w) == start),
        _ => false,
    }
}

/// Processes of `listed` (pid, command line) that are builds or launchers
/// working in `repo` or anywhere below it. One whose working directory cannot
/// be read while it still runs (not exiting, not a zombie) counts as one. A census, not a lock: an
/// unmodified launcher can start right after it.
fn builds_in(
    repo: &Path,
    listed: &[(u32, String)],
    cwd: impl Fn(u32) -> Option<PathBuf>,
) -> Vec<String> {
    let root = repo.canonicalize().unwrap_or_else(|_| repo.to_owned());
    let mut found = Vec::new();
    for (pid, command) in listed {
        if !checkout_build(command, &root) && !checkout_build(command, repo) {
            continue;
        }
        match cwd(*pid) {
            Some(dir) => {
                let dir = dir.canonicalize().unwrap_or(dir);
                if dir.starts_with(&root) {
                    found.push(format!("pid {pid}"));
                }
            }
            // An exiting or zombie process answers signal 0 but not
            // proc_pidinfo: it has ended, it is not unreadable.
            None if !gone(*pid) && !ending(*pid) => {
                found.push(format!("pid {pid} (working directory unreadable)"))
            }
            None => (),
        }
    }
    found
}

#[cfg(target_os = "macos")]
fn working_directory(pid: u32) -> Option<PathBuf> {
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
    // SAFETY: proc_pidinfo receives precisely the size of its output buffer.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let raw = &info.pvi_cdir.vip_path;
    let bytes: Vec<u8> = raw
        .iter()
        .flatten()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

#[cfg(target_os = "linux")]
fn working_directory(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn working_directory(_: u32) -> Option<PathBuf> {
    None
}

/// The builds and launchers that run in the installed checkout now, for a
/// refusal before the installed executable is replaced by hand.
pub(super) fn checkout_builds(repo: &Path) -> Result<Vec<String>> {
    let out = crate::process::command("/bin/ps")
        .args(["-axww", "-o", "pid=,command="])
        .env("LC_ALL", "C")
        .output()?;
    ensure!(out.status.success(), "cannot check running build processes");
    let me = std::process::id();
    let listed: Vec<(u32, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|row| {
            let row = row.trim_start();
            let end = row.find(char::is_whitespace)?;
            let pid = row[..end].parse().ok()?;
            (pid != me).then(|| (pid, row[end..].trim().to_owned()))
        })
        .collect();
    Ok(builds_in(repo, &listed, working_directory))
}

/// What a person may be told about a `restart38.owner` directory.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LegacyOwner {
    Absent,
    /// Why it may still be in use, or why that cannot be confirmed.
    Held(String),
    /// Its recorded owner ended, and no legacy script, bot-hq, build or
    /// launcher of the checkout runs: a killed restart left it behind.
    Left {
        pid: u32,
        started: String,
    },
}

/// Reads `restart38.owner/owner` (`[word] <pid> <ps lstart>`, as legacy
/// installers and recoveries write it). `Left` needs every check to answer:
/// the owner's pid is gone (a pid that runs under another start time may be
/// a reused pid and stays unconfirmed), and no legacy script, installed
/// bot-hq, build or `./start` of the checkout runs. It removes nothing.
pub(super) fn legacy_owner(local: &Path, repo: &Path) -> LegacyOwner {
    let dir = local.join("restart38.owner");
    let held = |why: String| LegacyOwner::Held(why);
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return LegacyOwner::Absent,
        Err(e) => return held(format!("{} could not be read: {e}", dir.display())),
        Ok(meta) if !meta.is_dir() => return held(format!("{} is not a directory", dir.display())),
        Ok(_) => (),
    }
    let file = dir.join("owner");
    let text = match std::fs::symlink_metadata(&file) {
        Ok(meta) if meta.is_file() && meta.len() <= 512 => std::fs::read_to_string(&file).ok(),
        _ => None,
    };
    let Some(text) = text else {
        return held(format!("its owner is not recorded in {}", file.display()));
    };
    // `[word] <pid> <start>`: the start keeps the spacing `ps` gave it.
    let split = |s: &str| {
        let s = s.trim_start();
        s.split_once(char::is_whitespace)
            .map_or((s.to_owned(), String::new()), |(a, b)| {
                (a.to_owned(), b.trim().to_owned())
            })
    };
    let (first, rest) = split(text.trim());
    let (word, started) = if first.parse::<u32>().is_ok() {
        (first, rest)
    } else {
        split(&rest)
    };
    let Some(pid) = word.parse::<u32>().ok().filter(|p| *p > 1) else {
        return held(format!(
            "its owner record {:?} is not understood",
            text.trim()
        ));
    };
    let shown = if started.is_empty() {
        format!("pid {pid}")
    } else {
        format!("pid {pid} (started {started})")
    };
    match start_text(pid) {
        Ok(None) => (),
        Ok(Some(now)) if same_start(&now, &started) => {
            return held(format!("its owner, {shown}, still runs"))
        }
        Ok(Some(_)) => {
            return held(format!(
                "pid {pid} runs under another start time, so its owner, {shown}, cannot be confirmed ended"
            ))
        }
        Err(e) => return held(format!("its owner, {shown}, could not be checked: {e:#}")),
    }
    let ended = format!("its owner, {shown}, has ended");
    match legacy_install_active(local) {
        Ok(false) => (),
        Ok(true) => return held(format!("{ended}, but a legacy restart script still runs")),
        Err(e) => {
            return held(format!(
                "{ended}, but legacy restart scripts could not be checked: {e:#}"
            ))
        }
    }
    match legacy_wrappers(local, repo) {
        Ok(found) if found.is_empty() => (),
        Ok(found) => {
            return held(format!(
                "{ended}, but a legacy start or relaunch wrapper still runs ({})",
                found.join(", ")
            ))
        }
        Err(e) => {
            return held(format!(
                "{ended}, but legacy wrappers could not be checked: {e:#}"
            ))
        }
    }
    match installed_apps(repo) {
        Ok(apps) if apps.is_empty() => (),
        Ok(apps) => {
            let pids: Vec<_> = apps.iter().map(|p| p.pid.to_string()).collect();
            return held(format!(
                "{ended}, but bot-hq runs (pid {})",
                pids.join(", ")
            ));
        }
        Err(e) => return held(format!("{ended}, but bot-hq could not be checked: {e:#}")),
    }
    match checkout_builds(repo) {
        Ok(builds) if builds.is_empty() => LegacyOwner::Left { pid, started },
        Ok(builds) => held(format!(
            "{ended}, but a build or ./start still runs in {} ({})",
            repo.display(),
            builds.join(", ")
        )),
        Err(e) => held(format!("{ended}, but builds could not be checked: {e:#}")),
    }
}

/// A legacy installer's start wrapper (`<local>/start-or-restore-<sha>.sh`)
/// or its detached `<repo>/scripts/relaunch.sh`: either can still back up,
/// restore or run `./start` after the owner that started it died. A
/// relative path may belong to this installation and counts too.
fn legacy_wrapper(command: &str, local: &[PathBuf], repo: &[PathBuf]) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    let script = |w: &str, dirs: &[PathBuf], name: &dyn Fn(&str) -> bool| {
        let path = Path::new(w);
        let file = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
        name(file)
            && (!w.starts_with('/') || path.parent().is_some_and(|p| dirs.iter().any(|d| d == p)))
    };
    let start = |f: &str| f.starts_with("start-or-restore-") && f.ends_with(".sh");
    let scripts: Vec<PathBuf> = repo.iter().map(|r| r.join("scripts")).collect();
    let relaunch = |f: &str| f == "relaunch.sh";
    words.iter().take(2).any(|w| script(w, local, &start))
        || (words.contains(&"--detached")
            && words.iter().take(2).any(|w| {
                script(w, &scripts, &relaunch)
                    && (w.starts_with('/') || w.ends_with("scripts/relaunch.sh"))
            }))
}

/// Both the given and the resolved form of a directory, as `ps` may show either.
fn forms(dir: &Path) -> Vec<PathBuf> {
    let mut all = vec![dir.to_path_buf()];
    if let Ok(real) = dir.canonicalize() {
        if real != dir {
            all.push(real);
        }
    }
    all
}

/// This installation's legacy start and relaunch wrappers running now, for
/// the attended removal of a left `restart38.owner` only. Restart admission
/// keeps using `legacy_install_active`: a running app's launch chain holds them.
fn legacy_wrappers(local: &Path, repo: &Path) -> Result<Vec<String>> {
    let out = crate::process::command("/bin/ps")
        .args(["-axww", "-o", "pid=,command="])
        .env("LC_ALL", "C")
        .output()?;
    ensure!(out.status.success(), "cannot check legacy wrappers");
    let me = std::process::id();
    let (local, repo) = (forms(local), forms(repo));
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|row| {
            let row = row.trim_start();
            let end = row.find(char::is_whitespace)?;
            let pid: u32 = row[..end].parse().ok()?;
            (pid != me && legacy_wrapper(row[end..].trim(), &local, &repo))
                .then(|| format!("pid {pid}"))
        })
        .collect())
}

/// Whether two `ps -o lstart=` texts name the same instant, whichever
/// locale printed them (`Thu Dec  3 …` in C, `Thu  3 Dec …` day-first).
fn same_start(a: &str, b: &str) -> bool {
    let words = |s: &str| {
        let mut w: Vec<String> = s.split_whitespace().map(str::to_owned).collect();
        w.sort_unstable();
        w
    };
    words(a) == words(b)
}

/// A process's start time as `ps -o lstart=` prints it, the form a legacy
/// installer records; `None` when no process has that pid.
pub(super) fn start_text(pid: u32) -> Result<Option<String>> {
    let out = crate::process::command("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && !text.is_empty() {
        return Ok(Some(text));
    }
    ensure!(gone(pid), "could not read the start time of pid {pid}");
    Ok(None)
}

/// Only for the legacy wrappers recorded in the incumbent's ancestor chain.
/// The caller has already observed the app's exit and waited its grace.
pub(super) fn retire_legacy(repo: &Path, process: &Process) -> Result<()> {
    if process.has_exited()? {
        return Ok(());
    }
    ensure!(
        installed_apps(repo)?.is_empty(),
        "an application is running"
    );
    let verify = || -> Result<()> {
        ensure!(
            relaunch_wrapper(process, repo)?,
            "legacy supervisor invocation changed"
        );
        ensure!(
            observe(process.pid)?.is_some_and(|(p, _)| p == *process),
            "legacy supervisor identity changed"
        );
        Ok(())
    };
    verify()?;
    // Obtain a process-bound signal handle *before* the final identity
    // check. An exit and PID reuse after that check cannot redirect the signal.
    match retire_bound(process.pid, verify) {
        Err(_) if process.has_exited()? => Ok(()),
        result => result,
    }
}

#[cfg(target_os = "linux")]
fn retire_bound(pid: u32, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pidfd_open returns a new owned descriptor on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    verify()?;
    // SAFETY: the kernel binds this signal to the process the fd names.
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn retire_bound(pid: u32, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    // libproc takes a kernel-issued task audit token. A task name port
    // suffices to ask for the token; never fall back to signalling a bare PID.
    unsafe extern "C" {
        fn task_name_for_pid(
            host: libc::mach_port_t,
            pid: i32,
            name: *mut libc::mach_port_t,
        ) -> i32;
        fn mach_port_deallocate(host: libc::mach_port_t, name: libc::mach_port_t) -> i32;
        fn proc_signal_with_audittoken(token: *const [u32; 8], signal: i32) -> i32;
    }
    let mut name = 0;
    #[allow(deprecated)]
    let host = unsafe { libc::mach_task_self() };
    // SAFETY: name is writable and receives a send right only on success.
    ensure!(
        unsafe { task_name_for_pid(host, pid as i32, &mut name) } == 0,
        "cannot obtain a process-bound handle for the legacy wrapper"
    );
    let mut token = [0u32; 8];
    let mut words = token.len() as libc::mach_msg_type_number_t;
    // TASK_AUDIT_TOKEN from the platform SDK's mach/task_info.h.
    let result = unsafe { libc::task_info(name, 15, token.as_mut_ptr().cast(), &mut words) };
    unsafe {
        mach_port_deallocate(host, name);
    }
    ensure!(
        result == 0 && words as usize == token.len(),
        "cannot verify the legacy wrapper's process token"
    );
    verify()?;
    // SAFETY: pass back the unmodified kernel token obtained above.
    ensure!(
        unsafe { proc_signal_with_audittoken(&token, libc::SIGKILL) } == 0,
        "the kernel refused to stop the verified legacy wrapper"
    );
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn retire_bound(_: u32, _: impl FnOnce() -> Result<()>) -> Result<()> {
    anyhow::bail!("this platform cannot safely stop a legacy wrapper")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observes_birth_and_executable_and_distinguishes_reuse() {
        let process = Process::current().unwrap();
        assert_eq!(
            process.program.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert!(!process.has_exited().unwrap());
        assert!(Process {
            start: "different birth".into(),
            ..process
        }
        .has_exited()
        .unwrap());
        assert!(observe(0).is_err());
    }

    #[test]
    fn a_reaped_child_is_gone() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("10")
            .spawn()
            .unwrap();
        let process = observe(child.id()).unwrap().unwrap().0;
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(process.has_exited().unwrap());
    }

    #[test]
    fn only_a_zombie_or_an_exiting_process_counts_as_ending() {
        // The state letter, then flags: `E` (trying to exit) is a flag.
        for yes in ["?E", "Z", "Z+", "ZE", "SE", "RE+"] {
            assert!(ending_state(yes), "{yes}");
        }
        for no in ["S+", "R", "Ss", "U", "?", ""] {
            assert!(!ending_state(no), "{no}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unreaped_ended_child_counts_as_exited_not_as_unreadable() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let recorded = observe(pid).unwrap().unwrap().0;
        // SAFETY: the child this test started and has not reaped.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let stat = || {
            let out = std::process::Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stat().starts_with('Z') && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(stat().starts_with('Z'), "{}", stat());
        assert!(!gone(pid), "a zombie still answers signal zero");
        let seen = observe(pid);
        let exited = recorded.has_exited();
        child.wait().unwrap();
        assert!(matches!(seen, Ok(None)), "{seen:?}");
        assert!(matches!(exited, Ok(true)), "{exited:?}");
        // A pid that cannot be read for another reason stays an error.
        assert!(observe(1).is_err());
    }

    #[test]
    fn counts_the_sandbox_installed_executable_even_with_arguments() {
        let fixture = tempfile::tempdir().unwrap();
        let binary = fixture.path().join("target/release/bot-hq");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        // A link: on macOS a copied platform binary is killed at exec.
        std::os::unix::fs::symlink("/bin/sleep", &binary).unwrap();
        let mut child = std::process::Command::new(&binary)
            .arg("10")
            .spawn()
            .unwrap();
        // The link resolves to /bin/sleep, so another test's linked fixture
        // app may be listed too: look for this child only.
        let pids = || -> Vec<u32> {
            installed_apps(fixture.path())
                .unwrap()
                .iter()
                .map(|p| p.pid)
                .collect()
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut seen = pids();
        while !seen.contains(&child.id()) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
            seen = pids();
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(seen.contains(&child.id()), "{seen:?}");
        assert!(!pids().contains(&child.id()));
    }

    #[test]
    fn a_deleted_path_keeps_its_existing_ancestors_made_canonical() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(real.join("here")).unwrap();
        std::os::unix::fs::symlink(real.join("here"), real.join("link")).unwrap();
        let gone = tmp.path().join("link/target/release/bot-hq");
        assert_eq!(real_prefix(&gone), real.join("here/target/release/bot-hq"));
        assert_eq!(real_prefix(&real.join("here")), real.join("here"));
    }

    /// A real executable of its own (a copied platform binary is killed at
    /// exec on macOS), so deleting its file leaves a live, unlinked image.
    #[cfg(target_os = "macos")]
    fn own_sleeper(dir: &Path) -> PathBuf {
        let source = dir.join("sleeper.c");
        std::fs::write(
            &source,
            "#include <unistd.h>\nint main(){write(1,\"r\",1);sleep(30);return 0;}\n",
        )
        .unwrap();
        let out = dir.join("sleeper");
        let built = std::process::Command::new("cc")
            .arg(&source)
            .arg("-o")
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        out
    }

    #[cfg(target_os = "macos")]
    fn plain_copy(from: &Path, to: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(to, std::fs::read(from).unwrap()).unwrap();
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Starts `file` (a copy of the sleeper), then deletes the file.
    #[cfg(target_os = "macos")]
    fn unlinked(sleeper: &Path, file: &Path) -> std::process::Child {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // A byte copy: a clone (what fs::copy makes here) is killed once its
        // file is deleted, which would leave nothing to identify.
        plain_copy(sleeper, file);
        let mut child = std::process::Command::new(file)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Its first write says main runs: deleting the file while the
        // loader still pages it in kills the process.
        let mut byte = [0u8; 1];
        std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut byte).unwrap();
        std::fs::remove_file(file).unwrap();
        child
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_stranger_whose_file_was_deleted_is_skipped_and_the_app_still_counted() {
        let tmp = tempfile::tempdir().unwrap();
        let sleeper = own_sleeper(tmp.path());
        let mut stranger = unlinked(&sleeper, &tmp.path().join("gone/bot-hq"));
        let repo = tmp.path().join("checkout");
        let binary = repo.join("target/release/bot-hq");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        plain_copy(&sleeper, &binary);
        let mut app = std::process::Command::new(&binary)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut seen = installed_apps(&repo);
        while !seen
            .as_ref()
            .is_ok_and(|s| s.iter().any(|p| p.pid == app.id()))
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
            seen = installed_apps(&repo);
        }
        for child in [&mut stranger, &mut app] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let seen: Vec<u32> = seen.unwrap().iter().map(|p| p.pid).collect();
        assert!(seen.contains(&app.id()), "{seen:?}");
        assert!(!seen.contains(&stranger.id()), "{seen:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_app_whose_installed_file_was_deleted_still_counts_as_running() {
        let tmp = tempfile::tempdir().unwrap();
        let sleeper = own_sleeper(tmp.path());
        let repo = tmp.path().join("checkout");
        let mut app = unlinked(&sleeper, &repo.join("target/release/bot-hq"));
        let seen = installed_apps(&repo);
        app.kill().unwrap();
        app.wait().unwrap();
        let seen = seen.unwrap();
        let found = seen.iter().find(|p| p.pid == app.id()).expect("counted");
        assert_eq!(
            found.program,
            repo.canonicalize().unwrap().join("target/release/bot-hq")
        );
    }

    #[test]
    fn only_what_start_runs_counts_as_a_checkout_build() {
        let repo = Path::new("/r/bot-hq");
        for yes in [
            "/Users/u/.rustup/toolchains/x/bin/cargo build --release",
            "rustc --crate-name bot_hq src/lib.rs",
            "npm run build",
            "node /r/bot-hq/frontend/node_modules/.bin/vite build",
            "node node_modules/typescript/bin/tsc --noEmit",
            "node scripts/check-import-cycles.mjs src",
            "/bin/bash ./start --release",
            "bash /r/bot-hq/start",
        ] {
            assert!(checkout_build(yes, repo), "{yes}");
        }
        for no in [
            "node /u/.nvm/bin/codex app-server --listen stdio://",
            "npm exec @scope/mcp-server",
            "bash /private/tmp/r37test/start --release",
            "/bin/sleep 30",
            "",
        ] {
            assert!(!checkout_build(no, repo), "{no}");
        }
    }

    #[test]
    fn a_legacy_start_or_relaunch_wrapper_counts_for_this_installation_only() {
        let local = [PathBuf::from("/u/.bot-hq/.local")];
        let repo = [PathBuf::from("/u/Projects/bot-hq")];
        for yes in [
            "bash /u/.bot-hq/.local/start-or-restore-a384289.sh --release",
            "/bin/bash /u/Projects/bot-hq/scripts/relaunch.sh --detached --from s-1 --delay 0",
            "bash scripts/relaunch.sh --detached",
            "bash ./start-or-restore-a384289.sh --release",
        ] {
            assert!(legacy_wrapper(yes, &local, &repo), "{yes}");
        }
        for no in [
            "bash /u/Projects/bot-hq/scripts/relaunch.sh",
            "bash /other/bot-hq/scripts/relaunch.sh --detached",
            "bash /other/.local/start-or-restore-a384289.sh --release",
            "bash /u/.bot-hq/.local/restart45-a384289.sh",
            "vim /u/.bot-hq/.local/start-or-restore-a384289.sh.bak",
            "/bin/sleep 30",
            "",
        ] {
            assert!(!legacy_wrapper(no, &local, &repo), "{no}");
        }
    }

    /// Children this test started, ended and reaped whatever the outcome.
    struct Started(Vec<std::process::Child>);
    impl Drop for Started {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_build_or_launcher_counts_only_in_the_checkout_and_an_unreadable_one_counts() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let (repo, other, bin) = (root.join("checkout"), root.join("other"), root.join("bin"));
        for dir in [&repo, &repo.join("frontend"), &other, &bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink("/bin/sleep", bin.join("cargo")).unwrap();
        // A builtin keeps the launcher itself running, with no child of its own.
        std::fs::write(repo.join("start"), "read -r -t 30 line\n").unwrap();
        let cargo_in = |dir: &Path| {
            std::process::Command::new(bin.join("cargo"))
                .arg("30")
                .current_dir(dir)
                .spawn()
                .unwrap()
        };
        let mut started = Started(vec![cargo_in(&other)]);
        let elsewhere = started.0[0].id();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            checkout_builds(&repo).unwrap().is_empty(),
            "an unrelated build"
        );
        started.0.push(cargo_in(&repo.join("frontend")));
        std::fs::create_dir_all(repo.join("src/restart")).unwrap();
        started.0.push(cargo_in(&repo.join("src/restart")));
        started.0.push(
            std::process::Command::new("/bin/bash")
                .arg("./start")
                .current_dir(&repo)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let (build, below, launcher) = (started.0[1].id(), started.0[2].id(), started.0[3].id());
        std::thread::sleep(std::time::Duration::from_millis(100));
        let found = checkout_builds(&repo).unwrap();
        assert!(found.contains(&format!("pid {build}")), "{found:?}");
        assert!(found.contains(&format!("pid {launcher}")), "{found:?}");
        assert!(
            found.contains(&format!("pid {below}")),
            "a build from a subdirectory: {found:?}"
        );
        assert!(!found
            .iter()
            .any(|p| p.starts_with(&format!("pid {elsewhere}"))));
        // A matching process whose directory cannot be read counts while it runs.
        let listed = [(elsewhere, format!("{} 30", bin.join("cargo").display()))];
        assert_eq!(
            builds_in(&repo, &listed, |_| None),
            [format!("pid {elsewhere} (working directory unreadable)")]
        );
        drop(started);
        assert!(
            builds_in(&repo, &listed, |_| None).is_empty(),
            "a gone process"
        );
        assert!(checkout_builds(&repo).unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_ending_build_whose_directory_cannot_be_read_does_not_count() {
        let repo = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        // Killed and not reaped: a zombie still answers signal 0.
        child.kill().unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ending(child.id()) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let listed = [(child.id(), "cargo build --release".to_owned())];
        let found = builds_in(repo.path(), &listed, |_| None);
        child.wait().unwrap();
        assert!(found.is_empty(), "{found:?}");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_left_legacy_owner_is_named_only_once_its_owner_and_every_launcher_or_build_are_gone() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let (local, repo, bin) = (root.join("local"), root.join("checkout"), root.join("bin"));
        for dir in [&local, &repo, &bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let held = |want: &str| match legacy_owner(&local, &repo) {
            LegacyOwner::Held(why) => assert!(why.contains(want), "{why}"),
            other => panic!("expected held ({want}), got {other:?}"),
        };
        assert_eq!(legacy_owner(&local, &repo), LegacyOwner::Absent);
        let marker = local.join("restart38.owner");
        std::fs::create_dir(&marker).unwrap();
        held("its owner is not recorded");
        let ticket = |text: String| std::fs::write(marker.join("owner"), text + "\n").unwrap();
        ticket("unexpected".into());
        held("not understood");
        // The owner runs: this test's own process, as an installer records it.
        let me = std::process::id();
        let mine = start_text(me).unwrap().unwrap();
        ticket(format!("{me} {mine}"));
        held("still runs");
        // ... also in the day-first form of the installer's own locale.
        let words: Vec<&str> = mine.split_whitespace().collect();
        let day_first = [words[0], words[2], words[1], words[3], words[4]].join(" ");
        ticket(format!("{me} {day_first}"));
        held("still runs");
        // A pid with another start time may be a reused pid or another clock.
        ticket(format!("{me} Thu Jan  1 00:00:00 1970"));
        held("cannot be confirmed");
        // An owner that ended, as a recovery records it.
        let mut ended = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let (pid, at) = (ended.id(), start_text(ended.id()).unwrap().unwrap());
        ended.kill().unwrap();
        ended.wait().unwrap();
        ticket(format!("recover {pid} {at}"));
        assert_eq!(
            legacy_owner(&local, &repo),
            LegacyOwner::Left {
                pid,
                started: at.clone()
            }
        );
        // ... but not while a legacy script, a build or a launcher runs.
        std::fs::write(local.join("restart45-abc1234.sh"), "read -r -t 30 line\n").unwrap();
        let script = Started(vec![std::process::Command::new("/bin/bash")
            .arg(local.join("restart45-abc1234.sh"))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()]);
        std::thread::sleep(std::time::Duration::from_millis(100));
        held("a legacy restart script still runs");
        drop(script);
        // A start wrapper the dead owner started, between its steps.
        std::fs::write(
            local.join("start-or-restore-abc1234.sh"),
            "read -r -t 30 line\n",
        )
        .unwrap();
        let wrapper = Started(vec![std::process::Command::new("/bin/bash")
            .arg(local.join("start-or-restore-abc1234.sh"))
            .arg("--release")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()]);
        std::thread::sleep(std::time::Duration::from_millis(100));
        held("a legacy start or relaunch wrapper still runs");
        drop(wrapper);
        std::os::unix::fs::symlink("/bin/sleep", bin.join("cargo")).unwrap();
        let build = Started(vec![std::process::Command::new(bin.join("cargo"))
            .arg("30")
            .current_dir(&repo)
            .spawn()
            .unwrap()]);
        std::thread::sleep(std::time::Duration::from_millis(100));
        held("a build or ./start still runs");
        drop(build);
        assert!(matches!(
            legacy_owner(&local, &repo),
            LegacyOwner::Left { .. }
        ));
        // Nothing here removes it.
        assert!(marker.join("owner").exists());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_verified_legacy_wrapper_can_be_retired_without_targeting_another_process() {
        let fixture = tempfile::tempdir().unwrap();
        let repo = fixture.path().canonicalize().unwrap();
        std::fs::create_dir(repo.join("scripts")).unwrap();
        let wrapper = repo.join("scripts/relaunch.sh");
        // The script marks that it has begun with a builtin, which starts no
        // process, and only then waits: nothing of bash's own start is
        // observed (feedback #202).
        std::fs::write(&wrapper, ": > \"$0.ready\"\nread -r -t 15 line\n").unwrap();
        // Killed and reaped whatever ends this test.
        let mut child = Started(vec![std::process::Command::new("/bin/bash")
            .arg(&wrapper)
            .arg("--detached")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()]);
        let pid = child.0[0].id();
        let ready = repo.join("scripts/relaunch.sh.ready");
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            assert!(
                child.0[0].try_wait().unwrap().is_none(),
                "the fixture's bash ended before its script began"
            );
            assert!(
                std::time::Instant::now() < limit,
                "the fixture's bash had not begun its script after 20 s"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let process = observe(pid).unwrap().unwrap().0;
        let wrong = Process {
            program: repo.join("other"),
            ..process.clone()
        };
        assert!(retire_legacy(&repo, &wrong).is_err());
        assert!(child.0[0].try_wait().unwrap().is_none());
        if let Err(refused) = retire_legacy(&repo, &process) {
            // Say what was seen while the child still runs, so a refusal can be read.
            let now = observe(pid);
            let ps = crate::process::command("/bin/ps")
                .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
            panic!("{refused:#}\nobserved before: {process:?}\nobserved now: {now:?}\nps: {ps:?}");
        }
        // Retired, not run out: the fixture's own `read -t 15` would end it with a status.
        use std::os::unix::process::ExitStatusExt;
        let ended = child.0[0].wait().unwrap();
        assert_eq!(ended.signal(), Some(libc::SIGKILL), "{ended:?}");
    }

    /// Ubuntu 22.04 starts `/bin/bash` as `/usr/bin/bash`: the command line
    /// names a link, the executable its target. A link of our own makes that
    /// shape on any system. Another script that is also named relaunch.sh,
    /// and another executable, are still refused.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_legacy_wrapper_whose_bash_was_started_through_a_link_is_recognised() {
        let fixture = tempfile::tempdir().unwrap();
        let repo = fixture.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join("scripts")).unwrap();
        std::fs::create_dir_all(repo.join("elsewhere/scripts")).unwrap();
        let link = repo.join("bash");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        for wrapper in [repo.join("scripts/relaunch.sh"), repo.join("elsewhere/scripts/relaunch.sh")] {
            std::fs::write(&wrapper, "read -r -t 15 line\n").unwrap();
        }
        let start = |wrapper: &Path| {
            std::process::Command::new(&link)
                .arg(wrapper)
                .arg("--detached")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };

        let mut other = start(&repo.join("elsewhere/scripts/relaunch.sh"));
        let elsewhere = observe(other.id()).unwrap().unwrap().0;
        let refused = relaunch_wrapper(&elsewhere, &repo);
        let _ = other.kill();
        other.wait().unwrap();
        assert!(refused.is_err(), "another relaunch.sh was taken for the repository's");

        let mut child = start(&repo.join("scripts/relaunch.sh"));
        let process = observe(child.id()).unwrap().unwrap().0;
        assert_ne!(process.program, link, "the executable is named by its real path");
        let wrong = Process {
            program: repo.join("other"),
            ..process.clone()
        };
        let recognised = (relaunch_wrapper(&wrong, &repo), relaunch_wrapper(&process, &repo));
        let _ = child.kill();
        child.wait().unwrap();
        assert!(recognised.0.is_err(), "another executable was accepted");
        assert!(recognised.1.unwrap(), "the repository's wrapper started through a link");
    }
}
