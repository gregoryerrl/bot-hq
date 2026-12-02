//! Read-only checks shared by preview, scheduling and the last handover check.
use super::record::{Owner, Recipient, Request};
use super::repository::{self, Operation, Revision};
use super::Options;
use super::{alarm, install, procs, status};
use crate::core::build_info::{exe_state, launch_stamp, BuildManifest, ExeState};
use crate::policy::Policy;
use crate::storage::{ControlActor, Storage};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn checked<T>(checks: &mut Vec<Check>, name: &'static str, value: Result<T>) -> Option<T> {
    match value {
        Ok(v) => {
            checks.push(Check {
                name,
                ok: true,
                detail: "passed".into(),
            });
            Some(v)
        }
        Err(e) => {
            let safe = crate::policy::secret_scan::redact_string(format!("{e:#}"));
            checks.push(Check {
                name,
                ok: false,
                detail: safe.chars().take(500).collect(),
            });
            None
        }
    }
}

pub(crate) fn installed_repo() -> Result<PathBuf> {
    let exe = procs::Process::current()?.program.canonicalize()?;
    let release = exe.parent().context("executable has no directory")?;
    let target = release
        .parent()
        .context("executable has no target directory")?;
    ensure!(
        exe.file_name().is_some_and(|n| n == "bot-hq")
            && release.file_name().is_some_and(|n| n == "release")
            && target.file_name().is_some_and(|n| n == "target"),
        "run the installed checkout's release executable"
    );
    let stamp = launch_stamp().context("running executable has no launch stamp")?;
    ensure!(
        stamp.path.canonicalize()? == exe && exe_state(Some(stamp)) == ExeState::Current,
        "installed executable changed since startup"
    );
    Ok(target
        .parent()
        .context("target has no checkout")?
        .to_owned())
}

fn available(path: &Path) -> Result<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: one terminated path and output storage for the platform's statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stat = unsafe { stat.assume_init() };
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

async fn policy(storage: &Storage, data: &Path, repo: &Path) -> Result<Policy> {
    let project = storage
        .project_by_repo_path(repo)
        .await?
        .unwrap_or_else(|| "bot-hq".into());
    let root = storage.cl_path_for_project(data, &project).await?;
    Policy::resolve_at_root(data, Some(&project), Some(&root), None)
}

async fn recipients(
    storage: &Storage,
    actor: &ControlActor,
    ids: &[String],
) -> Result<Vec<Recipient>> {
    ensure!(ids.len() <= 8, "also_wake takes at most eight sessions");
    let mut result: Vec<Recipient> = Vec::new();
    for id in ids {
        if id == &actor.session_id || result.iter().any(|r| &r.session == id) {
            continue;
        }
        let session = storage
            .get_session(id)
            .await?
            .context("a wake session does not exist")?;
        ensure!(
            session.closed_at.is_none() && session.archived == 0,
            "a wake session is closed or archived"
        );
        let p = storage
            .next_active_participant(id, None)
            .await?
            .context("a wake session has no active participant")?;
        result.push(Recipient {
            session: id.clone(),
            participant: p.id,
            slug: p.slug,
        });
    }
    Ok(result)
}

pub struct Preview {
    pub checks: Vec<Check>,
    pub request: Option<Request>,
    pub schemas: Option<(i64, i64)>,
}

pub(crate) async fn check(
    storage: &Storage,
    data: &Path,
    actor: &ControlActor,
    opts: &Options,
    reserved: Option<(&Owner, &super::record::Record)>,
) -> Preview {
    let local = data.join(".local");
    let mut checks = Vec::new();
    let revision = Revision {
        commit: opts.commit.to_ascii_lowercase(),
        branch: opts.branch.clone(),
        review: opts.review.clone(),
    };
    let accepted = checked(&mut checks, "accepted_revision", revision.validate());
    let limit = opts.max_wait_secs.unwrap_or(3600);
    checked(
        &mut checks,
        "wait_limit",
        (|| {
            ensure!(
                (60..=7200).contains(&limit),
                "max_wait_secs must be 60 to 7200"
            );
            Ok(())
        })(),
    );
    let wake = checked(
        &mut checks,
        "wake_recipients",
        recipients(storage, actor, &opts.also_wake).await,
    );
    let keys = checked(
        &mut checks,
        "alarm",
        async {
            alarm::configured(
                storage.get_setting("restart_alarm_env").await?.as_deref(),
                opts.alarm,
            )
        }
        .await,
    );
    let build = BuildManifest::current();
    let schemas = checked(
        &mut checks,
        "databases",
        async {
            let pair = install::schemas(&local).await?;
            ensure!(
                pair == (build.classic_migration, build.planner_schema),
                "live database versions differ from the running build"
            );
            Ok(pair)
        }
        .await,
    );
    checked(
        &mut checks,
        "space",
        (|| {
            let bytes = local
                .join("bot-hq.db")
                .metadata()?
                .len()
                .saturating_add(local.join("native/native.db").metadata()?.len());
            ensure!(
                available(&local)? >= 20 * 1024 * 1024 * 1024u64 + bytes.saturating_mul(3),
                "insufficient space for the build and database copies"
            );
            Ok(())
        })(),
    );
    checked(
        &mut checks,
        "installation_owner",
        (|| {
            if let Some((owner, record)) = reserved {
                owner.verify_record(record)?;
            } else {
                ensure!(
                    !Owner::is_held(&local)?,
                    "another restart owns the installation"
                );
            }
            ensure!(
                !local.join("restart38.owner").try_exists()?,
                "the legacy restart owner is present"
            );
            ensure!(
                !procs::legacy_install_active(&local)?,
                "a legacy restart is running"
            );
            Ok(())
        })(),
    );
    if reserved.is_none() {
        checked(
            &mut checks,
            "previous_restart",
            (|| {
                for r in status::records(&local)? {
                    ensure!(
                        status::outcome(&r.milestones()?).is_some(),
                        "restart {} is unfinished",
                        r.id
                    );
                }
                Ok(())
            })(),
        );
    }
    let repo = checked(&mut checks, "serving_executable", installed_repo());
    let mut head = None;
    if let Some(repo) = &repo {
        checked(
            &mut checks,
            "application_count",
            (|| {
                let apps = procs::installed_apps(repo)?;
                ensure!(
                    apps.len() == 1 && apps[0].pid == std::process::id(),
                    "expected only the running GUI in the installed checkout"
                );
                Ok(())
            })(),
        );
        checked(
            &mut checks,
            "legacy_supervisors",
            (|| {
                procs::legacy_ancestors(repo, &procs::Process::current()?)?;
                Ok(())
            })(),
        );
        if accepted.is_some() {
            head = checked(
                &mut checks,
                "repository",
                async {
                    Ok(repository::inspect(
                        repo,
                        &revision,
                        &policy(storage, data, repo).await?,
                        Operation::Restart(&build),
                    )
                    .await?
                    .main_head)
                }
                .await,
            );
        }
    }
    let request = if checks.iter().all(|c| c.ok) {
        repo.zip(head).zip(wake).zip(keys).map(
            |(((main_repo, main_from), also_wake), alarm_env)| Request {
                revision,
                main_repo,
                main_from,
                also_wake,
                alarm_env,
                running_build: build.commit.unwrap_or_default(),
                requested_by: Recipient {
                    session: actor.session_id.clone(),
                    participant: actor.participant_id,
                    slug: actor.slug.clone(),
                },
                request_id: opts.request_id.clone(),
                max_wait_secs: limit,
            },
        )
    } else {
        None
    };
    Preview {
        checks,
        request,
        schemas,
    }
}
