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
//! bookkeeping, the Pause's own notices) is not.
use super::*;

/// What a fenced write is told when its session was paused (or paused and
/// resumed) after the action was admitted.
pub const COMMIT_FENCE_REFUSAL: &str = "This session was paused before this could take effect. \
     Nothing was done. End your turn; anything you were told stays in your context for your first \
     turn after Resume.";

/// The admission's own test: true while the action may still take effect.
#[derive(Clone)]
pub struct CommitFence(std::sync::Arc<dyn Fn() -> bool + Send + Sync>);

impl CommitFence {
    pub fn new(holds: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(holds))
    }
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

/// Does this task's fence (if any) still hold?
pub fn commit_fence_holds() -> bool {
    COMMIT_FENCE.try_with(|fence| fence.as_ref().is_none_or(|fence| (fence.0)())).unwrap_or(true)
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
