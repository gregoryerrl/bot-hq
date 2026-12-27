//! Building and qualifying a revision of the running application.
pub(crate) mod barrier;
#[cfg(unix)]
pub mod admission;
#[cfg(unix)]
mod alarm;
#[cfg(unix)]
pub mod build;
#[cfg(unix)]
mod failure;
#[cfg(unix)]
pub mod handover;
#[cfg(unix)]
mod install;
#[cfg(unix)]
pub mod instance;
#[cfg(unix)]
pub(crate) mod preflight;
#[cfg(unix)]
pub mod procs;
#[cfg(unix)]
pub mod record;
pub mod repository;
#[cfg(unix)]
mod restore;
#[cfg(unix)]
pub(crate) mod retention;
#[cfg(unix)]
pub(crate) mod status;
#[cfg(unix)]
mod supervisor;
#[cfg(unix)]
mod watch;
#[cfg(unix)]
pub(crate) mod wake;

use serde::{Deserialize, Serialize};

/// The restart whose supervisor launched this process, as the requested build
/// or as the kept one; `None` for any other start.
pub(crate) fn launched_by() -> Option<String> {
    std::env::var("BOT_HQ_RESTART_ID").ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Options {
    /// For the calling Driver alone. Never part of the replay fingerprint.
    #[serde(skip_serializing)]
    pub why: Option<String>,
    pub commit: String,
    pub branch: String,
    pub review: String,
    #[serde(default)]
    pub also_wake: Vec<String>,
    /// The caller's `send`s, by request id, that must have been read before
    /// the stop. Left out of the bytes when empty: a repeated request is
    /// recognized by the digest of these options, also one an older build
    /// recorded. Never in the restart's request file, whose unknown fields an
    /// older build refuses: the running coordinator alone waits for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_delivered: Vec<String>,
    pub alarm: Option<bool>,
    pub max_wait_secs: Option<u64>,
    pub request_id: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[cfg(unix)]
static LAUNCH_ENV: std::sync::OnceLock<Vec<(std::ffi::OsString, std::ffi::OsString)>> =
    std::sync::OnceLock::new();

/// Taken before GUI startup loads .env. This value is never serialized.
#[cfg(unix)]
pub fn remember_launch_environment() {
    LAUNCH_ENV.get_or_init(|| std::env::vars_os().collect());
}

#[cfg(unix)]
pub fn worker_cli(mode: &str, args: &[String]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::path::PathBuf;
    let (local, restart, attempt, digest) = match (mode, args) {
        ("restart-supervisor" | "restart-watch", [local, id, attempt, hash]) => {
            (PathBuf::from(local), id.clone(), attempt, hash)
        }
        ("restart-recover", [attempt, hash] | [attempt, hash, _]) => {
            let exe = std::env::current_exe()?.canonicalize()?;
            let dir = exe.parent().context("missing recovery record")?;
            let root = dir.parent().context("missing restart history")?;
            anyhow::ensure!(
                exe.file_name().is_some_and(|n| n == "bot-hq")
                    && root.file_name().is_some_and(|n| n == "restarts"),
                "run recovery from the kept executable"
            );
            (
                root.parent().context("missing local directory")?.to_owned(),
                dir.file_name()
                    .and_then(|s| s.to_str())
                    .context("invalid restart id")?
                    .to_owned(),
                attempt,
                hash,
            )
        }
        _ => anyhow::bail!("invalid {mode} arguments"),
    };
    let local = local.as_path();
    anyhow::ensure!(local.is_absolute(), "restart data path must be absolute");
    let record = record::Record::open(local, &restart)?;
    let attempt = handover::Attempt::open(&record, attempt, digest)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if mode == "restart-watch" {
        return rt.block_on(watch::run(&record, &attempt));
    }
    let env = LAUNCH_ENV.get().context("launch environment unavailable")?;
    if mode == "restart-recover" {
        let restore = match args {
            [_, _] => false,
            [_, _, word] if word == restore::WORD => true,
            [_, _, word] => anyhow::bail!(
                "unknown restart-recover word {word:?}: the only one is {}",
                restore::WORD
            ),
            _ => unreachable!(),
        };
        return rt.block_on(supervisor::manual_recovery(
            &record, &attempt, local, env, restore,
        ));
    }
    let owner = record::Owner::from_supervisor_input(&record)?;
    rt.block_on(supervisor::supervise(&record, &attempt, owner, local, env))
}
