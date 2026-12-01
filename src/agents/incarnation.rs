//! Lifetime of one installed participant runtime (including its CLI retries).
//!
//! Killing the process is asynchronous. This fence separately revokes its
//! host-side writers and waits for writes already admitted to finish before a
//! replacement can be published under the same participant id/slug.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::{RwLock, RwLockReadGuard};

#[derive(Debug)]
pub struct Incarnation {
    id: String,
    active: AtomicBool,
    writers: Arc<RwLock<()>>,
    commands: std::sync::Mutex<CommandChildren>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CommandTicket { epoch: u64, generation: u64 }
#[derive(Clone, Debug)]
pub(crate) struct CommandStop { pub reason: String, pub at: tokio::time::Instant }
#[derive(Default, Debug)]
struct CommandChildren {
    generation: u64,
    closed: bool,
    ended_epoch: u64,
    pause_requested: Option<tokio::time::Instant>,
    children: std::collections::HashMap<String, (u64, tokio::sync::watch::Sender<Option<CommandStop>>)>,
}

pub(crate) struct CommandRegistration { owner: Arc<Incarnation>, id: String, ticket: CommandTicket }
impl CommandRegistration {
    /// The final start check and synchronous spawn share the interrupt lock.
    pub(crate) fn start<T>(&self, spawn: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        let state = self.owner.commands.lock().unwrap_or_else(|e|e.into_inner());
        if !self.owner.is_active() || state.closed || self.ticket.epoch <= state.ended_epoch
            || self.ticket.generation != state.generation || !state.children.contains_key(&self.id) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "issuer stopped before command spawn; NOT RUN"));
        }
        spawn()
    }
}
impl Drop for CommandRegistration {
    fn drop(&mut self) { self.owner.commands.lock().unwrap_or_else(|e|e.into_inner()).children.remove(&self.id); }
}

impl Incarnation {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            id: uuid::Uuid::new_v4().to_string(),
            active: AtomicBool::new(true),
            writers: Arc::new(RwLock::new(())),
            commands: std::sync::Mutex::new(CommandChildren::default()),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn command_ticket(&self, epoch: u64) -> Option<CommandTicket> {
        let state = self.commands.lock().unwrap_or_else(|e|e.into_inner());
        (self.is_active() && !state.closed && epoch > state.ended_epoch)
            .then_some(CommandTicket { epoch, generation:state.generation })
    }

    pub(crate) fn attach_command(self: &Arc<Self>, ticket: CommandTicket)
        -> Option<(CommandRegistration, tokio::sync::watch::Receiver<Option<CommandStop>>)> {
        let mut state = self.commands.lock().unwrap_or_else(|e|e.into_inner());
        if !self.is_active() || state.closed || ticket.epoch <= state.ended_epoch || ticket.generation != state.generation { return None; }
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::watch::channel(None);
        state.children.insert(id.clone(), (ticket.epoch, tx));
        Some((CommandRegistration {owner:Arc::clone(self),id,ticket}, rx))
    }

    pub(crate) fn stop_commands(&self, reason: &str, epoch: Option<u64>, close: bool) {
        let mut state = self.commands.lock().unwrap_or_else(|e|e.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.closed |= close;
        if let Some(epoch) = epoch { state.ended_epoch = state.ended_epoch.max(epoch); }
        // Pause may already have spent eight seconds deferring the native
        // interrupt. Other interrupt sources get the same grace from now.
        let now=tokio::time::Instant::now();
        let at=if reason=="cancel" { state.pause_requested.take().unwrap_or(now) } else {now};
        for (_, stop) in state.children.values() {
            stop.send_if_modified(|current| {
                if current.is_some() { return false; }
                *current = Some(CommandStop {reason:reason.into(),at}); true
            });
        }
    }

    pub(crate) fn note_command_pause(&self) {
        self.commands.lock().unwrap_or_else(|e|e.into_inner()).pause_requested=Some(tokio::time::Instant::now());
    }

    pub(crate) fn end_command_epoch(&self, epoch: u64) {
        let mut state = self.commands.lock().unwrap_or_else(|e|e.into_inner());
        state.ended_epoch = state.ended_epoch.max(epoch);
        for (owned, stop) in state.children.values() {
            if *owned == epoch { stop.send_if_modified(|current| {
                if current.is_some() { return false; }
                *current=Some(CommandStop {reason:"parent turn ended".into(),at:tokio::time::Instant::now()}); true
            }); }
        }
    }

    /// Keep the lease through every await that can mutate host state. A check
    /// followed by an unguarded async write would still race retirement.
    pub async fn enter(&self) -> Option<RwLockReadGuard<'_, ()>> {
        if !self.is_active() {
            return None;
        }
        let lease = self.writers.read().await;
        self.is_active().then_some(lease)
    }

