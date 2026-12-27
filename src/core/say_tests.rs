/// Lines said in the middle of a turn (`say`), through the
/// bridge and a real pump.
mod said_in_the_turn {
    use super::*;
    use crate::agents::runtime::Runtime;
    use crate::core::activity::LINES_A_TURN;
    use crate::core::sequencer::{SequencerCommand, TurnEnding};
    use crate::core::ActivityTracker;
    use crate::signaling::SignalingBridge;
    use serde_json::{json, Value};
    use std::sync::atomic::AtomicU64;

    /// `hands`, with a pump of its own and turns dealt to it by hand.
    struct Saying {
        storage: Storage,
        bridge: Arc<SignalingBridge>,
        activity: Arc<ActivityTracker>,
        cell: Arc<AtomicU64>,
        events: mpsc::Sender<AgentEvent>,
        ring: mpsc::Receiver<SequencerCommand>,
    }

    impl Saying {
        async fn on(runtime: Runtime) -> Self {
            let (storage, state) = setup().await;
            storage.ensure_session_roster("s1", 2).await.unwrap();
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            bridge.register_mcp_token("s1", "hands", "token");
            let activity = ActivityTracker::new("s1", Default::default(), Arc::clone(&bridge), vec!["hands".into(), "eyes".into()]);
            bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
            let (to_ring, ring) = mpsc::channel(16);
            let cell = Arc::new(AtomicU64::new(0));
            let cfg = PumpConfig {
                participant_id: Some(storage.participant_by_slug("s1", "hands").await.unwrap().unwrap().id),
                sequencer_tx: Some(to_ring),
                bridge: Some(Arc::clone(&bridge)),
                activity: Some(Arc::clone(&activity)),
                turn_epoch: Some(Arc::clone(&cell)),
                runtime,
                ..fast_cfg("hands")
            };
            let (events, stream) = mpsc::channel(16);
            tokio::spawn(pump_agent(cfg, stream, storage.clone(), state));
            Self { storage, bridge, activity, cell, events, ring }
        }

        async fn new() -> Self {
            Self::on(Runtime::ClaudeCode).await
        }

        fn deal(&self, epoch: u64) {
            self.activity.mark_busy_for_epoch("hands", epoch);
            self.cell.store(epoch, std::sync::atomic::Ordering::Release);
        }

        async fn say(&self, text: &str) -> anyhow::Result<Value> {
            let proof = self.bridge.mcp_token_proof("s1", "hands", Some("token"));
            self.bridge.say("s1", "hands", text, proof.as_ref()).await
        }

        /// The turn calls `tool` and ends: what the ring is told.
        async fn ends(&mut self, tool: &str, input: Value) -> TurnEnding {
            let name = format!("mcp__bot-hq-signaling__{tool}");
            self.events.send(AgentEvent::ToolUse { id: "t".into(), name, input }).await.unwrap();
            self.events.send(turn_end()).await.unwrap();
            self.ending().await
        }

        async fn ending(&mut self) -> TurnEnding {
            loop {
                if let SequencerCommand::TurnComplete { ending, .. } = next_wire(&mut self.ring).await {
                    // The pump lowers the busy mark after the ring's word.
                    while self.activity.is_busy_slug("hands") {
                        tokio::task::yield_now().await;
                    }
                    return ending;
                }
            }
        }

        async fn rows(&self) -> Vec<(String, String)> {
            self.storage.messages_for_session("s1", None).await.unwrap().into_iter().map(|m| (m.kind, m.content)).collect()
        }

        /// The texts the reviewer's next batch would hold.
        async fn for_eyes(&self) -> Vec<String> {
            let eyes = self.storage.participant_by_slug("s1", "eyes").await.unwrap().unwrap().id;
            self.storage.unread_for_participant(eyes).await.unwrap().rows.into_iter().map(|row| row.content).collect()
        }
    }

