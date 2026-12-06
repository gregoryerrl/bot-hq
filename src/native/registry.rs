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
//! - **What is not known is said with why.** Beside `Unknown`,
//!   [`sight_and_why`] names what is missing ([`Unclear`]): the list could
//!   not be read, the session's own row shows neither a live process nor the
//!   stopped row, or which entry is the session's cannot be told. The
//!   reason is given by the same judgment as the sight, never beside it.
//! - **The retired row is named.** Claude Code's service retires a worker
//!   that sat at a prompt for about an hour and leaves its row `blocked`,
//!   with no process id and no status (2.1.330, 2.1.331; its own log says
//!   `bg retire <short>: idle-prompt`). That row is still not "no process":
//!   nothing is woken from it. But it is told apart from every other row
//!   that does not say ([`Unclear::Retired`], [`retired`]), because there is
//!   something to do about it that needs no guess: `claude stop` on a
//!   session with no process only marks its row stopped, and on one that is
//!   alive at a prompt it ends the process and keeps the conversation
//!   (`Runner::settle_retired`).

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

/// Session lists by config folder (`None`: Claude Code's default folder),
/// each read on its own and kept apart. A run's session is listed under its
/// own folder and no other, so a folder's list is evidence about that
/// folder's sessions alone: a reader reads the folders it needs and no more
/// (`runner::Runner::listed_in`, `listed_for`), and one folder that cannot
/// be read, or is slow to answer, leaves the others' lists as they were.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Lists {
    /// Each folder asked for, once, with its list, or `None` when it could not be read.
    lists: Vec<(Option<String>, Option<Registry>)>,
}

impl Lists {
    /// The lists of `folders`, each folder once, read at once.
    pub(crate) async fn of(cli: &dyn crate::native::claude_cli::ClaudeCli, folders: impl IntoIterator<Item = Option<String>>) -> Self {
        let mut asked: Vec<Option<String>> = Vec::new();
        for folder in folders {
            if !asked.contains(&folder) {
                asked.push(folder);
            }
        }
        let reads = asked.into_iter().map(|folder| async move {
            let list = read(&cli.agents(folder.as_deref()).await);
            (folder, list)
        });
        Self { lists: futures::future::join_all(reads).await }
    }

    /// The lists of `folders` as [`Self::of`] reads them, where what each
    /// list that was read shows is what its folder held once every folder
    /// that did not answer had been given up on. A folder that does not
    /// answer holds the reading up to `claude`'s time limit, and what the
    /// others showed at its beginning may be that old by its end: a session
    /// may have been set going meanwhile, and a wake on the old showing would
    /// start a copy of it (EYES `6d6aa4f4`). So the folders that answered are
    /// read again, until a reading has every folder it asked answer; a folder
    /// that did not answer stays unread.
    pub(crate) async fn of_fresh(cli: &dyn crate::native::claude_cli::ClaudeCli, folders: impl IntoIterator<Item = Option<String>>) -> Self {
        let mut lists = Self::of(cli, folders).await;
        let mut given_up = !lists.complete();
        while given_up {
            let answered: Vec<Option<String>> = lists.lists.iter().filter(|(_, list)| list.is_some()).map(|(folder, _)| folder.clone()).collect();
            if answered.is_empty() {
                break;
            }
            let again = Self::of(cli, answered).await;
            given_up = !again.complete();
            for (folder, list) in again.lists {
                if let Some((_, kept)) = lists.lists.iter_mut().find(|(there, _)| *there == folder) {
                    *kept = list;
                }
            }
        }
        lists
    }

    /// What the watcher looks at: the default folder's list, each folder a run
    /// that has not ended uses, and each folder whose last run ended after
    /// `include_ended_since` (a worker can still come late there; what is seen
    /// there cannot affect a project's room). A folder whose list cannot be
    /// read is kept as one ([`Self::in_folder`]): what the others show is
    /// seen all the same (`f560e60a`). `None` only when the runs cannot be
    /// read.
    pub(crate) async fn read(db: &crate::native::db::NativeDb, cli: &dyn crate::native::claude_cli::ClaudeCli, include_ended_since: Option<&str>) -> Option<Self> {
        let folders: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT account_dir FROM runs
             WHERE account_dir IS NOT NULL AND runtime = 'claude_code' AND (ended_at IS NULL OR ended_at > ?)
             ORDER BY account_dir",
        ).bind(include_ended_since).fetch_all(db.pool()).await.ok()?;
        Some(Self::of(cli, std::iter::once(None).chain(folders.into_iter().map(Some))).await)
    }

    /// Whether every folder asked for was read.
    pub(crate) fn complete(&self) -> bool {
        self.lists.iter().all(|(_, list)| list.is_some())
    }

    /// The default folder's list alone: what a build before folders read.
    #[cfg(test)]
    pub(super) fn of_the_default(default: Registry) -> Self {
        Self { lists: vec![(None, Some(default))] }
    }

    /// The list of `folder` (`None`: the default folder), or `None` when that
    /// folder's list was not read: what it shows is then not known, as a list
    /// that could not be read is, never "nothing there".
    pub fn in_folder(&self, folder: Option<&str>) -> Option<&Registry> {
        self.lists.iter().find(|(there, _)| there.as_deref() == folder).and_then(|(_, list)| list.as_ref())
    }

    /// Every list that was read, with its folder.
    pub fn each(&self) -> impl Iterator<Item = (Option<&str>, &Registry)> {
        self.lists.iter().filter_map(|(folder, list)| Some((folder.as_deref(), list.as_ref()?)))
    }
}

/// What the run's own folder's list shows of its session: [`sight`] in the
/// list of `folder`, with a folder that was not read as a list that could
/// not be read.
pub(crate) fn sight_in(lists: Option<&Lists>, folder: Option<&str>, session_id: &str) -> Sight {
    sight(lists.and_then(|lists| lists.in_folder(folder)), session_id)
}

