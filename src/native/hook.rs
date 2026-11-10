//! The turn-end hook of a native task: `bot-hq native-hook turn-end --socket
//! <path> --run <id>`, run by Claude Code as the task's `Stop` hook.
//!
//! When a task's turn ends, Claude Code runs this, and it asks the app one
//! question over a Unix socket: is there a follow-up for this run? If there
//! is, it prints the `Stop` hook's "do not stop yet" answer with the
//! follow-up as the reason, and the session carries on in the same process
//! (measured on 2.1.322). If there is none, it prints nothing and the session
//! goes idle as it would have.
//!
//! **It can only ever do nothing.** No app, no socket, a refusal, a slow or
//! unreadable answer, bad input: each prints nothing and exits 0, which to
//! Claude Code is a hook that had no opinion. It never exits with another
//! code: for a `Stop` hook, exit code 2 means "do not stop".
//!
//! **It says what became of what it was handed.** A follow-up is only known
//! to have reached the task when Claude Code's own transcript shows it. But
//! when this program never began to write what it was given, it says "not
//! printed", and that is the one report on which the app may offer the
//! follow-up again. Once writing has been tried, a failure is "unknown": part
//! or all of it may have arrived.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The version of the words exchanged below.
pub const PROTOCOL: u32 = 1;

/// The longest the app keeps a turn-end question open before it answers.
pub const TURN_END_WAIT: Duration = Duration::from_secs(20);

/// How long this program waits for the app's answer: the app's own bound,
/// and a margin.
pub const ANSWER_WAIT: Duration = Duration::from_secs(25);

/// The time limit Claude Code is given for the hook, in seconds.
pub const HOOK_TIMEOUT_SECS: u64 = 30;

/// Who a follow-up is from. A task is told, in so many words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sender {
    Driver,
    User,
}

/// The hook's question: a turn of this run's session has ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEnd {
    pub v: u32,
    pub run: i64,
    /// The session Claude Code says the hook runs in.
    pub session_id: String,
    /// Whether this turn was itself the answer to an earlier "do not stop".
    pub stop_hook_active: bool,
    pub transcript_path: Option<String>,
}

/// A follow-up handed over at a turn's end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUp {
    /// The message's own mark, looked for in the transcript afterwards.
    pub tag: String,
    pub from: Sender,
    pub text: String,
}

/// The app's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub follow_up: Option<FollowUp>,
}

/// What became of a follow-up the hook was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The whole answer was written to Claude Code and flushed.
    Printed,
    /// Nothing was written: the hook never began to. The one report on which
    /// the app may offer the follow-up again.
    NotPrinted,
    /// Writing was tried and failed. Some, all or none of it may have reached
    /// Claude Code; the transcript will say.
    Unknown,
}

/// The hook's last word after an answer that carried a follow-up, or one it
/// could not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub outcome: Outcome,
}

/// How a follow-up's mark opens. The whole mark is this, the message's tag,
/// ` from `, who it is from, and `]`. The transcript reader looks for it in
/// Claude Code's own record, so a follow-up's text may not hold one.
pub const MARK_OPENS: &str = "[follow-up ";

/// The reason a task is given for carrying on: the follow-up, marked with its
/// tag and with who it is from. Never worded as something the user typed into
/// the task. A wake's prompt is this same text.
pub fn block_reason(follow_up: &FollowUp) -> String {
    // Read by the task, to whom "you" would be itself.
    let from = match follow_up.from {
        Sender::Driver => "the Driver",
        Sender::User => "the user, through bot-hq",
    };
    format!("{MARK_OPENS}{} from {from}] {}", follow_up.tag, follow_up.text)
}

/// What `run` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct Call {
    socket: PathBuf,
    run: i64,
}

/// `turn-end --socket <path> --run <id>`, the two options in either order.
fn parse_args(args: &[String]) -> Option<Call> {
    let (what, options) = args.split_first()?;
    if what != "turn-end" || options.len() != 4 {
        return None;
    }
    let (mut socket, mut run) = (None, None);
    for pair in options.chunks(2) {
        match pair[0].as_str() {
            "--socket" if socket.is_none() => socket = Some(PathBuf::from(&pair[1])),
            "--run" if run.is_none() => run = Some(pair[1].parse::<i64>().ok().filter(|id| *id > 0)?),
            _ => return None,
        }
    }
    Some(Call { socket: socket?, run: run? })
}