    /// A queued control keeps its lease through the eventual delivery, even
    /// when selection and execution live in different functions.
    pub async fn enter_owned(&self) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        if !self.is_active() {
            return None;
        }
        let lease = Arc::clone(&self.writers).read_owned().await;
        self.is_active().then_some(lease)
    }

    /// Revoke new writers immediately, then drain admitted ones. Cancellation
    /// cannot reactivate the old runtime; a retry can finish draining it.
    pub async fn retire(&self) {
        self.active.store(false, Ordering::Release);
        self.stop_commands("parent runtime retired",None,true);
        let _drained = self.writers.write().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn command_tickets_cover_interrupts_and_retirement() {
        let owner=Incarnation::new();
        let ticket=owner.command_ticket(1).unwrap();
        let (registration,stopped)=owner.attach_command(ticket).unwrap();
        assert_eq!(registration.start(||Ok(7)).unwrap(),7);
        owner.stop_commands("halt-self-declared",Some(1),false);
        assert!(stopped.borrow().as_ref().unwrap().reason.contains("halt"));
        assert!(registration.start(||Ok(7)).is_err());
        assert!(owner.attach_command(ticket).is_none());
        assert!(owner.command_ticket(1).is_none());
        let next=owner.command_ticket(2).unwrap();
        let (next,stopped)=owner.attach_command(next).unwrap();
        owner.end_command_epoch(1);
        assert!(stopped.borrow().is_none());
        assert!(next.start(||Ok(())).is_ok());
        owner.retire().await;
        assert!(stopped.borrow().is_some());
        let replacement=Incarnation::new();
        let (new,signal)=replacement.attach_command(replacement.command_ticket(1).unwrap()).unwrap();
        owner.stop_commands("late old stop",None,true);
        assert!(signal.borrow().is_none());
        assert!(new.start(||Ok(())).is_ok());
    }

    #[test]
    fn command_pause_grace_is_not_restarted_after_native_deferral() {
        let owner=Incarnation::new();
        let (_registration,signal)=owner.attach_command(owner.command_ticket(1).unwrap()).unwrap();
        let at=tokio::time::Instant::now()-std::time::Duration::from_secs(8);
        owner.commands.lock().unwrap().pause_requested=Some(at);
        owner.stop_commands("cancel",Some(1),false);
        assert_eq!(signal.borrow().as_ref().unwrap().at,at);
        owner.stop_commands("parent process stopped",None,true);
        assert_eq!(signal.borrow().as_ref().unwrap().at,at,"later teardown must not restart a grace");
    }

    #[tokio::test]
    async fn retirement_waits_for_an_admitted_async_write_and_refuses_new_ones() {
        let incarnation = Incarnation::new();
        let lease = incarnation.enter().await.unwrap();
        let retired = incarnation.clone();
        let mut task = tokio::spawn(async move { retired.retire().await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut task)
                .await
                .is_err()
        );
        assert!(!incarnation.is_active());
        assert!(incarnation.enter().await.is_none());
        drop(lease);
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(incarnation.enter().await.is_none());
        let replacement = Incarnation::new();
        assert_ne!(replacement.id(), incarnation.id());
        assert!(replacement.enter().await.is_some());
    }

    #[tokio::test]
    async fn a_cancelled_retirement_never_reactivates_the_old_runtime() {
        let incarnation = Incarnation::new();
        let lease = incarnation.enter().await.unwrap();
        let retired = incarnation.clone();
        let mut task = tokio::spawn(async move { retired.retire().await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut task)
                .await
                .is_err()
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(lease);
        assert!(incarnation.enter().await.is_none());
        incarnation.retire().await;
    }
}
