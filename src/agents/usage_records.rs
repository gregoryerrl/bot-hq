//! Last-call usage and account limit observations from provider session records.

use super::{events, helper_reads::RepoReads, runtime::Runtime};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const ENTRIES: usize = 4096;
const BLOCK: usize = 64 * 1024;
const FILE_BYTES: usize = 1024 * 1024;
const METER_FILES: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Issue {
    Missing,
    Unreadable,
    Malformed,
    NotReported,
    InvalidId,
    Ambiguous,
    ScanLimit,
    TailLimit,
    TimedOut,
    Unsupported,
}

impl Issue {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
            Self::Malformed => "malformed",
            Self::NotReported => "not_reported",
            Self::InvalidId => "invalid_id",
            Self::Ambiguous => "ambiguous",
            Self::ScanLimit => "scan_limit",
            Self::TailLimit => "tail_limit",
            Self::TimedOut => "timed_out",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Observation<T> {
    pub at: DateTime<Utc>,
    pub value: T,
    pub warning: Option<&'static str>,
}

type Observed<T> = Result<Observation<T>, Issue>;

#[derive(Clone, Debug)]
pub struct Call {
    pub used_tokens: u64,
    pub model: Option<String>,
    pub window: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Meter {
    pub coverage_warning: Option<&'static str>,
    pub windows: Vec<Window>,
    pub rate_limit_reached_type: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Window {
    pub slot: &'static str,
    pub window_minutes: u64,
    pub used_percent: f64,
    pub resets_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct RecordReads {
    pub calls: HashMap<String, Observed<Call>>,
    pub meter: Observed<Meter>,
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && uuid::Uuid::try_parse(id)
            .is_ok_and(|v| v.hyphenated().to_string().eq_ignore_ascii_case(id))
}

struct Candidate {
    id: String,
    path: PathBuf,
    changed: Option<SystemTime>,
}

struct Index {
    fs: RepoReads,
    left: usize,
    incomplete: bool,
    files: Vec<Candidate>,
}

impl Index {
    fn children(&mut self, dir: &Path) -> Result<Vec<PathBuf>, Issue> {
        if self.left == 0 {
            self.incomplete = true;
            return Ok(vec![]);
        }
        let mut entries = self
            .fs
            .entries_up_to(dir, self.left)
            .map_err(|_| Issue::Unreadable)?;
        if entries.len() > self.left {
            // Enumeration order is unspecified. A subset of this directory
            // cannot establish the newest file or a unique thread.
            self.incomplete = true;
            self.left = 0;
            return Ok(vec![]);
        }
        self.left -= entries.len();
        entries.reverse(); // entries_up_to sorts; visit newer partitions first.
        Ok(entries)
    }

    fn add(&mut self, id: &str, path: PathBuf) {
        let changed = match self.fs.seekable_file(&path) {
            Ok(Some(f)) => f.metadata().and_then(|m| m.modified()).ok(),
            Ok(None) => return,
            Err(_) => None,
        };
        self.files.push(Candidate {
            id: id.into(),
            path,
            changed,
        });
    }

    fn codex(&mut self, dir: &Path, depth: usize) -> Result<(), Issue> {
        for path in self.children(dir)? {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if depth < 3 {
                let len = if depth == 0 { 4 } else { 2 };
                if name.len() == len && name.bytes().all(|b| b.is_ascii_digit()) {
                    self.codex(&path, depth + 1)?;
                }
            } else if let Some(stem) = name
                .strip_prefix("rollout-")
                .and_then(|s| s.strip_suffix(".jsonl"))
            {
                if let Some(id) = stem.get(stem.len().saturating_sub(36)..) {
                    if uuid(id) && stem.strip_suffix(id).is_some_and(|s| s.ends_with('-')) {
                        self.add(id, path.clone());
                    }
                }
            }
        }
        Ok(())
    }

    fn claude(
        &mut self,
        root: &Path,
        ids: &[String],
        cwd: &HashMap<String, PathBuf>,
    ) -> Result<(), Issue> {
        let mut missing = Vec::new();
        for id in ids.iter().filter(|s| uuid(s)) {
            let before = self.files.len();
            if let Some(path) = cwd.get(id).and_then(|p| p.to_str()) {
                let slug: String = path
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                if !slug.is_empty() && slug.len() <= 255 {
                    self.add(
                        id,
                        Path::new("projects").join(slug).join(format!("{id}.jsonl")),
                    );
                }
            }
            if self.files.len() == before {
                missing.push(id);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        for project in self.children(Path::new("projects"))? {
            // Ignore ordinary entries beside the project directories. The
            // subsequent file open pins every component again.
            match std::fs::symlink_metadata(root.join(&project)) {
                Ok(m) if !m.is_dir() => continue,
                Err(_) => return Err(Issue::Unreadable),
                _ => (),
            }
            for id in &missing {
                self.add(id, project.join(format!("{id}.jsonl")));
            }
        }
        Ok(())
    }
}

/// One index and at most one tail read per selected file. `remaining` is
/// shared by every account in the controller's request.
pub fn read_home(
    root: &Path,
    runtime: Runtime,
    ids: &[String],
    cwd: &HashMap<String, PathBuf>,
    remaining: &mut usize,
) -> Result<RecordReads, Issue> {
    if !cfg!(unix) {
        return Err(Issue::Unsupported);
    }
    let source = if runtime == Runtime::Codex {
        "sessions"
    } else {
        "projects"
    };
    match std::fs::symlink_metadata(root.join(source)) {
        Ok(m) if m.is_dir() => (),
        Ok(_) => return Err(Issue::Unreadable),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Issue::Missing),
        Err(_) => return Err(Issue::Unreadable),
    }
    let mut index = Index {
        fs: RepoReads::new(root).map_err(|_| Issue::Unreadable)?,
        left: ENTRIES,
        incomplete: false,
        files: vec![],
    };
    match runtime {
        Runtime::Codex => index.codex(Path::new(source), 0)?,
        Runtime::ClaudeCode => index.claude(root, ids, cwd)?,
    }
    index
        .files
        .sort_by(|a, b| b.changed.cmp(&a.changed).then_with(|| a.path.cmp(&b.path)));
    let mut calls = HashMap::new();
    let mut wanted = HashSet::new();
    for id in ids {
        let matches = index.files.iter().filter(|f| f.id == *id).count();
        let issue = if !uuid(id) {
            Issue::InvalidId
        } else if index.incomplete && (matches == 0 || runtime == Runtime::Codex) {
            Issue::ScanLimit
        } else if matches > 1 {
            Issue::Ambiguous
        } else if matches == 0 {
            Issue::Missing
        } else {
            wanted.insert(id.as_str());
            Issue::NotReported
        };
        calls.insert(id.clone(), Err(issue));
    }
    let mut latest: Option<Observation<Meter>> = None;
    let mut meter_problem = None;
    for (pos, item) in index.files.iter().enumerate() {
        let call = wanted.contains(item.id.as_str());
        let meter = runtime == Runtime::Codex && pos < METER_FILES;
        if !meter && !call {
            continue;
        }
        let mut found = Found::default();
        let status = index
            .fs
            .seekable_file(&item.path)
            .map_err(|_| Issue::Unreadable)
            .and_then(|f| f.ok_or(Issue::Missing))
            .and_then(|mut f| {
                tail(&mut f, remaining, |line| {
                    found.consume(line, runtime, &item.id, call, meter)?;
                    Ok((!call || found.call.is_some()) && (!meter || found.meter.is_some()))
                })
            });
        let missing = status.err().unwrap_or(Issue::NotReported);
        if call {
            let mut result = found.call.unwrap_or(Err(missing));
            if let Ok(call) = &mut result {
                if index.incomplete {
                    call.warning = Some("scan_limit");
                }
            }
            calls.insert(item.id.clone(), result);
        }
        if meter {
            match found.meter.unwrap_or(Err(missing)) {
                Ok(m) if latest.as_ref().is_none_or(|last| m.at > last.at) => latest = Some(m),
                Err(e) if e != Issue::NotReported => meter_problem = Some(e),
                _ => (),
            }
        }
    }
    if index.incomplete || index.files.iter().any(|f| f.changed.is_none()) {
        meter_problem = Some(if index.incomplete {
            Issue::ScanLimit
        } else {
            Issue::Unreadable
        });
    }
    if let Some(next) = index.files.get(METER_FILES) {
        if latest.as_ref().is_none_or(|m| {
            next.changed
                .is_none_or(|t| DateTime::<Utc>::from(t) >= m.at)
        }) {
            meter_problem.get_or_insert(Issue::ScanLimit);
        }
    }
    let meter = match latest {
        Some(mut m) => {
            if let Some(e) = meter_problem {
                m.value.coverage_warning = Some(e.reason());
            }
            Ok(m)
        }
        None => Err(meter_problem.unwrap_or(Issue::NotReported)),
    };
    Ok(RecordReads { calls, meter })
}

/// Visit complete newline-terminated records newest first. Each byte read
/// from disk counts once, even when a record spans several blocks.
fn tail(
    file: &mut File,
    remaining: &mut usize,
    mut visit: impl FnMut(&[u8]) -> Result<bool, Issue>,
) -> Result<(), Issue> {
    let len = file.metadata().map_err(|_| Issue::Unreadable)?.len();
    let size = len.min(FILE_BYTES.min(*remaining) as u64) as usize;
    let start = len - size as u64;
    let mut buf = vec![0; size];
    let mut end = size;
    let mut delimiter = None;
    while end != 0 {
        let lo = end.saturating_sub(BLOCK);
        *remaining -= end - lo;
        file.seek(SeekFrom::Start(start + lo as u64))
            .and_then(|_| file.read_exact(&mut buf[lo..end]))
            .map_err(|_| Issue::Unreadable)?;
        for i in (lo..end).rev().filter(|&i| buf[i] == b'\n') {
            if let Some(right) = delimiter {
                if visit(&buf[i + 1..right])? {
                    return Ok(());
                }
            }
            delimiter = Some(i);
        }
        end = lo;
    }
    if start != 0 {
        return Err(Issue::TailLimit);
    }
    if let Some(end) = delimiter {
        visit(&buf[..end])?;
    }
    Ok(())
}

#[derive(Default)]
struct Found {
    call: Option<Observed<Call>>,
    meter: Option<Observed<Meter>>,
}

// Deserialize only telemetry fields. Content, commands and tool results
// pass through serde's ignored-field visitor and are never retained.
#[derive(Deserialize)]
struct CodexRow {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<DateTime<Utc>>,
    payload: Option<CodexPayload>,
}
#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    info: Option<Value>,
    rate_limits: Option<Value>,
}
#[derive(Deserialize)]
struct ClaudeRow {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "sessionId")]
    session: Option<String>,
    timestamp: Option<DateTime<Utc>>,
    #[serde(rename = "isApiErrorMessage", default)]
    api_error: bool,
    #[serde(rename = "isSidechain", default)]
    sidechain: bool,
    message: Option<ClaudeMessage>,
}
#[derive(Deserialize)]
struct ClaudeMessage {
    model: Option<String>,
    usage: Option<Value>,
}

impl Found {
    fn consume(
        &mut self,
        line: &[u8],
        runtime: Runtime,
        id: &str,
        call: bool,
        meter: bool,
    ) -> Result<(), Issue> {
        let text = std::str::from_utf8(line).map_err(|_| Issue::Malformed)?;
        match runtime {
            Runtime::Codex if text.contains("\"token_count\"") => {
                let row: CodexRow = serde_json::from_str(text).map_err(|_| Issue::Malformed)?;
                let Some(payload) = row.payload.filter(|p| {
                    row.kind == "event_msg" && p.kind.as_deref() == Some("token_count")
                }) else {
                    return Ok(());
                };
                if !(call && self.call.is_none() && payload.info.is_some()
                    || meter && self.meter.is_none() && payload.rate_limits.is_some())
                {
                    return Ok(());
                }
                let at = row.timestamp.ok_or(Issue::Malformed)?;
                if call && self.call.is_none() {
                    if let Some(info) = payload.info {
                        self.call = Some(
                            info.pointer("/last_token_usage/input_tokens")
                                .and_then(Value::as_u64)
                                .map(|used_tokens| Observation {
                                    at,
                                    warning: None,
                                    value: Call {
                                        used_tokens,
                                        model: None,
                                        window: info["model_context_window"]
                                            .as_u64()
                                            .filter(|v| *v > 0),
                                    },
                                })
                                .ok_or(Issue::Malformed),
                        );
                    }
                }
                if meter && self.meter.is_none() {
                    if let Some(limits) = payload.rate_limits {
                        self.meter = Some(read_limits(at, &limits));
                    }
                }
            }
            Runtime::ClaudeCode if call && self.call.is_none() && text.contains("\"usage\"") => {
                let row: ClaudeRow = serde_json::from_str(text).map_err(|_| Issue::Malformed)?;
                if row.kind != "assistant"
                    || row.session.as_deref() != Some(id)
                    || row.api_error
                    || row.sidechain
                {
                    return Ok(());
                }
                let Some(msg) = row
                    .message
                    .filter(|m| m.model.as_deref() != Some(events::SYNTHETIC_MODEL))
                else {
                    return Ok(());
                };
                if let Some(usage) = msg.usage {
                    let fields = [
                        "input_tokens",
                        "cache_read_input_tokens",
                        "cache_creation_input_tokens",
                    ];
                    if fields
                        .iter()
                        .filter_map(|k| usage.get(k))
                        .any(|v| !v.is_u64())
                    {
                        return Err(Issue::Malformed);
                    }
                    let used_tokens = events::used_tokens_of(&usage).ok_or(Issue::Malformed)?;
                    self.call = Some(Ok(Observation {
                        at: row.timestamp.ok_or(Issue::Malformed)?,
                        warning: None,
                        value: Call {
                            used_tokens,
                            model: msg.model,
                            window: None,
                        },
                    }));
                }
            }
            _ => (),
        }
        Ok(())
    }
}

fn read_limits(at: DateTime<Utc>, limits: &Value) -> Observed<Meter> {
    let mut windows = vec![];
    let mut warning = None;
    for slot in ["primary", "secondary"] {
        let row = &limits[slot];
        if row.is_null() {
            continue;
        }
        let fields = (
            row["window_minutes"].as_u64().filter(|n| *n > 0),
            row["used_percent"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0),
            row["resets_at"]
                .as_i64()
                .and_then(|t| DateTime::from_timestamp(t, 0)),
        );
        if let (Some(window_minutes), Some(used_percent), Some(resets_at)) = fields {
            if used_percent > 100.0 {
                warning.get_or_insert("above_100_percent");
            }
            windows.push(Window {
                slot,
                window_minutes,
                used_percent,
                resets_at,
            });
        } else {
            warning = Some("malformed");
        }
    }
    if windows.is_empty() {
        return Err(if warning.is_some() {
            Issue::Malformed
        } else {
            Issue::NotReported
        });
    }
    if !windows.iter().any(|w| w.window_minutes == 10080) {
        warning.get_or_insert("weekly_not_reported");
    }
    let rate_limit_reached_type = limits["rate_limit_reached_type"].as_str().map(|s| match s {
        s if !s.is_empty()
            && s.len() <= 40
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') =>
        {
            s.to_owned()
        }
        _ => "other".into(),
    });
    Ok(Observation {
        at,
        warning,
        value: Meter {
            coverage_warning: None,
            windows,
            rate_limit_reached_type,
        },
    })
}

#[cfg(all(test, unix))]
mod tests;
