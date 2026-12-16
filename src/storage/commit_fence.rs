//! The commit-point fence for a Pause (#216 A3, EYES 31ada6d1). A host action
//! a participant asked for is admitted only while its session is not paused —
//! but an admitted write can then wait for SQLite's writer, and a Pause can
//! land meanwhile. The writes that put an effect into the world (a gate's
//! card, a queued publication, a session document, an automatic run's claim)
//! therefore check the fence AGAIN once the writer is theirs: a `BEGIN
//! IMMEDIATE` transaction, the check, the write, the commit — nothing can
//! slip between the check and the write.
//!
//! The fence rides the task (`with_commit_fence`): the tool call, the hook
//! route or the claim that admitted the action installs it, and every fenced
//! write that task makes is checked. A write outside any fence (the app's own
//! bookkeeping, the Pause's own notices) is not. The fence is monotonic — a
//! Pause changes its generation for good — so once one write of an action is
//! refused, every later one is too: what the action did before the Pause
//! stands, nothing after it does, and the fence remembers that it refused
//! (`refused`), so the caller says so even where a refusal was swallowed.
use super::*;

/// What an action is told when its session was paused (or paused and
/// resumed) after the action was admitted, and a write of it was refused.
pub const COMMIT_FENCE_REFUSAL: &str = "This session was paused while this was being done. \
     Nothing of it took effect after the Pause. End your turn; anything you were told stays in \
     your context for your first turn after Resume.";

/// The admission's own test: true while the action may still take effect.
#[derive(Clone)]
pub struct CommitFence {
    holds: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl CommitFence {
    pub fn new(holds: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self { holds: std::sync::Arc::new(holds), refused: Default::default() }
    }

    /// Does the fence hold? A `false` is remembered as a refusal.
    pub fn check(&self) -> bool {
        let holds = (self.holds)();
        if !holds {
            self.refused.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        holds
    }

    /// This fence and `also`: a write holds only while both do (checked
    /// under the writer together). Shares the refusal record.
    pub fn also(self, also: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        let holds = self.holds;
        Self { holds: std::sync::Arc::new(move || holds() && also()), refused: self.refused }
    }

    /// Did a write under this fence meet it fallen?
    pub fn was_refused(&self) -> bool {
        self.refused.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The fence this task runs under, if any — to carry it into work the task
/// hands to another thread (`spawn_blocking`), where the task-local is gone.
pub fn current_commit_fence() -> Option<CommitFence> {
    COMMIT_FENCE.try_with(|fence| fence.clone()).ok().flatten()
}

/// Is `error` (anywhere in its chain) a fence refusal?
pub fn is_fenced_out(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.to_string().contains(COMMIT_FENCE_REFUSAL))
}

tokio::task_local! {
    static COMMIT_FENCE: Option<CommitFence>;
}

/// Run `f` with `fence` checked at every fenced write it makes. `None` keeps
/// the fence `f` runs under already, if any. A plain function on purpose:
/// the returned future holds `f` once (an `async fn` holding it in two
/// branches doubled the size of the tool dispatch's future in debug builds).
pub fn with_commit_fence<F: std::future::Future>(
    fence: Option<CommitFence>,
    f: F,
) -> tokio::task::futures::TaskLocalFuture<Option<CommitFence>, F> {
    let fence = fence.or_else(|| COMMIT_FENCE.try_with(|outer| outer.clone()).ok().flatten());
    COMMIT_FENCE.scope(fence, f)
}

/// Run `f` under no fence at all, whatever this task runs under: for the
/// cleanup of what a fenced action itself left (a card it withdraws once
/// its fence fell), which must never be refused by that fence.
pub fn without_commit_fence<F: std::future::Future>(f: F) -> tokio::task::futures::TaskLocalFuture<Option<CommitFence>, F> {
    COMMIT_FENCE.scope(None, f)
}

/// Does this task's fence (if any) still hold?
pub fn commit_fence_holds() -> bool {
    COMMIT_FENCE.try_with(|fence| fence.as_ref().is_none_or(CommitFence::check)).unwrap_or(true)
}

impl Storage {
    /// The writer, held, with this task's fence checked under it: write on
    /// the returned transaction and commit it. Refused with
    /// [`COMMIT_FENCE_REFUSAL`] when the fence no longer holds.
    pub(crate) async fn fenced_writer(&self) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        let tx = self.pool.begin_with("BEGIN IMMEDIATE").await.context("taking the writer")?;
        anyhow::ensure!(commit_fence_holds(), COMMIT_FENCE_REFUSAL);
        Ok(tx)
    }

    /// Execute one write statement on [`Self::fenced_writer`] and commit it.
    pub(crate) async fn fenced_execute<'q>(
        &self,
        query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    ) -> Result<sqlx::sqlite::SqliteQueryResult> {
        let mut tx = self.fenced_writer().await?;
        let done = query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(done)
    }
}

#[cfg(test)]
impl Storage {
    /// A migrated FILE database in `dir` with the test world's roles (as
    /// [`Storage::memory`]): a writer held on it blocks writes, never reads,
    /// so a test can hold the writer while the code under test reads on.
    pub(crate) async fn file_for_test(dir: &std::path::Path) -> Storage {
        let s = Storage::open(&dir.join("test.db")).await.unwrap();
        s.install_role_preset().await.unwrap();
        sqlx::query("UPDATE roles SET archived = 1 WHERE slug = 'agent'").execute(&s.pool).await.unwrap();
        s
    }

    /// Take the database writer and hold it until the returned transaction
    /// is committed or rolled back (explicitly: a dropped one may keep it).
    pub(crate) async fn hold_writer(&self) -> sqlx::Transaction<'static, sqlx::Sqlite> {
        self.pool.begin_with("BEGIN IMMEDIATE").await.unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fence is checked once the writer is ours: a fenced write that
    /// waited for a held writer, and whose fence fell meanwhile, writes
    /// nothing; an unfenced write after it goes through.
    #[tokio::test]
    async fn a_fenced_write_that_waited_for_the_writer_is_refused_when_its_fence_fell() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::file_for_test(dir.path()).await;
        storage.create_session("s1", "fence", None).await.unwrap();
        let open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let fence = CommitFence::new({
            let open = open.clone();
            move || open.load(std::sync::atomic::Ordering::SeqCst)
        });
        let writer = storage.hold_writer().await;
        let write = tokio::spawn({
            let storage = storage.clone();
            with_commit_fence(Some(fence), async move {
                storage.upsert_session_document("s1", "waited", "x", None).await
            })
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!write.is_finished(), "it waits for the writer");
        open.store(false, std::sync::atomic::Ordering::SeqCst);
        writer.commit().await.unwrap();
        let refused = write.await.unwrap().unwrap_err();
        assert!(refused.to_string().contains(COMMIT_FENCE_REFUSAL), "{refused:#}");
        assert!(storage.session_document_by_slug("s1", "waited").await.unwrap().is_none(), "nothing written");
        storage.upsert_session_document("s1", "unfenced", "y", None).await.unwrap();
        assert!(storage.session_document_by_slug("s1", "unfenced").await.unwrap().is_some());
    }
}
