//! What the meeting writes to the bot-hq log: metadata only, by construction
//! (EYES-2 db1c0d8c). Nothing here logs a free-form string from the provider,
//! the app-server or the dialog: categories come from allowlists, everything
//! else is a bounded number or a validated id. Completed transcript text stays
//! in the private, redacted transcript file and nowhere else.
//!
//! Three sources reach the log through this module: the pump's app-server
//! notifications ([`log_notification`]), the meeting app-server's stderr
//! ([`count_stderr`]) and the dialog's two-second samples
//! ([`MeetingDiagSample`], refused whole when a field is unknown or out of
//! range).

use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::Value;
use specta::Type;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tracing::{debug, info, warn};

/// The dialog's microphone, as one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum MicState {
    /// No microphone: the meeting listens and the user types.
    None,
    Live,
    /// The dialog's Mute is on.
    Muted,
    /// The track ended (device unplugged, permission revoked).
    Ended,
    /// A microphone track exists but no level meter could run.
    MeterUnavailable,
}

/// The service's data-channel events since the previous sample, by category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct ServiceCounts {
    pub session_started: u32,
    /// `turn.created` with `role: "user"` — a provider-side user turn, not
    /// proof that it came from the microphone.
    pub user_turns: u32,
    pub assistant_turns: u32,
    pub input_transcript: u32,
    pub output_transcript: u32,
    pub delegations: u32,
    pub errors: u32,
    pub other: u32,
}

/// A timed event inside one sample window (slice 1b D2): service turn
/// transitions, the local speech onset (measured, never used to mute) and
/// the user's Stop. Kinds are an allowlist; the time is the offset into the
/// window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum DiagMarkKind {
    UserTurnStarted,
    UserTurnDone,
    AssistantTurnStarted,
    AssistantTurnDone,
    LocalSpeechStarted,
    StopPressed,
}

impl DiagMarkKind {
    fn name(self) -> &'static str {
        match self {
            Self::UserTurnStarted => "user_turn_started",
            Self::UserTurnDone => "user_turn_done",
            Self::AssistantTurnStarted => "assistant_turn_started",
            Self::AssistantTurnDone => "assistant_turn_done",
            Self::LocalSpeechStarted => "local_speech_started",
            Self::StopPressed => "stop_pressed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct DiagMark {
    pub kind: DiagMarkKind,
    /// Milliseconds after the sample window opened.
    pub at_ms: u32,
}

/// One diagnostics sample from the dialog, sent every 2 s while connected.
/// Every field is a category or a number; an unknown field refuses the whole
/// sample.
#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct MeetingDiagSample {
    pub mic: MicState,
    /// The track's own `muted` flag: the device delivers no audio.
    pub source_muted: bool,
    /// The microphone's level, 0–100 (null with no meter).
    pub level_pct: Option<u8>,
    pub packets_sent: Option<u64>,
    pub bytes_sent: Option<u64>,
    /// The outgoing `totalAudioEnergy` × 1,000,000: quiet speech stays above
    /// zero (EYES-2 e9e17312 — at × 1000, 0.0002 rounded to 0).
    pub audio_energy_micro: Option<u64>,
    /// The outgoing `totalSamplesDuration` in ms.
    pub samples_ms: Option<u64>,
    pub service: ServiceCounts,
    /// The latest `session.usage.updated` `audio_duration_ms`.
    pub usage_audio_ms: Option<u64>,
    /// Timed events in this window, at most [`MAX_MARKS`].
    pub marks: Vec<DiagMark>,
}

const MAX_TOTAL: u64 = 1_000_000_000_000;
const MAX_COUNT: u32 = 10_000;
/// Marks per sample, and how far into a window one may fall (a 2 s window
/// plus timer slack).
pub const MAX_MARKS: usize = 32;
const MAX_MARK_MS: u32 = 10_000;

