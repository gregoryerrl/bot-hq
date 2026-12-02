//! A GUI in an installed checkout holds a shared lock on that checkout's
//! directory for its lifetime. An atomic replacement needs the exclusive
//! side. Directory identity is shared across data homes and path aliases.
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

fn lock(file: &File, kind: i32) -> Result<()> {
    loop {
        // SAFETY: advisory flock on a directory opened by this process.
        if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        ensure!(
            error.kind() != io::ErrorKind::WouldBlock,
            "application startup or executable replacement is in progress"
        );
        return Err(error.into());
    }
}

fn identity(file: &File) -> Result<(u64, u64)> {
    let md = file.metadata()?;
    Ok((md.dev(), md.ino()))
}

fn checkout(image: &Path) -> Option<&Path> {
    if image.file_name()? != "bot-hq" {
        return None;
    }
    let profile = image.parent()?;
    if !matches!(profile.file_name()?.to_str()?, "release" | "debug") {
        return None;
    }
    let target = profile.parent()?;
    (target.file_name()? == "target")
        .then(|| target.parent())
        .flatten()
}

#[cfg(target_os = "linux")]
fn loaded_image() -> Result<(u64, u64)> {
    identity(&File::open("/proc/self/exe")?)
}

#[cfg(target_os = "macos")]
fn loaded_image() -> Result<(u64, u64)> {
    unsafe extern "C" {
        fn bothq_loaded_executable(device: *mut u64, inode: *mut u64) -> i32;
    }
    let (mut dev, mut ino) = (0, 0);
    // SAFETY: the SDK shim fills only these two integers for the main image.
    ensure!(
        unsafe { bothq_loaded_executable(&mut dev, &mut ino) } != 0,
        "cannot verify the running executable's filesystem identity"
    );
    Ok((dev, ino))
}

pub struct GuiAdmission {
    file: File,
    image: PathBuf,
    inherited: bool,
}

impl GuiAdmission {
    fn verify_image(&self) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        ensure!(
            identity(&File::open(&self.image)?)? == loaded_image()?,
            "the executable was replaced during startup; launch the installed build again"
        );
        Ok(())
    }

    /// A supervised launch keeps the exclusive reservation until the normal
    /// single-instance check has claimed its data home. The GUI subsequently
    /// holds shared admission exactly like an ordinary launch.
    pub fn claimed_data_home(&self) -> Result<()> {
        if self.inherited {
            lock(&self.file, libc::LOCK_SH)?;
            self.verify_image()?;
        }
        Ok(())
    }
}

pub fn enter_gui() -> Result<Option<GuiAdmission>> {
    let mut image = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Some(original) = image.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            image = PathBuf::from(std::ffi::OsStr::from_bytes(original));
        }
    }
    if checkout(&image).is_none() {
        // A rename can leave the mapped vnode with no usable name. Also
        // consider the path the launcher used, including a relative ./start path.
        if let Some(arg) = std::env::args_os().next() {
            let path = std::env::current_dir()?.join(arg);
            if checkout(&path).is_some() {
                image = path;
            }
        }
    }
    let Some(repo) = checkout(&image) else {
        return Ok(None);
    };
    let incoming = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .ok()
        .map(File::from);
    let named = File::open(repo)?;
    let inherited = std::env::var_os("BOT_HQ_RESTART_ID").is_some()
        && incoming.as_ref().and_then(|f| identity(f).ok()) == Some(identity(&named)?);
    let file = if inherited {
        let file = incoming.context("missing inherited startup admission")?;
        lock(&file, libc::LOCK_EX)?;
        let null = File::open("/dev/null")?;
        // SAFETY: stdin was the checkout descriptor passed for admission.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        file
    } else {
        lock(&named, libc::LOCK_SH)?;
        named
    };
    let gui = GuiAdmission {
        file,
        image,
        inherited,
    };
    gui.verify_image()?;
    Ok(Some(gui))
}

pub(super) struct Replacement {
    file: File,
}

impl Replacement {
    pub(super) fn reserve(repo: &Path) -> Result<Self> {
        let file = File::open(repo)?;
        lock(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }

    pub(super) fn verify_target(&self, target: &Path) -> Result<()> {
        let repo = checkout(target).context("replacement is outside the installed checkout")?;
        ensure!(
            identity(&self.file)? == identity(&File::open(repo)?)?,
            "startup admission belongs to another checkout"
        );
        Ok(())
    }

    pub(super) fn into_child_input(self) -> Stdio {
        self.file.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::{install::StagedBinary, record::file_hash};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    fn wait_for(path: &Path) {
        let end = Instant::now() + Duration::from_secs(15);
        while !path.exists() {
            assert!(
                Instant::now() < end,
                "fixture did not reach {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start(exe: &Path, work: &Path, mode: &str, input: Stdio) -> Child {
        Command::new(exe)
            .args([
                "--exact",
                "restart::admission::tests::fixture_gui",
                "--ignored",
            ])
            .env("BOT_HQ_TEST_GUI", mode)
            .env("BOT_HQ_TEST_GATE_DIR", work)
            .env("BOT_HQ_RESTART_ID", "r-fixture")
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn finished(child: Child) {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn startup_after_staging_excludes_publication_and_a_delayed_old_image_is_refused() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let exe = root.join("target/release/bot-hq");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let old = file_hash(&exe).unwrap();
        let source = root.join("candidate");
        fs::write(&source, b"qualified fixture bytes").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
        let new = file_hash(&source).unwrap();
        let staged = StagedBinary::stage(&source, &exe, &new).unwrap();

        let first = start(&exe, root, "ordinary", Stdio::null());
        wait_for(&root.join("ordinary-ready"));
        assert!(Replacement::reserve(root).is_err());
        assert_eq!(file_hash(&exe).unwrap(), old);
        fs::write(root.join("ordinary-done"), "").unwrap();
        finished(first);

        let lease = Replacement::reserve(root).unwrap();
        let transferred = start(&exe, root, "handoff", lease.into_child_input());
        wait_for(&root.join("handoff-ready"));
        assert!(Replacement::reserve(root).is_err());
        fs::write(root.join("handoff-done"), "").unwrap();
        finished(transferred);

        let delayed = start(&exe, root, "delayed", Stdio::null());
        wait_for(&root.join("delayed-mapped"));
        let lease = Replacement::reserve(root).unwrap();
        staged.publish(&lease, &old).unwrap();
        drop(lease);
        fs::write(root.join("delayed-check"), "").unwrap();
        finished(delayed);
        assert_eq!(file_hash(&exe).unwrap(), new);
    }

    #[test]
    #[ignore = "invoked from a copied test executable by the startup admission fixture"]
    fn fixture_gui() {
        let root = PathBuf::from(std::env::var_os("BOT_HQ_TEST_GATE_DIR").unwrap());
        let mode = std::env::var("BOT_HQ_TEST_GUI").unwrap();
        if mode == "delayed" {
            fs::write(root.join("delayed-mapped"), "").unwrap();
            wait_for(&root.join("delayed-check"));
            assert!(
                matches!(enter_gui(),Err(e) if e.to_string().contains("replaced during startup"))
            );
            return;
        }
        let gui = enter_gui().unwrap().unwrap();
        assert_eq!(gui.inherited, mode == "handoff");
        gui.claimed_data_home().unwrap();
        fs::write(root.join(format!("{mode}-ready")), "").unwrap();
        wait_for(&root.join(format!("{mode}-done")));
        drop(gui);
    }
}
