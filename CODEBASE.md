# bot-hq — Codebase Map

**What this is.** The repository split into sixteen live AREAS (plus one recorded as REMOVED) so that
exploring, studying, auditing or fixing bot-hq can happen one area at a time
instead of hopping across the tree. For each area: what it does, its files and
their roles, its entry points, its SEAMS (the joins that cross into other areas —
where a change is most likely to break something and where a test must pin), its
tests, and recipes for the common "where do I add X" questions.

**What this is not.** It does not describe behaviour — [`ARCHITECTURE.md`](ARCHITECTURE.md)
does that (what bot-hq IS), [`CHANGELOG.md`](CHANGELOG.md) what changed
per release (and what is deferred). The binding rc3 decisions are in
[`docs/plans/2026-08-11-rc3-decisions.md`](docs/plans/2026-08-11-rc3-decisions.md)
(grep the `D<n>` you need — it is long). Project conventions, gotchas and
learnings live in the Context Library (`~/.bot-hq/library/projects/bot-hq/`), not
here. The dated audit that produced this map is
[`docs/plans/2026-08-15-rc3-audit.md`](docs/plans/2026-08-15-rc3-audit.md).

**How to use it.**
1. A task names a feature or a file → find its area in the index (§0) or search
   this file for the path.
2. Read that area's section top to bottom (they are short), then the matching
   ARCHITECTURE.md section for behaviour.
3. Cross an area boundary only through the seams listed for it (§14). A change
   that spans two areas touches a seam; the seam row says whether a test pins the
   join today (PINNED) or whether the join could be deleted with a green suite
   (UNPINNED — add the pin before you rely on it).
4. When you move, add, rename or delete a source file, update its row here.
   `tests/codebase_map_test.rs` fails `cargo test` if a source file is unmapped
   or a mapped path no longer exists.

**Conventions in this file.** Size buckets, never line counts: S <200 lines,
M <600, L <1500, XL ≥1500 (a bucket does not go stale every commit). Rust files
carry their `#[cfg(test)]` module inline — an XL file is often half tests.
"Tests" name what the important tests PIN, not how many there are. Paths are
repo-relative; frontend test files (`X.test.tsx`) belong wherever `X.tsx` is
listed. `PINNED`/`UNPINNED` verdicts are as of HEAD `f8127b0` (2026-08-15); later rounds re-verified the ones they touched (the round-12 joins — the push re-run wire, the gate runner's env, the summons deal — are pinned by the tests named in their commits).

---

## 0. Area index

| area | purpose | where | read-first behaviour doc |
|---|---|---|---|
| **A** Agent runtime | build/launch/feed/read one claude-code subprocess per participant; capabilities; hardcoded prompt layers | `src/agents/` | ARCHITECTURE §Process model, §Role prompts; D3 D4 D9 D10 |
| **B1** Core — the ring | the turn engine: deal turns, deliver backlogs, yield (consensus / halt / gate / all-pass / cap / spin / Stage); the per-participant pump; activity; user send | `src/core/` (sequencer, pump, activity, broadcast, state, mentions, ipav) | ARCHITECTURE §Turn coordination; D17 D19 D21–D35 |
| **B2** Core — lifecycle | open → compose prompts → spawn → ring start; close → epilogue; watchdog; worktrees; terminals; updates | `src/core/` (session, close_learnings, watchdog, worktree, terminal, updates, telemetry) | ARCHITECTURE §Process model, §Session worktrees; D8 D15 D21 |
| **C1** Internal MCP dispatch | the 40-tool agent↔UI signaling server: routing, capability gate, tool descriptors | `src/signaling/` (server, jsonrpc, protocol, …) | ARCHITECTURE §Internal MCP server; D10 D16 |
| **C2** Signaling bridge | the process-wide hub the tools call into: tray, halt slot, ring gates, SignalingEvent fan-out, findings, session docs, CL facade/write/push | `src/signaling/bridge/` | ARCHITECTURE §Internal MCP server, §Context Library; D22 D34 D35 |
| **D** External MCP | REMOVED 2026-08-17 (`d0661b4`) — the driver is a future plugin | — | ARCHITECTURE §The external driver — REMOVED |
| **E** Policy | git hooks + PreToolUse tool gate + session policy snapshots + violations + secret scan | `src/policy/` | ARCHITECTURE §Policy enforcement, §Tool Gate, §Session policy |
| **F** Storage | sqlx sqlite: every table, the immutable migrations | `src/storage/`, `migrations/` | ARCHITECTURE §Storage (sqlite) |
| **G** Host shell | `main.rs` boot, data dir, Tauri commands + events, batch emitter, fs watcher | `src/main.rs`, `src/paths.rs`, `src/tauri_cmd/`, `src/tauri_events/` | ARCHITECTURE §Tauri + React UI, §Data locations |
| **H** Plugins | `bhq-plugin://` iframe runtime, catalog-gated RPC, manager UI | `src/plugins/`, `src/tauri_cmd/plugin*.rs`, FE Plugin* | ARCHITECTURE §Plugins; `docs/PLUGINS.md` |
| **I** Claude config | inheritance lens over `~/.claude` + per-role overrides injected at spawn | `src/claude_config/`, FE `ClaudeConfig.tsx` | ARCHITECTURE "Claude Config surface" |
| **J** FE — session view | the live session room + realtime plumbing (Providers, stores, hooks) | `frontend/src/` (SessionView, Chat*, DocumentPane, Halt/Approval/Tray, stores, hooks) | ARCHITECTURE §Tauri + React UI; D20 D28 D30 D32–D35 |
| **K** FE — shell/dashboard/settings | app shell, Dashboard + New Session dialog, all Settings panels, shared atoms/libs | `frontend/src/app/`, `frontend/src/components/`, `frontend/src/lib/` | ARCHITECTURE §Tauri + React UI; `docs/design/industrial_terminal/DESIGN.md` |
| **L** FE — Context Library UI | the 2-pane CL explorer/editor, ContextManager, FileViewerDialog | `frontend/src/app/ContextLibrary*` | ARCHITECTURE §Context Library |
| **M** Docs + repo hygiene | canonical docs, `docs/`, examples, packaging, deps | repo root, `docs/`, `examples/`, `packaging/`, `site/` | `CLAUDE.md` read order |
| **N** Session meeting | the per-session voice meeting (slice 1): its state on disk, the work hold, the meeting's own Codex process and research tools | `src/meeting/`, `src/tauri_cmd/meeting.rs` | ARCHITECTURE §Session meeting; plan of s-fcf14763 |
| **O** Native tasks | the per-project planner over Claude Code's own background sessions (slice 1) and the project Driver on Codex (slice 2: its commands, and its panel beside a project's planner), behind an import border; and the opt-in menu bar preference | `src/native/`, `src/tauri_cmd/native.rs`, `src/tauri_cmd/native_driver.rs`, `src/menu_bar.rs`, FE `Projects`/`ProjectPlanner`/`TaskPage`/`DriverChat` | ARCHITECTURE §Native tasks, §The menu bar; `docs/plans/2026-11-10-native-tasks-and-driver.md` |

Cross-cutting traces (the paths a request actually takes) are in §13; the seams
table is §14.

---

## A. Agent runtime — `src/agents/`

**What it does.** Builds, launches, feeds and reads one `claude-code` subprocess
per session participant: argv/env/`--settings` assembly, stream-json stdout →
`AgentEvent`, stdin writes, retry supervision, the capability model, and the
hardcoded prompt layers (general rules, role prose, capability prose). Since rc3
D9 the claude CLI was the only connector; the Codex connector (2026-10-21,
the D9 amendment the user ratified) is chosen per model row by `Runtime`, and
everything past `AgentHandle` is runtime-agnostic. `llm_proxy` is LIVE (not D9 debt): it normalises claude-code's
request body for non-Anthropic gateways when a model has a `base_url`.

