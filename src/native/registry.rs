//! Claude Code's own list of sessions (`claude agents --json --all`), and what
//! it says about one of them.
//!
//! The registry is the only place bot-hq learns whether a task's session has
//! a live process. Three rules keep that honest:
//!
//! - **What cannot be read is unknown.** A failed command, text that is not
//!   the expected JSON, a row that does not say: none of these is "stopped"
//!   or "idle". Nothing is resumed and nothing is concluded from them.
//! - **"No process" is a row that says so, never one that says little.** It
//!   lets a session be woken, and waking one that is alive starts a copy. So
//!   it is said only of the stopped row as recorded on 2.1.322 and 2.1.329: the FULL
//!   session id, its own short id, a background session, state `done` or `stopped`, and no
//!   process id, status or wait. A row that merely lacks fields is unknown.
//! - **An entry that might contradict a row takes its word away.** An entry
//!   of the same session that cannot be read, or one that names no session at
//!   all, may say the opposite. While there is one, the session is neither
//!   "no process" nor "gone".
//! - **The list is everyone's.** It holds the user's interactive sessions and
//!   background sessions bot-hq never started. A row is a task's only by its
//!   session id.

use serde::Deserialize;

use crate::native::claude_cli::CliReply;

/// One session as the registry lists it. Every field is optional: the format
/// is a preview's, and a row is still worth having when one is missing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    /// The short id (background sessions).
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub name: Option<String>,
    /// `background` or `interactive`.
    pub kind: Option<String>,
    pub pid: Option<i64>,
    pub cwd: Option<String>,
    /// `busy`, `idle` or `waiting`, while there is a process.
    pub status: Option<String>,
    /// `working`, `done` or `blocked`.
    pub state: Option<String>,
    /// `input needed` or `permission prompt`, while waiting.
    pub waiting_for: Option<String>,
    /// Milliseconds since 1970.
    pub started_at: Option<i64>,
}

/// The registry as read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Registry {
    /// Every entry whose fields are of the expected kinds.
    pub rows: Vec<AgentRow>,
    /// The session ids of entries that name a session and could not be read
    /// as a row. Such an entry says something about that session that this
    /// reader cannot use.
    pub garbled: Vec<String>,
    /// How many entries name no session at all (they may be among `rows`).
    /// Any of them might be about any session.
    pub nameless: usize,
}

impl Registry {
    /// Entries that could not be read as a session's row.
    pub fn unreadable(&self) -> usize {
        self.garbled.len() + self.nameless
    }
}

/// Read the registry's JSON: a list of rows.
pub fn parse(json: &str) -> Result<Registry, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("the registry's output is not JSON: {e}"))?;
    let serde_json::Value::Array(entries) = value else {
        return Err("the registry's output is not a list of sessions".into());
    };
    let mut registry = Registry::default();
    for entry in entries {
        // Whose entry it is, read before anything else, so that an entry
        // whose other fields are not as expected is still known to be that
        // session's.
        let session = entry
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let row = if entry.is_object() { serde_json::from_value::<AgentRow>(entry).ok() } else { None };
        match (row, session) {
            (Some(row), Some(_)) => registry.rows.push(row),
            (Some(row), None) => {
                registry.rows.push(row);
                registry.nameless += 1;
            }
            (None, Some(session)) => registry.garbled.push(session),
            (None, None) => registry.nameless += 1,
        }
    }
    Ok(registry)
}

/// The registry from a run of `claude agents --json --all`, or `None` when
/// the run did not succeed or did not print the list.
pub fn read(reply: &CliReply) -> Option<Registry> {
    if !reply.succeeded() {
        return None;
    }
    parse(&reply.stdout).ok()
}

/// What the registry shows of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sight {
    /// A live process, in a turn.
    Working,
    /// A live process whose turn has ended.
    Idle,
    /// A live process waiting for a person, with the registry's words for
    /// what: `input needed`, `permission prompt`.
    Waiting(String),
    /// The session's own row, with no process: stopped, or put to sleep. It
    /// can be woken.
    NoProcess,
    /// The registry was read whole and has no row for this session.
    Gone,
    /// The registry could not be read, or does not say.
    Unknown,
}

