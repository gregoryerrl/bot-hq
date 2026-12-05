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
//!   deadline. Running out of time is not a clean end.
//! - **The ending is nobody's future.** It runs as a task of its own, so that
//!   a caller who gives up, or is cancelled, strands no other caller.
//! - **What the ending had to leave is still its own.** When its time is up
//!   it says so, and what it said stays said. It then waits, on nobody's
//!   time, for whatever was still under way: an area that was in use, or
//!   that a late start hands over, is ended once nobody is in it. An area
//!   that came up after the ending is never opened to commands.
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

/// How long an area gets to end when it is ended after the ending's own
/// time: nobody waits for it then, and it is not waited for longer.
const RETIRING: Duration = Duration::from_secs(30);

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
    /// Not all of it is known to have ended: what was still under way when
    /// the time was up, what would not end, or that the end broke off. The
    /// area's database is then left open, unless the time ran out while it
    /// was being closed.
    Incomplete(String),
}

/// A caller's own time for [`Handle::shut_down`] is up, and the ending has
/// not said what came of it. This is not the ending's word: the ending goes
/// on, and whoever asks later is told what it came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoWordYet;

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

/// How the app's exit found the area's end, in words for the app's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitWord {
    /// Whether all of the area is known to have ended by now.
    pub whole: bool,
    pub text: String,
}