/// [`sight_and_why`] in the run's own folder's list.
pub(crate) fn sight_and_why_in(lists: Option<&Lists>, folder: Option<&str>, session_id: &str) -> (Sight, Option<Unclear>) {
    sight_and_why(lists.and_then(|lists| lists.in_folder(folder)), session_id)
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

/// Why the list does not say what a session is doing: what is missing for a
/// sight that is certain. It comes with [`Sight::Unknown`], and only with it
/// ([`sight_and_why`]).
///
/// Four kinds, told apart because what can be done differs: the list as a
/// whole could not be read (`Unread`); the session's own row was read, and
/// shows neither a live process nor the stopped row as recorded (`Row`);
/// that row is exactly the one Claude Code's service leaves of a worker it
/// retired at a prompt (`Retired`: see [`retired`]); or which entry is the
/// session's cannot be told (`Doubt`: an entry of it that could not be read,
/// entries that name no session, or several rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unclear {
    Unread,
    Row(String),
    Retired(String),
    Doubt(String),
}

impl Unclear {
    /// Its word: `registry_unreadable`, `row_unclear`, `session_retired` or
    /// `row_in_doubt`.
    pub fn code(&self) -> &'static str {
        match self {
            Unclear::Unread => "registry_unreadable",
            Unclear::Row(_) => "row_unclear",
            Unclear::Retired(_) => RETIRED,
            Unclear::Doubt(_) => "row_in_doubt",
        }
    }

    /// What is missing, in words.
    pub fn words(&self) -> String {
        match self {
            Unclear::Unread => "Claude Code's list of sessions could not be read".to_string(),
            Unclear::Row(words) | Unclear::Retired(words) | Unclear::Doubt(words) => words.clone(),
        }
    }

    /// As it is kept on a run (`runs.unknown_because`): the word, then the
    /// words, as a waiting message's reason is kept (`runs.waits_because`).
    pub fn stored(&self) -> String {
        format!("{}: {}", self.code(), self.words())
    }
}

/// The word of [`Unclear::Retired`], as it opens what is kept on a run
/// (`runs.unknown_because`).
pub const RETIRED: &str = "session_retired";

/// Whether the session's own row is the one Claude Code's service leaves of
/// a worker it retired: exactly one row for the session, read whole; a
/// background session; state `blocked`; no process id, no status and no
/// wait; under the session's own short id, which no other row carries; and
/// nothing in the list that cannot be read. Anything less is a row that does
/// not say, and nothing is done about it.
///
/// It says what the row looks like, not that the session has no process:
/// that is said only by the stopped row ([`Sight::NoProcess`]).
pub fn retired(registry: &Registry, session_id: &str) -> bool {
    if registry.unreadable() > 0 {
        return false;
    }
    let Some(row) = row_of(registry, session_id) else {
        return false;
    };
    let own_short = row.id.as_deref().is_some_and(|short| short.len() == 8 && session_id.starts_with(short) && by_short_id(registry, short).is_some());
    own_short && row.pid.is_none() && row.status.is_none() && row.waiting_for.is_none() && row.kind.as_deref() == Some("background") && row.state.as_deref() == Some("blocked")
}

/// A value the list shows, as it is named in words: on one line, and cut
/// where a value that long is no word of the list's own.
fn quoted(value: &str) -> String {
    const MOST: usize = 40;
    let one_line: String = value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    match one_line.char_indices().nth(MOST) {
        Some((end, _)) => format!("{}…", &one_line[..end]),
        None => one_line,
    }
}

/// Entries that name no session, counted in words.
fn nameless_entries(count: usize) -> String {
    if count == 1 {
        "an entry that names no session".to_string()
    } else {
        format!("{count} entries that name no session")
    }
}

/// Entries of the list that cannot be read as a session's row, counted in words.
fn unreadable_entries(registry: &Registry) -> String {
    match (registry.garbled.len(), registry.nameless) {
        (0, 1) => "an entry that names no session".to_string(),
        (1, 0) => "an entry that cannot be read as a row".to_string(),
        (garbled, 0) => format!("{garbled} entries that cannot be read as rows"),
        (0, nameless) => format!("{nameless} entries that name no session"),
        (garbled, nameless) => format!("{} entries that cannot be read as rows or name no session", garbled + nameless),
    }
}

/// What `words` says is missing of the session's own `row`, judged: the
/// row's own shape (`Row`) only while that row and its short id are the
/// session's beyond doubt. A short id that is not the session's, or none,
/// could name another session, and so could an entry of the list that cannot
/// be read: then which session the row and its short id stand for is in
/// doubt (`Doubt`), and the words say why. `short_said`: the words name a
/// short id that falls short already.
fn of_the_row(registry: &Registry, row: &AgentRow, session_id: &str, mut words: String, short_said: bool) -> Unclear {
    let own_short = row.id.as_deref().is_some_and(|short| short.len() == 8 && session_id.starts_with(short));
    if !own_short && !short_said {
        match row.id.as_deref() {
            Some(short) => words.push_str(&format!("; its short id `{}` is not this session's", quoted(short))),
            None => words.push_str("; it has no short id"),
        }
    }
    // Another session's row with the same short id: a command that takes the short id alone
    // could mean either.
    let shared = own_short && row.id.as_deref().is_some_and(|short| by_short_id(registry, short).is_none());
    if shared {
        words.push_str("; another session's row in the list has the same short id");
    }
    if registry.unreadable() > 0 {
        words.push_str(&format!("; and the list has {}, which could be this session's or share its short id", unreadable_entries(registry)));
    }
    if own_short && !shared && registry.unreadable() == 0 {
        Unclear::Row(words)
    } else {
        Unclear::Doubt(words)
    }
}

/// What `registry` shows of the session `session_id` (its full id). `None`
/// for a registry that could not be read.
pub fn sight(registry: Option<&Registry>, session_id: &str) -> Sight {
    sight_and_why(registry, session_id).0
}

/// [`sight`], and when that is `Unknown`, why ([`Unclear`]): one judgment,
/// so that the reason given is always the one the sight was decided by.
pub fn sight_and_why(registry: Option<&Registry>, session_id: &str) -> (Sight, Option<Unclear>) {
    match judge(registry, session_id) {
        Ok(sight) => (sight, None),
        Err(why) => (Sight::Unknown, Some(why)),
    }
}

