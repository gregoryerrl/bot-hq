//! One admission point for inputs that can create work at the stop boundary.
use anyhow::{ensure, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    inputs: usize,
    closed_by: Option<String>,
}

#[derive(Default)]
pub(crate) struct Barrier {
    state: Mutex<State>,
    deals: AtomicBool,
}

pub(crate) struct Input(Arc<Barrier>);
impl Drop for Input {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inputs -= 1;
    }
}

impl Barrier {
    pub(crate) fn admit(self: &Arc<Self>) -> Result<Input> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = &state.closed_by {
            anyhow::bail!("bot-hq is restarting ({id}); retry after startup");
        }
        state.inputs += 1;
        Ok(Input(self.clone()))
    }

    /// No queued writer: an operation already inside can enter its nested
    /// persistence or claim path. The worker retries after all inputs finish.
    pub(crate) fn try_close(&self, id: &str) -> Result<bool> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(state.closed_by.is_none(), "restart barrier already closed");
        if state.inputs != 0 {
            return Ok(false);
        }
        state.closed_by = Some(id.to_owned());
        Ok(true)
    }

    pub(crate) fn park_deals(&self, id: &str) -> Result<()> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            state.closed_by.as_deref() == Some(id),
            "restart does not own the barrier"
        );
        self.deals.store(true, Ordering::Release);
        Ok(())
    }
    pub(crate) fn deals_parked(&self) -> bool {
        self.deals.load(Ordering::Acquire)
    }

    pub(crate) fn open(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed_by.as_deref() != Some(id) {
            return false;
        }
        self.deals.store(false, Ordering::Release);
        state.closed_by = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_inputs_finish_before_close_and_only_the_owner_can_resume() {
        let gate = Arc::new(Barrier::default());
        let a = gate.admit().unwrap();
        assert!(!gate.try_close("r-one").unwrap());
        let nested = gate.admit().unwrap();
        drop(a);
        assert!(!gate.try_close("r-one").unwrap());
        drop(nested);
        assert!(gate.try_close("r-one").unwrap());
        assert!(gate.admit().is_err() && !gate.deals_parked());
        gate.park_deals("r-one").unwrap();
        assert!(!gate.open("r-two") && gate.deals_parked());
        assert!(gate.open("r-one") && gate.admit().is_ok() && !gate.deals_parked());
    }
}
