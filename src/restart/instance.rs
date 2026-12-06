//! The data home's own lock, `.local/instance.lock`, and the marker of a
//! database restore in progress, `.local/restore-in-progress`.
//!
//! Every GUI of this build or later takes a shared `flock` on the lock file
//! before it opens either database and holds it for its life. A restorer, or
//! a supervisor between its database copies and the candidate it launches,
//! holds it exclusively, so no such GUI (from any checkout or bundle) can
//! start meanwhile. It hands the exclusive lock to the build it launches as
//! descriptor 3, with `BOT_HQ_INSTANCE_LOCK=inherited`: that build claims its
//! ordinary pid lock first and only then turns the lock shared, so no other
//! GUI fits in between. Builds older than this one take neither the lock nor
//! the marker: they are outside the guarantee, and the restore says so.
use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Set in a launch that receives the exclusive lock as descriptor 3.
pub(crate) const INHERITED_ENV: &str = "BOT_HQ_INSTANCE_LOCK";
/// The descriptor a launch receives the lock on.
pub(crate) const INHERITED_FD: i32 = 3;

pub(crate) fn lock_path(local: &Path) -> PathBuf {
    local.join("instance.lock")
}

pub(crate) fn marker_path(local: &Path) -> PathBuf {
    local.join("restore-in-progress")
}

/// Open (creating it) the data home's lock file. Never a symlink.
pub(crate) fn open(local: &Path) -> Result<File> {
    let path = lock_path(local);
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("cannot open the data home's lock {}", path.display()))
}

/// `flock` without waiting: `Ok(false)` when another holder conflicts.
pub(crate) fn try_lock(file: &File, kind: i32) -> Result<bool> {
    loop {
        // SAFETY: an advisory lock on a descriptor this process owns.
        if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return Ok(false),
            _ => return Err(error.into()),
        }
    }
}

fn identity(file: &File) -> Result<(u64, u64)> {
    let md = file.metadata()?;
    Ok((md.dev(), md.ino()))
}

/// A GUI's hold on the data home, for its whole life.
pub struct GuiInstance {
    file: File,
    inherited: bool,
}

impl GuiInstance {
    /// Taken before either database is opened. An ordinary launch takes the
    /// shared lock itself; a launch handed the exclusive lock checks that
    /// descriptor 3 is this data home's lock file and keeps it exclusive
    /// until [`claimed_data_home`](Self::claimed_data_home). Any failure is a
    /// refusal to start, never a silent skip.
    pub fn enter(local: &Path) -> Result<Self> {
        let inherited = std::env::var_os(INHERITED_ENV).is_some_and(|v| v == "inherited");
        // Taken out of this process's environment at once (still one thread
        // here): what this GUI starts must not claim a descriptor it lacks.
        std::env::remove_var(INHERITED_ENV);
        if inherited {
            // Descriptor 3 is taken over BEFORE anything here can open a
            // file: were it closed, the next open would be given number 3.
            // SAFETY: duplicates descriptor 3 (if open) to a new close-on-exec
            // number this process owns; the original is then closed, unowned.
            let dup = unsafe { libc::fcntl(INHERITED_FD, libc::F_DUPFD_CLOEXEC, INHERITED_FD + 1) };
            ensure!(
                dup >= 0,
                "bot-hq was launched with the data home's lock, but descriptor {INHERITED_FD} \
                 is not open: {}",
                io::Error::last_os_error()
            );
            // SAFETY: `dup` is a fresh descriptor owned by nothing else.
            let file = unsafe { File::from_raw_fd(dup) };
            // SAFETY: closes the inherited number; the duplicate keeps the file.
            unsafe { libc::close(INHERITED_FD) };
            let named = open(local)?;
            ensure!(
                identity(&file)? == identity(&named)?,
                "bot-hq was launched with the data home's lock, but descriptor {INHERITED_FD} \
                 is not {}",
                lock_path(local).display()
            );
            // Exclusive already, through the launcher's hold: confirm it.
            ensure!(
                try_lock(&file, libc::LOCK_EX)?,
                "bot-hq was launched with the data home's lock, but it is not held exclusively"
            );
            return Ok(Self {
                file,
                inherited: true,
            });
        }
        let named = open(local)?;
        if !try_lock(&named, libc::LOCK_SH)? {
            bail!(
                "a database restore or a database upgrade holds this data home ({}); \
                 bot-hq will start when it is done{}",
                lock_path(local).display(),
                in_progress(local)
                    .map(|why| format!(": {why}"))
                    .unwrap_or_default()
            );
        }
        Ok(Self {
            file: named,
            inherited: false,
        })
    }

