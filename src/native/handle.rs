//! Who owns the native area's life: its own start, every command while it is
//! up, and its end.
//!
//! The area has workers of its own (a watcher, a server for the turn-end
//! hook, the clients of open task views) and a database that must be closed
//! whole when the app goes. None of that can be ended safely by whoever
//! happens to notice that the app is quitting. A start that is still waiting
//! for Claude Code, or a line being written into a task's file, may be under
//! way; the area's own start may be half done. So there is one owner, and it
//! is asked for everything:
//!
//! - **The start is counted, as a command is.** [`Handle::begin`] runs it.
//!   What it built is opened to commands in one step, and only if nobody has
//!   begun to close; otherwise it is handed to the closing, which ends it.
//! - **A command is let in only while the area is up** ([`Handle::admit`]).
//!   What it gets back keeps the area's end waiting until the command has
//!   let go of it: after its last write, not before.
//! - **There is one ending** ([`Handle::shut_down`]), whoever asks for it and
//!   however often. It is said before it waits for anything, so nothing new
//!   is let in. It then waits for every command and for the area's own
//!   start, ends the area, and keeps what came of it. All of that has one
//!   deadline. Running out of time is not a clean end, and after it the
//!   area's database is left open.
//! - **The ending is nobody's future.** It runs as a task of its own, so that
//!   a caller who gives up, or is cancelled, strands no other caller.
//!
//! The owner knows nothing of what it owns beyond [`Ends`].

use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::FutureExt;
use tokio::sync::{watch, OwnedRwLockReadGuard, RwLock};
use tokio::time::Instant;

/// How much longer than the ending's own time a caller waits for its word.
/// The ending stops waiting at its deadline, and still has to say what came
/// of it: a caller that gave up at the same instant would report a guess.
const FOR_THE_WORD: Duration = Duration::from_millis(250);

/// Something that was started and can be ended: what a [`Handle`] owns.
pub trait Ends: Send + Sync + 'static {
    /// End all of it, in its own order, by `deadline`. `Ok` only when
    /// everything has ended, with what was left as it was, in words. `Err`
    /// when something would not end, with what.
    fn end(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<String>, String>>;
}

/// How the area's end went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// All of it ended in time, and nothing of it is open any more. With
    /// what was left as it was (a client that would not leave, say).
    Clean(Vec<String>),
    /// Not all of it: what was still under way when the time was up, or
    /// what would not end. The area's database was not closed.
    Incomplete(String),
}

/// Why a command was not let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotNow {
    /// The area's own start has not finished.
    Starting,
    /// The area could not be started in this run of the app, and why.
    Unavailable(String),
    /// The app is closing, or has closed the area.
    Closing,
}

impl fmt::Display for NotNow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotNow::Starting => write!(f, "native tasks are still starting; try again in a moment"),
            NotNow::Unavailable(why) => write!(f, "native tasks are not available in this run of bot-hq: {why}"),
            NotNow::Closing => write!(f, "bot-hq is closing"),
        }
    }
}

impl std::error::Error for NotNow {}

/// Where the area stands, for whoever shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    Starting,
    Ready,
    Unavailable(String),
    /// The ending has begun and is not over.
    Closing,
    Closed(Ended),
}

/// A command that was let in: the area, and the count that keeps the area's
/// end waiting for this command. Held to the command's last write.
pub struct Admitted<A> {
    area: Arc<A>,
    _counted: OwnedRwLockReadGuard<()>,
}

impl<A> Deref for Admitted<A> {
    type Target = A;

    fn deref(&self) -> &A {
        &self.area
    }
}

/// What the area's own start asks before each thing it starts: whether the
/// area is still wanted.
#[derive(Clone)]
pub struct Wanted(watch::Receiver<bool>);

impl Wanted {
    /// `false` once the app has begun to close: start nothing more, end
    /// what was started, and give up.
    pub fn still(&self) -> bool {
        !*self.0.borrow()
    }

