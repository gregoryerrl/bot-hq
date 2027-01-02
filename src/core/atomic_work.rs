//! Session-wide hold for a running atomic tool or an output pump whose
//! queued tool events may not yet have reached the turn logic.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Default, Debug)]
pub struct AtomicWork {
    holds: AtomicUsize,
}

impl AtomicWork {
    pub(crate) fn pending(&self) -> bool {
        self.holds.load(Ordering::Acquire) != 0
    }

    pub(crate) fn hold(self: &Arc<Self>) -> AtomicWorkHold {
        self.holds.fetch_add(1, Ordering::AcqRel);
        AtomicWorkHold(Arc::clone(self))
    }
}

pub(crate) struct AtomicWorkHold(Arc<AtomicWork>);

impl Drop for AtomicWorkHold {
    fn drop(&mut self) {
        self.0.holds.fetch_sub(1, Ordering::AcqRel);
    }
}