    /// After the pid lock is claimed: an inherited exclusive lock becomes
    /// shared, like an ordinary launch's.
    pub fn claimed_data_home(&self) -> Result<()> {
        if self.inherited {
            ensure!(
                try_lock(&self.file, libc::LOCK_SH)?,
                "cannot turn the inherited data home lock shared"
            );
        }
        Ok(())
    }
}

/// Hand `file`, holding the exclusive lock, to the launch `cmd` makes: as
/// descriptor 3, with the key that says so. The lock lasts while either
/// side keeps the open file, so the caller may close its own copy once the
/// launch is spawned. Any inherited key is replaced either way.
pub(crate) fn pass_to(cmd: &mut std::process::Command, file: Option<&File>) {
    use std::os::unix::process::CommandExt;
    cmd.env_remove(INHERITED_ENV);
    let Some(file) = file else {
        return;
    };
    let fd = file.as_raw_fd();
    cmd.env(INHERITED_ENV, "inherited");
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let done = if fd == INHERITED_FD {
                libc::fcntl(fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, INHERITED_FD)
            };
            if done < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// What the marker of an unfinished restore says, if there is one.
fn in_progress(local: &Path) -> Option<String> {
    let text = std::fs::read_to_string(marker_path(local)).ok()?;
    Some(text.trim().to_owned())
}

/// Refuse to start while a database restore is unfinished: its marker
/// outlives the restorer, whose lock ends with it.
pub fn refuse_during_restore(local: &Path) -> Result<()> {
    match marker_path(local).symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow::Error::from(e).context(format!(
            "cannot check for an unfinished database restore ({})",
            marker_path(local).display()
        ))),
        Ok(_) => bail!(
            "a database restore is unfinished ({}): {}",
            marker_path(local).display(),
            in_progress(local).unwrap_or_else(|| "its marker is unreadable".into())
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lock that should now be free. Another test's spawn can fork this
    /// process and hold a copy of every descriptor until its exec: retry.
    fn eventually_locks(file: &File, kind: i32) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if try_lock(file, kind).unwrap() {
                return true;
            }
            if std::time::Instant::now() > end {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn ordinary_launches_share_the_lock_and_an_exclusive_holder_excludes_them() {
        let local = tempfile::tempdir().unwrap();
        // The key is unset here: the launch takes the lock itself.
        assert!(std::env::var_os(INHERITED_ENV).is_none());
        let first = GuiInstance::enter(local.path()).unwrap();
        let second = GuiInstance::enter(local.path()).unwrap();
        first.claimed_data_home().unwrap();
        let restorer = open(local.path()).unwrap();
        assert!(!try_lock(&restorer, libc::LOCK_EX).unwrap());
        drop((first, second));
        assert!(eventually_locks(&restorer, libc::LOCK_EX));
        std::fs::write(marker_path(local.path()), "restart r-1 attempt a-1").unwrap();
        let refused = format!("{:#}", GuiInstance::enter(local.path()).err().unwrap());
        assert!(
            refused.contains("holds this data home") && refused.contains("restart r-1 attempt a-1"),
            "{refused}"
        );
        drop(restorer);
        let refused = format!("{:#}", refuse_during_restore(local.path()).unwrap_err());
        assert!(refused.contains("restart r-1 attempt a-1"), "{refused}");
        std::fs::remove_file(marker_path(local.path())).unwrap();
        refuse_during_restore(local.path()).unwrap();
    }

    /// A launch handed the exclusive lock keeps it exclusive until it has
    /// claimed its data home, then holds it shared; a descriptor 3 that is
    /// another file is refused.
    #[test]
    fn an_inherited_lock_stays_exclusive_until_claimed_then_turns_shared() {
        let local = tempfile::tempdir().unwrap();
        let held = open(local.path()).unwrap();
        assert!(try_lock(&held, libc::LOCK_EX).unwrap());
        let launch = |file: &File, mode: &str| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "restart::instance::tests::fixture_inherited",
                "--ignored",
                "--nocapture",
            ])
            .env("BOT_HQ_TEST_INSTANCE", local.path())
            .env("BOT_HQ_TEST_INSTANCE_MODE", mode)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
            pass_to(&mut cmd, Some(file));
            cmd.spawn().unwrap()
        };
        let wait_for = |name: &str| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !local.path().join(name).exists() {
                assert!(std::time::Instant::now() < end, "fixture did not reach {name}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let child = launch(&held, "claim");
        drop(held); // The child's copy keeps the lock.
        wait_for("entered");
        let other = open(local.path()).unwrap();
        // Entered, not yet claimed: still exclusive.
        assert!(!try_lock(&other, libc::LOCK_SH).unwrap());
        std::fs::write(local.path().join("go"), "").unwrap();
        wait_for("claimed");
        assert!(eventually_locks(&other, libc::LOCK_SH));
        let restorer = open(local.path()).unwrap();
        assert!(!try_lock(&restorer, libc::LOCK_EX).unwrap());
        std::fs::write(local.path().join("end"), "").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        drop(other);
        assert!(eventually_locks(&restorer, libc::LOCK_EX));
        drop(restorer);
        // Another file on descriptor 3 is refused.
        let stranger = File::create(local.path().join("stranger")).unwrap();
        let out = launch(&stranger, "refused").wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        // The lock file, but only shared beside another holder: refused.
        let handed = open(local.path()).unwrap();
        assert!(try_lock(&handed, libc::LOCK_SH).unwrap());
        let beside = open(local.path()).unwrap();
        assert!(try_lock(&beside, libc::LOCK_SH).unwrap());
        let out = launch(&handed, "shared").wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        drop((handed, beside));
        // The key without descriptor 3: refused, and the named lock file it
        // then opens is never mistaken for the inherited one.
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "restart::instance::tests::fixture_inherited",
            "--ignored",
            "--nocapture",
        ])
        .env("BOT_HQ_TEST_INSTANCE", local.path())
        .env("BOT_HQ_TEST_INSTANCE_MODE", "closed")
        .env(INHERITED_ENV, "inherited")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        // SAFETY: close(2) only, between fork and exec.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                libc::close(INHERITED_FD);
                Ok(())
            });
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }

    #[test]
    #[ignore = "run by an_inherited_lock_stays_exclusive_until_claimed_then_turns_shared"]
    fn fixture_inherited() {
        let local = PathBuf::from(std::env::var_os("BOT_HQ_TEST_INSTANCE").unwrap());
        let wait_for = |name: &str| {
            while !local.join(name).exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let expect = match std::env::var("BOT_HQ_TEST_INSTANCE_MODE").unwrap().as_str() {
            "refused" => Some("is not /"),
            "shared" => Some("not held exclusively"),
            "closed" => Some("is not open"),
            _ => None,
        };
        if let Some(why) = expect {
            let refused = format!("{:#}", GuiInstance::enter(&local).err().unwrap());
            assert!(refused.contains(why), "{refused}");
            return;
        }
        let gui = GuiInstance::enter(&local).unwrap();
        assert!(std::env::var_os(INHERITED_ENV).is_none());
        std::fs::write(local.join("entered"), "").unwrap();
        wait_for("go");
        gui.claimed_data_home().unwrap();
        std::fs::write(local.join("claimed"), "").unwrap();
        wait_for("end");
    }

    #[test]
    fn a_lock_that_cannot_be_opened_refuses_the_start() {
        let local = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("elsewhere", lock_path(local.path())).unwrap();
        let refused = format!("{:#}", GuiInstance::enter(local.path()).err().unwrap());
        assert!(refused.contains("cannot open the data home's lock"), "{refused}");
    }
}
