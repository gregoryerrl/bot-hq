//! Find in record: a full-text index over every session's messages, documents
//! and cards and the Context Library's files, in a file of its own beside the
//! databases.
//!
//! - [`parts`] masks and cuts a source's text, for the indexer and the reader.
//! - [`build`] makes the index in the background and keeps it up to date.
//! - [`query`] searches it and reads the hits back from the record.
//! - [`around`] reads a session's chat where a hit stands in it.
//!
//! **The index can always be made again.** Nothing is kept here that the
//! classic database does not hold, so a file that is missing, damaged, of
//! another version or of another record is deleted and built anew. The build
//! before this one ignores the file.
//!
//! **It holds no text of its own**, only which words stand where
//! (`content=''`); a hit's text is read from the record. It is as private as
//! `bot-hq.db` all the same: its words are the record's, and what the user
//! typed is indexed as he typed it. Everything else is masked before it is
//! indexed and again before it is shown, because rows stored before bot-hq
//! masked them stand as they were written.
//!
//! **This folder takes nothing from the rest of the crate** outside its tests:
//! the program that measures it is built from these files alone. What it needs
//! ([`Mask`], the two paths, how much the disk has free) is handed in.

use sqlx::sqlite::{Sqlite, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqliteSynchronous};
use sqlx::{ConnectOptions, Connection};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};

pub mod around;
pub mod build;
pub mod parts;
pub mod query;
#[cfg(test)]
mod tests;

/// The index's file, beside `bot-hq.db`. SQLite adds `-wal` and `-shm`. The
/// boundary on private files names it by this constant.
pub const FILE_NAME: &str = "record-index.db";

/// The version of the tables in the file.
const FORMAT: i64 = 2;

/// Row numbers say what a row is: a message keeps its own id, a document's
/// parts, the cards and the parts of the Library's files have a range each. So
/// one kind is one range of rows.
pub const FIRST_PART: i64 = 1 << 40;
pub const FIRST_CARD: i64 = 1 << 41;
pub const FIRST_LIBRARY: i64 = 1 << 42;

/// bot-hq's masking of credentials.
pub type Mask = for<'a> fn(&'a str) -> Cow<'a, str>;

/// The free bytes on the volume of a path; None when nobody can tell.
type Free = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Below this much free space on its volume nothing is written to the index:
/// the record's own writes need what is left more.
pub const LEAST_FREE: u64 = 5 << 30;

/// Who said it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Who {
    /// The user: a message he typed, or a card he answered.
    User = 0,
    /// A Driver: a message it sent, or a card it answered.
    Driver = 1,
    /// A participant of the session.
    Agent = 2,
    /// bot-hq itself.
    Host = 3,
}

impl Who {
    pub(crate) fn from_stored(n: i64) -> Who {
        match n {
            0 => Who::User,
            1 => Who::Driver,
            2 => Who::Agent,
            _ => Who::Host,
        }
    }
}

/// How far the index is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Not opened yet since the app started.
    Starting,
    /// Being made: every message up to `done` is in, of `last`. Ids, not counts.
    Building { done: i64, last: i64 },
    Complete,
    /// It waits: its volume has `free` bytes left, and `needed` must be free
    /// before anything is written.
    LowDisk { free: u64, needed: u64 },
    /// It stands still; it is tried again. `code` is SQLite's, never its words,
    /// which can repeat what was searched.
    Failed { step: &'static str, code: Option<String> },
}

/// What went wrong, and at which step. The text of the error stays out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub step: &'static str,
    pub code: Option<String>,
    /// The file is no index of this record: make it again.
    pub remake: bool,
}

impl Trouble {
    fn remake(step: &'static str) -> Self {
        Trouble { step, code: None, remake: true }
    }

    fn of(step: &'static str, error: &sqlx::Error, index: bool) -> Self {
        let code = error.as_database_error().and_then(|e| e.code()).map(|c| c.into_owned());
        // SQLITE_CORRUPT and SQLITE_NOTADB, in the low byte of the full code.
        let damaged = code.as_deref().and_then(|c| c.parse::<i64>().ok()).is_some_and(|c| matches!(c & 0xff, 11 | 26));
        Trouble { step, code, remake: index && damaged }
    }
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.step)?;
        self.code.as_ref().map_or(Ok(()), |c| write!(f, " (SQLite code {c})"))
    }
}

impl std::error::Error for Trouble {}