impl Sight {
    /// The word stored on a run (`runs.sight`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Sight::Working => "working",
            Sight::Idle => "idle",
            Sight::Waiting(_) => "waiting",
            Sight::NoProcess => "no_process",
            Sight::Gone => "gone",
            Sight::Unknown => "unknown",
        }
    }

    /// What the session waits for, when it waits.
    pub fn waiting_for(&self) -> Option<&str> {
        match self {
            Sight::Waiting(what) if !what.is_empty() => Some(what),
            _ => None,
        }
    }

    /// Whether there is a live process: the one case in which a session must
    /// not be woken.
    pub fn is_alive(&self) -> bool {
        matches!(self, Sight::Working | Sight::Idle | Sight::Waiting(_))
    }
}

/// What `registry` shows of the session `session_id` (its full id). `None`
/// for a registry that could not be read.
pub fn sight(registry: Option<&Registry>, session_id: &str) -> Sight {
    let Some(registry) = registry else {
        return Sight::Unknown;
    };
    if session_id.is_empty() || registry.garbled.iter().any(|id| id == session_id) {
        return Sight::Unknown;
    }
    let mut own = rows_of(registry, session_id);
    let row = match (own.next(), own.next()) {
        (Some(row), None) => row,
        // No row. It is gone only if no entry could be this session's.
        (None, _) if registry.nameless == 0 => return Sight::Gone,
        _ => return Sight::Unknown,
    };
    if let Some(pid) = row.pid {
        // What is plainly seen is reported even beside entries that cannot be
        // read. It grants nothing: only "no process" lets a session be woken.
        return match (pid > 0, row.status.as_deref()) {
            (true, Some("busy")) => Sight::Working,
            (true, Some("idle")) => Sight::Idle,
            (true, Some("waiting")) => Sight::Waiting(row.waiting_for.clone().unwrap_or_default()),
            _ => Sight::Unknown,
        };
    }
    // No process id. That alone says nothing: the row must be the stopped row
    // as it was recorded, and no other entry may be about this session.
    let stopped = row.kind.as_deref() == Some("background")
        && matches!(row.state.as_deref(), Some("done" | "stopped"))
        && row.status.is_none()
        && row.waiting_for.is_none()
        && row.id.as_deref().is_some_and(|short| short.len() == 8 && session_id.starts_with(short));
    if stopped && registry.nameless == 0 {
        Sight::NoProcess
    } else {
        Sight::Unknown
    }
}

fn rows_of<'a>(registry: &'a Registry, session_id: &'a str) -> impl Iterator<Item = &'a AgentRow> {
    registry.rows.iter().filter(move |row| !session_id.is_empty() && row.session_id.as_deref() == Some(session_id))
}

/// `Some` when the iterator yields exactly one item.
fn only<'a>(mut rows: impl Iterator<Item = &'a AgentRow>) -> Option<&'a AgentRow> {
    let first = rows.next()?;
    rows.next().is_none().then_some(first)
}

/// The session's own row, when the registry has exactly one entry for it and
/// could read it.
pub fn row_of<'a>(registry: &'a Registry, session_id: &'a str) -> Option<&'a AgentRow> {
    if registry.garbled.iter().any(|id| id == session_id) {
        return None;
    }
    only(rows_of(registry, session_id))
}

/// Every row carrying the name bot-hq gave a run.
pub fn named<'a>(registry: &'a Registry, name: &str) -> Vec<&'a AgentRow> {
    registry.rows.iter().filter(|row| !name.is_empty() && row.name.as_deref() == Some(name)).collect()
}

/// The row with this short id, when the registry has exactly one.
pub fn by_short_id<'a>(registry: &'a Registry, short_id: &str) -> Option<&'a AgentRow> {
    only(registry.rows.iter().filter(|row| !short_id.is_empty() && row.id.as_deref() == Some(short_id)))
}

