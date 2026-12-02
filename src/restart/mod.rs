//! Building and qualifying a revision of the running application.
#[cfg(unix)]
pub mod admission;
#[cfg(unix)]
pub mod build;
#[cfg(unix)]
pub mod handover;
#[cfg(unix)]
mod install;
#[cfg(unix)]
pub mod procs;
#[cfg(unix)]
pub mod record;
pub mod repository;
#[cfg(unix)]
mod supervisor;

#[cfg(unix)]
static LAUNCH_ENV: std::sync::OnceLock<Vec<(std::ffi::OsString, std::ffi::OsString)>> =
    std::sync::OnceLock::new();

/// Taken before GUI startup loads .env. This value is never serialized.
#[cfg(unix)]
pub fn remember_launch_environment() {
    LAUNCH_ENV.get_or_init(|| std::env::vars_os().collect());
}

#[cfg(unix)]
pub fn supervisor_cli(args: &[String]) -> anyhow::Result<()> {
    let [local, restart, attempt, digest] = args else {
        anyhow::bail!("usage: bot-hq restart-supervisor <local-dir> <restart-id> <attempt-id> <handover-sha256>");
    };
    let local = std::path::Path::new(local);
    anyhow::ensure!(local.is_absolute(), "restart data path must be absolute");
    let record = record::Record::open(local, restart)?;
    let attempt = handover::Attempt::open(&record, attempt, digest)?;
    let owner = record::Owner::from_supervisor_input(&record)?;
    let env = LAUNCH_ENV
        .get()
        .ok_or_else(|| anyhow::anyhow!("launch environment unavailable"))?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(supervisor::supervise(&record, &attempt, owner, local, env))
}
