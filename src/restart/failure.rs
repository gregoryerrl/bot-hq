//! Why a restart's build failed: the step it stopped at and the last lines of
//! that step's output, read from the record when somebody asks. Nothing is
//! written for it, and nothing else of the record is shown.
use super::record::{open_regular, Milestone, Record};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// The two commands of a build, as a recorded failure names them.
pub(super) const INSTALL: &str = "npm ci";
pub(super) const SCRIPT: &str = "scripts/build-release.sh";
/// What an older build recorded for either command.
const UNNAMED: &str = "build command failed (";

/// `scripts/build-release.sh` prints this, then one of [`STEPS`], alone on a
/// line before each of its steps.
const STEP_LINE: &str = "bot-hq build step: ";
const STEPS: [&str; 4] = ["cycle check", "frontend build", "stylesheet check", "cargo build"];

/// How much of the log's end is searched for the last step line, how much of
/// its end is cleaned, and how much is shown.
const SEARCHED: u64 = 8 * 1024 * 1024;
const CLEANED: usize = 32 * 1024;
const SHOWN: usize = 2048;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub step: String,
    /// The recorded reason.
    pub detail: String,
    /// The end of the failed step's output, or why there is none to show.
    pub last_lines: Result<String, &'static str>,
}

impl Failure {
    pub fn json(&self) -> Value {
        let (lines, why) = match &self.last_lines {
            Ok(lines) => (Some(lines), None),
            Err(why) => (None, Some(why)),
        };
        let mut out = json!({"step": self.step, "detail": self.detail, "last_lines": lines});
        if let Some(why) = why {
            out["no_lines_because"] = json!(why);
        }
        out
    }

    /// For the requester's notice: the step, the reason and the lines, each
    /// line of what a tool printed quoted as one.
    pub fn notice(&self) -> String {
        let quoted = |text: &str| text.lines().map(|l| format!("\n> {l}")).collect::<String>();
        let step = &self.step;
        let mut said = format!("\nFailed step: {step}. The recorded reason:{}", quoted(&self.detail));
        match &self.last_lines {
            Ok(lines) => {
                said.push_str("\nThe last lines of the build's output:");
                said.push_str(&quoted(lines));
            }
            Err(why) => said.push_str(&format!("\nNo output to show: {why}.")),
        }
        said
    }
}

/// The failure a settled restart's outcome stands for; `None` for an outcome
/// that is no failed build or qualification.
pub(crate) fn of(record: &Record, steps: &[Milestone]) -> Option<Failure> {
    let home = crate::paths::home_dir().ok().map(|home| home.display().to_string());
    read(record, steps, home.as_deref())
}

fn read(record: &Record, steps: &[Milestone], home: Option<&str>) -> Option<Failure> {
    let end = super::status::outcome(steps)?;
    let detail = crate::core::telemetry::redact_home(&end.detail, home);
    match end.step.as_str() {
        "candidate-refused" => Some(Failure {
            step: "qualification".into(),
            detail,
            last_lines: Err("the checks of the built candidate keep no output"),
        }),
        "build-failed" => {
            let log = tail(&record.dir.join("build.log"));
            let seen = log.as_ref().ok().and_then(|log| last_step(log));
            let begun = steps.iter().any(|s| s.step == "checkout-created");
            let printed = log.as_ref().is_ok_and(|log| !log.is_empty());
            let step = step(&detail, seen.as_ref().map(|s| s.0), begun, printed);
            let last_lines = match &log {
                Ok(log) => lines(log, seen.map_or(0, |s| s.1), home)
                    .ok_or("the step printed nothing"),
                Err(why) => Err(*why),
            };
            Some(Failure { step, detail, last_lines })
        }
        _ => None,
    }
}

/// The failed step. A recorded error that is a command's exit status names
/// the command, and the log's step line refines the script. Any other error
/// (a withdrawn grant, the deadline, a changed tree) is no step's failure:
/// the last step says only how far the build was.
/// `printed`: the log holds something.
fn step(error: &str, seen: Option<&str>, begun: bool, printed: bool) -> String {
    let of = |command: &str| error.starts_with(&failed(command));
    if of(INSTALL) {
        return INSTALL.into();
    }
    if of(SCRIPT) || error.starts_with(UNNAMED) {
        return match seen {
            Some(step) => step.into(),
            None if of(SCRIPT) => format!("in {SCRIPT}, before its first step line"),
            None => format!("{INSTALL} or {SCRIPT}; the log names no step"),
        };
    }
    match seen {
        Some(step) => format!("during or after {step}; no command reported a failure"),
        None if begun && !printed => format!("before or during {INSTALL}; no command reported a failure"),
        None if begun => format!("during or after {INSTALL}; no command reported a failure"),
        None => "before the first build command".into(),
    }
}

/// How a command's exit status is recorded, up to the status itself.
pub(super) fn failed(command: &str) -> String {
    format!("{command} failed (")
}

