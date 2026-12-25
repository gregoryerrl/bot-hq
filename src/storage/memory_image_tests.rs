use crate::storage::{now_utc, Storage};
use sqlx::sqlite::SqlitePool;
use std::collections::BTreeMap;

/// The columns that hold WHEN a database was migrated and seeded, or how long
/// that took: the only ones in which a copy may differ from a database
/// migrated by itself. Named one by one, so that a new one is a decision.
const TIMES: &[(&str, &str)] = &[
    ("_sqlx_migrations", "execution_time"),
    ("_sqlx_migrations", "installed_on"),
    ("models", "created_at"),
    ("models", "updated_at"),
    ("projects", "created_at"),
    ("roles", "created_at"),
    ("roles", "updated_at"),
];

async fn column(pool: &SqlitePool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sql).fetch_all(pool).await.unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Every table with its columns, SQLite's own and the shadow tables included.
async fn tables(pool: &SqlitePool) -> BTreeMap<String, Vec<String>> {
    let mut all = BTreeMap::new();
    for table in column(pool, "SELECT name FROM sqlite_master WHERE type = 'table'").await {
        let columns = column(pool, &format!("SELECT name FROM pragma_table_xinfo('{table}') WHERE hidden <> 1")).await;
        assert!(!columns.is_empty(), "{table} has no columns");
        all.insert(table, columns);
    }
    all
}

/// Everything a database carries, one line each: its objects with their SQL,
/// every row of every table (a listed time shows only that it is there), its
/// header's numbers and its connection's settings.
async fn contents(pool: &SqlitePool) -> Vec<String> {
    let mut all = column(
        pool,
        "SELECT 'object ' || type || ' ' || name || ' on ' || tbl_name || ': ' || COALESCE(sql, 'no SQL') \
         FROM sqlite_master ORDER BY type, name",
    )
    .await;
    for (table, columns) in tables(pool).await {
        let mut parts: Vec<String> = columns
            .iter()
            .map(|c| match TIMES.contains(&(table.as_str(), c.as_str())) {
                true => format!("CASE WHEN \"{c}\" IS NULL THEN 'NULL' ELSE 'a time' END"),
                false => format!("typeof(\"{c}\") || ' ' || quote(\"{c}\")"),
            })
            .collect();
        let rowid: i64 = sqlx::query_scalar("SELECT wr = 0 FROM pragma_table_list WHERE schema = 'main' AND name = ?")
            .bind(&table)
            .fetch_one(pool)
            .await
            .unwrap();
        if rowid == 1 {
            parts.insert(0, "'rowid ' || rowid".into());
        }
        let row = parts.join(" || ' | ' || ");
        all.extend(column(pool, &format!("SELECT 'row of {table}: ' || {row} AS line FROM \"{table}\" ORDER BY line")).await);
    }
    // Not the count of pages, free ones included: SQLite stores a longer
    // `execution_time` in more bytes, so it can turn on how fast the
    // migrations ran.
    for pragma in [
        "user_version", "application_id", "encoding", "page_size", "auto_vacuum",
        "foreign_keys", "journal_mode", "synchronous", "busy_timeout", "locking_mode", "temp_store", "cache_size",
        "recursive_triggers", "defer_foreign_keys", "ignore_check_constraints", "legacy_alter_table",
        "secure_delete", "trusted_schema", "query_only", "cell_size_check",
    ] {
        // A pragma this SQLite answers with nothing says nothing on both sides.
        let rows = sqlx::query(&format!("PRAGMA {pragma}")).fetch_all(pool).await.unwrap();
        let value = rows.first().map(|row| {
            use sqlx::Row;
            row.try_get_unchecked::<String, _>(0).unwrap_or_else(|_| row.get_unchecked::<i64, _>(0).to_string())
        });
        all.push(format!("setting {pragma}: {value:?}"));
    }
    all
}

