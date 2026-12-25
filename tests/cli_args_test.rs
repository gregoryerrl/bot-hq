//! The built program, given a first argument that is not the window's
//! (feedback #196). A start that fell through would open the app: every run
//! here shows no dialog, is ended after a bound, and is given a data folder
//! that cannot be made, so that such a start fails before its window.
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run(cwd: &Path, data_dir: &Path, word: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .arg(word)
        .current_dir(cwd)
        .env("BOT_HQ_DATA_DIR", data_dir)
        .env("BOT_HQ_NO_STARTUP_DIALOG", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if began.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("`bot-hq {word}` was still running after 20 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// `(exit code, stdout, stderr)` with a data folder whose path is a file.
fn answered(word: &str) -> (Option<i32>, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-folder");
    std::fs::write(&file, "x").unwrap();
    let out = run(dir.path(), &file, word);
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn an_unknown_word_names_the_commands_and_exits_2() {
    for word in ["frobnicate", "build_info"] {
        let (code, stdout, stderr) = answered(word);
        assert_eq!(code, Some(2), "{word}: {stderr}");
        assert!(stderr.starts_with(&format!("bot-hq: unknown command: {word}\n")), "{stderr}");
        assert!(stderr.contains("policy-check") && stderr.contains("restart-recover"), "{stderr}");
        assert_eq!(stdout, "");
    }
}

#[test]
fn version_and_help_print_and_exit_0() {
    let (code, stdout, stderr) = answered("--version");
    assert_eq!((code, stdout.as_str()), (Some(0), concat!("bot-hq ", env!("CARGO_PKG_VERSION"), "\n")), "{stderr}");
    let (code, stdout, stderr) = answered("--help");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.starts_with("Usage: bot-hq [command]\n") && stdout.contains("policy-check"), "{stdout}");
}

#[test]
fn none_of_them_touches_the_data_folder() {
    // The guard for the rest: a program that falls through must not be given
    // a folder it can use.
    assert_eq!(answered("frobnicate").0, Some(2));
    assert_eq!(answered("--version").0, Some(0));
    assert_eq!(answered("--help").0, Some(0));
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    for word in ["frobnicate", "--version", "--help"] {
        run(dir.path(), &data, word);
        assert!(!data.exists(), "`bot-hq {word}` made the data folder");
    }
}
