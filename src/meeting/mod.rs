//! The session meeting: one voice meeting per session, outside the turn ring.
//!
//! Slice 1 (plan `s-fcf14763`): the work hold (this file + [`store`]), the
//! meeting's own Codex process and research tools (later modules), and the
//! dialog. Everything that mutates a session's meeting goes through ONE
//! serialized owner, [`MeetingSlot`], and is written to disk before it is
//! reported (EYES-2 68a5d6bc): an atomic rename protects the file's bytes, not
//! a read-modify-write raced by two callbacks.

pub mod store;

use anyhow::Result;
use serde::Serialize;
use specta::Type;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// The hold as the UI and the Driver see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct HoldView {
    pub active: bool,
    pub since: Option<String>,
    /// Why the stored state could not be read. While set, work stays held
    /// until Resume work writes a fresh state.
    pub state_error: Option<String>,
}

/// One session's meeting, behind its own lock.
pub struct MeetingSlot {
    pub(crate) inner: tokio::sync::Mutex<MeetingInner>,
}

/// The in-memory source of truth for one session's meeting.
pub struct MeetingInner {
    pub state: store::MeetingState,
    /// Set when the file existed but could not be read. The state then holds
    /// (fail closed) and the next successful write replaces it, keeping the
    /// unreadable bytes beside it for inspection.
    pub state_error: Option<String>,
}

impl MeetingInner {
    fn load(data_dir: &std::path::Path, session_id: &str) -> Self {
        match store::load(data_dir, session_id) {
            store::Loaded::Missing => Self { state: store::MeetingState::fresh(), state_error: None },
            store::Loaded::Valid(state) => Self { state, state_error: None },
            store::Loaded::Unreadable(why) => {
                let mut state = store::MeetingState::fresh();
                state.hold.active = true;
                Self { state, state_error: Some(why) }
            }
        }
    }

    pub fn hold_view(&self) -> HoldView {
        HoldView {
            active: self.state.hold.active,
            since: self.state.hold.since.clone(),
            state_error: self.state_error.clone(),
        }
    }
}

/// Every session's meeting owner.
pub struct MeetingRegistry {
    data_dir: PathBuf,
    slots: std::sync::Mutex<HashMap<String, Arc<MeetingSlot>>>,
}

impl MeetingRegistry {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir, slots: std::sync::Mutex::new(HashMap::new()) }
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The session's slot, loading its state on first use. The id is
    /// validated by the store before any path is built from it.
    pub fn slot(&self, session_id: &str) -> Result<Arc<MeetingSlot>> {
        store::meeting_dir(&self.data_dir, session_id)?;
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slot) = slots.get(session_id) {
            return Ok(Arc::clone(slot));
        }
        let slot = Arc::new(MeetingSlot {
            inner: tokio::sync::Mutex::new(MeetingInner::load(&self.data_dir, session_id)),
        });
        slots.insert(session_id.to_string(), Arc::clone(&slot));
        Ok(slot)
    }

    pub async fn hold_view(&self, session_id: &str) -> Result<HoldView> {
        let slot = self.slot(session_id)?;
        let inner = slot.inner.lock().await;
        Ok(inner.hold_view())
    }

    /// Turn the work hold on or off, write-through. On error nothing changed:
    /// neither the file, the in-memory state nor (the caller's job, after
    /// this returns) the ring.
    pub async fn set_hold(&self, session_id: &str, on: bool, by: &str) -> Result<HoldView> {
        let slot = self.slot(session_id)?;
        let mut inner = slot.inner.lock().await;
        let mut next = inner.state.clone();
        next.version = store::STATE_VERSION;
        if on {
            if !next.hold.active || next.hold.since.is_none() {
                next.hold.since = Some(crate::storage::now_utc());
            }
            next.hold.active = true;
            next.hold.by = Some(by.to_string());
        } else {
            next.hold = store::HoldState::default();
        }
        if inner.state_error.is_some() {
            keep_unreadable_copy(&self.data_dir, session_id);
        }
        store::save(&self.data_dir, session_id, &next)?;
        inner.state = next;
        inner.state_error = None;
        Ok(inner.hold_view())
    }
}

