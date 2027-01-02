//! Turn sequencer — the single loop that drives every session (it replaced
//! the reactive per-agent tasks and `core::router`'s bilateral peer-forwarding,
//! deleted 2026-08-13).
//!
//! Exactly one participant holds the turn. When that turn ends the sequencer
//! picks the next active participant ([`Storage::next_active_participant`]),
//! hands it everything it has not read ([`Storage::unread_for_participant`]),
//! and waits. The cycle ends by consensus — every active participant has voted
//! done ([`Storage::all_active_voted_done`]) — or immediately, when a
//! participant parks a question for the user.
//!
//! **This is the session's only turn engine.** `spawn_ring` starts one per
//! session and the bilateral router it replaced was deleted (`3adfc68`), so
//! every turn any participant takes is dealt here. Implemented: the ring
//! advance, delivery, every halt (consensus, a parked question, the all-pass
//! yield, the round cap), the pause, and spin detection — which the paragraph
//! above this one used to call "a later task".
//!
//! ## What the storage helpers guarantee
//!
//! The skeleton was the first consumer of the `storage::participants` helpers
//! and found five defects in them. All five are fixed; what follows is the
//! contract this loop relies on, not a list of hazards it works around:
//!
//! - `unread_for_participant` excludes the participant's OWN rows, so a
//!   backlog is input rather than an echo. It is BOUNDED at
//!   [`UNREAD_BATCH_LIMIT`](crate::storage::UNREAD_BATCH_LIMIT) rows and
//!   returns a [`ChannelPage`](crate::storage::ChannelPage); see "how far a
//!   turn reads" below for what this loop does with `more`.
//! - `next_active_participant` takes the participant that HELD the turn, not
//!   its position, and steps by place in the rotation. Migration 0045 makes two
//!   active participants sharing a `turn_position` unrepresentable besides, so
//!   the ring reaches everyone and consensus is reachable.
//! - An empty rotation is DONE — `all_active_voted_done` is vacuously `true`
//!   there. The implication runs ONE WAY: no actives ⟹ done. The converse is
//!   false — with every active participant voted done, `all_active_voted_done`
//!   is `true` while `next_active_participant` still returns `Some`. So
//!   `is_none()` is not a consensus test, and this file does not use it as one:
//!   [`hand_over`] treats `None` as "nobody to wake", which is all it means.
//! - `commit_delivery` records the batch and moves the cursor in one
//!   transaction, so there is no way to advance a cursor past rows with no
//!   record of what was handed over.
//!
//! ## Delivery does not route around the session-scope check
//!
//! A receipt carries the session its row belongs to, and delivering it into
//! another session's agent wires one session's text into another's process. The
//! compare used to live on `SessionHandle::send_to_all` (the pre-D19 fan-out,
//! since deleted), which was the only caller holding both ids — and that left
//! two receipt-carrying routes past it: `SessionAgent::deliver` and the
//! three-hop `agent.handle.input().deliver(&receipt)`, both also gone with the
//! fan-out. Receipt-gated is not scope-gated, and those two were receipt-gated
//! only.
//!
//! Both routes ended at
//! [`ParticipantInput::deliver`](crate::agents::ParticipantInput::deliver), so
//! the compare moved down to that one point: the input now carries its session
//! id and checks every receipt against it — and its page-shaped sibling
//! [`deliver_batch`](crate::agents::ParticipantInput::deliver_batch), the one
//! this loop actually calls, checks each receipt the same way. This loop holds
//! [`ParticipantInput`] clones and therefore inherits the check rather than
//! restating it — which is also why [`SequencerDeps`] carries inputs and not a
//! [`SessionHandle`](crate::core::SessionHandle). Handles live in
//! `AppState::sessions` behind a mutex and the sequencer's control side is
//! expected to sit ON a handle, so the task cannot own the thing that owns it.
//! Cloned stdin is what the idle watchdog already holds for the same reason
//! (and what the deleted router held).
//!
//! ## The forward ladder does not survive onto the turn path
//!
//! The deleted router's `route_forward` could drop a forward (convergence) or
//! hold one (the hard cap) AFTER its row was written, so a chat could show a
//! row that no peer ever read. **This loop does not inherit that ladder.** Every row past a
//! participant's cursor is offered to it when its turn comes, and
//! [`Storage::commit_delivery`] records each one with no withheld reason.
//!
//! That is a consequence of the model, not a policy bolted onto it. The ladder
//! is a property of PUSHING: a forward is an interruption, so suppressing one
//! is how a volley is kept from running away. A turn is a PULL — a participant
//! reads the channel when the ring reaches it, and there is no volley to damp
//! because nobody speaks out of turn. Dropping a row there would buy nothing
//! and lose the reason the cursor exists.
//!
//! `withheld_reason` stays in `commit_delivery`'s signature because a POLICY
//! may withhold a row later; that is what the column is for. This path writes
//! `None` for every row, and nothing on it withholds today.
//!
//! ### What is recorded is the ENQUEUE, not the read
//!
//! An earlier draft of this section said "recorded but not delivered" ENDS
//! here. It does not, and the overstatement is worth naming because four later
//! tasks read this file as spec.
//! [`ParticipantInput::deliver`](crate::agents::ParticipantInput::deliver)
//! returns `true` once the row is in the participant's stdin channel — a
//! 64-slot buffer in front of the process — and this loop commits the delivery
//! on that. Three gaps follow, none of them closed here:
//!
//! - a row still sitting in that buffer when `agents::spawn::supervise` tears
//!   its incarnation down is discarded, and the cursor is already past it.
//!   Cursors do not rewind, so those rows are gone;
//! - a participant with no stdin at all gets nothing. This one IS handled:
//!   [`deliver_backlog`] commits only the prefix that actually reached the
//!   channel, so the cursor never moves past a row the agent did not get;
//! - a failed [`Storage::commit_delivery`] leaves the cursor behind rows that
//!   already went out, so the next turn hands them over a second time. The
//!   storage layer expects this — the delivery INSERT is `OR IGNORE` on
//!   `(participant_id, message_id)`, so the record is idempotent — but the
//!   participant reads the rows twice.
//!
//! So the claim this path supports is: it withholds nothing, and it records
//! what it handed to the transport. "The agent read it" is a stronger statement
//! than anything here establishes.
//!
//! ## A participant with no stdin freezes the cycle
//!
//! [`SequencerDeps::inputs`] can be missing a participant that is in the ring —
//! `SessionAgent::participant_id` is `None` whenever the roster read failed at
//! spawn. Handing that participant the turn delivers nothing, and no
//! [`SequencerCommand::TurnComplete`] can come back from a process that was
//! given no input, so **the cycle stops there**. Nothing in this file recovers
//! from that on its own: auto-advancing past an unreachable participant is a
//! recovery policy and belongs with spin detection.
//!
//! What is here is the way OUT of it that does not need a policy —
//! [`SequencerCommand::ParticipantJoined`] supplies the missing stdin, and if
//! the turn is already sitting on that participant its backlog is delivered
//! immediately. That is also the only way a participant invited AFTER the task
//! spawned can ever be reached, since [`run_sequencer`] owns its
//! [`SequencerDeps`] and nothing else can write to the map.
//!
//! Consensus needs every active participant to vote done, and a participant
//! that never receives input never votes — so a ring member with no stdin has
//! to become reachable, not merely be stepped over. That is now a live cost
//! rather than a future one: an unreachable ring member cannot vote, so the
//! tally can never complete, so the session can never halt by consensus.
//!
//! ## The halt is a yield, not a stop
//!
//! Every accepted completion carries how it ended —
//! [`TurnComplete`](SequencerCommand::TurnComplete)'s [`TurnEnding`] — and
//! [`halted_on_consensus`] records it and asks
//! [`Storage::all_active_voted_done`] BEFORE the ring is stepped. Arriving
//! means waking nobody, so a step taken first would have to be taken back.
//! **`all_active_voted_done` is the halt test and the only one**; the ring's
//! own `None` is "nobody to wake" and is not a substitute, as above.
//!
//! **One of the three endings carries no vote at all.**
//! [`TurnEnding::Passed`] — the design's PASS — steps the ring, sets nothing
//! and clears nothing but the passer's own stale vote, so a ring in which every
//! participant passes can never halt by consensus. That is the intended
//! reading, not an oversight: a pass says "not me this round", and a session
//! where nobody has anything to say has not arrived anywhere.
//!
//! **What bounds such a ring is the round cap, and nothing else in this file
//! does** — the list of the alternatives is short and worth being exact about,
//! because the obvious candidate is NOT on it. A
//! [`UserMessage`](SequencerCommand::UserMessage) does not end an all-pass ring
//! — it resets the cycle to the front and hands out another turn, which is a
//! redirect, not a stop. What else stops it is
//! [`Pause`](SequencerCommand::Pause), a
//! [`HaltDeclared`](SequencerCommand::HaltDeclared), the command channel
//! closing (the session going away), or a participant that stops completing
//! turns at all — a dead process leaves the turn in flight for ever, which ends
//! the spend by wedging rather than by deciding. Spin detection is deliberately
//! not among them: [`TurnEnding::Passed`] skips it, for the false positive
//! named at that call site.
//!
//! The cap counts LAPS of the ring in the current uninterrupted stretch, halts
//! the cycle when it is reached and posts a row saying so. It is design §1b's
//! CRUDE second backstop — subordinate to consensus and to spin detection, and
//! set high enough (500 laps by default, `0` = off) that it should never be
//! what ends a legitimate run. See [`DEFAULT_ROUND_CAP_LAPS`] for the unit, the
//! measurement behind the number, and the per-session override.
//!
//! That paragraph is about the CONSENSUS halt, which is a tally. The other halt
//! reason — a parked question — is not, and has its own section below.
//!
//! Two things reset the tally, both of them substantive output: a completion
//! ending [`TurnEnding::Spoke`], and a
//! [`UserMessage`](SequencerCommand::UserMessage).
//! The reset is session-wide, not per-participant, because a vote cast before
//! someone else spoke was a statement about a session that no longer exists —
//! left standing, one stale done and one fresh one add up to an arrival nobody
//! voted for, and the session halts with a participant never having read what
//! the other said.
//!
//! The second of those resets is bound to the RESTART, not to the command:
//! [`advance_turn`] empties the tally whenever it steps to the front of the
//! rotation. A user message is still the only way to the front, so the two are
//! the same event and no test can tell the SHAPES apart — but the parked-question
//! halt below made the binding earn its keep anyway. That halt leaves votes
//! standing (it touches none), so the cycle its release restarts is the one case
//! where the tally arriving at the front is non-empty for a reason other than
//! "the user spoke over a turn". `a_parked_question_finishes_the_lap_then_halts`
//! is the test: it parks with one `done` standing and then requires the first
//! [`TurnEnding::Done`] of the restarted cycle to STEP the ring rather than
//! complete a tally of two.
//!
//! The reset's own two halves are pinned separately —
//! `a_user_message_resets_the_cycle_to_the_first_participant` for the ring, on a
//! ring of three so a rewind is distinguishable from a step, and
//! `a_user_message_over_a_live_turn_clears_the_tally` for the votes. Plenty of
//! tests here reach the clear with a holder still in flight — that is the one
//! condition under which `current.is_none()` and `holder.is_none()` differ — but
//! they arrive with an EMPTY tally, so the narrowing is invisible to them. The
//! second test above is the one that gets there with a vote standing, and can
//! therefore see it. `the_reset_survives_a_turn_that_produced_nothing`
//! then carries the router's #13: after the restart, a turn that produces no
//! output must not be able to complete a tally holding a pre-message vote, or
//! the first real post after the user spoke is silenced by a participant that is
//! never woken.
//!
//! **Mechanically the halt is: no holder, no live epoch, and the loop goes back
//! to `recv`.** It emits nothing and marks nothing extra. Three consequences,
//! and the third is a gap:
//!
//! - the DURABLE record already exists — the votes are in
//!   `session_participants.done_vote`, so a host that wants to know whether a
//!   session arrived asks `all_active_voted_done` rather than watching for an
//!   event. Adding a second marker here would be a second copy of a fact that
//!   is already stored;
//! - the halt SURVIVES a repeat. `holder` is `None` and the epoch has moved, so
//!   a completion arriving afterwards cannot name the turn in flight — there is
//!   not one — and the cycle restarts only on a user message, which is what
//!   "yields to the user" means operationally.
//!   `the_cycle_halts_when_every_active_participant_votes_done` pins this with a
//!   late SUBSTANTIVE completion, because repeating the halting VOTE pins
//!   nothing: a loop that wrongly accepted that would record the same vote,
//!   find the same consensus and fall silent for the same reason. **The two
//!   clears are belt and braces, and the test is honest about it** — delete
//!   either one alone and the suite stays green, since the other half of the
//!   guard rejects unaided; delete both and that test fails;
//! - **nothing NOTIFIES the user.** A yield the user is not told about is a
//!   session that has gone quiet, and telling them needs a sink
//!   [`SequencerDeps`] does not have — it carries storage and stdins, no event
//!   emitter. Which sink that is (a `SessionActivity::AwaitingUser` transition,
//!   a tray row) is the host's contract, and guessing it here would be inventing
//!   the interface the task that spawns this loop has to define. That task owns
//!   it, along with the epoch round trip.
//!
//! ### The second halt reason: a parked question
//!
//! [`HaltDeclared`](SequencerCommand::HaltDeclared) halts the same way and
//! on different grounds. Consensus is an ARRIVAL — every active participant
//! agreed there is nothing left to do — so it is a tally and needs all of them.
//! A parked question is a YIELD by one, and **the ring finishes its lap before
//! the yield takes effect** (rc3 D22): the asker's turn ends, everyone waiting on
//! nothing still gets a turn, and the cycle halts when the rotation comes back
//! around to somebody who is blocked. It is still not counted,
//! not guarded and not voted on. `a_parked_question_finishes_the_lap_then_halts`
//! pins the difference — the ring stops with one participant's `done` standing
//! and the other's never cast, which no consensus test would ever produce.
//!
//! Mechanically it is the same two lines, in the same place: [`halt`]. So the
//! two reasons cannot drift apart, and everything the bullets above say holds
//! here too — no event, no marker, both halves of `TurnComplete`'s guard
//! rejecting afterwards, and nothing notifying the user.
//!
//! **Nothing releases it that does not also release a consensus halt**, and the
//! bridge supports that better than the obvious worry suggests. The worry is
//! that "the user answered" and "the user posted a row" might be different
//! events, since `resolve_choice` has an in-band branch that returns the pick
//! through the agent's own MCP call and writes no row. Traced rather than
//! assumed, they are the same event: every path that clears the awaiting flag
//! also writes an `origin = "user"` row.
//!
//! - every agent-facing park — `ask_user_choice`, `supersede_question`,
//!   `request_approval_parked`, `action_gate` — reaches
//!   `ask_user_choice_inner` with `blocking = false`, and that path DROPS the
//!   oneshot receiver before returning. So `resolve_choice`'s `tx.send` cannot
//!   succeed, and the answer always falls through to `deliver_oob`, which posts
//!   the row. The in-band branch is live code that no question can reach: its
//!   only `rx.await` belongs to the BLOCKING `request_approval`, whose sole
//!   caller is the pre-push git hook — host-internal, never a participant in a
//!   cycle;
//! - `mark_awaiting_user` parks with no `messages` row at all (`emit_halt_row`
//!   writes only `session_tray`, and halts never populate the pending map), but
//!   its releases still post one: a user broadcast, or `advance_phase`, which
//!   writes its transition notice through `core::post_system_notice`
//!   (`origin = "system"` since round 7 — it used to post as the user).
//!
//! So a second command for "the user answered" would fire on exactly the
//! occasions `UserMessage` already does, and would be handled identically —
//! reset to the front, clear the tally, hand out a turn. Two commands the loop
//! cannot tell apart are one command. The row is also what makes the restart
//! worth taking at all: it wakes the front of the ring, and that wake earns its
//! keep only if something sits past that participant's cursor.
//!
//! What none of this establishes is that one row means one release. It does not,
//! and that gap is real — see
//! [`HaltDeclared`](SequencerCommand::HaltDeclared) for the case where two
//! parks share a flag that only ever counts to one.
//!
//! ### A row can arrive with no command behind it
//!
//! One more misfit, and it belongs to the command set rather than to consensus:
//! **nothing says "a row arrived"**, so a halt is broken only by a
//! `UserMessage`. That costs two things, and the second contradicts the design
//! rather than merely limiting it:
//!
//! - a row written by anything else — a host note, a tool result landing late —
//!   WAKES nobody;
//! - it resets NO VOTE either. "Any substantive output resets the tally" is
//!   therefore true only of output this loop is told about, and the gap is not
//!   theoretical: **a session can arrive at consensus with rows no participant
//!   has read.**
//!
//! `the_cycle_halts_when_every_active_participant_votes_done` demonstrates that
//! rather than merely permitting it. It posts `host note`, both participants
//! vote done, and the cycle halts — at which instant neither cursor has moved
//! past `go`. The row reaches A only because the test then sends a user
//! message; without one it would sit unread behind an arrival that declared
//! there was nothing left to do.
//!
//! Production writers on that path exist today. Three are `origin = "system"`
//! host injections and nothing else: `session`'s first-spawn phase nudge,
//! `state`'s per-agent phase instruction, and the pump's A3a adherence nudge
//! (the `mutate_nudged` path).
//!
//! **Cited by name, not by line** (round-2 audit): this paragraph carried four
//! `file.rs:NNN` citations and every one of them had rotted — `session.rs:908`
//! pointed at a comment about the bridge, `state.rs:920` at an unrelated match
//! arm, and the two pump lines at `}` and a bare argument. A line number is a
//! claim that decays on the next edit to the file it names, silently, and a
//! stale citation in a module doc argues against live code. Symbol names decay
//! too, but they decay LOUDLY — a reader greps and finds nothing.
//!
//! **`watchdog`'s idle nudge is not one of them, and an earlier draft listed it
//! as one.** `deliver_idle_nudge` writes TWO rows for the two things it says —
//! NOTICE, the one-line summary the user reads in the chat, and NUDGE, the
//! instruction the executor reads — both host-authored (`origin = "system"`),
//! both through `core::post_system_notice`. **Until round 7 NOTICE posted as
//! the user** (through the user-row writer, then named `insert_message`), and
//! so did `AppState::advance_phase`'s transition notice — so rows landed on
//! this path under the user's origin with no human behind them, and every
//! participant read them as `[user] …` (rc3 D23 puts the origin on the wire).
//! Both now say `[system]`. What has NOT changed is the release: those rows
//! still reach the ring through an explicit command minted by their writer,
//! never inferred from the origin — see "what releases a pause" below for the
//! obligation that puts on whoever mints
//! [`UserMessage`](SequencerCommand::UserMessage).
//!
//! **`request_phase_advance` was a third, and a BUG rather than a design**
//! (round-3 F13, fixed): its receipt read
//! `Author::parse(&agent).unwrap_or(Author::User)`, and that parser knew only
//! `user`/`brian`/`rain` — so every rc3 role slug fell back, and an agent's
//! phase request was stored AND rendered as something the user said. It now
//! posts as the requesting participant. Same class as the two above, one layer
//! down: a parser failing open rather than a writer choosing wrong.
//!
//! (`broadcast` and `tray` write `origin = "user"` too — that is the one origin
//! a command already covers, and theirs really is the user, so they are not on
//! this list.)
//!
//! Closing it needs a fifth command and is out of scope here. Read it with the
//! notification gap above rather than apart from it: the session yields to a
//! user who is not told it has yielded, possibly over rows nobody read.
//!
//! ## How far a turn reads
//!
//! A participant 500 rows behind gets 200 from one `unread_for_participant`.
//! **This loop drains before handing the turn over** rather than leaving the
//! rest for next time.
//!
//! Deferring would start a turn on stale context: the batch limit is a
//! transport bound — its own doc says so, and says a token budget belongs where
//! the model is known — so honouring it as a context policy would mean a
//! participant acting on rows 1–200 while the user's newest instruction sat in
//! 201–500, arriving a full lap of the ring later. Draining keeps the transport
//! bounded and the semantics simple: when your turn comes you have read
//! everything you had not read.
//!
//! The loop terminates on its own: a non-empty batch advances the cursor past
//! at least one row, and an empty batch reports `more == false`.
//! [`MAX_TURN_BATCHES`] is a liveness bound for the other case — a writer
//! appending faster than the drain — not the termination argument.
//!
//! ## One turn, one write
//!
//! A page goes out as a SINGLE stdin write —
//! [`ParticipantInput::deliver_batch`](crate::agents::ParticipantInput::deliver_batch),
//! joining each row's wire with
//! [`WIRE_JOIN`](crate::storage::WIRE_JOIN) — not one write per row.
//!
//! This is a correctness property, not a saving. One outgoing message is one
//! stream-json line, and claude-code opens a TURN on the first line it reads:
//! delivering nine rows one at a time handed the participant ONE row and then
//! interrupted it eight times, mid-turn. Measured across four sessions
//! (2026-08-13), the user's own message arrived somewhere other than the front
//! of the batch **37 times out of 44**, including row 9 of 9 — and rc3 D23's
//! `[speaker]` prefix made that visible without making it stop. The ring already
//! orders a backlog by ascending id, so the user's newest instruction is its
//! LAST row; coalescing is what makes the participant read it in that order
//! rather than race it.
//!
//! Two consequences, both deliberate:
//!
//! - **the commit is all-or-nothing per page.** It was a PREFIX while a command
//!   could cut between two rows; there is nothing to cut between now. A stopped
//!   drain leaves the page wholly past the cursor, so the next turn that reaches
//!   it reads the backlog entire rather than its tail;
//! - **the page is the unit, not the turn.** A drain of `n` pages is still `n`
//!   writes. Every realistic backlog is one page — the measured ones were nine
//!   rows against a 200-row page — while a cold `on_demand` wake stays bounded
//!   by the page rather than becoming one multi-megabyte line. Nothing here caps
//!   a line by BYTES: the token cost is identical however the rows are split,
//!   and the page bound is a measured one where a byte budget would be a number
//!   with nothing behind it.
//!
//! What does NOT change is the `kind` filter (rc3 D19a). It runs inside
//! `unread_for_participant`, upstream of this, so coalescing cannot fold tool
//! rows back in.
//!
//! ## The drain does not hold the command channel shut
//!
//! Draining is the longest thing this loop does: up to [`MAX_TURN_BATCHES`]
//! writes into a 64-slot stdin channel that PARKS when full. Awaited plainly, a
//! participant whose process has stopped reading would wedge the whole session's
//! sequencer inside one `deliver_batch` with no way to reach it — session
//! teardown included.
//!
//! So each page is written under a `select!` against the command channel, and
//! four things end a drain early:
//!
//! - the control channel CLOSING, which is session end. A teardown must not
//!   wait on a wedged agent's stdin;
//! - a [`SequencerCommand::UserMessage`], which resets the ring and therefore
//!   supersedes the turn being fed. This is the user's way out of a wedged
//!   participant, and it costs nothing correctness-wise: the rows that did not
//!   land stay past the cursor and are offered again when the ring returns;
//! - a [`SequencerCommand::HaltDeclared`] **naming the participant being
//!   fed**, whose turn is over, so there is no longer a turn to feed. One naming
//!   anyone else does not stop the drain (rc3 D22) — that turn is still live;
//! - a [`SequencerCommand::Pause`], which stops the cycle where it stands. Same
//!   ledger as the park, traced rather than inherited from it: the prefix that
//!   landed is committed, the remainder stays past the cursor, and
//!   [`SequencerCommand::Resume`] re-drains from there.
//!   `a_pause_stops_the_drain_rather_than_finishing_it` asserts both the cursor
//!   and the remainder.
//!
//! **The park stops the drain rather than letting it finish, and both were
//! available.** Stopping costs the rows already read but not delivered — which
//! is not a loss, because [`Storage::commit_delivery`] records only the prefix
//! that landed, so the remainder stays past the cursor exactly as it does for a
//! user message. Finishing costs the word "immediately": the participant being
//! fed is normally the one that just blocked on a human, so every further row
//! goes into a 64-slot buffer in front of a process that has stopped reading —
//! and `deliver` PARKS when that buffer fills, for as long as the human takes to
//! answer. A halt that waits out a human before taking effect is not a halt.
//! `a_parked_question_stops_the_drain_rather_than_finishing_it` pins it.
//!
//! **"Immediately" is about the drain in progress, not about the loop.** The
//! park is deferred, so anything that arrived AHEAD of it on the channel is
//! handled first — and a `TurnComplete` that got there first will step the ring
//! and start a fresh drain for the next participant before the halt lands. So a
//! park can be one full delivery away from taking effect, and that delivery goes
//! to somebody who is not the parker. It is bounded (one turn, not a human's
//! thinking time) and it is the price of handling commands in arrival order,
//! which is deliberate everywhere else in this loop. Worth knowing before
//! reading "halts immediately and unilaterally" as "no wire can follow a park".
//!
//! Every OTHER command is taken off the channel and deferred, so a sender never
//! parks behind a drain, and then handled in arrival order once the drain
//! finishes. Deferring rather than acting is what keeps "when your turn comes
//! you have read everything you had not read" true — acting on a `TurnComplete`
//! mid-drain would hand the turn over with rows undelivered, which is the
//! deferral this section rejects. The ones that END a drain are deferred as
//! well, not acted on here: the drain sets `stop` and returns, and the loop
//! applies the reset, the halt or the pause itself.
//!
//! **Arrival order has exactly one exception, and it is the pause.** A
//! [`SequencerCommand::Pause`] goes on the FRONT of the deferred queue; every
//! other deferral goes on the back. The case is a `TurnComplete` that the drain
//! set aside a moment before reading the pause: dispatched in arrival order it
//! steps the ring and starts a fresh turn in a session the user has just
//! stopped. For the park, the section above prices the same shape at one extra
//! wake and accepts it, because a park is a fact the loop is TOLD about — a
//! human is already blocking, and their answer is what ends both the wake and
//! the halt. A pause is an INSTRUCTION, and nothing ends the extra turn but a
//! Resume the user has not sent yet. `a_pause_stops_the_drain_rather_than_finishing_it`
//! pins the queue order and
//! `a_completion_deferred_ahead_of_a_pause_hands_out_no_turn` pins what it buys.
//!
//! ## A pause holds wakes; it does not end a turn
//!
//! [`SequencerCommand::Pause`] carries router-inventory #19
//! (`paused_holds_forwards_and_flush_delivers_exactly_once`) onto the turn path,
//! and the two halves land very differently. The router held a LIST of forwards
//! and its flush had to hand each one over exactly once; this loop holds a FLAG
//! and reads a CURSOR, so exactly-once needs no bookkeeping at all —
//! [`Storage::commit_delivery`] moves the cursor to the highest id in the prefix
//! that landed and never rewinds, so re-reading it on resume offers each unread
//! row once and no more. What has to be BUILT is the other half, the one #19
//! names as the property that must survive: **a paused session must not wake the
//! next participant.**
//!
//! **A pause is not a [`halt`], and the two must not share that helper.** `halt`
//! is `*holder = None; *epoch += 1;` — it ENDS the turn, and four things break
//! if a pause is written that way:
//!
//! - `*holder = None` ends the turn, so the paused participant's own completion
//!   fails [`TurnComplete`](SequencerCommand::TurnComplete)'s identity compare
//!   and its work is DISCARDED rather than held;
//! - `*epoch += 1` fails the same guard by the other half;
//! - `None` is what the ring reads as "reset to the front", so a resume would
//!   REWIND instead of resuming where it stood;
//! - [`advance_turn`] keys its tally clear on `current.is_none()`, which is
//!   equivalent to `reset` today only because every `None` holder means a
//!   genuine restart. A halt-shaped pause breaks that equivalence — on resume
//!   `current.is_none()` would be true with `reset` false — so every resume
//!   would silently empty the tally. The one defensive line in this file that
//!   costs nothing would become a live bug.
//!
//! So what a pause touches is a `paused` flag local to [`run_sequencer`];
//! `holder` and `epoch` are left exactly as they stand. The fourth bullet is
//! therefore still hypothetical after this task: `advance_turn` is reached with
//! `reset = false` only from inside `if live`, which requires a holder, so
//! `current.is_none()` and `reset` remain the same condition — re-measured, and
//! see the comment on the clear.
//!
//! While the flag is set every command except the three below is HELD: kept in
//! arrival order, neither acted on nor discarded. Holding rather than dropping
//! is what makes "a pause keeps the turn in flight" mean something — the
//! completion of a turn that ended during the pause is exactly the thing that
//! must not be thrown away — and
//! `a_paused_session_does_not_wake_the_next_participant` asserts both, the
//! silence and then the release that hands the same completion back to the loop.
//! **The order they come back in is load-bearing**, not tidiness: see
//! [`release_held`] for the pair whose misordering hands out a turn with a human
//! still blocking.
//!
//! ### What releases a pause: a user message, and also `Resume`
//!
//! **The steer is the release, and it is the one the app already ships.** Three
//! shipped sites say so and this loop follows them rather than inventing a
//! fourth: `state`'s user-message path calls `set_paused(false)` under the
//! comment "a user message is the steer";
//! [`ActivityTracker::set_paused`](crate::core::activity::ActivityTracker::set_paused)
//! documents the latch as cleared by "Resume, a user Send (steer), or a
//! supersede"; and `AppState::resume_session` — the Paused bar's Resume button,
//! the only resume affordance the UI has — is implemented as a broadcast of
//! `RESUME_NOTICE`. So on today's wiring the Resume BUTTON arrives here as a
//! [`UserMessage`](SequencerCommand::UserMessage) and nothing mints
//! [`Resume`](SequencerCommand::Resume) at all: hold the user message and the
//! pause is unreleasable, with the bar that offers the only way out gone from
//! the UI the moment `ActivityTracker` reads unpaused. The role prompts also
//! tell the agents that a hold keeps the session halted until the next user
//! message; holding it would make that promise false.
//!
//! That is not a hole in inventory #19 either. The router's pause held PEER
//! FORWARDS, and a user Send was always its release — "a paused session must not
//! wake the next participant" is about the turn path, not about a human
//! steering. `a_user_message_releases_a_pause_and_wakes_the_ring` pins the
//! release; `a_paused_session_does_not_wake_the_next_participant` pins the turn
//! path it does not weaken.
//!
//! **So there are two sources of truth for "paused" now** — this flag and
//! `ActivityTracker`'s latch — and they are meant to agree, on the same three
//! events. Keeping them in step is the wiring task's obligation; nothing here
//! can check it.
//!
//! ### What a `UserMessage` producer must be, now that it releases a pause
//!
//! An earlier draft of the paragraph above finished "whoever mints these
//! commands is the code that already flips the latch". **That is false, and the
//! writer list in the command-set section names the counter-examples.** It
//! holds for `state`'s user-message path, which calls `set_paused(false)` under
//! the comment "a user message is the steer" — and
//! therefore for the Resume button, which is a broadcast and routes through it.
//! It does not hold for:
//!
//! - `AppState::advance_phase`, which writes its transition notice as
//!   `origin = "user"` (`insert_message` in `storage/messages.rs`), and calls
//!   `clear_awaiting` but **never**
//!   `set_paused(false)`. Its own comment says why in as many words: "a phase
//!   self-advance is not a user message";
//! - `watchdog::deliver_idle_nudge`'s NOTICE row, same mapping, same absence.
//!
//! The first one is reachable while stopped. An agent self-advances on its own
//! initiative — `GENERAL_RULES` tells it to, "no user click needed" — and
//! **a pause holds WAKES, not the holder**: the participant whose turn was in
//! flight keeps working by design, so it can reach that tool mid-pause. Mint a
//! [`UserMessage`](SequencerCommand::UserMessage) off that row and this loop
//! un-pauses, resets the ring to the front and clears the tally, while
//! `ActivityTracker` still reads Paused and the UI still shows the bar. The two
//! sources of truth disagree, and the one the user can see is the one that is
//! wrong.
//!
//! So the obligation belongs to the PRODUCER and is worth stating as a rule
//! rather than an assumption: **a producer of
//! [`UserMessage`](SequencerCommand::UserMessage) must either flip the pause
//! latch or not be minted from a non-human writer.** `origin = "user"` does not
//! decide the second half — host-authored rows already carry that origin — so
//! the wiring cannot be a query over it.
//!
//! **This claim was TRUE when it was written, and a decision elsewhere
//! falsified it.** `UserMessage` did not release a pause until this task made it
//! one; before that, a producer that never touched the latch was harmless, and
//! re-checking the claim the day it was written would have confirmed it. That is
//! a different failure from the usual stale citation and it wants a different
//! habit: you cannot re-verify your way out of it. When a command GAINS a
//! meaning, go back and ask what its existing producers were allowed to assume
//! under the old one.
//!
//! [`Resume`](SequencerCommand::Resume) is KEPT even though nothing mints it
//! today. It is the explicit release for a resume that carries no message, which
//! is what the wiring task needs if `resume_session` is ever split off
//! `broadcast` — and it is the only release that also finishes the delivery the
//! pause cut short, since a user message resets the ring instead. Neither
//! release hands out a turn of its own: a halted cycle has no holder, so it
//! stays halted and a user message restarts it exactly as it always did. That is
//! the third state a pause can arrive in, after "a turn in flight" and
//! "mid-drain", and `a_pause_over_a_halted_cycle_hands_out_no_turn_on_resume`
//! locks it.
//!
//! Both releases take effect where the command is READ, not where it is
//! dispatched — the same rule as the drain's pause deferral. A user message off
//! the DEFERRED queue was read earlier, so it cannot release a pause that
//! arrived after it; `a_pause_behind_a_user_message_still_holds_the_cycle` is
//! that case, and without the distinction a Stop pressed after a message is
//! silently cancelled.
//!
//! ### Where the one mutation of the replay hides, and what finds it
//!
//! [`release_held`] splices the held queue AHEAD of whatever is already
//! deferred. Splicing it BEHIND instead is a real defect rather than an
//! equivalent form, and it hides from almost everything here.
//!
//! It hides because the two agree whenever `deferred` is empty, which is every
//! ordinary state. `held` is non-empty only while paused; the loop drains
//! `deferred` completely before it calls `recv` again; and a drain only ever
//! runs unpaused. So the release almost always concatenates with nothing.
//!
//! The exception needs a drain to set commands aside and THEN stop on a pause,
//! with a [`Resume`](SequencerCommand::Resume) among the ones set aside — wire
//! order `X, Resume, Y, Pause`, which the drain turns into
//! `[Pause, X, Resume, Y]`. The pause latches, `X` is held, and the resume then
//! releases with `held = [X]` and `deferred = [Y]`. `X` was read before `Y`, so
//! `X` must go first; spliced behind, the two swap.
//!
//! **`X` and `Y` are two COMPLETIONS naming the same live turn, and it was the
//! missing entry in an enumeration that had this filed as untestable for a
//! while.** They have to be commands a drain merely SETS ASIDE — so not a park,
//! a user message or a pause, all of which stop it — which leaves a completion,
//! a [`ParticipantJoined`](SequencerCommand::ParticipantJoined), and
//! [`Resume`](SequencerCommand::Resume) itself, which is also only ever deferred
//! by a drain. The earlier enumeration was one short there, and it looked for a
//! pair of DIFFERENT commands besides: a join is observed through a backlog the
//! resume's own delivery has already drained, which is where it stopped. The
//! pair that works is a completion twice over, differing only in its
//! [`TurnEnding`] — one completes a tally the other clears — so exactly one of
//! them is ever dispatched, and which one decides whether a participant is
//! woken.
//! `the_replay_is_dispatched_ahead_of_what_the_drain_had_already_deferred`
//! builds it: `X = TurnComplete{A, 3, Done}` halts the cycle on a vote B
//! already cast, `Y = TurnComplete{A, 3, Spoke}` clears that tally and
//! hands B a turn. Behind-spliced it fails with `expected no wire, got "row 0"`,
//! and it is the only test in this file that does.
//!
//! Nothing mints [`Resume`](SequencerCommand::Resume) today, so the state is
//! still unreachable in production — untested is what it no longer is.
//!
//! ### Why not `ActivityTracker::holds_wakes`
//!
//! The host already has this notion of paused:
//! [`ActivityTracker::holds_wakes`](crate::core::activity::ActivityTracker::holds_wakes)
//! answers "cancelling or paused". It is not the ORDERING mechanism here, for
//! the reason [`HaltDeclared`](SequencerCommand::HaltDeclared) already gives
//! about the awaiting flag: **a flag is a LEVEL and this loop needs an EDGE.**
//!
//! It IS read as a level, in one place and deliberately: `advance_turn`'s D35
//! gate consults `is_paused()` beside the halt latch and the open gates, so a
//! [`Pause`](SequencerCommand::Pause) that never arrived — `notify_ring_pause`
//! is a `try_send`, and its queue backs up exactly when the ring is blocked,
//! which is when a user reaches for Stop — fails closed instead of open. That is
//! the sound use of a level: a gate at a decision point, not an ordering signal
//! between commands. Do not read the paragraph above as forbidding it. The
//! sequencer sits in `recv().await` between turns, so a latch flipped elsewhere
//! is only ever observed wherever the loop happens to look, with no defined order
//! against [`Resume`](SequencerCommand::Resume) or
//! [`UserMessage`](SequencerCommand::UserMessage) — and the ordering of a pause
//! against the commands around it is the whole of this section. It also answers
//! a question this loop does not ask: `holds_wakes` is `cancelling || paused`,
//! and a cancel settling is a state the sequencer has no concept of.
//!
//! The NOTION is the same one, though, and the two are meant to agree: whoever
//! mints [`Pause`](SequencerCommand::Pause) MUST be the code that calls
//! `set_paused(true)`. **That obligation is now MET, and by one function**:
//! `AppState::cancel_session_turn` sets the latch (`state.rs`, in the
//! `sessions` lock) and then mints the command (outside it), in that order —
//! which is what lets the D35 gate treat the latch as authoritative when the
//! command is dropped. Wired 2026-08-16; before that the whole pause vocabulary
//! had no producer at all and a Stop flipped a banner while this loop dealt the
//! next participant.
//!
//! The latch shape is borrowed deliberately — `set_paused` is a plain store
//! rather than a counter, and so is this.

use crate::agents::ParticipantInput;
use super::roster_boundary::{BoundaryCommand, BoundaryState};
use crate::signaling::SignalingBridge;
use crate::storage::{MessageKind, Participant, PersistedMessage, Storage};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// How many [`UNREAD_BATCH_LIMIT`](crate::storage::UNREAD_BATCH_LIMIT) batches
/// one turn will drain before handing over anyway.
///
/// Not the termination argument — see the module doc. This bounds the case
/// termination does not cover: a writer appending rows faster than the drain
/// consumes them would otherwise hold the turn open indefinitely.
///
/// 32 × 200 = 6,400 rows. **Measured 2026-08-17 (round 8)** against the live
/// database: the largest single channel holds 3,412 rows, 53% of this cap
/// (2026-08-07 read 4,719 / 74%; the first figure here was 3,585). Re-measure
/// before treating the headroom as real; the number moves, and four later
/// tasks read this file as spec:
///
/// ```sql
/// SELECT MAX(c) FROM (SELECT COUNT(*) c FROM messages GROUP BY session_id);
/// ```
///
/// Reaching the cap is therefore no longer only "something is producing during
/// a turn". It is one long-lived session away, and what happens there is: the
/// drain stops, the turn is handed over, and the remainder arrives on this
/// participant's next turn — the deferral the module doc rejects as a policy,
/// used here only as a backstop, with a `warn!` to say it happened.
///
/// `the_batch_cap_hands_over_with_the_remainder_still_past_the_cursor` pins
/// that, on a small `max_batches` rather than a 6,401-row fixture — see
/// [`deliver_backlog`]'s parameter.
const MAX_TURN_BATCHES: usize = 32;

// --- the round cap ---------------------------------------------------------
// Design §1b's SECOND backstop, and the crude one. Spin detection is primary
// and this is subordinate to it and to the consensus halt: it is a safety net,
// not a checkpoint, and §1b's rejection of a round BUDGET — "the car pulling
// over every N miles to ask permission to continue" — is why it has to be set
// high enough never to fire on legitimate work.

/// Laps before the cycle halts itself, when no tier of the policy sets one.
///
/// **The unit is a LAP: one full pass of the ring over the ACTIVE
/// participants** (rc3 decisions D2 left the unit open and flagged it; this is
/// the resolution). Not messages, not turns, not rounds-per-participant. At
/// N=2 one lap is two turns; at N=1 a lap is a single turn.
///
/// **What was measured, in the unit it was measured in.** Across **3,561**
/// uninterrupted stretches in the existing corpus (D2, 2026-08-11) the largest
/// was **294 agent text messages**, which at N=2 participants is roughly **147
/// laps**. 500 laps is therefore about **3.4× the largest observed real run
/// AT N=2** — which is what design §1b means by "high enough to be invisible in
/// normal use", at that N.
///
/// **The 3.4× is an N=2 number and does not carry to other rosters.** The
/// corpus is counted in MESSAGES, this cap is counted in LAPS, and the
/// conversion divides by N — so the same 294-message stretch is ~147 laps at
/// N=2 but ~294 laps at N=1. The same 500 is therefore about **1.7×** on a solo
/// ring, half the headroom, and the margin scales roughly as `500·N / 294`.
/// That is the number to quote as rc3 moves toward a one-participant default;
/// quoting 3.4× for a solo session overstates the margin by 2×.
///
/// **That is a messages-to-laps CONVERSION of one stretch, not a corpus-wide
/// organic maximum in laps, and it must not be quoted as one.** The available
/// proxies for a per-lap count are rain-only and undercount laps badly in the
/// tail, so the only honest statement about the corpus is the one above: the
/// biggest stretch anyone has actually run, converted at the N it ran at.
///
/// **The default is not being changed to compensate.** 500 laps with `0` = off
/// is the user's settled decision; what is corrected here is a claim that read
/// as if the margin were a property of the constant rather than of the roster.
///
/// `0` means the cap is OFF — a deliberate unattended run. Per-session
/// override: `round_cap` in [`crate::policy::Policy`], inherited
/// general → project → session and editable in the gear tab.
pub const DEFAULT_ROUND_CAP_LAPS: u32 = 500;

/// How long a release held for a halted holder's completion waits before it is
/// dealt regardless (round 10, B1 — see `RingState::winding_down`). The
/// completion follows the halt's own tool-result ack and the D35 interrupt on it,
/// so the wait is milliseconds in the ordinary case; this bounds the wedge a
/// hung process would otherwise be. A DEADLINE measured from the stash (round
/// 11), not an idle timeout re-armed by every command that happens to arrive in
/// the window; it does not run under a pause and re-arms in full when the pause
/// lifts.
const HALT_WIND_DOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// How soon an idle ring asks again whether a controller's hold stands, when
/// that could not be read.
const HOLD_READ_AGAIN: std::time::Duration = std::time::Duration::from_secs(1);

/// The cap in force for this session RIGHT NOW, in laps.
///
/// Re-read at each lap boundary rather than snapshotted into
/// [`SequencerDeps`], which is the `push_gate` shape: the session-policy
/// snapshot is seeded at spawn and then LIVE — the gear tab writes it and the
/// pre-push hook re-reads it per push — so a cap frozen at spawn would be the
/// one policy value in that file the user could not actually change. A lap is
/// N agent turns, so this is one small YAML read per several minutes of work.
///
/// **Every failure resolves to [`DEFAULT_ROUND_CAP_LAPS`], never to `0`.** No
/// data dir (unit tests), no snapshot yet, an unreadable or malformed one:
/// each leaves the backstop ARMED at its default. Resolving a broken file to
/// "off" would silently disarm the net on exactly the sessions whose state is
/// already suspect, and the cost of the other lean is a halt the user releases
/// with one message.
fn round_cap_laps(deps: &SequencerDeps) -> u32 {
    let Some(data_dir) = deps.data_dir.as_ref() else {
        return DEFAULT_ROUND_CAP_LAPS;
    };
    match crate::policy::session_policy::read_session_policy(data_dir, &deps.session_id) {
        Ok(Some(sp)) => sp.policy.round_cap.unwrap_or(DEFAULT_ROUND_CAP_LAPS),
        Ok(None) => DEFAULT_ROUND_CAP_LAPS,
        Err(e) => {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: the session policy could not be read; the round cap stays at its \
                 default"
            );
            DEFAULT_ROUND_CAP_LAPS
        }
    }
}

/// The row a capped halt posts, so the halt is VISIBLE (rc3 decision D7: a
/// silent halt is indistinguishable from a hang).
///
/// `system_notice` under `origin = 'system'` with a NULL participant, unlike
/// the PASS row, which is prose under `origin = 'participant'`. The two differ
/// because their authors do: a pass is a participant's own line and this is the
/// host saying it stopped handing out turns. D7 accepted the cost of one more
/// injection in this lane explicitly.
///
/// One line, per that lane's sizing, and it names both ways out: say something
/// (which restarts the cycle and the lap count with it), or raise the cap.
fn round_cap_notice(laps: u32) -> String {
    format!(
        "[System: round cap reached — {laps} laps of the turn cycle without every participant \
         agreeing it was done. The cycle is halted and yields to you. Send a message to \
         continue, or change `round_cap` in Session Settings (0 turns the cap off).]"
    )
}

/// The participants of one session still ORIENTING, by id (D4, 2026-09-26).
///
/// One set per spawn, shared by the ring (who not to deal), every pump (its own
/// id says it is still reading) and the session handle (whom a typed Send must
/// not interrupt). A std mutex: every holder takes it for one set operation and
/// never across an await.
pub type OrientingSet = Arc<std::sync::Mutex<std::collections::HashSet<i64>>>;

/// The orienting set a spawn starts with: every participant on a FIRST spawn,
/// nobody on a resumed one.
///
/// **The first-spawn rule is the whole contract** (EYES, plan item 10). Boot
/// runs only on a first spawn (rc3 D29 — `booting` starts at the same value),
/// so a resumed spawn sends no primer and nobody ever reports ready: seeded
/// there, the set would exclude every participant forever and every live
/// session would stop dealing turns after the next relaunch.
pub fn seed_orienting(first_spawn: bool, ids: impl IntoIterator<Item = i64>) -> OrientingSet {
    let ids = if first_spawn {
        ids.into_iter().collect()
    } else {
        std::collections::HashSet::new()
    };
    Arc::new(std::sync::Mutex::new(ids))
}

/// Lock an [`OrientingSet`], reading through a poisoned lock rather than
/// panicking: a panic elsewhere must not also stop the ring dealing turns.
pub fn lock_orienting(set: &OrientingSet) -> std::sync::MutexGuard<'_, std::collections::HashSet<i64>> {
    set.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Who is still orienting right now — empty when nothing is wired.
fn orienting_now(deps: &SequencerDeps) -> std::collections::HashSet<i64> {
    deps.orienting
        .as_ref()
        .map(|set| lock_orienting(set).clone())
        .unwrap_or_default()
}

/// What the sequencer task needs, cloned from the session's own state at spawn.
///
/// (The comparison that used to sit here named `RouterDeps`, which went with the
/// router in `3adfc68` — a rustdoc link to a deleted type, which resolves to
/// nothing and reads as a live sibling.)
pub struct SequencerDeps {
    /// The SAME flag the pumps set for an atomic tool; time alone is never a
    /// proof that a roster mutation can retire its process safely.
    pub in_atomic_tool: Arc<std::sync::atomic::AtomicBool>,
    /// The session whose turn cycle this task runs. Every ring, cursor and
    /// consensus query is scoped by it.
    pub session_id: Arc<str>,
    /// The channel is the transport: rows, cursors, done votes and the roster
    /// all live in storage, so this is where a turn's context comes from.
    pub storage: Storage,
    /// Each live participant's stdin, keyed by `session_participants.id`.
    ///
    /// A clone per participant rather than a [`crate::core::SessionHandle`] — see the
    /// scope-check section of the module doc for why the task cannot hold the
    /// handle, and why holding stdin still gets the session-scope compare.
    ///
    /// **The key is not checked against the input.** The scope compare inside
    /// `deliver` is on the SESSION, so filing participant A's stdin under
    /// participant B's id inside one session is silent: B's turn would be read
    /// by A, and every row would pass the check. Nothing here can catch that —
    /// a `ParticipantInput` carries a session id and no participant id — so it
    /// is a build-time obligation on whoever assembles this map.
    ///
    /// A participant in the ring but ABSENT from the map has no live process
    /// behind it: `SessionAgent::participant_id` is `None` whenever the roster
    /// read failed at spawn. [`deliver_backlog`] warns and delivers nothing,
    /// and it does not skip ahead in the ring — see "a participant with no
    /// stdin freezes the cycle" in the module doc for what that costs and for
    /// the way out, which is [`SequencerCommand::ParticipantJoined`].
    pub inputs: HashMap<i64, ParticipantInput>,
    /// Where each participant's pump reads the epoch of the turn it is holding,
    /// keyed like [`Self::inputs`].
    ///
    /// Written here at handover and read by the pump on its turn's first event,
    /// which is the round trip [`SequencerCommand::TurnComplete`]'s doc calls
    /// unsolved — this is the solution. The cell exists because there is no
    /// channel from this loop to a pump: the turn travels as bytes on stdin, and
    /// the process reading them is not the task that reports the completion.
    ///
    /// A participant missing from this map still gets turns; its completions
    /// arrive with epoch 0 and are discarded by the guard once the ring has
    /// stepped once. Runtime-confirmed idle can release that holder. Empty
    /// is therefore the safe default, and it is what the unit tests use — they
    /// are their own sender and mint epochs directly.
    pub epochs: HashMap<i64, Arc<std::sync::atomic::AtomicU64>>,
    /// Where `.local/session-policies/<sid>.yaml` lives, so the round cap can
    /// be re-read per lap — see [`round_cap_laps`], which is the only reader.
    ///
    /// `None` is not "no cap": it resolves to [`DEFAULT_ROUND_CAP_LAPS`], so a
    /// caller with no data dir (the unit tests) still runs the backstop.
    pub data_dir: Option<PathBuf>,
    /// Where the capped halt's row is announced, so the UI refreshes on it.
    ///
    /// Optional for the same reason [`crate::core::pump::PumpConfig`]'s is: the
    /// unit tests have no bridge, and a missed notification costs a row the
    /// user sees on their next refetch rather than immediately. The ROW is
    /// posted either way — that is the half D7 requires, and it does not depend
    /// on this field.
    pub bridge: Option<Arc<SignalingBridge>>,
    /// Where a participant is marked WORKING when the ring hands it a turn.
    ///
    /// **The ring is the only thing that knows a turn started**, and until this
    /// field existed it could not say so. `SessionActivity::derive` locks the
    /// chat input while any participant is busy, and busy was set in exactly two
    /// places — `AppState::broadcast` (every agent, when the user types) and
    /// `SessionHandle::send_to_all` — while the PUMP cleared each participant's
    /// own flag at its own turn end. So a user message locked the input, each
    /// participant unlocked its share as its turn finished, and after ONE lap
    /// every flag was clear: the input re-opened while the ring was still
    /// cycling (D22's lap, the consensus tally, the round cap's 500 laps).
    ///
    /// The user reported it from the outside — *"I can type while agents are
    /// working, it might legitimately interrupt your turns"* — and they are
    /// right about the cost: a message typed mid-lap supersedes the in-flight
    /// turn, and when the reset target is the participant already holding it
    /// (the front of the rotation, the common case) its new backlog is written
    /// to a stdin whose turn is still running.
    ///
    /// The guarantee that used to cover this was the ROUTER's ordering —
    /// peer-busy set before sender-idle, so `derive` never saw both idle
    /// mid-handoff — and it was deleted with `core/router.rs` in rc3. This is
    /// its replacement, and it is stronger: the router only closed the gap
    /// between two agents, where this holds the lock for the whole cycle.
    ///
    /// `Option` for the same reason [`Self::bridge`] is: the unit rings
    /// construct deps directly and most of them are not about the input lock.
    pub activity: Option<Arc<crate::core::activity::ActivityTracker>>,
    /// Whether this spawn boots (rc3 D21 — the first spawn of a roster). The
    /// ring starts with its own boot latch set to this and holds every release
    /// and every stage until [`SequencerCommand::BootEnded`]: the ring has no
    /// holder during boot, and a turn dealt to a pump that is still orienting
    /// reports to the readiness channel, never to the ring — a turn nothing can
    /// complete (feedback #10).
    ///
    /// **A value, not the pumps' shared atomic.** Boot clears that atomic before
    /// it posts READY and tells the ring, so a ring reading it would release a
    /// message arriving in that gap AHEAD of READY — the race this latch exists
    /// to close. The ring's latch drops only when the ring itself hears
    /// `BootEnded`, which boot sends after READY is posted. `false` in unit rings.
    pub boots: bool,
    /// Who is still orienting (D4). The ring deals none of them — see
    /// [`hand_over`] and [`hand_to_summoned`] — and holds rather than re-deal
    /// when nobody else is left to take the turn; each one's
    /// [`SequencerCommand::Oriented`] lets it in. `None` in unit rings, which
    /// is "nobody": the ring behaves exactly as it did before the set existed.
    pub orienting: Option<OrientingSet>,
}

/// A wake for the sequencer.
///
/// **Bodies stay out of these.** A command says that something happened; WHAT
/// happened is a row in `messages`, and the sequencer reads rows from cursors.
/// Carrying the text in the command instead would put a second copy of it in
/// flight with no row identity behind it — the thing this batch's receipt work
/// removed.
///
/// [`ParticipantJoined`](Self::ParticipantJoined) carries a
/// [`ParticipantInput`] and is not an exception to that: an stdin is the
/// capability to write to a process, not a message, and it carries no text.
#[derive(Debug)]
pub enum SequencerCommand {
    /// Ordered behind the connector's ordinary completions through its pump.
    RuntimeIdle { participant_id: i64, report: crate::agents::turn_status::RuntimeIdle },
    CheckStalled { slug: String, epoch: u64 },
    #[cfg(unix)]
    /// `halt`: the one it releases, by id and declarer. `asker`: the controller
    /// (session, slug) on whose authority, when the declarer did not link it.
    RestartWake { participant_id:i64, notice:i64, halt:Option<(String,String)>, asker:Option<(String,String)> },
    /// A temporary halt's countdown has passed (the bridge's timer). The ring
    /// owns the release: it clears the slot — only if it still holds THIS
    /// halt — only when it can deal at once, and deals the declarer's turn as
    /// a user message with a summons would, under a halt handoff that holds
    /// watch wakes back until that deal. Every outcome is answered on `reply`;
    /// the halt stands on every one but `Released`.
    HaltWake {
        halt_id: Option<String>,
        wake_at: String,
        agent: String,
        reply: tokio::sync::oneshot::Sender<crate::signaling::HaltWakeOutcome>,
    },
    /// A controller's hold (`app_control hold`): its halt takes the slot and
    /// the ring stays stopped, or nothing changes and `reply` says why. Never
    /// deals a turn ([`hold_session`]).
    Hold(Box<crate::signaling::HoldRequest>),
    RestartDrain(tokio::sync::oneshot::Sender<bool>),
    RestartOpen,
    /// Host lifecycle shutdown, acknowledged after the ring stops dealing.
    SessionEnded(tokio::sync::oneshot::Sender<()>),
    /// Process-origin control. Keep this envelope through deferred/paused/
    /// reservation queues; a replacement must never inherit an old callback.
    FromIncarnation {
        incarnation: Arc<crate::agents::incarnation::Incarnation>,
        command: Box<SequencerCommand>,
    },
    /// Host-only live roster scheduling. Separate from user Pause and gates.
    RosterBoundary(BoundaryCommand),
    /// The turn identified by `epoch` finished — advance the ring.
    ///
    /// **`ending` carries the consensus vote**, and it is a field on this
    /// command rather than a command of its own. A turn ends exactly once, so
    /// what it meant is a property of the ending, not a second event. Split
    /// into `TurnComplete` + `Done`, both would mean "my turn ended", both would
    /// need this same two-field guard, and both would have to step the ring;
    /// a sender that emitted the pair would then step it twice and put two
    /// participants on a turn at once, which is the one invariant this loop
    /// exists to keep. One field keeps "one accepted completion, one ring step,
    /// one vote" true by construction.
    ///
    /// **The pass (design §1) widened this field rather than adding a fourth
    /// command**, for exactly that reason: a `TurnPassed` alongside this one
    /// would be a second thing meaning "my turn ended", needing the same guard
    /// and taking the same ring step. [`TurnEnding`] is still ONE field, and it
    /// is still the derived MEANING rather than the signals behind it — a
    /// sender handed `(peer_ack, peer_ack_final, passed, body)` would have four
    /// fields to disagree about instead of one, and the decision would move
    /// into this loop. [`turn_ending`] is where it is made.
    ///
    /// [`TurnEnding::Spoke`] is substantive output and RESETS the tally for the
    /// whole session; [`TurnEnding::Passed`] resets nothing and counts as
    /// nothing — see [`halted_on_consensus`]. The vote is recorded only for a
    /// completion that passes the guard below, for the same reason the ring is
    /// only stepped for one.
    ///
    /// **Both fields are the guard, and the epoch is the load-bearing one.**
    /// The sequencer stamps a fresh `epoch` on every handover
    /// ([`hand_over`]) and accepts a completion only when both fields match the
    /// turn in flight.
    ///
    /// `participant_id` alone is not enough, and the case it misses is the
    /// commonest one there is. A user message resets the ring to its first
    /// place while the previous holder is still mid-turn. When that holder IS
    /// the first place in the ring — the ordinary "user interjects while the
    /// first agent works" — the reset re-wakes the same participant, so the
    /// stale completion names the current holder, passes an identity check, and
    /// steps the ring off a participant that was woken half a second ago. Two
    /// agents on a turn at once, which is the one invariant this loop exists to
    /// keep. `a_completion_from_a_turn_the_user_restarted_is_discarded` is that
    /// case; with the epoch compare removed it fails.
    ///
    /// **There is no case running the other way**, so do not read "both fields"
    /// as a symmetry. For a sender that returns the epoch it was handed, the
    /// identity compare is redundant — the epoch already names one turn and one
    /// holder — and disabling it leaves every test here green. It is kept as
    /// defence against a malformed sender; see the comment on the guard itself.
    ///
    /// A user message is the reachable producer today, and a supervisor that
    /// respawns an agent mid-turn would be a second. **An earlier draft named
    /// Pause/Resume as one "once it is implemented"; it is implemented now and it
    /// is not one.** A pause leaves `holder` and `epoch` alone, and a completion
    /// that arrives during one is held and replayed at the epoch it was minted
    /// with — so it passes this guard rather than failing it.
    ///
    /// One case does discard a held completion, and it is not the pause doing
    /// it: a [`HaltDeclared`](Self::HaltDeclared) held AHEAD of it halts the
    /// cycle on replay, which takes the holder and moves the epoch, so the
    /// completion behind it is discarded exactly as it would have been live.
    /// That is the park's semantics surviving the pause intact rather than a
    /// producer of its own, and `the_pause_replays_what_it_held_in_arrival_order`
    /// is where it is observed. (An earlier draft of this paragraph named a
    /// replayed `UserMessage` instead. That is no longer reachable — a user
    /// message is a RELEASE and is never held.)
    ///
    /// **Where a sender gets the epoch is solved OUTSIDE this loop.** The
    /// sequencer mints it at handover and publishes it to the holder's epoch
    /// cell (`start_turn`); the pump snapshots the cell on its turn's first
    /// event and carries it back on the completion (`core/pump.rs` — the
    /// sender since `session.rs` spawned this loop; the paragraph below this
    /// one used to say "nothing spawns this loop yet"). `done` rides the same
    /// round trip, so the task that carries the epoch OUT is the one
    /// that has to carry the vote back. A participant that arrives by
    /// [`ParticipantJoined`](Self::ParticipantJoined) is the sharpest case:
    /// that command hands the loop an stdin and gets nothing back, so a late
    /// joiner holding the turn has no way to learn which epoch to complete
    /// with — and therefore no way to cast a vote that passes the guard.
    TurnComplete {
        participant_id: i64,
        epoch: u64,
        ending: TurnEnding,
    },
    /// The user posted to the channel. Resets the cycle to the first active
    /// participant and hands it the turn.
    ///
    /// Also one of the commands that cuts a drain short — see "the drain does
    /// not hold the command channel shut" in the module doc.
    ///
    /// **It is also the release for a pause**, and on today's wiring the only
    /// one: `AppState::resume_session` is a broadcast, so the Paused bar's
    /// Resume button arrives as this command. See "what releases a pause" in the
    /// module doc for the three shipped sites that decide it — and the section
    /// after it for what releasing a pause demands of whoever MINTS this
    /// command, which is not satisfied by "the row said `origin = 'user'`".
    ///
    /// The release is applied where this command is READ off the wire, and the
    /// commands the pause held are replayed AHEAD of it, so the message still
    /// lands in arrival order behind them.
    ///
    /// **`mentions` is the participants the user NAMED**, in the order written
    /// (rc3 D17). Empty is the ordinary case and the one every paragraph above
    /// describes: reset to the front. Non-empty changes the target and nothing
    /// else — each named participant takes one turn, in order, and then the
    /// rotation carries on **from where it was**, because a mention is an
    /// insertion rather than a reset. Summoning someone must not silently
    /// restart the cycle at participant 1.
    ///
    /// Resolved to ids by the producer, not here: this loop holds no roster and
    /// an id it cannot find is a state it should not have to reason about. The
    /// parse itself is `core::mentions`, which runs on exactly one path — the
    /// user's own message — so a participant cannot summon anyone.
    ///
    /// **`restarts_rotation` says whether this response RESETS the cycle to the
    /// front or lets the rotation continue from the anchor** (the starvation
    /// fix, 2026-08-27). A TYPED message is the user steering — it resets, as
    /// every user row did before this flag existed. A tray or gate ANSWER is
    /// the user responding to something a participant parked — it releases the
    /// ring but does NOT reset, so the ring steps onward from where it was and
    /// the next participant in the rotation is served. Before this flag, every
    /// gate approval in a park→approve→park chain reset to the front, and the
    /// participant at position 1 was never dealt — measured at 137 starvation
    /// events across 38 sessions (49% of two-participant sessions), worst gap
    /// 478 minutes, always the reviewer. The tally/lap clear does NOT read this
    /// flag: the user speaking clears votes either way (see `advance_turn`).
    ///
    /// **`answers_for` names the ASKERS of the tray answers this release
    /// delivers** (feedback #133) — empty for anything else: a typed message,
    /// a controller's send, a wake. A release the ring holds back and replays
    /// later meets the persisted halt slot first ([`replay_held_release`]):
    /// only a halt declared by one of these askers — who halted without
    /// having read its answer — may be cleared by it.
    UserMessage {
        mentions: Vec<i64>,
        restarts_rotation: bool,
        answers_for: Vec<String>,
    },
    /// Internal replay boundary: the fresh user message that released a Pause.
    /// Held commands before it update state without issuing another deal.
    PauseReleased {
        mentions: Vec<i64>,
        restarts_rotation: bool,
        answers_for: Vec<String>,
    },
    /// The user STAGED a response while the ring runs (the Stage toggle,
    /// 2026-08-15): the content sits in `AppState`; this is only the flag.
    /// At the next turn boundary the ring parks instead of dealing and emits
    /// [`SignalingEvent::StagedDeliveryDue`](crate::signaling::SignalingEvent) — the delivery then arrives as
    /// an ordinary [`UserMessage`](Self::UserMessage), which is what makes a
    /// staged send land exactly like a typed one, never mid-turn. Pause is
    /// still the only interrupt; staging changes WHEN the user may compose,
    /// not when a message may land.
    MessageStaged,
    /// Boot is over (every exit of `boot_then_start`, AFTER its READY row, and
    /// the no-boot spawn path): the ring's boot latch drops, and what it held
    /// during boot lands now — a release is dealt, else a stage is delivered
    /// (feedback #10). Deals nothing when nothing was held: the ring stays
    /// waiting for the user, as rc3 D29 requires.
    BootEnded,
    /// A participant finished orienting after boot stopped waiting for it — boot
    /// timed out (D4). Its id is already out of [`SequencerDeps::orienting`], so
    /// the rotation includes it from here on; this is the WAKE, for a ring that
    /// is holding because nobody else could take the turn. Sent by the pump
    /// whose boot report found the channel closed, and by boot itself for
    /// reports it drained after it stopped counting.
    Oriented { participant_id: i64 },
    /// The user un-toggled Stage to edit: clear the flag. The content was
    /// already removed from `AppState` by the caller, so a boundary that
    /// races this command finds nothing to deliver and simply yields — an
    /// idle ring under an open box, which is what an editing user wants.
    MessageUnstaged,
    /// Queued by the stage worker after the release, cancellation or failure.
    StageDeliveryFinished(Arc<std::sync::atomic::AtomicBool>),
    /// A participant's stdin, arriving after the task was spawned.
    ///
    /// The map in [`SequencerDeps`] is owned by [`run_sequencer`], so this is
    /// the only way to add to it: a participant invited mid-session, or one
    /// whose roster read failed at spawn and left it unreachable. Replaces any
    /// existing entry for the id, which is what a respawn needs.
    ///
    /// If the turn is already sitting on this participant, its backlog goes out
    /// on arrival — the turn was handed to it and could not be delivered, and
    /// this is when it becomes deliverable. The ring does NOT move: no turn
    /// ended.
    ParticipantJoined {
        participant_id: i64,
        input: ParticipantInput,
    },
    /// A participant parked a question for the user: halt the cycle now.
    ///
    /// **A yield, not a vote.** A completion is an opinion about one turn and is
    /// guarded by [`TurnComplete`](Self::TurnComplete)'s two fields. This is a
    /// fact about the SESSION — a human is being waited on — so it carries no
    /// participant id and no epoch, and nothing counts it. One participant
    /// blocking on the user stops the cycle regardless of what the others would
    /// have done; that is what "unilaterally" means, and it is why there is
    /// nothing here to guard.
    ///
    /// The asymmetry is deliberate and it costs something. A duplicate or
    /// late-arriving park halts a cycle a user message has already restarted —
    /// one wasted wake, recoverable by another user message. A guard that
    /// rejected a park for not naming the holder would be wrong in the worse
    /// direction: the parker need NOT be the holder (an on-demand participant,
    /// or one whose turn a reset superseded while its process kept running), and
    /// refusing its park leaves the ring handing out turns while a human is
    /// blocking — the state this command exists to end.
    ///
    /// **The error in the other direction is the likelier one, and nothing here
    /// can fix it.** The surplus halt above is the safe side; UNDER-halting is
    /// the unsafe one, and it is reachable through the RELEASE. The awaiting
    /// flag this command stands for is a bare `bool` —
    /// `set_session_awaiting`/`clear_session_awaiting` are a plain
    /// `store(true)`/`store(false)` with no refcount — and `resolve_choice`
    /// clears it on the FIRST answer. Several questions parked at once is
    /// normal, not pathological; `list_my_pending_questions` exists to dedupe
    /// them. So two participants parking gives two halts, the user answering one
    /// gives one row and therefore one `UserMessage`, and the cycle restarts
    /// with a human still blocking on the second question — the exact state this
    /// command exists to end, arrived at through its release rather than despite
    /// it.
    ///
    /// Counting parks in this loop would not close it: the loop would have to
    /// know which answer released which park, and nothing carries that. What has
    /// to change is the flag becoming a count, which is the bridge's to fix and
    /// not this file's.
    ///
    /// **A command rather than a flag read.** The bridge already keeps a
    /// per-session `Arc<AtomicBool>`
    /// (`SignalingBridge::register_session_awaiting`), and the deleted
    /// `core::router` read exactly that, lock-free, per forward — so a flag in [`SequencerDeps`]
    /// would need no sender at all. It was not taken, because a flag is a LEVEL
    /// and this loop needs an EDGE: it sits in `recv().await` between turns, so
    /// a flag is only ever seen wherever the loop happens to look, and it has no
    /// defined order against [`UserMessage`](Self::UserMessage) — the one pair
    /// whose ordering decides whether the release restarts the cycle or a `true`
    /// that has not been cleared yet re-halts it on the spot. (The pump mints
    /// `TurnComplete`, the bridge's release mints `UserMessage`, and the halt
    /// tools mint this — "nothing mints commands yet" was true of this doc's
    /// first draft only.)
    ///
    /// **Released by [`UserMessage`](Self::UserMessage)**, like the consensus
    /// halt — see "the second halt reason" in the module doc for why there is no
    /// release command of its own and what that leaves unwired.
    ///
    /// # A halt is a halt (rc3 D35)
    ///
    /// **The ring stops where it stands.** No lap, no per-participant blocked
    /// set — a latch that parks dealing until the user's next message. The
    /// user, after watching D22's courtesy lap put peers to work under a ⏸
    /// HALT banner: *"HALT doesn't halt the agents... A halt is a halt. Still
    /// working means still working."*
    ///
    /// This variant spent a day as `QuestionParked` with D22's lap semantics
    /// (end the asker's turn, finish the rotation, halt on reaching the
    /// blocked). That existed because ordinary QUESTIONS used to send it, and
    /// a first-turn question halting the ring made peers unreachable
    /// (`s-e8a20797`: 4/0/0 deliveries). D35 removed the cause instead of
    /// softening the effect: **a question no longer reaches the ring at all**
    /// — only `mark_awaiting_user` / `request_phase_advance` mint this, and
    /// they mean stop.
    ///
    /// # `participant_id` — whose turn ends
    ///
    /// The holder declaring the halt ends its turn; a halt declared by a
    /// NON-holder (a tool call still live after its turn was superseded) sets
    /// the latch and leaves the live turn alone — Pause is the only interrupt,
    /// and the latch stops the next deal, which is the halt taking effect at
    /// the boundary. `None` (unresolvable declarer) behaves like a non-holder
    /// with nothing in flight: halt outright.
    HaltDeclared { participant_id: Option<i64> },
    /// An approval gate parked: a command is synchronously blocked on the
    /// user's yes/no (rc3 **D35**). **The session halts.** While any gate is
    /// open the ring deals no turns — the user's decree, overturning the D22-era
    /// split ("the asker is blocked; peers keep working"): *"Approval gate
    /// halts the session, stop overcomplicating things like halting just for
    /// the agent that asked."*
    ///
    /// The turn in flight stays in flight: the asker is usually mid-turn,
    /// blocked inside its own tool call, and cutting that would kill the very
    /// command awaiting approval. The gate is a LATCH consulted where turns are
    /// dealt, not an interrupt.
    GateOpened { choice_id: String },
    /// An approval gate resolved (approved, rejected, or discarded). Decrements
    /// the latch and **never deals a turn itself** — the wake rides the
    /// existing release (`user_responded` → [`UserMessage`](SequencerCommand::UserMessage)) or the asker's own
    /// completion, so there is no second path onto a turn.
    GateResolved {
        choice_id: String,
        /// Closing clears the latch but must not start ordinary work before
        /// the close-out request takes ownership of the session.
        resume: bool,
    },
    /// The session's work is held for a meeting, or released (B(a), plan of
    /// s-fcf14763). `on` is a LATCH like an open gate: a live turn finishes,
    /// then nothing is dealt. `off` is minted ONLY by the user's Resume work
    /// (`AppState::set_work_hold`), after the meeting state file says so; a
    /// gate answer, a Wake, a Driver resume or a temporary halt's expiry
    /// never sends it. The activity tracker carries the same latch
    /// (`ActivityTracker::is_work_held`), set BEFORE this command is sent, so
    /// a dropped command still cannot let the ring deal under a hold.
    WorkHold { on: bool },
    /// Put `participant_id` at the head of the turn order WITHOUT a ring reset
    /// (round 12 — the transient-error retry ladder's wake). A summons in rc3
    /// D17's sense: it takes the next turn INSTEAD of the ring step and the
    /// rotation resumes from the anchor afterwards; nothing resets the tally or
    /// the laps, nothing clears a halt. Dealt at once when the ring is idle and
    /// free (no holder, not paused, no open gate, not halted on the user);
    /// otherwise it sits in the summons queue and takes the turn after the
    /// current one — or after the user's release, if the session is halted.
    /// The pump sends it after the backoff, having posted the nudge row the
    /// summoned participant will read.
    Summon { participant_id: i64 },
    /// A [`Summon`](Self::Summon) for a turn the prompt gate blocked without
    /// the app's answer (#216): it EXPIRES — dropped at its claim — once the
    /// session was paused after `generation`, or a turn newer than
    /// `failed_epoch` was dealt to the participant (EYES 47ebc755: bound at
    /// the claim, not only when it is sent).
    GateRetry { participant_id: i64, generation: u64, failed_epoch: u64 },
    /// **A watch's wake (Plan 5c-2): a host release that is never human
    /// input.** The control-event journal decided that `participant_id` — a
    /// controller — should take a turn for the pending event `pending` of
    /// watch `watch_id`, cleared the halt it had decided against, and sends
    /// this. It is NOT a [`UserMessage`](Self::UserMessage): a fresh
    /// `UserMessage` read while paused releases the pause, and a wake must
    /// never do that. Read while paused it is DROPPED, not held (a Pause that
    /// lands after the bridge's checks wins; the bridge is told and the wake
    /// waits for a later look). Admitted only when the ring is idle — no live
    /// or winding-down turn, no boot hold, no open gate — and the session's
    /// halt slot is empty in storage (a halt declared after the wake's
    /// decision stands; the ring, which owns the deal, is the authority that
    /// sees it last). Then it releases like a user message naming the
    /// participant. Before any of that the ring validates the queued wake
    /// against the watch AS CLAIMED (present, wake on, same pending event,
    /// same undelivered claim, same participant) and the controller's current
    /// grant, and dedupes it by its own durable receipt — a notice already
    /// delivered to the controller in a dealt turn is a wake already
    /// delivered — so a stale, duplicate or cancelled wake deals nothing.
    /// Either way the bridge hears the outcome (`watch_wake_consumed` /
    /// `watch_wake_withheld`, the latter fenced by `attempt`, the claim's lease
    /// stamp), which is what turns the wake's claim into a delivery — or hands
    /// it back.
    HostWake { participant_id: i64, watch_id: i64, pending: i64, attempt: String },
    /// Stop: hold the cycle where it stands, hand out no further turns.
    ///
    /// **The turn in flight stays in flight.** This is not [`halt`] and must not
    /// be written as one — see "a pause holds wakes" in the module doc for the
    /// four things sharing that helper breaks, the fourth of which turns a free
    /// defensive line into a live bug. It sets a flag; `holder` and `epoch` are
    /// untouched, so the paused participant's completion still names the turn it
    /// was handed and is HELD rather than discarded.
    ///
    /// Everything except this command, [`Resume`](Self::Resume) and a
    /// freshly-read [`UserMessage`](Self::UserMessage) — the steer, which is the
    /// release the app already ships — is held while the flag is set, in arrival
    /// order. The pause also cuts a drain short, on the FRONT of the deferred
    /// queue, which is the one place this loop departs from arrival order. All
    /// three are in the module doc.
    ///
    /// **A latch, not a counter**, and the asymmetry with
    /// [`HaltDeclared`](Self::HaltDeclared)'s refcount problem is worth
    /// being plain about, because it is the same hazard with the sign flipped.
    /// Two pauses and one resume runs the cycle again while one of the two
    /// pausers still means it to be stopped. There is no second pauser today —
    /// the user's stop button is one control — and the shape matches
    /// `ActivityTracker::set_paused`, which is a plain store. If a second one
    /// ever appears this becomes a count, in the same place and for the same
    /// reason the awaiting flag will.
    Pause,
    /// Release a [`Pause`](Self::Pause) and continue the cycle.
    ///
    /// **Nothing mints this today** — `AppState::resume_session` broadcasts, so
    /// the Resume button arrives as a [`UserMessage`](Self::UserMessage). It is
    /// kept because it is the release for a resume that carries no message,
    /// which is what the wiring task needs if `resume_session` is ever split off
    /// `broadcast`, and because it is the only release that finishes the
    /// delivery the pause cut short rather than resetting the ring.
    ///
    /// Two things, and it hands out no turn doing either. It finishes that
    /// delivery — the same holder, the same epoch, re-read from the cursor — and
    /// it replays what the pause held, in arrival order. A halted cycle has
    /// neither, so a resume leaves it halted; a user message is still the only
    /// release for that.
    ///
    /// **Idempotent in the sense that matters, which is narrower than "a no-op".**
    /// The delivery half re-reads a cursor [`Storage::commit_delivery`] has
    /// already moved, so a repeat re-offers nothing it has already delivered. It
    /// is not inert: rows written since the last drain go to the current holder,
    /// outside a hand-over, because the read is of the cursor and not of a
    /// snapshot taken at the pause. That is the same property
    /// `resuming_delivers_each_unread_row_exactly_once` relies on to see anything
    /// at all. That test releases twice to lock router-inventory #19's "a flush
    /// racing the unpause must not double-deliver" — as a regression lock, not as
    /// a guard: see it for why the repeat kills no mutation of its own.
    ///
    /// **The delivery is not gated on the flag, and nothing pins that.** Wrap
    /// this arm in `if paused` and the suite stays green, because a resume with
    /// no pause outstanding and a resume that finds an empty backlog are the same
    /// silence. It is left ungated so there is one path rather than two, and
    /// because "the holder has everything it has not read" is true either way;
    /// read it as a choice, not as a pinned behaviour. Gating on the HELD QUEUE
    /// instead — flushing only when the pause caught something — is a different
    /// matter and is wrong: rows written while paused are held by no queue, and
    /// that mutation is caught by the test above.
    Resume,
}

impl SequencerCommand {
    pub fn from_incarnation(self, incarnation: &Arc<crate::agents::incarnation::Incarnation>) -> Self {
        Self::FromIncarnation { incarnation: Arc::clone(incarnation), command: Box::new(self) }
    }

    fn retaining_incarnation(self, incarnation: Option<&Arc<crate::agents::incarnation::Incarnation>>) -> Self {
        match incarnation {
            Some(incarnation) => self.from_incarnation(incarnation),
            None => self,
        }
    }
}

/// Everything one running ring holds between commands.
///
/// These were thirteen `let mut` locals in [`run_sequencer`] until the round-3
/// audit. The struct is not tidiness: the loop's body is one `match` whose
/// largest arm touches eight of them, so every attempt to lift an arm out as a
/// plain function needs ten `&mut` parameters — which is exactly how
/// [`advance_turn`] came to carry eleven. A struct is what lets an arm become a
/// method instead, and it is why the parameter counts here go DOWN as the module
/// is decomposed rather than up.
///
/// **All of it is per-CYCLE state, deliberately, and that is the invariant the
/// type exists to hold.** Nothing here is persisted and nothing survives a
/// session: `spin`, `laps`, `spoke_this_lap` and the summons ANCHOR each
/// describe the current uninterrupted stretch, and a stretch that ends must not
/// leave a streak, a lap count or an anchor behind for the next one to
/// inherit. The one deliberate exception is the summons QUEUE — an unserved
/// summons is the user's standing instruction, not stretch state; see its
/// field doc. The individual field docs say why for each.
/// A release the ring holds back — a wind-down stash, a boot hold, an answer
/// for a live holder — folded: the mentions it carries (queued behind each
/// other), whether any of it was a typed steer (a reset wins), and the askers
/// of the tray answers in it (feedback #133).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct HeldRelease {
    mentions: Vec<i64>,
    restarts: bool,
    askers: Vec<String>,
}

impl HeldRelease {
    fn fold(&mut self, mentions: Vec<i64>, restarts: bool, askers: Vec<String>) {
        self.mentions.extend(mentions);
        self.restarts |= restarts;
        self.askers.extend(askers);
    }

    fn fold_into(slot: &mut Option<HeldRelease>, mentions: Vec<i64>, restarts: bool, askers: Vec<String>) {
        slot.get_or_insert_with(HeldRelease::default).fold(mentions, restarts, askers);
    }
}

#[derive(Default)]
struct RingState {
    restart_pending: Option<(bool,bool)>,
    /// The halt handoff this ring began for a halt's own wake (a temporary
    /// halt's countdown, a restart's wake), ended at the top of the next
    /// iteration — after the deal that wake made, or after it found it could
    /// not deal.
    halt_handoff: Option<u64>,
    boundary: Option<BoundaryState>,
    /// The turn in flight. `None` is "the cycle has not started", which is also
    /// what `next_active_participant` reads as "reset to the front".
    holder: Option<Participant>,
    /// Which turn that is. Bumped by every ring step, so a completion minted
    /// before the step cannot be mistaken for one minted after it — including
    /// when the step lands on the same participant. See `TurnComplete`.
    epoch: u64,
    /// (waiting epoch, discarded epoch). A later deal supersedes the suspicion.
    discarded: Option<(u64, u64)>,
    stalled: Option<u64>,
    /// Commands a drain took off `rx` without acting on them. Drained BEFORE
    /// `recv`, so arrival order is preserved end to end.
    deferred: VecDeque<SequencerCommand>,
    /// Is the cycle paused? A LATCH, not a counter — see `SequencerCommand::Pause`
    /// for what that costs. Deliberately NOT `holder`/`epoch`: a pause holds the
    /// turn in flight, it does not end one.
    paused: bool,
    /// Commands that arrived while paused, in arrival order. A second queue
    /// rather than `deferred`, which is popped before `recv` and would therefore
    /// spin: pop, re-hold, pop. Replayed by `Resume`.
    held: VecDeque<SequencerCommand>,
    /// Per-participant repetition state for spin detection. In the cycle's frame
    /// rather than storage: it describes THIS cycle, and a cycle that ends should
    /// not leave a streak behind for the next one to inherit. Cleared outright by
    /// a user message, which is the router's convergence reset in the ring model.
    spin: HashMap<i64, SpinState>,
    /// Completed laps of the ring in the CURRENT uninterrupted stretch — the
    /// round cap's counter. In the cycle's frame for the same reason `spin` is,
    /// and reset the same way: [`advance_turn`] zeroes it whenever it steps to
    /// the front of the rotation, which is where a user message lands.
    ///
    /// **Per stretch, not per session, and that is load-bearing rather than a
    /// convenience.** It is the unit D2's measurement is in — 3,561 UNINTERRUPTED
    /// stretches — so a lifetime counter would be capping something nobody
    /// measured. It is also what keeps the halt releasable: the cap's own halt
    /// yields to the user, and a counter that survived their reply would re-fire
    /// on the very next lap and wedge the session shut instead of backstopping
    /// it. `a_user_message_starts_the_lap_count_over` is that case.
    laps: u32,
    /// Who the user has summoned, and where the rotation was when they did
    /// (rc3 D17). The ANCHOR is in the cycle's frame for the same reason `spin`
    /// and `laps` are. The QUEUE is not per-stretch, and that is deliberate
    /// (round 10 confirmed the code over an older reading of this doc): a
    /// summons the user typed and the ring has not yet served survives a halt
    /// — a summoned participant that halts before its peer's summons is served
    /// leaves that peer queued, and the user's next message serves it before
    /// the rotation restarts (`restart = user_spoke && summons.queue.is_empty()`
    /// in `advance_turn`). Nobody asked for a turn the queue holds — the user
    /// did, by name; dropping it at the halt would silently unsummon them.
    summons: Summons,
    /// Has any participant done anything but PASS since the current lap began
    /// (rc3 **D27**)? A lap of nothing but passes is a lap in which nobody had
    /// anything to say, and dealing another asks the same question again at the
    /// price of a full-context model call per participant.
    ///
    /// A `Done` counts as something: it is a participant declaring it is
    /// finished, which the consensus tally acts on. Only a pass is the absence of
    /// an answer.
    ///
    /// Measured in `s-8ac0d2d0`: after boot completed with no task yet given, the
    /// ring dealt passes for 77 seconds — 23 provider calls carrying ~240 KB
    /// each — to produce the string "(passed — nothing to add this round)". The
    /// only floor was the 500-lap round cap, which at ~13s a turn is over five
    /// hours. The user stopped it by hand, which is the one thing a backstop is
    /// supposed to make unnecessary.
    spoke_this_lap: bool,
    /// Only accepted completions count as passes. An empty/stale lap is not
    /// evidence that the current roster declined all its turns.
    passed_this_lap: std::collections::HashSet<i64>,
    /// Distinguishes the holder still working from its completed turn while a
    /// handover is being decided. Busy UI state is not the scheduling authority.
    completed_turn: Option<(i64, u64)>,
    /// The busy mark an answer kept for the live holder set again
    /// (participant, slug, epoch): that turn's completion clears it.
    remarked: Option<(i64, String, u64)>,
    /// The Stage toggle's flag (2026-08-15): a user response is staged in
    /// AppState and delivery is owed at the next turn boundary. The boundary
    /// PARKS instead of dealing and emits `StagedDeliveryDue`; the delivery
    /// then arrives as an ordinary `UserMessage` milliseconds later, so a
    /// staged send lands exactly like a typed one — never mid-turn, never
    /// superseding the holder.
    staged_pending: StagedResponse,
    /// **The halted holder whose completion is still owed** (round 10, B1).
    ///
    /// A halt declared by the holder ends its turn ring-side at once (`holder`
    /// cleared, epoch bumped) while its process is still finishing — the halt
    /// tool's result has to reach it, and the D35 self-interrupt fires on that
    /// result. If the user's release arrives in that window (a tray answer
    /// staged during the turn is delivered AS the release, ~20 ms after the
    /// halt), dealing it at once writes the message onto a process still inside
    /// its previous turn: claude-code folds a message that arrives mid-turn INTO
    /// that turn (measured in this round's queue probe — a message queued
    /// during a tool call is answered under the same `result`), so the answer
    /// comes back under the OLD epoch and the ring discards the completion —
    /// and the interrupt, if it lands after the fold-in, aborts the answer
    /// outright. Either way the ring waits on an epoch nothing will produce
    /// until the idle nudge re-deals it 90 seconds later: five live traces
    /// since 08-16 (`s-766f4ab9` ×3, `s-d931f81b`, `s-dbc0e856`).
    ///
    /// So a release that arrives while this is `Some` is STASHED
    /// (`stashed_release`) and replayed the moment the named participant's
    /// completion — live or discarded, it does not matter — arrives, or the
    /// moment it is respawned (`ParticipantJoined`), whichever comes first. The
    /// deal then lands on an idle process with an empty queue. The interrupt
    /// keeps firing as D35 designed: it is what makes the completion arrive in
    /// milliseconds rather than at the residual generation's leisure.
    winding_down: Option<i64>,
    /// A `UserMessage` held back by `winding_down` (see above), folded into a
    /// [`HeldRelease`]; `None` = nothing held. Two releases in the window merge
    /// into one — the rows are already in the channel, and one restart drains
    /// them. Its replay meets the halt slot first ([`replay_held_release`]).
    stashed_release: Option<HeldRelease>,
    /// Non-preempting tray answers wait for a LIVE holder, without the short
    /// wind-down deadline: real work may take minutes, and is not interrupted.
    /// Also where a replayed release is KEPT when a later halt stands
    /// ([`replay_held_release`]): the next `release_ring` merges it.
    pending_answer: Option<HeldRelease>,
    /// Preserve a user release's reset intent while an approval still blocks
    /// dealing. Its mentions are already in the summons queue.
    gated_restart: Option<bool>,
    /// The ring's own boot latch (feedback #10): set at construction when the
    /// spawn boots ([`SequencerDeps::boots`]), cleared ONLY by `BootEnded`.
    /// While set, a release is held in `boot_release` and a stage is held —
    /// whatever sent it: a typed Send, a plugin's first prompt, a tray release,
    /// Resume. Boot posts READY before it sends `BootEnded`, so whatever was
    /// held lands after READY.
    boot_hold: bool,
    /// A release held by `boot_hold` (folded like `stashed_release`: mentions
    /// queue, a reset wins). **Its own field, never the wind-down stash**
    /// (EYES ec633ff4): the loop times the stash with `HALT_WIND_DOWN_GRACE`
    /// and deals it when 3 s pass, and boot takes about a minute — a boot
    /// release in the stash was dealt to a pump still orienting, the #10
    /// wedge. Only `BootEnded` releases this one.
    boot_release: Option<HeldRelease>,
    /// Pause-release markers still in the replay queue. Replayed completions
    /// record their endings, but the final release alone deals the new work.
    /// A second Pause can hold an earlier marker, so this is a count, not a flag.
    pause_releases_pending: usize,
    /// A typed steer among coalesced releases must not become a continuation
    /// just because the last release was a tray answer.
    pause_release_restarts: bool,
    /// The askers of the tray answers coalesced into a Pause release (feedback
    /// #133) — carried to the release that finally deals.
    pause_release_askers: Vec<String>,
    /// Participants that have parked a question and cannot proceed until the user
    /// answers (rc3 D22). The ring skips no-one on account of this — it HALTS when
    /// it reaches one, which is what bounds the extra work at one lap. Cleared by
    /// a user message, which is the answer.
    /// rc3 **D35**: "a halt is a halt." One latch, not a set — a declared halt
    /// stops the ring where it stands, whoever declared it. Cleared by the
    /// user's next message, like the blocked-set it replaces.
    halted_pending_user: bool,
    /// Open approval gates, BY ID. While any is open the ring deals no turns.
    /// Seeded from the durable rows so a respawned ring cannot deal turns under a
    /// gate that parked before the restart.
    ///
    /// A set rather than the count it used to be (C2-2): the same gate reaches
    /// this loop twice whenever its row lands before the ring starts and its
    /// `GateOpened` arrives after, and a counter incremented twice could never be
    /// cleared by the one resolve that follows — the session then deals nothing
    /// for the life of the process. Keyed by `choice_id`, the second open is a
    /// no-op and the resolve clears it.
    open_gates: std::collections::HashSet<String>,
    /// Whether that seed FAILED, which the set itself cannot say — an empty set
    /// means "no gates are open" and an unreadable query means "I do not know",
    /// and conflating them is what let a transient error at ring start deal turns
    /// under a live gate. Cleared by the first successful re-read
    /// ([`reseed_gates_if_needed`], run before every deal while it is set).
    ///
    /// **Kept beside [`open_gates`](Self::open_gates) rather than apart from it**
    /// — the two are one concept the type system cannot express in one field, and
    /// they were documented as one paragraph while living as two separate locals.
    /// Neither is readable without the other: a caller that reads the set and not
    /// this flag is reading "no gates" from "I could not tell".
    gate_seed_failed: bool,
    /// Whether a controller's hold stands could not be read, at the ring's start
    /// or at a release: no turn is dealt until it is known. Read again by
    /// [`reseed_gates_if_needed`] with the gates, and by the loop's own clock.
    hold_unread: bool,
    /// The release that waits for that reading. The loop replays it, and until
    /// then it owns the next deal.
    unread_release: Option<HeldRelease>,
    /// A deal was refused for that reason alone; the loop makes it later.
    deal_owed: bool,
    /// The session's work is HELD for a meeting ([`SequencerCommand::WorkHold`]).
    /// Seeded at ring start from the meeting state file; an unreadable file
    /// seeds it ON (only Resume work releases a hold). Read through
    /// [`work_held`], which prefers the activity tracker's latch.
    work_hold: bool,
    /// The ring is HOLDING for a participant still orienting (D4): a step found
    /// nobody else to deal — everyone left was still orienting, or everyone
    /// dealable had already voted done. Not a halt for the user: the next
    /// [`SequencerCommand::Oriented`] steps the ring on from the anchor. Cleared
    /// by every step, so a user message that deals in the meantime ends it too.
    held_for_orienting: bool,
    /// The participant whose `Oriented` ended that hold: it takes the turn it
    /// was owed next, directly, as a RING turn (see `advance_turn`).
    oriented_next: Option<i64>,
}

impl RingState {
    fn has_live_turn(&self) -> bool {
        self.holder.as_ref().is_some_and(|p| self.completed_turn != Some((p.id, self.epoch)))
    }

    async fn observe_runtime_idle(
        &mut self,
        deps: &SequencerDeps,
        id: i64,
        report: crate::agents::turn_status::RuntimeIdle,
        owner: Option<&Arc<crate::agents::incarnation::Incarnation>>,
    ) -> bool {
        report.confirm();
        let epoch = report.epoch;
        let why = match self.discarded {
            Some((waiting, carried)) if waiting == epoch => {
                format!("receiving a completion for turn {carried}")
            }
            _ if self.stalled == Some(epoch) => {
                "the stall watchdog found the turn still open".into()
            }
            // This report followed all results on the same provider stream.
            // The holder check below also covers a missing result without
            // waiting for the UI health to cross the stall threshold.
            _ => "the runtime ended without a matching completion".into(),
        };
        let retired = self.recover_idle_holder(deps, id, epoch, why).await;
        if retired {
            if let Some(owner) = owner { owner.end_command_epoch(epoch); }
        }
        retired
    }

    async fn check_stalled(&mut self, deps: &SequencerDeps, slug: &str, epoch: u64) -> bool {
        let Some(holder) = self
            .holder
            .as_ref()
            .filter(|p| p.slug == slug && self.epoch == epoch)
        else {
            return false;
        };
        let id = holder.id;
        self.stalled = Some(epoch);
        if self
            .recover_idle_holder(
                deps,
                id,
                epoch,
                "the stall watchdog found the turn still open".into(),
            )
            .await
        {
            return true;
        }
        if let Some(input) = deps.inputs.get(&id) {
            input.request_idle(epoch);
        }
        false
    }

    async fn recover_idle_holder(
        &mut self,
        deps: &SequencerDeps,
        id: i64,
        epoch: u64,
        why: String,
    ) -> bool {
        let Some(holder) = self.holder.as_ref().filter(|p| p.id == id) else {
            return false;
        };
        if self.epoch != epoch
            || !self.has_live_turn()
            || !deps
                .inputs
                .get(&id)
                .is_some_and(|input| input.retire_if_idle(epoch))
        {
            return false;
        }

        let slug = holder.slug.clone();
        self.completed_turn = Some((id, epoch));
        self.discarded = None;
        self.stalled = None;
        if let Some(activity) = &deps.activity {
            activity.clear_busy_for_epoch(&slug, Some(epoch));
        }
        halt(deps, &mut self.holder, &mut self.epoch).await;
        warn!(session = %deps.session_id, %slug, epoch, %why, "sequencer: released a confirmed idle holder");
        let reason =
            format!("{slug}'s runtime reported idle. The ring released turn {epoch} after {why}.");
        let notice = crate::core::post_system_notice(
            &deps.storage,
            deps.bridge.as_deref(),
            &deps.session_id,
            MessageKind::SystemNotice,
            &reason,
            None,
        )
        .await;
        if let Some(bridge) = &deps.bridge {
            bridge.notify_ring_recovered(
                &deps.session_id,
                &slug,
                notice.map(|m| m.message_id()),
                reason,
            );
        }
        // The staged response was waiting for exactly this boundary. A roster
        // reservation or Pause retains it until its usual release.
        if self.boundary.is_none()
            && !self.paused
            && self.pending_answer.is_none()
            && self.unread_release.is_none()
            && self.pause_releases_pending == 0
            && !deps.activity.as_ref().is_some_and(|a| a.is_paused())
        {
            deliver_staged_if_pending(deps, &mut self.staged_pending).await;
        }
        true
    }

    /// Hold a release back for the halted holder's completion (round 10, B1).
    /// A second release in the window merges its mentions into the first — one
    /// restart drains every row.
    fn stash_release(&mut self, mentions: Vec<i64>, restarts_rotation: bool, askers: Vec<String>) {
        // Two held releases fold into one replay: mentions queue behind
        // each other as they would across two turns, and ONE of them
        // being a typed message (a reset) makes the fold a reset — the
        // stronger semantic wins, so a user's steer is never downgraded
        // to a continuation by a tray answer sharing the stash.
        HeldRelease::fold_into(&mut self.stashed_release, mentions, restarts_rotation, askers);
    }

    /// Hold a release that arrived during boot (feedback #10). Folds exactly
    /// like [`Self::stash_release`] — mentions queue behind each other and a
    /// reset wins — but into `boot_release`, which no timer watches.
    fn hold_for_boot(&mut self, mentions: Vec<i64>, restarts_rotation: bool, askers: Vec<String>) {
        HeldRelease::fold_into(&mut self.boot_release, mentions, restarts_rotation, askers);
    }

    /// The held release, once nothing is winding down any more; `None` when
    /// there is nothing to replay or a completion is still owed.
    fn take_stashed_release(&mut self) -> Option<HeldRelease> {
        if self.winding_down.is_some() {
            return None;
        }
        if !self.has_live_turn() {
            if let Some(mut held) = self.pending_answer.take() {
                if let Some(later) = self.stashed_release.take() {
                    held.fold(later.mentions, later.restarts, later.askers);
                }
                return Some(held);
            }
        }
        self.stashed_release.take()
    }

    /// Apply a `TurnComplete` (`SequencerCommand::TurnComplete`).
    ///
    /// Step 3 of R6, and the arm the decomposition was FOR: the largest of the
    /// ten, touching eight of the thirteen ring fields. As a free function it
    /// would have needed roughly ten `&mut` parameters — the shape that put
    /// eleven on `advance_turn` — which is why the struct had to come first and
    /// why the recorded plan forbade extracting an arm before it. It takes
    /// `&mut self` and the completion's own payload, and nothing else that is
    /// not a dependency.
    ///
    /// Lifted VERBATIM. `state.` became `self.`, and `&deps` / `&mut rx` became
    /// the borrows the caller hands over; no line of reasoning, ordering or
    /// control flow was touched. The comments below are the module's own, in
    /// their original words — they are why this arm is the length it is.
    async fn on_turn_complete(
        &mut self,
        deps: &SequencerDeps,
        rx: &mut mpsc::Receiver<SequencerCommand>,
        participant_id: i64,
        completed: u64,
        ending: TurnEnding,
    ) {
            // **The halted holder has finished** (round 10, B1): whatever this
            // completion names, the process behind `participant_id` is idle
            // now, so a release held back for it can be dealt. Replayed AFTER
            // this completion is handled (below), by the caller — see
            // `take_stashed_release`.
            // Its pump cleared the turn's busy mark before sending this. An
            // answer kept for the live holder may have been read here after
            // that clear and marked the ended turn again, with nobody left to
            // clear it: the session read a turn in flight at rest (#239).
            if let (Some(activity), Some((_, slug, epoch))) =
                (&deps.activity, self.remarked.take_if(|(id, _, epoch)| *id == participant_id && *epoch == completed))
            {
                activity.clear_busy_for_epoch(&slug, Some(epoch));
            }
            if self.winding_down == Some(participant_id) {
                debug!(
                    session = %deps.session_id,
                    participant_id,
                    held_release = self.stashed_release.is_some(),
                    "sequencer: the halted holder's completion arrived; the ring may deal again"
                );
                self.winding_down = None;
            }
            // The completion has to name the turn in flight: the same
            // participant AND the same turn.
            //
            // **The two halves are not symmetric.** The epoch is what
            // separates two turns — see the variant doc for the case that
            // `participant_id` alone lets through, and
            // `a_completion_from_a_turn_the_user_restarted_is_discarded`,
            // which fails without it. There is no mirror case: an epoch
            // names exactly one turn and a turn has exactly one holder, so
            // for a sender that returns the epoch it was handed the identity
            // compare is redundant — mutating it to `true` leaves the whole
            // suite green, and no test here pins it.
            //
            // It stays as defence against a MALFORMED sender: one that
            // echoes a live epoch back under the wrong participant id (a
            // crossed round trip, a copied field). Nothing in this file mints
            // the epochs senders will carry, so "well-formed" is an
            // assumption about code that is not written yet, and this is the
            // cheap half of the guard to keep.
            let live = completed == self.epoch
                && self.holder.as_ref().is_some_and(|h| h.id == participant_id);
            // A DISCARDED completion was silent, which made a stalled ring
            // indistinguishable from an idle one from the outside: the cycle
            // simply stops and nothing anywhere says why. Discarding is
            // usually correct (a superseded turn, a restarted cycle), so this
            // is `debug` rather than a warning — but it must be SAYABLE, or
            // the only way to diagnose a ring that stopped is to infer it
            // from delivery rows after the fact.
            if !live {
                if self.has_live_turn() && self.holder.as_ref().is_some_and(|h| h.id == participant_id) {
                    self.discarded = Some((self.epoch, completed));
                    if self.recover_idle_holder(deps, participant_id, self.epoch,
                        format!("receiving a completion for turn {completed}")).await { return; }
                }
                // `carried_epoch = 0` is "no epoch at all" (the field's unset
                // default), not merely a very stale one — a self-woken
                // background continuation is the usual source. Named in the
                // log so the two failure shapes stop reading identically
                // (Batch 9 T17, dissect #26).
                debug!(
                    session = %deps.session_id,
                    participant_id,
                    carried_epoch = completed,
                    no_epoch = completed == 0,
                    live_epoch = self.epoch,
                    holder = ?self.holder.as_ref().map(|h| h.id),
                    "sequencer: completion discarded — the ring did NOT step"
                );
            }
            if live {
                self.completed_turn = Some((participant_id, completed));
                // A substantive turn is what makes a lap worth dealing
                // (rc3 D27). Recorded before the consensus check so a turn
                // that BOTH speaks and halts still counts as speech.
                // Only a lap of NOTHING BUT passes yields (rc3 D27). A
                // `Done` is a participant saying it is finished — that is
                // information, and the consensus tally is what acts on it.
                // Treating "no substantive output" as the trigger would also
                // catch a converging session and pre-empt the arrival the
                // tally exists to reach.
                if !matches!(ending, TurnEnding::Passed) {
                    self.spoke_this_lap = true;
                    self.passed_this_lap.remove(&participant_id);
                } else {
                    self.passed_this_lap.insert(participant_id);
                }
                if let Some(bridge) = &deps.bridge {
                    bridge.watch_turn_ended(&deps.session_id, participant_id, ending);
                }
                if self.pause_releases_pending != 0 || self.pending_answer.is_some() || self.unread_release.is_some() {
                    record_turn_ending(deps, participant_id, ending).await;
                    // The old turn finished; duplicate completions and joins
                    // must not act on it while the release is still replaying.
                    if self.boundary.is_none() {
                        self.holder = None;
                    }
                    deps.storage.set_current_turn(&deps.session_id, None).await;
                    debug!(
                        session = %deps.session_id,
                        participant_id,
                        completed,
                        "sequencer: recorded held completion; the pending user release owns the next deal"
                    );
                    return;
                }
                // The vote is recorded and consensus asked BEFORE the ring
                // is stepped: arriving means waking nobody, so a step taken
                // first would have to be taken back. Both are inside the
                // guard, because a superseded turn's vote is an opinion
                // about a turn that no longer exists — counting it would
                // let a discarded completion do the one thing discarding it
                // was meant to prevent.
                if halted_on_consensus(deps, &mut self.holder, &mut self.epoch, participant_id, ending)
                    .await
                {
                    // Consensus is a stop, and every stop is a HALT
                    // (2026-08-15): fill the slot so the arrival has a
                    // banner even before any close-ask lands in the tray.
                    if let Some(bridge) = deps.bridge.as_ref() {
                        bridge
                            .declare_host_halt(&deps.session_id, CONSENSUS_HALT.to_string())
                            .await;
                    }
                    // The cycle just yielded on consensus with a staged
                    // response pending: deliver it now — it is the
                    // user's queued next message, and a yielded ring is
                    // exactly the boundary it was waiting for.
                    deliver_staged_if_pending(deps, &mut self.staged_pending).await;
                } else {
                    // Spin is a property of SUBSTANTIVE output. A `done`
                    // vote is a participant saying it has nothing left to
                    // add — the cycle converging rather than failing to —
                    // and judging that as repetition would halt on exactly
                    // the ending the consensus tally exists to reach. The
                    // read is skipped with it, so prose from a done-voting
                    // turn folds into the next substantive comparison
                    // instead of being dropped.
                    //
                    // **A pass is skipped for the same reason, and the
                    // false positive it avoids is the sharper one.** A pass
                    // is the sanctioned way to stay quiet, so its rows are
                    // near-identical BY DESIGN — the one shape the Jaccard
                    // test cannot tell from a participant that is stuck. A
                    // reviewer passing while an executor works productively
                    // would trip the streak within three rounds and halt a
                    // healthy cycle, which is the "punishes long-but-
                    // productive work as a false positive" the design names
                    // when it rejects a round cap as the wrong instrument.
                    // `a_participant_that_passes_every_round_never_trips_spin_detection`
                    // is that case.
                    if ending.is_substantive()
                        && spinning(deps, &mut self.spin, participant_id).await
                    {
                        // The router BROKE THE VOLLEY and unlocked input. In
                        // a ring that is a halt — the same yield the parked
                        // question takes: stop handing out turns and let the
                        // user back in. Nothing is suppressed, which is the
                        // whole difference from the path this replaces: the
                        // message that tripped it is already a row, visible,
                        // and stays that way.
                        //
                        // **Structurally identical to the parked-question
                        // halt**, which is what keeps mutation M7 alive: this
                        // leaves no holder, so no later completion can be
                        // `live`, so `advance_turn(reset = false)` stays
                        // unreachable with a `None` holder. Re-measured after
                        // this landed — see the note in `advance_turn`.
                        //
                        // `warn` rather than a `system_notice` row: the
                        // notice lane already carries five host injections
                        // and is sized for one line (task 16). The
                        // on-screen reason rides the HALT SLOT instead —
                        // declared just below via the bridge, closing the
                        // "halted cycle with no on-screen reason" gap this
                        // comment used to end on.
                        let streak = self.spin.get(&participant_id).map_or(0, |s| s.streak);
                        halt(deps, &mut self.holder, &mut self.epoch).await;
                        warn!(
                            session = %deps.session_id,
                            participant_id,
                            streak,
                            "sequencer: participant repeating itself across rounds; cycle halted"
                        );
                        // The halted cycle gets an ON-SCREEN reason (the
                        // gap the comment above used to end on). Same
                        // route as the provider-limit and error-streak
                        // halts: the session's halt slot + the banner,
                        // via `mark_awaiting_user_for` — the HOST-declared
                        // halt, which also latches the ring and, through
                        // `HaltAcked`, interrupts the spinning
                        // participant's generation at once if one is in
                        // flight (round 8: the agent's own halt tool waits
                        // for its result; a host halt has none to wait
                        // for). s-f6a441ff sat "just quiet" for exactly this.
                        if let Some(bridge) = deps.bridge.as_ref() {
                            let slug = deps
                                .storage
                                .participant_by_id(participant_id)
                                .await
                                .ok()
                                .flatten()
                                .map(|p| p.slug)
                                .unwrap_or_else(|| format!("participant {participant_id}"));
                            let _ = bridge
                                .mark_awaiting_user_for(
                                    deps.session_id.to_string(),
                                    slug.clone(),
                                    format!(
                                        "⚠ {slug} is repeating itself across rounds \
                                         (streak {streak}) — the cycle halted so you \
                                         can steer. Its last messages were near-\
                                         identical; send a message to redirect, or \
                                         close the session if the task is done."
                                    ),
                                )
                                .await;
                        }
                        // A stage pending at a spin halt delivers (round 12):
                        // the staged send is the user's message, which is
                        // also what breaks the spin.
                        deliver_staged_if_pending(deps, &mut self.staged_pending).await;
                    } else if self.staged_pending.queued {
                        // The boundary the Stage toggle was waiting for:
                        // PARK instead of dealing (the same yield a halt
                        // takes) and hand delivery to the app layer. The
                        // delivery arrives as an ordinary UserMessage
                        // milliseconds later and deals to the front — so
                        // the staged send lands between turns, exactly
                        // like a typed one, and no holder's work is ever
                        // superseded by it.
                        halt(deps, &mut self.holder, &mut self.epoch).await;
                        debug!(
                            session = %deps.session_id,
                            "sequencer: staged response pending at the boundary; \
                             parking and handing delivery to the app"
                        );
                        deliver_staged_if_pending(deps, &mut self.staged_pending).await;
                    } else {
                        self.reseed_gates_if_needed(deps)
                            .await;
                        advance_turn(
                            deps,
                            rx,
                            self,
                            false,
                            false,
                        )
                        .await;
                    }
                }
            }
            // (The discard itself is logged once, above — `!live` — with the
            // carried and live epochs; a second line here said the same thing.)
    }
}

/// Run the turn sequencer for one session.
///
/// Returns when `rx` closes — i.e. when the last sender is dropped, which is
/// session end. That is the same exit the deleted `run_router` had, and it is
/// how router-inventory behaviour #20 survives the handover: a session teardown
/// must end the task, not leave it holding a session's state alive.
///
/// #20's other half — `RouterControl::drop` aborting the task outright — has no
/// counterpart here yet, because nothing holds a sequencer handle to drop. It
/// belongs with the control struct that wires this into a session.
/// The ring is paused and the Pause's stop has settled at rest: a holder it
/// kept is a cut turn the restart carries, not work in flight (#221, #232).
fn paused_at_rest(state: &RingState, deps: &SequencerDeps) -> bool {
    state.paused
        && deps.activity.as_ref().is_some_and(|a| {
            a.is_paused() && a.pause_detail() == Some(crate::core::activity::PAUSE_AT_REST)
        })
}

pub async fn run_sequencer(mut deps: SequencerDeps, mut rx: mpsc::Receiver<SequencerCommand>) {
    debug!(session = %deps.session_id, "sequencer: started");
    // The gate latch and its did-the-seed-fail flag are built TOGETHER, as one
    // value, because neither is readable without the other — see
    // [`RingState::gate_seed_failed`]. Constructing the struct once rather than
    // `Default` + field assignment is also what keeps
    // `clippy::field_reassign_with_default` quiet without an `#[allow]`.
    let mut gate_seed_failed = false;
    let open_gates: std::collections::HashSet<String> = match deps
        .storage
        .pending_gate_ids(&deps.session_id)
        .await
    {
        Ok(ids) => ids.into_iter().collect(),
        // **Fail-open, and said so.** An empty set here means the ring deals
        // turns under a gate that is live in storage — the third instance of
        // this shape in the gate path, and the one that stays, because the
        // alternative is worse: a set cannot express "unknown", so failing
        // closed would hold a session that may have no gates at all, with
        // nothing for the user to answer to release it.
        //
        // What makes it survivable is that the same storage feeds the first
        // deal: `unread_for_participant` failing is `Dealt::CannotComplete`,
        // which unwinds the turn and declares the halt with the error in it. So
        // a session whose storage is broken stops loudly on its first turn
        // rather than running blind — this is the fallback for a hiccup, not a
        // silent policy.
        Err(e) => {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: the gate latch could not be seeded; retrying before the \
                 first deal rather than assuming no gates are open"
            );
            gate_seed_failed = true;
            std::collections::HashSet::new()
        }
    };
    // A controller's hold outlives the ring: placed on a dormant session, or on
    // the runtime before this one, it keeps this one at rest too.
    let hold = controllers_hold_stands(&deps).await;
    if let Err(e) = &hold {
        warn!(session = %deps.session_id, error = %e, "sequencer: whether a controller holds the session could not be read; no turn is dealt before it is");
    }
    let mut state = RingState {
        open_gates,
        gate_seed_failed,
        halted_pending_user: matches!(hold, Ok(true)),
        hold_unread: hold.is_err(),
        boot_hold: deps.boots,
        ..Default::default()
    };
    if let Some(dir) = deps.data_dir.as_ref() {
        let seed = crate::meeting::store::hold_seed(dir, &deps.session_id);
        if let crate::meeting::store::HoldSeed::Unreadable(why) = &seed {
            warn!(
                session = %deps.session_id,
                %why,
                "sequencer: the meeting state could not be read; work starts HELD until Resume work"
            );
        }
        state.work_hold = seed.held();
    }
    if !state.open_gates.is_empty() {
        tracing::info!(
            session = %deps.session_id,
            open_gates = state.open_gates.len(),
            "sequencer: started with approval gate(s) already pending; dealing no turns until they resolve"
        );
    }
    // The wind-down grace's deadline (round 11): `Some` only while a held
    // release is being timed — armed at the first bounded read after the
    // stash, cleared by a pause (either reading) or by the stash leaving.
    let mut grace_deadline: Option<tokio::time::Instant> = None;
    loop {
        if let (Some(token), Some(bridge)) = (state.halt_handoff.take(), deps.bridge.as_ref()) {
            bridge.end_halt_handoff(&deps.session_id, token);
        }
        poll_roster_boundary(&deps, &mut state).await;
        // **The one place this loop waits with a clock** (round 10, B1): while a
        // release is held for a halted holder's completion, `recv` is bounded by
        // `HALT_WIND_DOWN_GRACE`. The completion is expected in milliseconds
        // (the D35 interrupt fires on the halt's own ack; the live traces show
        // ~21 ms), but a process that never completes and never dies would
        // otherwise hold the user's answer forever. **Past the grace the release
        // is dealt anyway** — that IS the pre-round-10 behaviour, and when the
        // holder genuinely is still generating it reproduces the fold-in this
        // deferral exists to avoid, deliberately: a bounded wedge is the lesser
        // harm, and the `warn!` below is the record that the trade was taken,
        // not a bug to fix. **Not while paused** (EYES, finding fd8cf6f3): the
        // expiry arm below runs `release_ring` outside the read-loop pause gate;
        // `advance_turn`'s pause backstop would refuse the deal, but the stash
        // would already be consumed — nothing dealt, nothing held, and Resume
        // would drain an empty queue. So the clock does not run under a pause;
        // it re-arms the moment the pause lifts, and the release stays held.
        // **Both pause readings** (round 11): the ring's own flag AND the
        // tracker's latch, for the reason `advance_turn`'s backstop reads the
        // latter — `notify_ring_pause` is a droppable `try_send`, and
        // `cancel_session_turn` sets the latch before it notifies — so a pause
        // the ring never heard about could not expire the stash either.
        // **A deadline, not an idle timeout** (round 11): armed once from the
        // stash and read with `timeout_at`, so a command that arrives in the
        // window — a gate resolve, another completion, a join — does not
        // re-arm the full grace; cleared while paused and re-armed in full
        // when the pause lifts.
        let tracker_paused = deps.activity.as_ref().is_some_and(|a| a.is_paused());
        let settled = state.boundary.is_none() && !state.paused && !tracker_paused
            && state.pause_releases_pending == 0 && state.winding_down.is_none() && !state.boot_hold;
        // Not ahead of what the ring was already told: a stop, a Pause or a halt
        // that waits in the channel is read first.
        if settled && !state.hold_unread && state.deferred.is_empty() && rx.is_empty() && !rx.is_closed() {
            if let Some(held) = state.unread_release.take() {
                debug!(session = %deps.session_id, "sequencer: no hold is unread any more; replaying the release that waited");
                replay_held_release(&deps, &mut rx, &mut state, held).await;
                continue;
            }
            if state.deal_owed && state.holder.is_none() && !state.staged_pending.delivering() {
                state.deal_owed = false;
                advance_turn(&deps, &mut rx, &mut state, false, false).await;
                continue;
            }
        }
        let bounded = state.boundary.is_none()
            && state.stashed_release.is_some() && !state.paused && !tracker_paused;
        if !bounded {
            grace_deadline = None;
        }
        let cmd = match state.deferred.pop_front() {
            Some(cmd) => cmd,
            #[allow(clippy::blocks_in_conditions)]
            None => match {
                if bounded {
                    // Armed HERE, on a bounded read only (EYES, e4daf94f):
                    // arming it on every iteration set a deadline at the top
                    // of an UNBOUNDED read — the one that then blocks for as
                    // long as the session is idle — so the first bounded read
                    // after a stash created minutes later found it already
                    // expired and dealt the release on the spot: the round-10
                    // fold-in restored, and every existing test green because
                    // its commands are milliseconds apart.
                    let deadline = *grace_deadline
                        .get_or_insert_with(|| tokio::time::Instant::now() + HALT_WIND_DOWN_GRACE);
                    tokio::time::timeout_at(deadline, rx.recv())
                        .await
                        .map_err(|_| ())
                } else if state.boundary.as_ref().is_some_and(|b| !b.abandoned && !b.replaying) {
                    // Observe cancellation/atomic-tool exit even without a new
                    // command. This timer never licenses a live turn's retirement.
                    match tokio::time::timeout(std::time::Duration::from_millis(25), rx.recv()).await {
                        Ok(command) => Ok(command),
                        Err(_) => continue,
                    }
                } else if state.hold_unread && settled {
                    match tokio::time::timeout(HOLD_READ_AGAIN, rx.recv()).await {
                        Ok(command) => Ok(command),
                        Err(_) => {
                            state.reseed_gates_if_needed(&deps).await;
                            continue;
                        }
                    }
                } else {
                    Ok(rx.recv().await)
                }
            } {
                Err(()) => {
                    grace_deadline = None;
                    // The clock was armed BEFORE this pause landed on the
                    // tracker (a pause the ring is never told about arrives
                    // between two reads): expiring now would consume the stash
                    // into a deal the pause backstop refuses. Hold; the next
                    // read sees the latch and stops timing.
                    if state.paused || deps.activity.as_ref().is_some_and(|a| a.is_paused()) {
                        continue;
                    }
                    warn!(
                        session = %deps.session_id,
                        winding_down = ?state.winding_down,
                        "sequencer: the halted holder's completion did not arrive within the \
                         grace; dealing the held release anyway"
                    );
                    state.winding_down = None;
                    if let Some(held) = state.take_stashed_release() {
                        replay_held_release(&deps, &mut rx, &mut state, held).await;
                    }
                    continue;
                }
                Ok(cmd) => match cmd {
                // **The steer releases the pause, and it is the release the rest
                // of the app already ships.** `state`'s user-message path calls
                // `set_paused(false)` with the comment "a user message is the
                // steer"; `ActivityTracker::set_paused` documents the latch as
                // cleared by "Resume, a user Send (steer), or a supersede"; and
                // `AppState::resume_session` — the Paused bar's Resume button —
                // IS a broadcast of `RESUME_NOTICE`, so on today's wiring the
                // button arrives here as a `UserMessage` and nothing mints
                // `Resume` at all. Holding this command would make the pause
                // unreleasable by the only affordance the UI offers. The role
                // prompts also promise the agents that a hold keeps the session
                // halted until the next user message; holding it would make that false.
                //
                // **At READ time, not at dispatch time** — the same rule the
                // drain's pause deferral follows. A `UserMessage` reaching this
                // loop off the DEFERRED queue was read earlier and must not
                // release a pause that arrived after it: it falls through to the
                // gate below and is held like anything else.
                Some(SequencerCommand::UserMessage { mentions, restarts_rotation, answers_for }) if state.paused => {
                    state.paused = false;
                    // The steer takes its place at the END of the held queue, so
                    // everything the pause caught ahead of it — a park, a
                    // completion, a join — is applied first and in arrival order.
                    // Dropping the queue instead would under-halt (a held park
                    // would never take effect), and applying the message first
                    // would restart a cycle the park is about to stop.
                    //
                    // Preserve the message's routing in an explicit boundary.
                    // Without it the held completion deals these same rows
                    // before the message does, creating two concurrent turns.
                    state.pause_releases_pending += 1;
                    state.held.push_back(SequencerCommand::PauseReleased {
                        mentions,
                        restarts_rotation,
                        answers_for,
                    });
                    let replayed = release_held(&mut state.held, &mut state.deferred);
                    debug!(
                        session = %deps.session_id,
                        replayed,
                        "sequencer: a user message released the pause"
                    );
                    continue;
                }
                Some(cmd) => cmd,
                None => break,
                },
            },
        };
        // **The pause gate: while paused, nothing that could wake a participant
        // is acted on, and nothing is thrown away either.** Both halves are the
        // point. Discarding would lose a completion's work — the state the
        // module doc's "a pause is not a halt" section exists to keep — and
        // acting would hand out the turn the pause is there to withhold.
        //
        // `Resume` is the exemption because it is the release; `Pause` because
        // holding it would make the latch a counter (see the variant doc); a
        // freshly-read `UserMessage` because it is the release the app already
        // ships, and it is exempted above rather than here so a deferred one is
        // not mistaken for a fresh arrival. Every other command waits, including
        // `ParticipantJoined`: its map insert is harmless on its own, but it is
        // followed by a DELIVERY, and splitting the two would reorder a join
        // against a completion that arrived behind it. Nothing reads `inputs`
        // while paused, so waiting costs nothing.
        if let SequencerCommand::SessionEnded(reply) = cmd {
            let _ = reply.send(());
            break;
        }
        let (incarnation, cmd) = match cmd {
            SequencerCommand::FromIncarnation { incarnation, command } => (Some(incarnation), *command),
            command => (None, command),
        };
        // Ring dispatch completes before a reservation can acknowledge. The
        // lifecycle owner retires only AFTER that acknowledgement; no recursive
        // read lease here (advance may acquire a queued summons' lease).
        if incarnation.as_ref().is_some_and(|i| !i.is_active()) { continue; }
        if let SequencerCommand::StageDeliveryFinished(done) = cmd {
            done.store(true, std::sync::atomic::Ordering::Release);
            continue;
        }
        // The user spoke, answered or resumed: a halt a watch released before
        // that is not put back (`restore_released_halt`).
        if let (SequencerCommand::UserMessage { .. } | SequencerCommand::PauseReleased { .. }, Some(bridge)) = (&cmd, &deps.bridge) {
            bridge.forget_released_halt(&deps.session_id);
        }
        #[cfg(unix)]
        if let SequencerCommand::RestartWake {participant_id,notice,halt,asker} = cmd {
            // The persistent receipt worker retries. Never enqueue multiple
            // summons behind Pause, boot, an occupied turn or a different halt,
            // nor ahead of a staged response that owns this boundary: its turn
            // carries the notice, as a watch wake's does.
            if state.paused || state.boot_hold || state.has_live_turn() || state.winding_down.is_some()
                || state.boundary.is_some() || state.pause_releases_pending!=0 || work_held(&deps,&state)
                || state.staged_pending.delivering()
                || deps.activity.as_ref().is_some_and(|a|a.holds_wakes())
                || deps.bridge.as_ref().is_some_and(|b|b.restart_barrier.deals_parked()) {continue;}
            state.reseed_gates_if_needed(&deps).await;
            if !state.open_gates.is_empty() || !matches!(deps.storage.pending_gate_ids(&deps.session_id).await,Ok(gates) if gates.is_empty())
                || !matches!(deps.storage.participant_by_id(participant_id).await,Ok(Some(p)) if p.enabled && p.session_id==deps.session_id.as_ref())
                || crate::restart::wake::received(&deps.storage,participant_id,notice).await.unwrap_or(true) {continue;}
            // From here to the deal the session is in a halt handoff, so a
            // watch cannot write its notice into the restart's turn (EYES
            // `06e0b236`); the next iteration's top ends it.
            if let Some(bridge)=&deps.bridge { state.halt_handoff=Some(bridge.begin_halt_handoff(&deps.session_id)); }
            match deps.storage.session_halt_owner(&deps.session_id).await {
                Ok(Some((Some(current),by))) if halt.as_ref()==Some(&(current.clone(),by.clone())) => {
                    let cleared = match &asker {
                        Some((session,slug)) => deps.storage.clear_session_halt_for(&deps.session_id,&current,&by,(session,slug)).await,
                        None => deps.storage.clear_session_halt_if_owned(&deps.session_id,&current,&by).await,
                    };
                    if !cleared.unwrap_or(false) {continue;}
                    if !matches!(deps.storage.session_halt(&deps.session_id).await,Ok(None)) {continue;}
                    state.halted_pending_user=false;
                    if let Some(bridge)=&deps.bridge {
                        bridge.notify_halts_cleared(deps.session_id.to_string());
                        bridge.clear_session_awaiting(&deps.session_id).await;
                        #[cfg(test)]
                        halt_clear_pause::hit(bridge, &deps.session_id).await;
                    }
                }
                Ok(None) if !state.halted_pending_user=>(),
                _=>continue,
            }
            if !state.summons.queue.iter().any(|s|s.participant_id==participant_id) {
                state.summons.queue.push_back(QueuedSummon{participant_id,incarnation:None,guard:None});
            }
            advance_turn(&deps,&mut rx,&mut state,false,false).await;
            continue;
        }
        let cmd = if let SequencerCommand::HaltWake { halt_id, wake_at, agent, reply } = cmd {
            match halt_wake(&deps, &mut state, halt_id.as_deref(), &wake_at, &agent).await {
                // Dealt below as the user message with a summons the bridge
                // used to send — every hold that path knows still applies.
                Ok(mentions) => {
                    let _ = reply.send(crate::signaling::HaltWakeOutcome::Released);
                    SequencerCommand::UserMessage { mentions, restarts_rotation: true, answers_for: Vec::new() }
                }
                Err(outcome) => {
                    let _ = reply.send(outcome);
                    continue;
                }
            }
        } else {
            cmd
        };
        if let SequencerCommand::Hold(hold) = cmd {
            // A caller that stopped waiting was told to read the session: no
            // hold lands after that.
            if !hold.reply.is_closed() {
                let held = hold_session(&deps, &mut state, &hold.claim, &hold.reason).await;
                let _ = hold.reply.send(held);
            }
            continue;
        }
        if let SequencerCommand::RestartDrain(ack) = cmd {
            // A staged response handed to the app is in flight until its
            // release returns, before its worker holds an admission.
            // A Pause keeps its holder; once its stop has settled at rest the
            // cut turn is carried across the restart, not in flight (#221,
            // #232) — the rule of the quiet check's `held_turn_is_carried`,
            // whose `unstored_pauses` the last look reads right after.
            let busy=(state.holder.is_some() && !paused_at_rest(&state, &deps)) || state.winding_down.is_some() || state.boundary.is_some() ||
                state.boot_hold || state.restart_pending.is_some() || !state.deferred.is_empty() ||
                state.staged_pending.delivering();
            let _=ack.send(busy);
            continue;
        }
        if let SequencerCommand::RosterBoundary(command) = cmd {
            handle_roster_boundary(&mut deps, &mut rx, &mut state, command).await;
            continue;
        }
        // A mutation hold is independent of Pause. Process only the signals
        // that can prove the old generation ended; retain work in wire order.
        let mut boundary_completion = false;
        if state.boundary.as_ref().is_some_and(|b| !b.replaying) {
            match cmd {
                SequencerCommand::Pause => { state.paused = true; continue; }
                SequencerCommand::Resume => {
                    state.paused = false;
                    release_held(&mut state.held, &mut state.deferred);
                    continue;
                }
                SequencerCommand::TurnComplete { .. } | SequencerCommand::RuntimeIdle { .. }
                | SequencerCommand::CheckStalled { .. } | SequencerCommand::BootEnded => {
                    boundary_completion = true;
                }
                SequencerCommand::HaltDeclared { participant_id } => {
                    // Observe wind-down now, and replay the stop in order so
                    // an earlier queued steer cannot clear a later halt.
                    state.boundary.as_mut().unwrap().queued.push_back(
                        SequencerCommand::HaltDeclared { participant_id });
                    boundary_completion = true;
                }
                SequencerCommand::GateOpened { ref choice_id } => {
                    state.boundary.as_mut().unwrap().queued.push_back(
                        SequencerCommand::GateOpened { choice_id: choice_id.clone() });
                    boundary_completion = true;
                }
                SequencerCommand::PauseReleased { mentions, restarts_rotation, answers_for } => {
                    state.pause_releases_pending = state.pause_releases_pending.saturating_sub(1);
                    state.boundary.as_mut().unwrap().queued.push_back(
                        SequencerCommand::UserMessage { mentions, restarts_rotation, answers_for });
                    continue;
                }
                command => {
                    state.boundary.as_mut().unwrap().queued.push_back(command.retaining_incarnation(incarnation.as_ref()));
                    continue;
                }
            }
        }
        // A `RestartOpen` under Pause opens a restart-parked deal or nothing:
        // with none parked it is dropped, and one is held at most, so a
        // restart that retries its handover does not pile them up (#232).
        if state.paused && !boundary_completion && matches!(cmd, SequencerCommand::RestartOpen)
            && (state.restart_pending.is_none() || state.held.iter().any(|c| matches!(c, SequencerCommand::RestartOpen)))
        {
            continue;
        }
        if state.paused && !boundary_completion
            && !matches!(cmd, SequencerCommand::Pause | SequencerCommand::Resume | SequencerCommand::HostWake { .. }) {
            debug!(
                session = %deps.session_id,
                held = state.held.len() + 1,
                "sequencer: the cycle is paused; holding this command for the resume"
            );
            state.held.push_back(cmd.retaining_incarnation(incarnation.as_ref()));
            continue;
        }
        if matches!(cmd, SequencerCommand::PauseReleased { .. }) {
            state.pause_releases_pending = state.pause_releases_pending.saturating_sub(1);
        }
        match cmd {
            SequencerCommand::StageDeliveryFinished(_) | SequencerCommand::SessionEnded(_) => unreachable!("handled before holds"),
            SequencerCommand::RestartDrain(_) => unreachable!("handled before holds"),
            #[cfg(unix)]
            SequencerCommand::RestartWake {..} => unreachable!("handled before holds"),
            SequencerCommand::HaltWake { .. } | SequencerCommand::Hold(_) => unreachable!("handled before holds"),
            SequencerCommand::RestartOpen => {
                if let Some((user, reset)) = state.restart_pending.take() {
                    advance_turn(&deps, &mut rx, &mut state, user, reset).await;
                }
            }
            SequencerCommand::FromIncarnation { .. } => unreachable!("nested incarnation envelope"),
            SequencerCommand::RosterBoundary(_) => unreachable!("handled above the pause gate"),
            SequencerCommand::TurnComplete { participant_id, epoch, ending } => {
                state.on_turn_complete(&deps, &mut rx, participant_id, epoch, ending).await;
                replay_ready_release(&deps, &mut rx, &mut state).await;
            }
            SequencerCommand::RuntimeIdle { participant_id, report } => {
                if state.observe_runtime_idle(&deps, participant_id, report, incarnation.as_ref()).await {
                    replay_ready_release(&deps, &mut rx, &mut state).await;
                }
            }
            SequencerCommand::CheckStalled { slug, epoch } => {
                if state.check_stalled(&deps, &slug, epoch).await {
                    replay_ready_release(&deps, &mut rx, &mut state).await;
                }
            }
            SequencerCommand::UserMessage {
                mentions,
                restarts_rotation,
                answers_for,
            }
            | SequencerCommand::PauseReleased {
                mentions,
                restarts_rotation,
                answers_for,
            } => {
                if state.pause_releases_pending != 0 {
                    state.summons.queue.extend(mentions.into_iter().map(QueuedSummon::user));
                    state.pause_release_restarts |= restarts_rotation;
                    state.pause_release_askers.extend(answers_for);
                    continue;
                }
                let restarts_rotation =
                    restarts_rotation | std::mem::take(&mut state.pause_release_restarts);
                let mut answers_for = answers_for;
                answers_for.extend(std::mem::take(&mut state.pause_release_askers));
                // **A release during boot waits for boot to end** (feedback
                // #10). Every pump is still orienting, so a turn dealt now
                // reports to the readiness channel and never completes. The
                // rows are already in the channel; `BootEnded` deals them.
                if state.boot_hold {
                    debug!(
                        session = %deps.session_id,
                        "sequencer: a release arrived during boot; holding it until boot ends"
                    );
                    state.hold_for_boot(mentions, restarts_rotation, answers_for);
                    continue;
                }
                // **A release that lands while the halted holder is still
                // finishing waits for its completion** (round 10, B1) — see
                // `RingState::winding_down` for the fold-in it prevents. Held
                // here, not dropped: the rows are already in the channel, and
                // the replay drains them exactly as this arm would have.
                if let Some(pid) = state.winding_down {
                    debug!(
                        session = %deps.session_id,
                        winding_down = pid,
                        "sequencer: a release arrived while the halted holder is still finishing; \
                         holding it until that completion lands"
                    );
                    state.stash_release(mentions, restarts_rotation, answers_for);
                    continue;
                }
                if !restarts_rotation && state.has_live_turn() {
                    HeldRelease::fold_into(&mut state.pending_answer, mentions, false, answers_for);
                    // Repair a stale UI mark from the ring's actual owner;
                    // never let that stale mark license a second live deal.
                    if let (Some(activity), Some(holder)) = (&deps.activity, &state.holder) {
                        activity.mark_busy_for_epoch(&holder.slug, state.epoch);
                        state.remarked = Some((holder.id, holder.slug.clone(), state.epoch));
                    }
                    debug!(session = %deps.session_id, epoch = state.epoch,
                        "sequencer: tray answer retained for the live holder's completion");
                    continue;
                }
                release_ring(&deps, &mut rx, &mut state, mentions, restarts_rotation, answers_for).await;
            }
            SequencerCommand::HostWake { participant_id, watch_id, pending, attempt } => {
                // A held halt's release (B3.2) left its handoff for this
                // wake: the ring's now, ended at the next iteration's top —
                // after the deal below, or at once when nothing is dealt.
                if let Some(bridge) = &deps.bridge {
                    if let Some(token) = bridge.take_watch_handoff(&deps.session_id, watch_id, pending) {
                        if let Some(old) = state.halt_handoff.replace(token) {
                            bridge.end_halt_handoff(&deps.session_id, old);
                        }
                    }
                }
                // The wake as the bridge claimed it, read now: a watch removed,
                // acknowledged, disabled or re-armed since, a claim handed back
                // or already delivered, or a wake for the wrong participant,
                // deals nothing.
                let claim = match deps.storage.control_watch_by_id(watch_id).await {
                    Ok(Some(w)) if w.wake && w.participant_id == participant_id && w.pending_since == Some(pending)
                        && w.woke_for == Some(pending) && w.wake_delivered_at.is_none() => Ok(w),
                    Ok(Some(w)) if w.wake_delivered_at.is_some() && w.woke_for == Some(pending) => Err("already delivered"),
                    Ok(Some(_)) => Err("the wake is stale"),
                    Ok(None) => Err("the watch is gone"),
                    Err(_) => Err("watch read failed"),
                };
                let claim = match claim {
                    Ok(claim) => claim,
                    Err(why) => {
                        debug!(session = %deps.session_id, watch_id, pending, why, "sequencer: a watch wake was not current");
                        continue;
                    }
                };
                // The ring's own receipt: a notice already dealt to the
                // controller is a wake already delivered, whatever a lost
                // marker says (a crash between the deal and the marker). An
                // unreadable receipt, or a wake with no notice, is UNKNOWN —
                // never "not delivered": it withholds (eyes-2 `4fe7a60d`).
                let notice = match deps.storage.wake_notice_message_id(&claim, pending).await {
                    Ok(Some(notice)) => notice,
                    Ok(None) => {
                        debug!(session = %deps.session_id, watch_id, pending, "sequencer: a watch wake without its notice; withheld");
                        if let Some(bridge) = &deps.bridge {
                            bridge.watch_wake_withheld(&deps.session_id, watch_id, pending, &attempt, "no notice").await;
                        }
                        continue;
                    }
                    Err(_) => {
                        debug!(session = %deps.session_id, watch_id, pending, "sequencer: the watch wake's notice could not be read; withheld");
                        if let Some(bridge) = &deps.bridge {
                            bridge.watch_wake_withheld(&deps.session_id, watch_id, pending, &attempt, "notice lookup failed").await;
                        }
                        continue;
                    }
                };
                match deps.storage.wake_notice_delivered(participant_id, notice).await {
                    Ok(true) => {
                        debug!(session = %deps.session_id, watch_id, pending, "sequencer: the watch wake's notice was already dealt; not again");
                        if let Some(bridge) = &deps.bridge {
                            bridge.watch_wake_consumed(&deps.session_id, watch_id, pending).await;
                        }
                        continue;
                    }
                    Ok(false) => {}
                    Err(_) => {
                        debug!(session = %deps.session_id, watch_id, pending, "sequencer: the watch wake's receipt could not be read; withheld");
                        if let Some(bridge) = &deps.bridge {
                            bridge.watch_wake_withheld(&deps.session_id, watch_id, pending, &attempt, "receipt read failed").await;
                        }
                        continue;
                    }
                }
                let granted = deps.storage.controller_actor(&claim.session_id, &claim.slug).await.is_ok();
                let standing_halt = match deps.storage.session_halt(&deps.session_id).await {
                    Ok(halt) => halt.is_some(),
                    // Unknown is not "no halt": the wake waits.
                    Err(_) => true,
                };
                let withheld = if !granted {
                    Some("the controller's grant is not current")
                } else if work_held(&deps, &state) {
                    Some("work is held for a meeting")
                } else if state.paused || deps.activity.as_ref().is_some_and(|a| a.holds_wakes()) {
                    Some("paused")
                } else if state.boot_hold {
                    Some("boot")
                } else if state.winding_down.is_some() || state.has_live_turn() {
                    Some("a turn is live")
                } else if !state.open_gates.is_empty() {
                    Some("a gate is open")
                } else if state.staged_pending.delivering() {
                    Some("the staged response owns this boundary")
                } else if state.pause_releases_pending != 0 || state.boundary.is_some() {
                    Some("a release is in progress")
                } else if standing_halt {
                    Some("a halt stands")
                } else {
                    None
                };
                if let Some(why) = withheld {
                    debug!(session = %deps.session_id, watch_id, pending, why, "sequencer: a watch wake was withheld");
                    if let Some(bridge) = &deps.bridge {
                        bridge.watch_wake_withheld(&deps.session_id, watch_id, pending, &attempt, why).await;
                    }
                    continue;
                }
                debug!(session = %deps.session_id, participant_id, watch_id, pending, "sequencer: a watch wake releases the ring");
                release_ring(&deps, &mut rx, &mut state, vec![participant_id], true, Vec::new()).await;
                // Returning is not delivering: the drain may have stopped or
                // failed before the notice reached the controller. Only the
                // receipt says the wake was delivered; otherwise the claim stays
                // for a later attempt, and an unreadable receipt decides nothing.
                match deps.storage.wake_notice_delivered(participant_id, notice).await {
                    Ok(true) => {
                        if let Some(bridge) = &deps.bridge {
                            bridge.watch_wake_consumed(&deps.session_id, watch_id, pending).await;
                        }
                    }
                    Ok(false) => debug!(session = %deps.session_id, watch_id, pending, "sequencer: the watch wake's deal did not deliver the notice; the claim stays for a later attempt"),
                    Err(_) => debug!(session = %deps.session_id, watch_id, pending, "sequencer: the watch wake's receipt could not be read after the deal; the claim stays"),
                }
            }
            SequencerCommand::MessageStaged if state.boot_hold => {
                // No holder during boot, but no boundary either: every pump is
                // still orienting and a turn dealt now could never complete.
                // Held until `BootEnded` (feedback #10).
                state.staged_pending.queued = true;
                debug!(
                    session = %deps.session_id,
                    "sequencer: message staged during boot; delivers when boot ends"
                );
            }
            SequencerCommand::BootEnded => {
                state.boot_hold = false;
                // A release held during boot is dealt now — and taken out of
                // its slot HERE, so nothing is left for a later path to replay
                // (E4). A stage pending beside it stays pending and lands at
                // the next boundary, the ordinary staged semantics; with no
                // release held it is the release, delivered now.
                if let Some(held) = state.boot_release.take() {
                    debug!(
                        session = %deps.session_id,
                        "sequencer: boot ended; dealing the release held during boot"
                    );
                    replay_held_release(&deps, &mut rx, &mut state, held).await;
                } else if state.holder.is_none() {
                    // The user's stage keeps its priority: handed to the app
                    // here, its delivery is the release that deals, and the
                    // summons below pre-empts that deal rather than racing it.
                    if deliver_staged_if_pending(&deps, &mut state.staged_pending).await {
                        continue;
                    }
                    // A summons queued during boot — a controller's `send`,
                    // which arrives as one — is dealt now (feedback #138): the
                    // Summon arm holds it while `boot_hold` stands, and nothing
                    // else would serve it until the controller sent again. Only
                    // for a target the ring can actually honour: an empty or
                    // invalid queue falls through to no turn at all, D29's
                    // no-task/no-turn rule. `advance_turn`'s halt/gate/pause
                    // checks still refuse the deal and leave the entry queued.
                    if state.winding_down.is_none()
                        && has_honourable_summons(&deps, &state.summons.queue).await
                    {
                        debug!(
                            session = %deps.session_id,
                            "sequencer: boot ended; dealing the summons queued during boot"
                        );
                        state.reseed_gates_if_needed(&deps).await;
                        advance_turn(&deps, &mut rx, &mut state, false, false).await;
                    }
                }
            }
            SequencerCommand::Oriented { participant_id } => {
                debug!(
                    session = %deps.session_id,
                    participant_id,
                    held = state.held_for_orienting,
                    "sequencer: a participant finished orienting after boot ended"
                );
                // Its id is already out of the set, so every step from here on
                // includes it. A ring HOLDING for it deals it now — the turn it
                // is owed, no reset: votes cast while it was reading still
                // stand, and its own is the one missing.
                if state.held_for_orienting {
                    state.held_for_orienting = false;
                    state.oriented_next = Some(participant_id);
                    advance_turn(&deps, &mut rx, &mut state, false, false).await;
                }
            }
            SequencerCommand::MessageStaged => {
                if state.boundary.is_some() {
                    // Replay may also contain Unstaged. Let the fence observe
                    // the final intent before asking AppState to deliver it.
                    state.staged_pending.queued = true;
                } else if state.holder.is_none() && state.pause_releases_pending == 0 {
                    // No turn in flight — the ring is parked, yielded, or
                    // between deals. There is no boundary to wait for:
                    // deliver now, exactly as the Send an open box offers.
                    debug!(
                        session = %deps.session_id,
                        "sequencer: message staged with no turn in flight; delivering now"
                    );
                    state.staged_pending.queued = true;
                    deliver_staged_if_pending(&deps, &mut state.staged_pending).await;
                } else {
                    state.staged_pending.queued = true;
                    debug!(
                        session = %deps.session_id,
                        "sequencer: message staged; delivers at the next turn boundary"
                    );
                }
            }
            SequencerCommand::MessageUnstaged => {
                state.staged_pending.queued = false;
            }
            SequencerCommand::ParticipantJoined {
                participant_id,
                input,
            } => {
                let replaced = deps.inputs.insert(participant_id, input).is_some();
                debug!(
                    session = %deps.session_id,
                    participant_id,
                    replaced,
                    "sequencer: participant stdin registered"
                );
                // The turn may already be sitting on this participant, unable to
                // be delivered — that is the frozen cycle the module doc
                // describes. It is deliverable now. The ring does not move and
                // the epoch does not change: no turn ended, one finally started.
                let dealt = match state.holder.as_ref().filter(|h| {
                    h.id == participant_id && state.pause_releases_pending == 0
                        && state.has_live_turn()
                }) {
                    Some(to) => {
                        deliver_backlog(&deps, to, state.epoch, &mut rx, MAX_TURN_BATCHES, &mut state.deferred).await
                    }
                    None => Dealt::Live,
                };
                match dealt {
                    Dealt::Live => {}
                    Dealt::CannotComplete(reason) => {
                        unwind_wedged_turn(&deps, &mut state.holder, &mut state.epoch, reason).await
                    }
                    // **A first delivery, not a re-drain** — which is why this
                    // arm passes where the resume arm below does nothing. The
                    // frozen deal this command exists to unfreeze bailed out of
                    // `deliver_backlog` at the no-stdin arm, BEFORE any page was
                    // read, so nothing has ever gone to this holder. An empty
                    // page now is the same "nothing to answer" the ordinary deal
                    // handles — reached through the documented recovery path —
                    // and leaving it here is the wedge, one arm over.
                    Dealt::NothingUnread => {
                        pass_empty_turn(&deps, &state.holder, state.epoch, &mut state.deferred).await
                    }
                }
                // A respawned participant will never complete the turn its old
                // process was finishing: a release held for it is dealt now
                // (round 10, B1) — AFTER its fresh stdin is registered above, so
                // the replay's deal reaches the new process, not the dead one.
                if state.winding_down == Some(participant_id) {
                    state.winding_down = None;
                    if let Some(held) = state.take_stashed_release() {
                        debug!(
                            session = %deps.session_id,
                            participant_id,
                            "sequencer: the halted holder respawned; replaying the held release"
                        );
                        replay_held_release(&deps, &mut rx, &mut state, held).await;
                    }
                }
            }
            SequencerCommand::HaltDeclared { participant_id } => {
                // Unguarded and uncounted, unlike a completion — see the variant
                // doc. No vote is touched, so the tally standing when the
                // question was parked is exactly the tally the release has to
                // clear, and `advance_turn` is where that happens.
                // **rc3 D35: a halt is a halt — the ring stops NOW.** The
                // D22-era behaviour recorded the asker as blocked and finished
                // the lap so peers could review first; the user watched those
                // peers work under a ⏸ HALT banner and overruled it: *"HALT
                // doesn't halt the agents... A halt is a halt. Still working
                // means still working."* (D22's original defect — a first-turn
                // park making peers unreachable — cannot come back this way:
                // an ordinary QUESTION no longer sends this command at all.)
                state.halted_pending_user = true;
                // Only the HOLDER parking ends the turn in flight. A halt
                // declared by a non-holder — a tool call still live after its
                // turn was superseded — must not cut the holder's turn (Pause
                // is the only interrupt); the latch stops the NEXT deal, which
                // is the halt taking effect at the boundary.
                let ends_a_turn = state.has_live_turn() && state.holder
                    .as_ref()
                    .is_some_and(|h| Some(h.id) == participant_id);
                debug!(
                    session = %deps.session_id,
                    ?participant_id,
                    ends_a_turn,
                    "sequencer: a halt was declared; the ring stops where it stands"
                );
                if ends_a_turn {
                    // The holder's turn ends here ring-side, but its PROCESS is
                    // still finishing (the halt tool's result, the D35
                    // interrupt on it): remember whose completion is owed, so a
                    // release arriving in that window waits for it instead of
                    // being dealt into the old turn (round 10, B1 — see
                    // `RingState::winding_down`).
                    state.winding_down = participant_id;
                    state.reseed_gates_if_needed(&deps).await;
                    advance_turn(
                        &deps,
                        &mut rx,
                        &mut state,
                        false,
                        false,
                    )
                    .await;
                } else if state.holder.is_none() {
                    // Nothing in flight: halt outright so the epoch moves and a
                    // straggler cannot bind the retired turn.
                    halt(&deps, &mut state.holder, &mut state.epoch).await;
                }
                // A staged response delivers AS THE RELEASE: the halt asked
                // for the user's next message and one is already queued. The
                // delivery clears the halt exactly as a typed answer would —
                // except during boot, when the stage waits for `BootEnded`
                // like every other release (feedback #10).
                if !state.boot_hold {
                    deliver_staged_if_pending(&deps, &mut state.staged_pending).await;
                }
            }
            SequencerCommand::GateOpened { choice_id } => {
                state.open_gates.insert(choice_id);
                debug!(
                    session = %deps.session_id,
                    open_gates = state.open_gates.len(),
                    "sequencer: an approval gate opened; the session halts until it resolves"
                );
                // The asker is usually mid-turn, blocked inside the gated tool
                // call — its turn stays live. With nothing in flight, move the
                // epoch now so a straggler cannot bind the retired turn while
                // the gate holds the ring.
                if state.holder.is_none() {
                    halt(&deps, &mut state.holder, &mut state.epoch).await;
                }
            }
            SequencerCommand::GateResolved { choice_id, resume } => {
                // `remove` rather than a decrement: a resolve for a gate this
                // ring never saw open is a no-op instead of clearing somebody
                // else's latch.
                let removed = state.open_gates.remove(&choice_id);
                debug!(
                    session = %deps.session_id,
                    open_gates = state.open_gates.len(),
                    "sequencer: an approval gate resolved"
                );
                if removed && resume {
                    continue_after_gate(&deps, &mut rx, &mut state, &choice_id).await;
                }
            }
            SequencerCommand::WorkHold { on } => {
                state.work_hold = on;
                debug!(session = %deps.session_id, on, "sequencer: the meeting work hold changed");
                if on {
                    // Exactly the gate's shape: a live turn finishes; with
                    // nothing in flight the epoch moves now so a straggler
                    // cannot bind the retired turn while the hold stands.
                    if state.holder.is_none() {
                        halt(&deps, &mut state.holder, &mut state.epoch).await;
                    }
                } else {
                    resume_after_work_hold(&deps, &mut rx, &mut state).await;
                }
            }
            command @ (SequencerCommand::Summon { .. } | SequencerCommand::GateRetry { .. }) => {
                let (participant_id, guard) = match command {
                    SequencerCommand::GateRetry { participant_id, generation, failed_epoch } => {
                        (participant_id, Some(RetryGuard { generation, failed_epoch }))
                    }
                    SequencerCommand::Summon { participant_id } => (participant_id, None),
                    _ => unreachable!("matched above"),
                };
                // Queued like a mention; dealt now only if the ring is idle.
                // `advance_turn(user_spoke = false)` is the summons path —
                // `hand_to_summoned` pre-empts the ring step — and its D35
                // checks (halted / gated / paused) refuse the deal and leave
                // the entry queued for the release, so this is safe to call
                // whenever no turn is in flight. A winding-down holder still
                // owes a completion: queue only, the replay advances later.
                state.summons.queue.push_back(QueuedSummon { participant_id, incarnation: incarnation.clone(), guard });
                // **Not while booting** (feedback #138). The target may have
                // oriented already while the rest of the roster still reads,
                // and a turn dealt now reports to the readiness channel and
                // never completes; `hand_to_summoned` checks the target's own
                // orientation only. The queue keeps the entry and `BootEnded`
                // deals it, after READY.
                let idle = state.holder.is_none() && state.winding_down.is_none() && !state.boot_hold;
                debug!(
                    session = %deps.session_id,
                    participant_id,
                    idle,
                    booting = state.boot_hold,
                    queued = state.summons.queue.len(),
                    "sequencer: participant summoned (retry wake)"
                );
                // Nothing honourable queued (an expired gate retry): no step —
                // `advance_turn` would otherwise deal the ring an unsolicited
                // turn in the summons' place (rc3 D29).
                if idle && has_honourable_summons(&deps, &state.summons.queue).await {
                    state.reseed_gates_if_needed(&deps).await;
                    advance_turn(&deps, &mut rx, &mut state, false, false).await;
                }
            }
            SequencerCommand::Pause => {
                // **Not [`halt`], and the difference is the whole command.**
                // `holder` and `epoch` are left exactly as they are, so the turn
                // in flight is still the turn in flight: its completion still
                // names it, the ring still knows where it stands, and the resume
                // carries on rather than rewinding. See the variant doc for the
                // four things sharing `halt` would break.
                //
                // Idempotent. A second pause latches an already-latched flag,
                // which is what makes `Resume` a release rather than a decrement.
                state.paused = true;
                debug!(
                    session = %deps.session_id,
                    holder = ?state.holder.as_ref().map(|h| h.id),
                    "sequencer: the cycle is paused; no further turns are handed out"
                );
            }
            SequencerCommand::Resume => {
                state.paused = false;
                // **The replay goes on FIRST, ahead of anything the delivery
                // below defers.** That delivery reads commands — it runs under
                // the same select every drain does — so a pause arriving during
                // it lands on the FRONT of this queue and has to sit ahead of the
                // replayed commands, or the completion this pause held would step
                // the ring during the next one.
                // `a_pause_racing_a_resume_re_holds_what_the_resume_replayed`
                // is that case, and it is the only test here that fails if these
                // two blocks swap.
                //
                // Popped from the back onto the front, which restores arrival
                // order.
                let replayed = release_held(&mut state.held, &mut state.deferred);
                // Finish the delivery the pause cut short. Not a new turn — the
                // ring does not move and the epoch does not change; this is the
                // turn the pause interrupted, being handed the rest of what its
                // holder had not read. `Resume` never hands a turn OUT: a halted
                // cycle has no holder, so it stays halted, and a user message is
                // still its only release.
                //
                // Ahead of the replay in EXECUTION for the reason the
                // drain-before-handover rule gives — acting on a held completion
                // first would step the ring with rows undelivered, which is the
                // deferral the module doc rejects.
                //
                // Re-read from the cursor rather than replayed from a list, so
                // what goes out is everything unread AS OF THE RESUME, and each
                // row exactly once: `commit_delivery` moved the cursor past the
                // prefix that landed and it never rewinds.
                let dealt = match state.holder.as_ref().filter(|_| state.pause_releases_pending == 0
                    && state.has_live_turn() && state.boundary.is_none()) {
                    Some(to) => {
                        deliver_backlog(&deps, to, state.epoch, &mut rx, MAX_TURN_BATCHES, &mut state.deferred).await
                    }
                    None => Dealt::Live,
                };
                match dealt {
                    Dealt::Live => {}
                    Dealt::CannotComplete(reason) => {
                        unwind_wedged_turn(&deps, &mut state.holder, &mut state.epoch, reason).await
                    }
                    // Re-drains, not deals: the turn was already running, so an
                    // empty page here is the backlog being finished rather than
                    // a turn with nothing in it.
                    Dealt::NothingUnread => {}
                }
                debug!(
                    session = %deps.session_id,
                    holder = ?state.holder.as_ref().map(|h| h.id),
                    replayed,
                    "sequencer: the cycle resumes"
                );
            }
        }
    }
    debug!(session = %deps.session_id, "sequencer: control channel closed; exiting");
}

async fn replay_ready_release(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
) {
    if let Some(held) = state.take_stashed_release() {
        debug!(session = %deps.session_id, "sequencer: replaying a release at the completed boundary");
        replay_held_release(deps, rx, state, held).await;
    }
}

/// Replay retained controls under the reservation, then lift it at one fence.
/// Calls to advance during replay coalesce; no prefix can deal before a later
/// queued Pause/gate/typed steer has been observed.
fn replay_roster_boundary(state: &mut RingState) {
    let boundary = state.boundary.as_mut().expect("reservation exists");
    boundary.replaying = true;
    boundary.queued.push_back(SequencerCommand::RosterBoundary(
        BoundaryCommand::Replayed { token: boundary.token.clone() }));
    release_held(&mut boundary.queued, &mut state.deferred);
}

async fn poll_roster_boundary(deps: &SequencerDeps, state: &mut RingState) {
    use std::sync::atomic::Ordering;
    let Some(boundary) = state.boundary.as_ref() else { return };
    if boundary.replaying || boundary.abandoned { return; }
    if !boundary.alive.load(Ordering::Acquire) {
        if !boundary.granted {
            replay_roster_boundary(state);
        } else {
            let reason = format!(
                "Participant change {} lost its worker after reserving the session. \
                 The session remains stopped to protect a possibly partial change. \
                 Restart the session to recover the recorded change before continuing.",
                boundary.operation);
            state.boundary.as_mut().unwrap().abandoned = true;
            let _ = crate::core::post_system_notice(&deps.storage, deps.bridge.as_deref(),
                &deps.session_id, MessageKind::SystemNotice, format!("⚠ {reason}"), None).await;
            if let Some(bridge) = &deps.bridge {
                bridge.declare_host_halt(&deps.session_id, reason).await;
            }
        }
        return;
    }
    if boundary.granted || state.has_live_turn() || state.winding_down.is_some()
        || state.boot_hold || state.pause_releases_pending != 0 || !state.deferred.is_empty()
        || deps.in_atomic_tool.load(Ordering::Acquire) {
        return;
    }
    let open = matches!(deps.storage.get_session(&deps.session_id).await,
        Ok(Some(session)) if session.closed_at.is_none());
    let boundary = state.boundary.as_mut().unwrap();
    if !open {
        boundary.abandoned = true;
        if let Some(reply) = boundary.reply.take() {
            let _ = reply.send(Err("The session is closed or could not be read".into()));
        }
        return;
    }
    // Keep the completed participant as a POSITION anchor, but make its old
    // epoch unusable even if a straggling completion arrives during install.
    state.epoch = state.epoch.wrapping_add(1);
    state.completed_turn = state.holder.as_ref().map(|p| (p.id, state.epoch));
    deps.storage.set_current_turn(&deps.session_id, None).await;
    boundary.granted = true;
    if let Some(reply) = boundary.reply.take() { let _ = reply.send(Ok(())); }
}

async fn handle_roster_boundary(
    deps: &mut SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
    command: BoundaryCommand,
) {
    match command {
        BoundaryCommand::Reserve(request) => {
            if state.boundary.is_some() {
                let _ = request.reply.send(Err("Another participant change owns the turn boundary".into()));
            } else {
                state.boundary = Some(BoundaryState::new(request));
                // Pause can have held the old completion. Process its ending
                // through the reservation without lifting the user's Pause.
                release_held(&mut state.held, &mut state.deferred);
            }
        }
        BoundaryCommand::Bind { token, participant_id, binding, reply } => {
            let owned = state.boundary.as_ref().is_some_and(|b| b.owns(&token));
            let open = matches!(deps.storage.get_session(&deps.session_id).await,
                Ok(Some(session)) if session.closed_at.is_none());
            let result = if !owned || !open {
                Err("No live reservation owns this participant installation".into())
            } else {
                if let Some((input, epoch)) = binding {
                    epoch.store(0, std::sync::atomic::Ordering::Release);
                    deps.inputs.insert(participant_id, input);
                    deps.epochs.insert(participant_id, epoch);
                } else {
                    deps.inputs.remove(&participant_id);
                    deps.epochs.remove(&participant_id);
                }
                Ok(())
            };
            let _ = reply.send(result);
        }
        BoundaryCommand::Release { token, reply } => {
            if state.boundary.as_ref().is_some_and(|b| b.owns(&token)) {
                state.boundary.as_mut().unwrap().release_reply = Some(reply);
                replay_roster_boundary(state);
            } else {
                let _ = reply.send(Err("This reservation no longer owns the session".into()));
            }
        }
        BoundaryCommand::Replayed { token } => {
            if !state.boundary.as_ref().is_some_and(|b| b.token == token && b.replaying) {
                return;
            }
            let boundary = state.boundary.take().unwrap();
            let open = matches!(deps.storage.get_session(&deps.session_id).await,
                Ok(Some(session)) if session.closed_at.is_none());
            if open && state.staged_pending.queued && !state.paused && !state.has_live_turn() {
                // Staging during the hold belongs to THIS completed boundary,
                // not to the end of a newly dealt peer's turn.
                halt(deps, &mut state.holder, &mut state.epoch).await;
                deliver_staged_if_pending(deps, &mut state.staged_pending).await;
            } else if open {
                if let Some((user_spoke, restarts_rotation)) = boundary.advance {
                    if state.paused {
                        state.held.push_back(SequencerCommand::RosterBoundary(
                            BoundaryCommand::Continue { user_spoke, restarts_rotation }));
                    } else {
                        advance_turn(deps, rx, state, user_spoke, restarts_rotation).await;
                    }
                }
            }
            if let Some(reply) = boundary.release_reply {
                let _ = reply.send(if open { Ok(()) } else { Err("The session closed during the change".into()) });
            }
        }
        BoundaryCommand::Continue { user_spoke, restarts_rotation } => {
            if state.paused {
                state.held.push_back(SequencerCommand::RosterBoundary(
                    BoundaryCommand::Continue { user_spoke, restarts_rotation }));
            } else if !state.has_live_turn() {
                if state.staged_pending.queued {
                    halt(deps, &mut state.holder, &mut state.epoch).await;
                    deliver_staged_if_pending(deps, &mut state.staged_pending).await;
                } else {
                    advance_turn(deps, rx, state, user_spoke, restarts_rotation).await;
                }
            }
        }
    }
}

/// Move everything a pause held onto the FRONT of the deferred queue, in
/// arrival order, and say how many. Shared by the two releases —
/// [`SequencerCommand::Resume`] and a freshly-read
/// [`SequencerCommand::UserMessage`] — so they cannot disagree about the order
/// things come back in.
///
/// **Arrival order is the whole of it, and the misordering is unsafe rather
/// than untidy.** A park held ahead of a completion halts the cycle, so the
/// completion behind it then steps the ring INTO that block, so the cycle yields
/// and nobody is woken. Replay the two the other way round and the completion
/// steps the ring onto the blocked participant before anything knows it is
/// blocked — a turn handed to somebody who is waiting on a human and can do
/// nothing with it.
/// `the_pause_replays_what_it_held_in_arrival_order` is the pin; a reversal is
/// the mutation it exists for.
///
/// **A splice rather than a pop/push loop, deliberately.** Written as
/// `pop_back` onto `push_front` it produces the same queue, and a one-token slip
/// to `pop_front`/`push_front` reverses it — which is the unsafe direction
/// above, arrived at by a typo. Concatenating the two queues has no direction to
/// slip: what is left to get wrong is which side goes first, and that is a whole
/// operand swap rather than a token.
///
/// The held queue goes AHEAD of whatever is already deferred, and that is the
/// arrival order rather than a preference. Both releases are reached with an
/// empty `deferred` in every ordinary state — the loop drains `deferred` before
/// it ever calls `recv` again — so the concatenation is usually with nothing.
/// Where it is not, everything in `deferred` was read AFTER everything in
/// `held`: the only route to a non-empty one is a drain that set commands aside
/// and then stopped on a [`SequencerCommand::Pause`] it pushed to the front, and
/// a drain reads in wire order.
/// `the_replay_is_dispatched_ahead_of_what_the_drain_had_already_deferred`
/// builds exactly that state and is the only test here that fails on the other
/// operand order; the module doc's mutation note has the wire sequence and why
/// the pair has to be two completions.
fn release_held(
    held: &mut VecDeque<SequencerCommand>,
    deferred: &mut VecDeque<SequencerCommand>,
) -> usize {
    let replayed = held.len();
    // `held ++ deferred`, then hand that back as the deferred queue.
    held.append(deferred);
    std::mem::swap(held, deferred);
    replayed
}

/// Whether the session's stored halt is a controller's hold. Another halt is
/// not asked about: a session started under an agent's halt takes a turn as
/// before.
async fn controllers_hold_stands(deps: &SequencerDeps) -> anyhow::Result<bool> {
    let owner = deps.storage.session_halt_owner(&deps.session_id).await?;
    Ok(owner.is_some_and(|(_, by)| crate::storage::held_by(&by).is_some()))
}

/// **The user spoke: release the ring** — the body of the `UserMessage` arm,
/// shared with the replay of a release held back for a halted holder's
/// completion (round 10, B1) so the two releases cannot drift.
///
/// `restarts_rotation` decides whether the deal RESETS to the front (a typed
/// message — the user steering) or steps onward from the anchor (a tray/gate
/// answer — see the flag's doc on [`SequencerCommand::UserMessage`]). Halt
/// clearing, spin clearing and the vote-tally reset are release semantics, not
/// restart semantics: they happen either way.
/// Replay a release the ring held back — a wind-down stash, a boot hold, an
/// answer kept for a live holder (feedback #133). Every release clears the
/// persisted halt slot when it arrives (`AppState::user_responded`), so a halt
/// standing NOW was declared after the input this carries — or that clear
/// failed. Only one such halt may yield to it: one declared by an ASKER of an
/// answer in it, who halted without having read its answer. That halt — its
/// id and declarer read together — is cleared on exactly that pair, and the
/// release deals. Anything else keeps the release held under the halt AND
/// latches the ring halted: another participant's or the host's halt, a halt with
/// no id, a slot that cannot be read, a clear that lost to a newer
/// declaration or failed. The user's next message merges it.
async fn replay_held_release(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
    held: HeldRelease,
) {
    if let Some(why) = held_release_refusal(deps, &held.askers).await {
        debug!(session = %deps.session_id, why, "sequencer: a held release stays held under a standing halt");
        HeldRelease::fold_into(&mut state.pending_answer, held.mentions, held.restarts, held.askers);
        // The ring halts with it (EYES `5c873f13`): the slot can be ahead of
        // the latch — a halt persisted during boot whose `HaltDeclared` has
        // not arrived yet, or a slot that could not be read — and a summons
        // or any other deal trigger must not hand out the held input under
        // it. The user's next release clears this as it clears any halt.
        state.halted_pending_user = true;
        return;
    }
    release_ring(deps, rx, state, held.mentions, held.restarts, held.askers).await;
}

/// Why a held release may not deal now — `None` when no halt stands, or when
/// the one standing was its own asker's and has just been cleared.
async fn held_release_refusal(deps: &SequencerDeps, askers: &[String]) -> Option<&'static str> {
    let (id, declared_by) = match deps.storage.session_halt_owner(&deps.session_id).await {
        Ok(None) => return None,
        Ok(Some(owner)) => owner,
        Err(_) => return Some("the halt slot could not be read"),
    };
    let Some(id) = id else { return Some("the standing halt has no id") };
    if !askers.iter().any(|asker| *asker == declared_by) {
        return Some("the standing halt is not one an answer here was for");
    }
    #[cfg(test)]
    replay_hook::before_clear().await;
    match deps.storage.clear_session_halt_if_owned(&deps.session_id, &id, &declared_by).await {
        Ok(true) => {
            if let Some(bridge) = &deps.bridge {
                bridge.notify_halts_cleared(deps.session_id.to_string());
                bridge.clear_session_awaiting(&deps.session_id).await;
            }
            None
        }
        Ok(false) => Some("the halt changed before it could be cleared"),
        Err(_) => Some("the halt could not be cleared"),
    }
}

/// A test's chance to change the halt slot between the replay's read and its
/// conditional clear — the race the id+declarer clear exists for.
#[cfg(test)]
mod replay_hook {
    type Hook = std::sync::Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;
    thread_local! {
        static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
    }
    pub(super) fn set(hook: Option<Hook>) {
        HOOK.with(|h| *h.borrow_mut() = hook);
    }
    pub(super) async fn before_clear() {
        let hook = HOOK.with(|h| h.borrow().clone());
        if let Some(hook) = hook {
            hook().await;
        }
    }
}

async fn release_ring(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
    mut mentions: Vec<i64>,
    mut restarts_rotation: bool,
    answers_for: Vec<String>,
) {
    if let Some(boundary) = state.boundary.as_mut().filter(|b| !b.replaying) {
        boundary.queued.push_back(SequencerCommand::UserMessage { mentions, restarts_rotation, answers_for });
        return;
    }
    if state.pause_releases_pending != 0 {
        state.summons.queue.extend(mentions.into_iter().map(QueuedSummon::user));
        state.pause_release_restarts |= restarts_rotation;
        state.pause_release_askers.extend(answers_for);
        return;
    }
    // The release cleared the stored halt before it was sent, so a controller's
    // hold that stands now was placed since, and stays. Unread is not "none":
    // the release waits for the reading, the user's too.
    let held = match controllers_hold_stands(deps).await {
        Ok(stands) => stands,
        Err(e) => {
            warn!(session = %deps.session_id, error = %e, "sequencer: whether a controller holds the session could not be read; the release waits for it");
            state.hold_unread = true;
            HeldRelease::fold_into(&mut state.unread_release, mentions, restarts_rotation, answers_for);
            return;
        }
    };
    state.hold_unread = false;
    for earlier in [state.unread_release.take(), state.pending_answer.take()].into_iter().flatten() {
        let mut merged = earlier.mentions;
        merged.append(&mut mentions);
        mentions = merged;
        restarts_rotation |= earlier.restarts;
    }
    if state.open_gates.is_empty() && !work_held(deps, state) {
        restarts_rotation |= state.gated_restart.take().unwrap_or(false);
    } else {
        state.gated_restart = Some(state.gated_restart.unwrap_or(false) || restarts_rotation);
    }
    // **Whoever the user named takes the next turn, in the order
    // they were named** (rc3 D17). Appended rather than assigned:
    // two messages in quick succession queue behind each other, the
    // same way two mentions in one message do.
    //
    // The queue is drained one entry per turn by `advance_turn`, and
    // it pre-empts the ring step rather than replacing the rotation
    // — see `Summons` for why the anchor is what makes that an
    // insertion.
    state.summons.queue.extend(mentions.into_iter().map(QueuedSummon::user));
    // The user spoke, so nobody is waiting on them any more (rc3
    // D22). Cleared BEFORE the ring is stepped, or the restart would
    // land on a participant this set still calls blocked and halt on
    // the spot — the release re-halting itself. Only a controller's hold,
    // read above, keeps it.
    state.halted_pending_user = held;
    // The user's own output is substantive, so it resets the tally —
    // but the reset is NOT written here. It rides the restart itself,
    // in `advance_turn`; see the comment there for why this arm is
    // the wrong place to own it.
    //
    // A TYPED message with nobody named resets the cycle to the
    // front of the rotation, whoever held the turn — `None` is what
    // `next_active_participant` reads as "reset"; a tray/gate ANSWER
    // (`restarts_rotation = false`) steps onward from the anchor
    // instead. The previous holder's turn is not cancelled; nothing
    // here can stop it. What happens instead is that the epoch moves,
    // so its completion is discarded when it arrives.
    //
    // Spin state IS cleared here, unlike the tally. Router inventory
    // #12 names the pair — a user message clears done-votes AND the
    // repetition streak — and the streak has to go for a reason the
    // tally does not share: it is what a halt was decided on, so a
    // streak surviving the message that released the halt would let
    // the first turn of the new cycle be judged against prose from
    // before the user spoke, and halt again on it.
    //
    // **Placed on the call site rather than the mechanism, which is
    // the opposite of the tally's placement**, and the argument in
    // `advance_turn` for binding to the mechanism applies here too.
    // It is here because every restart-to-the-front reachable today
    // IS a user message — a halt leaves no holder, so no completion
    // can be live, so nothing else reaches the front — and moving it
    // would mean threading this map through `advance_turn` to cover
    // a path that does not exist yet. If a second restart path ever
    // lands, this belongs next to the tally clear, not here.
    state.spin.clear();
    state.reseed_gates_if_needed(deps).await;
    advance_turn(deps, rx, state, true, restarts_rotation).await;
}

/// Is the session's work held for a meeting? The activity tracker's latch is
/// AUTHORITATIVE whenever the ring has one (production always does): it is
/// seeded from the same file and set before [`SequencerCommand::WorkHold`] is
/// sent, so a release the ring never hears cannot leave a hidden hold that no
/// banner shows (EYES-1, EYES-2 b211990a). The ring's own copy answers only
/// when there is no tracker.
/// The ring's side of a temporary halt's wake (`SequencerCommand::HaltWake`):
/// whether it can deal now, and if so the release under a handoff. Read
/// before the pause gate, so a paused ring answers too. On `Ok` the slot is
/// cleared, the handoff is the ring's (`state.halt_handoff`), and the caller
/// deals the returned summons in this same iteration.
async fn halt_wake(
    deps: &SequencerDeps,
    state: &mut RingState,
    halt_id: Option<&str>,
    wake_at: &str,
    agent: &str,
) -> Result<Vec<i64>, crate::signaling::HaltWakeOutcome> {
    use crate::signaling::HaltWakeOutcome as Outcome;
    let Some(bridge) = deps.bridge.clone() else { return Err(Outcome::Skipped("no bridge")) };
    // A wake for a halt that no longer stands ends here, whatever the ring is
    // doing (a second timer for a halt already woken).
    match deps.storage.session_halt_snapshot(&deps.session_id).await {
        Ok(Some(current)) if crate::signaling::temporary_halt_is(&current, wake_at, halt_id) => {}
        Ok(_) => return Err(Outcome::NotCurrent),
        Err(_) => return Err(Outcome::Deferred("halt read failed")),
    }
    // The pause and the meeting hold are the user's; their own release
    // re-arms the halt (Pause: the user's message; work hold: Resume work).
    if state.paused || deps.activity.as_ref().is_some_and(|a| a.is_paused() || a.holds_wakes()) {
        return Err(Outcome::Skipped("paused"));
    }
    if work_held(deps, state) {
        return Err(Outcome::Skipped("work held"));
    }
    state.reseed_gates_if_needed(deps).await;
    if !state.open_gates.is_empty() || !matches!(deps.storage.pending_gate_ids(&deps.session_id).await, Ok(gates) if gates.is_empty()) {
        return Err(Outcome::GatePending);
    }
    // Only when the deal can follow the clear at once: anything that would
    // hold the summons keeps the halt standing instead, and the timer asks
    // again.
    if state.boot_hold || state.has_live_turn() || state.winding_down.is_some() || state.boundary.is_some()
        || state.pause_releases_pending != 0 || state.staged_pending.delivering()
        || bridge.restart_barrier.deals_parked()
    {
        return Err(Outcome::Deferred("the ring cannot deal yet"));
    }
    let (token, mentions) = bridge.release_temporary_halt(&deps.session_id, agent, wake_at, halt_id).await?;
    state.halt_handoff = Some(token);
    #[cfg(test)]
    halt_clear_pause::hit(&bridge, &deps.session_id).await;
    bridge.notify_halts_cleared(deps.session_id.to_string());
    Ok(mentions)
}

/// The ring's side of a controller's hold (`SequencerCommand::Hold`): refused
/// unless the session is at rest and nothing is about to deal, else the halt is
/// written (`SignalingBridge::set_hold`, which decides on the session itself)
/// and the ring latches as on any declared halt. Read before the pause gate, so
/// a paused ring answers too.
async fn hold_session(
    deps: &SequencerDeps,
    state: &mut RingState,
    claim: &crate::signaling::ControlClaim,
    reason: &str,
) -> anyhow::Result<crate::signaling::HoldSet> {
    let bridge = deps.bridge.clone().ok_or_else(|| anyhow::anyhow!("the session's ring has no bridge"))?;
    // First: `holds_wakes` is true for a meeting's hold as well.
    if work_held(deps, state) {
        anyhow::bail!("the session's work is held for a meeting");
    }
    if state.paused || deps.activity.as_ref().is_some_and(|a| a.is_paused() || a.holds_wakes()) {
        anyhow::bail!("the session is paused; a Pause already keeps it at rest");
    }
    state.reseed_gates_if_needed(deps).await;
    if !state.open_gates.is_empty() {
        anyhow::bail!("an approval gate is pending in the session; it is answered first");
    }
    if state.staged_pending.queued || state.staged_pending.delivering() {
        anyhow::bail!(crate::signaling::STAGED_IS_DUE);
    }
    if state.boot_hold || state.has_live_turn() || state.winding_down.is_some() || state.boundary.is_some()
        || state.pause_releases_pending != 0 || bridge.restart_barrier.deals_parked()
    {
        anyhow::bail!("a turn is in flight or about to be dealt; hold the session once it rests");
    }
    let held = bridge.set_hold(claim, reason).await?;
    state.halted_pending_user = true;
    halt(deps, &mut state.holder, &mut state.epoch).await;
    Ok(held)
}

/// Tests stop the ring between its clear of a halt and its deal, to run
/// watch admissions in exactly that interval. Keyed by the bridge, so tests
/// that share a session name do not meet.
#[cfg(test)]
pub(crate) mod halt_clear_pause {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;

    type Key = (usize, String);
    type Pause = (oneshot::Sender<()>, oneshot::Receiver<()>);
    static PAUSES: Mutex<Option<HashMap<Key, Pause>>> = Mutex::new(None);

    fn key(bridge: &Arc<crate::signaling::SignalingBridge>, session: &str) -> Key {
        (Arc::as_ptr(bridge) as usize, session.to_string())
    }

    /// Stop the ring at its next clear-to-deal point in `session`: the first
    /// receiver fires when it stops there, the sender lets it go on.
    pub(crate) fn install(bridge: &Arc<crate::signaling::SignalingBridge>, session: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        PAUSES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key(bridge, session), (entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    pub(crate) async fn hit(bridge: &Arc<crate::signaling::SignalingBridge>, session: &str) {
        let pause = PAUSES.lock().unwrap().as_mut().and_then(|m| m.remove(&key(bridge, session)));
        if let Some((entered, release)) = pause {
            let _ = entered.send(());
            let _ = release.await;
        }
    }
}

fn work_held(deps: &SequencerDeps, state: &RingState) -> bool {
    deps.activity.as_ref().map_or(state.work_hold, |a| a.is_work_held())
}

/// The recap of a stop every participant voted for.
pub(crate) const CONSENSUS_HALT: &str = "Every participant voted done — the task looks complete. \
     Answer any close-ask in the tray, or send your next direction.";

/// The recap of a full lap of passes.
pub(crate) const ALL_PASS_HALT: &str =
    "Every participant passed a full lap — nothing to add without you. Send a message to resume.";

const ROUND_CAP_HALT_HEAD: &str = "The round cap (";

/// The recap of the round cap with no phase vote stuck behind it.
fn round_cap_halt(laps: u32) -> String {
    format!(
        "{ROUND_CAP_HALT_HEAD}{laps} laps) was reached — something may be running away. Send a \
         message to steer, or raise `round_cap` in Session Settings."
    )
}

/// Did the ring stop by itself with nobody asking anything: consensus, a full
/// lap of passes, or the round cap? The host's other halts (a turn that could
/// not be read, a lost worker, a stuck phase vote, a change that failed) name
/// something for the user to do, so `declared_by` alone does not answer it.
/// Read off the recaps above, which is what an already stored halt carries.
pub(crate) fn halt_is_at_rest(declared_by: &str, reason: &str) -> bool {
    declared_by == "system"
        && (reason == CONSENSUS_HALT || reason == ALL_PASS_HALT || reason.starts_with(ROUND_CAP_HALT_HEAD))
}

/// The notice when the user resumes work and nothing was waiting.
pub(crate) const WORK_RESUMED_IDLE_NOTICE: &str =
    "Work resumed after the meeting; nothing is waiting — send a message to continue.";

/// The user pressed Resume work. Serve what the hold kept waiting — and touch
/// NOTHING another stop owns: a standing halt, an open gate, a pause, a live
/// turn or a pending pause release each keeps its own stop and its own
/// release, so this returns without clearing their state (EYES-2: Resume must
/// not resolve unrelated gates or clear unrelated halts; `continue_after_gate`
/// clears the awaiting flag, which this does not).
async fn resume_after_work_hold(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
) {
    state.reseed_gates_if_needed(deps).await;
    if !state.open_gates.is_empty() || state.holder.is_some() || state.winding_down.is_some()
        || state.boot_hold || state.paused || state.halted_pending_user
        || deps.activity.as_ref().is_some_and(|a| a.holds_wakes())
        || state.pause_releases_pending != 0
        || work_held(deps, state)
    {
        return;
    }
    // A halt the ring did not see (declared while the hold stood, or by a
    // host path) is still the user's: the slot is read, and an unreadable
    // slot is treated as standing — Resume must never clear or skip one.
    match deps.storage.session_halt(&deps.session_id).await {
        Ok(None) => {}
        Ok(Some(_)) | Err(_) => return,
    }
    if deliver_staged_if_pending(deps, &mut state.staged_pending).await {
        return;
    }
    if let Some(restart) = state.gated_restart.take() {
        release_ring(deps, rx, state, Vec::new(), restart, Vec::new()).await;
        return;
    }
    let unread = async {
        for p in deps.storage.participants_for_session(&deps.session_id).await? {
            if p.enabled && p.participation_mode == crate::storage::MODE_ACTIVE {
                let page = deps.storage.unread_for_participant(p.id).await?;
                if !page.rows.is_empty() || page.more {
                    return Ok::<bool, anyhow::Error>(true);
                }
            }
        }
        Ok(false)
    }.await;
    match unread {
        Ok(true) => {
            advance_turn(deps, rx, state, false, false).await;
            return;
        }
        Ok(false) if !state.summons.queue.is_empty() => {
            advance_turn(deps, rx, state, false, false).await;
            return;
        }
        Ok(false) => {}
        Err(error) => {
            warn!(session = %deps.session_id, %error, "could not read work after the meeting hold");
        }
    }
    let _ = crate::core::post_system_notice(&deps.storage, deps.bridge.as_deref(), &deps.session_id,
        crate::storage::MessageKind::SystemNotice, WORK_RESUMED_IDLE_NOTICE, None).await;
    halt(deps, &mut state.holder, &mut state.epoch).await;
    if let Some(bridge) = &deps.bridge {
        bridge.declare_host_halt(&deps.session_id, WORK_RESUMED_IDLE_NOTICE.to_string()).await;
    }
}

/// The final approval can be the only remaining wake: a waiting push hook
/// receives its answer in-band and posts no UserMessage to the ring (#113).
async fn continue_after_gate(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
    choice_id: &str,
) {
    state.reseed_gates_if_needed(deps).await;
    if !state.open_gates.is_empty() || state.holder.is_some() || state.winding_down.is_some()
        || state.boot_hold || state.paused || state.halted_pending_user
        || deps.activity.as_ref().is_some_and(|a| a.holds_wakes())
        || state.pause_releases_pending != 0
        || work_held(deps, state)
    {
        return;
    }
    if let Some(bridge) = &deps.bridge {
        bridge.clear_session_awaiting(&deps.session_id).await;
    }
    if deliver_staged_if_pending(deps, &mut state.staged_pending).await {
        return;
    }
    if let Some(restart) = state.gated_restart.take() {
        release_ring(deps, rx, state, Vec::new(), restart, Vec::new()).await;
        return;
    }
    let unread = async {
        for p in deps.storage.participants_for_session(&deps.session_id).await? {
            if p.enabled && p.participation_mode == crate::storage::MODE_ACTIVE {
                let page = deps.storage.unread_for_participant(p.id).await?;
                if !page.rows.is_empty() || page.more {
                    return Ok::<bool, anyhow::Error>(true);
                }
            }
        }
        Ok(false)
    }.await;
    let unread = match unread {
        Ok(unread) => unread,
        Err(error) => {
            warn!(session = %deps.session_id, %error, "could not read work after gate resolution");
            let _ = crate::core::post_system_notice(&deps.storage, deps.bridge.as_deref(),
                &deps.session_id, crate::storage::MessageKind::SystemNotice,
                "⚠ The approval resolved, but pending work could not be read. Send a message to retry.", None).await;
            return;
        }
    };
    if !state.summons.queue.is_empty() || unread {
        advance_turn(deps, rx, state, false, false).await;
        return;
    }
    let running = deps.bridge.as_ref().is_some_and(|b| b.has_running_gate(&deps.session_id));
    let reason = if running {
        format!("Gate {choice_id} resolved. An approved command is still running; its result will arrive separately.")
    } else {
        format!("Gate {choice_id} resolved. No next turn is queued. Any command result is reported separately; send a message to continue.")
    };
    let _ = crate::core::post_system_notice(&deps.storage, deps.bridge.as_deref(), &deps.session_id,
        crate::storage::MessageKind::SystemNotice, &reason, None).await;
    if !running {
        halt(deps, &mut state.holder, &mut state.epoch).await;
        if let Some(bridge) = &deps.bridge {
            bridge.declare_host_halt(&deps.session_id, reason).await;
        }
    }
}

/// Step the ring, stamp the new turn, and deliver its backlog — emptying the
/// tally first if this step RESTARTS the cycle rather than continuing it, and
/// counting the lap if it WRAPS one.
///
/// `reset` is a user message: the ring goes back to its first place instead of
/// one past the current holder. It is the only restart today, which is exactly
/// why the tally clear lives in here and not at its call site; see the comment
/// on the clear. The lap counter is reset by the same test for the same reason.
///
/// Takes `reset` rather than the current participant because `holder` is behind
/// a `&mut` here — the caller cannot lend it out and have it written back in
/// the same call.
/// The anti-starvation summons threshold: undelivered PEER TEXT rows at or
/// above this count earn a participant one pre-empting turn on the next
/// user-row deal. 10 is the event definition of the 2026-08-27 measurement
/// (137 density-flagged gaps across 38 sessions — an UPPER bound on true
/// starvation, since the metric also counts texts accumulated inside one
/// uninterruptible in-flight turn), and it rests independently on the healthy
/// baseline: post-fix batches measured 4–9, so 10 separates the two regimes.
///
/// `pub(crate)` because the session view's starvation chip must mean exactly
/// what the scheduler acts on: `session_participant_backlogs` computes its
/// `starving` flag FROM this constant, so the UI carries no threshold of its
/// own and the two cannot drift (EYES A6 — "a function is what makes the
/// halves travel together"; here it is a shared constant).
pub(crate) const STARVATION_SUMMONS_MIN_PEER_TEXTS: i64 = 10;

async fn all_dealable_participants_passed(
    deps: &SequencerDeps,
    passed: &std::collections::HashSet<i64>,
) -> bool {
    let roster = match deps.storage.participants_for_session(&deps.session_id).await {
        Ok(roster) => roster,
        Err(error) => {
            warn!(session = %deps.session_id, %error, "cannot establish an all-pass lap");
            return false;
        }
    };
    let orienting = orienting_now(deps);
    let active: Vec<_> = roster.iter().filter(|p| {
        p.enabled && p.participation_mode == crate::storage::MODE_ACTIVE && !orienting.contains(&p.id)
    }).collect();
    !active.is_empty() && active.iter().all(|p| passed.contains(&p.id))
}

async fn advance_turn(
    deps: &SequencerDeps,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    state: &mut RingState,
    user_spoke: bool,
    restarts_rotation: bool,
) {
    if deps.bridge.as_ref().is_some_and(|b| b.restart_barrier.deals_parked()) {
        let pending=state.restart_pending.get_or_insert((false,false));
        pending.0 |= user_spoke;
        pending.1 |= restarts_rotation;
        return;
    }
    if let Some(boundary) = state.boundary.as_mut() {
        boundary.retain_advance(user_spoke, restarts_rotation);
        return;
    }
    // State changes held by Pause replay in order, but only their releasing
    // message may deal. This also covers a late orientation or a retry summons
    // in that replay, not just the interrupted holder's completion.
    if state.pause_releases_pending != 0 {
        return;
    }
    // Discard retired process wakes BEFORE choosing reset-vs-summons routing.
    // The user's mentions have no process owner and survive replacement.
    state.summons.queue.retain(QueuedSummon::is_live);
    let has_live_generation = state.has_live_turn();
    if user_spoke {
        state.spoke_this_lap = false;
        state.passed_this_lap.clear();
    }
    // Destructured rather than reached through `state.` at each of the sixty-odd
    // uses below, and that is deliberate: binding through a `&mut RingState`
    // gives every name back at EXACTLY the type it had as a parameter, so the
    // body is untouched by this conversion and the diff cannot hide a change of
    // meaning. The two that do change type are the two that used to be passed by
    // value — see their uses immediately below.
    //
    // `user_spoke` stays a parameter because it is not ring state: it is what
    // THIS call is, not what the cycle holds.
    let RingState {
        holder,
        epoch,
        deferred,
        laps,
        summons,
        spoke_this_lap,
        passed_this_lap,
        halted_pending_user,
        open_gates,
        hold_unread,
        unread_release,
        deal_owed,
        staged_pending,
        held_for_orienting,
        oriented_next,
        work_hold,
        ..
    } = state;
    // **rc3 D35: nothing is dealt while the session is halted or gated.**
    // Checked before ANY handover is minted, so no busy flag is ever set for a
    // turn that will be refused — the whole D31 take-back becomes unreachable
    // instead of carefully handled. `halted_pending_user` is cleared by the
    // user's message BEFORE this runs (the release path), so a release deals
    // normally; an open gate holds even through a user message — the answer to
    // the gate is what lifts it, and the message waits in the channel.
    // **And the pause LATCH, read from the tracker rather than from this task's
    // own flag** (EYES, 2026-08-16). `notify_ring_pause` is a `try_send` on a
    // 256-slot channel: a full queue drops the Pause with a warning and the
    // session silently reverts to dealing turns under a ⏸ banner. The drop is
    // not independent of the trigger, which is what makes it worth a second
    // reader — the queue backs up when the ring task is BLOCKED (inside
    // `deliver_batch` on a full stdin, say), and a stuck session is exactly when
    // a user reaches for Stop.
    //
    // Safe as a backstop rather than a second mechanism: `cancel_session_turn`
    // sets this latch BEFORE it notifies, and `broadcast` clears it BEFORE it
    // releases the ring, so on both edges the latch is authoritative and the
    // command is the fast path. When the command DID arrive, the pause gate up
    // in the read loop holds everything and this is never reached.
    let paused_latch = deps.activity.as_ref().is_some_and(|a| a.is_paused());
    // The meeting work hold: the tracker's latch when there is one (it is
    // authoritative — see `work_held`), else the ring's own copy.
    let work_held = deps.activity.as_ref().map_or(*work_hold, |a| a.is_work_held());
    let stopped = *halted_pending_user || !open_gates.is_empty() || paused_latch || work_held;
    *deal_owed = *hold_unread && !stopped;
    if stopped || *hold_unread || unread_release.is_some() {
        debug!(
            session = %deps.session_id,
            work_held,
            halted_pending_user = *halted_pending_user,
            hold_unread = *hold_unread,
            // Still the COUNT in the log line, not the set: the field kept its
            // meaning across the conversion so a log grep written against the
            // old shape still reads.
            open_gates = open_gates.len(),
            paused_latch,
            "sequencer: dealing is parked (halt declared or approval pending); the cycle yields"
        );
        halt(deps, holder, epoch).await;
        return;
    }
    // A hold for an orienting participant (D4) ends with any step that gets
    // this far; it is re-armed below if this step finds nobody to deal either.
    *held_for_orienting = false;
    // **Anti-starvation backstop (2026-08-27), second layer.** The root fix is
    // `restarts_rotation` below — answers no longer reset the rotation — but a
    // chain of TYPED messages still resets to the front each time, legitimately,
    // and a participant past position 0 can accumulate unread peer texts across
    // the chain with no turn in sight. On every user-row deal: any active
    // participant (not the holder, not already queued) sitting on
    // [`STARVATION_SUMMONS_MIN_PEER_TEXTS`]+ undelivered peer texts is minted a
    // summons — the same queue a user `@mention` fills, so it is served ONE
    // pre-empting turn and the rotation resumes from the anchor (D17 insertion
    // semantics; `hand_to_summoned` re-validates at serve time). Self-limiting:
    // the served turn drains the backlog to zero, so no re-mint until it
    // re-accumulates. Fail-open on read errors — a starving participant is a
    // degraded session, not a broken one, and the next user row retries.
    //
    // This is a HOST fairness heuristic, not a participant summoning anyone —
    // D17's "only the user may mention" (see `core::mentions`) guards against
    // unbounded peer-summon loops, which a backlog-predicated, once-per-episode
    // mint cannot form.
    if user_spoke {
        if let Ok(roster) = deps.storage.participants_for_session(&deps.session_id).await {
            // The ring front is EXCLUDED from minting (EYES A2): a typed
            // message's reset deals the front anyway, so a summons for it
            // would only suppress the reset (queue non-empty → `restart`
            // false) and leave the anchor unmoved — the steer would land on
            // the right participant for the wrong reason. The front cannot
            // starve structurally: every typed reset serves it, and on
            // answer-continues the rotation reaches it in order. (The holder
            // is excluded too — vacuous on today's call paths, where dealing
            // is parked or the ring idle, but a future caller with a live
            // holder must not summon the participant mid-turn.)
            let front_id = roster
                .iter()
                .find(|p| p.enabled && p.participation_mode == crate::storage::MODE_ACTIVE)
                .map(|p| p.id);
            let candidates: Vec<&crate::storage::Participant> = roster
                .iter()
                .filter(|p| {
                    p.enabled
                        && p.participation_mode == crate::storage::MODE_ACTIVE
                        && Some(p.id) != front_id
                        && holder.as_ref().map(|h| h.id) != Some(p.id)
                        && !summons.queue.iter().any(|s| s.participant_id == p.id)
                })
                .collect();
            for p in candidates {
                match deps
                    .storage
                    .undelivered_peer_text_count(&deps.session_id, p.id)
                    .await
                {
                    Ok(n) if n >= STARVATION_SUMMONS_MIN_PEER_TEXTS => {
                        debug!(
                            session = %deps.session_id,
                            participant_id = p.id,
                            slug = %p.slug,
                            undelivered_peer_texts = n,
                            "sequencer: anti-starvation summons — this participant is \
                             served before the rotation continues"
                        );
                        summons.queue.push_back(QueuedSummon::user(p.id));
                    }
                    Ok(_) => {}
                    Err(e) => warn!(
                        session = %deps.session_id,
                        participant_id = p.id,
                        error = %e,
                        "sequencer: starvation check failed; skipping this participant"
                    ),
                }
            }
        }
    }
    // **A user message restarts the cycle at the front — UNLESS they named
    // someone** (rc3 D17 #4), **and UNLESS it is a tray/gate ANSWER rather
    // than a typed message** (`restarts_rotation`, 2026-08-27). A mention is
    // an insertion: it changes who takes the next turn and leaves the rotation
    // where it is, because summoning an advisor must not silently send the
    // ring back to participant 1. An answer is a release without a reset: the
    // ring steps onward from the anchor, so the participant AFTER the one that
    // parked the question is served — before this, every approval in a
    // park→approve→park chain re-dealt the front and position 1 starved (the
    // 137-event measurement on the flag's doc).
    //
    // The two halves of "reset" come apart here, and only the ring half is
    // conditional. The BOOKKEEPING half — the tally and the lap count — is
    // cleared by the user speaking either way; see below.
    let restart = user_spoke && restarts_rotation && summons.queue.is_empty();
    // **The ring steps from the ANCHOR, not from the holder** (rc3 D17). For an
    // ordinary turn the two are the same participant — the anchor is set to
    // whoever the ring hands to — so this changes nothing on the common path.
    // It differs after a summons, where the holder is somebody the user pulled
    // in out of band and the rotation must resume from where it actually was.
    let current = if restart { None } else { summons.anchor.as_ref() };
    // The ring's own ordering key for whoever is handing the turn on, copied
    // out before `hand_over` so the borrow of `*holder` ends here and the
    // assignment below can take it mutably. `(turn_position, id)` is exactly
    // the order `next_in_ring` steps through — the `wrapped` comparison below
    // is the only reader, and `the_round_cap_counts_laps_of_the_ring_not_turns`
    // is what pins it.
    let current_key = current.map(|c| (c.turn_position, c.id));
    // A cycle starting at the front of the ring starts with an empty tally.
    //
    // **Bound to the mechanism, not to a call site.** This lived in the
    // `UserMessage` arm, where it was correct and invisible: a user message is
    // the only restart there is, so "the user spoke" and "a cycle restarts" were
    // the same event and nothing said which one the clear belonged to. The
    // parked-question halt is what separates them. It touches no vote, so the
    // cycle its release restarts is the one that arrives here with a tally left
    // over from BEFORE the halt — and left standing, the first `done: true` of
    // the new cycle completes it and halts again with the rest of the ring never
    // having taken a turn. That is the false arrival this file exists to
    // prevent, and `a_parked_question_finishes_the_lap_then_halts` is the test
    // that would go red: delete this clear and its last `expect(3)` times out.
    //
    // The test is `current.is_none()` rather than `restart` because those are
    // the two ways to the front of the rotation IN PRINCIPLE: an explicit
    // restart, and a `None` holder, which is what a halt leaves behind.
    //
    // **`user_spoke` is now the other half of the condition, and rc3 D17 is why
    // the two are no longer the same question.** A user message that names
    // someone does NOT go to the front — the mention is an insertion — so
    // `current` stays `Some` and this block would be skipped. That would leave
    // the tally from before the user spoke standing: the summoned participant
    // takes its turn, PASSES (a pass records no vote and clears nothing), and
    // the stale votes are still there for the next completion to arrive on,
    // halting a cycle in which the actives never read the message that started
    // it. Precisely the false arrival the paragraph above is about, reached down
    // a second path. The user speaking clears the tally whether or not they
    // named anyone.
    //
    // **Today they are the same condition and no test can tell them apart.**
    // `reset = false` is reached from exactly one place — inside `if live`,
    // which requires `holder.is_some()` — so `current` is always `Some` there,
    // and `current.is_none()` is true exactly when `reset` is. Swap the
    // condition for `reset` and the suite stays green — re-measured against the
    // reset tests below, which did not change it. This is kept as the defensive
    // shape, not because it covers a case that exists: it is the right form for
    // a second restart path, and it costs nothing now. Do not read it as pinning
    // a reachable behaviour, and do not read the task numbers an earlier draft
    // gave here as a schedule — task 8 owned the user-message reset and added no
    // second path.
    //
    // **The pause (task 9) has landed and added none either, which was not a
    // given.** A pause written as `halt()` — the obvious sharing, since a halt is
    // also "stop handing out turns" — leaves `holder` as `None` with the cycle
    // still live, so the resume's step would arrive here with `current.is_none()`
    // true and `reset` false, and every resume would empty the tally. That is why
    // the pause sets a flag instead and leaves `holder` alone. Re-measured after
    // it: swap this condition for `reset` and all 35 tests still pass.
    //
    // **Spin detection (task 11) has landed and is NOT the second path** — an
    // earlier draft of this paragraph guessed it might be. It halts, so it does
    // reach `None`, but it reaches it the way the parked question does: `halt()`
    // clears the holder, and every later completion then fails the `live` guard,
    // which is what calls this with `reset = false`. A `None` holder and a
    // `reset = false` call therefore still cannot co-occur. A recovery that
    // STEPPED PAST a stuck participant instead of halting would be the second
    // path, and that is the shape to re-measure against, not spin detection.
    //
    // That count is 37 as of 2026-08-11 — re-measured with task 11's three
    // tests, not carried forward — and it moves every time a test lands here; an
    // earlier draft carried 30 through two additions. Re-run the swap rather
    // than trusting the figure; what the figure is FOR is "no test tells them
    // apart", which is the part that has to be re-measured anyway.
    //
    // What IS pinned is the other narrowing. `holder.is_none()` looks equivalent
    // and is not: a user message resets a LIVE cycle too, where the holder is
    // `Some` and only `current` is `None`. Both halt tests reset from a halted
    // cycle, so both stay green under that swap. THREE fail (re-measured
    // 2026-08-11 — the list said two, having been edited when the third landed
    // rather than re-run): `a_user_message_over_a_live_turn_clears_the_tally`,
    // `the_reset_survives_a_turn_that_produced_nothing` and
    // `a_failed_reset_clears_the_tally_but_leaves_the_turn_in_flight`.
    //
    // A failure warns and continues, like the other storage faults on this
    // path. It is the one that leans the wrong way — stale votes can only make
    // an arrival come EARLY — but the alternative is refusing to hand out a
    // turn because a write failed, which strands the session outright.
    if user_spoke || current.is_none() {
        // The lap count belongs to the stretch, and this is where a stretch
        // begins — see the counter's declaration for why it is not a lifetime
        // total, and why a cap that could not be released would be worse than
        // no cap at all.
        *laps = 0;
        // The column follows the counter, here and at the increment below, and
        // nowhere else — so `sessions.round_number` cannot drift from the number
        // the round cap is actually measuring.
        deps.storage.set_round_number(&deps.session_id, *laps).await;
        if let Err(e) = deps.storage.clear_done_votes(&deps.session_id).await {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: the tally was not cleared for a restart; the next arrival may \
                 count votes cast before it"
            );
        }
    }
    // **The participant whose readiness ended a hold takes the turn it was
    // owed** (D4; EYES, A3 review) — directly, not whoever sits after the
    // anchor: they have had their say, and would spend a model turn reading the
    // hold notice before the rotation reached the late one. A RING turn, so the
    // anchor moves to it and the rotation carries on after it. A typed message
    // outranks it; the late participant is in the rotation by then either way.
    if let Some(id) = oriented_next.take().filter(|_| !user_spoke) {
        if let Ok(Some(p)) = deps.storage.participant_by_id(id).await {
            if *p.session_id == *deps.session_id
                && p.enabled
                && p.participation_mode == crate::storage::MODE_ACTIVE
                && !orienting_now(deps).contains(&p.id)
            {
                // One turn answers a summons of it too.
                summons.queue.retain(|queued| queued.participant_id != p.id);
                summons.anchor = Some(p.clone());
                *holder = Some(p);
                *epoch += 1;
                match start_turn(deps, holder, epoch, rx, deferred).await {
                    Dealt::Live => {}
                    Dealt::CannotComplete(reason) => unwind_wedged_turn(deps, holder, epoch, reason).await,
                    Dealt::NothingUnread => pass_empty_turn(deps, holder, *epoch, deferred).await,
                }
                return;
            }
        }
    }
    // **A summons pre-empts the ring step, and takes the turn INSTEAD of it.**
    // The step it displaces is not owed to anyone afterwards: the ring resumes
    // from the anchor, which this turn does not move, so nobody's place is lost
    // — the rotation is simply paused for one turn.
    if let Some((to, _incarnation_lease)) = hand_to_summoned(deps, &mut summons.queue).await {
        // No lap counting: a summoned turn is not a step through the ring, so
        // it cannot wrap one. No anchor update either — that IS the mechanism.
        *holder = Some(to);
        *epoch += 1;
        match start_turn(deps, holder, epoch, rx, deferred).await {
            Dealt::Live => {}
            Dealt::CannotComplete(reason) => unwind_wedged_turn(deps, holder, epoch, reason).await,
            Dealt::NothingUnread => pass_empty_turn(deps, holder, *epoch, deferred).await,
        }
        return;
    }
    // **Everyone the ring could deal has voted done, and someone is still
    // orienting** (D4; EYES, plan item 8). Consensus cannot form —
    // `all_active_voted_done` counts the orienting participant too, rightly,
    // or a session could settle without its reviewer — and a `Done` is not a
    // pass, so the all-pass yield never fires either. Stepping on would re-deal
    // the same done participant, one full-context model turn after another,
    // until the orienting one finished. Hold instead; its `Oriented` deals it.
    if !user_spoke && dealable_all_voted_done_while_orienting(deps).await {
        hold_for_orienting(
            deps,
            holder,
            epoch,
            held_for_orienting,
            staged_pending,
            OrientingHold::OthersIdle,
        )
        .await;
        return;
    }
    match hand_over(deps, current).await {
        // Nobody left to deal: everyone active is still orienting (D4). The
        // user's message waits in the channel; the first `Oriented` deals it.
        Handover::Orienting => {
            hold_for_orienting(
                deps,
                holder,
                epoch,
                held_for_orienting,
                staged_pending,
                OrientingHold::EveryoneOrienting,
            )
            .await;
        }
        // The ring could not be read. Keeping the holder AND the epoch is what
        // makes the retry in `hand_over`'s comment real: the same holder's
        // completion still matches, so it re-attempts the step. Overwriting
        // `holder` with `None` here instead would strand the cycle — every
        // later completion would fail the guard above, and nothing but another
        // user message would ever move it again.
        //
        // **On the reset path this leaves a user message half-applied, and that
        // is a decision rather than an oversight.** The tally is emptied above,
        // BEFORE the ring is read, so a failed read gives a cycle whose votes are
        // cleared but whose ring never went back to the front — and the previous
        // holder's completion is still live, so the retry it triggers is a STEP
        // from where the turn already was, not a second attempt at the reset.
        //
        // **A lap can be lost, and the way it is lost is this file's own hazard
        // reached down a second path.** An earlier draft priced this as a
        // misordering — every cursor is still behind the user's row, so whoever
        // is woken next reads it — and that is not the whole cost. On a
        // SUCCESSFUL reset the epoch moves, so the previous holder's completion
        // is discarded vote and all. On a held one it does not, so that
        // completion is accepted and its `done: true` — an opinion about a turn
        // that ended before the user spoke — is recorded into the tally the
        // reset just emptied. One more done vote and the cycle arrives, with the
        // participant that was mid-turn never woken for the message that was
        // supposed to restart it. `advance_turn` can empty a tally; it cannot
        // un-live a turn in flight.
        //
        // So a failed reset is NOT a reset. It is deliberately the safe half of
        // one, and both alternatives are still worse. Clearing only after a
        // successful hand-over leaves stale votes standing across a user message
        // on EVERY held reset rather than one, which is the false arrival this
        // file exists to prevent. Halting instead — the two lines of [`halt`] —
        // parks the session on a transient storage error with nothing to tell
        // the user it has yielded (see the notification gap in the module doc),
        // where this shape costs one lap of a ring that keeps moving.
        //
        // **Pinned**, by `a_failed_reset_clears_the_tally_but_leaves_the_turn_in_flight`
        // — both halves, and the lost lap. An earlier draft called this
        // unreachable from a test on the grounds that `Storage`'s pool is
        // private; the field is, but `Storage::pool` hands it out. See that test
        // for how the ring read is broken without breaking the clear.
        Handover::Held => {}
        Handover::To(next) => {
            // The D22-era "rotation reached a blocked participant" check lived
            // here, with the D31 busy-flag take-back it forced. Both are gone
            // (rc3 D35): a halt now parks dealing at the TOP of this function,
            // before any handover is minted — so no flag is ever set for a turn
            // that will be refused, and there is nothing to take back.
            // **The ring wrapped iff the participant taking the turn does not
            // sort strictly AFTER the one handing it on.** `next_in_ring` steps
            // by position through a ring ordered by `(turn_position, id)`, so
            // `ring[i] -> ring[i+1]` always moves that key forward and the only
            // step that does not is `ring[len-1] -> ring[0]`. A one-participant
            // ring steps to itself, where the key is EQUAL — hence `<=`, and
            // hence every turn of a solo ring is a whole lap, which is what "one
            // full pass over the active participants" means at N=1.
            //
            // Two steps deliberately do not count. A reset has no `current_key`:
            // it STARTS a stretch rather than closing a lap, and the counter was
            // just zeroed above. A `Handover::Held` never reaches this arm at
            // all, so a ring read that failed does not spend a lap.
            //
            // **One roster mutation under-counts by a lap, and it is left
            // under-counting on purpose.** If the holder is disabled mid-turn
            // and sat BEFORE `ring[0]` in the order, `next_in_ring` falls
            // through to its "first member sorting after `current`" arm, lands
            // on `ring[0]`, and the comparison below reads that as forward
            // motion rather than as the wrap it also is. The
            // alternative is tracking who has already held the turn this lap —
            // more state, for a backstop whose whole design is to sit well
            // above real work (~3.4× at N=2, ~1.7× at N=1; see
            // [`DEFAULT_ROUND_CAP_LAPS`] for why the margin depends on N).
            // Erring one lap LATE is the safe direction for a net that must
            // never fire on legitimate work.
            let wrapped = !user_spoke && match (current_key, next.as_ref()) {
                (Some(cur), Some(n)) => (n.turn_position, n.id) <= cur,
                _ => false,
            };
            if wrapped {
                *laps += 1;
                deps.storage.set_round_number(&deps.session_id, *laps).await;
                // **A lap in which nobody spoke is a lap that answered nothing**
                // (rc3 D27). Every active participant declined its turn, so the
                // session has nothing to do and the only party who can change
                // that is the user. Yield to them rather than asking the same
                // question again — each repetition is one full-context model
                // call per participant, and the round cap is five hours away.
                //
                // Checked BEFORE the cap because it is the more specific reason
                // and the one worth reporting: "everyone passed" tells the user
                // what to do next, where "500 laps" tells them something ran
                // away.
                //
                // NOT a consensus arrival, and the difference is the whole
                // design: consensus is every participant saying it is FINISHED,
                // which ends the work. This says nobody has anything to add
                // right now, which ends the LAP. A pass still casts no vote and
                // still clears nothing.
                if !*spoke_this_lap && !has_live_generation
                    && all_dealable_participants_passed(deps, passed_this_lap).await
                {
                    // **Not while someone is still orienting** (D4; EYES
                    // 28dca9fc). They have had no turn at all, so "every
                    // participant passed" is false — and a lone ready
                    // participant reaches this lap by itself: after its own
                    // work the ring re-deals it, its empty page is passed FOR
                    // it, and the lap is all passes. Hold instead; the late
                    // participant's `Oriented` deals it the work to read.
                    if !orienting_now(deps).is_empty() {
                        hold_for_orienting(
                            deps,
                            holder,
                            epoch,
                            held_for_orienting,
                            staged_pending,
                            OrientingHold::OthersIdle,
                        )
                        .await;
                        return;
                    }
                    passed_this_lap.clear();
                    halt(deps, holder, epoch).await;
                    // A watch's wake may have interrupted a countdown.
                    if let Some(bridge) = deps.bridge.as_ref() {
                        if let Some(by) = bridge.restore_released_halt(&deps.session_id).await {
                            // Latched as when it was declared, so a relay or a
                            // summons deals nothing under it either. A halt of
                            // the host's own never latched.
                            *halted_pending_user = by != "system";
                            debug!(session = %deps.session_id, laps = *laps,
                                "sequencer: a full lap of passes after a watch's wake; the halt it released stands again");
                            deliver_staged_if_pending(deps, staged_pending).await;
                            return;
                        }
                    }
                    announce_all_passed(deps).await;
                    // Every stop is a HALT (2026-08-15: "HALT means the floor
                    // is the user's") — the yield fills the session's halt
                    // slot so even the laziest stop has a banner. Agents are
                    // taught to pre-empt this generic reason with their own
                    // recap; this is the backstop for when nobody did.
                    if let Some(bridge) = deps.bridge.as_ref() {
                        // **NOT the place to name a stuck phase vote**, and the
                        // reason is a feature interaction worth stating: an
                        // all-pass lap means every ring participant passed, and
                        // a pass RETRACTS that participant's phase vote — so by
                        // the time this branch runs, `open_phase_vote` is
                        // necessarily `None`. Measured, not reasoned: a version
                        // of this that consulted it found zero votes remaining.
                        //
                        // The two sets coincide EXACTLY, which is what makes
                        // this "by construction" rather than "in practice":
                        // the completion handler sets `spoke_this_lap` for
                        // anything that is not `Passed` — `Done` included — so
                        // `!spoke_this_lap` holds if and only if every
                        // participant ended `Passed`, and the vote-retraction in
                        // `halted_on_consensus` retracts on exactly `Passed`
                        // (named, not line-cited: this file's own doc bans line
                        // numbers, and the two it carried here had rotted). A mixed lap
                        // (one `Done`, one `Passed`) would leave a vote standing
                        // and is the obvious counterexample; it cannot produce a
                        // silent lap, because the `Done` marks it spoken.
                        //
                        // Which is coherent — nobody who passed is asserting the
                        // phase should move — and it puts the escape valve on the
                        // ROUND CAP instead, where a deadlock that keeps talking
                        // leaves its votes standing.
                        bridge
                            .declare_host_halt(&deps.session_id, ALL_PASS_HALT.to_string())
                            .await;
                    }
                    debug!(
                        session = %deps.session_id,
                        laps = *laps,
                        "sequencer: a full lap of passes; the cycle yields to the user"
                    );
                    // A stop with a stage pending delivers it (round 12).
                    deliver_staged_if_pending(deps, staged_pending).await;
                    return;
                }
                // A new lap begins: whether anyone speaks in THIS one is a
                // fresh question.
                *spoke_this_lap = false;
                passed_this_lap.clear();
                let cap = round_cap_laps(deps);
                // `0` is off, and it is tested BEFORE the comparison rather than
                // folded into it: `*laps >= 0` is true on the very first lap, so
                // a cap of zero written as a plain comparison would halt the
                // session instantly — the exact inverse of what it means.
                if cap != 0 && *laps >= cap {
                    // The same yield the parked question and the spin halt take:
                    // clear the holder, bump the epoch, hand out no turn. The
                    // ring step that landed here is dropped with `next` — the
                    // cap fires INSTEAD of the turn it was about to start, not
                    // after it — and `halt` supplies the epoch bump that step
                    // would have made, so the numbering does not skip.
                    halt(deps, holder, epoch).await;
                    // D7: a visible row, not just a log line. Posted after the
                    // halt so the cycle is already yielded if the write fails —
                    // a session that halted with no row is a notification gap,
                    // where one that kept running because a row failed would be
                    // the backstop not backstopping.
                    announce_round_cap(deps, *laps).await;
                    // And the halt slot (2026-08-15): the cap's stop gets the
                    // same banner every other stop gets.
                    if let Some(bridge) = deps.bridge.as_ref() {
                        // **D36's escape valve, on the path where it can
                        // actually fire.** A phase-advance vote that deadlocks
                        // while participants keep TALKING leaves its votes
                        // standing and burns laps until the cap — this branch.
                        // (The all-pass yield above is the other way a deadlock
                        // ends, and it cannot carry this: a pass retracts the
                        // passer's vote, so a silent lap leaves nothing to
                        // report.)
                        //
                        // D36, the user's decision: the gate is the USER's, it
                        // stays blocking, and it never times out into advisory.
                        // So this names the deadlock and points at the control
                        // that resolves it. It does not force the advance — a
                        // timeout that advanced on its own is precisely what was
                        // rejected, because it converts a blocking review into
                        // an advisory one at lap N.
                        let stuck = deps.storage.open_phase_vote(&deps.session_id).await;
                        let reason = match stuck {
                            Ok(Some((target, voted, of))) => format!(
                                "The phase-advance vote is stuck at {voted} of {of} for \
                                 {target} after {laps} laps — the participants are still \
                                 talking and have not converged. Reply to break the tie, \
                                 or move the phase yourself in the session header.",
                                laps = *laps
                            ),
                            _ => round_cap_halt(*laps),
                        };
                        bridge.declare_host_halt(&deps.session_id, reason).await;
                    }
                    warn!(
                        session = %deps.session_id,
                        laps = *laps,
                        cap,
                        "sequencer: the round cap was reached; the cycle halts and yields to \
                         the user"
                    );
                    // A stop with a stage pending delivers it (round 12).
                    deliver_staged_if_pending(deps, staged_pending).await;
                    return;
                }
            }
            *holder = next;
            // **The ring moved, so the anchor moves with it — and this is the
            // only place it is written** but one: the turn owed to a participant
            // that finished orienting (D4), which is a ring turn dealt out of
            // order. Every other step through the rotation comes through this
            // arm; a summons deliberately does not, which is the whole of D17's
            // "resumes where it was".
            summons.anchor = holder.clone();
            // Every step, including a restart that lands on the same
            // participant. That case is exactly why the epoch exists.
            *epoch += 1;
            match start_turn(deps, holder, epoch, rx, deferred).await {
                Dealt::Live => {}
                Dealt::CannotComplete(reason) => {
                    unwind_wedged_turn(deps, holder, epoch, reason).await
                }
                Dealt::NothingUnread => pass_empty_turn(deps, holder, *epoch, deferred).await,
            }
        }
    }
}

/// Publish the epoch for the turn just handed out, then hand over the backlog.
///
/// Extracted so the ring step and a summons cannot start a turn DIFFERENTLY.
/// They already share the invariant that matters — publish the epoch before the
/// rows go out — and two copies of it are two things that can drift, with the
/// drift costing a participant every completion it ever sends.
async fn start_turn(
    deps: &SequencerDeps,
    holder: &Option<Participant>,
    epoch: &u64,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    deferred: &mut VecDeque<SequencerCommand>,
) -> Dealt {
    // The DEAL — the holder column + the busy mark — happens HERE, strictly
    // after every check that can refuse the turn (the halt latch, open gates,
    // the all-pass yield, the round cap). It lived in `hand_over`, which
    // marked the participant BEFORE those checks ran: a wrap that yielded
    // orphaned a busy flag for a turn no pump would ever run or clear, and
    // the input stayed locked under the yield notice (s-f6a441ff — the user
    // force-paused out of it, twice). A `None` holder still writes the
    // column — clearing it, nobody is active — and marks nobody. This also
    // means a SUMMONED turn is now recorded and marked like any other, which
    // the eager placement never did.
    hand_turn_to(deps, holder.as_ref(), *epoch).await;
    let Some(to) = holder.as_ref() else {
        return Dealt::Live;
    };
    // A new turn, so a new pass is legitimate again (rc3 D25). Cleared HERE
    // rather than when the participant passes, because the count has to survive
    // a turn that never ends — which is precisely the state it exists to bound.
    if let Some(bridge) = deps.bridge.as_ref() {
        bridge.clear_passes(&deps.session_id, &to.slug);
    }
    if !deps.epochs.contains_key(&to.id) {
        warn!(session = %deps.session_id, participant_id = to.id, epoch,
            "sequencer: participant has no epoch cell for its delivery");
    }
    deliver_backlog(deps, to, *epoch, rx, MAX_TURN_BATCHES, deferred).await
}

/// A turn was dealt and can never complete — unwind it, and DECLARE.
///
/// Every stop is a HALT (2026-08-15), and this is the stop nobody chose. Before
/// this existed the three ways to reach it — a participant whose stdin closed
/// under the deal, a page its own input refused as out-of-session, a backlog
/// that could not be read — each warned into the log and returned, leaving the
/// holder set, its busy flag up, the halt slot empty and the input locked. The
/// health dot did flip for a dead pump (`watchdog.rs`), and that is all: the
/// idle nudge cannot cover a wedge that reads Busy, so the session sat working
/// on a turn that had already failed, and the only way out was Pause plus a
/// SIGKILL.
///
/// Order is deliberate: clear the flag, unwind the ring, NULL the column, then
/// declare. Everything before the declaration is local, so a failed write leaves
/// a session that is merely stopped rather than one that is stopped and lying.
async fn unwind_wedged_turn(
    deps: &SequencerDeps,
    holder: &mut Option<Participant>,
    epoch: &mut u64,
    reason: String,
) {
    let Some(stuck) = holder.clone() else {
        return;
    };
    if let Some(activity) = &deps.activity {
        activity.clear_busy_for_epoch(&stuck.slug, Some(*epoch));
    }
    // Clears the holder, bumps the epoch, and NULLs the column — leaving a dead
    // participant named there is how a wedged session reads as working.
    halt(deps, holder, epoch).await;
    warn!(
        session = %deps.session_id,
        participant_id = stuck.id,
        slug = %stuck.slug,
        reason = %reason,
        "sequencer: a dealt turn cannot complete; unwinding and declaring the halt"
    );
    // A session already closed is not one to declare a halt on — the agents are
    // being killed on purpose and their stdin closing IS the teardown. Read
    // rather than assumed, and fail-open: an unreadable row declares, because a
    // spurious banner on a dying session costs less than a wedge with none.
    let closed = matches!(
        deps.storage.get_session(&deps.session_id).await,
        Ok(Some(s)) if s.closed_at.is_some()
    );
    if closed {
        return;
    }
    if let Some(bridge) = deps.bridge.as_ref() {
        bridge.declare_host_halt(&deps.session_id, reason).await;
    }
}

/// Re-read the gate latch when its seed failed, before a turn is dealt.
///
/// The seed's fail-open is deliberate (a set cannot express "unknown", and
/// failing closed would hold a session that may have no gates at all, with
/// nothing for the user to answer). What it left behind was a blind window: a
/// `SQLITE_BUSY`-class blip at ring start, storage healthy a moment later, and
/// the ring deals turns while a gate sits genuinely parked — narrow (a restart,
/// a pending gate, a transient error) and silent, which is the combination this
/// file keeps paying for.
///
/// So the not-knowing is carried in its own flag and answered before the first
/// deal instead of being folded into the set. No cost on the healthy path: the
/// flag is false and this returns without touching storage.
///
/// **A method rather than a free function taking the two halves separately**
/// (round 3). This is the one place that reads and writes BOTH the set and the
/// flag, and the old signature was the shape that let them be passed apart —
/// which is how they came to be two locals documented by one comment paragraph.
/// On `&mut self` there is no call site that can hand over one without the other.
impl RingState {
    async fn reseed_gates_if_needed(&mut self, deps: &SequencerDeps) {
        if self.hold_unread {
            match controllers_hold_stands(deps).await {
                Ok(stands) => {
                    self.halted_pending_user |= stands;
                    self.hold_unread = false;
                }
                Err(e) => warn!(session = %deps.session_id, error = %e, "sequencer: whether a controller holds the session still cannot be read; no turn is dealt"),
            }
        }
        if !self.gate_seed_failed {
            return;
        }
        match deps.storage.pending_gate_ids(&deps.session_id).await {
            Ok(ids) => {
                // Union, not replace: a `GateOpened` that arrived while the seed
                // was unknown is already in the set, and the durable rows are what
                // the seed would have found. Neither is a superset of the other.
                self.open_gates.extend(ids);
                self.gate_seed_failed = false;
                debug!(
                    session = %deps.session_id,
                    open_gates = self.open_gates.len(),
                    "sequencer: the gate latch reseeded after its failed read"
                );
            }
            Err(e) => warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: the gate latch still cannot be read; dealing without it"
            ),
        }
    }
}

/// A turn was dealt to a participant with nothing unread: pass it on.
///
/// The deal already marked the holder busy, and nothing went out — so, exactly
/// like a wedge, no completion can ever arrive. Unlike a wedge this is ordinary:
/// a peer turn spent entirely in tool calls leaves the next participant with an
/// empty page, because `channel_page` withholds every peer's
/// `tool_use`/`tool_result` and the reader's own rows. Halting on it would stop
/// the session on its most common shape.
///
/// So the ring mints the ending the design already has for "nothing to add"
/// (rc3 D25's PASS) and defers it to itself. That reuses the whole completion
/// path — the identity+epoch guard, the ring step, the wrap, the pass counting —
/// instead of adding a second way to move the rotation, and it is what bounds
/// the walk: an entire lap of empty pages sets nothing `spoke_this_lap`, so the
/// wrap fires the all-pass yield and the session halts with the banner it
/// already has.
async fn pass_empty_turn(
    deps: &SequencerDeps,
    holder: &Option<Participant>,
    epoch: u64,
    deferred: &mut VecDeque<SequencerCommand>,
) {
    let Some(to) = holder.as_ref() else {
        return;
    };
    // The pump clears busy at a real turn end. There is no pump in this one, so
    // the flag has to come down here or the input stays locked on a turn that
    // never ran.
    if let Some(activity) = &deps.activity {
        activity.clear_busy_for_epoch(&to.slug, Some(epoch));
    }
    debug!(
        session = %deps.session_id,
        participant_id = to.id,
        slug = %to.slug,
        epoch,
        "sequencer: nothing unread for the turn just dealt; passing it on"
    );
    deferred.push_back(SequencerCommand::TurnComplete {
        participant_id: to.id,
        epoch,
        ending: TurnEnding::Passed,
    });
}

/// Post the all-passed notice into the channel and tell the UI it landed.
///
/// **The post is the contract; the notification is the nicety.** D7 asks for a
/// row, and a row is what a reopened session, a scrollback and an agent's next
/// backlog all read. [`SequencerDeps::bridge`] only decides whether the chat
/// updates without waiting for the next refetch, so its absence is not a
/// failure and is not logged as one.
///
/// A failed WRITE is logged, and loudly: the cycle is already halted by then,
/// so what is lost is the only on-screen account of why — the notification gap
/// the module doc names, which is exactly what D7 exists to close.
///
/// (Round 10: this paragraph and the two above are `announce_round_cap`'s and
/// sat on `announce_all_passed` for a while — one function's doc merged onto
/// the other's; the round-cap function is documented below by reference to
/// this block, which the two share.)
///
/// Post the all-passed notice and tell the UI it landed (rc3 **D27**).
///
/// Mirrors [`announce_round_cap`], and for the same reason: a cycle that yields
/// with nothing on screen is a session the user reads as hung. The difference is
/// what it SAYS — a round cap reports something that ran away, this reports that
/// the participants are waiting on them, which is an instruction rather than an
/// alarm.
async fn announce_all_passed(deps: &SequencerDeps) {
    if crate::core::post_system_notice(
        &deps.storage,
        deps.bridge.as_deref(),
        &deps.session_id,
        MessageKind::SystemNotice,
        "Every participant passed this round — nobody has anything to add \
         without you. The cycle has yielded; send a message to resume.",
        None,
    )
    .await
    .is_none()
    {
        warn!(
            session = %deps.session_id,
            "sequencer: the cycle yielded on an all-pass lap but its notice was not \
             posted; the session has stopped with nothing on screen to say so"
        );
    }
}

/// Post [`round_cap_notice`] into the channel and tell the UI it landed (rc3
/// **D7**). The post-is-the-contract / notification-is-the-nicety and the
/// loud-on-failed-write reasoning are stated once, on [`announce_all_passed`].
async fn announce_round_cap(deps: &SequencerDeps, laps: u32) {
    // Host-authored (`origin = 'system'`, NULL participant, 0044) — the halt is
    // nobody's turn output, and there is no `system` roster row to attribute
    // it to.
    if crate::core::post_system_notice(
        &deps.storage,
        deps.bridge.as_deref(),
        &deps.session_id,
        MessageKind::SystemNotice,
        round_cap_notice(laps),
        None,
    )
    .await
    .is_none()
    {
        warn!(
            session = %deps.session_id,
            laps,
            "sequencer: the round cap halted the cycle but its notice was not posted; the \
             session has yielded with nothing on screen to say so"
        );
    }
}

/// Persist an ending independently of scheduling: a Pause replay still records
/// votes, but its pending user release must not be pre-empted by a consensus halt.
/// Returns whether the done-vote write succeeded.
async fn record_turn_ending(
    deps: &SequencerDeps,
    participant_id: i64,
    ending: TurnEnding,
) -> bool {
    let recorded = match ending {
        TurnEnding::Done => deps.storage.set_done_vote(participant_id, true).await,
        // Substantive output resets the tally for the WHOLE session, not just
        // for this participant. A done cast before this turn was a statement
        // about a session that no longer exists — see
        // `substantive_output_resets_the_tally` for the arithmetic that lets
        // one stale vote and one fresh one add up to an arrival nobody voted
        // for.
        TurnEnding::Spoke => deps.storage.clear_done_votes(&deps.session_id).await,
        // **A pass casts no vote, and RETRACTS its own.**
        //
        // Neither half is decoration. Casting nothing is what keeps a pass from
        // completing the tally, which is the whole point of the ending. The
        // retraction is what keeps a pass from completing it by ACCIDENT: the
        // vote column is per-participant and survives across rounds, so a
        // participant that voted done last round and passes this one would
        // still be counted as done, and the tally would complete on a turn
        // whose whole meaning was "not me". That path is reachable, not
        // theoretical — `a_pass_retracts_the_passers_own_stale_done_vote`
        // builds it out of two done votes and two passes.
        //
        // It retracts ONLY its own. Clearing the session (what `Spoke` does)
        // would make a pass behaviourally identical to the filler turn it
        // exists to replace: a participant with nothing to say would still be
        // wiping everyone else's converged votes, which is the second of the
        // two bad endings the design names.
        TurnEnding::Passed => deps.storage.set_done_vote(participant_id, false).await,
    };
    // **A pass retracts the passer's PHASE vote too, for the same reason and
    // with the same scope** (migration 0062). A phase vote outlives rounds
    // exactly as a done vote does, so a participant that voted to advance and
    // then passes would still be counted, and the phase could move on a turn
    // whose whole meaning was "not me".
    //
    // The reviewer's case for why this is not optional: the phase-doc AUTHOR can
    // withdraw by editing the doc — the fingerprint moves and every vote falls
    // away — but a reviewer never moves the fingerprint (its `<phase>-eyes`
    // notes are left out of the digest), since one participant
    // authors a phase chain. Without an explicit retraction a reviewer's vote
    // could be undone only by somebody else's edit, and the tally could complete
    // over a live objection.
    //
    // Its own only, exactly as above: clearing the session would let a
    // participant with nothing to say wipe everyone else's converged votes.
    if matches!(ending, TurnEnding::Passed) {
        if let Err(e) = deps.storage.retract_phase_votes(participant_id).await {
            warn!(
                session = %deps.session_id,
                participant_id,
                error = %e,
                "sequencer: phase vote not retracted on pass; the tally may be stale"
            );
        }
    }
    if let Err(e) = recorded {
        warn!(
            session = %deps.session_id,
            participant_id,
            ?ending,
            error = %e,
            "sequencer: done vote not recorded; continuing the cycle"
        );
        return false;
    }
    true
}

/// Record an ending, then halt if every active participant voted done.
/// A pass can reach consensus only if its participant left the active roster;
/// a storage failure cannot manufacture a vote or a halt.
async fn halted_on_consensus(
    deps: &SequencerDeps,
    holder: &mut Option<Participant>,
    epoch: &mut u64,
    participant_id: i64,
    ending: TurnEnding,
) -> bool {
    if !record_turn_ending(deps, participant_id, ending).await {
        return false;
    }
    match deps.storage.all_active_voted_done(&deps.session_id).await {
        Ok(true) => {
            halt(deps, holder, epoch).await;
            debug!(
                session = %deps.session_id,
                participant_id,
                "sequencer: every active participant voted done; the cycle yields to the user"
            );
            true
        }
        Ok(false) => false,
        Err(e) => {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: consensus read failed; continuing the cycle"
            );
            false
        }
    }
}

/// The boundary a staged message was waiting for has arrived: hand its
/// delivery to the app layer (it comes back as an ordinary `UserMessage`
/// milliseconds later and deals to the front). `false` when nothing is staged
/// — nothing fires.
///
/// **Every STOP the ring takes routes through here** (round 12): the consensus
/// arrival, the staged boundary itself, the spin halt, the all-pass yield, the
/// round cap, and the user-message reset. Until round 12 the spin halt did
/// not — it is the `if` and the staged boundary the `else if` of one chain —
/// so a participant that tripped the detector while the user had a message
/// staged left the flag set and the message stranded until the user typed
/// again, with the composer reading "Staged". The all-pass and cap arms are
/// reached from `advance_turn`, which the completion handler enters only
/// after its own staged check; they carry the call anyway, because a stop
/// that strands a staged send is the same defect whichever arm takes it.
/// `a_spin_halt_with_a_stage_pending_delivers_the_stage` pins the spin arm.
async fn deliver_staged_if_pending(deps: &SequencerDeps, staged: &mut StagedResponse) -> bool {
    if !std::mem::take(&mut staged.queued) {
        return false;
    }
    if let Some(bridge) = &deps.bridge {
        staged.delivery = bridge.notify_staged_delivery_due(&deps.session_id);
    }
    true
}

#[derive(Default)]
struct StagedResponse {
    queued: bool,
    // The app owns this boundary until its release reaches the ring. A lost
    // notification drops the last strong reference and cannot hold future wakes.
    delivery: std::sync::Weak<std::sync::atomic::AtomicBool>,
}

impl StagedResponse {
    fn delivering(&self) -> bool {
        self.delivery.upgrade().is_some_and(|done| !done.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// Take the turn out of flight. **This is the whole of a halt** — no event, no
/// marker, no vote touched.
///
/// One function for both reasons the cycle can yield ([`halted_on_consensus`]
/// and [`SequencerCommand::HaltDeclared`]) so they cannot drift apart. They
/// differ in what leads here, not in what a halted cycle IS.
///
/// Both lines are load-bearing, but for DIFFERENT reasons — remove either and a
/// test fails, and it is worth saying which, because only one of the two catches
/// is about the guard:
///
/// - **the holder clear shuts the other delivery door.**
///   [`SequencerCommand::ParticipantJoined`] delivers on arrival whenever the
///   holder is the participant that joined, so a halt that moved only the epoch
///   would still feed a respawn arriving mid-halt.
///   `cursors_do_not_advance_once_the_cycle_has_yielded` probes exactly that with a join;
///   drop `*holder = None` and it fails on the wire. `None` is also what
///   `next_active_participant` reads as "reset to the front", so the user
///   message that ends the halt starts the next cycle where a fresh session
///   would, tally clear included;
/// - **the epoch bump is belt and braces on the discard path.** The module doc
///   says so of the consensus halt and it is no different here: with the holder
///   gone, `TurnComplete`'s identity compare already rejects every later
///   completion unaided. What actually goes red without the bump is the epoch
///   NUMBERING — `a_parked_question_finishes_the_lap_then_halts` names the
///   epochs it completes, and a halt that skipped the bump mints one fewer, so
///   the test's last completion names a turn that was never handed out. A real
///   failure, but an arithmetic one; do not read it as the guard being pinned
///   from both sides.
async fn halt(deps: &SequencerDeps, holder: &mut Option<Participant>, epoch: &mut u64) {
    *holder = None;
    *epoch += 1;
    // **And the COLUMN, which is what everything outside this task reads.**
    // `halt` cleared the holder this task carries and nothing else, so after a
    // consensus / all-pass / cap / parked-question halt
    // `sessions.current_turn_participant_id` still named the last holder: a
    // YIELDED session read as one still working on that participant's turn.
    // Third instance of one pattern (2026-08-13: the capped-halt row, the close
    // epilogue's silent skip, this) — bot-hq keeps producing ending states
    // indistinguishable from a different one, and the column is the cheapest of
    // them to close. Best-effort by construction: `set_current_turn` warns and
    // moves on, so a failed write costs a UI hint, never a turn.
    deps.storage.set_current_turn(&deps.session_id, None).await;
}

/// Where a ring step landed.
enum Handover {
    /// The turn moved. `None` inside means nobody is active — "nobody to wake",
    /// and NOT a consensus test; see the module doc.
    To(Option<Participant>),
    /// The rotation could not be read, so the turn stays exactly where it was —
    /// holder and epoch both. A separate variant rather than echoing the
    /// current holder back, because the caller cannot tell those apart on the
    /// reset path: a user message passes `None` as the current holder, so
    /// "unchanged" and "reset to nobody" would be the same value.
    Held,
    /// Participants are active, but every one of them is still orienting (D4):
    /// nobody to deal NOW, which is a hold until one of them is ready — never
    /// the empty rotation `To(None)` reports.
    Orienting,
}

/// Who the user summoned, and where the rotation sits (rc3 D17).
///
/// **`anchor` is the last participant to hold a RING turn, and a summoned turn
/// does not move it.** That one rule is what makes a mention an insertion rather
/// than a reset: the ring always steps from the anchor, so after the summoned
/// participant has spoken the rotation carries on from exactly where it was
/// interrupted. Stepping from the HOLDER instead would work identically for
/// ordinary turns and silently reorder the ring around every summons — and for
/// an `on_mention` participant, which is not in the rotation at all, "one place
/// along from here" has no answer.
#[derive(Default)]
struct Summons {
    /// Participant ids the user named, in the order written. One turn each,
    /// popped as the ring hands them out.
    queue: VecDeque<QueuedSummon>,
    /// The last ring turn's holder. `None` is the front of the rotation.
    anchor: Option<Participant>,
}

struct QueuedSummon {
    participant_id: i64,
    incarnation: Option<Arc<crate::agents::incarnation::Incarnation>>,
    guard: Option<RetryGuard>,
}

/// What makes a [`SequencerCommand::GateRetry`] expire.
#[derive(Debug, Clone, Copy)]
struct RetryGuard {
    generation: u64,
    failed_epoch: u64,
}

impl RetryGuard {
    /// Paused since, or a newer turn dealt to `slug`: the retry is not due.
    fn expired(&self, deps: &SequencerDeps, slug: &str) -> bool {
        deps.activity.as_ref().is_some_and(|a| {
            a.is_paused()
                || a.pause_generation() != self.generation
                || a.prompt_gate.last_dealt(slug) > self.failed_epoch
        })
    }
}

impl QueuedSummon {
    fn user(participant_id: i64) -> Self { Self { participant_id, incarnation: None, guard: None } }
    fn is_live(&self) -> bool { self.incarnation.as_ref().is_none_or(|i| i.is_active()) }
}

/// Hand the turn to the next participant the user summoned, if there is one.
///
/// Pops until it finds one that can actually take a turn, so a participant that
/// was disabled or removed between the mention and the turn is skipped rather
/// than freezing the cycle on an id with no process behind it. Returns `None`
/// when the queue is empty or holds nothing live, which is the caller's signal
/// to step the ring normally.
///
/// **A read failure drops the summons rather than holding the turn**, which is
/// the opposite of [`hand_over`]'s choice and deliberately so: `hand_over`
/// holding means "retry the step", and a retry is reachable there because the
/// same holder's next completion re-attempts it. Here there is nothing to
/// retry from — the queue entry is already popped — and holding the turn for a
/// summons that cannot be read would strand the session on a transient error.
/// The ring still moves; the user's message still lands, one turn later, on
/// whoever the rotation reaches.
/// Does the summons queue hold an entry the ring could honour — a live
/// incarnation naming an enabled participant of THIS session? The boot-end
/// deal (feedback #138) asks this BEFORE stepping, because `advance_turn` with
/// nothing honourable queued steps the ring itself and would deal an
/// unsolicited turn into a session with no task (rc3 D29). Read-only: the
/// entries are judged, dropped or served by [`hand_to_summoned`] at the deal.
async fn has_honourable_summons(deps: &SequencerDeps, queue: &VecDeque<QueuedSummon>) -> bool {
    for summon in queue.iter().filter(|s| s.is_live()) {
        if let Ok(Some(p)) = deps.storage.participant_by_id(summon.participant_id).await {
            if *p.session_id == *deps.session_id && p.enabled && !summon.guard.is_some_and(|g| g.expired(deps, &p.slug)) {
                return true;
            }
        }
    }
    false
}

async fn hand_to_summoned(deps: &SequencerDeps, queue: &mut VecDeque<QueuedSummon>)
    -> Option<(Participant, Option<tokio::sync::OwnedRwLockReadGuard<()>>)> {
    // D4: a summoned participant that is still orienting keeps its place in the
    // queue — the user asked for it by name — and is served once it is ready.
    let orienting = orienting_now(deps);
    let mut still_reading = VecDeque::new();
    let mut found = None;
    while let Some(summon) = queue.pop_front() {
        let lease = match summon.incarnation.as_ref() {
            Some(incarnation) => match incarnation.enter_owned().await {
                Some(lease) => Some(lease),
                None => continue,
            },
            None => None,
        };
        let id = summon.participant_id;
        if orienting.contains(&id) {
            still_reading.push_back(summon);
            continue;
        }
        match deps.storage.participant_by_id(id).await {
            Ok(Some(p)) if summon.guard.is_some_and(|g| g.expired(deps, &p.slug)) => {
                debug!(session = %deps.session_id, slug = %p.slug, "sequencer: a prompt-gate retry expired at its claim (paused, or a newer turn dealt)");
            }
            Ok(Some(p)) if *p.session_id == *deps.session_id && p.enabled => {
                debug!(
                    session = %deps.session_id,
                    participant_id = p.id,
                    slug = %p.slug,
                    queued = queue.len(),
                    "sequencer: the user summoned this participant; it takes the next turn"
                );
                // COMPUTE only (round 12): the deal — the holder column + the
                // busy mark — happens in `start_turn`, which the caller runs
                // on the participant returned here. This used to deal as well,
                // so a summoned turn wrote the column twice and marked busy
                // twice (the eager placement `hand_over` also shed, s-f6a441ff).
                found = Some((p, lease));
                break;
            }
            // Every remaining case is "the summons cannot be honoured": no such
            // row, another session's row (which delivering into would wire one
            // session's text to another's process), a disabled row, or a read
            // that failed. None of them is worth stopping the session over.
            other => {
                warn!(
                    session = %deps.session_id,
                    participant_id = id,
                    reason = match other {
                        Ok(None) => "no such participant",
                        Ok(Some(_)) => "not a live participant of this session",
                        Err(_) => "the roster could not be read",
                    },
                    "sequencer: a summons was dropped"
                );
            }
        }
    }
    // Back at the FRONT, in the order the user named them: they were ahead of
    // anything still queued behind the one served.
    while let Some(id) = still_reading.pop_back() {
        queue.push_front(id);
    }
    found
}

/// Has everyone the ring could deal voted done while someone is still orienting
/// (D4)? `false` whenever nobody is orienting — the ordinary consensus path —
/// and on a roster read that fails, where stepping on is the pre-D4 behaviour.
async fn dealable_all_voted_done_while_orienting(deps: &SequencerDeps) -> bool {
    let orienting = orienting_now(deps);
    if orienting.is_empty() {
        return false;
    }
    match deps.storage.participants_for_session(&deps.session_id).await {
        Ok(roster) => {
            let dealable: Vec<&Participant> = roster
                .iter()
                .filter(|p| {
                    p.enabled
                        && p.participation_mode == crate::storage::MODE_ACTIVE
                        && !orienting.contains(&p.id)
                })
                .collect();
            // At least one, or "all" is vacuous: an all-orienting ring is
            // `Handover::Orienting`'s case, not a consensus.
            !dealable.is_empty() && dealable.iter().all(|p| p.done_vote)
        }
        Err(e) => {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: roster read failed; not holding for an orienting participant"
            );
            false
        }
    }
}

/// Why the ring is holding for an orienting participant (D4) — the two cases
/// say different things to the user.
enum OrientingHold {
    /// Everyone active is still orienting: nobody at all can take the turn.
    EveryoneOrienting,
    /// Everyone else is done for now — voted done, or passed a whole lap; the
    /// orienting participant's turn is owed.
    OthersIdle,
}

/// Hold the turn for a participant still orienting (D4): take it out of flight
/// like any halt, arm the wake [`SequencerCommand::Oriented`] reads, and say so
/// once per hold, so the user sees why nothing is moving.
async fn hold_for_orienting(
    deps: &SequencerDeps,
    holder: &mut Option<Participant>,
    epoch: &mut u64,
    held: &mut bool,
    staged_pending: &mut StagedResponse,
    why: OrientingHold,
) {
    halt(deps, holder, epoch).await;
    // A hold is a stop, and a stop with a stage pending delivers it (round 12).
    deliver_staged_if_pending(deps, staged_pending).await;
    if *held {
        return;
    }
    *held = true;
    let waiting: Vec<String> = match deps.storage.participants_for_session(&deps.session_id).await {
        Ok(roster) => {
            let orienting = orienting_now(deps);
            roster
                .into_iter()
                .filter(|p| orienting.contains(&p.id))
                .map(|p| p.slug.to_string())
                .collect()
        }
        Err(_) => Vec::new(),
    };
    let who = if waiting.is_empty() {
        "a participant".to_string()
    } else {
        waiting.join(", ")
    };
    let notice = match why {
        OrientingHold::EveryoneOrienting => format!(
            "[System: every participant is still orienting after boot ({who}) — the next \
             turn goes to the first one ready.]"
        ),
        OrientingHold::OthersIdle => format!(
            "[System: nobody else has anything to add right now; waiting for {who} to finish \
             orienting — the next turn goes to them when ready. Send a message to go on without \
             waiting.]"
        ),
    };
    if crate::core::post_system_notice(
        &deps.storage,
        deps.bridge.as_deref(),
        &deps.session_id,
        MessageKind::SystemNotice,
        notice,
        None,
    )
    .await
    .is_none()
    {
        warn!(
            session = %deps.session_id,
            "sequencer: holding for an orienting participant, but the notice was not posted"
        );
    }
}

/// Step the ring past `current`. Delivery is the caller's next move, not this
/// function's, so a failed step cannot half-deliver.
///
/// `current == None` resets to the front of the rotation, which is what a user
/// message with nobody named does.
async fn hand_over(deps: &SequencerDeps, current: Option<&Participant>) -> Handover {
    // D4: a participant still orienting is not dealt — the step passes over it
    // as if it were not in the rotation yet.
    let orienting = orienting_now(deps);
    let next = match deps
        .storage
        .next_active_participant_excluding(&deps.session_id, current, &orienting)
        .await
    {
        Ok(next) => next,
        // The ring is a roster read, so a failure here is a storage problem,
        // not an empty rotation. Holding the turn where it is keeps the two
        // apart: a later completion from the same holder retries the step,
        // whereas reporting "nobody is active" would reset the cycle on the
        // next user message. `Held` is what makes that retry reachable — see
        // `advance_turn`, which leaves the epoch alone for it.
        Err(e) => {
            warn!(
                session = %deps.session_id,
                error = %e,
                "sequencer: ring read failed; holding the turn where it is"
            );
            return Handover::Held;
        }
    };
    if next.is_none() && !orienting.is_empty() {
        // Nobody dealable — but if the full rotation has someone, they are all
        // still orienting, and that is a hold rather than an empty rotation.
        match deps.storage.next_active_participant(&deps.session_id, current).await {
            Ok(Some(_)) => {
                debug!(
                    session = %deps.session_id,
                    "sequencer: everyone active is still orienting; holding the turn"
                );
                return Handover::Orienting;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    session = %deps.session_id,
                    error = %e,
                    "sequencer: ring read failed; holding the turn where it is"
                );
                return Handover::Held;
            }
        }
    }
    if next.is_none() {
        // Nobody active. NOT a consensus test — see the module doc; consensus
        // is `all_active_voted_done`, asked in `halted_on_consensus` before the
        // caller ever gets here.
        debug!(
            session = %deps.session_id,
            "sequencer: no active participant to hand the turn to"
        );
    }
    // COMPUTE only — the deal (`hand_turn_to`: the holder column + the busy
    // mark) moved to `start_turn` (s-f6a441ff). Dealing here meant the mark
    // landed BEFORE the caller's wrap checks: an all-pass yield or a round cap
    // then refused the turn it had already marked, and the flag — set for a
    // turn no pump would ever run, so no pump would ever clear — locked the
    // input under a "send a message to resume" notice until the user
    // force-paused. `an_all_pass_yield_leaves_the_input_open` reproduces it.
    Handover::To(next)
}

/// Hand the turn to `next` — record WHO holds it, and mark it WORKING.
///
/// **One function because it is one event.** Recording the holder (rc3 D19b) and
/// marking it busy are the same fact stated to two readers: the UI's roster, and
/// the chat input's lock. They were separate once and only one of them existed —
/// `set_current_turn` was written and the busy flag was not, which is the whole
/// of the input-unlocks-mid-cycle defect. The CL's remedy for a two-halves join
/// is to extract it somewhere a test can call, and this is that place: the one
/// call site (`start_turn` — the summons and the ring step both flow into it
/// since round 12) is one line, so a future edit cannot move one half without
/// the other. `the_deal_has_exactly_one_site` pins the count.
///
/// `None` marks nobody, deliberately — but **be exact about when it is
/// reached**, because an earlier draft of this comment was not. It said `None`
/// is "a HALT — consensus, a parked question, the round cap", and that is
/// FALSE: [`halt`] only clears the local holder and bumps the epoch, it never
/// calls this. The one reachable `None` is [`hand_over`]'s nobody-active arm.
///
/// That gap — after a real halt the column still named the last holder, so a
/// yielded session read as working — was CLOSED on 2026-08-16 (`92eeba5`), the
/// way this comment predicted: `deps` threaded into [`halt`], which now NULLs
/// the column itself on every halt path. So a `None` here is no longer the only
/// way the column comes down, and the ending state stopped being
/// indistinguishable from a different one (the same shape as D7's capped-halt
/// row and the close epilogue's silent skip arms).
///
/// The INPUT LOCK is unaffected either way, and that is worth separating: the
/// pump clears each participant's busy flag at its own turn end, so after a halt
/// every flag is clear, the session derives `Idle`, and the input unlocks. That
/// is the unlock condition and it needs no code of its own —
/// `a_halt_leaves_nobody_busy` pins it. (True only because this function is the
/// ONE busy-true writer on the TURN path — the boot lock in `session.rs` marks
/// participants busy while they orient, and each pump clears its own at boot end
/// (rc3 D29) — `AppState::broadcast` used to pre-mark every agent, and
/// a pre-mark on a participant a halt stopped the ring before reaching had no
/// turn end to clear it — s-ff729daa, the input locked under the HALT banner.
/// `broadcast_marks_nobody_busy` in core::state pins that loop deleted.)
///
/// **This closes a wedge, not just a cosmetic lock.** A message typed while a
/// turn is in flight lands on the holder's stdin mid-turn; the pump binds its
/// epoch at turn-OPEN, so the completion that follows carries the pre-reset
/// epoch and is discarded — and the discard arm does not step the ring. The
/// pump has cleared its state, the cursor is already past the message, and the
/// loop waits in `rx.recv()` with no timeout, so nothing can produce the epoch
/// the ring is now waiting on. The only exit is another user message, which is
/// the same action that caused it. Holding the lock for the whole cycle makes
/// that landing unreachable by construction.
///
/// What this does NOT do is clear the PREVIOUS holder. The pump owns that, at
/// its own turn end, and it stays there: moving the clear here would close the
/// sub-second gap between a completion and the next handover, and buy a wedge
/// for it — a completion that never arrives would leave the flag set and the
/// input locked forever — the hazard the pre-D19 fan-out (`send_to_all`, since
/// deleted) had already paid for once. That gap CAN be typed into, and harmlessly: no
/// turn is in flight there, so the message takes the designed fresh-turn path
/// rather than landing mid-turn. A permanently locked input is worse than a
/// window whose worst case is the intended behaviour.
async fn hand_turn_to(deps: &SequencerDeps, next: Option<&Participant>, epoch: u64) {
    // Say who holds it. The ring has always known; the column that exists to
    // report it was never written, so the UI could not tell a participant
    // waiting its turn from one that had died.
    let first_driver_turn = deps.storage
        .set_current_turn(&deps.session_id, next.map(|p| p.id))
        .await;
    if first_driver_turn {
        if let Some(bridge) = &deps.bridge {
            bridge.notify_project_driver_worked();
        }
    }
    if let (Some(activity), Some(p)) = (&deps.activity, next) {
        activity.mark_busy_for_epoch(&p.slug, epoch);
    }
    // A deal used to be SILENT in the log — the s-f6a441ff dissection spent an
    // hour proving a busy flag near a yield could not have come from here,
    // because nothing recorded whether it had. Every deal says so now.
    if let Some(p) = next {
        debug!(
            session = %deps.session_id,
            participant_id = p.id,
            slug = %p.slug,
            epoch,
            "sequencer: turn dealt"
        );
    }
}

/// What a deal left behind: whether the turn it fed can still end.
///
/// The ring steps on a completion, and a completion can only come from a
/// participant that received something. So every way a drain can end without
/// rows going out is a turn that is dealt, marked busy, and unable to complete —
/// and until this type existed each of those paths `warn!`ed and returned,
/// leaving the holder set, the busy flag up, no halt slot filled and nothing to
/// clear either. The only exit was a Pause and a SIGKILL.
#[derive(Debug, PartialEq, Eq)]
enum Dealt {
    /// Rows went out, or the drain stopped for a reason that owns the next step
    /// itself (a supersede, a declared halt, a pause, session end).
    Live,
    /// The turn can never complete. The string is the halt reason the user
    /// reads — every stop is a HALT, including the stop nobody chose.
    CannotComplete(String),
    /// The participant had nothing unread, so nothing went out and there is no
    /// turn for it to end.
    ///
    /// **Not a wedge, and not a halt.** A page excludes the reader's own rows
    /// and every peer's `tool_use`/`tool_result` (`channel_page`), so a peer
    /// turn spent entirely in tools legitimately leaves the next participant
    /// with nothing to answer. Halting there would stop the session on its most
    /// ordinary shape. The ring passes the turn on instead — the ending the
    /// design already has for "nothing to add" (rc3 D25).
    NothingUnread,
}

/// Why a drain stopped before the end of its page.
enum Stop {
    /// A user message arrived: the ring is about to reset, so the turn being
    /// fed is superseded. Already pushed onto the deferred queue.
    Superseded,
    /// A halt was declared: the cycle is about to halt, so there is no turn
    /// left to feed. Already pushed onto the deferred queue.
    Halted,
    /// The cycle was paused: the participant being fed is the one the user just
    /// stopped, so there is no-one left to feed either. Pushed onto the FRONT of
    /// the deferred queue rather than the back — see the drain's own arm.
    Paused,
    /// The control channel closed — session end.
    SessionEnd,
    /// `deliver_batch` returned `false`.
    Unreachable,
}

/// Hand `to` everything it has not read, and record what it got.
///
/// Drains rather than delivering one page — see "how far a turn reads" in the
/// module doc.
/// `max_batches` is [`MAX_TURN_BATCHES`] on every production path; it is a
/// parameter so the cap's own behaviour can be exercised without a 6,401-row
/// fixture. The caller that does that is
/// `the_batch_cap_hands_over_with_the_remainder_still_past_the_cursor`, which
/// calls this function directly — the loop above has no way to pass anything
/// but the constant.
///
/// **Each page is ONE write.** See "one turn, one write" in the module doc for
/// why, and for what that costs the `Stop` arms below.
///
/// Commands that arrive mid-drain go onto `deferred` — see "the drain does not
/// hold the command channel shut" in the module doc for which of them also END
/// the drain and which are merely set aside.
async fn deliver_backlog(
    deps: &SequencerDeps,
    to: &Participant,
    epoch: u64,
    rx: &mut mpsc::Receiver<SequencerCommand>,
    max_batches: usize,
    deferred: &mut VecDeque<SequencerCommand>,
) -> Dealt {
    let Some(input) = deps.inputs.get(&to.id) else {
        warn!(
            session = %deps.session_id,
            participant_id = to.id,
            slug = %to.slug,
            "sequencer: the participant holding the turn has no stdin; delivering nothing \
             and the cycle stops here until one arrives"
        );
        // Deliberately NOT a wedge: this participant has no live process yet,
        // and `SequencerCommand::ParticipantJoined` is the documented way the
        // cycle un-freezes when one arrives. Halting here would turn a
        // recoverable wait into the user's problem.
        return Dealt::Live;
    };
    for batch in 0..max_batches {
        let mut page = match deps.storage.unread_for_participant(to.id).await {
            Ok(page) => page,
            Err(e) => {
                warn!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    error = %e,
                    "sequencer: backlog read failed"
                );
                // Same wedge class as an unreachable stdin, one layer down: the
                // turn is dealt and marked, and nothing it could complete on
                // ever reached it.
                return Dealt::CannotComplete(format!(
                    "{}'s turn could not be read from the channel ({e}). The turn was \
                     dealt but nothing reached them, so nothing can end it. Send a \
                     message to deal a fresh turn.",
                    to.slug
                ));
            }
        };
        if page.rows.is_empty() {
            // **Only the FIRST page can mean "nothing to say".** A later empty
            // page means the drain finished — the rows went out on the pages
            // before it, and the turn will end on them. Keying this on the
            // batch index is what keeps the pass from firing on a participant
            // that was just fed.
            return if batch == 0 {
                Dealt::NothingUnread
            } else {
                Dealt::Live
            };
        }
        let total = page.rows.len();
        if let Some(bridge) = &deps.bridge {
            bridge.mark_carried(&deps.session_id, &mut page);
        }
        // `from_row` is what makes a row READ BACK deliverable: receipts are
        // otherwise minted only by the INSERT, and every row written before a
        // restart is only ever available this way.
        //
        // Built for the WHOLE page up front, because the page is what goes out
        // — see "one turn, one write" in the module doc. That holds a page of
        // cloned bodies alongside `page.rows` rather than one at a time; the
        // total clone count is what it always was, and the page is already
        // bounded at `UNREAD_BATCH_LIMIT`.
        let receipts: Vec<PersistedMessage> =
            page.rows.iter().map(PersistedMessage::from_row).collect();
        // The reviewer's turn digest (feedback #76): its peers' CL and
        // session-doc writes and the gates resolved since its last turn, in
        // front of the FIRST page only — not a row, so nobody else reads it.
        // Its window is committed only once the page lands, below.
        let digest = match (batch, deps.bridge.as_ref()) {
            (0, Some(bridge)) => bridge.turn_digest(&deps.session_id, &to.slug, to.id).await,
            _ => None,
        };
        // Before the rows, what the participant wrote and nobody was shown
        // (feedback #244), when no tool call has told it. The count is taken
        // off only once the page lands, below.
        let unposted = (batch == 0).then(|| deps.storage.unposted(&deps.session_id, &to.slug)).flatten();
        // And before all of it, why bot-hq ended this participant's last turn
        // (`agents::turn_cut`): its own context shows only that it was cut.
        let cuts = if batch == 0 { deps.storage.turn_cuts(&deps.session_id, &to.slug) } else { Vec::new() };
        let preface = {
            let parts: Vec<String> = crate::agents::turn_cut::text(&cuts)
                .into_iter()
                .chain(digest.iter().map(|d| d.text.clone()))
                .chain(unposted.as_ref().map(|count| crate::agents::handoff::unposted_text(count.chars)))
                .collect();
            (!parts.is_empty()).then(|| parts.join(crate::storage::WIRE_JOIN))
        };
        // The prompt gate (#216) recognises this page by the id its first
        // line carries when the participant's hook asks, and accepts it when
        // the runtime echoes that id — recorded BEFORE the write, so the hook
        // it triggers cannot race ahead of the record. Only a runtime whose
        // hook asks gets the line.
        let page_id = deps
            .activity
            .as_ref()
            .filter(|activity| activity.prompt_gate.gated(&to.slug))
            .map(|activity| {
                let id = uuid::Uuid::new_v4();
                let text = crate::agents::spawn::turn_page_text(Some(&id), preface.as_deref(), &receipts);
                activity.prompt_gate.record_dealt(&to.slug, epoch, &id.to_string(), &text);
                id
            });
        let mut landed: Vec<(i64, Option<&str>)> = Vec::with_capacity(total);
        let mut stop: Option<Stop> = None;
        // Which turn received which rows: whether they were READ is known when
        // that turn ends. Recorded as the page is handed over, because its
        // reader can end the turn before anything below has run.
        let handing_over = || {
            if let Some(bridge) = deps.bridge.as_ref() {
                bridge.note_rows_dealt(&deps.session_id, to.id, epoch, receipts.iter().map(PersistedMessage::message_id));
            }
        };
        // ONE write for the whole page, retried until it lands or a command
        // takes precedence — see "one turn, one write" in the module doc.
        loop {
            tokio::select! {
                // Commands first. Both futures here are cancel-safe —
                // `recv` by documentation, and a dropped `Sender::send`
                // enqueues nothing — so the losing branch costs at most a
                // re-attempt of the same page, never a half-written one.
                // Biased so a command already waiting always wins: the
                // whole point is that a full stdin cannot hide it.
                biased;
                cmd = rx.recv() => match cmd {
                    Some(cmd @ SequencerCommand::SessionEnded(_)) => {
                        deferred.push_front(cmd);
                        stop = Some(Stop::SessionEnd);
                        break;
                    }
                    Some(cmd @ SequencerCommand::UserMessage { restarts_rotation: true, .. }) => {
                        deferred.push_back(cmd);
                        stop = Some(Stop::Superseded);
                        break;
                    }
                    // An answer is not an interrupt. Finish the delivery it
                    // raced, then let the ring retain it for that turn's end.
                    // Stopping here can leave a live holder with no input and
                    // therefore no completion capable of releasing the answer.
                    Some(cmd @ SequencerCommand::UserMessage { restarts_rotation: false, .. }) => {
                        deferred.push_back(cmd);
                    }
                    // Deferred like the user message, and for the same
                    // reason: the ACT is the loop's, not this function's.
                    // Ending the drain here is what makes the yield
                    // immediate; see the module doc for what stopping costs
                    // against what finishing would.
                    //
                    // **Only when it is THIS participant that parked** (rc3
                    // D22). A park used to stop the cycle wherever it stood,
                    // so cutting any drain short was right. It now ends only
                    // the ASKER's turn — so a park naming somebody else
                    // leaves this turn live, and stopping its drain would
                    // hand it a partial backlog for no reason. The command is
                    // still deferred either way; the loop decides.
                    Some(cmd @ SequencerCommand::HaltDeclared { .. }) => {
                        let mine = matches!(
                            cmd,
                            SequencerCommand::HaltDeclared { participant_id }
                                if participant_id == Some(to.id)
                        );
                        deferred.push_back(cmd);
                        if mine {
                            stop = Some(Stop::Halted);
                            break;
                        }
                    }
                    // Ends the drain like the two above, and for the same
                    // reason the park does: the participant being fed is the
                    // one the user just stopped, so every further row goes
                    // into a buffer in front of a process that is not
                    // reading, and `deliver` PARKS when it fills — until the
                    // user unpauses. A pause that waits out the user before
                    // taking effect is not a pause.
                    //
                    // **`push_front`, unlike every other deferral here, and
                    // that asymmetry is the decision.** Arrival order is the
                    // rule everywhere else in this loop, and it costs a
                    // parked question at most one extra wake (the module doc
                    // prices it). It costs a pause the whole semantic: a
                    // `TurnComplete` set aside a moment ago would be
                    // dispatched first, step the ring, and start a fresh turn
                    // in a session the user has stopped — and unlike the
                    // park's extra wake there is no user answer coming to end
                    // it, only a Resume the user has not sent yet. So the
                    // pause takes effect where it was READ rather than where
                    // it would have been dispatched, and everything the drain
                    // had merely set aside waits behind it.
                    Some(cmd @ SequencerCommand::Pause) => {
                        deferred.push_front(cmd);
                        stop = Some(Stop::Paused);
                        break;
                    }
                    // Set aside and re-attempt this page. Deferring rather
                    // than acting is what keeps the drain-before-handover
                    // rule true.
                    Some(cmd) => deferred.push_back(cmd),
                    None => {
                        stop = Some(Stop::SessionEnd);
                        break;
                    }
                },
                landed_ok = input.deliver_turn_page(
                    preface.as_deref(), &receipts,
                    Some(crate::agents::spawn::PageEpoch {
                        number: epoch, cell: deps.epochs.get(&to.id).map(Arc::as_ref), id: page_id, handing_over: Some(&handing_over),
                    }),
                ) => {
                    if !landed_ok {
                        stop = Some(Stop::Unreachable);
                        break;
                    }
                    if batch == 0 {
                        if let Some(bridge) = deps.bridge.as_ref() {
                            bridge.clear_host_halt_after_delivery(&deps.session_id).await;
                        }
                    }
                    if !cuts.is_empty() {
                        deps.storage.settle_turn_cuts(&deps.session_id, &to.slug, &cuts);
                    }
                    if let Some(told) = &unposted {
                        deps.storage.settle_unposted(&deps.session_id, &to.slug, told);
                    }
                    if let (Some(digest), Some(bridge)) = (digest.clone(), deps.bridge.as_ref()) {
                        bridge.commit_turn_digest(&deps.session_id, &to.slug, digest);
                    }
                    // `None` = delivered. Nothing on the turn path
                    // withholds; see the module doc.
                    landed.extend(receipts.iter().map(|m| (m.message_id(), None)));
                    break;
                }
            }
        }
        // The page either landed whole or not at all, and this commits whichever
        // it was. It moves the cursor to the highest id passed here and never
        // rewinds, so recording a row the transport did not take would lose it
        // forever — which is why nothing is recorded when the write is skipped.
        //
        // **This used to be a PREFIX**, because delivery was a row at a time and
        // a command could cut between two of them. One write per page makes it
        // all-or-nothing, and that is the intended trade: a stopped drain leaves
        // the page wholly past the cursor instead of half-read, so the turn that
        // picks it up gets the backlog entire.
        if let Err(e) = deps.storage.commit_delivery(to.id, &landed).await {
            warn!(
                session = %deps.session_id,
                participant_id = to.id,
                error = %e,
                "sequencer: delivery not recorded; the batch will be re-offered"
            );
            // The rows DID go out — the agent has them and will report — so the
            // turn can still end. Only the bookkeeping failed.
            return Dealt::Live;
        }
        match stop {
            None => {}
            Some(Stop::Superseded) => {
                debug!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    delivered = landed.len(),
                    of = total,
                    "sequencer: a user message superseded this turn mid-drain"
                );
                return Dealt::Live;
            }
            Some(Stop::Halted) => {
                debug!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    delivered = landed.len(),
                    of = total,
                    "sequencer: a declared halt stopped this turn mid-drain"
                );
                return Dealt::Live;
            }
            Some(Stop::Paused) => {
                // Costs nothing but the rows read and not delivered, exactly as
                // the two above: the commit just made recorded nothing this page,
                // so the whole of it is still past this participant's cursor and
                // `Resume` re-drains from there.
                debug!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    delivered = landed.len(),
                    of = total,
                    "sequencer: a pause stopped this turn's delivery mid-drain"
                );
                return Dealt::Live;
            }
            Some(Stop::SessionEnd) => {
                debug!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    delivered = landed.len(),
                    of = total,
                    "sequencer: session ended mid-drain"
                );
                return Dealt::Live;
            }
            Some(Stop::Unreachable) => {
                // `deliver_batch` returns `false` for two unrelated reasons —
                // a dead input pump, and a receipt from another session — and
                // this warning named only the first for a while, so a routing
                // bug would have read as a dead pipe. `is_closed` separates
                // them.
                //
                // It is a second look, not the same observation: the channel
                // can close between the refusal and this check, which would
                // report a scope refusal as a closed pipe. That direction is
                // harmless; the reverse cannot happen, because a closed sender
                // never re-opens.
                //
                // Either way the page did not go out, so the turn this drain
                // was feeding cannot end: the participant has nothing to answer
                // and will never report. The caller unwinds and declares.
                if input.is_closed() {
                    warn!(
                        session = %deps.session_id,
                        participant_id = to.id,
                        slug = %to.slug,
                        delivered = landed.len(),
                        of = total,
                        "sequencer: stdin closed before this page went out; it stays past the cursor"
                    );
                    return Dealt::CannotComplete(format!(
                        "{} is unreachable — their process is gone, so the turn they \
                         were dealt can never end. Send a message to respawn them.",
                        to.slug
                    ));
                }
                warn!(
                    session = %deps.session_id,
                    participant_id = to.id,
                    slug = %to.slug,
                    delivered = landed.len(),
                    of = total,
                    "sequencer: a page was refused with stdin still open — a \
                     receipt in it is out of this participant's session scope"
                );
                return Dealt::CannotComplete(format!(
                    "{}'s turn was refused by their own input as out-of-session — a \
                     routing fault, not a stopped agent. Nothing was delivered, so \
                     nothing can end the turn. Send a message to deal a fresh one.",
                    to.slug
                ));
            }
        }
        if !page.more {
            return Dealt::Live;
        }
    }
    warn!(
        session = %deps.session_id,
        participant_id = to.id,
        batches = max_batches,
        "sequencer: backlog still not drained at the batch cap; the rest waits for the next turn"
    );
    // Rows went out — the cap is a hand-over, not a wedge.
    Dealt::Live
}

// ---------------------------------------------------------------------------
// Jaccard helpers — moved VERBATIM from `core::router` (2026-08-10).
//
// The router inventory marks these PRESERVED: spin detection (below in this
// file) reuses them unchanged, so they landed here ahead of the caller rather
// than being rewritten next to it. `core::router` — the convergence breaker
// that also called them — was deleted 2026-08-13; nothing about their behaviour
// changed in the move.
// ---------------------------------------------------------------------------

/// Tokenize one turn's prose for the spin-detection comparison: split on
/// whitespace, trim each token of leading/trailing non-alphanumerics, lowercase,
/// drop empties — so "OK.", "OK", "ok" all reduce to {ok}. (The vocabulary was
/// "a forward body" from the deleted router; the sole caller is `spinning`,
/// comparing a participant's own consecutive turns.)
fn token_set(s: &str) -> HashSet<String> {
    s.split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Token-set Jaccard similarity — the shape-based convergence signal (no length
/// threshold, no keyword/prefix list). Edge: BOTH sets empty (pure punctuation /
/// emoji like "." or "🤝", the canonical s-e4fc25 volley) → 1.0, so convergence
/// catches it fast rather than deferring to the hard-cap. One empty, one not →
/// 0.0. Two DISTINCT substantive messages always carry alphanumeric tokens, so
/// they can never collide at 1.0 via the both-empty path.
fn jaccard_from_sets(sa: &HashSet<String>, sb: &HashSet<String>) -> f64 {
    if sa.is_empty() && sb.is_empty() {
        return 1.0;
    }
    let inter = sa.intersection(sb).count();
    let union = sa.union(sb).count();
    if union == 0 {
        1.0
    } else {
        inter as f64 / union as f64
    }
}

/// String-level convenience wrapper (tokenizes BOTH sides). Test-only: the hot
/// path keeps the previous turn's token set and calls `jaccard_from_sets`
/// directly, so it never re-tokenizes the previous body.
#[cfg(test)]
fn jaccard_similarity(a: &str, b: &str) -> f64 {
    jaccard_from_sets(&token_set(a), &token_set(b))
}

// --- spin detection --------------------------------------------------------
// Router inventory #2 (`single_stream_cross_agent_same_phrase_breaks_fast`),
// guarded by #3 (`varied_substantive_cross_agent_never_breaks`). Reframed for
// the ring: cross-agent echo is impossible when exactly one participant holds
// the turn, but a participant repeating ITSELF across rounds is not.

/// Jaccard bar at or above which a turn counts as a repeat of the same
/// participant's previous one.
///
/// **Was deliberately split from the router's convergence threshold**, which
/// task 14 deleted along with `core::router`. They measured different things:
/// that one compared consecutive forwards across a single interleaved stream of
/// two agents, this one compares one participant against its own last turn.
/// They started equal because the number
/// was calibrated on the same material, not because they are one knob.
const SPIN_SIMILARITY_THRESHOLD: f64 = 0.85;

/// Consecutive self-similar turns before a participant counts as spinning.
///
/// Mirrors the router's `VOLLEY_SIMILAR_BREAK = 2`: a streak of 2 is three
/// similar turns in a row, because the first reading has nothing to compare
/// against and sets a baseline without scoring.
const SPIN_BREAK_STREAK: u32 = 2;

/// Prose rows read per completion. `insert_message` fires per chunk, so one turn
/// is many rows; this bounds the read without bounding the session.
const SPIN_TEXT_ROWS: i64 = 64;

/// One participant's repetition state.
#[derive(Default)]
struct SpinState {
    /// Token set of the prose read at the last comparison. `None` until the
    /// first reading, which is NOT the same as an empty set: [`jaccard_from_sets`]
    /// scores two empty sets as 1.0 — the punctuation-only volley it exists to
    /// catch — so a first turn of "." compared against an empty baseline would
    /// score a perfect match against nothing.
    last: Option<HashSet<String>>,
    /// Consecutive self-similar turns. **Not reset when it trips**, matching the
    /// router: sustained repetition stays tripped until the content changes or a
    /// user message clears the state.
    streak: u32,
    /// Highest message id already folded into `last`.
    watermark: i64,
}

/// Has this participant just repeated itself? Records the reading either way.
///
/// Reads storage because [`SequencerCommand::TurnComplete`] carries no text —
/// only who finished and which turn. The prose is already a row by then (task
/// 2's guarantee), so the canonical record is both the cheaper source and the
/// one a malformed sender cannot lie about.
///
/// **A turn that produced no prose leaves the streak standing** rather than
/// resetting it — router inventory #13, subtle enough to have earned its own
/// row: a reset consumed by a turn that produced nothing would silence the
/// detector on the turn after it.
///
/// **A failed read answers `false` and does not advance the watermark**, so the
/// next comparison re-reads those rows alongside the new ones. Same instinct as
/// every other storage fault on this path: a missed detection costs a lap, an
/// invented one halts a session on a transient error.
async fn spinning(
    deps: &SequencerDeps,
    spin: &mut HashMap<i64, SpinState>,
    participant_id: i64,
) -> bool {
    let state = spin.entry(participant_id).or_default();
    let read = deps
        .storage
        .participant_text_since(participant_id, state.watermark, SPIN_TEXT_ROWS)
        .await;
    let (text, newest) = match read {
        Ok(Some(found)) => found,
        Ok(None) => return false,
        Err(e) => {
            warn!(
                session = %deps.session_id,
                participant_id,
                error = %e,
                "sequencer: a participant's prose could not be read; spin not evaluated this turn"
            );
            return false;
        }
    };
    state.watermark = newest;
    let tokens = token_set(&text);
    match state.last.as_ref() {
        Some(prev) if jaccard_from_sets(prev, &tokens) >= SPIN_SIMILARITY_THRESHOLD => {
            state.streak += 1;
        }
        Some(_) => state.streak = 0,
        // First reading: a baseline, not a score.
        None => {}
    }
    state.last = Some(tokens);
    state.streak >= SPIN_BREAK_STREAK
}

// --- what a completed turn means -------------------------------------------
// Router inventory #8, #9, #10 and #11 as one group. In the router these were
// four branches over "do I forward this?"; in a ring there is nothing to
// forward — the turn's text is already a row — so the same four branches decide
// the VOTE instead: does this ending mean "I have nothing left to add"?

/// Longest acked turn still read as a bare acknowledgement.
///
/// **Mints its own rather than importing `router::PEER_ACK_MAX_SUPPRESSED_LEN`,**
/// which is private to a module task 14 deletes — same reasoning as
/// [`SPIN_SIMILARITY_THRESHOLD`]. The VALUE is the router's on purpose: the
/// inventory says the length proxy stays as the floor, so this is a move, not a
/// retune.
const PEER_ACK_MAX_SUPPRESSED_LEN: usize = 200;

/// What a completed turn means — the three ways a turn can end.
///
/// **Three variants rather than two booleans, because two of the three are
/// mutually exclusive claims about the tally** and a pair of flags would let a
/// sender assert both. `done` says "I have nothing left to do" and COUNTS
/// toward the consensus halt; `Passed` says "not me this round" and counts
/// toward nothing. A struct carrying both could be handed to the loop with each
/// set, and the loop would have to invent a precedence rule at the point where
/// it is least visible. Here the precedence is decided once, in
/// [`turn_ending`], and the result cannot express the contradiction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnding {
    /// The turn carried substantive text. Steps the ring and RESETS the tally
    /// for the whole session — see [`halted_on_consensus`]. A `peer_ack` on
    /// such a turn simply does not count (see [`turn_ending`]); it used to
    /// carry a `peer_ack_override` flag that was documented as recorded on the
    /// row and never was — no production path set the envelope field and no
    /// ring behaviour read the payload (round 7 deleted both).
    Spoke,
    /// Nothing left to do — the consensus vote.
    Done,
    /// **PASS: this participant declines the turn** (design §1, "a participant
    /// may PASS rather than burn a turn").
    ///
    /// Not [`Done`](Self::Done), and the difference is the whole reason the
    /// variant exists. Before it, a participant with nothing to say had two
    /// endings available and both were wrong: vote done — which feeds the tally
    /// and walks the session toward an arrival nobody actually reached — or
    /// emit filler. The filler cost is on the record from 2026-08-04 (in the
    /// retired PROGRESS.md; git history keeps it): a reviewer woken with nothing attached answered `"Old plan
    /// — holding for Brian's plan"`, 40 chars, and each such turn burned a slot
    /// of the volley budget that was already being exhausted before substantive
    /// reviews could get through. A pass is the third ending: it steps the
    /// ring, casts no vote, and cannot complete consensus.
    ///
    /// Not `Spoke` either: a pass is by construction not substantive, so it
    /// must not reset a tally the way real output does. Making it reset would
    /// leave it behaviourally identical to the filler it replaces.
    Passed,
}

impl TurnEnding {
    /// Did this turn produce substantive output?
    ///
    /// **One caller — spin detection** — so this is naming, not sharing. The
    /// tally reset in [`halted_on_consensus`] answers the same question but
    /// does it by matching all three arms, because it has a different action
    /// for each; folding it into this predicate would leave the pass and the
    /// done vote sharing a branch they do not share.
    ///
    /// A method rather than an inline `matches!` because the call site reads
    /// `if ending.is_substantive() && spinning(..)`, and the whole point of
    /// that line is WHICH endings are judged for repetition. Written inline it
    /// says which variant is excluded, which is the same fact with the reason
    /// removed.
    fn is_substantive(self) -> bool {
        matches!(self, TurnEnding::Spoke)
    }
}

/// Derive a turn's ending from the `peer_ack` signals it carried.
///
/// **Here rather than on the command, and called by the sender.**
/// [`SequencerCommand::TurnComplete`] argues its own case for carrying exactly
/// `done` and not the signals behind it; widening it to `(peer_ack,
/// peer_ack_final, body)` would move this decision into the loop and give a
/// malformed sender three fields to disagree about instead of one. So the
/// semantics live in this module — which owns what a turn means — and the pump
/// that carries the epoch out calls this on the way back in. That wiring is
/// task 14/15's, the same unsolved round trip `done` already rides.
///
/// The four inventory rows, in the order the router evaluated them:
///
/// - **#8** a bare `peer_ack` is a done vote. In the router it suppressed the
///   forward and skipped the counters; here it declines to wake the next
///   participant by voting, which is the same intent expressed as consensus.
/// - **#9** an acked turn over [`PEER_ACK_MAX_SUPPRESSED_LEN`] is NOT a vote —
///   it posts, tagged. **This guard exists because four full reviews were
///   destroyed** by an agent posting its verdict and calling `peer_ack` in the
///   same turn: the tool name reads as "acknowledge my peer", the effect was
///   "throw my turn away".
/// - **#10** `final: true` votes regardless of length — the agent ASSERTING
///   this is its closing turn outranks the length proxy.
/// - **#11** the inverse: substantive and not final still posts.
///
/// Safe in a way the router's version had to argue for: suppression there
/// skipped the wake but never the record, and here there is no suppression at
/// all. The text is a row before this is ever consulted.
///
/// # The pass (design §1)
///
/// `passed` is the `pass_turn` tool, observed by the pump exactly as `peer_ack`
/// is. It is folded in HERE rather than decided in the pump for the reason the
/// four rows above are: a turn ends one way, and the one place that says which
/// way is this function.
///
/// Two rules, and both are decisions rather than mechanics:
///
/// - **A pass over the length floor is OVERRIDDEN**, the same way an ack is
///   (#9). The failure it prevents is arithmetic, not editorial: `Passed` is
///   the one ending that does NOT reset the tally, so a substantive turn read
///   as a pass would carry a done vote cast before it straight over the top of
///   real output — the exact "one stale vote and one fresh one add up to an
///   arrival nobody voted for" that `substantive_output_resets_the_tally`
///   exists to stop. **The overridden pass carries no tag** (rc3 decisions,
///   locked): #9's ack tag says "your ack did not land"; there is no equivalent
///   claim to make here, because the row IS the turn's own text.
/// - **A pass outranks an ack when a turn calls both.** They disagree — the ack
///   casts a done vote, the pass casts nothing — so one has to win, and the
///   pass does. Of the two ways to be wrong, an extra lap costs a turn and the
///   participant votes again, whereas a halt nobody voted for parks the session
///   waiting on a user who was never told they are being waited on. Same
///   instinct as [`halted_on_consensus`]'s storage-failure arm.
///
/// The pass gate is a PREFIX guarded by `passed`, so with `passed == false`
/// this function is byte-for-byte the ladder it was: #8-#11 are untouched, not
/// merely re-verified.
///
/// # Lines said in the turn (`say`)
///
/// `said` is text of the turn like `body`, and both are measured together. The
/// end waits for no write: a line that is still being written then does not
/// count, except that an ack without `final` casts no vote beside it. Whether
/// that ack is content-free is not known, and a vote could halt the session on
/// a review; a pass costs a lap at most, and `final` does not go by length.
pub fn turn_ending(peer_ack: bool, peer_ack_final: bool, passed: bool, body: &str, said: crate::core::activity::Said) -> TurnEnding {
    // Trimmed before measuring, like the router — whitespace must not push a
    // content-free turn over the floor. One reading, shared by both ladders, so
    // a pass and an ack cannot disagree about what "content-free" means.
    let content_free = body.trim().len() + said.bytes <= PEER_ACK_MAX_SUPPRESSED_LEN;
    if passed && content_free {
        return TurnEnding::Passed;
    }
    if !peer_ack {
        return TurnEnding::Spoke;
    }
    if peer_ack_final || (content_free && !said.undecided) {
        return TurnEnding::Done;
    }
    // A peer_ack on a substantive turn does not count: the turn is an ordinary
    // spoken turn and resets the tally like any other.
    TurnEnding::Spoke
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("roster_boundary_tests.rs");
    use crate::agents::OutgoingUserMessage;
    use crate::policy::session_policy::write_session_policy;
    use crate::policy::{Policy, SessionPolicy};
    use crate::storage::UNREAD_BATCH_LIMIT;
    use std::time::Duration;
    use tempfile::{tempdir, TempDir};
    use tokio::task::JoinHandle;

    /// Every await in this file carries this deadline.
    ///
    /// Not stylistic. A bare `.await` on an event that stopped arriving turns a
    /// deleted emit into a hung test instead of a failing one — earlier in this
    /// batch exactly that shape cost seven minutes per run before anything was
    /// printed. Two seconds is orders of magnitude above what an in-process
    /// `recv()` needs.
    const DEADLINE: Duration = Duration::from_secs(2);

    /// How long a negative assertion waits before believing the silence.
    /// Short — it is paid on every `quiet()` call — but well past the
    /// in-process delivery these tests measure in microseconds.
    const QUIET: Duration = Duration::from_millis(250);

    /// The three endings, named for the command literals below.
    ///
    /// Aliases rather than the paths themselves because a `TurnComplete` is
    /// already three fields on one line in ~50 tests. `PASSED` is spelled out
    /// at its own call sites for the same reason in reverse — it is the subject
    /// there.
    const SPOKE: TurnEnding = TurnEnding::Spoke;
    const DONE: TurnEnding = TurnEnding::Done;
    const PASSED: TurnEnding = TurnEnding::Passed;
    /// A turn that said nothing through `say`.
    const NOTHING_SAID: crate::core::activity::Said = crate::core::activity::Said { bytes: 0, undecided: false };

    /// The default stubbed stdin buffer.
    ///
    /// Sized above the largest backlog these tests post (201 rows) so that a
    /// test about ring order is not also a test about back-pressure. That is a
    /// convenience, not an assumption the loop makes: production stdin is 64
    /// slots, and a drain that outruns it PARKS inside `deliver`.
    ///
    /// [`ring_sized`] is how a test opts out of the convenience.
    /// `a_backlog_larger_than_the_stdin_buffer_lands_in_full` is the one that
    /// does, and it is the only coverage of the parking path: every other test
    /// here runs with more slots than it posts rows, so none of them would
    /// notice a drain that dropped a row instead of waiting for a slot.
    const STDIN_CAPACITY: usize = 512;

    /// One stubbed participant: its roster id and the stdin a test reads.
    struct Seat {
        id: i64,
        rx: mpsc::Receiver<OutgoingUserMessage>,
    }

    /// A wire with its `[speaker]` prefix removed.
    ///
    /// **Every assertion in this file is about ROUTING** — who was handed which
    /// rows, in what order — and names the rows by content only to identify
    /// them. The speaker (rc3 D23) is a property of the WIRE FORMAT, and
    /// threading it through forty-five routing assertions would state it forty-
    /// five times while testing it nowhere: a run that dropped the prefix from
    /// exactly one path would still redden all of them, and a run that put the
    /// WRONG name on would redden none, because the expectation would have been
    /// written from the observed output.
    ///
    /// So it is stripped here and pinned where it is the subject:
    /// `a_delivered_row_says_who_wrote_it` below (end to end, including a peer's
    /// slug), `a_receipt_from_another_session_never_reaches_stdin` in
    /// `agents::spawn` (what reaches stdin), and `render_wire`'s own tests in
    /// `storage` (the format).
    ///
    /// Only a LEADING `[word] ` goes; `[PHASE: Apply]` survives, because the
    /// speaker is always first and a phase tag has a space inside the brackets.
    ///
    /// The row's posting time goes with the speaker (`[user · 2026-10-03T05:24Z]`
    /// is whatever the clock said when the fixture ran); it is pinned in
    /// `storage`, beside the format.
    fn unlabelled(wire: String) -> String {
        let wire = crate::storage::untimed_wire(&wire);
        let Some(rest) = wire.strip_prefix('[') else {
            return wire;
        };
        match rest.split_once("] ") {
            // A speaker is one word. Anything else is envelope decoration that
            // happens to start with a bracket, and must be left alone.
            Some((speaker, body)) if !speaker.contains(' ') => body.to_string(),
            _ => wire,
        }
    }

    /// The ROWS inside one wire.
    ///
    /// A turn's page reaches stdin as a single write with
    /// [`WIRE_JOIN`](crate::storage::WIRE_JOIN) between the rows, so a wire and
    /// a row stopped being the same thing. Every assertion in this file is about
    /// ROUTING — who was handed which rows, in what order — and none of them is
    /// about how many writes that took, so the seat helpers below count rows and
    /// this is where the two are separated. Exactly the treatment
    /// [`unlabelled`] gives D23's speaker prefix, and for the same reason:
    /// restating the delivery shape in forty-five routing assertions would test
    /// it in none of them.
    ///
    /// The shape itself is pinned where it IS the subject —
    /// `a_turns_backlog_arrives_as_one_message` and
    /// `a_page_boundary_is_the_only_thing_that_splits_a_backlog` below, both of
    /// which read raw wires and never come through here.
    ///
    /// **Splitting on a blank line is exact for these fixtures and not in
    /// general.** Every row posted in this file is single-line, so each part is
    /// one row; a body containing a blank line would split into two. That fails
    /// LOUDLY rather than silently — the second part carries no `[speaker]`, and
    /// the assert below names it — so a future fixture that grows one is told
    /// what happened instead of quietly asserting against fragments.
    fn rows_of(wire: String) -> Vec<String> {
        wire.split(crate::storage::WIRE_JOIN)
            .map(|part| {
                assert!(
                    part.starts_with('['),
                    "a delivered row must lead with its [speaker]; got {part:?}. If this \
                     fired on a multi-line fixture body, that body was split at its blank \
                     line — see `rows_of`."
                );
                unlabelled(part.to_string())
            })
            .collect()
    }

    impl Seat {
        /// Everything on this stdin right now.
        ///
        /// `try_recv`, not `recv().await`: a test only calls this once the
        /// sequencer task has exited, so anything not already queued is
        /// something that was never sent. Awaiting for it would hang where
        /// this fails.
        fn drain(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(m) = self.rx.try_recv() {
                out.extend(rows_of(m.message.content));
            }
            out
        }

        /// [`expect`](Self::expect) with the `[speaker]` prefix left ON, and
        /// counting WIRES rather than rows — for the three tests whose subject
        /// IS the delivery shape: `a_delivered_row_says_who_wrote_it`,
        /// `a_turns_backlog_arrives_as_one_message` and
        /// `a_page_boundary_is_the_only_thing_that_splits_a_backlog`. Everything
        /// else goes through [`rows_of`] and asserts routing.
        ///
        /// Carries no quiescence window of its own — a caller that needs the
        /// negative half ("and NOTHING else was written") follows it with
        /// [`quiet`](Self::quiet), which is exactly what makes those three
        /// tests able to say a page was one write and not three.
        ///
        /// Deliberately NOT a `try_recv` drain: the rows have to be waited for,
        /// and a drain that read too early would return an empty vec and assert
        /// nothing while looking like it passed.
        async fn expect_raw(&mut self, n: usize) -> Vec<String> {
            let mut out = Vec::new();
            for i in 0..n {
                let m = tokio::time::timeout(DEADLINE, self.rx.recv())
                    .await
                    .unwrap_or_else(|_| panic!("raw wire {} of {n} never arrived", i + 1))
                    .expect("the sequencer dropped this participant's stdin");
                // Raw in everything but the per-row time, which is whatever
                // the clock said when the fixture posted; `storage` pins it.
                out.push(crate::storage::untimed_wire(&m.message.content));
            }
            out
        }

        /// One [`QUIET`] window of silence, or the wire that broke it.
        ///
        /// The shared body of [`quiet`](Self::quiet) and the tail of
        /// [`expect`](Self::expect) — the two negative assertions in this file
        /// differ only in what they say when they fail.
        async fn extra_wire(&mut self) -> Option<Vec<String>> {
            match tokio::time::timeout(QUIET, self.rx.recv()).await {
                Ok(Some(m)) => Some(rows_of(m.message.content)),
                // Elapsed, or the sender was dropped. Both are silence.
                _ => None,
            }
        }

        /// Assert nothing arrives within a bounded window, **with the control
        /// channel still open**.
        ///
        /// `drain()` cannot express this and the difference is load-bearing.
        /// `drain` is only valid after the task exits, and closing the control
        /// channel is itself what aborts an in-flight drain — the select is
        /// biased on commands, so a closed `rx` wins every iteration. A test
        /// that drops `tx` and then finds an empty seat therefore cannot tell
        /// "the sequencer refused to wake this participant" from "the wake was
        /// cut short by the close", and a guard asserted that way passes with
        /// the guard removed. Waiting while the channel is open is what makes
        /// the silence mean something.
        async fn quiet(&mut self) {
            if let Some(w) = self.extra_wire().await {
                panic!("expected no wire, got {w:?}");
            }
        }

        /// Wait for exactly `n` wires, then assert nothing else is queued.
        ///
        /// A synchronisation point: it returns only once the sequencer has
        /// finished the delivery, which is what lets a test post a NEW row
        /// between two commands and know which turn will read it.
        ///
        /// **Both halves are asserted here, and the second one is why this is
        /// not just a bounded `recv` loop.** For a while it was: the body read
        /// `n` wires and returned, so `expect(n)` caught UNDER-delivery only
        /// while the doc claimed both. That is not a hypothetical gap — four
        /// tests below were moved off `drain()` (which compares whole contents)
        /// onto `expect(n)`, and appending one duplicate wire to the end of
        /// every drain left all four green:
        /// `a_completed_turn_wakes_exactly_one_participant`,
        /// `a_summonable_participant_is_skipped_not_given_a_no_op_turn`,
        /// `a_participant_with_no_stdin_holds_the_turn_rather_than_losing_its_rows`
        /// and `a_backlog_past_the_batch_limit_is_drained_before_the_turn_is_handed_over`.
        /// With the [`QUIET`] window below, that same duplicate fails all four.
        ///
        /// The cost is one `QUIET` per call, paid on the happy path. That is
        /// the price of a negative assertion — [`quiet`](Self::quiet) pays it
        /// too — and it buys the half of this contract that was being asserted
        /// nowhere.
        /// Wait for a wake, then take whatever else lands in one [`QUIET`]
        /// window.
        ///
        /// The positive counterpart of [`quiet`](Self::quiet), and deliberately
        /// NOT [`expect`](Self::expect): it pins that the ring woke this seat
        /// and leaves the COUNT to the caller. A seat's backlog is however far
        /// its cursor was behind, which the round-cap tests do not control and
        /// are not about — they drive laps, and a wire count asserted there
        /// would be a delivery assertion wearing a scheduling test's name.
        async fn woken(&mut self) -> Vec<String> {
            let first = tokio::time::timeout(DEADLINE, self.rx.recv())
                .await
                .expect("the ring never woke this participant")
                .expect("the sequencer dropped this participant's stdin");
            let mut out = rows_of(first.message.content);
            while let Some(w) = self.extra_wire().await {
                out.extend(w);
            }
            out
        }

        async fn expect(&mut self, n: usize) -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            while out.len() < n {
                let m = tokio::time::timeout(DEADLINE, self.rx.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("row {} of {n} never arrived", out.len() + 1)
                    })
                    .expect("the sequencer dropped this participant's stdin");
                out.extend(rows_of(m.message.content));
            }
            // Over-delivery inside the LAST write, which the quiescence window
            // below cannot see: those rows arrived in a message this call
            // already consumed.
            assert!(
                out.len() <= n,
                "expected exactly {n} rows, got {}: {out:?}",
                out.len()
            );
            if let Some(w) = self.extra_wire().await {
                panic!("expected exactly {n} rows, then {w:?} arrived as well");
            }
            out
        }
    }

    /// A session whose rotation is `roster` — `(slug, participation_mode)` in
    /// turn-position order — with one [`STDIN_CAPACITY`]-slot stdin per
    /// participant.
    ///
    /// Returns the deps (moved into the task), a clone of the storage the test
    /// posts and asserts with, and one [`Seat`] per roster entry.
    async fn ring(roster: &[(&str, &str)]) -> (SequencerDeps, Storage, Vec<Seat>) {
        ring_sized(roster, STDIN_CAPACITY).await
    }

    /// [`ring`], with the session's round cap written to a real policy snapshot
    /// in a temp dir.
    ///
    /// Goes through [`write_session_policy`] and the file the gear tab edits
    /// rather than poking a number into the deps, because the number is not
    /// what these tests are about — the RESOLUTION is: `None` inherits the
    /// default, `Some(0)` is off, `Some(n)` caps at n. A `Fixed(u32)` field
    /// would let all three of those pass with the policy plumbing deleted.
    ///
    /// The [`TempDir`] is returned so the caller keeps it alive; drop it and
    /// the snapshot vanishes mid-test and every cap resolves to the default.
    async fn capped_ring(
        roster: &[(&str, &str)],
        round_cap: Option<u32>,
    ) -> (SequencerDeps, Storage, Vec<Seat>, TempDir) {
        let (mut deps, storage, seats) = ring(roster).await;
        let dir = tempdir().unwrap();
        write_session_policy(
            dir.path(),
            "s1",
            &SessionPolicy {
                policy: Policy {
                    round_cap,
                    ..Policy::default()
                },
                tool_gate: Vec::new(),
            },
        )
        .unwrap();
        deps.data_dir = Some(dir.path().to_path_buf());
        (deps, storage, seats, dir)
    }

    /// Every `system_notice` row in the session, oldest first.
    async fn notices(storage: &Storage) -> Vec<String> {
        storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.kind == MessageKind::SystemNotice.as_str())
            .map(|m| m.content)
            .collect()
    }

    /// [`ring`], with the stdin buffer named rather than defaulted.
    ///
    /// For the tests that want a drain to RUN OUT of buffer: pass a capacity
    /// below the number of rows the test posts and `deliver` parks mid-drain,
    /// the way production's 64 slots do behind a slow child.
    async fn ring_sized(
        roster: &[(&str, &str)],
        stdin_capacity: usize,
    ) -> (SequencerDeps, Storage, Vec<Seat>) {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        let mut inputs = HashMap::new();
        let mut seats = Vec::new();
        for (position, (slug, mode)) in roster.iter().enumerate() {
            let id = storage
                .insert_participant("s1", slug, slug, None, None, "[]", mode, position as i64)
                .await
                .unwrap();
            let (tx, rx) = mpsc::channel(stdin_capacity);
            inputs.insert(id, ParticipantInput::new("s1", tx));
            seats.push(Seat { id, rx });
        }
        let deps = SequencerDeps {
            in_atomic_tool: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            session_id: "s1".into(),
            storage: storage.clone(),
            inputs,
            epochs: HashMap::new(),
            // No snapshot to read, so the cap resolves to
            // `DEFAULT_ROUND_CAP_LAPS` — 500 laps, which is far past what any
            // test here drives. `capped_ring` is how a test opts in to a cap it
            // can actually reach.
            data_dir: None,
            bridge: None,
            activity: None,
            boots: false,
            orienting: None,
        };
        (deps, storage, seats)
    }

    /// [`ring`], wired to a real [`ActivityTracker`] so the busy flag — the one
    /// the input lock and the stall watchdog both read — is observable.
    ///
    /// The default `ring` passes `activity: None`, which is why a whole class of
    /// defect was invisible to this file: the ring can mark a participant busy
    /// and every test still passes, because no test had a tracker to look at.
    async fn ring_with_activity(
        roster: &[(&str, &str)],
    ) -> (
        SequencerDeps,
        Storage,
        Vec<Seat>,
        Arc<crate::core::ActivityTracker>,
    ) {
        let (mut deps, storage, seats) = ring(roster).await;
        let bridge = crate::signaling::SignalingBridge::new();
        let activity = crate::core::ActivityTracker::new(
            "s1".to_string(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            bridge,
            roster.iter().map(|(slug, _)| slug.to_string()).collect(),
        );
        deps.activity = Some(Arc::clone(&activity));
        (deps, storage, seats, activity)
    }

    /// A stdin that arrives AFTER the task was spawned, as
    /// [`SequencerCommand::ParticipantJoined`] carries one: the input to send
    /// and the seat that reads it.
    ///
    /// Deliberately not built by [`ring`] — the point of these cases is a
    /// participant the deps map does not have (or no longer has), so the
    /// channel has to be made outside it.
    fn late_stdin(id: i64) -> (ParticipantInput, Seat) {
        let (tx, rx) = mpsc::channel(STDIN_CAPACITY);
        (ParticipantInput::new("s1", tx), Seat { id, rx })
    }

    async fn post(storage: &Storage, origin: &str, slug: Option<&str>, body: &str) {
        storage
            .post_to_channel("s1", origin, slug, MessageKind::Text.as_str(), body, None)
            .await
            .unwrap();
    }

    /// The user spoke and named nobody — the ordinary message, and what every
    /// test here meant before mentions existed (rc3 D17).
    ///
    /// A helper rather than the literal at 60 call sites, so that adding a field
    /// to the command does not turn into a mechanical edit across the file where
    /// the ONE site that should have carried a value is indistinguishable from
    /// the 59 that should not. [`summoning`] is the other half.
    fn user_message() -> SequencerCommand {
        SequencerCommand::UserMessage {
            mentions: Vec::new(),
            // The helper models a TYPED message — the steering kind, which
            // resets the rotation. Answers (restarts_rotation: false) get
            // their own helper, `answer_message`, so a test's intent is
            // visible at the call site.
            restarts_rotation: true,
            answers_for: Vec::new(),
        }
    }

    /// A tray/gate ANSWER: releases the ring without resetting the rotation
    /// (the starvation fix, 2026-08-27). Its asker unknown — see
    /// [`answer_for`] for one that names it (feedback #133).
    fn answer_message() -> SequencerCommand {
        SequencerCommand::UserMessage {
            mentions: Vec::new(),
            restarts_rotation: false,
            answers_for: Vec::new(),
        }
    }

    /// The answer to the question `asker` parked (feedback #133).
    fn answer_for(asker: &str) -> SequencerCommand {
        SequencerCommand::UserMessage {
            mentions: Vec::new(),
            restarts_rotation: false,
            answers_for: vec![asker.to_string()],
        }
    }

    /// Park an Approve/Reject gate row for `session` — the durable shape both
    /// gate kinds write, and the one `pending_gate_ids` seeds the latch from.
    async fn park_gate(storage: &Storage, choice_id: &str) -> i64 {
        storage
            .insert_tray_entry(
                "s1",
                choice_id,
                "hands",
                crate::storage::QuestionKind::Choice,
                "Run gated command?",
                Some(&["Approve".to_string(), "Reject".to_string()]),
                None,
                Some("git push"),
            )
            .await
            .expect("gate row parks")
    }

    /// A gate with `choice_id` opened / resolved. Named because the latch is a
    /// SET now: passing the same id twice is the double-open the count could not
    /// survive, and passing different ids is two gates.
    fn gate_opened(choice_id: &str) -> SequencerCommand {
        SequencerCommand::GateOpened { choice_id: choice_id.to_string() }
    }

    fn gate_resolved(choice_id: &str) -> SequencerCommand {
        SequencerCommand::GateResolved { choice_id: choice_id.to_string(), resume: true }
    }

    /// `participant_id` declared a halt (rc3 D35: the ring stops NOW).
    fn halt_by(participant_id: i64) -> SequencerCommand {
        SequencerCommand::HaltDeclared {
            participant_id: Some(participant_id),
        }
    }

    /// A park whose asker could not be resolved — the fallback that halts the
    /// whole cycle where it stands, as every park used to.
    fn parked_by_nobody() -> SequencerCommand {
        SequencerCommand::HaltDeclared {
            participant_id: None,
        }
    }

    /// The user spoke and named these participants, in this order.
    fn summoning(mentions: &[i64]) -> SequencerCommand {
        SequencerCommand::UserMessage {
            mentions: mentions.to_vec(),
            restarts_rotation: true,
            answers_for: Vec::new(),
        }
    }

    /// `send` with a deadline. A bounded channel's `send` parks once the buffer
    /// fills, so a sequencer that stopped draining would hang the caller rather
    /// than fail it — the same trap [`exited`] avoids on the other end.
    async fn send(tx: &mpsc::Sender<SequencerCommand>, cmd: SequencerCommand) {
        tokio::time::timeout(DEADLINE, tx.send(cmd))
            .await
            .expect("sequencer stopped draining its command channel")
            .expect("sequencer dropped its receiver while a sender was live");
    }

    /// Did the task END within [`DEADLINE`]? A panic inside the loop also ends
    /// the task, so the join result is unwrapped rather than counted as an exit
    /// — an unwritten `match` arm must fail here, not read as a clean shutdown.
    /// Has this task finished ALREADY? Non-consuming, so the caller can go on
    /// to `exited` afterwards — the "still open" half of a lifetime assertion
    /// needs to look without taking.
    fn exited_fast(task: &JoinHandle<()>) -> bool {
        task.is_finished()
    }

    async fn exited(task: JoinHandle<()>) -> bool {
        match tokio::time::timeout(DEADLINE, task).await {
            Ok(joined) => {
                joined.expect("sequencer task panicked");
                true
            }
            Err(_) => false,
        }
    }

    fn nothing() -> Vec<String> {
        Vec::new()
    }

    #[tokio::test]
    async fn the_sequencer_exits_when_its_control_channel_closes() {
        // Router-inventory #20, carried forward: the task must end when its
        // last sender goes (session end), not linger holding a session's worth
        // of state alive.
        let (deps, _storage, _seats) = ring(&[("a", "active")]).await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        drop(tx);
        assert!(
            exited(task).await,
            "sequencer must exit on session end, not linger"
        );
    }

    #[tokio::test]
    async fn a_completed_turn_wakes_exactly_one_participant() {
        let (deps, storage, mut seats) =
            ring(&[("a", "active"), ("b", "active"), ("c", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "user one").await;
        post(&storage, "system", None, "host note").await;
        post(&storage, "participant", Some("a"), "a's last turn").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // The user message resets the ring to its first place, so A takes the
        // turn; then A finishes it. Each wake is awaited before the next command
        // goes in: the drain selects commands first and biased, so a closed
        // control channel wins every iteration and would stop the drain before a
        // row landed.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(2).await,
            vec!["user one", "host note"],
            "A read the channel, but not its own last turn back as fresh input"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[1].expect(3).await,
            vec!["user one", "host note", "a's last turn"],
            "the turn steps to the next PLACE in the rotation, carrying every unread row"
        );
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[2].drain(),
            nothing(),
            "one completed turn wakes ONE participant, not the rotation"
        );
    }

    /// **The ring must reach its THIRD place.** Written after a live N=3 session
    /// (`s-a0416b2a`, 2026-08-13) in which the third participant produced output
    /// but received ZERO deliveries and never moved its cursor: the ring went
    /// A → B and stopped there for the rest of the session.
    ///
    /// The gap that let it through is in the test above, not in the ring —
    /// `a_completed_turn_wakes_exactly_one_participant` drives exactly ONE
    /// completion and then asserts the third seat is silent, which is correct at
    /// that instant and says nothing about whether the rotation can ever arrive.
    /// Two seats were tested; the step between the second and the third was
    /// tested by nothing.
    #[tokio::test]
    async fn the_rotation_reaches_every_place_not_just_the_first_two() {
        let (deps, storage, mut seats) =
            ring(&[("a", "active"), ("b", "active"), ("c", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await; // epoch 1 → A
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        post(&storage, "participant", Some("a"), "from a").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(2).await, vec!["go", "from a"], "epoch 2 → B");

        // The step nothing covered.
        post(&storage, "participant", Some("b"), "from b").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[2].expect(3).await,
            vec!["go", "from a", "from b"],
            "epoch 3 → C: a three-place ring must reach its third place, carrying \
             every unread row. A ring that stops at two is two agents and a spectator."
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 **D23**: a delivered row says who wrote it.
    ///
    /// The one test here whose subject IS the wire format, which is why it reads
    /// raw — everything else in this file strips the prefix so its routing
    /// assertions stay about routing. See [`unlabelled`].
    ///
    /// **The wire carried no author at all before this.** A participant handed
    /// four rows received four anonymous strings and had to infer which was the
    /// user's task, which was a peer's aside, and which was the host talking.
    /// `s-81057bde` is what that costs: a reviewer reported "no task from the
    /// user and no HANDS output" while `participant_deliveries` recorded eight
    /// rows handed to it. Both statements were true — it had read them and could
    /// not tell what they were.
    #[tokio::test]
    async fn a_delivered_row_says_who_wrote_it() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        // One of each authority a participant can be handed, because telling
        // them apart is the whole point: the user is who it works for, a peer is
        // who it argues with, and the host is neither — an agent that reads a
        // system notice as the user has been handed a fabricated instruction.
        post(&storage, "user", None, "the task").await;
        post(&storage, "participant", Some("b"), "a peer's opinion").await;
        post(&storage, "system", None, "a host notice").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        // ONE raw wire, because a turn's page is one write — so the three
        // speakers are asserted where they actually appear, inside it.
        assert_eq!(
            seats[0].expect_raw(1).await,
            vec![[
                "[user] the task",
                // The PEER's slug, not "participant" — and the same string
                // `@mention` parses, so what a participant reads is what the
                // user would type to summon it.
                "[b] a peer's opinion",
                "[system] a host notice",
            ]
            .join(crate::storage::WIRE_JOIN)]
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 **D20**'s other half (migration 0053): the name the user gave a
    /// participant is the name its PEERS read.
    ///
    /// The point of the label was that `EYES-2` still says nothing about which
    /// reviewer this is. Shipping it into the roster and leaving the wire on the
    /// slug would fix that for the user and leave every participant reading the
    /// numbers — which is the same complaint, one layer down.
    ///
    /// Driven through the ring rather than by calling `speaker_of`, because the
    /// claim is that the label reaches the WIRE: it is resolved at read time by
    /// a LEFT JOIN in `channel_page`, and a test on the function alone passes
    /// with that join deleted.
    #[tokio::test]
    async fn a_labelled_participant_says_its_name_on_the_wire() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        sqlx::query("UPDATE session_participants SET label = ? WHERE id = ?")
            .bind("Skeptic")
            .bind(b)
            .execute(storage.pool())
            .await
            .unwrap();
        // One row from the labelled peer, one from the user, one from the host —
        // so the test also says what a label must NOT rename.
        post(&storage, "participant", Some("b"), "b's opinion").await;
        post(&storage, "user", None, "the task").await;
        post(&storage, "system", None, "a host notice").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect_raw(1).await,
            vec![[
                // The user's name for it, not `b`.
                "[Skeptic] b's opinion",
                // Neither of these is a participant, so neither can be renamed:
                // an agent that reads a host notice as the user has been handed
                // a fabricated instruction (D23).
                "[user] the task",
                "[system] a host notice",
            ]
            .join(crate::storage::WIRE_JOIN)]
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// A blank label is not a name — on the wire, exactly as in the roster.
    #[tokio::test]
    async fn a_blank_label_leaves_the_slug_on_the_wire() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        sqlx::query("UPDATE session_participants SET label = ? WHERE id = ?")
            .bind("   ")
            .bind(b)
            .execute(storage.pool())
            .await
            .unwrap();
        post(&storage, "participant", Some("b"), "b's opinion").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect_raw(1).await,
            vec!["[b] b's opinion"],
            "whitespace must not put an empty [] on the wire"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// A tracker wired to a real bridge, for the input-lock tests.
    ///
    /// `awaiting` is its own flag and stays false here: it OUTRANKS busy in
    /// `derive`, so a test that let it float would pass on the wrong reason.
    async fn tracker(slugs: &[&str]) -> Arc<crate::core::activity::ActivityTracker> {
        crate::core::activity::ActivityTracker::new(
            "s1",
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            SignalingBridge::new(),
            slugs.iter().map(|s| s.to_string()).collect(),
        )
    }

    /// **A DROPPED Pause still stops the ring** (EYES, 2026-08-16).
    ///
    /// `notify_ring_pause` is a `try_send` on a bounded channel, and its failure
    /// is correlated with its trigger: the queue backs up when the ring task is
    /// blocked, and a blocked session is when a user reaches for Stop. A dropped
    /// command used to mean the session quietly went back to dealing turns under
    /// a ⏸ banner — the pre-fix behaviour, restored by a warning nobody reads.
    ///
    /// So the tracker's latch is read as well, and it is the authoritative one:
    /// `cancel_session_turn` sets it BEFORE it notifies. This drives exactly
    /// that shape — the latch set, the command never sent — and asserts the deal
    /// does not happen anyway.
    #[tokio::test]
    async fn a_pause_the_ring_never_heard_still_stops_the_next_deal() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "A holds the turn");

        // Stop: the latch is set — and the command is NOT sent, which is what a
        // full queue amounts to.
        act.set_paused(true);
        post(&storage, "user", None, "for b").await;
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: seats[0].id,
                epoch: 1,
                ending: TurnEnding::Spoke,
            },
        )
        .await;

        seats[1].quiet().await;
        seats[0].quiet().await;

        // And the latch releases the same way a real pause does: `broadcast`
        // clears it before it releases the ring, so the user's message deals.
        act.set_paused(false);
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["for b"],
            "clearing the latch must let the cycle resume"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **Stop stops the RING, not just the banner** (B1-F8, wired 2026-08-16 on
    /// the user's call).
    ///
    /// The pause vocabulary shipped with no producer: `cancel_session_turn`
    /// flipped the activity latch and told the ring nothing, so the interrupt
    /// ended the holder's turn, its completion arrived like any other, and the
    /// ring dealt the NEXT participant — a fresh turn started BY the Stop, under
    /// a ⏸ Paused banner.
    ///
    /// This drives the shape that failed: a turn in flight, a Stop, then the
    /// completion the interrupt produces. Nobody may be dealt after it.
    #[tokio::test]
    async fn a_pause_stops_the_next_deal_not_just_the_banner() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let bridge = SignalingBridge::new();
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        bridge
            .register_session_sequencer("s1".to_string(), tx.clone())
            .await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "A holds the turn");

        // The user hits Stop. The ring hears it BEFORE the interrupt's
        // completion, which is the ordering `cancel_session_turn` guarantees by
        // sending this ahead of the signal.
        bridge.notify_ring_pause("s1").await;
        post(&storage, "user", None, "for b").await;
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: seats[0].id,
                epoch: 1,
                ending: TurnEnding::Spoke,
            },
        )
        .await;

        // Before the producer existed, B was dealt right here.
        seats[1].quiet().await;
        seats[0].quiet().await;

        // And the user's next message is the release — the ring's own
        // `UserMessage`-while-paused arm, which re-queues the message so their
        // mentions survive. (There is deliberately no `Resume` producer: two
        // release paths would be two mechanisms for one job.)
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["for b"],
            "a user message releases the pause and the cycle resumes"
        );
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// **A ring-declared halt fills the slot without asking the ring to halt
    /// again.**
    ///
    /// The all-pass yield here has already cleared the holder and bumped the
    /// epoch — `halt()` ran a line earlier. Announcing it through
    /// `mark_awaiting_user(.., "system", ..)` sent the announcement back through
    /// the roster, found no `system` participant (there is none: host rows are
    /// `origin = 'system'` with a NULL participant), warned, and handed the ring
    /// a `HaltDeclared` for the stop it had just made — a second `halt()` and
    /// another epoch bump per yield.
    ///
    /// What must NOT change is the banner: the slot is filled either way, and
    /// that is what the user reads.
    #[tokio::test]
    async fn a_ring_declared_halt_fills_the_slot_without_a_second_halt() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        bridge
            .register_session_sequencer("s1".to_string(), tx.clone())
            .await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        // A full lap of passes: nobody spoke, so the wrap yields.
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: seats[0].id,
                epoch: 1,
                ending: TurnEnding::Passed,
            },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: seats[1].id,
                epoch: 2,
                ending: TurnEnding::Passed,
            },
        )
        .await;

        // The banner: the slot carries the yield's reason, durably.
        let mut halt = None;
        for _ in 0..200 {
            halt = storage.session_halt("s1").await.unwrap();
            if halt.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let (by, reason, _) = halt.expect("an all-pass yield fills the halt slot");
        assert_eq!(by, "system", "a ring-declared stop is the host talking");
        assert!(reason.contains("passed a full lap"), "{reason}");
        assert!(halt_is_at_rest(&by, &reason), "as stored, an all-pass yield asks nothing of anybody");

        // And no `HaltDeclared` came back the other way for a stop the ring had
        // already made. The ring's own channel is the one that would carry it.
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// **A latch whose seed failed is re-read before the ring deals** — the
    /// blind window EYES found in slice E's fail-open.
    ///
    /// The seed stays fail-open by design (a set cannot express "unknown", and
    /// failing closed would hold a session that may have no gates at all). What
    /// it left was narrow and silent: a transient storage error at ring start,
    /// storage healthy a moment later, and the ring deals turns while a gate
    /// sits genuinely parked.
    ///
    /// Written so it CANNOT pass by accident: the gate row is parked AFTER the
    /// ring started, so no seed could ever have found it and no `GateOpened` is
    /// sent for it. The only way the latch can hold is the re-read.
    #[tokio::test]
    async fn a_failed_gate_seed_is_re_read_before_the_next_deal() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "go").await;

        // The seed's read fails: the table it reads is not there when the ring
        // starts. (A transient error, in the only shape a test can arrange.)
        sqlx::query("ALTER TABLE session_tray RENAME TO session_tray_hidden")
            .execute(storage.pool())
            .await
            .expect("the table renames");
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // Give the task its failed seed before healing storage.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        sqlx::query("ALTER TABLE session_tray_hidden RENAME TO session_tray")
            .execute(storage.pool())
            .await
            .expect("the table comes back");

        // A gate parks with no notify — the shape a restart leaves behind, and
        // one the seed could not have seen even if it had worked.
        park_gate(&storage, "late-gate").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // Answering it releases the session, which is what proves the hold was
        // the gate rather than a ring that never ran.
        storage
            .answer_tray_entry("late-gate", "Approve")
            .await
            .unwrap();
        send(&tx, gate_resolved("late-gate")).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the reseeded latch lifts like any other"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The gate LIFT is a wire, and cutting it stops the session dead.**
    ///
    /// CODEBASE.md §14 seam 14, and the sharpest result of the rc3 audit: EYES
    /// commented out `bridge/tray.rs`'s `notify_ring_gate(&session_id, false)`
    /// and ran the whole library suite — **1131 passed, 0 failed**. The ring's
    /// gate latch never lifts after an approval, so the session deals nothing
    /// for the rest of the process, and every test said fine. The two halves
    /// were each covered (the bridge filters the row; the ring decrements on
    /// `GateResolved`) and the JOIN between them was covered by nothing.
    ///
    /// So this drives the real path: a durable gate row, the latch on, a user
    /// message that must NOT be dealt, then `resolve_choice` — the bridge call
    /// the tray's Approve button makes — and the same message must go out.
    /// Deleting the lift reddens the second half only, which is the shape a
    /// wire test should have.
    ///
    /// No `command_text` on the row on purpose: this pins the latch, and a gate
    /// carrying a command would send the resolve path into `maybe_run_gated`.
    #[tokio::test]
    async fn resolving_a_gate_lifts_the_latch_and_the_ring_deals_again() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;
        storage
            .insert_tray_entry(
                "s1",
                "gate-1",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Approve this?",
                Some(&["Approve".to_string(), "Reject".to_string()]),
                None,
                None,
            )
            .await
            .expect("gate row parks");

        let (tx, rx) = mpsc::channel(8);
        bridge
            .register_session_sequencer("s1".to_string(), tx.clone())
            .await;
        let task = tokio::spawn(run_sequencer(deps, rx));

        // The gate is open — seeded from the durable row at ring start, which is
        // how a session that restarts under a pending gate stays held. (Since
        // C2-2 the latch is a SET keyed by choice_id, so an extra
        // `notify_ring_gate(true)` here would be a no-op and the single lift
        // below still clears it — under the old COUNT it doubled the latch and
        // nothing could clear it, which is what C2-2 fixed.)
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // The user approves, through the call the Approve button makes.
        bridge
            .resolve_choice("gate-1", "Approve".to_string())
            .await
            .expect("the gate resolves");
        // No extra user nudge: the resolved gate must serve the stored release.
        // Raw, not `expect`: the resolve posts the user's answer into the
        // channel too, so what goes out is the answer row and the message —
        // host-authored rows carry no `[speaker]`, and this assertion is about
        // the LATCH, not the wire format.
        let dealt = seats[0].expect_raw(1).await.join("\n");
        assert!(
            dealt.contains("Approve") && dealt.contains("go"),
            "the gate resolved and the ring is still holding — the latch never \
             lifted, so this session deals nothing for the rest of the process; \
             got {dealt:?}"
        );
        seats[0].quiet().await;
        seats[1].quiet().await;
        drop(tx);
        // The bridge holds the other sender, so the ring outlives this test
        // until the session is unregistered — which is the lifetime
        // `closing_a_session_lets_its_ring_task_end` pins.
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// **The lift's twin: withdrawing a gate has to lift the latch too**, and
    /// until now nothing said so.
    ///
    /// EYES measured it against the pin above: cutting the RESOLVE lift reddens
    /// that test, cutting `withdraw_question`'s lift left the whole suite green —
    /// 1146 passed — while the ring stayed latched for the life of the process.
    /// Same latch, same discriminator, same wedge; the site's own comment
    /// already says "the session stays halted on a gate nobody can answer any
    /// more", which was true and untested.
    ///
    /// Pinned BEFORE the identity refactor on purpose: routing both sites
    /// through one helper is exactly the change that can silently drop a call
    /// site, and an unpinned one would take the wedge with it.
    #[tokio::test]
    async fn withdrawing_a_gate_lifts_the_latch_too() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;
        storage
            .insert_tray_entry(
                "s1",
                "gate-2",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Approve this?",
                Some(&["Approve".to_string(), "Reject".to_string()]),
                None,
                None,
            )
            .await
            .expect("gate row parks");

        let (tx, rx) = mpsc::channel(8);
        bridge
            .register_session_sequencer("s1".to_string(), tx.clone())
            .await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // The agent abandons its own gate. Nobody can answer it now, so the
        // latch it seeded has to come off with it.
        // The return value reports whether an in-memory park was dropped, not
        // whether the durable row moved — nothing is parked here, and the
        // withdraw still has to lift the latch the durable row seeded.
        bridge.withdraw_question("gate-2", None).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the gate was withdrawn and the ring is still latched — the session \
             is held on a gate nobody can answer any more"
        );
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// **Closing a session ENDS its ring task** — the map entry going away is
    /// not the same fact.
    ///
    /// `unregister_session` left six per-session maps behind, and
    /// `session_sequencer` was the expensive one: the bridge's clone of the
    /// ring's `Sender` is what keeps `run_sequencer`'s channel open, so an
    /// un-removed entry means the task never returns — one orphan ring per
    /// closed session, for the life of the process.
    ///
    /// The assertion is the TASK's exit, deliberately, because the map entry can
    /// be removed while the task runs on (any other clone of the sender keeps it
    /// alive) and a registry test would report that as success.
    #[tokio::test]
    async fn closing_a_session_lets_its_ring_task_end() {
        let (deps, _storage, _seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let bridge = SignalingBridge::new();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        bridge
            .register_session_sequencer("s1".to_string(), tx.clone())
            .await;
        // The ring is running and the test is no longer holding it open: from
        // here the bridge's registration is the only sender alive.
        drop(tx);
        assert!(
            !exited_fast(&task),
            "the bridge's registered sender should still be holding the ring open"
        );

        bridge.unregister_session("s1").await;
        assert!(
            exited(task).await,
            "the session closed and its ring task is still running — the bridge is \
             still holding the sender, so this task outlives the session for the \
             life of the process"
        );
    }

    /// **The same pass on the JOIN path** — the wedge one arm over.
    ///
    /// A participant added to a live session holds a turn with no stdin: the
    /// drain bails at the no-stdin arm BEFORE reading any page, so nothing has
    /// been delivered and the deal's busy mark is still up. When the stdin
    /// arrives, `ParticipantJoined` re-drains — and if the visible backlog is
    /// empty (peers' `tool_use`/`tool_result` are withheld by `channel_page`,
    /// so it can be), the arm that treats an empty page as "the drain finished"
    /// leaves exactly the wedge the deal path just stopped producing.
    ///
    /// The resume arm's no-op is right for the same reason this one is wrong:
    /// there the rows DID go out on an earlier page.
    #[tokio::test]
    async fn a_participant_that_joins_to_an_empty_backlog_passes_rather_than_freezing() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        // A is in the ring with no process behind it yet.
        deps.inputs.remove(&a);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1: A holds it, undeliverable

        // B reads the row out from under A. Nothing else is posted, so when A's
        // stdin finally arrives there is nothing left for A to be told.
        assert_eq!(seats[1].drain(), nothing(), "B has not been dealt anything yet");
        storage.commit_delivery(a, &[(1, None)]).await.unwrap();

        let (input, mut joined) = late_stdin(a);
        send(
            &tx,
            SequencerCommand::ParticipantJoined {
                participant_id: a,
                input,
            },
        )
        .await;

        // The turn moves on instead of freezing on A: B is dealt next.
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "the join found nothing for A and the ring never stepped — A holds a \
             turn nothing can end"
        );
        assert_eq!(joined.drain(), nothing(), "and A was told nothing, because there was nothing");
        assert!(!act.is_busy_slug("a"), "A's deal mark outlived the turn it stood for");
        let _ = b;
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A turn dealt with nothing unread passes instead of wedging.**
    ///
    /// `hand_turn_to` marks the holder busy, and `deliver_backlog` then found an
    /// empty page and returned: busy set, nothing delivered, no completion
    /// possible — the same wedge shape as an unreachable participant, reachable
    /// on the most ordinary lap there is. A page withholds the reader's own rows
    /// and every peer's `tool_use`/`tool_result` (`channel_page`), so a lap in
    /// which both participants already read everything leaves each of them with
    /// nothing to answer.
    ///
    /// Halting there would be wrong — a peer turn spent entirely in tools is not
    /// an error — so the ring mints D25's PASS and steps. The whole lap then
    /// passes, nothing sets `spoke_this_lap`, and the wrap fires the all-pass
    /// yield: the session ends up asking the USER for input, which is the
    /// correct answer to "nobody has anything unread".
    #[tokio::test]
    async fn a_turn_dealt_with_nothing_unread_passes_instead_of_wedging() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        // Lap one: both read the user's row and both speak, producing no rows of
        // their own (a turn spent in tool calls looks exactly like this from the
        // channel's side).
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: TurnEnding::Spoke,
            },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 2,
                ending: TurnEnding::Spoke,
            },
        )
        .await;

        // Lap two has nothing to deliver to anyone. Before the pass this is
        // where the ring stopped: A marked busy, no rows, no completion coming.
        for _ in 0..200 {
            if !act.any_busy() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !act.any_busy(),
            "a turn dealt with nothing unread left its holder busy — the input \
             locks on a turn that can never end"
        );
        // And the lap ENDED rather than spinning: an all-empty lap sets nothing
        // `spoke_this_lap`, so the wrap fires the all-pass yield and posts its
        // notice. (The activity state cannot say so here — `ring()` carries no
        // bridge, so the halt slot has nowhere to land.)
        let mut yielded = false;
        for _ in 0..200 {
            yielded = storage
                .messages_for_session("s1", None)
                .await
                .unwrap()
                .iter()
                .any(|m| m.content.contains("Every participant passed this round"));
            if yielded {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            yielded,
            "the empty lap neither wedged nor yielded — the ring is walking a \
             rotation nobody can answer"
        );
        assert_eq!(seats[0].drain(), nothing(), "and nothing was delivered twice");
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A halt clears the column too — a yielded session must not read as a
    /// working one.**
    ///
    /// `halt` cleared the holder the ring task carries and bumped the epoch, and
    /// that was all: `sessions.current_turn_participant_id` kept naming whoever
    /// held the turn when the halt landed. Every halt path was affected — the
    /// parked question here, consensus, the all-pass yield, the round cap — so a
    /// session whose floor was the user's still reported a participant working
    /// on a turn that had been retired.
    ///
    /// Pinned on the parked-question path because it is the one a user meets
    /// daily; the column write lives in `halt` itself, so the other four paths
    /// cannot diverge from it.
    #[tokio::test]
    async fn a_halt_stops_the_column_naming_a_holder() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        async fn column(s: &Storage) -> Option<i64> {
            let row: Option<(Option<i64>,)> =
                sqlx::query_as("SELECT current_turn_participant_id FROM sessions WHERE id = ?")
                    .bind("s1")
                    .fetch_optional(s.pool())
                    .await
                    .unwrap();
            row.and_then(|(id,)| id)
        }
        assert_eq!(column(&storage).await, Some(a), "A holds the turn");

        // A parks a question: the ring halts where it stands (rc3 D35).
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(a) }).await;
        // The halt is processed before anything else this channel carries, so a
        // second command that must observe it is enough of a barrier.
        for _ in 0..200 {
            if column(&storage).await.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            column(&storage).await,
            None,
            "the session halted and the column still names A — a yielded session \
             reporting itself as working is the state the halt exists to end"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A dealt turn that can never complete DECLARES.**
    ///
    /// The wedge: the ring deals a turn, marks the holder busy, and the page
    /// cannot go out — here because the participant's stdin is gone. Before the
    /// `Dealt` unwind this warned into the log and returned, leaving the holder
    /// set, the busy flag up, the input locked and the halt slot empty. The
    /// health dot flipped for a dead pump and nothing else did; the idle nudge
    /// cannot cover a wedge that reads Busy. The session's only exit was a Pause
    /// and a SIGKILL.
    ///
    /// Three assertions, because the bug had three halves and fixing one is
    /// what a partial fix looks like: the flag comes down, the column stops
    /// naming a dead holder, and the user is TOLD.
    #[tokio::test]
    async fn a_turn_dealt_to_an_unreachable_participant_unwinds_and_declares() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        let bridge = SignalingBridge::new();
        let mut events = bridge.subscribe();
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;

        // A's process is gone: its stdin receiver is dropped before the ring
        // ever reaches it, which is what a dead subprocess looks like from here.
        let seat_a = seats.remove(0);
        drop(seat_a);

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        let reason = tokio::time::timeout(DEADLINE, async {
            loop {
                match events.recv().await {
                    Ok(crate::signaling::SignalingEvent::AwaitingUser { reason, .. }) => {
                        return reason
                    }
                    Ok(_) => continue,
                    Err(e) => panic!("the event channel closed before any halt: {e}"),
                }
            }
        })
        .await
        .expect("a turn was dealt to an unreachable participant and nothing was declared");
        assert!(
            reason.contains('a') && reason.contains("unreachable"),
            "the halt names who and why: {reason}"
        );
        assert!(
            !act.is_busy_slug("a"),
            "the busy flag outlived the turn it was set for — the input stays locked \
             on a participant that cannot answer"
        );
        let column: Option<(Option<i64>,)> =
            sqlx::query_as("SELECT current_turn_participant_id FROM sessions WHERE id = ?")
                .bind("s1")
                .fetch_optional(storage.pool())
                .await
                .unwrap();
        assert_eq!(
            column.and_then(|(id,)| id),
            None,
            "the column still names the dead holder, so the UI reads the wedge as work"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **rc3 D19b: the ring records WHO holds the turn** — and until now nothing
    /// pinned it.
    ///
    /// Found while mutation-testing `hand_turn_to`: deleting the
    /// `set_current_turn` call outright left all 1100 tests green. The column
    /// exists so the UI can tell a participant waiting its turn from one that
    /// has died, and the write that fills it was silently deletable — the same
    /// unpinned-wire shape `set_current_turn` was itself introduced to fix, one
    /// level up.
    ///
    /// It is pinned HERE rather than in a test of its own because the extraction
    /// is what makes the pairing load-bearing: recording the holder and marking
    /// it busy are one event, and a test covering only the busy half would let
    /// the other be dropped by anyone tidying the function.
    #[tokio::test]
    async fn the_ring_records_who_holds_the_turn() {
        async fn holder(s: &Storage) -> Option<i64> {
            let row: Option<(Option<i64>,)> =
                sqlx::query_as("SELECT current_turn_participant_id FROM sessions WHERE id = ?")
                    .bind("s1")
                    .fetch_optional(s.pool())
                    .await
                    .unwrap();
            row.and_then(|(id,)| id)
        }

        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        assert_eq!(holder(&storage).await, Some(a), "A holds turn one");

        post(&storage, "participant", Some("a"), "a spoke").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        let _ = seats[1].expect(2).await;
        assert_eq!(
            holder(&storage).await,
            Some(b),
            "the ring stepped, so the column steps with it"
        );

        // **What this test does NOT pin, stated rather than implied.** An earlier
        // draft ended by driving a consensus halt and claiming the column was
        // cleared. It is not: `halt` never calls `hand_turn_to`, so after a real
        // halt the column still names the last holder — and the draft asserted
        // nothing about it anyway, so it read as coverage while testing nothing.
        // The gap is real and recorded in `hand_turn_to`'s doc; what is pinned
        // here is that the column FOLLOWS the ring, which is the half D19b
        // shipped with no test at all.
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The ring marks the participant it hands the turn to.**
    ///
    /// Until this existed the ring could not say a turn had started: busy was
    /// set only by `AppState::broadcast` and a since-deleted fan-out helper, and
    /// cleared by each pump at its own turn end. `SequencerDeps` had no tracker
    /// at all, so the one component that knows a turn began had no way to
    /// report it.
    #[tokio::test]
    async fn the_ring_marks_the_participant_it_hands_the_turn_to() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        assert!(act.is_busy_slug("a"), "the ring handed A the turn and did not mark it");
        assert_eq!(
            act.current(),
            crate::core::activity::SessionActivity::Busy,
            "a participant holding a turn means the session is working, so the input locks"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The regression the user reported, and the one that fails today.**
    ///
    /// *"I can type while agents are working, it might legitimately interrupt
    /// your turns, therefore corrupting the quality of work you provide."*
    ///
    /// When busy was set only at the broadcast layer — every participant
    /// pre-marked on the user's message, each clearing its OWN flag as its turn
    /// ended — one full lap cleared every flag and the session derived `Idle`:
    /// the input re-opened while the ring was still cycling (D22's lap, the
    /// consensus tally, the round cap's 500). The cure is the ring marking each
    /// holder as it deals — and since s-ff729daa that is the ONLY busy-true
    /// writer; the broadcast pre-mark is deleted, because a pre-mark on a
    /// participant the ring stops before reaching has no turn end to clear it.
    /// What made the lap gap expensive rather than cosmetic: a message typed
    /// mid-lap supersedes the in-flight turn, and when the reset target is the
    /// participant already holding it, its new backlog is written to a stdin
    /// whose turn is running.
    ///
    /// The assertion is on the state AFTER a completed lap, with the ring still
    /// live — which is exactly the window the user was typing into.
    #[tokio::test]
    async fn the_input_stays_locked_across_a_whole_lap() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A finishes — the PUMP would clear A here, so simulate that faithfully
        // rather than leaving a flag the real system would have dropped.
        act.set_busy_slug("a", false);
        post(&storage, "participant", Some("a"), "a spoke").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        let _ = seats[1].expect(2).await;
        assert!(act.is_busy_slug("b"), "the ring handed B the turn");

        // B finishes, closing lap one. The ring wraps to A and hands it turn
        // three — and THAT is where the input used to re-open.
        act.set_busy_slug("b", false);
        post(&storage, "participant", Some("b"), "b spoke").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        let _ = seats[0].expect(1).await;

        assert!(
            act.is_busy_slug("a"),
            "lap two handed A a turn; without the ring marking it, every flag is \
             clear here and the user can type into a working session"
        );
        assert_eq!(
            act.current(),
            crate::core::activity::SessionActivity::Busy,
            "the input must stay locked for the whole cycle, not just the first lap"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **And the fix must not lock the user out permanently**, which is the
    /// obvious way to over-correct.
    ///
    /// A halt hands `None` — no holder recorded, nobody marked. The pump has
    /// already cleared whoever finished, so the session falls to `Idle` and the
    /// input opens. That is the unlock condition, and it needs no code of its
    /// own; this pins that it actually holds.
    #[tokio::test]
    async fn a_halt_leaves_nobody_busy() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let act = tracker(&["a"]).await;
        deps.activity = Some(Arc::clone(&act));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        assert!(act.is_busy_slug("a"));

        // The solo ring votes done: consensus halts the cycle, so no turn is
        // handed out and no participant is marked.
        act.set_busy_slug("a", false);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        seats[0].quiet().await;

        assert!(
            !act.is_busy_slug("a"),
            "a halt hands nobody a turn, so nothing may be marked working"
        );
        assert_eq!(
            act.current(),
            crate::core::activity::SessionActivity::Idle,
            "the cycle yielded — this is when the user gets their input back"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_summonable_participant_is_skipped_not_given_a_no_op_turn() {
        // A wake nobody asked for is pure waste, so the ring filters `on_mention`
        // out rather than handing it a turn it ends immediately. The only thing
        // that reaches one is the user naming it (rc3 D17), and this is the
        // property that keeps a later change from putting it back in the
        // rotation "so the summons has somewhere to land".
        let (deps, storage, mut seats) = ring(&[
            ("a", "active"),
            ("watcher", "on_mention"),
            ("b", "active"),
        ])
        .await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // Await each wake before sending the next command. The drain selects
        // commands FIRST and biased, so a control channel that is already closed
        // wins every iteration and stops the drain before a row lands — firing
        // everything up front and dropping `tx` would assert against a delivery
        // the sequencer correctly refused to make.
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[2].expect(1).await,
            vec!["go"],
            "the turn steps OVER the summonable one to the next active participant"
        );
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[1].drain(),
            nothing(),
            "the summonable one sits between A and B in ring order and must not be woken"
        );
    }

    /// Round 12: the deal (`hand_turn_to` — holder column + busy mark) has
    /// exactly ONE production call site, `start_turn`. The summons path used
    /// to deal eagerly in `hand_to_summoned` and then again in `start_turn`:
    /// two column writes and two busy marks per summoned turn. A second site
    /// is also how the s-f6a441ff orphan (a mark before the checks that can
    /// refuse the turn) came back once; this keeps it out.
    #[test]
    fn the_deal_has_exactly_one_site() {
        let src = include_str!("sequencer.rs");
        // The tests module is the boundary — not the first `#[cfg(test)]`,
        // which a test-only item inside production code also carries.
        let prod = &src[..src.find("#[cfg(test)]\nmod tests {").expect("tests follow production")];
        let calls = prod.matches("hand_turn_to(deps, ").count();
        assert_eq!(calls, 1, "hand_turn_to is called from start_turn and nowhere else (calls, not the declaration): {calls}");
    }

    /// Round 12: `Summon` (the transient-retry wake) — no ring reset. Queued
    /// like a mention: dealt at once when the ring is idle, after the current
    /// turn when one is live; the rotation resumes from the anchor afterwards.
    #[tokio::test]
    async fn a_summons_command_deals_at_once_when_idle_and_after_the_turn_when_live() {
        // Idle: nothing dealt yet, the summoned participant takes a turn now
        // with its whole backlog.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        post(&storage, "user", None, "hello").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, SequencerCommand::Summon { participant_id: b }).await;
        assert_eq!(seats[1].expect(1).await, vec!["hello"], "idle ring: the summons deals now");
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);

        // Live: A holds; a summons for C waits for A's completion, pre-empts
        // the step to B, and the rotation then resumes from A's place (B).
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active"), ("c", "active")]).await;
        let (a, c) = (seats[0].id, seats[2].id);
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(&tx, SequencerCommand::Summon { participant_id: c }).await;
        seats[2].quiet().await;
        assert!(seats[1].drain().is_empty(), "nothing dealt while A holds");
        post(&storage, "participant", Some("a"), "a spoke").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[2].expect(2).await, vec!["go", "a spoke"], "the summons pre-empts the step to B");
        post(&storage, "participant", Some("c"), "c spoke").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: c, epoch: 2, ending: SPOKE }).await;
        assert_eq!(seats[1].expect(3).await, vec!["go", "a spoke", "c spoke"], "then the rotation resumes at B");
        drop(tx);
        assert!(exited(task).await);
    }

    /// #216 (EYES 47ebc755): a prompt-gate retry is dealt like a summons
    /// while it is due, and expires at its claim once the session was paused
    /// since it was scheduled or a newer turn was dealt to its participant.
    #[tokio::test]
    async fn a_gate_retry_is_dealt_only_while_it_is_due() {
        for case in ["due", "paused-since", "paused-now", "newer-deal"] {
            let (deps, storage, mut seats, activity) = ring_with_activity(&[("worker", "active")]).await;
            let id = seats[0].id;
            post(&storage, "user", None, "hello").await;
            let generation = activity.pause_generation();
            match case {
                "paused-since" => { activity.set_paused(true); activity.set_paused(false); }
                "paused-now" => activity.set_paused(true),
                "newer-deal" => activity.prompt_gate.record_dealt("worker", 4, "p4", "page"),
                _ => {}
            }
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, SequencerCommand::GateRetry { participant_id: id, generation, failed_epoch: 3 }).await;
            if case == "due" {
                assert_eq!(seats[0].expect(1).await, vec!["hello"], "{case}");
            } else {
                seats[0].quiet().await;
            }
            drop(tx);
            assert!(exited(task).await, "{case}");
        }
    }

    #[tokio::test]
    async fn a_watch_wake_at_a_staged_boundary_deals_the_combined_input_once() {
        use crate::storage::NewControlEvent;
        let (mut deps, storage, mut seats, activity) = ring_with_activity(&[("worker", "active")]).await;
        let session = deps.session_id.clone();
        let holder = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(bridge.clone());
        let mut events = bridge.subscribe();
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'eyes'")
            .execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]', role_id = (SELECT id FROM roles WHERE slug = 'eyes') WHERE id = ?")
            .bind(holder).execute(storage.pool()).await.unwrap();
        let watch = storage.upsert_control_watch(&session, holder, "worker", "watch", None, None, true, 0).await.unwrap();
        post(&storage, "user", None, "first task").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, ["first task"]);
        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: holder, epoch: 1, ending: SPOKE }).await;
        let delivery = loop {
            if let crate::signaling::SignalingEvent::StagedDeliveryDue { session_id, finished } =
                tokio::time::timeout(DEADLINE, events.recv()).await.unwrap().unwrap() {
                assert_eq!(session_id, session.as_ref());
                break finished;
            }
        };

        // The stage worker has persisted the user's row, but its release is
        // behind the watch in the ring's queue. Both rows are already readable.
        let pending = storage.insert_control_event(&NewControlEvent {
            session_id: "other".into(), kind: "decision_pending".into(), ..Default::default()
        }).await.unwrap();
        assert!(storage.arm_control_watch(watch.id, pending, "decision_pending").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, pending).await.unwrap());
        let attempt = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        let notice = storage.post_wake_notice(&session, holder, &format!("watch:{}:{pending}", watch.id), "watch woke").await.unwrap().unwrap();
        post(&storage, "user", None, "staged task").await;
        send(&tx, SequencerCommand::HostWake { participant_id: holder, watch_id: watch.id, pending, attempt }).await;
        // Force the whole wake handler to finish before the app's release.
        // A release for an unowned roster reservation is just a FIFO barrier.
        ring_barrier(&tx).await;
        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::StageDeliveryFinished(delivery)).await;
        ring_barrier(&tx).await;
        assert_eq!(seats[0].expect(2).await, ["watch woke", "staged task"]);
        assert!(storage.wake_notice_delivered(holder, notice).await.unwrap());
        assert!(activity.any_busy(), "the combined turn must still be running until its real completion");
        assert!(storage.session_halt(&session).await.unwrap().is_none(), "no synthetic all-pass halt");
        drop(tx);
        assert!(exited(task).await);
    }

    async fn ring_barrier(tx: &mpsc::Sender<SequencerCommand>) {
        let (reply, receipt) = tokio::sync::oneshot::channel();
        send(tx, SequencerCommand::RosterBoundary(BoundaryCommand::Release {
            token: "unowned".into(), reply,
        })).await;
        assert!(tokio::time::timeout(DEADLINE, receipt).await.unwrap().unwrap().is_err());
    }

    /// Plan 5c-2: a watch's `HostWake` is never human input. Read while
    /// paused it is DROPPED — it does not release the pause and is not held
    /// for the resume; while a turn is live it is withheld; while the storage
    /// halt slot holds a halt (declared after the wake's decision) it is
    /// withheld, the ring being the last authority on its own stop; a wake
    /// that is not the watch's current claim (stale, acknowledged, unwatched,
    /// already delivered) or whose controller lost the grant deals nothing;
    /// idle, with nothing standing and the claim current, it deals the named
    /// participant its turn and reports the delivery; a duplicate of a dealt
    /// wake deals nothing more (eyes-2 `09ec1270`).
    /// #199 (EYES, C3 review): a ring started for a session whose Pause is
    /// stored holds from its first command — the Pause is queued before the
    /// ring runs and before the bridge can reach its sender — so the first
    /// thing anyone sends it deals nothing; the same ring started unpaused
    /// deals it.
    #[tokio::test]
    async fn a_ring_started_paused_deals_nothing_until_resume() {
        for paused in [true, false] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
            let b = seats[1].id;
            let bridge = crate::signaling::SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(Arc::clone(&bridge));
            post(&storage, "user", None, "hello").await;
            let (tx, _kick) = crate::core::session::spawn_ring(deps, &bridge, "s1", paused).await;
            send(&tx, SequencerCommand::Summon { participant_id: b }).await;
            if paused {
                seats[1].quiet().await;
                seats[0].quiet().await;
            } else {
                assert_eq!(seats[1].expect(1).await, vec!["hello"], "unpaused: the summons deals");
            }
        }
    }

    #[tokio::test]
    async fn a_host_wake_is_dropped_under_pause_withheld_by_a_standing_halt_and_deals_when_idle() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        // The bridge the callbacks reach, with this storage attached.
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        // B is a controller with a watch whose wake for event 7 is claimed.
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'eyes'").execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]', role_id = (SELECT id FROM roles WHERE slug = 'eyes') WHERE id = ?").bind(b).execute(storage.pool()).await.unwrap();
        let b_slug: String = sqlx::query_scalar("SELECT slug FROM session_participants WHERE id = ?").bind(b).fetch_one(storage.pool()).await.unwrap();
        let watch = storage.upsert_control_watch("s1", b, &b_slug, "w", None, None, true, 0).await.unwrap();
        for _ in 0..7 {
            storage.insert_control_event(&crate::storage::NewControlEvent { session_id: "t".into(), kind: "decision_pending".into(), ..Default::default() }).await.unwrap();
        }
        assert!(storage.arm_control_watch(watch.id, 7, "decision_pending").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, 7).await.unwrap());
        let attempt = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        storage.post_wake_notice("s1", b, &format!("watch:{}:7", watch.id), "[System: watch w woke b]").await.unwrap().unwrap();
        let wake = |pending: i64| SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending, attempt: attempt.clone() };
        post(&storage, "user", None, "hello").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // Paused: the wake is dropped; a later Resume deals nothing from it.
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, wake(7)).await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        send(&tx, SequencerCommand::Resume).await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        // Not the current claim: a stale pending, or the watch acknowledged away.
        send(&tx, wake(6)).await;
        seats[1].quiet().await;
        // A standing halt in storage: withheld, even though the ring itself is idle.
        storage.declare_session_halt("s1", &b_slug, "waiting").await.unwrap();
        send(&tx, wake(7)).await;
        seats[1].quiet().await;
        assert_eq!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().woke_for, None, "withheld: the claim was handed back to the engine");
        storage.claim_control_watch_wake(watch.id, 7).await.unwrap();
        let attempt2 = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        // A stale attempt's outcome cannot touch the new claim.
        bridge.watch_wake_withheld("s1", watch.id, 7, &attempt, "stale").await;
        assert_eq!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().woke_for, Some(7), "fenced by the lease stamp");
        // The halt released in storage (as the bridge does before it sends): the wake deals B its turn.
        storage.clear_session_halt("s1").await.unwrap();
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 7, attempt: attempt2.clone() }).await;
        let dealt = seats[1].expect(2).await;
        assert_eq!(dealt, vec!["[System: watch w woke b]", "hello"], "idle, unhalted, claim current: the wake deals the named participant its backlog, notice included");
        seats[0].quiet().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let w = storage.control_watch_by_id(watch.id).await.unwrap().unwrap();
        assert!(w.wake_delivered_at.is_some(), "the ring's acknowledgement is the delivery: {w:?}");
        // A duplicate of the dealt wake (a resend after a lost marker) deals
        // nothing more: the claim is delivered, and the ring's own receipt
        // says the notice was dealt.
        post(&storage, "participant", Some(&b_slug), "b spoke").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[0].expect(3).await, vec!["[System: watch w woke b]", "hello", "b spoke"], "the rotation steps to A as after any completion");
        post(&storage, "participant", Some("a"), "a spoke").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 2, ending: SPOKE }).await;
        seats[1].expect(1).await;
        post(&storage, "participant", Some(&b_slug), "b again").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 3, ending: SPOKE }).await;
        seats[0].expect(1).await;
        post(&storage, "participant", Some("a"), "a again").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 4, ending: SPOKE }).await;
        seats[1].expect(1).await;
        post(&storage, "participant", Some(&b_slug), "b done").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 5, ending: SPOKE }).await;
        seats[0].expect(1).await;
        post(&storage, "participant", Some("a"), "a done").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 6, ending: SPOKE }).await;
        seats[1].expect(1).await;
        storage.declare_session_halt("s1", &b_slug, "all done").await.unwrap();
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(b) }).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 7, ending: TurnEnding::Done }).await;
        seats[0].quiet().await;
        // Even with its marker wiped (a lost write), the receipt dedupes.
        sqlx::query("UPDATE control_watches SET wake_delivered_at = NULL WHERE id = ?").bind(watch.id).execute(storage.pool()).await.unwrap();
        storage.clear_session_halt("s1").await.unwrap();
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 7, attempt: attempt2.clone() }).await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_delivered_at.is_some(), "the receipt restored the marker instead of dealing again");
        // A deal that cannot deliver (B's stdin is gone): `release_ring`
        // returns, the notice never reached B, so the marker stays NULL and
        // the claim stays for a later attempt (eyes-2 `4fe7a60d`).
        storage.ack_control_watch(watch.id, 7, 7).await.unwrap();
        storage.insert_control_event(&crate::storage::NewControlEvent { session_id: "t".into(), kind: "gate_urgent".into(), ..Default::default() }).await.unwrap();
        assert!(storage.arm_control_watch(watch.id, 8, "gate_urgent").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, 8).await.unwrap());
        let attempt_gone = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        storage.post_wake_notice("s1", b, &format!("watch:{}:8", watch.id), "[System: watch w woke b again]").await.unwrap().unwrap();
        storage.clear_session_halt("s1").await.unwrap();
        let seat_b = seats.remove(1);
        drop(seat_b);
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 8, attempt: attempt_gone }).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let w = storage.control_watch_by_id(watch.id).await.unwrap().unwrap();
        assert_eq!((w.woke_for, w.wake_delivered_at.clone()), (Some(8), None), "returning is not delivering: {w:?}");
        assert!(storage.session_halt("s1").await.unwrap().is_some(), "the failed deal declared the host's halt");
        // A revoked grant: a current claim still deals nothing (B's seat is
        // gone, so a deal would also fail; the grant check comes first).
        storage.ack_control_watch(watch.id, 8, 8).await.unwrap();
        storage.insert_control_event(&crate::storage::NewControlEvent { session_id: "t".into(), kind: "health".into(), ..Default::default() }).await.unwrap();
        assert!(storage.arm_control_watch(watch.id, 9, "health").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, 9).await.unwrap());
        let attempt3 = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        storage.post_wake_notice("s1", b, &format!("watch:{}:9", watch.id), "[System: watch w woke b once more]").await.unwrap().unwrap();
        storage.clear_session_halt("s1").await.unwrap();
        sqlx::query("UPDATE roles SET capabilities = '[]' WHERE slug = 'eyes'").execute(storage.pool()).await.unwrap();
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 9, attempt: attempt3.clone() }).await;
        seats[0].quiet().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().woke_for, None, "withheld for the grant: claim handed back");
        // An unreadable receipt withholds too — never a deal on unknown evidence.
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'eyes'").execute(storage.pool()).await.unwrap();
        storage.claim_control_watch_wake(watch.id, 9).await.unwrap();
        let attempt4 = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        sqlx::query("DROP TABLE participant_deliveries").execute(storage.pool()).await.unwrap();
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 9, attempt: attempt4 }).await;
        seats[0].quiet().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().woke_for, None, "withheld on an unreadable receipt: claim handed back, nothing dealt");
        drop(tx);
        assert!(exited(task).await);
    }

    /// A ring whose controller B a watch has just woken out of B's own halt
    /// (`wake_at`: its countdown), B holding the turn the wake dealt.
    async fn woken_out_of_a_halt(
        wake_at: Option<&str>,
    ) -> (Arc<crate::signaling::SignalingBridge>, Storage, Vec<Seat>, mpsc::Sender<SequencerCommand>, tokio::task::JoinHandle<()>) {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'eyes'").execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]', role_id = (SELECT id FROM roles WHERE slug = 'eyes') WHERE id = ?").bind(b).execute(storage.pool()).await.unwrap();
        let watch = storage.upsert_control_watch("s1", b, "b", "w", None, None, true, 0).await.unwrap();
        let event = storage.insert_control_event(&crate::storage::NewControlEvent { session_id: "t".into(), kind: "decision_pending".into(), ..Default::default() }).await.unwrap();
        assert!(storage.arm_control_watch(watch.id, event, "decision_pending").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, event).await.unwrap());
        let attempt = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        storage.post_wake_notice("s1", b, &format!("watch:{}:{event}", watch.id), "[System: watch w woke b]").await.unwrap().unwrap();
        match wake_at {
            Some(at) => storage.declare_temporary_session_halt_stamped("s1", "b", "Which colour?", at).await.unwrap(),
            None => storage.declare_session_halt_stamped("s1", "b", "Which colour?").await.unwrap(),
        };
        // The engine's release (`deliver_wake`): the halt kept, then cleared.
        let halt = storage.session_halt_snapshot("s1").await.unwrap().unwrap();
        bridge.remember_released_halt("s1", b, halt);
        storage.clear_session_halt("s1").await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: event, attempt }).await;
        assert_eq!(seats[1].expect(1).await, vec!["[System: watch w woke b]"]);
        (bridge, storage, seats, tx, task)
    }

    /// The halt standing once the ring has yielded.
    async fn halt_after_the_yield(storage: &Storage) -> crate::storage::HaltSnapshot {
        for _ in 0..200 {
            if let Some(halt) = storage.session_halt_snapshot("s1").await.unwrap() {
                return halt;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the ring yielded without a halt");
    }

    #[tokio::test]
    async fn a_watch_waking_a_dormant_controller_keeps_a_future_timer_after_say_and_pass() {
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        for wake_at in [Some(future.as_str()), None] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let id = seats[0].id;
            sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
            sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]', role_id = (SELECT id FROM roles WHERE slug = 'hands') WHERE id = ?").bind(id).execute(storage.pool()).await.unwrap();
            let actor = storage.controller_actor("s1", "a").await.unwrap();
            storage.upsert_control_watch("s1", id, "a", "w", None, None, true, 0).await.unwrap();
            match wake_at {
                Some(at) => storage.declare_temporary_session_halt_stamped("s1", "a", "Check again", at).await.unwrap(),
                None => storage.declare_session_halt_stamped("s1", "a", "Check again").await.unwrap(),
            };
            for agent in ["one", "two"] {
                storage.insert_control_event(&crate::storage::NewControlEvent {
                    session_id: "t".into(), kind: "health".into(), agent: Some(agent.into()),
                    detail: Some(crate::storage::ENDED_BY_RESTART.into()), ..Default::default()
                }).await.unwrap();
            }

            let bridge = crate::signaling::SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            let activity = crate::core::ActivityTracker::new(
                "s1".to_string(), Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["a".to_string()],
            );
            bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
            deps.activity = Some(activity.clone());
            deps.bridge = Some(Arc::clone(&bridge));
            bridge.retry_all_watches().await;
            assert_eq!(storage.sessions_with_pending_attention_watch().await.unwrap(), ["s1"]);
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            bridge.register_session_sequencer("s1".into(), tx.clone()).await;
            send(&tx, SequencerCommand::BootEnded).await;
            assert!(seats[0].expect(1).await[0].contains("watch w woke a"));
            assert!(storage.session_halt("s1").await.unwrap().is_none());
            bridge.register_mcp_token("s1", "a", "fixture");
            let proof = bridge.mcp_token_proof("s1", "a", Some("fixture"));
            bridge.say("s1", "a", &"x".repeat(100), proof.as_ref()).await.unwrap();
            let inbox = bridge.control_inbox(&storage, &actor, None, false).await.unwrap();
            bridge.control_watch_ack(&storage, &actor, "w", inbox["marks"]["w"].as_i64().unwrap()).await.unwrap();
            // Neither part alone would override the pass. Together they do.
            // The following empty page then yields a full lap of passes.
            let body = "y".repeat(109);
            post(&storage, "participant", Some("a"), &body).await;
            let ending = turn_ending(false, false, true, &body, activity.end_said("a", Some(1)));
            assert_eq!(ending, SPOKE);
            send(&tx, SequencerCommand::TurnComplete { participant_id: id, epoch: 1, ending }).await;
            let halt = halt_after_the_yield(&storage).await;
            bridge.unregister_session("s1").await;
            drop(tx);
            assert!(exited(task).await);
            let said = notices(&storage).await;
            if let Some(at) = wake_at {
                assert_eq!((halt.reason.as_str(), halt.by.as_str(), halt.wake_at.as_deref()), ("Check again", "a", Some(at)));
                assert!(said.iter().any(|n| n.contains("the halt it released stands again") && n.contains(at)), "{said:?}");
            } else {
                assert_eq!(halt.by, "system");
                assert!(said.iter().any(|n| n.contains("Every participant passed")), "{said:?}");
            }
        }
    }

    /// Everyone only passes on a watch's wake: the halt the wake released
    /// stands again with its text and its declarer, and the channel says so
    /// in place of the generic yield.
    #[tokio::test]
    async fn a_lap_of_passes_on_a_watchs_wake_puts_the_released_halts_text_and_declarer_back() {
        let (bridge, storage, mut seats, tx, task) = woken_out_of_a_halt(None).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 1, ending: PASSED }).await;
        seats[0].expect(1).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 2, ending: PASSED }).await;
        let halt = halt_after_the_yield(&storage).await;
        assert_eq!((halt.reason.as_str(), halt.by.as_str(), halt.wake_at), ("Which colour?", "b", None));
        for seat in &mut seats { seat.quiet().await; }
        let said = notices(&storage).await;
        assert!(said.iter().any(|n| n.contains("the halt it released stands again")), "{said:?}");
        assert_eq!(said.len(), 2, "the wake and the restoration, no generic yield: {said:?}");
        assert!(bridge.released_halts.lock().unwrap().is_empty(), "put back once");
        // The ring rests under it as under any declared halt: a relay's
        // summons deals nothing, and the user's message does.
        post(&storage, "system", None, "a relayed line").await;
        send(&tx, SequencerCommand::Summon { participant_id: seats[0].id }).await;
        for seat in &mut seats { seat.quiet().await; }
        assert_eq!(storage.session_halt_snapshot("s1").await.unwrap().unwrap().halt_id, halt.halt_id, "the same halt stands");
        post(&storage, "user", None, "blue").await;
        send(&tx, user_message()).await;
        assert!(seats[0].woken().await.iter().any(|row| row == "blue"));
        drop(tx);
        assert!(exited(task).await);
    }

    /// The countdown comes back while it is still ahead, and a time that has
    /// passed is not declared again.
    #[tokio::test]
    async fn a_halt_put_back_keeps_a_wake_time_that_has_not_passed() {
        let at = |hours: i64| (chrono::Utc::now() + chrono::Duration::hours(hours)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for (wake_at, kept) in [(at(1), true), (at(-1), false)] {
            let (_bridge, storage, mut seats, tx, task) = woken_out_of_a_halt(Some(&wake_at)).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 1, ending: PASSED }).await;
            seats[0].expect(1).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 2, ending: PASSED }).await;
            let halt = halt_after_the_yield(&storage).await;
            assert_eq!((halt.reason.as_str(), halt.by.as_str()), ("Which colour?", "b"));
            assert_eq!(halt.wake_at, kept.then_some(wake_at));
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// What replaces the released halt: the woken controller's own words, a
    /// halt declared since, or the user. A peer's words do not.
    #[tokio::test]
    async fn a_released_halt_is_put_back_only_when_nothing_took_its_place() {
        // The woken controller speaks; later everyone passes.
        let (bridge, storage, mut seats, tx, task) = woken_out_of_a_halt(None).await;
        post(&storage, "participant", Some("b"), "the run is green").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 1, ending: SPOKE }).await;
        seats[0].expect(2).await;
        assert!(bridge.released_halts.lock().unwrap().is_empty(), "what it said stands instead");
        drop(tx);
        assert!(exited(task).await);

        // It passes and the peer speaks: the peer's words replace nothing.
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        for wake_at in [None, Some(future.as_str())] {
            let (bridge, storage, mut seats, tx, task) = woken_out_of_a_halt(wake_at).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 1, ending: PASSED }).await;
            seats[0].expect(1).await;
            post(&storage, "participant", Some("a"), "nothing from me either").await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 2, ending: SPOKE }).await;
            seats[1].expect(1).await;
            assert!(!bridge.released_halts.lock().unwrap().is_empty(), "a peer's words leave it");
            // The lap it spoke in ends, and the next one is only passes.
            for (epoch, (holder, next)) in [(1, 0), (0, 1), (1, 0), (0, 1)].into_iter().enumerate() {
                assert!(storage.session_halt("s1").await.unwrap().is_none(), "not before a lap of passes");
                post(&storage, "system", None, "a line to deal").await;
                send(&tx, SequencerCommand::TurnComplete { participant_id: seats[holder].id, epoch: epoch as u64 + 3, ending: PASSED }).await;
                if seats[next].extra_wire().await.is_none() {
                    break;
                }
            }
            let halt = halt_after_the_yield(&storage).await;
            assert_eq!(halt.reason, "Which colour?");
            assert_eq!(halt.wake_at.as_deref(), wake_at);
            drop(tx);
            assert!(exited(task).await);
        }

        // The user speaks before the lap ends.
        let (bridge, storage, mut seats, tx, task) = woken_out_of_a_halt(None).await;
        post(&storage, "user", None, "blue").await;
        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 1, ending: PASSED }).await;
        seats[0].woken().await;
        assert!(bridge.released_halts.lock().unwrap().is_empty(), "the user's word stands instead");
        drop(tx);
        assert!(exited(task).await);

        // A halt declared since.
        let (bridge, _storage, _seats, tx, task) = woken_out_of_a_halt(None).await;
        bridge.mark_awaiting_user("s1".into(), "b".into(), "A newer question".into()).await;
        assert!(bridge.released_halts.lock().unwrap().is_empty(), "the newer halt stands instead");
        drop(tx);
        assert!(exited(task).await);
    }

    /// The pause gate names the exemption: a `HostWake` is never held.
    #[test]
    fn a_host_wake_is_exempt_from_the_pause_hold_and_never_a_user_message() {
        let src = include_str!("sequencer.rs");
        // The tests module is the boundary — not the first `#[cfg(test)]`,
        // which a test-only item inside production code also carries.
        let prod = &src[..src.find("#[cfg(test)]\nmod tests {").expect("tests follow production")];
        assert!(prod.contains("SequencerCommand::Pause | SequencerCommand::Resume | SequencerCommand::HostWake { .. })"), "the pause hold exempts HostWake so it is dropped, never replayed");
        let arm = prod.split("SequencerCommand::HostWake { participant_id, watch_id, pending, attempt } => {").nth(1).expect("the HostWake arm");
        let arm = &arm[..arm.find("SequencerCommand::MessageStaged if state.boot_hold").expect("the next arm")];
        assert!(arm.contains("state.paused") && arm.contains("holds_wakes()"), "a Pause is checked in the arm itself");
        assert!(arm.contains("session_halt(&deps.session_id)"), "the storage halt slot is the ring's own authority check");
        assert!(arm.contains("control_watch_by_id(watch_id)") && arm.contains("wake_notice_delivered(") && arm.contains("controller_actor("), "the claim, the receipt and the grant are checked before the deal");
        assert!(arm.contains("watch_wake_withheld") && arm.contains("watch_wake_consumed"), "the bridge hears the outcome either way");
        assert!(!arm.contains("UserMessage"), "a wake never becomes a UserMessage");
    }

    /// rc3 **D17**, the whole of it: a mention hands the next turn to the named
    /// participant, and the rotation carries on from where it was.
    ///
    /// **Three active participants, not two, and that is what makes the second
    /// half falsifiable.** With A and B only, "resume where it was" and "reset
    /// to the front" name the same participant after B's turn, so a summons
    /// implemented as a reset would pass. With A, B and C the two answers differ
    /// — C if the rotation resumed, A if it restarted — and only one of them is
    /// D17 #4.
    #[tokio::test]
    async fn a_summons_takes_one_turn_and_the_rotation_resumes_where_it_was() {
        let (deps, storage, mut seats) = ring(&[
            ("a", "active"),
            ("b", "active"),
            ("c", "active"),
            ("adv", "on_mention"),
        ])
        .await;
        let (a, b, adv) = (seats[0].id, seats[1].id, seats[3].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2 → B");

        // The user speaks mid-rotation and names the advisor. The turn is
        // B's — nothing cancels it, exactly as with any other user message —
        // but the NEXT one is the advisor's.
        post(&storage, "user", None, "@adv thoughts?").await;
        send(&tx, summoning(&[adv])).await;
        assert_eq!(
            seats[3].expect(2).await,
            vec!["go", "@adv thoughts?"],
            "the summoned participant takes the next turn, not the front of the ring — \
             and a first wake carries its WHOLE backlog, because a dormant \
             participant's cursor has never moved"
        );

        // …and exactly one. After it speaks the rotation resumes from B, which
        // is where it was interrupted.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: adv,
                epoch: 3,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[2].expect(2).await,
            vec!["go", "@adv thoughts?"],
            "the ring resumes at C — the place after B — rather than restarting at A"
        );

        drop(tx);
        assert!(exited(task).await);
        assert_eq!(
            seats[3].drain(),
            nothing(),
            "one summons is one turn: the advisor drops back out until named again"
        );
        // B's completion never came, so it holds no second turn either. The
        // point is A: a summons must not have quietly reset the cycle.
        assert_eq!(seats[0].drain(), nothing(), "A was not woken a second time");
        let _ = b;
    }

    #[tokio::test]
    async fn mentions_take_their_turns_in_the_order_written() {
        // D17 #3. `@x @y` is two summonses, not a choice between them, and the
        // order is the user's.
        let (deps, storage, mut seats) = ring(&[
            ("a", "active"),
            ("x", "on_mention"),
            ("y", "on_mention"),
        ])
        .await;
        let (x, y) = (seats[1].id, seats[2].id);
        post(&storage, "user", None, "both of you").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, summoning(&[x, y])).await;
        assert_eq!(seats[1].expect(1).await, vec!["both of you"], "X first");
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: x,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(seats[2].expect(1).await, vec!["both of you"], "then Y");
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: y,
                epoch: 2,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["both of you"],
            "the queue empties and the ring takes over"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_summons_that_cannot_be_honoured_is_dropped_and_the_ring_still_moves() {
        // The race, not the ordinary case: an `@word` naming nobody never
        // reaches this loop, because `AppState::resolve_mentions` drops it and
        // the message arrives as a plain reset. What DOES reach here is a
        // participant that was live when the user typed and is gone by the time
        // the turn is handed out.
        //
        // The cost of getting this wrong is the worst failure the ring has: a
        // turn handed to a participant with no process behind it completes
        // never, and the cycle stops there for good.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "user", None, "go").await;
        // An id no participant holds — the same state a deleted row leaves.
        let ghost = 9_999;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, summoning(&[ghost])).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the summons is dropped and the ring hands the turn out as usual"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_summons_after_a_halt_clears_the_tally_the_halt_was_built_on() {
        // **The false arrival, reached down the mention path.** A user message
        // clears the done tally; a message that NAMES someone does not go to the
        // front of the ring, so the clear cannot ride the restart the way it
        // does for an ordinary one.
        //
        // Left unhandled the sequence is: the ring converges and halts, the user
        // summons an advisor, the advisor PASSES (a pass records no vote and
        // clears nothing), `all_active_voted_done` still sees the votes from
        // before the user spoke, and the session halts again — with the actives
        // never having read the message that restarted it.
        //
        // Delete the `user_spoke ||` in `advance_turn`'s clear and this test
        // times out on the last `expect`.
        let (deps, storage, mut seats) = ring(&[
            ("a", "active"),
            ("b", "active"),
            ("adv", "on_mention"),
        ])
        .await;
        let (a, b, adv) = (seats[0].id, seats[1].id, seats[2].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: TurnEnding::Done,
            },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 2,
                ending: TurnEnding::Done,
            },
        )
        .await;
        // Both actives have voted done: the cycle has yielded to the user. The
        // halt wakes nobody, so there is no delivery to await — `quiet` is the
        // barrier, exactly as in `the_cycle_halts_when_every_active_participant_votes_done`.
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "the tally is complete — this test is about what happens next"
        );

        post(&storage, "user", None, "@adv one more thing").await;
        send(&tx, summoning(&[adv])).await;
        assert_eq!(
            seats[2].expect(2).await,
            vec!["go", "@adv one more thing"],
            "the summons releases the halt and hands the advisor the turn"
        );
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "the user speaking un-converges the session, whether or not they named someone"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: adv,
                epoch: 4,
                ending: TurnEnding::Passed,
            },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["@adv one more thing"],
            "the ring carries on: A reads the message the halt would have swallowed"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_completion_from_a_superseded_turn_does_not_advance_the_ring() {
        // The hazard `TurnComplete`'s participant id exists for. A user message
        // resets the ring while the previous holder is still mid-turn; that
        // turn's completion then arrives BEHIND the reset. Payload-free it
        // would advance the ring off the participant the reset just woke, so
        // two agents would hold a turn at once.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "r1").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["r1"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["r1"], "B now holds the turn");

        // The user speaks over B's turn. Waiting on A's wake is what makes the
        // next line's ordering a fact rather than a race.
        post(&storage, "user", None, "r2").await;
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["r2"], "the ring reset to A");

        // B's turn ends, late.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[1].drain(),
            nothing(),
            "the superseded completion advanced nothing: B was not re-woken behind A"
        );
        assert_eq!(seats[0].drain(), nothing(), "and A was not woken twice");
    }

    #[tokio::test]
    async fn a_completion_from_a_turn_the_user_restarted_is_discarded() {
        // The case `participant_id` alone CANNOT catch, and the commonest one
        // there is: the user interjects while the FIRST participant is mid-turn,
        // so the reset re-wakes that same participant. The stale completion then
        // names the live holder and passes an identity check — stepping the ring
        // off a participant woken moments ago, which puts two agents on a turn at
        // once. Only the epoch separates the two turns.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "r1").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["r1"]);

        // The user speaks over A's own turn. The ring resets to its first place,
        // which IS A — same participant, new turn. Waiting on the wake is what
        // makes the ordering below a fact rather than a race.
        post(&storage, "user", None, "r2").await;
        send(&tx, user_message()).await; // epoch 2, A again
        assert_eq!(
            seats[0].expect(1).await,
            vec!["r2"],
            "the reset re-woke the SAME participant — the whole point of this case"
        );

        // A's first turn ends, late, carrying the epoch it was handed.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        // Proven with the channel still OPEN. Dropping `tx` here instead would
        // abort any delivery the guard wrongly allowed, and an empty seat would
        // then prove nothing — this test passed with the epoch compare removed
        // until it was written this way.
        seats[1].quiet().await;

        // And the live turn is untouched: completing THAT epoch does advance,
        // so the silence above was the guard working rather than the ring being
        // stuck.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 2,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[1].expect(2).await,
            vec!["r1", "r2"],
            "the live completion steps the ring the stale one could not"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_user_message_resets_the_cycle_to_the_first_participant() {
        // Router-inventory #12's ring half. The reset is a REWIND, and a rewind
        // is only distinguishable from a step in the MIDDLE of a ring: this one
        // is three deep with the turn parked on B, so back-to-the-front lands on
        // A and one-more-place lands on C.
        //
        // Every other reset in this file runs on a ring of two, where the step
        // from B and the rewind to A are the same participant. Ignore `reset`
        // entirely and, of the tests that were here before this one, only
        // `a_completion_from_a_turn_the_user_restarted_is_discarded` notices —
        // and there it fails as a wake that never came, which reads as the epoch
        // guard rather than as the ring.
        //
        // The middle seat is what this test holds. A rewind that is correct from
        // the FRONT and merely steps from anywhere else passes every test that
        // was here before this one — including that one, whose reset lands while
        // A holds. `a_failed_reset_clears_the_tally_but_leaves_the_turn_in_flight`
        // notices it too, but as an uncleared tally: that narrowing takes
        // `current` away from the clear as well, so it fails on a vote. This is
        // the only test that fails on the RING.
        let (deps, storage, mut seats) =
            ring(&[("a", "active"), ("b", "active"), ("c", "active")]).await;
        let a = seats[0].id;
        let c = seats[2].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // Each wake is awaited before the next command goes in: the drain selects
        // commands first and biased, so anything sent ahead of a wake can cut
        // short the drain that would have produced it.
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "epoch 2 — the turn is now parked in the middle of the ring"
        );

        // The user speaks over B's turn. The row is posted BEFORE the command,
        // which is what makes the wire below a fact rather than a race.
        post(&storage, "user", None, "u2").await;
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["u2"],
            "the ring went back to its FIRST place, not on to the place after B"
        );

        // C is where a plain step would have landed, and both rows are still
        // past its cursor — so its silence is the rewind rather than an empty
        // backlog. With the control channel still OPEN: dropping `tx` first
        // would abort a delivery a stepping loop had already begun.
        assert!(
            !storage.unread_for_participant(c).await.unwrap().rows.is_empty(),
            "the silence has to be the rewind, not an empty backlog"
        );
        seats[2].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_cycle_halts_when_every_active_participant_votes_done() {
        // The cycle runs until every ACTIVE participant agrees there is nothing
        // left to do. Two actives here, so it takes two done votes with no
        // substantive output between them.
        //
        // "Halts" means NO FURTHER WAKE ARRIVES, which a bare `recv().await`
        // cannot tell from a hang and a dropped `tx` cannot tell from a delivery
        // it aborted — the drain is biased on commands, so a closed control
        // channel stops a wake the halt was supposed to prevent, and a halt
        // asserted that way passes with the consensus check removed. `quiet()`
        // is the instrument: a bounded window with the channel still OPEN.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A has nothing to add. One vote of two is not consensus, so the ring
        // steps — and this is also what says the halt below is the SECOND vote
        // arriving rather than the first one halting everything.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "one done vote of two is not consensus — the cycle continues"
        );

        // An unread row for whoever would be woken next. Without it every
        // silence below would also be what a sequencer that stepped the ring
        // and found an empty backlog produces, and the test would prove nothing
        // — a ring step delivers no wire when there is nothing past the cursor.
        post(&storage, "system", None, "host note").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the halt, not an empty backlog"
        );

        // B votes done too: every active participant has now declared done with
        // nothing substantive between the two votes, so the session yields.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "the arrival is durable in the roster, which is where a host reads it"
        );

        // Nothing can complete a turn that is not in flight. A late completion
        // for the turn that halted the cycle — a retry, a supervisor echoing
        // the last one back after a respawn — is discarded rather than
        // re-entering the cycle.
        //
        // **`done: false` is what makes this assertion mean anything.** Repeat
        // the halting vote instead and a loop that accepted it would record the
        // same vote, find the same consensus and fall silent for the same
        // reason: the silence proves nothing, and both `*holder = None` and
        // `*epoch += 1` can be deleted with the suite still green. A
        // SUBSTANTIVE late completion separates them — taken as live it clears
        // the tally and steps the ring, so the silence and the intact tally
        // below are two independent observations of the same discard.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "a completion arriving after the halt did not reset the tally"
        );

        // Halted, not dead. The user speaking restarts the cycle at the front
        // of the ring — without this the silence above would also be what a
        // wedged loop looks like — and it clears the tally on the way in.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["host note"],
            "the user's message restarts the cycle at the front of the ring"
        );
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "and resets the tally: a vote cast before the user spoke cannot count \
             toward the next arrival"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A pass cannot complete the tally**, which is the property the whole
    /// third ending exists for (design §1; rc3 decisions).
    ///
    /// The shape is the sharpest one available on a ring of two: A votes done,
    /// so the tally is one vote short, and B — the participant whose vote would
    /// complete it — passes instead. Read as a done vote that is consensus and
    /// the session halts; read as a pass it is a session where one participant
    /// is finished and the other simply had nothing this round, which has not
    /// arrived anywhere.
    ///
    /// The wake at the end is what makes the assertion positive rather than a
    /// silence that could mean anything.
    #[tokio::test]
    async fn a_pass_does_not_complete_the_consensus_tally() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // One vote of two. The tally now needs exactly B.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);

        // The pass row the pump posts alongside the completion (`pump.rs`
        // PASS_NOTICE). Posted here because the sequencer writes no rows — and
        // it is also what gives A something unread to be woken WITH, so the
        // wake below is a real observation rather than an empty-backlog no-op.
        post(&storage, "participant", Some("b"), "(passed — nothing to add this round)").await;

        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: PASSED },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["(passed — nothing to add this round)"],
            "B passed rather than voting done, so the cycle continues to A"
        );
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "a pass casts NO vote — the tally is still one short in the roster, \
             which is where a host reads it"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// A pass **retracts the passer's own done vote**, and this is the case
    /// where that matters: without it, a vote cast two rounds ago is still
    /// standing when the other participants converge, and the session halts on
    /// an arrival its own passer had already withdrawn from.
    ///
    /// Built out of two passes and two done votes on a ring of two:
    ///
    /// | step | ending | votes after |
    /// |---|---|---|
    /// | A, epoch 1 | `Done` | A=1 B=0 |
    /// | B, epoch 2 | `Passed` | A=1 B=0 |
    /// | A, epoch 3 | `Passed` | **A=0** B=0 |
    /// | B, epoch 4 | `Done` | A=0 B=1 → no consensus |
    ///
    /// Drop the retraction and the last row reads A=1 B=1, so the cycle halts
    /// on epoch 4 and the final wake never arrives.
    /// **A pass retracts the passer's PHASE vote too — through the SEQUENCER.**
    ///
    /// `a_retraction_takes_only_the_retractors_own_vote` covers the storage
    /// function; it says nothing about whether the ring ever calls it. My own
    /// wire check proved the difference: stubbing out the call in
    /// `record_turn_ending` left that storage test green, because it never
    /// touches this path. Pin the wire, not the halves.
    #[tokio::test]
    async fn a_pass_retracts_the_passers_own_phase_vote() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        // Both vote to advance: the tally is complete before anybody passes.
        for id in [a, b] {
            storage.cast_phase_vote("s1", id, "Plan", "fp1", 0).await.unwrap();
        }
        assert!(
            storage.all_active_voted_to_advance("s1", "Plan", "fp1", 0).await.unwrap(),
            "precondition: the phase would advance right now"
        );

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        post(&storage, "participant", Some("a"), "a passes").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: PASSED },
        )
        .await;
        // B's backlog carries both rows: it had not been dealt a turn yet, so
        // "go" is still unread for it when A's pass arrives.
        assert_eq!(seats[1].expect(2).await, vec!["go", "a passes"]);

        assert!(
            !storage.all_active_voted_to_advance("s1", "Plan", "fp1", 0).await.unwrap(),
            "A passed, so A's vote is withdrawn and the phase must not advance"
        );
        // 0076 (Batch 9 T6c): a retraction MARKS its row instead of deleting
        // it — the audit question "voted, then passed?" is answerable now. The
        // property this test pins is unchanged: only A's OWN vote leaves the
        // live tally; B's stands.
        let live: Vec<(i64,)> = sqlx::query_as(
            "SELECT participant_id FROM phase_votes \
             WHERE session_id = 's1' AND retracted_at IS NULL",
        )
        .fetch_all(storage.pool())
        .await
        .unwrap();
        assert_eq!(
            live,
            vec![(b,)],
            "its OWN only — clearing the session would let a participant with \
             nothing to say wipe everyone else's converged votes"
        );
        let retracted: Vec<(i64,)> = sqlx::query_as(
            "SELECT participant_id FROM phase_votes \
             WHERE session_id = 's1' AND retracted_at IS NOT NULL",
        )
        .fetch_all(storage.pool())
        .await
        .unwrap();
        assert_eq!(retracted, vec![(a,)], "A's row survives as the audit record of the pass");

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_pass_retracts_the_passers_own_stale_done_vote() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);

        post(&storage, "participant", Some("b"), "b passes").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: PASSED },
        )
        .await;
        assert_eq!(seats[0].expect(1).await, vec!["b passes"]);

        // A passes on top of its OWN done vote from epoch 1. That vote is what
        // this turn supersedes.
        post(&storage, "participant", Some("a"), "a passes").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: PASSED },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["a passes"]);
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "A's epoch-1 vote is gone: A itself replaced it with a pass"
        );

        // B now votes done. With A's vote retracted this is one of two and the
        // ring steps; with it standing it would be the second of two and halt.
        post(&storage, "system", None, "host note").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 4, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["host note"],
            "B's done vote is the FIRST of two, not the second — A withdrew its own"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// **A ring where everyone passes never halts by consensus, and nothing in
    /// this file bounds it.** Stated as a test rather than a comment because it
    /// is the shape a reader will most want reassurance about, and the honest
    /// answer is that the reassurance does not exist yet.
    ///
    /// Three full rounds of nothing but passes, and every one of them hands out
    /// the next turn. Note what does NOT stop it: a user message resets the
    /// cycle to the front and hands out another turn, so the steer redirects
    /// this ring rather than ending it. The module doc lists what actually
    /// does. The mechanical backstop is the round cap (rc3 decisions D2,
    /// default 500, `0` = off), which is a separate unshipped slice and
    /// deliberately not built here.
    ///
    /// Note what the rounds cost: each pass is a ROW, so the next participant
    /// always has something unread and is always woken. An all-pass ring is
    /// therefore not self-limiting through an empty backlog either — it is a
    /// real spend, which is precisely why the cap is owed.
    /// rc3 **D31**: a refused handover takes its busy flag back with it.
    ///
    /// `hand_over` runs `hand_turn_to`, which records the holder AND marks it
    /// busy — deliberately one event. The D22 blocked-check fires AFTER that, so
    /// the participant being refused a turn has already been marked as working,
    /// and nothing would ever clear it: the pump clears its own flag at ITS turn
    /// end, and this participant never receives a turn to end.
    ///
    /// Reported from `s-382d3d18` as a session that claimed both states at once
    /// — the halt banner reading "waiting on your answer" directly above "HANDS
    /// is working — the turn hasn't ended yet". Ninety seconds later the stall
    /// watchdog called HANDS `stalled`, because `busy` is a precondition of that
    /// verdict, so a cosmetic-looking lie became a health verdict.
    #[tokio::test]
    async fn a_declared_halt_parks_the_ring_before_any_handover_is_minted() {
        // **Changed subject at rc3 D35 — this was D31's take-back test.** Under
        // D22 a park kept dealing, so the ring could mint a handover (marking
        // the next participant busy) and then refuse it, and D31 existed to
        // take that flag back. The halt now parks dealing at the TOP of
        // `advance_turn`, before any handover exists — so the take-back is not
        // "handled", it is unreachable, and this pins the stronger property:
        // after a halt, no busy flag is ever set for a turn nobody received.
        let (deps, storage, mut seats, activity) =
            ring_with_activity(&[("a", "active"), ("b", "active")]).await;
        let (a, _b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        assert!(activity.is_busy_slug("a"), "the holder is marked working");

        // A declares a halt. The ring stops where it stands: B is never handed
        // a turn, so B is never marked working — there is nothing to take back.
        post(&storage, "system", None, "host note").await;
        send(&tx, halt_by(a)).await;
        seats[1].quiet().await;
        assert!(
            !activity.is_busy_slug("b"),
            "no handover was minted under the halt, so nobody NEW reads as working — \
             this is the session that used to say halted and working at once"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 **D27** — a full lap of passes yields to the user.
    ///
    /// The bug this closes cost real money in `s-8ac0d2d0`: boot finished before
    /// the user had given a task, so every participant passed, and the ring kept
    /// dealing turns. 23 provider calls in 77 seconds, each carrying ~240 KB, to
    /// produce "(passed — nothing to add this round)". The only floor was the
    /// 500-lap round cap — over five hours at that rate — so the user stopped it
    /// by hand, which is the one thing a backstop exists to make unnecessary.
    ///
    /// **Not consensus, and the sibling test below is why the distinction has to
    /// hold.** Consensus is every participant saying it is FINISHED, which ends
    /// the work and needs `done` votes. This says nobody has anything to add
    /// right now, which ends the LAP. A pass still casts no vote.
    #[tokio::test]
    async fn a_full_lap_of_passes_yields_to_the_user() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A passes. One pass is not a lap — the ring must still reach B.
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: PASSED })
            .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "a single pass steps the ring");

        // An unread row for whoever would be woken next, so the silence below is
        // the yield rather than a step that found nothing to hand over.
        post(&storage, "user", None, "still here").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the yield, not an empty backlog"
        );

        // B passes too: the lap wraps with nobody having spoken.
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: PASSED })
            .await;
        seats[0].quiet().await;
        seats[1].quiet().await;

        // And it SAYS so — a cycle that stops with nothing on screen reads as a
        // hang, which is what the user reported before this existed.
        let said = notices(&storage).await;
        assert!(
            said.iter().any(|n| n.contains("Every participant passed")),
            "the yield has to be visible: {said:?}"
        );

        // Halted, not dead: the user's message restarts it.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(2).await,
            vec![
                "still here",
                "Every participant passed this round — nobody has anything to add \
                 without you. The cycle has yielded; send a message to resume.",
            ],
            "the restart hands over the backlog INCLUDING the notice — it is a row like \
             any other, and a participant reading why the cycle stopped is the point"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A stage survives no yield** (round 10, C1). The user stages during the
    /// LAST turn of an all-pass lap; that turn's completion is a boundary, and
    /// `on_turn_complete`'s staged branch parks and hands delivery to the app
    /// BEFORE the all-pass logic could yield with the flag up — with no second
    /// `MessageStaged`. Pinned because a sweep read the yield as a strand: the
    /// ORDER of the branches in `on_turn_complete` (consensus, spin, staged,
    /// then `advance_turn`) is what keeps it from being one, and a flush added
    /// at the yield itself is unreachable with the flag set — verified by
    /// adding and removing one while this test stayed green.
    #[tokio::test]
    async fn a_stage_during_the_last_turn_of_an_all_pass_lap_still_delivers() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: PASSED })
            .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);

        // Staged while B holds the last turn of the lap: flag only.
        send(&tx, SequencerCommand::MessageStaged).await;
        assert!(next_due_quick(&mut events).await.is_none(), "no delivery mid-turn");

        // B passes: every turn of the lap was a pass — and the stage is still
        // handed to the app at this boundary, ahead of any yield.
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: PASSED })
            .await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the boundary of an all-pass lap still hands the staged message to the app"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// A ring for a spawn that boots, wired to a bridge so a stage delivery
    /// (`StagedDeliveryDue`) is observable.
    async fn booting_ring(
        roster: &[(&str, &str)],
    ) -> (
        SequencerDeps,
        Storage,
        Vec<Seat>,
        tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>,
    ) {
        let (mut deps, storage, seats) = ring(roster).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        deps.boots = true;
        let events = bridge.subscribe();
        (deps, storage, seats, events)
    }

    /// D4: a participant still orienting after a boot timeout is not dealt —
    /// the step passes over it to the next one in the rotation. Delete the
    /// exclusion in `hand_over` and `a` takes the turn mid-orientation.
    #[tokio::test]
    async fn a_participant_still_orienting_is_not_dealt() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        deps.orienting = Some(seed_orienting(true, [seats[0].id]));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "the front of the rotation is still orienting; the step passes over it"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4 (EYES, plan item 8): everyone the ring could deal has voted done
    /// while one participant is still orienting. Consensus cannot form — the
    /// orienting participant's vote is owed — and stepping on re-deals the
    /// done participant, whose empty page the ring passes FOR it: that pass
    /// retracts its vote and yields on "every participant passed", and the
    /// orienting one then waits for the user. The ring holds instead, keeps
    /// the vote, and deals the late participant on its `Oriented`.
    #[tokio::test]
    async fn the_ring_holds_instead_of_re_dealing_a_done_participant_while_one_orients() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let set = seed_orienting(true, [a]);
        deps.orienting = Some(Arc::clone(&set));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 1,
                ending: TurnEnding::Done,
            },
        )
        .await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        assert!(
            storage.participant_by_id(b).await.unwrap().unwrap().done_vote,
            "the done participant's vote stands — nothing passed on its behalf"
        );
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "no consensus: the orienting participant has not voted"
        );
        let said = notices(&storage).await;
        assert!(
            said.iter().any(|n| n.contains("waiting for a to finish orienting")),
            "the hold says why nothing is moving: {said:?}"
        );
        assert!(
            !said.iter().any(|n| n.contains("Every participant passed")),
            "no all-pass yield: {said:?}"
        );

        // `a` finishes: its pump takes it out of the set, then the wake.
        lock_orienting(&set).remove(&a);
        send(&tx, SequencerCommand::Oriented { participant_id: a }).await;
        let got = seats[0].expect(2).await;
        assert_eq!(got[0], "go", "the held turn goes to the participant that just finished orienting");
        assert!(got[1].contains("waiting for a to finish orienting"), "and it reads why: {got:?}");
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4, EYES 28dca9fc: the lone ready participant does its work, the ring
    /// re-deals it (nobody else is dealable), its empty page is passed FOR it,
    /// and the lap is all passes. That is not "every participant passed" — the
    /// orienting one has had no turn — so the ring holds, and `Oriented` deals
    /// the late participant the work to read. Without the hold in the all-pass
    /// branch the session yields on a false banner and `a` waits for the user.
    #[tokio::test]
    async fn a_lone_ready_participants_passed_lap_holds_for_the_orienting_one() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let set = seed_orienting(true, [a]);
        deps.orienting = Some(Arc::clone(&set));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 1,
                ending: TurnEnding::Spoke,
            },
        )
        .await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        let said = notices(&storage).await;
        assert!(
            !said.iter().any(|n| n.contains("Every participant passed")),
            "no all-pass yield while a participant has had no turn: {said:?}"
        );
        assert!(
            said.iter().any(|n| n.contains("waiting for a to finish orienting")),
            "{said:?}"
        );

        lock_orienting(&set).remove(&a);
        send(&tx, SequencerCommand::Oriented { participant_id: a }).await;
        let got = seats[0].expect(2).await;
        assert_eq!(got[0], "go", "the late participant is dealt the work: {got:?}");
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4 (EYES, A3 review): the turn a hold owes goes to the participant that
    /// finished orienting, directly — not to whoever sits after the anchor. In
    /// `[a, c, b]` with `c` orienting, stepping on from `b` would re-deal `a`,
    /// who has voted done and would spend a model turn reading the notice.
    #[tokio::test]
    async fn the_owed_turn_goes_straight_to_the_participant_that_finished_orienting() {
        let (mut deps, storage, mut seats) =
            ring(&[("a", "active"), ("c", "active"), ("b", "active")]).await;
        let (a, c, b) = (seats[0].id, seats[1].id, seats[2].id);
        let set = seed_orienting(true, [c]);
        deps.orienting = Some(Arc::clone(&set));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: TurnEnding::Done,
            },
        )
        .await;
        assert_eq!(seats[2].expect(1).await, vec!["go"], "c is passed over while it orients");
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 2,
                ending: TurnEnding::Done,
            },
        )
        .await;
        seats[0].quiet().await;

        lock_orienting(&set).remove(&c);
        send(&tx, SequencerCommand::Oriented { participant_id: c }).await;
        let got = seats[1].expect(2).await;
        assert_eq!(got[0], "go", "the owed turn is c's: {got:?}");
        seats[0].quiet().await;
        seats[2].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4: a user message while EVERY active participant is still orienting is
    /// held — not read as an empty rotation — and the first `Oriented` deals it.
    #[tokio::test]
    async fn a_release_with_everyone_orienting_waits_for_the_first_one_ready() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let set = seed_orienting(true, [a, b]);
        deps.orienting = Some(Arc::clone(&set));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        let said = notices(&storage).await;
        assert!(
            said.iter().any(|n| n.contains("every participant is still orienting")),
            "{said:?}"
        );

        lock_orienting(&set).remove(&b);
        send(&tx, SequencerCommand::Oriented { participant_id: b }).await;
        let got = seats[1].expect(2).await;
        assert_eq!(got[0], "go", "the first one ready takes the held turn");
        assert!(got[1].contains("every participant is still orienting"), "{got:?}");
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4: the user named a participant that is still orienting. The summons
    /// keeps its place in the queue and is served once it is ready — ahead of
    /// the rotation, which would otherwise have gone to `c` next.
    #[tokio::test]
    async fn a_summons_for_a_participant_still_orienting_waits_in_the_queue() {
        let (mut deps, storage, mut seats) =
            ring(&[("a", "active"), ("c", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[2].id);
        let set = seed_orienting(true, [b]);
        deps.orienting = Some(Arc::clone(&set));
        post(&storage, "user", None, "@b take a look").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, summoning(&[b])).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["@b take a look"],
            "b is still reading; the rotation deals a meanwhile"
        );
        seats[2].quiet().await;

        lock_orienting(&set).remove(&b);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: TurnEnding::Spoke,
            },
        )
        .await;
        assert_eq!(
            seats[2].expect(1).await,
            vec!["@b take a look"],
            "the summons kept its place and is served before the rotation moves on"
        );
        seats[1].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// D4 (EYES, plan item 10): a RESUMED spawn sends no primer, so nobody will
    /// ever report ready — its set must start empty, and the first message
    /// deals as it always did. Seed it regardless of the spawn and this ring
    /// deals nothing, which is every live session stopping after a relaunch.
    #[tokio::test]
    async fn a_resumed_spawn_orients_nobody_so_the_first_message_deals() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        deps.orienting = Some(seed_orienting(false, [seats[0].id, seats[1].id]));
        post(&storage, "user", None, "picking up where we left off").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["picking up where we left off"]);
        drop(tx);
        assert!(exited(task).await);
        assert!(lock_orienting(&seed_orienting(false, [1, 2])).is_empty());
        assert_eq!(lock_orienting(&seed_orienting(true, [1, 2])).len(), 2);
    }

    /// Feedback #10: during boot the ring has no holder, but a message the
    /// user STAGES then must not be delivered at once — every pump is still
    /// orienting, so a dealt turn could never complete. It is held until
    /// `BootEnded`, and nothing else releases it: the latch is the ring's own.
    #[tokio::test]
    async fn a_stage_during_boot_waits_for_boot_to_end() {
        let (deps, _storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::MessageStaged).await;
        assert!(next_due_quick(&mut events).await.is_none(), "held while booting");
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(next_due(&mut events).await.as_deref(), Some("s1"), "delivered at boot end");
        drop(tx);
        assert!(exited(task).await);
        // The delivery itself is the app's (a UserMessage); BootEnded dealt no turn.
        assert!(seats[0].drain().is_empty() && seats[1].drain().is_empty());
    }

    /// rc3 D29 survives the latch: a `BootEnded` with nothing held deals no
    /// turn and delivers nothing — the session waits for the user.
    #[tokio::test]
    async fn boot_ending_with_nothing_held_deals_nothing() {
        let (deps, _storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::BootEnded).await;
        assert!(next_due_quick(&mut events).await.is_none());
        assert!(seats[0].extra_wire().await.is_none(), "no turn dealt at boot end");
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[1].drain().is_empty());
    }

    /// Feedback #10, the path `6752e9e` left open: a RELEASE during boot — a
    /// typed Send, a plugin's first prompt, a tray release — dealt a turn to a
    /// pump that was still orienting, a turn nothing could complete. It waits
    /// for `BootEnded` like a stage, then deals exactly one turn.
    #[tokio::test]
    async fn a_release_during_boot_waits_for_boot_to_end() {
        let (deps, storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "user", None, "the task").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert!(seats[0].extra_wire().await.is_none(), "no turn dealt while booting");
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(seats[0].expect(1).await, vec!["the task"], "dealt at boot end");
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[1].drain().is_empty(), "one turn, to the front of the rotation");
    }

    /// EYES ec633ff4: boot takes about a minute, and the loop deals whatever
    /// sits in the wind-down stash once `HALT_WIND_DOWN_GRACE` (3 s) passes. A
    /// boot release held THERE was dealt mid-boot to a pump still orienting —
    /// the #10 wedge — while every test above ends boot within milliseconds.
    /// Held past the grace, it still waits for `BootEnded`.
    #[tokio::test]
    async fn a_release_during_boot_outlasts_the_wind_down_grace() {
        let (deps, storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "user", None, "the plugin's first prompt").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        tokio::time::sleep(HALT_WIND_DOWN_GRACE + Duration::from_millis(500)).await;
        assert!(
            seats[0].extra_wire().await.is_none() && seats[1].extra_wire().await.is_none(),
            "a release held during boot was dealt when the wind-down grace expired"
        );
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(seats[0].expect(1).await, vec!["the plugin's first prompt"]);
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[1].drain().is_empty());
    }

    /// EYES E4: a release AND a stage held during boot. `BootEnded` deals the
    /// release and takes it out of its slot — one left behind would replay
    /// later and restart the rotation mid-lap — while the stage stays pending
    /// and lands at the first boundary, the ordinary staged rule.
    #[tokio::test]
    async fn boot_ending_deals_the_held_release_and_keeps_the_stage_for_the_boundary() {
        let (deps, storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "typed during boot").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(seats[0].expect(1).await, vec!["typed during boot"]);
        assert!(
            next_due_quick(&mut events).await.is_none(),
            "the stage does not cut the turn the held release just started"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the stage lands at the first boundary"
        );
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[1].drain().is_empty(), "the boundary parked for the stage");
    }

    /// Feedback #138: a controller's `send` during BOOT is a summons. It must
    /// wait for `BootEnded` even when its target has already oriented (the
    /// rest of the roster is still booting — a turn dealt now reports to the
    /// readiness channel), and `BootEnded` must then deal it without a re-send:
    /// the delegated task sat queued behind READY until the controller sent it
    /// again (bench s-be7c0002, 00:29–00:33Z).
    #[tokio::test]
    async fn a_summons_during_boot_waits_for_boot_to_end_then_is_dealt_once() {
        let (mut deps, storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        // `a` has oriented; `b` is still reading its orientation.
        deps.orienting = Some(seed_orienting(true, [b]));
        storage
            .post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(),
                "Delegated message from driver of s-drv:\nthe task", None)
            .await
            .unwrap();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::Summon { participant_id: a }).await;
        assert!(seats[0].extra_wire().await.is_none(), "no turn before READY, even to an oriented target");
        assert!(seats[1].extra_wire().await.is_none());
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["Delegated message from driver of s-drv:\nthe task"],
            "the summons queued during boot is dealt at boot end, once"
        );
        seats[1].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 D29 still holds at boot end: summonses the ring cannot honour — no
    /// such participant, a disabled one, one whose process incarnation was
    /// retired — deal nothing; no unsolicited ordinary turn falls out of an
    /// invalid queue.
    #[tokio::test]
    async fn boot_ending_with_only_invalid_summonses_deals_nothing() {
        let (deps, storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        sqlx::query("UPDATE session_participants SET enabled = 0 WHERE id = ?")
            .bind(b)
            .execute(storage.pool())
            .await
            .unwrap();
        let retired = crate::agents::incarnation::Incarnation::new();
        retired.retire().await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::Summon { participant_id: 987_654 }).await;
        send(&tx, SequencerCommand::Summon { participant_id: b }).await;
        send(&tx, SequencerCommand::Summon { participant_id: a }.from_incarnation(&retired)).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert!(next_due_quick(&mut events).await.is_none());
        assert!(seats[0].extra_wire().await.is_none(), "no turn dealt at boot end");
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[1].drain().is_empty());
    }

    /// A stage and a summons both held through boot: the user's staged message
    /// keeps its priority — it is handed to the app at `BootEnded` and the
    /// summons waits for the deal that delivery starts, so exactly one holder
    /// results, and it is the user's message that is read first.
    #[tokio::test]
    async fn boot_ending_with_a_stage_and_a_summons_delivers_the_stage_first() {
        let (deps, _storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, SequencerCommand::Summon { participant_id: b }).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(next_due(&mut events).await.as_deref(), Some("s1"), "the stage is delivered at boot end");
        assert!(seats[1].extra_wire().await.is_none(), "the summons does not race the staged delivery");
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[0].drain().is_empty());
    }

    /// A held user release and a summons at boot end: one deal. The release
    /// restarts the rotation and the summons pre-empts its step, so the
    /// summoned participant takes that single turn.
    #[tokio::test]
    async fn boot_ending_with_a_held_release_and_a_summons_deals_one_turn() {
        let (deps, storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        post(&storage, "user", None, "typed during boot").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::Summon { participant_id: b }).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(seats[1].expect(1).await, vec!["typed during boot"], "the summoned seat takes the one turn");
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// `BootEnded` releases nothing the ring holds for other reasons: a gate
    /// opened during boot keeps the summons queued until the gate resolves,
    /// a Pause and a standing halt keep it queued past boot end.
    #[tokio::test]
    async fn boot_ending_does_not_deal_a_summons_past_a_gate_pause_or_halt() {
        // Gate: queued through boot end, dealt when the gate resolves.
        let (deps, storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        storage
            .post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(), "Delegated message from driver of s-drv:\ngo", None)
            .await
            .unwrap();
        park_gate(&storage, "g1").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, gate_opened("g1")).await;
        send(&tx, SequencerCommand::Summon { participant_id: a }).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert!(seats[0].extra_wire().await.is_none(), "a gate holds the ring through boot end");
        storage.answer_tray_entry("g1", "Approve").await.unwrap();
        send(&tx, gate_resolved("g1")).await;
        assert_eq!(seats[0].expect(1).await, vec!["Delegated message from driver of s-drv:\ngo"]);
        drop(tx);
        assert!(exited(task).await);

        // Pause: nothing at boot end; the controller's resume is the release.
        let (deps, _storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, SequencerCommand::Summon { participant_id: a }).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert!(seats[0].extra_wire().await.is_none(), "paused: no deal at boot end");
        drop(tx);
        assert!(exited(task).await);

        // Standing halt: the summons waits for the user's release.
        let (deps, _storage, mut seats, _events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, parked_by_nobody()).await;
        send(&tx, SequencerCommand::Summon { participant_id: a }).await;
        send(&tx, SequencerCommand::BootEnded).await;
        assert!(seats[0].extra_wire().await.is_none(), "halted: no deal at boot end");
        drop(tx);
        assert!(exited(task).await);
    }

    /// #156 and #179: a queued gate's summons waits under a halt, plain or
    /// temporary, and is dealt at once when the asker's turn ends without one.
    /// The notices and the general rules say exactly this; a ring that dealt
    /// past a halt would make them false, and so would one that did not deal.
    #[tokio::test]
    async fn a_queued_gates_summons_waits_for_a_halt_and_needs_no_halt() {
        for temporary in [false, true] {
            let (mut deps, storage, mut seats) = ring(&[("hands", "active"), ("eyes", "active")]).await;
            let (hands, eyes) = (seats[0].id, seats[1].id);
            let bridge = crate::signaling::SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(Arc::clone(&bridge));
            post(&storage, "user", None, "go").await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            seats[0].expect(1).await;
            storage
                .post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(), "queued: the body", None)
                .await
                .unwrap();
            send(&tx, SequencerCommand::Summon { participant_id: eyes }).await;
            bridge.register_session_sequencer("s1".into(), tx.clone()).await;
            if temporary {
                bridge.mark_temporary_halt("s1".into(), "hands".into(), "CI".into(), Duration::from_secs(3600)).await;
            } else {
                bridge.mark_awaiting_user("s1".into(), "hands".into(), "done".into()).await;
            }
            assert!(storage.session_halt("s1").await.unwrap().is_some());
            send(&tx, SequencerCommand::TurnComplete { participant_id: hands, epoch: 1, ending: TurnEnding::Spoke }).await;
            assert!(seats[1].extra_wire().await.is_none(), "temporary: {temporary}: the reviewer waits for the halt's end");
            task.abort();
        }

        let (mut deps, storage, mut seats) = ring(&[("hands", "active"), ("eyes", "active")]).await;
        let (hands, eyes) = (seats[0].id, seats[1].id);
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        let body = storage
            .post_to_channel("s1", "system", None, MessageKind::SystemNotice.as_str(), "queued: the body", None)
            .await
            .unwrap()
            .message_id();
        send(&tx, SequencerCommand::Summon { participant_id: eyes }).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: hands, epoch: 1, ending: TurnEnding::Spoke }).await;
        assert_eq!(seats[1].expect(2).await, vec!["go", "queued: the body"]);
        // #157's other half: the ring says which turn received the row.
        assert!(bridge.row_is_in_an_open_turn("s1", eyes, body), "noted at the deal, before the turn can end");
        drop(tx);
        assert!(exited(task).await);
    }

    /// A halt declared during boot does not release a stage: the stage waits
    /// for `BootEnded` like every other release (feedback #10).
    #[tokio::test]
    async fn a_halt_during_boot_does_not_release_a_stage() {
        let (deps, _storage, mut seats, mut events) =
            booting_ring(&[("a", "active"), ("b", "active")]).await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, parked_by_nobody()).await;
        assert!(next_due_quick(&mut events).await.is_none(), "held through the halt");
        send(&tx, SequencerCommand::BootEnded).await;
        assert_eq!(next_due(&mut events).await.as_deref(), Some("s1"));
        drop(tx);
        assert!(exited(task).await);
        assert!(seats[0].drain().is_empty() && seats[1].drain().is_empty());
    }

    /// Same pin at the round cap: the capping turn's completion parks and
    /// delivers the stage before the cap logic runs.
    #[tokio::test]
    async fn a_stage_during_the_capping_turn_still_delivers() {
        let (mut deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(1)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        // A -> B is mid-lap; B's completion wraps the ring, and with a cap of
        // one lap that wrap is the cap.
        let w = lap_step(&storage, &tx, &mut seats[1], a, 1, "t1").await;
        assert!(w.contains(&"t1".to_string()));
        send(&tx, SequencerCommand::MessageStaged).await;
        assert!(next_due_quick(&mut events).await.is_none(), "no delivery mid-turn");
        post(&storage, "user", None, "t2").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE })
            .await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the capping boundary still hands the staged message to the app"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// One substantive turn is enough to earn the lap — the yield is for a lap
    /// where NOBODY spoke, not for one that contained a pass.
    #[tokio::test]
    async fn a_lap_with_one_substantive_turn_keeps_cycling() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A speaks, B passes: the lap wraps having produced something.
        post(&storage, "participant", Some("a"), "from a").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE })
            .await;
        assert_eq!(seats[1].expect(2).await, vec!["go", "from a"]);
        // Something for A to READ on its next turn — its own row is excluded from
        // its own backlog, so without this the silence below would be an empty
        // handover rather than a yield.
        post(&storage, "system", None, "host note").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: PASSED })
            .await;

        // The ring carries on to A rather than yielding.
        assert_eq!(
            seats[0].expect(1).await,
            vec!["host note"],
            "a lap that produced work earns another one"
        );
        assert!(
            !notices(&storage).await.iter().any(|n| n.contains("Every participant passed")),
            "nothing to announce: somebody spoke"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_ring_where_everyone_passes_never_halts_by_consensus() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // **The subject is the TALLY, and it is unchanged** — a pass casts no
        // vote, so no number of them ever adds up to an arrival. What changed
        // under rc3 D27 is what happens at the end of a lap of nothing but
        // passes: the cycle yields to the user instead of dealing another. So
        // the ring turns for the rest of THIS lap, and the assertion that
        // matters — no consensus, ever — holds throughout.
        let mut epoch = 1u64;
        {
            for (holder, slug, seat) in [(a, "a", 1usize), (b, "b", 0usize)] {
                let round = 0;
                let row = format!("{slug} passes, round {round}");
                post(&storage, "participant", Some(slug), &row).await;
                send(
                    &tx,
                    SequencerCommand::TurnComplete {
                        participant_id: holder,
                        epoch,
                        ending: PASSED,
                    },
                )
                .await;
                epoch += 1;
                // B has never been woken before this first step, so its cursor
                // is still behind the user's message. Every later wake carries
                // one row, because a pass posts exactly one and a participant
                // never reads its own.
                let mut expected = Vec::new();
                if epoch == 2 {
                    expected.push("go".to_string());
                }
                expected.push(row);
                // A's pass steps the ring to B — a single pass is not a lap.
                // B's pass CLOSES the lap, and the yield's own notice is what
                // lands instead of a further turn.
                if seat == 1 {
                    let got = seats[seat].expect(expected.len()).await;
                    assert_eq!(got, expected, "a single pass steps the ring");
                }
                assert!(
                    !storage.all_active_voted_done("s1").await.unwrap(),
                    "round {round}: passes never accumulate into an arrival"
                );
            }
        }

        drop(tx);
        assert!(exited(task).await);
    }

    /// A participant that passes every round must NOT trip spin detection.
    ///
    /// Its rows are near-identical by design — that is what a pass IS — so the
    /// Jaccard test cannot tell it from a participant that is stuck, and the
    /// two mean opposite things. The case that would break is the ordinary one:
    /// a reviewer passing while an executor works productively. Three identical
    /// passes is one more than `SPIN_BREAK_STREAK` needs, so a detector fed by
    /// passes would have halted before the last wake below.
    ///
    /// `a_participant_repeating_itself_across_rounds_is_flagged` is the same
    /// shape with `SPOKE` in place of `PASSED`, and it DOES halt — which is
    /// what makes this a decision about the ending rather than a detector that
    /// stopped working.
    #[tokio::test]
    async fn a_participant_that_passes_every_round_never_trips_spin_detection() {
        const SAME: &str = "(passed — nothing to add this round)";

        // **Two participants, and B speaks every lap** (rc3 D27). A solo ring
        // wraps on EVERY turn, so at N=1 the first pass now closes an all-pass
        // lap and the cycle yields — ending this test before it can repeat
        // anything. The SUBJECT is untouched: A passes byte-identically, round
        // after round, and must never be judged as repeating itself.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        let mut epoch = 1u64;
        for (round, tick) in [(0, "tick one"), (1, "tick two"), (2, "tick three")] {
            post(&storage, "participant", Some("a"), SAME).await;
            send(
                &tx,
                SequencerCommand::TurnComplete { participant_id: a, epoch, ending: PASSED },
            )
            .await;
            epoch += 1;
            let got = seats[1].expect(if round == 0 { 2 } else { 1 }).await;
            assert_eq!(
                got.last().map(String::as_str),
                Some(SAME),
                "an identical pass is not a spin (round {round})"
            );

            // B says something real, so the lap is not all-pass and the ring
            // comes back round to A for another identical pass.
            post(&storage, "participant", Some("b"), tick).await;
            send(
                &tx,
                SequencerCommand::TurnComplete { participant_id: b, epoch, ending: SPOKE },
            )
            .await;
            epoch += 1;
            assert_eq!(
                seats[0].expect(1).await,
                vec![tick],
                "the ring returns to A (round {round})"
            );
        }

        drop(tx);
        assert!(exited(task).await, "no halt, so the loop is still draining");
    }

    #[tokio::test]
    async fn substantive_output_resets_the_tally() {
        // The stale-done case. A votes done, then B speaks — and a vote cast
        // before that output describes a session that no longer exists. Let it
        // stand and A's stale done plus B's eventual fresh one add up to an
        // arrival neither of them voted for, halting the session with A never
        // having seen what B said.
        //
        // The shape is chosen so the two worlds DIVERGE: A's turn after B's
        // output must itself end non-done, or A re-votes done and the stale
        // vote is indistinguishable from the fresh one.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // The vote that must not survive what follows.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"]);

        // B produces substantive output. A row, because that is what
        // substantive MEANS — and posting it is also what makes A's next wake
        // observable at all.
        post(&storage, "participant", Some("b"), "b found something").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["b found something"],
            "the ring came back to A carrying B's output"
        );
        let roster = storage.participants_for_session("s1").await.unwrap();
        assert!(
            !roster.iter().find(|p| p.id == a).unwrap().done_vote,
            "B's output cleared A's done vote — asserted on the vote itself, because \
             consensus is `false` either way at this point and would not tell the two apart"
        );

        // A reads it and has nothing to add either, but that is not a vote — it
        // is output of its own, so the tally stays at zero.
        post(&storage, "participant", Some("a"), "a replied").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["a replied"]);

        // Unread by A, so A's wake below is a wire rather than a silent step.
        post(&storage, "system", None, "host note").await;
        // B now votes done — the vote that WOULD complete a tally still holding
        // A's stale done from three turns ago. It must not: A has spoken since,
        // so the ring comes back to A instead of the session halting.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 4, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["host note"],
            "A's done was cleared by B's output, so B's vote is one of two and the \
             cycle continues"
        );

        // And the tally does still ARRIVE — the reset delays consensus, it does
        // not make it unreachable. A votes done on top of B's live vote.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 5, ending: DONE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "two consecutive done votes, and B's unread `host note` proves the silence \
             is the halt rather than an empty backlog"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_user_message_over_a_live_turn_clears_the_tally() {
        // Router-inventory #12's vote half, in the state the existing coverage
        // cannot observe. The clear itself is pinned twice already —
        // `the_cycle_halts_when_every_active_participant_votes_done` and
        // `a_parked_question_finishes_the_lap_then_halts` both go red without
        // it — but both reset a HALTED cycle, where the holder is already gone.
        // So `current.is_none()` could be narrowed to `holder.is_none()` and
        // both stay green — measured — which makes "the user's message clears the
        // tally" true only of a user who waited for the session to fall silent.
        //
        // **Reaching a live holder is not the rare part; arriving with a vote
        // standing is.** Several tests here already reset over a holder still in
        // flight — `a_completion_from_a_turn_the_user_restarted_is_discarded`
        // and `a_completion_from_a_superseded_turn_does_not_advance_the_ring`
        // among them — and every one of them gets there with an EMPTY tally, so
        // the narrowing changes nothing they could see. Here the user speaks
        // over a live turn with B's done standing.
        //
        // The vote left standing is B's and the participant woken is A, so the
        // clear also has to be session-wide rather than a reset of whoever is
        // being woken.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // A row for A to be woken by, and then B's done vote — the tally the
        // user's message has to clear.
        post(&storage, "user", None, "note for a").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["note for a"],
            "one done vote of two is not consensus — epoch 3, A holds"
        );
        let roster = storage.participants_for_session("s1").await.unwrap();
        assert!(
            roster.iter().find(|p| p.id == b).unwrap().done_vote,
            "B's vote is standing with A mid-turn — the premise of this test"
        );

        // The user speaks over A's LIVE turn. Awaiting the wake is also what
        // orders the read below: the tally is emptied before `hand_over`, so a
        // wire that has arrived is a clear that has committed.
        post(&storage, "user", None, "u2").await;
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["u2"],
            "epoch 4 — the cycle restarted at the front with A still holding"
        );

        // Asserted on the VOTE rather than on consensus: A has never voted, so
        // `all_active_voted_done` is `false` on both sides of this line and
        // would not tell a cleared tally from a standing one. What that costs is
        // the behavioural half — the arrival a stale vote buys too early — and
        // that is `the_reset_survives_a_turn_that_produced_nothing` below.
        let roster = storage.participants_for_session("s1").await.unwrap();
        assert!(
            !roster.iter().find(|p| p.id == b).unwrap().done_vote,
            "the user's message cleared a vote cast before it, with a turn still in flight"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **THE starvation fix, pinned by identity** (2026-08-27). The measured
    /// loop: A (the executor) holds, ends its turn in a halt (a parked gate /
    /// `mark_awaiting_user`), the user's ANSWER releases the ring — and before
    /// `restarts_rotation`, that release reset to the front, so A was dealt
    /// again, halted again, and B (the reviewer) was never served: 137 events
    /// across 38 sessions, worst gap 478 minutes, always position 1.
    ///
    /// Asserted by IDENTITY — B is dealt, not merely "not A" — because a loop,
    /// a third participant, or nobody would all pass a negative assertion.
    /// Deleting the flag from the `restart` computation (reverting to
    /// `user_spoke && queue.is_empty()`) deals A here and the test goes red.
    #[tokio::test]
    async fn an_answer_release_deals_the_next_participant_not_the_front() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "epoch 1 — A holds, the anchor is A");

        // A parks a question and halts; its process finishes the turn. The
        // completion lands with the halt latch up, so nothing further is dealt
        // until the user responds.
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(a) }).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;

        // The user ANSWERS (a tray pick / gate approval — not a typed message).
        post(&storage, "user", None, "approved").await;
        send(&tx, answer_message()).await;
        assert_eq!(
            seats[1].expect(2).await,
            vec!["go", "approved"],
            "the answer released the ring WITHOUT resetting: the rotation stepped \
             from the anchor (A) and dealt B — the participant the old reset starved"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The backstop layer** (WS1b): `restarts_rotation` cannot help against a
    /// chain of TYPED messages — each legitimately resets to the front — so a
    /// participant past position 0 can still accumulate unread peer texts with
    /// no turn in sight. At the threshold (10, the measured event definition)
    /// the ring mints an anti-starvation summons and serves that participant
    /// BEFORE the rotation continues. Deleting the mint in `advance_turn`
    /// leaves B undealt here and the `expect` times out red.
    #[tokio::test]
    async fn a_typed_message_chain_cannot_starve_a_participant_past_the_threshold() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "epoch 1 — A holds");

        // A emits ten text chunks over its still-live turn — the multi-chunk
        // executor turn of the measured sessions — and the user TYPES again,
        // which before the backstop reset to the front and dealt A with B now
        // twelve rows behind.
        for i in 0..10 {
            post(&storage, "participant", Some("a"), &format!("chunk {i}")).await;
        }
        post(&storage, "user", None, "typed again").await;
        send(&tx, user_message()).await;

        let expected: Vec<String> = std::iter::once("go".to_string())
            .chain((0..10).map(|i| format!("chunk {i}")))
            .chain(std::iter::once("typed again".to_string()))
            .collect();
        assert_eq!(
            seats[1].expect(12).await,
            expected,
            "B crossed the starvation threshold, so the typed message serves B \
             first — the summons pre-empts the reset"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The stash MERGE arm, `false` side** (EYES A1). Round 11's scar on this
    /// exact function: the merge arm of `stash_release` was the one branch no
    /// test reached, and adding `restarts_rotation` to the tuple re-opened the
    /// gap one field over — every prior test folded `true |= true`, where `|=`
    /// is indistinguishable from `=`, `&=`, or deletion. Two ANSWERS stashed
    /// during wind-down fold to `(…, false)` — the only path that produces
    /// `false` through the merge — so mutating the fold to `*restarts = true`
    /// deals A here and goes red.
    #[tokio::test]
    async fn two_answers_stashed_during_wind_down_replay_without_a_reset() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "epoch 1 — A holds, anchor A");

        // A parks and halts; while its completion is owed, TWO answers land
        // (a tray pick and a gate approval in quick succession) — both are
        // stashed, and the stash folds them.
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(a) }).await;
        post(&storage, "user", None, "pick one").await;
        send(&tx, answer_message()).await;
        post(&storage, "user", None, "pick two").await;
        send(&tx, answer_message()).await;

        // The completion arrives; the held release replays as ONE deal.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[1].expect(3).await,
            vec!["go", "pick one", "pick two"],
            "two folded answers stay an answer — the replay steps from the \
             anchor and deals B, no reset to the front"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The stash MERGE arm, mixed side** (EYES A1): a typed STEER stashed
    /// with an answer must replay as a RESET — `true |= false` — because the
    /// user's steer is never downgraded by an answer sharing the stash. This
    /// is the test that kills last-wins (`*restarts = restarts_rotation`):
    /// under it the later answer's `false` wins and B is dealt, red.
    #[tokio::test]
    async fn a_steer_stashed_with_an_answer_still_resets_to_the_front() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "epoch 1 — A holds");

        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(a) }).await;
        post(&storage, "user", None, "typed steer").await;
        send(&tx, user_message()).await;
        post(&storage, "user", None, "then an answer").await;
        send(&tx, answer_message()).await;

        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(2).await,
            vec!["typed steer", "then an answer"],
            "the fold keeps the steer: the replay RESETS to the front (A), \
             an answer sharing the stash cannot downgrade it"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// The degenerate case: an answer arriving before any turn was ever dealt
    /// has no anchor to continue from — `current = None` reads as reset, so the
    /// front is dealt exactly as a typed message would. Pins the fallback so
    /// `restarts_rotation = false` can never strand a fresh ring.
    #[tokio::test]
    async fn an_answer_with_no_anchor_falls_back_to_the_front() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "user", None, "answer first").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, answer_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["answer first"],
            "no anchor yet — the answer deals the front, same as a typed message"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_reset_survives_a_turn_that_produced_nothing() {
        // Router-inventory #13 (`convergence_reset_survives_a_suppressed_forward`)
        // carried onto the turn path. There the reset was a FLAG with a
        // consumption point, and the hazard was an event producing no output
        // burning it before the forward that needed it — which is why the router
        // consumes it at the convergence stage rather than at the top.
        //
        // This loop has no flag: `advance_turn` empties the tally at the restart
        // itself, so there is nothing for a later event to burn and the property
        // holds by construction. **Which makes this a regression lock rather than
        // a guard test, and it earns no mutation of its own.** Every mutation it
        // catches — the clear deleted, narrowed to `holder.is_none()`, made
        // per-participant, or DEFERRED to the next advance the way the router's
        // flag is — is caught by `a_user_message_over_a_live_turn_clears_the_tally`
        // as well, and all but the narrowing by the two halt tests too. Measured,
        // including the deferral, which is the router's own shape.
        //
        // What it adds is the failure MODE, and that is the whole of #13's point.
        // The test above catches a stale vote as a stored `done_vote`; the same
        // vote here is a participant that is never woken and a real post that
        // never gets out — which is what "a stale streak silences the first post
        // after a user message" meant when the router had to be careful about it.
        //
        // The shape: a done vote stands, the user speaks, and the FIRST turn of
        // the restarted cycle produces nothing at all — no row, and `done: true`.
        // With the pre-message vote still standing that empty turn completes a
        // tally of two, and the cycle halts with B never woken, so B's first real
        // post after the user's message never happens.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // The vote the user's message has to make stale, and a row for A to be
        // woken by when the ring comes back round.
        post(&storage, "user", None, "note for a").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["note for a"],
            "one done vote of two is not consensus — epoch 3, A holds"
        );

        // The user speaks.
        post(&storage, "user", None, "u2").await;
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["u2"], "epoch 4, the cycle restarted");

        // A's turn produces NOTHING — it writes no row and ends `done: true`.
        // One vote of two, so the ring steps; with B's pre-message vote still
        // standing it is two of two and B is never woken at all.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 4, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[1].expect(2).await,
            vec!["note for a", "u2"],
            "the reset outlived a turn that produced nothing — and the user's row reached \
             B undiminished by it"
        );

        // And the first real post after the user's message reaches its peer,
        // which is the thing the stale vote would have silenced. **Kept for the
        // shape, not for coverage, and worth being plain about:** it is an
        // ordinary ring step, already pinned by
        // `a_completed_turn_wakes_exactly_one_participant`, and under every
        // mutation this test catches the run dies at the `expect(2)` above, so
        // these lines never execute. They finish the sentence the name makes.
        post(&storage, "participant", Some("b"), "b's answer").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 5, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["b's answer"],
            "epoch 6 — the first real post after the user spoke came back round to A"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_failed_reset_clears_the_tally_but_leaves_the_turn_in_flight() {
        // What a user message does when the ring read under it FAILS —
        // [`Handover::Held`] on the reset path. The clear runs before the read,
        // so the two halves of a reset come apart: the votes go, the ring does
        // not rewind, and the turn that was in flight stays in flight.
        //
        // This was documented as unreachable from a test. It is not: `Storage`
        // hands out its pool, and the two statements do not need the same
        // columns — `next_active_participant` selects `PARTICIPANT_COLUMNS`
        // while `clear_done_votes` is a bare `UPDATE ... SET done_vote = 0`, so
        // renaming a column only the SELECT names breaks the ring read alone.
        // Without this, moving the clear into the `Handover::To` arm below —
        // which is the shape that makes a failed reset clear nothing — passes
        // the whole suite.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        // A's done vote — the tally the user's message has to clear.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // Break the ring read, and only it.
        sqlx::query("ALTER TABLE session_participants RENAME COLUMN display_name TO dn_x")
            .execute(storage.pool())
            .await
            .unwrap();

        post(&storage, "user", None, "u2").await;
        send(&tx, user_message()).await;
        // Nothing was handed out, so there is no wire to synchronise on: the
        // silence IS the failed half. A has `u2` past its cursor, so a rewind
        // that had happened would have delivered it here.
        seats[0].quiet().await;
        // Read back with raw SQL — `participants_for_session` selects the column
        // this test renamed.
        let voted: (i64,) =
            sqlx::query_as("SELECT done_vote FROM session_participants WHERE id = ?")
                .bind(a)
                .fetch_one(storage.pool())
                .await
                .unwrap();
        assert_eq!(
            voted.0, 0,
            "the tally is emptied BEFORE the ring is read, so a read that failed still \
             cleared it"
        );

        // The failure was transient. What it left behind is not: the epoch never
        // moved, so B's pre-message turn is still the turn in flight.
        sqlx::query("ALTER TABLE session_participants RENAME COLUMN dn_x TO display_name")
            .execute(storage.pool())
            .await
            .unwrap();
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["u2"],
            "B's completion was ACCEPTED — a successful reset would have moved the epoch \
             and discarded it, vote and all"
        );

        // And here is what that costs, which is #13's hazard reached down the
        // other path: B's vote was cast about a turn that ended before the user
        // spoke, and it counts. A's done makes two of two.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: DONE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "the cycle arrived on a vote cast before the user's message"
        );
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "and B never read the message that was supposed to restart the cycle — one \
             lap lost, which is the price of holding the turn rather than halting"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_discarded_completions_vote_does_not_count_toward_the_tally() {
        // The guard gates the VOTE as well as the ring step. A completion that
        // does not name the turn in flight is an opinion about a turn that no
        // longer exists, and counting it would let a completion the loop
        // discarded do the one thing discarding it was meant to prevent —
        // arrive at a halt on a vote nobody currently holding a turn cast.
        //
        // Both halves of the guard reject the injected completion here (dead
        // epoch, and not the holder), so this pins the vote against the guard
        // as a whole rather than against either half.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // B is not holding the turn and epoch 0 is spent. Discarded.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 0, ending: DONE },
        )
        .await;
        // Unread by B, so B's wake below is a wire rather than a silent step.
        post(&storage, "system", None, "host note").await;

        // A votes done — the live half of a tally that would be COMPLETE if
        // B's discarded vote had been recorded.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[1].expect(2).await,
            vec!["go", "host note"],
            "one live vote of two: the ring steps to B, which has still not voted"
        );
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "the discarded completion left no vote behind"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_summonable_do_not_vote() {
        // Only the rotation votes. An `on_mention` participant is skipped in it,
        // so it never gets a ring turn, so it can never declare done — count them and one active plus three watchers would need four
        // yields to halt, which is a session that never halts at all.
        //
        // One active and two non-voters here: consensus has to arrive on A's
        // single done.
        let (deps, storage, mut seats) = ring(&[
            ("a", "active"),
            ("watcher", "on_mention"),
            ("helper", "on_mention"),
        ])
        .await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // Unread by all three when the vote lands. A ring of one WRAPS, so a
        // sequencer that did not halt would hand A the turn straight back and
        // deliver this row; without it A's silence would be ambiguous.
        post(&storage, "system", None, "host note").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the halt, not an empty backlog"
        );

        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: DONE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        seats[2].quiet().await;

        // The claim in the name, stated directly: the session has arrived while
        // two of its three participants have not voted, and cannot have.
        assert!(storage.all_active_voted_done("s1").await.unwrap());
        let roster = storage.participants_for_session("s1").await.unwrap();
        let silent: Vec<&str> = roster
            .iter()
            .filter(|p| !p.done_vote)
            .map(|p| p.slug.as_str())
            .collect();
        assert_eq!(
            silent,
            vec!["watcher", "helper"],
            "consensus arrived on the rotation's one vote, with neither non-voter having cast one"
        );

        // Halted, not wedged.
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["host note"]);
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_declared_halt_stops_the_ring_where_it_stands() {
        // **Changed subject at rc3 D35 — it used to be "finishes the lap, then
        // halts" (D22).** The user watched that lap put peers to work under a
        // ⏸ HALT banner and overruled it: *"HALT doesn't halt the agents...
        // A halt is a halt. Still working means still working."* D22's original
        // defect (a first-turn park making peers unreachable) cannot return
        // through this door: an ordinary QUESTION no longer reaches the ring at
        // all — only a declared halt does, and a halt means stop.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // B votes done and hands back; A holds epoch 3. B's vote must SURVIVE
        // the halt below, because it is what the release has to clear.
        post(&storage, "user", None, "note for a").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["note for a"],
            "one done vote of two is not consensus — epoch 3, A holds"
        );

        // Unread by B when the halt lands, so B's silence below is the halt
        // rather than a ring step that found nothing to hand over.
        post(&storage, "user", None, "note for b").await;
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence has to be the halt, not an empty backlog"
        );

        // A declares a halt. The ring stops HERE: B gets nothing, whatever is
        // sitting unread for it. (Under D22 this dealt B one more turn first.)
        send(&tx, halt_by(a)).await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        assert!(
            !storage.all_active_voted_done("s1").await.unwrap(),
            "the cycle stopped one vote short — a halt, not consensus"
        );

        // The halt moved the epoch, so A's stale completion for the turn the
        // halt ended is discarded — taken as live it would clear the tally and
        // step the ring.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE },
        )
        .await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        let roster = storage.participants_for_session("s1").await.unwrap();
        assert!(
            roster.iter().find(|p| p.id == b).unwrap().done_vote,
            "and the discarded completion cleared no vote"
        );

        // Halted, not dead: the user's message restarts the cycle at the front,
        // and the backlog the halt held is what the first turn reads.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["note for b"],
            "the release deals from the front, backlog intact"
        );

        // The release CLEARED the tally: B's done was standing when the halt
        // landed. If it survived the restart, A's first `done: true` would
        // complete a tally of two and halt the cycle again with B never having
        // taken a turn after the release.
        post(&storage, "user", None, "note for b again").await;
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 5,
                ending: DONE,
            },
        )
        .await;
        assert_eq!(
            seats[1].expect(3).await,
            vec!["note for a", "note for b", "note for b again"],
            "one fresh done vote is not consensus — the stale vote was cleared. And \
             B's backlog is everything since ITS last turn: the halt held the rows, \
             it did not spend them on a lap the user never saw"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn cursors_do_not_advance_once_the_cycle_has_yielded() {
        // Router-inventory #4 (`awaiting_suppresses_forward`) carried onto the
        // turn path. There it was a forward the router declined to push; here
        // there is nothing to suppress, because a halted cycle hands out no
        // turns — so the behaviour shows up on the CURSORS, which is a durable
        // artefact rather than a wire that was not sent.
        //
        // **A SOLO ring, since rc3 D22.** A park no longer freezes the cycle
        // where it stands — it yields the asker's turn and the rotation finishes
        // its lap, which is a different property with its own test. What survives
        // unchanged is this one: once the rotation has come back to somebody
        // waiting on the user, nothing moves. At N=1 the ring steps from A to A,
        // so the lap is over the instant the park lands and the two properties do
        // not have to be untangled to observe either.
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );
        send(&tx, halt_by(a)).await;

        // Written while the session is awaiting. Nobody may be handed it.
        post(&storage, "user", None, "while awaiting").await;
        // Both doors to a delivery, tried in turn. A completion for the turn the
        // park took away: live, it would step the ring onto B and move B's
        // cursor over two rows.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        // And a respawn, which delivers on arrival whenever the holder is the
        // participant that joined. A halt leaves no holder, so it must not — an
        // implementation that halted by refusing to ADVANCE while keeping the
        // holder would deliver here.
        let (input, mut joined) = late_stdin(a);
        send(
            &tx,
            SequencerCommand::ParticipantJoined { participant_id: a, input },
        )
        .await;
        joined.quiet().await;

        assert_eq!(
            storage.cursor_for(a).await.unwrap(),
            1,
            "A's cursor sits where its pre-park turn left it"
        );

        // The user answers. Cursors move again — without this the frozen pair
        // above would also be what a wedged loop looks like. The wire lands on
        // the stdin that JOINED, which is how the insert above is shown to have
        // taken effect rather than been dropped.
        send(&tx, user_message()).await;
        assert_eq!(
            joined.expect(1).await,
            vec!["while awaiting"],
            "the release hands the front of the ring the row it could not have while awaiting"
        );
        assert_eq!(storage.cursor_for(a).await.unwrap(), 2);
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_parked_question_stops_the_drain_rather_than_finishing_it() {
        // A park arriving mid-drain ENDS it, joining the user message as the
        // second command that can. The participant being fed is the one that
        // just blocked on a human, so every further row goes into a buffer in
        // front of a process that has stopped reading — and `deliver` PARKS when
        // that buffer fills, for as long as the human takes.
        //
        // Driven through `deliver_backlog` directly, with the command already on
        // the channel when the drain reaches its first row. That is where the
        // biased select reads it; a park arriving at row 5 takes the same branch.
        //
        // The backlog spans TWO batches on purpose. `break 'rows` alone ends the
        // page, so on a single-page fixture the drain returns anyway at
        // `!page.more` and the `Stop::Halted` arm's own `return` is dead weight
        // no assertion could see. Past the batch limit the outer loop would come
        // back for a second page — with the park already consumed off the
        // channel, so nothing would stop it a second time.
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let overflow = UNREAD_BATCH_LIMIT as usize + 1;
        for i in 0..overflow {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        assert!(
            storage.unread_for_participant(a).await.unwrap().more,
            "the fixture has to outgrow one batch or the `return` below is untested"
        );
        let holder = storage
            .next_active_participant("s1", None)
            .await
            .unwrap()
            .expect("the fixture's one active participant");

        // `cmd_tx` is HELD, not dropped. A closed command channel is
        // `Stop::SessionEnd` inside the drain, which stops it for a reason that
        // has nothing to do with the park — and would leave this test green with
        // the park branch deleted.
        let (cmd_tx, mut rx) = mpsc::channel(8);
        send(&cmd_tx, halt_by(a)).await;
        let mut deferred = VecDeque::new();
        deliver_backlog(&deps, &holder, 1, &mut rx, MAX_TURN_BATCHES, &mut deferred).await;

        seats[0].quiet().await;
        assert!(
            matches!(deferred.front(), Some(SequencerCommand::HaltDeclared { .. })),
            "the drain sets the park aside for the loop rather than swallowing it — \
             the halt itself is the main loop's arm, not this function's"
        );
        assert_eq!(deferred.len(), 1);
        // Stopping costs the rows read but not delivered, and that is not a
        // loss: the cursor never moved past them, so the whole backlog is
        // re-offered when the ring comes back.
        assert_eq!(storage.cursor_for(a).await.unwrap(), 0);
        let left = storage.unread_for_participant(a).await.unwrap();
        assert!(left.more);
        assert_eq!(left.rows.first().map(|r| r.content.as_str()), Some("row 0"));
    }

    #[tokio::test]
    async fn a_park_naming_somebody_else_does_not_cut_this_turn_s_drain_short() {
        // The other half of the arm above, and it only exists because rc3 D22
        // changed what a park means. While a park stopped the cycle where it
        // stood, cutting ANY drain short was right — there was no turn left to
        // feed. It now ends only the ASKER's turn, so a park naming somebody else
        // leaves this turn live, and stopping here would hand the holder a
        // partial backlog for no reason at all.
        //
        // The command is still DEFERRED either way: the act belongs to the loop,
        // which is where the block is recorded.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        for i in 0..3 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        let holder = storage
            .participants_for_session("s1")
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == a)
            .unwrap();

        let (cmd_tx, mut rx) = mpsc::channel(8);
        send(&cmd_tx, halt_by(b)).await;
        let mut deferred = VecDeque::new();
        deliver_backlog(&deps, &holder, 1, &mut rx, MAX_TURN_BATCHES, &mut deferred).await;

        assert_eq!(
            seats[0].drain(),
            vec!["row 0", "row 1", "row 2"],
            "the whole backlog goes out: this participant is not the one that parked"
        );
        assert!(
            matches!(deferred.front(), Some(SequencerCommand::HaltDeclared { .. })),
            "and the park is still handed to the loop, which is what records the block"
        );
        assert_eq!(
            storage.cursor_for(a).await.unwrap(),
            3,
            "a completed drain moves the cursor over every row it delivered"
        );
        let _ = &mut seats[1];
    }

    #[tokio::test]
    async fn a_backlog_past_the_batch_limit_is_drained_before_the_turn_is_handed_over() {
        // `ChannelPage::more` is a normal outcome, not an edge case — 268 of
        // 384 live sessions held more rows than one batch when this was measured
        // (2026-08-10). The figure drifts; the shape does not, and it only ever
        // drifts upward. Leaving the rest for next time would start a turn on
        // context the participant is already known to be missing, and the newest
        // rows would arrive a full lap of the ring later.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let overflow = UNREAD_BATCH_LIMIT as usize + 1;
        for i in 0..overflow {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        assert!(
            storage.unread_for_participant(b).await.unwrap().more,
            "the fixture has to outgrow one batch or this test proves nothing"
        );

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // Each wake awaited before the next command: the drain selects commands
        // first and biased, so a closed control channel would stop it mid-batch.
        send(&tx, user_message()).await;
        let _ = seats[0].expect(overflow).await;
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        let got = seats[1].expect(overflow).await;
        drop(tx);
        assert!(exited(task).await);

        // The COUNT is asserted by `expect(overflow)` itself and is not restated
        // here: short of `overflow` it times out, past it the quiescence window
        // fires. An `assert_eq!(got.len(), overflow)` at this point held for a
        // while and was tautological — `expect(n)` returns exactly `n` by
        // construction — so it read as a check on the sequencer while testing
        // the helper's `Vec::push`. What is left is what `expect` does NOT pin:
        // the rows are the right ones, in order, spanning both batches.
        assert_eq!(got.first().map(String::as_str), Some("row 0"));
        assert_eq!(
            got.last().map(String::as_str),
            Some(format!("row {}", overflow - 1).as_str())
        );
        // And the delivery was RECORDED, not just written: the cursor sits on
        // the last row, so nothing is re-offered next turn.
        assert!(
            storage
                .unread_for_participant(b)
                .await
                .unwrap()
                .rows
                .is_empty(),
            "the cursor moved with the batches"
        );
        assert!(
            storage.withheld_for_participant(b).await.unwrap().is_empty(),
            "nothing on the turn path is withheld"
        );
    }

    /// **The turn's whole backlog is ONE stdin write.** rc3, 2026-08-13.
    ///
    /// The subject is the delivery SHAPE, so it reads raw wires and follows with
    /// a quiescence window; the routing helpers deliberately cannot see the
    /// difference (see [`rows_of`]).
    ///
    /// **What was wrong.** One outgoing message is one stream-json line, and
    /// claude-code opens a turn on the first line it reads. Delivering a backlog
    /// row-at-a-time therefore did not hand a participant its backlog — it
    /// handed over row 1 and then interrupted the turn with the rest. Measured
    /// across four sessions: the user's own message arrived somewhere other than
    /// the front of the batch 37 times out of 44, including row 9 of 9. One
    /// reviewer spent its turn on a peer's test run while the user's actual
    /// instruction sat unread at the end of the batch, and the user asked "why
    /// does it feel like its not addressing my current message?".
    ///
    /// So the fixture is that session's shape: peer chatter, a host notice, and
    /// the user's instruction posted LAST. The assertion is that all three reach
    /// stdin together, in id order, with the user's row at the end — which is
    /// what makes it the thing the participant is answering rather than an
    /// interruption it may already have talked past.
    #[tokio::test]
    async fn a_turns_backlog_arrives_as_one_message() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        post(&storage, "participant", Some("b"), "a peer's turn").await;
        post(&storage, "system", None, "a host notice").await;
        post(&storage, "user", None, "what I actually want").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        let wires = seats[0].expect_raw(1).await;
        assert_eq!(
            wires,
            vec![[
                "[b] a peer's turn",
                "[system] a host notice",
                "[user] what I actually want",
            ]
            .join(crate::storage::WIRE_JOIN)],
            "three rows, one write, in the order the channel holds them"
        );
        assert!(
            wires[0].ends_with("[user] what I actually want"),
            "the user's row is the LAST thing the participant reads: {:?}",
            wires[0]
        );
        // The negative half, and the half that fails if the coalescing is
        // removed: `expect_raw(1)` above would take row 1 and be satisfied.
        seats[0].quiet().await;

        drop(tx);
        assert!(exited(task).await);
    }

    /// Feedback #76: the REVIEWER's page opens with the turn digest — its
    /// peers' CL and session-doc writes and the gates resolved since its last
    /// turn — as the preface of the same one write, never as a row; the
    /// executor's page carries none; and once the page has landed the window is
    /// closed, so the next turn's page starts clean.
    #[tokio::test]
    async fn the_reviewers_page_opens_with_the_turn_digest_and_nobody_elses_does() {
        let (mut deps, storage, mut seats) = ring(&[("hands", "active"), ("eyes", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        bridge.register_session_reviewers("s1".to_string(), vec!["eyes".to_string()]);
        deps.bridge = Some(Arc::clone(&bridge));
        // The executor wrote a doc before anyone was dealt a turn.
        bridge.session_doc_write_as("s1", "hands", "plan", "B0", Some("plan"), false).await.unwrap();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        // hands first: no digest, the page is the row alone.
        assert_eq!(seats[0].expect_raw(1).await, vec!["[user] go".to_string()]);
        seats[0].quiet().await;
        post(&storage, "participant", Some("hands"), "done").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 1, ending: SPOKE },
        )
        .await;
        // eyes: ONE write — the digest, the join, then the rows.
        let wires = seats[1].expect_raw(1).await;
        let (digest, page) = wires[0]
            .split_once(crate::storage::WIRE_JOIN)
            .expect("the preface and the page share the write");
        assert!(digest.starts_with("[bot-hq · ") && digest.contains("Since your last turn"), "{digest}");
        assert!(digest.contains("hands changed session doc `plan` (plan phase)"), "{digest}");
        assert_eq!(page, ["[user] go", "[hands] done"].join(crate::storage::WIRE_JOIN));
        seats[1].quiet().await;
        // The window closed with the landing: eyes' next page has no preface.
        post(&storage, "participant", Some("eyes"), "reviewed").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 2, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[0].expect_raw(1).await, vec!["[eyes] reviewed".to_string()]);
        post(&storage, "participant", Some("hands"), "next").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 3, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect_raw(1).await, vec!["[hands] next".to_string()], "no digest: nothing new");
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// A reviewer that answers at once can end its turn while the ring is still
    /// about the delivery. Held right after the page went into the reviewer's
    /// input, the turn's end finds what the page brought.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_that_ends_during_its_own_delivery_is_not_lost() {
        use crate::signaling::TurnEnd;
        for end in [TurnEnd::Completed, TurnEnd::Passed] {
            let (mut deps, storage, mut seats) = ring(&[("eyes", "active"), ("hands", "active")]).await;
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            bridge.register_session_reviewers("s1".to_string(), vec!["eyes".to_string()]);
            deps.bridge = Some(Arc::clone(&bridge));
            let eyes = seats[0].id;
            storage.insert_queued_gate("s1", "q-1", "hands", "Run gated command?", "printf ok").await.unwrap();
            let body = storage.post_to_channel("s1", "system", None, "system_notice", "queued body", None).await.unwrap().message_id();
            storage.set_tray_body_row("q-1", body).await.unwrap();
            let (go_on, held) = std::sync::mpsc::channel::<()>();
            // The other tasks of this worker go on: one returns the connection.
            bridge.at("handed over", move || tokio::task::block_in_place(|| held.recv().unwrap()));

            let (tx, rx) = mpsc::channel(32);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            seats[0].expect_raw(1).await;
            assert!(storage.cursor_for(eyes).await.unwrap() < body, "the delivery is not over");
            bridge.reviewer_turn_ended("s1", eyes, 1, end, false).await;
            let row = storage.get_tray_entry("q-1").await.unwrap().unwrap();
            go_on.send(()).unwrap();
            drop(tx);
            assert!(exited(task).await);
            match end {
                TurnEnd::Completed => assert_eq!(row.status, "pending", "it was read"),
                _ => assert!(row.status == "queued" && row.body_row_id > Some(body), "shown again: {row:?}"),
            }
            assert!(storage.cursor_for(eyes).await.unwrap() >= body);
        }
    }

    /// The turn ends while the second page of its backlog still waits for a
    /// place: what stands on that page was not read.
    #[tokio::test]
    async fn a_turn_reads_only_the_pages_that_reached_it() {
        let (mut deps, storage, mut seats) = ring_sized(&[("eyes", "active"), ("hands", "active")], 1).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        bridge.register_session_reviewers("s1".to_string(), vec!["eyes".to_string()]);
        deps.bridge = Some(Arc::clone(&bridge));
        let eyes = seats[0].id;
        for i in 0..UNREAD_BATCH_LIMIT {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        let first_page = storage.latest_message_id("s1").await.unwrap();
        storage.insert_queued_gate("s1", "q-1", "hands", "Run gated command?", "printf ok").await.unwrap();
        let body = storage.post_to_channel("s1", "system", None, "system_notice", "queued body", None).await.unwrap().message_id();
        storage.set_tray_body_row("q-1", body).await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        tokio::time::timeout(DEADLINE, async {
            while storage.cursor_for(eyes).await.unwrap() < first_page {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the first page lands");
        bridge.reviewer_turn_ended("s1", eyes, 1, crate::signaling::TurnEnd::Completed, false).await;
        let row = storage.get_tray_entry("q-1").await.unwrap().unwrap();
        assert_eq!((row.status.as_str(), row.body_row_id), ("queued", Some(body)));
        assert!(bridge.unread_gates("s1").is_empty());
        seats[0].expect_raw(2).await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// Between a page and its settlement the participant can call a tool, whose
    /// hook takes the count the page has told, and write more that is not
    /// posted. That is another count, and it stays whole, fewer characters or
    /// more (R131-F2). A count that only grew has the told part taken off.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_takes_off_only_the_count_it_told() {
        use crate::agents::handoff::{claim_unposted, unposted_path, unposted_text};
        let mut left = Vec::new();
        for (claimed, more) in [(true, 150), (true, 300), (false, 150)] {
            let (mut deps, storage, mut seats) = ring(&[("hands", "active"), ("eyes", "active")]).await;
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(Arc::clone(&bridge));
            let dir = tempdir().unwrap();
            let handoffs = storage.clone().with_handoff_dir(dir.path().to_path_buf());
            deps.storage = handoffs.clone();
            handoffs.add_unposted("s1", "hands", 200);
            let path = unposted_path(dir.path(), "s1", "hands").unwrap();
            let count = path.clone();
            bridge.at("handed over", move || {
                if claimed {
                    assert_eq!(claim_unposted(&count), Some(200), "the hook tells it");
                }
                handoffs.add_unposted("s1", "hands", more);
            });
            post(&storage, "user", None, "go").await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            assert!(seats[0].expect_raw(1).await[0].starts_with(&unposted_text(200)));
            drop(tx);
            assert!(exited(task).await);
            left.push((claimed, more, claim_unposted(&path)));
        }
        assert_eq!(left, [(true, 150, Some(150)), (true, 300, Some(300)), (false, 150, Some(150))]);
    }

    /// Feedback #244: what a participant wrote and nobody was shown is told in
    /// front of its next page, once — to it alone, never as a row — and a
    /// count file that holds no number changes nothing about the page.
    #[tokio::test]
    async fn a_page_opens_with_what_its_participant_wrote_and_was_not_posted() {
        let (mut deps, storage, mut seats) = ring(&[("hands", "active"), ("eyes", "active")]).await;
        let dir = tempdir().unwrap();
        let handoffs = storage.clone().with_handoff_dir(dir.path().to_path_buf());
        deps.storage = handoffs.clone();
        handoffs.add_unposted("s1", "hands", 213);
        let garbage = crate::agents::handoff::unposted_path(dir.path(), "s1", "eyes").unwrap();
        crate::agents::handoff::write_file(&garbage, "not a count").unwrap();
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        let wires = seats[0].expect_raw(1).await;
        assert_eq!(wires[0], format!("{}{}[user] go", crate::agents::handoff::unposted_text(213), crate::storage::WIRE_JOIN));
        post(&storage, "participant", Some("hands"), "done").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[1].expect_raw(1).await, vec![["[user] go", "[hands] done"].join(crate::storage::WIRE_JOIN)]);
        assert_eq!(handoffs.unposted("s1", "hands"), None, "told once the page landed");
        post(&storage, "participant", Some("eyes"), "reviewed").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 2, ending: SPOKE }).await;
        assert_eq!(seats[0].expect_raw(1).await, vec!["[eyes] reviewed".to_string()]);
        drop(tx);
        assert!(exited(task).await);
    }

    /// A participant whose last turn bot-hq ended reads why on its next page:
    /// first, before the reviewer's digest and the unposted characters, once,
    /// and to it alone. The prompt gate knows the page with it.
    #[tokio::test]
    async fn a_page_opens_with_why_bot_hq_ended_the_last_turn() {
        use crate::agents::turn_cut::{text, TurnCut};
        let (mut deps, storage, mut seats, activity) = ring_with_activity(&[("hands", "active"), ("eyes", "active")]).await;
        let dir = tempdir().unwrap();
        let handoffs = storage.clone().with_handoff_dir(dir.path().to_path_buf());
        deps.storage = handoffs.clone();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        bridge.register_session_reviewers("s1".to_string(), vec!["eyes".to_string()]);
        deps.bridge = Some(Arc::clone(&bridge));
        bridge.session_doc_write_as("s1", "hands", "plan", "B0", Some("plan"), false).await.unwrap();
        activity.prompt_gate.set_gated("hands", true);
        handoffs.note_turn_cut("s1", "hands", TurnCut::OwnHalt);
        handoffs.add_unposted("s1", "hands", 213);
        handoffs.note_turn_cut("s1", "eyes", TurnCut::Pause);
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        let sent = tokio::time::timeout(DEADLINE, seats[0].rx.recv()).await.unwrap().unwrap().message.content;
        let join = crate::storage::WIRE_JOIN;
        let (line, page) = sent.split_once("[bot-hq] bot-hq ended").expect("the reason is on the page");
        assert_eq!(crate::core::prompt_gate::page_id_of(&sent).map(crate::core::prompt_gate::page_line).as_deref(), Some(line));
        let page = crate::storage::untimed_wire(&format!("[bot-hq] bot-hq ended{page}"));
        assert_eq!(
            page,
            [text(&[TurnCut::OwnHalt]).unwrap(), crate::agents::handoff::unposted_text(213), "[user] go".into()].join(join)
        );
        assert!(
            matches!(activity.prompt_gate.decide("hands", &sent, true), crate::core::prompt_gate::Decision::Block { dealt: Some(1), .. }),
            "the gate knows the page it was dealt with"
        );

        post(&storage, "participant", Some("hands"), "done").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 1, ending: SPOKE }).await;
        let eyes = seats[1].expect_raw(1).await.remove(0);
        let rest = eyes.strip_prefix(&format!("{}{join}", text(&[TurnCut::Pause]).unwrap())).expect("the reason is first");
        assert!(rest.starts_with("[bot-hq · ") && rest.contains("session doc `plan`"), "then the digest: {rest}");

        post(&storage, "participant", Some("eyes"), "reviewed").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: seats[1].id, epoch: 2, ending: SPOKE }).await;
        let next = tokio::time::timeout(DEADLINE, seats[0].rx.recv()).await.unwrap().unwrap().message.content;
        assert!(next.contains("reviewed") && !next.contains("bot-hq ended"), "said once: {next}");
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
        assert_eq!((handoffs.turn_cuts("s1", "hands"), handoffs.turn_cuts("s1", "eyes")), (vec![], vec![]), "told");
    }

    /// A page that never landed told nobody: the reason waits for the next one.
    #[tokio::test]
    async fn a_page_that_did_not_land_leaves_the_reason_untold() {
        use crate::agents::turn_cut::TurnCut;
        let (mut deps, storage, mut seats, activity) = ring_with_activity(&[("hands", "active")]).await;
        let dir = tempdir().unwrap();
        let handoffs = storage.clone().with_handoff_dir(dir.path().to_path_buf());
        deps.storage = handoffs.clone();
        let bridge = SignalingBridge::new();
        let mut events = bridge.subscribe();
        deps.bridge = Some(Arc::clone(&bridge));
        handoffs.note_turn_cut("s1", "hands", TurnCut::HostStopped);
        post(&storage, "user", None, "go").await;
        drop(seats.remove(0));
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        let reason = tokio::time::timeout(DEADLINE, async {
            loop {
                if let crate::signaling::SignalingEvent::AwaitingUser { reason, .. } = events.recv().await.unwrap() {
                    return reason;
                }
            }
        })
        .await
        .expect("the page could not be handed over, and that was said");
        assert!(reason.contains("unreachable") && !activity.is_busy_slug("hands"), "{reason}");
        drop(tx);
        assert!(exited(task).await);
        assert_eq!(handoffs.turn_cuts("s1", "hands"), vec![TurnCut::HostStopped]);
    }

    /// A page boundary is the only thing that splits a backlog — the companion
    /// to the test above, and what stops "one write" being read as a promise the
    /// drain cannot keep.
    ///
    /// `unread_for_participant` is bounded at [`UNREAD_BATCH_LIMIT`], so a
    /// backlog past it takes more than one read and therefore more than one
    /// write. That bound is the ONLY splitter: nothing caps a write by bytes,
    /// deliberately (see "one turn, one write" in the module doc), so 201 rows
    /// must be exactly two wires of 200 and 1 — not three, and not 201.
    #[tokio::test]
    async fn a_page_boundary_is_the_only_thing_that_splits_a_backlog() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let per_page = UNREAD_BATCH_LIMIT as usize;
        for i in 0..per_page + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        let wires = seats[0].expect_raw(2).await;
        assert_eq!(
            wires[0].split(crate::storage::WIRE_JOIN).count(),
            per_page,
            "the first write is a whole page"
        );
        assert_eq!(
            wires[1],
            format!("[user] row {per_page}"),
            "and the second is the remainder, not a re-send"
        );
        seats[0].quiet().await;

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_participant_with_no_stdin_holds_the_turn_rather_than_losing_its_rows() {
        // A spawned agent whose roster read failed has no `participant_id`, so
        // it has no entry in `inputs`. Its cursor must not move: a cursor never
        // rewinds, so advancing it here would drop those rows permanently.
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        deps.inputs.remove(&b);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // A's wake is awaited before the completion goes in — the drain selects
        // commands first and biased, so a closed control channel would stop the
        // drain and this test's "delivery is live" anchor would be the thing
        // that broke, not B's missing stdin.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        drop(tx);
        assert!(exited(task).await);

        // A's wire is asserted ABOVE, before the completion is sent, and it is
        // not decoration: without it this test passed for a whole session
        // against a sequencer that delivered NOTHING to anyone. B receiving
        // nothing has to mean "B has no stdin", and the only way to say that is
        // to show the same run delivering to a seat that has one.
        assert_eq!(seats[1].drain(), nothing());
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            0,
            "an undelivered backlog stays undelivered — the cursor did not move"
        );
    }

    #[tokio::test]
    async fn a_backlog_larger_than_the_stdin_buffer_lands_in_full() {
        // The only test here that lets a drain run out of buffer. Production
        // stdin is 64 slots and `deliver_batch` PARKS when it fills, so a drain
        // deep enough to outrun it parks and resumes; every other test in this
        // file runs with more slots than it posts writes and would not notice a
        // drain that dropped a page rather than waiting for one.
        //
        // **The fixture had to grow when a page became one write.** It was eight
        // rows against two slots, which was three writes' worth of pressure when
        // a row was a write and is ONE write now — the buffer would never fill,
        // and this test would have gone on passing while covering nothing. What
        // fills a 2-slot stdin today is three PAGES, so that is what it posts:
        // the reader has to free space before the third can land.
        let (deps, storage, mut seats) =
            ring_sized(&[("a", "active"), ("b", "active")], 2).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let rows = 2 * UNREAD_BATCH_LIMIT as usize + 1;
        for i in 0..rows {
            post(&storage, "user", None, &format!("row {i}")).await;
        }

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        // `expect` is the reader: it drains the seat as the sequencer fills it,
        // so the parking and the unparking both happen inside this call.
        let want: Vec<String> = (0..rows).map(|i| format!("row {i}")).collect();
        assert_eq!(
            seats[0].expect(rows).await,
            want,
            "a full stdin delays a page; it does not lose one"
        );

        // And the loop was not wedged by the parking — the turn still hands over.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(seats[1].expect(rows).await, want);
        drop(tx);
        assert!(exited(task).await);

        for id in [a, b] {
            assert!(
                storage.unread_for_participant(id).await.unwrap().rows.is_empty(),
                "the cursor moved with the rows, not ahead of the ones that parked"
            );
        }
    }

    #[tokio::test]
    async fn the_batch_cap_hands_over_with_the_remainder_still_past_the_cursor() {
        // What `MAX_TURN_BATCHES` actually does at the cap. It is the backstop
        // for a writer appending faster than the drain consumes, and what it
        // does there IS the deferral the module doc rejects as a policy — so it
        // has to be pinned rather than described.
        //
        // Driven through `deliver_backlog` directly with a small `max_batches`.
        // That parameter exists for exactly this caller and had none: both
        // production sites pass the constant, and reaching the real cap needs
        // 6,401 rows.
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let cap = 2usize;
        let per_batch = UNREAD_BATCH_LIMIT as usize;
        let capped = cap * per_batch;
        for i in 0..capped + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        let holder = storage
            .next_active_participant("s1", None)
            .await
            .unwrap()
            .expect("the fixture's one active participant");
        assert_eq!(holder.id, a);

        // Held, not dropped: a closed command channel is `Stop::SessionEnd`
        // inside the drain, which would end it before the cap ever bit.
        let (_cmd_tx, mut rx) = mpsc::channel(8);
        let mut deferred = VecDeque::new();
        deliver_backlog(&deps, &holder, 1, &mut rx, cap, &mut deferred).await;

        // Exactly `cap` batches went out — `expect` times out below that and
        // fails its quiescence window above it.
        let got = seats[0].expect(capped).await;
        assert_eq!(got.first().map(String::as_str), Some("row 0"));
        assert_eq!(
            got.last().map(String::as_str),
            Some(format!("row {}", capped - 1).as_str()),
            "the drain stopped at the cap, mid-backlog"
        );
        assert!(deferred.is_empty(), "nothing arrived to defer");

        // The half that matters: the cap DEFERS the remainder, it does not drop
        // it. The cursor sits where delivery stopped, so the rest is offered
        // again when the ring comes back round.
        let left = storage.unread_for_participant(a).await.unwrap();
        assert_eq!(
            left.rows.iter().map(|r| r.content.as_str()).collect::<Vec<_>>(),
            vec![format!("row {capped}").as_str()],
            "the remainder is still past the cursor"
        );
    }

    #[tokio::test]
    async fn a_participant_that_joins_while_holding_the_turn_gets_its_backlog_at_once() {
        // The way OUT of the frozen cycle: A was handed the turn with no stdin,
        // so nothing could be delivered and no completion can ever come back.
        // The stdin arriving is when that turn becomes deliverable — and it must
        // go out WITHOUT the ring moving, because no turn ended.
        let (mut deps, storage, mut seats) =
            ring(&[("a", "active"), ("b", "active"), ("c", "active")]).await;
        let a = seats[0].id;
        deps.inputs.remove(&a);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // No wire to await between these two: A has no stdin yet, so the frozen
        // state has nothing to observe. Ordering is the command channel's — the
        // join is handled after the reset because it was sent after it.
        send(&tx, user_message()).await; // epoch 1, A holds, undeliverable
        let (input, mut joined) = late_stdin(a);
        send(
            &tx,
            SequencerCommand::ParticipantJoined {
                participant_id: a,
                input,
            },
        )
        .await;
        assert_eq!(
            joined.expect(1).await,
            vec!["go"],
            "the stdin arriving delivered the turn A was already holding"
        );

        // The EPOCH did not change: the turn in flight is still the one minted
        // at the reset, so the completion carrying epoch 1 is the live one. Had
        // the join stamped a new turn, this would name a stale epoch and be
        // discarded — and the wake below would never come.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "the ring stepped one place, A→B, from where the join left it"
        );
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[2].drain(),
            nothing(),
            "and it did not step twice: C sits past B and was never woken"
        );
    }

    #[tokio::test]
    async fn a_participant_that_joins_without_the_turn_is_registered_but_not_woken() {
        // The other half of the arm's conditional. A join is a map insert, not a
        // wake: B has a backlog the whole time, and delivering it here would put
        // B and the holder on a turn at once.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "A holds the turn — and delivery is live in this run"
        );

        let (input, mut joined) = late_stdin(b);
        send(
            &tx,
            SequencerCommand::ParticipantJoined {
                participant_id: b,
                input,
            },
        )
        .await;
        // Asserted with the control channel still OPEN. Dropping `tx` first
        // would abort any delivery the arm wrongly made, and the empty seat
        // would then prove nothing.
        joined.quiet().await;

        // The insert DID take, though — B's turn, when it comes, is delivered on
        // the stdin that arrived. Without this the silence above would also be
        // what a dropped-on-the-floor join looks like.
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: SPOKE,
            },
        )
        .await;
        assert_eq!(joined.expect(1).await, vec!["go"]);
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_second_join_replaces_the_first_and_the_turn_follows_the_new_stdin() {
        // Replace semantics, which is what a RESPAWN needs: same participant id,
        // different process. An insert that kept the first entry would keep
        // writing into the dead incarnation's pipe — silently, since a dropped
        // receiver only shows up as `deliver` returning false much later.
        let (mut deps, storage, seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        deps.inputs.remove(&a);
        post(&storage, "user", None, "first").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        let (first_input, mut first_seat) = late_stdin(a);
        send(
            &tx,
            SequencerCommand::ParticipantJoined {
                participant_id: a,
                input: first_input,
            },
        )
        .await;
        assert_eq!(first_seat.expect(1).await, vec!["first"]);

        // A respawns mid-turn. Awaiting the wire above puts this row strictly
        // after the first delivery, so which stdin reads it is a fact rather
        // than a race.
        post(&storage, "user", None, "second").await;
        let (second_input, mut second_seat) = late_stdin(a);
        send(
            &tx,
            SequencerCommand::ParticipantJoined {
                participant_id: a,
                input: second_input,
            },
        )
        .await;
        assert_eq!(
            second_seat.expect(1).await,
            vec!["second"],
            "the backlog followed the stdin that arrived LAST"
        );
        // And nothing more went to the first one. Its sender was dropped by the
        // replace, but a queued wire would still be read back here.
        first_seat.quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_paused_session_does_not_wake_the_next_participant() {
        // Router-inventory #19's HOLD half, **on the turn path specifically**,
        // which is the whole of what #19 preserves here: a pause stops the cycle
        // where it stands, so a `TurnComplete` arriving during one must not hand
        // the next participant a turn. It says nothing about a human steering —
        // a `UserMessage` releases the pause and wakes the ring, which is what
        // the old router did too (its pause held peer FORWARDS, and a user Send
        // was always the release). `a_user_message_releases_a_pause_and_wakes_the_ring`
        // is that side; the two are not in tension.
        //
        // **Held, not discarded** is the other half of the claim and it is
        // asserted here too, because the two come apart under the obvious wrong
        // implementation. A pause written as `halt()` clears the holder and moves
        // the epoch, so A's completion would fail `TurnComplete`'s guard and its
        // work would be thrown away rather than kept — and the silence below
        // would look identical. The resume is what tells them apart: B wakes on
        // the completion the pause held, at the epoch it was minted with.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );

        // Twice, because the latch is a latch and not a counter: the single
        // resume below has to release both. Hold a duplicate pause instead of
        // exempting it and it is replayed on resume, re-pausing on the spot —
        // B's wake never comes and this test is where that shows up.
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, SequencerCommand::Pause).await;
        // Unread by B when the completion lands, so B's silence is the pause
        // rather than a ring step that found nothing to hand over.
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence has to be the pause, not an empty backlog"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        // With the control channel still OPEN — dropping `tx` here would abort
        // the very delivery a pause that did not hold would have made, and the
        // empty seat would then prove nothing.
        seats[1].quiet().await;
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            0,
            "and nothing moved on B's behalf either"
        );

        // The completion was HELD, not thrown away: the resume hands it back to
        // the loop and the ring steps exactly as it would have.
        send(&tx, SequencerCommand::Resume).await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["go"],
            "the turn the pause held was handed over on resume, not lost with it"
        );
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[0].drain(),
            nothing(),
            "and the resume re-fed A nothing: its cursor was already past every row"
        );
    }

    #[tokio::test]
    async fn resuming_delivers_each_unread_row_exactly_once() {
        // Router-inventory #19's FLUSH half. There the router held a LIST of
        // forwards and the flush had to hand each one over exactly once; here
        // there is no list. The pause holds a CURSOR still, and the resume hands
        // the holder whatever sits past it — so exactly-once is what
        // `commit_delivery` already guarantees, moving the cursor to the highest
        // id in the batch and never rewinding.
        //
        // The second release at the end carries #19's other clause — a flush
        // racing the unpause must not double-deliver — and it is worth being
        // exact about what that buys here, because the obvious claim ("it is what
        // reads the cursor's idempotence") is wrong. **It kills no mutation of
        // its own**, measured: every way of breaking the delivery breaks the
        // `expect(2)` above first, and gating the whole `Resume` arm on the flag
        // — so the second release runs no code at all — leaves this test green.
        // It is a regression lock on the shape the router had to work for.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "row 0").await;
        post(&storage, "user", None, "row 1").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(2).await, vec!["row 0", "row 1"]);

        send(&tx, SequencerCommand::Pause).await;
        // Written while the cycle is paused, and posted BEFORE the resume goes
        // in, which is what makes the wires below a fact rather than a race.
        //
        // **No silence is asserted between here and the resume**, because none
        // would discriminate: nothing tells this loop that a row arrived (see
        // the module doc), so a pause that did nothing at all is just as quiet
        // over these two posts. What the pause is on the hook for is the line
        // after the resume.
        post(&storage, "user", None, "row 2").await;
        post(&storage, "user", None, "row 3").await;

        send(&tx, SequencerCommand::Resume).await;
        assert_eq!(
            seats[0].expect(2).await,
            vec!["row 2", "row 3"],
            "the resume hands the holder everything past its cursor"
        );

        // Paused and released a SECOND time, with nothing left past the cursor.
        // A real release rather than a stray `Resume`: the second pause is what
        // makes the loop take the same path it took above, so the silence is a
        // release that found nothing rather than an arm that declined to run.
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, SequencerCommand::Resume).await;
        seats[0].quiet().await;
        assert!(
            storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the delivery was RECORDED, not just written — which is the whole of \
             what makes a second release idempotent"
        );

        // B has every row past its cursor throughout, so its silence is the
        // absence of a hand-over rather than an empty backlog.
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence below has to be the missing turn, not an empty backlog"
        );
        drop(tx);
        assert!(exited(task).await);

        assert_eq!(
            seats[1].drain(),
            nothing(),
            "a resume finishes the HOLDER's delivery; it hands out no turn"
        );
    }

    #[tokio::test]
    async fn a_pause_stops_the_drain_rather_than_finishing_it() {
        // A pause arriving mid-drain ENDS it, joining the user message and the
        // parked question as the commands that can. The reason is the park's,
        // reached independently rather than inherited: the participant being fed
        // is the one the user has just stopped, so every further row goes into a
        // 64-slot buffer in front of a process that is not reading, and
        // `deliver` PARKS when that buffer fills — for as long as the pause
        // lasts, which is until the user says otherwise. A pause that waits out
        // the user before taking effect is not a pause.
        //
        // **What stopping costs is traced here, not assumed.** `commit_delivery`
        // records only the prefix that landed and the cursor moves to the highest
        // id in it, so the remainder stays past the cursor — the last two
        // assertions — and `Resume` re-drains from there.
        //
        // Driven through `deliver_backlog` directly, with both commands already
        // on the channel when the drain reaches its first row. The completion is
        // there to pin the ORDER: it arrived FIRST and is merely set aside, and
        // the pause still has to be what the loop handles first. Handled in
        // arrival order that completion would step the ring and hand out a fresh
        // turn — for a park the module doc prices that at one extra wake, but a
        // pause exists to stop exactly it.
        //
        // The backlog spans TWO batches for the same reason the park's test
        // does: `break 'rows` alone ends the page, so on a single-page fixture
        // the `Stop::Paused` arm's own `return` is dead weight no assertion
        // could see.
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let overflow = UNREAD_BATCH_LIMIT as usize + 1;
        for i in 0..overflow {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        assert!(
            storage.unread_for_participant(a).await.unwrap().more,
            "the fixture has to outgrow one batch or the `return` below is untested"
        );
        let holder = storage
            .next_active_participant("s1", None)
            .await
            .unwrap()
            .expect("the fixture's one active participant");

        // `cmd_tx` is HELD, not dropped. A closed command channel is
        // `Stop::SessionEnd` inside the drain, which stops it for a reason that
        // has nothing to do with the pause — and would leave this test green
        // with the pause branch deleted.
        let (cmd_tx, mut rx) = mpsc::channel(8);
        send(
            &cmd_tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        send(&cmd_tx, SequencerCommand::Pause).await;
        let mut deferred = VecDeque::new();
        deliver_backlog(&deps, &holder, 1, &mut rx, MAX_TURN_BATCHES, &mut deferred).await;

        seats[0].quiet().await;
        assert!(
            matches!(deferred.front(), Some(SequencerCommand::Pause)),
            "the pause is set aside for the loop AHEAD of the completion that arrived \
             before it"
        );
        assert!(
            matches!(deferred.get(1), Some(SequencerCommand::TurnComplete { .. })),
            "and that completion is kept, not swallowed — the pause holds work, it \
             does not discard it"
        );
        assert_eq!(deferred.len(), 2);
        assert_eq!(storage.cursor_for(a).await.unwrap(), 0);
        let left = storage.unread_for_participant(a).await.unwrap();
        assert!(left.more);
        assert_eq!(left.rows.first().map(|r| r.content.as_str()), Some("row 0"));
    }

    #[tokio::test]
    async fn a_completion_deferred_ahead_of_a_pause_hands_out_no_turn() {
        // The behavioural half of the ordering above, end to end. A completion
        // arrives mid-drain and is set aside; the pause arrives behind it and
        // stops the drain. Dispatched in arrival order the completion would step
        // the ring and wake B — an agent starting work after the user pressed
        // stop, which is the one thing this command exists to prevent.
        //
        // **How the timing is made a fact rather than a hope.** The three
        // commands go in with nothing awaited between them: `send` on a channel
        // with room completes without yielding, and `#[tokio::test]` runs a
        // CURRENT-THREAD runtime, so the spawned loop cannot be polled until this
        // test next parks. All three are therefore on the channel before the
        // drain reads its first row, where the biased select takes them in order.
        //
        // The 201-row fixture is slack against that argument being wrong
        // somewhere: a drain that had already started would still be hundreds of
        // sends and a second page read from finishing. The one arrangement this
        // test could not see is a drain that had FINISHED first — that is the
        // loop dispatching in plain arrival order, which is not what "deferred
        // ahead of" means and is not what is being pinned.
        //
        // Without the priority the seat below is not quiet: the completion is
        // dispatched first, steps the ring, and hands B a 201-row turn while the
        // session is stopped.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        for i in 0..UNREAD_BATCH_LIMIT as usize + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence has to be the pause, not an empty backlog"
        );

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        send(&tx, SequencerCommand::Pause).await;
        // With the control channel still OPEN, as everywhere else here.
        seats[1].quiet().await;
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            0,
            "B was handed no turn, so its cursor never moved"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_pause_over_a_halted_cycle_hands_out_no_turn_on_resume() {
        // The third state a pause can arrive in, after "a turn in flight" and
        // "mid-drain": already halted. A halt is released by a user message and
        // by nothing else, and a resume must not quietly become a second release
        // — `Resume` finishes the HOLDER's delivery and replays what the pause
        // held, and a halted cycle has neither.
        //
        // **A regression lock, not a red-first guard, and worth being plain
        // about.** With Pause and Resume as no-ops this passes for the trivial
        // reason that a halted cycle is quiet anyway.
        //
        // Its EXCLUSIVE catch is narrower than "a resume written as an advance":
        // a resume that advances while a holder exists is caught by
        // `a_paused_session_does_not_wake_the_next_participant` too, since there
        // the resume would wake B twice over. What only this test sees is a
        // resume that advances **when there is no holder at all** — the halted
        // case, where `advance_turn` would read `None` as "reset to the front"
        // and wake the ring with the user never having answered the question that
        // halted it.
        // A SOLO ring, since rc3 D22: a park yields the asker's turn and the
        // rotation finishes its lap, so at N=2 the cycle is not halted straight
        // after the park — B still has a turn coming. At N=1 the ring steps from
        // A to A, which is already blocked, so the halt is immediate and this
        // test can be about the pause rather than about the lap.
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );
        send(&tx, halt_by(a)).await;
        // The halted turn's own completion (its process finishing after the
        // halt tool's ack) — stale for the ring, but it is what says A is idle;
        // a release arriving before it is held (round 10, B1).
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;

        // Unread, so any silence below is the halt holding rather than a ring
        // step that found nothing to hand over.
        post(&storage, "user", None, "while halted").await;
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, SequencerCommand::Resume).await;
        seats[0].quiet().await;
        assert_eq!(
            storage.cursor_for(a).await.unwrap(),
            1,
            "A's cursor sits where its pre-halt turn left it"
        );

        // Halted, not dead — and it is still the USER's message that releases
        // it, which is what says the silence above was the halt rather than a
        // wedged loop.
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["while halted"]);
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_pause_racing_a_resume_re_holds_what_the_resume_replayed() {
        // Why the replay goes onto the deferred queue BEFORE the resume's own
        // delivery rather than after it. The delivery can read commands — that
        // is the whole point of the select it runs under — so a user pressing
        // stop again while the resume is still feeding lands a fresh `Pause` on
        // the FRONT of the queue. Replayed first, the held commands sit behind
        // that pause and are held again. Replayed afterwards they would sit
        // AHEAD of it, and the completion the first pause held would step the
        // ring during the second one.
        //
        // Timed the same way as
        // `a_completion_deferred_ahead_of_a_pause_hands_out_no_turn`: nothing is
        // awaited between the sends, so on the current-thread test runtime all
        // five are on the channel before the loop is polled at all. Every drain
        // here therefore meets a command at its first row, which is where the
        // biased select reads it — including the resume's own.
        //
        // **Green before this task's change, for the trivial reason that a
        // no-op pause never replays anything.** What it is here for is the one
        // mutation the other five miss: replay the held queue AFTER the resume's
        // delivery instead of before it and this seat wakes.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        for i in 0..UNREAD_BATCH_LIMIT as usize + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        send(&tx, SequencerCommand::Pause).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        // The resume replays that completion — and the second pause reaches the
        // resume's own delivery before it has handed A a single row.
        send(&tx, SequencerCommand::Resume).await;
        send(&tx, SequencerCommand::Pause).await;
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence has to be the second pause, not an empty backlog"
        );
        seats[1].quiet().await;
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            0,
            "the replayed completion was re-held by the second pause, so B was \
             handed no turn"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_scheduled_gate_result_wakes_its_issuer_once_without_a_user_message() {
        assert_scheduled_result_delivery("idle").await;
    }

    #[tokio::test]
    async fn scheduled_gate_results_respect_holds_and_choose_a_live_reader() {
        for state in ["live", "pause", "halt", "gate", "removed", "closed", "refused", "unrecorded"] {
            assert_scheduled_result_delivery(state).await;
        }
    }

    async fn assert_scheduled_result_delivery(state: &str) {
        let roster = if state == "removed" { vec![("a", "active"), ("b", "active")] } else { vec![("a", "active")] };
        let (mut deps, storage, mut seats) = ring(&roster).await;
        let repo = tempdir().unwrap();
        sqlx::query("UPDATE sessions SET working_repo_path = ? WHERE id = 's1'")
            .bind(repo.path().to_str().unwrap()).execute(storage.pool()).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(bridge.clone());
        storage.insert_tray_entry(
            "s1", "scheduled", "a", crate::storage::QuestionKind::Approval,
            "Run in this window", Some(&["Approve".into(), "Reject".into()]), None,
            Some("printf 'ran\\n' >> ran.txt"),
        ).await.unwrap();
        let stamp = |mins| (chrono::Utc::now() + chrono::Duration::minutes(mins))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        storage.set_tray_run_window("scheduled", &stamp(-2), &stamp(if state == "refused" { -1 } else { 5 })).await.unwrap();
        storage.answer_tray_entry("scheduled", "Approve").await.unwrap();
        if state == "removed" {
            sqlx::query("UPDATE session_participants SET enabled = 0 WHERE id = ?")
                .bind(seats[0].id).execute(storage.pool()).await.unwrap();
        }
        let (tx, rx) = mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx.clone()).await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        match state {
            "live" => {
                post(&storage, "user", None, "ongoing task").await;
                send(&tx, user_message()).await;
                seats[0].expect(1).await;
            }
            "pause" => send(&tx, SequencerCommand::Pause).await,
            "halt" => { bridge.mark_awaiting_user("s1".into(), "a".into(), "Need direction".into()).await; }
            "gate" => send(&tx, gate_opened("blocker")).await,
            "closed" => {
                sqlx::query("UPDATE sessions SET closed_at = ? WHERE id = 's1'")
                    .bind(crate::storage::now_utc()).execute(storage.pool()).await.unwrap();
            }
            "unrecorded" => {
                sqlx::query("CREATE TRIGGER reject_scheduled_result BEFORE INSERT ON messages WHEN NEW.content LIKE '⏱ Scheduled gate%' BEGIN SELECT RAISE(ABORT, 'fixture refuses result'); END")
                    .execute(storage.pool()).await.unwrap();
            }
            _ => {}
        }
        assert_eq!(bridge.run_due_scheduled_gates().await, 1);
        let row = storage.get_tray_entry("scheduled").await.unwrap().unwrap();
        assert_eq!(row.result_row_id.is_some(), state != "unrecorded", "{state}");
        if let Some(result_id) = row.result_row_id {
            let kind: String = sqlx::query_scalar("SELECT kind FROM messages WHERE id = ?")
                .bind(result_id).fetch_one(storage.pool()).await.unwrap();
            assert_eq!(kind, "system_notice", "a scheduled result is host output in the UI too");
        }
        if state == "refused" {
            assert!(row.run_refusal.is_some());
            assert!(!repo.path().join("ran.txt").exists());
        } else {
            assert_eq!(row.exit_code, Some(0));
            assert_eq!(std::fs::read_to_string(repo.path().join("ran.txt")).unwrap(), "ran\n");
        }
        if matches!(state, "live" | "pause" | "halt" | "gate" | "closed" | "unrecorded") {
            seats[0].quiet().await;
            match state {
                "live" => send(&tx, SequencerCommand::TurnComplete { participant_id: seats[0].id, epoch: 1, ending: SPOKE }).await,
                "pause" => send(&tx, SequencerCommand::Resume).await,
                "halt" => {
                    assert_eq!(storage.session_halt("s1").await.unwrap().unwrap().0, "a");
                    storage.clear_session_halt("s1").await.unwrap();
                    bridge.clear_session_awaiting("s1").await;
                    send(&tx, user_message()).await;
                }
                "gate" => send(&tx, gate_resolved("blocker")).await,
                _ => {}
            }
        }
        let reader = usize::from(state == "removed");
        if !matches!(state, "closed" | "unrecorded") {
            assert!(seats[reader].expect_raw(1).await[0].contains("Scheduled gate"), "{state}");
        }
        assert_eq!(bridge.run_due_scheduled_gates().await, 0);
        for seat in &mut seats { seat.quiet().await; }
        bridge.unregister_session("s1").await;
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn an_internal_retry_clears_a_host_recap_only_when_work_reaches_the_agent() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let awaiting = Arc::new(AtomicBool::new(false));
        let activity = crate::core::ActivityTracker::new(
            "s1", awaiting.clone(), bridge.clone(), vec!["a".into()],
        );
        bridge.register_session_awaiting("s1".into(), awaiting.clone()).await;
        bridge.register_session_activity("s1".into(), Arc::downgrade(&activity)).await;
        deps.bridge = Some(bridge.clone());
        deps.activity = Some(activity.clone());
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        bridge.declare_host_halt("s1", "No next turn was queued".into()).await;
        assert!(awaiting.load(Ordering::Acquire));
        post(&storage, "system", None, "retry is ready").await;
        send(&tx, SequencerCommand::Summon { participant_id: seats[0].id }).await;
        assert!(seats[0].expect_raw(1).await[0].contains("retry is ready"));
        seats[0].quiet().await;
        assert!(storage.session_halt("s1").await.unwrap().is_none(), "a live retry retires the host recap");
        assert!(!awaiting.load(Ordering::Acquire));
        assert_eq!(activity.current(), crate::core::SessionActivity::Busy);
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn an_unfed_deal_keeps_the_host_recap() {
        // Live also names an interrupted drain or a missing stdin. Neither
        // proves delivery, so clearing merely on Dealt::Live is too early.
        for stopped in ["empty", "pause", "no_stdin", "dead_stdin"] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(bridge.clone());
            bridge.declare_host_halt("s1", "Keep this recap until work is delivered".into()).await;
            post(&storage, "system", None, "work waiting for delivery").await;
            let a = seats[0].id;
            let holder = storage.participant_by_id(a).await.unwrap();
            let (tx, mut rx) = mpsc::channel(8);
            match stopped {
                "empty" => {
                    let page = storage.unread_for_participant(a).await.unwrap();
                    let ids: Vec<_> = page.rows.iter().map(|row| (row.id, None)).collect();
                    storage.commit_delivery(a, &ids).await.unwrap();
                }
                "pause" => send(&tx, SequencerCommand::Pause).await,
                "no_stdin" => { deps.inputs.remove(&a); }
                "dead_stdin" => seats[0].rx.close(),
                _ => unreachable!(),
            }
            let result = start_turn(&deps, &holder, &1, &mut rx, &mut VecDeque::new()).await;
            assert_eq!(result == Dealt::NothingUnread, stopped == "empty", "{stopped}");
            assert!(storage.session_halt("s1").await.unwrap().is_some(), "{stopped}");
            seats[0].quiet().await;
        }
    }

    #[tokio::test]
    async fn an_internal_retry_does_not_release_pause_or_an_agent_halt() {
        for stop in ["pause", "agent_halt"] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(bridge.clone());
            let (tx, rx) = mpsc::channel(8);
            bridge.register_session_sequencer("s1".into(), tx.clone()).await;
            let task = tokio::spawn(run_sequencer(deps, rx));
            if stop == "pause" {
                bridge.declare_host_halt("s1", "Keep the user's Pause".into()).await;
                send(&tx, SequencerCommand::Pause).await;
            } else {
                bridge.mark_awaiting_user("s1".into(), "a".into(), "Need the user's direction".into()).await;
            }
            post(&storage, "system", None, "retry is ready").await;
            send(&tx, SequencerCommand::Summon { participant_id: seats[0].id }).await;
            seats[0].quiet().await;
            assert!(storage.session_halt("s1").await.unwrap().is_some(), "{stop}");
            bridge.unregister_session("s1").await;
            drop(tx);
            assert!(exited(task).await);
        }
    }

    #[tokio::test]
    async fn an_answer_during_the_initial_delivery_does_not_leave_an_unfed_holder() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "task").await;
        post(&storage, "user", None, "answer").await;
        let (tx, rx) = mpsc::channel(8);
        // Queue both before the ring starts: the answer is observed INSIDE
        // deliver_backlog, before the first page can reach the model.
        send(&tx, user_message()).await;
        send(&tx, answer_message()).await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        assert_eq!(seats[0].expect(2).await, vec!["task", "answer"]);
        assert!(notices(&storage).await.is_empty());
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_gate_resolution_respects_live_turns_pauses_halts_and_closing() {
        for hold in ["live", "pause", "halt", "close"] {
            let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
            let (a, b) = (seats[0].id, seats[1].id);
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "task").await;
            send(&tx, user_message()).await;
            seats[0].expect(1).await;
            send(&tx, gate_opened("g")).await;
            send(&tx, SequencerCommand::Summon { participant_id: b }).await;
            if hold != "live" {
                send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
                seats[1].quiet().await;
            }
            match hold {
                "pause" => send(&tx, SequencerCommand::Pause).await,
                "halt" => send(&tx, halt_by(a)).await,
                _ => {}
            }
            send(&tx, SequencerCommand::GateResolved { choice_id: "g".into(), resume: hold != "close" }).await;
            seats[0].quiet().await;
            seats[1].quiet().await;
            drop(tx);
            assert!(exited(task).await, "{hold}");
        }
    }

    #[tokio::test]
    async fn an_idle_gate_resolution_leaves_a_recap_without_claiming_the_run_finished() {
        for running in [false, true] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            deps.bridge = Some(Arc::clone(&bridge));
            let run = running.then(|| bridge.note_gate_running("s1", "g", std::time::Duration::from_secs(120)));
            let a = seats[0].id;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "task").await;
            send(&tx, user_message()).await;
            seats[0].expect(1).await;
            send(&tx, gate_opened("g")).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
            seats[0].quiet().await;
            send(&tx, gate_resolved("g")).await;
            seats[0].quiet().await;
            let rows = notices(&storage).await;
            assert_eq!(rows.len(), 1, "one recap, not a silent stop");
            assert!(rows[0].contains(if running { "still running" } else { "No next turn" }));
            assert!(!rows[0].contains("finished"));
            assert_eq!(storage.session_halt("s1").await.unwrap().is_some(), !running);
            send(&tx, gate_resolved("g")).await;
            seats[0].quiet().await;
            assert_eq!(notices(&storage).await.len(), 1, "duplicate resolution is inert");
            drop(run);
            drop(tx);
            assert!(exited(task).await);
        }
    }

    #[tokio::test]
    async fn resolving_the_last_gate_serves_a_queued_reviewer_without_a_user_nudge() {
        for two_gates in [false, true] {
            let (deps, storage, mut seats, activity) =
                ring_with_activity(&[("a", "active"), ("b", "active")]).await;
            let (a, b) = (seats[0].id, seats[1].id);
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "first task").await;
            send(&tx, user_message()).await;
            assert_eq!(seats[0].expect(1).await, vec!["first task"]);
            send(&tx, gate_opened("push")).await;
            if two_gates { send(&tx, gate_opened("other")).await; }
            post(&storage, "system", None, "publish waiting for review").await;
            send(&tx, SequencerCommand::Summon { participant_id: b }).await;
            activity.set_busy_slug("a", false);
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
            seats[1].quiet().await;
            if two_gates {
                send(&tx, gate_resolved("other")).await;
                seats[1].quiet().await;
            }
            send(&tx, gate_resolved("unknown")).await;
            seats[1].quiet().await;
            send(&tx, gate_resolved("push")).await;
            assert_eq!(seats[1].expect(2).await, vec!["first task", "publish waiting for review"]);
            assert!(activity.is_busy_slug("b"));
            send(&tx, gate_resolved("push")).await;
            seats[0].quiet().await;
            seats[1].quiet().await;
            drop(tx);
            assert!(exited(task).await);
        }
    }

    #[tokio::test]
    async fn an_answer_after_an_all_pass_halt_starts_a_fresh_lap() {
        for roster in [vec![("a", "active")], vec![("a", "active"), ("b", "active")]] {
            let (deps, storage, mut seats, activity) = ring_with_activity(&roster).await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "first task").await;
            send(&tx, user_message()).await;
            for (i, seat) in seats.iter_mut().enumerate() {
                assert_eq!(seat.expect(1).await, vec!["first task"]);
                activity.set_busy_slug(roster[i].0, false);
                send(&tx, SequencerCommand::TurnComplete {
                    participant_id: seat.id, epoch: i as u64 + 1, ending: TurnEnding::Passed,
                }).await;
            }
            for seat in &mut seats { seat.quiet().await; }
            assert_eq!(notices(&storage).await.len(), 1, "the actual all-pass lap yielded");
            post(&storage, "user", None, "new answer after the halt").await;
            send(&tx, answer_message()).await;
            let rows = seats[0].woken().await;
            assert!(rows.iter().any(|row| row == "new answer after the halt"));
            assert_eq!(notices(&storage).await.len(), 1, "old passes cannot halt the new answer");
            assert!(activity.is_busy_slug("a"));
            drop(tx);
            assert!(exited(task).await);
        }
    }

    #[tokio::test]
    async fn a_tray_answer_waits_for_the_live_solo_turn_even_if_busy_was_cleared() {
        assert_answer_waits_for_live_turn(&[("a", "active")]).await;
    }

    #[tokio::test]
    async fn a_tray_answer_waits_for_the_live_pair_turn_even_if_busy_was_cleared() {
        assert_answer_waits_for_live_turn(&[("a", "active"), ("b", "active")]).await;
    }

    async fn assert_answer_waits_for_live_turn(roster: &[(&str, &str)]) {
        let (deps, storage, mut seats, activity) = ring_with_activity(roster).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "first task").await;
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["first task"]);
        // The actual 17:23 precondition: a phantom completion had cleared the
        // UI's flag, but the ring still owned a live generation.
        activity.set_busy_slug("a", false);
        post(&storage, "user", None, "the tray answer").await;
        send(&tx, answer_message()).await;
        for seat in &mut seats { seat.quiet().await; }
        if seats.len() == 1 {
            // This is an ordinary working turn, not an interrupted one. The
            // three-second wind-down timer must not release its answer early.
            tokio::time::sleep(HALT_WIND_DOWN_GRACE + std::time::Duration::from_millis(30)).await;
            seats[0].quiet().await;
        }
        let holder: Option<i64> = sqlx::query_scalar(
            "SELECT current_turn_participant_id FROM sessions WHERE id = 's1'",
        ).fetch_one(storage.pool()).await.unwrap();
        assert_eq!(holder, Some(a), "an answer cannot replace or halt the live holder");
        assert!(notices(&storage).await.is_empty(), "no pass occurred");

        post(&storage, "participant", Some("a"), "first turn finished").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        if seats.len() == 1 {
            assert_eq!(seats[0].expect(1).await, vec!["the tray answer"]);
        } else {
            assert_eq!(seats[1].expect(3).await, vec!["first task", "the tray answer", "first turn finished"]);
            seats[0].quiet().await;
        }
        assert!(notices(&storage).await.is_empty(), "a fresh user cycle is not an all-pass lap");
        drop(tx);
        assert!(exited(task).await);
    }

    // ---- Feedback #133: a held release meets the persisted halt slot ----

    /// A solo ring wired to a bridge whose awaiting flag the test can read.
    async fn ring_awaiting(roster: &[(&str, &str)]) -> (SequencerDeps, Storage, Vec<Seat>, Arc<std::sync::atomic::AtomicBool>) {
        let (mut deps, storage, seats) = ring(roster).await;
        let bridge = SignalingBridge::new();
        deps.bridge = Some(Arc::clone(&bridge));
        let awaiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting)).await;
        (deps, storage, seats, awaiting)
    }

    /// The #133 sequence: the asker's answer lands mid-turn and is held for
    /// the completion; not having read it, the asker halts. The answer's own
    /// release cleared the slot before that halt existed, so the replay meets
    /// it — declared by this answer's asker, it is cleared on exactly its id
    /// and declarer, the awaiting flag drops, and the answer is dealt. Before
    /// this the ring released while the slot stayed: gate releases suppressed
    /// and the session "awaiting" until someone typed.
    #[tokio::test]
    async fn a_held_answer_clears_the_halt_its_own_asker_declared_before_reading_it() {
        let (deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "decide something").await;
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["decide something"]);
        post(&storage, "user", None, "the pick").await;
        send(&tx, answer_for("a")).await;
        storage.declare_session_halt("s1", "a", "Waiting on the pick").await.unwrap();
        awaiting.store(true, std::sync::atomic::Ordering::Release);
        send(&tx, halt_by(a)).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[0].expect(1).await, vec!["the pick"], "the answer is dealt");
        assert!(storage.session_halt("s1").await.unwrap().is_none(), "the stale halt is cleared");
        assert!(!awaiting.load(std::sync::atomic::Ordering::Acquire), "the session no longer awaits the user");
        drop(tx);
        assert!(exited(task).await);
    }

    /// #239: a resume (an answer for nobody) kept for the holder's
    /// completion, then the holder's own halt. Whether the ring reads the
    /// resume while the turn still runs or only after the turn's pump cleared
    /// its busy mark, the halted session has no turn in flight — and neither
    /// has a participant no turn was dealt to since the start.
    #[tokio::test]
    async fn a_resume_kept_for_a_holder_that_halts_leaves_no_turn_in_flight() {
        for read_late in [false, true] {
            let (mut deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active"), ("b", "active")]).await;
            let a = seats[0].id;
            let activity = crate::core::ActivityTracker::new("s1", Arc::clone(&awaiting), SignalingBridge::new(), vec!["a".into(), "b".into()]);
            deps.activity = Some(Arc::clone(&activity));
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "go").await;
            send(&tx, user_message()).await;
            seats[0].expect(1).await;
            assert!(activity.turn_in_flight());
            let resume = SequencerCommand::UserMessage { mentions: vec![], restarts_rotation: false, answers_for: vec![] };
            if !read_late {
                send(&tx, resume).await;
                seats[0].quiet().await;
                assert!(activity.clear_busy_for_epoch("a", Some(1)), "the pump, at the turn's end");
            } else {
                assert!(activity.clear_busy_for_epoch("a", Some(1)), "the pump, at the turn's end");
                send(&tx, resume).await;
            }
            storage.declare_session_halt("s1", "a", "READY").await.unwrap();
            awaiting.store(true, std::sync::atomic::Ordering::Release);
            send(&tx, halt_by(a)).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
            seats[0].quiet().await;
            seats[1].quiet().await;
            assert!(!activity.turn_in_flight(), "read_late={read_late}: {:?}", activity.busy_turns());
            assert_eq!(activity.current(), crate::core::SessionActivity::AwaitingUser);
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// #210's order of events: a gate waits in the reviewer's queue (here its
    /// summons and a line stand for it), the holder parks a second one in the
    /// same turn and withdraws it. When its turn ends the reviewer is dealt,
    /// and the session reads as working before and after. The deal never
    /// looked at the awaiting flag; what #210 read as "nobody is dealt" is
    /// taken to be that flag, left set.
    #[tokio::test]
    async fn a_queued_gates_reviewer_is_dealt_after_the_holder_withdrew_another_gate() {
        let (mut deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let bridge = deps.bridge.clone().unwrap();
        bridge.set_storage(storage.clone()).await;
        let activity = crate::core::ActivityTracker::new("s1", awaiting, Arc::clone(&bridge), vec!["a".into(), "b".into()]);
        deps.activity = Some(Arc::clone(&activity));
        let (tx, rx) = mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx.clone()).await;
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        post(&storage, "system", None, "a gate waits for your read").await;
        bridge.summon_participant("s1", b).await;

        let parked = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            let ctx = crate::signaling::ApprovalContext {
                kind: crate::policy::ViolationKind::PushGate,
                action: "git push".into(),
                detail: None,
                command: None,
            };
            async move {
                let options = vec!["Approve".into(), "Reject".into()];
                bridge.request_approval("s1".into(), "a".into(), "Allow the push?".into(), options, ctx).await
            }
        });
        let gate = tokio::time::timeout(DEADLINE, async {
            loop {
                if let Some(id) = storage.pending_gate_ids("s1").await.unwrap().into_iter().next() {
                    if activity.current() == crate::core::SessionActivity::AwaitingUser {
                        return id;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the gate parks");
        assert!(bridge.withdraw_question(&gate, Some("a")).await);
        assert!(parked.await.unwrap().is_err(), "the withdrawn gate has no answer");
        assert_eq!(activity.current(), crate::core::SessionActivity::Busy, "the holder still works");

        activity.clear_busy_for_epoch("a", Some(1));
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[1].expect(2).await, vec!["go", "a gate waits for your read"]);
        assert_eq!(activity.current(), crate::core::SessionActivity::Busy, "the reviewer works");
        drop(tx);
        bridge.unregister_session("s1").await;
        assert!(exited(task).await);
    }

    /// Asker A, holder B: A's answer is held while B works, then B halts on
    /// its own account. An answer to A is not B's release: B's halt stands,
    /// nothing is dealt, and the user's next message deals both.
    #[tokio::test]
    async fn an_answer_to_one_participant_leaves_anothers_later_halt_standing() {
        let (deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        post(&storage, "participant", Some("a"), "asked the user").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        seats[1].expect(2).await;
        post(&storage, "user", None, "a's pick").await;
        send(&tx, answer_for("a")).await;
        storage.declare_session_halt("s1", "b", "need the user's call").await.unwrap();
        awaiting.store(true, std::sync::atomic::Ordering::Release);
        send(&tx, halt_by(b)).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE }).await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert_eq!(storage.session_halt("s1").await.unwrap().map(|(by, ..)| by).as_deref(), Some("b"), "b's halt stands");
        assert!(awaiting.load(std::sync::atomic::Ordering::Acquire));
        // The user speaks: AppState clears the slot first, then releases.
        storage.clear_session_halt("s1").await.unwrap();
        post(&storage, "user", None, "carry on").await;
        send(&tx, user_message()).await;
        let dealt = seats[0].expect(2).await;
        assert!(dealt.contains(&"a's pick".to_string()) && dealt.contains(&"carry on".to_string()), "{dealt:?}");
        drop(tx);
        assert!(exited(task).await);
    }

    /// A halt the answer's asker did not declare — the host's — and one with
    /// no id (an older build's, so no exact pair to clear) both stand.
    #[tokio::test]
    async fn a_held_answer_stays_held_under_a_host_or_id_less_halt() {
        for (declared_by, legacy) in [("system", false), ("a", true)] {
            let (deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active")]).await;
            let a = seats[0].id;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "go").await;
            send(&tx, user_message()).await;
            seats[0].expect(1).await;
            post(&storage, "user", None, "the pick").await;
            send(&tx, answer_for("a")).await;
            storage.declare_session_halt("s1", declared_by, "a standing halt").await.unwrap();
            if legacy {
                sqlx::query("UPDATE sessions SET halt_id = NULL WHERE id = 's1'").execute(storage.pool()).await.unwrap();
            }
            awaiting.store(true, std::sync::atomic::Ordering::Release);
            send(&tx, halt_by(a)).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
            seats[0].quiet().await;
            assert!(storage.session_halt("s1").await.unwrap().is_some(), "{declared_by}/legacy={legacy}: the halt stands");
            assert!(awaiting.load(std::sync::atomic::Ordering::Acquire));
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// The race the exact clear exists for: a newer declaration lands between
    /// the replay's read of the slot and its conditional clear. The clear
    /// finds another id and does nothing; the release stays held under the
    /// newer halt and the awaiting flag is not touched.
    #[tokio::test]
    async fn a_replacement_halt_between_the_read_and_the_clear_stands() {
        let (deps, storage, mut seats, awaiting) = ring_awaiting(&[("a", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        post(&storage, "user", None, "the pick").await;
        send(&tx, answer_for("a")).await;
        storage.declare_session_halt("s1", "a", "Waiting on the pick").await.unwrap();
        awaiting.store(true, std::sync::atomic::Ordering::Release);
        let racing = storage.clone();
        replay_hook::set(Some(Arc::new(move || {
            let racing = racing.clone();
            Box::pin(async move {
                racing.declare_session_halt("s1", "a", "a newer wait").await.unwrap();
            })
        })));
        send(&tx, halt_by(a)).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        seats[0].quiet().await;
        replay_hook::set(None);
        assert_eq!(storage.session_halt("s1").await.unwrap().map(|(_, reason, _)| reason).as_deref(), Some("a newer wait"));
        assert!(awaiting.load(std::sync::atomic::Ordering::Acquire), "a replacement that won the race keeps the session awaiting");
        drop(tx);
        assert!(exited(task).await);
    }

    /// A typed message after the halt — its own arrival cleared the slot —
    /// replays as before: nothing stands, the stash is dealt.
    #[tokio::test]
    async fn a_typed_message_after_the_halt_still_replays_as_before() {
        let (deps, storage, mut seats, _awaiting) = ring_awaiting(&[("a", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        storage.declare_session_halt("s1", "a", "your call").await.unwrap();
        send(&tx, halt_by(a)).await;
        storage.clear_session_halt("s1").await.unwrap();
        post(&storage, "user", None, "steer").await;
        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        assert_eq!(seats[0].expect(1).await, vec!["steer"]);
        drop(tx);
        assert!(exited(task).await);
    }

    /// The wind-down timer replays through the same check: typed input held
    /// in the stash does not release a halt declared after it, even when the
    /// halted holder's completion never comes.
    #[tokio::test]
    async fn the_wind_down_timer_leaves_a_later_halt_standing() {
        let (deps, storage, mut seats, _awaiting) = ring_awaiting(&[("a", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        storage.declare_session_halt("s1", "a", "first wait").await.unwrap();
        send(&tx, halt_by(a)).await;
        storage.clear_session_halt("s1").await.unwrap();
        post(&storage, "user", None, "steer").await;
        send(&tx, user_message()).await;
        storage.declare_session_halt("s1", "a", "a later wait").await.unwrap();
        tokio::time::sleep(HALT_WIND_DOWN_GRACE + Duration::from_millis(500)).await;
        seats[0].quiet().await;
        assert_eq!(storage.session_halt("s1").await.unwrap().map(|(_, reason, _)| reason).as_deref(), Some("a later wait"));
        drop(tx);
        assert!(exited(task).await);
    }

    /// An answer held during boot meets the slot at `BootEnded` too: its own
    /// asker's halt (declared while orienting) is cleared and the answer
    /// dealt; another participant's halt holds it — and the refusal LATCHES
    /// the ring (EYES `5c873f13`): the halt is persisted, but its
    /// `HaltDeclared` has not reached the ring yet, so a summons arriving
    /// next must not deal under it. The user's next release still resumes.
    #[tokio::test]
    async fn a_boot_held_answer_meets_the_halt_slot_at_boot_end() {
        for (declared_by, dealt) in [("a", true), ("b", false)] {
            let (deps, storage, mut seats, _events) = booting_ring(&[("a", "active"), ("b", "active")]).await;
            let a = seats[0].id;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            post(&storage, "user", None, "the pick").await;
            send(&tx, answer_for("a")).await;
            storage.declare_session_halt("s1", declared_by, "waiting").await.unwrap();
            send(&tx, SequencerCommand::BootEnded).await;
            if dealt {
                assert_eq!(seats[0].expect(1).await, vec!["the pick"], "{declared_by}");
                assert!(storage.session_halt("s1").await.unwrap().is_none());
            } else {
                seats[0].quiet().await;
                seats[1].quiet().await;
                assert!(storage.session_halt("s1").await.unwrap().is_some());
                // A deal trigger before the halt's own notification arrives.
                send(&tx, SequencerCommand::Summon { participant_id: a }).await;
                seats[0].quiet().await;
                seats[1].quiet().await;
                // The user speaks: AppState clears the slot, then releases.
                storage.clear_session_halt("s1").await.unwrap();
                post(&storage, "user", None, "go on").await;
                send(&tx, user_message()).await;
                let got = seats[0].expect(2).await;
                assert!(got.contains(&"the pick".to_string()) && got.contains(&"go on".to_string()), "{got:?}");
            }
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// A slot that cannot be read is not "no halt": the held release stays
    /// held and the ring latches (EYES `5c873f13`), so a summons deals
    /// nothing; the user's release resumes it.
    #[tokio::test]
    async fn an_unreadable_halt_slot_keeps_the_held_release_and_latches_the_ring() {
        let (deps, storage, mut seats, _awaiting) = ring_awaiting(&[("a", "active")]).await;
        let a = seats[0].id;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "go").await;
        send(&tx, user_message()).await;
        seats[0].expect(1).await;
        post(&storage, "user", None, "the pick").await;
        send(&tx, answer_for("a")).await;
        sqlx::query("ALTER TABLE sessions RENAME COLUMN halt_id TO halt_id_unreadable").execute(storage.pool()).await.unwrap();
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        seats[0].quiet().await;
        send(&tx, SequencerCommand::Summon { participant_id: a }).await;
        seats[0].quiet().await;
        sqlx::query("ALTER TABLE sessions RENAME COLUMN halt_id_unreadable TO halt_id").execute(storage.pool()).await.unwrap();
        post(&storage, "user", None, "go on").await;
        send(&tx, user_message()).await;
        let got = seats[0].expect(2).await;
        assert!(got.contains(&"the pick".to_string()) && got.contains(&"go on".to_string()), "{got:?}");
        drop(tx);
        assert!(exited(task).await);
    }

    /// Every replay of a held release goes through the one helper — the
    /// three `take_stashed_release` sites and the boot release alike — so a
    /// timer, a respawn or a boot end cannot skip the halt check.
    #[test]
    fn every_held_release_replays_through_the_halt_check() {
        let src = include_str!("sequencer.rs");
        let prod = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let takes: Vec<usize> = prod.match_indices("state.take_stashed_release()").map(|(i, _)| i).collect();
        assert_eq!(takes.len(), 3, "the timer, the completion and the respawn");
        for i in takes {
            let window = &prod[i..(i + 600).min(prod.len())];
            assert!(window.contains("replay_held_release(") && !window.contains("release_ring("), "{window}");
        }
        let boot = prod.find("state.boot_release.take()").expect("the boot release");
        let window = &prod[boot..boot + 400];
        assert!(window.contains("replay_held_release(") && !window.contains("release_ring("), "{window}");
    }

    #[tokio::test]
    async fn a_pause_release_with_a_held_completion_deals_once_in_a_solo_ring() {
        assert_pause_release_deals_once(&[("a", "active")]).await;
    }

    #[tokio::test]
    async fn a_pause_release_with_a_held_completion_deals_once_in_a_pair() {
        assert_pause_release_deals_once(&[("a", "active"), ("b", "active")]).await;
    }

    async fn assert_pause_release_deals_once(roster: &[(&str, &str)]) {
        use std::sync::atomic::{AtomicU64, Ordering};

        // s-fc4651c9: the held completion dealt the new user row, then the
        // release dealt again. Solo: an empty-read pass hid live work under a
        // halt. Pair: both participants received work at the same time.
        for ending in [SPOKE, TurnEnding::Passed, TurnEnding::Done] {
            let (mut deps, storage, mut seats, activity) = ring_with_activity(roster).await;
            let a = seats[0].id;
            let epoch = Arc::new(AtomicU64::new(0));
            deps.epochs.insert(a, Arc::clone(&epoch));
            post(&storage, "user", None, "first task").await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            assert_eq!(seats[0].expect(1).await, vec!["first task"]);
            assert_eq!(epoch.load(Ordering::Acquire), 1);

            let phase_epoch = storage.phase_epoch("s1").await.unwrap();
            storage.cast_phase_vote("s1", a, "plan", "fixture", phase_epoch).await.unwrap();
            send(&tx, SequencerCommand::Pause).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending }).await;
            post(&storage, "user", None, "resume with this task").await;
            send(&tx, user_message()).await;

            assert_eq!(seats[0].expect(1).await, vec!["resume with this task"]);
            for seat in seats.iter_mut().skip(1) {
                seat.quiet().await;
                assert_eq!(storage.cursor_for(seat.id).await.unwrap(), 0);
            }
            assert_eq!(epoch.load(Ordering::Acquire), 2, "one new deal after {ending:?}");
            assert!(activity.any_busy(), "the new turn is still working after {ending:?}");
            assert!(notices(&storage).await.is_empty(), "no false yield after {ending:?}");
            assert!(!storage.participant_by_id(a).await.unwrap().unwrap().done_vote);
            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM phase_votes WHERE participant_id = ? AND retracted_at IS NULL",
            )
            .bind(a)
            .fetch_one(storage.pool())
            .await
            .unwrap();
            assert_eq!(remaining, i64::from(ending != TurnEnding::Passed), "held pass still retracts its phase vote");
            drop(tx);
            assert!(exited(task).await);
        }
    }

    #[tokio::test]
    async fn a_pause_release_preserves_a_held_gate_and_the_users_mention() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "on_mention")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "first task").await;
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["first task"]);

        send(&tx, SequencerCommand::Pause).await;
        send(&tx, gate_opened("held-gate")).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        post(&storage, "user", None, "review this").await;
        send(&tx, summoning(&[b])).await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        assert_eq!(storage.cursor_for(b).await.unwrap(), 0, "the held gate still blocks delivery");

        send(&tx, gate_resolved("held-gate")).await;
        send(&tx, answer_message()).await;
        assert_eq!(seats[1].expect(2).await, vec!["first task", "review this"]);
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_user_message_releases_a_pause_and_wakes_the_ring() {
        // The steer. `AppState::resume_session` is a broadcast, so the Paused
        // bar's Resume button reaches this loop as a `UserMessage` and nothing
        // mints `Resume` at all — hold this command and the pause is
        // unreleasable by the only affordance the UI has. `state` and
        // `ActivityTracker::set_paused` both already say a user Send clears the
        // latch, and both role prompts promise the agents that the bridge halts
        // "until the next user message".
        //
        // The release is the full one: the ring resets to the front and the
        // front is WOKEN, not merely unblocked. Nothing here contradicts
        // inventory #19 — that is about waking the next participant off a TURN,
        // and this wake is the user's own.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // Paused mid-cycle with B holding, and a row written while stopped.
        send(&tx, SequencerCommand::Pause).await;
        post(&storage, "user", None, "u2").await;

        // The steer. It releases the latch AND does what a user message always
        // does: back to the front of the ring, carrying the row.
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["u2"],
            "the user's message released the pause and restarted the cycle at the front"
        );

        // And the release is durable rather than a single command slipping
        // through: the cycle runs on. Without the release this completion is
        // held and B is never woken.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[1].expect(1).await,
            vec!["u2"],
            "the cycle is running, not just one command deep past the latch"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_pause_replays_what_it_held_in_arrival_order() {
        // The held queue comes back in the order it went in, and the misordering
        // is UNSAFE rather than untidy.
        //
        // The park here names **B**, which is not the participant holding the
        // turn — so it records a block rather than ending a turn (rc3 D22).
        // Replayed FIRST, the completion behind it then steps the ring into that
        // block, and the cycle yields with B never woken: it is waiting on the
        // user, so there is nothing it could do with a turn. Replayed the other
        // way round the completion steps the ring onto B before anything knows B
        // is blocked, and B is handed a turn it cannot use.
        //
        // The pair used to be park-then-completion with the park naming the
        // HOLDER, which no longer distinguishes anything: under D22 both orders
        // end with the ring one step along and A recorded as blocked. Naming the
        // participant the ring is about to reach is what keeps the ordering
        // observable.
        //
        // Two held commands is the minimum that can be misordered, and this is
        // the only test here that holds two. Both order-destroying mutations of
        // `release_held` — a pure reversal, and pop/push swapped — are invisible
        // to every other test in this file.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );

        // Unread by B throughout, so its silence is the halt rather than a ring
        // step that found nothing to hand over.
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence has to be the replayed halt, not an empty backlog"
        );

        // Stopped, then two commands caught by the pause: the park FIRST, the
        // completion behind it.
        send(&tx, SequencerCommand::Pause).await;
        send(&tx, halt_by(b)).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        send(&tx, SequencerCommand::Resume).await;
        // With the control channel still OPEN.
        seats[1].quiet().await;
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            0,
            "the park was replayed FIRST, so the ring stepped into a participant \
             already known to be waiting on the user, and woke nobody"
        );

        // And the replay really happened — the park took effect rather than
        // everything being dropped. Without this the silence above would also be
        // what a resume that discarded its queue looks like: the cycle is halted,
        // and it is the user's message that restarts it. The row is posted first
        // because A's cursor is already past `go`, so the restart would otherwise
        // be a silent step.
        post(&storage, "user", None, "u2").await;
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["u2"],
            "the halt the pause held was applied, and the user's message released it"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_pause_behind_a_user_message_still_holds_the_cycle() {
        // The release fires where the message is READ, not where it is
        // dispatched — the same rule the drain's pause deferral follows. A user
        // message that reached the loop, released a pause and was re-queued
        // behind the commands that pause had held is dispatched LATER, and by
        // then a second Stop may have arrived. Letting it release again would
        // silently cancel that Stop: the user's last action was to stop the
        // session and the session would be running.
        //
        // Wire order here is Pause, TurnComplete, UserMessage, Pause. Nothing is
        // awaited between the four, so on the current-thread test runtime they
        // are all on the channel before the loop is polled — the first three set
        // up the re-queue, and the fourth arrives while the replayed completion's
        // own delivery is running, which is where the drain reads it.
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        for i in 0..UNREAD_BATCH_LIMIT as usize + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        let drained = seats[0].expect(UNREAD_BATCH_LIMIT as usize + 1).await;
        assert_eq!(drained.first().map(String::as_str), Some("row 0"));

        // A row for the re-dispatched user message to wake the front WITH, so a
        // release that wrongly fired twice is a wire rather than a silent step.
        post(&storage, "user", None, "u2").await;
        send(&tx, SequencerCommand::Pause).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        send(&tx, user_message()).await;
        send(&tx, SequencerCommand::Pause).await;

        // A is the front of the ring, so a second release would reset to A and
        // hand it `u2`. It must not: the last thing the user did was stop.
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the second pause, not an empty backlog"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_replay_is_dispatched_ahead_of_what_the_drain_had_already_deferred() {
        // `release_held` splices the held queue AHEAD of whatever is already
        // deferred, and this is the one arrangement where the two operand orders
        // differ. They agree whenever `deferred` is empty, which is every
        // ordinary state: `held` is non-empty only while paused, the loop drains
        // `deferred` completely before it calls `recv` again, and a drain only
        // ever runs unpaused.
        //
        // So the exception needs a drain to set commands aside and THEN stop on
        // a pause, with a `Resume` among the ones it set aside. Wire order is
        // `X, Resume, Y, Pause`, which the drain turns into
        // `[Pause, X, Resume, Y]` — the pause goes to the FRONT, everything else
        // to the back. The pause latches, `X` is held, and the resume then
        // releases with `held = [X]` and `deferred = [Y]`. `X` was read before
        // `Y`, so `X` must be dispatched first; spliced behind, the two swap.
        //
        // **`X` and `Y` are two completions naming the same live turn, differing
        // only in `done`, and that pair is what makes the swap observable.** The
        // module doc called this untestable for a while, having enumerated the
        // commands a drain merely sets aside — a completion, a join, a `Resume`
        // — and then looked for a pair of DIFFERENT ones. The pair that works is
        // a completion twice over. Both are live, so whichever is dispatched
        // first decides the cycle and the other names a turn that no longer
        // exists:
        //
        // - `X` (`done: true`) completes the tally B voted into at epoch 2, so
        //   the cycle halts and B is never woken;
        // - `Y` (`done: false`) clears that tally and steps the ring, handing B
        //   a turn.
        //
        // Spliced behind, this seat wakes with "row 0".
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "delivery is live in this run"
        );
        // `done: false`, so the step to B leaves the tally empty and B's vote
        // below is the only one standing. That is what leaves `X` one vote short
        // of consensus and `Y` one clear away from it.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(1).await, vec!["go"], "epoch 2, B holds");

        // A backlog for A's epoch-3 turn to drain. Without one the drain returns
        // on an empty page BEFORE its select ever runs, the four commands are
        // then handled in plain arrival order with `deferred` empty throughout,
        // and both splices agree — the state this test exists for is unbuilt.
        for i in 0..UNREAD_BATCH_LIMIT as usize + 1 {
            post(&storage, "user", None, &format!("row {i}")).await;
        }
        assert!(
            !storage.unread_for_participant(b).await.unwrap().rows.is_empty(),
            "the silence below has to be the halt, not an empty backlog"
        );

        // Nothing awaited between the five, so on the current-thread test runtime
        // they are all on the channel before the loop is polled: B's completion
        // steps the ring to A at epoch 3, and A's drain meets the other four at
        // its first row, where the biased select reads them in wire order.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: DONE },
        )
        .await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: DONE },
        )
        .await; // X
        send(&tx, SequencerCommand::Resume).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE },
        )
        .await; // Y
        send(&tx, SequencerCommand::Pause).await;

        // With the control channel still OPEN, as everywhere else here.
        seats[1].quiet().await;
        assert!(
            storage.all_active_voted_done("s1").await.unwrap(),
            "X was dispatched first: it completed the tally B voted into, and Y — \
             read after it — was discarded rather than clearing it"
        );
        assert_eq!(
            storage.cursor_for(b).await.unwrap(),
            1,
            "B was handed no turn, so its cursor sits where epoch 2 left it"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn every_command_is_consumed_and_the_loop_comes_back_for_more() {
        // "No-op" has to mean the loop CONSUMED the command and looped, not
        // that the first one ended the task or panicked an arm nobody wrote.
        // Buffered sends are drained before `recv()` reports the close, so
        // reaching the exit is proof all six were handled.
        let (deps, _storage, seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let (joined_input, _joined_seat) = late_stdin(a);
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        for cmd in [
            SequencerCommand::TurnComplete { participant_id: a, epoch: 0, ending: SPOKE },
            user_message(),
            SequencerCommand::ParticipantJoined { participant_id: a, input: joined_input },
            parked_by_nobody(),
            SequencerCommand::Pause,
            SequencerCommand::Resume,
        ] {
            send(&tx, cmd).await;
        }
        drop(tx);
        assert!(
            exited(task).await,
            "a command must not end the loop, and must not panic an arm"
        );
    }

    /// Router inventory **#2**, reframed for the ring. One participant saying
    /// the same thing round after round is the repetition the convergence
    /// breaker existed to stop; the cross-agent echo the original test used is
    /// impossible here, because exactly one participant holds the turn.
    ///
    /// A one-participant ring is what isolates it: the ring comes straight back
    /// to A, so three of A's turns are three commands rather than six. A never
    /// reads its own rows — `channel_page` excludes them — so each wake is
    /// driven by a host row posted alongside, which is also what makes the
    /// silence at the end mean something.
    #[tokio::test]
    async fn a_participant_repeating_itself_across_rounds_is_flagged() {
        const SAME: &str = "still waiting on the parser fix before i can continue";

        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // Round one is a BASELINE, not a score — there is nothing to be similar
        // to yet. Collapse `SpinState::last`'s `None` arm into an empty set and
        // this stops being true: `jaccard_from_sets` scores two empty sets as
        // 1.0, so a first turn of pure punctuation would trip against nothing.
        post(&storage, "participant", Some("a"), SAME).await;
        post(&storage, "system", None, "tick one").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[0].expect(1).await, vec!["tick one"], "epoch 2, A holds again");

        // One repeat is a streak of ONE — under `SPIN_BREAK_STREAK`, so the ring
        // keeps moving. This is the half that stops the detector firing on a
        // participant that merely restated itself once.
        post(&storage, "participant", Some("a"), SAME).await;
        post(&storage, "system", None, "tick two").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 2, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[0].expect(1).await, vec!["tick two"], "one repeat is not yet a spin");

        // The third identical turn takes the streak to two and halts the cycle.
        post(&storage, "participant", Some("a"), SAME).await;
        post(&storage, "system", None, "tick three").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the halt, not an empty backlog"
        );

        // The halt is a yield. A user message releases it AND clears the streak;
        // without the clear, the first turn of the new cycle would be judged
        // against prose from before the user spoke and halt on its own step.
        post(&storage, "user", None, "try a different angle").await;
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(2).await,
            vec!["tick three", "try a different angle"],
            "the release wakes A with everything past its cursor"
        );

        // The same text a fourth time. With the streak cleared this is a
        // baseline again, so the ring steps instead of halting — which is what
        // proves the clear happened, rather than the detector going quiet.
        post(&storage, "participant", Some("a"), SAME).await;
        post(&storage, "system", None, "tick four").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 5, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["tick four"],
            "a user message cleared the streak, so this repeat starts a new count"
        );

        drop(tx);
        assert!(exited(task).await, "the loop outlives a spin halt");
    }
    /// **A deadlocked vote is named when the cap fires — D36's escape valve.**
    ///
    /// It lives on the ROUND CAP and not on the all-pass yield, and the reason
    /// is a feature interaction I got wrong first and measured second: an
    /// all-pass lap means everyone passed, a pass RETRACTS the passer's phase
    /// vote, so by the time that branch runs there is nothing left to report —
    /// a version of this test pointed there found zero votes remaining.
    ///
    /// The reachable deadlock is the PRODUCTIVE one: participants keep posting
    /// findings, nobody converges, the votes stand, and the laps burn to the
    /// cap. That is what this pins.
    ///
    /// It does NOT force the advance. D36 is explicit that the gate stays
    /// blocking and never times out — a cap that advanced on its own would
    /// convert a blocking review into an advisory one at lap N, the option the
    /// user rejected.
    #[tokio::test]
    async fn the_round_cap_names_a_stuck_phase_vote() {
        let (mut deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(1)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        // The halt SLOT is bridge-gated; `capped_ring` wires none, and the
        // neighbouring cap test asserts the notice row instead. This one is
        // about the recap, so it needs the bridge.
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));

        // A voted to advance; B never did, and both keep SPEAKING — nothing
        // retracts, so the tally stands while the laps burn.
        //
        // Cast against the LIVE fingerprint, not a literal: `open_phase_vote`
        // filters on the current one, so a made-up value would be an orphaned
        // vote and correctly invisible. (It was `"fp1"` and this test failed the
        // moment that filter landed — the fixture was unrealistic, not the fix.)
        let fp = storage.phase_artifact_fingerprint("s1").await.unwrap();
        storage.cast_phase_vote("s1", a, "Plan", &fp, 0).await.unwrap();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A -> B is mid-lap; the wrap on B's completion is the cap of 1.
        let _ = lap_step(&storage, &tx, &mut seats[1], a, 1, "still arguing").await;
        post(&storage, "user", None, "and again").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;

        let halt = storage
            .session_halt("s1")
            .await
            .unwrap()
            .expect("the round cap must fill the halt slot");
        assert!(
            halt.1.contains("stuck at 1 of 2"),
            "the cap must name the deadlock rather than report a runaway: {}",
            halt.1
        );
        assert!(
            !halt.1.contains("running away"),
            "the generic cap recap describes a different problem: {}",
            halt.1
        );
        assert!(!halt_is_at_rest(&halt.0, &halt.1), "a stuck vote asks the user to break the tie");
        assert!(halt_is_at_rest("system", &round_cap_halt(50)) && halt_is_at_rest("system", CONSENSUS_HALT));
        assert!(!halt_is_at_rest("driver", ALL_PASS_HALT), "a participant's own halt is its own, whatever it says");
        assert!(!halt_is_at_rest("system", WORK_RESUMED_IDLE_NOTICE));

        drop(tx);
        let _ = exited(task).await;
    }




    /// **An all-pass yield leaves nobody busy and the input open.** The
    /// s-f6a441ff complaint, verbatim: "all agents passed, but input is still
    /// locked (I had to press Pause/Stop)". Whatever else held that lock (a
    /// self-woken background continuation is the prime suspect — carried_epoch
    /// 0, no turn-opened line), the RING's own contract is pinned here: a lap
    /// of passes yields with every ring-set flag clear, the tracker derives
    /// Idle, and the box opens.
    #[tokio::test]
    async fn an_all_pass_yield_leaves_the_input_open() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let act = tracker(&["a", "b"]).await;
        deps.activity = Some(Arc::clone(&act));
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A passes: the pass posts its row (as pass_turn does) and the pump
        // clears A's flag at turn end — both simulated faithfully.
        post(&storage, "participant", Some("a"), "(passed — nothing to add this round)").await;
        act.set_busy_slug("a", false);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: a,
                epoch: 1,
                ending: crate::core::sequencer::TurnEnding::Passed,
            },
        )
        .await;
        let _ = seats[1].expect(2).await;
        assert!(act.is_busy_slug("b"), "the ring dealt B its turn");

        // B passes too — a full lap of passes: the cycle yields.
        post(&storage, "participant", Some("b"), "(passed — nothing to add this round)").await;
        act.set_busy_slug("b", false);
        send(
            &tx,
            SequencerCommand::TurnComplete {
                participant_id: b,
                epoch: 2,
                ending: crate::core::sequencer::TurnEnding::Passed,
            },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;

        assert!(
            !act.is_busy_slug("a") && !act.is_busy_slug("b"),
            "a yielded ring marks nobody working (a={}, b={})",
            act.is_busy_slug("a"),
            act.is_busy_slug("b")
        );
        assert_eq!(
            act.current(),
            crate::core::activity::SessionActivity::Idle,
            "the yield is when the user gets the floor — the input must open"
        );
        // And the yield said so on screen (D27's notice row).
        let notices: Vec<String> = storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.content.contains("Every participant passed"))
            .map(|m| m.content)
            .collect();
        assert_eq!(notices.len(), 1, "one all-passed notice: {notices:?}");
        // Every stop is a HALT (2026-08-15): the yield fills the session's
        // halt slot so even the laziest stop wears the banner.
        let halt = storage.session_halt("s1").await.unwrap();
        assert!(
            halt.as_ref()
                .is_some_and(|(by, reason, _)| by == "system"
                    && reason.contains("Every participant passed")),
            "the yield fills the halt slot: {halt:?}"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// Pull the next `StagedDeliveryDue` off a bridge subscription, skipping
    /// unrelated traffic, or `None` after a short deadline.
    async fn next_due(
        rx: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>,
    ) -> Option<String> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(crate::signaling::SignalingEvent::StagedDeliveryDue { session_id, .. })) => {
                    return Some(session_id)
                }
                Ok(Ok(_)) => continue,
                _ => return None,
            }
        }
    }

    /// **The Stage toggle's core promise: a staged response lands at a turn
    /// boundary, never mid-turn.** The holder's turn runs to completion
    /// untouched; the boundary then PARKS instead of dealing and hands
    /// delivery to the app, whose ordinary user message deals to the front.
    #[tokio::test]
    async fn a_staged_response_delivers_at_the_boundary_not_mid_turn() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // The user stages while A holds the turn: flag only — nothing fires,
        // A's turn is untouched.
        send(&tx, SequencerCommand::MessageStaged).await;
        assert!(
            next_due_quick(&mut events).await.is_none(),
            "staging mid-turn must not deliver mid-turn"
        );

        // A completes: the boundary. The ring parks (B is dealt NOTHING) and
        // hands delivery to the app layer.
        post(&storage, "participant", Some("a"), "a spoke").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the boundary hands delivery to the app"
        );
        seats[1].quiet().await;

        // The delivery arrives as an ordinary user message and deals front.
        // A's own "a spoke" row is not in its backlog, so the batch is
        // exactly the staged text.
        post(&storage, "user", None, "the staged text").await;
        send(&tx, user_message()).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["the staged text"],
            "the staged send lands like a typed one"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    /// A short-deadline variant for asserting ABSENCE without stalling tests.
    async fn next_due_quick(
        rx: &mut tokio::sync::broadcast::Receiver<crate::signaling::SignalingEvent>,
    ) -> Option<String> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(150);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(crate::signaling::SignalingEvent::StagedDeliveryDue { session_id, .. })) => {
                    return Some(session_id)
                }
                Ok(Ok(_)) => continue,
                _ => return None,
            }
        }
    }

    /// Staging with no turn in flight has no boundary to wait for — it
    /// delivers immediately, exactly like the Send an open box offers.
    #[tokio::test]
    async fn staging_while_the_ring_is_stopped_delivers_immediately() {
        let (mut deps, storage, _seats) = ring(&[("a", "active")]).await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, SequencerCommand::MessageStaged).await;
        assert_eq!(next_due(&mut events).await.as_deref(), Some("s1"));
        drop(tx);
        assert!(exited(task).await);
    }

    /// Round 12: a SPIN halt with a stage pending delivers the stage. The
    /// spin arm is the `if` and the staged boundary the `else if` of one
    /// chain, so a participant that tripped the detector while the user had a
    /// message staged left `staged_pending` set and the message stranded
    /// until the user typed again — while the composer read "Staged". The
    /// staged send is the user's message, which is also what breaks the spin.
    #[tokio::test]
    async fn a_spin_halt_with_a_stage_pending_delivers_the_stage() {
        const SAME: &str = "still waiting on the parser fix before i can continue";
        let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        for (epoch, tick) in [(1u64, "tick one"), (2, "tick two")] {
            post(&storage, "participant", Some("a"), SAME).await;
            post(&storage, "system", None, tick).await;
            send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch, ending: SPOKE })
                .await;
            assert_eq!(seats[0].expect(1).await, vec![tick]);
        }
        // The user stages while A holds its third turn; A repeats a third time
        // — the streak reaches two and the spin arm halts the cycle.
        send(&tx, SequencerCommand::MessageStaged).await;
        assert!(next_due_quick(&mut events).await.is_none(), "mid-turn: nothing fires");
        post(&storage, "participant", Some("a"), SAME).await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 3, ending: SPOKE })
            .await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the spin halt hands the staged message to the app instead of stranding it"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// Un-toggling Stage clears the flag: the boundary deals normally and
    /// nothing ever delivers.
    #[tokio::test]
    async fn an_unstaged_message_never_delivers() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, SequencerCommand::MessageUnstaged).await;

        post(&storage, "participant", Some("a"), "a spoke").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        // The boundary deals B normally — no park, no delivery.
        let got = seats[1].expect(2).await;
        assert!(got.contains(&"a spoke".to_string()));
        assert!(
            next_due_quick(&mut events).await.is_none(),
            "an unstaged message must never deliver"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// A halt declared with a stage pending: the staged response IS the
    /// user's next message, so it delivers as the release.
    #[tokio::test]
    async fn a_staged_response_delivers_as_the_halt_release() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        let mut events = bridge.subscribe();
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, SequencerCommand::MessageStaged).await;
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(a) }).await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some("s1"),
            "the staged response delivers as the halt's release"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A release that lands while the halted holder is still finishing waits
    /// for its completion** (round 10, B1). The live shape: HANDS declares a
    /// halt (its turn ends ring-side at once), the user's staged answer is
    /// delivered as the release ~20 ms later, and HANDS's process is still
    /// inside the halted turn — the halt tool's result and the D35 interrupt on
    /// it are still in flight. Dealing at once writes the answer onto that
    /// process, which folds it into the OLD turn (measured: a message queued
    /// mid-turn is answered under the same `result`), so the answer's
    /// completion carries the old epoch, is discarded, and the ring waits on
    /// an epoch nothing produces until the idle nudge — five live traces
    /// (`s-766f4ab9` ×3, `s-d931f81b`, `s-dbc0e856`, ~95 s each). Held until
    /// the completion — live or discarded — arrives, the deal lands on an idle
    /// process and its answer opens the NEW epoch.
    #[tokio::test]
    async fn a_release_during_the_halted_holders_wind_down_waits_for_its_completion() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A declares the halt: its turn ends ring-side; its process is still
        // finishing (no completion yet).
        send(&tx, halt_by(a)).await;
        // The user's answer arrives in that window — the release.
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        // Nobody is dealt: A is winding down and the release is held.
        seats[0].quiet().await;
        seats[1].quiet().await;

        // A's completion for the halted turn (epoch 1 — stale, since the halt
        // moved the epoch) lands: discarded as a completion, but it is the
        // signal that A's process is idle — the held release is dealt NOW, to
        // A, at the front.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["the answer"],
            "the release is dealt once the halted holder has actually finished"
        );
        seats[1].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// The bounded wait: a halted holder whose completion never comes (and whose
    /// process never dies) must not hold the user's answer forever — past
    /// `HALT_WIND_DOWN_GRACE` the release is dealt regardless, and the wait is
    /// logged. Slow by construction (it waits the grace out); kept because a
    /// wedge here is the failure the round-10 fix must not trade the old one for.
    #[tokio::test]
    async fn a_held_release_is_dealt_after_the_grace_if_no_completion_comes() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;
        // No completion, no respawn. The grace elapses; the release is dealt.
        let m = tokio::time::timeout(HALT_WIND_DOWN_GRACE + Duration::from_secs(2), seats[0].rx.recv())
            .await
            .expect("the held release must be dealt once the grace has elapsed")
            .expect("the sequencer dropped A's stdin");
        assert_eq!(rows_of(m.message.content), vec!["the answer"]);
        drop(tx);
        assert!(exited(task).await);
    }

    /// **A pause during the wind-down keeps the held release** (EYES, finding
    /// fd8cf6f3 on the first cut). The grace clock does not run under a pause:
    /// the expiry arm runs `release_ring` outside the read-loop pause gate, and
    /// while `advance_turn`'s pause backstop would refuse the deal, the stash
    /// would already be consumed — nothing dealt, nothing held, and Resume
    /// draining an empty queue is the B1 symptom by another route (trigger: the
    /// user pauses within the 3 s grace after answering). Pinned by waiting the
    /// grace out UNDER a pause and asserting the release still deals when the
    /// pause lifts and the completion lands.
    #[tokio::test]
    async fn a_pause_during_the_wind_down_keeps_the_held_release() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;
        // The user pauses inside the grace, and the grace elapses under the
        // pause: nothing may be dealt, and — the finding — nothing may be
        // consumed either.
        send(&tx, SequencerCommand::Pause).await;
        tokio::time::sleep(HALT_WIND_DOWN_GRACE + Duration::from_millis(500)).await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        // Resume, then the halted turn's completion: the release is still
        // held, and it deals now.
        send(&tx, SequencerCommand::Resume).await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["the answer"],
            "the release survived the pause and the grace, and dealt on the completion"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The grace clock reads the tracker's pause latch too** (round 11,
    /// additive to c2d52b5). `advance_turn`'s pause backstop reads
    /// `ActivityTracker::is_paused` because `notify_ring_pause` is a droppable
    /// `try_send` and `cancel_session_turn` sets the latch BEFORE it notifies;
    /// the grace guard read only the ring's own `paused` flag, so under a
    /// dropped (or not-yet-arrived) Pause the expiry arm consumed the stash,
    /// `release_ring` → `advance_turn` refused the deal on the latch, and
    /// Resume drained an empty queue — fd8cf6f3 through the one path the
    /// backstop exists for. Pinned by latching the tracker with NO Pause
    /// command, waiting the grace out, and asserting the release still deals
    /// once the latch lifts and the completion lands.
    #[tokio::test]
    async fn a_dropped_pause_still_keeps_the_held_release_past_the_grace() {
        let (deps, storage, mut seats, activity) =
            ring_with_activity(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;
        // The pause reached the tracker and never the ring: no Pause command.
        activity.set_paused(true);
        tokio::time::sleep(HALT_WIND_DOWN_GRACE + Duration::from_millis(500)).await;
        seats[0].quiet().await;
        seats[1].quiet().await;
        // The latch lifts (a steer would clear it the same way), then the
        // halted turn's completion: the release must still be held, and deal.
        activity.set_paused(false);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["the answer"],
            "the release survived a pause the ring never heard about"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The grace is measured from the STASH, not from whenever the loop last
    /// went to sleep** (EYES, e4daf94f on the first cut of round 11). Arming the
    /// deadline on every iteration armed it at the top of an unbounded read —
    /// the read that blocks for as long as the session is idle — so a release
    /// that arrived minutes later met a deadline that had expired long ago and
    /// was dealt on the spot, before the halted holder's completion: the
    /// round-10 fold-in restored. Every other test here sends its commands
    /// milliseconds apart, so none could see it. Pinned by idling past the
    /// grace BEFORE the release, then asserting it is held until the
    /// completion.
    #[tokio::test]
    async fn a_release_after_a_long_idle_is_still_held_for_the_completion() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        // The session idles past the grace with nothing held: the loop sits in
        // an unbounded read the whole time.
        tokio::time::sleep(HALT_WIND_DOWN_GRACE + Duration::from_millis(500)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        // Held — NOT dealt on the spot by a deadline armed before the idle.
        seats[0].quiet().await;
        seats[1].quiet().await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["the answer"],
            "the release waited for the completion, grace measured from the stash"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The grace is a deadline, not an idle timeout** (round 11). The wait
    /// was rebuilt around `rx.recv()` on every loop iteration, so every command
    /// that arrived during the window — a gate resolve, another participant's
    /// completion, a join — re-armed the full 3 s while the stash stayed held;
    /// the comment claimed it "bounds the wedge", and a chatty session could
    /// hold the user's answer for as long as the chatter lasted. Pinned by
    /// keeping a harmless command arriving every second and asserting the
    /// release still deals within the grace of the STASH, not of the last
    /// command.
    #[tokio::test]
    async fn chatter_during_the_wind_down_does_not_extend_the_grace() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        let stashed_at = tokio::time::Instant::now();
        // Chatter: a resolve for a gate this ring never saw open is a no-op arm.
        let chatter_tx = tx.clone();
        let chatter = tokio::spawn(async move {
            for _ in 0..8 {
                tokio::time::sleep(Duration::from_millis(700)).await;
                if chatter_tx
                    .send(SequencerCommand::GateResolved { choice_id: "never-opened".into(), resume: true })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let m = tokio::time::timeout(HALT_WIND_DOWN_GRACE + Duration::from_millis(1500), seats[0].rx.recv())
            .await
            .expect("the held release must be dealt within the grace of the STASH, chatter or not")
            .expect("the sequencer dropped A's stdin");
        assert_eq!(rows_of(m.message.content), vec!["the answer"]);
        assert!(
            stashed_at.elapsed() >= HALT_WIND_DOWN_GRACE - Duration::from_millis(200),
            "…and not before the grace either"
        );
        chatter.abort();
        drop(tx);
        assert!(exited(task).await);
    }

    /// **Two releases in the window merge, in order** (round 11 — the MERGE arm
    /// of `stash_release` was the one branch of the round-10 change no test
    /// reached: an overwrite stayed green because every test sent one release
    /// with no mentions). Two answers naming different participants → the
    /// replay honours BOTH summonses, first named first.
    #[tokio::test]
    async fn two_releases_during_the_wind_down_merge_their_summonses_in_order() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "answer one, for b").await;
        send(&tx, summoning(&[b])).await;
        post(&storage, "user", None, "answer two, for a").await;
        send(&tx, summoning(&[a])).await;
        seats[0].quiet().await;
        seats[1].quiet().await;

        // The completion ends the wait: the merged summons queue is [b, a], so
        // B is dealt first and reads its whole backlog — the opening row it
        // never saw (A held the first turn) and both answers; A waits its
        // summons.
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(
            seats[1].expect(3).await,
            vec!["go", "answer one, for b", "answer two, for a"],
            "the first-named participant is dealt first, with every held row"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// The other way a winding-down process stops owing a completion: it is
    /// RESPAWNED. A held release is dealt to the fresh stdin then, not held for
    /// a completion the dead process will never send.
    #[tokio::test]
    async fn a_held_release_is_dealt_when_the_halted_holder_respawns() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, halt_by(a)).await;
        post(&storage, "user", None, "the answer").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // A's process died and came back: its old stdin never sees anything
        // more; the joined one is dealt the held release.
        let (input, mut joined) = late_stdin(a);
        send(&tx, SequencerCommand::ParticipantJoined { participant_id: a, input }).await;
        assert_eq!(
            joined.expect(1).await,
            vec!["the answer"],
            "the respawn ends the wait; the release lands on the NEW stdin"
        );
        seats[0].quiet().await;
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The spin halt says so on screen.** s-f6a441ff: the detector halted an
    /// error volley and the session just went quiet — the user could not tell
    /// settled from stalled, which is the exact gap rc3 D33's halt banner
    /// exists to close. With a bridge wired, the halt fills the session's one
    /// halt slot with the repeating participant and the reason, same route as
    /// the provider-limit and error-streak halts. (The detector itself is
    /// pinned above with no bridge — the ROW-side behaviour must not depend on
    /// this field, which is why both tests exist.)
    #[tokio::test]
    async fn a_spin_halt_fills_the_session_halt_slot() {
        const SAME: &str = "still waiting on the parser fix before i can continue";

        let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let mut events = bridge.subscribe();
        deps.bridge = Some(Arc::clone(&bridge));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        for (epoch, tick) in [(1u64, "tick one"), (2, "tick two"), (3, "tick three")] {
            post(&storage, "participant", Some("a"), SAME).await;
            post(&storage, "system", None, tick).await;
            send(
                &tx,
                SequencerCommand::TurnComplete { participant_id: a, epoch, ending: SPOKE },
            )
            .await;
            if epoch < 3 {
                let _ = seats[0].expect(1).await;
            }
        }
        seats[0].quiet().await;

        let halt = storage.session_halt("s1").await.unwrap();
        assert!(
            halt.as_ref().is_some_and(|(by, reason, _)| by == "a"
                && reason.contains("repeating itself")),
            "the spin halt names the participant and the reason in the halt slot: {halt:?}"
        );
        // And the spinner is INTERRUPTED (rc3 D35): a host-declared halt has
        // no tool ack to wait for, so `HaltAcked` fires with the halt — the
        // route main.rs turns into `halt_declared` (round 8; the reviewer
        // found the first A1b cut had dropped this for every host halt).
        let mut acked = false;
        while let Ok(ev) = events.try_recv() {
            if matches!(
                ev,
                crate::signaling::SignalingEvent::HaltAcked { ref agent, own: false, .. } if agent == "a"
            ) {
                acked = true;
            }
        }
        assert!(acked, "the spin halt must interrupt the spinning participant (HaltAcked for a)");

        drop(tx);
        assert!(exited(task).await);
    }

    /// Router inventory **#3** — the false-positive guard, and the one the plan
    /// says not to skip: it is what stops spin detection eating productive work.
    ///
    /// Four varied turns is deliberately two more than `SPIN_BREAK_STREAK`
    /// needs, so a detector that scored any completion as a repeat would have
    /// halted before the last one.
    #[tokio::test]
    async fn varied_substantive_output_never_trips_the_detector() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        for (epoch, body, tick) in [
            (1u64, "the parser drops trailing commas on nested maps", "tick one"),
            (2, "cursor lag sits two rows behind after every retry", "tick two"),
            (3, "storage gives up after the second attempt without logging", "tick three"),
            (4, "watchdog fires before any turn has been handed out", "tick four"),
        ] {
            post(&storage, "participant", Some("a"), body).await;
            post(&storage, "system", None, tick).await;
            send(
                &tx,
                SequencerCommand::TurnComplete { participant_id: a, epoch, ending: SPOKE },
            )
            .await;
            assert_eq!(
                seats[0].expect(1).await,
                vec![tick],
                "varied output must keep the ring moving (epoch {epoch})"
            );
        }

        drop(tx);
        assert!(exited(task).await, "no halt, so the loop is still draining");
    }

    // ---- the round cap (design §1b's second backstop; rc3 D2 + D7) ---------
    //
    // The unit is the whole point. A cap counted in TURNS or in MESSAGES would
    // pass most of what follows on a ring of two — it fires, it halts, it posts
    // a row — and fire at half the work the design sized it for. So the ring is
    // two participants wherever the count is the subject, and the assertion
    // that separates the units is always a POSITIVE one: the turn that a
    // wrongly-scaled cap would have refused to hand out.

    /// Drive one turn and read the wake it produces.
    ///
    /// Posts `body` first so the woken participant has something past its
    /// cursor: a ring step delivers no wire when there is nothing to deliver,
    /// and a silence that means "nothing was unread" cannot be told from one
    /// that means "the cap fired" — the trap
    /// `the_cycle_halts_when_every_active_participant_votes_done` documents.
    ///
    /// Returns the wires so the caller can say what the wake proves.
    async fn lap_step(
        storage: &Storage,
        tx: &mpsc::Sender<SequencerCommand>,
        seat: &mut Seat,
        holder: i64,
        epoch: u64,
        body: &str,
    ) -> Vec<String> {
        post(storage, "user", None, body).await;
        send(
            tx,
            SequencerCommand::TurnComplete { participant_id: holder, epoch, ending: SPOKE },
        )
        .await;
        seat.woken().await
    }

    #[tokio::test]
    async fn the_round_cap_counts_laps_of_the_ring_not_turns() {
        // **The measurement this whole feature rests on.** A lap is one full
        // pass over the ACTIVE participants, so on a ring of two a cap of 2 is
        // FOUR turns, not two. The load-bearing assertion is the one in the
        // middle: the third turn is handed out, which is exactly the turn a cap
        // that counted turns (or messages, or rounds-per-participant) would
        // have refused.
        let (deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(2)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // Lap 1: A hands to B, B hands back to A. Only the second of those two
        // steps closes a lap — the first moves FORWARD through the ring.
        let w = lap_step(&storage, &tx, &mut seats[1], a, 1, "t1").await;
        assert!(w.contains(&"t1".to_string()), "A -> B is mid-lap, not a lap");
        let w = lap_step(&storage, &tx, &mut seats[0], b, 2, "t2").await;
        assert!(
            w.contains(&"t2".to_string()),
            "the ring wrapped, closing lap 1 of 2 — a cap counting TURNS would have \
             halted here, two turns in"
        );

        // Lap 2: same again, and the wrap at the end of it is the cap.
        let w = lap_step(&storage, &tx, &mut seats[1], a, 3, "t3").await;
        assert!(
            w.contains(&"t3".to_string()),
            "still mid-lap: one lap of the two is spent, so the ring keeps moving"
        );

        post(&storage, "user", None, "t4").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence below has to be the cap, not an empty backlog"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 4, ending: SPOKE },
        )
        .await;
        // With the control channel still OPEN — a dropped `tx` aborts an
        // in-flight delivery, so a halt asserted that way passes with the cap
        // deleted.
        seats[0].quiet().await;
        seats[1].quiet().await;

        drop(tx);
        assert!(exited(task).await);
    }

    /// `sessions.round_number` is written, and written from the ring's own lap
    /// counter.
    ///
    /// The column has existed since migration 0044 with **no writer at all** —
    /// `MAX(round_number)` was 0 across every session ever recorded when this
    /// was found (2026-08-13), the same shape `current_turn_participant_id` had
    /// before D19b. A column nobody writes is worse than no column: it reads as
    /// an answer.
    ///
    /// Driven through the real loop rather than by calling the setter, because
    /// the claim is that the COUNTER reaches the column. Calling
    /// `set_round_number` in a test and asserting it round-trips would pass with
    /// both call sites in `advance_turn` deleted — the CL's "test the WIRE, not
    /// the halves" rule, which this codebase has paid for five times.
    #[tokio::test]
    async fn a_lap_of_the_ring_is_recorded_on_the_session() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        assert_eq!(
            storage.round_number("s1").await.unwrap(),
            0,
            "a user message starts a stretch at zero laps"
        );

        // A -> B is mid-lap; B -> A wraps and closes lap 1.
        let _ = lap_step(&storage, &tx, &mut seats[1], a, 1, "t1").await;
        assert_eq!(
            storage.round_number("s1").await.unwrap(),
            0,
            "moving forward through the ring is not a lap"
        );
        let _ = lap_step(&storage, &tx, &mut seats[0], b, 2, "t2").await;
        assert_eq!(
            storage.round_number("s1").await.unwrap(),
            1,
            "the ring wrapped, so the column says one lap"
        );

        // A user message begins a new stretch, and the column follows the
        // counter back down rather than holding a lifetime total.
        post(&storage, "user", None, "new instruction").await;
        send(&tx, user_message()).await;
        let _ = seats[0].woken().await;
        assert_eq!(
            storage.round_number("s1").await.unwrap(),
            0,
            "the count belongs to the stretch, exactly as the round cap's does"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_round_cap_of_zero_never_halts_the_cycle() {
        // `0` = the backstop is OFF, for a deliberate unattended run (D2). It
        // is the one value a plain `laps >= cap` would get exactly backwards:
        // the first lap already satisfies `>= 0`, so "off" would become "halt
        // immediately".
        //
        // Three laps is arbitrary but not decorative — it is past the point any
        // off-by-one on a zero cap could still be hiding.
        let (deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(0)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        for lap in 1..=3u64 {
            let to_b = format!("lap {lap} first half");
            let w = lap_step(&storage, &tx, &mut seats[1], a, lap * 2 - 1, &to_b).await;
            assert!(w.contains(&to_b), "lap {lap}: A -> B");
            let to_a = format!("lap {lap} second half");
            let w = lap_step(&storage, &tx, &mut seats[0], b, lap * 2, &to_a).await;
            assert!(
                w.contains(&to_a),
                "lap {lap} closed and the ring kept going: a zero cap is off, not instant"
            );
        }

        assert_eq!(
            notices(&storage).await,
            nothing(),
            "no halt, so nothing announced one"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_capped_halt_posts_a_visible_row_and_yields() {
        // rc3 decision **D7**: a silent halt is indistinguishable from a hang.
        // Both halves are asserted here because either alone is a different
        // bug — a row with no halt is a lie, and a halt with no row is the
        // notification gap D7 exists to close.
        let (deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(1)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        let w = lap_step(&storage, &tx, &mut seats[1], a, 1, "t1").await;
        assert!(w.contains(&"t1".to_string()), "one lap is two turns here");
        assert_eq!(
            notices(&storage).await,
            nothing(),
            "mid-lap, so nothing has been announced yet — the row below is the CAP \
             firing, not a notice this path posts on every step"
        );

        post(&storage, "user", None, "t2").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence has to be the cap, not an empty backlog"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 2, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        seats[1].quiet().await;

        let posted = notices(&storage).await;
        assert_eq!(posted.len(), 1, "exactly one row, once: {posted:?}");
        let rows = storage.channel_after("s1", 0, 100).await.unwrap().rows;
        let notice = rows.iter().find(|r| r.content.contains("round cap")).unwrap();
        let wire = crate::storage::PersistedMessage::from_row(notice).wire();
        assert!(wire.contains("] [System: round cap"), "round cap prefix missing: {wire}");
        assert!(!wire.contains("> [System:"), "round cap prompt was quoted: {wire}");
        assert!(
            posted[0].contains("round cap"),
            "the row has to say WHY the session stopped: {:?}",
            posted[0]
        );
        assert!(
            posted[0].contains("Session Settings"),
            "and where to change it, or the user's only move is to guess: {:?}",
            posted[0]
        );

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_cap_fires_on_its_last_lap_and_not_before() {
        // The boundary, on its own, because `>=` off by one in either direction
        // is a live bug the tests above cannot see: they drive to the cap
        // exactly, so a cap that fired a lap EARLY and one that fired on time
        // produce the same trailing silence.
        //
        // Cap 3. Laps 1 and 2 must each be followed by a handed-out turn — a
        // positive assertion, so it cannot pass by the ring being wedged — and
        // lap 3 must not.
        let (deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(3)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        for lap in 1..=2u64 {
            let to_b = format!("lap {lap} to b");
            lap_step(&storage, &tx, &mut seats[1], a, lap * 2 - 1, &to_b).await;
            let to_a = format!("lap {lap} to a");
            let w = lap_step(&storage, &tx, &mut seats[0], b, lap * 2, &to_a).await;
            assert!(
                w.contains(&to_a),
                "lap {lap} of 3 closed and the turn was handed out: the cap must not \
                 fire before its last lap"
            );
        }
        assert_eq!(
            notices(&storage).await,
            nothing(),
            "two laps of three announced nothing"
        );

        // Lap 3 — the one the cap is set to.
        let w = lap_step(&storage, &tx, &mut seats[1], a, 5, "lap 3 to b").await;
        assert!(w.contains(&"lap 3 to b".to_string()), "mid-lap still runs");
        post(&storage, "user", None, "lap 3 to a").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 6, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        assert_eq!(notices(&storage).await.len(), 1, "and now it fires");

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn a_user_message_starts_the_lap_count_over() {
        // The cap's halt is a YIELD, so the user's reply has to be able to
        // release it — and a counter that survived the reply would re-fire on
        // the next lap and wedge the session shut, which is the opposite of a
        // backstop. It is also the unit D2 measured in: 3,561 UNINTERRUPTED
        // stretches, not sessions.
        //
        // Cap 2. One lap is spent, then the user speaks; it must take TWO more
        // laps to fire, not one.
        let (deps, storage, mut seats, _dir) =
            capped_ring(&[("a", "active"), ("b", "active")], Some(2)).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // Lap 1 of the first stretch.
        lap_step(&storage, &tx, &mut seats[1], a, 1, "t1").await;
        lap_step(&storage, &tx, &mut seats[0], b, 2, "t2").await;

        // The user speaks over A's turn. The ring resets to the front and the
        // count goes with it; A's in-flight turn is superseded, so the epochs
        // below carry on from the reset's own step rather than from it.
        post(&storage, "user", None, "new instruction").await;
        send(&tx, user_message()).await;
        let w = seats[0].woken().await;
        assert!(
            w.contains(&"new instruction".to_string()),
            "the reset re-woke the front of the ring"
        );

        // Two more laps. With the count carried over, the FIRST of these would
        // have hit the cap.
        lap_step(&storage, &tx, &mut seats[1], a, 4, "t3").await;
        let w = lap_step(&storage, &tx, &mut seats[0], b, 5, "t4").await;
        assert!(
            w.contains(&"t4".to_string()),
            "lap 1 after the message: the pre-message lap must not still be counted"
        );
        assert_eq!(
            notices(&storage).await,
            nothing(),
            "and nothing was announced on it"
        );

        lap_step(&storage, &tx, &mut seats[1], a, 6, "t5").await;
        post(&storage, "user", None, "t6").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: b, epoch: 7, ending: SPOKE },
        )
        .await;
        seats[0].quiet().await;
        assert_eq!(
            notices(&storage).await.len(),
            1,
            "two laps after the message is the cap"
        );

        drop(tx);
        assert!(exited(task).await);
    }

    #[tokio::test]
    async fn the_round_cap_defaults_to_500_laps_and_the_session_overrides_it() {
        // The default and the whole resolution table in one place, because they
        // are one decision: `None` at every tier means "nobody set it", which is
        // the ONLY reading under which 500 is a default rather than a value the
        // user happened to be given.
        assert_eq!(
            DEFAULT_ROUND_CAP_LAPS, 500,
            "rc3 D2, converted to laps — see the constant for the measurement"
        );

        // No data dir at all: the backstop stays ARMED at its default rather
        // than resolving to `0` (off). The property, not just the constant —
        // an edit that set both to 0 would pass the equality above and below.
        let (deps, _storage, _seats) = ring(&[("a", "active")]).await;
        assert_eq!(round_cap_laps(&deps), DEFAULT_ROUND_CAP_LAPS);
        assert_ne!(round_cap_laps(&deps), 0, "the default is an armed cap, never off");

        // A snapshot that sets nothing inherits the same default.
        let (deps, _storage, _seats, _dir) = capped_ring(&[("a", "active")], None).await;
        assert_eq!(round_cap_laps(&deps), DEFAULT_ROUND_CAP_LAPS);

        // And the per-session override is read from the file the gear tab
        // writes — both the ordinary case and the one that turns it off.
        let (deps, _storage, _seats, _dir) = capped_ring(&[("a", "active")], Some(40)).await;
        assert_eq!(round_cap_laps(&deps), 40);
        let (deps, _storage, _seats, _dir) = capped_ring(&[("a", "active")], Some(0)).await;
        assert_eq!(round_cap_laps(&deps), 0, "0 is a value, not an absence");
    }

    #[tokio::test]
    async fn a_snapshot_that_is_missing_or_unreadable_leaves_the_cap_armed() {
        // The two arms the test above cannot reach. It covers "no data dir"
        // (`None`, the unit-test shape) and "a snapshot that parses" — so the
        // failure paths through a data dir that EXISTS were pinned by nothing,
        // and both could be changed to return `0` with the whole lib suite
        // green. `0` means the cap is OFF, so that is not a cosmetic default:
        // it silently disarms the backstop on exactly the sessions whose state
        // is already suspect, which is the lean the constant's doc rejects in
        // as many words.
        //
        // Asserted against `DEFAULT_ROUND_CAP_LAPS` AND against `0`
        // separately. The first alone passes if the function is rewritten to
        // return some other non-zero number; the second is the property that
        // actually matters and it is worth failing on its own terms.
        let (mut deps, _storage, _seats) = ring(&[("a", "active")]).await;
        let dir = tempdir().unwrap();
        deps.data_dir = Some(dir.path().to_path_buf());

        // Arm 1 — `Ok(None)`: the data dir is real, the snapshot is not there
        // yet. Every session looks like this between spawn and the first
        // policy write.
        assert!(
            !crate::policy::session_policy::session_policy_path(dir.path(), "s1").exists(),
            "the fixture has to start with NO snapshot or this arm tests nothing"
        );
        assert_eq!(
            round_cap_laps(&deps),
            DEFAULT_ROUND_CAP_LAPS,
            "a session with no snapshot yet must keep the default cap"
        );
        assert_ne!(round_cap_laps(&deps), 0, "a missing snapshot must not read as `off`");

        // Arm 2 — `Err(_)`: the file is there and does not parse. Written as
        // raw bytes rather than through `write_session_policy`, because the
        // whole point is a file that serializer could never have produced.
        let path = crate::policy::session_policy::session_policy_path(dir.path(), "s1");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "policy: {round_cap: 3\ntool_gate: [\n").unwrap();
        assert!(
            crate::policy::session_policy::read_session_policy(dir.path(), "s1").is_err(),
            "the fixture has to actually be unreadable, or this arm silently \
             re-tests the `Ok(Some(..))` path"
        );
        assert_eq!(
            round_cap_laps(&deps),
            DEFAULT_ROUND_CAP_LAPS,
            "a snapshot that cannot be read must keep the default cap"
        );
        assert_ne!(round_cap_laps(&deps), 0, "an unreadable snapshot must not read as `off`");
    }

    #[tokio::test]
    async fn a_solo_ring_spends_a_whole_lap_on_every_turn() {
        // **N=1, and it is not an edge case** — rc3's default roster is heading
        // toward one participant, so this is the configuration the product is
        // moving to. `next_in_ring` steps a one-member ring to ITSELF, where
        // the `(turn_position, id)` key is EQUAL rather than smaller, so the
        // wrap test has to be `<=`. Narrowing it to `<` turns the round cap
        // completely OFF for a solo session, and the whole lib suite stays
        // green: every other cap test runs on a ring of two, where the wrap
        // step goes strictly backwards and `<` is enough.
        //
        // Cap 2, so the assertions separate "counts laps" from "never fires":
        // turn 1 closes lap 1 and the ring keeps moving, turn 2 closes lap 2
        // and the cap fires.
        let (deps, storage, mut seats, _dir) = capped_ring(&[("a", "active")], Some(2)).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // Lap 1: A hands to itself. One turn IS one full pass over the active
        // participants when there is only one of them.
        let w = lap_step(&storage, &tx, &mut seats[0], a, 1, "t1").await;
        assert!(
            w.contains(&"t1".to_string()),
            "lap 1 of 2 closed and the solo ring kept its turn"
        );
        assert_eq!(notices(&storage).await, nothing(), "one lap of two announced nothing");

        // Lap 2 is the cap.
        post(&storage, "user", None, "t2").await;
        assert!(
            !storage.unread_for_participant(a).await.unwrap().rows.is_empty(),
            "the silence below has to be the cap, not an empty backlog"
        );
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 2, ending: SPOKE },
        )
        .await;
        // Control channel still OPEN — see `the_round_cap_counts_laps_of_the_ring_not_turns`.
        seats[0].quiet().await;

        let posted = notices(&storage).await;
        assert_eq!(posted.len(), 1, "the cap must fire on a solo ring too: {posted:?}");
        assert!(posted[0].contains("round cap"), "{:?}", posted[0]);

        drop(tx);
        assert!(exited(task).await);
    }

    // ---- what a completed turn means (inventory #8-#11) --------------------
    //
    // Pure-function tests, deliberately. What each row means for the RING — a
    // done vote does not wake the next participant, a non-done one steps and
    // resets the tally — is already pinned end to end by
    // `the_cycle_halts_when_every_active_participant_votes_done` and
    // `substantive_output_resets_the_tally`. What is new here is the derivation,
    // so that is what these test; asserting the ring again would re-test the
    // half that already has cover and leave the new half resting on it.

    /// Router inventory **#8**. In the router a bare `peer_ack` suppressed the
    /// forward and skipped the counters; in the ring it is a done vote, which
    /// declines to wake the next participant by ending the cycle rather than by
    /// hiding a message.
    #[test]
    fn peer_ack_suppresses_and_doesnt_count() {
        assert_eq!(turn_ending(true, false, false, "ack", NOTHING_SAID), TurnEnding::Done);
    }

    /// Router inventory **#9** — the guard that exists because four full reviews
    /// were destroyed by an agent posting its verdict and acking in one turn.
    /// Over the length floor, the ack does not become a vote — the turn is an
    /// ordinary spoken turn.
    #[test]
    fn peer_ack_on_substantive_turn_forwards_anyway() {
        let review = "x".repeat(PEER_ACK_MAX_SUPPRESSED_LEN + 1);
        assert_eq!(
            turn_ending(true, false, false, &review, NOTHING_SAID),
            TurnEnding::Spoke
        );
        // The floor itself is still an ack — `<=`, not `<`. One byte decides
        // which of the two rows above applies, so it is worth pinning that the
        // boundary sits where the router put it.
        let at_floor = "x".repeat(PEER_ACK_MAX_SUPPRESSED_LEN);
        assert_eq!(turn_ending(true, false, false, &at_floor, NOTHING_SAID), TurnEnding::Done);
    }

    /// Router inventory **#10**. `final: true` is the agent asserting this is
    /// its closing turn, and it outranks the length proxy.
    #[test]
    fn peer_ack_final_suppresses_a_substantive_turn() {
        let closing = "y".repeat(PEER_ACK_MAX_SUPPRESSED_LEN + 1);
        assert_eq!(turn_ending(true, true, false, &closing, NOTHING_SAID), TurnEnding::Done);
    }

    /// Router inventory **#11**, the inverse of #10 — and the pair is what makes
    /// `final` load-bearing rather than decorative: same body, one flag apart,
    /// opposite endings. A turn that never acked at all is substantive too.
    #[test]
    fn substantive_turn_without_final_still_forwards() {
        let body = "z".repeat(PEER_ACK_MAX_SUPPRESSED_LEN + 1);
        assert_eq!(
            turn_ending(true, false, false, &body, NOTHING_SAID),
            TurnEnding::Spoke
        );
        assert_eq!(
            turn_ending(false, false, false, &body, NOTHING_SAID),
            TurnEnding::Spoke,
            "no ack at all is substantive, and carries no override tag"
        );
        // Trimmed before measuring, like the router: whitespace must not push a
        // bare ack over the floor.
        let padded = format!("   {}   ", "w".repeat(PEER_ACK_MAX_SUPPRESSED_LEN));
        assert_eq!(turn_ending(true, false, false, &padded, NOTHING_SAID), TurnEnding::Done);
    }

    /// **The pass, as a derivation.** Design §1's third ending: a participant
    /// declining a turn rather than burning one.
    ///
    /// The first two assertions are what makes it a THIRD ending rather than a
    /// spelling of an existing one — the whole slice fails if either collapses
    /// into `Done` or `SPOKE`.
    #[test]
    fn a_content_free_pass_is_its_own_ending() {
        assert_eq!(turn_ending(false, false, true, "", NOTHING_SAID), TurnEnding::Passed);
        assert_eq!(
            turn_ending(false, false, true, "  \n ", NOTHING_SAID),
            TurnEnding::Passed,
            "whitespace is not content — trimmed like the ack ladder"
        );
        // The floor is shared with the ack, `<=` and all: one reading of
        // "content-free", so a pass and an ack cannot disagree about a body.
        let at_floor = "p".repeat(PEER_ACK_MAX_SUPPRESSED_LEN);
        assert_eq!(turn_ending(false, false, true, &at_floor, NOTHING_SAID), TurnEnding::Passed);
    }

    /// A pass and an ack in one turn CONTRADICT — the ack casts a done vote,
    /// the pass casts nothing — so one wins, and it is the pass.
    ///
    /// Not a preference. `Done` can complete the tally and halt the session;
    /// `Passed` can only cost an extra lap. Reading a confused turn as the
    /// halting one parks the session on a user who was never told they are
    /// being waited on.
    #[test]
    fn a_pass_outranks_an_ack_on_the_same_turn() {
        assert_eq!(turn_ending(true, false, true, "ack", NOTHING_SAID), TurnEnding::Passed);
        assert_eq!(
            turn_ending(true, true, true, "ack", NOTHING_SAID),
            TurnEnding::Passed,
            "even `final: true` — the pass is the non-halting reading of the two"
        );
    }

    /// A pass over the length floor is OVERRIDDEN, exactly as #9's ack is, and
    /// the row carries **no tag** (rc3 decisions, locked).
    ///
    /// The failure this prevents is arithmetic. `Passed` is the one ending that
    /// leaves other participants' done votes standing, so a substantive turn
    /// read as a pass would carry a vote cast BEFORE it over the top of real
    /// output — the same "one stale vote and one fresh one add up to an arrival
    /// nobody voted for" that `substantive_output_resets_the_tally` exists to
    /// stop, reached down a second path.
    #[test]
    fn a_substantive_pass_is_overridden_and_carries_no_tag() {
        let verdict = "v".repeat(PEER_ACK_MAX_SUPPRESSED_LEN + 1);
        assert_eq!(
            turn_ending(false, false, true, &verdict, NOTHING_SAID),
            TurnEnding::Spoke,
            "the pass is overridden, and an overridden pass is NOT tagged"
        );
        // With an ack alongside it, the ack ladder decides what the overridden
        // pass left behind — #9 and #10 unchanged, which is the point: once the
        // pass is gone there is nothing left for it to outrank.
        assert_eq!(
            turn_ending(true, false, true, &verdict, NOTHING_SAID),
            TurnEnding::Spoke,
            "#9 still applies once the pass is overridden"
        );
        assert_eq!(
            turn_ending(true, true, true, &verdict, NOTHING_SAID),
            TurnEnding::Done,
            "#10 still applies once the pass is overridden"
        );
    }

    /// What was said in the turn is measured with its text, and a line whose
    /// write is undecided takes the vote from an ack without `final` alone.
    #[test]
    fn lines_said_in_the_turn_count_with_its_text() {
        use crate::core::activity::Said;
        let said = |bytes| Said { bytes, undecided: false };
        let body = "b".repeat(PEER_ACK_MAX_SUPPRESSED_LEN - 10);
        for (bytes, passed, acked) in [(10, TurnEnding::Passed, TurnEnding::Done), (11, TurnEnding::Spoke, TurnEnding::Spoke)] {
            assert_eq!(turn_ending(false, false, true, &body, said(bytes)), passed);
            assert_eq!(turn_ending(true, false, false, &body, said(bytes)), acked);
            assert_eq!(turn_ending(true, true, false, &body, said(bytes)), TurnEnding::Done, "`final` does not go by length");
        }
        let undecided = Said { bytes: 0, undecided: true };
        assert_eq!(turn_ending(false, false, true, "", undecided), TurnEnding::Passed);
        assert_eq!(turn_ending(true, false, false, "", undecided), TurnEnding::Spoke);
        assert_eq!(turn_ending(true, true, false, "", undecided), TurnEnding::Done);
    }

    // ---- task 13: the delivery record ---------------------------------------

    /// **13a, as a pin rather than a feature.** Inventory #5 asked that a
    /// suppressed delivery become a visible row instead of a preview in a side
    /// table. On the turn path that upgrade is already paid and there is nothing
    /// left to record: the message is a `messages` row (task 2), and the module
    /// doc argues the forward ladder does not survive onto a PULL — every row
    /// past a cursor is offered when the turn arrives, so nothing suppresses.
    ///
    /// That claim had no test. `withheld_reason` stays in the schema for a
    /// policy that does not exist yet, and a policy added tomorrow would change
    /// the model silently. This is the guard: the turn path withholds NOTHING,
    /// and it records what it handed over.
    #[tokio::test]
    async fn the_turn_path_records_every_delivery_and_withholds_nothing() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "one").await;
        post(&storage, "system", None, "two").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(2).await, vec!["one", "two"]);
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        assert_eq!(seats[1].expect(2).await, vec!["one", "two"]);

        for (who, id) in [("a", a), ("b", b)] {
            let (total, withheld): (i64, i64) = sqlx::query_as(
                "SELECT COUNT(*), COUNT(withheld_reason) FROM participant_deliveries \
                 WHERE participant_id = ?",
            )
            .bind(id)
            .fetch_one(storage.pool())
            .await
            .unwrap();
            assert_eq!(total, 2, "{who}: both rows recorded");
            // `COUNT(column)` skips NULLs, so zero here is "every row carries no
            // reason" — the model's claim, asserted.
            assert_eq!(withheld, 0, "{who}: the turn path withholds nothing");
        }
        assert!(
            storage.withheld_for_participant(a).await.unwrap().is_empty(),
            "and the public reader agrees with the raw count"
        );

        drop(tx);
        assert!(exited(task).await, "the loop is still draining");
    }

    /// **13b — the measurement the inventory demands, not an assumption.**
    ///
    /// Inventory #6 (`a_delivered_forward_records_nothing`) is DROPPED on
    /// purpose: the invisibility it enforced is the defect the redesign exists
    /// to fix. But it existed because someone cared about the hot path, so the
    /// cost the channel model puts back has to be measured rather than waved at.
    ///
    /// **Compared against a write the turn already pays** — one message row —
    /// because that is the honest baseline. If a delivery costs the same order
    /// as the row it delivers, the model added no new class of cost; it did not
    /// become free, and this does not claim it did.
    ///
    /// **Asserted as a ratio, never a wall-clock bound.** An absolute threshold
    /// measures whatever machine runs the suite; a ratio measures the code. One
    /// `commit_delivery` call per row, deliberately: batching is the REMEDY if
    /// this is ever hot, so measuring the batched form would measure the fix
    /// instead of the cost.
    #[tokio::test]
    async fn a_delivery_costs_the_same_order_as_the_row_it_delivers() {
        use std::time::Instant;

        const N: usize = 300;

        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        s.ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
        let pid = s.participant_by_slug("s1", "hands").await.unwrap().unwrap().id;

        // Warm both paths, so neither measurement pays one-time pool, statement
        // cache or page setup that the other has already paid.
        let mut warm = Vec::new();
        for _ in 0..50 {
            warm.push((
                s.post_to_channel("s1", "user", None, "text", "warm", None)
                    .await
                    .unwrap()
                    .message_id(),
                None,
            ));
        }
        s.commit_delivery(pid, &warm).await.unwrap();

        let mut ids = Vec::with_capacity(N);
        let t0 = Instant::now();
        for _ in 0..N {
            ids.push(
                s.post_to_channel("s1", "user", None, "text", "body", None)
                    .await
                    .unwrap()
                    .message_id(),
            );
        }
        let per_row = t0.elapsed() / N as u32;

        let t1 = Instant::now();
        for id in &ids {
            s.commit_delivery(pid, &[(*id, None)]).await.unwrap();
        }
        let per_delivery = t1.elapsed() / N as u32;

        assert!(
            per_delivery < per_row * 10,
            "a delivery must stay the same order as the row it delivers — row \
             {per_row:?}, delivery {per_delivery:?}. If this fired, batch the cursor \
             advance the way BatchEmitter already batches emission (50ms / N=20)."
        );
    }

    // ---- real-data smoke -----------------------------------------------------

    /// **Run by hand:**
    /// ```text
    /// cp ~/.bot-hq/.local/bot-hq.db /tmp/smoke.db
    /// cargo test --lib the_ring_runs_against_a_real_session -- --ignored --nocapture
    /// ```
    ///
    /// `#[ignore]`d because it needs a database this machine happens to have.
    /// **Point it at a COPY** — it advances cursors and writes delivery rows, and
    /// it is not worth discovering that on the file the app is using.
    ///
    /// **Why it exists.** Every other test in this file builds a two-row session
    /// in memory. Task 14 deleted `router.rs` (2026-08-13) — the batch's only
    /// irreversible step — on the strength of those, and this ran the ring
    /// against a real roster, real cursors and a real channel first: the
    /// cheapest thing that could say the loop survives contact with production
    /// shapes before that deletion rather than after. It is kept as the same
    /// smoke for the next change to the ring's read path.
    ///
    /// It asserts SHAPES, not counts: the data moves. What it pins is that a
    /// cold cursor drains, the cursor lands exactly on the last row handed over,
    /// every delivery is recorded, and none is withheld.
    #[tokio::test]
    #[ignore = "needs /tmp/smoke.db — a copy of a real bot-hq database"]
    async fn the_ring_runs_against_a_real_session() {
        let db = std::path::Path::new("/tmp/smoke.db");
        if !db.exists() {
            panic!("copy a real database to {} first", db.display());
        }
        let storage = Storage::open(db).await.unwrap();

        // The session with the largest roster-backed channel, chosen from the
        // data rather than hardcoded, so this keeps working on another machine.
        let (session, backlog): (String, i64) = sqlx::query_as(
            "SELECT s.id, (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS n \
             FROM sessions s \
             WHERE (SELECT COUNT(*) FROM session_participants p WHERE p.session_id = s.id) > 1 \
             ORDER BY n DESC LIMIT 1",
        )
        .fetch_one(storage.pool())
        .await
        .unwrap();

        let roster = storage.participants_for_session(&session).await.unwrap();
        eprintln!("session {session}: {} participants, {backlog} rows", roster.len());

        let mut inputs = HashMap::new();
        let mut seats = Vec::new();
        for p in &roster {
            // Generous, so the drain is bounded by MAX_TURN_BATCHES rather than
            // by a full buffer — the batch cap is what this is measuring.
            let (tx, rx) = mpsc::channel(16_384);
            inputs.insert(p.id, ParticipantInput::new(session.as_str(), tx));
            seats.push(Seat { id: p.id, rx });
        }
        let first = roster.first().unwrap().id;
        let before = storage.cursor_for(first).await.unwrap();

        let deps = SequencerDeps {
            in_atomic_tool: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            session_id: session.as_str().into(),
            storage: storage.clone(),
            inputs,
            epochs: HashMap::new(),
            data_dir: None,
            bridge: None,
            activity: None,
            boots: false,
            orienting: None,
        };
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;

        // Drain whatever the first turn hands over, stopping on the first gap —
        // the turn is done when nothing more arrives, and a deadline per row
        // keeps a stalled loop from hanging the run.
        let seat = seats.iter_mut().find(|s| s.id == first).unwrap();
        let mut wires: i64 = 0;
        while let Ok(Some(_)) = tokio::time::timeout(DEADLINE, seat.rx.recv()).await {
            wires += 1;
        }

        let after = storage.cursor_for(first).await.unwrap();
        // The wire carries `role`/`content` and no id, so the "did the cursor
        // overshoot" question is asked of the delivery rows instead — which is
        // the stronger place to ask it anyway: those rows ARE the record of what
        // was handed over.
        let (recorded, withheld, highest): (i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COUNT(withheld_reason), COALESCE(MAX(message_id), 0) \
             FROM participant_deliveries WHERE participant_id = ?",
        )
        .bind(first)
        .fetch_one(storage.pool())
        .await
        .unwrap();

        eprintln!(
            "delivered {wires} rows; cursor {before} -> {after}; \
             recorded {recorded}, withheld {withheld}, highest {highest}"
        );

        assert!(wires > 0, "a cold cursor must drain something");
        assert!(after > before, "the cursor advanced");
        assert_eq!(
            after, highest,
            "the cursor lands exactly on the highest row recorded as delivered — \
             never past a row the participant did not get"
        );
        assert_eq!(recorded, wires, "every row handed over is recorded");
        assert_eq!(withheld, 0, "the turn path withholds nothing, on real data too");

        drop(tx);
        assert!(exited(task).await, "the loop shuts down cleanly");
    }

    #[tokio::test]
    async fn an_empty_deal_cannot_bind_a_later_natural_completion() {
        use crate::agents::{AgentEvent, AgentHealth, incarnation::Incarnation};
        use crate::agents::spawn::{ContextReport, ContextVerdict};
        use crate::core::pump::{pump_agent, PumpConfig};
        use std::sync::atomic::{AtomicU64, Ordering};

        let (mut deps, storage, seats) = ring(&[("worker", "active")]).await;
        let id = seats[0].id;
        let holder = storage.participant_by_id(id).await.unwrap();
        let cell = Arc::new(AtomicU64::new(0));
        deps.epochs.insert(id, cell.clone());
        let stamp = Arc::new(AtomicU64::new(crate::agents::NO_INTERRUPT_EPOCH));
        let mut cfg = PumpConfig::new(deps.session_id.clone(), "worker", stamp.clone(), Incarnation::new(), deps.inputs[&id].recovered_epoch());
        let bridge = SignalingBridge::new();
        let mut health = bridge.subscribe();
        cfg.bridge = Some(bridge);
        let (done, mut completions) = mpsc::channel(8);
        cfg.sequencer_tx = Some(done);
        cfg.participant_id = Some(id);
        cfg.turn_epoch = Some(cell);
        let (events, stream) = mpsc::channel(8);
        let pump = tokio::spawn(pump_agent(cfg, stream, storage.clone(), Default::default()));
        let (_control, mut rx) = mpsc::channel(8);
        let mut deferred = VecDeque::new();
        let end = |interrupted: bool| AgentEvent::TurnComplete {
            stop_reason: interrupted.then(|| "interrupted".into()), subtype: None, is_error: interrupted,
            api_error_status: None, context: ContextReport::none(ContextVerdict::NoWindow),
        };
        for epoch in 1..=7 {
            if epoch == 2 {
                assert_eq!(start_turn(&deps, &holder, &epoch, &mut rx, &mut deferred).await, Dealt::NothingUnread);
                // Between-turn telemetry is processed before the next handoff.
                events.send(AgentEvent::Health(AgentHealth::Running)).await.unwrap();
                loop {
                    if matches!(tokio::time::timeout(DEADLINE, health.recv()).await.unwrap().unwrap(),
                        crate::signaling::SignalingEvent::AgentHealth { .. }) { break; }
                }
                continue;
            }
            post(&storage, "user", None, "next task").await;
            assert_eq!(start_turn(&deps, &holder, &epoch, &mut rx, &mut deferred).await, Dealt::Live);
            let interrupted = (3..=6).contains(&epoch);
            if interrupted { stamp.store(epoch, Ordering::Release); }
            events.send(end(interrupted)).await.unwrap();
            let SequencerCommand::FromIncarnation { command, .. } =
                tokio::time::timeout(DEADLINE, completions.recv()).await.unwrap().unwrap() else { panic!("unscoped completion") };
            let SequencerCommand::TurnComplete { epoch: carried, .. } = *command else { panic!("expected completion") };
            assert_eq!(carried, epoch, "the pump must report the turn that received input");
        }
        drop(events);
        pump.await.unwrap();
    }

    #[tokio::test]
    async fn a_discarded_completion_releases_a_confirmed_idle_holder() {
        let (mut deps, storage, seats, activity) =
            ring_with_activity(&[("worker", "active")]).await;
        let session = deps.session_id.clone();
        let id = seats[0].id;
        let (input, mut runtime) = crate::agents::codex::spawn::ScriptedTurn::new(&session);
        deps.inputs.insert(id, input);
        deps.epochs
            .insert(id, Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(bridge);
        let (_tx, mut rx) = mpsc::channel(8);
        let mut state = RingState {
            epoch: 7,
            ..Default::default()
        };
        post(&storage, "user", None, "task").await;
        release_ring(&deps, &mut rx, &mut state, vec![], true, vec![]).await;
        tokio::time::timeout(DEADLINE, runtime.start())
            .await
            .unwrap();

        // A superseded result arriving during the new turn is harmless.
        state.on_turn_complete(&deps, &mut rx, id, 7, DONE).await;
        assert!(state.has_live_turn());
        assert!(activity.any_busy());
        assert!(notices(&storage).await.is_empty());

        // The actual runtime has now ended its current turn. Independently
        // inject the bad epoch at the pump-to-ring seam.
        runtime.finish().await;
        state.on_turn_complete(&deps, &mut rx, id, 7, DONE).await;
        assert!(
            !activity.any_busy(),
            "the holder stayed busy after its runtime finished"
        );
        assert!(!state.has_live_turn());
        assert!(
            !storage
                .participant_by_id(id)
                .await
                .unwrap()
                .unwrap()
                .done_vote
        );
        assert!(notices(&storage)
            .await
            .iter()
            .any(|row| row.contains("worker")));
    }

    #[tokio::test]
    async fn a_stalled_turn_with_no_completion_recovers_only_on_a_current_idle_read() {
        use crate::agents::codex::spawn::ScriptedTurn;
        use crate::agents::incarnation::Incarnation;
        use crate::core::pump::{pump_agent, PumpConfig};
        use crate::core::watchdog::{check_agent_stall, STALL_THRESHOLD};
        use std::sync::atomic::AtomicU64;

        let (mut deps, storage, seats, activity) =
            ring_with_activity(&[("worker", "active")]).await;
        let session = deps.session_id.clone();
        let id = seats[0].id;
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let mut events = bridge.subscribe();
        let journal = bridge.control_event_journal_for_tests();
        storage
            .create_session("observer", "observer", None)
            .await
            .unwrap();
        storage.ensure_session_roster("observer", 2).await.unwrap();
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'")
            .execute(storage.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id = 'observer' AND slug = 'hands'")
        .execute(storage.pool()).await.unwrap();
        let observer = storage.controller_actor("observer", "hands").await.unwrap();
        let watch = bridge
            .control_watch_upsert(
                &storage,
                &observer,
                "recovery",
                Some(vec![session.to_string()]),
                Some(vec!["ring_recovered".into()]),
                false,
            )
            .await
            .unwrap();
        deps.bridge = Some(bridge.clone());
        let (input, mut runtime) = ScriptedTurn::new(&session);
        deps.inputs.insert(id, input);
        let epoch = Arc::new(AtomicU64::new(0));
        deps.epochs.insert(id, epoch.clone());
        let (tx, rx) = mpsc::channel(32);
        bridge
            .register_session_sequencer(session.to_string(), tx.clone())
            .await;
        let owner = Incarnation::new();
        let mut cfg = PumpConfig::new(
            session.clone(),
            "worker",
            Arc::new(AtomicU64::new(crate::agents::NO_INTERRUPT_EPOCH)),
            owner.clone(),
            deps.inputs[&id].recovered_epoch(),
        );
        cfg.participant_id = Some(id);
        cfg.turn_epoch = Some(epoch);
        cfg.sequencer_tx = Some(tx.clone());
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "first task").await;
        send(&tx, user_message()).await;
        tokio::time::timeout(DEADLINE, runtime.heard_start())
            .await
            .unwrap();
        let pump = tokio::spawn(pump_agent(
            cfg,
            runtime.take_events(),
            storage.clone(),
            Default::default(),
        ));

        runtime.say("first turn is working").await;
        wait_for_text(&storage, &session, "first turn is working").await;

        // No turn/completed notification. The watchdog still has its own
        // evidence path. Repeated polls must leave a silent active turn alone.
        for status in ["active", "systemError", "idle"] {
            let read = runtime.answer_state_read(status);
            tokio::pin!(read);
            tokio::time::timeout(DEADLINE, async {
                let mut poll = tokio::time::interval(Duration::from_millis(10));
                loop {
                    tokio::select! {
                        _ = &mut read => break,
                        _ = poll.tick() => check_agent_stall(&bridge, &session, "worker", &activity,
                            &owner, || (0, STALL_THRESHOLD + Duration::from_secs(1))).await,
                    }
                }
            })
            .await
            .unwrap();
            if status != "idle" {
                assert!(activity.any_busy());
            }
        }
        let recovered = tokio::time::timeout(DEADLINE, async {
            loop {
                let ev = events.recv().await.unwrap();
                if matches!(ev, crate::signaling::SignalingEvent::RingRecovered { .. }) {
                    break ev;
                }
            }
        })
        .await
        .expect("an idle provider read through the real pump releases the stalled holder");
        assert!(!activity.any_busy());
        assert!(notices(&storage)
            .await
            .iter()
            .any(|m| m.contains("stall watchdog")));
        journal.record(&recovered).await;
        assert!(crate::storage::WATCHABLE_KINDS.contains(&"ring_recovered"));
        let rows = storage
            .control_events_page(0, None, Some(&["ring_recovered".into()]), 100)
            .await
            .unwrap();
        assert_eq!(rows.events.len(), 1);
        assert_eq!(rows.events[0].agent.as_deref(), Some("worker"));
        assert!(rows.events[0].ref_id.is_some());
        assert_eq!(
            storage
                .control_watch_by_id(watch.id)
                .await
                .unwrap()
                .unwrap()
                .pending_since,
            Some(rows.events[0].id)
        );

        assert!(
            !storage
                .participant_by_id(id)
                .await
                .unwrap()
                .unwrap()
                .done_vote
        );
        post(&storage, "user", None, "next task").await;
        send(&tx, user_message()).await;
        tokio::time::timeout(DEADLINE, runtime.start())
            .await
            .expect("the next message starts a fresh turn");
        send(&tx, SequencerCommand::MessageStaged).await;
        ring_barrier(&tx).await;
        runtime.end(1).await;
        runtime.say("second turn is working").await;
        wait_for_text(&storage, &session, "second turn is working").await;
        assert!(
            activity.any_busy(),
            "a late provider result cannot finish the second turn"
        );
        runtime.end(2).await;
        assert_eq!(
            next_due(&mut events).await.as_deref(),
            Some(session.as_ref())
        );
        assert_eq!(
            notices(&storage)
                .await
                .iter()
                .filter(|m| m.contains("runtime reported idle"))
                .count(),
            1,
            "the next turn completed normally with its own epoch"
        );
        bridge.stop_session_ring(&session).await;
        assert!(exited(task).await);
        pump.abort();
    }

    /// The Codex reviewer's note on dbe8d8b: a holder released on confirmed
    /// idle whose atomic tool never reported its result. The pump applies the
    /// ring's retirement, the atomic flag's turn-end cleanup included, only
    /// once another provider event arrives. While the stream stays quiet the
    /// stale flag must not hold a participant change at the released boundary.
    #[tokio::test]
    async fn a_recovered_holder_with_a_lost_atomic_result_does_not_hold_a_roster_change() {
        use crate::agents::{AgentEvent, incarnation::Incarnation, turn_status::RuntimeTurns};
        use crate::core::pump::{pump_agent, PumpConfig};
        use crate::core::roster_boundary::RosterBoundary;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        let (mut deps, storage, mut seats) = ring(&[("worker", "active")]).await;
        let session = deps.session_id.clone();
        let id = seats[0].id;
        let cell = Arc::new(AtomicU64::new(0));
        deps.epochs.insert(id, cell.clone());
        let atomic = Arc::new(AtomicBool::new(false));
        deps.in_atomic_tool = atomic.clone();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(bridge);
        let (tx, rx) = mpsc::channel(16);
        let mut cfg = PumpConfig::new(session.clone(), "worker",
            Arc::new(AtomicU64::new(crate::agents::NO_INTERRUPT_EPOCH)), Incarnation::new(),
            deps.inputs[&id].recovered_epoch());
        cfg.participant_id = Some(id);
        cfg.turn_epoch = Some(cell);
        cfg.sequencer_tx = Some(tx.clone());
        cfg.in_atomic_tool = Some(atomic.clone());
        let (events, stream) = mpsc::channel(8);
        let pump = tokio::spawn(pump_agent(cfg, stream, storage.clone(), Default::default()));
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "commit the work").await;
        send(&tx, user_message()).await;
        let page = tokio::time::timeout(DEADLINE, seats[0].rx.recv()).await.unwrap().unwrap();
        let mut runtime = RuntimeTurns::default();
        runtime.input(page.page, true);
        events.send(AgentEvent::ToolUse {
            id: "commit".into(), name: "Bash".into(),
            input: serde_json::json!({"command": "git commit -m work"}),
        }).await.unwrap();
        tokio::time::timeout(DEADLINE, async {
            while !atomic.load(Ordering::Acquire) { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.expect("the commit is flagged atomic");
        // While the turn is live, the change waits.
        let mut change = tokio::spawn(RosterBoundary::acquire(tx.clone(), "add".into()));
        assert!(tokio::time::timeout(Duration::from_millis(200), &mut change).await.is_err(),
            "no change during a live turn");

        // Its tool result and the turn's result never arrive; the runtime
        // reports idle, and the ring releases the holder.
        events.send(AgentEvent::RuntimeIdle(runtime.idle().unwrap())).await.unwrap();
        tokio::time::timeout(DEADLINE, async {
            while !notices(&storage).await.iter().any(|n| n.contains("runtime reported idle")) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the ring recovered the idle holder");

        let boundary = tokio::time::timeout(DEADLINE, change)
            .await
            .expect("a participant change waited for another provider event")
            .unwrap()
            .unwrap();
        assert!(!atomic.load(Ordering::Acquire), "the recovered turn's atomic flag is cleared");
        boundary.release().await.unwrap();
        task.abort();
        pump.abort();
        drop(events);
    }

    async fn wait_for_text(storage: &Storage, session: &str, text: &str) {
        tokio::time::timeout(DEADLINE, async {
            loop {
                if storage
                    .messages_for_session(session, None)
                    .await
                    .unwrap()
                    .iter()
                    .any(|m| m.content == text)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the pump persisted the turn's text");
    }

    #[tokio::test]
    async fn two_empty_deals_after_a_join_leave_the_next_real_completion_intact() {
        use crate::agents::{AgentEvent, AgentHealth, incarnation::Incarnation};
        use crate::agents::spawn::{ContextReport, ContextVerdict};
        use crate::core::pump::{pump_agent, PumpConfig};
        use crate::core::roster_boundary::RosterBoundary;
        use std::sync::atomic::{AtomicU64, Ordering};

        let (mut deps, storage, mut seats) = ring(&[("builder", "active")]).await;
        let session = deps.session_id.clone();
        let builder = seats[0].id;
        let last_input = Arc::new(AtomicU64::new(0));
        deps.epochs.insert(builder, last_input.clone());
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(bridge.clone());
        let mut health = bridge.subscribe();
        let (out, mut completions) = mpsc::channel(8);
        let mut cfg = PumpConfig::new(session.clone(), "builder", Arc::new(AtomicU64::new(crate::agents::NO_INTERRUPT_EPOCH)),
            Incarnation::new(), deps.inputs[&builder].recovered_epoch());
        cfg.sequencer_tx = Some(out);
        cfg.turn_epoch = Some(last_input.clone());
        cfg.participant_id = Some(builder);
        cfg.bridge = Some(bridge);
        let (events, stream) = mpsc::channel(8);
        let pump = tokio::spawn(pump_agent(cfg, stream, storage.clone(), Default::default()));
        let end = || AgentEvent::TurnComplete {
            stop_reason: None, subtype: None, is_error: false, api_error_status: None,
            context: ContextReport::none(ContextVerdict::NoWindow),
        };
        let (tx, rx) = mpsc::channel(16);
        let task = tokio::spawn(run_sequencer(deps, rx));
        post(&storage, "user", None, "initial task").await;
        send(&tx, summoning(&[builder])).await;
        assert_eq!(seats[0].expect(1).await, ["initial task"]);
        send(&tx, SequencerCommand::HaltDeclared { participant_id: Some(builder) }).await;
        events.send(end()).await.unwrap();
        send(&tx, tokio::time::timeout(DEADLINE, completions.recv()).await.unwrap().unwrap()).await;

        // Install the second participant while the first holds the halt. The
        // controller's summons is retained across the roster boundary.
        let boundary = tokio::time::timeout(DEADLINE, RosterBoundary::acquire(tx.clone(), "add".into())).await.unwrap().unwrap();
        let reviewer = storage.insert_participant(&session, "reviewer", "reviewer", None, None, "[]", "active", 1).await.unwrap();
        let (input, mut peer) = late_stdin(reviewer);
        let peer_epoch = Arc::new(AtomicU64::new(0));
        boundary.bind(reviewer, Some((input, peer_epoch.clone()))).await.unwrap();
        post(&storage, "system", None, "delegated request").await;
        send(&tx, SequencerCommand::Summon { participant_id: builder }).await;
        boundary.release().await.unwrap();
        send(&tx, summoning(&[builder])).await;
        assert_eq!(seats[0].expect(1).await, ["delegated request"]);
        let delivered = last_input.load(Ordering::Acquire);
        events.send(end()).await.unwrap();
        send(&tx, tokio::time::timeout(DEADLINE, completions.recv()).await.unwrap().unwrap()).await;

        // The duplicate summons finds nothing. The regular rotation then
        // starts at the same seat and finds nothing again, before the peer.
        let page = tokio::time::timeout(DEADLINE, peer.rx.recv()).await.unwrap().unwrap();
        assert!(page.message.content.contains("delegated request"));
        let peer_turn = peer_epoch.load(Ordering::Acquire);
        assert_eq!(peer_turn, delivered + 3, "two empty deals before the peer");
        assert!(seats[0].rx.try_recv().is_err(), "neither pass starts a runtime turn");
        events.send(AgentEvent::Health(AgentHealth::Stalled)).await.unwrap();
        loop {
            if matches!(tokio::time::timeout(DEADLINE, health.recv()).await.unwrap().unwrap(),
                crate::signaling::SignalingEvent::AgentHealth { health, .. } if health == "stalled") { break; }
        }
        post(&storage, "participant", Some("reviewer"), "review ready").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: reviewer, epoch: peer_turn, ending: SPOKE }).await;
        assert_eq!(seats[0].expect(1).await, ["review ready"]);
        events.send(AgentEvent::Text("work finished".into())).await.unwrap();
        events.send(end()).await.unwrap();
        let done = tokio::time::timeout(DEADLINE, completions.recv()).await.unwrap().unwrap();
        let SequencerCommand::FromIncarnation { command, .. } = &done else { panic!("missing process identity") };
        assert!(matches!(**command, SequencerCommand::TurnComplete { epoch, .. } if epoch == peer_turn + 1),
            "natural completion must carry the real deal, not the last empty one: {done:?}");
        send(&tx, done).await;
        assert!(tokio::time::timeout(DEADLINE, peer.rx.recv()).await.unwrap().unwrap().message.content.contains("work finished"));
        drop(tx);
        assert!(exited(task).await);
        drop(events);
        pump.await.unwrap();
    }

    /// The epoch publish itself, which nothing pinned — the round-1 review of
    /// a later task found a proposed handler that omitted it entirely and every
    /// test still green. That is the shape of defect this closes: the publish is
    /// invisible from the ring's own behaviour, because a wrong epoch only
    /// surfaces later, as a completion the guard discards and a cycle that stops
    /// with nothing in the log.
    #[tokio::test]
    async fn the_epoch_is_published_to_the_holder_before_its_rows_go_out() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        let cell_a = Arc::new(AtomicU64::new(0));
        let cell_b = Arc::new(AtomicU64::new(0));
        deps.epochs.insert(a, Arc::clone(&cell_a));
        deps.epochs.insert(b, Arc::clone(&cell_b));
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));

        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        // The wire is the synchronisation point: A cannot have been handed rows
        // before its epoch was stored, because the store happens first.
        assert_eq!(cell_a.load(Ordering::Acquire), 1, "A holds epoch 1");
        assert_eq!(cell_b.load(Ordering::Acquire), 0, "B has not held a turn yet");

        post(&storage, "system", None, "next").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        // B's cursor is its own and never moved for "go", so its first turn
        // carries both rows.
        assert_eq!(seats[1].expect(2).await, vec!["go", "next"]);
        assert_eq!(cell_b.load(Ordering::Acquire), 2, "the step published B's epoch");
        assert_eq!(cell_a.load(Ordering::Acquire), 1, "and left A's alone");

        drop(tx);
        assert!(exited(task).await, "the loop is still draining");
    }

    #[test]
    fn jaccard_similarity_normalizes_and_handles_edges() {
        assert_eq!(jaccard_similarity("ready to go", "ready to go"), 1.0);
        assert_eq!(jaccard_similarity("OK.", "ok"), 1.0);
        assert_eq!(jaccard_similarity(".", "."), 1.0);
        assert_eq!(jaccard_similarity("...", "—"), 1.0);
        assert_eq!(jaccard_similarity(".", "check line forty two"), 0.0);
        assert_eq!(jaccard_similarity("alpha beta", "gamma delta"), 0.0);
        let partial = jaccard_similarity("the quick brown fox", "the quick red hen");
        assert!(
            partial > 0.0 && partial < SPIN_SIMILARITY_THRESHOLD,
            "partial overlap should not trip the breaker: {partial}"
        );
    }
    /// rc3 **D35** — an open approval gate parks the ring: "Approval gate halts
    /// the session, stop overcomplicating things like halting just for the
    /// agent that asked."
    #[tokio::test]
    async fn an_open_gate_parks_the_ring_until_the_user_answers() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let (a, b) = (seats[0].id, seats[1].id);
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await; // epoch 1, A holds
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        // A's gated tool call parks an approval. A still holds its turn — the
        // gate cuts nothing — but when that turn ends, the ring deals no next
        // turn: the session is halted on the gate.
        send(&tx, gate_opened("g1")).await;
        post(&storage, "user", None, "for b").await;
        send(
            &tx,
            SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE },
        )
        .await;
        seats[1].quiet().await;

        // No completion is still owed. The final gate resumes from the anchor,
        // serving B without another user message or an unintended front reset.
        send(&tx, gate_resolved("g1")).await;
        seats[0].quiet().await;
        assert_eq!(
            seats[1].expect(2).await,
            vec!["go", "for b"],
            "the next participant is served once no gate is open"
        );
        let _ = b;
        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 **D35** — a user message does NOT run the session under a pending
    /// gate: the answer to the gate is what lifts it. The message waits.
    #[tokio::test]
    async fn a_user_message_does_not_deal_under_an_open_gate() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, gate_opened("g1")).await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        send(&tx, gate_resolved("g1")).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the lifted gate serves the release it held"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// rc3 **D35** — the latch survives a restart: a ring spawned over a
    /// pending Approve/Reject row starts parked. Without the seed, a respawn
    /// would deal turns under a gate that parked before the process died.
    #[tokio::test]
    async fn the_gate_latch_seeds_from_the_durable_rows() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        park_gate(&storage, "c-gate-1").await;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // Answering the gate (the row flips) + the resolve notify releases the
        // stored user message, with no second nudge. The resolve
        // names the gate it answers — the seeded latch holds ids now, so an
        // unrelated id would leave it exactly where it was (below).
        storage.answer_tray_entry("c-gate-1", "Approve").await.unwrap();
        send(&tx, gate_resolved("c-gate-1")).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the seeded latch lifts exactly like a live one"
        );
        drop(tx);
        assert!(exited(task).await);
    }

    /// A controller's hold outlives the ring: one placed before this ring
    /// started keeps it at rest, also when the start could not read it at first,
    /// and a release that finds it standing does not lift it. Another halt that
    /// stands at a start holds no summons back, as before.
    #[tokio::test]
    async fn a_controllers_hold_is_put_back_when_the_ring_starts() {
        for (by, unread) in [("controller:driver/hands", false), ("controller:driver/hands", true), ("a", false), ("a", true)] {
            let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
            storage.declare_session_halt("s1", by, "at rest").await.unwrap();
            post(&storage, "user", None, "go").await;
            let rename = async |change: &str| {
                sqlx::query(&format!("ALTER TABLE sessions RENAME COLUMN {change}")).execute(storage.pool()).await.unwrap();
            };
            if unread {
                rename("halt_id TO hidden").await;
            }
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            let [first, second] = [seats[0].id; 2].map(|participant_id| SequencerCommand::Summon { participant_id });
            if unread {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                send(&tx, first).await;
                seats[0].quiet().await;
                rename("hidden TO halt_id").await;
            } else {
                send(&tx, first).await;
            }
            if by == "a" {
                // Unread at first: the refused deal is made once it is read,
                // and nothing else has to happen.
                assert_eq!(seats[0].expect(1).await, vec!["go"], "an agent's halt, unread {unread}");
            } else {
                send(&tx, second).await;
                send(&tx, user_message()).await;
                seats[0].quiet().await;
                storage.clear_session_halt("s1").await.unwrap();
                send(&tx, user_message()).await;
                assert_eq!(seats[0].expect(1).await, vec!["go"], "unread {unread}: the release deals");
            }
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// A release that finds the halt slot unreadable waits, the user's too: a
    /// hold stored before its notice reached the ring stands when it is read,
    /// and with none the release deals without another command.
    #[tokio::test]
    async fn a_release_waits_until_it_is_known_whether_a_hold_stands() {
        for hold in [false, true] {
            let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
            let rename = async |change: &str| {
                sqlx::query(&format!("ALTER TABLE sessions RENAME COLUMN {change}")).execute(storage.pool()).await.unwrap();
            };
            let (tx, rx) = mpsc::channel(8);
            let b = seats[1].id;
            let task = tokio::spawn(run_sequencer(deps, rx));
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            post(&storage, "user", None, "go").await;
            if hold {
                storage.declare_session_halt("s1", "controller:driver/hands", "at rest").await.unwrap();
            }
            rename("halt_id TO hidden").await;
            send(&tx, SequencerCommand::UserMessage { mentions: vec![b], restarts_rotation: true, answers_for: Vec::new() }).await;
            seats[1].quiet().await;
            rename("hidden TO halt_id").await;
            if hold {
                tokio::time::sleep(HOLD_READ_AGAIN).await;
                seats[1].quiet().await;
                // The user's next message releases it, and the first one's
                // mention is not lost.
                storage.clear_session_halt("s1").await.unwrap();
                send(&tx, user_message()).await;
            }
            assert_eq!(seats[1].expect(1).await, vec!["go"], "hold {hold}: whom the first message named");
            seats[0].quiet().await;
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// The release that waited does not go ahead of a command that waits too:
    /// the summons makes the ring read again, and the gate is next in line.
    #[tokio::test]
    async fn a_release_that_waited_is_dealt_after_the_commands_before_it() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let rename = async |change: &str| {
            sqlx::query(&format!("ALTER TABLE sessions RENAME COLUMN {change}")).execute(storage.pool()).await.unwrap();
        };
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        post(&storage, "user", None, "go").await;
        rename("halt_id TO hidden").await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;
        park_gate(&storage, "c-gate").await;
        rename("hidden TO halt_id").await;
        tx.try_send(SequencerCommand::Summon { participant_id: seats[0].id }).unwrap();
        tx.try_send(gate_opened("c-gate")).unwrap();
        seats[0].quiet().await;
        storage.answer_tray_entry("c-gate", "Approve").await.unwrap();
        send(&tx, gate_resolved("c-gate")).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "the answer deals what waited");
        drop(tx);
        assert!(exited(task).await);
    }

    /// **The latch is keyed, so the same gate cannot count twice and a stranger
    /// cannot clear it** (C2-2 / B1-F16).
    ///
    /// Both halves of one defect. A gate whose row lands before the ring starts
    /// is SEEDED, and its `GateOpened` notify arrives after — under a `usize`
    /// latch that was two, and the single resolve that followed left it at one:
    /// the session dealt nothing for the life of the process, with no gate open
    /// anywhere. And any resolve decremented, so an unrelated gate's answer
    /// could lift a latch it had nothing to do with.
    ///
    /// Reproduced here in that exact order, because it is not hypothetical —
    /// writing the seam-14 pin hit it: seeding plus a manual open, one resolve,
    /// permanently held.
    #[tokio::test]
    async fn the_gate_latch_is_keyed_by_id_not_counted() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        park_gate(&storage, "c-gate-1").await;
        post(&storage, "user", None, "go").await;

        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        // The same gate, announced again after the seed — the double-count.
        send(&tx, gate_opened("c-gate-1")).await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // A stranger's resolve must NOT lift this session's latch.
        send(&tx, gate_resolved("some-other-gate")).await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;

        // The gate's own answer lifts it — once, despite having been opened
        // twice.
        storage.answer_tray_entry("c-gate-1", "Approve").await.unwrap();
        send(&tx, gate_resolved("c-gate-1")).await;
        assert_eq!(
            seats[0].expect(1).await,
            vec!["go"],
            "the gate was seeded AND announced, and one answer did not clear it — \
             a counted latch cannot be brought back to zero by the one resolve \
             that exists"
        );
        drop(tx);
        assert!(exited(task).await);
    }


    // ---- The meeting work hold (voice meeting slice 1, plan of s-fcf14763).

    fn work_hold(on: bool) -> SequencerCommand {
        SequencerCommand::WorkHold { on }
    }

    /// B(a): the hold is a latch like an open gate — the live turn finishes,
    /// nothing is dealt after it, and only Resume work serves what waited.
    #[tokio::test]
    async fn a_work_hold_parks_the_ring_and_resume_serves_what_waited() {
        let (deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let a = seats[0].id;
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, user_message()).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);

        send(&tx, work_hold(true)).await;
        post(&storage, "user", None, "for b").await;
        send(&tx, SequencerCommand::TurnComplete { participant_id: a, epoch: 1, ending: SPOKE }).await;
        seats[1].quiet().await;

        send(&tx, work_hold(false)).await;
        seats[0].quiet().await;
        assert_eq!(seats[1].expect(2).await, vec!["go", "for b"], "Resume serves the next participant");
        drop(tx);
        assert!(exited(task).await);
    }

    /// A Send during the hold waits in the channel and is delivered at Resume
    /// — the same treatment as under an open gate. Wake and a Driver resume
    /// reach the ring as this same user-message path, so they wait too.
    #[tokio::test]
    async fn a_user_message_waits_under_a_work_hold() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, work_hold(true)).await;
        send(&tx, user_message()).await;
        seats[0].quiet().await;
        send(&tx, work_hold(false)).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"], "the held message is delivered at Resume");
        drop(tx);
        assert!(exited(task).await);
    }

    /// Resolving a gate does not release a work hold: two independent stops,
    /// each lifted only by its own release.
    #[tokio::test]
    async fn a_gate_answer_does_not_release_a_work_hold() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "go").await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, work_hold(true)).await;
        send(&tx, gate_opened("g1")).await;
        send(&tx, user_message()).await;
        send(&tx, gate_resolved("g1")).await;
        seats[0].quiet().await;
        send(&tx, work_hold(false)).await;
        assert_eq!(seats[0].expect(1).await, vec!["go"]);
        drop(tx);
        assert!(exited(task).await);
    }

    /// The hold survives a restart: a ring starts held from the meeting state
    /// file — and from an UNREADABLE one, which fails closed (EYES-1 89c5ce83).
    #[tokio::test]
    async fn the_work_hold_seeds_from_the_meeting_state_and_fails_closed() {
        for corrupt in [false, true] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let dir = tempdir().unwrap();
            if corrupt {
                let path = crate::meeting::store::state_path(dir.path(), "s1").unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"{torn").unwrap();
            } else {
                let mut st = crate::meeting::store::MeetingState::fresh();
                st.hold.active = true;
                crate::meeting::store::save(dir.path(), "s1", &st).unwrap();
            }
            deps.data_dir = Some(dir.path().to_path_buf());
            post(&storage, "user", None, "go").await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            seats[0].quiet().await;
            send(&tx, work_hold(false)).await;
            assert_eq!(seats[0].expect(1).await, vec!["go"], "corrupt={corrupt}");
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// Resume work touches nothing another stop owns: a standing halt stays
    /// standing (EYES-2), no turn is dealt and no "resumed" notice claims the
    /// session is free.
    #[tokio::test]
    async fn resume_work_leaves_a_standing_halt_alone() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        post(&storage, "user", None, "go").await;
        storage.declare_session_halt("s1", "a", "waiting on CI").await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, work_hold(true)).await;
        send(&tx, work_hold(false)).await;
        seats[0].quiet().await;
        assert!(storage.session_halt("s1").await.unwrap().is_some(), "the halt is the user's to answer");
        assert!(!notices(&storage).await.iter().any(|n| n == WORK_RESUMED_IDLE_NOTICE));
        drop(tx);
        assert!(exited(task).await);
    }

    /// Resume with nothing waiting says so instead of leaving the session
    /// bare-idle.
    #[tokio::test]
    async fn resume_work_with_nothing_waiting_says_so() {
        let (deps, storage, mut seats) = ring(&[("a", "active")]).await;
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, work_hold(true)).await;
        send(&tx, work_hold(false)).await;
        seats[0].quiet().await;
        let rows = notices(&storage).await;
        assert!(rows.iter().any(|n| n == WORK_RESUMED_IDLE_NOTICE), "{rows:?}");
        drop(tx);
        assert!(exited(task).await);
    }


    /// The tracker is AUTHORITATIVE for the hold whenever the ring has one
    /// (EYES-1, EYES-2 b211990a): a release the ring never heard (its own copy
    /// still says held) does not strand the session, and a hold the ring never
    /// heard still parks it.
    #[tokio::test]
    async fn the_tracker_latch_is_authoritative_for_the_work_hold() {
        for (ring_copy, tracker_says, deals) in [(true, false, true), (false, true, false)] {
            let (mut deps, storage, mut seats) = ring(&[("a", "active")]).await;
            let bridge = crate::signaling::SignalingBridge::new();
            let tracker = crate::core::ActivityTracker::new(
                "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge, vec!["a".into()]);
            tracker.set_work_hold(tracker_says);
            deps.activity = Some(Arc::clone(&tracker));
            let dir = tempdir().unwrap(); // kept alive for the iteration
            if ring_copy {
                let mut st = crate::meeting::store::MeetingState::fresh();
                st.hold.active = true;
                crate::meeting::store::save(dir.path(), "s1", &st).unwrap();
                deps.data_dir = Some(dir.path().to_path_buf());
            }
            post(&storage, "user", None, "go").await;
            let (tx, rx) = mpsc::channel(8);
            let task = tokio::spawn(run_sequencer(deps, rx));
            send(&tx, user_message()).await;
            if deals {
                assert_eq!(seats[0].expect(1).await, vec!["go"], "ring copy {ring_copy}, tracker {tracker_says}");
            } else {
                seats[0].quiet().await;
            }
            drop(tx);
            assert!(exited(task).await);
        }
    }

    /// A watch's host wake is withheld while the work is held, and the claim
    /// is handed back to the engine for a later attempt (3c05b555).
    #[tokio::test]
    async fn a_host_wake_is_withheld_while_the_work_is_held() {
        let (mut deps, storage, mut seats) = ring(&[("a", "active"), ("b", "active")]).await;
        let b = seats[1].id;
        let bridge = crate::signaling::SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        deps.bridge = Some(Arc::clone(&bridge));
        sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'eyes'").execute(storage.pool()).await.unwrap();
        sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]', role_id = (SELECT id FROM roles WHERE slug = 'eyes') WHERE id = ?").bind(b).execute(storage.pool()).await.unwrap();
        let b_slug: String = sqlx::query_scalar("SELECT slug FROM session_participants WHERE id = ?").bind(b).fetch_one(storage.pool()).await.unwrap();
        let watch = storage.upsert_control_watch("s1", b, &b_slug, "w", None, None, true, 0).await.unwrap();
        for _ in 0..7 {
            storage.insert_control_event(&crate::storage::NewControlEvent { session_id: "t".into(), kind: "decision_pending".into(), ..Default::default() }).await.unwrap();
        }
        assert!(storage.arm_control_watch(watch.id, 7, "decision_pending").await.unwrap());
        assert!(storage.claim_control_watch_wake(watch.id, 7).await.unwrap());
        let attempt = storage.control_watch_by_id(watch.id).await.unwrap().unwrap().wake_attempt_at.unwrap();
        storage.post_wake_notice("s1", b, &format!("watch:{}:7", watch.id), "[System: watch w woke b]").await.unwrap().unwrap();
        let (tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run_sequencer(deps, rx));
        send(&tx, work_hold(true)).await;
        send(&tx, SequencerCommand::HostWake { participant_id: b, watch_id: watch.id, pending: 7, attempt }).await;
        seats[1].quiet().await;
        seats[0].quiet().await;
        assert_eq!(storage.control_watch_by_id(watch.id).await.unwrap().unwrap().woke_for, None,
            "withheld under the hold: the claim was handed back to the engine");
        drop(tx);
        assert!(exited(task).await);
    }

}
