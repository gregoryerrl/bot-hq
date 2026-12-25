//! One migrated in-memory database, copied for every caller.
//!
//! The in-memory constructors ([`Storage::memory`], [`Storage::memory_bare`])
//! serve tests only, and nearly every test opens one. Running all migrations
//! for each cost more than the tests themselves, the more so on many threads:
//! SQLite's allocator takes one process-wide mutex for its memory statistics.
//! So a process migrates one database per constructor, keeps its bytes, and
//! copies them into the `:memory:` database each caller gets.
//!
//! It is compiled into the app, which never calls it: the tests under `tests/`
//! link the library as the app does, without `cfg(test)`.

use anyhow::{ensure, Context, Result};
use libsqlite3_sys as ffi;
use sqlx::sqlite::{LockedSqliteHandle, SqlitePool};
use std::ffi::CStr;
use std::ptr::NonNull;

const MAIN: &CStr = c"main";

/// A whole database as the bytes of its file. Never changed once made.
pub(super) struct Image(Box<[u8]>);

impl Image {
    /// The bytes of `pool`'s main database.
    pub(super) async fn of(pool: &SqlitePool) -> Result<Self> {
        let mut conn = pool.acquire().await?;
        let mut handle = conn.lock_handle().await?;
        serialize(&mut handle)
    }

    /// Make the empty main database of `pool`, which has one connection, a
    /// copy of this one. The connection keeps its own settings.
    pub(super) async fn copy_into(&self, pool: &SqlitePool) -> Result<()> {
        let mut conn = pool.acquire().await?;
        let mut handle = conn.lock_handle().await?;
        let source = Source::open(self)?;
        let copied = source.back_up_into(&mut handle);
        // The backup is finished by now, whatever came of it.
        let closed = source.close();
        copied.and(closed)
    }
}

fn check(code: i32, wanted: i32, what: &str) -> Result<()> {
    if code == wanted {
        return Ok(());
    }
    // SAFETY: SQLite returns a static NUL-terminated string for any code.
    let means = unsafe { CStr::from_ptr(ffi::sqlite3_errstr(code)) };
    anyhow::bail!("{what}: SQLite answered {code} ({})", means.to_string_lossy())
}

fn serialize(handle: &mut LockedSqliteHandle<'_>) -> Result<Image> {
    let mut len = 0;
    // SAFETY: the handle is locked, so nothing else uses the connection.
    // SQLite returns memory of its own, `len` bytes long, or null.
    let bytes = unsafe { ffi::sqlite3_serialize(handle.as_raw_handle().as_ptr(), MAIN.as_ptr(), &mut len, 0) };
    let bytes = NonNull::new(bytes).context("reading the migrated database's bytes: SQLite returned none")?;
    let copied = usize::try_from(len).map(|len| {
        // SAFETY: `bytes` points at `len` initialised bytes until it is freed below.
        unsafe { std::slice::from_raw_parts(bytes.as_ptr(), len) }.into()
    });
    // SAFETY: allocated by `sqlite3_serialize`, freed once, not used after.
    unsafe { ffi::sqlite3_free(bytes.as_ptr().cast()) };
    let image: Box<[u8]> = copied.context("the migrated database has no size")?;
    ensure!(!image.is_empty(), "the migrated database is empty");
    Ok(Image(image))
}

/// A private, read-only connection whose main database IS an image's bytes.
struct Source<'a> {
    db: NonNull<ffi::sqlite3>,
    /// The bytes the connection reads: they outlive it.
    _image: &'a Image,
}

impl<'a> Source<'a> {
    fn open(image: &'a Image) -> Result<Self> {
        let mut db = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name, a place for the handle, the default VFS.
        let code = unsafe {
            ffi::sqlite3_open_v2(c":memory:".as_ptr(), &mut db, ffi::SQLITE_OPEN_READWRITE, std::ptr::null())
        };
        // A failed open can still leave a handle to close: `Source` owns it from here.
        let source = Self { db: NonNull::new(db).context("opening the image: SQLite gave no connection")?, _image: image };
        check(code, ffi::SQLITE_OK, "opening the image")?;
        let len = i64::try_from(image.0.len())?;
        // SAFETY: SQLite takes a mutable pointer, but writes nothing through
        // it: READONLY makes every write to this database fail, and without
        // FREEONCLOSE and RESIZEABLE it neither frees nor moves the bytes. So
        // many threads can read one image. `_image` keeps it alive until the
        // connection is closed.
        let code = unsafe {
            ffi::sqlite3_deserialize(
                source.db.as_ptr(),
                MAIN.as_ptr(),
                image.0.as_ptr().cast_mut(),
                len,
                len,
                ffi::SQLITE_DESERIALIZE_READONLY,
            )
        };
        check(code, ffi::SQLITE_OK, "reading the image")?;
        Ok(source)
    }

    fn back_up_into(&self, handle: &mut LockedSqliteHandle<'_>) -> Result<()> {
        // SAFETY: two open connections: this one is private to its caller,
        // the other is locked for as long as `handle` lives.
        let backup = unsafe {
            ffi::sqlite3_backup_init(handle.as_raw_handle().as_ptr(), MAIN.as_ptr(), self.db.as_ptr(), MAIN.as_ptr())
        };
        let backup = NonNull::new(backup).context("copying the image: SQLite would not begin")?;
        // SAFETY: a live backup; -1 copies every page in one step.
        let stepped = unsafe { ffi::sqlite3_backup_step(backup.as_ptr(), -1) };
        // SAFETY: ends the backup once, also after a failed step.
        let finished = unsafe { ffi::sqlite3_backup_finish(backup.as_ptr()) };
        check(stepped, ffi::SQLITE_DONE, "copying the image")?;
        check(finished, ffi::SQLITE_OK, "finishing the image's copy")
    }

    fn close(self) -> Result<()> {
        let db = self.db;
        std::mem::forget(self);
        // SAFETY: open until here, and closed once: the value is forgotten.
        check(unsafe { ffi::sqlite3_close(db.as_ptr()) }, ffi::SQLITE_OK, "closing the image")
    }
}

impl Drop for Source<'_> {
    /// Only a source that failed to open comes here; that error is the one told.
    fn drop(&mut self) {
        // SAFETY: open until here, and never used again.
        unsafe { ffi::sqlite3_close(self.db.as_ptr()) };
    }
}

#[cfg(test)]
#[path = "memory_image_tests.rs"]
mod tests;
