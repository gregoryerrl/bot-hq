// A Windows RELEASE build is a GUI-subsystem program: no console window opens
// beside the app, and closing one can no longer quit bot-hq and every agent
// with it. Every child it starts carries CREATE_NO_WINDOW (`bot_hq::process`),
// and a CLI subcommand started bare from a terminal attaches to the parent's
// console (`attach_parent_console_if_bare`). A debug build stays a console
// program, so `cargo run` keeps its log in the terminal.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Result;
use bot_hq::cli_args::First;
use bot_hq::core::AppState as CoreAppState;
use bot_hq::paths::{LockGuard, Paths};
use bot_hq::plugins::Heartbeat;
use bot_hq::plugins::PluginRegistry;
use bot_hq::policy::{hooks, ViolationsLog};
use bot_hq::signaling::{start_signaling_server, SignalingBridge};
use bot_hq::storage::{GC_RETENTION_DAYS, Storage};
use bot_hq::tauri_events;
use bot_hq::tauri_events::types::AgentMessage;
use serde_json::Value;
use std::sync::Arc;
use tauri::Emitter;
use tokio::runtime::Builder;
use tracing_subscriber::EnvFilter;

// The session meeting opens the microphone in the webview, and WebKit refuses
// it unless the app's Info.plist describes microphone use. `./start` runs the
// bare binary, which has no bundle to carry one: tauri-codegen embeds a plist
// only in dev mode, and bot-hq always builds with `custom-protocol`. So the
// root `Info.plist` is embedded here (`__TEXT,__info_plist`); the bundler
// merges the same file into a packaged `.app` on its own.
#[cfg(target_os = "macos")]
tauri::embed_plist::embed_info_plist!("../Info.plist");