impl MeetingDiagSample {
    /// Bounds on every number: a sample outside them is refused, not clipped.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.level_pct.is_none_or(|p| p <= 100), "level_pct must be 0–100");
        for v in [self.packets_sent, self.bytes_sent, self.audio_energy_micro, self.samples_ms, self.usage_audio_ms]
            .into_iter()
            .flatten()
        {
            ensure!(v <= MAX_TOTAL, "a diagnostic counter is out of range");
        }
        let s = &self.service;
        for c in [s.session_started, s.user_turns, s.assistant_turns, s.input_transcript, s.output_transcript,
                  s.delegations, s.errors, s.other] {
            ensure!(c <= MAX_COUNT, "a service count is out of range");
        }
        ensure!(self.marks.len() <= MAX_MARKS, "too many marks in one sample");
        ensure!(self.marks.iter().all(|m| m.at_ms <= MAX_MARK_MS), "a mark falls outside its sample window");
        Ok(())
    }
}

/// One accepted sample into the log.
pub fn log_sample(session_id: &str, run_id: u64, conn: u64, s: &MeetingDiagSample) {
    let c = &s.service;
    // Built from the allowlisted kind names and numbers only.
    let marks = s.marks.iter().map(|m| format!("{}@{}", m.kind.name(), m.at_ms)).collect::<Vec<_>>().join(",");
    info!(target: "meeting", session_id, run_id, conn, mic = ?s.mic, source_muted = s.source_muted,
        level_pct = ?s.level_pct, packets_sent = ?s.packets_sent, bytes_sent = ?s.bytes_sent,
        audio_energy_micro = ?s.audio_energy_micro, samples_ms = ?s.samples_ms,
        session_started = c.session_started, user_turns = c.user_turns, assistant_turns = c.assistant_turns,
        input_transcript = c.input_transcript, output_transcript = c.output_transcript,
        delegations = c.delegations, errors = c.errors, other = c.other, usage_audio_ms = ?s.usage_audio_ms,
        marks = %marks, "meeting diag");
}

fn role(role: Option<&str>) -> &'static str {
    match role {
        Some("user") => "user",
        Some("assistant") => "assistant",
        _ => "other",
    }
}

fn close_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("requested") => "requested",
        Some("transport_closed") => "transport_closed",
        Some("error") => "error",
        None => "none",
        Some(_) => "other",
    }
}

fn research_item(kind: Option<&str>) -> &'static str {
    match kind {
        Some("userMessage") => "userMessage",
        Some("agentMessage") => "agentMessage",
        Some("reasoning") => "reasoning",
        Some("dynamicToolCall") => "dynamicToolCall",
        Some("mcpToolCall") => "mcpToolCall",
        Some("commandExecution") => "commandExecution",
        Some("fileChange") => "fileChange",
        Some("webSearch") => "webSearch",
        _ => "other",
    }
}

fn realtime_item(kind: Option<&str>) -> &'static str {
    match kind {
        Some("handoff_request") => "handoff_request",
        _ => "other",
    }
}

/// Log one app-server notification as a fixed category with numbers.
/// `deltas` is how many transcript deltas the pump counted for the role of a
/// `transcript/done` (the deltas themselves are never logged one by one).
pub fn log_notification(session_id: &str, run_id: u64, conn: u64, method: &str, params: &Value, deltas: u32) {
    match method {
        "thread/realtime/started" => info!(target: "meeting", session_id, run_id, conn, "realtime started"),
        "thread/realtime/sdp" => info!(target: "meeting", session_id, run_id, conn, "realtime answer received"),
        "thread/realtime/transcript/done" => {
            let chars = params["text"].as_str().map(|t| t.chars().count()).unwrap_or(0);
            info!(target: "meeting", session_id, run_id, conn, role = role(params["role"].as_str()), chars, deltas,
                "transcript line done");
        }
        "thread/realtime/itemAdded" => info!(target: "meeting", session_id, run_id, conn,
            kind = realtime_item(params["item"]["type"].as_str()), "realtime item added"),
        "thread/realtime/error" => warn!(target: "meeting", session_id, run_id, conn, category = "realtime_error",
            "realtime error (its text is kept only in the meeting transcript)"),
        "thread/realtime/closed" => info!(target: "meeting", session_id, run_id, conn,
            reason = close_reason(params["reason"].as_str()), "realtime closed"),
        "item/started" | "item/completed" => info!(target: "meeting", session_id, run_id,
            event = if method == "item/started" { "started" } else { "completed" },
            kind = research_item(params["item"]["type"].as_str()), "research item"),
        "turn/started" => info!(target: "meeting", session_id, run_id, "research turn started"),
        "turn/completed" => info!(target: "meeting", session_id, run_id, "research turn completed"),
        // High-volume streams: counted where they matter, never logged per event.
        "thread/realtime/transcript/delta" | "item/agentMessage/delta" | "item/reasoning/textDelta"
        | "item/reasoning/summaryTextDelta" => {}
        other => debug!(target: "meeting", session_id, run_id, method = known_method(other), "app-server notification"),
    }
}

