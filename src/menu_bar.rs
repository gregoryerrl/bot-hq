//! The menu-bar icon: an opt-in way to keep bot-hq running while its window
//! is closed, so that tasks go on being checked and their messages delivered.
//!
//! Off unless the user switches it on. While it is off this module makes no
//! icon and has no say in what closing the window does: the app ends, as it
//! always has.
//!
//! **The one rule everything here is ordered by: the window is never hidden
//! without a working way back.** Closing the main window hides it only while
//! [`MenuBar::close_requested`] says so, and that is said only once the icon
//! with its "Show" is there. So:
//!
//! - **Switching on** makes the icon first, then saves the preference, and
//!   only then lets a close hide the window. An icon that cannot be made
//!   changes nothing. A preference that cannot be saved takes the icon it
//!   made away again. Nothing is ever undone by a write.
//! - **Switching off** stops the hiding first, then shows the window, then
//!   saves the preference, and only then takes the icon away. A window that
//!   cannot be shown, or a preference that cannot be saved, leaves the icon
//!   and the hiding as they were: the state that worked.
//! - **At start** a saved preference makes the icon the same way. When the
//!   icon cannot be made, the preference stays what the user saved, closing
//!   the window ends the app, and that is said.
//!
//! One [`MenuBar`] owns all of it. Start-up, a switching on and a switching
//! off are one at a time ([`MenuBar::transition`]), in the order they were
//! asked. The window's own events (a close, a click on the Dock, Quit) wait
//! for none of that: a close reads one flag. That matters at the app's exit,
//! where the main thread is busy seeing the native area out: whatever here
//! waits for that thread ([`Os::make_icon`], [`Os::remove_icon`],
//! [`Os::show_window`]) may then never return, and nothing the exit needs
//! may wait for it in turn.
//!
//! **A close that is to be a hiding hides nothing by itself.** Saying
//! something to the page is not the page having done it, and a meeting's
//! microphone has to be let go of before its window goes. So the close is
//! held back, the asking gets a number ([`MenuBar::hiding`]) and is said to
//! the page, and the window is hidden only for the page's answer to that
//! number ([`MenuBar::hide_ready`]): the asking that is still out, within
//! [`HIDE_WAIT`], while closing is still a hiding and the app is not on its
//! way out, asked once more on the main thread at the moment of hiding.
//! Whatever wants the window takes the asking back
//! ([`MenuBar::cancel_hiding`]; a click on the Dock, [`reopened`]).
//!
//! **The line in the icon's menu** says when the tasks were last checked,
//! and why they are not, when they are not ([`mark_of`]). It is no proof
//! that anything runs. Before that it says when a project's Driver waits
//! for the user's answer, with the warning mark: what Codex asks is answered
//! only by the user, in a window that may be hidden. And it says how many
//! projects have a conversation with their Driver, when none of them asks. Each icon has its own updater, which posts a new line
//! every few seconds and never waits for the icon ([`Os::post_mark`]); an
//! icon is named by a number no other icon has, so nothing that was posted
//! for an icon that is gone can touch a later one.
//!
//! The system's side is behind [`Os`], so that all of the above is tested
//! without a window: `os` (macOS only, for now) is the real one.

use chrono::{DateTime, TimeZone, Utc};
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The setting the preference is saved under: `1` is on, anything else off.
pub const PREF_KEY: &str = "keep_in_menu_bar";
/// The window whose close can be a hiding. No other window's ever is.
pub const MAIN_WINDOW: &str = "main";
/// Said to the window's page when a close of its window is to be a hiding,
/// with the number of that asking (`{ "request": n }`). Nothing is hidden
/// until the page has answered with that number: [`MenuBar::hide_ready`].
pub const HIDING_EVENT: &str = "menu-bar:hiding";
/// Said to the window's page when how the preference stands has changed.
pub const CHANGED_EVENT: &str = "menu-bar:changed";
/// How long the page has to answer an asking to hide the window. An answer
/// that comes later hides nothing.
pub const HIDE_WAIT: Duration = Duration::from_secs(5);
/// How old the last check may be before the icon warns. The watcher looks
/// every 15 seconds when nothing is going on. A warning, not a proof that
/// the watcher has stopped.
pub const STALE_AFTER: Duration = Duration::from_secs(60);
/// From one posting of the line to the next.
pub const UPDATE_EVERY: Duration = Duration::from_secs(5);

/// What the window's close is to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// As the app has always done it: the window closes, and the app ends.
    LetClose,
    /// The window is hidden, and the app goes on.
    Hide,
}

/// The line in the icon's menu, and whether the icon warns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub line: String,
    pub warn: bool,
}

/// Where the planner stands, as far as the line needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    Starting,
    Ready,
    Unavailable(String),
    Closing,
}

/// What is known of the tasks at one moment: where the planner stands, and
/// what its watcher's last look came to (`None` unless the planner is
/// ready).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tasks {
    pub standing: Standing,
    pub checked: Option<Checked>,
    /// The projects' Drivers. `None`: not known (the planner is not ready),
    /// or this run of the app keeps none.
    pub drivers: Option<DriversNow>,
}

/// What is known of the projects' Drivers at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DriversNow {
    /// How many projects have a conversation with their Driver that is not
    /// over.
    pub talking: usize,
    /// How many of Codex's requests wait for the user's answer.
    pub asking: usize,
}

/// The watcher's last look.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Checked {
    /// When it ended, as the watcher wrote it down.
    pub at: Option<String>,
    /// Whether it could read Claude Code's list; `None` when it had no
    /// reason to read it.
    pub list_readable: Option<bool>,
    /// Why it failed, when it did.
    pub trouble: Option<String>,
}

/// How long a line may be: a menu is no place for a whole error.
const LINE_MAX: usize = 200;
/// How far ahead of this computer's clock a look may be dated before that
/// is said: two clocks read a moment apart.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

/// The line for `tasks` at `now`, with clock times in `zone`: what is said
/// of the projects' Drivers, when something is, and then of the tasks
/// ([`checked_mark`]).
///
/// A request of Codex's that waits for the user comes first and warns: it
/// is answered by nobody else, and the window it is shown in may be hidden.
/// That a Driver has a conversation is no word about whether it works.
pub fn mark_of<Z: TimeZone>(tasks: &Tasks, now: DateTime<Utc>, zone: &Z) -> Mark
where
    Z::Offset: std::fmt::Display,
{
    let checked = checked_mark(tasks, now, zone);
    let many = |count: usize, one: &str, more: &str| if count == 1 { format!("1 {one}") } else { format!("{count} {more}") };
    match tasks.drivers {
        Some(DriversNow { asking, .. }) if asking > 0 => {
            Mark { line: bounded(&format!("{} for your answer in a Driver's conversation. {}", many(asking, "request waits", "requests wait"), checked.line)), warn: true }
        }
        Some(DriversNow { talking, .. }) if talking > 0 => {
            Mark { line: bounded(&format!("{}. {}", many(talking, "project has a conversation with its Driver", "projects have a conversation with their Driver"), checked.line)), warn: checked.warn }
        }
        _ => checked,
    }
}

/// The part of the line that is about the tasks.
///
/// It says when the tasks were last CHECKED: when the watcher last looked
/// at Claude Code's list and at the sessions' records. That is not a word
/// about whether any task is running. The time is a clock time, never "so
/// long ago": a line that nobody updates any more then shows an old time,
/// not a fresh-looking one. The day is said when it is not today.
fn checked_mark<Z: TimeZone>(tasks: &Tasks, now: DateTime<Utc>, zone: &Z) -> Mark
where
    Z::Offset: std::fmt::Display,
{
    let warn = |line: String| Mark { line: bounded(&line), warn: true };
    let fine = |line: String| Mark { line: bounded(&line), warn: false };
    let checked = match (&tasks.standing, &tasks.checked) {
        (Standing::Starting, _) => return fine("The planner is starting: tasks are not checked yet".into()),
        (Standing::Unavailable(why), _) => return warn(format!("Tasks are not checked: the planner is not available ({why})")),
        (Standing::Closing, _) => return warn("Tasks are not checked: the app is closing".into()),
        (Standing::Ready, None) => return warn("Whether the tasks are checked cannot be told".into()),
        (Standing::Ready, Some(checked)) => checked,
    };
    let Some(at) = &checked.at else {
        return fine("Tasks have not been checked yet".into());
    };
    let Ok(at) = DateTime::parse_from_rfc3339(at).map(|at| at.with_timezone(&Utc)) else {
        return warn("When the tasks were last checked cannot be told".into());
    };
    let (there, today) = (at.with_timezone(zone), now.with_timezone(zone).date_naive());
    let when = match there.date_naive() == today {
        true => format!("at {}", there.format("%H:%M:%S")),
        false => format!("on {} at {}", there.format("%Y-%m-%d"), there.format("%H:%M:%S")),
    };
    if let Some(why) = &checked.trouble {
        return warn(format!("Tasks could not be checked {when}: {why}"));
    }
    if checked.list_readable == Some(false) {
        return warn(format!("Tasks checked {when} without Claude Code's list of sessions, which could not be read"));
    }
    let slack = chrono::Duration::from_std(CLOCK_SLACK).unwrap_or_default();
    let stale = chrono::Duration::from_std(STALE_AFTER).unwrap_or_default();
    if at - now > slack {
        return warn(format!("Tasks last checked {when}, which is ahead of this computer's clock"));
    }
    if now - at > stale {
        return warn(format!("Tasks last checked {when}, and not since"));
    }
    fine(format!("Tasks last checked {when}"))
}

/// `line` on one line, and no longer than a menu's line may be.
fn bounded(line: &str) -> String {
    let one: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.chars().count() > LINE_MAX {
        true => one.chars().take(LINE_MAX - 1).chain(['…']).collect(),
        false => one,
    }
}