/// The end of the log, from the start of a line on.
fn tail(path: &Path) -> Result<Vec<u8>, &'static str> {
    let read = || -> Result<Vec<u8>> {
        let mut file = open_regular(path)?;
        let skipped = file.metadata()?.len().saturating_sub(SEARCHED);
        file.seek(SeekFrom::Start(skipped))?;
        let mut bytes = Vec::new();
        file.take(SEARCHED).read_to_end(&mut bytes)?;
        if skipped > 0 {
            let first = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |at| at + 1);
            bytes.drain(..first);
        }
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => Ok(bytes),
        Err(_) if !path.exists() => Err("no build log is kept for this restart"),
        Err(_) => Err("the build log could not be read"),
    }
}

/// The last step line of the log: the step, and where its output begins.
fn last_step(log: &[u8]) -> Option<(&'static str, usize)> {
    let mut at = 0;
    let mut last = None;
    for line in log.split_inclusive(|b| *b == b'\n') {
        at += line.len();
        let named = line.trim_ascii_end().strip_prefix(STEP_LINE.as_bytes());
        if let Some(step) = STEPS.iter().find(|s| named == Some(s.as_bytes())) {
            last = Some((*step, at));
        }
    }
    last
}

/// The last lines of the log from `from` on, cleaned: whole lines, no colour
/// codes, private values redacted, the home folder as `~`. The cut to
/// [`SHOWN`] comes last, so that it never leaves a part of a private value.
fn lines(log: &[u8], from: usize, home: Option<&str>) -> Option<String> {
    let mut log = &log[from..];
    if log.len() > CLEANED {
        log = &log[log.len() - CLEANED..];
        let first = log.iter().position(|b| *b == b'\n').map_or(0, |at| at + 1);
        log = &log[first..];
    }
    let text = plain(&String::from_utf8_lossy(log));
    let text = crate::policy::secret_scan::redact(&text);
    let text = crate::core::telemetry::redact_home(&text, home);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.len() <= SHOWN {
        return Some(text.into());
    }
    const CUT: &str = "… ";
    let mut start = text.len() - (SHOWN - CUT.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let kept = &text[start..];
    // From the next whole line on; one line longer than the room shows its end.
    Some(match kept.split_once('\n') {
        Some((_, whole)) if !whole.trim().is_empty() => whole.into(),
        _ => format!("{CUT}{kept}"),
    })
}

/// Terminal output as plain lines: escape sequences and control characters
/// go, and of a line redrawn in place only its last state stays.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // A control sequence ends with a byte from `@` to `~`.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // An operating system command (a title, a link) ends with BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek().is_some_and(|c| *c != '\n') => {
                out.truncate(out.rfind('\n').map_or(0, |at| at + 1));
            }
            '\n' | '\t' => out.push(c),
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::record::{tests::request, Owner};

    fn record(local: &Path, steps: &[(&str, &str)], log: Option<&[u8]>) -> (Record, Vec<Milestone>) {
        let owner = Owner::take(local).unwrap();
        let record = owner.schedule(&request()).unwrap();
        for (step, detail) in steps {
            record.mark(step, detail).unwrap();
        }
        if let Some(log) = log {
            std::fs::write(record.dir.join("build.log"), log).unwrap();
        }
        owner.release().unwrap();
        let steps = record.milestones().unwrap();
        (record, steps)
    }

    fn failure(error: &str, log: Option<&[u8]>) -> Failure {
        let local = tempfile::tempdir().unwrap();
        let steps = [("build-begun", ""), ("checkout-created", ""), ("build-failed", error)];
        let (record, steps) = record(local.path(), &steps, log);
        read(&record, &steps, Some("/home/someone")).unwrap()
    }

    const SCRIPT_FAILED: &str = "scripts/build-release.sh failed (exit status: 101); see build.log";

    #[test]
    fn a_failed_command_names_its_step_and_shows_only_that_steps_output() {
        let npm = failure("npm ci failed (exit status: 1); see build.log", Some(b"npm error code E404\n"));
        assert_eq!(npm.step, "npm ci");
        assert_eq!(npm.last_lines.as_deref(), Ok("npm error code E404"));

        let mut log = b"added 300 packages\n".to_vec();
        for step in STEPS {
            log.extend(format!("{STEP_LINE}{step}\nthe output of {step}\n").bytes());
            let at = failure(SCRIPT_FAILED, Some(&log));
            assert_eq!(at.step, step);
            assert_eq!(at.last_lines, Ok(format!("the output of {step}")));
        }
        // A line that only looks like a step line names nothing.
        log.extend(format!("{STEP_LINE}something else\n").bytes());
        assert_eq!(failure(SCRIPT_FAILED, Some(&log)).step, "cargo build");
        // The script's own first checks, and a script without step lines.
        let early = failure(SCRIPT_FAILED, Some(b"CARGO_TARGET_DIR shares the installed release target\n"));
        assert!(early.step.contains("before its first step line"), "{}", early.step);
        let old = failure("build command failed (exit status: 1); see build.log", Some(b"x\n"));
        assert!(old.step.contains("the log names no step"), "{}", old.step);
    }

    #[test]
    fn an_error_that_is_no_commands_blames_no_step() {
        let log = format!("{STEP_LINE}cargo build\n    Finished `release` profile\n");
        let at = failure("build tree has changes", Some(log.as_bytes()));
        assert_eq!(at.step, "during or after cargo build; no command reported a failure");
        assert_eq!(at.detail, "build tree has changes");
        let at = failure("delegated control was withdrawn", Some(b""));
        assert_eq!(at.step, "before or during npm ci; no command reported a failure");
        assert_eq!(at.last_lines, Err("the step printed nothing"));
        let at = failure("build deadline expired", Some(b"added 300 packages\n"));
        assert_eq!(at.step, "during or after npm ci; no command reported a failure");

        let local = tempfile::tempdir().unwrap();
        let (record, steps) = record(local.path(), &[("build-failed", "git worktree failed")], None);
        let at = read(&record, &steps, None).unwrap();
        assert_eq!(at.step, "before the first build command");
        assert_eq!(at.json()["no_lines_because"], "no build log is kept for this restart");
        assert!(at.json()["last_lines"].is_null());
    }

    #[test]
    fn a_refused_candidate_is_a_failed_qualification_and_other_outcomes_are_none() {
        let local = tempfile::tempdir().unwrap();
        let (refused, steps) = record(
            local.path(),
            &[("checking-candidate", ""), ("candidate-refused", "candidate bindings differ from the accepted commit")],
            Some(b"Finished\n"),
        );
        let at = read(&refused, &steps, None).unwrap();
        assert_eq!(at.step, "qualification");
        assert_eq!(at.detail, "candidate bindings differ from the accepted commit");
        assert!(at.last_lines.is_err());

        for other in ["cancelled", "handover-failed", "window-passed"] {
            let local = tempfile::tempdir().unwrap();
            let (r, steps) = record(local.path(), &[(other, "")], Some(b"x\n"));
            assert_eq!(read(&r, &steps, None), None, "{other}");
        }
    }

    #[test]
    fn the_output_is_cleaned_before_it_is_cut() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_VALUE};
        // The private value stands right where the cut falls: at every offset
        // around it, no part of the value is left.
        let piece = &CANARY_VALUE[CANARY_VALUE.len() - 8..];
        for after in (SHOWN - 80)..(SHOWN + 20) {
            let log = format!("first line\n{CANARY_ASSIGNMENT}\n{}\n", "x".repeat(after));
            let shown = failure(SCRIPT_FAILED, Some(log.as_bytes())).last_lines.unwrap();
            assert!(shown.len() <= SHOWN, "{}", shown.len());
            assert!(!shown.contains(piece), "after {after}: {shown}");
        }
        let log = "\u{1b}[1m\u{1b}[31merror\u{1b}[0m: in /home/someone/app/src/a.rs\n\
                   \u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{7}\r\n10%\r50%\r100% done\r\n\u{7}end\n";
        let shown = failure(SCRIPT_FAILED, Some(log.as_bytes())).last_lines.unwrap();
        assert_eq!(shown, "error: in ~/app/src/a.rs\nlink\n100% done\nend");
    }

    #[test]
    fn a_long_log_shows_whole_last_lines_and_still_finds_its_step() {
        let mut log = format!("{STEP_LINE}cargo build\n");
        for n in 0..20_000 {
            log.push_str(&format!("warning number {n}\n"));
        }
        assert!(log.len() > CLEANED);
        let at = failure(SCRIPT_FAILED, Some(log.as_bytes()));
        assert_eq!(at.step, "cargo build");
        let shown = at.last_lines.unwrap();
        assert!(shown.len() <= SHOWN && shown.len() > SHOWN / 2);
        assert!(shown.starts_with("warning number "), "{shown}");
        assert!(shown.ends_with("warning number 19999"));

        // One line longer than the room: its end, with the cut marked.
        let one = format!("{}é{}", "a".repeat(5000), "b".repeat(SHOWN - 5));
        let shown = failure(SCRIPT_FAILED, Some(one.as_bytes())).last_lines.unwrap();
        assert!(shown.starts_with("… ") && shown.ends_with('b'), "{shown}");
        assert!(shown.len() <= SHOWN);
    }

    /// The reader's step names are the ones the script prints, in order.
    #[test]
    fn the_build_script_announces_every_step() {
        let script = include_str!("../../scripts/build-release.sh");
        let printed: Vec<&str> = script
            .lines()
            .filter_map(|l| l.trim().strip_prefix("echo \"")?.strip_prefix(STEP_LINE)?.strip_suffix('"'))
            .collect();
        assert_eq!(printed, STEPS);
    }
}