/// What Claude Code gives a `Stop` hook on its input, as far as it is used.
#[derive(Deserialize)]
struct StopInput {
    session_id: String,
    #[serde(default)]
    stop_hook_active: bool,
    #[serde(default)]
    transcript_path: Option<String>,
}

/// The most read of the hook's input, and of the app's answer.
const MAX_BYTES: u64 = 1_048_576;

/// One line from the app, or `None` when it does not come whole by `deadline`.
#[cfg(unix)]
fn answer_line(stream: &std::os::unix::net::UnixStream, deadline: std::time::Instant) -> Option<String> {
    let mut reader = stream;
    let mut line = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        // The limit is for the whole answer, however slowly it arrives.
        let left = deadline.checked_duration_since(std::time::Instant::now()).filter(|left| !left.is_zero())?;
        stream.set_read_timeout(Some(left)).ok()?;
        match reader.read(&mut chunk) {
            Ok(0) => return None, // hung up before the end of a line
            Ok(n) => line.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
        if let Some(end) = line.iter().position(|b| *b == b'\n') {
            line.truncate(end);
            return String::from_utf8(line).ok();
        }
        if line.len() as u64 > MAX_BYTES {
            return None;
        }
    }
}

/// Ask the app and print its follow-up, if any. `None` at the first thing
/// that does not go as it should.
#[cfg(unix)]
fn turn_end(args: &[String], stdin: impl Read, mut stdout: impl Write, wait: Duration) -> Option<()> {
    let call = parse_args(args)?;
    let mut input = String::new();
    stdin.take(MAX_BYTES).read_to_string(&mut input).ok()?;
    let input: StopInput = serde_json::from_str(&input).ok()?;
    if input.session_id.is_empty() {
        return None;
    }
    let question = TurnEnd {
        v: PROTOCOL,
        run: call.run,
        session_id: input.session_id,
        stop_hook_active: input.stop_hook_active,
        transcript_path: input.transcript_path,
    };

    let deadline = std::time::Instant::now() + wait;
    let stream = std::os::unix::net::UnixStream::connect(&call.socket).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut to_app = &stream;
    writeln!(to_app, "{}", serde_json::to_string(&question).ok()?).ok()?;
    let line = answer_line(&stream, deadline)?;

    let mut report = |outcome: Outcome| {
        if let Ok(word) = serde_json::to_string(&Report { outcome }) {
            let _ = writeln!(to_app, "{word}");
        }
    };
    let Ok(answer) = serde_json::from_str::<Answer>(&line) else {
        // Whatever it was, writing was never begun.
        report(Outcome::NotPrinted);
        return None;
    };
    let follow_up = answer.follow_up?;
    let mut said = serde_json::json!({"decision": "block", "reason": block_reason(&follow_up)}).to_string();
    said.push('\n');
    // From the first byte offered to Claude Code, a failure no longer proves
    // that nothing arrived: a write can fail after part of it was taken, and
    // a flush after all of it was. So a failure here is "unknown".
    let outcome = match stdout.write_all(said.as_bytes()).and_then(|_| stdout.flush()) {
        Ok(()) => Outcome::Printed,
        Err(_) => Outcome::Unknown,
    };
    report(outcome);
    Some(())
}

/// Without Unix sockets there is no bridge: the hook has no opinion.
#[cfg(not(unix))]
fn turn_end(_: &[String], _: impl Read, _: impl Write, _: Duration) -> Option<()> {
    None
}

/// Run the hook: `args` are what follows `native-hook` on the command line.
/// Always returns 0.
pub fn run(args: &[String], stdin: impl Read, stdout: impl Write) -> i32 {
    run_with(args, stdin, stdout, ANSWER_WAIT)
}

