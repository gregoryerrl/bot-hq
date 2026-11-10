//! A native task's turn-end hook as Claude Code runs it: the BUILT binary's
//! `native-hook` arm, the `Stop` hook's input on stdin, and the exit code and
//! both streams read back. The module's own tests cover its logic; this pins
//! the command line a task's settings file names.
//!
//! One more thing is pinned here: the arm is never the GUI. Any other first
//! word starts the app, so each run below gets a data directory of its own
//! and checks that nothing was created in it.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const INPUT: &str = r#"{"session_id":"2db186c2-7d3d-43d9-9ecd-d75125f27323","transcript_path":"/x/2db186c2.jsonl","cwd":"/x","hook_event_name":"Stop","stop_hook_active":false}"#;

/// Run `bot-hq native-hook <args>` with `input` on stdin. Returns (exit
/// code, stdout, stderr); panics if it has not exited within ten seconds.
fn hook(data_dir: &Path, args: &[&str], input: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .arg("native-hook")
        .args(args)
        // If the arm ever fell through to the GUI, it would start here and
        // not on the developer's real data.
        .env("BOT_HQ_DATA_DIR", data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the built binary runs");
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let began = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if began.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("`bot-hq native-hook {args:?}` was still running after ten seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mut out, mut err) = (String::new(), String::new());
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    (child.wait().unwrap().code(), out, err)
}

fn untouched(data_dir: &Path) -> bool {
    std::fs::read_dir(data_dir).unwrap().next().is_none()
}

#[test]
fn the_built_binary_hands_a_follow_up_to_claude_code() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let socket = dir.path().join("hook.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let app = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut asked = String::new();
        reader.read_line(&mut asked).unwrap();
        writeln!(stream, r#"{{"follow_up":{{"tag":"fu-0a1b2c3d4e5f","from":"user","text":"Also update the README."}}}}"#).unwrap();
        let mut after = String::new();
        reader.read_line(&mut after).unwrap();
        (asked, after)
    });

    let (code, out, err) = hook(&data, &["turn-end", "--socket", socket.to_str().unwrap(), "--run", "7"], INPUT);
    assert_eq!(code, Some(0));
    assert_eq!(err, "", "the hook wrote to stderr");
    let said: serde_json::Value = serde_json::from_str(out.trim()).expect("one line of JSON on stdout");
    assert_eq!(said["decision"], "block");
    assert_eq!(said["reason"], "[follow-up fu-0a1b2c3d4e5f from the user, through bot-hq] Also update the README.");

    let (asked, after) = app.join().unwrap();
    let asked: serde_json::Value = serde_json::from_str(&asked).unwrap();
    assert_eq!((asked["v"].as_u64(), asked["run"].as_i64()), (Some(1), Some(7)));
    assert_eq!(asked["session_id"], "2db186c2-7d3d-43d9-9ecd-d75125f27323");
    assert_eq!(after.trim(), r#"{"outcome":"printed"}"#);
    assert!(untouched(&data), "the hook arm touched the data directory");
}

#[test]
fn with_no_app_the_built_binary_says_nothing_and_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let missing = dir.path().join("no-app.sock");
    let began = Instant::now();
    let (code, out, err) = hook(&data, &["turn-end", "--socket", missing.to_str().unwrap(), "--run", "7"], INPUT);
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", ""));
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(untouched(&data));
}

#[test]
fn whatever_follows_native_hook_the_binary_is_never_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    for args in [&[][..], &["turn-end"], &["something-else", "--socket", "/x", "--run", "1"], &["--help"], &["turn-end", "--socket", "/x", "--run", "not-a-number"]] {
        for input in [INPUT, "", "not json"] {
            let (code, out, err) = hook(&data, args, input);
            assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", ""), "{args:?} with {input:?}");
        }
    }
    assert!(untouched(&data), "a `native-hook` call started the app");
}
