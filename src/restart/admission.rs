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

    /// Where a supervised launch reports that it serves. An ordinary launch
    /// has none: only the supervisor passes the checkout as standard input.
    pub fn readiness(&self) -> Option<Readiness> {
        if !self.inherited {
            return None;
        }
        let path = PathBuf::from(std::env::var_os(READY_ENV)?);
        path.is_absolute().then(|| Readiness {
            path,
            image: self.image.clone(),
        })
    }
}

/// The receipt path a supervisor gives the application it launches.
pub(crate) const READY_ENV: &str = "BOT_HQ_RESTART_READY";
/// How many seconds the launched application gives its planner before it
/// reports itself degraded (or, for a candidate, not ready).
pub(crate) const PATIENCE_ENV: &str = "BOT_HQ_RESTART_PATIENCE_SECS";

/// The restart protocol a supervisor launches a candidate under, when it is
/// the second (`2`): a candidate that changes a database schema. Absent in
/// every other launch.
pub(crate) const PROTOCOL_ENV: &str = "BOT_HQ_RESTART_PROTOCOL";

/// What a receipt says. A receipt without `state` (the first protocol) is
/// `ready`. `admitting`: a second-protocol launch has upgraded its databases
/// and is about to start anything that writes on its own (its admission
/// point); a supervisor of the first protocol reads it as no receipt.
/// `serving`: signaling accepts connections and the planner has not opened
/// yet. `degraded`: signaling serves and the planner failed or did not open
/// within the patience; `why` says which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ReadyState {
    Ready,
    Serving,
    Degraded,
    Admitting,
}

/// What a supervised launch writes once its data home is claimed, the
/// planner has answered a read and signaling accepts connections. A process
/// that merely stays alive never writes it.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReadyReceipt {
    pub pid: u32,
    pub image: PathBuf,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub planner_schema: Option<i64>,
    #[serde(default)]
    pub signaling: Option<String>,
    #[serde(default)]
    pub state: Option<ReadyState>,
    #[serde(default)]
    pub why: Option<String>,
}

impl ReadyReceipt {
    pub(crate) fn state(&self) -> ReadyState {
        self.state.unwrap_or(ReadyState::Ready)
    }
}

pub struct Readiness {
    path: PathBuf,
    image: PathBuf,
}

static ANNOUNCED_READY: std::sync::OnceLock<(String, PathBuf)> = std::sync::OnceLock::new();

/// The restart id and receipt path this process reported `ready` to, if it
/// is a supervised launch that did: its evidence for settling its own
/// record when its supervisor is gone.
pub(crate) fn announced_ready() -> Option<&'static (String, PathBuf)> {
    ANNOUNCED_READY.get()
}

/// Called on each clean exit of the GUI (a quit, a signal, a restart's
/// handover): a candidate that settled its own restart record marks that it
/// ended on purpose, so that record's watch finishes instead of alarming on
/// the next outage. A crash never gets here and leaves the watch armed.
pub fn mark_deliberate_end() {
    match super::status::mark_deliberate_end(announced_ready()) {
        Ok(true) => {
            tracing::info!("restart: marked the clean end on the restart this build settled")
        }
        Ok(false) => (),
        Err(e) => tracing::warn!(
            error = %format!("{e:#}"),
            "restart: could not mark the clean end on the restart this build settled"
        ),
    }
}

static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Called first thing in `main`: the planner's patience counts from here,
/// on the same clock as the supervisor's window, which starts at the spawn.
pub fn mark_process_start() {
    let _ = PROCESS_START.set(std::time::Instant::now());
}

fn process_start() -> std::time::Instant {
    *PROCESS_START.get_or_init(std::time::Instant::now)
}

/// `start` + the patience the supervisor passed (seconds, 1..=3600), else 55 s.
fn planner_deadline(start: std::time::Instant, value: Option<&str>) -> std::time::Instant {
    let secs = value
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|s| (1..=3600).contains(s))
        .unwrap_or(55);
    start + std::time::Duration::from_secs(secs)
}

impl Readiness {
    /// When this launch's planner must have opened, counted from process
    /// start, and that patience itself.
    pub fn planner_deadline(&self) -> (std::time::Instant, std::time::Duration) {
        let start = process_start();
        let deadline = planner_deadline(start, std::env::var(PATIENCE_ENV).ok().as_deref());
        (deadline, deadline - start)
    }

    /// Whether the supervisor launched this as a candidate that changes a
    /// database schema (the second restart protocol).
    pub fn changes_schema(&self) -> bool {
        std::env::var(PROTOCOL_ENV).is_ok_and(|v| v == "2")
    }

    /// The admission point of a second-protocol launch: its databases are
    /// upgraded and nothing that writes on its own has started yet.
    pub fn announce_admitting(&self) -> Result<()> {
        self.write(
            ReadyState::Admitting,
            Some(crate::native::db::SCHEMA_VERSION),
            None,
            None,
        )
    }

    /// Called after the planner read and the signaling connection succeeded.
    /// The mapped image must still be the file at the launched path.
    pub fn announce(&self, planner_schema: i64, signaling: std::net::SocketAddr) -> Result<()> {
        self.write(ReadyState::Ready, Some(planner_schema), Some(signaling), None)?;
        if let Ok(id) = std::env::var("BOT_HQ_RESTART_ID") {
            let _ = ANNOUNCED_READY.set((id, self.path.clone()));
        }
        Ok(())
    }