fn run_with(args: &[String], stdin: impl Read, stdout: impl Write, wait: Duration) -> i32 {
    let _ = turn_end(args, stdin, stdout, wait);
    0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::time::Instant;

    const SESSION: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";

    fn input(stop_hook_active: bool) -> String {
        serde_json::json!({
            "session_id": SESSION,
            "transcript_path": "/Users/someone/.claude/projects/-x/2db186c2-7d3d-43d9-9ecd-d75125f27323.jsonl",
            "cwd": "/x",
            "permission_mode": "auto",
            "hook_event_name": "Stop",
            "stop_hook_active": stop_hook_active
        })
        .to_string()
    }

    fn args(socket: &std::path::Path, run: i64) -> Vec<String> {
        vec!["turn-end".into(), "--socket".into(), socket.display().to_string(), "--run".into(), run.to_string()]
    }

    /// An app that takes one question and does `answer` with the connection.
    /// What it read (the question, then anything the hook said after the
    /// answer) comes back on the channel.
    fn app(dir: &std::path::Path, answer: impl FnOnce(&mut std::os::unix::net::UnixStream) + Send + 'static) -> (PathBuf, mpsc::Receiver<Vec<String>>) {
        let socket = dir.join("hook.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut heard = Vec::new();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            heard.push(line.trim().to_string());
            answer(&mut stream);
            // Whatever the hook says next, until it hangs up.
            let mut rest = String::new();
            while reader.read_line(&mut rest).unwrap_or(0) > 0 {
                heard.push(rest.trim().to_string());
                rest.clear();
            }
            let _ = tx.send(heard);
        });
        (socket, rx)
    }

    fn follow_up() -> FollowUp {
        FollowUp { tag: "fu-0a1b2c3d4e5f".into(), from: Sender::Driver, text: "Also add a test for the empty file.\nThen finish.".into() }
    }

    #[test]
    fn a_follow_up_is_printed_as_the_reason_not_to_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, heard) = app(dir.path(), |stream| {
            let answer = serde_json::to_string(&Answer { follow_up: Some(follow_up()) }).unwrap();
            writeln!(stream, "{answer}").unwrap();
        });
        let mut out = Vec::new();
        assert_eq!(run_with(&args(&socket, 7), input(false).as_bytes(), &mut out, Duration::from_secs(5)), 0);

        // Exactly one line: the Stop hook's answer, as Claude Code reads it.
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.lines().count(), 1, "{out:?}");
        let said: serde_json::Value = serde_json::from_str(&out).expect("the hook printed JSON");
        assert_eq!(said["decision"], "block");
        assert_eq!(said["reason"], "[follow-up fu-0a1b2c3d4e5f from the Driver] Also add a test for the empty file.\nThen finish.");
        assert_eq!(said.as_object().unwrap().len(), 2, "nothing else is said to Claude Code");

        // The app heard the question, then that the answer was printed.
        let heard = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        let asked: TurnEnd = serde_json::from_str(&heard[0]).unwrap();
        assert_eq!(
            asked,
            TurnEnd {
                v: PROTOCOL,
                run: 7,
                session_id: SESSION.into(),
                stop_hook_active: false,
                transcript_path: Some("/Users/someone/.claude/projects/-x/2db186c2-7d3d-43d9-9ecd-d75125f27323.jsonl".into()),
            }
        );
        assert_eq!(heard[1..], [r#"{"outcome":"printed"}"#]);
    }

    #[test]
    fn who_it_is_from_is_said_in_words() {
        // The words are read by the task, to whom "you" would be itself.
        let from_user = FollowUp { tag: "fu-1".into(), from: Sender::User, text: "Stop after the tests.".into() };
        assert_eq!(block_reason(&from_user), "[follow-up fu-1 from the user, through bot-hq] Stop after the tests.");
        assert_eq!(block_reason(&follow_up()), "[follow-up fu-0a1b2c3d4e5f from the Driver] Also add a test for the empty file.\nThen finish.");
        // On the wire the sender is one lower-case word, as the database stores it.
        assert_eq!(serde_json::to_string(&Sender::Driver).unwrap(), r#""driver""#);
        assert_eq!(serde_json::to_string(&Sender::User).unwrap(), r#""user""#);
    }

    #[test]
    fn no_follow_up_prints_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, heard) = app(dir.path(), |stream| {
            writeln!(stream, r#"{{"follow_up":null}}"#).unwrap();
        });
        let mut out = Vec::new();
        assert_eq!(run_with(&args(&socket, 7), input(true).as_bytes(), &mut out, Duration::from_secs(5)), 0);
        assert!(out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
        let heard = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(serde_json::from_str::<TurnEnd>(&heard[0]).unwrap().stop_hook_active);
        assert_eq!(heard.len(), 1, "nothing was handed over, so nothing is reported: {heard:?}");
    }

    #[test]
    fn with_no_app_it_prints_nothing_and_exits_0_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let began = Instant::now();
        let mut out = Vec::new();
        // No socket at all.
        assert_eq!(run_with(&args(&dir.path().join("hook.sock"), 7), input(false).as_bytes(), &mut out, Duration::from_secs(30)), 0);
        // A socket nobody listens on any more.
        let dead = dir.path().join("dead.sock");
        drop(UnixListener::bind(&dead).unwrap());
        assert_eq!(run_with(&args(&dead, 7), input(false).as_bytes(), &mut out, Duration::from_secs(30)), 0);
        // A path that is a plain file.
        std::fs::write(dir.path().join("file.sock"), "x").unwrap();
        assert_eq!(run_with(&args(&dir.path().join("file.sock"), 7), input(false).as_bytes(), &mut out, Duration::from_secs(30)), 0);
        assert!(out.is_empty());
        assert!(began.elapsed() < Duration::from_secs(5), "it waited for an app that is not there");
    }

    #[test]
    fn an_app_that_hangs_up_or_never_answers_gets_no_output() {
        // Hangs up without a word.
        let dir = tempfile::tempdir().unwrap();
        let (socket, _heard) = app(dir.path(), |stream| {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        let mut out = Vec::new();
        assert_eq!(run_with(&args(&socket, 7), input(false).as_bytes(), &mut out, Duration::from_secs(5)), 0);
        assert!(out.is_empty());

        // Never answers: the hook gives up at its own limit.
        let dir = tempfile::tempdir().unwrap();
        let (socket, heard) = app(dir.path(), |_stream| std::thread::sleep(Duration::from_secs(3)));
        let began = Instant::now();
        let mut out = Vec::new();
        assert_eq!(run_with(&args(&socket, 7), input(false).as_bytes(), &mut out, Duration::from_millis(400)), 0);
        assert!(out.is_empty());
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
        // It hung up without claiming to have printed anything.
        let heard = heard.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(heard.len(), 1, "{heard:?}");
    }

    #[test]
    fn an_answer_it_cannot_use_is_reported_as_not_printed() {
        for answer in [
            "not json".to_string(),
            r#"{"follow_up":{"tag":"fu-1"}}"#.to_string(),
            r#"{"follow_up":{"tag":"fu-1","from":"someone","text":"x"}}"#.to_string(),
            r#"["follow_up"]"#.to_string(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sent = answer.clone();
            let (socket, heard) = app(dir.path(), move |stream| {
                writeln!(stream, "{sent}").unwrap();
            });
            let mut out = Vec::new();
            assert_eq!(run_with(&args(&socket, 7), input(false).as_bytes(), &mut out, Duration::from_secs(5)), 0);
            assert!(out.is_empty(), "{answer}: {:?}", String::from_utf8_lossy(&out));
            let heard = heard.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(heard[1..], [r#"{"outcome":"not_printed"}"#], "{answer}");
        }
    }

    /// Claude Code closed the hook's output: every write fails.
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// Takes every byte, then fails when asked to flush.
    struct FailsOnFlush(Vec<u8>);
    impl Write for FailsOnFlush {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// Takes the first few bytes, then fails.
    struct TakesAPrefix(usize);
    impl Write for TakesAPrefix {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let taken = bytes.len().min(self.0);
            self.0 -= taken;
            Ok(taken)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What the app hears after handing a follow-up to a hook whose output is `out`.
    fn reported_after_writing_to(out: impl Write) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let (socket, heard) = app(dir.path(), |stream| {
            let answer = serde_json::to_string(&Answer { follow_up: Some(follow_up()) }).unwrap();
            writeln!(stream, "{answer}").unwrap();
        });
        assert_eq!(run_with(&args(&socket, 7), input(false).as_bytes(), out, Duration::from_secs(5)), 0);
        heard.recv_timeout(Duration::from_secs(5)).unwrap()[1..].to_vec()
    }

    /// Finding 4dafd2a4: "not printed" lets the app offer the follow-up
    /// again. Once writing has been tried, a failure does not prove that
    /// nothing reached Claude Code, so it is never said then.
    #[test]
    fn a_failed_write_is_reported_as_unknown_never_as_not_printed() {
        let unknown = [r#"{"outcome":"unknown"}"#.to_string()];
        // Every byte was taken and the flush failed: it may well have arrived.
        assert_eq!(reported_after_writing_to(FailsOnFlush(Vec::new())), unknown);
        // Part of it was taken.
        for prefix in [1, 10, 60] {
            assert_eq!(reported_after_writing_to(TakesAPrefix(prefix)), unknown, "a prefix of {prefix} bytes");
        }
        // Nothing was taken at all. Still not claimed: the hook cannot tell
        // "refused" from "taken, then failed" through every kind of output.
        assert_eq!(reported_after_writing_to(Closed), unknown);
        assert_eq!(reported_after_writing_to(TakesAPrefix(0)), unknown);
    }

    #[test]
    fn the_three_reports_are_three_words_on_the_wire() {
        for (outcome, word) in [(Outcome::Printed, "printed"), (Outcome::NotPrinted, "not_printed"), (Outcome::Unknown, "unknown")] {
            let line = serde_json::to_string(&Report { outcome }).unwrap();
            assert_eq!(line, format!(r#"{{"outcome":"{word}"}}"#));
            assert_eq!(serde_json::from_str::<Report>(&line).unwrap().outcome, outcome);
        }
        assert!(serde_json::from_str::<Report>(r#"{"outcome":"maybe"}"#).is_err());
        assert!(serde_json::from_str::<Report>(r#"{"printed":false}"#).is_err(), "the earlier yes-or-no is not read as a report");
    }

    #[test]
    fn bad_arguments_or_input_ask_nothing_and_print_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hook.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let good = args(&socket, 7);
        let s = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<String>>();
        let sock = socket.to_str().unwrap();

        let mut out = Vec::new();
        for bad_args in [
            s(&[]),
            s(&["turn-end"]),
            s(&["turn-end", "--socket", sock]),
            s(&["turn-end", "--run", "7"]),
            s(&["turn-end", "--socket", sock, "--run", "seven"]),
            s(&["turn-end", "--socket", sock, "--run", "0"]),
            s(&["turn-end", "--socket", sock, "--run", "7", "--extra"]),
            s(&["something-else", "--socket", sock, "--run", "7"]),
            s(&["--socket", sock, "--run", "7"]),
        ] {
            assert_eq!(run_with(&bad_args, input(false).as_bytes(), &mut out, Duration::from_secs(5)), 0, "{bad_args:?}");
        }
        for bad_input in ["", "not json", "[]", r#"{"hook_event_name":"Stop"}"#, r#"{"session_id":5}"#, r#"{"session_id":""}"#] {
            assert_eq!(run_with(&good, bad_input.as_bytes(), &mut out, Duration::from_secs(5)), 0, "{bad_input:?}");
        }
        assert!(out.is_empty());
        assert!(listener.accept().is_err(), "the app was asked although there was nothing valid to ask");

        // The two options may come in either order.
        assert_eq!(
            parse_args(&s(&["turn-end", "--run", "7", "--socket", sock])),
            Some(Call { socket: socket.clone(), run: 7 })
        );
        assert_eq!(parse_args(&good), Some(Call { socket, run: 7 }));
    }
}
