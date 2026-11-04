//! A session meeting's state and transcript on disk:
//! `<data_dir>/.local/meetings/<session_id>/{state.json,transcript.jsonl}`.
//!
//! **Files, not tables, while the meeting is a branch prototype.** The
//! migrator refuses a database that has applied a migration its own build does
//! not carry (`ignore_missing` is false), so a branch migration applied to the
//! user's real data dir would stop main's binary from booting. main ignores
//! these files; a return to main drops the meeting feature and its hold, and
//! nothing else.
//!
//! **Unknown state is held, never released.** A present file that cannot be
//! read or parsed seeds the work hold as ON ([`HoldSeed::Unreadable`]): the
//! user chose that only Resume work releases a hold, and an unreadable record
//! cannot prove there is none. A MISSING file is the ordinary "no meeting yet".
//!
//! One writer: the session's meeting owner in [`super::MeetingRegistry`]
//! serializes every mutation and writes through here before it reports one.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The `version` this build writes and reads.
pub const STATE_VERSION: u32 = 1;

/// Whether the session's work is held for a meeting, since when, and by whom.
/// `active` is REQUIRED on read (no serde default): a present record that does
/// not say whether work is held is evidence of nothing, so it is Unreadable —
/// held — rather than a silent release (EYES-2 baad56d3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldState {
    pub active: bool,
    /// RFC 3339 UTC, set when the hold turned on.
    #[serde(default)]
    pub since: Option<String>,
    /// Who turned it on: `user` from the dialog (the only producer today).
    #[serde(default)]
    pub by: Option<String>,
}

/// The persisted record of one session's meeting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingState {
    pub version: u32,
    /// The Codex model row the researcher last ran on (the dialog's pick).
    #[serde(default)]
    pub model_id: Option<String>,
    /// How many meetings have started; the next Start is `meeting_no + 1`.
    #[serde(default)]
    pub meeting_no: u64,
    /// When the latest meeting started (RFC 3339 UTC).
    #[serde(default)]
    pub last_started_at: Option<String>,
    /// Required on read, like `HoldState::active`: the writer always emits it.
    pub hold: HoldState,
}

impl MeetingState {
    pub fn fresh() -> Self {
        Self { version: STATE_VERSION, ..Self::default() }
    }
}

/// What reading the state file found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No file: no meeting has run in this session.
    Missing,
    Valid(MeetingState),
    /// A file exists but cannot be read or parsed; the reason, for the banner.
    Unreadable(String),
}

/// The work hold as the ring and the activity tracker seed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldSeed {
    NotHeld,
    Held,
    /// Held because the state could not be read (fail closed).
    Unreadable(String),
}

impl HoldSeed {
    pub fn held(&self) -> bool {
        !matches!(self, HoldSeed::NotHeld)
    }
}

/// `<data_dir>/.local/meetings/<session_id>`. The id becomes a path segment,
/// so anything but `[A-Za-z0-9_-]` is refused rather than escaped.
pub fn meeting_dir(data_dir: &Path, session_id: &str) -> Result<PathBuf> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("not a session id: {session_id:?}");
    }
    Ok(data_dir.join(".local").join("meetings").join(session_id))
}

pub fn state_path(data_dir: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(meeting_dir(data_dir, session_id)?.join("state.json"))
}

pub fn transcript_path(data_dir: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(meeting_dir(data_dir, session_id)?.join("transcript.jsonl"))
}

/// Read the state file. Never errors: a failure IS the `Unreadable` answer.
pub fn load(data_dir: &Path, session_id: &str) -> Loaded {
    let path = match state_path(data_dir, session_id) {
        Ok(p) => p,
        Err(e) => return Loaded::Unreadable(format!("{e:#}")),
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
        Err(e) => return Loaded::Unreadable(format!("reading {}: {e}", path.display())),
    };
    match serde_json::from_slice::<MeetingState>(&bytes) {
        Ok(state) if state.version == STATE_VERSION => Loaded::Valid(state),
        Ok(state) => Loaded::Unreadable(format!(
            "{} has version {}, this build reads {STATE_VERSION}",
            path.display(),
            state.version
        )),
        Err(e) => Loaded::Unreadable(format!("parsing {}: {e}", path.display())),
    }
}

/// The hold the ring and the tracker start from.
pub fn hold_seed(data_dir: &Path, session_id: &str) -> HoldSeed {
    match load(data_dir, session_id) {
        Loaded::Missing => HoldSeed::NotHeld,
        Loaded::Valid(state) if state.hold.active => HoldSeed::Held,
        Loaded::Valid(_) => HoldSeed::NotHeld,
        Loaded::Unreadable(why) => HoldSeed::Unreadable(why),
    }
}

