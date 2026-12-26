//! Which pool a slow wait for a database connection was for, and how many
//! waited (feedback #302). sqlx warns of each such wait by itself and names no
//! pool; the app has two, the classic database's and the planner's.
//!
//! A pool made with [`named`] leaves its name on the thread at the moment it
//! hands a connection out. sqlx 0.8.6 writes its warning right after that, in
//! the same poll, so [`SlowWaits`], a layer of the log, reads whose it is there.
//! It gathers for a second and writes ONE line; sqlx's own lines stay. What it
//! counts are waits past sqlx's threshold (two seconds) that ended with a
//! connection: not everyone in line, and none that timed out. `connections` is
//! how many the pool may have, not how many it had.
use sqlx::sqlite::SqlitePoolOptions;
use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer};

/// Where sqlx writes that a wait was slow.
const ACQUIRE: &str = "sqlx::pool::acquire";
const GATHERED_FOR: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq)]
struct Pool {
    name: &'static str,
    connections: u32,
}

thread_local! {
    static HANDED_OUT_BY: Cell<Option<Pool>> = const { Cell::new(None) };
}

/// `options` of a pool whose slow waits are told by `name`. Its last call: it
/// reads how many connections the pool may have.
pub(crate) fn named(options: SqlitePoolOptions, name: &'static str) -> SqlitePoolOptions {
    let pool = Pool { name, connections: options.get_max_connections() };
    options
        .after_connect(move |_, _| {
            Box::pin(async move {
                HANDED_OUT_BY.set(Some(pool));
                Ok(())
            })
        })
        .before_acquire(move |_, _| {
            Box::pin(async move {
                HANDED_OUT_BY.set(Some(pool));
                Ok(true)
            })
        })
}

struct Waits {
    pool: Pool,
    count: usize,
    longest: f64,
}

/// The layer that adds the pool's name; see the module.
#[derive(Clone, Default)]
pub struct SlowWaits(Arc<Mutex<Vec<Waits>>>);

impl SlowWaits {
    /// Whether this wait is the pool's first in its second.
    fn add(&self, pool: Pool, secs: f64) -> bool {
        let mut gathered = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waits) = gathered.iter_mut().find(|waits| waits.pool == pool) {
            waits.count += 1;
            waits.longest = waits.longest.max(secs);
            return false;
        }
        gathered.push(Waits { pool, count: 1, longest: secs });
        true
    }

    fn tell(&self, pool: Pool) {
        let waits = {
            let mut gathered = self.0.lock().unwrap_or_else(|e| e.into_inner());
            gathered.iter().position(|waits| waits.pool == pool).map(|at| gathered.swap_remove(at))
        };
        if let Some(Waits { pool, count, longest }) = waits {
            tracing::warn!(pool = pool.name, connections = pool.connections, waits = count, longest_secs = longest, "slow waits for a database connection");
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for SlowWaits {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != ACQUIRE || *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let Some(pool) = HANDED_OUT_BY.get() else { return };
        let mut secs = Secs(0.0);
        event.record(&mut secs);
        if self.add(pool, secs.0) {
            // sqlx waits on tokio's clock, so there is a runtime here.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let gathered = self.clone();
                runtime.spawn(async move {
                    tokio::time::sleep(GATHERED_FOR).await;
                    gathered.tell(pool);
                });
            }
        }
    }
}

/// How long the wait was, as sqlx spells it.
struct Secs(f64);

impl Visit for Secs {
    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "aquired_after_secs" {
            self.0 = value;
        }
    }
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting::diag::tests::{ask_every_subscriber, Captured};
    use tracing_subscriber::layer::SubscriberExt;

    /// Guards the order inside sqlx this rests on, on both ways a pool hands a
    /// connection out: a new one and one that was idle.
    #[tokio::test]
    async fn slow_waits_are_told_in_one_line_with_their_pool() {
        ask_every_subscriber();
        let log = Captured::default();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(log.clone()))
                .with(SlowWaits::default()),
        );
        let options = || SqlitePoolOptions::new().max_connections(1).acquire_slow_threshold(Duration::from_millis(50));
        let one = named(options(), "the first").connect("sqlite::memory:").await.unwrap();
        let other = named(options(), "the second").connect("sqlite::memory:").await.unwrap();
        let held = one.acquire().await.unwrap();
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let pool = one.clone();
                tokio::spawn(async move { drop(pool.acquire().await.unwrap()) })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(120)).await;
        // The other pool hands one out in between, without a wait.
        drop(other.acquire().await.unwrap());
        drop(held);
        for one in waiting {
            one.await.unwrap();
        }
        tokio::time::sleep(GATHERED_FOR + Duration::from_millis(300)).await;
        let log = log.text();
        let told: Vec<_> = log.lines().filter(|line| line.contains("slow waits for a database connection")).collect();
        assert_eq!(told.len(), 1, "{log}");
        assert!(told[0].contains("pool=\"the first\" connections=1 waits=3 longest_secs="), "{log}");
        let longest = told[0].split("longest_secs=").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap();
        assert!(longest.parse::<f64>().unwrap() >= 0.05, "{log}");
        assert_eq!(log.matches("exceeded slow threshold").count(), 3, "sqlx's own lines stay: {log}");
    }
}