    /// The line is the participant's own row before its turn ends, masked, once
    /// in the peer's next batch, and nothing else moves: no halt, no wake.
    #[tokio::test]
    async fn a_line_stands_in_the_chat_before_the_turn_ends() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED};
        let mut s = Saying::new().await;
        s.storage.declare_session_halt("s1", "hands", "waits for a word").await.unwrap();
        let mut signals = s.bridge.subscribe();
        s.deal(7);
        let said = s.say(&format!("  the build is red: {CANARY_ASSIGNMENT}\n")).await.unwrap();
        let line = format!("the build is red: {CANARY_REDACTED}");
        assert_eq!((&said["posted"], &said["left"]), (&json!(true), &json!(LINES_A_TURN - 1)));
        assert_eq!(s.rows().await, [("text".to_string(), line.clone())]);
        let row = &s.storage.messages_for_session("s1", None).await.unwrap()[0];
        assert_eq!((json!(row.id), row.author.as_str()), (said["message_id"].clone(), "hands"));
        let mut shown = 0;
        while let Ok(signal) = signals.try_recv() {
            shown += matches!(signal, crate::signaling::SignalingEvent::MessagePersisted { message_id, .. } if message_id == row.id) as i32;
        }
        assert_eq!(shown, 1, "the window is told of the row");
        assert!(s.ring.try_recv().is_err(), "the ring hears nothing of it");
        assert_eq!(s.storage.session_halt("s1").await.unwrap().unwrap().1, "waits for a word");
        assert_eq!(s.ends("peer_ack", json!({})).await, TurnEnding::Done);
        assert_eq!(s.for_eyes().await.iter().filter(|text| **text == line).count(), 1);
    }

    /// What was said counts with the turn's text, whichever connector runs it;
    /// a line refused or not stored does not.
    #[tokio::test]
    async fn a_turns_end_is_judged_with_what_it_said() {
        for runtime in [Runtime::ClaudeCode, Runtime::Codex] {
            let mut s = Saying::on(runtime).await;
            sqlx::query("CREATE TRIGGER unwritten BEFORE INSERT ON messages WHEN NEW.content LIKE 'lost %' BEGIN SELECT RAISE(ABORT, 'disk full'); END")
                .execute(s.storage.pool())
                .await
                .unwrap();
            let long = "r".repeat(201);
            let lost = format!("lost {long}");
            for (epoch, line, tool, last, ending) in [
                (1, long.as_str(), "pass_turn", false, TurnEnding::Spoke),
                (2, "ok", "pass_turn", false, TurnEnding::Passed),
                (3, &"x".repeat(3_000), "pass_turn", false, TurnEnding::Passed),
                (4, lost.as_str(), "pass_turn", false, TurnEnding::Passed),
                (5, long.as_str(), "peer_ack", false, TurnEnding::Spoke),
                (6, long.as_str(), "peer_ack", true, TurnEnding::Done),
            ] {
                s.deal(epoch);
                let said = s.say(line).await;
                assert_eq!(said.is_err(), [3, 4].contains(&epoch), "{epoch}: {said:?}");
                if let Err(refused) = said {
                    assert!(format!("{refused:#}").contains("nothing was posted"), "{refused:#}");
                    assert_eq!(s.say("ok").await.unwrap()["left"], LINES_A_TURN - 1, "a line that was not stored is free");
                }
                let input = if last { json!({"final": true}) } else { json!({}) };
                assert_eq!(s.ends(tool, input).await, ending, "{runtime:?}, turn {epoch}");
            }
            assert!(!s.rows().await.iter().any(|(_, text)| text.contains("xxx") || text == &lost));
        }
    }

    /// Eight lines a turn, also when they are asked for at once; the next deal
    /// starts with none, in lines and in text.
    #[tokio::test]
    async fn a_turn_has_eight_lines_and_the_next_one_its_own() {
        let mut s = Saying::new().await;
        s.deal(1);
        let line = "l".repeat(90);
        let said = futures::future::join_all((0..9).map(|_| s.say(&line))).await;
        let refused: Vec<_> = said.iter().filter_map(|said| said.as_ref().err()).collect();
        assert_eq!(refused.len(), 1);
        assert!(refused[0].to_string().contains("has said its 8 lines; nothing was posted"), "{}", refused[0]);
        assert_eq!(s.rows().await.len(), 8);
        // A turn that never ended by the pump's word: the deal alone parts them.
        s.deal(2);
        assert_eq!(s.say("ok").await.unwrap()["left"], LINES_A_TURN - 1);
        assert_eq!(s.ends("pass_turn", json!({})).await, TurnEnding::Passed);
    }

    /// The end waits for no write. One undecided then takes the vote from an
    /// ack without `final` and from nothing else, and it is charged to no turn
    /// when it is stored later; nor is a line asked for after the end.
    #[tokio::test]
    async fn a_turns_end_waits_for_no_write_and_later_lines_are_charged_to_nobody() {
        let mut s = Saying::new().await;
        for (epoch, tool, input, ending) in [
            (1, "peer_ack", json!({}), TurnEnding::Spoke),
            (2, "pass_turn", json!({}), TurnEnding::Passed),
            (3, "peer_ack", json!({"final": true}), TurnEnding::Done),
        ] {
            s.deal(epoch);
            let writing = s.activity.take_line("hands").unwrap();
            assert_eq!(s.ends(tool, input).await, ending, "turn {epoch}, with its line still being written");
            s.deal(epoch + 10);
            writing.stored(500);
            assert_eq!(s.ends("pass_turn", json!({})).await, TurnEnding::Passed, "the turn after {epoch}");
        }
        s.say(&"a".repeat(300)).await.unwrap();
        s.deal(20);
        assert_eq!(s.ends("pass_turn", json!({})).await, TurnEnding::Passed, "said while no turn was dealt");
    }

    /// A call after the judged end of a turn still belongs to that turn, before
    /// and after the pump lowers its busy mark: it has what is left of its
    /// lines, not eight new ones, and what it says is charged to nobody.
    #[tokio::test]
    async fn an_ended_turn_has_no_new_lines_until_the_next_deal() {
        let s = Saying::new().await;
        for (epoch, before) in [(1, 6), (2, 0)] {
            s.deal(epoch);
            for _ in 0..before {
                s.activity.take_line("hands").unwrap().stored(10);
            }
            let said = s.activity.end_said("hands", Some(epoch));
            assert_eq!((said.bytes, said.undecided), (before * 10, false));
            s.activity.take_line("hands").unwrap().stored(300);
            assert_eq!(s.activity.end_said("hands", Some(epoch)), Default::default(), "judged once");
            // As the pump does right after it has judged the turn.
            assert!(s.activity.clear_busy_for_epoch("hands", Some(epoch)));
            for _ in before + 1..LINES_A_TURN as usize {
                s.activity.take_line("hands").unwrap().stored(300);
            }
            assert!(s.activity.take_line("hands").is_none(), "turn {epoch}, which said {before} lines before its end");
            assert_eq!(s.activity.end_said("hands", None), Default::default());
            assert!(s.activity.take_line("hands").is_none(), "an end without a deal opens nothing");
        }
        s.deal(3);
        assert_eq!(s.activity.end_said("hands", Some(3)), Default::default(), "charged to nobody");
        s.deal(4);
        assert_eq!(s.activity.take_line("hands").unwrap().left(), LINES_A_TURN - 1);
        // A turn the runtime starts by itself has lines of its own.
        assert_eq!(s.activity.end_said("hands", Some(4)), Default::default());
        assert!(s.activity.clear_busy_for_epoch("hands", Some(4)));
        s.activity.set_busy_slug("hands", true);
        assert_eq!(s.activity.take_line("hands").unwrap().left(), LINES_A_TURN - 1);
        s.deal(5);
        // The late end of an earlier turn closes nothing of this one.
        s.activity.take_line("hands").unwrap().stored(7);
        assert_eq!(s.activity.end_said("hands", Some(4)), Default::default());
        assert_eq!(s.activity.end_said("hands", Some(5)).bytes, 7);
    }

    /// A line that waits for the database when its session is paused, or its
    /// runtime replaced or ended, is not posted, and is no line of the turn.
    #[tokio::test]
    async fn a_line_that_waited_for_the_writer_meets_a_pause_and_a_new_runtime() {
        let dir = tempfile::tempdir().unwrap();
        for case in ["paused", "replaced", "ended", "none"] {
            let folder = dir.path().join(case);
            std::fs::create_dir(&folder).unwrap();
            let storage = Storage::file_for_test(&folder).await;
            storage.create_session("s1", "say", None).await.unwrap();
            storage.ensure_session_roster("s1", 2).await.unwrap();
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            bridge.register_mcp_token("s1", "hands", "token");
            let activity = ActivityTracker::new("s1", Default::default(), Arc::clone(&bridge), vec!["hands".into(), "eyes".into()]);
            bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
            activity.mark_busy_for_epoch("hands", 1);
            let writer = storage.hold_writer().await;
            // As the tool dispatch admits it.
            let fence = bridge.pause_admission("s1", false).await.unwrap();
            let said = tokio::spawn({
                let bridge = Arc::clone(&bridge);
                crate::storage::with_commit_fence(fence, async move {
                    let proof = bridge.mcp_token_proof("s1", "hands", Some("token"));
                    bridge.say("s1", "hands", "it waited", proof.as_ref()).await
                })
            });
            let waits = async {
                while activity.lines_being_written("hands") == 0 {
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), waits).await.expect("the line waits for the writer");
            match case {
                "paused" => activity.set_paused(true),
                "replaced" => bridge.register_mcp_token("s1", "hands", "another"),
                "ended" => assert!(bridge.revoke_mcp_token("s1", "hands", "token")),
                _ => {}
            }
            writer.commit().await.unwrap();
            let said = said.await.unwrap();
            let rows = storage.messages_for_session("s1", None).await.unwrap().len();
            let counted = activity.end_said("hands", Some(1));
            if case == "none" {
                assert_eq!((said.unwrap()["posted"].clone(), rows, counted.bytes), (json!(true), 1, 9));
                continue;
            }
            let refused = format!("{:#}", said.unwrap_err());
            assert!(refused.contains("nothing was posted"), "{case}: {refused}");
            assert!(refused.contains(if case == "paused" { crate::storage::COMMIT_FENCE_REFUSAL } else { "was replaced" }), "{case}: {refused}");
            assert_eq!((rows, counted), (0, Default::default()), "{case}");
        }
    }

    /// What it says while it orients is a `boot` row, as its text is then: for
    /// the user, not for its peers.
    #[tokio::test]
    async fn a_line_said_while_orienting_stays_from_the_peers() {
        let s = Saying::new().await;
        s.activity.orients_by(|slug| slug == "hands");
        s.say("reading the notes").await.unwrap();
        assert_eq!(s.rows().await, [("boot".to_string(), "reading the notes".to_string())]);
        assert!(s.for_eyes().await.is_empty());
    }

    /// The failed turn's notice quotes its error, not the line before it.
    #[tokio::test]
    async fn an_errored_turn_quotes_the_error_and_not_the_line() {
        let mut s = Saying::new().await;
        s.deal(1);
        s.say("half of it is done").await.unwrap();
        let failed = AgentEvent::TurnComplete {
            stop_reason: None,
            subtype: None,
            is_error: true,
            api_error_status: Some(529),
            context: ContextReport::none(ContextVerdict::NoWindow),
        };
        s.events.send(failed).await.unwrap();
        assert_eq!(s.ending().await, TurnEnding::Spoke);
        let notices: Vec<_> = s.rows().await.into_iter().filter(|(kind, _)| kind == "system_notice").collect();
        assert!(notices.iter().any(|(_, text)| text.contains("transient error on hands's turn (API error HTTP 529)")), "{notices:?}");
        assert!(!notices.iter().any(|(_, text)| text.contains("half of it")), "{notices:?}");
    }

    /// A runtime that was replaced, and a session without one, say nothing.
    #[tokio::test]
    async fn only_the_current_runtime_says_a_line() {
        let s = Saying::new().await;
        s.deal(1);
        let old = s.bridge.mcp_token_proof("s1", "hands", Some("token"));
        s.bridge.register_mcp_token("s1", "hands", "another");
        for proof in [old.as_ref(), None] {
            let refused = s.bridge.say("s1", "hands", "still here", proof).await.unwrap_err();
            let refused = format!("{refused:#}");
            assert!(refused.contains("nothing was posted: this runtime was replaced"), "{refused}");
        }
        let gone = s.bridge.say("s2", "hands", "still here", old.as_ref()).await.unwrap_err().to_string();
        assert!(gone.contains("has no runtime; nothing was posted"), "{gone}");
        assert!(s.rows().await.is_empty());
    }
}