/// Replace the state atomically: write a temp file in the same directory,
/// fsync it, rename it over `state.json`, fsync the directory. A reader sees
/// the old bytes or the new ones, never a torn file.
pub fn save(data_dir: &Path, session_id: &str, state: &MeetingState) -> Result<()> {
    let dir = meeting_dir(data_dir, session_id)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("state.json");
    let tmp = dir.join(format!(".state.json.{}.tmp", std::process::id()));
    let body = serde_json::to_vec_pretty(state)?;
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(&body)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// The `source` of the row that records the user's Stop (slice 1b D1). Only
/// `MeetingRegistry::stop_talking` writes it — the pump writes `speech`,
/// `tool` and `host` rows — and the replay uses its presence, never its text
/// (EYES-2 5825c0f7).
pub const STOP_SOURCE: &str = "stop";

/// One line of a meeting transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct TranscriptRow {
    pub meeting_no: u64,
    pub run_id: u64,
    /// `user` | `assistant` | `check` | `system`.
    pub role: String,
    /// `speech` | `typed` | `tool` | `host` | `stop`.
    pub source: String,
    pub text: String,
    #[serde(default)]
    pub item_id: Option<String>,
    /// The voice connection a spoken or typed row belongs to; null for the
    /// researcher's rows and rows saved before connections were numbered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conn: Option<u64>,
    pub at: String,
    /// The researcher's Codex turn a check, research or briefing row belongs
    /// to (slice 1b I): the dialog groups a turn's checks with its answer by
    /// this, never by adjacency. Absent on rows saved before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// How long that research turn ran before its answer, in milliseconds
    /// (research and briefing rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

impl TranscriptRow {
    /// The host's record of a Stop on this row's voice connection.
    pub fn is_stop(&self) -> bool {
        self.role == "system" && self.source == STOP_SOURCE
    }
}

/// Append one row (the caller has already redacted `text`). `O_APPEND` keeps
/// each line whole; the session's owner is the only writer.
pub fn append_transcript(data_dir: &Path, session_id: &str, row: &TranscriptRow) -> Result<()> {
    let dir = meeting_dir(data_dir, session_id)?;
    std::fs::create_dir_all(&dir)?;
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("transcript.jsonl"))?;
    f.write_all(&line)?;
    Ok(())
}

/// The newest `limit` rows, oldest first. Lines that do not parse are skipped
/// and counted, never fatal: the transcript is a record, not state.
pub fn read_transcript(data_dir: &Path, session_id: &str, limit: usize) -> Result<(Vec<TranscriptRow>, usize)> {
    let path = transcript_path(data_dir, session_id)?;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut rows = Vec::new();
    let mut skipped = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<TranscriptRow>(line) {
            Ok(r) => rows.push(r),
            Err(_) => skipped += 1,
        }
    }
    let start = rows.len().saturating_sub(limit);
    Ok((rows.split_off(start), skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_no_hold_and_a_saved_hold_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path(), "s-1"), Loaded::Missing);
        assert_eq!(hold_seed(dir.path(), "s-1"), HoldSeed::NotHeld);
        let mut state = MeetingState::fresh();
        state.hold = HoldState { active: true, since: Some("2026-11-01T00:00:00Z".into()), by: Some("user".into()) };
        save(dir.path(), "s-1", &state).unwrap();
        assert_eq!(load(dir.path(), "s-1"), Loaded::Valid(state.clone()));
        assert_eq!(hold_seed(dir.path(), "s-1"), HoldSeed::Held);
        state.hold.active = false;
        save(dir.path(), "s-1", &state).unwrap();
        assert_eq!(hold_seed(dir.path(), "s-1"), HoldSeed::NotHeld);
        // No temp file is left beside the state.
        let names: Vec<_> = std::fs::read_dir(meeting_dir(dir.path(), "s-1").unwrap()).unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, vec!["state.json"]);
    }

    /// Unknown state fails CLOSED: a corrupt, wrong-version or unreadable file
    /// seeds the hold as ON with the reason (EYES-1 89c5ce83).
    #[test]
    fn an_unreadable_or_corrupt_state_seeds_the_hold_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path(), "s-2").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(matches!(load(dir.path(), "s-2"), Loaded::Unreadable(_)));
        let seed = hold_seed(dir.path(), "s-2");
        assert!(seed.held(), "corrupt state must hold: {seed:?}");
        std::fs::write(&path, br#"{"version":99,"meeting_no":1,"hold":{"active":false}}"#).unwrap();
        assert!(matches!(hold_seed(dir.path(), "s-2"), HoldSeed::Unreadable(why) if why.contains("version 99")));
        // A present record that does not say whether work is held is not a
        // release (EYES-2 baad56d3): a missing hold, a missing `active` and a
        // wrong-typed hold all hold.
        for partial in [r#"{"version":1}"#, r#"{"version":1,"hold":{}}"#, r#"{"version":1,"hold":{"since":null}}"#,
                        r#"{"version":1,"hold":true}"#, r#"{"version":1,"hold":{"active":"no"}}"#] {
            std::fs::write(&path, partial).unwrap();
            assert!(matches!(hold_seed(dir.path(), "s-2"), HoldSeed::Unreadable(_)), "{partial}");
        }
        std::fs::write(&path, br#"{"version":1,"hold":{"active":false}}"#).unwrap();
        assert_eq!(hold_seed(dir.path(), "s-2"), HoldSeed::NotHeld, "a complete record that says not held is not held");
        // A directory where the file should be is unreadable, not missing.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(hold_seed(dir.path(), "s-2").held());
    }

    #[test]
    fn a_session_id_cannot_escape_the_meetings_dir() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", "..", "../x", "a/b", "s 1", "s-1\0"] {
            assert!(meeting_dir(dir.path(), bad).is_err(), "{bad:?}");
            assert!(load(dir.path(), bad) != Loaded::Missing, "{bad:?} must not read as an ordinary missing file");
        }
        assert!(meeting_dir(dir.path(), "s-fcf14763").is_ok());
    }

    #[test]
    fn the_transcript_appends_and_reads_back_the_newest_rows() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_transcript(dir.path(), "s-3", 10).unwrap(), (Vec::new(), 0));
        for i in 0..5u64 {
            let row = TranscriptRow { turn: None, ms: None, meeting_no: 1, run_id: 1, role: "user".into(), source: "speech".into(),
                text: format!("line {i}"), item_id: None, conn: None, at: "2026-11-01T00:00:00Z".into() };
            append_transcript(dir.path(), "s-3", &row).unwrap();
        }
        std::fs::OpenOptions::new().append(true).open(transcript_path(dir.path(), "s-3").unwrap()).unwrap()
            .write_all(b"garbage\n").unwrap();
        let (rows, skipped) = read_transcript(dir.path(), "s-3", 2).unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), vec!["line 3", "line 4"]);
    }
}
