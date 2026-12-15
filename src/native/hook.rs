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
//!
//! **It passes on what the session last said.** Claude Code gives a `Stop`
//! hook the text of the session's last message. The hook makes that text
//! safe whole (everything of a recognised credential's shape out) and only
//! then keeps its end, so that a credential the cut would halve is gone
//! before the cut. What the question says of it is one of three: not given,
//! given (with whether its start was cut), or left out because the question
//! would be too large.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::meeting::external::clip_chars;

/// The version of the words exchanged below.
pub const PROTOCOL: u32 = 1;

/// How long this program waits for the app's answer. The app answers at
/// once; this is the bound for an app that is slow or stuck, within Claude
/// Code's own limit for the hook ([`HOOK_TIMEOUT_SECS`]).
pub const ANSWER_WAIT: Duration = Duration::from_secs(25);

/// The time limit Claude Code is given for the hook, in seconds.
pub const HOOK_TIMEOUT_SECS: u64 = 30;

/// The most of the session's last message that the question carries, in
/// bytes: its end.
pub const LAST_MESSAGE_BYTES: usize = 8 * 1024;

/// The most the question takes, as it is written. The app reads no more than
/// 64 KiB from a hook; a question that would be longer leaves the session's
/// last message out.
const QUESTION_BYTES: usize = 48 * 1024;

/// Who a follow-up is from. A task is told, in so many words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sender {
    Driver,
    User,
    /// bot-hq itself: a message nobody typed, queued for a reason of
    /// bot-hq's own (a project resumed after a pause, a turn an API error
    /// ended). Never worded, to the task or to anybody, as the user's.
    #[serde(rename = "bot-hq")]
    BotHq,
}

/// What the session last said, as its `Stop` hook was given it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LastMessage {
    /// Claude Code gave none, or an empty one; or the hook that asked does
    /// not pass one on.
    #[default]
    NotGiven,
    /// It, or its end when `cut`. Made safe whole before anything was cut
    /// from it.
    Given { text: String, cut: bool },
    /// It was given, and the question would have been too large with it:
    /// nothing of it is here.
    LeftOut,
}