/// A notification method the protocol defines, or `other`.
fn known_method(method: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "thread/started", "thread/status/changed", "thread/tokenUsage/updated", "thread/name/updated",
        "account/updated", "account/rateLimits/updated", "turn/moderationMetadata", "turn/diff/updated",
        "turn/plan/updated", "remoteControl/status/changed", "mcpServer/startupStatus/updated",
        "thread/realtime/outputAudio/delta", "thread/realtime/itemTranscript/delta", "error",
    ];
    KNOWN.iter().copied().find(|k| *k == method).unwrap_or("other")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StderrLevel {
    Error,
    Warn,
    Other,
}

fn stderr_level(line: &str) -> StderrLevel {
    if line.contains("ERROR") {
        StderrLevel::Error
    } else if line.contains("WARN") {
        StderrLevel::Warn
    } else {
        StderrLevel::Other
    }
}

/// How many error/warning lines are noted one by one before only every
/// hundredth is (a looping error cannot flood the log).
const STDERR_NOTED: u64 = 20;

/// The meeting app-server's stderr, counted by level marker. The lines
/// themselves never reach the log: they can echo prompts, paths or provider
/// text.
pub async fn count_stderr<R: AsyncRead + Unpin>(reader: R, session_id: String) {
    let mut lines = BufReader::new(reader).lines();
    let (mut errors, mut warnings, mut other) = (0u64, 0u64, 0u64);
    while let Ok(Some(line)) = lines.next_line().await {
        match stderr_level(&line) {
            StderrLevel::Error => {
                errors += 1;
                if errors <= STDERR_NOTED || errors % 100 == 0 {
                    warn!(target: "meeting", session_id = %session_id, errors,
                        "the meeting app-server wrote an error line (its text is not logged)");
                }
            }
            StderrLevel::Warn => {
                warnings += 1;
                if warnings <= STDERR_NOTED || warnings % 100 == 0 {
                    info!(target: "meeting", session_id = %session_id, warnings,
                        "the meeting app-server wrote a warning line (its text is not logged)");
                }
            }
            StderrLevel::Other => other += 1,
        }
    }
    info!(target: "meeting", session_id = %session_id, errors, warnings, other, "the meeting app-server's stderr closed");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// A tracing writer that keeps everything written to it.
    #[derive(Clone, Default)]
    pub(crate) struct Captured(pub Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    impl Captured {
        pub(crate) fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    /// While one subscriber alone is registered, tracing asks the thread that
    /// reaches a log line first whether anyone wants it, and keeps that answer:
    /// another test's thread, which has no subscriber, says no for all. With a
    /// second one it asks every subscriber. For a test that captures lines which
    /// other tests write too.
    pub(crate) fn ask_every_subscriber() {
        static SECOND: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
        SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    }

    /// Capture every level of the `meeting` target for the current thread.
    pub(crate) fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
        ask_every_subscriber();
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    pub(crate) const SECRET: &str = "hunter2-correct-horse";
    pub(crate) const PRIVATE: &str = "the quarterly numbers for the client";

    fn sample() -> MeetingDiagSample {
        MeetingDiagSample {
            mic: MicState::Live, source_muted: false, level_pct: Some(42), packets_sent: Some(10),
            bytes_sent: Some(1200), audio_energy_micro: Some(200), samples_ms: Some(2000),
            service: ServiceCounts { user_turns: 1, ..Default::default() }, usage_audio_ms: Some(900),
            marks: vec![DiagMark { kind: DiagMarkKind::LocalSpeechStarted, at_ms: 120 },
                        DiagMark { kind: DiagMarkKind::UserTurnStarted, at_ms: 900 }],
        }
    }

    #[test]
    fn a_sample_is_typed_bounded_and_refuses_unknown_fields() {
        let ok = json!({"mic":"live","source_muted":false,"level_pct":42,"packets_sent":10,"bytes_sent":1200,
            "audio_energy_micro":200,"samples_ms":2000,"service":{"session_started":0,"user_turns":1,
            "assistant_turns":0,"input_transcript":0,"output_transcript":0,"delegations":0,"errors":0,"other":0},
            "usage_audio_ms":900,"marks":[{"kind":"local_speech_started","at_ms":120},{"kind":"user_turn_started","at_ms":900}]});
        let parsed: MeetingDiagSample = serde_json::from_value(ok.clone()).unwrap();
        assert_eq!(parsed, sample());
        parsed.validate().unwrap();
        let mut extra = ok.clone();
        extra["note"] = json!(SECRET);
        assert!(serde_json::from_value::<MeetingDiagSample>(extra).is_err(), "an unknown field refuses the sample");
        let mut nested = ok.clone();
        nested["service"]["label"] = json!(PRIVATE);
        assert!(serde_json::from_value::<MeetingDiagSample>(nested).is_err());
        let mut bad_mic = ok.clone();
        bad_mic["mic"] = json!("hello");
        assert!(serde_json::from_value::<MeetingDiagSample>(bad_mic).is_err(), "the mic state is an allowlist");
        let mut bad_mark = ok.clone();
        bad_mark["marks"][0]["kind"] = json!(SECRET);
        assert!(serde_json::from_value::<MeetingDiagSample>(bad_mark).is_err(), "mark kinds are an allowlist");
        let mut extra_mark_field = ok;
        extra_mark_field["marks"][0]["note"] = json!(PRIVATE);
        assert!(serde_json::from_value::<MeetingDiagSample>(extra_mark_field).is_err());
        let mut many_marks = sample();
        many_marks.marks = vec![DiagMark { kind: DiagMarkKind::StopPressed, at_ms: 1 }; MAX_MARKS + 1];
        assert!(many_marks.validate().is_err());
        let mut late_mark = sample();
        late_mark.marks[0].at_ms = MAX_MARK_MS + 1;
        assert!(late_mark.validate().is_err());
        let mut loud = sample();
        loud.level_pct = Some(101);
        assert!(loud.validate().is_err());
        let mut many = sample();
        many.service.other = MAX_COUNT + 1;
        assert!(many.validate().is_err());
    }

    /// EYES-2 db1c0d8c: provider text, a close reason, an error message and
    /// stderr lines carrying a secret or private prose never reach the log.
    #[tokio::test]
    async fn no_provider_or_stderr_text_reaches_the_log() {
        let (captured, _guard) = capture();
        for (method, params) in [
            ("thread/realtime/transcript/done", json!({"role": "user", "text": format!("my password is {SECRET}")})),
            ("thread/realtime/transcript/done", json!({"role": PRIVATE, "text": PRIVATE})),
            ("thread/realtime/error", json!({"message": format!("bad token {SECRET}")})),
            ("thread/realtime/closed", json!({"reason": PRIVATE})),
            ("thread/realtime/itemAdded", json!({"item": {"type": PRIVATE, "input_transcript": SECRET}})),
            ("item/started", json!({"item": {"type": SECRET, "text": PRIVATE}})),
            ("a/method/named/with/hunter2-correct-horse", json!({})),
        ] {
            log_notification("s-1", 1, 1, method, &params, 3);
        }
        let stderr = format!("ERROR leaked {SECRET}\nWARN {PRIVATE}\nplain {SECRET}\n");
        count_stderr(stderr.as_bytes(), "s-1".into()).await;
        log_sample("s-1", 1, 1, &sample());
        let text = captured.text();
        assert!(!text.contains(SECRET) && !text.contains(PRIVATE), "{text}");
        assert!(text.contains("transcript line done") && text.contains("chars="), "{text}");
        assert!(text.contains("realtime_error"), "{text}");
        assert!(text.contains("reason=\"other\"") || text.contains("reason=other"), "{text}");
        assert!(text.contains("errors=1") && text.contains("warnings=1") && text.contains("other=1"), "{text}");
        assert!(text.contains("meeting diag") && text.contains("user_turns=1"), "{text}");
        assert!(text.contains("local_speech_started@120,user_turn_started@900"), "{text}");
    }
}
