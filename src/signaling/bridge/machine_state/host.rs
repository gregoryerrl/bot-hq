use super::*;
use crate::core::build_info;
use crate::native::{board::Board, handle::NotNow};
use std::{path::Path, time::Duration};
use tokio::time::{timeout_at, Instant};

pub(super) async fn read(bridge: &SignalingBridge, storage: &Storage) -> (Value, Sample) {
    let (applied, (planner_schema, native)) = tokio::join!(
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT MAX(version) FROM _sqlx_migrations WHERE success"
        )
        .fetch_one(storage.pool()),
        planner(bridge)
    );
    let at = Utc::now();
    let classic = match applied {
        Ok(Some(n)) => Sample::at(
            "classic._sqlx_migrations",
            at,
            json!({"applied":n,"embedded":crate::storage::MIGRATOR.iter().map(|m|m.version).max()}),
        ),
        _ => Sample::missing("classic._sqlx_migrations", at, "unreadable"),
    };
    let started = build_info::started_at().map(Time::from);
    let mut process = Sample::at(
        "gui.launch",
        at,
        json!({"pid":std::process::id(),"started_at":started}),
    );
    if started.is_none() {
        process = process.flag("partial", "not_recorded");
    }
    let launch = build_info::launch_stamp();
    let exe_state = exe_state();
    let commit = build_info::build_commit();
    let reason = if launch.is_none() {
        Some("not_recorded")
    } else if exe_state.is_none() {
        Some("unreadable")
    } else if commit.is_none() {
        Some("unstamped_build")
    } else {
        None
    };
    let mut build = Sample::at(
        "gui.build",
        at,
        json!({"version":env!("CARGO_PKG_VERSION"),"profile":build_info::profile(),
        "commit":commit.as_deref().map(label),"exe_built_at":launch.and_then(|s|s.modified).map(Time::from),"exe_state":exe_state}),
    );
    if let Some(r) = reason {
        build = build.flag("partial", r);
    }
    let disk = match bridge.data_dir().and_then(|d| free_bytes(d)) {
        Some(bytes) => Sample::at("os.data_volume", at, json!(bytes)),
        None => Sample::missing("os.data_volume", at, "unreadable"),
    };
    (
        json!({"process":process,"build":build,"classic_schema":classic,"planner_schema":planner_schema,"free_disk_bytes":disk,"load_average":load(at)}),
        native,
    )
}

/// Whether the executable this process was started from is still on disk as
/// it was; `None` when that cannot be told.
fn exe_state() -> Option<build_info::ExeState> {
    let launched = build_info::launch_stamp()?;
    match build_info::ExeStamp::try_read(&launched.path) {
        Ok(now) if now == *launched => Some(build_info::ExeState::Current),
        Ok(_) => Some(build_info::ExeState::Changed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(build_info::ExeState::Missing),
        Err(_) => None,
    }
}

/// The running app for the brief read.
pub(super) fn app_line(bridge: &SignalingBridge) -> Value {
    json!({
        "pid": std::process::id(),
        "commit": build_info::build_commit().as_deref().map(label),
        "exe": exe_state(),
        "started_at": build_info::started_at().map(Time::from).map(crate::core::provider_limits::instant),
        "free_disk_bytes": bridge.data_dir().and_then(|d| free_bytes(d)),
    })
}

/// The open native tasks of each project, counted by state, for the brief
/// read: a held task, else its run's `sight`, else a start that waits, else
/// what was said of it. A word instead of the list says why there is none.
pub(super) async fn native_counts(bridge: &SignalingBridge) -> Value {
    let Ok(owner) = bridge.native_owner() else { return json!("not_connected") };
    let area = match owner.admit() {
        Ok(area) => area,
        Err(NotNow::Starting) => return json!("starting"),
        Err(NotNow::Closing) => return json!("closing"),
        Err(NotNow::Unavailable(_)) => return json!("unavailable"),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let projects = match timeout_at(deadline, area.projects()).await {
        Ok(Ok(projects)) => projects,
        Ok(Err(_)) => return json!("unreadable"),
        Err(_) => return json!("timed_out"),
    };
    let mut lines = Vec::new();
    for project in projects {
        let mut line = json!({"project": safe(&project.project, 64)});
        if project.paused_at.is_some() {
            line["paused"] = json!(true);
        }
        match timeout_at(deadline, area.board(&project.project)).await {
            Ok(Ok(Some(board))) => {
                let mut counts = std::collections::BTreeMap::<String, usize>::new();
                for task in board.tasks.into_iter().filter(|t| t.archived_at.is_none()) {
                    let running = task.run.map(|r| r.sight).filter(|sight| sight != "no_process");
                    let state = if task.hold {
                        "held".to_string()
                    } else if let Some(sight) = running {
                        safe(&sight, 20)
                    } else if task.start_request.is_some() {
                        "starting".into()
                    } else if matches!(task.status.as_str(), "done" | "dropped") {
                        continue;
                    } else {
                        safe(&task.status, 20)
                    };
                    *counts.entry(state).or_default() += 1;
                }
                if counts.is_empty() {
                    continue;
                }
                line["tasks"] = json!(counts);
            }
            Ok(Ok(None)) => continue,
            Ok(Err(_)) => line["tasks"] = json!("unreadable"),
            Err(_) => line["tasks"] = json!("timed_out"),
        }
        lines.push(line);
    }
    json!(lines)
}

#[cfg(unix)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(p.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    let s = unsafe { stat.assume_init() };
    (s.f_bavail as u64).checked_mul(s.f_frsize as u64)
}

#[cfg(windows)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let mut p: Vec<u16> = path.as_os_str().encode_wide().collect();
    if p.contains(&0) {
        return None;
    }
    p.push(0);
    let mut bytes = 0;
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            p.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(bytes)
}