/// What the list shows of the session for certain, or why it does not say.
fn judge(registry: Option<&Registry>, session_id: &str) -> Result<Sight, Unclear> {
    let Some(registry) = registry else {
        return Err(Unclear::Unread);
    };
    if session_id.is_empty() {
        return Err(Unclear::Doubt("the run has no session id to look for".into()));
    }
    if registry.garbled.iter().any(|id| id == session_id) {
        return Err(Unclear::Doubt("an entry of Claude Code's list for this session could not be read as a row".into()));
    }
    let own: Vec<&AgentRow> = rows_of(registry, session_id).collect();
    let row = match own.as_slice() {
        [row] => *row,
        // No row. It is gone only if no entry could be this session's.
        [] if registry.nameless == 0 => return Ok(Sight::Gone),
        [] => {
            let words = format!("Claude Code's list has no row for this session, but it has {}, which could be this session's", nameless_entries(registry.nameless));
            return Err(Unclear::Doubt(words));
        }
        several => return Err(Unclear::Doubt(format!("Claude Code's list has {} rows for this session", several.len()))),
    };
    if let Some(pid) = row.pid {
        // What is plainly seen is reported even beside entries that cannot be
        // read. It grants nothing: only "no process" lets a session be woken.
        return match (pid > 0, row.status.as_deref()) {
            (true, Some("busy")) => Ok(Sight::Working),
            (true, Some("idle")) => Ok(Sight::Idle),
            (true, Some("waiting")) => Ok(Sight::Waiting(row.waiting_for.clone().unwrap_or_default())),
            (false, _) => Err(of_the_row(registry, row, session_id, format!("Claude Code's list shows this session's row with a process id that names no process ({pid})"), false)),
            (true, Some(status)) => {
                let words = format!("Claude Code's list shows this session's row with a process id and a status bot-hq does not know (`{}`)", quoted(status));
                Err(of_the_row(registry, row, session_id, words, false))
            }
            (true, None) => Err(of_the_row(registry, row, session_id, "Claude Code's list shows this session's row with a process id and no status".into(), false)),
        };
    }
    // No process id. That alone says nothing: the row must be the stopped row
    // as it was recorded, and no other entry may be about this session.
    if retired(registry, session_id) {
        let words = "Claude Code's list shows this session's row as `blocked` with no process id and no status: the row its service leaves of a session it retired after about an hour at a prompt. \
                     That row does not say the session has no process, so nothing is woken from it; `claude stop` settles it either way, and keeps the conversation and the worktree";
        return Err(Unclear::Retired(words.to_string()));
    }
    let mut short_of = Vec::new();
    match row.kind.as_deref() {
        Some("background") => {}
        Some(kind) => short_of.push(format!("it is listed as `{}`, not as a background session", quoted(kind))),
        None => short_of.push("it is not listed as a background session".to_string()),
    }
    match row.state.as_deref() {
        Some("done" | "stopped") => {}
        Some(state) => short_of.push(format!("its state is `{}`, not `done` or `stopped`", quoted(state))),
        None => short_of.push("it has no state".to_string()),
    }
    if let Some(status) = row.status.as_deref() {
        short_of.push(format!("it has a status (`{}`)", quoted(status)));
    }
    if let Some(waits) = row.waiting_for.as_deref() {
        short_of.push(format!("it says it waits (`{}`)", quoted(waits)));
    }
    match row.id.as_deref() {
        Some(short) if short.len() == 8 && session_id.starts_with(short) => {}
        Some(short) => short_of.push(format!("its short id `{}` is not this session's", quoted(short))),
        None => short_of.push("it has no short id".to_string()),
    }
    if !short_of.is_empty() {
        let words = format!("Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: {}", short_of.join("; "));
        return Err(of_the_row(registry, row, session_id, words, true));
    }
    if registry.nameless > 0 {
        let words = format!("Claude Code's list shows this session's row as stopped, but it also has {}, which could say otherwise", nameless_entries(registry.nameless));
        return Err(Unclear::Doubt(words));
    }
    Ok(Sight::NoProcess)
}

fn rows_of<'a>(registry: &'a Registry, session_id: &'a str) -> impl Iterator<Item = &'a AgentRow> {
    registry.rows.iter().filter(move |row| !session_id.is_empty() && row.session_id.as_deref() == Some(session_id))
}

/// `Some` when the iterator yields exactly one item.
fn only<'a>(mut rows: impl Iterator<Item = &'a AgentRow>) -> Option<&'a AgentRow> {
    let first = rows.next()?;
    rows.next().is_none().then_some(first)
}

/// Why a short id is not acted on ([`own_short_id`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortIdDoubt {
    /// An entry of the list cannot be read, and could carry the short id.
    pub unreadable: bool,
    /// What puts the short id in doubt, in words.
    pub words: String,
}

/// The short id of the session `session_id` that a command taking the short
/// id alone may be given (`claude stop`, `claude rm`, `claude attach`), or
/// why there is none: the short id of the session's one row; the session's
/// own (its full id begins with it); the one the run recorded (`recorded`);
/// carried by no other session's row; and with no entry of the list that
/// cannot be read, which could carry it too. The runner acts on no other
/// short id, and what is refused on a run beside its sight is told by the
/// same judgment ([`identity_doubt`]).
pub fn own_short_id(registry: &Registry, session_id: &str, recorded: Option<&str>) -> Result<String, ShortIdDoubt> {
    let doubt = |unreadable: bool, words: String| Err(ShortIdDoubt { unreadable, words });
    if registry.unreadable() > 0 {
        return doubt(true, format!("Claude Code's list has {}, which could carry this session's short id", unreadable_entries(registry)));
    }
    let own: Vec<&AgentRow> = rows_of(registry, session_id).collect();
    let row = match own.as_slice() {
        [row] => *row,
        [] => return doubt(false, "Claude Code's list shows no row for this session".into()),
        several => return doubt(false, format!("Claude Code's list shows {} rows for this session", several.len())),
    };
    let Some(short) = row.id.as_deref() else {
        return doubt(false, "this session's row in Claude Code's list has no short id".into());
    };
    if short.is_empty() || !session_id.starts_with(short) {
        return doubt(false, format!("its row's short id `{}` is not this session's", quoted(short)));
    }
    if !by_short_id(registry, short).is_some_and(|row| row.session_id.as_deref() == Some(session_id)) {
        return doubt(false, format!("another session's row in Claude Code's list has the same short id `{}`", quoted(short)));
    }
    if recorded != Some(short) {
        return doubt(false, format!("its row's short id `{}` is not the one the run recorded", quoted(short)));
    }
    Ok(short.to_string())
}