/// Names the step an error of the RECORD's connection stopped.
trait OnRecord<T> {
    fn record(self, step: &'static str) -> Result<T, Trouble>;
}
/// Names the step an error of the INDEX's connection stopped.
trait OnIndex<T> {
    fn index(self, step: &'static str) -> Result<T, Trouble>;
}
impl<T> OnRecord<T> for Result<T, sqlx::Error> {
    fn record(self, step: &'static str) -> Result<T, Trouble> {
        self.map_err(|e| Trouble::of(step, &e, false))
    }
}
impl<T> OnIndex<T> for Result<T, sqlx::Error> {
    fn index(self, step: &'static str) -> Result<T, Trouble> {
        self.map_err(|e| Trouble::of(step, &e, true))
    }
}

/// The connections a search uses, apart from the indexer's own.
struct Readers {
    /// The searches, one at a time; the newest stops the one before it.
    search: Mutex<SqliteConnection>,
    /// The hits of a page.
    hits: Mutex<SqliteConnection>,
    /// In memory: finds the matches in a hit's text by the index's own rules.
    marks: Mutex<SqliteConnection>,
}

/// The index as the app holds it: the indexer task writes, the window reads.
pub struct RecordIndex {
    record: PathBuf,
    file: PathBuf,
    mask: Mask,
    free: Free,
    readers: RwLock<Option<Readers>>,
    state: StdMutex<State>,
    /// The number of the newest search, and of the one that runs.
    newest: Arc<AtomicU64>,
    running: Arc<AtomicU64>,
    /// A search found the file damaged.
    damaged: AtomicBool,
}

impl RecordIndex {
    /// `record` is the classic database; the index stands beside it. Opens
    /// nothing: [`RecordIndex::run`] does.
    pub fn new(record: &Path, mask: Mask, free: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            file: record.with_file_name(FILE_NAME),
            record: record.to_path_buf(),
            mask,
            free: Box::new(free),
            readers: RwLock::new(None),
            state: StdMutex::new(State::Starting),
            newest: Arc::default(),
            running: Arc::default(),
            damaged: AtomicBool::new(false),
        })
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The folder the index stands in: its volume is the one that fills.
    fn folder(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    fn set_state(&self, state: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    async fn open_readers(&self) -> Result<(), Trouble> {
        let mut search = read_options(&self.file).connect().await.index("opening the index to search")?;
        let (newest, running) = (Arc::clone(&self.newest), Arc::clone(&self.running));
        search
            .lock_handle()
            .await
            .index("opening the index to search")?
            .set_progress_handler(1_000, move || newest.load(Ordering::Relaxed) == running.load(Ordering::Relaxed));
        let hits = read_options(&self.file).connect().await.index("opening the index to read")?;
        let mut marks = SqliteConnectOptions::new().in_memory(true).disable_statement_logging().connect().await.record("opening the marks")?;
        sqlx::query(&format!("CREATE VIRTUAL TABLE t USING fts5(text, tokenize = \"{TOKENIZE}\")"))
            .execute(&mut marks)
            .await
            .record("opening the marks")?;
        *self.readers.write().await = Some(Readers { search: Mutex::new(search), hits: Mutex::new(hits), marks: Mutex::new(marks) });
        Ok(())
    }

    /// Close and delete the file. The indexer's own connections are closed
    /// before this.
    async fn discard(&self) -> std::io::Result<()> {
        // A search that runs is stopped, so this does not wait for it.
        self.newest.fetch_add(1, Ordering::Relaxed);
        if let Some(readers) = self.readers.write().await.take() {
            for connection in [readers.search, readers.hits, readers.marks] {
                let _ = connection.into_inner().close().await;
            }
        }
        self.damaged.store(false, Ordering::Relaxed);
        // The file last: stopped before it is gone, the next start finds an
        // index without its log, never an old log beside a new file.
        for suffix in ["-wal", "-shm", ""] {
            let mut name = self.file.clone().into_os_string();
            name.push(suffix);
            // Windows deletes no file that is still open, and one can be for a
            // moment: sqlx only drops its connection to a file it finds to be
            // no database, and a virus scanner reads what is new.
            let mut tries = DELETE_TRIES;
            while let Err(e) = std::fs::remove_file(&name) {
                if e.kind() == std::io::ErrorKind::NotFound {
                    break;
                }
                tries -= 1;
                if tries == 0 {
                    return Err(e);
                }
                tokio::time::sleep(DELETE_REST).await;
            }
        }
        Ok(())
    }
}

/// How often the file's delete is tried, and the rest between two tries.
const DELETE_TRIES: u32 = 10;
const DELETE_REST: Duration = Duration::from_millis(100);

/// How text becomes words: letters and digits, without case or accents. No
/// stemming: with it `migrati` finds nothing while `migration` is typed. Other
/// forms of a word are added to the question instead.
const TOKENIZE: &str = "unicode61 remove_diacritics 2";

fn index_options(file: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(file)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        // Putting the first build together writes the whole index through its
        // log; the log's file is cut back to this afterwards.
        .pragma("journal_size_limit", "16777216")
        .disable_statement_logging()
}

/// A connection that cannot write: every one to the record, and the index's
/// readers.
fn read_options(file: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new().filename(file).read_only(true).busy_timeout(Duration::from_secs(5)).disable_statement_logging()
}