/// The ending's word, and what came of ending afterwards what it had to
/// leave, as the app's exit says them.
fn exit_word(came: Result<Ended, NoWordYet>, late: Option<Ended>) -> ExitWord {
    let left = |left: &[String]| if left.is_empty() { String::new() } else { format!(", and left as it was: {}", left.join("; ")) };
    let (mut whole, mut text) = match &came {
        Ok(Ended::Clean(notes)) => (true, format!("the native area has ended{}", left(notes))),
        Ok(Ended::Incomplete(why)) => (false, format!("not all of the native area is known to have ended: {why}")),
        // Nothing is promised of what comes after: once the app has gone, nothing of it goes on.
        Err(NoWordYet) => (false, "the native area's end had not said how it went when the app's time for it was up".to_string()),
    };
    match &late {
        None => {}
        Some(Ended::Clean(notes)) => {
            whole = true;
            text.push_str(&format!(". What it had to leave was ended afterwards{}", left(notes)));
        }
        Some(Ended::Incomplete(why)) => text.push_str(&format!(". What it had to leave was not ended afterwards either: {why}")),
    }
    ExitWord { whole, text }
}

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
pub struct Wanted {
    closing: watch::Receiver<bool>,
    /// What a test wants done at a place a start names with [`Wanted::pause`].
    #[cfg(test)]
    at_a_pause: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Wanted {
    fn hearing(closing: watch::Receiver<bool>) -> Self {
        Self {
            closing,
            #[cfg(test)]
            at_a_pause: None,
        }
    }

    /// `false` once the app has begun to close: start nothing more, end
    /// what was started, and give up.
    pub fn still(&self) -> bool {
        !*self.closing.borrow()
    }

    /// Wait until the app has begun to close: for what the area keeps
    /// running and has to stop at that word itself, without waiting to be
    /// told at the area's end (which comes only once every command has
    /// left). A start asks [`Self::still`] instead. When the owner goes
    /// without having said the word, this never comes: what the owner owned
    /// goes with it.
    pub fn no_longer(&self) -> BoxFuture<'static, ()> {
        let mut closing = self.closing.clone();
        Box::pin(async move {
            if closing.wait_for(|closing| *closing).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }

    /// For the tests of what a start does with the answer.
    #[cfg(test)]
    pub(in crate::native) fn told(closing: bool) -> Self {
        Self::hearing(watch::channel(closing).1)
    }

    /// The same, with the way to say the closing word later.
    #[cfg(test)]
    pub(in crate::native) fn to_be_told() -> (watch::Sender<bool>, Self) {
        let (word, heard) = watch::channel(false);
        (word, Self::hearing(heard))
    }

    /// For the tests: what is to happen at the start's pause.
    #[cfg(test)]
    pub(in crate::native) fn with_a_pause(mut self, then: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.at_a_pause = Some(then);
        self
    }

    /// For the tests: a place in a start where something else may happen.
    #[cfg(test)]
    pub(in crate::native) fn pause(&self) {
        if let Some(then) = &self.at_a_pause {
            then();
        }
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
    /// What came of ending, afterwards, what the ending had to leave.
    late: Mutex<Option<Ended>>,
    /// Counts the changes of where the area stands: see
    /// [`Handle::standing_changes`].
    stood: watch::Sender<u64>,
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
            late: Mutex::default(),
            stood: watch::Sender::new(0),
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

    /// What came of ending what the ending had to leave, once that is over.
    /// `None` before, and when there was nothing left to end. The ending's
    /// own word ([`Standing::Closed`]) is not changed by it.
    pub fn late_end(&self) -> Option<Ended> {
        self.late.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Told each time where the area stands changes: when its start is
    /// through (it is up, or not available), when its end begins, and when
    /// its end has said how it went. For whoever shows the area: a start
    /// that fails leaves no area to say anything, and this still says it.
    /// The number only counts; [`Self::standing`] says where it stands.
    pub fn standing_changes(&self) -> watch::Receiver<u64> {
        self.stood.subscribe()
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
        let wanted = Wanted::hearing(self.closing.subscribe());
        tokio::spawn(async move {
            let built = std::panic::AssertUnwindSafe(async move { build(wanted).await }).catch_unwind().await;
            let built = built.unwrap_or_else(|broke| Err(format!("its start broke off{}", said_by(&broke))));
            {
                // One step, under the lock the ending takes to say its word.
                let mut phase = owner.phase();
                let still_starting = matches!(*phase, Phase::Starting);
                match built {
                    Ok(area) if still_starting => {
                        *phase = Phase::Ready(Arc::new(area));
                        owner.stood.send_modify(|changes| *changes += 1);
                    }
                    // The app is closing, or has given up waiting for this start: what was
                    // built is the ending's to end. It takes it once this count is let go of,
                    // within its time or after it.
                    Ok(area) => *owner.handed() = Some(Arc::new(area)),
                    Err(why) if still_starting => {
                        *phase = Phase::Unavailable(why);
                        owner.stood.send_modify(|changes| *changes += 1);
                    }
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

    /// End the area as the app goes, within `budget`, and say in words how
    /// that went: [`Self::shut_down`], with what a late end came to when
    /// there has been one. For whoever ends the app, to put in its log.
    pub async fn see_out(self: &Arc<Self>, budget: Duration) -> ExitWord {
        let came = self.shut_down(budget).await;
        exit_word(came, self.late_end())
    }

    /// End the area, within `budget` for all of it, and say how that went.
    /// The first call begins the one ending, under its own budget; every
    /// later call waits for the same ending and gets the same answer. A
    /// caller that goes away takes nothing with it. A caller waits for its
    /// own budget and a moment more ([`FOR_THE_WORD`]), and no longer.
    pub async fn shut_down(self: &Arc<Self>, budget: Duration) -> Result<Ended, NoWordYet> {
        let mut ended = self.ended.subscribe();
        {
            // The word is said before anything is waited for.
            let mut phase = self.phase();
            if !matches!(*phase, Phase::Stopping | Phase::Stopped(_)) {
                let was = std::mem::replace(&mut *phase, Phase::Stopping);
                self.stood.send_modify(|changes| *changes += 1);
                self.closing.send_replace(true);
                let (owner, deadline) = (Arc::clone(self), Instant::now() + budget);
                tokio::spawn(async move {
                    let (came, mut still_to_end) = owner.ending(was, deadline).await;
                    {
                        let mut phase = owner.phase();
                        *phase = Phase::Stopped(came.clone());
                        owner.stood.send_modify(|changes| *changes += 1);
                    }
                    owner.ended.send_replace(Some(came));
                    // The time is up and that has been said: nobody waits any longer. What was
                    // still under way is waited for all the same, by this task and on nobody's
                    // time, and the area is ended once nobody is in it.
                    if let Some(still) = still_to_end.take() {
                        owner.retire(still).await;
                    }
                });
            }
        }
        if let Ok(Ok(came)) = tokio::time::timeout(budget + FOR_THE_WORD, ended.wait_for(Option::is_some)).await {
            if let Some(came) = came.clone() {
                return Ok(came);
            }
        }
        Err(NoWordYet)
    }

    /// The one ending, with one deadline for all of it: every command and
    /// the area's own start, then the area itself. With what came of it,
    /// what is still to be ended after the deadline, if anything.
    async fn ending(&self, was: Phase<A>, deadline: Instant) -> (Ended, Option<Still<A>>) {
        let up = match was {
            Phase::Ready(area) => Some(area),
            _ => None,
        };
        // Alone with the lock: no command is in, and the area's own start is over.
        let Ok(_alone) = tokio::time::timeout_at(deadline, self.counts.write()).await else {
            let why = "a command, or the area's own start, was still under way when the time for ending was up";
            return (Ended::Incomplete(why.into()), Some(Still::InUse(up)));
        };
        let Some(area) = up.or_else(|| self.handed().take()) else {
            return (Ended::Clean(Vec::new()), None);
        };
        let asked = Self::ask_to_end(&area, deadline).await;
        let once_more = asked.may_be_asked_again();
        (asked.word(), once_more.then_some(Still::Ending(area)))
    }

    /// Ask the area to end, by `deadline`. A break in the area's end is
    /// caught, also one that comes as the end is asked for, before anything
    /// of it is under way; and a deadline the area's end does not keep by
    /// itself is kept here.
    async fn ask_to_end(area: &Arc<A>, deadline: Instant) -> Asked {
        let asking = std::panic::AssertUnwindSafe(async { area.end(deadline).await }).catch_unwind();
        match tokio::time::timeout_at(deadline, asking).await {
            Ok(Ok(Ok(left))) => Asked::Ended(left),
            Ok(Ok(Err(why))) => Asked::Refused(why),
            Ok(Err(broke)) => Asked::BrokeOff(said_by(&broke)),
            Err(_) => Asked::OutOfTime,
        }
    }

    /// End what the ending had to leave when its time was up. It waits, with
    /// no limit, until no command is in and the area's own start is over;
    /// then the area that was up, or the one a late start hands over, is
    /// asked to end, once, within [`RETIRING`]. What comes of that is kept
    /// ([`Self::late_end`]); nothing of it changes what the ending has said.
    async fn retire(&self, still: Still<A>) {
        let _alone = self.counts.write().await;
        let area = match still {
            Still::InUse(up) => up.or_else(|| self.handed().take()),
            Still::Ending(area) => Some(area),
        };
        if let Some(area) = area {
            let late = Self::ask_to_end(&area, Instant::now() + RETIRING).await.word();
            *self.late.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(late);
        }
    }

    fn handed(&self) -> MutexGuard<'_, Option<Arc<A>>> {
        self.handed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// What the ending left when its time was up.
enum Still<A> {
    /// Commands, or the area's own start, were still under way. With the
    /// area that was up, if one was: it could not be ended under them.
    InUse(Option<Arc<A>>),
    /// The area's own end had not finished, or said that something would
    /// not end.
    Ending(Arc<A>),
}

/// How one asking of the area's end went.
enum Asked {
    /// It ended, with what it left as it was.
    Ended(Vec<String>),
    /// Something of it would not end, and what.
    Refused(String),
    /// It had not ended when the time was up.
    OutOfTime,
    /// Its end broke off, with what that said.
    BrokeOff(String),
}

impl Asked {
    /// As the word of an ending.
    fn word(self) -> Ended {
        match self {
            Asked::Ended(left) => Ended::Clean(left),
            Asked::Refused(why) => Ended::Incomplete(why),
            Asked::OutOfTime => Ended::Incomplete("the area was still ending when the time for it was up".into()),
            Asked::BrokeOff(said) => Ended::Incomplete(format!("the area's end broke off{said}")),
        }
    }

    /// Whether the area's end may be asked for once more. Not after it
    /// broke off: what state that left is not known.
    fn may_be_asked_again(&self) -> bool {
        matches!(self, Asked::Refused(_) | Asked::OutOfTime)
    }
}

/// What a task that broke off said, as a tail for a sentence.
fn said_by(broke: &Box<dyn std::any::Any + Send>) -> String {
    let said = broke.downcast_ref::<&str>().map(|said| said.to_string()).or_else(|| broke.downcast_ref::<String>().cloned());
    said.map(|said| format!(": {said}")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    const NOTE: &str = "one client was left running";

    /// An area that can be ended: it counts how often that was asked of it,
    /// can take its time over it, can say that it would not end, and can
    /// break off.
    #[derive(Default)]
    struct Stand {
        ended: Arc<AtomicUsize>,
        takes: Duration,
        refuses: Option<&'static str>,
        /// Its end breaks off while it is under way.
        breaks_off: bool,
        /// Its end breaks off as it is asked for, before anything of it is under way.
        breaks_off_at_once: bool,
    }

    impl Ends for Stand {
        fn end(&self, _deadline: Instant) -> BoxFuture<'_, Result<Vec<String>, String>> {
            self.ended.fetch_add(1, Ordering::SeqCst);
            assert!(!self.breaks_off_at_once, "the stand-in's end breaks off as it is asked for (this panic is the test's)");
            Box::pin(async move {
                tokio::time::sleep(self.takes).await;
                assert!(!self.breaks_off, "the stand-in's end breaks off (this panic is the test's)");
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
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(clean()));
        assert!(matches!(handle.admit(), Err(NotNow::Closing)), "a command was let into an area that has ended");
        assert_eq!(handle.standing(), Standing::Closed(clean()));

        // An area that could not be started says why, and has nothing to end.
        let handle = Handle::<Stand>::new();
        handle.begin(|_| async { Err("its database was written by another build".to_string()) });
        eventually("the start has failed", || handle.standing() != Standing::Starting).await;
        assert_eq!(handle.admit().err(), Some(NotNow::Unavailable("its database was written by another build".into())));
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(Ended::Clean(vec![])));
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
        assert_eq!(in_time("the ending", closing).await.unwrap(), Ok(clean()), "what the start had built was not ended");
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
        assert_eq!(in_time("the ending", closing).await.unwrap(), Ok(clean()));
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }

    /// #197: the closing word that the area's start was given comes as the
    /// ending begins, before it waits for a command that was let in: what
    /// such a command waits on (a `claude` read the word ends) is ended by it,
    /// and the command lets go in time.
    #[tokio::test]
    async fn the_closing_word_comes_before_the_ending_waits_for_the_commands_let_in() {
        let handle = Handle::<Stand>::new();
        let given = Arc::new(Mutex::new(None));
        let keep = Arc::clone(&given);
        handle.begin(move |wanted| async move {
            *keep.lock().unwrap() = Some(wanted);
            Ok(Stand::default())
        });
        eventually("the area is up", || handle.standing() == Standing::Ready).await;
        let wanted = given.lock().unwrap().clone().expect("the start was given the word");
        // A command that waits on what only the closing word ends.
        let admitted = handle.admit().expect("the area is up");
        let command = tokio::spawn(async move {
            wanted.no_longer().await;
            drop(admitted);
        });
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(clean()));
        in_time("the command", command).await.unwrap();
    }

    /// Running out of time is not a clean end, and what the ending said then
    /// stays what it said. A command that does not let go in time leaves the
    /// area as it is for the moment; the area is ended all the same once the
    /// command has let go, by the ending itself and on nobody's time. The
    /// time is one for all of it: the commands and the area's own end share
    /// it.
    #[tokio::test]
    async fn running_out_of_time_is_not_a_clean_end() {
        let short = Duration::from_millis(100);
        let (handle, ended) = up(Stand::default()).await;
        let admitted = handle.admit().expect("the area is up");
        let began = Instant::now();
        let came = handle.shut_down(short).await.expect("the ending says its word at its deadline");
        assert!(matches!(&came, Ended::Incomplete(why) if why.contains("command")), "{came:?}");
        assert!(began.elapsed() < Duration::from_secs(1), "the ending took {:?}", began.elapsed());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!((ended.load(Ordering::SeqCst), handle.standing()), (0, Standing::Closed(came.clone())), "an area with a command in it was ended");
        drop(admitted);
        eventually("the area is ended once the command has let go", || ended.load(Ordering::SeqCst) == 1).await;
        assert_eq!(handle.shut_down(short).await, Ok(came.clone()), "a second asking began a second ending, or the word of the first was changed");
        assert_eq!((ended.load(Ordering::SeqCst), handle.standing()), (1, Standing::Closed(came)));
        assert!(matches!(handle.admit(), Err(NotNow::Closing)));

        // An area whose own end takes longer than there is. It is asked again afterwards, on nobody's time.
        let (handle, ended) = up(Stand { takes: Duration::from_millis(300), ..Stand::default() }).await;
        let began = Instant::now();
        assert!(matches!(handle.shut_down(short).await, Ok(Ended::Incomplete(_))));
        assert!(began.elapsed() < Duration::from_millis(280), "the area's end was given time of its own: {:?}", began.elapsed());
        eventually("the area's end is asked for again", || ended.load(Ordering::SeqCst) == 2).await;

        // A command that lets go late and an end that takes a while: each within the time, both together not.
        let (handle, _) = up(Stand { takes: Duration::from_millis(150), ..Stand::default() }).await;
        let admitted = handle.admit().expect("the area is up");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(admitted);
        });
        let came = handle.shut_down(Duration::from_millis(250)).await;
        assert!(matches!(came, Ok(Ended::Incomplete(_))), "each stage was given the whole time: {came:?}");

        // An area that says it would not end is asked once more afterwards, and what it says then is kept.
        let (handle, ended) = up(Stand { refuses: Some("the watcher is still working"), ..Stand::default() }).await;
        let would_not = Ended::Incomplete("the watcher is still working".into());
        assert_eq!(handle.shut_down(Duration::from_secs(1)).await, Ok(would_not.clone()));
        eventually("an area that would not end is asked once more", || handle.late_end().is_some()).await;
        assert_eq!((ended.load(Ordering::SeqCst), handle.late_end(), handle.standing()), (2, Some(would_not.clone()), Standing::Closed(would_not)));
    }

    /// A start that is still under way when the ending gives up is not lost
    /// with it. When it comes back, what it built is ended by the ending,
    /// on nobody's time; nothing is opened to commands, and what the ending
    /// had said stays what it said.
    #[tokio::test]
    async fn a_start_that_comes_back_after_the_ending_gave_up_is_ended_and_lets_nobody_in() {
        let handle = Handle::<Stand>::new();
        let ended = Arc::new(AtomicUsize::new(0));
        let (go, held) = oneshot::channel::<()>();
        let counter = Arc::clone(&ended);
        handle.begin(move |_| async move {
            held.await.ok();
            Ok(Stand { ended: counter, ..Stand::default() })
        });
        let came = handle.shut_down(Duration::from_millis(80)).await.expect("the ending says its word at its deadline");
        assert!(matches!(&came, Ended::Incomplete(why) if why.contains("start")), "{came:?}");
        assert_eq!(handle.standing(), Standing::Closed(came.clone()));
        go.send(()).unwrap();
        eventually("what the late start built is ended", || handle.late_end() == Some(clean())).await;
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert_eq!(handle.standing(), Standing::Closed(came.clone()), "a late start changed what the ending had said, or was opened to commands");
        assert!(matches!(handle.admit(), Err(NotNow::Closing)), "an area that came up after the ending was opened to commands");
        assert_eq!(handle.shut_down(Duration::from_millis(80)).await, Ok(came));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }

    /// An ending that breaks off says so, to its caller and to every later
    /// one: the area does not stand as "closing" for good. That holds when
    /// the area's end breaks off under way, and when it breaks off as it is
    /// asked for.
    #[tokio::test]
    async fn an_ending_that_breaks_off_says_so_to_everyone() {
        for stand in [Stand { breaks_off: true, ..Stand::default() }, Stand { breaks_off_at_once: true, ..Stand::default() }] {
            let at_once = stand.breaks_off_at_once;
            let (handle, ended) = up(stand).await;
            let came = in_time("the ending", handle.shut_down(Duration::from_secs(1))).await.unwrap_or_else(|_| panic!("an ending that broke off left its caller without a word (at once: {at_once})"));
            assert!(matches!(&came, Ended::Incomplete(why) if why.contains("broke off")), "{came:?}");
            assert_eq!(handle.standing(), Standing::Closed(came.clone()));
            assert_eq!(in_time("a later asking", handle.shut_down(Duration::from_secs(1))).await, Ok(came));
            assert!(matches!(handle.admit(), Err(NotNow::Closing)));
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!((ended.load(Ordering::SeqCst), handle.late_end()), (1, None), "an end that broke off was asked for again");
        }
    }

    /// What the ending had to leave is ended within a time of its own, and
    /// what came of that is kept beside the ending's word, which stays what
    /// it was. An area whose end does not come back is let go of when that
    /// time is up.
    #[tokio::test(start_paused = true)]
    async fn the_end_that_comes_after_the_ending_has_a_time_of_its_own() {
        let (handle, ended) = up(Stand { takes: Duration::from_secs(3600), ..Stand::default() }).await;
        let came = handle.shut_down(Duration::from_millis(100)).await.expect("the ending says its word at its deadline");
        assert!(matches!(came, Ended::Incomplete(_)));
        assert_eq!(handle.late_end(), None);
        tokio::time::sleep(RETIRING + Duration::from_secs(1)).await;
        let late = handle.late_end().expect("an area whose end did not come back was waited for without end");
        assert!(matches!(&late, Ended::Incomplete(why) if why.contains("still ending")), "{late:?}");
        assert_eq!((ended.load(Ordering::SeqCst), handle.standing()), (2, Standing::Closed(came)));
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
        assert_eq!(in_time("the second asking", handle.shut_down(Duration::from_secs(2))).await, Ok(clean()), "the first caller took the ending with it");
        assert_eq!(ended.load(Ordering::SeqCst), 1);

        let (handle, ended) = up(Stand { takes: Duration::from_millis(20), ..Stand::default() }).await;
        let (a, b) = in_time("two askings at once", async { tokio::join!(handle.shut_down(Duration::from_secs(2)), handle.shut_down(Duration::from_secs(2))) }).await;
        assert_eq!((a, b, ended.load(Ordering::SeqCst)), (Ok(clean()), Ok(clean()), 1), "the area was ended twice, or its two askers were told different things");
    }

    /// A caller whose own time runs out before the ending has said its word
    /// is told exactly that. It is not handed a word the ending never said,
    /// and the ending goes on for whoever asks later.
    #[tokio::test]
    async fn a_caller_whose_own_time_runs_out_is_told_so() {
        let (handle, ended) = up(Stand::default()).await;
        let admitted = handle.admit().expect("the area is up");
        let first = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(2)).await }
        });
        eventually("the ending has begun", || handle.standing() != Standing::Ready).await;
        assert_eq!(handle.shut_down(Duration::from_millis(10)).await, Err(NoWordYet));
        assert_eq!((handle.standing(), ended.load(Ordering::SeqCst)), (Standing::Closing, 0), "a caller that gave up changed the ending");
        drop(admitted);
        assert_eq!(in_time("the ending", first).await.unwrap(), Ok(clean()));
        assert_eq!(handle.shut_down(Duration::from_millis(10)).await, Ok(clean()));
    }

    /// Nothing is started once the app is closing.
    #[tokio::test]
    async fn nothing_is_started_once_the_app_is_closing() {
        let handle = Handle::<Stand>::new();
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(Ended::Clean(vec![])));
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
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(Ended::Clean(vec![])));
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
            assert_eq!(in_time("the ending", closing).await.unwrap(), Ok(clean()));
        }
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }

    /// What the app's exit puts in its log of the area's end: that it ended,
    /// with what it left as it was; that not all of it is known to have
    /// ended, and why; or that the end had not said how it went when the
    /// app's time for it was up. And what came of ending afterwards what the
    /// ending had to leave.
    #[test]
    fn the_apps_exit_says_in_words_how_the_areas_end_went() {
        let ended = exit_word(Ok(Ended::Clean(vec![])), None);
        assert_eq!(ended, ExitWord { whole: true, text: "the native area has ended".into() });
        let left = exit_word(Ok(clean()), None);
        assert!(left.whole && left.text.starts_with("the native area has ended") && left.text.contains(NOTE), "{left:?}");
        let not_whole = exit_word(Ok(Ended::Incomplete("the watcher was still at work".into())), None);
        assert!(!not_whole.whole && not_whole.text.contains("not all of the native area is known to have ended") && not_whole.text.contains("the watcher was still at work"), "{not_whole:?}");
        let no_word = exit_word(Err(NoWordYet), None);
        assert!(!no_word.whole && no_word.text.contains("had not said how it went") && !no_word.text.contains("goes on"), "{no_word:?}");

        // What the ending had to leave was ended afterwards: by now all of it has ended.
        let later = exit_word(Ok(Ended::Incomplete("a command was still under way".into())), Some(Ended::Clean(vec![])));
        assert!(later.whole && later.text.contains("a command was still under way") && later.text.contains("ended afterwards"), "{later:?}");
        let later_left = exit_word(Err(NoWordYet), Some(clean()));
        assert!(later_left.whole && later_left.text.contains("ended afterwards") && later_left.text.contains(NOTE), "{later_left:?}");
        // Or it was not.
        let never = exit_word(Ok(Ended::Incomplete("a command was still under way".into())), Some(Ended::Incomplete("its end broke off".into())));
        assert!(!never.whole && never.text.contains("a command was still under way") && never.text.contains("its end broke off"), "{never:?}");
    }

    /// The app's exit ends the area through its owner, once, and says how
    /// that went; asked a second time (a signal after the window's own
    /// exit), it says the same.
    #[tokio::test]
    async fn the_apps_exit_ends_the_area_and_says_how_that_went() {
        let (handle, ended) = up(Stand::default()).await;
        let word = in_time("the exit", handle.see_out(Duration::from_secs(1))).await;
        assert!(word.whole && word.text.contains(NOTE), "{word:?}");
        assert_eq!((ended.load(Ordering::SeqCst), handle.standing()), (1, Standing::Closed(clean())));
        assert_eq!(in_time("the exit, asked again", handle.see_out(Duration::from_secs(1))).await, word);
        assert_eq!(ended.load(Ordering::SeqCst), 1, "the area was ended a second time");

        // An area that would not end: said, with why.
        let (handle, _) = up(Stand { refuses: Some("the watcher was still at work"), ..Stand::default() }).await;
        let word = in_time("the exit", handle.see_out(Duration::from_secs(1))).await;
        assert!(!word.whole && word.text.contains("the watcher was still at work"), "{word:?}");

        // An end that somebody else began with more time than this caller has: this caller's time
        // is up before the end has said how it went.
        let (handle, _) = up(Stand { takes: Duration::from_millis(900), ..Stand::default() }).await;
        let first = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.shut_down(Duration::from_secs(5)).await }
        });
        eventually("the ending has begun", || handle.standing() == Standing::Closing).await;
        let word = in_time("the exit", handle.see_out(Duration::from_millis(10))).await;
        assert!(!word.whole && word.text.contains("had not said how it went"), "{word:?}");
        assert_eq!(in_time("the first ending", first).await.unwrap(), Ok(clean()));
    }

    /// Whoever shows where the area stands is told each time that changes:
    /// when its start is through, when its end begins, and when its end has
    /// said how it went. A start that fails is said too: there is no area
    /// then, and nothing else would say it.
    #[tokio::test]
    async fn every_change_of_where_the_area_stands_is_said() {
        let handle = Handle::<Stand>::new();
        let mut changes = handle.standing_changes();
        assert_eq!(*changes.borrow_and_update(), 0);
        handle.begin(|_| async { Ok(Stand::default()) });
        in_time("the start is said", changes.changed()).await.unwrap();
        assert_eq!((*changes.borrow_and_update(), handle.standing()), (1, Standing::Ready));
        assert_eq!(in_time("the ending", handle.shut_down(Duration::from_secs(1))).await, Ok(clean()));
        // Its end began, and its end said how it went: two more.
        assert_eq!((*changes.borrow_and_update(), handle.standing()), (3, Standing::Closed(clean())));

        let handle = Handle::<Stand>::new();
        let mut changes = handle.standing_changes();
        handle.begin(|_| async { Err("its database could not be opened".to_string()) });
        in_time("the start that failed is said", changes.changed()).await.unwrap();
        assert_eq!((*changes.borrow_and_update(), handle.standing()), (1, Standing::Unavailable("its database could not be opened".into())));
    }
}