impl LastMessage {
    /// What a hook was given, as its question carries it.
    fn of(given: Option<String>) -> Self {
        let Some(given) = given.filter(|text| !text.trim().is_empty()) else {
            return Self::NotGiven;
        };
        // Safe first, whole. A cut made before this could halve a credential,
        // and half a credential is no longer recognised as one.
        let safe = clip_chars(&given, usize::MAX);
        let mut from = safe.len().saturating_sub(LAST_MESSAGE_BYTES);
        while !safe.is_char_boundary(from) {
            from += 1;
        }
        Self::Given { cut: from > 0, text: safe[from..].to_string() }
    }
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
    /// What the session last said. A hook that says nothing of it gave none.
    #[serde(default)]
    pub last_message: LastMessage,
    /// How much background work Claude Code named as in flight in the
    /// session at this turn's end (`background_tasks` of the hook's input:
    /// how many entries, never what they are). `None`: the hook was not
    /// told, or was told something that is no list. It is Claude Code's word
    /// to this hook at that moment, and no promise about what the turn's
    /// other hooks do with it.
    #[serde(default)]
    pub in_flight: Option<u32>,
    /// How many schedules Claude Code named that will wake the session
    /// later (`session_crons`), read like [`Self::in_flight`].
    #[serde(default)]
    pub scheduled: Option<u32>,
    /// The id of the prompt this turn answers (`prompt_id` of the hook's
    /// input; the turn's own rows in the session's record carry it as
    /// `promptId`: seen equal on 2.1.331). It names a prompt, not a turn
    /// end: a turn that was handed a message at its end goes on under the
    /// same id. Kept with a counted turn end as its receipt, by which the
    /// record's own row of that turn is known to have been heard. `None`:
    /// the hook was not told one, or what it was told is no id.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// Whether `text` could be a prompt id as Claude Code writes one: letters,
/// digits and hyphens, of a length an id has. Anything else is not kept.
pub fn is_prompt_id(text: &str) -> bool {
    (8..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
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
        Sender::BotHq => "bot-hq itself, not the user",
    };
    // #217 Part B: a message the user did not type is handed over redacted
    // on every way to the session (the Stop hook, Deliver now, a Codex
    // turn). New ones are stored redacted already; this covers one queued
    // before that, whose stored row is left as it is. The user's own words
    // go as written.
    let text = match follow_up.from {
        Sender::User => std::borrow::Cow::Borrowed(follow_up.text.as_str()),
        _ => crate::policy::secret_scan::redact(&follow_up.text),
    };
    format!("{MARK_OPENS}{} from {from}] {text}", follow_up.tag)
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
    /// The text of the session's last message (Claude Code 2.1.322 gives it;
    /// an older one may not).
    #[serde(default)]
    last_assistant_message: Option<String>,
    /// What Claude Code names as in flight in the session, and as scheduled
    /// to wake it later (2.1.325 gives both as lists; an older one may give
    /// neither). Taken as whatever JSON they are: only a list is counted,
    /// and anything else must not keep the question from being asked.
    #[serde(default)]
    background_tasks: Option<serde_json::Value>,
    #[serde(default)]
    session_crons: Option<serde_json::Value>,
    /// The id of the prompt the turn answers (seen on 2.1.328 and 2.1.331).
    /// Taken as whatever JSON it is: only a text that could be an id is kept.
    #[serde(default)]
    prompt_id: Option<serde_json::Value>,
}

/// How many entries a list of the hook's input has. Not there, or no list:
/// not known.
#[cfg(unix)]
fn how_many(list: Option<&serde_json::Value>) -> Option<u32> {
    u32::try_from(list?.as_array()?.len()).ok()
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
    let mut question = TurnEnd {
        v: PROTOCOL,
        run: call.run,
        session_id: input.session_id,
        stop_hook_active: input.stop_hook_active,
        transcript_path: input.transcript_path,
        last_message: LastMessage::of(input.last_assistant_message),
        in_flight: how_many(input.background_tasks.as_ref()),
        scheduled: how_many(input.session_crons.as_ref()),
        prompt: input.prompt_id.as_ref().and_then(|id| id.as_str()).filter(|id| is_prompt_id(id)).map(str::to_string),
    };
    // Counted as it is written: a text of many control characters takes six
    // bytes for each. Too long with the message, the question goes without it.
    let mut asked = serde_json::to_string(&question).ok()?;
    if asked.len() > QUESTION_BYTES {
        question.last_message = LastMessage::LeftOut;
        asked = serde_json::to_string(&question).ok()?;
    }

    let deadline = std::time::Instant::now() + wait;
    let stream = std::os::unix::net::UnixStream::connect(&call.socket).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut to_app = &stream;
    writeln!(to_app, "{asked}").ok()?;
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
                last_message: LastMessage::NotGiven,
                in_flight: None,
                scheduled: None, prompt: None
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
        // A message of bot-hq's own says so, and never that the user sent it.
        let own = FollowUp { tag: "fu-2".into(), from: Sender::BotHq, text: "Continue where you stopped.".into() };
        assert_eq!(block_reason(&own), "[follow-up fu-2 from bot-hq itself, not the user] Continue where you stopped.");
        assert_eq!(serde_json::to_string(&Sender::BotHq).unwrap(), r#""bot-hq""#);
        assert_eq!(serde_json::from_str::<Sender>(r#""bot-hq""#).unwrap(), Sender::BotHq);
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

    fn input_with(last: &str) -> String {
        serde_json::json!({
            "session_id": SESSION,
            "transcript_path": "/x/t.jsonl",
            "cwd": "/x",
            "permission_mode": "auto",
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": last
        })
        .to_string()
    }

    /// The question an app heard from a hook that was given `input`, read
    /// and as it was written. The app answers that there is nothing.
    fn asked_of(input: &str) -> (TurnEnd, String) {
        let dir = tempfile::tempdir().unwrap();
        let (socket, heard) = app(dir.path(), |stream| writeln!(stream, r#"{{"follow_up":null}}"#).unwrap());
        let mut out = Vec::new();
        assert_eq!(run_with(&args(&socket, 7), input.as_bytes(), &mut out, Duration::from_secs(5)), 0);
        assert!(out.is_empty(), "the hook printed something for an answer of nothing");
        let heard = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        (serde_json::from_str(&heard[0]).expect("the question reads back"), heard[0].clone())
    }

    #[test]
    fn the_question_says_how_much_claude_code_named_as_still_to_come() {
        let with = |tasks: serde_json::Value, crons: serde_json::Value| {
            let mut given: serde_json::Value = serde_json::from_str(&input(false)).unwrap();
            given["background_tasks"] = tasks;
            given["session_crons"] = crons;
            asked_of(&given.to_string()).0
        };
        // Both lists there and empty: nothing in flight, nothing scheduled.
        let asked = with(serde_json::json!([]), serde_json::json!([]));
        assert_eq!((asked.in_flight, asked.scheduled), (Some(0), Some(0)));
        // How many, and never what: an entry is not read.
        let asked = with(serde_json::json!([{"id": "b1", "status": "running"}, "x"]), serde_json::json!([{"cron": "* * * * *"}]));
        assert_eq!((asked.in_flight, asked.scheduled), (Some(2), Some(1)));
        // What is no list is not known, and the question is asked all the same.
        let asked = with(serde_json::Value::Null, serde_json::json!({"n": 1}));
        assert_eq!((asked.in_flight, asked.scheduled), (None, None));
        // An older Claude Code names neither.
        let asked = asked_of(&input(false)).0;
        assert_eq!((asked.in_flight, asked.scheduled), (None, None));
    }

    /// The question names the prompt the turn answers, when Claude Code named
    /// one that could be an id; anything else is left out, and the question
    /// is asked all the same. A hook of an earlier build names none.
    #[test]
    fn the_question_names_the_turns_prompt_when_it_was_given_an_id() {
        let with = |prompt: serde_json::Value| {
            let mut given: serde_json::Value = serde_json::from_str(&input(false)).unwrap();
            given["prompt_id"] = prompt;
            asked_of(&given.to_string()).0.prompt
        };
        assert_eq!(with(serde_json::json!("ad91f5c1-9b4f-42c4-893a-f26fcef90ab2")).as_deref(), Some("ad91f5c1-9b4f-42c4-893a-f26fcef90ab2"));
        for no_id in [serde_json::json!(""), serde_json::json!("short"), serde_json::json!("with a space in it"), serde_json::json!("x".repeat(65)), serde_json::json!(17), serde_json::json!(["ad91f5c1-9b4f-42c4-893a-f26fcef90ab2"]), serde_json::Value::Null] {
            assert_eq!(with(no_id.clone()), None, "{no_id}");
        }
        assert_eq!(asked_of(&input(false)).0.prompt, None, "an input that names no prompt");
        let earlier = format!(r#"{{"v":{PROTOCOL},"run":7,"session_id":"{SESSION}","stop_hook_active":false,"transcript_path":null}}"#);
        assert_eq!(serde_json::from_str::<TurnEnd>(&earlier).unwrap().prompt, None);
        assert!(is_prompt_id("1f2a11f3-577c-4c11-ae02-ff6921968287") && !is_prompt_id("1f2a11f3_577c") && !is_prompt_id("1234567"));
    }

    #[test]
    fn a_question_without_the_two_counts_reads_as_not_knowing_them() {
        // As a hook of an earlier build writes it.
        let earlier = format!(r#"{{"v":{PROTOCOL},"run":7,"session_id":"{SESSION}","stop_hook_active":false,"transcript_path":null}}"#);
        let asked: TurnEnd = serde_json::from_str(&earlier).unwrap();
        assert_eq!((asked.in_flight, asked.scheduled, asked.last_message), (None, None, LastMessage::NotGiven));
    }

    #[test]
    fn the_question_carries_what_the_session_last_said() {
        // Whole, when it is short.
        let said = "All three tests pass.\nShall I open the pull request?";
        assert_eq!(asked_of(&input_with(said)).0.last_message, LastMessage::Given { text: said.into(), cut: false });
        // None given (an older Claude Code), or an empty one: said as that.
        assert_eq!(asked_of(&input(false)).0.last_message, LastMessage::NotGiven);
        assert_eq!(asked_of(&input_with("  \n")).0.last_message, LastMessage::NotGiven);
        // A long one: its end, as much as fits, and that its start was cut.
        let long = format!("{}é THE END", "word ".repeat(10_000));
        let LastMessage::Given { text, cut } = asked_of(&input_with(&long)).0.last_message else { panic!("a long message was not given") };
        assert!(cut && text.ends_with("é THE END"), "{} bytes, cut {cut}", text.len());
        assert!(text.len() <= LAST_MESSAGE_BYTES && text.len() > LAST_MESSAGE_BYTES - 4, "{} bytes were kept", text.len());
        // On the wire the three are one word each.
        assert_eq!(serde_json::to_string(&LastMessage::NotGiven).unwrap(), r#"{"state":"not_given"}"#);
        assert_eq!(serde_json::to_string(&LastMessage::LeftOut).unwrap(), r#"{"state":"left_out"}"#);
        // A question that says nothing of it (an older hook) gave none.
        let older: TurnEnd = serde_json::from_str(r#"{"v":1,"run":7,"session_id":"s","stop_hook_active":false,"transcript_path":null}"#).unwrap();
        assert_eq!(older.last_message, LastMessage::NotGiven);
    }

    /// The message is made safe whole before its end is taken. A credential
    /// that the cut would halve is gone before the cut: no part of it is in
    /// the question, as it is written or as it reads back.
    #[test]
    fn a_credential_that_the_cut_would_halve_is_gone_before_the_cut() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        // The kept end would begin 20 bytes into the token.
        let after = "x".repeat(LAST_MESSAGE_BYTES - 20);
        let message = format!("{}{token} {after}", "start ".repeat(200));
        let (asked, written) = asked_of(&input_with(&message));
        let LastMessage::Given { text, cut } = asked.last_message else { panic!("the message was not given") };
        assert!(cut && text.ends_with(&after[..100]));
        for part in ["ghp_", "a1B2c3D4", "k1L2m3N4o5P6q7R8", "o5P6q7R8"] {
            assert!(!written.contains(part) && !text.contains(part), "a part of the credential is in the question: {part}");
        }
        // A whole credential in the kept end is redacted there, and said to be.
        let (asked, written) = asked_of(&input_with(&format!("The key is {token}. Done.")));
        assert_eq!(asked.last_message, LastMessage::Given { text: "The key is [redacted: a GitHub access token]. Done.".into(), cut: false });
        assert!(!written.contains("a1B2c3D4"));
        // B4: an assignment canary in the last words, found by its key alone.
        let canary = crate::policy::secret_scan::CANARY_ASSIGNMENT;
        let (asked, written) = asked_of(&input_with(&format!("Set {canary}\nDone.")));
        let red = format!("Set {}\nDone.", crate::policy::secret_scan::CANARY_REDACTED);
        assert_eq!(asked.last_message, LastMessage::Given { text: red, cut: false });
        assert!(!written.contains(crate::policy::secret_scan::CANARY_VALUE), "{written}");
    }

    /// A message that would make the question too long for the app to read
    /// is left out whole, and said to be: the question itself still goes.
    #[test]
    fn a_message_that_does_not_fit_the_question_is_left_out_and_said_to_be() {
        // Each of these takes six bytes as it is written.
        let (asked, written) = asked_of(&input_with(&"\u{1}".repeat(LAST_MESSAGE_BYTES * 2)));
        assert_eq!(asked.last_message, LastMessage::LeftOut);
        assert!(written.len() < 1024, "{} bytes", written.len());
        assert_eq!((asked.run, asked.session_id.as_str()), (7, SESSION));
        // The longest that still goes: the question stays under what the app reads from a hook.
        let (asked, written) = asked_of(&input_with(&"\"".repeat(LAST_MESSAGE_BYTES * 2)));
        assert!(matches!(asked.last_message, LastMessage::Given { cut: true, .. }));
        assert!(written.len() <= QUESTION_BYTES && QUESTION_BYTES < 64 * 1024, "{} bytes", written.len());
    }
}
