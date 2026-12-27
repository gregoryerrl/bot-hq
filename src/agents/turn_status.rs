//! Runtime evidence for a delivered ring page. The driver owns the idle
//! observation. It expires on subsequent work or when the driver exits.
use serde::Serialize;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc, Mutex, OnceLock, Weak,
};
use uuid::Uuid;

const UNCONFIRMED: u8 = 0;
const ORDERED: u8 = 1;
const REVOKED: u8 = 2;

#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub(crate) struct TurnPage {
    id: Uuid,
    #[serde(skip)]
    epoch: u64,
    #[serde(skip)]
    idle: Arc<Mutex<Weak<AtomicU8>>>,
    #[serde(skip)]
    probe: Arc<OnceLock<tokio::sync::mpsc::WeakSender<Uuid>>>,
    // Shared with the sending handle, never serialized to the provider.
    #[serde(skip)]
    codex_turn: Arc<OnceLock<String>>,
    #[serde(skip)]
    claude_calls: Arc<Mutex<std::collections::VecDeque<String>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum HookCall<'a> {
    Codex(&'a str),
    Claude(&'a str),
}

impl TurnPage {
    pub(crate) fn new(epoch: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            epoch,
            idle: Default::default(),
            probe: Default::default(),
            codex_turn: Default::default(),
            claude_calls: Default::default(),
        }
    }

    /// A page whose id the caller minted (the prompt gate knows it by it).
    pub(crate) fn with_id(epoch: u64, id: Uuid) -> Self {
        Self { id, ..Self::new(epoch) }
    }

    /// The ring turn this page was dealt in.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn matches_hook(&self, epoch: u64, call: HookCall<'_>) -> bool {
        self.epoch == epoch && match call {
            HookCall::Codex(turn) => self.codex_turn.get().is_some_and(|id| !turn.is_empty() && id == turn),
            HookCall::Claude(tool) => self.claude_calls.lock().unwrap_or_else(|e| e.into_inner())
                .iter().any(|id| !tool.is_empty() && id == tool),
        }
    }

    pub(crate) fn set_probe(&self, tx: &tokio::sync::mpsc::Sender<Uuid>) {
        let _ = self.probe.set(tx.downgrade());
    }

    pub(crate) fn request_idle(&self, epoch: u64) {
        if self.epoch == epoch {
            if let Some(tx) = self.probe.get().and_then(|weak| weak.upgrade()) {
                let _ = tx.try_send(self.id);
            }
        }
    }

    fn observation(&self, epoch: u64) -> Option<Arc<AtomicU8>> {
        if self.epoch != epoch {
            return None;
        }
        self.idle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
    }

    #[cfg(test)]
    pub(crate) fn confirmed_idle(&self, epoch: u64) -> bool {
        self.observation(epoch)
            .is_some_and(|seen| seen.load(Ordering::Acquire) == ORDERED)
    }

    /// Revocation and retirement compete for the same ordered observation.
    /// Once consumed, a delayed report cannot re-arm it.
    pub(crate) fn claim_idle(&self, epoch: u64) -> bool {
        self.observation(epoch).is_some_and(|seen| {
            seen.compare_exchange(ORDERED, REVOKED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })
    }
}

/// The last epoch the ring retired for one installed input, and a wake for
/// that input's pump: a retirement is applied when the ring commits it, not
/// at the provider's next event, which a quiet stream may never send.
#[derive(Debug, Default)]
pub struct Recovered {
    epoch: std::sync::atomic::AtomicU64,
    wake: tokio::sync::Notify,
}

impl Recovered {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub(crate) fn retire(&self, epoch: u64) {
        self.epoch.fetch_max(epoch, Ordering::Release);
        self.wake.notify_one();
    }