/// Before the first write over a state file that could not be read, copy the
/// unreadable bytes aside (`state.json.unreadable-<stamp>`) so the replace
/// does not destroy the evidence. A COPY, not a rename: if the write after it
/// fails, the unreadable file must still be there to keep the hold on.
/// Best effort.
fn keep_unreadable_copy(data_dir: &std::path::Path, session_id: &str) {
    if let Ok(path) = store::state_path(data_dir, session_id) {
        if path.is_file() {
            let stamp = crate::storage::now_utc().replace([':', '.'], "-");
            let _ = std::fs::copy(&path, path.with_file_name(format!("state.json.unreadable-{stamp}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hold_is_written_before_it_is_reported_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        assert!(!reg.hold_view("s-1").await.unwrap().active);
        let on = reg.set_hold("s-1", true, "user").await.unwrap();
        assert!(on.active && on.since.is_some());
        assert_eq!(store::hold_seed(dir.path(), "s-1"), store::HoldSeed::Held);
        // A fresh registry (an app restart) reads the same hold.
        let again = MeetingRegistry::new(dir.path().to_path_buf());
        assert!(again.hold_view("s-1").await.unwrap().active);
        let off = again.set_hold("s-1", false, "user").await.unwrap();
        assert!(!off.active);
        assert_eq!(store::hold_seed(dir.path(), "s-1"), store::HoldSeed::NotHeld);
    }

    /// Unreadable state is held, says why, and only a successful write (the
    /// Resume) clears it — keeping the unreadable bytes beside the new file.
    #[tokio::test]
    async fn unreadable_state_holds_until_a_write_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = store::state_path(dir.path(), "s-2").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{torn").unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        let view = reg.hold_view("s-2").await.unwrap();
        assert!(view.active && view.state_error.is_some(), "{view:?}");
        let resumed = reg.set_hold("s-2", false, "user").await.unwrap();
        assert!(!resumed.active && resumed.state_error.is_none());
        assert_eq!(store::hold_seed(dir.path(), "s-2"), store::HoldSeed::NotHeld);
        let kept = std::fs::read_dir(path.parent().unwrap()).unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("state.json.unreadable-")).count();
        assert_eq!(kept, 1, "the unreadable bytes are kept, not destroyed");
    }

    /// A failed write changes nothing in memory (EYES-2 68a5d6bc): the hold
    /// stays as it was and the caller is told.
    #[tokio::test]
    async fn a_failed_write_leaves_the_hold_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        reg.set_hold("s-3", true, "user").await.unwrap();
        // Make the meeting dir unwritable by replacing it with a file.
        let mdir = store::meeting_dir(dir.path(), "s-3").unwrap();
        std::fs::remove_dir_all(&mdir).unwrap();
        std::fs::write(&mdir, b"not a dir").unwrap();
        assert!(reg.set_hold("s-3", false, "user").await.is_err());
        assert!(reg.hold_view("s-3").await.unwrap().active, "memory still says held");
    }

    /// Concurrent writers are serialized: N toggles from N tasks leave the file
    /// and memory agreeing, whatever the interleaving.
    #[tokio::test]
    async fn concurrent_hold_changes_are_serialized() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let mut tasks = Vec::new();
        for i in 0..16 {
            let reg = Arc::clone(&reg);
            tasks.push(tokio::spawn(async move { reg.set_hold("s-4", i % 2 == 0, "user").await.unwrap() }));
        }
        for t in tasks { t.await.unwrap(); }
        let memory = reg.hold_view("s-4").await.unwrap().active;
        let disk = store::hold_seed(dir.path(), "s-4").held();
        assert_eq!(memory, disk);
    }
}