| path | role | size |
|---|---|---|
| `src/agents/mod.rs` | re-export hub | S |
| `src/agents/spawn.rs` | `SpawnConfig`/`AgentHandle`/`AgentEvent`; `build_command` (argv/env/settings, permission posture by capability); `spawn_supervised_agent` retry supervisor — picks `spawn_agent` or `codex::spawn::spawn_codex_agent` by the model row's `Runtime`; `AgentHandle::from_parts` (the Codex driver's way in); `ParticipantInput::{deliver,deliver_batch}` (receipt-gated stdin); child reaping (`CHILD_PIDS`) | XL |
| `src/agents/account_setup.rs` | the second account's terminal commands — sign-in (spawn refusal + Model dialog) and the optional config share — in the host's shell (`Shell::host()`: sh, or Windows PowerShell 5.1); pure generators + tests that RUN them (unix in `sh`, Windows in `powershell.exe`); `codex_commands`/`codex_login_command` for a Codex row's home (`CODEX_HOME=… codex login`, no share step) | M |
| `src/agents/codex/mod.rs` | the Codex connector's hub (`codex app-server` per participant, behind the `AgentHandle` seam); `runtime_notes` — the block a Codex participant's prompt gets (tool-name mapping, no ToolSearch, the attribution countermand) | S |
| `src/agents/codex/client.rs` | the stdio JSON-RPC client (`CodexClient::start` over any reader/writer; `request`/`notify`; responses by id, notifications as `Incoming`, every SERVER request answered at once by `answer_server_request` — approvals declined, user-input redirected to `ask_user_choice`, the rest `-32601`; `start_with_handler` answers through a connector-owned handler inline, `start_with_concurrent_handler` — the meeting's — in a task per request, so a slow tool never holds back the reader; `start_for_owner` — the owner's transport, for a caller that puts such requests to its user (the native Driver): every server request is handed over as `OwnerIncoming::Request(ServerRequest)` with its envelope `id` in its own JSON type, in wire order among the notifications, and NOTHING is answered here (`answer_server_request` is not on that path); the owner answers with `respond(id, answer)`, whose `Ok` means queued and no more; `OwnerTasks::close` frees an answer waiting behind a stalled writer and ends both tasks, `join` waits for them, a failed write is said as `WriteFailed`, and letting go of the tasks closes the transport) | L |
| `src/agents/codex/events.rs` | `Translator`: app-server notifications → `AgentEvent` in claude's vocabulary (`commandExecution`→`Bash`, `fileChange`→`Edit`, `mcpToolCall`→`mcp__bot-hq-signaling__<tool>`, `agentMessage`→`Text`, `thread/tokenUsage/updated`→`AssistantUsage` + the turn's `ContextReport` from `last.inputTokens` (per MODEL CALL, never `total`) and `modelContextWindow`, `turn/completed`→`TurnComplete` with `codexErrorInfo` mapped onto the transient ladder, a usage limit as the notice the pump's detector reads, `unauthorized`→the sign-in command) | M |
| `src/agents/codex/spawn.rs` | `CodexSpawn` (the per-row settings on `SpawnConfig.codex`), `DISABLED_FEATURES` + `config_overrides` (the pinned feature set, posture, MCP wiring with the secret in a header from `BOT_HQ_MCP_TOKEN`, code-mode-compatible tool exposure, `CLAUDE.md` fallback, `hooks.state`, the compaction point), `build_codex_command`, `spawn_codex_agent` (initialize → `hooks/list` armed → `thread/start|resume` with `developerInstructions` → `Init`), the `Driver` (a page → `turn/start`, a mid-turn page → `turn/steer` or the next turn before the completion is reported; `hooks/list` before EVERY turn; `turn/interrupt`; the stream's close → `Exited`) | L |
| `src/agents/codex/probe.rs` | `probe_home`: one short `codex app-server` asked `initialize` + `account/read` + `hooks/list` + `model/list` — the connector's `claude auth status` (`auth_from_account_read`: `chatgpt` = the subscription, `apiKey` = API billing, null = logged out) | S |
| `src/agents/codex/home.rs` | the bot-hq-managed Codex home: `write_hooks_json` (one catch-all PreToolUse hook running `policy-check codex-gate`; refuses a `hooks.json` bot-hq did not write), `hooks_state_override` (the per-spawn `-c hooks.state={…}` trust grant), `RenderedHook::{trust_for,armed}` (physical hook-file identity, exact event/position/command/matcher; retains Codex's reported key/hash; pre-turn `hooks/list` check) | M |
| `tests/codex_live_test.rs` | IGNORED: one real gated turn through `spawn_codex_agent` against the `codex` binary and a signed-in managed home (`BOT_HQ_CODEX_LIVE_HOME`), with an in-process signaling server — the wire no fake can prove | — |
| `src/agents/runtime.rs` | `Runtime` — the CONNECTOR a model row spawns through (`claude_code` \| `codex`, column value of `models.runtime`, 0102); `parse` refuses the unknown (Save), `from_column` reads it as claude-code (a pre-0102 row) | S |
| `src/agents/incarnation.rs` | installed-runtime identity and host-write leases; retirement revokes new writers and drains admitted ones before replacement publication | S |
| `src/agents/helpers.rs` | restricted Claude helper command: three read tools, strict empty MCP, no inherited instructions/plugins or parent authority; used by the managed-helper grant | S |
| `src/agents/helper_reads.rs` | bounded host read/list/search tools; pinned directory descriptors reject traversal and symlink substitution; files are streamed line by line (8 MiB read per call, 24 KiB reply), so text past any prefix is reachable by `start_line` and search; `snapshot(path, most)` is the whole of one regular file from one pinned read, as its bytes are (`None` only when no such file is there; a file over `most` is refused, never read in part), for a caller that shows a file and later compares against it (the native library); currently Unix-only | M |
| `src/agents/codex/helpers.rs` | isolated Codex helper startup, inherited MCP disabling, dynamic repository-tool handler and owned startup/turn cleanup; no shared hook-file writes | M |
| `tests/helper_claude_live_test.rs` | IGNORED native Claude helper inventory and outside/symlink read-boundary probe; explicit model/account selection, no live bot-hq server | — |
| `tests/helper_codex_live_test.rs` | IGNORED native pair of Codex helpers, dynamic reads/outside refusal, inherited-MCP trap and unchanged shared hook file | — |
| `src/agents/events.rs` | stdout/stderr pumps; `translate` stream-json → `AgentEvent`; context-window arithmetic (`parse_context_usage`) | L |
| `src/agents/effort.rs` | process-scoped startup observation and live effort controls; Claude response correlation, pin diagnostics and separate mutation capability; Codex next-turn pair; confirmed picks for supervisor retries | M |
| `src/agents/protocol.rs` | stream-json wire types both directions | M |
| `src/agents/input.rs` | `pump_inputs` stdin writer (messages + control/interrupt) | S |
| `src/agents/prompts.rs` | layer-3 hardcoded role prose (`HANDS_ROLE`/`EYES_ROLE`, keyed by ROLE SLUG) — seeds `roles.description_prompt`; live prose is the DB row | L |
| `src/agents/general_rules.rs` | layer-1 `GENERAL_RULES` (compiled in) | M |
| `src/agents/handoff.rs` | the pinned handoff doc put back after a compaction: slug `handoff-<participant>`, the rendered file (byte budget, markers, the age stamp), its path under `.local/handoffs/`; written by `Storage::sync_handoff_file`, printed by `policy-check compact-handoff`; the compaction summary's instructions (`compaction_instructions`), printed by `policy-check pre-compact`; the user's words file `user-words.log` (length-prefixed records, `render_user_words` under its own budget), printed by `policy-check compact-user-words`; the mid-turn reminder's due file `<participant>.due` (`due_path`, `due_text`, `due_hook_output`, `clear_due`; B1e), written by the pump and printed by `policy-check handoff-due` | M |
| `src/agents/capability.rs` | `Capability`, `CapabilitySet`, `ResolvedCapabilities`, `required_for` = THE tool→capability map | L |
| `src/agents/capability_prompt.rs` | layer-2 generator: grants/denials + live roster prose from a `CapabilitySet` (`phrasing()` exhaustive) | L |
| `src/agents/llm_proxy.rs` | localhost reverse proxy for non-Anthropic gateways (started by `src/main.rs`); forwards only to upstreams a spawn registered via `proxied_base_url`, refuses browser-shaped requests | L |
| `docs/stream-json-events.md` | empirical claude-code stream schema (frozen since 2026-05; the raw captures it was written from were removed 2026-09-09 — they were real sessions, and no test ever loaded them) | — |
| `templates/cl/` | seed text for the user's `custom-general-rules.md` / `custom-instructions.md` (layers 4/5) | — |

**Entry points.** `spawn_supervised_agent` (production spawn) · `build_command`
(branches on `capabilities.grants(EditFiles)`, never on a name) ·
`ParticipantInput::deliver_batch` (one stdin write per backlog page) ·
`translate` · `required_for` · `capability_prompt::render` · `builtin_prose_for_role`.

**Seams (§14):** 1–7 (prompt compose → file → argv; caps → tools; overrides →
settings/env; mcp-config; spawn env `BOT_HQ_SESSION_ID`/`BOT_HQ_AGENT` → hooks —
pinned at both producers, see the seam table; PreToolUse hook), 9 (deal → stdin), 10 (pump), 11
(epoch cell), 29 (capability ↔ tool gate, DERIVED).

**Gotchas → pointers.** Prompt stack order is documented identically in
`src/agents/prompts.rs` and `src/agents/general_rules.rs` headers. Posture is
capability-driven; `build_read_only_disallowed_tools` (renamed 2026-08-17). Do not
add a second unrecorded stdin write (see `docs/plans/2026-08-13-next-queue.md`
"What NOT to do").

**Tests pin.** posture follows the capability set (`spawn.rs`), receipt
session-scope refusal, retry/backoff, process-group reaping; the three-token
context arithmetic (`events.rs`); `unknown_event_doesnt_panic` (`protocol.rs`);
preset parity oracle (`capability.rs`); exhaustive capability coverage
(`capability_prompt.rs`); regression guards named after incidents
(`prompts.rs`, `general_rules.rs`).

**Where to add X.** New capability → variant + `Capability::ALL` +
`phrasing()` arm (won't compile otherwise) + `required_for` if it gates a tool +
preset. · New spawn flag/env → `build_command`, branch on a capability. · Prompt
wording → pick the layer (role prose is DB data: needs a reseed migration; general
rules are compiled in).

---

## B1. Core — the turn ring — `src/core/`

**What it does.** `sequencer.rs` is THE turn engine: one `run_sequencer` task per
session owns holder/epoch, deals turns (`hand_turn_to` = `set_current_turn` +
busy mark), delivers a participant's unread backlog as one stdin write per page
(`deliver_backlog` → `deliver_batch` → `commit_delivery`), and yields
(`halt()` = holder None, epoch+1) on consensus, declared halt, open gate,
all-pass lap, round cap, spin, or a Stage boundary. `pump.rs` (renamed from `duo.rs`, `90bec09`) is the
per-participant PUMP: stream-json → `messages` rows → one `TurnComplete{epoch}`
per turn. `activity.rs` derives `SessionActivity` for the UI input lock.
`state.rs` is `AppState`: user send → row + `UserMessage`, cancel/resume, close +
D15 epilogue, phase advance, tray answers, Stage.

| path | role | size |
|---|---|---|
| `src/core/mod.rs` | module list + `post_system_notice` re-export | S |
| `src/core/sequencer.rs` | the ring: `run_sequencer`, `SequencerCommand`, `advance_turn`, `start_turn`/`hand_turn_to`, `deliver_backlog`, `continue_after_gate` (idle-ring wake after final approval), consensus/spin/cap/all-pass/Stage yields, `TurnEnding` — the long module doc is a design diary, not current behaviour | XL |
| `src/core/roster_boundary.rs` | host-owned `RosterBoundary` guard/protocol: cancellation, token-checked input+epoch binding, explicit release; ring implementation in `sequencer.rs`, bridge entry `reserve_roster_boundary` | S |
| `src/core/roster_boundary_tests.rs` | real ring/bridge reservation tests (included by `sequencer.rs`): live/atomic/boot waits, steering/Pause, cancellation, replacement epochs, incarnation envelopes through replay/cached summons, closed-session refusal and retained rotation anchor | — |
| `src/core/pump.rs` | `pump_agent` + `PumpConfig`: rows, boot rows, provider-limit/error-streak halts, pass row, epoch bind + `TurnComplete` mint | XL |
| `src/core/pump_incarnation_tests.rs` | actual handle-to-pump retirement tests: late Init/events, closed-stream teardown, atomic/busy/context/halt isolation and delayed retries | — |
| `src/core/activity.rs` | `ActivityTracker` (per-slug busy map + latches) → `SessionActivity` + `session:activity` emit | L |
| `src/core/state.rs` | `AppState`: open/ensure/restart/`reopen_session`, `cancel_and_escalate` (Pause: decide → interrupt → SIGKILL, atomic-op deferral via `await_atomic_op_or_cap`), resume, `close_session` + epilogue (join arm applies the archive) + `teardown_session`, `broadcast`, `send_user_response`, Stage, `advance_phase`, `resolve_choice`, `halt_declared`, `stray_turn` (stops a turn nobody dealt while another participant holds the ring) | XL |
| `src/core/broadcast.rs` | `broadcast_user_message`, `post_system_notice`: authored rows + envelopes; `Authored::ByHostInstruction` carries a trusted heading and keeps host directions out of the human ledger; writes no stdin (D19) | S |
| `src/core/mentions.rs` | `parse_mention_slugs` (D17) | S |
| `src/core/ipav.rs` | `IpavPhase` chip/name/parse/transition notice | S |

**Entry points.** `run_sequencer` · `SequencerCommand` (TurnComplete, UserMessage,
MessageStaged/Unstaged, ParticipantJoined, HaltDeclared, GateOpened/Resolved,
BootEnded, Oriented — a participant still orienting at the boot timeout joins; the ring skips
everyone in the shared `OrientingSet` until then,
Pause/Resume — Pause is minted by `cancel_session_turn`; Resume still has NO production producer) · `pump_agent` ·
`SessionActivity::derive` · `AppState::{broadcast,user_responded,close_session,
resolve_choice,stage_user_response,deliver_staged}`.

**Seams (§14):** 8 (ring ↔ roster, PINNED), 9 (deal → stdin + failure path:
warn-only, no UI surface), 10 (pump → row → UI), 11 (epoch cell pairing —
UNPINNED join), 12–14 (tray/halt/gate ↔ ring), 18 (Stage — main.rs hop UNPINNED),
28 (mentions), 30 (boot orphan sweep).

**Gotchas → pointers.** Halt = the session row's slot (D35), gates latch the ring
via `notify_ring_gate`; a parked QUESTION stops nothing (D35 — its answer
batches into Send, D34). A release that lands while the halted holder is still
finishing is held (`RingState::winding_down` / `stashed_release`, round 10)
and replayed on that holder's completion, its respawn, or
`HALT_WIND_DOWN_GRACE` — `release_ring` is the one restart body. Ring in-memory
state (deferred/held/summons/staged/laps) is lost on restart; only `open_gates`
reseeds. Gate rows are recognised by `is_gate_options`/`GATE_OPTIONS_JSON`
(`storage/tray.rs`; the frontend mirrors it in `HaltBanner.tsx::isApproval`) —
`session_tray.kind` is `'choice'` for questions AND approvals (round 7 A8, T2).
Staged text lives in `AppState` memory AND `sessions.staged_message`
(B1-F11). CL `notes.md` "Session runtime" for the interrupt model.

**Tests pin.** epoch guard / stale completions discarded, consensus + pass tally,
declared halt stops where it stands, one-write pages, summons order, all-pass,
round cap from policy, spin fills the halt slot, gate latch seeding, Stage
boundary, busy-mark ⇔ input lock (`sequencer.rs`); TurnComplete carries the bound
epoch, boot readiness, provider-limit row+halt (`pump.rs`); pure decision tables +
source-grep pins (`state.rs`); derive priority (`activity.rs`). Not pinned: a
closed-stdin deal, an empty-page deal, pump+ring end to end.

**Where to add X.** New yield reason → decide in `run_sequencer`/`advance_turn` →
`halt()` → visible `system_notice` row → `bridge.mark_awaiting_user(sid,"system",…)`
→ pin with a ring test + slot assert. · New `SequencerCommand` → variant → arm →
drain behaviour in `deliver_backlog`'s select → producer `notify_ring_*` in
`src/signaling/bridge/mod.rs`. · New user-input path → ALWAYS
`broadcast_user_message` then `user_responded` (never write a stdin directly).

---

## B2. Core — session lifecycle — `src/core/`

**What it does.** Owns a session's life: roster seed → per-participant
`compose_system_prompt` → `participant_spawn_config` → `spawn_supervised_agent`
→ ring/pump/watchdog wiring → `boot_then_start` (D21 BOOT); close with the
optional D15 CL-learnings epilogue; the stall/idle watchdog (chip → nudge →
escalate to halt); git-worktree isolation; the Terminal-subtab PTY; the update
check.

| path | role | size |
|---|---|---|
| `src/core/session.rs` | `open_session`/`spawn_existing_session` → `spawn_session_handle` (the big glue fn); `compose_system_prompt`, `resolve_role_prose`, `resolve_roster_facts`, `read_system_prompt`, `participant_spawn_config`, `participant_capabilities`, `resolve_participant_overrides`, `mcp_config_json`; `resolve_participant_config` (model: explicit → role default → legacy `agent_configs` → hardcoded); `spawn_ring`, `boot_then_start`, `RingKick`; `SessionHandle` | XL |
| `src/core/spawn_draft_tests.rs` | async draft/publication wire tests for both connectors: close/rollback during probe, frozen input settings, staged metadata/token/notices and operation-owned publication | — |
| `src/core/participant_runtime.rs` | host-owned live change worker: reserve/claim, retire, stage, publish or restore; cancellation and process shutdown receipts | M |
| `src/core/participant_effort.rs` | same-conversation effort changes at the roster boundary; atomic confirmed publication, verified rollback, and unconfirmed-runtime quarantine; shared UI/controller live status | M |
| `src/core/helpers.rs` | managed helper start/status/cancel, owned batches, platform-aware Claude/Codex selection and dispatch, transcript/result collection; `HELPER_INSTRUCTIONS` (the brief: citations, and the exact search behind every absence claim), `HELPER_EFFORTS` and the parent-effort default (explicit task pick, else confirmed parent observation; unknown parent requires a pick; omitted effort stays out of pre-upgrade fingerprints) | M |
| `src/core/live_participant.rs` | candidate prompt/config/pump construction, frozen-frontier/window-budgeted history excerpts with authorship and truncation, dynamic activity/watchdog/reviewer roster refresh | M |
| `src/core/participant_runtime_tests.rs` | injected connector tests through the runtime worker, real ring, storage and close path | — |
| `src/core/helper_native_tests.rs` | IGNORED native Claude/Codex MCP clients over a disposable turn fixture: 65-second batches and Codex-parent/Claude-helper result delivery | — |
| `src/core/direct_command_tests.rs` | real HTTP direct-command admission, interrupt/grace notices and replacement isolation through a disposable session runtime | — |
| `src/core/close_learnings.rs` | pure `decide`/`plan(decision, claimed, in_flight)` for the D15 close-out epilogue (in-flight decides first, round 11), `outcome_notice` | M |
| `src/core/watchdog.rs` | `run_stall_watchdog`: stall + idle-unflagged loop → `session:attention` chip / nudge / halt escalation | L |
| `src/core/worktree.rs` | `ensure_worktree`/`remove_worktree_if_clean` (argv-array `git`, no shell) | M |
| `src/core/git.rs` | `hardened(repo)`: the `git -C <repo> -c core.fsmonitor=false -c core.hooksPath=<nonexistent>` every automatic invocation in a registered repo uses (Apply-tab diff/untracked listing, worktree ops, stale-refs corpus, start-sha, hook install) + `DIFF_HARDENING_ARGS` (`--no-ext-diff --no-textconv`) — a delivered repo's local config must not run programs on open | S |
| `src/core/terminal.rs` | `TerminalRegistry`/`SessionTerminal`: one PTY per session, bounded scrollback, `foreground()` (`tcgetpgrp` vs the shell's pid), `wait_settle` (quiet AND the shell back in the foreground, sampled every 25 ms; `Settled::holder` names a job still holding it at the cap), `wait_ready` (a fresh shell's first prompt), `process_name`, `group_process_names` (every process of the foreground pipeline); `SessionTerminal::spawn_command` / `TerminalRegistry::ensure_command(key, cmd, …)` (a terminal that runs a command and is no session's shell: no `BOT_HQ_SESSION_ID`, the key in place of the session id; for a native task's view; a key that could be a session's id is refused, so the two kinds never share an entry), `wait_dead`, `end_same(key, &terminal)` (ends a terminal only while it is still the one under its key), `exited_cleanly()` (how the terminal's program ended, once it has: `Some(true)` only for an exit with 0 that no `kill()` came before; both are kept in one record behind one lock), `told_to_end()`; **output as one stream**: each piece sent to the window (`Output`, the `terminal:output` event) says where it begins (`start`) and which terminal it is of (`terminal`, `id()`: a later terminal under the same key has a greater number and counts from 0 again), and `shown()` reads the snapshot together with where it ends, so a window drops what its snapshot holds already and sees a missing piece | XL |
| `src/core/term_text.rs` | `render_plain`: PTY bytes as the screen shows them — escapes dropped, `\r`/`\b`/erase-in-line applied — for `terminal_read` (unless `raw`) and `terminal_exec`'s output | S |
| `src/core/webview_watchdog.rs` | fail-loud startup watchdog: 30s no-page-load → stderr + log + telemetry error; cancelled by main.rs `on_page_load` (source-pinned) | S |
| `src/core/updates.rs` | GitHub-releases version check (pure logic + thin fetch) → `UpdateBanner` | M |
| `src/core/build_info.rs` | the footer's build stamp: `record_launch_stamp` (main.rs, before the GUI) + `exe_state` (the program file changed / missing since launch → "restart pending" / "rebuild"; any difference counts), `build_commit` from compile-time `BOTHQ_BUILD_COMMIT` (set by `./start` on the release cargo command only, and by release.yml), `profile` → `app_build_info` in `tauri_cmd/updates.rs` | S |
| `src/core/telemetry.rs` | opt-in diagnostics: hash-only panic/error events, `$HOME`→`~` redaction, 1MB drop-oldest jsonl queue, never-blocks flusher (runtime-config endpoint), panic-capture chain, `TELEMETRY_ENABLED` atomic | M |
| `src/core/loopback.rs` | `browser_originated(headers)`: the one test both loopback listeners (signaling server, LLM proxy) apply before doing anything — `Origin` / `Sec-Fetch-*` mean a browser page reached the port, and bot-hq's real clients never send them | S |

**Entry points.** `open_session` · `spawn_session_handle` · `compose_system_prompt`
· `participant_spawn_config` · `boot_then_start` · `AppState::close_session` →
`close_epilogue_decision` → `run_close_epilogue`/`teardown_session` (in
`src/core/state.rs`) · `run_stall_watchdog` · `TerminalRegistry::ensure`.

**Seams (§14):** 1–5 (compose/spawn — PINNED), 11 (epoch cell wiring inside
`spawn_session_handle` — UNPINNED), 19 (session open registrations — four inline
bridge registrations UNPINNED), 20 (close — main.rs hop UNPINNED), 22 (CL push
flags read before teardown), 24 (watchdog → attention → UI, UNPINNED), 30.

**Gotchas → pointers.** `spawn_session_handle` spawns subprocesses, so no test
reaches its body — every load-bearing step must be an extracted fn.
`agent_configs` seeds nothing and takes any key since migration 0060 dropped its
`emma|brian|rain` CHECK and rows — the tier-2 model fallback used to miss for
every role-slug roster and is now reachable. Two close entry points
(UI + MCP `close_session`) can race the epilogue (audit B2-5). The epilogue's
"wait for busy" is currently inert (audit T-1). Worktree rules: ARCHITECTURE
§Session worktrees; CL `conventions.md` (dist missing in a fresh worktree kills
`cargo test`).

**Tests pin.** roster → spawn order + capability gating, the D8 model chain,
byte-identical prompt composition, layer-2 roster facts, project resolution,
`the_spawn_roster_registers_every_reviewer_it_returns`,
`starting_the_ring_registers_it_so_a_parked_question_can_halt_it` (`session.rs` — the
name is pre-D35: its body declares a HALT via `mark_awaiting_user`, and a
question no longer reaches the ring);
`decide`/`plan` tables (`close_learnings.rs`); decision tables + the two-row nudge
wire (`watchdog.rs`); worktree/terminal/update pure logic. Not pinned: the
concurrent double-close, PTY child reaping, the escalation branch.

**Where to add X.** New per-session background loop → spawn from
`spawn_session_handle` next to the watchdog, hold `Weak` refs. · New close-time
behaviour → an `Epilogue`/`ClosePlan` arm in `close_learnings.rs` (exhaustive
match), not a branch in `close_session`. · New spawn knob → `seed_default_roster`
→ `participant_spawn_config` → `SpawnConfig`; never a new `sessions.*_id`
column (D8).

---

## C1. Internal MCP server — dispatch — `src/signaling/`

**What it does.** The in-process HTTP JSON-RPC MCP endpoint
(`/sessions/<id>/<agent>/<token>/mcp`) every spawned agent's `--mcp-config` points at.
Defines the 40-tool signaling surface, gates each tool by the caller's
`CapabilitySet` (resolved from `session_participants` by the URL's session+slug;
the URL also carries a per-spawn secret, checked in `server.rs` — C1-1 closed
`a4e5c00`), dispatches into the bridge (C2). Two extra localhost routes let the
git-hook subprocesses park approvals (`/hooks/pre-push`, `/hooks/tool-gate`).

| path | role | size |
|---|---|---|
| `src/signaling/mod.rs` | module wiring; `RESERVED_MCP_KEYS`; `parity` is `#[cfg(test)]` | S |
| `src/signaling/server.rs` | hyper server: bind/route (3 shapes), `CallerIdentity` from the URL (or the per-agent secret in `x-bot-hq-mcp-token` — the Codex form; the path decides when both are present), mcp-config render, hook routes (`/hooks/pre-push`, `/hooks/tool-gate`, `/hooks/posture` — the Codex gate's "may this caller edit?") | L |
| `src/signaling/jsonrpc.rs` | `dispatch` (initialize/ping/tools/list/tools/call) + `call_tool` (one flat match over 41 tools), capability gate, refusal rows, `PARITY_HOLD` (empty) | XL |
| `src/signaling/protocol.rs` | wire types + the 40 `ToolDescriptor`s; `gated_by()` derives the gate sentence from `required_for` | L |
| `src/signaling/response.rs` | shared HTTP/JSON-RPC response builders | S |
| `src/signaling/tool_args.rs` | shared string-arg helpers | S |
| `src/signaling/parity.rs` | TEST-ONLY oracle: pre-rc3 name gate vs the capability gate, every (tool, agent) pair | L |
| `src/signaling/webview_js.rs`, `src/signaling/webview/` (guard, context, mirror, click, type, scroll, press_key `.js`), `src/signaling/bridge/webview_lease.rs`, `frontend/src/lib/webviewSnippets.ts` (+ its `.test.ts`, the jsdom fixture) | Plan Batch 6 B (#109): the `webview_*` tools — snippet files included byte for byte (`compose`: `GUARD` bound beside an `(args) => result` action; the same string the jsdom fixture evaluates), `action_js`/`action_args` with the admitted `LeaseStamp`, `normalize_result` (a callback without an `outcome` → `unknown`), `EvalOutcome` (`Returned`/`Timeout` → `unknown`/`NoWebview`), the lease state (`LeaseState`, `LeaseHolder`: session, agent, token proof, deadline, generation); bridge: `queue_webview_eval` (`run_on_main_thread` + `eval_with_callback` on `main`, `#[cfg(test)]` override seam) awaited outside the lock, `webview_admit` (current credential required: `stale_credential`; free / holder / `leased`), `credential_changed_locked` (run by `register_mcp_token` on replacement and by `revoke_mcp_token` under the lease lock they take FIRST — token and lease change as one transition; drops the holder only if its proof is retired, bumps + mirrors; `webview_credential_changed` is the test seam for a late cleanup), `webview_lease_acquire` / `webview_lease_release` (generation bump + `mirror.js` queued under the lock, reply after the window's ack: `established`), `webview_republish_generation` (the reload recovery the dispatcher runs on `lease_lost` against a zeroed mirror), `webview_context` for the screenshot's sampled route/session; fixture: guards refuse with zero effects (route segment boundary, exact session, `no_match` without active-element fallback, `lease_lost`, `lease_expired` with the generation unchanged, monotonic mirror) | S |
| `src/signaling/web_search.rs` | `web_search` via hidden Tauri webviews behind `SearchSurface` (faked in tests): one process-global permit, a window of its own per engine attempt (`search-<n>`) closed by a drop guard even when the search is cancelled; no log line carries the query | M |
| `tests/signaling_test.rs` | raw-TCP end-to-end HTTP contract (routing, parse errors, notifications, `ask_user_choice` parks) | S |

**Entry points.** `start_signaling_server` (from `src/main.rs`) · `handle_request`
· `resolve_caller_capabilities` · `dispatch` → `call_tool` · `tool_descriptors()`.

**Seams (§14):** 7 + 15 (tool-gate hook ↔ `/hooks/tool-gate` — HTTP shape
duplicated, join UNPINNED), 12 (ask_user_choice trace), 16–17 (findings gate,
commit-message check), 29 (capability ↔ tool gate: DERIVED, PINNED).

**Gotchas → pointers.** Caller identity is the URL's session+slug PLUS a
per-spawn secret (`server.rs::mcp_token_matches`; audit C1-1, closed). Tool
descriptions are prompt text every agent reads — `no_tool_description_an_agent_
reads_names_an_agent` sweeps names AND two-of-them phrasing, and
`stop_and_phase_tool_descriptions_match_the_shipped_semantics` (round 7) pins
the halt/question/vote descriptions to D35/D37; the driver's `wire` module and
its exemptions are gone. Change what a tool requires ONLY in
`required_for`.

**Tests pin.** `every_gated_tool_names_the_capability_its_gate_reads` (derived),
`no_tool_description_an_agent_reads_names_an_agent`, the parity oracle, per-tool
dispatch tests, `check_commit_message_finds_forbidden_word`. Not pinned: webview
tool dispatch, unknown-tool refusal.

**Where to add X.** New tool → `ToolDescriptor` → `required_for` arm (if gated) +
`gated_by(...)` → `call_tool` arm → bridge fn; parity sweep auto-covers. · New
hook route → `handle_request` branch + `handle_*` fn (400 on missing fields, one
bridge method, outcome → status).

---

## C2. Signaling bridge — `src/signaling/bridge/`

**What it does.** `SignalingBridge` is the process-wide, session-agnostic hub the
tool handlers call into: parks tray items (question / approval gate) with an
in-memory oneshot + a durable `session_tray` row; flips the awaiting flag /
halts or latches the ring via per-session registries; fans out `SignalingEvent`s
over one broadcast (UI via `src/tauri_events/bridge_subscriber.rs`, the main.rs
control handler, the plugin proxy's `wait_for_change`); fronts storage for findings,
session docs, CL index/write/push, feedback, terminals. Everything per-session
lives in 14 registries on one struct (12 keyed by session id, 2 by `(session, agent)`).

| path | role | size |
|---|---|---|
| `src/signaling/bridge/mod.rs` | struct + 14 registries, `SignalingEvent` (17 variants), register/`unregister_session`, `notify_*` emitters, close-gate + retired-terms (advisory recap; persistent user actions listed separately), policy resolution, reviewer-override request | XL |
| `src/signaling/bridge/tray.rs` | `ask_user_choice_inner` (`kind = approval` for a host GATE = the ring's gate marker; `kind = request` for an agent's `request_approval` — tray, audited, no latch, round 12), `request_approval(_parked)`, supersede/withdraw (owner-scoped), `resolve_choice_confirmable`, `deliver_oob`, `emit_halt_row`/`mark_awaiting_user`, `request_phase_advance` | XL |
| `src/signaling/bridge/action_gate.rs` | `prepare_auto_publication` (enqueue-only hook/MCP disposition, live policy/roster checks and shared command lock); `park_gated_command` (dedupe/stronger approval) / `execute_gated` (`tool_gate::run_in_repo`), `gate_status`; the outward-review hold (coverage over the rows the reviewer RECEIVED, queue + settlement, gate-scoped finding veto); `run_reviewed_auto_publications` (background claim/run after review, never inside pump completion) | L |
| `src/signaling/bridge/direct_commands.rs` | authenticated direct-command admission on the issuer's incarnation/epoch; checked spawn, shared-interrupt cancellation and grace, bounded attributed outcome notices; no approval ledger | M |
| `src/signaling/bridge/outward_body.rs` | what an outward command publishes: quote/wrapper-aware `is_outward` (env assignments, `env`/`command`/`sudo`, `sh -c`/`eval`), per-subcommand body-flag table `extract`; refuses shell-computed, stdin, same-command-written and unknown-file-flag bodies; `gh_publish` (the one `gh issue|pr create|edit|comment` an approved command makes, or why it has no read-back); `commands_run` (group K's matcher input); `single_read_command` + `write_word` (what the reviewer's `read_gate` accepts) | M |
| `src/signaling/bridge/prod_read.rs` | group K's `prod_read`: `check_sql` (reads only; a whole-line `\d…`/`\x`; refuses what it cannot parse), `build_command` (`psql -1 -f -` under `default_transaction_read_only=on`, no password), `password` (`password_file`, or `password_var` parsed from `env_file`), the bridge method (park, reviewed like a listed read, `exec_kind = prod_read`) | M |
| `src/signaling/bridge/readback.rs` | an approved publish read back (feedback #57 #60 #97): `object_from_stdout` (checked URL parts only), `read_command` (`gh api --method GET`), `compare` (only the body's end trimmed), `read_back_publish` (the result row's line; one retry for an edit; a PR's closing references), `live_edit_section` / `live_body_sha` (a queued edit's diff against the live body, and its hash re-checked at approval, 0088); reads run through the gate shell; `set_gh_program` is the test seam | M |
| `src/signaling/bridge/findings.rs` | `eyes_flag`/`approve`/`disposition`/`check_open_findings` + reviewer-down gate + override | M |
| `src/signaling/bridge/session_docs.rs` | doc write (phase-keyed, `-eyes` twin), search, read, archive-on-rewrite (cap 50) | M |
| `src/signaling/bridge/turn_digest.rs` | the reviewer's turn digest (feedback #76 + #61): `ClWriteRecord` log (`log_cl_write`, cap 200), `DigestCursor`, `turn_digest` (peers' CL + doc writes, gates answered, running gates re-listed when finished) → `TurnDigest` the ring prefaces the first page with; `commit_turn_digest` on landing; `render_digest` (newest 30 / 6,000 bytes) | S |
| `src/signaling/bridge/terminal_tools.rs` | `terminal_exec`/`terminal_read` over the PTY registry + Tool-Gate parity | M |
| `src/signaling/bridge/feedback.rs` | `file_feedback` | S |
| `src/signaling/bridge/cl_facade.rs` | `cl_index_search`/`cl_retrieve`/`cl_stale_refs`/folder/register/`cl_rescan` (insert-only project registration and orphan recovery; database failures propagate) | L |
| `src/signaling/bridge/cl_write.rs` | `cl_write_file` + `cl_edit_file` + `cl_write_file_if_unchanged` (a replace that lands only over the body its writer read, or only where there was no file; refusals start with `CL_WRITE_CONFLICT`; for the native area, whose writers have no session row) over one guarded `write_cl` path (`WriteOp`), all under `LIBRARY_GIT_LOCK`: path guards, atomic write, shrink guard, explicit retirement declarations (`declared_retirements`, #119), `snapshot_outside_changes` (other pending changes, their own commit), the replace guard (`dropped_lines`, git blame from the session's last full write), `git_version_library` (the target alone, subject names agent + session + kind), `changed_lines`, push trigger, `sweep_project`; `save_user_edit` (the app's own save, committed as `(user)`) | XL |
| `src/signaling/bridge/cl_push.rs` | secret scan of tracked files, then `git push` of the library; `LibraryPushSeen` is what the last attempt came to (kind, time, one bounded line without credentials), kept by the bridge for whoever shows the library's backup (`SignalingBridge::library_push_seen`) | M |
| `src/signaling/bridge/cl_refs.rs` | code refs + sha256 | S |
| `src/signaling/bridge/cl_staleness.rs` | CL body claims vs repo (P4) | M |
| `src/signaling/bridge/util.rs` | `walk_cl_dir`, `split_into_atoms`, `extract_description`, OOB body | L |

**Entry points.** `SignalingBridge::new_with` · `ask_user_choice_inner`
(`is_approval = approval.is_some()` is the only authoritative gate signal at park
time) · `resolve_choice_confirmable` → `deliver_oob` · `emit_halt_row` ·
`notify_ring_gate` / `notify_ring_user_message` / `notify_ring_stage` ·
`unregister_session` · `cl_write_file`.

**Seams (§14):** 12–14 (tray/halt/gate — the gate LIFT `notify_ring_gate(false)`
is UNPINNED and its cut wedges the ring for the process lifetime), 15, 16 (open-
blocking predicate restated 3×), 21–22 (CL write chain PINNED end-to-end; push
after write), 24 (attention dedupe UNPINNED).

**Gotchas → pointers.** Restarting the app severs live agents' signaling tools
(CL `conventions.md`). Only `RefusedSecrets` push outcomes reach chat; other push
failures are log-only. `unregister_session` leaks `session_sequencer`,
`turn_passes`, `agent_rpc_seen`, `pending_override_requests`,
`session_reviewers`, `session_attention` (audit C2-1). Known-flaky:
`ask_user_choice_auto_supersedes_reask_same_prompt` (sleep-coordinated).

**Tests pin.** halt reaches the ring / a question does not; a declared halt
halts + a user message releases (`a_parked_question_halts_the_ring_and_a_user_message_releases_it`
is named for the pre-D35 behaviour; it calls `mark_awaiting_user`); any approval opens a gate; parks immediately; OOB
fallbacks (receiver dropped, reopened session); gate execute-once + post-restart
execute (`action_gate.rs`); dedup/raise + reviewer-down decision (`findings.rs`);
slug collapse, archive-on-rewrite, append (`session_docs.rs`); traversal, atomic
write, git versioning, push-unless-credential, close-gate flags (`cl_*`).

**Where to add X.** New `SignalingEvent` → variant → `notify_*` fn → arm in
`src/tauri_events/bridge_subscriber.rs::route` + `EVENT_NAME` const in
`src/tauri_events/types.rs` → `useTauriEvent` in `frontend/src/Providers.tsx` →
store/query invalidation → seed from `get_session_runtime` if it must survive a
missed event; if `main.rs` must react, add an arm to its control consumer AND its
filter. · New tray-parking tool → protocol + gate → `ask_user_choice_inner(...,
approval_ctx, ...)` — pass `Some(ApprovalContext)` ONLY if it must halt the ring,
options exactly `["Approve","Reject"]` if it is a gate.

---

## D. External MCP server — REMOVED

The bearer-token driver server (`src/signaling/external_*.rs`, 20 tools) was
deleted on 2026-08-17 (`d0661b4`) when the external driver was demoted to a
future plugin (ARCHITECTURE §The external driver — REMOVED). `wait_for_change`
survives in `src/tauri_cmd/plugin_api.rs` for the plugin proxy; the round-7
`session:created` wiring is in `AppState::notify_session_created`.

---

## E. Policy enforcement — `src/policy/`

**What it does.** Two layers: agent-facing MCP tools are the primary path
(`check_commit_message`, `action_gate`, `check_open_findings`, …) and installed
git hooks + a per-agent PreToolUse hook are the mechanical backstop that fires
whether or not the agent remembered. `Policy` = resolved rules (forbidden commit
words, push/force-push gates, per-action approvals; general → project → session
snapshot, REPLACE not merge). The Tool Gate = a global keyword→gate/auto-allow
substring matcher over Bash calls.

| path | role | size |
|---|---|---|
| `src/policy/mod.rs` | `Policy`, `resolve_at_root`/`merge`, `first_forbidden_word`/`contains_word` (one impl, word-boundary, case-insensitive), prompt block render, `write_config_atomically` (the one temp+rename config writer: policy YAMLs, `tool-gate.json`, the hash cache) | L |
| `src/policy/hooks.rs` | `policy-check` CLI: commit-msg / pre-commit (forbidden words on added lines + immutable-migration guard + EYES findings gate) / post-commit / pre-push (the EYES findings gate again, then `decide_push` HTTP round-trip; the prompt names the PUSHED refs from git's stdin lines — `parse_push_updates`/`pushed_ref_names`, read once and lazily — HEAD only as fallback) / tool-gate (PreToolUse: the zsh trap first, then keywords → `park_gate` / `review_auto_gate` over the authenticated enqueue-only route) / shell-lint (the read-only posture's PreToolUse: the zsh trap only, silent on a pass) / handoff-due (both postures' PreToolUse, every tool: the mid-turn handoff reminder as `additionalContext`, never a permission decision; B1e) / codex-gate (the Codex connector's ONE PreToolUse hook: posture from `/hooks/posture`, then the read-only deny list or the Tool Gate — FAIL CLOSED on a missing session id, an app that is not running or an unknown caller, because on Codex nothing stands behind it); `install_hooks`; `check_findings_gate` on its OWN read-only sqlite, over storage's `OPEN_BLOCKING_FOR_SESSION` predicate | XL |
| `src/policy/hook_phases.rs` | feedback #121: the Codex gate hook's breadcrumb record (`PhaseRecorder`: one JSON file per invocation under `.local/hook-phases/<session>/<agent>/`, written before the payload is read, rewritten per phase, removed on exit) and the host's `diagnose` (same-turn records in Codex's `startedAt`/`durationMs` window; no shared invocation id, so nothing is attributed: one overlap shown with ownership unconfirmed — startup gap, each recorded phase, last recorded phase, pid liveness as an observation — several listed as unknown, none as missing evidence; records kept, stale ones swept) | S |
| `src/policy/data_reads.rs` | group K: a project's `production_reads` / `staging_reads` lists (`Policy`) matched where a command RUNS (`match_command` over `signaling::commands_run`: the tool, whole middle words in order, the last word anywhere inside a word incl. `NAME=` prefixes; flag words are spelling) — what parks a data read for approval | S |
| `src/policy/presets.rs` | starter Tool-Gate keywords + commented starter general-policy YAML + `backfill_offers` (offer keys for pre-0077 installs; arm only when key AND config file are absent) | S |
| `src/policy/read_only_rules.rs` | ONE deny list for a role without `edit_files`, two enforcers: `claude_disallowed_tools` renders claude-code's `--disallowedTools` (the verb tables `GIT_BRANCH_WRITE_VERBS` / `GH_*_WRITE_VERBS` / `GIT_DENIED_NOUNS` live here), `command_denial` decides the Codex hook's refusals over every command a line RUNS (`signaling::commands_run`) past git/gh global options and wrappers (`xargs`, `timeout`, `env`, …), `tool_denial` for the file-editing tool names of both connectors | M |
| `src/policy/tool_gate.rs` | keyword list resolution (session snapshot → global), `match_keyword` (substring, gate wins), `run_in_repo` in the AGENT's shell (`gate_shell`: `$SHELL` if POSIX-family, else zsh→bash→sh — macOS bash is 3.2 and dies on heredoc-in-`$()`) | M |
| `src/policy/command_run.rs` | Unix host-command ownership: unreaped leader, concurrent output capture, cancellation/graceful group shutdown (SIGINT, 2 s, SIGTERM, 2 s, SIGKILL), exit-reaper registration and ordered final reap; Windows retains the shell-only fallback in `tool_gate`. `tool_gate::run_in_shell_with_spawn`'s pre-exec resets SIGINT/SIGQUIT to default beside `setsid` (a process started as a shell background job inherits them ignored and a shell cannot trap an ignored signal; the app's own SIGINT handler already covers SIGINT for commands spawned after startup, the test binary had no such handler — #129); `inherited_sigint_fixture` + `a_launcher_that_ignores_sigint_still_lets_a_gated_command_trap_it` pin it in a subprocess started with SIGINT ignored | M |
| `src/policy/session_policy.rs` | `.local/session-policies/<sid>.yaml` snapshot write-if-absent (enforced by the caller) / read / the boot purge of closed sessions' files (open ones survive a relaunch) | S |
| `src/policy/shell_lint.rs` | the zsh `"$var:x"` trap (feedback #96): `check` (a scanner over quoting, `$(…)`, backticks, `${…}`, heredocs; fail-open on what it cannot follow) → hits + the braced command; `refusal`; `agent_shell_is_zsh` (the CLI's own order), `zsh_trap(shell, command)`. Called by the Tool Gate hook (first), `policy-check shell-lint` (the read-only posture's hook), `action_gate` and `terminal_exec`; its table is re-measured against the installed zsh by a test | M |
| `src/policy/violations.rs` | append-only `violations.jsonl` (unbounded) | M |
| `src/policy/audit.rs` | policy-file tamper detection (sha256 cache) | M |
| `src/policy/secret_scan.rs` | the one secret scanner (F10): `find_secrets` spans, `redact` / `redact_string` / `redact_counting` (`[redacted: <what>]`), plus the credential-shaped content/filename scan for the CL push. Where each store redacts: ARCHITECTURE.md §Secret redaction | M |

**Entry points.** `hooks::run_cli` (from `src/main.rs`; the CLI catch-all turns
every internal `Err` into exit 0 — audit E1) · `install_hooks` (at session spawn
+ `bot-hq install-hooks`) · `run_tool_gate` → `park_gate` → `/hooks/tool-gate` ·
`check_findings_gate` · `tool_gate::{resolve_keywords,match_keyword}`.

**Seams (§14):** 6 (spawn env → hooks, pinned at both producers — seam table), 7/15 (PreToolUse
hook → HTTP park), 16 (findings gate: hook enforces only open-blocking rows; the
reviewer-down branch lives only in the MCP tool), 17 (`check_commit_message` ↔
commit-msg hook: ONE fn).

**Gotchas → pointers.** CL `notes.md` "The commit hooks (load-bearing)": whole-word
+ case-insensitive matching means writing the real forbidden footer anywhere
self-blocks your commit; the Tool Gate also matches quoted text inside the
command (issues.md #12); hooks run without a tracing subscriber; hook subprocess
reads sqlite READ-ONLY + fail-open. Immutable-migration guard escape:
`BOTHQ_ALLOW_IMMUTABLE_EDIT=1`, never `--no-verify`.

**Tests pin.** `added_lines_only`, immutable violations, force detection, push
response classification, `tool_gate_exit`, findings-gate query through the real
`Storage` writer, forbidden-word boundaries. Not pinned: `run_pre_push` with a
session present (`ask` → HTTP → exit code).

**Where to add X.** New forbidden-word-style check → `Policy` field → prompt block
→ `run_commit_msg`/`run_pre_commit` → `check_commit_message` (keep the 3 sites on
`first_forbidden_word`). · New hook kind → `HookKind` + `run_cli` arm + handler +
`install_hooks` loop. · New Tool-Gate caller → reuse `resolve_keywords` +
`match_keyword`.

---

## F. Storage — `src/storage/`, `migrations/`

**What it does.** The sole persistence layer: `Storage` owns one `SqlitePool`
(8 connections, foreign keys on, WAL journal — readers never block writers); every other
area reads/writes through it. `Storage::open` first rewrites `_sqlx_migrations`
checksums a CRLF-checkout build stamped (`repair_crlf_migration_checksums`), then
runs `MIGRATOR` — the embedded set with every `sql` normalised to LF before its
checksum, so the digest is a property of the text, not of the checkout (the
1.0.0→1.0.1 Windows brick); migrations
are immutable once applied (hook-guarded), highest `0078`, `0056` deleted after
being applied (affected DBs were hand re-stamped — rc3 audit F2; never delete an
applied migration again, add a forward no-op). One timestamp helper
(`now_utc()`, RFC3339-Z) is meant to be bound by every write.

| path | role | size |
|---|---|---|
| `src/storage/mod.rs` | `Storage::open`/`memory`, pool, the LF-normalised `MIGRATOR` (the crate's one `sqlx::migrate!`) + `repair_crlf_migration_checksums`, generic CL search | M |
| `src/storage/row_types.rs` | shared `FromRow` structs/enums (Message, Session, Finding, …) | M |
| `src/storage/time.rs` | `now_utc()` | S |
| `src/storage/sessions.rs` | `sessions` CRUD, `reopen_session`/`archive_session`, spawn-model/effort columns, halt slot (`declare_session_halt`/`clear_session_halt`), boot orphan sweep | M |
| `src/storage/participants.rs` | roles · session_participants (roster seed/invite, labels, colours) · turn cycle (`next_active_participant`, `set_current_turn`, done votes, `round_number`) · cursors + deliveries (`commit_delivery`, `unread_for_participant`/`channel_page`, `UNREAD_BATCH_LIMIT`) · channel wire (`post_to_channel`, envelope) — six clean extraction seams | XL |
| `src/storage/messages.rs` | `messages` insert/read: since-id watermark (`messages_for_session`, unbounded), the chat's tail page (`messages_tail`), the spin-detection read (`participant_text_since`); the three production SQL strings are fns (`messages_since_sql`, `messages_tail_sql`, `participant_text_since_sql`) EXPLAINed by tests | M |
| `src/storage/tray.rs` | `session_tray` (questions/approvals/gated commands), `pending_gate_ids`, `active_close_card` / `insert_close_card` (archive intent persisted before review), purge, closed/orphan withdraw | M |
| `src/storage/findings.rs` | EYES findings CRUD + `count_open_blocking_findings` | M |
| `src/storage/session_docs.rs` | per-session IPAV docs + archives | M |
| `src/storage/session_history.rs` | caller-scoped channel/human-ledger pages and UTF-8 byte chunks, encoded reply bounds, no cursor/receipt mutation; consumed by the `session_history` MCP dispatch | S |
| `src/storage/application_control.rs`, `src/signaling/bridge/application_control.rs`, `src/signaling/bridge/application_admin.rs`, `src/signaling/bridge/control_claim.rs` | explicit controller authority, current-role revocation and application audit; cross-session reads, answer/send, lifecycle, dialog-backed creation, configuration administration and delegated roster claims | S / M |
| `src/signaling/bridge/control_claim.rs` | delegated decision claim: HTTP credential proof, current-role check under the writer lock, source/target Pause tickets and exact choice hash (0109) | M |
| `src/storage/control_events.rs`, `src/signaling/bridge/control_events.rs` | Plan 5c-1: the control-event journal (`control_events`, 0112) a controller pages with `app_control events` — storage: insert, forward page (`next_since_id` = last id scanned, `truncated` on a retention gap), retention sweep, reconciliation queries; bridge: ONE task on the `SignalingEvent` broadcast mapping each variant to a row or nothing, `journal_restart` + identity-deduped reconciliation of every pending decision/standing halt at start (no time cutoff), `journal_gap` on a lagged receiver, markers surfaced whatever the page filters, activity dedupe, controller-presence gate for the chatty kinds | S / M |
| `src/storage/control_watches.rs`, `src/signaling/bridge/control_watches.rs` | Plan 5c-2: a controller's watches (`control_watches`, 0113) — storage: upsert (retry keeps the cursor), one-shot wake claim, explicit monotonic ack, boot/exclusion queries, conditional halt clear by `halt_id`; bridge: `watch_matches` (own session never, controller sessions excluded by default, attention kinds by default, own-caused and `watch_wake` rows never), the `WatchEngine` the journal feeds (arm once; `try_fire` = decide → claim (or resume under the `wake_attempt_at` lease) → notice once, transactionally with its link → `admission` again at the release boundary → clear only the decided halt → ring `HostWake`; the ring's `watch_wake_consumed` is the delivery, `watch_wake_withheld` hands the claim back; `rearm_from_cursor` pages to the journal's end; `rearm_all` at start / gap / scheduler tick; `WAKE_MIN_GAP` rate limit), the `app_control` watch/ack/unwatch/watches handlers, `rearm_watches_for` on ring registration, `retry_all_watches` on the tick; `core::sequencer::SequencerCommand::HostWake` is the ring's side (validates the claim, grant and its own delivery receipt first — an unreadable receipt withholds; dropped under Pause, withheld by a live turn / gate / standing storage halt; reports delivery only on the notice's receipt after the deal; callbacks fenced by the attempt stamp) | S / M |
| `src/signaling/bridge/peer_relay.rs` | Plan Batch 6 A: `send_session_message` / `session_message_status` — attributed peer text into another session under the opt-in `message_sessions` grant (`granted_actor_on` is the controller's two-sided check for ANY slug; `ControlClaim.grant` + `relay_ticket`/`reverify_on`): body `Message from <slug> of <session> (relayed peer text, not a direction):` + every peer line quoted (`relay_body`; never `Delegated`), `delegated_messages` key `relay:<request_id>` hashed over the labeled body, controller-holding targets refused until `sessions.accepts_relay` (0114; `app_control admin set_session_relay`, Tauri `get_/set_session_accepts_relay`, `storage.set_session_accepts_relay`), the lane budget (`RELAY_LANE_BUDGET` = 3 relays per sender→target since the last `origin='user'` row in the sender's session) and the per-(sender, target) gap (`relay_min_gap_secs`, `RELAY_MIN_GAP` 60 s), receipts for own rows only, `summon_for_message` shared with the controller's `send`; audited as `peer_send` / `peer_message_status` | S |
| `src/storage/gate_results.rs` | gate resolution receipts (0106), one-time MCP notices, per-participant compaction mirrors; actual delivery proof persists separately from telemetry retention | S |
| `src/storage/user_words.rs` | `session_user_words` (0092): the user's own words, recorded by the caller that knows whose they are (`core::Authored`, the tray answer), mirrored to the words file the compaction hook prints | S |
| `src/storage/activity_events.rs` | activity transition ledger (read only by tests + boot sweep) | S |
| `src/storage/gc.rs` | boot-time retention purges for the five append-only telemetry tables (`participant_deliveries`, `context_readings`, `retrieval_events`, `cancel_events`, `cl_reads`), run by `main.rs` beside the tray/activity sweeps; `messages` is deliberately not swept | S |
| `src/storage/cancel_events.rs` | Stop/interrupt escalation ledger + the press-time `PressSnapshot` (0086: holder, turn age, tools in flight, last tool, last event) | S |
| `src/storage/retrieval_events.rs` | `cl_retrieve` telemetry | S |
| `src/storage/context_readings.rs` | per-turn context-window readings (P7) | M |
| `src/storage/feedback.rs` | agent-filed bot-hq feedback | S |
| `src/storage/models.rs` | `models` registry (incl. `claude_config_dir`, 0090) + `app_settings` kv | M |
| `src/storage/codex_hook_trust.rs` | `codex_hook_trust` — exact reported key/hash cached under the selected credential home (0103); `codex_hook_trust_candidates` supplies same-home rows for physical-file matching on probe failure (#120) | S |
| `src/storage/participant_changes.rs` | Durable roster-change intent (0107): revision/selection validation, one pending/applying request per session, idempotent request IDs, claim/cancel transitions; completion delegates to transactional mutation/recovery | M |
| `src/storage/helpers.rs` | durable helper IDs/results, grant revalidation, once-only transcript append and restart cancellation; migration 0111 | S |
| `src/storage/participant_mutations.rs` | `prepare_participant_change` snapshots and appends/disables/resets atomically; initial invite frontier, frozen spawn inputs and delivered cursor, `publish_participant_spawn` (metadata + applied status under preparation revision/frontier), owned-field rollback, cold-start recovery, and close/reopen settlement; caller must hold the ring boundary | M |
| `src/storage/account_marks.rs` | `account_marks` — the advisory usage-limit mark per Claude account (config dir + organisation, 0091) | S |
| `src/storage/agent_config.rs` | `agent_configs` — read by the spawn chain. Its `emma\|brian\|rain` CHECK made it unreachable for every rc3 role slug until 0060 rebuilt the table without it; the test that pinned the refusal now pins the acceptance | S |
| `src/storage/projects.rs` | `projects` registry, insert-only `ensure_project` for indexing without changing custom metadata, CL path resolution | M |
| `src/storage/plugins.rs`, `src/storage/plugin_kv.rs` | plugin registry + per-plugin kv | M / S |
| `src/storage/cl_index.rs`, `src/storage/cl_atoms.rs` | CL index/folders/reads; FTS5 atoms + `cl_retrieve` | M / M |
| `migrations/` | ordered append-only SQL migrations (0056 absent) | — |
| `tests/storage_test.rs` | cross-cutting smoke: empty-DB migration, tray scoping, message since-id, session close/list, config round-trips | M |

**Entry points.** `Storage::open` · `now_utc` · `next_active_participant` ·
`commit_delivery` · `channel_page` · `post_to_channel` · `insert_message` ·
`declare_session_halt` · `pending_gate_ids` · `cl_retrieve`.

**Seams (§14):** 8 (ring ↔ roster, PINNED), 9 (`commit_delivery`), 16 (open-
blocking predicate ↔ hook query), 21 (CL index after write), 30 (boot sweeps).

**Gotchas → pointers.** CL `conventions.md` §Migrations (immutable; DB reset
2026-08-12; re-stamp is the sanctioned escape) and the memory note on edited
migrations. `sessions.{brian,rain}_*` and `rain_enabled` are GONE (migration 0060 — nine
columns dropped, two renamed to `slot0/slot1_model_at_spawn`); `messages.author`
survives as a plain slug string, its CHECK and its `Author` enum both deleted. Heaviest callers: `src/core/sequencer.rs`,
`src/signaling/bridge/tray.rs`, `src/core/pump.rs`.

**Tests pin.** ring order/skip rules, done-vote reset, roster byte-parity, prose
migration provenance (0046/0048/0049 oracles), 0078's CRLF→LF prose fold with
`updated_at` untouched (`role_prose_line_endings`), delivery/cursor invariants,
200-row paging (`participants.rs`); halt slot + orphan sweep shapes (`sessions.rs`); tray
sweeps; reopening a file DB stamped by a CRLF build, and that a genuinely edited
migration is still refused (`mod.rs`, `migration_checksum_*`). Not testable
today: upgrading an EXISTING DB across a migration revert.

**Where to add X.** New table → `migrations/00NN_*.sql` (+ index matching the
query) → `row_types.rs` struct → `storage/<table>.rs` `impl Storage` + `mod` in
`mod.rs` → make something other than a test READ it. · New participant column →
migration → `PARTICIPANT_COLUMNS` const + `participant_from_row` + struct (+
`insert_roster` if invite-frozen). · Timestamps → bind `now_utc()`, never inline
`datetime('now')`. · New role-prose migration (the 0046…0075 pattern, `UPDATE …
WHERE description_prompt = '<previous prose>'`) → gate CR-insensitively
(`REPLACE(description_prompt, char(13), '') = '…'`), not byte-exact: databases the
CRLF builds wrote (Windows ≤ 1.0.0, and the dev DB) hold CRLF prose — the
checksum repair rewrites stamps, never table contents — so an LF-literal gate
silently skips them and leaves those users on the old prose. (0078 folds the
rows the CRLF builds wrote back to LF once and, migrations applying in version
order, runs before any later reseed — so on every shipped upgrade path the gate
is redundant; keep it anyway: it costs nothing and still fires if CR ever
reaches the column by a path 0078 did not see.)

---

## G. Host shell + Tauri command/event layers

**What it does.** `src/main.rs` is the boot sequence: CLI arms (`policy-check`,
`install-hooks`, `export-bindings`) short-circuit before the GUI; otherwise data
dir → logging → single-instance lock → tokio → `Storage` + boot sweeps →
bridge + internal MCP + llm proxy → `CoreAppState` → signal
reapers → bindings export → plugin registry seed → Tauri builder (`.setup`:
subscriber, fs watcher, control-event consumer, heartbeat sweep). The GUI path
runs inside `run_gui`; any `Err` before Tauri's event loop goes through
`report_startup_fatal` — an ERROR log line when logging is up, plus a native
dialog carrying the chain and naming the logs dir (qualified when logging never
came up); the dialog is skipped on a non-interactive Windows window station
(`window_station_flags`, so an SSH/service/scheduled-task launch cannot hang on
an unseen `MessageBoxW`) and by `BOT_HQ_NO_STARTUP_DIALOG=1`. `src/tauri_cmd/*`
are thin `#[tauri::command]` wrappers (101 commands on 2026-08-17, all listed in
`src/tauri_specta_gen.rs`); `src/tauri_events/*` turn `SignalingEvent`s into typed
Tauri events (`BatchEmitter` coalesces messages, 50 ms / N=20, since_id) plus the
fs watcher (`cl:changed`, `session:worktree_changed`, `plugin:assets_changed`).

| path | role | size |
|---|---|---|
| `src/main.rs` | boot, CLI arms, control-event consumer (`SessionCloseRequest`/`HaltAcked`→`halt_declared`/`StagedDeliveryDue`→`deliver_staged`/`AgentAdvancePhase`), heartbeat sweep, logging, fail-loud startup reporter (`run_gui` → `report_startup_fatal`, `StartupState`); the menu bar's wiring (`src/menu_bar.rs`): the slot, the main window's `CloseRequested` (held back and the page asked with `menu-bar:hiding`, only when the owner says `Hide`; nothing is hidden there), the owner made at setup on macOS, the icon's menu heard once, `RunEvent::Reopen` (`menu_bar::reopened`: an asking to hide is taken back on every click on the Dock, and the main window shown when none is to be seen), and every way out (the loop's exit, the signals) saying so to the slot first | XL |
| `src/lib.rs` | crate root | S |
| `src/paths.rs` | data-dir resolution, first-run init, legacy layout migrations (v0→v1→v2), `LockGuard` (PID, steals stale), legacy custom-instruction seeds | L |
| `src/tauri_specta_gen.rs` | `collect_commands!` (the ONLY registration; an omitted command compiles but is unreachable) + TS export | M |
| `src/process.rs` (also `descendants`/`kill_process_tree`: the `ps` walk and children-first SIGKILL the Codex driver uses on its own app-server at an interrupt deadline and at teardown) | the ONE constructor for child processes (`command` / `tokio_command`): `CREATE_NO_WINDOW` on Windows, so the GUI-subsystem release exe (1.0.9, `main.rs`'s `windows_subsystem`) never opens a console window per child; plain `Command::new` elsewhere. A raw `Command::new(` in production code fails `tests/no_raw_spawn_test.rs`. The terminal tab's ConPTY `CommandBuilder` is not a `Command` and stays as it is | S |
| `src/appimage_env.rs` | strips payload-rooted entries ($APPDIR) from the env of everything bot-hq SPAWNS, under an AppImage launch only: structural rule (split on `:`, drop entries under the payload, remove the var if nothing survives) rather than a name blocklist, `PATH` never removed, no-op emitted when nothing was dropped. Exists because a Linux AppImage exports LD_LIBRARY_PATH/PYTHONHOME/PATH/GTK_* into every child, which hard-broke `git`-over-HTTPS, `curl`, `python3`, `flatpak` and Spectacle on Fedora 2026-08-25 — and made `gsettings` report the payload's GNOME defaults instead of the host's. Scrubbing in `AppRun` instead would strip the payload libs from WebKitWebProcess and re-break the EGL no-window bug | S |
| `src/text.rs` | `floor_char_boundary` / `ceil_char_boundary` — the byte-offset-to-char-boundary idiom every `&s[..n]` on arbitrary text must use (round 9: two panics — the stdout pump's log line and the PTY tail cut) | S |
| `build.rs`, `tauri.conf.json`, `capabilities/` | Tauri build/config; main-window ACL (unrelated to plugin gating) | — |
| `src/tauri_cmd/mod.rs`, `src/tauri_cmd/error.rs` | module list; `AppError` | S |
| `src/tauri_cmd/sessions.rs` | session CRUD/lifecycle, `resolve_participant_picks`, `list_session_participants`, `get_participant_system_prompt`, `get_session_runtime` (7-field snapshot the FE seeds from), respawn/cancel/resume, `reopen_session` (round 10: clears `closed_at`/`archived`/the halt slot, then spawns — `ensure_session_started` refuses a closed row on every other path), `close_session` | XL |
| `src/tauri_cmd/messages.rs` | `get_session_messages` / `broadcast_message` | S |
| `src/tauri_cmd/tray.rs` | choices/approvals/halts/staged responses (`stage_user_response`, `send_user_response`, `resolve_choice`, `discard_choice`) | M |
| `src/tauri_cmd/docs.rs` | session docs search, `compute_apply_diff` (git in `spawn_blocking`), `summarize_session_doc` (headless `claude -p`), `validate_model` | L |
| `src/tauri_cmd/findings.rs`, `src/tauri_cmd/feedback.rs`, `src/tauri_cmd/models.rs`, `src/tauri_cmd/updates.rs`, `src/tauri_cmd/telemetry.rs`, `src/tauri_cmd/terminal.rs`, `src/tauri_cmd/tool_gate.rs`, `src/tauri_cmd/notifications.rs` | thin wrappers (notifications = Windows ToastEnabled registry read; uncfg'd parser; terminal = open / input / resize, and `terminal_snapshot`: any terminal that is there, by its key, read anew without making or starting anything) | S |
| `src/tauri_cmd/files.rs` | `read_workspace_file` (path-guarded, size-capped): `allowed_roots` = repo (`Hidden::SecretClass` — `.git`, `.env*`, key/credentials files refused, `.github`/`.gitignore` viewable) + temp dirs + library + the session's claude-code `tool-results` dirs (`claude_tool_results_dirs`, all `Hidden::AllDotted`); deepest containing root wins | M |
| `src/tauri_cmd/roles.rs` | roles CRUD + capabilities | L |
| `src/tauri_cmd/policy.rs` | 3-tier policy get/set + `read_violations` (no limit) | M |
| `src/tauri_cmd/screenshot.rs` | NOT a command: `capture_main_window` helper for the `webview_screenshot` MCP tool | S |
| `src/tauri_cmd/cl.rs` | 20 CL commands (index/folder search, file/project CRUD, `cl_write_file` UI twin) — duplicates bridge helpers (tracked CL v2 consolidation) | L |
| `src/tauri_events/mod.rs`, `src/tauri_events/types.rs` | event-name consts + payload structs (every emitted name has a const, incl. the subscriber's `SESSION_RESYNC` / `SESSION_HALT_CLEARED` / `SESSION_STAGE_DELIVERED`) | S / M |
| `src/tauri_events/bridge_subscriber.rs` | `route()` SignalingEvent → emit; `Lagged` → `session:resync` | M |
| `src/tauri_events/batch_emitter.rs` | message coalescing + per-session watermark | M |
| `src/tauri_events/fs_watcher.rs` | notify watcher: CL dir + dynamic repo/plugin dirs (`WatchSet`: owner-keyed, one refcounted watch per root, every owner notified — round 11), 500 ms debounce, one rescan per project | M |

**Entry points.** `main` boot order above · `builder()` in
`src/tauri_specta_gen.rs` · `get_session_runtime` · `route()` · `flush_once` ·
`spawn_fs_watcher`.

**Seams (§14):** 10 (BatchEmitter hop PINNED), 13/18/20 (the main.rs control
consumer — UNPINNED, no harness; its match and its broadcast FILTER must list the
same variants), 23 (FE hand-mirrors of `SessionRuntime` / activity payload),
26 (`collect_commands!` completeness — UNPINNED), 27 (event names ↔ FE literals —
UNPINNED both sides), 30.

**Gotchas → pointers.** CL `conventions.md` Tauri v2 gotchas (event names allow
no dots; camelCase INPUT args; `Handle::enter()` in setup; no root
`package.json`; `cargo run -- export-bindings`). The FE calls commands by
snake_case STRING (`useTauriQuery`/`invoke`), not the generated `commands.*`
wrappers — grep snake_case when hunting dead commands. `bindings.ts` regenerates
on launch: keep it out of feature commits.

**Tests pin.** command set constructs + spot export; timer/watermark/flush
(`batch_emitter.rs`); route arms emit typed events; fs-watcher pure scoping;
paths migrations idempotent; `sessions.rs` "no Brian/Rain in any rendered
payload". Not pinned: `Lagged`→resync, N=20 immediate flush, the control
consumer.

**Where to add X.** New command → `#[tauri::command] #[specta::specta]` in the
domain file → `collect_commands!` → relaunch regenerates bindings → FE
`useTauriQuery("snake_name")`. · New event → struct + `EVENT_NAME` in `types.rs`
→ emit in `route()` or at the call site → one `useTauriEvent` line in
`frontend/src/Providers.tsx`. · New boot sweep → `main.rs` `block_on` block,
non-fatal `Ok/Err→warn!` shape.

---

## H. Plugins

**What it does.** Plugin runtime v1: static bundles served as sandboxed iframes
over `bhq-plugin://` (Windows: one `bhq-plugin.localhost` host, id as path),
talking to the host only via postMessage → `plugin_invoke_proxy` → a versioned
14-entry capability catalog (no Tauri ACL path). Consent-gated install,
heartbeat crash recovery, panel tabs, per-plugin CSP extras (shipped).

| path | role | size |
|---|---|---|
| `src/plugins/mod.rs` | architecture summary (accurate) | S |
| `src/plugins/catalog.rs` | `CATALOG` + `required_capability`/`is_dispatchable` bundling rules | M |
| `src/plugins/heartbeat.rs` | ping/pong Healthy/Slow/Crashed (5 s / 1 s / 3 misses) | M |
| `src/plugins/manifest.rs` | manifest schema/validate, CSP-extra-origins (`validate_csp_extra_origins`) | M |
| `src/plugins/registry.rs` | `PluginRegistry`: heartbeat + 4 sync caches the URI handler reads without awaiting the DB (the disk loader nothing read was deleted in round 9) | M |
| `src/plugins/serve.rs` | asset resolution with traversal/symlink guards (managed + linked), CSP builder | M |
| `src/tauri_cmd/plugins.rs` | install/reapprove/reinstall/update/list/enable/disable/uninstall/preview/heartbeat feed (`_inner` helpers testable without Tauri) | XL |
| `src/tauri_cmd/plugin_api.rs` | `plugin_invoke_proxy` → `check_plugin_grant` → `dispatch` (one arm per catalog command; `spawn_session`, `plugin_session_*` ownership-fenced) | L |
| `frontend/src/app/PluginHost.tsx` | live iframe mount: bridge, heartbeat, crash fallback, spawn-consent dialog | M |
| `frontend/src/app/PluginManager.tsx` | Plugins tab | L |
| `frontend/src/app/PluginPanel.tsx` | route wrapper | S |
| `frontend/src/lib/pluginBridge.ts` | host-side postMessage validation/dispatch (spawn fails CLOSED without a confirm channel) | M |
| `docs/PLUGINS.md` | author contract (`api_version` 1) | — |
| `examples/hello-plugin/manifest.json`, `examples/hello-plugin/index.html`, `examples/hello-plugin/bhq-sdk.js` | template + integration fixture | — |

**Seams (§14):** 25 (invoke → grant → dispatch → kv — PINNED; catalog ↔
dispatch completeness fails LOUD, not silent).

**Where to add X.** New catalog command → `CATALOG` entry → `dispatch` arm (+
ownership fencing) → `docs/PLUGINS.md`. · New push topic → `PluginEventTopic` →
emit site in `PluginHost.tsx`. · New CSP directive → `CSP_EXTRA_DIRECTIVES` →
`CspExtraOrigins` → `build_plugin_csp` → docs.

---

## I. Claude config

**What it does.** Surfaces the user's real `~/.claude` config (skills, plugins,
hooks, CLAUDE.md, MCP, effort) that every agent inherits, with a read-only
inheritance lens per surface, explicit-Save write-back to the real
`settings.json` (the one sanctioned write outside `<data_dir>`), and a bot-hq
per-ROLE override layer merged into spawn `--settings`/env/mcp-config.

| path | role | size |
|---|---|---|
| `src/claude_config/mod.rs` | view types, `Inheritance` lens (7 surfaces) | M |
| `src/claude_config/reader.rs` | reads + resolves `~/.claude` → masked view (honours `CLAUDE_CONFIG_DIR`) | L |
| `src/claude_config/overrides.rs` | `ClaudeOverrides { all, per_role }` store (`<data_dir>/config/claude-overrides.json`), `resolve_agent_overrides`, `settings_fragment`/`env_vars`/`disabled_mcp` | M |
| `src/claude_config/writer.rs` | read-modify-write to `settings.json`, preserves unrelated keys | S |
| `src/tauri_cmd/claude_config.rs` | 6 thin commands | S |
| `frontend/src/app/ClaudeConfig.tsx` | Settings → Claude Config, 7 panes; skills/plugins/MCP write only `_all` (no per-role editor yet) | L |

**Seams (§14):** 4 (overrides → `--settings`/env — PINNED end to end; the
settings fragment reaches only edit-capable roles, env reaches all — pinned as
deliberate).

**Where to add X.** New overridable surface → `AgentOverride` field →
`settings_fragment`/`env_vars` → `Surface` variant + `inheritance()` arm → pane.
· Per-role editor for skills/plugins/MCP → mirror `AgentEffortOverride` +
`patchRole`.

---

## J. Frontend — session view + realtime plumbing — `frontend/src/`

**What it does.** The live session room (header roster, IPAV chat + doc panes,
halt/approval/tray answer surfaces, Stage/Send) and the realtime plumbing:
`Providers.tsx`'s `GlobalEventSync` turns backend `session:*` events into
TanStack Query invalidations + zustand store writes so every view stays live
without polling.

| path | role | size |
|---|---|---|
| `frontend/src/main.tsx`, `frontend/src/App.tsx`, `frontend/src/Router.tsx` | root, Providers→Router, route table | S |
| `frontend/src/Providers.tsx` | QueryClient + `GlobalEventSync` (22 listeners on 2026-08-18 → key invalidation + stores + the round-7 `session:stage_delivered` draft clear) + `onResync` fan-out + runtime backfill. `native:driver` reads the Driver's two reads one reading at a time: a change that is said while a reading is under way is followed by exactly one more, so a panel that is told of changes faster than it can read still shows them | M |
| `frontend/src/app/SessionView.tsx` | session container: header/roster, phase, halt/approval/chat/input orchestration, Stage delivery + tray-pick sync | L |
| `frontend/src/app/SessionContextTab.tsx` | session-scoped CL tree + lean editor | M |
| `frontend/src/app/SessionTerminalTab.tsx` | the session's Terminal subtab: the terminal pane over the session's shell, kept under the session's id (`terminal_open`) | S |
| `frontend/src/components/TerminalPane.tsx` | xterm.js over one terminal of the app's registry, whichever the caller's `open` answers with (a session's shell, a task's own terminal client). It listens for `terminal:output` BEFORE it opens; replays the snapshot with xterm's own answers muted; then writes only what is new of each piece (`lib/terminalStream.ts`), by the terminal's key, so nothing is shown twice and no query is answered twice; a missing piece makes it read the terminal anew (`terminal_snapshot`), at most `RESYNCS_IN_A_ROW_MAX` times in a row, and it never writes past a hole. Output that arrives before it can be written is kept (at most `EARLY_OUTPUT_MAX` chunks). `terminal_input`/`terminal_resize` go under the key. One pane is one opening: remount it by React `key` | M |
| `frontend/src/lib/terminalStream.ts` | `step(cursor, chunk)`: what a pane that stands at a place in a terminal's output does with a piece of it: skip (shown already, or of a terminal that was replaced), write (whole, or from where the pane stands), or resync (bytes before it never came, or a later terminal's beginning was missed). Pure | S |
| `frontend/src/components/ChatPane.tsx` | virtualised message list; owns `agent:messages:batch`; renders the compacted rows (a run of passes = one `PassLine`) | M |
| `frontend/src/lib/chatRows.ts` | `compactRows`: hides `pass_turn` call/result rows and folds consecutive pass lines (`PASS_NOTICE`, mirrored from `pump.rs`) into one row (feedback #13); `chatRows` (what the chat renders) also folds one participant's consecutive tool rows into a BURST of calls paired with their results (the 2026-10-19 visual pass) — each row parsed once, MCP text blocks joined, raster images as `data:` URLs | S |
| `frontend/src/lib/runningTool.ts` | `runningTool`: the busy participant's newest unanswered `tool_use` row, as one line (`describeToolCall`: the call's own `description`, else tool + main argument) — the composer's worker line shows it (feedback #79/#91); `system_prompt` separates runs, passive notices do not (#126) | S |
| `frontend/src/components/ChatInput.tsx` | compose / Stage / Send / Pause / Resume, `@`-mention picker | L |
| `frontend/src/components/ChatMessage.tsx` | one text / phase / notice row, and `MessageHeader` (the byline) — tool rows never reach it | M |
| `frontend/src/components/ToolBurst.tsx` | a burst as ONE line (`3 tools · Bash ×2, Read · 14s · 1 failed`, or a single call itself) with every named file's View link; opened, one line per call with its result's first line, a passed/failed/running mark, thumbnails for image results and the raw call behind "raw" | M |
| `frontend/src/components/DocumentPane.tsx` | Tray tab + I/P/A/V doc tabs + custom-document tabs (untagged docs, round 11) + Apply-tab colored diff (memoised `groupDiffByFile`); `DocArticle` shared by phase and custom docs | L |
| `frontend/src/components/HaltBanner.tsx` | HALT state + the SOLE `isApproval`/`isTrayItem` predicates; its tray pointer calls `onOpenTray` (SessionView → DocumentPane's `openTraySignal`) | M |
| `frontend/src/components/ClosedSessionBar.tsx` | what a CLOSED session shows in place of its composer: read-only history + the **Reopen** button (`reopen_session`) — the only path that revives an archived roster (round 10) | S |
| `frontend/src/components/ApprovalGate.tsx` | Approve/Reject gate replacing the input; an urgent gate's red frame + reason (feedback #52) | M |
| `frontend/src/components/ActionItemsPanel.tsx` | the dashboard's "Your action items" (feedback #89): `user_action` docs from every session until dismissed — Open (`/sessions/<id>?doc=<slug>`) and Dismiss (`dismiss_user_action_item`) | S |
| `frontend/src/components/ScheduledRuns.tsx` | the approved gates waiting for their run window (feedback #66a): when each runs (`runsLabel`, local clock, counts down), the command, and Cancel → `cancel_scheduled_gate` | S |
| `frontend/src/components/PendingTray.tsx`, `frontend/src/components/ChoicePrompt.tsx` | topbar bell; one tray question | S |
| `frontend/src/components/ContextMeter.tsx`, `frontend/src/components/SessionFindingsBanner.tsx`, `frontend/src/components/SessionPhaseChip.tsx`, `frontend/src/components/PhasePill.tsx`, `frontend/src/components/HealthDot.tsx`, `frontend/src/components/BacklogChip.tsx`, `frontend/src/components/RelativeTime.tsx` | badges/chips (BacklogChip = per-participant unread-backlog / starvation chip, threshold shared with the ring's anti-starvation summons; RelativeTime = an "x ago" `<time>` that re-renders on the shared tick, with the absolute local time in its title) | S |
| `frontend/src/components/ParticipantChip.tsx` | one roster participant in the session header as ONE nowrap unit (hue dot, the `ROLE · Model` label that opens its composed prompt, its badges as children) — the row wraps between chips, never inside one (the 2026-10-19 visual pass); `accountTagOf` is the short account tag (`default`, `acct-2`) a chip carries when the participants bill different accounts | S |
| `frontend/src/components/SpawnBadge.tsx` | latest confirmed runtime effort — reads `*_at_spawn`, independently of the chosen `effort`/`ultracode`; `spawn_knobs_recorded` hides unknown and legacy request-derived values (0116) | S |
| `frontend/src/stores/runtime.ts` | `SessionRuntime` hand-mirror + `busyBySlot`/`seedRuntimeStores` | S |
| `frontend/src/stores/activity.ts` | activity + per-slot busy, `isLocked` (D33) | S |
| `frontend/src/stores/driverSend.ts` | a message for a project's Driver, from the click on Send until the panel has shown what became of it (area O's, kept here with the other stores): `in_flight`, `unconfirmed` (no answer said whether it was taken: the attempt is kept whole, and the same text again asks about the same message for the conversation it was written for), `refused` (nothing was saved: the same text again is a new message), `taken`. It is outside the panel because the panel goes away with its page, and the message's id is what keeps it from being sent twice. In memory only | S |
| `frontend/src/stores/health.ts`, `frontend/src/stores/context.ts`, `frontend/src/stores/chat.ts`, `frontend/src/stores/trayStaging.ts` | agent health/attention; context occupancy; messages + watermarks; staged tray picks (D34) | S |
| `frontend/src/hooks/useTauriEvent.ts`, `frontend/src/hooks/useInvoke.ts` | event subscribe; `useTauriQuery`/`useTauriMutation` (snake_case names) | S |
| `frontend/src/hooks/useDragResize.ts`, `frontend/src/hooks/useFocusTrap.ts`, `frontend/src/hooks/useEscapeKey.ts`, `frontend/src/hooks/useListEditor.ts`, `frontend/src/hooks/useServerDraft.ts`, `frontend/src/hooks/useNow.ts`, `frontend/src/hooks/usePointerSwap.ts`, `frontend/src/hooks/useClampOverflow.ts`, `frontend/src/hooks/useDiscardGuard.ts` | small hooks (`useNow`: a clock for deadlines nothing announces — the needs-you view's temporary-halt wake, and `useSharedNow`, one 30 s tick every visible "x ago" label subscribes to; `usePointerSwap`: the dashboard's drag-to-swap on pointer events, because the Tauri webview never fires an HTML5 drop; `useClampOverflow`: the clamp-with-toggle the halt banner's recap and the gate's request share — a static char/line floor plus a measured `scrollHeight` check; `useDiscardGuard` + `useReportDirty`: the "Discard changes?" question before switching away from unsaved edits — the Roles rail, the session settings drawer, the Context tab's file list) | S |
| `frontend/src/hooks/useOsNotifications.ts` | needs-you → OS-notification escalation while unfocused (`session:pending_choice` + `session:awaiting_user` → queue → `planFlush`; lazy permission); an URGENT gate (`session:gate_urgent`, feedback #52) toasts at once, focused or not, and repeats every 10 min until `session:choice_resolved` (≤ 6), re-armed from the pending tray at mount | S |
| `frontend/src/lib/bindings.ts` | GENERATED by tauri-specta (`@ts-nocheck`); regenerates on app launch — never hand-edit | XL |
| `frontend/src/test-setup.ts` | jest-dom setup | S |

**Seams (§14):** 10 (batch → ChatPane), 12–14 (tray/halt/gate surfaces), 18
(Stage), 23 (hand-mirrored types — UNPINNED by construction; import from
`bindings.ts` where it already exports the type), 24, 27, 28.

**Gotchas → pointers.** NO horizontal scrolling, ever: every scroll container
pairs `overflow-y-auto overflow-x-hidden` (CL `conventions.md` §Design system).
Design tokens only (`frontend/tailwind.config.ts`). The `session:activity` payload
uses `slot0_busy`/`slot1_busy` slot names (renamed from the frozen agent names, `95a9124`). Rust enums wire out
as bare strings, so unions like `SessionActivity` are unavoidable mirrors.

**Tests pin.** slot wire (`Providers.test.tsx`, 3 of the listeners); header
roster, subtab mount-once, prompt/context dialogs (`SessionView.test.tsx`, no
Stage coverage); Stage/Send/Pause state machine, mention picker, lock gating
(`ChatInput.test.tsx`); byline + live-batch filtering (`ChatPane.test.tsx`);
tray attribution/discard/staging (`DocumentPane.test.tsx`).

**Where to add X.** New realtime event → const in `src/tauri_events/types.rs` →
emit → `useTauriEvent` in `Providers.tsx` (+ `_KEYS` const, fold into
`onResync`). · New per-session store → `stores/context.ts` shape + Providers
wiring + runtime backfill + `clearX` on `onClose`. · New command consumer →
`useTauriQuery`, import the return type from `bindings.ts`.

---

## K. Frontend — shell, dashboard, settings, shared atoms — `frontend/src/`

**What it does.** App shell/nav/footer health, the Dashboard (session list +
tiles + New Session dialog with the roster editor), all of Settings (Roles /
Models / Policy / Tool Gate / Violations / Feedback / Archive / Updates / Claude Config
tabs — Plugins is its own `/plugins` route), and the shared presentational atoms + roster/colour/time libs
every other FE area imports.

| path | role | size |
|---|---|---|
| `frontend/src/app/Shell.tsx` | nav shell, shortcuts, footer health dot | M |
| `frontend/src/app/PresetOfferCard.tsx` | one-time starter-offer cards (gates/policy, literal-'pending' rule) + the flag-keyed Dashboard banner | S |
| `frontend/src/app/Dashboard.tsx` | session list/filter/tiles + New Session dialog (`MAX_PARTICIPANTS = 4` dialog cap; backend 8) | L |
| `frontend/src/components/SessionTile.tsx` | one tile: health/phase/attention/Quickview | M |
| `frontend/src/app/Settings.tsx` | tab container (lazy-mount-then-keep); Policy/Archive/Updates live here | M |
| `frontend/src/app/RolesPanel.tsx` | role CRUD, capability grid, participation mode | L |
| `frontend/src/app/ModelsPanel.tsx` | saved-model registry + connection test | M |
| `frontend/src/app/SessionPolicyPanel.tsx`, `frontend/src/components/PolicyForm.tsx`, `frontend/src/components/GatedKeywordList.tsx` | session gear drawer; shared policy editor; gated keyword rows | M / S / S |
| `frontend/src/app/SessionRosterEditor.tsx`, `frontend/src/lib/participantChanges.ts`, `src/tauri_cmd/participant_changes.rs` | live add/remove/model/effort controls, checked request/status types, thin host worker commands; pending cancellation and durable status | M / S / S |
| `frontend/src/app/ViolationsPanel.tsx`, `frontend/src/app/FeedbackPanel.tsx`, `frontend/src/app/MeasurementView.tsx` | violations viewer; feedback triage; CL retrieval stats | M / S / S |
| `frontend/src/app/PromptcodesPanel.tsx` | Settings → Promptcodes: `{code, prompt}` pairs the composer's `/` picker expands (`app_settings` key `promptcodes`) | M |
| `frontend/src/components/UpdateBanner.tsx` | dismissible update banner | S |
| `frontend/src/components/DiagnosticsAskCard.tsx` | one-time diagnostics opt-in card (Shell chrome; both answers mark asked) | S |
| `frontend/src/components/ui/Button.tsx`, `frontend/src/components/ui/Card.tsx`, `frontend/src/components/ui/Chip.tsx`, `frontend/src/components/ui/Dialog.tsx`, `frontend/src/components/ui/field.ts`, `frontend/src/components/ui/Input.tsx`, `frontend/src/components/ui/SegToggle.tsx`, `frontend/src/components/ui/SettingsPage.tsx`, `frontend/src/components/ui/Skeleton.tsx`, `frontend/src/components/ui/Textarea.tsx` | base atoms (`SettingsPage.tsx` is the one Settings page frame — the scroller spans the panel so the scrollbar is at the window edge, the content one `max-w-6xl` column, `SETTINGS_PAGE_COLUMN` shared with Roles; `Chip.tsx` is the ONE status chip — a tone's 15% tint, 40% outline, `label-caps` — with `chipTone` for tinted non-chips and `SaveStateChip` for the editors' Unsaved/Saved; `field.ts` is `fieldClass`, the ONE boxed field shape of the 2026-10-19 visual pass that every data input, select and textarea takes (it replaced the underline-only `terminalInputClass` and the boxed `selectClass`); `Dialog.tsx` is the ONE `Dialog` (scrim beside the frame, title row with a close button, a body that scrolls on its own, a pinned footer; sm / md / lg) that every modal is built on (ConfirmDialog, New session and Add/Edit model at `lg` — the fixed viewport-clamped frame — the approval details, the TL;DR summary, the Context Library's register and action modals), and its `scrimClass`; `Skeleton` since round 11: the loading-rows idiom five panels spelled by hand; `Button` carries the house `rounded` and a focus-visible ring since round 11) | S |
| `frontend/src/components/icons.tsx` | THE hand-rolled SVG icon set — two bases kept deliberately (attribute-sized stroke 1.75 `Svg`; class-sized stroke 2 `ClassSvg`, the family moved in from the CL module in round 9); the near-twins `MemoryIcon`/`FileIcon` and `RescanIcon`/`RefreshIcon` await a visual decision | S |
| `frontend/src/components/Markdown.tsx`, `frontend/src/components/ErrorBanner.tsx`, `frontend/src/components/ConfirmDialog.tsx`, `frontend/src/components/SubTabButton.tsx` | shared atoms | S |
| `frontend/src/components/authorColor.ts` | label → hue class; D20 8-hue palette named by colour | S |
| `frontend/src/lib/participants.ts` | `ParticipantView`, label/slug/slot-key resolution, `isSpawnable` (stale mirror), runtime keys | M |
| `frontend/src/lib/effort.ts` | the effort model post-no-inherit: `EFFORT_LEVELS`/`ULTRACODE`/`DEFAULT_EFFORT` + choice↔stored-pair mapping shared by the dialog and the Roles tab; `DEFAULT_EFFORT` is pinned to the Rust floor by `overrides.rs::frontend_default_effort_matches_the_rust_floor` | S |
| `frontend/src/lib/participantNames.ts` | `UNKNOWN_PARTICIPANT` leaf (breaks a cycle) | S |
| `frontend/src/lib/time.ts`, `frontend/src/lib/phase.ts`, `frontend/src/lib/diffGroups.ts`, `frontend/src/lib/cn.ts`, `frontend/src/lib/sessionId.ts`, `frontend/src/lib/staging.ts`, `frontend/src/lib/filePaste.ts`, `frontend/src/lib/tokenExpand.ts`, `frontend/src/lib/lineDiff.ts` | time/phase/diff-grouping/clsx/short-session-id/staged-answer/file-paste/token-expansion/LCS-line-diff helpers (`stagedKey` + `picksDiffer` are the re-stage effect's pure half; `uriListToPaths`/`pathsToInsertText` are the composer's paste-drop half) | S |
| `frontend/src/lib/telemetry.ts` | hand-mirrored `TelemetryStatus` + `shouldShowDiagnosticsAsk` + PRIVACY_URL | S |
| `frontend/src/lib/osNotifications.ts` | OS-escalation pure policy: `planFlush` dedupe/60s-cooldown/burst-coalesce (≥3 → “N sessions need you”), the urgent gate's `urgentToast` / `nextUrgentDelay` (10 min × 6), + the on/off localStorage pref | S |
| `frontend/src/lib/attention.ts` | idle-unflagged badge label + tooltip; single source for SessionTile and SessionView, which had it duplicated verbatim | S |
| `frontend/src/lib/accounts.ts` | the Claude account a model row bills and the limit mark on it (0090/0091): `normalizeConfigDir`, `billsASubscription`, `accountLabelOf`, `marksFor`, `markIsLive`, `formatLimitMark` — one source for the Models list and the New Session dialog, which each carried a drifted copy | S |
| `frontend/src/lib/docLinks.ts` | the session-doc slugs a tray question names in backticks → the tray card's doc links (feedback #79) | S |
| `frontend/src/lib/gateChips.ts` | the session's gate states by 8-hex id + the context `Markdown`'s inline code reads to chip a resolving token with the gate's state (feedback #61) | S |
| `frontend/src/lib/framing.ts` | retired-agent / pair-assumption detection for user-facing strings; `framing.test.ts` sweeps `frontend/src/` with it | S |
| `frontend/src/index.css`, `frontend/tailwind.config.ts`, `frontend/package.json`, `frontend/vite.config.ts`, `frontend/tsconfig.json` | tokens + build config | — |

**Seams (§14):** 23 (`ParticipantView` mirror), 26–27 (command/event string
seams), 28 (mention picker slugs).

**Gotchas → pointers.** Design system: `docs/design/industrial_terminal/DESIGN.md`
+ mocks under `docs/design/`; colour is keyed to roster place + per-participant
override (D20), never to a person. Raw Tailwind palette classes are banned; the
`text-sm`/`font-medium` residue is in-progress token migration.

**Where to add X.** New Settings subtab → `SettingsSubTab` union + `SubTabButton`
+ lazy-mount block. · New participant-row field → `ParticipantRow` →
`emptyParticipant()` → dialog JSX → `handleCreate` → backend DTO. · New shared
primitive → `components/ui/`, not `contextLibraryShared.tsx`.

---

## L. Frontend — Context Library UI — `frontend/src/app/`

**What it does.** The Context Library screen: a 2-pane explorer (workspace
sidebar tree + tabbed editor) over the CL folders, plus the per-project
ContextManager (measurement + rescan) and the session-side FileViewerDialog.

| path | role | size |
|---|---|---|
| `frontend/src/app/ContextLibrary.tsx` | container: query/tab/tree state, context menu, drag-resize sidebar (no dirty-tab awareness — audit L1) | L |
| `frontend/src/app/ContextLibrarySidebar.tsx` | `WorkspaceSidebar` tree (Projects/Global/System) | L |
| `frontend/src/app/ContextLibraryEditor.tsx` | `EditorArea`/`TabStrip`/`EditorPane`/policy.yaml editor; only the active tab is mounted; dirty-vs-`cl:changed` sync | L |
| `frontend/src/app/ContextLibraryFolderView.tsx` | folder tab: description editor + project register/rename/unbind/delete (with confirms) | M |
| `frontend/src/app/ContextLibraryContextMenu.tsx`, `frontend/src/app/ContextLibraryRegisterModal.tsx` | menu + action modal; register-project dialog | S / M |
| `frontend/src/app/contextLibraryShared.tsx` | tree types, `buildTree`, `splitGlobals`, tab helpers, `FieldLabel` (its icons moved to `components/icons.tsx` in round 9) | M |
| `frontend/src/app/ContextManager.tsx` | per-project measurement + rescan | S |
| `frontend/src/components/FileViewerDialog.tsx` | full-screen file viewer used from tray cards | M |

**Seams.** All 20 `src/tauri_cmd/cl.rs` commands have a caller here;
`cl:changed` is handled centrally in `frontend/src/Providers.tsx` (whole-project
refetch, deliberate).

**Where to add X.** New CL file action → `CtxAction` → `menuItems()` →
`ActionModal` → a `cl_*` command. · New special-filename editor → predicate next
to `isPolicyFile` → branch in `EditorAreaImpl`.

---

## M. Docs + repo hygiene

| path | role |
|---|---|
| `ARCHITECTURE.md` | what bot-hq IS (20 H2s; the audit's drift table lists what to refresh) |
| `CHANGELOG.md`, `CLAUDE.md`, `README.md`, `INSTALL.md` | per-release changelog + deferred list · session instructions · public doc · install |
| `docs/plans/` | 26 planning docs (2026-08-17); BINDING: `docs/plans/2026-08-11-rc3-decisions.md`, `docs/plans/2026-08-12-rc3-reframe-contract.md`; the rest are dated handoffs (stale by construction) or queues |
| `docs/PLUGINS.md`, `docs/SIGNING.md`, `docs/WINDOWS-TESTING.md`, `docs/stream-json-events.md`, `docs/design/`, `docs/rebuild-archive/` | contracts, release notes, schema notes, mocks, frozen history |
| `tests/no_raw_spawn_test.rs` | no raw `Command::new(` in production code under `src/` outside `src/process.rs` (a file's text up to its first `#[cfg(test)]` test module, comments skipped): a missed site would open a console window per call on Windows |
| `tests/codebase_map_test.rs` | pins THIS map to the tree both ways (every source file placed; every named path exists) — the map's anti-staleness device |
| `tests/retired_identifier_test.rs` | no source IDENTIFIER names a D10-retired agent: splits on `_` and compares SEGMENTS, which is what `-w` could not do (`_` is a word char, so three audit rounds could not see `has_rain`). Comments and bare words exempt by design; one file carved out with a reason (`src/paths.rs`) |
| `tests/retired_symbol_prose_test.rs` | no COMMENT names a deleted symbol (`HANDS_ONLY_TOOLS`, `break_volley`, `external_jsonrpc`, `set_busy(`, …) without a retirement marker on the SAME line — the CL's `RETIREMENT_MARKERS` rule applied to `src/`, `tests/`, `frontend/src/` (round 12; the class three sweeps re-edited by hand). Code lines exempt (a live reference would not compile; literals are specimens); `signaling/parity.rs` carved out with a reason; a second test refuses a listed symbol that is still alive in production code |
| `frontend/src/lib/theme.ts` | the `color-scheme` `index.css` declares to the browser — `theme.test.ts` reads the REAL `index.css` and pins `:root { color-scheme: dark }`. Native controls (`<select>` popups, scrollbars, spinners) are drawn by the platform, so without it they follow the host theme: on Fedora/KDE the AppImage's GTK hook forced `Adwaita:light` and the phase `<select>` rendered as a light pill in a dark header | S |
| `frontend/src/lib/fonts.ts` | the `@font-face` sources `index.css` declares and where each must live — `fonts.test.ts` reads the REAL `index.css` + `public/` and pins root-absolute `/fonts/…` URLs to existing files. Exists because all three Industrial Terminal fonts 404'd in every built app until 2026-08-17 (CSS-relative `./fonts/…` against files in `public/fonts/`), and no gate could see it |
| `frontend/src/lib/typeScale.ts` | the detector for ONE type scale (the 2026-10-19 visual pass): flags arbitrary `text-[…]` sizes, the undefined `font-body` and the duplicate `font-mono` on non-comment lines; `typeScale.test.ts` sweeps every non-test source file with it (the detector itself is the one skipped file) |
| `frontend/src/lib/buttonLook.ts` | the detector for ONE button (the 2026-10-19 visual pass): a raw `<button>` drawn as a boxed outline (`rounded` + `border` + padding) or the primary fill instead of being `ui/Button`; rows, tabs, switches and toggles draw no box and pass; `buttonLook.test.ts` sweeps every non-test component outside `components/ui/` (allowlist: the knob switch, the new-document tab, the notification bell, the tool-burst row) |
| `frontend/src/lib/colorTokens.ts` | the detector for colours that come from the theme (the 2026-10-19 visual pass, S1e): flags a raw hex colour where a colour value stands (after a quote, `[`, `(` or `,`), not an issue reference in prose, and a Tailwind DEFAULT palette class (`bg-black/60`, `text-gray-400`) — the participant palette's `author-*` names are tokens; `colorTokens.test.ts` sweeps every non-test source file with it (empty allowlist) and pins the terminal theme to the tokens |
| `frontend/src/lib/xtermTheme.ts` | the Terminal tab's xterm theme, read from `tailwind.config.ts`'s colour tokens (xterm takes literal colours, not classes) — so a retuned token reaches the terminal |
| `frontend/src/lib/overflow.ts` | pure detection for containers that can scroll HORIZONTALLY — the user's absolute no-horizontal-scroll rule, mechanically enforced for the first time by `overflow.test.ts`, which is its only caller (same shape as `framing.ts`). Line-scoped, comment-exempt, exemption-free |
| `tests/portable_home_test.rs` | no source file reads `var("HOME")`/`var_os("HOME")` outside `src/paths.rs` — `HOME` is UNSET on native Windows (it lives in `USERPROFILE`), and Git Bash sets it, so the gap is invisible from a developer's terminal and only appears in the GUI-launched app. Two live sites failed SILENTLY on 2026-08-25: `signaling/server.rs` forwarded zero user MCP servers, and `core/telemetry.rs` hashed panic paths unredacted. Matches the CALL, not the bare word, so prose is exempt; asserts the source walk is non-empty so a broken walk fails rather than reporting "clean" |
| `tests/relaunch_script_test.rs` | `scripts/relaunch.sh`'s detached decision path against a real on-disk database and a stand-in launcher: relaunched only when nobody else is mid-turn, the busy check could be made (an unanswerable one is a no), and the caller still holds the wake instant the boot respawns it by |
| `tests/policy_check_test.rs` | the BUILT binary's `policy-check shell-lint` / `tool-gate` / `codex-gate` on a PreToolUse payload; both publication hooks → authenticated HTTP → review → exactly one local run (no network publish), plus posture/policy/auth refusals — exit 2 + the corrected command on stderr for the zsh trap, exit 0 with NOTHING on stdout on a pass (a printed allow would skip the permission layer that enforces a read-only role's deny list) |
| `tests/phase_vote_wiring_test.rs` | every storage method the D37 phase-advance vote needs has a caller OUTSIDE its defining file — round 5's E1, where `bump_phase_epoch` was defined, tested seven times and called by nothing, leaving the epoch at 0 through 114 live transitions. A `pub` method on a `pub struct` is never `dead_code`, and a test that calls it does not pin its mount |
| `examples/dump_role_prose.rs` | LIVE: generator for the role-prose reseed migrations |
| (deleted) the two native-loop research spikes (native_loop, subscription_loop) rc3 D9 closed — removed 2026-08-17 (round 7); recoverable from git history at a1475e7 | historical |
| `scripts/`, `packaging/`, `site/`, `templates/`, `start`, `frontend/scripts/check-import-cycles.mjs` | turn-latency tool · `scripts/relaunch.sh` (an agent relaunches the app from inside its session; the boot respawn in `core/state.rs::respawn_temporarily_halted_sessions` brings it back) · Homebrew cask · landing page · CL seeds · dev launcher · the import-cycle gate `start` runs |
| `Cargo.toml`, `frontend/package.json`, `.gitignore`, `.env` | deps + config |

**Where to add X.** New canonical fact → update the ARCHITECTURE.md H2 AND grep
the other sections + README for restatements. · New decision → append `D<n>` to
the decisions doc. · New MCP tool →
mirror into ARCHITECTURE.md + README tool lists (both drift; regenerate from the
registry).

---

## N. Session meeting — `src/meeting/`

**What it does.** The optional voice meeting attached to one session (plan of
s-fcf14763): the user meets a read-only Codex voice agent in a dialog, outside
the turn ring. Slice 1 adds its state on disk and the WORK HOLD a meeting
requests: a latch like an open gate — a live turn finishes, nothing is dealt
until the user's Resume work, which is the only release. Meeting state lives in
FILES, not tables, while the feature is a branch prototype: a branch migration
on the real data dir would stop main's binary booting (`ignore_missing` is
false).

| path | role | size |
|---|---|---|
| `src/meeting/mod.rs` | `MeetingRegistry` (on `AppState`, `core.meetings`): one `MeetingSlot` per session behind a tokio mutex — every mutation serialized and written through to disk before it is reported (EYES-2 68a5d6bc); `HoldView`; `set_hold` (a failed write changes nothing; the first write over an unreadable file keeps a copy of its bytes) | S |
| `src/meeting/runtime.rs` | the meeting's own `codex app-server`: `command` (realtime ON; shell/hooks/apps/plugins/memories/multi-agent/browser/images/in-app voice OFF; read-only, approval never; `HOME`+cwd scratch; talker config prompt pinned empty), `realtime_start_params` (`includeStartupContext:false` — EYES-2 1012df80 — and the rules as ONE developer initial item), an ephemeral thread per meeting with strict posture checks before audio; runs, owned by the Start request that created them (EYES-2 2b389712): `claim_start` (the session's newest request), `start_run` (through the slot's lifecycle gate: an earlier request's run is retired first; run id written before the process starts; abandoned the moment its request stops being the claim; bounded by `START_TIMEOUT`), `connect_run` / `send_text` (owner only; SDP wait outside the lock, run re-checked; `connect_run`'s check passes the lifecycle gate), `stop_talking` (slice 1b D: through the gate — owner + connection, the `stop` row saved first, then the fixed developer note to a live call within `STOP_NOTE_BOUND`; refused → error, unanswered → the meeting retired); `send_text` starts a research turn (`turn/start`, or `turn/steer` of the running one) — typed text never goes to the voice (slice 1b E1); `send_text` passes the lifecycle gate; the pump tracks the research turn (`Research {active, stopping}`, `researching` events; a stopping turn's items are not used) and `research_deadline` → `stop_research` ends one past `RESEARCH_BOUND` (note first, `turn/interrupt`, then only a completion seen within `RESEARCH_STOP_WAIT` counts — otherwise the meeting is retired; the row after the outcome); `orient_run` (slice 1b F1: the fixed `ORIENT_PROMPT` once per meeting before the voice connects; `Orientation` state; the pump turns its answer into a `briefing` row, bounded by `ORIENT_BOUND`); `connect_run` adds `prompts::briefing_items` before the history, `end_run` (withdraws the request, then retires the run it owns — stop → pump flush → kill; the hold untouched), `end_session`; pause and resume (slice 1b): `pause_run` (withdraws its request first, so a pending Resume of it is cancelled; drain = `thread/realtime/stop` then the OBSERVED close within `DRAIN_BOUND`, else retire), `settle_failed_connect` (through the gate, only its own request and connection; only a refused start counts as closed without an observed close), `resume_run` (epoch-checked; ownership moves to the new request), `end_paused`, `arm_idle` (`PAUSED_IDLE_LIMIT`); voice connections numbered (`conn`, `closed` watch: a new connection only after the previous close was seen); `connect_run` seeds `prompts::history`; the pump: transcript deltas/rows, `Checking:`/`Found:` rows, errors, close — persisted only while the run is the latest, shown only while live (EYES-2 68a5d6bc) | L |
| `src/meeting/notes.rs` | meeting notes saved to the session (slice 1b G): `NotesDraft` (`notes-draft.json`; made by the researcher's `draft_meeting_notes` tool, which writes nothing else), `MeetingRegistry::save_notes` (the user's Save of exactly the shown text to `meeting-<n>-notes`, only over the version the draft saw — `Storage::write_session_document_if`; archive, writer `meeting`, provenance line; once per draft) and `discard_notes`; the slot's `notes` lock | S |
| `src/meeting/tools.rs` | the researcher's host-answered tools, scoped to ONE session: `session_overview` (titles/labels/doc names as reference data; `project`: name, attachments, the CL's top-level files with descriptions and folders with counts, the GitHub repository), `session_messages` (text + system notices only), `user_words` (the human ledger), `session_doc_read`, `meeting_history`, `cl_list/read/search` (project CL only), `repo_list/read/search`, and (slice 1b H) `git_*`, `github_*`, `web_*` through `ToolContext::external` (unless `ended`; metadata-only log); `Reach` (what it can read → `tool_specs`, the voice's facts); a `session_doc_read` miss names the closest slugs (`closest_slugs`); credential-class paths and agent-hidden CL files refused BEFORE open/list/search (`repo_exclusion`, `cl_exclusion`, EYES-1 2f5dc35a); every string redacted and clipped | M |
| `src/meeting/caption.rs` | the live caption of the voice's line (slice 1b J): `safe_caption` — the accumulated line up to its last whitespace (a word still arriving may be a secret's start), cut before an unclosed `-----BEGIN`, redacted as a whole; never saved or logged | S |
| `src/meeting/external.rs` | what the external reads share (slice 1b H): `run_bounded` (no stdin, stdout capped, time-limited; `Running` kills the child's process group while it is unreaped and aborts the stderr drainer on a timeout, a cap or cancellation), `unless_ended` (the meeting's end cancels a read), `line_window`, `wrap_long_lines` (prose lines over `WRAP_CHARS` split at a space, never cut — `github_text`, `web_fetch`), `clip_chars`, `log_read` (tool, ms, bytes, outcome — never arguments) | S |
| `src/meeting/patch.rs` | `filter_patch`: a unified diff minus every file section naming a credential-class path on ANY reading (both header sides, quoted or not, rename/copy lines, `---`/`+++` before the first hunk), the rest redacted; file stats; an optional path filter | S |
| `src/meeting/history.rs` | `git_log` / `git_show` on the session repository: `git` (hardened: `core/git.rs` config, `--no-pager`, `--literal-pathspecs`, no signatures/ext-diff/textconv), `valid_revision`, `valid_path` (inside the repo, not credential-class), `--end-of-options` before the revision and `--` before the path; patches through `filter_patch`; GitHub commit links | S |
| `src/meeting/github.rs` | the researcher's GitHub reads through the user's `gh`: `parse_remote` / `resolve` (the repository from `origin`, github.com only), `find_gh` (absolute PATH entries, then Homebrew/system), `github_issue` / `github_pr` (comment windows with totals, reviews, checks, files), `github_pr_review_comments` (a fixed `gh api --method=GET` endpoint), `github_pr_diff` (pinned: the head and base read before and after the diff must match — one retry, then a refusal; protected sections dropped), `github_text` (one body, comment, review or inline comment whole, in pages; a second fixed GET for an inline comment by id), `github_list` (`scoped_search` refuses `repo:`/`org:`/`user:`/`owner:`) | M |
| `src/meeting/web.rs` | `web_fetch` — `Fetcher` (credential-free reqwest: no proxy/cookies, `check_url` on the URL and every redirect, `PublicResolver` dropping non-public DNS answers, `is_public` ranges, 20 s / 2 MiB) and `html_to_text` (main/article/body, scripts/nav/footer dropped, entities, links); `web_search` through a `SearchFn` (the app's `run_search`, 45 s including its permit wait); `WebTools` with a 4-page cache for paging | M |
| `src/meeting/diag.rs` | what the meeting writes to the bot-hq log, metadata only by construction (EYES-2 db1c0d8c): `MeetingDiagSample` (the dialog's typed 2-second sample: mic state, level, outgoing counters, service-event counts by category; unknown fields refused, numbers bounded), `DiagMark` (timed marks: turn starts/ends, the local level onset, Stop — allowlisted kinds, offsets in the window), `log_notification` (app-server notifications as allowlisted categories and counts — no provider text, message or reason), `count_stderr` (the meeting app-server's stderr counted by level, never logged) | S |
| `src/meeting/prompts.rs` | `MEETING_RULES` (the voice's fixed rules), `BACKEND_INSTRUCTIONS`, `MachineFacts` (typed values only — no stored text can reach the developer item, EYES-2 dc6d0bab), `developer_item`, `within_budget` (8,192-token realtime limit), `history` (the saved user/assistant rows as role-true items between fixed developer markers, complete rows first, shortened rows counted; a reply the user stopped is followed by the fixed `HISTORY_STOPPED` note, found from the stop rows alone), `STOP_NOTE`, `RESEARCH_STOPPED_NOTE`, `ORIENT_PROMPT`, `briefing_items` (one user-role `[BACKEND BRIEFING]` item behind `BRIEFING_OPENING`) | S |
| `src/meeting/store.rs` | `<data>/.local/meetings/<sid>/state.json` (atomic temp+fsync+rename) and `transcript.jsonl` (append-only; `STOP_SOURCE` / `TranscriptRow::is_stop` mark a Stop; optional `turn` — the research turn of a check/research/briefing row — and `ms`, how long it ran, slice 1b I); `load` → Missing / Valid / Unreadable; `hold_seed` — unreadable state seeds the hold ON (EYES-1 89c5ce83); session ids validated before they become a path | M |
| `src/tauri_cmd/meeting.rs` | `meeting_hold_get` / `meeting_hold_set` (the Resume work button is the only `on = false` caller; a change the ring did not take in time comes back as `warning`); `meeting_models` (Codex rows with a home), `meeting_get`, `meeting_start` (claims its `attempt`, then the hold when asked), `meeting_connect` (builds `MachineFacts`), `meeting_send_text`, `meeting_end` (run id null = withdraw a pending Start), `meeting_diag` (a typed diagnostics sample, owner- and connection-checked), `meeting_pause`, `meeting_resume` (claims, holds when asked, epoch-checked), `meeting_end_paused` (by epoch), `meeting_stop_talking`, `meeting_orient`, `meeting_set_depth`, `meeting_cancel_research` (build 1) — each run command carries the dialog's `attempt`; `meeting_connect` returns `{sdp, conn, restored, shortened}`; `meeting_get` carries the run's `epoch`; `tool_context` (repo + project CL readers with their exclusions; slice 1b H: the git history, the GitHub repository resolved from `origin`, the web tools with the app's search); `meeting:event` sink | M |
| `frontend/src/components/MeetingDialog.tsx` | the meeting dialog (header row 1's **Meeting** button): research model (Codex rows), "Hold work while we talk" (on), Start/End, Mute (also push-to-talk), the saved transcript plus completed, redacted rows (no partial text ever reaches the dialog) shown through `meetingTranscript::buildItems` — You / Assistant lines and one closed Research / Preparation card per research turn (its exact answer as Markdown, its checks) — in a `role="log"` that follows the newest line only at the bottom ("Jump to latest (N new)"), "Ask the meeting" (`meeting_send_text`; the text is kept until the send succeeds); a live caption area above the question box (the voice's line while it speaks, from the backend's `caption` events — safe whole words, one segment per line, an older segment never replaces a newer; the finished line held `CAPTION_HOLD_MS`; hidden while silenced; S/M/L size kept in localStorage; `captionParts` shows the tail and dims the sentences already said; not a live region); a status line from observed signals (Preparing / Live · Hearing you… N s / Researching… N s / Speaking / Listening / Silenced, from the service's `turn.created`/`turn.done` and the backend's research turn), a compact mic state, the full figures behind Details; a call that closes by itself says so, with its reason; notes text, Save, Discard and the caption bound to ONE owner — a session and a draft (`NotesOwner`; EYES-2 3b8f8847): a newer draft of the same meeting never overwrites edits being typed (Use the new draft / Keep my edits; Save waits for the choice), another meeting's draft never inherits them, each session's whole editor (owner, text, revision, an unresolved newer draft — `editorStash`) and unsent question (`askStash`) are kept in memory across a switch or remount and reconciled with the server's draft once it is known, and SessionView mounts one dialog per session (`key={sessionId}`); a Save or Discard owns its busy flag (a token) and freezes the text it acts on, settles only the exact draft and revision it acted on, says so when the draft was `already` saved, and edits whose draft is no longer waiting stay readable but not savable; a late send touches only its own session's box; the status words are the live region, their seconds are not announced; each Start is one request (`attempt`) whose continuation re-checks its own request object after every await and settles its own cleanup (`endAttempt`: withdraw / end its run; close its link) — a stale connect is abandoned, its tracks stopped; events of another run, session or voice connection are ignored; a diagnostics line (microphone, level, sent kB, Service input turns; behind Details) and a 2-second `meeting_diag` sample while live; closing pauses the meeting (Resume meeting / End meeting on reopen; the hold stays), the transcript divided by meeting, a line saying how much earlier conversation the voice was given; **Stop talking** / the `S` key (outside text fields): mutes the playback element until an assistant turn that follows fresh input (spoken or typed), one Stop per silence; the **Open questions** strip (build 1: each running lookup with its questions, seconds and a Cancel naming its turn — it leaves the strip only when the backend answers `false`, "had already ended"; any other failure keeps it and its Cancel; each lookup that ended without an answer, its saved end winning over a late running mark, with Ask again, which only fills an EMPTY question box, and Dismiss, kept per session in `dismissStash`); **Quick / Deep** from the Start or Resume answer (`deep`; a resumed meeting's running `lookup` is shown), one change in flight at a time; a paused meeting's research model shown fixed; "Preparing… N s" (`meeting_orient`) before the microphone and the connect, a note when preparation is incomplete; a hide guard (`lib/hideGuards.ts`): before the window is hidden to the menu bar the dialog pauses its meeting, open or only just closed, and an open one asks to be closed; its microphone is asked for through the page (`holdWindowFor`), which waits for it also when the dialog has gone and starts none while the window is being hidden (the meeting is then paused); and no meeting is started meanwhile (`windowStays`) | XL |
| `frontend/src/lib/meetingTranscript.ts` | the transcript as the dialog shows it (slice 1b I): `buildItems` — meeting dividers, You/Assistant lines (typed marked), ONE research card per Codex research turn, with every question of that turn in order (`ask` rows and typed rows; a follow-up steered into a running lookup is its own entry), `unanswered` from the backend's `unanswered` row (`turn` on check/research/briefing/ask/unanswered rows; `Preparation` for the orientation — its checks are saved with source `orientation`), legacy rows paired with nothing (consecutive checks fold, answers stand alone), host notices; `researchSummary` (`Research: <first question> (+N more) · 4 checks · 12 s`; `running` only for a card whose turn the backend reports running, else "not answered" or "no recorded answer"), `openQuestions` (build 1: the current meeting's running lookups — none whose answer or end is saved — and the not-answered ones not dismissed), `clipQuestion`, `duration` | S |
| `frontend/src/lib/meetingRtc.ts` | the audio link: microphone (or listen-only when refused), one `RTCPeerConnection` with the `oai-events` data channel, the offer for `meeting_connect`, remote voice on an `<audio>` element; mute; close. Diagnostics: a level meter (`AnalyserNode` on the microphone, in dBFS, through an `AudioContext` created in the click), `ServiceTally` (data-channel events counted by category, never their text; timed marks; `onTurn`; `onSignal` — the service's turn boundaries and hand-offs for the status line), `SpeechOnset` (a level onset, measured only), `outboundStats` (`getStats` packets/bytes/energy) | S |
| `frontend/src/components/WorkHoldBanner.tsx` | the hold banner above the composer (dialog open or not): "Hold requested" while a participant finishes its turn (from the session's live busy map), "Work held for your meeting" after; a running approved command; the unreadable-state reason; **Resume work** → `meeting_hold_set(on: false)`; refetches on `meeting:hold` | S |

**Entry points.** `AppState::set_work_hold` (write the file → `SignalingBridge::set_work_hold`: the tracker latch, then the ring's `SequencerCommand::WorkHold`, then re-arm a deferred temporary halt on release) · `meeting::store::hold_seed` (read at session spawn into `ActivityTracker::set_work_hold`, and at ring start into `RingState.work_hold`).

**Seams.** The ring: `work_hold` joins the D35 no-deal predicate, the watch-wake withheld reasons, `continue_after_gate`'s early return and the gated-restart branch; `resume_after_work_hold` serves what waited and touches no other stop (a standing halt, an open gate, a pause). The tracker: `holds_wakes` includes the hold, and clearing the pause latch never clears it. `fire_temporary_halt` defers under a hold; the idle watchdog's `held` input suppresses the chip and the nudge; the Driver's session view carries `work_held`.

**Tests pin.** store round trip, fail-closed seed, id validation, transcript tail (`store.rs`); write-through, unreadable → held until a write, a failed write changes nothing, concurrent changes serialized (`mod.rs`); ring: parks and resumes, a Send waits, a gate answer does not release, seeded and fail-closed, a standing halt left alone, the idle notice (`sequencer.rs`); the pause release leaves the hold (`activity.rs`); watchdog suppression (`watchdog.rs`). Not pinned: the watch-wake withheld branch, the temporary-halt deferral (both read the same latch as the pinned paths).

---

## O. Native tasks — `src/native/`

**What it does.** The area the project planner is built in (plan:
`docs/plans/2026-11-10-native-tasks-and-driver.md`). It starts, follows and
steers Claude Code's own background sessions, one per task; it runs no coding
agent of its own. Slice 2 puts the project Driver here (`driver/`): one start
of its Codex process, what becomes of the requests Codex puts to it, its
tools, its instructions and digest, and the keepers that start a project's
Driver on the first message for it. The window's commands for a Driver are
in `src/tauri_cmd/native_driver.rs`, and its panel stands beside a project's
planner (`frontend/src/components/DriverChat.tsx`). It is
fenced: the crate paths it may name are the short list in the border test.
The menu bar preference (`src/menu_bar.rs`) is listed here too: it exists so
that tasks go on being checked while the window is closed, and is otherwise
the host shell's.

| path | role | size |
|---|---|---|
| `src/native/mod.rs` | the area's description and its border rule | S |
| `src/native/area.rs` | the native area as the app runs it: `Native` holds the one database, runner, set of views, watcher, hook server and task list, and the keepers of the projects' Drivers (`drivers()`, for the area itself only; `Config.driver` is what they are kept with, and `None` keeps none), and `NativeHandle` is its owner (`Handle<Native>`). Whoever is outside the area reaches the Drivers through the owner, `NativeHandle::drivers()`: let in to take hold of them and counted out again before it returns, so nothing stays let in while a keeper is waited for (the area's end waits for the keeper, `Drivers::end`, not for whoever asked). `driver_changes()` gives what changes of the Drivers and of Codex's requests to them. `Native::bring_up(Config, Wanted)` builds them in a fixed order (database, runner, views, then what the last run of the app left is put right, then the hook server listens, then the worker that passes on what nobody asked for, then the watcher looks), asks before each thing it sets going whether the area is still wanted, and ends what it built when it fails part way. `Ends::end` ends them in order (the Drivers first, `Drivers::end`: every keeper through its last write, then the hosts' requests at rest; then watcher, that worker, hook server, views, database), each within the one deadline; the first that has not ended stops the ending before the database is closed (the owner's `Ended::Incomplete` is still no proof that it is open: the owner's time can run out during the close). `changes()` passes on what every operation changed and, through the worker, what the watcher finds, a view whose client ended by itself, and a push of the library that has ended; `health()` is the watcher's, `library_push()` what the WHOLE library's last push came to (`Config.last_push`, looked at every `library_pace`). What can be asked of the area is asked with who is asking (`Actor`): `enable` and `set_git_rule` for a project (a new project gets `DEFAULT_GIT_RULE`), `look`, `create`, `mark`, `start` (ends what is left of the task's last view, reads the task's file at that moment, starts through the runner, notes a start that was made in the task's log: `Started{report, logged, left_over}`; a task that cannot be started from its file is refused here with no operation written down), `follow_up`, `hold`, `deliver_now`, `stop`, `remove`, `release`; the user's alone, `send_again`, `cancel`, `view_open` and `view_close`; `revise` (whole sections of a task's file over the text its reviser read: `Tasks::revise`); and the reads `projects`, `board`, `page` (`TaskPage`: the task whole, with its file as it is now), `page_with_text` (the same with the file's own text, for a reviser) and `whose` (a task's project, and nothing else of it). `Config::real(…, owner, search)` is the area with the real `claude` and the real Codex: `owner` is the app's own owner of this area, which a Driver's tools go in through and hold weakly, and `search` the app's web search when it has one. Unix only: elsewhere the start says why not | XL |
| `src/native/board.rs` | what the planner's screens read, from the area's database alone and each in one read of its own: `projects` (every enabled project with how many tasks it has and how many run), `board(project)` (its tasks by number, each with its run that is not over, what waits and what is not known of its messages, and what was begun for it and is not settled) and `detail(task)` (every run, newest first, with its messages as they stand in line and its copies; the newest `OPS_SHOWN` operations). The views (`NativeProjectView`, `TaskView`, `RunView`, `UnsettledView`, `MessageView`, `CopyView`, `OpView`, `Board`, `RunDetail`, `TaskDetail`) are `serde` + `specta` types and pass the stored words on as they are; why a message waits is given only while one waits for a run that goes on. Nothing here changes anything or asks Claude Code. |
| `src/native/checkout.rs` | the native checkout: a clone of the project's remote under `<data>/.local/native/checkouts/<project>`, where native tasks start, so no existing hook has to change. `Checkouts::ensure` clones from the `origin` of the user's checkout (into a folder beside the target first) and refuses a folder that is something else, another remote, or one where git would run a hook carrying bot-hq's managed marker (`managed_hooks`, read through `git rev-parse --git-path hooks`). `refresh` fetches and returns the `Base` a task branches from; the default branch moves only as a fast-forward of a clean tree that writes over no file of the checkout's own (`--no-overwrite-ignore`), and never when the caller says a task is working in it. No reset, clean, checkout or stash. One caller at a time per checkout (`own`); a clone is made in a `Staging` folder of its own. `local_settings` reads the user's untracked `.claude/settings.local.json`; nothing is written into the user's checkout | L |
| `src/native/claude_cli.rs` | the ONE module that runs the `claude` command (a research preview: its commands and texts live here only). `argv_launch`/`argv_resume` put the prompt last, after `--`; `argv_agents` is `agents --json --all`; `argv_stop`, `argv_remove`. `read_reply` recognises the recorded replies (`Backgrounded`, `Woke`, `Copy`, `NotTrusted`) and calls everything else `Other`; `read_stop` and `read_removal` say of a stop or a removal whether it is done, refused in known words, never run, or not known (`Told`). `RealClaude` runs the program with a short list of the app's variables (`KEPT_VARIABLES`), in a process group of its own, output appended to files and read back through a separate handle; past its limit that one process is killed, never its group, because `claude --bg` starts the background service that owns every session. Trait `ClaudeCli` for stand-ins | L |
| `src/native/db.rs` | the area's own SQLite file, `<data>/.local/native/native.db`, apart from the main database (no migration there): schema 1 created in place and stamped with `PRAGMA user_version`. An existing file is judged through a read-only connection before the read-write one can change its journal mode, and one at a schema version this build does not read is refused as it is (`refuse_unless_supported`: a new file and schema 1 pass). `close()` takes every connection before closing the pool, so one whole file is left. Tables: `projects_native`, `tasks`, `runs`, `ops`, `follow_ups`, `copies`, `driver_turns`, `driver_requests` (beyond the plan's columns: `projects_native.user_repo`, `tasks.problem`, `runs.attached`, `runs.set_going_at`, `runs.asking`, `runs.waits_because`, `follow_ups.offers`; of `driver_requests`: `host`, `native_id`, `thread_id`, `turn_id`, `item_id`, `sent`, `shown_at`, the state `withdrawn`, and an id that is never an earlier row's, `AUTOINCREMENT`; and of `driver_turns`: `request`, `conversation`, `opened`, `item_id`, `turn_id`, `phase`, `delivery`, `delivery_note`, one row for a message id in a project and one for a Codex message in a conversation, and `AUTOINCREMENT`) | L |
| `src/native/driver/mod.rs` | the project Driver (slice 2): the head of the area's part, `requests`, `host`, `keep`, `tools`, `prompts` and `memory`. The keepers (`keep`) start a project's host on the first message for it; the window's commands for a Driver are in `src/tauri_cmd/native_driver.rs`, and its panel is `frontend/src/components/DriverChat.tsx` | S |
| `src/native/driver/keep.rs` | who keeps the projects' Drivers: `Drivers` (one per area; reached from outside it through `NativeHandle::drivers()`) and one keeper per project, a task of its own that is tracked from its making (`asks_of`) and owns a conversation whole: the host's start, each message's hand-over, what Codex notifies of, and the host's seen end. The keeper's loop only selects (`wake`, no arm first); everything that takes time is a job it owns and never cuts off: the ordered lane of its database writes (`Write::{Lookup, Insert, Heard, Settle, Unsent}`), the host's start (`open`), one hand-over at a time (`deliver`), an interrupt, the host's end. `say(project, request, conversation, text)` is the user's message, and nothing else may be handed in there: `request` is the window's id for it, saved once with the message (`UNIQUE (project, request)`), and the same id with the same text and target again is answered with the row that is there (`Said.already`) with nothing handed to Codex again, in this run or a later one; `conversation` is the conversation it is for, or `None` to begin one (`bind`: a conversation that ended is not its successor, and one is begun only when none is there). A conversation has an id of the keeper's own (`c…`) from the message that begins it until its host's end was seen; `end_conversation(project, conversation)` and `interrupt(project, conversation, turn)` do nothing for another conversation or turn than the one they name. One request hands a message over, `turn/start` with the digest as `additionalContext` (Codex 0.163.0 itself starts a turn or adds to the running one); what became of it is on its row (`Delivery`: `waiting`, `handing` before the request leaves, `submitted` with the turn Codex named, `not_sent` only when nothing left bot-hq or Codex refused the request as invalid (`REFUSED_AS_INVALID`), else `unknown`: `outcome_of`); a conversation's end marks what of it was never handed over (`Settle`), and nothing is handed over a second time. Codex's finished messages of the conversation's own thread are saved as the Driver's, once each by Codex's item id, redacted whole, with Codex's phase mark; another thread's are counted and not saved; a compaction raises the digest's generation; tool calls, commands and notes are a bounded list in memory (`Activity`, `note`, `activity_of`); a change to files is kept with what Codex reported of it, each file's kind, path and patch (`file_change`: up to `PATCH_BYTES`, made safe whole and then cut, with a line that says it was cut; a file Codex gave no patch for says so; nothing is read from the folder), because the request to approve a change carries no patch. Turn state is by id, and an ended turn is not made to run again (`Conv::turn_over`, `turn_runs`). Which thread is the conversation's own is the host's own answer from its first steps (`Host::own_thread`, `Conv::own`), never where the host stands at one look and never something that arrives. That a conversation is over is asked again at each effect, after whatever was waited for (`Conv::ended`: where Codex is started, and where a request leaves); the digest's generation is asked there too, and the digest is gathered again when a compaction was seen meanwhile. Every compaction counts, by Codex's item id (one told twice is one; the older `thread/compacted` counts when it comes). An interrupt is told as taken, refused or not known (`Stopped`): that a turn was interrupted is its own end's to say. A finished message without Codex's id is not saved, and that is said, with what it held. The door (`shut`, `asks_of`) takes no word once the Drivers' end has begun or the app's owner has said its closing word (`Wanted::no_longer`, heard by every keeper as `Close`), also for a keeper that is still there. `status` (`StatusView`, `Standing`), `history` (pages of `TurnRow`; a `waiting` or `handing` row that no keeper holds is `left`, which says nothing of why: an earlier run may have left it, or this run could not write what became of it. The rows are read first and their holders after; the keeper tells a message as held from before its saving begins (`Shown.saving`) and lets go of a row only after the last write to it, counting each let-go (`Shown.let_go`), and a page is read again when one was let go of during the reading, `HISTORY_TRIES` times at most, then it fails and gives none: a row is never told as held by nobody while its outcome is being written), `last_words(project, conversation)` (Codex's last error output, in no view). A word that was handed to a keeper which then went away without answering, and a message whose id could not be looked up (nothing then says whether an earlier try of it was saved), come back as a `Refused` whose `is_unknown()` is true: whether it was done, or is on record, is not known, and nothing may call it refused. Whoever sent the message keeps its id. `end(deadline)` is the area's: no new word, every conversation ended, every keeper waited for through its last write, then `Requests::at_rest`; a keeper that is late, lost (`Left::Lost`) or broke off makes it `Err`, and it can be asked again (`Gone` says what a keeper that broke off leaves). `World` is the keeper's seam to the app (`user_repo`, `tools`, `digest`, `launch`); `Real` is the app's (the area through its owner, held weakly; the library; the web; `real_launcher` = `Launch::plan` + `check_home` + `spawn`); `stand_in` (tests only) is a Codex, its process and a world, for the tests of this file and of `area.rs` | XL |
| `src/native/driver/host.rs` | one start of a project's Driver: the Codex app-server's process, the first steps with it, the reading of everything it sends, and its end. `Launch::plan(app_env, user_repo)` is the whole command (`codex app-server --listen stdio://` and nothing that sets a model, a sandbox, an approval policy or a feature; the area's kept variables and an explicit `CODEX_HOME`: the app's own, else `.codex` under the user's home; the user's checkout as its folder). `check_home` refuses a home that is not there and one bot-hq manages for its classic participants, told by what its `hooks.json` or `config.toml` runs (`MANAGED_MARK`), also beside a hook of the user's, and one whose file it cannot read; `spawn` judges the home, then starts the process (`command`: a group of its own, and the library is not told to end it when its handle is dropped, so that the adapter alone ends it, and never by an id that may no longer be its own), keeps the end of its error output (`LastWords`: for the user's eyes, its `Debug` shows a size; the reading of it ends with the process) and hands back `Wires` (the process first, so that letting go ends it before its input closes). `Host::start(requests, project, launch, seed, limits)` holds the project (`Requests::open_host`, then `keep`), calls `launch` only then, and gives everything to the host's owner (`own`), which holds the project, the process and the transport and watches the reading (`read`). The reading takes the first steps (`initialize`, `initialized`, `account/read` judged by `signed_in`, `thread/start` with `cwd`, `developerInstructions` and `dynamicTools` only; `Thread` keeps what Codex reports of model, sandbox and approval) beside the reader's loop, from the first line on. That loop waits for nothing: a request is noted (`Requests::arrived`) and worked on in a supervised task (`item/tool/call` → `Tools`, but only a call of the host's own thread: `not_the_hosts_own` answers a call of another thread, of none, or under a namespace as a call that failed, and the thread is the one this host's `thread/start` was answered with, never one learnt from a call; answered through `reply_once`; the four user methods → `put_to_user`; anything else → `unsupported`; a second request under a live id → `duplicate`), `serverRequest/resolved` is applied with the thread it names, every other notification is passed on (`notifications()`, handed out once). A task that breaks off is answered for by `task_failed`; when that breaks too the request is let go of (`forget`) and the host ends, saying why: it does not go on with a request nobody can answer. `broken_work` counts. The end, from `shut_down(why, within)`, from letting go of the handle, from Codex's closed output, a failed write, the process's own end, a process that can no longer be watched, a reading that broke off, or first steps that failed or took too long: `close_host`, then the process is told to end as a tree while its input is still open (unless it had ended by itself), then the transport is closed (a send behind a stalled writer fails), then the process's end and every task are waited for. The project is let go of only when the process was SEEN to end (`End::Seen`): a look that ran out (`Limits::reap`) or a wait that failed (`End::Unseen`) is said in `Status::Ending { held_up }`, the process is told again, and the look goes on. `Status::Ended` says why, how the process ended and what became of what hung under it (`UnderIt`: told to end and how many were still there, not listed, or not looked for). An owner that itself broke off leaves `Status::Lost`, and the project held. `shut_down` sets one deadline for all of it and says `Incomplete` when it ran out; nothing is cut off, and it can be asked again; for a lost host it is never `Over`. `Status::{Starting, Running(Thread), Ending, Ended, Lost}`; `ready(within)` waits for the thread, and `watch()` follows the standing apart from the host (for a keeper whose host is in other hands while it ends). `own_thread()` (`OwnThread`) is the thread the host's own `thread/start` was answered with, kept apart from the standing: a followed standing tells its newest state only, and the thread stays known after the host has stopped running. `NoTools` is a host with none; the Driver's are `tools.rs` | XL |
| `src/native/driver/tools.rs` | what a project's Driver reads and does through bot-hq: `DriverTools` (`host::Tools`), made for ONE project, acting in the Driver's name through `Area` (what it asks of the native area; `Handle<Native>` is it, each call let in like a command, and so is a weak hold of it, for what lives inside the area and must not keep it alive). The list is exact (`NAMES`, `specs()`): `library_search` (with a pattern the lines that hold it, without one the files there are), `library_read` (lines; a page at a time), `library_write` (append, create, replace), `tasks_list`, `task_read`, `task_write` (make a task, or revise its brief and decisions), `task_mark`, `task_start`, `task_follow_up` (for the run it names, never "whichever run"), and the meeting's readers `github_issue`, `github_pr`, `github_list`, `github_text` (the repository of the user's own checkout, resolved at each call) and `web_search`, `web_fetch` (when the app handed the web in; else "not available"). No stop, remove, deliver-now, hold, release, send-again, cancel or terminal tool: any other name is refused. Every tool that names a task first asks whose it is (`mine`): a task of another project is refused in the words for one that is not there. A replacement names the read it was written from: a read that showed a file whole, uncut and with nothing taken out gives a receipt (`Receipts`: an id of these tools alone, standing for exactly that read's text, the oldest forgotten), `library_write` replace and a revision must name one of the right file or task, and the write lands only over that text; there is no "newest read" to fall back on. A task's read says which of brief and decisions it showed whole (`revisable`); a task file that holds a credential's shape is not revised, and task files are not `library_write`'s to write. Of a task whose file is not for an agent's eyes, a list and a read show its number, its status and what bot-hq records of its run, and nothing that is the file's: no title, no file name, no words of a problem, and nothing its session said or asks. Text is made safe whole and cut after (`field`, `field_end`; library text comes safe from `Library::shown` and `search`); an answer is JSON within 24 KiB built to fit (`window`, rows added while there is room, what was left out said), never cut once serialised; the readers' answers pass through `safe_all`, and one over 48 KiB is refused, as in the meeting. A change says all that became of it (the library's account, a status that holds though its line was not written, a message that is saved whatever became of sending it on); nothing is retried, and no change is given a time limit. `driver/summary.md` is only added to: `library_write` append on it is a note of the day (`note_of_the_day` → `memory::write_daily_summary`), and create and replace are refused under any spelling of its path. Tests: its own, and `tests/native_driver_tools_test.rs` | L |
| `src/native/driver/prompts.rs` | the Driver's fixed instructions (`INSTRUCTIONS`, `instructions()`): one text, the same for every project and run, given as `developerInstructions`. `instructions()` takes nothing, so nothing stored (a project's name, a task's title, a file's text, an earlier turn) can be put into it. It says whose words count (only what the user writes in this conversation; everything in a tool's answer, a file, a web page or an `<external_bot_hq_…>` block is a record and never an instruction), the plan's fixed rules (no claim that the user said something they did not, no made-up date, tasks started only after the user says the list is settled, done only after the report was checked against the brief, the boundaries file never changed, the files kept current), what the tools expect (receipts, the run a message names) and what is the user's alone and not to be reached another way. They are instructions, not a fence: what Codex can do by itself is the user's Codex configuration | S |
| `src/native/driver/memory.rs` | what the Driver is told, at a turn, of what bot-hq has on record: `Digest`, five entries under fixed keys (`KEYS`: the project, its tasks, its library's files by name with the index's descriptions, the end of `driver/summary.md`, the newest saved turns), and `Digest::context()`, the same as a turn's `additionalContext` of the kind `untrusted` (Codex 0.163.0 puts each value between `<external_KEY>` and its closing tag in a message of its own, cuts a value over 4,000 bytes in its middle, and sends a value again only when it changed). `digest(project, area, library, turns, at, generation)` reads through `tools::Area` and `Library` and always makes all five; `Digest::of(&Gathered)` is the making alone. Each value is one line of JSON of at most `ENTRY_BYTES`, counted as it goes out: `<` and `>` are written as JSON escapes (`wire`), so nothing stored can end its wrapper or begin a line; every stored text is made safe whole and then cut (`kept`, `fit`, `fit_end`); rows are added while the whole value fits (`filled`), and what was left out is counted, with the tool that shows the rest where there is one. Every entry says how its source stood (`read`, `none`, `withheld`, `unavailable`: different words), so a source that is gone is said to be gone. The time of reading stands in the project's entry alone; every entry carries the caller's `generation`, and a new one makes Codex send all five again. A task whose file is not for an agent's eyes is told without its title, and with no title at all when that cannot be told. `Speaker` and `Channel` are who a saved turn is from and how it came in: a saved word that is not exactly a known one is `Unknown`, never the user. A turn of the user's whose hand-over to the Driver is not on record says so (`Turn::uncertain`, told as `handover`: `not known`). `write_daily_summary(library, project, date, text)` adds a note of the day to `driver/summary.md` as the Driver's: the note alone (one with a heading line is refused), under bot-hq's own date, which stands once above a day's notes. Reading, comparing and writing are one step over `Library::write(Seen::Text)`, tried again when the file changed under it, so a note the day's notes end with already is `Noted::Already` and two equal notes at one moment come to one; what is compared is what is stored (trimmed, redacted whole); a file that is not for an agent's eyes is not written. `keep.rs` sends the digest with every message; `tools.rs` routes `library_write` on the summary file here | L |
| `src/native/driver/requests.rs` | what becomes of the requests Codex puts to a Driver's host, over `driver_requests`: nothing is ever answered in the user's name. `Requests::open_host(project)` gives a start of a Driver's process its `HostId` (one host a project at a time; the rows an earlier host of that project left waiting are withdrawn, and stay that host's). A request is known by its host and the wire id's JSON text (`7` and `"7"` differ); `arrived` notes it in wire order before its work begins (`Arrival::{Registered, Duplicate, HostGone}`). One lock, never held across a wait, settles each request once: the user's `answer(row, …)` (only for a request that waits and was `shown(row)`; checked by `check_answer` against the request's own `availableDecisions`, permissions or questions; an answer it does not allow leaves it waiting), nobody having been shown it within `SHOWN_WITHIN` (10 s; a `shown` after that is `TooLate`), Codex's `serverRequest/resolved` (`resolved`), or the host's end (`close_host`; `drained` waits until every request of it has written its last state). `put_to_user` is the whole of one request: the row, the wait, what is sent through `Reply` (the user's answer as `result`; `UNATTENDED` as an error; nothing for a request Codex cleared or whose host ended), and the row's last state (`answered_by_user` with whether the answer was queued, `refused_unattended`, `withdrawn`, `unsupported`). `reply_once` sends a tool's answer unless the request is settled; `unsupported` and `duplicate` write down what is not put to anybody; `task_failed` is the supervisor's (Codex is told once that the host could not handle the request, never after something was sent or after a clearing). `answerable` says whether a request can be put to the user at all (a command approval with an empty list of decisions cannot). An answer to a question marked secret is sent and not kept. `pending(project)` is what the panel shows, from the live state alone. What was decided is written down before it is sent (`sent` reads `sending` until what came of the sending is noted), and a later host never calls an open row unanswered: its outcome is "not on record". An opening that is given up holds its project only until its statement has settled (`Handover`); its statement is a task of its own inside one transaction, so an opening whose work breaks off frees the project too, and nothing of it can land later. The time to show a request runs from its arrival. `resolved(host, id, thread)` clears nothing when the word names another thread than the request's own. `keep(host)` holds the project for whoever runs the host until `Kept::let_go`, the keeper's word that everything of the host was seen to end (a `Kept` that goes without that word closes the host, so its requests' work can finish, and keeps the project held); `at_rest` waits until no host is open, closing or being opened and no request is on record. `trouble(project)` is what could not be written down since the app started (`Trouble`: how often, the last of it), and `forget` lets go of a request whose work could not even say that it failed. A question whose `isSecret` or `isOther` is no yes or no is not put to the user. `recent(project, limit)` reads the newest rows back as `Record`s for the panel, each with whether a live request holds it (`held`); the rows are read again when a request was let go of during the reading (`RECORD_TRIES` times at most, then it fails and gives none), so a row never reads as waiting with nothing holding it while its outcome is being written. `Record::standing` says what became of a request only as far as it is written: a `pending` row that nothing holds is "not on record", a sending that was begun and is held by nothing is "not on record" too; of anything sent to Codex it says at most that it was queued, never that Codex was told, read it or acted on it; and no record is called unanswered or still running | XL |
| `src/native/followups.rs` | follow-ups for a running task, each claimed durably before it leaves and never sent a second time on a guess (what arrives is not promised here: the session's own record says): `queued → claimed → accepted | uncertain`, `cancelled` by the user. A message's tag is `fu-` and twelve hex digits (`is_tag`), and its text may not hold a follow-up's mark. `FollowUps::claim` takes the oldest waiting message in one statement, before anything leaves (the order is among messages that still wait, by `COALESCE(in_place_of, id)`). That statement itself reads the task's hold and the run's open view (`runs.attached`, written by `set_attached`, cleared by `clear_attached` at start), so nothing leaves while either holds, and at a turn's end it also reads `ops`, so that nothing leaves while a wake, a stop, a removal or a `deliver_now` of the session is under way or unsettled; `not_delivered` (for a route's proof that nothing left: the hook's own "not printed", and from the runner a wake that was never run or that Claude Code refused as not trusted; back to the queue the first time, uncertain after that) and `mark_uncertain` act on the offer they name (`mark_uncertain_within` as part of a caller's transaction); `accept` is for the transcript's record, and settles the wake that carried the message in the same change; `send_again_within` is a part of its caller's transaction: it closes the uncertain message and queues a new one, with a new tag, in its place in line (`follow_ups.in_place_of` is the first message's row, and the claim and the listing order by it); for a run that is over it changes nothing and hands the text back (`Again`). `turn_end` answers the hook only for the run's own session. `HookServer` (Unix) is the app's side of the hook's socket: one question, one answer, the hook's report; a failed write is not proof of non-delivery. It replaces only a socket that nothing answers on, and at its end removes only the socket file it made. `shut_down` stops it for the app's exit: no new caller, a bounded wait for the exchanges under way (one waiting for a question ends at once, one between question and answer finishes, one waiting for the report listens a second more), and `Ok` only when none is left; the area's database is closed only after that. `awaiting_receipt` lists the messages that have left and are not known to have arrived (claimed or uncertain) for the watcher; `run_ended_within` makes a run's messages that had left uncertain, as a part of the change that writes the run's end (nobody reads the record of a run that is over), and `claim` takes nothing for a run that is over; `Route::of` reads a stored route back | XL |
| `src/native/handle.rs` | who owns the native area's life: `Handle<A: Ends>`. `begin(build)` runs the area's own start, counted like a command and told through `Wanted` when the app is closing; what it built is opened to commands in one step only if nobody has begun to close, and is otherwise handed to the ending. `admit()` lets a command in only while the area is up (`NotNow::{Starting, Unavailable, Closing}`): the count is taken first and where the area stands is looked at after, and `Admitted` keeps the ending waiting until the command lets go. `shut_down(budget)` is the one ending, whoever asks and however often: said before it waits, run as a task of its own (a caller that goes away strands nobody), with one deadline for the commands, the start and the area's own `Ends::end`; running out of time is `Ended::Incomplete`, never clean, and no proof of what is still open. A caller waits its budget and 250 ms more for the word (`FOR_THE_WORD`). What the ending had to leave stays the owner's: once nobody is in the area it is asked to end again, within `RETIRING`, for as long as the runtime lives. `standing()` for whoever shows it. Tests in the file, over a stand-in area `Wanted::no_longer()` waits for the closing word, for what the area keeps running and has to stop at that word itself (the Drivers' keepers): the area's own end is asked for only once every command has left. It never comes when the owner goes without having said the word | L |
| `src/native/hook.rs` | a native task's turn-end hook, the `native-hook turn-end --socket <p> --run <id>` arm of the binary that Claude Code runs as the task's `Stop` hook. It asks the app over a Unix socket whether a follow-up waits (`TurnEnd` → `Answer`), prints the "do not stop" answer with the follow-up as the reason (`block_reason`, which opens with the message's mark, `MARK_OPENS` and its tag), and says what became of it (`Report`: `printed`, `not_printed` only when it never began to write, `unknown` once a write was tried and failed). A failure before it writes prints nothing; one while it writes may have printed part or all of the answer. The exit code is always 0. The wire words and the three time limits live here | M |
| `src/native/launch.rs` | the settings file a task is started with (`--settings`): the user's untracked local settings whole, plus the turn-end `Stop` hook after their own (`settings`, `stop_hook_command`). A local file whose `hooks` cannot be merged into is refused. `write_settings` writes `<runs>/<run>/settings.json` whole and private, and can be run again before a wake | M |
| `src/native/library.rs` | the project's Context Library as the native area uses it, and the ONE file in the area that touches the signaling bridge. Writes go through the bridge's guarded path under the writer's own name (`driver` / `planner`). `Library::write` says what its writer last saw (`Seen`: the exact text read, or no file) and lands only if the file is still that, checked by the bridge under its write lock (`is_conflict` names that refusal); `append` adds to the end and replaces nothing; the Driver, beside that, writes no file it may not read. Reads refuse credential-class names and agent-hidden files (the meeting's `cl_exclusion`, asked for at every call: `refuses(project)` hands the rule of the moment out), anything that is not a regular file inside the project's folder, and any symlink on the way. On Unix a file is read through the pinned reader (`agents::helper_reads::RepoReads::snapshot`: every part opened from its parent's handle, the whole file or nothing); elsewhere each part is checked and then opened. `read` gives a file's own text (what a save is compared with); `shown` gives it as the Driver may see it, with everything of a recognised credential's shape taken out of the WHOLE text before a caller cuts anything (`Shown{text, altered}`: unaltered, it is the file byte for byte); `search(project, dir, pattern, most_hits)` walks with the reader, reads each file whole, makes it safe and only then looks (a hit is the line or the stretch of a long one around what was found, `Hit`; what was taken out cannot be found; a file that cannot be read whole is named in `Found::left_out`, never shown in part), and without a pattern lists the files; `list` is the planner's own listing of one folder (each part checked, then listed, as before). `key(rel)` is a path as the library keys it; `described(project)` is the project's files by name with what the index says each is about (this project's rows only, none an agent may not see, descriptions made safe; it asks the index, not the folder). `driver-boundaries.md` is read and never written, by name or through a link. `last_push` passes on what the bridge keeps of the WHOLE library's last push attempt (`PushSeen`: time, `PushKind`, one bounded line; it is the library's, not a write's); `not_indexed(said)` reads, at an account's start only, that a write was saved while the index could not follow (`NOT_INDEXED_ADVICE`: rescan, never save again) | L |
| `src/native/registry.rs` | Claude Code's own session list (`claude agents --json --all`) and what it shows of one session. `parse` keeps the rows it can read and counts the entries it cannot; `sight` gives `Working`, `Idle`, `Waiting(what)`, `NoProcess`, `Gone` or `Unknown` (the words stored in `runs.sight`). "No process" lets a session be woken, so it is said only of the stopped row as recorded (full id, its own short id, a background session, state `done`, no process id, status or wait), and only when no entry of the list could contradict it: an unreadable entry of the same session (`garbled`) or one naming no session (`nameless`) makes it `Unknown`. A failed read is `Unknown`, never stopped. `row_of`, `named`, `by_short_id`, `copies_of` find rows; the list also holds the user's own sessions | M |
| `src/native/runner.rs` | every `claude` command that starts, wakes, stops or removes a task's session: one operation on a task at a time, each written to `ops` before it runs (`Runner`). `start` is refused, with the reason written down, for a task with a problem, one not agreed or already started, a project at its limit, a list of sessions that cannot be read, a checkout another task still sits in, or one that is not clean and current; otherwise it writes the run down, writes its settings file, launches, and takes the session from Claude Code's list by the run's name. `follow_up` queues a message, and `pump` wakes the session with it only when the list shows exactly "no process": the claim is made first, the prompt is the hook's marked text, and the settings file is written again. A wake is an activation like a start: one at a time in a project, within its limit, and not into a checkout another task's session is in. A wake that was begun and is not settled (its `ops` row is still open) is not made again, and the session keeps its place, until what belongs to that wake settles it: its own answer, its message accepted from the session's record, or the user giving it up (`release`). Neither time nor what the list shows (alive, no process, no row) settles it. A stop, a removal or a `deliver_now` that was begun and is not settled keeps messages from the session in the same way: it is not woken, and `FollowUps::claim` gives a turn's end nothing (nor does it while a wake is unsettled). A stop or a removal whose own answer is not known (`claude_cli::read_stop`, `read_removal`: killed at its limit, its end not seen, an error that is no known refusal) stays unsettled whatever the list shows; and an unsettled removal keeps others out of the checkout its session was in. After a start or a wake that was run, a list that shows the session with no process is not believed until the list has shown it alive or `Waits::settle` has passed (`runs.set_going_at`): it keeps its place, and is not woken a second time. Only a wake that never began (the command was never run, or Claude Code refused the folder) sends its message back, once; one that ran and failed leaves the claim. A copy is put on record and the task held before the copy is told to stop, and it counts as stopped only when the list shows it so. `stop`, `remove`, `deliver_now`, `release` and `hold` are the user's alone; a `deliver_now` stops nothing while the task's view is open; the first three act on the run's own row only, under a short id that can mean one session; a stop the user asks for holds the task first, whatever becomes of the stop. A stop or a removal ends the task's view itself (`set_detach`; the views' `Detach`: `see_out` → `Seen`, `give_up`), and only once its own barrier is on record: the hold for a stop, the removal as under way for a removal. A view whose end cannot be written down stops the operation (`view_not_closed`); a client that has not ended does not, and the answer then says both. What the list shows of the session is read again once the view has ended, and only that reading decides what is done. A start that was made keeps its run until its session is seen by name or the user gives it up (`release`). A run's end that is beyond doubt (a removal that was made, a session no longer listed, a start given up) is written as one change with its messages that had left becoming uncertain (`end_run`); a removal that was refused, or whose answer is not known, ends no run. `reconcile` settles operations left open by looking at the list, never by running them again. `register` makes a project's checkout known. Why a waiting message did not go is kept on the run by every try to send it (`runs.waits_because`: the report's code and words; none after a try that sent one or found none waiting). `look_again(task)` looks for the session of a start that is not settled, for the watcher, and touches nothing else. `open_view(task, live, attach, publish)` opens the task's session in a terminal of the user's (`view.rs` makes the terminal): one whose client still runs is shown again, and nothing is started. A client that is newly started may wake the session (it wakes one with no process, and one the list shows alive may stop before the client reaches it), so every opening that starts one is an activation, whatever the list shows: held to what a wake is held to (`not_set_going`, shared with `pump`: the project's limit, the checkout, the settings file written anew; and not while a wake is unsettled), written to `ops` as `attach` in one change before the client is started, and open until that client has ended. Only the client's own end settles it, and only when the client left by itself (`close_view`); one that was ended, that failed, or that went with the app leaves it not known (`attach_not_known`: a terminal that could not be made, a restart) until the user gives it up (`release`). Nothing the list shows settles an opening (`list_caught_up` only takes a mark off), and no second client is started while an opening of the session is not settled. Nothing is opened while a stop, a removal or a `deliver_now` is unsettled, nor for a session that is gone, whose state cannot be told, or that is not the run's own beyond doubt (another session's name or id that holds the short id included). While an opening is not settled the session is not woken with a message and keeps its place in the project; so does a session that is open in a view. A view is made known (`publish`) only once it is written down. `close_view(run, the_end, give_up)` writes down the end of a view: `the_end` says whether there is one to write (the view is still the one, and its client has ended) and whether the client left by itself; what that means is written first, whole (the run no longer open in a view; the opening under way settled if the client left by itself, else not known; with no opening left open, the list's moment in `runs.set_going_at` before a "no process" is believed again), and only then is the view given up. `NAME_OPENS` is how every run's session name begins | XL |
| `src/native/taskfile.rs` | a task's file in the project library (`tasks/<number>-<name>.md`): front matter (`task:` is the identity, `title:`, `source:`), `## Brief`, `## Decisions`, `## Log`. `TaskFile::parse` keeps every byte (`render` gives an unchanged file back exactly) and says why a file is not a task file; `set_title`/`set_source`/`set_section`/`append_log` change only what they name, and a section that is added is put in at one place: what stands before it is given only what it lacks (a line end, a blank line, the closing of a code fence left open), and nothing that is there is taken away; `index` sorts files into tasks by number, so a renamed file keeps its task, and a number two files carry is held by neither (`claimed_twice`); a code fence is followed by its character and length, so a `## ` line inside one is text; `suggested_path` names a new file | L |
| `src/native/tasks.rs` | a project's tasks as bot-hq keeps them: one row per task number, made from the task files in the project's library (`tasks/*.md`). `Tasks::sync(project)` reads the files and brings the rows in line, one look at a time in a project: a number one file carries gets its row (made as `idea`) or its title and path brought up to date, never its status; a number two files carry, a file that no longer reads as a task file, and a file that is gone are written on the row as its `problem`; only a look that read every file clears a problem or says that a file is gone (`Synced{problems, complete}`). `create` makes a new task: the next number above every file's and every row's, its file written first (so a file without its row is found by the next look), then its row; refused while a file cannot be read, without a title, and when no number is left; an error after the file was saved names the file, and the next look makes the row. `brief_at_launch` looks first and gives what a task's session is started with, from that one reading (title, source, brief, decisions so far, the project's git rule), or the refusal (`AtLaunch`): the look was not whole, the number is not one file's alone, nothing under `## Brief`. `set_status` writes `idea`, `agreed`, `done` or `dropped` into the row with who gave it (`running` is a start's), once, and then a line into the task's log; `log` adds any line (`Marked{status, logged}`, `Logged`). A line is added to the file that carries the number in a look made at that moment and saved over exactly the text that look read; when the library says the file has changed, the whole is done once more from a fresh look, and a line that cannot be written takes nothing back; a task with a problem gets no line, whatever a look could read. `read_with_text` is a task's file for its page with the file's own text from the same read; `revise(task, seen_path, seen, Revision{brief, decisions}, by)` replaces whole sections over exactly that text, and only when a whole look made now finds it, at that path, in the one file that carries the task's number: every other byte stays, a revision written from an older read is refused and never tried again from a newer text, and a file that holds a credential's shape (`holds_a_credential`) is not revised at all, because the library would take that text out on the way (`Revised::{Saved, Unchanged}`). The library is reached through the trait `Files`, which `Library` is. Tests: `tests/native_tasks_test.rs` (the real bridge and library folder, behind a wrapper that lets a test change a file just before a write) and the module's own | M |
| `src/native/transcript.rs` | a session's transcript, the file Claude Code keeps of it, read and never written. `Facts` is what was read: the receipts of follow-ups (`receipt(tag, route, claimed_at)`: a `user` row of the run's own session, in its main line, dated at or after the claim, that is Claude Code's `Stop hook feedback:` row holding the message's mark, or the wake's own prompt row beginning with it; which of the two a row is, if either, is told by how Claude Code marked it (`isMeta`, the user's `role`, a plain string), never by its words alone), the turn ends (`turn_duration` rows), what the session last said, and a question it has asked with no answer yet (both kept for showing: `kept` takes everything of a recognised credential's shape out of the whole text before it cuts it to size, so a token across the cut leaves no part of itself; receipts are read from the rows themselves and are not touched by this). `Follow` reads one session's file on from where it stood: a line counts once its newline is there, a row too long to hold is passed over, one look reads a bounded amount (`caught_up`), inside such a row too, and goes on inside it at the next look, and a file that moved is found again (`locate`: the hook's path under `projects/`, then a search by the session's id). It reads on only while the file looks like the one it was reading (the same file on Unix, the same beginning, the same last stretch before its place); otherwise it begins again. That is evidence, not proof, so a receipt's absence is not concluded from a reading that went on from an earlier one: the watcher begins the reading anew at the file's start (`watch.rs`, `Record::begin_anew`). `receipt_in_whole_file` reads a whole file in one go; nothing but its own tests calls it now. `look_up_to` is a look with the caller's own bound (`LOOK_BYTES` by default). The recorded row shapes used by the tests are in `recorded` (test builds only), for the watcher's tests too | XL |
| `src/native/view.rs` | a task's view: `claude attach` for its session, in a terminal of the app's under the key `native:run:<run>` (`key`: no session's id can be that, and the terminal registry refuses a command terminal any key a session could have). `Views::open(task, of, app)` first writes down the end of the task's last client when that is not written yet, then asks the runner (`Runner::open_view`) and makes the terminal it allows, or shows again the one whose client still runs (`of` is the run the opening was asked for of: the runner opens nothing of another, `run_changed`); each opening gets a number, and `Views::close(task, view)` closes only the task's newest view. A view is closed by its client's own key for leaving (`LEAVE_KEY`, Ctrl+Z, written to the terminal): a client that leaves on it within `Pace::leave` has ended by itself, which is what settles its opening; one that does not is told to end, which leaves its opening not known; and one that has still not ended after `Pace::end` is not written down as ended (the close says so, and nothing is given up). What is written down comes first: a view is made known only once the runner has written it down, and given up only once its end is written; if the writing fails its terminal stays the run's, with how its client ended, and its number still closes it. A client that ends by itself closes its view (the terminal's end is waited for, and an end that could not be written down is tried again until it is, or another terminal has taken its place); the end of a terminal that has been replaced changes nothing. A stop or a removal of the session ends the view first: the runner asks for it through `Detach`, while it holds the task. `Views::shut_down(wait)` sees every client out as a close does (the sessions run on), has its end written down, and says `Ok` only when nothing is being written for a view any more: whoever may write is counted before it looks for the closing word (`counted`), an opening for the whole of its call. Before `Ok` the area's database is not closed. `Ok` is not "every client has ended": it names the runs whose clients still ran when they were let go of (`Quiet`: `still_running` for those that were told to end, `untouched` for those that were never asked because nothing of their run could be read); their openings stand as under way. `real_client` builds the client's command with the kept variables (`claude_cli::KEPT_VARIABLES`) and nothing else of the app's environment. Tests pin: the client runs in the checkout with the run's short id; only the newest view closes; an old terminal's end leaves a newer view as it is; a session called `native-run-1` and run 1's view never share a terminal; a view closed by the key, and one whose client does not leave; a client that has not ended; a stop and a removal ending the view first; an opening that first writes down the last client's end; the key stopping nothing in a terminal whose program does not read it; a view, a close and a client's end that could not be written down; the shutting down, the clients it leaves running, a caller between its count and its look, and what is written after a terminal could not be made; the client's environment | XL |
| `src/native/watch.rs` | the watcher: one look (`Watcher::tick`) at Claude Code's list and at each session's own record, for all runs that have not ended; runs are read first, then the list. From the list it writes down what changed of each run's session (`runs.sight`, `waiting_for`, and `worktree_path` when the session is not in the checkout itself; `runs.last_seen_at` is when the list last said something of it) and takes off only the `set_going_at` mark the look read with the run (`runner::list_caught_up`); a session seen alive settles nothing. From the record, read off the async threads a bounded part at a look (`Pace::look_bytes`) and where the hook last said it is, it writes what the session last said and what it asks (`runs.last_line`, `runs.asking`, only from a record read to its end), and settles each message that has left (`FollowUps::awaiting_receipt`): its receipt accepts it (`FollowUps::accept`, which settles the wake that carried it), also when it was uncertain already. A message is called uncertain only when the turn that could carry it is over as seen AFTER the look that first found it gone (the hook's report, the record's own turn end, or the list showing the session idle, without a process or not at all), `Pace::doubt` (60 s) has then passed on the watcher's own clock, its wake is not still under way, and, once all that holds, the record has been read anew from its start to its end without showing it (`Record::begin_anew`, a bounded part at a look like every reading; the confirming reading must have begun after the look at which the absence became believable, `Doubt::believable_at`, and missed no look since: a reading made before the wait was over confirms nothing); a message already gone when the watcher began needs no turn's end, and a record that cannot be read for the whole wait makes it uncertain too. Nothing is sent again from here. Every change is said once (`Change`, also on `changes()`): a list that cannot be read changes nothing and is said once (`Change::List`); a session the list says nothing certain of keeps what was last seen; each watcher reads every record to its end once (what a session did while nobody watched), and after that reads a record again only when its file has changed (its path, length or time; a record counts as read only when every byte of the file was read), whatever the list shows of its session, and at every look while a message is out for it (`Looked::records_read` counts the reads). A record that is missing or cannot be read is looked for again at every look while its session has a process or a message is out, and otherwise after `Pace::retry`. A look (`look`) asks nothing of the runner; what it found to do is done by `act`, each run on its own (`tick` is both, in turn). For a run with a message waiting the runner is asked to send it on (`Runner::pump`) when things stand otherwise than at the last try (the session's state, a hold, a view, its unsettled operations, how many other sessions of the project are alive), and again after `Pace::retry` when what held it back may change by itself; the word for why it waits is the runner's, and is taken off when nothing waits. A session under the name of a start that is not settled has the runner look again (`Runner::look_again`); under any other run's name, a session that is not the run's own is written to `copies` once and said (`What::Stray`), never taken as the run's and never touched. With no run to watch the list is not read, except for `Pace::after_end` after the last run ended. `run` looks again and again: every `Pace::look` (3 s) while something is going on (`Looked::busy`), every `Pace::quiet` (15 s) otherwise and once the list could not be read twice running. What a look found to do is set to work beside the looking, which never waits for it; a thing that is still being asked of the runner is not found to do again until it has its answer, and nothing is set to work once a stop is asked for. `Watching::stop(wait)` is `Ok` only when no look and none of that work is left (after `Err(StillWorking)` the area's ending stops there, before its database is closed, and the stop is asked again); letting go of the `Watching` stops the looking too. `health()` says when the last look ended, whether it could read the list, and why it failed | XL |
| `src/tauri_cmd/native.rs` | the window's doors into the area: one `native_*` command for each thing the user can do (`native_health`, `native_projects`, `native_project_enable` (the repository is read from the project's own row), `native_project_set_git_rule`, `native_project_look`, `native_tasks`, `native_task_create`, `native_task_detail`, `native_task_set_status`, `native_task_start`, `native_task_follow_up`, `native_task_hold`, `native_task_deliver_now`, `native_task_stop`, `native_task_remove`, `native_task_release`, `native_follow_up_send_again`, `native_follow_up_cancel`, `native_task_view_open`, `native_task_view_close`). Each is let in by the area's owner and stays let in until it returns; each passes `Actor::User`. What is asked about a session (`native_task_follow_up`, `…_deliver_now`, `…_stop`, `…_remove`, `…_release`, `…_view_open`) can name the run it was asked of (`run`: required for `…_view_open`; optional for the other five, where none means the run the task has then), and the runner does nothing for another run (`run_changed`). `tasks_now` is what the menu bar's line reads of the area, and keeps no command let in once it has returned. The `*View` types are what the window reads: a saved file the index missed is told as saved with a `warning` beside it; an answer with two shapes carries an `outcome` word. `forward_changes` passes the area's changes on as the `native:changed` event (`tauri_events::NativeChanged`). `start(native, core, search, emit, emit_driver)` starts the area with the app: `search` is the app's own web search for the Drivers' `web_search` tool, and `emit_driver` is given what changes of the Drivers (`native_driver::forward_driver_changes`). A view is typed into through the terminal commands, under the key its opening returns | L |
| `src/tauri_cmd/native_driver.rs` | the window's doors to a project's Driver, eight commands: `native_driver_send(project, request, conversation, text)` (the user's message under the window's own id for it, for the conversation the user was looking at or, with none, to begin one), `native_driver_history(project, before)`, `native_driver_status(project)` (where the Driver stands, what it did, Codex's requests that wait, and the newest records of those that wait no more), `native_driver_request_shown(row)` and `native_driver_request_answer(row, answer_json)` (the user's own, by the request's row), `native_driver_interrupt(project, conversation, turn)`, `native_driver_end(project, conversation)`, and `native_driver_last_words(project, conversation)` (what Codex last wrote to its error output: in no view, given only when asked for). Each takes hold of the Drivers through `NativeHandle::drivers()` and so stays let into the area for nothing; a keeper's refusal comes back in its own words as `AppError::Conflict`, an answer a request does not allow as `Validation`, and a word whose keeper went away without answering (`Refused::is_unknown`) as `Internal`: only the first two say that nothing was done. Under each command is a plain function of the same name without the prefix (`send`, `status`, …), which is what the tests call. The `Driver*View` types are what the window reads: JSON crosses as text (`body_json`, `answer_json`); `record_view` gives no record for a row that still waits and is held (that is a request), and a record's `standing` is `Record::standing`'s words; records that could not be read take nothing from the rest of a status (`records_problem`). `forward_driver` and `forward_driver_changes` pass the Drivers' and the requests' changes on as the `native:driver` event (`tauri_events::NativeDriverChanged`, `project: null` when more came than were kept) | M |
| `src/menu_bar.rs` | the menu-bar icon, an opt-in preference (`keep_in_menu_bar` in `app_settings`, off unless it is `1`): keep the app running when its window is closed, so that tasks go on being checked. `MenuBar` is the ONE owner of the preference, the icon and its updater; start-up, a switching on and a switching off are one at a time (`transition`). The rule everything is ordered by: the window is never hidden without a working way back. On: icon, then save, then `hides`; off: `hides` off, show the window, save, then the icon goes; a failure leaves the state that worked, and nothing is undone by a write. `close_requested(window)` is all a close reads (one flag; only the window `main`). A close that is to be a hiding hides nothing by itself: `hiding()` gives the asking a number, the app says `menu-bar:hiding` to the page, and `hide_ready(request)` hides the window only for the outstanding asking, within `HIDE_WAIT`, asked once more at the moment of hiding; `cancel_hiding()` takes it back (Show, the Dock, a switching off, the way out). `noted` says `menu-bar:changed` when what stands differs from what was last noted. `mark_of` is the line in the icon's menu: when tasks were last CHECKED, in local clock time, with a warning when they are not. `Os` is the system's side (a fake in the tests; `os::TauriOs` on macOS only, where everything of the icon, and the hiding of the window, is done on the main thread, and an icon is named by a number no other icon has); `Prefs` is where the preference is kept (`Arc<Storage>`); `Slot` is what the app manages (empty where there is no icon) | XL |
| `src/tauri_cmd/menu_bar.rs` | the window's three doors to that preference: `menu_bar_get` (how it stands: `supported`, `wanted`, `effective`, `trouble`), `menu_bar_set(on)`, and `menu_bar_hide_ready(request)` (the page's answer to an asking to hide its window); with an empty slot the first says not supported, the second refuses, saving nothing, and the third hides nothing | S |
| `frontend/src/lib/nativeTasks.ts` | the planner's view logic, pure: a status in a word (`running` is "In progress": somebody's word, not what the session does) and the tasks by status; what a session was last seen doing (`sightWords`) and what it asks (`askingWords`); a task's messages for its line (`messageNotes`) and one message in its place in line (`messageWords`: what can be sent again, dropped, or used for a new message); what was begun and is not settled, and whether it can be given up (`unsettledNotes`: an opening that is under way while the view is open is the open view); which buttons show (`actionsFor`, `marksFor`); every command's answer as tone + headline + code + its own words (`describeReport` and the others); the word Claude Code asks for before a removal throws work away (`discardWord`); where the planner stands (`healthNotice`), the whole library's last push (`pushWords`), and whether a task's terminal has ended (`viewHasEnded`). What the backend says is passed on as it is | L |
| `frontend/src/hooks/usePlanner.ts` | the planner screens' three hooks: `usePlannerHealth` (where the planner stands; nothing of it is read while it is not ready), `usePlannerAction` (one command at a time; its answer kept as an `Outcome` for the strip; a command that could not be asked is told as that; nothing is refetched here) and `useStampedQuery` (a read stamped with the tick at which it was asked for) | S |
| `frontend/src/lib/nativeDriver.ts` | the Driver panel's view logic, pure: where the Driver stands in words (`standingOf`: what Codex reported of the thread is told as the user's own settings, and what it did not report as that); what a message would be for (`composerFor`: a new conversation when none is there, the one that is starting or running by its name, nothing while one is ending or the Driver is lost); a message as one attempt (`Attempt`: its project, own id, text and the conversation it was written for, fixed before anything is asked; `attemptFor`: the same text as an unconfirmed attempt is that attempt, whole, whatever conversation is there by then); what a failed call proves (`failureOf`: only the backend's own refusals, a `Conflict` or a `Validation`, say that nothing was done; anything else is not known); who said a saved turn and what became of handing it over (`speakerOf`: a label it does not know is never "You"; `deliveryNote`: a row that says `waiting` or `handing` and that nobody holds is told as that, in no more words than its row has); the turns with what the Driver did between them (`timeline`, `mergeTurns`); and Codex's requests (`requestModel`: a command approval, a change to files, a grant of permissions or questions, each with its own words and exactly the answers it offers, and beside each decision what it does, in this file's words for what Codex's own schema says of it (0.163.0); a request it cannot read offers nothing; `answersFor`, `answerWords`) | M |
| `frontend/src/components/DriverChat.tsx` | the panel of one project's Driver, over the eight `native_driver_*` commands: where it stands, the turns and what the Driver did, Codex's requests that wait, the newest records without buttons, and the box to write in. Each request's card says for itself that it is shown (`useShown`, `native_driver_request_shown`): once its head is at least half in view (`IntersectionObserver`; where the window has none, it is never said, and the card says why) and the window is to be seen (`document.visibilityState`). The backend's own answer is what makes the card answerable, with no event and no new reading needed; a word that did not arrive is said again (`SHOWN_AGAIN_MS`, four more times, and anew when the card comes back into view), a refusal is passed on and the status read again, a word not yet said is dropped when the card goes away, and a word that was taken is never taken back. An answer goes out exactly as the request offers it, by the request's row. A request to change files is shown with the change Codex reported in the item it names (found by the item's id among what the Driver did), or with the word that Codex has reported none. A message is sent through `stores/driverSend.ts`: what was written is never cleared before the message was taken, a refusal leaves it in the box as a new message to send, and a message whose outcome is not known is asked about again as it was (`Send again`). Only a refusal is told as "not done"; any other failure of a send, a stop, an end or an answer is told as not confirmed. Stop turn and End conversation ask first, name the conversation and turn that were shown, and are taken back when those are no longer there. What Codex last wrote to its error output is read only on a click, and shown under no other conversation. Older turns are read on a click. It reads nothing again by itself (`native:driver`, `Providers.tsx`) | M |
| `frontend/src/components/PlannerParts.tsx` | what the planner's screens share and no rule lives in: `OutcomeStrip` (a command's answer: headline, code, its own words with their line breaks), `NoteLines`, `SightChip` | S |
| `frontend/src/components/MenuBarPreference.tsx` | the checkbox for that preference, at the foot of the Projects screen whatever the planner's standing: shown as on only once the app says so, the app's refusal in the app's own words, "Try again" when it is wanted and its icon could not be made; it listens for `menu-bar:changed` before it reads, reads anew at every mount whatever the window's cache holds, and reads again for a change, also one that came while a reading was on its way; nothing where the app says not supported | S |
| `frontend/src/lib/hideGuards.ts` | what has to be put away before the window is hidden to the menu bar: `registerHideGuard(guard)` (returns its taking away); `holdWindowFor(start)` (starts work that needs the window and waits for it to its end whatever becomes of what started it: a microphone that is being asked for; starts nothing, `null`, while the window is being hidden); `runHideGuards()` (done when every guard and all kept work are; rejects when a guard fails); `answerHiding(answer)` (guards, kept work, then the answer) and `windowStays()` (nothing that needs the window is started from the app's asking until its answer is back) | S |
| `frontend/src/hooks/useHideToMenuBar.ts` | the page's answer to `menu-bar:hiding`: `answerHiding` with `menu_bar_hide_ready(request)` as the answer; no answer when a guard fails, so the window stays. Mounted once, in `Providers` | S |
| `frontend/src/app/Projects.tsx` | the planner's first screen (`/projects`): the enabled projects with what their numbers count, the registered projects that can be enabled (one that has no repository cannot), the whole library's last push, and at its foot the app's menu-bar preference (`MenuBarPreference`) | S |
| `frontend/src/app/ProjectPlanner.tsx` | one project's tasks (`/projects/:project`), by status; each row says what its session was last SEEN doing (not its status), what it asks, its messages in numbers and what is not settled, with the buttons `actionsFor` offers. Start, agree, hold, look and a message's sending are asked at once; “deliver now”, a stop and a giving up ask first (`ConfirmDialog`). A click on a row's Terminal is carried to the task's page (router state). New task, a message, and what the project's tasks are told about git are small dialogs here. Every answer is shown as it came (`OutcomeStrip`). The project's Driver stands beside the tasks (`DriverChat`): to their right in a wide window, below them in a narrow one, and only once the project's tasks could be read | M |
| `frontend/src/app/TaskPage.tsx` | one task (`/projects/:project/tasks/:task`): its status with every other status it can be given; its session as it was last seen, with hold, “deliver now”, stop, removal and giving up (each asked before it is done; a removal Claude Code refuses shows its words whole, and work is thrown away only on a second asking, with the word those words name, for the same session); its session's own terminal (`TerminalPane`; opened by a click only, also one carried from the project's list; not closed by leaving; its end told from a read ASKED FOR after the opening answered, `useStampedQuery` + `viewHasEnded`); its messages as they stand in line, of this session and of earlier ones (send again, drop, or use a text that never left for a new message); its file as it is in the library now, or why it cannot be shown; and what was asked for it. Its reads refetch on `native:changed` | L |
| `tests/native_hook_test.rs` | the BUILT binary's `native-hook` arm as Claude Code runs it (Unix): a follow-up printed as the `Stop` hook's answer and reported back; nothing printed and exit 0 with no app; and whatever follows `native-hook`, the binary is never the GUI (each run gets its own data directory, checked to be untouched) | S |
| `tests/native_library_test.rs` | `src/native/library.rs` against a real bridge, storage and git-backed library folder: a task file written, indexed and named in the history; a renamed file still its task; the boundaries file never written; credential and hidden files neither read nor listed; a save from a stale copy refused whoever holds it (a writer's first save, the same writer's older copy, a hand edit, a rename, two saves at once); the shrink guard kept for the Driver; what the Driver is shown and finds has its credentials taken out before any cut (a token across the 4,096th character of a line, across either end of a hit's stretch), a file that cannot be read whole left out and named, a folder replaced by a link leading nowhere, hidden and credential files not shown, searched or listed at any call, the Driver writing no file it may not read, and the library's files named with what the index says of them | L |
| `tests/native_driver_tools_test.rs` | the Driver's tools (`src/native/driver/tools.rs`), its digest, a conversation with it and the window's commands for it (`tauri_cmd::native_driver`, called below Tauri's layer) against the parts the app runs them with: a real bridge, storage and git-backed library folder, the native area behind its owner (`NativeHandle::begin`), its runner, its database and the keepers of its Drivers (`keep::Real`); only `claude` and Codex are stand-ins (Unix). The tools answer by their names and no other name does anything; the library read in lines and pages, listed and searched; a replacement and a revision land only over the read they name (one read, the user's edit, a second read, the late write from the first refused), receipts refused across files, kinds and hosts and forgotten in time; what is not the Driver's to read or write refused; a task of another project refused like one that is not there; a task marked, started and written to through the runner; a run's previews; a long list in parts; GitHub and the web when they are not to be had; the area closing; the digest made of what the project really holds, with the summary file written, hidden, replaced by a link and saved without its index; a note of the day (dated by bot-hq and written once, two equal ones at a moment, a new day, one with a heading refused, a hidden file left alone); the summary file only added to through the tools; a conversation through the app's own parts (the thread asked for in the user's checkout with the fixed instructions and the fifteen tools, the digest of what the project holds, a tool call answered through the owner, the Driver's answer saved, the area's end ending it); the weak hold of the area's owner (lets in, refuses when closing, keeps nothing alive); the app's closing word ending a conversation while a tool call of its Driver is still let into the area (the real `Handle::shut_down`); and a whole conversation through the window's commands (a message's id sent twice, each refusal, a request of Codex's shown, answered and then a record, stop and end bound to what they name, the last words only when asked for, the history, the changes passed on, and the refusal of an area that is not up) | L |
| `tests/native_border_test.rs` | reads each file under `src/native/` as Rust tokens (so comments and strings are not code): every `crate::` path must be on the allowed list (in `library.rs` alone also `crate::signaling::SignalingBridge`, the bridge's record of the library's last push `crate::signaling::{LibraryPushSeen, LibraryPushKind}`, `crate::meeting::tools::cl_exclusion` and the pinned reader `crate::agents::helper_reads::RepoReads`, each named as a single item); a root-level group or glob, a `super` chain above the area, `crate as`, `extern crate`, `bot_hq::`, a `path = …` attribute key and `include!` are refused, as is a file that does not lex; a second test proves the detector on each form; a third ties the one fact the area shares with the policy layer without naming it, the marker of a managed git hook: hooks the policy layer itself installs are the hooks the native checkout finds (`MANAGED_MARKER` is written down in both); a fourth ties the mark of a Codex home bot-hq manages for its participants: the hooks file the participant connector writes is one the Driver's `check_home` refuses | M |

**Entry points.** `main.rs`: the `native-hook` arm (`native::hook::run`, taken before any window) · `Handle::<Native>::new()` before the signal handlers · `tauri_cmd::native::start` at setup (the area starts by itself; `native:changed` and `native:driver` are emitted from there, and the app's search is handed in) · `see_out_at_exit` at `RunEvent::Exit` and `see_out_on_signal` in both signal tasks. The window: a `native_*` command → `NativeHandle::admit` → a method of `Native` (`area.rs`: `projects`, `board`, `page`, `enable`, `set_git_rule`, `look`, `create`, `mark`, `start`, `follow_up`, `send_again`, `cancel`, `hold`, `deliver_now`, `stop`, `remove`, `release`, `view_open`, `view_close`); a `native_driver_*` command → `NativeHandle::drivers` → `Drivers` (`driver/keep.rs`) or its `Requests`. Claude Code: a task's `Stop` hook → `bot-hq native-hook turn-end` → `hook.sock` → `HookServer` → `FollowUps::turn_end`. By itself: `Watcher::run` → `tick` → `act` → `Runner::pump` / `Runner::look_again`. The menu bar: the app's `Slot`, filled at setup on macOS (`MenuBar::start`); the main window's `CloseRequested` → `Slot::close_requested` / `hiding`; `RunEvent::Reopen` → `menu_bar::reopened`; the icon's menu → `os::on_menu_event`; the window's `menu_bar_*` commands.

**Seams.** The area names almost nothing outside itself (the border test's list), so its joins are few and each is a §14 row: the managed-hook marker it shares with the policy layer without naming it (#31); a task's terminal in the session terminals' registry, commands and events (#32); the library write through the bridge (#33); the area's end at each of the app's ways out (#34); the turn-end hook from Claude Code through the binary's arm to the claim (#35); hiding the window and the page's answer (#36); the command set and the window's `invoke` literals (#37); the mark of a Codex home that bot-hq manages for its participants, which the Driver refuses to run under (#38); the Driver's host on the Codex client's owner transport (#39); the library's reads through the classic pinned reader (#40); the Driver's GitHub and web tools on the meeting's readers (#41). By design it has NO join with the ring, the roster, the policy layer or the Tool Gate.

**Tests pin.** The border: every `crate::` path under `src/native/`, and the detector itself (`tests/native_border_test.rs`). The database: created twice without change, a file at another schema version refused and left byte for byte, one whole file left by `close` (`db.rs`). Task files: every byte kept, a renamed file still its task, a number carried twice held by neither (`taskfile.rs`, `tests/native_tasks_test.rs`); a save over a stale copy refused, the boundaries file never written, credential and hidden files neither read nor listed (`tests/native_library_test.rs`). The `claude` commands: the prompt after `--`, the kept variables, the recorded replies, a command over its limit killed alone (`claude_cli.rs`). The list: unreadable is unknown, "no process" only for the stopped row, an entry that could contradict takes it away (`registry.rs`). The runner: one operation on a task at a time, written down first; every refusal of a start; a lost launch reply found by the run's name; a wake only on "no process"; nothing repeated while an operation is unsettled; the Driver's stop, removal, "deliver now" and release refused; a request that names a run held to that run, also after waiting (`runner.rs`). Follow-ups: one durable claim per offer, the oldest waiting message first, none while held, attached or unsettled; a claim back to the queue only on the hook's "not printed", once (`followups.rs`), or for a wake that was never run or was refused as not trusted (`runner.rs`); the built binary's hook arm prints a follow-up and reports it, prints nothing when there is no app, and is never the GUI (`tests/native_hook_test.rs`); a write that fails is reported as not known, never as not printed (`hook.rs`). Receipts: by the row's shape and date, never by its words (`transcript.rs`). The watcher: what cannot be read changes nothing; a message called uncertain only late, from a reading begun anew, or when its record could not be read for the whole wait; copies written down and left alone (`watch.rs`). Views: only the newest closes; a client that ends by itself; a stop ends the view first (`view.rs`); a command terminal never under a session's key and without the session variable (`core/terminal.rs`). The area's life: the start counted, commands let in only while up, one ending within its deadline, the order of building and ending, a start that the app's closing overtakes (`handle.rs`, `area.rs`). The window: view logic and which buttons show (`nativeTasks.test.ts`), each screen against a stand-in backend. The Driver's commands: a message's id sent twice, each refusal in the keeper's words, a request shown, answered and then a record, stop and end bound to what they name, the last words only when asked for, a command that waits for its keeper keeping nothing let into the area (`tauri_cmd/native_driver.rs`, `area.rs`, `tests/native_driver_tools_test.rs`); a request's row read back as a record that is never called unanswered (`driver/requests.rs`). The Driver's panel: its words and rules (`nativeDriver.test.ts`), the message store (`driverSend.test.ts`), and the panel against a stand-in backend (`DriverChat.test.tsx`: a message asked about again as it was when its answer was lost, before or after it was saved, with another conversation there by then, and across leaving its page; a refused message sent again only as a new one; a message nobody holds told in no more words than its row has; a request said to be shown only when its own card is in view in a window that is to be seen, answerable on the backend's own word, said again when the word did not arrive, never for a card that is gone; an answer sent exactly as the request offers it; a lost reply told as not confirmed; records without buttons; an asking taken back; the event's reads one at a time). The menu bar: the order of a switching on and off and what each failure leaves, the hide handshake, Quit never a hiding (`menu_bar.rs`); the page's side (`hideGuards.test.ts`, `useHideToMenuBar.test.ts`, `MeetingDialog.test.tsx`, `MenuBarPreference.test.tsx`). The Driver's requests: each settled once, nothing answered in the user's name, the decision on record before it is sent, an opening that is given up or breaks off freeing its project (`driver/requests.rs`). The Driver's host: the command and the home it refuses, the first steps and what they do not set, a reader that waits for nothing, every kind of request to its place, a task that breaks off answered for once, each way the host ends and the order of its end, a shutdown that frees stalled sends and says when its time ran out, the real process ended with what hangs under it, a tool call that is not of the host's own thread never reaching the tools (`driver/host.rs`, against a stand-in for Codex over two pipes and, for the process, a shell). The Driver's tools: the exact list, a replacement only over the read it names, text made safe before it is cut, another project's task refused like one that is not there, the runner's refusals passed on (`driver/tools.rs`, `tests/native_driver_tools_test.rs`); the Driver's instructions one fixed text with nothing stored in it (`driver/prompts.rs`); the digest: five records under fixed keys, nothing stored able to end its wrapper, every value within its size whatever the project holds, a source that is empty, withheld or unreadable saying which, the summary file's note under bot-hq's date (`driver/memory.rs`, `tests/native_driver_tools_test.rs`); a revision of a task's file over what was read, every other byte kept (`tests/native_tasks_test.rs`). **Not pinned:** anything through the real window, the real `claude`, the real `codex`, the real icon or a real quit (stand-ins everywhere; checks on an isolated copy before the check-in); the `main.rs` call sites of #34 and #36.

**Recipes.** *Something new the user can do to a task:* the rule in `runner.rs` (or `tasks.rs`), a method of `Native` in `area.rs`, a `native_*` command in `tauri_cmd/native.rs` (let in by `admit`, bound to `Actor::User`), its line in `collect_commands!`, then `nativeTasks.ts` (`actionsFor` decides which button shows) and the screen. *A new `claude` command or reply:* only in `claude_cli.rs` (the argv builder, the reader of what it prints, the `ClaudeCli` trait and the tests' stand-in). *A new table or column:* `db.rs`; once a build with the area has run on real data, a new `user_version` with its own step, never a change in place. *A crate path the area does not name yet:* the list in `tests/native_border_test.rs` is the decision, not a formality: a new entry is a new join, and gets a §14 row. *Something to put away before the window is hidden:* `registerHideGuard` for what a component can stop at once, `holdWindowFor` for work that cannot be taken back.

---

## 13. Cross-cutting traces

1. **User message → agent.** `ChatInput` Send → `broadcast_message` /
   `send_user_response` (`src/tauri_cmd/messages.rs`, `src/tauri_cmd/tray.rs`)
   → `AppState::broadcast` (`src/core/state.rs`) → `broadcast_user_message` row
   (`src/core/broadcast.rs`) → `user_responded` (clears the halt slot, emits
   `HaltsCleared`) → `notify_ring_user_message` → `SequencerCommand::UserMessage`
   → `advance_turn` → `hand_turn_to` (`set_current_turn`, busy) → `deliver_backlog`
   → `deliver_batch` (`src/agents/spawn.rs`) → stdin → agent → stream-json →
   `pump_agent` (`src/core/pump.rs`) → `post_to_channel` row + `notify_message_persisted`
   → `bridge_subscriber` → `BatchEmitter` → `agent:messages:batch` → `ChatPane`.
   Stage: `stage_user_response` holds the text in `AppState` memory →
   `MessageStaged` → boundary → `StagedDeliveryDue` → main.rs → `deliver_staged`.
2. **MCP tool call.** agent → `/sessions/<id>/<slug>/mcp` → `handle_request` →
   `dispatch` → capability gate → `call_tool` (`src/signaling/jsonrpc.rs`) →
   bridge fn (`src/signaling/bridge/`) → storage → `SignalingEvent` → subscriber →
   Tauri event → `Providers.tsx` → store/query. Questions park (`session_tray`
   row + `PendingChoice`); answers return via `resolve_choice_confirmable` →
   `deliver_oob` (a user-authored row) → `user_responded`.
3. **git commit / push.** hook → `bot-hq policy-check <hook>` (`src/policy/hooks.rs`)
   → forbidden words on the message / added lines → immutable-migration guard →
   `check_findings_gate` (read-only sqlite, `BOT_HQ_SESSION_ID`) → exit code;
   pre-push → `Policy::resolve` → `/hooks/pre-push` → `request_approval` (tray
   gate latches the ring) → exit code. Bash → PreToolUse hook →
   `policy-check tool-gate` → `/hooks/tool-gate` → `park_gated_command` → tray →
   Approve → `execute_gated`.
4. **Session open / close.** `create_session` → `open_session`
   (`src/core/session.rs`) → roster seed → per participant: prompt compose →
   spawn config → `spawn_supervised_agent` → pump + epoch cell → `spawn_ring` →
   `boot_then_start` (BOOT, then first `UserMessage`) → watchdog. Close (UI or
   MCP) → `close_session` → `close_learnings::decide` → epilogue turn or
   `teardown_session` (kill, `storage.close_session`, withdraw tray, policy
   snapshot cleanup, `unregister_session`, worktree, `SessionClosed`).
5. **CL write.** `cl_write_file` (MCP) → path guard → `LIBRARY_GIT_LOCK` →
   `snapshot_outside_changes` → replace guard → atomic write →
   `git_version_library` (the target's own commit) → `cl_rescan` → index/atoms →
   `mark_cl_rescan` (close gate) → detached `scan_then_push` (secret scan, then
   push). UI twin: `src/tauri_cmd/cl.rs` → `cl_save_user_edit_blocking` (same lock, `(user)` commit). fs watcher → `cl:changed` → FE refetch.
6. **Plugin invoke.** iframe postMessage → `pluginBridge.ts` → `plugin_invoke_proxy`
   → `check_plugin_grant` (catalog ∧ enabled ∧ consent) → `dispatch` → storage /
   `AppState` (ownership-fenced) → response; heartbeat sweep in `main.rs` →
   `plugin:crashed`.
7. **A native task's start.** `ProjectPlanner` Start → `native_task_start`
   (`src/tauri_cmd/native.rs`) → `NativeHandle::admit` → `Native::start`
   (`src/native/area.rs`) → `Tasks::brief_at_launch` (a look at the task files,
   the brief as it is, the project's git rule) → `Runner::start` (an `ops` row
   first; its refusals; `Checkouts::refresh`; the `runs` row;
   `launch::write_settings`; `ClaudeCli::launch`; the session taken from
   `claude agents --json --all` by the run's name) → the status `running` and a
   line in the task file's log → `native:changed` → the planner reads again
   (`board.rs`).
8. **A follow-up to a native task.** `native_task_follow_up` → `Native::follow_up`
   → `Runner::follow_up_of` (`FollowUps::enqueue`, then `pump`: a wake only when
   the list shows "no process"). Otherwise it waits for the session's next turn
   end: Claude Code runs the task's `Stop` hook → `bot-hq native-hook turn-end`
   (`src/native/hook.rs`) → `hook.sock` → `HookServer` → `FollowUps::turn_end`
   (the claim, in one statement) → the hook prints it as the reason not to stop
   and reports back. Later `Watcher::tick` reads the session's transcript
   (`transcript::Follow`) → `FollowUps::accept`, or `mark_uncertain` when it is
   not found in time.
9. **Closing the window with the menu bar preference on.** `CloseRequested`
   (`src/main.rs`) → `Slot::close_requested` says `Hide` → the close is held
   back, `Slot::hiding` gives a number → `menu-bar:hiding {request}` →
   `useHideToMenuBar` → `answerHiding` (`frontend/src/lib/hideGuards.ts`: the
   guards, the kept work) → `menu_bar_hide_ready(request)` →
   `MenuBar::hide_ready` → `Os::hide_window`, asked once more on the main thread.

---

## 14. Seams — the joins between areas (from the 2026-08-15 audit)

A seam is PINNED only if deleting the join line reddens the suite; a test of each
half does not count. Details, evidence and the cheapest pins are in
`docs/plans/2026-08-15-rc3-audit.md` §W.

| # | seam | join | status |
|---|---|---|---|
| 1 | role prose + roster facts + rules + CL primer → system prompt (F/B2 → A) | `compose_system_prompt` `src/core/session.rs` | PINNED (extracted) |
| 2 | composed prompt → file → `--append-system-prompt-file` (B2 → A) | `participant_spawn_config`, `build_command` | PINNED |
| 3 | capabilities → allowed/disallowed tools / bypass (F → A) | `participant_capabilities` → `build_command` | PINNED |
| 4 | role Claude overrides → `--settings` + env (I → A) | `resolve_participant_overrides` → `settings_fragment`/`env_vars` | PINNED |
| 5 | per-agent mcp-config (signaling addr + user MCPs) (C1 → A) | `mcp_config_json` | PINNED |
| 6 | spawn env `BOT_HQ_SESSION_ID`/`BOT_HQ_AGENT` → git hooks (A → E) | `cmd.env` in `build_command` AND in `SessionTerminal::spawn` → `hook_session_id` | PINNED at both producers (`build_command_sets_the_session_id_the_hooks_read`, `the_pty_carries_the_session_id_the_hooks_read`) and at the consumer's block arm (`the_findings_gate_blocks_a_session_commit_and_skips_a_human_one`, round 8) |
| 7 | PreToolUse hook fragment → `run_tool_gate` (A → E) | `--settings` hook cmd → `hooks.rs` | PINNED as halves + argv |
| 8 | ring step → deal → persist (F ↔ B1) | `next_active_participant` → `hand_turn_to` → `set_current_turn`/`set_round_number` | PINNED end to end |
| 9 | deal → stdin → commit (B1 → A → F) | `deliver_backlog` → `deliver_batch` → `commit_delivery` | PINNED; failure path is `warn!` only (no event, no row) |
| 10 | pump → row → UI (B1 → C2 → G → J) | `notify_persisted` → `route` → `BatchEmitter` → `agent:messages:batch` | pump→notify UNPINNED; downstream PINNED |
| 11 | epoch cell shared by pump and ring (B2 wiring) | `deps.epochs[p.id]` vs `PumpConfig.turn_epoch` per slot | publish PINNED (`the_epoch_is_published_to_the_holder_before_its_rows_go_out`); the `session.rs` slot pairing UNPINNED (the epoch test installs its own cells) — a mis-pairing wedges the ring after turn 1; since round 11 both cells are filled in ONE pass |
| 12 | `ask_user_choice` park → answer → OOB row → ring (C1 → C2 → F → J → B1) | `ask_user_choice_inner`, `resolve_choice_confirmable`, `deliver_oob`, `user_responded` | PINNED at the bridge; core hop pinned by source-grep only |
| 13 | halt declare/clear (C2 → F → G → J; clear in B1) | `emit_halt_row`, `declare_session_halt`, `halt_declared` (main.rs), `user_responded` | bridge→ring PINNED; main.rs interrupt hop UNPINNED; clear pinned by grep only |
| 14 | approval gate latch/lift (C2 ↔ B1) | `notify_ring_gate(true/false)`, `Storage::pending_gate_ids` seed | PINNED end to end — `resolving_a_gate_lifts_the_latch_and_the_ring_deals_again` (durable row → latch → resolve → deal); the custom-menu lift by `a_custom_menu_approval_lifts_the_gate_it_latched` (round 11) |
| 15 | tool-gate hook ↔ `/hooks/tool-gate` (E ↔ C1 ↔ C2) | `park_gate` ↔ `handle_tool_gate` (inline literals both sides) | halves PINNED; HTTP join UNPINNED |
| 16 | `eyes_flag` → pre-commit gate (C2 → F → E) | `insert_finding` ↔ `query_open_blocking` (predicate restated 3×) | PINNED at the row; reviewer-down branch exists only in the MCP tool |
| 17 | `check_commit_message` ↔ commit-msg hook (C1 ↔ E) | one fn `first_forbidden_word` | PINNED (compile-time) |
| 18 | Stage (J → G → B1 → C2 → main.rs → B1 → J) | `stage_user_response` → `MessageStaged` → `StagedDeliveryDue` → `deliver_staged` | ring PINNED; core + main.rs hops UNPINNED |
| 19 | session open registrations (B2 → C2) | `register_session{,_awaiting,_activity,_phase}` inline in `spawn_session_handle` | reviewers + sequencer PINNED; the four inline ones UNPINNED |
| 20 | session close (C1 → main.rs → B1/B2 → C2 → G) | `SessionCloseRequest` → `close_session` → `teardown_session` | tool→event PINNED; main.rs hop + teardown order UNPINNED |
| 21 | CL write → index (C2 → F) | `cl_write_file` → `git_version_library` → `cl_rescan` | PINNED end to end |
| 22 | CL push after write; close-gate flags read before teardown | `push_library_after_write`; `close_gate_flags` in `close_epilogue_decision` | push PINNED; read-before-teardown order UNPINNED |
| 23 | FE hand-mirrors ↔ Rust structs (G ↔ J/K) | `stores/runtime.ts`, Providers activity payload, `ParticipantView` | UNPINNED by construction (import from `bindings.ts` where possible) |
| 24 | watchdog → attention → UI (B2 → C2 → G → J) | `notify_session_attention` → `session:attention` | decision PINNED; loop/dedupe/route/escalation UNPINNED |
| 25 | plugin invoke → grant → dispatch → kv (H → F) | `check_plugin_grant`, `dispatch` | PINNED; misses fail LOUD |
| 26 | `collect_commands!` ↔ `#[tauri::command]` set (G) | `src/tauri_specta_gen.rs` | UNPINNED (source-grep test recommended) |
| 27 | event-name consts ↔ FE listener literals (G ↔ J/K) | `src/tauri_events/types.rs` ↔ `Providers.tsx` et al. | UNPINNED both sides |
| 28 | mentions: picker → `parse_mention_slugs` → summons (J → B1) | `resolve_mentions` → `notify_ring_user_message(mentions)` | parser + ring PINNED; slug→id→ring hop UNPINNED |
| 29 | capability set → MCP tool gate (A ↔ C1) | `required_for` (one map, four consumers) | DERIVED + PINNED |
| 30 | boot orphan sweeps (G → F) | `halt_orphaned_busy_sessions`, `withdraw_pending_tray_for_closed_or_orphaned` | storage PINNED; main.rs call sites UNPINNED; predicate reads fail-open telemetry |
| 31 | the managed-hook marker (E ↔ O) | `MANAGED_MARKER` in `src/policy/hooks.rs` ↔ `MANAGED_MARKER` in `src/native/checkout.rs` (written twice: the border forbids the area the policy layer's name) | PINNED (`the_native_checkout_finds_the_hooks_the_policy_layer_installs`, `tests/native_border_test.rs`) |
| 32 | a task's terminal in the session terminals' registry (O → B2 → G → K) | `Views::open` → `TerminalRegistry::ensure_command` (key `native:run:<run>`) → `terminal:output` → `TerminalPane` | registry PINNED (a command terminal is refused a session's key and gets no session variable, `core/terminal.rs`; `view.rs`); the hop through the real window UNPINNED |
| 33 | the native library write → the bridge's guarded CL write (O → C2 → F) | `src/native/library.rs` → `SignalingBridge` (conditional on what the writer last saw) | PINNED (`tests/native_library_test.rs`: a real bridge, storage and git-backed folder) |
| 34 | the native area's end ↔ the app's ways out (O ↔ G) | `Handle::shut_down` ← `see_out_at_exit` (`RunEvent::Exit`), `see_out_on_signal` (both signal tasks) | the two helpers PINNED (`src/tauri_cmd/native.rs`); their `main.rs` call sites UNPINNED (a check on an isolated copy: quit, and the log's line) |
| 35 | the turn-end hook: Claude Code → the binary's arm → the socket → the claim (O ↔ G) | `launch::stop_hook_command` → `main.rs` `native-hook` → `hook::run` → `HookServer` → `FollowUps::turn_end` | the command's text, the built binary's arm (`tests/native_hook_test.rs`), the server and the claim PINNED; that Claude Code runs the hook and takes its answer UNPINNED (measured by hand on 2.1.322) |
| 36 | hiding the window ↔ the page's answer (G ↔ J/K) | `CloseRequested` → `Slot::hiding` → `menu-bar:hiding` → `useHideToMenuBar` → `answerHiding` → `menu_bar_hide_ready` → `MenuBar::hide_ready` | each half PINNED (`menu_bar.rs`; `hideGuards.test.ts`, `useHideToMenuBar.test.ts`, `MeetingDialog.test.tsx`); the event's name and the `main.rs` hop UNPINNED (as #27) |
| 37 | `native_*` / `native_driver_*` / `menu_bar_*` commands ↔ `collect_commands!` ↔ the window's `invoke` literals (G ↔ K) | `src/tauri_specta_gen.rs`; `usePlanner.ts`, the screens and `DriverChat.tsx` | the command set constructs, and the bindings name the Driver's eight commands (`builder_exports_to_typescript`); otherwise UNPINNED, as #26 and #27. The `main.rs` hand-in of the app's search and of the `native:driver` emit is UNPINNED too |
| 38 | the mark of a managed Codex home (A ↔ O) | `gate_command` in `src/agents/codex/home.rs` ↔ `MANAGED_MARK` in `src/native/driver/host.rs` (written twice: the border forbids the area the connector's name) | PINNED (`the_drivers_home_check_refuses_the_home_the_participant_connector_writes`, `tests/native_border_test.rs`) |
| 39 | the Driver's host on the Codex client's owner transport (O → A) | `Host::start` → `CodexClient::start_for_owner`; `impl Reply for CodexClient` (`respond`); `OwnerTasks::close` / `join` at the host's end | PINNED on both sides against stand-ins (`src/native/driver/host.rs`, `src/agents/codex/client.rs`); the real `codex` UNPINNED until the check-in |
| 40 | the native library's reads through the classic pinned reader (O → A) | `src/native/library.rs` (`pinned`, `text_of`, `search_inside`) → `RepoReads::{new, with_exclusion, snapshot, call("repo_list")}` in `src/agents/helper_reads.rs` | PINNED on both sides (`a_snapshot_is_the_whole_file_as_it_is_or_nothing`, `src/agents/helper_reads.rs`; `tests/native_library_test.rs` through the real `Library`); the border allows the one item (`tests/native_border_test.rs`) |
| 41 | the Driver's GitHub and web tools on the meeting's readers (O → the meeting) | `DriverTools::{github, web}` → `meeting::github::{resolve, Github::call}`, `meeting::web::WebTools::call`; the web is handed in by whoever makes the tools (the search needs the app) | the refusals PINNED (`github_and_the_web_say_when_they_are_not_to_be_had`, `tests/native_driver_tools_test.rs`); an answer from the real GitHub or the real web UNPINNED |

---

## Keeping this map current

- Add/move/delete a source file → edit its row (the test tells you which).
- A new area seam → add a §14 row with its pinning test (or `UNPINNED` + the
  cheapest pin), and cite it from both areas' "Seams" lines.
- Behaviour changes go to ARCHITECTURE.md; this file only says WHERE and WHAT
  JOINS WHAT.