    /// Resolves after a retirement since the last wake (spurious wakes are
    /// harmless: the pump compares epochs).
    pub(crate) async fn retired(&self) {
        self.wake.notified().await
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeIdle {
    pub(crate) epoch: u64,
    observed: Weak<AtomicU8>,
}

impl RuntimeIdle {
    // Called in ring command order, after any normal completion preceding
    // this report. Looking at the connector ahead of the pump could retire a
    // good turn while its vote was still in the event queue.
    pub(crate) fn confirm(&self) {
        if let Some(seen) = self.observed.upgrade() {
            let _ =
                seen.compare_exchange(UNCONFIRMED, ORDERED, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

#[derive(Default)]
pub(crate) struct RuntimeTurns {
    page: Option<TurnPage>,
    accepted: bool,
    revision: u64,
    retired: bool,
    idle: Option<Arc<AtomicU8>>,
}

impl RuntimeTurns {
    pub(crate) fn input(&mut self, page: Option<TurnPage>, accepted: bool) {
        self.active();
        self.page = page;
        self.accepted = accepted;
    }

    pub(crate) fn accepts(&self, id: Uuid) -> bool {
        self.accepted && self.page.as_ref().is_some_and(|page| page.id == id)
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn accepted(&mut self, started: Option<&str>) {
        self.accepted = true;
        if let (Some(page), Some(id)) = (&self.page, started) {
            let _ = page.codex_turn.set(id.to_owned());
        }
    }

    pub(crate) fn retire(&mut self) {
        self.active();
        self.retired = true;
    }

    pub(crate) fn active(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(seen) = self.idle.take() {
            seen.store(REVOKED, Ordering::Release);
        }
    }

    pub(crate) fn idle(&mut self) -> Option<RuntimeIdle> {
        let page = self.page.as_ref()?;
        if self.retired || !self.accepted || self.idle.is_some() {
            return None;
        }
        let seen = Arc::new(AtomicU8::new(UNCONFIRMED));
        let observed = Arc::downgrade(&seen);
        *page.idle.lock().unwrap_or_else(|p| p.into_inner()) = observed.clone();
        self.idle = Some(seen);
        Some(RuntimeIdle {
            epoch: page.epoch,
            observed,
        })
    }

    pub(crate) fn claude_event(&mut self, value: &serde_json::Value) -> Option<RuntimeIdle> {
        match value["type"].as_str() {
            Some("user") if value["isReplay"] == true && value["parent_tool_use_id"].is_null() => {
                let echoed = value["uuid"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok());
                if self
                    .page
                    .as_ref()
                    .is_some_and(|page| Some(page.id) == echoed)
                {
                    self.active();
                    self.accepted = true;
                }
            }
            Some("system") if value["subtype"] == "session_state_changed" => {
                if value["state"] == "idle" {
                    return self.idle();
                }
                self.active();
            }
            Some("assistant") => {
                self.active();
                // Only an echoed page owns the tool ids. If the hook beats
                // the stream it leaves the offer for another call.
                if self.accepted && !self.retired && value["parent_tool_use_id"].is_null() {
                    if let (Some(page), Some(blocks)) = (&self.page, value["message"]["content"].as_array()) {
                        let mut calls = page.claude_calls.lock().unwrap_or_else(|e| e.into_inner());
                        for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
                            if let Some(id) = block["id"].as_str() {
                                if calls.len() == 64 { calls.pop_front(); }
                                calls.push_back(id.to_owned());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }
}

impl Drop for RuntimeTurns {
    fn drop(&mut self) {
        self.active();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pressing_line_matches_only_the_page_that_observed_the_call() {
        let mut turns = RuntimeTurns::default();
        let old = TurnPage::new(12);
        let new = TurnPage::new(13);
        let tool = |id: &str| json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id}]}});
        turns.input(Some(old.clone()), true);
        turns.claude_event(&tool("old"));
        turns.input(Some(new.clone()), false);
        turns.claude_event(&tool("before-echo"));
        turns.claude_event(&json!({"type":"user","isReplay":true,"uuid":new.id}));
        turns.claude_event(&tool("new"));
        assert!(old.matches_hook(12, HookCall::Claude("old")));
        assert!(!old.matches_hook(13, HookCall::Claude("old")));
        assert!(!new.matches_hook(13, HookCall::Claude("old")));
        assert!(!new.matches_hook(13, HookCall::Claude("before-echo")));
        assert!(new.matches_hook(13, HookCall::Claude("new")));
        assert!(!new.matches_hook(13, HookCall::Codex("new")));
        let steered = TurnPage::new(14);
        turns.input(Some(steered.clone()), false);
        turns.accepted(None);
        assert!(!steered.matches_hook(14, HookCall::Codex("old")));
    }

    #[tokio::test]
    async fn claude_input_replay_and_idle_cross_the_stdio_pumps_in_order() {
        use crate::agents::{AgentEvent, OutgoingUserMessage};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::sync::mpsc;

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (host, child) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(host);
        let (child_out, mut child_in) = tokio::io::split(child);
        let mut lines = BufReader::new(child_out).lines();
        let (messages, inputs) = mpsc::channel(4);
        let (_controls, control_rx) = mpsc::channel(4);
        let (events, mut rx) = mpsc::channel(4);
        let status = Arc::new(Mutex::new(RuntimeTurns::default()));
        let write = tokio::spawn(crate::agents::input::pump_inputs_observed(
            writer,
            inputs,
            control_rx,
            "worker".into(),
            Some(status.clone()),
        ));
        let read = tokio::spawn(crate::agents::events::pump_events_with_controls(
            reader,
            events,
            None,
            Some(status),
        ));
        let page = TurnPage::new(5);
        let mut message = OutgoingUserMessage::text("work");
        message.page = Some(page.clone());
        messages.send(message).await.unwrap();
        let input: serde_json::Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(input["uuid"], page.id.to_string());
        for event in [
            json!({"type":"system","subtype":"session_state_changed","state":"idle"}),
            json!({"type":"system","subtype":"session_state_changed","state":"running"}),
            json!({"type":"user","message":input["message"],"uuid":input["uuid"],"isReplay":true}),
            json!({"type":"result","subtype":"success","is_error":false}),
            json!({"type":"system","subtype":"session_state_changed","state":"idle"}),
        ] {
            child_in
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }
        // The echo names the page it accepted (#216), in order.
        assert!(matches!(
            rx.recv().await,
            Some(AgentEvent::PromptEchoed(id)) if id == page.id.to_string()
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentEvent::TurnComplete { .. })
        ));
        let Some(AgentEvent::RuntimeIdle(report)) = rx.recv().await else {
            panic!("ordered idle")
        };
        assert!(!page.confirmed_idle(5));
        report.confirm();
        assert!(page.confirmed_idle(5));
        drop(messages);
        child_in.shutdown().await.unwrap();
        drop(lines);
        drop(child_in);
        write.await.unwrap();
        read.await.unwrap();
        }).await.expect("the stdio pumps completed");
    }

    #[test]
    fn claude_idle_requires_the_last_written_page_to_be_echoed_and_stays_revocable() {
        let mut runtime = RuntimeTurns::default();
        let first = TurnPage::new(1);
        let next = TurnPage::new(2);
        let idle = json!({"type":"system","subtype":"session_state_changed","state":"idle"});
        let echo = |page: &TurnPage| json!({"type":"user","uuid":page.id,"isReplay":true,"parent_tool_use_id":null});
        runtime.input(Some(first.clone()), false);
        assert!(
            runtime.claude_event(&idle).is_none(),
            "idle before stdin is read"
        );
        runtime.claude_event(&echo(&first));
        let report = runtime.claude_event(&idle).unwrap();
        assert!(
            !first.confirmed_idle(1),
            "the pump can still hold the normal completion"
        );
        runtime.input(Some(next.clone()), false);
        report.confirm();
        assert!(
            !first.confirmed_idle(1),
            "a delayed report cannot revive a retired observation"
        );
        runtime.claude_event(&echo(&first));
        assert!(
            runtime.claude_event(&idle).is_none(),
            "an earlier input's echo"
        );
        runtime.claude_event(&echo(&next));
        let report = runtime.claude_event(&idle).unwrap();
        report.confirm();
        assert!(next.confirmed_idle(2));
        assert!(!next.confirmed_idle(3));
        runtime.claude_event(
            &json!({"type":"system","subtype":"session_state_changed","state":"requires_action"}),
        );
        report.confirm();
        assert!(
            !next.confirmed_idle(2),
            "a turn waiting for action is still live"
        );
        let replacement = runtime.claude_event(&idle).unwrap();
        drop(runtime);
        replacement.confirm();
        assert!(
            !next.confirmed_idle(2),
            "a replacement process cannot inherit idle"
        );
    }
}