    /// Signaling accepts connections; the planner has not opened yet.
    pub fn announce_serving(&self, signaling: std::net::SocketAddr) -> Result<()> {
        self.write(ReadyState::Serving, None, Some(signaling), None)
    }

    /// Signaling serves, and the planner failed or did not open in time.
    pub fn announce_degraded(&self, signaling: std::net::SocketAddr, why: &str) -> Result<()> {
        // Bounded and on one line: the supervisor records it as a milestone.
        let why: String = why
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(300)
            .collect();
        self.write(ReadyState::Degraded, None, Some(signaling), Some(why))
    }

    fn write(
        &self,
        state: ReadyState,
        planner_schema: Option<i64>,
        signaling: Option<std::net::SocketAddr>,
        why: Option<String>,
    ) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        ensure!(
            identity(&File::open(&self.image)?)? == loaded_image()?,
            "the executable was replaced after startup"
        );
        super::record::write_json(
            &self.path,
            &ReadyReceipt {
                pid: std::process::id(),
                image: self.image.clone(),
                commit: crate::core::build_info::BuildManifest::current().commit,
                planner_schema,
                signaling: signaling.map(|s| s.to_string()),
                state: Some(state),
                why,
            },
            // Replaced as it progresses: serving, then ready or degraded.
            false,
        )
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
    #[test]
    fn the_patience_counts_from_process_start_and_falls_back_to_55_seconds() {
        use std::time::Duration;
        let start = std::time::Instant::now();
        let at = |v: Option<&str>| super::planner_deadline(start, v) - start;
        assert_eq!(at(Some("300")), Duration::from_secs(300));
        assert_eq!(at(Some("55")), Duration::from_secs(55));
        for bad in [None, Some("0"), Some("abc"), Some("3601"), Some("")] {
            assert_eq!(at(bad), Duration::from_secs(55), "{bad:?}");
        }
        // Marked once, at the very start of the process.
        super::mark_process_start();
        let first = super::process_start();
        super::mark_process_start();
        assert_eq!(super::process_start(), first);
        assert!(first <= std::time::Instant::now());
    }

    /// The admission point's receipt names this process and the planner
    /// schema it opened, and no signaling yet; a supervisor of the first
    /// protocol, whose states end at `degraded`, cannot read it as a receipt.
    #[test]
    fn the_admitting_receipt_is_no_receipt_to_a_first_protocol_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ready-candidate-1.json");
        let ready = Readiness {
            path: path.clone(),
            image: std::env::current_exe().unwrap(),
        };
        ready.announce_admitting().unwrap();
        let said: ReadyReceipt = crate::restart::record::read_json(&path).unwrap();
        assert_eq!(said.state(), ReadyState::Admitting);
        assert_eq!(said.pid, std::process::id());
        assert_eq!(said.planner_schema, Some(crate::native::db::SCHEMA_VERSION));
        assert!(said.signaling.is_none());
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "lowercase")]
        #[allow(dead_code)]
        enum FirstProtocolState {
            Ready,
            Serving,
            Degraded,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct FirstProtocolReceipt {
            pid: u32,
            #[serde(default)]
            state: Option<FirstProtocolState>,
        }
        assert!(crate::restart::record::read_json::<FirstProtocolReceipt>(&path).is_err());
    }

    use super::*;
    use crate::restart::{install::StagedBinary, record::file_hash};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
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

    fn with_gui(exe: &Path, work: &Path, mode: &str, input: Stdio, check: impl FnOnce()) {
        let hold = File::create(work.join("parent-running")).unwrap();
        hold.lock().unwrap();
        let child = Command::new(exe)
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
            .unwrap();
        wait_for(&work.join(format!("{mode}-ready")));
        check();
        drop(hold);
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn ready(work: &Path, mode: &str) {
        let parent = File::open(work.join("parent-running")).unwrap();
        fs::write(work.join(format!("{mode}-ready")), "").unwrap();
        // Hashing or publishing the copied test executable can be slow. Hold
        // this GUI at exactly this point until the parent finishes or exits.
        parent.lock_shared().unwrap();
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

        with_gui(&exe, root, "ordinary", Stdio::null(), || {
            assert!(Replacement::reserve(root).is_err());
            assert_eq!(file_hash(&exe).unwrap(), old);
        });

        let lease = Replacement::reserve(root).unwrap();
        with_gui(&exe, root, "handoff", lease.into_child_input(), || {
            assert!(Replacement::reserve(root).is_err());
        });

        with_gui(&exe, root, "delayed", Stdio::null(), || {
            let lease = Replacement::reserve(root).unwrap();
            staged.publish(&lease, &old).unwrap();
        });
        assert_eq!(file_hash(&exe).unwrap(), new);
    }

    #[test]
    #[ignore = "invoked from a copied test executable by the startup admission fixture"]
    fn fixture_gui() {
        let root = PathBuf::from(std::env::var_os("BOT_HQ_TEST_GATE_DIR").unwrap());
        let mode = std::env::var("BOT_HQ_TEST_GUI").unwrap();
        if mode == "delayed" {
            ready(&root, &mode);
            assert!(
                matches!(enter_gui(),Err(e) if e.to_string().contains("replaced during startup"))
            );
            return;
        }
        let gui = enter_gui().unwrap().unwrap();
        assert_eq!(gui.inherited, mode == "handoff");
        gui.claimed_data_home().unwrap();
        ready(&root, &mode);
        drop(gui);
    }
}