/// The system's side: the icon, and the main window.
///
/// `make_icon`, `remove_icon` and `show_window` may wait for the app's main
/// thread, and so may never return once the app is on its way out.
/// `post_mark` never waits.
pub trait Os: Send + Sync + 'static {
    /// Make the icon `generation` with its menu, showing `mark`. `Err`: it
    /// could not be made, and nothing of it is left.
    fn make_icon(&self, generation: u64, mark: Mark) -> BoxFuture<'_, Result<(), String>>;
    /// Take the icon `generation` away, if it is there. Whether it went is
    /// not said: the real one logs it when its task could not be handed to
    /// the main thread, and the icon is then still there.
    fn remove_icon(&self, generation: u64) -> BoxFuture<'_, ()>;
    /// Show the main window that is there, and bring it to the front. `Ok`
    /// only when it is shown.
    fn show_window(&self) -> BoxFuture<'_, Result<(), String>>;
    /// Have the icon `generation` show `mark`, when that icon is still the
    /// one that is there by the time this is carried out.
    fn post_mark(&self, generation: u64, mark: Mark);
    /// Hide the main window, if `still_wanted` says so at the moment of
    /// hiding: it is asked on the thread the window's own events come in
    /// on, so that a showing that came meanwhile is not undone. `Ok(false)`:
    /// it was no longer wanted, and nothing was hidden.
    fn hide_window(&self, still_wanted: Box<dyn FnOnce() -> bool + Send>) -> BoxFuture<'_, Result<bool, String>>;
    /// Tell whoever shows the preference that how it stands has changed.
    /// Never waits.
    fn changed(&self);
}

/// Where the preference is kept.
pub trait Prefs: Send + Sync + 'static {
    fn read(&self) -> BoxFuture<'_, Result<Option<String>, String>>;
    fn write(&self, value: &'static str) -> BoxFuture<'_, Result<(), String>>;
}

/// The app's own settings: the preference is one row of `app_settings`.
impl Prefs for Arc<crate::storage::Storage> {
    fn read(&self) -> BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move { self.get_setting(PREF_KEY).await.map_err(|failed| format!("{failed:#}")) })
    }

    fn write(&self, value: &'static str) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.set_setting(PREF_KEY, value).await.map_err(|failed| format!("{failed:#}")) })
    }
}

/// What the user saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wanted {
    Off,
    On,
    /// It could not be read. Treated as off, and said.
    Unreadable(String),
}

/// What the window is told of the preference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// `on`, `off` or `unreadable`: what is saved.
    pub wanted: &'static str,
    /// Whether closing the window hides it now: the icon is there.
    pub effective: bool,
    /// Why it is not in effect though it is wanted, or why what is saved
    /// could not be read.
    pub trouble: Option<String>,
}

/// What is asked of the owner by whoever does not know its types: the
/// window's commands and the window's events.
pub trait Switch: Send + Sync {
    fn view(&self) -> View;
    fn set(&self, on: bool) -> BoxFuture<'_, Result<View, String>>;
    fn close_requested(&self, window: &str) -> CloseAction;
    /// The app is on its way out: from now on no close is a hiding.
    fn exiting(&self);
    fn hiding(&self) -> u64;
    fn cancel_hiding(&self);
    fn hide_ready(&self, request: u64) -> BoxFuture<'_, bool>;
}

/// The icon that is there.
struct Icon {
    generation: u64,
    updater: tokio::task::JoinHandle<()>,
}

impl Drop for Icon {
    fn drop(&mut self) {
        self.updater.abort();
    }
}

struct State {
    /// Whether what is saved has been read and put into effect: once.
    started: bool,
    wanted: Wanted,
    icon: Option<Icon>,
    trouble: Option<String>,
}

/// The owner of the preference, the icon and its updater.
pub struct MenuBar<O: Os, P: Prefs> {
    os: Arc<O>,
    prefs: P,
    /// What is known of the tasks now. It must keep nothing of the native
    /// area held once it has returned.
    tasks: Arc<dyn Fn() -> Tasks + Send + Sync>,
    /// Start-up, a switching on, a switching off: one at a time.
    transition: tokio::sync::Mutex<State>,
    /// Whether a close of the main window hides it. With `exiting`, all a
    /// close reads.
    hides: Arc<AtomicBool>,
    /// The app is on its way out. Never taken back.
    exiting: Arc<AtomicBool>,
    /// The asking to hide the window that is outstanding: its number, and
    /// until when its answer counts. Held for a moment only, never across
    /// a wait.
    asking: Arc<Mutex<Option<(u64, tokio::time::Instant)>>>,
    /// How many askings there were: the next one's number is one more.
    askings: AtomicU64,
    /// How many icons were made: the next one's number is one more.
    made: AtomicU64,
    /// What [`Self::view`] gives: as the last transition left it.
    shown: Mutex<View>,
}

impl<O: Os, P: Prefs> MenuBar<O, P> {
    pub fn new(os: Arc<O>, prefs: P, tasks: Arc<dyn Fn() -> Tasks + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            os,
            prefs,
            tasks,
            transition: tokio::sync::Mutex::new(State { started: false, wanted: Wanted::Off, icon: None, trouble: None }),
            hides: Arc::default(),
            exiting: Arc::default(),
            asking: Arc::default(),
            askings: AtomicU64::new(0),
            made: AtomicU64::new(0),
            shown: Mutex::new(View { wanted: "off", effective: false, trouble: None }),
        })
    }

    /// What closing `window` is to be. Waits for nothing.
    pub fn close_requested(&self, window: &str) -> CloseAction {
        match window == MAIN_WINDOW && self.hides.load(Ordering::SeqCst) && !self.exiting.load(Ordering::SeqCst) {
            true => CloseAction::Hide,
            false => CloseAction::LetClose,
        }
    }

    /// The app is on its way out: from now on no close is a hiding, whatever
    /// is switched meanwhile. A Quit is never turned into a hiding. Waits
    /// for nothing.
    pub fn exiting(&self) {
        self.exiting.store(true, Ordering::SeqCst);
    }

    /// A close of the main window is to be a hiding. **Nothing is hidden
    /// yet:** the page is asked first, because something of it may have to
    /// be put away before its window goes (a meeting, with its microphone),
    /// and saying so to the page does not show that the page has done it.
    /// This gives the asking its number, which the page's answer has to
    /// name ([`Self::hide_ready`]), and replaces an asking that was still
    /// outstanding. Waits for nothing.
    pub fn hiding(&self) -> u64 {
        let request = self.askings.fetch_add(1, Ordering::SeqCst) + 1;
        *self.asking() = Some((request, tokio::time::Instant::now() + HIDE_WAIT));
        request
    }

    /// Nothing is hidden for the asking that is outstanding: it could not
    /// be said to the page, or the window was asked to show itself, or the
    /// hiding has ended. An answer that comes afterwards is an answer to
    /// nothing. Waits for nothing.
    pub fn cancel_hiding(&self) {
        *self.asking() = None;
    }

    /// The page's answer to the asking `request`: what must not go on
    /// behind a hidden window has been put away. The window is hidden when
    /// that asking is still the outstanding one, was answered within
    /// [`HIDE_WAIT`], and closing is still a hiding; whether all of that
    /// still holds is asked once more at the moment of hiding itself.
    /// `true`: the window was hidden.
    pub async fn hide_ready(&self, request: u64) -> bool {
        {
            let mut asking = self.asking();
            match *asking {
                Some((asked, until)) if asked == request && tokio::time::Instant::now() <= until => {}
                // Too late: it is taken back. Another asking's is left as it is.
                Some((asked, _)) if asked == request => {
                    *asking = None;
                    return false;
                }
                _ => return false,
            }
        }
        let (asking, hides, exiting) = (Arc::clone(&self.asking), Arc::clone(&self.hides), Arc::clone(&self.exiting));
        let still_wanted = Box::new(move || {
            // Taken here, so that it hides once and no answer after it does.
            let mut asking = asking.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mine = matches!(*asking, Some((asked, _)) if asked == request);
            if mine {
                *asking = None;
            }
            mine && hides.load(Ordering::SeqCst) && !exiting.load(Ordering::SeqCst)
        });
        match self.os.hide_window(still_wanted).await {
            Ok(hidden) => hidden,
            Err(why) => {
                tracing::warn!("the window could not be hidden to the menu bar: {why}");
                false
            }
        }
    }

    fn asking(&self) -> std::sync::MutexGuard<'_, Option<(u64, tokio::time::Instant)>> {
        self.asking.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// As the last transition left it.
    pub fn view(&self) -> View {
        self.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// At the app's start: what was saved is read, and put into effect by
    /// the rule a switching on goes by. Nothing is written. Once: an owner
    /// that is asked again says how it stands.
    pub async fn start(&self) -> View {
        let mut state = self.transition.lock().await;
        self.started(&mut state).await;
        self.noted(&state)
    }

    /// Switch it on, or off. `Err` says what could not be done, and what was
    /// left as it was. A switching that comes before the start has read what
    /// is saved reads it first: it switches from what is, never from what
    /// this owner assumed before it looked.
    pub async fn set(&self, on: bool) -> Result<View, String> {
        let mut state = self.transition.lock().await;
        self.started(&mut state).await;
        let switched = match on {
            true => self.switch_on(&mut state).await,
            false => self.switch_off(&mut state).await,
        };
        // Noted however the switching went: the start it may have carried out stands.
        let view = self.noted(&state);
        switched.map(|()| view)
    }

    /// Read what is saved and put it into effect, if that has not been done.
    async fn started(&self, state: &mut State) {
        if std::mem::replace(&mut state.started, true) {
            return;
        }
        match self.prefs.read().await {
            Err(why) => {
                tracing::error!("whether bot-hq is kept in the menu bar could not be read; it is treated as off: {why}");
                state.wanted = Wanted::Unreadable(why.clone());
                state.trouble = Some(format!("Whether this is switched on could not be read, so it is treated as off: {why}"));
            }
            Ok(saved) if saved.as_deref() == Some("1") => {
                state.wanted = Wanted::On;
                if let Err(why) = self.put_in_effect(state).await {
                    tracing::warn!("bot-hq is to be kept in the menu bar, but its icon could not be made: {why}");
                    state.trouble = Some(format!("It is switched on, but its icon could not be made, so closing the window ends the app: {why}"));
                }
            }
            Ok(_) => state.wanted = Wanted::Off,
        }
    }

    /// The icon first, then what is saved, and only then the hiding.
    async fn switch_on(&self, state: &mut State) -> Result<(), String> {
        if state.icon.is_some() {
            return Ok(());
        }
        let generation = self.next_icon().await.map_err(|why| format!("The menu bar's icon could not be made: {why}. Nothing was changed."))?;
        if state.wanted != Wanted::On {
            if let Err(why) = self.prefs.write("1").await {
                // Taken away again: an icon that stays says "on" to whoever sees it.
                self.os.remove_icon(generation).await;
                return Err(format!("This could not be saved, so it was not switched on: {why}"));
            }
        }
        (state.wanted, state.trouble) = (Wanted::On, None);
        self.goes_live(state, generation);
        Ok(())
    }

    /// The hiding first, then the window, then what is saved, and only then
    /// the icon.
    async fn switch_off(&self, state: &mut State) -> Result<(), String> {
        if state.icon.is_none() {
            // Nothing hides the window. Only what is saved is there to change.
            if state.wanted != Wanted::Off {
                self.prefs.write("0").await.map_err(|why| format!("This could not be saved: {why}"))?;
                (state.wanted, state.trouble) = (Wanted::Off, None);
            }
            return Ok(());
        }
        self.hides.store(false, Ordering::SeqCst);
        self.cancel_hiding();
        if let Err(why) = self.os.show_window().await {
            self.hides.store(true, Ordering::SeqCst);
            return Err(format!("The window could not be shown, so the menu bar's icon stays, and this stays switched on: {why}"));
        }
        if let Err(why) = self.prefs.write("0").await {
            self.hides.store(true, Ordering::SeqCst);
            return Err(format!("This could not be saved, so it is still on: {why}"));
        }
        if let Some(icon) = state.icon.take() {
            // Its updater ends first: nothing is posted for an icon that is being taken away.
            let generation = icon.generation;
            drop(icon);
            self.os.remove_icon(generation).await;
        }
        (state.wanted, state.trouble) = (Wanted::Off, None);
        Ok(())
    }

    /// For a preference that is on already: the icon, and then the hiding.
    async fn put_in_effect(&self, state: &mut State) -> Result<(), String> {
        let generation = self.next_icon().await?;
        self.goes_live(state, generation);
        Ok(())
    }

    /// Make the next icon, under a number no other icon has had.
    async fn next_icon(&self) -> Result<u64, String> {
        let generation = self.made.fetch_add(1, Ordering::SeqCst) + 1;
        self.os.make_icon(generation, self.mark()).await?;
        Ok(generation)
    }

    /// The icon `generation` is there: it gets its updater, and from now on
    /// a close of the main window hides it.
    fn goes_live(&self, state: &mut State, generation: u64) {
        // The updater holds the system's side and the reading of the tasks, and nothing of
        // this owner: it is ended by its icon's end, and by the owner's.
        let (os, tasks) = (Arc::clone(&self.os), Arc::clone(&self.tasks));
        let updater = tokio::spawn(async move {
            loop {
                tokio::time::sleep(UPDATE_EVERY).await;
                os.post_mark(generation, mark_of(&tasks(), Utc::now(), &chrono::Local));
            }
        });
        state.icon = Some(Icon { generation, updater });
        self.hides.store(true, Ordering::SeqCst);
    }

    /// The line as it is now.
    fn mark(&self) -> Mark {
        mark_of(&(self.tasks)(), Utc::now(), &chrono::Local)
    }

    /// Note how `state` stands, for [`Self::view`], and give it. When that
    /// is not what was noted last, whoever shows it is told: a reader that
    /// came while a start or a switching was under way reads again.
    fn noted(&self, state: &State) -> View {
        let wanted = match state.wanted {
            Wanted::Off => "off",
            Wanted::On => "on",
            Wanted::Unreadable(_) => "unreadable",
        };
        let view = View { wanted, effective: state.icon.is_some(), trouble: state.trouble.clone() };
        let was = std::mem::replace(&mut *self.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()), view.clone());
        if was != view {
            self.os.changed();
        }
        view
    }
}