/// What else `claude attach short` could mean, in words: it takes part of a
/// session's name in place of an id, and how it reads ids is not recorded,
/// so another session whose name or id holds the short id anywhere is
/// minded too. Of several, the one named first in order of what it is
/// called, whatever order the list gives them in: the words are kept on a
/// run, and a look that writes other words for the same evidence would say
/// a change that is none. `None` when there is none.
pub fn attach_could_mean(registry: &Registry, session_id: &str, short: &str) -> Option<String> {
    let holds_it = |text: &Option<String>| text.as_deref().is_some_and(|text| text.contains(short));
    let called = registry
        .rows
        .iter()
        .filter(|row| row.session_id.as_deref() != Some(session_id))
        .filter_map(|row| if holds_it(&row.name) { row.name.as_deref() } else if holds_it(&row.session_id) { row.session_id.as_deref() } else { None })
        .min()?;
    Some(format!("another session's name or id holds the short id `{short}` (`{}`), and `claude attach {short}` could mean that one", quoted(called)))
}

/// What puts in doubt which session a command that takes the short id alone
/// would reach, as it is kept on a run beside its sight
/// (`runs.identity_doubt`, `<code>: <words>`). Whether a session is alive is
/// one thing; what may be done to it by its short id is another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityDoubt {
    /// The short id itself ([`own_short_id`]): `claude stop`, `claude rm` and
    /// `claude attach` could each reach another session. `short_id_in_doubt`.
    ShortId(String),
    /// `claude attach` alone, which takes part of a session's name or id as
    /// well ([`attach_could_mean`]). `attach_in_doubt`.
    Attach(String),
}

impl IdentityDoubt {
    /// Its word: `short_id_in_doubt` or `attach_in_doubt`.
    pub fn code(&self) -> &'static str {
        match self {
            IdentityDoubt::ShortId(_) => "short_id_in_doubt",
            IdentityDoubt::Attach(_) => "attach_in_doubt",
        }
    }

    /// What is in doubt, in words.
    pub fn words(&self) -> &str {
        match self {
            IdentityDoubt::ShortId(words) | IdentityDoubt::Attach(words) => words,
        }
    }

    /// As it is kept on a run: the word, then the words.
    pub fn stored(&self) -> String {
        format!("{}: {}", self.code(), self.words())
    }
}

