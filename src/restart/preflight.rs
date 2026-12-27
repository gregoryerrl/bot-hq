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

struct Checkout {
    repo: PathBuf,
    applications: Result<Vec<procs::Process>>,
    ancestors: Result<Vec<procs::Process>>,
}

pub(crate) struct Installation {
    build: BuildManifest,
    checkout: Result<Checkout>,
    available_bytes: Result<u64>,
}

impl Installation {
    /// Process enumeration invokes ps. Observe it on the blocking pool so
    /// the host can abandon this read at its handover deadline.
    pub(crate) fn observe(local: &Path) -> Self {
        Self {
            build: BuildManifest::current(),
            available_bytes: available(local),
            checkout: installed_repo().map(|repo| Checkout {
                applications: procs::installed_apps(&repo),
                ancestors: procs::Process::current()
                    .and_then(|app| procs::legacy_ancestors(&repo, &app)),
                repo,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(repo: PathBuf, build: BuildManifest) -> Self {
        Self {
            build,
            available_bytes: Ok(64 * 1024 * 1024 * 1024),
            checkout: Ok(Checkout {
                repo,
                applications: procs::Process::current().map(|p| vec![p]),
                ancestors: Ok(vec![]),
            }),
        }
    }
}

const GIB: u64 = 1 << 30;

pub(crate) fn restart_space_required(local: &Path) -> Result<u64> {
    let bytes = local
        .join("bot-hq.db")
        .metadata()?
        .len()
        .saturating_add(local.join("native/native.db").metadata()?.len());
    Ok(20 * GIB + bytes.saturating_mul(3))
}

fn space_detail(required: u64, available: u64) -> String {
    // Round conservatively for display only. Even a one-byte shortage
    // must show up in the two numbers.
    let wants = (u128::from(required) * 100).div_ceil(u128::from(GIB));
    let has = u128::from(available) * 100 / u128::from(GIB);
    format!(
        "wants {}.{:02} GiB free, has {}.{:02} GiB",
        wants / 100, wants % 100, has / 100, has % 100
    )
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
    let data = data.to_owned();
    tokio::task::spawn_blocking(move || {
        Policy::resolve_at_root(&data, Some(&project), Some(&root), None)
    })
    .await?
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
    /// What the accepted candidate changes in the schemas, once the
    /// repository check has read it (`None`: unchanged, or not read).
    pub schema_change: Option<super::repository::SchemaChange>,
}

impl Preview {
    /// A refusal that a later look may not repeat: only a second process of
    /// the installed executable was seen, as a hook or a policy check that
    /// ends on its own.
    pub(crate) fn transient_refusal(&self) -> bool {
        let mut failed = self.checks.iter().filter(|c| !c.ok).peekable();
        failed.peek().is_some() && failed.all(|c| c.name == "application_count")
    }
}

pub(crate) async fn check(
    storage: &Storage,
    data: &Path,
    actor: &ControlActor,
    opts: &Options,
    installed: Installation,
    reserved: Option<(&Owner, &super::record::Record, &super::handover::Attempt)>,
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
        match reserved {
            Some((_, record, _)) => record.request().map(|r| r.also_wake),
            None => recipients(storage, actor, &opts.also_wake).await,
        },
    );
    let keys = checked(
        &mut checks,
        "alarm",
        async {
            let setting = storage.get_setting("restart_alarm_env").await?;
            let requested = opts.alarm;
            tokio::task::spawn_blocking(move || alarm::configured(setting.as_deref(), requested))
                .await?
        }
        .await,
    );
    let build = installed.build;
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
    match (restart_space_required(&local), installed.available_bytes) {
        (Ok(required), Ok(available)) => checks.push(Check {
            name: "space",
            ok: available >= required,
            detail: space_detail(required, available),
        }),
        (Err(error), _) | (_, Err(error)) => {
            checked::<()>(&mut checks, "space", Err(error));
        }
    }
    checked(
        &mut checks,
        "installation_owner",
        async {
            if let Some((owner, record, _)) = reserved {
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
            let root = local.clone();
            ensure!(
                !tokio::task::spawn_blocking(move || procs::legacy_install_active(&root)).await??,
                "a legacy restart is running"
            );
            Ok(())
        }
        .await,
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
    let checkout = checked(&mut checks, "serving_executable", installed.checkout);
    let mut head = None;
    let mut repo = None;
    if let Some(checkout) = checkout {
        let root = checkout.repo;
        checked(
            &mut checks,
            "application_count",
            checkout.applications.and_then(|apps| {
                ensure!(
                    apps.len() == 1 && apps[0].pid == std::process::id(),
                    "expected only the running GUI in the installed checkout"
                );
                Ok(())
            }),
        );
        checked(
            &mut checks,
            "legacy_supervisors",
            checkout.ancestors.and_then(|current| {
                if let Some((_, _, attempt)) = reserved {
                    ensure!(
                        current == attempt.handover.legacy_supervisors,
                        "legacy supervisors changed after handover preparation"
                    );
                }
                Ok(())
            }),
        );
        if accepted.is_some() {
            head = checked(
                &mut checks,
                "repository",
                async {
                    let range = repository::inspect(
                        &root,
                        &revision,
                        &policy(storage, data, &root).await?,
                        Operation::Restart(&build),
                    )
                    .await?;
                    Ok((range.main_head, range.schema_change))
                }
                .await,
            );
        }
        repo = Some(root);
    }
    let schema_change = head.as_ref().and_then(|(_, change)| change.clone());
    let request = if checks.iter().all(|c| c.ok) {
        repo.zip(head).zip(wake).zip(keys).map(
            |(((main_repo, (main_from, schema_change)), also_wake), alarm_env)| Request {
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
                schema_change,
            },
        )
    } else {
        None
    };
    Preview {
        checks,
        request,
        schemas,
        schema_change,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn space_reports_both_measurements_and_decides_in_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join(".local");
        std::fs::create_dir_all(local.join("native")).unwrap();
        std::fs::write(local.join("bot-hq.db"), b"ab").unwrap();
        std::fs::write(local.join("native/native.db"), b"cde").unwrap();
        let storage = Storage::memory().await.unwrap();
        let actor = ControlActor { session_id: "c".into(), participant_id: 1, slug: "driver".into() };
        let opts = Options {
            why: None,
            commit: String::new(), branch: String::new(), review: String::new(),
            also_wake: vec![], after_delivered: vec![], alarm: Some(false),
            max_wait_secs: None, request_id: None, dry_run: true,
        };
        let gib = 1_u64 << 30;
        let wanted = 20 * gib + 3 * (2 + 3);
        for (bytes, ok, has) in [
            (wanted - 1, false, "20.00"),
            (wanted, true, "20.00"),
            (22 * gib - 1, true, "21.99"),
        ] {
            // Only the space check needs to succeed in this fixture.
            let installed = Installation {
                build: BuildManifest::current(),
                checkout: Err(anyhow::anyhow!("no checkout")),
                available_bytes: Ok(bytes),
            };
            let preview = check(&storage, dir.path(), &actor, &opts, installed, None).await;
            let space = preview.checks.iter().find(|c| c.name == "space").unwrap();
            assert_eq!(space.ok, ok);
            assert_eq!(space.detail, format!("wants 20.01 GiB free, has {has} GiB"));
        }
    }

    fn preview(failing: &[&'static str]) -> Preview {
        let mut checks = vec![Check {
            name: "serving_executable",
            ok: true,
            detail: "passed".into(),
        }];
        checks.extend(failing.iter().map(|name| Check {
            name,
            ok: false,
            detail: "refused".into(),
        }));
        Preview {
            checks,
            request: None,
            schemas: None,
            schema_change: None,
        }
    }

    #[test]
    fn only_a_second_application_process_is_a_transient_refusal() {
        assert!(preview(&["application_count"]).transient_refusal());
        assert!(!preview(&["application_count", "repository"]).transient_refusal());
        assert!(!preview(&["repository"]).transient_refusal());
        assert!(!preview(&[]).transient_refusal());
    }
}
