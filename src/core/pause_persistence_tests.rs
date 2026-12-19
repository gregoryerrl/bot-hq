//! A classic session's Pause kept across a relaunch (#199): the record the
//! running app writes and clears, and what a boot does with it.
use super::*;
use crate::core::Authored;

async fn channel_says(f: &Fixture, needle: &str) -> bool {
    let rows: Vec<String> = sqlx::query_scalar("SELECT content FROM messages WHERE session_id = 's1'")
        .fetch_all(f.state.storage.pool())
        .await
        .unwrap();
    rows.iter().any(|r| r.contains(needle))
}

/// The public Pause stores who paused, when, and whose turn it cut; the
/// Resume button and the user's Send each release it and delete the row.
#[tokio::test]
async fn a_pause_is_stored_with_its_holder_and_a_resume_or_a_send_clears_it() {
    for release in ["resume", "send"] {
        let f = driver_fixture(true).await;
        f.state.storage.set_current_turn("s1", Some(f.rows[0].id)).await;
        f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
        let row = f.state.storage.pause_of("s1").await.unwrap().expect("the Pause is stored");
        assert_eq!(row.paused_by, crate::storage::PAUSED_BY_USER);
        assert_eq!(row.turn_participant_id, Some(f.rows[0].id));
        assert!(!row.carried);
        // The escalation settles off-thread; the stored reading follows it.
        let activity = f.state.sessions.lock().await["s1"].activity.clone();
        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let stored = f.state.storage.pause_of("s1").await.unwrap().map(|r| r.state);
                if stored.as_deref() == Some(crate::core::activity::PAUSE_AT_REST)
                    && activity.pause_detail() == Some(crate::core::activity::PAUSE_AT_REST)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(settled.is_ok(), "{release}: the stored reading reached at_rest");
        match release {
            "resume" => f.state.resume_session("s1").await.unwrap(),
            _ => f.state.broadcast("s1", "steer", Authored::ByUser).await.unwrap(),
        }
        assert!(!activity.is_paused(), "{release}: released");
        assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None, "{release}: the row is gone");
        f.end().await;
    }
}

/// When the row cannot be written the Pause still holds, and the channel
/// says it lives in memory only (the DRIVER's note on the plan).
#[tokio::test]
async fn a_pause_that_cannot_be_stored_holds_and_says_so() {
    let f = driver_fixture(true).await;
    // A closed row takes no Pause record; the live roster still pauses.
    sqlx::query("UPDATE sessions SET closed_at = '2026-12-19T00:00:00Z' WHERE id = 's1'")
        .execute(f.state.storage.pool())
        .await
        .unwrap();
    f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    assert!(activity.is_paused());
    assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None);
    assert!(channel_says(&f, "kept in memory only").await);
    activity.set_paused(false);
    f.end().await;
}

/// A Resume whose stored Pause cannot be deleted is refused and the Pause
/// stands (EYES, 4th review of C2): nothing is dealt, the row stays, and a
/// relaunch would find exactly the Pause the session is still in. Once the
/// database accepts the delete, Resume works.
#[tokio::test]
async fn a_resume_whose_stored_pause_cannot_be_deleted_keeps_the_pause() {
    let f = driver_fixture(true).await;
    f.state.cancel_and_escalate("s1", crate::storage::now_utc()).await.unwrap();
    let activity = f.state.sessions.lock().await["s1"].activity.clone();
    assert!(f.state.storage.pause_of("s1").await.unwrap().is_some());
    sqlx::query("CREATE TRIGGER refuse_delete BEFORE DELETE ON session_pauses BEGIN SELECT RAISE(ABORT, 'refused'); END")
        .execute(f.state.storage.pool())
        .await
        .unwrap();
    for attempt in ["resume", "send"] {
        let refused = match attempt {
            "resume" => f.state.resume_session("s1").await,
            _ => f.state.broadcast("s1", "steer", Authored::ByUser).await,
        };
        assert!(refused.unwrap_err().to_string().contains("stays paused"), "{attempt}");
        assert!(activity.is_paused(), "{attempt}: the Pause stands");
        assert!(f.state.storage.pause_of("s1").await.unwrap().is_some(), "{attempt}: the row stays");
        assert!(!channel_says(&f, "steer").await, "{attempt}: nothing was posted");
    }
    sqlx::query("DROP TRIGGER refuse_delete").execute(f.state.storage.pool()).await.unwrap();
    f.state.resume_session("s1").await.unwrap();
    assert!(!activity.is_paused());
    assert_eq!(f.state.storage.pause_of("s1").await.unwrap(), None);
    f.end().await;
}