impl<O: Os, P: Prefs> Switch for MenuBar<O, P> {
    fn view(&self) -> View {
        MenuBar::view(self)
    }

    fn set(&self, on: bool) -> BoxFuture<'_, Result<View, String>> {
        Box::pin(MenuBar::set(self, on))
    }

    fn close_requested(&self, window: &str) -> CloseAction {
        MenuBar::close_requested(self, window)
    }

    fn exiting(&self) {
        MenuBar::exiting(self)
    }

    fn hiding(&self) -> u64 {
        MenuBar::hiding(self)
    }

    fn cancel_hiding(&self) {
        MenuBar::cancel_hiding(self)
    }

    fn hide_ready(&self, request: u64) -> BoxFuture<'_, bool> {
        Box::pin(MenuBar::hide_ready(self, request))
    }
}

/// Where the app keeps its one owner, for the window's commands and the
/// window's events. Empty on a system that has no icon to offer, and until
/// the app has made its owner: then nothing is switched, and no close is a
/// hiding.
#[derive(Default)]
pub struct Slot {
    owner: std::sync::OnceLock<Arc<dyn Switch>>,
    /// The app is on its way out. Kept here too, so that it holds for an
    /// owner that is put in afterwards.
    exiting: AtomicBool,
}

impl Slot {
    /// Put the app's owner in. Once: a second one is not taken.
    pub fn fill(&self, owner: Arc<dyn Switch>) -> bool {
        self.owner.set(owner).is_ok()
    }

    pub fn get(&self) -> Option<&Arc<dyn Switch>> {
        self.owner.get()
    }

    /// What closing `window` is to be. Waits for nothing.
    pub fn close_requested(&self, window: &str) -> CloseAction {
        match (self.exiting.load(Ordering::SeqCst), self.get()) {
            (false, Some(owner)) => owner.close_requested(window),
            _ => CloseAction::LetClose,
        }
    }

    /// The app is on its way out: from now on no close is a hiding. Waits
    /// for nothing.
    pub fn exiting(&self) {
        self.exiting.store(true, Ordering::SeqCst);
        if let Some(owner) = self.get() {
            owner.exiting();
        }
    }

    /// A close is to be a hiding: the number the page is to answer with.
    /// `None` when there is nothing to ask for. Waits for nothing.
    pub fn hiding(&self) -> Option<u64> {
        match (self.exiting.load(Ordering::SeqCst), self.get()) {
            (false, Some(owner)) => Some(owner.hiding()),
            _ => None,
        }
    }

    /// Nothing is hidden for the asking that is outstanding. Waits for
    /// nothing.
    pub fn cancel_hiding(&self) {
        if let Some(owner) = self.get() {
            owner.cancel_hiding();
        }
    }

    /// The page's answer to the asking `request`. `true`: the window was
    /// hidden. (On the app's way out the owner hides nothing.)
    pub async fn hide_ready(&self, request: u64) -> bool {
        match self.get() {
            Some(owner) => owner.hide_ready(request).await,
            None => false,
        }
    }
}

/// A click on the Dock's icon (`RunEvent::Reopen`). The window is wanted:
/// an asking to hide it that is still out is taken back, whether or not a
/// window is to be seen (while the page is being asked, the window still
/// is). `true`: no window is to be seen, so the main one is to be shown.
pub fn reopened(slot: &Slot, has_visible_windows: bool) -> bool {
    slot.cancel_hiding();
    !has_visible_windows
}

/// The real system's side, for macOS: the status item with its menu, and the
/// main window.
///
/// Everything of the icon is made, changed and let go of ON the app's main
/// thread, inside a task that is posted to it. Nothing of it is kept or
/// dropped anywhere else: the system's own objects are not for another
/// thread. Whoever asks waits for the task's word on a channel, and never
/// holds a thread for it.
#[cfg(target_os = "macos")]
pub mod os {
    use super::{Mark, Os, MAIN_WINDOW};
    use futures::future::BoxFuture;
    use std::sync::{Arc, Mutex};
    use tauri::menu::{MenuBuilder, MenuItem, MenuItemBuilder};
    use tauri::tray::TrayIconBuilder;
    use tauri::{AppHandle, Emitter, Manager};

    /// The menu's "Show bot-hq".
    pub const SHOW_ITEM: &str = "menu-bar-show";
    /// The menu's "Quit bot-hq".
    pub const QUIT_ITEM: &str = "menu-bar-quit";
    const LINE_ITEM: &str = "menu-bar-line";
    /// Beside the icon while the line warns.
    const WARN_TITLE: &str = "\u{26a0}";

    /// The icon `generation`, by a name no other icon has.
    fn icon_id(generation: u64) -> String {
        format!("bot-hq-menu-bar-{generation}")
    }

    /// The line's item of the icon that is there, with that icon's number.
    type Line = Arc<Mutex<Option<(u64, MenuItem<tauri::Wry>)>>>;

    pub struct TauriOs {
        app: AppHandle,
        line: Line,
    }

    impl TauriOs {
        pub fn new(app: AppHandle) -> Self {
            Self { app, line: Arc::default() }
        }