/// Rows carrying a run's name under another session id: sessions that are
/// not the run, started with what was the run's.
pub fn copies_of<'a>(registry: &'a Registry, name: &str, session_id: &str) -> Vec<&'a AgentRow> {
    named(registry, name).into_iter().filter(|row| row.session_id.as_deref() != Some(session_id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::claude_cli::Ran;

    const OURS: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";

    /// The rows recorded on 2.1.322 (evidence §4, §8, §22, §28, and the
    /// interactive rows seen on 2026-11-10), with other people's sessions
    /// around them.
    fn recorded(ours: &str) -> String {
        format!(
            r#"[
  {{"pid": 95902, "cwd": "/Users/someone/Projects/app", "kind": "interactive", "startedAt": 1794198203485, "sessionId": "20d604b8-ba5d-496f-8654-df0ea77673a9", "name": "app-93", "status": "idle"}},
  {{"pid": 8167, "cwd": "/Users/someone/Projects/other", "kind": "interactive", "startedAt": 1794291994581, "sessionId": "c9e12246-8bcd-4399-9a5a-08691dac8afa", "name": "other-9b", "status": "busy"}},
  {ours},
  {{"pid": 41025, "id": "05f075dc", "cwd": "/private/tmp/repo", "kind": "background", "startedAt": 1794294383847, "sessionId": "05f075dc-48a8-42fa-b1fe-4c40d2ec2cca", "name": "someone-elses", "status": "waiting", "waitingFor": "input needed", "state": "blocked"}}
]"#
        )
    }

    fn seen(ours: &str) -> Sight {
        let registry = parse(&recorded(ours)).expect("the recorded list parses");
        assert_eq!(registry.unreadable(), 0);
        assert_eq!(registry.rows.len(), 4);
        sight(Some(&registry), OURS)
    }

    #[test]
    fn the_recorded_rows_are_read_as_what_they_were() {
        // In a turn, in the checkout and then in its worktree.
        assert_eq!(
            seen(r#"{"cwd": "/private/tmp/repo", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "pid": 38296, "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "working", "status": "busy"}"#),
            Sight::Working
        );
        assert_eq!(
            seen(r#"{"cwd": "/private/tmp/repo/.claude/worktrees/bg-one-notes", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "pid": 38296, "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "working", "status": "busy"}"#),
            Sight::Working
        );
        // The turn has ended; the process is still there.
        assert_eq!(
            seen(r#"{"cwd": "/private/tmp/repo/.claude/worktrees/bg-one-notes", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "pid": 38296, "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "done", "status": "idle"}"#),
            Sight::Idle
        );
        // Waiting for a person: a question, and a permission prompt.
        assert_eq!(
            seen(r#"{"pid": 41025, "id": "2db186c2", "cwd": "/private/tmp/repo", "kind": "background", "startedAt": 1794294383847, "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "name": "bhq-pilot-t1-r1-a1b2", "status": "waiting", "waitingFor": "input needed", "state": "blocked"}"#),
            Sight::Waiting("input needed".into())
        );
        assert_eq!(
            seen(r#"{"pid": 41025, "id": "2db186c2", "kind": "background", "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "blocked", "status": "waiting", "waitingFor": "permission prompt"}"#),
            Sight::Waiting("permission prompt".into())
        );
        // Started with nothing to do (§28): alive, and not in a turn.
        assert_eq!(
            seen(r#"{"pid": 41025, "id": "2db186c2", "kind": "background", "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "blocked", "status": "idle"}"#),
            Sight::Idle
        );
        // Stopped (§22): the row stays, without a process and without a status.
        assert_eq!(
            seen(r#"{"cwd": "/private/tmp/repo/.claude/worktrees/bg-one-notes", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "done"}"#),
            Sight::NoProcess
        );
    }

    #[test]
    fn no_process_is_said_only_of_the_sessions_own_row_without_a_process() {
        // Another session with the same short id and name, stopped: not ours.
        assert_eq!(
            seen(r#"{"id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "2db186c2-0000-0000-0000-000000000000", "state": "done"}"#),
            Sight::Gone
        );
        // Our row with no process id but a status: not the recorded shape.
        for status in ["busy", "idle", "waiting", "sleeping"] {
            let row = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done", "status": "{status}"}}"#);
            assert_eq!(seen(&row), Sight::Unknown, "no pid, status {status}");
        }
        // A process id that is not one: neither alive nor stopped.
        for pid in ["0", "-1"] {
            for status in ["", r#", "status": "busy""#] {
                let row = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": {pid}, "state": "done"{status}}}"#);
                assert_eq!(seen(&row), Sight::Unknown, "pid {pid}{status}");
            }
        }
        // A process id written as null is a process id that is not there.
        let row = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": null, "state": "done"}}"#);
        assert_eq!(seen(&row), Sight::NoProcess);
        // A live process whose status says nothing we know.
        for row in [
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "compacting", "state": "working"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "waiting"}}"#),
        ] {
            let saw = seen(&row);
            let expected = if row.contains("waiting") { Sight::Waiting(String::new()) } else { Sight::Unknown };
            assert_eq!(saw, expected, "{row}");
        }
        // Waiting, with no word for what: the reason is left empty, not made up.
        let bare = seen(&format!(r#"{{"sessionId": "{OURS}", "pid": 38296, "status": "waiting"}}"#));
        assert_eq!(bare, Sight::Waiting(String::new()));
        assert_eq!(bare.waiting_for(), None);
    }

    /// Finding 8db39c8e: "no process" lets a session be woken, and waking one
    /// that is alive starts a copy. So it is said of the recorded stopped row
    /// and of nothing that merely lacks fields.
    #[test]
    fn a_row_that_only_lacks_fields_is_not_a_stopped_session() {
        let stopped = format!(r#"{{"id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "{OURS}", "state": "done"}}"#);
        assert_eq!(seen(&stopped), Sight::NoProcess, "the recorded stopped row itself");

        // Claude Code 2.1.329 after an acknowledged stop of a real background session.
        let new_shape = stopped.replace("done", "stopped");
        assert_eq!(seen(&new_shape), Sight::NoProcess);
        for extra in [r#""pid":4242"#, r#""status":"idle""#, r#""waitingFor":"input needed""#] {
            let row = format!("{}, {extra}}}", new_shape.trim_end_matches('}'));
            assert_eq!(seen(&row), Sight::Unknown);
        }

        let not_stopped = [
            // The id and nothing else.
            format!(r#"{{"sessionId": "{OURS}"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}"}}"#),
            // No process id and no status, but a state that is not "done".
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "working"}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "blocked"}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "archived"}}"#),
            // "done", but not a background session, or said to wait for something.
            format!(r#"{{"id": "2db186c2", "kind": "interactive", "sessionId": "{OURS}", "state": "done"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "state": "done"}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done", "waitingFor": "input needed"}}"#),
            // A short id that is not this session's.
            format!(r#"{{"id": "ffffffff", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#),
            format!(r#"{{"kind": "background", "sessionId": "{OURS}", "state": "done"}}"#),
        ];
        for row in not_stopped {
            let registry = parse(&recorded(&row)).unwrap();
            assert_eq!(sight(Some(&registry), OURS), Sight::Unknown, "{row}");
        }
    }

    /// The second half of 8db39c8e: an entry that cannot be read as a row may
    /// be this session's, and may say the opposite of the row that can.
    #[test]
    fn an_entry_that_might_contradict_a_row_takes_its_word_away() {
        let stopped = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#);

        // The session's own id on a second entry whose fields are not what
        // they should be: the stopped row is no longer the whole story.
        for second in [
            format!(r#"{{"sessionId": "{OURS}", "pid": "38296", "status": "busy"}}"#),
            format!(r#"{{"sessionId": "{OURS}", "pid": 38296, "status": 7}}"#),
            format!(r#"{{"sessionId": "{OURS}", "state": ["working"]}}"#),
        ] {
            let registry = parse(&recorded(&format!("{stopped}, {second}"))).unwrap();
            assert_eq!(sight(Some(&registry), OURS), Sight::Unknown, "{second}");
            assert_eq!(row_of(&registry, OURS), None, "{second}");
        }

        // An entry that names no session could be anyone's, this one's included.
        for nameless in ["{}", r#"{"pid": 38296, "status": "busy"}"#, r#"{"sessionId": null, "pid": 1}"#, r#"{"sessionId": 5}"#, r#""text""#, "[]", "null"] {
            let registry = parse(&recorded(&format!("{stopped}, {nameless}"))).unwrap();
            assert_eq!(sight(Some(&registry), OURS), Sight::Unknown, "stopped row beside {nameless}");
            // And the session cannot be called gone while such an entry is there.
            let registry = parse(&recorded(nameless)).unwrap();
            assert_eq!(sight(Some(&registry), OURS), Sight::Unknown, "no row, beside {nameless}");
        }

        // A malformed entry that names ANOTHER session says nothing about this one.
        let other = r#"{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x", "status": 3}"#;
        let registry = parse(&recorded(&format!("{stopped}, {other}"))).unwrap();
        assert_eq!(sight(Some(&registry), OURS), Sight::NoProcess);
        assert_eq!(sight(Some(&registry), "aaaaaaaa-0000-0000-0000-000000000000"), Sight::Unknown);
        let registry = parse(&recorded(other)).unwrap();
        assert_eq!(sight(Some(&registry), OURS), Sight::Gone);

        // What is plainly seen stays seen: a live row beside an entry that
        // cannot be read is still shown as working. It grants nothing.
        let live = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": 38296, "state": "working", "status": "busy"}}"#);
        let registry = parse(&recorded(&format!("{live}, {{}}"))).unwrap();
        assert_eq!(sight(Some(&registry), OURS), Sight::Working);
    }

    #[test]
    fn what_cannot_be_read_is_unknown_and_what_is_not_there_is_gone() {
        // The command failed, or printed something else.
        assert_eq!(sight(None, OURS), Sight::Unknown);
        for text in ["", "not json", "{\"sessions\": []}", "[1, 2", "null", "\"[]\""] {
            assert!(parse(text).is_err(), "{text:?} was read as a registry");
        }
        let failed = [
            CliReply { ran: Ran::Finished { code: Some(1) }, stdout: "[]".into(), stderr: "error".into() },
            CliReply { ran: Ran::TimedOut, stdout: "[]".into(), stderr: String::new() },
            CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "no such program".into() },
            CliReply { ran: Ran::Finished { code: Some(0) }, stdout: "Starting…".into(), stderr: String::new() },
        ];
        for reply in failed {
            assert_eq!(sight(read(&reply).as_ref(), OURS), Sight::Unknown, "{reply:?}");
        }

        // Read whole, and the session is not in it.
        let empty = CliReply { ran: Ran::Finished { code: Some(0) }, stdout: "[]\n".into(), stderr: String::new() };
        assert_eq!(sight(read(&empty).as_ref(), OURS), Sight::Gone);
        let others = parse(&recorded(r#"{"id": "aaaaaaaa", "sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": 1, "status": "busy"}"#)).unwrap();
        assert_eq!(sight(Some(&others), OURS), Sight::Gone);

        // An entry that names no session might be ours: unknown, not gone.
        for odd in [r#""a string""#, r#"{"sessionId": 5}"#, "[]"] {
            let registry = parse(&recorded(odd)).unwrap();
            assert_eq!((registry.rows.len(), registry.unreadable()), (3, 1), "{odd}");
            assert_eq!(sight(Some(&registry), OURS), Sight::Unknown, "{odd}");
            // A session that IS among the readable rows is still seen.
            assert_eq!(sight(Some(&registry), "05f075dc-48a8-42fa-b1fe-4c40d2ec2cca"), Sight::Waiting("input needed".into()));
        }
        // One that names another session is that session's problem only.
        let registry = parse(&recorded(r#"{"pid": "38296", "sessionId": "x"}"#)).unwrap();
        assert_eq!((registry.rows.len(), registry.unreadable(), registry.garbled.as_slice()), (3, 1, ["x".to_string()].as_slice()));
        assert_eq!(sight(Some(&registry), OURS), Sight::Gone);
        assert_eq!(sight(Some(&registry), "x"), Sight::Unknown);

        // Two rows for one session id: which is it?
        let twice = format!(r#"{{"sessionId": "{OURS}", "pid": 1, "status": "busy"}}, {{"sessionId": "{OURS}", "state": "done"}}"#);
        let registry = parse(&recorded(&twice)).unwrap();
        assert_eq!(sight(Some(&registry), OURS), Sight::Unknown);
        assert_eq!(row_of(&registry, OURS), None);
    }

    #[test]
    fn fields_the_reader_does_not_know_are_ignored() {
        let registry = parse(r#"[{"id": "2db186c2", "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "pid": 7, "status": "busy", "state": "working", "somethingNew": {"nested": [1, 2]}, "model": "x"}]"#).unwrap();
        assert_eq!((registry.rows.len(), registry.unreadable()), (1, 0));
        assert_eq!(sight(Some(&registry), OURS), Sight::Working);
        let row = row_of(&registry, OURS).unwrap();
        assert_eq!((row.id.as_deref(), row.pid, row.started_at), (Some("2db186c2"), Some(7), None));
    }

    #[test]
    fn a_run_is_found_by_its_name_and_its_copies_by_the_same_name() {
        let ours = format!(
            r#"{{"id": "2db186c2", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "{OURS}", "pid": 5, "status": "busy"}},
               {{"id": "c93875f1", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "c93875f1-e91b-4476-a419-b57c595bd69a", "pid": 6, "status": "waiting", "waitingFor": "input needed"}},
               {{"id": "0a0a0a0a", "name": "bhq-pilot-t1-r1-a1b2"}},
               {{"id": "1b1b1b1b", "name": "bhq-pilot-t1-r1-a1b2x", "sessionId": "1b1b1b1b-0000-0000-0000-000000000000"}}"#
        );
        let registry = parse(&recorded(&ours)).unwrap();
        let name = "bhq-pilot-t1-r1-a1b2";
        assert_eq!(named(&registry, name).len(), 3);
        let copies: Vec<Option<&str>> = copies_of(&registry, name, OURS).into_iter().map(|row| row.id.as_deref()).collect();
        assert_eq!(copies, [Some("c93875f1"), Some("0a0a0a0a")], "every row with the run's name that is not the run");
        assert_eq!(by_short_id(&registry, "c93875f1").and_then(|row| row.session_id.as_deref()), Some("c93875f1-e91b-4476-a419-b57c595bd69a"));
        assert_eq!(by_short_id(&registry, "ffffffff"), None);
        assert_eq!(row_of(&registry, OURS).and_then(|row| row.id.as_deref()), Some("2db186c2"));
        assert!(named(&registry, "").is_empty() && copies_of(&registry, "", OURS).is_empty(), "an empty name names nothing");
    }

    #[tokio::test]
    async fn every_sight_has_a_word_the_database_accepts() {
        let db = crate::native::db::NativeDb::memory().await.unwrap();
        sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('p', 1, 'f', 't', 'idea', 'now', 'now')")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO runs (task_id, name_tag) VALUES (1, 'bhq-p-t1-r1-0000')").execute(db.pool()).await.unwrap();
        for seen in [Sight::Working, Sight::Idle, Sight::Waiting("input needed".into()), Sight::NoProcess, Sight::Gone, Sight::Unknown] {
            sqlx::query("UPDATE runs SET sight = ?, waiting_for = ? WHERE id = 1")
                .bind(seen.as_str())
                .bind(seen.waiting_for())
                .execute(db.pool())
                .await
                .unwrap_or_else(|e| panic!("{seen:?}: {e}"));
        }
        assert!(Sight::Working.is_alive() && Sight::Idle.is_alive() && Sight::Waiting(String::new()).is_alive());
        assert!(!Sight::NoProcess.is_alive() && !Sight::Gone.is_alive() && !Sight::Unknown.is_alive());
    }
}
