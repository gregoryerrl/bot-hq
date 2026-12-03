//! Headless entry points used to qualify an executable before a restart.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn headless(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(args)
        .current_dir(root)
        .env("BOT_HQ_DATA_DIR", root.join("data"))
        .env("BOT_HQ_NO_STARTUP_DIALOG", "1")
        .output()
        .unwrap()
}

#[test]
fn executable_describes_its_own_build_without_opening_the_data_home() {
    let dir = tempfile::tempdir().unwrap();
    let out = headless(dir.path(), &["build-info", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let latest = fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter_map(|name| name.to_str()?.split_once('_')?.0.parse::<i64>().ok())
        .max()
        .unwrap();
    assert_eq!(info["classic_migration"], latest);
    assert_eq!(info["planner_schema"], bot_hq::native::db::SCHEMA_VERSION);
    assert_eq!(info["profile"], bot_hq::core::build_info::profile());
    assert_eq!(
        info["commit"],
        serde_json::json!(option_env!("BOTHQ_BUILD_COMMIT").filter(|s| !s.is_empty()))
    );
    let bad = headless(dir.path(), &["build-info", "--unknown"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("usage:"));
    assert!(!dir.path().join("data").exists());
}

#[test]
fn export_for_comparison_writes_only_the_requested_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = headless(dir.path(), &["export-bindings", "candidate.ts"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("candidate.ts"))
            .unwrap()
            .replace("\r\n", "\n"),
        include_str!("../frontend/src/lib/bindings.ts").replace("\r\n", "\n"),
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn a_malformed_supervisor_invocation_stays_headless() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["restart-supervisor", "restart-watch", "restart-recover"] {
        let out = headless(dir.path(), &[mode]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("restart"));
    }
    assert!(!dir.path().join("data").exists());
}

/// A person reads the recovery command's refusal at a terminal: the reason
/// and the next step, never a Rust backtrace.
#[cfg(unix)]
#[test]
fn a_recovery_refusal_is_plain_text_for_a_person() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(["restart-recover", "attempt", "hash"])
        .current_dir(dir.path())
        .env("BOT_HQ_DATA_DIR", dir.path().join("data"))
        .env("BOT_HQ_NO_STARTUP_DIALOG", "1")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("run recovery from the kept executable"),
        "{err}"
    );
    assert!(!err.contains("Stack backtrace"), "{err}");
    assert!(!dir.path().join("data").exists());
}

#[cfg(unix)]
#[test]
fn build_script_checks_target_isolation_before_building_and_css_before_cargo() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let tools = root.join("tools");
    let assets = root.join("frontend/dist/assets");
    let scripts = root.join("scripts");
    let target = root.join("private target");
    for path in [&tools, &assets, &scripts, &target.join("release")] {
        fs::create_dir_all(path).unwrap();
    }
    let script = scripts.join("build-release.sh");
    fs::write(&script, include_bytes!("../scripts/build-release.sh")).unwrap();
    // These stand-ins record whether cargo received the stamp and the caller's target.
    // Restrict PATH so a regression cannot invoke a real launcher or compiler.
    for (name, body) in [
        ("node", "echo node >> \"$TOOLS_RUN\"; [ \"$*\" = 'scripts/check-import-cycles.mjs src' ]"),
        ("npm", "echo npm >> \"$TOOLS_RUN\"; [ \"$*\" = 'run build' ]"),
        ("git", "if [ \"$*\" = 'worktree list --porcelain -z' ]; then printf 'worktree %s\\0' \"$MAIN_TREE\"; else echo 0123456789012345678901234567890123456789; fi"),
        ("cargo", "echo cargo >> \"$TOOLS_RUN\"; echo \"$BOTHQ_BUILD_COMMIT $*\" > \"${CARGO_TARGET_DIR:?}/stamp\""),
    ] {
        let path = tools.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for name in ["dirname", "wc"] {
        std::os::unix::fs::symlink(format!("/usr/bin/{name}"), tools.join(name)).unwrap();
    }
    std::os::unix::fs::symlink("/bin/mkdir", tools.join("mkdir")).unwrap();
    let exe = target.join("release/bot-hq");
    fs::write(&exe, "#!/bin/sh\nexit 97\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let main_tree = root.join("installed checkout");
    let installed = main_tree.join("target");
    fs::create_dir_all(installed.join("release")).unwrap();
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&installed, &alias).unwrap();
    let shared_release = root.join("separate target");
    fs::create_dir(&shared_release).unwrap();
    std::os::unix::fs::symlink(installed.join("release"), shared_release.join("release")).unwrap();
    let shared_exe = root.join("shared exe");
    fs::create_dir_all(shared_exe.join("release")).unwrap();
    fs::write(installed.join("release/bot-hq"), "installed executable").unwrap();
    fs::hard_link(
        installed.join("release/bot-hq"),
        shared_exe.join("release/bot-hq"),
    )
    .unwrap();
    let tools_run = root.join("tools-run");
    let build = |path: Option<&Path>| {
        let mut cmd = Command::new("/bin/bash");
        cmd.arg(&script)
            .env_clear()
            .env("PATH", &tools)
            .env("MAIN_TREE", &main_tree)
            .env("TOOLS_RUN", &tools_run);
        if let Some(path) = path {
            cmd.env("CARGO_TARGET_DIR", path);
        }
        cmd.output().unwrap()
    };
    for path in [
        None,
        Some(installed.as_path()),
        Some(&alias),
        Some(&shared_release),
        Some(&shared_exe),
    ] {
        let out = build(path);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("isolated directory"));
        assert!(!tools_run.exists(), "a build tool ran for {path:?}");
        assert!(!installed.join("stamp").exists());
    }
    let run = || build(Some(&target));

    assert!(!run().status.success(), "missing stylesheet");
    fs::write(assets.join("index-abc.css"), [0u8; 5000]).unwrap();
    assert!(!run().status.success(), "purged stylesheet");
    assert!(
        !target.join("stamp").exists(),
        "no build after either refusal"
    );
    fs::write(assets.join("index-abc.css"), [0u8; 15000]).unwrap();
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(target.join("stamp")).unwrap().trim(),
        "0123456789012345678901234567890123456789 build --locked --release --features devtools"
    );
}