/// What puts in doubt the session a command taking the short id alone would
/// reach, beside what the list shows of the session (`sight`, `why`: one
/// [`sight_and_why`] of the same `registry`), where it takes away a remedy
/// that sight leaves:
///
/// - beside a sight that is certain (alive, or no process): the short id's
///   own doubt ([`own_short_id`]), or else `claude attach`'s alone
///   ([`attach_could_mean`]);
/// - beside the session's own row that does not say (`row_unclear`): the
///   short id's own doubt (its removal goes by it), and not `claude
///   attach`'s (no new terminal is made on that row anyway).
///
/// Never of a session that is gone (its removal needs no short id), nor
/// beside any other reason for not knowing (every remedy that goes by the
/// short id is refused on it already, and the reason says why).
pub fn identity_doubt(registry: &Registry, session_id: &str, recorded: Option<&str>, sight: &Sight, why: Option<&Unclear>) -> Option<IdentityDoubt> {
    let certain = match (sight, why) {
        (Sight::Gone, _) => return None,
        (Sight::Unknown, Some(Unclear::Row(_) | Unclear::Retired(_))) => false,
        (Sight::Unknown, _) => return None,
        _ => true,
    };
    match own_short_id(registry, session_id, recorded) {
        Err(doubt) => Some(IdentityDoubt::ShortId(doubt.words)),
        Ok(short) if certain => attach_could_mean(registry, session_id, &short).map(IdentityDoubt::Attach),
        Ok(_) => None,
    }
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

    /// A run's session is looked for in its own folder's list and in no
    /// other: the same id under another folder is another account's session,
    /// a short id there is no collision, and a folder whose list was not
    /// read is a list that could not be read, not an empty one.
    #[test]
    fn a_lookup_is_made_in_the_runs_own_folders_list_alone() {
        let stopped = parse(&recorded(r#"{"cwd": "/private/tmp/repo", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "2db186c2-7d3d-43d9-9ecd-d75125f27323", "state": "done"}"#)).unwrap();
        // Under the second folder, a session with the same short id and the same full id, alive.
        let second = parse(&format!(
            r#"[{{"cwd": "/private/tmp/repo", "id": "2db186c2", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "pid": 38296, "sessionId": "{OURS}", "state": "working", "status": "busy"}}, {{}}]"#
        ))
        .unwrap();
        let lists = Lists { lists: vec![(None, Some(stopped)), (Some("/accounts/second".into()), Some(second))] };
        assert_eq!(sight_in(Some(&lists), None, OURS), Sight::NoProcess);
        assert_eq!(sight_in(Some(&lists), Some("/accounts/second"), OURS), Sight::Working);
        assert_eq!(sight_and_why_in(Some(&lists), Some("/accounts/third"), OURS), (Sight::Unknown, Some(Unclear::Unread)));
        assert_eq!(sight_and_why_in(None, None, OURS), (Sight::Unknown, Some(Unclear::Unread)));
        // Only the second folder's list has a nameless entry. That uncertainty stays local.
        let short = Some("2db186c2");
        assert_eq!(own_short_id(lists.in_folder(None).unwrap(), OURS, short).as_deref(), Ok("2db186c2"));
        assert!(own_short_id(lists.in_folder(Some("/accounts/second")).unwrap(), OURS, short).unwrap_err().unreadable);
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

    /// The row Claude Code 2.1.330 left for a background session whose worker
    /// sat idle at its prompt, was retired, and whose service then shut down
    /// with no worker left: still listed, `blocked`, with no process id and
    /// no status. That is not the stopped row bot-hq wakes a session from,
    /// and nothing in it says that no process will come back: not known.
    fn retired(session: &str) -> String {
        format!(r#"{{"cwd": "/private/tmp/repo/.claude/worktrees/bhq-pilot-t1-r1-a1b2", "id": "{}", "kind": "background", "name": "bhq-pilot-t1-r1-a1b2", "sessionId": "{session}", "state": "blocked", "startedAt": 1794294383847}}"#, &session[..8])
    }

    /// What the list cannot say of a session comes with why, in words that
    /// name what is missing; and a sight that is certain comes with none.
    #[test]
    fn what_cannot_be_told_comes_with_what_is_missing() {
        let told = |rows: &str| {
            let registry = parse(&recorded(rows)).unwrap();
            sight_and_why(Some(&registry), OURS)
        };
        let unclear = |rows: &str| match told(rows) {
            (Sight::Unknown, Some(why)) => why,
            other => panic!("{rows}: {other:?}"),
        };

        // The retired worker's row: the session's own, read whole, and neither alive nor stopped.
        // It is named as that row, and still not known.
        let why = unclear(&retired(OURS));
        assert_eq!(why.code(), "session_retired");
        assert!(why.words().starts_with("Claude Code's list shows this session's row as `blocked` with no process id and no status"), "{}", why.words());
        assert!(why.words().contains("does not say the session has no process"), "{}", why.words());
        assert_eq!(why.stored(), format!("session_retired: {}", why.words()));

        // A list that cannot be read at all.
        assert_eq!(sight_and_why(None, OURS), (Sight::Unknown, Some(Unclear::Unread)));
        assert_eq!((Unclear::Unread.code(), Unclear::Unread.words().as_str()), ("registry_unreadable", "Claude Code's list of sessions could not be read"));

        // Each way a row of its own falls short, named. While the row and its short id are the
        // session's beyond doubt, what is missing is the row's own shape: unclear. A short id that
        // is not the session's, or none, could name another session: in doubt.
        for (row, missing, code) in [
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": 0, "state": "done"}}"#), "a process id that names no process (0)", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "compacting", "state": "working"}}"#), "a process id and a status bot-hq does not know (`compacting`)", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296}}"#), "a process id and no status", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "kind": "interactive", "sessionId": "{OURS}", "state": "done"}}"#), "it is listed as `interactive`, not as a background session", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}"}}"#), "it has no state", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done", "status": "idle"}}"#), "it has a status (`idle`)", "row_unclear"),
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done", "waitingFor": "input needed"}}"#), "it says it waits (`input needed`)", "row_unclear"),
            (format!(r#"{{"id": "ffffffff", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#), "its short id `ffffffff` is not this session's", "row_in_doubt"),
            (format!(r#"{{"kind": "background", "sessionId": "{OURS}", "state": "done"}}"#), "it has no short id", "row_in_doubt"),
            (format!(r#"{{"sessionId": "{OURS}", "pid": 38296, "status": "compacting"}}"#), "a status bot-hq does not know (`compacting`); it has no short id", "row_in_doubt"),
            (format!(r#"{{"id": "ffffffff", "sessionId": "{OURS}", "pid": -1, "status": "busy"}}"#), "a process id that names no process (-1); its short id `ffffffff` is not this session's", "row_in_doubt"),
        ] {
            let why = unclear(&row);
            assert_eq!(why.code(), code, "{row}");
            assert!(why.words().contains(missing), "{row}: {}", why.words());
        }
        // Several shortfalls at once are all named, in one line.
        let why = unclear(&format!(r#"{{"kind": "interactive", "sessionId": "{OURS}", "state": "blocked", "status": "idle"}}"#));
        assert_eq!(why.code(), "row_in_doubt");
        assert!(why.words().ends_with("it is listed as `interactive`, not as a background session; its state is `blocked`, not `done` or `stopped`; it has a status (`idle`); it has no short id"), "{}", why.words());
        // Another session's row with the same short id: that short id could mean either.
        let twin = r#"{"id": "2db186c2", "kind": "background", "sessionId": "2db186c2-0000-4000-8000-000000000000", "pid": 1, "status": "busy"}"#;
        let why = unclear(&format!("{}, {twin}", retired(OURS)));
        assert_eq!(why.code(), "row_in_doubt");
        assert!(why.words().ends_with("; another session's row in the list has the same short id"), "{}", why.words());
        // An entry of the list that cannot be read could be this session's, or share its short id:
        // beside one, a row that does not say is in doubt too, and says so.
        for (beside, also) in [("{}", "an entry that names no session"), (r#"{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}"#, "an entry that cannot be read as a row")] {
            for row in [retired(OURS), format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "compacting"}}"#)] {
                let why = unclear(&format!("{row}, {beside}"));
                assert_eq!(why.code(), "row_in_doubt", "{row} beside {beside}");
                assert!(why.words().ends_with(&format!("; and the list has {also}, which could be this session's or share its short id")), "{}", why.words());
            }
        }

        // What could be the session's cannot be told apart: in doubt, not unclear.
        for (rows, missing) in [
            (format!(r#"{{"sessionId": "{OURS}", "pid": "38296"}}"#), "an entry of Claude Code's list for this session could not be read as a row".to_string()),
            ("{}".to_string(), "Claude Code's list has no row for this session, but it has an entry that names no session, which could be this session's".to_string()),
            ("{}, []".to_string(), "Claude Code's list has no row for this session, but it has 2 entries that name no session, which could be this session's".to_string()),
            (format!(r#"{{"sessionId": "{OURS}", "pid": 1, "status": "busy"}}, {{"sessionId": "{OURS}", "state": "done"}}"#), "Claude Code's list has 2 rows for this session".to_string()),
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}, {{}}"#), "Claude Code's list shows this session's row as stopped, but it also has an entry that names no session, which could say otherwise".to_string()),
        ] {
            let why = unclear(&rows);
            assert_eq!((why.code(), why.words()), ("row_in_doubt", missing), "{rows}");
        }

        // What the list says for certain comes with no reason.
        for (row, seen) in [
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": 7, "state": "working", "status": "busy"}}"#), Sight::Working),
            (format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#), Sight::NoProcess),
            (r#"{"id": "aaaaaaaa", "sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": 1, "status": "busy"}"#.to_string(), Sight::Gone),
        ] {
            assert_eq!(told(&row), (seen, None), "{row}");
        }

        // What the list shows of a value it should not hold is cut and kept to one line.
        let long = "x".repeat(200);
        let why = unclear(&format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "{long}\nnext"}}"#));
        assert!(why.words().len() < 300 && !why.words().contains('\n'), "{}", why.words());
    }

    /// The retired row is that row and no other: every way it can differ
    /// leaves a row that does not say, of which nothing is settled.
    #[test]
    fn only_the_exact_row_a_retirement_leaves_is_named_retired() {
        let is = |rows: &str| super::retired(&parse(&recorded(rows)).unwrap(), OURS);
        let why = |rows: &str| sight_and_why(Some(&parse(&recorded(rows)).unwrap()), OURS);
        assert!(is(&retired(OURS)), "the row as 2.1.330 and 2.1.331 leave it");
        assert!(matches!(why(&retired(OURS)), (Sight::Unknown, Some(Unclear::Retired(_)))));
        // Its folder and its start are no part of it: the list names the checkout for a session
        // that has no process, whatever worktree it has.
        let bare = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "blocked"}}"#);
        assert!(is(&bare));
        // Everything else is.
        let twin = r#"{"id": "2db186c2", "kind": "background", "sessionId": "2db186c2-0000-4000-8000-000000000000", "state": "blocked"}"#;
        for (near, what) in [
            (bare.replace(r#""state": "blocked""#, r#""state": "blocked", "pid": 4242"#), "a process id"),
            (bare.replace(r#""state": "blocked""#, r#""state": "blocked", "pid": 0"#), "a process id that names none"),
            (bare.replace(r#""state": "blocked""#, r#""state": "blocked", "status": "idle""#), "a status"),
            (bare.replace(r#""state": "blocked""#, r#""state": "blocked", "waitingFor": "input needed""#), "a wait"),
            (bare.replace("blocked", "working"), "another state"),
            (bare.replace("blocked", "Blocked"), "another spelling"),
            (bare.replace(r#""state": "blocked""#, r#""x": 1"#), "no state"),
            (bare.replace("background", "interactive"), "another kind"),
            (bare.replace(r#""kind": "background", "#, ""), "no kind"),
            (bare.replace(r#""id": "2db186c2""#, r#""id": "ffffffff""#), "another short id"),
            (bare.replace(r#""id": "2db186c2", "#, ""), "no short id"),
            (format!("{bare}, {twin}"), "another session under its short id"),
            (format!("{bare}, {bare}"), "two rows"),
            (format!("{bare}, {{}}"), "an entry that names no session"),
            (format!(r#"{bare}, {{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}}"#), "an entry that cannot be read"),
            (format!(r#"{{"sessionId": "{OURS}", "pid": "x"}}"#), "its own entry unreadable"),
            (r#"{"id": "aaaaaaaa", "kind": "background", "sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "state": "blocked"}"#.to_string(), "another session's retired row"),
        ] {
            assert!(!is(&near), "{what}: {near}");
            assert!(!matches!(why(&near), (_, Some(Unclear::Retired(_)))), "{what}: {near}");
        }
        // And the stopped row is not it: that one is certain.
        assert!(!is(&bare.replace("blocked", "stopped")) && !is(&bare.replace("blocked", "done")));
        assert_eq!(why(&bare.replace("blocked", "stopped")), (Sight::NoProcess, None));
    }

    /// `sight` as it was before it gave reasons (base 8f45499), kept here word
    /// for word as the oracle the judgment that gives them is held to.
    fn sight_before_reasons(registry: Option<&Registry>, session_id: &str) -> Sight {
        let Some(registry) = registry else {
            return Sight::Unknown;
        };
        if session_id.is_empty() || registry.garbled.iter().any(|id| id == session_id) {
            return Sight::Unknown;
        }
        let mut own = rows_of(registry, session_id);
        let row = match (own.next(), own.next()) {
            (Some(row), None) => row,
            (None, _) if registry.nameless == 0 => return Sight::Gone,
            _ => return Sight::Unknown,
        };
        if let Some(pid) = row.pid {
            return match (pid > 0, row.status.as_deref()) {
                (true, Some("busy")) => Sight::Working,
                (true, Some("idle")) => Sight::Idle,
                (true, Some("waiting")) => Sight::Waiting(row.waiting_for.clone().unwrap_or_default()),
                _ => Sight::Unknown,
            };
        }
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

    /// Giving reasons changed no sight: over every combination of the fields
    /// a row of the session can have or lack, beside every kind of entry
    /// that bears on it, `sight` says what it said before, and a reason comes
    /// exactly with `Unknown`.
    #[test]
    fn giving_reasons_changed_no_sight() {
        let field = |name: &str, value: Option<&str>| value.map(|value| format!(r#""{name}": {value}, "#)).unwrap_or_default();
        let mut judged = 0;
        for pid in [None, Some("null"), Some("0"), Some("-1"), Some("4242")] {
            for status in [None, Some(r#""busy""#), Some(r#""idle""#), Some(r#""waiting""#), Some(r#""compacting""#)] {
                for state in [None, Some(r#""done""#), Some(r#""stopped""#), Some(r#""blocked""#), Some(r#""working""#)] {
                    for kind in [None, Some(r#""background""#), Some(r#""interactive""#)] {
                        for id in [None, Some(r#""2db186c2""#), Some(r#""ffffffff""#)] {
                            for waits in [None, Some(r#""input needed""#)] {
                                let ours = format!(
                                    r#"{{{}{}{}{}{}{}"sessionId": "{OURS}"}}"#,
                                    field("pid", pid),
                                    field("status", status),
                                    field("state", state),
                                    field("kind", kind),
                                    field("id", id),
                                    field("waitingFor", waits)
                                );
                                for beside in [
                                    None,
                                    Some("{}".to_string()),
                                    Some(format!(r#"{{"sessionId": "{OURS}", "pid": "x"}}"#)),
                                    Some(r#"{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}"#.to_string()),
                                    Some(format!(r#"{{"sessionId": "{OURS}", "state": "done"}}"#)),
                                ] {
                                    for listed in [Some(ours.clone()), None] {
                                        let rows: Vec<String> = listed.iter().cloned().chain(beside.clone()).collect();
                                        let registry = parse(&format!("[{}]", rows.join(", "))).unwrap();
                                        let (seen, why) = sight_and_why(Some(&registry), OURS);
                                        assert_eq!(seen, sight_before_reasons(Some(&registry), OURS), "{rows:?}");
                                        assert_eq!(why.is_some(), seen == Sight::Unknown, "{rows:?}: {why:?}");
                                        judged += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(judged, 5 * 5 * 5 * 3 * 3 * 2 * 5 * 2);
        assert_eq!(sight_and_why(None, OURS), (sight_before_reasons(None, OURS), Some(Unclear::Unread)));
    }

    /// A reason comes exactly when the sight is `Unknown`, for the rows the
    /// other tests here read. (That the sight itself is unchanged is
    /// `giving_reasons_changed_no_sight`'s, against the earlier `sight`.)
    #[test]
    fn the_reason_comes_with_unknown_and_only_with_it() {
        let rows = [
            retired(OURS),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "stopped"}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": null, "state": "done"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "waiting"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": 38296, "status": "idle", "state": "blocked"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "pid": -1, "status": "busy"}}"#),
            format!(r#"{{"id": "2db186c2", "sessionId": "{OURS}", "state": "archived"}}"#),
            format!(r#"{{"sessionId": "{OURS}"}}"#),
            format!(r#"{{"sessionId": "{OURS}", "state": ["working"]}}"#),
            format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}, "text""#),
            r#"{"sessionId": "x", "pid": "38296"}"#.to_string(),
            "null".to_string(),
        ];
        for row in rows {
            let registry = parse(&recorded(&row)).unwrap();
            let (seen, why) = sight_and_why(Some(&registry), OURS);
            assert_eq!(why.is_some(), seen == Sight::Unknown, "{row}: {why:?}");
        }
        assert_eq!(sight_and_why(Some(&Registry::default()), ""), (Sight::Unknown, Some(Unclear::Doubt("the run has no session id to look for".into()))));
    }

    /// `claude stop`, `claude rm` and `claude attach` take the short id alone.
    /// So it is acted on only when it names this session, as the run
    /// recorded it, and no other session the list shows, with no entry of
    /// the list that cannot be read and could carry it. Otherwise what puts
    /// it in doubt is said.
    #[test]
    fn a_short_id_is_acted_on_only_when_it_is_the_sessions_own_beyond_doubt() {
        let own = |rows: &str, recorded: Option<&str>| {
            let registry = parse(&format!("[{rows}]")).unwrap();
            own_short_id(&registry, OURS, recorded)
        };
        let alive = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": 7, "status": "busy"}}"#);
        assert_eq!(own(&alive, Some("2db186c2")), Ok("2db186c2".to_string()));
        let twin = r#"{"id": "2db186c2", "kind": "background", "sessionId": "2db186c2-0000-4000-8000-000000000000", "pid": 1, "status": "busy"}"#;
        for (rows, recorded, unreadable, words) in [
            (format!("{alive}, {{}}"), Some("2db186c2"), true, "Claude Code's list has an entry that names no session, which could carry this session's short id"),
            (
                format!(r#"{alive}, {{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}}"#),
                Some("2db186c2"),
                true,
                "Claude Code's list has an entry that cannot be read as a row, which could carry this session's short id",
            ),
            (format!("{alive}, {twin}"), Some("2db186c2"), false, "another session's row in Claude Code's list has the same short id `2db186c2`"),
            (format!(r#"{{"kind": "background", "sessionId": "{OURS}", "pid": 7, "status": "busy"}}"#), Some("2db186c2"), false, "this session's row in Claude Code's list has no short id"),
            (alive.replace("\"2db186c2\"", "\"ffffffff\""), Some("2db186c2"), false, "its row's short id `ffffffff` is not this session's"),
            (alive.clone(), Some("aaaaaaaa"), false, "its row's short id `2db186c2` is not the one the run recorded"),
            (alive.clone(), None, false, "its row's short id `2db186c2` is not the one the run recorded"),
            (twin.to_string(), Some("2db186c2"), false, "Claude Code's list shows no row for this session"),
            (format!("{alive}, {alive}"), Some("2db186c2"), false, "Claude Code's list shows 2 rows for this session"),
        ] {
            assert_eq!(own(&rows, recorded), Err(ShortIdDoubt { unreadable, words: words.to_string() }), "{rows} / {recorded:?}");
        }
    }

    /// The runner's short-id gate as it was before its judgment moved here
    /// (`runner::own_short` at 8f45499), over a run's recorded short id.
    fn own_short_before(listed: &Registry, session: &str, recorded: Option<&str>) -> Result<(), &'static str> {
        if listed.unreadable() > 0 {
            return Err("registry_unreadable");
        }
        let Some(short) = row_of(listed, session).and_then(|row| row.id.as_deref()) else {
            return Err("not_the_runs_own");
        };
        let only_this_one = by_short_id(listed, short).is_some_and(|row| row.session_id.as_deref() == Some(session));
        if recorded == Some(short) && session.starts_with(short) && only_this_one {
            Ok(())
        } else {
            Err("not_the_runs_own")
        }
    }

    /// Moving the gate's judgment here, with words for each doubt, changed
    /// no short id that is acted on, and no code a refusal is given with.
    #[test]
    fn the_short_id_gate_acts_on_what_it_did_and_refuses_with_the_same_word() {
        let twin = r#"{"id": "2db186c2", "kind": "background", "sessionId": "2db186c2-0000-4000-8000-000000000000", "pid": 1, "status": "busy"}"#.to_string();
        let ours = |id: Option<&str>| match id {
            Some(id) => format!(r#"{{"id": "{id}", "kind": "background", "sessionId": "{OURS}", "pid": 7, "status": "idle"}}"#),
            None => format!(r#"{{"kind": "background", "sessionId": "{OURS}", "pid": 7, "status": "idle"}}"#),
        };
        let own_rows = [None, Some(ours(Some("2db186c2"))), Some(ours(Some("ffffffff"))), Some(ours(Some("2db1"))), Some(ours(Some(""))), Some(ours(None))];
        let others = [
            None,
            Some(twin),
            Some("{}".to_string()),
            Some(format!(r#"{{"sessionId": "{OURS}", "pid": "x"}}"#)),
            Some(r#"{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}"#.to_string()),
            Some(r#"{"id": "ffffffff", "sessionId": "ffffffff-0000-4000-8000-000000000000", "pid": 3, "status": "busy"}"#.to_string()),
        ];
        let mut shapes = 0;
        for own in &own_rows {
            for again in [false, true] {
                for other in &others {
                    let rows: Vec<&str> = own.iter().chain(own.iter().filter(|_| again)).chain(other.iter()).map(String::as_str).collect();
                    let registry = parse(&format!("[{}]", rows.join(", "))).unwrap();
                    for session in [OURS, "", "2db186c2"] {
                        for recorded in [None, Some("2db186c2"), Some("ffffffff"), Some("2db1"), Some("")] {
                            let now = own_short_id(&registry, session, recorded).map(|_| ()).map_err(|doubt| if doubt.unreadable { "registry_unreadable" } else { "not_the_runs_own" });
                            assert_eq!(now, own_short_before(&registry, session, recorded), "{rows:?} / {session} / {recorded:?}");
                            shapes += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(shapes, 6 * 2 * 6 * 3 * 5);
    }

    /// What may be done to a session by its short id is a matter apart from
    /// what the session is seen doing. What puts the short id in doubt is
    /// said where it takes away a remedy the sight leaves, and only there.
    #[test]
    fn an_identity_doubt_is_said_where_it_takes_away_what_the_sight_leaves() {
        let doubt = |rows: &str, recorded: Option<&str>| {
            let registry = parse(&format!("[{rows}]")).unwrap();
            let (sight, why) = sight_and_why(Some(&registry), OURS);
            let doubt = identity_doubt(&registry, OURS, recorded, &sight, why.as_ref());
            (sight, doubt)
        };
        let mine = Some("2db186c2");
        let short_id = |words: &str| Some(IdentityDoubt::ShortId(words.to_string()));
        let twin = r#"{"id": "2db186c2", "kind": "background", "sessionId": "2db186c2-0000-4000-8000-000000000000", "pid": 1, "status": "busy"}"#;
        let shared = short_id("another session's row in Claude Code's list has the same short id `2db186c2`");
        let alive = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "pid": 7, "status": "idle", "state": "done"}}"#);
        let stopped = format!(r#"{{"id": "2db186c2", "kind": "background", "sessionId": "{OURS}", "state": "done"}}"#);
        let garbled = r#"{"sessionId": "aaaaaaaa-0000-0000-0000-000000000000", "pid": "x"}"#;
        // Seen alive beside an entry that names no session, or another session's that cannot be
        // read, or a twin: alive, and its short id in doubt.
        assert_eq!(doubt(&format!("{alive}, {{}}"), mine), (Sight::Idle, short_id("Claude Code's list has an entry that names no session, which could carry this session's short id")));
        assert_eq!(doubt(&format!("{alive}, {garbled}"), mine), (Sight::Idle, short_id("Claude Code's list has an entry that cannot be read as a row, which could carry this session's short id")));
        assert_eq!(doubt(&format!("{alive}, {twin}"), mine), (Sight::Idle, shared.clone()));
        assert_eq!(doubt(&alive, Some("aaaaaaaa")), (Sight::Idle, short_id("its row's short id `2db186c2` is not the one the run recorded")));
        // Seen with no process beside another session's entry that cannot be read, or a twin.
        assert_eq!(doubt(&format!("{stopped}, {garbled}"), mine), (Sight::NoProcess, short_id("Claude Code's list has an entry that cannot be read as a row, which could carry this session's short id")));
        assert_eq!(doubt(&format!("{stopped}, {twin}"), mine), (Sight::NoProcess, shared));
        // `claude attach` alone: another session's name holds the short id.
        let namesake = r#"{"id": "aaaaaaaa", "kind": "background", "sessionId": "aaaaaaaa-0000-4000-8000-000000000000", "name": "notes-on-2db186c2", "pid": 1, "status": "busy"}"#;
        let attach = Some(IdentityDoubt::Attach(
            "another session's name or id holds the short id `2db186c2` (`notes-on-2db186c2`), and `claude attach 2db186c2` could mean that one".to_string(),
        ));
        assert_eq!(doubt(&format!("{alive}, {namesake}"), mine), (Sight::Idle, attach.clone()));
        assert_eq!(doubt(&format!("{stopped}, {namesake}"), mine), (Sight::NoProcess, attach.clone()));
        // Of several, the same one whatever order the list gives them in: the words do not change from look to look.
        let another = r#"{"id": "bbbbbbbb", "kind": "background", "sessionId": "bbbbbbbb-0000-4000-8000-000000000000", "name": "re-2db186c2", "pid": 2, "status": "busy"}"#;
        assert_eq!(doubt(&format!("{alive}, {another}, {namesake}"), mine).1, attach.clone());
        assert_eq!(doubt(&format!("{alive}, {namesake}, {another}"), mine).1, attach);
        // A session whose id holds the short id, under a name that does not: its id is what is named.
        let by_id = r#"{"id": "0badc0de", "kind": "background", "sessionId": "0badc0de-0000-4000-8000-00002db186c2", "name": "unrelated", "pid": 3, "status": "busy"}"#;
        assert_eq!(
            doubt(&format!("{alive}, {by_id}"), mine).1,
            Some(IdentityDoubt::Attach(
                "another session's name or id holds the short id `2db186c2` (`0badc0de-0000-4000-8000-00002db186c2`), and `claude attach 2db186c2` could mean that one".to_string()
            ))
        );
        // Beyond doubt: nothing.
        assert_eq!(doubt(&alive, mine), (Sight::Idle, None));
        assert_eq!(doubt(&stopped, mine), (Sight::NoProcess, None));
        // Not known for its own row's shape: a removal goes by the short id, and its doubt is
        // said; `claude attach`'s is not (no new terminal is made on that row anyway).
        assert_eq!(doubt(&retired(OURS), Some("aaaaaaaa")).1, short_id("its row's short id `2db186c2` is not the one the run recorded"));
        assert_eq!(doubt(&format!("{}, {namesake}", retired(OURS)), mine).1, None);
        assert_eq!(doubt(&retired(OURS), mine).1, None);
        // Not known for any other reason, or gone: nothing.
        assert_eq!(doubt(&format!("{}, {{}}", retired(OURS)), mine).1, None);
        assert_eq!(doubt(&format!("{alive}, {alive}"), mine).1, None);
        assert_eq!(doubt(twin, mine), (Sight::Gone, None));
        // As kept on a run.
        assert_eq!(IdentityDoubt::ShortId("x".into()).stored(), "short_id_in_doubt: x");
        assert_eq!(IdentityDoubt::Attach("y".into()).stored(), "attach_in_doubt: y");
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