fn load(at: Time) -> Sample {
    #[cfg(unix)]
    {
        let mut avg = [0.0; 3];
        if unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) } == 3
            && avg.iter().all(|v| v.is_finite() && *v >= 0.0)
        {
            return Sample::at(
                "os.load_average",
                at,
                json!({"one":avg[0],"five":avg[1],"fifteen":avg[2]}),
            );
        }
        Sample::missing("os.load_average", at, "unreadable")
    }
    #[cfg(not(unix))]
    Sample::missing("os.load_average", at, "unsupported")
}

async fn planner(bridge: &SignalingBridge) -> (Sample, Sample) {
    let at = Utc::now();
    let unavailable = |reason| {
        (
            Sample::missing("native.admitted_schema", at, reason),
            Sample::missing("native.projects", at, reason),
        )
    };
    let Ok(owner) = bridge.native_owner() else {
        return unavailable("not_connected");
    };
    let area = match owner.admit() {
        Ok(area) => area,
        Err(state) => {
            return unavailable(match state {
                NotNow::Starting => "starting",
                NotNow::Closing => "closing",
                NotNow::Unavailable(_) => "unavailable",
            })
        }
    };
    let schema = Sample::at(
        "native.admitted_schema",
        at,
        json!(crate::native::db::SCHEMA_VERSION),
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let projects = match timeout_at(deadline, area.projects()).await {
        Ok(Ok(list)) => list,
        Ok(Err(_)) => {
            return (
                schema,
                Sample::missing("native.projects", Utc::now(), "unreadable"),
            )
        }
        Err(_) => {
            return (
                schema,
                Sample::missing("native.projects", Utc::now(), "timed_out"),
            )
        }
    };
    let health = area.health();
    let mut page = Page::new(projects.len());
    for project in projects.into_iter().take(16) {
        let until = deadline.min(Instant::now() + Duration::from_secs(1));
        let result = timeout_at(until, area.board(&project.project)).await;
        let now = Utc::now();
        let tasks = match result {
            Ok(Ok(Some(board))) => project_tasks(board, now, health.list_readable),
            Ok(Ok(None)) => Sample::missing("native.board", now, "missing"),
            Ok(Err(_)) => Sample::missing("native.board", now, "unreadable"),
            Err(_) => Sample::missing("native.board", now, "timed_out"),
        };
        page.push(json!({"project":label(&project.project),"watcher_at":health.looked_at,"paused_at":project.paused_at,"tasks":tasks}),16,8000);
    }
    (schema, Sample::at("native.projects", at, json!(page)))
}

/// What a run's start asked for, and what its session's own record says it
/// runs on (`runs_on`: the model and effort of its newest reply that the API
/// answered, and that reply's time), with what is not known left out; `None`
/// when there is neither.
fn run_model(run: &crate::native::board::RunView) -> Option<Value> {
    let mut model = serde_json::Map::new();
    for (key, value, most) in [("label", &run.model_label, 128), ("asked", &run.model_asked, 128), ("effort_asked", &run.effort_asked, 32)] {
        if let Some(value) = value {
            model.insert(key.into(), json!(safe(value, most)));
        }
    }
    if let Some(seen) = &run.model_seen {
        let mut runs_on = serde_json::Map::new();
        runs_on.insert("model".into(), json!(safe(seen, 128)));
        for (key, value, most) in [("effort", &run.effort_seen, 32), ("seen_at", &run.model_seen_at, 40)] {
            if let Some(value) = value {
                runs_on.insert(key.into(), json!(safe(value, most)));
            }
        }
        model.insert("runs_on".into(), Value::Object(runs_on));
    }
    (!model.is_empty()).then_some(Value::Object(model))
}

fn project_tasks(board: Board, at: Time, readable: Option<bool>) -> Sample {
    let mut page = Page::new(0);
    for task in board.tasks {
        let run = task.run.filter(|r| r.sight != "no_process").map(|r| {
            let sight = match r.sight.as_str() {
                "working" | "waiting" | "idle" | "gone" => r.sight.as_str(),
                _ => "unknown",
            };
            let mut shown = json!({"id":r.id, "sight":sight,
                "seen_at":r.last_seen_at.clone().filter(|_|sight!="unknown")});
            if let Some(model) = run_model(&r) {
                shown["model"] = model;
            }
            shown
        });
        let start = task.start_request.map(|r| {
            json!({
                "id":r.id, "state":label(&r.state),
                "requested_at":r.created_at, "next_check_at":r.next_check_at
            })
        });
        if task.hold || run.is_some() || start.is_some() {
            page.omitted += 1;
            page.push(json!({"task":task.id,"number":task.number,"held":task.hold,"run":run,"start":start}),32,5500);
        }
    }
    let sample = Sample::at("native.board", at, json!(page));
    if readable == Some(false) {
        sample.flag("partial", "watcher_unreadable")
    } else {
        sample
    }
}