    /// For the tests of what a start does with the answer.
    #[cfg(test)]
    pub(in crate::native) fn told(closing: bool) -> Self {
        Self(watch::channel(closing).1)
    }

    /// The same, with the way to say the closing word later.
    #[cfg(test)]
    pub(in crate::native) fn to_be_told() -> (watch::Sender<bool>, Self) {
        let (word, heard) = watch::channel(false);
        (word, Self(heard))
    }
}

enum Phase<A> {
    Starting,
    Ready(Arc<A>),
    Unavailable(String),
    Stopping,
    Stopped(Ended),
}

pub struct Handle<A> {
    phase: Mutex<Phase<A>>,
    /// One count for each command that was let in, and one for the area's
    /// own start. Whoever holds the lock alone knows that there are none.
    counts: Arc<RwLock<()>>,
    /// The closing word, for the area's own start to ask after.
    closing: watch::Sender<bool>,
    /// What the area's own start had built when it found the app closing.
    handed: Mutex<Option<Arc<A>>>,
    /// What came of the one ending.
    ended: watch::Sender<Option<Ended>>,
    begun: AtomicBool,
    /// Between the two steps of letting a command in, for the tests.
    #[cfg(test)]
    between_the_steps: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl<A: Ends> Handle<A> {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::new(Phase::Starting),
            counts: Arc::default(),
            closing: watch::Sender::new(false),
            handed: Mutex::default(),
            ended: watch::Sender::new(None),
            begun: AtomicBool::new(false),
            #[cfg(test)]
            between_the_steps: Mutex::default(),
        })
    }

    fn phase(&self) -> MutexGuard<'_, Phase<A>> {
        self.phase.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Be counted, as whoever must be waited for by the ending. Never waited
    /// for: there is no count once the ending holds the lock, or waits for
    /// it.
    fn count(&self) -> Option<OwnedRwLockReadGuard<()>> {
        Arc::clone(&self.counts).try_read_owned().ok()
    }

    /// Where the area stands.
    pub fn standing(&self) -> Standing {
        match &*self.phase() {
            Phase::Starting => Standing::Starting,
            Phase::Ready(_) => Standing::Ready,
            Phase::Unavailable(why) => Standing::Unavailable(why.clone()),
            Phase::Stopping => Standing::Closing,
            Phase::Stopped(ended) => Standing::Closed(ended.clone()),
        }
    }

    /// Run the area's own start, once. `build` is counted like a command:
    /// the ending waits for it. It is given [`Wanted`] to ask before each
    /// thing it starts, and ends what it had started itself when it gives
    /// up with an error.
    ///
    /// What it built is opened to commands only if nobody has begun to
    /// close; otherwise the closing ends it. A start that breaks off leaves
    /// the area unavailable, as one that fails does.
    pub fn begin<F, Fut>(self: &Arc<Self>, build: F)
    where
        F: FnOnce(Wanted) -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, String>> + Send + 'static,
    {
        if self.begun.swap(true, Ordering::SeqCst) {
            return;
        }
        // Counted first, and only then a look at where the area stands: an ending that begins
        // after this look waits for this count.
        let Some(counted) = self.count() else {
            return;
        };
        if !matches!(*self.phase(), Phase::Starting) {
            return;
        }
        let owner = Arc::clone(self);
        let wanted = Wanted(self.closing.subscribe());
        tokio::spawn(async move {
            let built = std::panic::AssertUnwindSafe(async move { build(wanted).await }).catch_unwind().await;
            let built = built.unwrap_or_else(|broke| {
                let said = broke.downcast_ref::<&str>().map(|said| said.to_string()).or_else(|| broke.downcast_ref::<String>().cloned());
                Err(format!("its start broke off{}", said.map(|said| format!(": {said}")).unwrap_or_default()))
            });
            {
                // One step, under the lock the ending takes to say its word.
                let mut phase = owner.phase();
                let still_starting = matches!(*phase, Phase::Starting);
                match built {
                    Ok(area) if still_starting => *phase = Phase::Ready(Arc::new(area)),
                    // The app is closing: what was built is the ending's to end.
                    Ok(area) => *owner.handed.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(area)),
                    Err(why) if still_starting => *phase = Phase::Unavailable(why),
                    Err(_) => {}
                }
            }
            drop(counted);
        });
    }

    /// Let a command in, if the area is up. The count is held by what is
    /// returned.
    ///
    /// The count is taken first, and where the area stands is looked at
    /// after: an ending that begins after the look waits for the count, and
    /// one that began before it is seen. The other way round, an ending
    /// could begin and be over between the look and the count.
    pub fn admit(&self) -> Result<Admitted<A>, NotNow> {
        let counted = self.count();
        #[cfg(test)]
        {
            let pause = self.between_the_steps.lock().unwrap().clone();
            if let Some(pause) = pause {
                pause();
            }
        }
        match (&*self.phase(), counted) {
            (Phase::Ready(area), Some(counted)) => Ok(Admitted { area: Arc::clone(area), _counted: counted }),
            (Phase::Starting, _) => Err(NotNow::Starting),
            (Phase::Unavailable(why), _) => Err(NotNow::Unavailable(why.clone())),
            _ => Err(NotNow::Closing),
        }
    }

    /// End the area, within `budget` for all of it, and say how that went.
    /// The first call begins the one ending, under its own budget; every
    /// later call waits for the same ending and gets the same answer. A
    /// caller that goes away takes nothing with it. A caller waits for its
    /// own budget and a moment more ([`FOR_THE_WORD`]), and no longer.
    pub async fn shut_down(self: &Arc<Self>, budget: Duration) -> Ended {
        let mut ended = self.ended.subscribe();
        {
            // The word is said before anything is waited for.
            let mut phase = self.phase();
            if !matches!(*phase, Phase::Stopping | Phase::Stopped(_)) {
                let was = std::mem::replace(&mut *phase, Phase::Stopping);
                self.closing.send_replace(true);
                let (owner, deadline) = (Arc::clone(self), Instant::now() + budget);
                tokio::spawn(async move {
                    let came = owner.ending(was, deadline).await;
                    *owner.phase() = Phase::Stopped(came.clone());
                    owner.ended.send_replace(Some(came));
                });
            }
        }
        if let Ok(Ok(came)) = tokio::time::timeout(budget + FOR_THE_WORD, ended.wait_for(Option::is_some)).await {
            if let Some(came) = came.clone() {
                return came;
            }
        }
        Ended::Incomplete("the area's ending had not said what came of it when this caller's time was up".into())
    }

    /// The one ending, with one deadline for all of it: every command and
    /// the area's own start, then the area itself.
    async fn ending(&self, was: Phase<A>, deadline: Instant) -> Ended {
        // Alone with the lock: no command is in, and the area's own start is over.
        let Ok(_alone) = tokio::time::timeout_at(deadline, self.counts.write()).await else {
            return Ended::Incomplete("a command, or the area's own start, was still under way when the time for ending was up".into());
        };
        let area = match was {
            Phase::Ready(area) => Some(area),
            _ => self.handed.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take(),
        };
        let Some(area) = area else {
            return Ended::Clean(Vec::new());
        };
        match tokio::time::timeout_at(deadline, area.end(deadline)).await {
            Ok(Ok(left)) => Ended::Clean(left),
            Ok(Err(why)) => Ended::Incomplete(why),
            Err(_) => Ended::Incomplete("the area was still ending when the time for it was up".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    const NOTE: &str = "one client was left running";

    /// An area that can be ended: it counts how often it was, can take its
    /// time over it, and can say that it would not end.
    #[derive(Default)]
    struct Stand {
        ended: Arc<AtomicUsize>,
        takes: Duration,
        refuses: Option<&'static str>,
    }

    impl Ends for Stand {
        fn end(&self, _deadline: Instant) -> BoxFuture<'_, Result<Vec<String>, String>> {
            Box::pin(async move {
                self.ended.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.takes).await;
                match self.refuses {
                    Some(why) => Err(why.to_string()),
                    None => Ok(vec![NOTE.to_string()]),
                }
            })
        }
    }

    fn clean() -> Ended {
        Ended::Clean(vec![NOTE.to_string()])
    }

    /// Wait for `holds`, for two seconds at most.
    async fn eventually(what: &str, holds: impl Fn() -> bool) {
        let limit = Instant::now() + Duration::from_secs(2);
        while !holds() {
            assert!(Instant::now() < limit, "never came about: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// An area that is up, and how often it was ended.
    async fn up(stand: Stand) -> (Arc<Handle<Stand>>, Arc<AtomicUsize>) {
        let ended = Arc::clone(&stand.ended);
        let handle = Handle::new();
        handle.begin(move |_| async move { Ok(stand) });
        eventually("the area is up", || handle.standing() == Standing::Ready).await;
        (handle, ended)
    }

    /// `task`'s answer, or a failure when it does not come in two seconds.
    async fn in_time<T>(what: &str, task: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap_or_else(|_| panic!("never ended: {what}"))
    }

    /// A command is let in only while the area is up: not while it starts,
    /// not after its end, and never when it could not be started, which is
    /// then said with the reason. The area is started once.
    #[tokio::test]
    async fn a_command_is_let_in_only_while_the_area_is_up() {
        let handle = Handle::<Stand>::new();
        assert!(matches!(handle.admit(), Err(NotNow::Starting)));
        let (go, held) = oneshot::channel::<()>();
        let wanted_at_start = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&wanted_at_start);
        handle.begin(move |wanted| async move {
            held.await.ok();
            *seen.lock().unwrap() = Some(wanted.still());
            Ok(Stand::default())
        });
        assert!(matches!(handle.admit(), Err(NotNow::Starting)), "a command was let in while the area was still starting");
        assert_eq!(handle.standing(), Standing::Starting);
        // The area is started once: a second asking starts nothing.
        let again = Arc::new(AtomicBool::new(false));
        let mark = Arc::clone(&again);
        handle.begin(move |_| async move {
            mark.store(true, Ordering::SeqCst);
            Ok(Stand::default())
        });
        go.send(()).unwrap();
        eventually("the area is up", || handle.standing() == Standing::Ready).await;
        assert_eq!(*wanted_at_start.lock().unwrap(), Some(true));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!again.load(Ordering::SeqCst), "the area was started a second time");
        drop(handle.admit().expect("the area is up"));
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, clean());
        assert!(matches!(handle.admit(), Err(NotNow::Closing)), "a command was let into an area that has ended");
        assert_eq!(handle.standing(), Standing::Closed(clean()));

        // An area that could not be started says why, and has nothing to end.
        let handle = Handle::<Stand>::new();
        handle.begin(|_| async { Err("its database was written by another build".to_string()) });
        eventually("the start has failed", || handle.standing() != Standing::Starting).await;
        assert_eq!(handle.admit().err(), Some(NotNow::Unavailable("its database was written by another build".into())));
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ended::Clean(vec![]));
        assert!(matches!(handle.admit(), Err(NotNow::Closing)));
    }

    /// The area's own start is waited for like a command. One that is still
    /// under way when the app closes is told so, opens nothing to commands,
    /// and what it had built is ended by the closing.
    #[tokio::test]
    async fn a_start_that_was_under_way_when_the_app_closed_is_ended_and_lets_nobody_in() {
        let handle = Handle::<Stand>::new();
        let ended = Arc::new(AtomicUsize::new(0));
        let (go, held) = oneshot::channel::<()>();
        let wanted_at_end = Arc::new(Mutex::new(None));
        let (seen, counter) = (Arc::clone(&wanted_at_end), Arc::clone(&ended));
        handle.begin(move |wanted| async move {
            held.await.ok();
            *seen.lock().unwrap() = Some(wanted.still());
            Ok(Stand { ended: counter, ..Stand::default() })
        });
        let closing = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(2)).await }
        });
        eventually("the ending has begun", || handle.standing() != Standing::Starting).await;
        assert!(matches!(handle.admit(), Err(NotNow::Closing)));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!closing.is_finished(), "the ending did not wait for the area's own start");
        assert_eq!(handle.standing(), Standing::Closing);
        go.send(()).unwrap();
        assert_eq!(in_time("the ending", closing).await.unwrap(), clean(), "what the start had built was not ended");
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert_eq!(*wanted_at_end.lock().unwrap(), Some(false), "the area's own start was not told that the app is closing");
        assert!(matches!(handle.admit(), Err(NotNow::Closing)), "an area that was handed to the closing was opened to commands");
        assert_eq!(handle.standing(), Standing::Closed(clean()));
    }

    /// The area is ended only after every command that was let in has let
    /// go, and nothing new is let in meanwhile.
    #[tokio::test]
    async fn the_area_is_ended_only_after_every_command_that_was_let_in() {
        let (handle, ended) = up(Stand::default()).await;
        let admitted = handle.admit().expect("the area is up");
        let closing = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(2)).await }
        });
        eventually("the ending has begun", || handle.standing() != Standing::Ready).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(ended.load(Ordering::SeqCst), 0, "the area was ended under a command");
        assert_eq!(handle.standing(), Standing::Closing);
        assert!(matches!(handle.admit(), Err(NotNow::Closing)), "a command was let in while the area was closing");
        drop(admitted);
        assert_eq!(in_time("the ending", closing).await.unwrap(), clean());
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }

    /// Running out of time is not a clean end. A command that does not let
    /// go in time leaves the area as it is (its database stays open), and
    /// that is what every later asking is told too. The time is one for
    /// all of it: the commands and the area's own end share it.
    #[tokio::test]
    async fn running_out_of_time_is_not_a_clean_end() {
        let short = Duration::from_millis(100);
        let (handle, ended) = up(Stand::default()).await;
        let admitted = handle.admit().expect("the area is up");
        let began = Instant::now();
        let came = handle.shut_down(short).await;
        assert!(matches!(&came, Ended::Incomplete(why) if why.contains("command")), "{came:?}");
        assert!(began.elapsed() < Duration::from_secs(1), "the ending took {:?}", began.elapsed());
        assert_eq!((ended.load(Ordering::SeqCst), handle.standing()), (0, Standing::Closed(came.clone())), "an area with a command in it was ended");
        drop(admitted);
        assert_eq!(handle.shut_down(short).await, came, "a second asking began a second ending");
        assert_eq!(ended.load(Ordering::SeqCst), 0);

        // An area whose own end takes longer than there is.
        let (handle, _) = up(Stand { takes: Duration::from_secs(5), ..Stand::default() }).await;
        let began = Instant::now();
        assert!(matches!(handle.shut_down(short).await, Ended::Incomplete(_)));
        assert!(began.elapsed() < Duration::from_secs(1), "the area's end was given time of its own: {:?}", began.elapsed());

        // A command that lets go late and an end that takes a while: each within the time, both together not.
        let (handle, _) = up(Stand { takes: Duration::from_millis(150), ..Stand::default() }).await;
        let admitted = handle.admit().expect("the area is up");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(admitted);
        });
        let came = handle.shut_down(Duration::from_millis(250)).await;
        assert!(matches!(came, Ended::Incomplete(_)), "each stage was given the whole time: {came:?}");

        // An area that says it would not end.
        let (handle, _) = up(Stand { refuses: Some("the watcher is still working"), ..Stand::default() }).await;
        assert_eq!(handle.shut_down(Duration::from_secs(1)).await, Ended::Incomplete("the watcher is still working".into()));
    }

    /// There is one ending, whoever asks and however often, and it is
    /// nobody's own: the first to ask may go away, and the others still get
    /// their answer.
    #[tokio::test]
    async fn two_ways_out_share_one_ending_and_the_first_may_go_away() {
        let (handle, ended) = up(Stand { takes: Duration::from_millis(100), ..Stand::default() }).await;
        let first = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(2)).await }
        });
        eventually("the ending has begun", || handle.standing() == Standing::Closing).await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(in_time("the second asking", handle.shut_down(Duration::from_secs(2))).await, clean(), "the first caller took the ending with it");
        assert_eq!(ended.load(Ordering::SeqCst), 1);

        let (handle, ended) = up(Stand { takes: Duration::from_millis(20), ..Stand::default() }).await;
        let (a, b) = in_time("two askings at once", async { tokio::join!(handle.shut_down(Duration::from_secs(2)), handle.shut_down(Duration::from_secs(2))) }).await;
        assert_eq!((a, b, ended.load(Ordering::SeqCst)), (clean(), clean(), 1), "the area was ended twice, or its two askers were told different things");
    }

    /// Nothing is started once the app is closing.
    #[tokio::test]
    async fn nothing_is_started_once_the_app_is_closing() {
        let handle = Handle::<Stand>::new();
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ended::Clean(vec![]));
        let ran = Arc::new(AtomicBool::new(false));
        let mark = Arc::clone(&ran);
        handle.begin(move |_| async move {
            mark.store(true, Ordering::SeqCst);
            Ok(Stand::default())
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!ran.load(Ordering::SeqCst), "the area was started after the app had begun to close");
        assert!(matches!(handle.admit(), Err(NotNow::Closing)));
        assert_eq!(handle.standing(), Standing::Closed(Ended::Clean(vec![])));
    }

    /// A start that breaks off leaves the area unavailable, with a word of
    /// why, and not "starting" for good.
    #[tokio::test]
    async fn a_start_that_breaks_off_leaves_the_area_unavailable() {
        let handle = Handle::<Stand>::new();
        handle.begin(|_| async {
            if true {
                panic!("the stand-in start breaks off (this panic is the test's)");
            }
            Ok(Stand::default())
        });
        eventually("the start is over", || handle.standing() != Standing::Starting).await;
        assert!(matches!(handle.admit(), Err(NotNow::Unavailable(why)) if why.contains("broke off")), "{:?}", handle.standing());
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ended::Clean(vec![]));
    }

    /// A command that asks to be let in at the very moment the app begins
    /// to close is either waited for or refused: it is never let into an
    /// area that has ended meanwhile. The count is taken first, and where
    /// the area stands is looked at after.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_is_never_let_into_an_area_that_ended_while_it_asked() {
        let (handle, ended) = up(Stand::default()).await;
        let (at_the_step, reached) = std::sync::mpsc::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        *handle.between_the_steps.lock().unwrap() = Some(Arc::new(move || {
            at_the_step.send(()).ok();
            wait.lock().unwrap().recv_timeout(Duration::from_secs(5)).ok();
        }));
        let asking = tokio::task::spawn_blocking({
            let handle = Arc::clone(&handle);
            move || handle.admit().map(|_| ())
        });
        tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(5))).await.unwrap().expect("the command never asked");
        // The command is between its two steps. Now the app closes.
        *handle.between_the_steps.lock().unwrap() = None;
        let mut closing = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(2)).await }
        });
        eventually("the ending has begun", || handle.standing() != Standing::Ready).await;
        // An ending that does not wait for the command is over by now.
        let over = tokio::time::timeout(Duration::from_millis(150), &mut closing).await.is_ok();
        go.send(()).unwrap();
        let let_in = asking.await.unwrap();
        assert!(!(over && let_in.is_ok()), "a command was let into an area that had ended while it asked");
        assert_eq!(let_in.err(), Some(NotNow::Closing));
        if !over {
            assert_eq!(in_time("the ending", closing).await.unwrap(), clean());
        }
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }
}