        /// Run `work` on the app's main thread, and give what it says.
        /// `Err`: the task could not be posted, or the thread let go of it.
        async fn on_main<T: Send + 'static>(&self, work: impl FnOnce(&AppHandle, &Line) -> T + Send + 'static) -> Result<T, String> {
            let (said, word) = tokio::sync::oneshot::channel();
            let (app, line) = (self.app.clone(), Arc::clone(&self.line));
            self.app
                .run_on_main_thread(move || {
                    let _ = said.send(work(&app, &line));
                })
                .map_err(|failed| format!("the app's main thread took no task: {failed}"))?;
            word.await.map_err(|_| "the app's main thread let go of the task".to_string())
        }
    }

    /// Show the main window that is there, and bring it to the front. On
    /// the app's main thread: for the icon's menu, for a click on the Dock,
    /// and for [`Os::show_window`]. No other window is made.
    pub fn show_main(app: &AppHandle) -> Result<(), String> {
        let window = app.get_webview_window(MAIN_WINDOW).ok_or("the app's main window is not there")?;
        window.show().map_err(|failed| failed.to_string())?;
        // A window that was not minimized, or cannot take the focus, is shown all the same.
        let _ = window.unminimize();
        let _ = window.set_focus();
        Ok(())
    }

    /// What the icon's menu asks for. Heard once for the whole app, whatever
    /// icon it is asked from: "Show" is there whether or not the planner is,
    /// and "Quit" is the app's ordinary exit.
    pub fn on_menu_event(app: &AppHandle, item: &str) {
        match item {
            SHOW_ITEM => {
                // The window is wanted: an asking to hide it that is still out is taken back.
                if let Some(slot) = app.try_state::<Arc<super::Slot>>() {
                    slot.cancel_hiding();
                }
                if let Err(why) = show_main(app) {
                    tracing::warn!("the window could not be shown from the menu bar: {why}");
                }
            }
            QUIT_ITEM => {
                // Said first: the exit that follows is never turned into a hiding.
                if let Some(slot) = app.try_state::<Arc<super::Slot>>() {
                    slot.exiting();
                }
                app.exit(0);
            }
            _ => {}
        }
    }

    fn make(app: &AppHandle, line: &Line, generation: u64, mark: &Mark) -> Result<(), String> {
        let said = |failed: tauri::Error| failed.to_string();
        let item = MenuItemBuilder::with_id(LINE_ITEM, &mark.line).enabled(false).build(app).map_err(said)?;
        let menu = MenuBuilder::new(app).item(&item).separator().text(SHOW_ITEM, "Show bot-hq").text(QUIT_ITEM, "Quit bot-hq").build().map_err(said)?;
        let picture = app.default_window_icon().cloned().ok_or("the app has no icon of its own to show")?;
        let mut icon = TrayIconBuilder::with_id(icon_id(generation)).icon(picture).menu(&menu).tooltip(&mark.line).show_menu_on_left_click(true);
        if mark.warn {
            icon = icon.title(WARN_TITLE);
        }
        // The app keeps the icon. What `build` hands back is let go of here, on this thread.
        icon.build(app).map_err(said)?;
        *line.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((generation, item));
        Ok(())
    }

    impl Os for TauriOs {
        fn make_icon(&self, generation: u64, mark: Mark) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move { self.on_main(move |app, line| make(app, line, generation, &mark)).await? })
        }

        fn remove_icon(&self, generation: u64) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                let removed = self
                    .on_main(move |app, line| {
                        let mut line = line.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        if line.as_ref().is_some_and(|(of, _)| *of == generation) {
                            *line = None;
                        }
                        // Taken from the app and let go of here: the last of it, on this thread.
                        drop(app.remove_tray_by_id(&icon_id(generation)));
                    })
                    .await;
                if let Err(why) = removed {
                    tracing::warn!("the menu bar's icon could not be taken away: {why}");
                }
            })
        }

        fn show_window(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.on_main(|app, _| {
                    show_main(app)?;
                    match app.get_webview_window(MAIN_WINDOW).map(|window| window.is_visible()) {
                        Some(Ok(true)) => Ok(()),
                        Some(Ok(false)) => Err("it was asked to show itself, and is not shown".to_string()),
                        Some(Err(failed)) => Err(format!("whether it is shown could not be told: {failed}")),
                        None => Err("the app's main window is not there".to_string()),
                    }
                })
                .await?
            })
        }

        fn post_mark(&self, generation: u64, mark: Mark) {
            let (app, line) = (self.app.clone(), Arc::clone(&self.line));
            // Posted, and not waited for. By the time it is carried out its icon may be gone:
            // then the line's item is another icon's, or nobody's, and nothing is touched.
            let _ = self.app.run_on_main_thread(move || {
                let line = line.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some((_, item)) = line.as_ref().filter(|(of, _)| *of == generation) else {
                    return;
                };
                let _ = item.set_text(&mark.line);
                if let Some(icon) = app.tray_by_id(&icon_id(generation)) {
                    let _ = icon.set_tooltip(Some(&mark.line));
                    let _ = icon.set_title(mark.warn.then_some(WARN_TITLE));
                }
            });
        }

        fn hide_window(&self, still_wanted: Box<dyn FnOnce() -> bool + Send>) -> BoxFuture<'_, Result<bool, String>> {
            Box::pin(async move {
                self.on_main(move |app, _| {
                    // Asked here, on the thread a showing comes in on: one that came meanwhile is not undone.
                    if !still_wanted() {
                        return Ok(false);
                    }
                    let window = app.get_webview_window(MAIN_WINDOW).ok_or("the app's main window is not there")?;
                    window.hide().map_err(|failed| failed.to_string())?;
                    Ok(true)
                })
                .await?
            })
        }

        fn changed(&self) {
            if let Err(failed) = self.app.emit(super::CHANGED_EVENT, ()) {
                tracing::warn!("the window was not told that the menu bar preference had changed: {failed}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use std::collections::VecDeque;
    use tokio::sync::Semaphore;

    /// A stand-in for the system: it notes what it was asked, keeps the icon
    /// and the window as a real one would, and fails or waits when told to.
    #[derive(Default)]
    struct FakeOs {
        /// Everything that was asked, in order.
        asked: Mutex<Vec<String>>,
        /// What the next makings of an icon come to. None left: it is made.
        makings: Mutex<VecDeque<Result<(), String>>>,
        /// What the next showings of the window come to. None left: it is shown.
        showings: Mutex<VecDeque<Result<(), String>>>,
        /// While set: the making of an icon waits here for a permit.
        at_the_icon: Mutex<Option<Arc<Semaphore>>>,
        /// While set: the showing of the window waits here for a permit.
        at_the_show: Mutex<Option<Arc<Semaphore>>>,
        /// While set: the taking away of an icon waits here for a permit.
        at_the_removal: Mutex<Option<Arc<Semaphore>>>,
        /// The icon that is there.
        icon: Mutex<Option<u64>>,
        /// Whether the main window is hidden.
        hidden: AtomicBool,
        /// Every mark that was posted, with the icon it was for.
        marks: Mutex<Vec<(u64, Mark)>>,
        /// While set: a hiding of the window waits here for a permit, before it asks whether it is still wanted.
        at_the_hide: Mutex<Option<Arc<Semaphore>>>,
        /// What the next hidings of the window come to. None left: it is hidden.
        hidings: Mutex<VecDeque<Result<(), String>>>,
        /// How often it was said that how the preference stands has changed.
        changes: AtomicU64,
        /// How often the window was asked to hide itself.
        hide_asks: AtomicU64,
    }

    impl FakeOs {
        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }

        fn icon(&self) -> Option<u64> {
            *self.icon.lock().unwrap()
        }

        fn marks_for(&self, generation: u64) -> usize {
            self.marks.lock().unwrap().iter().filter(|(of, _)| *of == generation).count()
        }

        fn changes(&self) -> u64 {
            self.changes.load(Ordering::SeqCst)
        }

        /// How often the window was asked to hide itself.
        fn hides(&self) -> u64 {
            self.hide_asks.load(Ordering::SeqCst)
        }
    }

    impl Os for FakeOs {
        fn make_icon(&self, generation: u64, _mark: Mark) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(format!("make {generation}"));
                let gate = self.at_the_icon.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let made = self.makings.lock().unwrap().pop_front().unwrap_or(Ok(()));
                if made.is_ok() {
                    *self.icon.lock().unwrap() = Some(generation);
                }
                made
            })
        }

        fn remove_icon(&self, generation: u64) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(format!("remove {generation}"));
                let gate = self.at_the_removal.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let mut icon = self.icon.lock().unwrap();
                if *icon == Some(generation) {
                    *icon = None;
                }
            })
        }

        fn show_window(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push("show".to_string());
                let gate = self.at_the_show.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let shown = self.showings.lock().unwrap().pop_front().unwrap_or(Ok(()));
                if shown.is_ok() {
                    self.hidden.store(false, Ordering::SeqCst);
                }
                shown
            })
        }

        fn post_mark(&self, generation: u64, mark: Mark) {
            self.marks.lock().unwrap().push((generation, mark));
        }

        fn hide_window(&self, still_wanted: Box<dyn FnOnce() -> bool + Send>) -> BoxFuture<'_, Result<bool, String>> {
            Box::pin(async move {
                self.hide_asks.fetch_add(1, Ordering::SeqCst);
                let gate = self.at_the_hide.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                if !still_wanted() {
                    return Ok(false);
                }
                self.hidings.lock().unwrap().pop_front().unwrap_or(Ok(()))?;
                self.hidden.store(true, Ordering::SeqCst);
                Ok(true)
            })
        }

        fn changed(&self) {
            self.changes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A stand-in for where the preference is kept.
    #[derive(Default)]
    struct FakePrefs {
        saved: Mutex<Option<String>>,
        /// While set: reading fails with this.
        unreadable: Mutex<Option<String>>,
        /// What the next writes come to. None left: it is written.
        writings: Mutex<VecDeque<Result<(), String>>>,
        /// Every value that was written.
        written: Mutex<Vec<&'static str>>,
    }

    impl Prefs for Arc<FakePrefs> {
        fn read(&self) -> BoxFuture<'_, Result<Option<String>, String>> {
            Box::pin(async move {
                match self.unreadable.lock().unwrap().clone() {
                    Some(why) => Err(why),
                    None => Ok(self.saved.lock().unwrap().clone()),
                }
            })
        }

        fn write(&self, value: &'static str) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.writings.lock().unwrap().pop_front().unwrap_or(Ok(()))?;
                *self.saved.lock().unwrap() = Some(value.to_string());
                self.written.lock().unwrap().push(value);
                Ok(())
            })
        }
    }

    struct World {
        os: Arc<FakeOs>,
        prefs: Arc<FakePrefs>,
        bar: Arc<MenuBar<FakeOs, Arc<FakePrefs>>>,
    }

    impl World {
        /// With nothing saved.
        fn new() -> Self {
            Self::saved(None)
        }

        fn saved(saved: Option<&str>) -> Self {
            let (os, prefs) = (Arc::new(FakeOs::default()), Arc::new(FakePrefs::default()));
            *prefs.saved.lock().unwrap() = saved.map(str::to_string);
            let tasks = Arc::new(|| Tasks { standing: Standing::Ready, checked: Some(Checked::default()), drivers: None });
            let bar = MenuBar::new(os.clone(), prefs.clone(), tasks);
            Self { os, prefs, bar }
        }

        /// The user closes `window`. What that is to be is said; and when it is to be a hiding,
        /// the page is asked and answers at once, as a page with nothing to put away does.
        async fn close(&self, window: &str) -> CloseAction {
            let action = self.bar.close_requested(window);
            if action == CloseAction::Hide {
                let asked = self.bar.hiding();
                assert!(self.bar.hide_ready(asked).await, "the page answered, and the window was not hidden");
            }
            action
        }

        fn written(&self) -> Vec<&'static str> {
            self.prefs.written.lock().unwrap().clone()
        }

        fn hidden(&self) -> bool {
            self.os.hidden.load(Ordering::SeqCst)
        }

        /// Hold whatever makes an icon until a permit is given.
        fn hold_the_icon(&self) -> Arc<Semaphore> {
            let gate = Arc::new(Semaphore::new(0));
            *self.os.at_the_icon.lock().unwrap() = Some(gate.clone());
            gate
        }

        fn hold_the_show(&self) -> Arc<Semaphore> {
            let gate = Arc::new(Semaphore::new(0));
            *self.os.at_the_show.lock().unwrap() = Some(gate.clone());
            gate
        }

        fn switching(&self, on: bool) -> tokio::task::JoinHandle<Result<View, String>> {
            let bar = self.bar.clone();
            tokio::spawn(async move { bar.set(on).await })
        }
    }

    /// What something that was set going answered. A test waits for that a
    /// few seconds and no longer: an owner that would wait for good (for an
    /// icon nobody lets through) fails its test, and does not hang it.
    async fn answer<T>(going: tokio::task::JoinHandle<T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), going).await.expect("it never answered").unwrap()
    }

    /// Give whatever was spawned its turn, until it waits for something.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn view(wanted: &'static str, effective: bool) -> View {
        View { wanted, effective, trouble: None }
    }

    /// The plan's test. With nothing saved, nothing of this is there: no
    /// icon is made, nothing is written, and closing the window is what it
    /// has always been.
    #[tokio::test]
    async fn by_default_closing_the_window_is_what_it_has_always_been() {
        let w = World::new();
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::LetClose, "before the start");
        assert_eq!(w.bar.start().await, view("off", false));
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose);
        assert_eq!((w.os.asked(), w.written(), w.os.icon()), (vec![], vec![], None));
        // Whatever is saved that is not the one word for "on" is off too.
        for saved in ["0", "", "yes", "true", " 1"] {
            let w = World::saved(Some(saved));
            assert_eq!(w.bar.start().await, view("off", false), "{saved:?}");
            assert_eq!((w.close(MAIN_WINDOW).await, w.os.asked()), (CloseAction::LetClose, vec![]), "{saved:?}");
        }
    }

    /// Finding 4b0fce35. A close hides the window only once the icon is
    /// there and the preference is saved: while the icon is still being
    /// made, a close is an ordinary close.
    #[tokio::test]
    async fn switched_on_a_close_hides_the_main_window_and_only_once_its_icon_is_there() {
        let w = World::new();
        w.bar.start().await;
        let at_the_icon = w.hold_the_icon();
        let switching = w.switching(true);
        settle().await;
        assert_eq!(w.os.asked(), ["make 1"]);
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose, "the window was hidden before its icon was there");
        assert_eq!((w.written(), w.bar.view()), (vec![], view("off", false)));

        at_the_icon.add_permits(1);
        assert_eq!(answer(switching).await, Ok(view("on", true)));
        assert_eq!((w.os.asked(), w.written(), w.os.icon()), (vec!["make 1".to_string()], vec!["1"], Some(1)));
        // Only the main window's close is a hiding.
        assert_eq!(w.close("search-3").await, CloseAction::LetClose);
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::Hide);
        assert!(w.hidden());
        assert_eq!(w.bar.view(), view("on", true));
    }

    /// Finding 4b0fce35, the failing case. The icon cannot be made, and the
    /// user closes the window while that is found out: the window closes,
    /// nothing was saved, and nothing is left behind.
    #[tokio::test]
    async fn an_icon_that_cannot_be_made_changes_nothing_and_hides_nothing() {
        let w = World::new();
        w.bar.start().await;
        w.os.makings.lock().unwrap().push_back(Err("the system gave no status item".to_string()));
        let at_the_icon = w.hold_the_icon();
        let switching = w.switching(true);
        settle().await;
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose);
        at_the_icon.add_permits(1);
        let refused = answer(switching).await.expect_err("it was switched on without an icon");
        assert!(refused.contains("could not be made") && refused.contains("the system gave no status item") && refused.contains("Nothing was changed"), "{refused}");
        assert_eq!((w.written(), w.os.icon(), w.os.asked()), (vec![], None, vec!["make 1".to_string()]));
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose);
        assert_eq!(w.bar.view(), view("off", false));
        // Asked again, with a system that makes it: on, with a number of its own.
        *w.os.at_the_icon.lock().unwrap() = None;
        assert_eq!(w.bar.set(true).await, Ok(view("on", true)));
        assert_eq!((w.os.icon(), w.close(MAIN_WINDOW).await), (Some(2), CloseAction::Hide));
    }

    /// The icon is there, and the preference cannot be saved: the icon this
    /// asking made is taken away again, and nothing is hidden. No write is
    /// tried to put anything back.
    #[tokio::test]
    async fn a_preference_that_cannot_be_saved_takes_its_icon_away_again() {
        let w = World::new();
        w.bar.start().await;
        w.prefs.writings.lock().unwrap().push_back(Err("the database is locked".to_string()));
        let refused = w.bar.set(true).await.expect_err("it was switched on without being saved");
        assert!(refused.contains("could not be saved") && refused.contains("the database is locked"), "{refused}");
        assert_eq!(w.os.asked(), ["make 1", "remove 1"]);
        assert_eq!((w.written(), w.os.icon(), w.close(MAIN_WINDOW).await), (vec![], None, CloseAction::LetClose));
        assert_eq!(w.bar.view(), view("off", false));
    }

    /// Finding 4b0fce35. Switched off while the window is hidden: the hiding
    /// stops first, the window is shown, and only then is its way back
    /// taken away.
    #[tokio::test]
    async fn switching_off_while_hidden_shows_the_window_before_its_icon_goes() {
        let w = World::new();
        w.bar.start().await;
        w.bar.set(true).await.unwrap();
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::Hide);
        let at_the_show = w.hold_the_show();
        let switching = w.switching(false);
        settle().await;
        // The window is being shown: its icon is still there, nothing is saved yet, and a
        // close hides nothing any more.
        assert_eq!((w.os.asked().last().map(String::as_str), w.os.icon(), w.written()), (Some("show"), Some(1), vec!["1"]));
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::LetClose, "a window could still be hidden while its icon was being taken away");
        assert!(w.hidden());

        at_the_show.add_permits(1);
        assert_eq!(answer(switching).await, Ok(view("off", false)));
        assert_eq!(w.os.asked(), ["make 1", "show", "remove 1"]);
        assert_eq!((w.hidden(), w.os.icon(), w.written()), (false, None, vec!["1", "0"]));
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose);
    }

    /// The window cannot be shown: its icon stays, with the hiding, as the
    /// state that worked. Nothing is saved.
    #[tokio::test]
    async fn a_window_that_cannot_be_shown_keeps_its_icon_and_stays_switched_on() {
        let w = World::new();
        w.bar.start().await;
        w.bar.set(true).await.unwrap();
        w.close(MAIN_WINDOW).await;
        w.os.showings.lock().unwrap().push_back(Err("the window is gone".to_string()));
        let refused = w.bar.set(false).await.expect_err("it was switched off with its window hidden");
        assert!(refused.contains("could not be shown") && refused.contains("the window is gone") && refused.contains("stays"), "{refused}");
        assert_eq!((w.os.asked(), w.os.icon(), w.written()), (vec!["make 1".to_string(), "show".to_string()], Some(1), vec!["1"]));
        assert!(w.hidden(), "the stand-in showed a window it was told not to");
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::Hide);
        assert_eq!(w.bar.view(), view("on", true));
        // Asked again, with a window that can be shown: off.
        assert_eq!(w.bar.set(false).await, Ok(view("off", false)));
        assert_eq!((w.hidden(), w.os.icon()), (false, None));
    }

    /// The switching off cannot be saved: it stays on, with its icon. The
    /// window was shown, which harms nothing.
    #[tokio::test]
    async fn a_switching_off_that_cannot_be_saved_stays_on() {
        let w = World::new();
        w.bar.start().await;
        w.bar.set(true).await.unwrap();
        w.prefs.writings.lock().unwrap().push_back(Err("the disk is full".to_string()));
        let refused = w.bar.set(false).await.expect_err("it was switched off without being saved");
        assert!(refused.contains("could not be saved") && refused.contains("the disk is full") && refused.contains("still on"), "{refused}");
        assert_eq!((w.os.asked(), w.os.icon(), w.written()), (vec!["make 1".to_string(), "show".to_string()], Some(1), vec!["1"]));
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::Hide);
        assert_eq!(w.bar.view(), view("on", true));
    }

    /// Finding 4b0fce35. One switching at a time, in the order they were
    /// asked: a switching off that is asked while a switching on is under
    /// way waits for it, and is what stands in the end. And the other way
    /// round.
    #[tokio::test]
    async fn switchings_are_one_at_a_time_in_the_order_they_were_asked() {
        let w = World::new();
        w.bar.start().await;
        let at_the_icon = w.hold_the_icon();
        let on = w.switching(true);
        settle().await;
        let off = w.switching(false);
        settle().await;
        assert_eq!(w.os.asked(), ["make 1"], "the second switching did not wait for the first");
        at_the_icon.add_permits(1);
        assert_eq!((answer(on).await, answer(off).await), (Ok(view("on", true)), Ok(view("off", false))));
        assert_eq!((w.os.asked(), w.written()), (vec!["make 1".to_string(), "show".to_string(), "remove 1".to_string()], vec!["1", "0"]));
        assert_eq!((w.os.icon(), w.close(MAIN_WINDOW).await, w.bar.view()), (None, CloseAction::LetClose, view("off", false)));

        // Off first, on behind it.
        *w.os.at_the_icon.lock().unwrap() = None;
        w.bar.set(true).await.unwrap();
        let at_the_show = w.hold_the_show();
        let off = w.switching(false);
        settle().await;
        let on = w.switching(true);
        settle().await;
        assert_eq!(w.os.asked().last().map(String::as_str), Some("show"));
        at_the_show.add_permits(1);
        assert_eq!((answer(off).await, answer(on).await), (Ok(view("off", false)), Ok(view("on", true))));
        assert_eq!(w.os.asked()[3..], ["make 2", "show", "remove 2", "make 3"]);
        assert_eq!((w.os.icon(), w.written(), w.close(MAIN_WINDOW).await), (Some(3), vec!["1", "0", "1", "0", "1"], CloseAction::Hide));
    }

    /// Asked for what is so already, nothing is done: no second icon, no
    /// write, no window shown.
    #[tokio::test]
    async fn asking_for_what_is_so_already_does_nothing() {
        let w = World::new();
        w.bar.start().await;
        assert_eq!(w.bar.set(false).await, Ok(view("off", false)));
        assert_eq!((w.os.asked(), w.written()), (vec![], vec![]));
        w.bar.set(true).await.unwrap();
        assert_eq!(w.bar.set(true).await, Ok(view("on", true)));
        assert_eq!((w.os.asked(), w.written()), (vec!["make 1".to_string()], vec!["1"]));
    }

    /// At the app's start a saved "on" makes the icon, and only then is a
    /// close a hiding. When the icon cannot be made, the preference stays
    /// what was saved, closing ends the app, and that is said; asking again
    /// tries again.
    #[tokio::test]
    async fn at_the_start_what_was_saved_is_put_into_effect_by_the_same_rule() {
        let w = World::saved(Some("1"));
        let at_the_icon = w.hold_the_icon();
        let starting = tokio::spawn({
            let bar = w.bar.clone();
            async move { bar.start().await }
        });
        settle().await;
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::LetClose, "the window was hidden before its icon was there");
        at_the_icon.add_permits(1);
        assert_eq!(answer(starting).await, view("on", true));
        assert_eq!((w.os.asked(), w.written(), w.close(MAIN_WINDOW).await), (vec!["make 1".to_string()], vec![], CloseAction::Hide));

        let w = World::saved(Some("1"));
        w.os.makings.lock().unwrap().push_back(Err("no status bar".to_string()));
        let started = w.bar.start().await;
        assert_eq!((started.wanted, started.effective), ("on", false));
        assert!(started.trouble.as_deref().is_some_and(|why| why.contains("could not be made") && why.contains("no status bar") && why.contains("ends the app")), "{started:?}");
        assert_eq!((w.close(MAIN_WINDOW).await, w.written()), (CloseAction::LetClose, vec![]));
        assert_eq!(w.bar.set(true).await, Ok(view("on", true)));
        assert_eq!((w.os.asked(), w.os.icon(), w.close(MAIN_WINDOW).await), (vec!["make 1".to_string(), "make 2".to_string()], Some(2), CloseAction::Hide));
        assert_eq!(w.written(), [] as [&str; 0], "what was saved already was saved again");
        // And switched off from that state, with no icon there: only what is saved changes.
        let w = World::saved(Some("1"));
        w.os.makings.lock().unwrap().push_back(Err("no status bar".to_string()));
        w.bar.start().await;
        assert_eq!(w.bar.set(false).await, Ok(view("off", false)));
        assert_eq!((w.os.asked(), w.written()), (vec!["make 1".to_string()], vec!["0"]));
    }

    /// A switching that comes before the start reads what is saved first:
    /// a saved "on" is switched off from "on", with its window shown and
    /// its "off" saved, and is not taken for "off already".
    #[tokio::test]
    async fn a_switching_before_the_start_reads_what_is_saved_first() {
        let w = World::saved(Some("1"));
        assert_eq!(w.bar.set(false).await, Ok(view("off", false)));
        assert_eq!((w.os.asked(), w.written()), (vec!["make 1".to_string(), "show".to_string(), "remove 1".to_string()], vec!["0"]));
        // The start that comes after it finds it done.
        assert_eq!(w.bar.start().await, view("off", false));
        assert_eq!(w.os.asked().len(), 3);
    }

    /// The app's slot: empty, no close is a hiding and there is nothing to
    /// ask; filled, it is the owner's word; and it takes one owner only.
    #[tokio::test]
    async fn the_apps_slot_says_what_its_one_owner_says() {
        let slot = Slot::default();
        assert!(slot.get().is_none());
        assert_eq!(slot.close_requested(MAIN_WINDOW), CloseAction::LetClose);
        let w = World::new();
        assert!(slot.fill(w.bar.clone()));
        assert!(!slot.fill(World::saved(Some("1")).bar), "a second owner was taken");
        assert_eq!(slot.close_requested(MAIN_WINDOW), CloseAction::LetClose);
        assert_eq!(slot.get().unwrap().set(true).await, Ok(view("on", true)));
        assert_eq!((slot.close_requested(MAIN_WINDOW), slot.close_requested("search-3"), slot.get().unwrap().view()), (CloseAction::Hide, CloseAction::LetClose, view("on", true)));
        assert_eq!(w.os.asked(), ["make 1"]);
        // An asking to hide the window, its answer, and its taking back go through to the owner.
        let asked = slot.hiding().expect("nothing was asked");
        assert!(slot.hide_ready(asked).await);
        assert!(w.hidden());
        w.os.hidden.store(false, Ordering::SeqCst);
        let again = slot.hiding().expect("nothing was asked");
        slot.cancel_hiding();
        assert!(!slot.hide_ready(again).await);
        assert!(!w.hidden());
        // An empty slot has nothing to ask, and no answer hides anything.
        let empty = Slot::default();
        assert_eq!((empty.hiding(), empty.hide_ready(1).await), (None, false));
        empty.cancel_hiding();
    }

    /// Once the app is on its way out, no close is a hiding: not while it
    /// is switched on, and not through anything that is switched after. A
    /// Quit is never turned into a hiding.
    #[tokio::test]
    async fn once_the_app_is_on_its_way_out_no_close_is_a_hiding() {
        let w = World::new();
        w.bar.start().await;
        w.bar.set(true).await.unwrap();
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::Hide);
        w.bar.exiting();
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::LetClose);
        // A switching off that fails puts the hiding back as it was: not any more.
        w.os.showings.lock().unwrap().push_back(Err("the app is closing".to_string()));
        assert!(w.bar.set(false).await.is_err());
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::LetClose);
        // Nor does a new icon bring it back.
        w.bar.set(false).await.unwrap();
        w.bar.set(true).await.unwrap();
        assert_eq!((w.os.icon(), w.bar.close_requested(MAIN_WINDOW)), (Some(2), CloseAction::LetClose));
        // Through the app's slot: its owner is told, ...
        let (slot, other) = (Slot::default(), World::new());
        assert!(slot.fill(other.bar.clone()));
        other.bar.set(true).await.unwrap();
        assert_eq!(slot.close_requested(MAIN_WINDOW), CloseAction::Hide);
        let asked = slot.hiding().expect("nothing was asked");
        slot.exiting();
        assert_eq!((slot.close_requested(MAIN_WINDOW), other.bar.close_requested(MAIN_WINDOW)), (CloseAction::LetClose, CloseAction::LetClose));
        // Nothing is asked on the way out, and what was asked before is answered to nothing.
        assert_eq!((slot.hiding(), slot.hide_ready(asked).await, other.bar.hide_ready(asked).await, other.hidden()), (None, false, false, false));
        // ... and it holds for an owner that is put in afterwards.
        let (slot, late) = (Slot::default(), World::new());
        slot.exiting();
        assert!(slot.fill(late.bar.clone()));
        late.bar.set(true).await.unwrap();
        assert_eq!((late.bar.close_requested(MAIN_WINDOW), slot.close_requested(MAIN_WINDOW)), (CloseAction::Hide, CloseAction::LetClose));
    }

    /// Finding 1202ec95. A close that is to be a hiding hides nothing by
    /// itself. The page is asked, under a number, and the window is hidden
    /// when the page answers with that number: once.
    #[tokio::test]
    async fn the_window_is_hidden_only_when_the_page_has_answered() {
        let w = World::new();
        w.bar.set(true).await.unwrap();
        assert_eq!(w.bar.close_requested(MAIN_WINDOW), CloseAction::Hide);
        let asked = w.bar.hiding();
        assert!(asked > 0);
        assert_eq!((w.hidden(), w.os.hides()), (false, 0), "the window was hidden before the page had answered");
        // An answer that names another asking hides nothing.
        assert!(!w.bar.hide_ready(asked + 1).await);
        assert_eq!((w.hidden(), w.os.hides()), (false, 0));
        assert!(w.bar.hide_ready(asked).await);
        assert_eq!((w.hidden(), w.os.hides()), (true, 1));
        // The same answer a second time is an answer to nothing.
        w.os.hidden.store(false, Ordering::SeqCst);
        assert!(!w.bar.hide_ready(asked).await);
        assert_eq!((w.hidden(), w.os.hides()), (false, 1));
    }

    /// A page that never answers, or answers too late, hides nothing: a
    /// window whose page may still be listening stays where it is.
    #[tokio::test(start_paused = true)]
    async fn a_page_that_does_not_answer_in_time_hides_nothing() {
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let asked = w.bar.hiding();
        tokio::time::sleep(HIDE_WAIT + Duration::from_millis(1)).await;
        assert!(!w.bar.hide_ready(asked).await, "a late answer hid the window");
        assert_eq!((w.hidden(), w.os.hides()), (false, 0));
        // Within its time, to the last moment, it does.
        let asked = w.bar.hiding();
        tokio::time::sleep(HIDE_WAIT).await;
        assert!(w.bar.hide_ready(asked).await);
        assert!(w.hidden());
    }

    /// An answer to an older asking hides nothing: a second close asks anew,
    /// and only its own answer counts.
    #[tokio::test]
    async fn an_answer_to_an_older_asking_hides_nothing() {
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let (first, second) = (w.bar.hiding(), w.bar.hiding());
        assert_ne!(first, second);
        assert!(!w.bar.hide_ready(first).await);
        assert_eq!((w.hidden(), w.os.hides()), (false, 0));
        assert!(w.bar.hide_ready(second).await);
        assert!(w.hidden());
    }

    /// The asking is taken back by whatever shows the window or ends the
    /// hiding: "Show" and a click on the Dock, a saying that failed, a
    /// switching off, and the app's way out. An answer that comes
    /// afterwards hides nothing.
    #[tokio::test]
    async fn an_asking_that_was_taken_back_hides_nothing() {
        // Taken back as "Show", the Dock, and a saying that failed do it.
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let asked = w.bar.hiding();
        w.bar.cancel_hiding();
        assert!(!w.bar.hide_ready(asked).await);
        assert_eq!((w.hidden(), w.os.hides()), (false, 0));
        // And the next close asks anew, and is answered.
        assert_eq!(w.close(MAIN_WINDOW).await, CloseAction::Hide);
        assert!(w.hidden());

        // A switching off.
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let asked = w.bar.hiding();
        w.bar.set(false).await.unwrap();
        assert!(!w.bar.hide_ready(asked).await);
        assert_eq!((w.hidden(), w.os.hides()), (false, 0));

        // A switching off that failed: it is still on, and a close hides again, but the
        // asking from before it is not answered any more.
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let asked = w.bar.hiding();
        w.os.showings.lock().unwrap().push_back(Err("the window is gone".to_string()));
        assert!(w.bar.set(false).await.is_err());
        assert!(!w.bar.hide_ready(asked).await, "an asking from before a switching off was answered");
        assert_eq!((w.hidden(), w.bar.close_requested(MAIN_WINDOW)), (false, CloseAction::Hide));

        // The app's way out: what was asked before it, and what is asked after it.
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let asked = w.bar.hiding();
        w.bar.exiting();
        assert!(!w.bar.hide_ready(asked).await);
        let after = w.bar.hiding();
        assert!(!w.bar.hide_ready(after).await);
        assert!(!w.hidden());

        // And an owner for which closing is no hiding hides nothing, whatever it is asked.
        let w = World::new();
        w.bar.start().await;
        let asked = w.bar.hiding();
        assert!(!w.bar.hide_ready(asked).await);
        assert!(!w.hidden());
    }

    /// The window is shown again between the page's answer and the hiding
    /// itself: it stays shown. Whether the hiding is still wanted is asked
    /// at the moment of hiding.
    #[tokio::test]
    async fn a_showing_between_the_answer_and_the_hiding_leaves_the_window_shown() {
        let w = World::new();
        w.bar.set(true).await.unwrap();
        let at_the_hide = Arc::new(Semaphore::new(0));
        *w.os.at_the_hide.lock().unwrap() = Some(at_the_hide.clone());
        let asked = w.bar.hiding();
        let answering = tokio::spawn({
            let bar = w.bar.clone();
            async move { bar.hide_ready(asked).await }
        });
        settle().await;
        assert_eq!(w.os.hides(), 1, "the hiding was not under way");
        w.bar.cancel_hiding();
        at_the_hide.add_permits(1);
        assert!(!answer(answering).await);
        assert!(!w.hidden(), "a window that was shown again was hidden after all");
    }

    /// A window that could not be hidden is said as not hidden.
    #[tokio::test]
    async fn a_window_that_could_not_be_hidden_is_not_said_to_be() {
        let w = World::new();
        w.bar.set(true).await.unwrap();
        w.os.hidings.lock().unwrap().push_back(Err("the window is gone".to_string()));
        let asked = w.bar.hiding();
        assert!(!w.bar.hide_ready(asked).await);
        assert!(!w.hidden());
    }

    /// Advisory 8e43a190. How the preference stands is said whenever it
    /// changes, so that whoever read it while the start was still under way
    /// reads it again. And a switching that fails after the start has put a
    /// saved "on" into effect leaves what stands noted: it is on.
    #[tokio::test]
    async fn how_it_stands_is_said_when_it_changes_and_noted_when_a_switching_fails() {
        let w = World::saved(Some("1"));
        let at_the_icon = w.hold_the_icon();
        let starting = tokio::spawn({
            let bar = w.bar.clone();
            async move { bar.start().await }
        });
        settle().await;
        // A reader that comes now is told what stands now: nothing is in effect yet.
        assert_eq!((w.bar.view(), w.os.changes()), (view("off", false), 0));
        at_the_icon.add_permits(1);
        assert_eq!(answer(starting).await, view("on", true));
        assert_eq!((w.bar.view(), w.os.changes()), (view("on", true), 1), "nobody was told that it had come into effect");
        // What does not change is not said again.
        w.bar.set(true).await.unwrap();
        assert_eq!(w.os.changes(), 1);
        w.bar.set(false).await.unwrap();
        assert_eq!(w.os.changes(), 2);

        // The first thing asked of an owner is a switching off, of a saved "on", and the
        // window cannot be shown: it is on, in effect, and that is what a reader is told.
        let w = World::saved(Some("1"));
        w.os.showings.lock().unwrap().push_back(Err("the window is gone".to_string()));
        assert!(w.bar.set(false).await.is_err());
        assert_eq!((w.bar.view(), w.os.changes(), w.bar.close_requested(MAIN_WINDOW)), (view("on", true), 1, CloseAction::Hide));
        // A start whose icon could not be made is said too, with what is wrong.
        let w = World::saved(Some("1"));
        w.os.makings.lock().unwrap().push_back(Err("no status bar".to_string()));
        let started = w.bar.start().await;
        assert!(started.trouble.is_some());
        assert_eq!((w.bar.view(), w.os.changes()), (started, 1));
    }

    /// Advisory af93dbd4. A click on the Dock takes an asking back also
    /// while the window is still to be seen, which it is for as long as
    /// the page is being asked: the answer that comes afterwards hides
    /// nothing. And it says whether the window is to be shown.
    #[tokio::test]
    async fn a_click_on_the_dock_takes_an_asking_back_whether_or_not_a_window_is_seen() {
        for seen in [true, false] {
            let (slot, w) = (Slot::default(), World::new());
            assert!(slot.fill(w.bar.clone()));
            w.bar.set(true).await.unwrap();
            let asked = slot.hiding().expect("nothing was asked");
            assert_eq!(reopened(&slot, seen), !seen);
            assert!(!slot.hide_ready(asked).await, "seen {seen}: the window was hidden after a click on the Dock");
            assert!(!w.hidden());
        }
        assert!(reopened(&Slot::default(), false));
    }

    /// An owner that is started a second time makes no second icon.
    #[tokio::test]
    async fn a_second_start_makes_no_second_icon() {
        let w = World::saved(Some("1"));
        assert_eq!((w.bar.start().await, w.bar.start().await), (view("on", true), view("on", true)));
        assert_eq!((w.os.asked(), w.os.icon()), (vec!["make 1".to_string()], Some(1)));
    }

    /// With the app's real settings: what is switched on is there for the
    /// next start of the app, under the key the app keeps it by; and a
    /// settings table that takes no write leaves it as it was.
    #[tokio::test]
    async fn the_preference_is_kept_in_the_apps_own_settings() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(crate::storage::Storage::open(&dir.path().join("bot-hq.db")).await.unwrap());
        let tasks = || -> Arc<dyn Fn() -> Tasks + Send + Sync> { Arc::new(|| Tasks { standing: Standing::Starting, checked: None, drivers: None }) };
        let first = MenuBar::new(Arc::new(FakeOs::default()), storage.clone(), tasks());
        assert_eq!(first.start().await, view("off", false));
        assert_eq!(storage.get_setting(PREF_KEY).await.unwrap(), None, "the start wrote the preference");
        assert_eq!(first.set(true).await, Ok(view("on", true)));
        assert_eq!(storage.get_setting(PREF_KEY).await.unwrap().as_deref(), Some("1"));
        drop(first);

        // The next start of the app.
        let os = Arc::new(FakeOs::default());
        let next = MenuBar::new(os.clone(), storage.clone(), tasks());
        assert_eq!(next.start().await, view("on", true));
        assert_eq!(os.asked(), ["make 1"]);
        sqlx::query("CREATE TRIGGER no_setting BEFORE INSERT ON app_settings BEGIN SELECT RAISE(ABORT, 'no setting can be written'); END").execute(storage.pool()).await.unwrap();
        let refused = next.set(false).await.expect_err("it was switched off without being saved");
        assert!(refused.contains("could not be saved") && refused.contains("no setting can be written"), "{refused}");
        assert_eq!((next.view(), next.close_requested(MAIN_WINDOW)), (view("on", true), CloseAction::Hide));
        assert_eq!(storage.get_setting(PREF_KEY).await.unwrap().as_deref(), Some("1"));
        sqlx::query("DROP TRIGGER no_setting").execute(storage.pool()).await.unwrap();
        assert_eq!(next.set(false).await, Ok(view("off", false)));
        assert_eq!(storage.get_setting(PREF_KEY).await.unwrap().as_deref(), Some("0"));
    }

    /// What is saved cannot be read: it is off, and said as not readable,
    /// never as the user's choice. A switching either way saves, and is what
    /// stands then.
    #[tokio::test]
    async fn a_preference_that_cannot_be_read_is_off_and_said_as_unreadable() {
        let w = World::saved(Some("1"));
        *w.prefs.unreadable.lock().unwrap() = Some("the database is locked".to_string());
        let started = w.bar.start().await;
        assert_eq!((started.wanted, started.effective), ("unreadable", false));
        assert!(started.trouble.as_deref().is_some_and(|why| why.contains("could not be read") && why.contains("the database is locked")), "{started:?}");
        assert_eq!((w.close(MAIN_WINDOW).await, w.os.asked()), (CloseAction::LetClose, vec![]));
        assert_eq!(w.bar.set(false).await, Ok(view("off", false)));
        assert_eq!(w.written(), ["0"]);
        assert_eq!(w.bar.set(true).await, Ok(view("on", true)));
        assert_eq!(w.written(), ["0", "1"]);
    }

    /// An icon's line is posted while that icon is there, every few seconds,
    /// and never once it is gone: a later icon gets its own.
    #[tokio::test(start_paused = true)]
    async fn an_icons_line_is_posted_while_it_is_there_and_never_after() {
        let w = World::new();
        w.bar.start().await;
        w.bar.set(true).await.unwrap();
        tokio::time::sleep(UPDATE_EVERY * 3 + Duration::from_millis(10)).await;
        let posted = w.os.marks_for(1);
        assert_eq!(posted, 3, "one line for each {UPDATE_EVERY:?}");
        // Its updater ends before the icon is taken away: while that takes its time, nothing is posted.
        let at_the_removal = Arc::new(Semaphore::new(0));
        *w.os.at_the_removal.lock().unwrap() = Some(at_the_removal.clone());
        let switching = w.switching(false);
        tokio::time::sleep(UPDATE_EVERY * 3).await;
        assert_eq!((w.os.asked().last().map(String::as_str), w.os.marks_for(1)), (Some("remove 1"), posted), "a line was posted for an icon that was being taken away");
        at_the_removal.add_permits(1);
        answer(switching).await.unwrap();
        *w.os.at_the_removal.lock().unwrap() = None;
        tokio::time::sleep(UPDATE_EVERY * 4).await;
        assert_eq!(w.os.marks_for(1), posted, "a line was posted for an icon that is gone");
        w.bar.set(true).await.unwrap();
        tokio::time::sleep(UPDATE_EVERY * 2 + Duration::from_millis(10)).await;
        assert_eq!((w.os.marks_for(1), w.os.marks_for(2)), (posted, 2));
        // An owner that is let go of takes its updater with it.
        let os = w.os.clone();
        drop(w);
        tokio::time::sleep(UPDATE_EVERY * 4).await;
        assert_eq!(os.marks_for(2), 2, "an updater outlived its owner");
    }

    fn ready(at: Option<&str>, list_readable: Option<bool>, trouble: Option<&str>) -> Tasks {
        Tasks { standing: Standing::Ready, checked: Some(Checked { at: at.map(str::to_string), list_readable, trouble: trouble.map(str::to_string) }), drivers: None }
    }

    /// A request of Codex's that waits for the user is said first, and
    /// warns, whatever is said of the tasks; a conversation that asks
    /// nothing is said without a warning of its own; and of Drivers that
    /// are not there, or not known, nothing is said.
    #[test]
    fn the_line_says_first_when_a_driver_waits_for_the_users_answer() {
        let now = Utc.with_ymd_and_hms(2026, 11, 12, 5, 30, 0).unwrap();
        let manila = FixedOffset::east_opt(8 * 3600).unwrap();
        let with = |drivers: Option<DriversNow>, trouble: Option<&str>| mark_of(&Tasks { drivers, ..ready(Some("2026-11-12T05:29:50.250Z"), Some(true), trouble) }, now, &manila);
        let checked = "Tasks last checked at 13:29:50";

        assert_eq!(with(None, None), Mark { line: checked.into(), warn: false });
        assert_eq!(with(Some(DriversNow::default()), None), Mark { line: checked.into(), warn: false });
        assert_eq!(with(Some(DriversNow { talking: 1, asking: 0 }), None), Mark { line: format!("1 project has a conversation with its Driver. {checked}"), warn: false });
        assert_eq!(with(Some(DriversNow { talking: 3, asking: 0 }), None), Mark { line: format!("3 projects have a conversation with their Driver. {checked}"), warn: false });
        // What asks comes first, and warns by itself.
        assert_eq!(with(Some(DriversNow { talking: 2, asking: 1 }), None), Mark { line: format!("1 request waits for your answer in a Driver's conversation. {checked}"), warn: true });
        assert_eq!(with(Some(DriversNow { talking: 1, asking: 4 }), None), Mark { line: format!("4 requests wait for your answer in a Driver's conversation. {checked}"), warn: true });
        // The tasks' own warning stays one, with a conversation that asks nothing.
        let troubled = with(Some(DriversNow { talking: 1, asking: 0 }), Some("the area's database could not be read"));
        assert_eq!(troubled, Mark { line: "1 project has a conversation with its Driver. Tasks could not be checked at 13:29:50: the area's database could not be read".into(), warn: true });
        // A long word about the tasks never pushes what asks off the line: it is said first, and the line stays bounded.
        let long = with(Some(DriversNow { talking: 1, asking: 2 }), Some(&"x".repeat(400)));
        assert!(long.line.starts_with("2 requests wait for your answer in a Driver's conversation. ") && long.line.chars().count() <= LINE_MAX && long.warn, "{long:?}");
        // Not ready: nothing is known of the Drivers, and nothing is said of them.
        assert_eq!(mark_of(&Tasks { standing: Standing::Closing, checked: None, drivers: None }, now, &manila).line, "Tasks are not checked: the app is closing");
    }

    /// The line says when the tasks were last checked, in the clock time of
    /// where the user is, and warns when they are not being checked.
    #[test]
    fn the_line_says_when_the_tasks_were_last_checked_and_warns_when_they_are_not() {
        let now = Utc.with_ymd_and_hms(2026, 11, 12, 5, 30, 0).unwrap();
        let manila = FixedOffset::east_opt(8 * 3600).unwrap();
        let line = |tasks: &Tasks| mark_of(tasks, now, &manila);

        // Checked a moment ago, and the list could be read (or there was no reason to read it).
        for readable in [Some(true), None] {
            assert_eq!(line(&ready(Some("2026-11-12T05:29:50.250Z"), readable, None)), Mark { line: "Tasks last checked at 13:29:50".into(), warn: false });
        }
        // Exactly as old as is allowed, and one second older.
        assert!(!line(&ready(Some("2026-11-12T05:29:00Z"), Some(true), None)).warn);
        assert_eq!(
            line(&ready(Some("2026-11-12T05:28:59Z"), Some(true), None)),
            Mark { line: "Tasks last checked at 13:28:59, and not since".into(), warn: true }
        );
        // Not today, where the user is: the day is said.
        assert_eq!(
            line(&ready(Some("2026-11-11T15:59:59Z"), Some(true), None)),
            Mark { line: "Tasks last checked on 2026-11-11 at 23:59:59, and not since".into(), warn: true }
        );
        // The last look failed, or could not read Claude Code's list.
        assert_eq!(
            line(&ready(Some("2026-11-12T05:29:58Z"), Some(true), Some("the area's database could not be read"))),
            Mark { line: "Tasks could not be checked at 13:29:58: the area's database could not be read".into(), warn: true }
        );
        assert_eq!(
            line(&ready(Some("2026-11-12T05:29:58Z"), Some(false), None)),
            Mark { line: "Tasks checked at 13:29:58 without Claude Code's list of sessions, which could not be read".into(), warn: true }
        );
        // A long reason is cut, on one line.
        let long = line(&ready(Some("2026-11-12T05:29:58Z"), Some(true), Some(&format!("first line\nsecond {}", "x".repeat(400)))));
        assert!(long.line.starts_with("Tasks could not be checked at 13:29:58: first line second xxx") && long.line.ends_with('…') && long.line.chars().count() <= 200, "{}", long.line);
        // No look yet; a time that cannot be read; a time that is ahead of this computer's clock.
        assert_eq!(line(&ready(None, None, None)), Mark { line: "Tasks have not been checked yet".into(), warn: false });
        assert_eq!(line(&ready(Some("yesterday"), Some(true), None)), Mark { line: "When the tasks were last checked cannot be told".into(), warn: true });
        assert_eq!(
            line(&ready(Some("2026-11-12T05:31:00Z"), Some(true), None)),
            Mark { line: "Tasks last checked at 13:31:00, which is ahead of this computer's clock".into(), warn: true }
        );
        // Two seconds ahead is the clocks' own slack.
        assert!(!line(&ready(Some("2026-11-12T05:30:02Z"), Some(true), None)).warn);
        // The planner is not there to check anything.
        let stands = |standing| line(&Tasks { standing, checked: None, drivers: None });
        assert_eq!(stands(Standing::Starting), Mark { line: "The planner is starting: tasks are not checked yet".into(), warn: false });
        assert_eq!(
            stands(Standing::Unavailable("this platform has no Unix sockets".into())),
            Mark { line: "Tasks are not checked: the planner is not available (this platform has no Unix sockets)".into(), warn: true }
        );
        assert_eq!(stands(Standing::Closing), Mark { line: "Tasks are not checked: the app is closing".into(), warn: true });
        // Ready, and nothing is known of a look: said, with a warning.
        assert_eq!(stands(Standing::Ready), Mark { line: "Whether the tasks are checked cannot be told".into(), warn: true });
    }
}