fn main() -> Result<()> {
    #[cfg(unix)]
    bot_hq::restart::admission::mark_process_start();
    let args: Vec<String> = std::env::args().collect();
    // Before anything is read or started: a bare word that is no command opens
    // no window on the live data folder (feedback #196).
    let first = bot_hq::cli_args::first(&args);
    #[cfg(windows)]
    if matches!(&first, First::Version | First::Help | First::Unknown(_)) || matches!(&first, First::Command(c) if c.prints) {
        attach_parent_console_if_bare();
    }
    match first {
        First::Window | First::Command(_) => {}
        First::Version => {
            println!("bot-hq {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        First::Help => {
            print!("{}", bot_hq::cli_args::usage());
            return Ok(());
        }
        First::Unknown(word) => {
            eprint!("bot-hq: unknown command: {word}\n\n{}", bot_hq::cli_args::usage());
            std::process::exit(2);
        }
    }
    #[cfg(unix)]
    if !matches!(&first, First::Command(c) if c.short_lived) {
        bot_hq::restart::remember_launch_environment();
    }
    // Default RUST_BACKTRACE=full so a Rust panic anywhere prints a full
    // backtrace to stderr. Without this the panic dies as a bare `abort()`
    // and we lose the panic site. User can pin a different level by
    // exporting RUST_BACKTRACE before launch.
    if std::env::var_os("RUST_BACKTRACE").is_none() {
        // SAFETY: single-threaded main-thread setup before any other threads spawn.
        unsafe {
            std::env::set_var("RUST_BACKTRACE", "full");
        }
    }

    // Chain a panic hook that SIGKILLs every registered claude-code child
    // BEFORE the original hook prints the panic + unwind reaches the FFI
    // barrier and aborts. Without this, a panic leaves every participant's
    // claude-code orphaned to launchd (the 2026-05-22 ghost-agent incident).
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        bot_hq::agents::spawn::reap_all_children();
        original_hook(info);
    }));

    // CLI subcommand dispatch — runs BEFORE GUI init so git hooks don't
    // pay the GUI startup cost. Hooks invoke us hundreds of milliseconds
    // per commit; the GUI takes seconds.
    if matches!(args.get(1).map(String::as_str),Some("restart-supervisor" | "restart-watch" | "restart-recover")) {
        #[cfg(unix)]
        {
            let result = bot_hq::restart::worker_cli(&args[1], &args[2..]);
            // A person reads the recovery command at a terminal: the reason
            // and the next step, without the backtrace set above for panics.
            if args[1] == "restart-recover" {
                if let Err(e) = result {
                    eprintln!("Error: {e:#}");
                    std::process::exit(1);
                }
                return Ok(());
            }
            return result;
        }
        #[cfg(not(unix))]
        anyhow::bail!("supervised restart is unavailable on this platform");
    }
    if args.len() >= 2 && args[1] == "policy-check" {
        return run_policy_check_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "install-hooks" {
        return run_install_hooks_cli(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("build-info") {
        anyhow::ensure!(args.len() == 3 && args[2] == "--json", "usage: bot-hq build-info --json");
        let manifest = bot_hq::core::build_info::BuildManifest::current();
        println!("{}", serde_json::to_string(&manifest)?);
        return Ok(());
    }
    // A native task's turn-end hook: Claude Code runs it at the end of each
    // turn, and it asks the running app whether a follow-up is waiting. With
    // any arguments at all it answers and exits 0. It is never the GUI, and a
    // fault inside it must not become an exit code: for a `Stop` hook, 2 means
    // "do not stop".
    if args.len() >= 2 && args[1] == "native-hook" {
        let _ = std::panic::catch_unwind(|| {
            bot_hq::native::hook::run(&args[2..], std::io::stdin().lock(), std::io::stdout().lock())
        });
        return Ok(());
    }
    // Regenerate the frontend TypeScript bindings without launching the GUI
    // (dev/CI). The GUI also exports these on startup; this is the headless path.
    if args.len() >= 2 && args[1] == "export-bindings" {
        anyhow::ensure!(args.len() <= 3, "usage: bot-hq export-bindings [output-file]");
        let output = args.get(2).map(String::as_str).unwrap_or("frontend/src/lib/bindings.ts");
        let builder = bot_hq::tauri_specta_gen::builder();
        builder
            .export(
                bot_hq::tauri_specta_gen::typescript_config(),
                output,
            )
            .map_err(|e| anyhow::anyhow!("tauri-specta export failed: {e}"))?;
        println!("bindings exported to {output}");
        return Ok(());
    }

    // The program file as it stands at launch, before anything could rebuild
    // it — the footer compares against this to say "restart pending" when the
    // git hooks are already running a newer file than this app (2026-09-25).
    bot_hq::core::build_info::record_launch_stamp();

    // Everything from here on is the GUI launch, wrapped so a fatal error
    // before the window exists is REPORTED — log file + native dialog — and
    // not just returned to a stderr nobody is reading. See
    // `report_startup_fatal` for the 1.0.1 incident this answers.
    let mut startup = StartupState::default();
    let outcome = run_gui(&mut startup);
    if let Err(e) = &outcome {
        report_startup_fatal(e, &startup);
    }
    // `startup` — and the file-sink guard inside it — drops here, AFTER the
    // error line was written: dropping the guard is what flushes the file.
    outcome
}

/// What `main`'s fail-loud wrapper needs from the GUI startup path, filled in
/// by [`run_gui`] as each becomes available and read only on `Err`.
#[derive(Default)]
struct StartupState {
    /// `init_logging`'s guard — `None` until logging is up. Parked here
    /// rather than as a `run_gui` local so it is still alive when `main`
    /// writes the fatal-error line: dropping it is what flushes the
    /// non-blocking file sink, and a line written after the drop is silently
    /// lost (see `init_logging`).
    log_guard: Option<tracing_appender::non_blocking::WorkerGuard>,
    /// `<data_dir>/.local/logs/`, known once `Paths` resolved; the dialog
    /// names it so the user knows where to look.
    logs_dir: Option<std::path::PathBuf>,
}

/// The GUI launch proper — everything after the CLI arms, through Tauri's
/// event loop, returning once the window closes. Split out of `main` so a
/// fatal error anywhere on the way up comes back as one `Err` that `main`
/// can report (see [`report_startup_fatal`]); `startup` receives the logs
/// dir and the log guard as soon as each exists.
async fn finish_gui_shutdown(native:&Arc<bot_hq::native::handle::Handle<bot_hq::native::area::Native>>) {
    bot_hq::agents::spawn::reap_all_children();
    bot_hq::tauri_cmd::native::see_out_on_signal(native,bot_hq::tauri_cmd::native::EXIT_BUDGET).await;
    #[cfg(unix)]
    bot_hq::restart::admission::mark_deliberate_end();
    std::process::exit(0);
}

/// A supervised start reports `serving` once its signaling server accepts a
/// connection, then `ready` once the planner answers a read. A planner that
/// fails, or has not opened within the patience the supervisor gave, is
/// reported `degraded`: the supervisor stops a candidate for that, and keeps
/// a kept build running without its planner.
#[cfg(unix)]
async fn announce_restart_ready(
    native: &Arc<bot_hq::native::handle::Handle<bot_hq::native::area::Native>>,
    signaling: std::net::SocketAddr,
    ready: &bot_hq::restart::admission::Readiness,
) -> Result<()> {
    // One clock with the supervisor: from process start, not Tauri setup.
    let (deadline, patience) = ready.planner_deadline();
    let end = tokio::time::Instant::from_std(deadline);
    tokio::net::TcpStream::connect(signaling).await?;
    ready.announce_serving(signaling)?;
    let opened = loop {
        match native.admit() {
            Ok(area) => {
                break area
                    .projects()
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("the planner's first read failed: {e:#}"))
            }
            Err(bot_hq::native::handle::NotNow::Starting) if tokio::time::Instant::now() < end => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(bot_hq::native::handle::NotNow::Starting) => {
                break Err(format!("the planner did not open within {} s of the process start", patience.as_secs()))
            }
            Err(not_now) => break Err(format!("the planner did not open: {not_now:?}")),
        }
    };
    match opened {
        Ok(()) => ready.announce(bot_hq::native::db::SCHEMA_VERSION, signaling),
        Err(why) => {
            ready.announce_degraded(signaling, &why)?;
            anyhow::bail!(why)
        }
    }
}

fn run_gui(startup: &mut StartupState) -> Result<()> {
    #[cfg(unix)]
    let startup_admission = bot_hq::restart::admission::enter_gui()?;
    // Load .env if present (best-effort; ignored if missing). Runs BEFORE
    // logging is initialised so a `RUST_LOG` set there reaches `EnvFilter`.
    if let Ok(env_path) = std::env::current_dir().map(|p| p.join(".env")) {
        let _ = load_env_file(&env_path);
    }

    let paths = Paths::from_env()?;
    // Known from here on, so the fatal-error dialog can name the directory
    // even when `init` (or logging itself) is what fails.
    startup.logs_dir = Some(paths.logs_dir.clone());
    let init_outcome = paths.init()?;
    // The data home's own lock, before either database is opened and before
    // the logging thread starts (taking it edits this process's
    // environment): a restore or a schema-changing install in progress
    // refuses this start, loudly; so does an unfinished restore's marker.
    #[cfg(unix)]
    let instance = bot_hq::restart::instance::GuiInstance::enter(&paths.local_dir)?;
    #[cfg(unix)]
    bot_hq::restart::instance::refuse_during_restore(&paths.local_dir)?;
    // Logging comes up only now: the file sink needs `<data_dir>/.local/logs/`
    // to exist. Anything that fails above propagates via `?` and is reported
    // by main (stderr + dialog), so nothing diagnostic is lost by the wait.
    // The guard must live until the process exits — see `init_logging`; it is
    // parked on `startup` so `main` still holds it while reporting a failure.
    startup.log_guard = Some(init_logging(&paths));
    tracing::info!("bot-hq starting");
    tracing::info!(data_dir = %paths.data_dir.display(), outcome = ?init_outcome, "data dir ready");

    let _lock = LockGuard::acquire(&paths.lock_path)?;
    #[cfg(unix)]
    if let Some(lease) = &startup_admission { lease.claimed_data_home()?; }
    // Held for this process's life; an inherited exclusive hold turns shared
    // only now that the pid lock is ours.
    #[cfg(unix)]
    instance.claimed_data_home()?;

    // Tokio runtime on dedicated worker threads. Tauri owns the OS main
    // thread; all async I/O (storage, agents, HTTP, bridge subscriber)
    // runs on this runtime.
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let rt = runtime.handle().clone();

    let (core, storage_arc, bridge_arc, journal_ready, driver_links_ready) =
        runtime.block_on(async {
            let storage = Storage::open(&paths.db_path).await?;
            // A Pause the last run stored outlived it (#199): marked carried,
            // its reading at rest, its session's turn record cleared — before
            // anything can start a session or read who holds a turn.
            match storage.carry_pauses_at_boot().await {
                Ok(n) if n > 0 => tracing::info!(carried = n, "paused sessions stay paused across the relaunch"),
                Ok(_) => {}
                Err(e) => tracing::warn!(?e, "boot: the stored Pauses could not be carried; they still hold their sessions"),
            }
            // Whose turn that stop cut: its next page says so. After the
            // Pauses, whose sessions hold no turn any more.
            if let Err(e) = storage.note_turns_cut_by_a_stop().await {
                tracing::warn!(?e, "boot: whose turn the last stop cut could not be read");
            }
            // Boot orphan sweep (2026-08-15): a restart over a mid-turn session
            // kills the turn without a stop — the box reopens bannerless and
            // the watchdog needs its whole grace to notice. Sessions whose
            // last recorded state was busy/cancelling get the restart halt so
            // they land inside the every-stop-is-a-HALT model immediately.
            match storage.halt_orphaned_busy_sessions().await {
                Ok(n) if n > 0 => {
                    tracing::info!(halted = n, "restart-orphaned sessions wear the halt banner")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(?e, "boot orphan sweep failed"),
            }
            // Boot-time tray reconciliation: withdraw pending rows left on closed or
            // orphaned sessions (cruft from a close under a pre-fix binary). Keeps
            // the notification bell honest without waiting on a one-shot migration.
            match storage.withdraw_pending_tray_for_closed_or_orphaned().await {
                Ok(n) if n > 0 => {
                    tracing::info!(withdrawn = n, "swept stale pending tray rows at startup")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(?e, "startup tray sweep failed"),
            }
            // GC: drop resolved tray rows older than GC_RETENTION_DAYS so session_tray
            // stays bounded — resolved rows are never read again (the in-chat
            // tray + counters only surface pending).
            match storage.purge_resolved_tray(GC_RETENTION_DAYS).await {
                Ok(gc) => {
                    if gc.purged > 0 {
                        tracing::info!(purged = gc.purged, "purged old resolved tray rows at startup")
                    }
                    if !gc.left.is_empty() {
                        tracing::info!(
                            count = gc.left.len(),
                            first = ?gc.left.iter().take(20).collect::<Vec<_>>(),
                            "left old resolved tray rows that a newer row replaces"
                        )
                    }
                }
                Err(e) => tracing::warn!(?e, "startup tray GC failed"),
            }
            // Same GC posture for the activity timeline: small per session, but
            // unbounded over time without this.
            match storage.purge_activity_events(GC_RETENTION_DAYS).await {
                Ok(n) if n > 0 => {
                    tracing::info!(purged = n, "purged old activity events at startup")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(?e, "startup activity-event GC failed"),
            }
            // And for the five other append-only telemetry tables (round 10):
            // deliveries grow N× `messages`, the rest once per turn / tool call
            // / Stop; none is read past this horizon. `messages` is not swept —
            // its retention is the user's parked decision.
            for (what, purged) in [
                (
                    "participant deliveries",
                    storage.purge_participant_deliveries(GC_RETENTION_DAYS).await,
                ),
                ("context readings", storage.purge_context_readings(GC_RETENTION_DAYS).await),
                ("retrieval events", storage.purge_retrieval_events(GC_RETENTION_DAYS).await),
                ("cancel events", storage.purge_cancel_events(GC_RETENTION_DAYS).await),
                ("CL reads", storage.purge_cl_reads(GC_RETENTION_DAYS).await),
                // Feedback #49: atoms of a project that no longer exists.
                ("orphan CL atoms", storage.purge_orphan_atoms().await),
            ] {
                match purged {
                    Ok(n) if n > 0 => tracing::info!(purged = n, what, "startup GC"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(?e, what, "startup GC failed"),
                }
            }
            let violations = ViolationsLog::new(&paths.data_dir);
            // Wipe the per-session policy snapshots of sessions that are no
            // longer open. The OPEN sessions keep theirs: that file is the
            // session's sole policy, gear-tab edits included, and wiping it
            // reset the user's toggles on every relaunch.
            match storage.list_active_sessions().await {
                Ok(open) => {
                    let keep = open.into_iter().map(|s| s.id).collect();
                    match bot_hq::policy::session_policy::purge_session_policies_except(&paths.data_dir, &keep) {
                        Ok(n) if n > 0 => tracing::info!(purged = n, "startup GC: closed sessions' policy snapshots"),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(?e, "purging closed sessions' policy snapshots failed at startup"),
                    }
                }
                Err(e) => tracing::warn!(?e, "could not list the open sessions; policy snapshots left as they are"),
            }
            let bridge = SignalingBridge::with_policy(violations, paths.data_dir.clone());
            bridge.set_storage(storage.clone()).await;
            // A run the previous process was cut off in is reported, never
            // re-run (0100) — before the scheduler can look at the table.
            let interrupted = bridge.report_interrupted_gate_runs().await;
            if interrupted > 0 {
                tracing::warn!(interrupted, "approved gate runs the previous process was cut off in; reported, not re-run");
            }
            // A candidate that changes a database schema (the second restart
            // protocol) reaches its admission point here, before the first
            // thing that writes on its own (the gate runner below; sessions
            // and the planner come later): the classic database is upgraded
            // (`Storage::open` above), the planner's upgrade runs now in its
            // one transaction, and the receipt says `admitting`. Failing
            // either ends the launch before anything was admitted.
            #[cfg(unix)]
            if let Some(ready) = startup_admission
                .as_ref()
                .and_then(|lease| lease.readiness())
                .filter(|ready| ready.changes_schema())
            {
                bot_hq::native::db::NativeDb::open(&bot_hq::native::db::NativeDb::file_under(&paths.local_dir))
                    .await
                    .map_err(|e| e.context("upgrading the planner database before admission"))?
                    .close()
                    .await;
                ready
                    .announce_admitting()
                    .map_err(|e| e.context("reporting the admission point"))?;
            }
            // Windowed gates approved before their window opened run from here
            // (feedback #66a); a relaunch re-reads the due rows, so nothing is
            // re-armed by hand.
            bridge.spawn_scheduled_gate_runner();
            // The control-event journal a Driver pages with `app_control
            // events` (Plan 5c): the restart marker, the reconciliation of
            // pending decisions and standing halts, then every broadcast.
            let (driver_links_ready, driver_links) = tokio::sync::oneshot::channel();
            let journal_ready = bridge.spawn_control_event_journal_after(Some(driver_links));
            if let Err(e) = cl_startup_init(&storage, &bridge, &paths.data_dir).await {
                tracing::warn!(?e, "cl startup init failed — index may be partial");
            }
            let mut server = start_signaling_server(bridge.clone()).await?;
            tracing::info!(addr = %server.local_addr, "signaling server up");
            // Persist the bound address so the git pre-push hook (a separate
            // subprocess) can POST `/hooks/pre-push` to surface a per-push approval
            // prompt under `push_gate=ask`. Non-fatal; the hook fail-closes if the
            // file is absent. Registered on the server so it's removed on clean exit.
            if let Err(e) = paths.write_signaling_addr(server.local_addr) {
                tracing::warn!(?e, "failed to persist signaling addr for the pre-push hook");
            }
            server.set_addr_file(paths.signaling_addr_path.clone());
            // This launch's hook secret: the hook subprocesses read it at run
            // time and present it on `/hooks/*`. A failed write leaves the
            // bridge with no token registered, which REFUSES both routes — the
            // hooks then fall back to their no-app wording (a blocked push, a
            // "call action_gate" refusal); never an unauthenticated park.
            match paths.write_hook_token() {
                Ok(token) => bridge.set_hook_token(&token),
                Err(e) => tracing::error!(
                    ?e,
                    "failed to write the hook token — /hooks/* will refuse every call until relaunch"
                ),
            }
            server.set_hook_token_file(paths.hook_token_path.clone());
            // The git hooks' boundary probe (#217 C2b-2, `policy::hook_trust`):
            // written before any session installs or refreshes its hooks, and
            // kept at shutdown, so a person's commit with the app closed still
            // reads it. A hook that reads it and finds none takes its strict
            // path (C2b-2c), which refuses what it cannot establish.
            if let Err(e) = bot_hq::policy::hook_trust::ensure_probe(&paths.data_dir) {
                tracing::error!(?e, "failed to write the hooks' boundary probe — session commits are refused until relaunch");
            }
            // The key the app signs those hooks' strict-path answers with. Made
            // (with its public half) before the server answers any of them;
            // without it the answers are "unavailable" and the hooks refuse.
            match bot_hq::policy::hook_trust::ensure_signing_key(&paths.data_dir) {
                Ok(key) => bridge.set_hook_signing_key(key),
                Err(e) => tracing::error!(?e, "failed to load the hooks' signing key — strict-path hooks refuse until relaunch"),
            }

            // Local normalizing proxy for participants whose model row has a
            // custom `base_url` (a non-first-party, Anthropic-compatible
            // gateway): strips request-build-time `role:"system"`
            // injections that strict gateways 400 on. Soft-fail — if it can't
            // bind, those agents hit their gateway directly and the rest of
            // bot-hq is unaffected. Started before any agent spawns so the addr
            // is installed by the time `build_command` reads it.
            match bot_hq::agents::llm_proxy::start_llm_proxy().await {
                Ok(proxy) => {
                    tracing::info!(addr = %proxy.local_addr, "llm normalizing proxy up");
                    bot_hq::agents::llm_proxy::install_global(proxy);
                }
                Err(e) => tracing::warn!(
                    ?e,
                    "llm proxy failed to start — agents on custom gateways will hit them directly"
                ),
            }
            let storage_arc = Arc::new(storage.clone());
            let bridge_arc = bridge.clone();
            // Opt-in diagnostics: seed the enabled atomic, queue this boot's
            // app_launch, start the flusher loop. Spawned — never blocks boot.
            bot_hq::core::telemetry::start(storage.clone(), paths.local_dir.clone());
            // Fail-loud startup watchdog (1.0.1 Batch 5): if no page ever
            // finishes loading, say so on stderr + log + diagnostics instead
            // of sitting alive and silent (the Fedora 1.0.0 failure mode).
            // Cancelled by the Builder's on_page_load hook below.
            bot_hq::core::webview_watchdog::arm(paths.local_dir.clone());
            // One-time starter offers (1.0.1): installs that predate 0077 but
            // never wrote a config file still get the offer — key absent AND
            // file absent. Spawned; never blocks boot.
            {
                let st = storage.clone();
                let dd = paths.data_dir.clone();
                tokio::spawn(async move {
                    if let Err(e) = bot_hq::policy::presets::backfill_offers(&st, &dd).await {
                        tracing::warn!(?e, "preset-offer backfill failed");
                    }
                });
            }
            let core = CoreAppState::new_shared(paths.clone(), storage, server).await;
            Ok::<_, anyhow::Error>((core, storage_arc, bridge_arc, journal_ready, driver_links_ready))
        })?;
    // Panic capture (hashes only, gated on the opt-in atomic) chains onto the
    // reaper hook installed above — capture first, then reap + print.
    bot_hq::core::telemetry::install_panic_capture(&paths.local_dir);

    // The native area's owner: there before anything can end the app, so that
    // every way out sees the area out. The area itself is started in `setup`.
    let native = bot_hq::native::handle::Handle::<bot_hq::native::area::Native>::new();
    // A delegated controller reaches the planner through the bridge (`app_control`, action `native`).
    bridge_arc.bind_native(&native);

    // Shutdown-signal handler. When killed from outside (SIGTERM from
    // launchd, SIGINT from terminal, SIGHUP on session disconnect), Tauri's
    // main-thread event loop never returns, so the panic-hook + signal-task
    // PID reapers are the only ways the claude-code children get killed.
    #[cfg(unix)]
    let native_for_signal = Arc::clone(&native);
    #[cfg(unix)]
    rt.spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        let mut sighup = signal(SignalKind::hangup()).ok();
        tokio::select! {
            _ = async { if let Some(s) = sigterm.as_mut() { s.recv().await; } }, if sigterm.is_some() => {}
            _ = async { if let Some(s) = sigint.as_mut() { s.recv().await; } }, if sigint.is_some() => {}
            _ = async { if let Some(s) = sighup.as_mut() { s.recv().await; } }, if sighup.is_some() => {}
            else => {
                tracing::warn!("no signal handlers installed; shutdown won't trigger child reap via signal");
                std::future::pending::<()>().await;
            }
        }
        tracing::warn!("shutdown signal received; reaping children");
        finish_gui_shutdown(&native_for_signal).await;
    });

    // Windows twin: ctrl_c ≈ SIGINT, ctrl_close ≈ SIGHUP (console window
    // closed), ctrl_shutdown ≈ SIGTERM (logoff/OS shutdown). Windows has no
    // kill-children-on-parent-exit semantics, so the reap walk matters just
    // as much here as on unix.
    #[cfg(windows)]
    let native_for_signal = Arc::clone(&native);
    #[cfg(windows)]
    rt.spawn(async move {
        use tokio::signal::windows;
        let mut ctrl_c = windows::ctrl_c().ok();
        let mut ctrl_close = windows::ctrl_close().ok();
        let mut ctrl_shutdown = windows::ctrl_shutdown().ok();
        tokio::select! {
            _ = async { if let Some(s) = ctrl_c.as_mut() { s.recv().await; } }, if ctrl_c.is_some() => {}
            _ = async { if let Some(s) = ctrl_close.as_mut() { s.recv().await; } }, if ctrl_close.is_some() => {}
            _ = async { if let Some(s) = ctrl_shutdown.as_mut() { s.recv().await; } }, if ctrl_shutdown.is_some() => {}
            else => {
                tracing::warn!("no signal handlers installed; shutdown won't trigger child reap via signal");
                std::future::pending::<()>().await;
            }
        }
        tracing::warn!("shutdown signal received; reaping children");
        finish_gui_shutdown(&native_for_signal).await;
    });

    // Export TypeScript bindings for the frontend at startup. Writes
    // `frontend/src/lib/bindings.ts` so the React side sees current
    // command signatures. Guarded on the target dir already existing:
    // the export CREATES missing intermediate dirs, so an unguarded call
    // litters `frontend/` into whatever CWD the app was launched from
    // (e.g. `~/frontend/` for a release app started from a terminal).
    // Repo-root launches keep the documented auto-regen; everywhere else
    // skips. Headless regen: `bot-hq export-bindings` (CLI branch above).
    let specta_builder = bot_hq::tauri_specta_gen::builder();
    if std::path::Path::new("frontend/src/lib").is_dir() {
        if let Err(e) = specta_builder.export(
            bot_hq::tauri_specta_gen::typescript_config(),
            "frontend/src/lib/bindings.ts",
        ) {
            tracing::warn!(
                ?e,
                "tauri-specta bindings export failed (frontend may have stale types)"
            );
        }
    } else {
        tracing::debug!("skipping bindings export (frontend/src/lib not present in cwd)");
    }

    // Plugin registry — scans `<data_dir>/plugins/` and owns the heartbeat
    // + enabled-cache state. Constructed eagerly so we can pass it to
    // Tauri's `.manage()` AND share it with the `bhq-plugin://` scheme
    // handler and the setup-time sweep loop.
    let registry = Arc::new(PluginRegistry::new(paths.data_dir.clone()));

    // Seed the enabled-plugin cache + re-register enabled plugins with the
    // heartbeat. Both otherwise only happen on install/enable, so a restart
    // would leave the `bhq-plugin://` handler refusing every plugin and the
    // sweep loop watching nothing.
    runtime.block_on(async {
        match storage_arc.list_plugins().await {
            Ok(rows) => {
                // Consent-frozen per-plugin caches, seeded for ALL installed
                // rows (enable/disable never re-reads the DB): serve root
                // (linked installs point at the user's source dir), granted
                // capabilities (parsed from the STORED manifest — the disk
                // manifest is never the grant authority), and CSP headers.
                for row in &rows {
                    let root = if row.linked {
                        std::path::PathBuf::from(&row.dir_path)
                    } else {
                        registry.plugin_dir(&row.id)
                    };
                    registry.set_serve_root(&row.id, Some(root));
                    match bot_hq::plugins::PluginManifest::parse(&row.manifest_json) {
                        Ok(m) => registry
                            .set_granted_caps(&row.id, Some(m.requested_capabilities)),
                        Err(e) => tracing::warn!(
                            ?e,
                            plugin_id = %row.id,
                            "unparseable stored manifest; plugin gets no capability grants"
                        ),
                    }
                    if let Some(csp_json) = &row.csp_json {
                        match serde_json::from_str::<bot_hq::plugins::CspExtraOrigins>(csp_json) {
                            Ok(extra) => registry.set_csp_header(
                                &row.id,
                                Some(bot_hq::plugins::serve::build_plugin_csp(Some(&extra))),
                            ),
                            Err(e) => tracing::warn!(
                                ?e,
                                plugin_id = %row.id,
                                "invalid csp_json grant; serving default CSP"
                            ),
                        }
                    }
                }
                let enabled: std::collections::HashSet<String> = rows
                    .into_iter()
                    .filter(|r| r.enabled)
                    .map(|r| r.id)
                    .collect();
                for id in &enabled {
                    registry.heartbeat.register(id);
                }
                registry.set_enabled_ids(enabled);
            }
            Err(e) => tracing::warn!(?e, "plugin enabled-cache boot seed failed"),
        }
    });

    // Hand off to Tauri. Tauri owns the OS main thread.
    let storage_for_subscriber = Arc::clone(&storage_arc);
    let bridge_for_subscriber = Arc::clone(&bridge_arc);
    let rt_for_setup = rt.clone();
    let (native_for_setup, native_for_exit, rt_for_exit) = (Arc::clone(&native), Arc::clone(&native), rt.clone());
    let core_for_setup = Arc::clone(&core);
    let registry_for_setup = Arc::clone(&registry);
    let bridge_for_fs = Arc::clone(&bridge_arc);
    let paths_for_fs = paths.clone();
    // Find in record: the index over the record, in a file of its own. Only
    // this process, which holds the instance lock, makes and follows it.
    let record_index =
        bot_hq::storage::record_index::RecordIndex::new(&paths.db_path, bot_hq::policy::secret_scan::redact, bot_hq::paths::free_bytes);
    let record_index_for_setup = Arc::clone(&record_index);
    // A supervised restart waits for this app to say it serves.
    #[cfg(unix)]
    let restart_ready = startup_admission
        .as_ref()
        .and_then(|lease| lease.readiness());

    tauri::Builder::default()
        // Opener plugin — the update banner's "Download" button opens the
        // GitHub release page in the system browser via `openUrl`.
        .plugin(tauri_plugin_opener::init())
        // Dialog plugin — native folder picker for the New-project / working-repo
        // path fields (replaces blind text-entry of paths).
        .plugin(tauri_plugin_dialog::init())
        // Notification plugin — needs-you escalation to OS notifications while
        // the window is unfocused (questions, approvals, gates, halts). The
        // frontend owns the policy (useOsNotifications); permission is
        // requested lazily at the first real send.
        .plugin(tauri_plugin_notification::init())
        // Cancel side of the fail-loud startup watchdog (Batch 5): the first
        // FINISHED page load proves the webview came up, so the 30s timer in
        // `webview_watchdog::arm` emits nothing on a merely-slow machine.
        .on_page_load(|_, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                bot_hq::core::webview_watchdog::WEBVIEW_LOADED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
        // Plugin-bundle serving: `bhq-plugin://<id>/<path>` resolves to
        // `<data_dir>/plugins/<id>/<path>` for INSTALLED + ENABLED plugins
        // only. Registered once at Builder time — install/enable needs no
        // app restart because the handler re-reads the registry's enabled
        // cache per request. Resolution + traversal guards live in
        // `plugins::serve` (pure, unit-tested); this closure is http glue.
        .register_uri_scheme_protocol("bhq-plugin", {
            let registry = Arc::clone(&registry);
            move |_ctx, request| {
                use bot_hq::plugins::serve::{self, ServeError};
                let uri = request.uri();
                let outcome = serve::parse_plugin_request(uri.host(), uri.path())
                    .and_then(|(id, rel)| {
                        // Root comes from the registry's serve-root cache —
                        // normal installs resolve inside data_dir, linked
                        // installs at the user's source dir, and the guards
                        // in resolve_with_root treat either as the boundary.
                        serve::resolve_with_root(
                            registry.serve_root_for(id).as_deref(),
                            registry.is_enabled(id),
                            id,
                            rel,
                        )
                        .map(|resolved| (id.to_string(), resolved))
                    })
                    .and_then(|(id, (path, mime))| {
                        std::fs::read(&path)
                            .map(|body| (id, body, mime))
                            .map_err(|_| ServeError::NotFound)
                    });
                match outcome {
                    Ok((plugin_id, body, mime)) => tauri::http::Response::builder()
                        .status(200)
                        .header("Content-Type", mime)
                        // The consent-frozen per-plugin header, or the
                        // strict default for plugins without a grant.
                        .header(
                            "Content-Security-Policy",
                            registry
                                .csp_header_for(&plugin_id)
                                .unwrap_or_else(|| serve::PLUGIN_CSP.to_string()),
                        )
                        .header("Cache-Control", "no-store")
                        .body(body)
                        .unwrap_or_else(|_| plugin_asset_error(500)),
                    Err(err) => {
                        tracing::debug!(?err, uri = %uri, "bhq-plugin asset refused");
                        plugin_asset_error(match err {
                            ServeError::Disabled => 403,
                            ServeError::BadRequest => 400,
                            _ => 404,
                        })
                    }
                }
            }
        })
        .manage(Arc::clone(&storage_arc))
        .manage(Arc::clone(&bridge_arc))
        .manage(Arc::clone(&core))
        .manage(Arc::clone(&registry))
        .manage(Arc::clone(&native))
        .manage(record_index)
        .invoke_handler(specta_builder.invoke_handler())
        .setup(move |app| {
            // Tauri's setup runs on the OS main thread outside any Tokio
            // runtime context. spawn_subscriber + BatchEmitter::new both call
            // `tokio::spawn` internally (thread-local lookup), so we have to
            // enter the runtime for the duration of those calls. The spawned
            // tasks themselves are bound to the runtime once registered.
            let _rt_guard = rt_for_setup.enter();
            // Stash the AppHandle on CoreAppState AND on the bridge so MCP
            // tools (screenshot, webview automation) can reach the webview.
            // CoreAppState's copy serves the app layer (`session:created`,
            // the close path); the bridge copy is for the MCP tools (per-agent
            // jsonrpc.rs), which don't see CoreAppState. Set-once — ignore the
            // Err on duplicate.
            let handle = app.handle().clone();
            let _ = core_for_setup.app_handle.set(handle.clone());
            bridge_for_subscriber.set_app_handle(handle);
            // Share the app's terminal registry with the bridge so a
            // controller's native terminal and setup operations reach the same
            // terminals the window renders.
            bridge_for_subscriber.set_terminal_registry(Arc::clone(&core_for_setup.terminals));
            // Wire the bridge subscriber: SignalingEvent stream → Tauri emit.
            let app_handle_for_msgs = app.handle().clone();
            let app_handle_for_events = app.handle().clone();
            tauri_events::spawn_subscriber(
                bridge_for_subscriber,
                storage_for_subscriber,
                move |msgs: Vec<AgentMessage>| {
                    if let Err(e) = app_handle_for_msgs
                        .emit(AgentMessage::EVENT_NAME_BATCH, &msgs)
                    {
                        tracing::warn!(?e, "emit agent.messages.batch failed");
                    }
                },
                move |name: &str, payload: Value| {
                    if let Err(e) = app_handle_for_events.emit(name, &payload) {
                        tracing::warn!(?e, event = name, "emit event failed");
                    }
                },
            );
            // Filesystem watcher → CL freshness. Watches the Context Library
            // dir; on a debounced change it re-syncs the index for the affected
            // scope and emits `cl:changed` so the UI refetches the now-current
            // index. Best-effort — a failure here just leaves CL views on their
            // existing poll. (Inside the rt guard above, so its tokio::spawn works.)
            let app_handle_for_fs = app.handle().clone();
            match tauri_events::spawn_fs_watcher(
                paths_for_fs,
                bridge_for_fs,
                move |name: &str, payload: Value| {
                    if let Err(e) = app_handle_for_fs.emit(name, &payload) {
                        tracing::warn!(?e, event = name, "emit fs event failed");
                    }
                },
            ) {
                // Stash the handle so the plugin lifecycle commands can register
                // served dirs later.
                Ok(handle) => {
                    // Seed watches for already-enabled plugins' served dirs so
                    // `plugin:assets_changed` fires from boot (install/enable
                    // register later ones through the lifecycle commands).
                    for id in registry_for_setup.enabled_ids() {
                        if let Some(root) = registry_for_setup.serve_root_for(&id) {
                            handle.add_plugin_dir(&id, root);
                        }
                    }
                    let _ = core_for_setup.fs_watcher.set(handle);
                }
                Err(e) => {
                    tracing::warn!(?e, "fs watcher failed to start; CL views fall back to polling");
                }
            }
            // Control-event consumer for the agent-facing `close_session` /
            // `advance_phase` MCP tools (they only broadcast a SignalingEvent;
            // bridge_subscriber deliberately skips SessionCloseRequest and only
            // emits the frontend chip for AgentAdvancePhase, so without this the
            // backend close/advance never happens). The slow work (close kills
            // subprocesses) runs on a SEPARATE serial worker fed by an unbounded
            // queue — the broadcast recv loop only matches + hands off, so it
            // never blocks. A blocking handler used to let a MessagePersisted
            // flood lag the shared channel and silently DROP a close/advance.
            let core_for_worker = Arc::clone(&core_for_setup);
            let mut close_rx = core_for_setup.subscribe_signaling();
            let (ctrl_tx, mut ctrl_rx) =
                tokio::sync::mpsc::unbounded_channel::<bot_hq::signaling::SignalingEvent>();
            tokio::spawn(async move {
                use bot_hq::signaling::SignalingEvent;
                while let Some(ev) = ctrl_rx.recv().await {
                    match ev {
                        SignalingEvent::SessionCloseRequest { session_id, archive, .. } => {
                            if let Err(e) =
                                core_for_worker
                                    .close_session(
                                        &session_id,
                                        archive,
                                        bot_hq::core::close_learnings::ClosePath::Agent,
                                    )
                                    .await
                            {
                                tracing::warn!(?e, %session_id, "close_session via MCP event failed");
                            }
                        }
                        SignalingEvent::HaltAcked { session_id, agent, incarnation, own, temporary } => {
                            // rc3 D35: the declarer said it is waiting — stop
                            // its residual generation so the halt is a halt.
                            // Keyed on the halt tool's RESULT reaching the
                            // declarer's own stream (round 8, A1b), not on the
                            // AwaitingUser state change: fired from the state
                            // change, the interrupt raced the tool ack and the
                            // agent's transcript showed its own halt as
                            // rejected. By the time the result is in the
                            // stream there is nothing left to race.
                            core_for_worker.halt_declared(&session_id, &agent, incarnation, own, temporary).await;
                        }
                        SignalingEvent::StrayTurn { session_id, agent, epoch, incarnation, paused_stray } => {
                            // D3: a turn nobody dealt, while another
                            // participant holds the ring — stop it; the agent
                            // picks it up at its next dealt turn. Spawned:
                            // stopping it may wait out an atomic operation (a
                            // commit, a push), and this worker must not stall
                            // behind it.
                            let core = Arc::clone(&core_for_worker);
                            tokio::spawn(async move {
                                match paused_stray {
                                    // #216 A2: the session is paused — stopped
                                    // whatever D3 says, ended if it ignores it.
                                    Some(stray) => core.paused_stray_turn(&session_id, &agent, epoch, stray, incarnation).await,
                                    None => core.stray_turn(&session_id, &agent, epoch, Some(incarnation)).await,
                                }
                            });
                        }
                        SignalingEvent::StagedDeliveryDue { session_id, finished } => {
                            // The ring reached a boundary with a stage
                            // pending: deliver it through the one send path.
                            core_for_worker.deliver_staged(&session_id).await;
                            core_for_worker.bridge.finish_staged_delivery(&session_id, finished).await;
                        }
                        SignalingEvent::AgentAdvancePhase { session_id, target, .. } => {
                            match bot_hq::core::ipav::IpavPhase::parse(&target) {
                                Some(phase) => {
                                    if let Err(e) =
                                        core_for_worker
                                            .advance_phase(
                                                &session_id,
                                                phase,
                                                bot_hq::core::state::PhaseAdvanceSource::Agent,
                                            )
                                            .await
                                    {
                                        tracing::warn!(?e, %session_id, %target, "advance_phase via MCP event failed");
                                    }
                                }
                                None => {
                                    tracing::warn!(%target, "advance_phase via MCP event: unparseable target");
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });
            tokio::spawn(async move {
                use bot_hq::signaling::SignalingEvent;
                use tokio::sync::broadcast::error::RecvError;
                loop {
                    match close_rx.recv().await {
                        Ok(
                            ev @ (SignalingEvent::SessionCloseRequest { .. }
                            | SignalingEvent::AgentAdvancePhase { .. }
                            | SignalingEvent::HaltAcked { .. }
                            | SignalingEvent::StrayTurn { .. }
                            | SignalingEvent::StagedDeliveryDue { .. }),
                        ) => {
                            // Unbounded hand-off → never blocks the broadcast drain.
                            let _ = ctrl_tx.send(ev);
                        }
                        Ok(_) => {}
                        Err(RecvError::Lagged(n)) => {
                            tracing::warn!(skipped = n, "control subscriber lagged");
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            });
            // Plugin heartbeat sweep loop. Ticks every PING_INTERVAL and
            // emits `plugin:crashed` for any iframe that crossed the
            // miss-limit this tick. The frontend tears down the iframe in
            // response. Skip mode on missed ticks: a backed-up runtime
            // shouldn't double-sweep and double-emit crash events.
            let app_handle_for_plugins = app.handle().clone();
            let heartbeat_for_sweep = Arc::clone(&registry_for_setup.heartbeat);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Heartbeat::ping_interval());
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let crashed = heartbeat_for_sweep.sweep();
                    for plugin_id in crashed {
                        if let Err(e) = app_handle_for_plugins.emit(
                            tauri_events::types::PLUGIN_CRASHED,
                            serde_json::json!({ "plugin_id": plugin_id }),
                        ) {
                            tracing::warn!(?e, plugin_id = %plugin_id, "emit plugin:crashed failed");
                        }
                    }
                }
            });
            // A session halted WITH a wake instant was promised a turn; the
            // wake needs a ring, and a boot alone gives nobody one. Bring
            // those rosters back now, so the re-armed halt deals the turn —
            // this is what `scripts/relaunch.sh` (a relaunch from inside a
            // session) comes back through.
            let core_for_wakes = Arc::clone(&core_for_setup);
            let (timers_ready, timers_wait) = tokio::sync::oneshot::channel();
            let core_for_timers = Arc::clone(&core_for_setup);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(15), timers_wait).await;
                core_for_timers.respawn_temporarily_halted_sessions().await;
            });
            tokio::spawn(async move {
                core_for_wakes.reconcile_project_drivers().await;
                let _ = driver_links_ready.send(());
                let _ = timers_ready.send(());
                core_for_wakes.respawn_project_drivers().await;
            });
            // The controllers holding an armed watch (Plan 5c-2) come back
            // once the control-event journal has started — its re-arm from
            // the durable journal is what the selection reads — however long
            // that takes: a slow start delays this pass, never skips it.
            let core_for_watches = Arc::clone(&core_for_setup);
            tokio::spawn(async move {
                match journal_ready.await {
                    Ok(()) => core_for_watches.respawn_watching_controllers().await,
                    Err(_) => tracing::warn!("boot: the control-event journal never reported its start; controllers holding an armed watch stay dormant until viewed"),
                }
            });
            // Native tasks: the area starts by itself on the runtime, and what
            // it says has changed is passed on to the window.
            let app_handle_for_native = app.handle().clone();
            bot_hq::tauri_cmd::native::start(&native_for_setup, &core_for_setup, move |change| {
                if let Err(e) = app_handle_for_native.emit(tauri_events::NativeChanged::EVENT_NAME, &change) {
                    tracing::warn!(?e, "emit native:changed failed");
                }
            });
            #[cfg(unix)]
            {
                let native_for_restart = Arc::clone(&native_for_setup);
                core_for_setup.bridge.start_restart_worker(&rt_for_setup, move || {
                    let native = Arc::clone(&native_for_restart);
                    async move { finish_gui_shutdown(&native).await }
                })?;
                if let Some(ready) = restart_ready {
                    let native = Arc::clone(&native_for_setup);
                    let signaling = core_for_setup.signaling_addr;
                    rt_for_setup.spawn(async move {
                        match announce_restart_ready(&native, signaling, &ready).await {
                            Ok(()) => tracing::info!("restart: reported ready to the supervisor"),
                            Err(e) => tracing::error!(error = %format!("{e:#}"), "restart: not ready; reported to the supervisor (a candidate is stopped, a kept build stays up without its planner)"),
                        }
                    });
                }
            }
            // The record's index starts once the window is up: nothing waits
            // for it, the ready line least of all.
            tokio::spawn(async move {
                tokio::time::sleep(RECORD_INDEX_STARTS_AFTER).await;
                record_index_for_setup.run().await;
            });
            tracing::info!("Tauri setup complete; webview launching");
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        // What `run(context)` does itself is `build` and then this, with a
        // callback that does nothing. Ours sees the native area out at the
        // loop's exit, on this thread, and leaves every other event alone.
        .run(move |_app, event| {
            let exiting = bot_hq::tauri_cmd::native::see_out_at_exit(&rt_for_exit, &native_for_exit, &event, bot_hq::tauri_cmd::native::EXIT_BUDGET);
            #[cfg(unix)]
            if exiting.is_some() {
                bot_hq::restart::admission::mark_deliberate_end();
            }
            #[cfg(not(unix))]
            let _ = exiting;
        });

    // The loop above does not come back: the process exits from inside it.
    // What has to be ended at exit is ended in its callback. These lines
    // keep the runtime and the app's state alive until then.
    drop(core);
    drop(runtime);
    Ok(())
}

/// Title of the fatal-startup dialog; the log line carries the same words.
const STARTUP_FATAL_TITLE: &str = "bot-hq could not start";

/// Suppresses the fatal-startup dialog (CI, headless boxes, scripted
/// launches). Set to anything but empty / `0`.
const STARTUP_NO_DIALOG_ENV: &str = "BOT_HQ_NO_STARTUP_DIALOG";

/// Report a fatal GUI-startup error everywhere a double-click can see it.
///
/// 1.0.1 shipped a webview watchdog for "Tauri came up but no page loaded"
/// (`core::webview_watchdog`); this is the OTHER case — an `Err` BEFORE
/// `tauri::Builder`: a data-dir problem, "bot-hq is already running (pid …)"
/// from the single-instance lock, a runtime that will not build, a failed
/// migration, a signaling port that will not bind. `main` returning `Err`
/// prints the chain to stderr, which a GUI launch discards, so 1.0.1's
/// migration-checksum failure died in under a second with no dialog and no
/// log line (the file stopped at "data dir ready") and the user relaunched
/// repeatedly against silence. Now the error is
///
/// 1. written to the log file at ERROR level with the full chain — when
///    logging is up; the guard is still held by `main` via [`StartupState`],
///    so the line lands before the sink is flushed and closed;
/// 2. shown in a native, blocking, best-effort dialog (`MessageBoxW` on
///    Windows, `osascript` on macOS, `zenity` then `kdialog` on Linux) that
///    names the log directory when `Paths` resolved — skipped when
///    `BOT_HQ_NO_STARTUP_DIALOG` is set to anything but empty / `0`, for CI,
///    headless boxes and scripted launches;
/// 3. still returned from `main` by the caller, so stderr text and exit code
///    1 are unchanged (tests and hooks may rely on them).
///
/// Never panics and never hangs without a display: the Windows arm is
/// skipped unless the process's window station is visible (a service, an
/// OpenSSH session or a non-interactive scheduled task would otherwise park
/// an unseen `MessageBoxW` forever — see `window_station_flags`), and the
/// Unix helpers fail fast when they cannot open one. Errors before logging
/// is up (`Paths::from_env`, `Paths::init`) get 2 + 3, and the dialog says
/// so rather than pointing at a log that does not hold them.
fn report_startup_fatal(err: &anyhow::Error, startup: &StartupState) {
    let logged = startup.log_guard.is_some();
    if logged {
        tracing::error!("{STARTUP_FATAL_TITLE}: {err:#}");
    }
    if startup_dialog_suppressed(std::env::var_os(STARTUP_NO_DIALOG_ENV).as_deref()) {
        return;
    }
    let body = startup_fatal_message(err, startup.logs_dir.as_deref(), logged);
    show_startup_fatal_dialog(STARTUP_FATAL_TITLE, &body);
}

/// `BOT_HQ_NO_STARTUP_DIALOG` semantics, pure so it can be pinned: unset,
/// empty and `0` mean "show the dialog"; anything else suppresses it.
fn startup_dialog_suppressed(value: Option<&std::ffi::OsStr>) -> bool {
    matches!(value, Some(v) if !v.is_empty() && v != "0")
}

/// The dialog body: a fixed first line (so no positional argument handed to
/// `osascript`/`kdialog` can start with a dash — and "will exit when you
/// close this message", since the process is alive behind the modal box),
/// the error chain in the `Error:` / `Caused by:` shape stderr shows, the
/// log directory when known — qualified when `logged` is false, i.e. logging
/// never came up, so this error is NOT in there and the directory may not
/// even exist (`Paths::init` failing is that case: `logs_dir` is known
/// before it runs) — and where else the same text can be read. Plain text —
/// no markup, no terminator; the Windows arm adds its own NUL.
fn startup_fatal_message(
    err: &anyhow::Error,
    logs_dir: Option<&std::path::Path>,
    logged: bool,
) -> String {
    let mut body = String::from(
        "bot-hq hit a fatal error before its window could open and will exit when you close \
         this message.\n\nError: ",
    );
    body.push_str(&err.to_string());
    for cause in err.chain().skip(1) {
        body.push_str("\nCaused by: ");
        body.push_str(&cause.to_string());
    }
    body.push('\n');
    match (logs_dir, logged) {
        (Some(dir), true) => body.push_str(&format!("\nLog directory: {}", dir.display())),
        (Some(dir), false) => body.push_str(&format!(
            "\nLog directory (earlier runs only — this error was not written there, logging had \
             not started): {}",
            dir.display()
        )),
        (None, _) => {}
    }
    body.push_str("\nThe same text is printed to the terminal when bot-hq is launched from one.");
    body
}

/// UTF-16 with a trailing NUL for the Win32 `W` calls. Interior NULs — which
/// would silently truncate the text — are dropped rather than trusted never
/// to occur in an error message.
#[cfg_attr(not(windows), allow(dead_code))]
fn utf16z(s: &str) -> Vec<u16> {
    s.encode_utf16()
        .filter(|u| *u != 0)
        .chain(std::iter::once(0))
        .collect()
}

/// `WSF_VISIBLE` in `USEROBJECTFLAGS.dwFlags`: the window station's desktops
/// can be seen. Not exported by windows-sys 0.59, hence the literal.
#[cfg_attr(not(windows), allow(dead_code))]
const WSF_VISIBLE: u32 = 0x0001;

/// Whether a window station's `dwFlags` say it is visible — the bit .NET's
/// `Environment.UserInteractive` reads. Pure so the bit is pinned.
#[cfg_attr(not(windows), allow(dead_code))]
fn window_station_flags_visible(dw_flags: u32) -> bool {
    dw_flags & WSF_VISIBLE != 0
}

/// Windows: `USEROBJECTFLAGS.dwFlags` of this process's window station, or
/// `None` when Win32 will not say. A service, a Windows OpenSSH session or a
/// scheduled task without the interactive flag runs on a non-interactive
/// station whose desktops are never shown: a `MessageBoxW` created there (no
/// owner window, no `MB_SERVICE_NOTIFICATION`) waits for a click nobody can
/// give — the process would hang instead of exiting 1.
#[cfg(windows)]
fn window_station_flags() -> Option<u32> {
    use windows_sys::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };
    let mut flags = USEROBJECTFLAGS { fInherit: 0, fReserved: 0, dwFlags: 0 };
    let mut needed: u32 = 0;
    // SAFETY: the station handle is the process's own (Win32 owns it — never
    // closed here; checked non-null), `flags` is a live out-buffer whose
    // exact size is passed alongside it, and `needed` is a live u32 for the
    // byte count.
    let ok = unsafe {
        let station = GetProcessWindowStation();
        if station.is_null() {
            return None;
        }
        GetUserObjectInformationW(
            station,
            UOI_FLAGS,
            (&mut flags as *mut USEROBJECTFLAGS).cast(),
            std::mem::size_of::<USEROBJECTFLAGS>() as u32,
            &mut needed,
        )
    };
    (ok != 0).then_some(flags.dwFlags)
}

/// Windows: a modal `MessageBoxW` with a null owner (no window exists yet).
/// Returns when the user clicks OK. Skipped — never created — unless the
/// process's window station is visible (`window_station_flags`): on a
/// non-interactive station the box would block forever, unseen. A query
/// that fails also skips: a missed best-effort dialog costs less than a
/// hang, and stderr + the log line remain.
#[cfg(windows)]
fn show_startup_fatal_dialog(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
    };
    if !window_station_flags().is_some_and(window_station_flags_visible) {
        return;
    }
    let title = utf16z(title);
    let body = utf16z(body);
    // SAFETY: both buffers are NUL-terminated (`utf16z`) and outlive the
    // call; a null HWND is the documented "no owner window" value.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// macOS: `display alert … as critical` through `osascript`. Title and body
/// ride in as `argv` items — never spliced into the script source — so an
/// error message containing quotes or backslashes cannot inject AppleScript;
/// the title goes first, so the first positional argument the option parser
/// meets never starts with a dash. Blocks until dismissed; failures (no
/// osascript, no WindowServer session) are ignored. CI (test.yml) compiles
/// this arm on macos-latest but nothing there executes the dialog.
#[cfg(target_os = "macos")]
fn show_startup_fatal_dialog(title: &str, body: &str) {
    use std::process::Stdio;
    let _ = bot_hq::process::command("osascript")
        .arg("-e")
        .arg("on run argv")
        .arg("-e")
        .arg("display alert (item 1 of argv) message (item 2 of argv) as critical")
        .arg("-e")
        .arg("end run")
        .arg(title)
        .arg(body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Linux (and any other unix): `zenity`, then `kdialog`. `--no-markup`
/// because zenity would otherwise read `<` and `&` in an error message as
/// Pango markup; `--opt=value` forms so the body is never mistaken for a
/// flag. zenity exits 0 (OK) or 1 (window closed) once it has SHOWN the
/// dialog — only a spawn failure or any other code (no display, not
/// installed) falls through to kdialog, so the user never sees the message
/// twice. Both fail fast without a display. CI (test.yml) compiles this arm
/// on ubuntu-22.04 but nothing there executes the dialog.
#[cfg(all(unix, not(target_os = "macos")))]
fn show_startup_fatal_dialog(title: &str, body: &str) {
    use std::process::Stdio;
    let zenity = bot_hq::process::command("zenity")
        .arg("--error")
        .arg("--no-markup")
        .arg(format!("--title={title}"))
        .arg(format!("--text={body}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if zenity.is_ok_and(|s| matches!(s.code(), Some(0) | Some(1))) {
        return;
    }
    let _ = bot_hq::process::command("kdialog")
        .arg("--title")
        .arg(title)
        .arg("--error")
        .arg(body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Bare status-only response for refused / failed `bhq-plugin://` asset
/// requests. No body — nothing plugin-controlled is reflected back.
fn plugin_asset_error(status: u16) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .body(Vec::new())
        .expect("static status-only response")
}

/// How long the record's index waits after the window's setup.
const RECORD_INDEX_STARTS_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// How many daily log files to keep. Bounded from the start: this data home
/// used to carry one append-only, unrotated sink (`native-accounting.jsonl`,
/// written by the loop rc3 D9 deleted) and a second unbounded one was not
/// worth the diagnostics — a rule that outlived its example.
const LOG_FILES_KEPT: usize = 14;

/// Install the tracing subscriber: stdout (unchanged) PLUS a rolling daily file
/// under `<data_dir>/.local/logs/`.
///
/// There was no file sink at all before this. `tracing_subscriber::fmt()` writes
/// to stdout, and a `.app` launched from Finder has no terminal attached — so
/// every `warn!` the host emitted was discarded. That is not a small gap: two
/// migrations exist purely to work around it. `0040_cancel_events` records what
/// three `info!`/`warn!` lines already said, because "21 Stops across 13 sessions
/// left zero forensic trace"; `0041_forward_events` does the same for dropped
/// peer-forwards, whose early-returns were "a bare `debug!`".
///
/// **Returns a guard that must stay alive for the process's lifetime.** The
/// non-blocking writer flushes on a worker thread; dropping the guard stops it,
/// which silently discards buffered lines — the standard way this gets shipped
/// looking fine and logging nothing.
///
/// Called AFTER `Paths::init` (the directory has to exist), which also means a
/// `RUST_LOG` set in `.env` now takes effect — the `.env` load used to happen
/// after the filter was already built.
fn init_logging(paths: &Paths) -> tracing_appender::non_blocking::WorkerGuard {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,bot_hq=debug"));
    let file_appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("bot-hq")
        .filename_suffix("log")
        .max_log_files(LOG_FILES_KEPT)
        .build(&paths.logs_dir)
        .expect("building the rolling log appender");
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(
            tracing_subscriber::fmt::layer()
                // No colour codes in a file, and absolute timestamps so a line
                // can be lined up against a message row or a git commit.
                .with_ansi(false)
                .with_writer(file_writer),
        )
        .with(bot_hq::storage::pool_waits::SlowWaits::default())
        .init();
    guard
}

/// The release exe has no console of its own (`windows_subsystem` above), so a
/// CLI subcommand started bare from a terminal would print nowhere: attach to
/// the parent's console. Only when BOTH output handles are missing — a hook run
/// by git or claude-code inherits pipes, and an attach that rebound a pipe to
/// the console would lose every hook's message while its exit code still
/// passed (EYES, s-8762e38a plan-eyes round 2). A console handle, a pipe or a
/// file is left exactly as it is.
#[cfg(windows)]
fn attach_parent_console_if_bare() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    // SAFETY: plain Win32 queries on this process's own standard handles.
    let usable = |which| unsafe {
        let h = GetStdHandle(which);
        !h.is_null() && h != INVALID_HANDLE_VALUE && GetFileType(h) != FILE_TYPE_UNKNOWN
    };
    if !usable(STD_OUTPUT_HANDLE) && !usable(STD_ERROR_HANDLE) {
        // SAFETY: attaching to the parent's console; failure (no parent
        // console, e.g. started from Explorer) leaves the process as it was.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// `bot-hq policy-check <subcommand>` — used by git hooks installed in
/// working repos. Exits with the appropriate status code (0 = clean, 1 = block).
fn run_policy_check_cli(args: &[String]) -> Result<()> {
    let exit_code = hooks::run_cli(args).unwrap_or_else(|e| {
        // The two gates before an agent's command fail CLOSED: an invocation
        // they cannot even parse must refuse the call, not let it through
        // (feedback #121, #286). Every other hook soft-fails — an internal
        // error must not break the user's git workflow.
        if let Some(gate @ ("codex-gate" | "tool-gate")) = args.first().map(String::as_str) {
            eprintln!("bot-hq {gate}: BLOCKED — {e}. Nothing runs until the hook's own invocation is right.");
            return 2;
        }
        // The native clone's checks fail CLOSED too: a commit there has no
        // other screen.
        if let Some(sub) = args.first().filter(|sub| hooks::fails_closed(sub)) {
            eprintln!("bot-hq {sub}: BLOCKED — {e}. The commit was not screened, so it is refused.");
            return 2;
        }
        eprintln!("bot-hq policy-check: {e}");
        0
    });
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

/// `bot-hq install-hooks --repo <P> --data-dir <D> [--project <Q>]` — manual
/// install path for CI / dev tooling. Normal session-spawn installs
/// automatically.
fn run_install_hooks_cli(args: &[String]) -> Result<()> {
    let mut repo: Option<std::path::PathBuf> = None;
    let mut data_dir: Option<std::path::PathBuf> = None;
    let mut project: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                repo = Some(std::path::PathBuf::from(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow::anyhow!("--repo needs value"))?,
                ));
                i += 2;
            }
            "--data-dir" => {
                data_dir = Some(std::path::PathBuf::from(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow::anyhow!("--data-dir needs value"))?,
                ));
                i += 2;
            }
            "--project" => {
                project = Some(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow::anyhow!("--project needs value"))?
                        .clone(),
                );
                i += 2;
            }
            unknown => return Err(anyhow::anyhow!("unknown flag {unknown}")),
        }
    }
    let repo = repo.ok_or_else(|| anyhow::anyhow!("--repo is required"))?;
    let data_dir = data_dir.ok_or_else(|| anyhow::anyhow!("--data-dir is required"))?;
    let report = hooks::install_hooks(&repo, &data_dir, project.as_deref())?;
    if report.not_a_git_repo {
        println!("not a git repo: {}", repo.display());
        return Ok(());
    }
    println!(
        "hooks: installed={:?} updated={:?} sidecar={:?} unchanged={:?}",
        report.installed, report.updated, report.sidecar, report.unchanged
    );
    Ok(())
}

async fn cl_startup_init(
    storage: &Storage,
    bridge: &Arc<SignalingBridge>,
    data_dir: &std::path::Path,
) -> Result<()> {
    let projects_dir = Paths::for_data_dir(data_dir.to_path_buf()).cl_projects_dir();
    if projects_dir.is_dir() {
        for entry in std::fs::read_dir(&projects_dir)?.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) if !n.starts_with('.') => n,
                _ => continue,
            };
            storage.upsert_project(name, name, None, None, None).await?;
        }
    }

    let projects = storage.list_projects().await?;
    for p in projects {
        if let Err(e) = bridge.cl_rescan(&p.name).await {
            tracing::warn!(?e, project = %p.name, "cl_rescan failed");
        }
    }
    Ok(())
}

fn load_env_file(path: &std::path::Path) -> std::io::Result<()> {
    let body = std::fs::read_to_string(path)?;
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if std::env::var_os(key).is_none() {
                // SAFETY: single-threaded main-thread setup before any other threads spawn.
                unsafe {
                    std::env::set_var(key, value);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        startup_dialog_suppressed, startup_fatal_message, utf16z, window_station_flags_visible,
        LOG_FILES_KEPT,
    };

    /// The rolling-appender CONFIG is ours even though the machinery isn't: a
    /// wrong prefix/suffix or a builder error would leave the app logging to
    /// nowhere exactly as it did before the sink existed, and no other test
    /// would notice — every CLI subcommand returns before `init_logging`, and a
    /// full launch needs the single-instance lock.
    #[test]
    fn the_rolling_appender_actually_writes_a_file() {
        use std::io::Write;
        let tmp = tempfile::TempDir::new().unwrap();
        let appender = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("bot-hq")
            .filename_suffix("log")
            .max_log_files(LOG_FILES_KEPT)
            .build(tmp.path())
            .expect("appender builds");
        let (writer, guard) = tracing_appender::non_blocking(appender);
        {
            let mut w = writer;
            writeln!(w, "hello from the sink").unwrap();
        }
        // Dropping the guard flushes the worker thread — the same reason main
        // must hold it for the process's lifetime.
        drop(guard);

        let written: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(written.len(), 1, "expected one log file, got {written:?}");
        assert!(
            written[0].starts_with("bot-hq") && written[0].ends_with("log"),
            "unexpected log filename: {}",
            written[0]
        );
        let body = std::fs::read_to_string(tmp.path().join(&written[0])).unwrap();
        assert!(body.contains("hello from the sink"), "log file was empty");
    }

    /// The dialog body carries the WHOLE chain (outer context and root
    /// cause — 1.0.1's message was two links deep), names the log directory
    /// when it is known — plainly when the error was logged there, qualified
    /// when logging never came up — omits the line when it is not, says the
    /// process is still alive behind the modal box, and is plain text with
    /// no terminator (the Windows arm adds its own NUL).
    #[test]
    fn startup_fatal_message_carries_the_chain_and_the_log_dir() {
        let err = anyhow::anyhow!("migration 1 was previously applied but has been modified")
            .context("running sqlite migrations");
        let dir = std::path::Path::new("/home/x/.bot-hq/.local/logs");
        let plain_dir_line = format!("Log directory: {}", dir.display());

        let body = startup_fatal_message(&err, Some(dir), true);
        assert!(body.contains("Error: running sqlite migrations"), "{body}");
        assert!(
            body.contains("Caused by: migration 1 was previously applied but has been modified"),
            "{body}"
        );
        assert!(body.contains(&plain_dir_line), "{body}");
        assert!(!body.contains("not written there"), "{body}");
        assert!(
            body.contains("will exit when you close this message") && !body.contains("has exited"),
            "the process is alive behind the modal box: {body}"
        );
        assert!(
            body.contains("terminal"),
            "must say the terminal shows the same text: {body}"
        );
        assert!(!body.contains('\0'), "displayed text must not carry a NUL");
        assert!(
            !body.starts_with('-'),
            "a leading dash would read as a flag to kdialog/osascript"
        );

        // Logging never came up (`Paths::init` failed): the directory is still
        // named, for earlier runs, but not as the place this error went.
        let unlogged = startup_fatal_message(&err, Some(dir), false);
        assert!(unlogged.contains(&dir.display().to_string()), "{unlogged}");
        assert!(unlogged.contains("not written there"), "{unlogged}");
        assert!(!unlogged.contains(&plain_dir_line), "{unlogged}");

        // Before `Paths` resolved there is no directory to name.
        let bare = startup_fatal_message(&err, None, false);
        assert!(!bare.contains("Log directory"), "{bare}");
        assert!(bare.contains("Error: running sqlite migrations"), "{bare}");
    }

    /// The window-station visibility bit: `WSF_VISIBLE` alone, alongside
    /// other bits, and absent. A wrong literal would skip the dialog on every
    /// interactive desktop with a green suite.
    #[test]
    fn startup_fatal_window_station_visibility_is_the_wsf_visible_bit() {
        assert!(!window_station_flags_visible(0));
        assert!(window_station_flags_visible(0x0001));
        assert!(window_station_flags_visible(0x0001 | 0x8000));
        assert!(!window_station_flags_visible(0x8000));
    }

    /// The Win32 query itself answers (handle valid, buffer sized right): a
    /// wrong `nLength` fails the call, which would skip the dialog everywhere
    /// with a green suite. Environment-independent — only THAT Win32
    /// answered, not what it said (an OpenSSH session answers "not visible").
    #[cfg(windows)]
    #[test]
    fn startup_fatal_window_station_query_answers() {
        let flags = super::window_station_flags();
        println!("window station flags: {flags:x?}");
        assert!(flags.is_some(), "GetUserObjectInformationW(UOI_FLAGS) failed");
    }

    /// The `MessageBoxW` buffers: exactly one NUL, at the end — a missing one
    /// reads past the buffer, an interior one truncates the message.
    #[test]
    fn startup_fatal_utf16z_ends_with_a_single_trailing_nul() {
        let text = "bot-hq: ünïcode ✓ — chain";
        let v = utf16z(text);
        assert_eq!(v.last(), Some(&0));
        assert_eq!(v.iter().filter(|u| **u == 0).count(), 1);
        assert_eq!(String::from_utf16(&v[..v.len() - 1]).unwrap(), text);
        assert_eq!(utf16z("a\0b"), vec![u16::from(b'a'), u16::from(b'b'), 0]);
        assert_eq!(utf16z(""), vec![0]);
    }

    /// `BOT_HQ_NO_STARTUP_DIALOG`: unset / empty / `0` show the dialog;
    /// anything else suppresses it.
    #[test]
    fn startup_fatal_dialog_is_suppressed_by_the_env_var() {
        use std::ffi::OsStr;
        assert!(!startup_dialog_suppressed(None));
        assert!(!startup_dialog_suppressed(Some(OsStr::new(""))));
        assert!(!startup_dialog_suppressed(Some(OsStr::new("0"))));
        assert!(startup_dialog_suppressed(Some(OsStr::new("1"))));
        assert!(startup_dialog_suppressed(Some(OsStr::new("true"))));
    }

    /// The reporter is WIRED (the watchdog's wire-rule twin): `main` routes
    /// the GUI path through `run_gui`, hands its `Err` to
    /// `report_startup_fatal`, the log guard is parked on `startup` so the
    /// error line is written before the guard drops, and the Windows dialog
    /// is gated on a visible window station. Each is a line a tidy-up could
    /// remove with a green suite. Uncommented lines only.
    #[test]
    fn startup_fatal_reporter_is_wired_in_main() {
        let live: String = include_str!("main.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(live.contains("let outcome = run_gui(&mut startup);"));
        assert!(live.contains("report_startup_fatal(e, &startup);"));
        assert!(live.contains("startup.log_guard = Some(init_logging(&paths));"));
        assert!(live.contains("startup.logs_dir = Some(paths.logs_dir.clone());"));
        assert!(live.contains(
            "if !window_station_flags().is_some_and(window_station_flags_visible) {"
        ));
    }
}