/// The columns whose value is a time of this run: `(table, column)`.
async fn columns_of_today(pool: &SqlitePool) -> Vec<(String, String)> {
    let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).format("%Y-%m-%d").to_string();
    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(2)).format("%Y-%m-%d").to_string();
    let mut found = Vec::new();
    for (table, columns) in tables(pool).await {
        for c in columns {
            let hits: i64 = sqlx::query_scalar(&format!(
                "SELECT COUNT(*) FROM \"{table}\" WHERE typeof(\"{c}\") = 'text' AND \"{c}\" GLOB '20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' \
                 AND \"{c}\" >= ? AND \"{c}\" < ?"
            ))
            .bind(&yesterday)
            .bind(&tomorrow)
            .fetch_one(pool)
            .await
            .unwrap();
            if hits > 0 {
                found.push((table.clone(), c));
            }
        }
    }
    found
}

/// `copy` is `migrated` but for the listed times, and sound in itself.
async fn assert_the_same(copy: &Storage, migrated: &Storage) {
    let (copied, own) = (contents(&copy.pool).await, contents(&migrated.pool).await);
    assert!(own.len() > 200, "only {} lines were compared", own.len());
    for (a, b) in copied.iter().zip(&own) {
        assert_eq!(a, b, "a copy differs from a database migrated by itself");
    }
    assert_eq!(copied.len(), own.len());
    // Both can be made within one second, where an unlisted time would match by luck.
    let listed = |found: &(String, String)| TIMES.contains(&(found.0.as_str(), found.1.as_str()));
    let unlisted: Vec<_> = columns_of_today(&migrated.pool).await.into_iter().filter(|c| !listed(c)).collect();
    assert_eq!(unlisted, [], "a seeded time is not in TIMES");
    assert_eq!(column(&copy.pool, "PRAGMA integrity_check").await, ["ok"]);
    assert!(sqlx::query("PRAGMA foreign_key_check").fetch_all(&copy.pool).await.unwrap().is_empty());
    // The setting works, not only reads as on.
    let orphan = sqlx::query("INSERT INTO messages (session_id, author, kind, content, created_at) VALUES ('no such session', 'user', 'text', 'x', ?)")
        .bind(now_utc())
        .execute(&copy.pool)
        .await
        .unwrap_err();
    assert!(orphan.to_string().contains("FOREIGN KEY constraint failed"), "{orphan}");
}

#[tokio::test]
async fn a_copied_test_world_is_the_one_the_migrations_and_the_preset_make() {
    assert_the_same(&Storage::memory().await.unwrap(), &Storage::migrated_memory().await.unwrap()).await;
}

#[tokio::test]
async fn a_copied_new_install_is_the_one_the_migrations_make() {
    assert_the_same(&Storage::memory_bare().await.unwrap(), &Storage::migrated_memory_bare().await.unwrap()).await;
}

/// A write to one copy reaches neither one made before it nor one made after.
#[tokio::test]
async fn copies_share_nothing() {
    let (before, written) = (Storage::memory().await.unwrap(), Storage::memory().await.unwrap());
    let untouched = contents(&before.pool).await;
    written.create_session("s1", "one", None).await.unwrap();
    sqlx::query("DELETE FROM roles").execute(&written.pool).await.unwrap();
    sqlx::query("CREATE TABLE extra (a)").execute(&written.pool).await.unwrap();
    let after = Storage::memory().await.unwrap();
    assert_ne!(contents(&written.pool).await, untouched);
    assert_eq!(contents(&before.pool).await, untouched);
    assert_eq!(contents(&after.pool).await, untouched);
}

/// A caller that goes away while it is being handed the one connection does
/// not take the database with it.
#[tokio::test]
async fn a_caller_that_goes_away_leaves_the_database_whole() {
    let storage = Storage::memory().await.unwrap();
    for gone in 0..100 {
        // Only a connection at rest can be handed out at the first poll.
        while storage.pool.num_idle() == 0 {
            tokio::task::yield_now().await;
        }
        drop(futures::poll!(Box::pin(storage.pool.acquire())));
        let tables = column(&storage.pool, "SELECT name FROM sqlite_master WHERE name = 'messages'").await;
        assert_eq!(tables, ["messages"], "after {gone} callers that left it whole");
    }
}
