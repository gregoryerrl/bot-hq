//! A replacement refused before storage can be retried by its writer (#288).
//! Nothing here is serialized. The timer holds neither the body nor the bridge.
use super::SignalingBridge;
use std::sync::Arc;
use tokio::time::{Duration, Instant};

/// Only these pre-write refusals can issue or renew a retry name. Never infer
/// that from text, which may contain arbitrary quoted input or a post-save error.
#[derive(Debug)]
pub(crate) struct RefusedReplace(pub String);

impl std::fmt::Display for RefusedReplace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RefusedReplace {}

#[derive(PartialEq, Eq)]
pub(crate) enum Destination {
    Doc {
        slug: String,
        phase: Option<String>,
        reviewer_copy: bool,
    },
    Library {
        project: String,
        file: String,
    },
}

pub(crate) enum Source {
    Text(String),
    Promotion(Box<crate::storage::SessionDocument>),
}

impl Source {
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Promotion(doc) => &doc.body,
        }
    }
}

pub(super) struct Slot {
    name: String,
    destination: Destination,
    until: Instant,
    // Empty while a retry is executing. Its refusal may put the source
    // back only into this same slot, with the same absolute deadline.
    source: Option<Source>,
}

type Writer = (String, String);

impl SignalingBridge {
    pub(crate) fn claim_body(
        &self,
        writer: &Writer,
        destination: &Destination,
        name: &str,
    ) -> Option<Source> {
        let mut slots = self.refused_bodies.lock().unwrap();
        let slot = slots.get_mut(writer)?;
        if slot.name != name || slot.destination != *destination || Instant::now() >= slot.until {
            return None;
        }
        slot.source.take()
    }

    pub(crate) fn keep_body(
        self: &Arc<Self>,
        writer: Writer,
        destination: Destination,
        source: Source,
        retry: Option<&str>,
    ) -> Option<String> {
        let mut slots = self.refused_bodies.lock().unwrap();
        if let Some(name) = retry {
            let slot = slots.get_mut(&writer)?;
            if slot.name != name || Instant::now() >= slot.until {
                return None;
            }
            slot.source = Some(source);
            return Some(name.to_owned());
        }

        let name = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
        let until = Instant::now() + Duration::from_secs(3600);
        let prior = slots.insert(
            writer.clone(),
            Slot {
                name: name.clone(),
                destination,
                until,
                source: Some(source),
            },
        );
        // One timer per writer. A later refusal replaces the deadline as
        // well as the body, so the original timer checks again on waking.
        if prior.is_none() {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                let mut deadline = until;
                loop {
                    tokio::time::sleep_until(deadline).await;
                    let Some(bridge) = weak.upgrade() else { break };
                    let mut slots = bridge.refused_bodies.lock().unwrap();
                    let Some(slot) = slots.get(&writer) else {
                        break;
                    };
                    deadline = slot.until;
                    if deadline <= Instant::now() {
                        slots.remove(&writer);
                        break;
                    }
                }
            });
        }
        Some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn refused_body_retry_expires_even_if_repeated_or_idle() {
        let bridge = SignalingBridge::new();
        let writer = ("session".to_string(), "writer".to_string());
        let target = || Destination::Library {
            project: "example".into(),
            file: "notes.md".into(),
        };
        let save = || {
            bridge
                .keep_body(writer.clone(), target(), Source::Text("first".into()), None)
                .unwrap()
        };
        let first = save();
        let prior = bridge.claim_body(&writer, &target(), &first).unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        let next = save();
        assert!(bridge
            .keep_body(writer.clone(), target(), prior, Some(&first))
            .is_none());
        tokio::time::advance(Duration::from_secs(3540)).await;
        tokio::task::yield_now().await;
        let pending = bridge.claim_body(&writer, &target(), &next).unwrap();
        bridge
            .keep_body(writer.clone(), target(), pending, Some(&next))
            .unwrap();
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(bridge.claim_body(&writer, &target(), &next).is_none());
        tokio::task::yield_now().await;
        assert!(bridge.refused_bodies.lock().unwrap().is_empty());
    }
}
