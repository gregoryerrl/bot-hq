//! Whether whoever asked for a change may still have it made.
//!
//! A change that a classic session's controller asks for (`app_control`,
//! action `native`) is admitted on the classic side before the area is
//! asked. Between that and the change itself the area can wait: for a
//! task's turn, for the project's one activation, for a pause that is still
//! stopping sessions. The user's Pause of the controller's session, its
//! replacement or a grant taken back in that wait has to win. So whoever
//! asks on a controller's behalf asks [`under`] a question that can be put
//! again, and the area puts it again ([`still`]) where a change is about to
//! take effect: on its way in, and each time it has waited for a lock.
//!
//! The question is kept for the asking task alone (a task-local): nothing
//! is added to any signature, and what the window and bot-hq itself ask,
//! and a controller's reads, are asked under none, and are never refused
//! here. What a change hands on to another task is no longer under it.
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;

/// The question: `Ok` while whoever asked may still ask.
pub type StillMay = Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

tokio::task_local! {
    static STILL_MAY: StillMay;
}

/// Ask the area for something under `may`: every [`still`] on the way of
/// `asking` puts the question again.
pub async fn under<F: Future>(may: StillMay, asking: F) -> F::Output {
    STILL_MAY.scope(may, asking).await
}

/// Put the question again, when this was asked under one. A refusal ends
/// what was asked where it stands: nothing after it is done. Public for
/// what acts for the area outside it (the checkout's setup terminal, a
/// controller's typing into a task's terminal).
pub async fn still() -> anyhow::Result<()> {
    let Ok(may) = STILL_MAY.try_with(Arc::clone) else {
        return Ok(());
    };
    may().await.map_err(|refused| refused.context("nothing more of this was done: whoever asked for it may no longer ask"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Asked under no question, nothing is refused; under one, its answer at
    /// that moment decides, each time; and a task of its own is under none.
    #[tokio::test]
    async fn the_question_is_put_again_each_time_and_only_for_who_asked_under_it() {
        assert!(still().await.is_ok());
        let may = Arc::new(AtomicBool::new(true));
        let question: StillMay = {
            let may = Arc::clone(&may);
            Arc::new(move || {
                let may = Arc::clone(&may);
                Box::pin(async move { anyhow::ensure!(may.load(Ordering::SeqCst), "paused"); Ok(()) })
            })
        };
        under(question, async {
            assert!(still().await.is_ok());
            may.store(false, Ordering::SeqCst);
            let refused = format!("{:#}", still().await.unwrap_err());
            assert!(refused.contains("may no longer ask") && refused.ends_with("paused"), "{refused}");
            assert!(tokio::spawn(still()).await.unwrap().is_ok(), "another task was asked under this one's question");
        })
        .await;
        assert!(still().await.is_ok());
    }
}
