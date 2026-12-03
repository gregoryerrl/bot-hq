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
    ensure!(n > 0, "could not read process {pid}'s executable");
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
        let program = program(pid)?;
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
        other => other,
    }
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
/// be read while it still runs counts as one. A census, not a lock: an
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
            None if !gone(*pid) => found.push(format!("pid {pid} (working directory unreadable)")),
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
    fn counts_the_sandbox_installed_executable_even_with_arguments() {
        let fixture = tempfile::tempdir().unwrap();
        let binary = fixture.path().join("target/release/bot-hq");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::copy("/bin/sleep", &binary).unwrap();
        let mut child = std::process::Command::new(&binary)
            .arg("10")
            .spawn()
            .unwrap();
        let seen = installed_apps(fixture.path());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            seen.unwrap().iter().map(|p| p.pid).collect::<Vec<_>>(),
            [child.id()]
        );
        assert!(installed_apps(fixture.path()).unwrap().is_empty());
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

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_verified_legacy_wrapper_can_be_retired_without_targeting_another_process() {
        let fixture = tempfile::tempdir().unwrap();
        let repo = fixture.path().canonicalize().unwrap();
        std::fs::create_dir(repo.join("scripts")).unwrap();
        let wrapper = repo.join("scripts/relaunch.sh");
        std::fs::write(&wrapper, "read -r -t 15 line\n").unwrap();
        let mut child = std::process::Command::new("/bin/bash")
            .arg(&wrapper)
            .arg("--detached")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let process = observe(child.id()).unwrap().unwrap().0;
        let wrong = Process {
            program: repo.join("other"),
            ..process.clone()
        };
        assert!(retire_legacy(&repo, &wrong).is_err());
        assert!(child.try_wait().unwrap().is_none());
        let stopped = retire_legacy(&repo, &process);
        if stopped.is_err() {
            let _ = child.kill();
        }
        child.wait().unwrap();
        stopped.unwrap();
    }
}
