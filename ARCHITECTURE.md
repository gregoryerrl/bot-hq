# bot-hq — Architecture

This is the single source of truth for what bot-hq IS right now. It
describes the running system, not the original rebuild design — that
lives at [`docs/rebuild-archive/ARCHITECTURE-rebuild-era.md`](docs/rebuild-archive/ARCHITECTURE-rebuild-era.md).

For user-facing setup see [`README.md`](README.md). For what changed
per release (and what's deferred) see [`CHANGELOG.md`](CHANGELOG.md).
For WHERE things live — the codebase split
into areas with files, entry points, seams and tests — see
[`CODEBASE.md`](CODEBASE.md) (this file says what bot-hq does; that one
says where).

---

## Overview

bot-hq is a desktop GUI app for driving AI-assisted coding sessions
through an agent harness — N role-playing participants — with policy enforcement. Each
session spawns participants the user picks from their ROLES:

- A role holds a set of **capabilities** (ticked in Settings → Roles) and its own
  instruction prose. A FRESH install seeds one neutral role — `agent`, ordinary session
  capabilities, no prose (migration 0072) — plus a one-time Roles-tab offer to
  install the example pair, **HANDS** (executes) + **EYES** (adversarial
  reviewer); declined, the offer never returns, and an upgrading install never
  sees it. The author's own install keeps its HANDS/EYES rows — they are that
  user's configuration, not bot-hq's furniture.
- A participant is displayed as `ROLE · Model` and is never named after a person.

Every participant is backed by a `claude-code` subprocess. **Tool access is gated
on the participant's invite-time capability snapshot**, not on any name —
`signaling/jsonrpc.rs` states this in its module doc.

The spawn-side write denial is `--disallowedTools` subtraction, which is
fail-open: a deny-list cannot anticipate every mutation verb — `rm -rf`, `mv`,
`chmod`, `npm install`, and file-writing shell forms like `sed -i` all pass it.
The capability gate covers the MCP tools; the shell surface is covered by role
prose and the Tool Gate, not by the deny-list.

**There used to be a second backend** — bot-hq's own native Rust agent loop,
opted into per saved model. rc3 D9 deleted it (2026-08-12): the claude CLI is
the default model connector (the Codex CLI joined it 2026-10-21, per model row — D9 amended), "for uniformity", and the native connector returns
later as a plugin. Git history is the archive — `git show
c7bba28:src/agents/native/` is where it starts from.

bot-hq is an **agent harness** — describe it that way, never by agent count. A
session runs N participants (dialog default 1, dialog cap 4, backend cap 8),
each playing a role the user defined. A fresh install is born with one neutral
`agent` role and the optional example-pair offer (1.0.0 Batch 4); every other
role is the user's own creation.

A former helper agent, **Emma**, was removed from the core; a return as a
plugin is possible but unplanned (it is not on the plugin ideas list below).

The user directs the work and owns the decisions; the app is the bridge
between user and agents. Policy enforcement runs at two layers (MCP tool calls + git
hooks). One MCP server runs in-process, for agent ↔ UI signaling.

**Beside the sessions there is a second, separate area: the project planner**
(`src/native/`, §Native tasks). It starts, follows and steers Claude Code's own
background sessions, one per task, and runs no participant: no ring, no roster,
no policy layer and no hook of the sessions applies to it, and it changes
nothing of them. "Native" here means Claude Code's own sessions; it is not the
deleted native agent loop above. The user works it in its window, and a classic
session's controller works it through `app_control`'s action `native`. (Each
project there had a **Driver** of its own, one Codex conversation in text and
voice; it was removed on 2026-12-02.) Both areas are in the current build, side
by side; the sessions keep their roles, their ring and their policy layer.

**Not built: bot-hq as a harness wrapper only.** That is the author's stated
direction for bot-hq, recorded with its sources in §Future: bot-hq as a
harness wrapper only. Nothing else in this file describes it: the native area
is the part built toward it, and the classic machinery stays until the author
decides what its removal covers.

**Stack:** Tauri v2 shell + React 18 frontend, Rust core on a tokio
multi-thread runtime. Tauri owns the OS main thread.

---

## Process model

```
                    ┌────────────────────────────────────────┐
                    │  bot-hq (Rust binary, main thread)     │
                    │                                        │
                    │  Tauri webview ◄──── AppState (Arc) ───┤
                    │                       │                │
                    │   ┌───────────────────┴─────────────┐  │
                    │   │  tokio runtime (worker threads) │  │
                    │   │   - signaling::SignalingBridge  │  │
                    │   │   - internal MCP HTTP server    │  │
                    │   │   - per-session turn ring       │  │
                    │   └─────────────────────────────────┘  │
                    └────────┬────────────┬──────────────────┘
                             │            │
                    ┌────────▼─────┐  ┌───▼─────────┐
                    │ claude-code  │  │ claude-code │
                    │ participant 1│  │ participant N│
                    │ stream-json  │  │ stream-json │
                    └──────────────┘  └─────────────┘
```

Every agent is a subprocess.

**No native delegation.** Every newly started Claude participant loses the
native Agent/Workflow/Task tools, whether or not it can edit; Codex native
delegation stays disabled. Already-running processes keep their startup
inventory. bot-hq's own managed helpers (`delegate_tasks`, `helper_result`, the
**Sub-agent development** capability) were removed on 2026-12-02; their table
`session_helper_batches` (0111) stays, unread. A stored grant of theirs is
ignored wherever a role's capabilities are applied, and dropped when the role
is saved (the Roles tab, a controller's `save_role`).

**Claude tools outside the turn ring.** Both permission paths use the same
`--disallowedTools` entries for native delegation and for scheduling, remote
triggers, messaging, agent discovery, notifications, plugin saving, reporting
and worktree switching. The exact names live in `policy::read_only_rules`.
This affects newly launched classic Claude participants. The prompt gate still
checks self-started turns, including those from monitors and background jobs.

### One agent backend

`spawn_session_handle`'s per-participant loop has no branch: every participant goes through
`spawn_supervised_agent`, whatever model row it carries. A model whose
gateway does not speak the Anthropic Messages API therefore fails at spawn —
`validate_model`'s pre-flight (the **Test** button in Settings → Models) is
what surfaces that at configure time instead.

**A second backend existed until rc3 D9** (2026-08-12): a native Rust agent
loop, in-process, opted into per saved model, EYES-only. It was deleted
outright rather than feature-flagged, because a second runtime nobody builds
still costs every reviewer a re-read and every refactor a second case. What
made the deletion cheap is what made the loop additive in the first place:
`AgentHandle` is a pure channel struct — `core/pump.rs`, `core/sequencer.rs`, the
policy layer, the UI event path and the context meter speak only `AgentEvent`
and `OutgoingUserMessage` — so nothing downstream ever knew which backend it
had, and nothing downstream changed when one went away.

Each agent subprocess is spawned with:

```
claude -p \
  --input-format stream-json --output-format stream-json --verbose \
  --append-system-prompt-file <path> \
  --settings <per-role overrides json> \
  --mcp-config <per-agent-config.json> \
  --strict-mcp-config \
  --dangerously-skip-permissions
```

`--dangerously-skip-permissions` is intentional: bot-hq IS the policy
layer. claude-code's own permission prompts would double-gate and hang
the agent (the bot-hq policy gates already prompt the user). Enforcement
is provided by the policy layer + git hooks.

Two CLI behaviours are switched at spawn because they work against a ring
(both probed on CLI 2.1.284):

- **The commit attribution.** The CLI tells an agent to end commits with a
  co-author trailer. When the session's resolved policy forbids a word
  that trailer or the PR footer contains (`Policy::forbids_cli_attribution` —
  the hook's own matcher against the CLI's own text), `--settings` carries
  `"attribution": {"commit": "", "pr": ""}`, written last so no model row or
  role override brings it back. Otherwise the CLI's default is left alone.
- **The check-in reminder.** `CLAUDE_CODE_SILENT_TURN_REMINDER=0` stops the
  CLI's "the user hasn't heard from you in a while" nudge: every mid-turn line
  is stored, shown, and delivered to the peers, and the composer's status line
  shows the tool call in flight instead (`frontend/src/lib/runningTool.ts`).
  A value already present in bot-hq's own environment is inherited untouched.

Per-agent model swap via env-vars: `ANTHROPIC_BASE_URL`,
`ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_MODEL`. A model row may also carry
`models.cli_settings` (0079): a JSON object merged into the `--settings` argument
on **both** spawn postures — the read-only posture's `--settings` otherwise
carries only the compaction hooks, the zsh-trap lint and the hook of the three
opened reads (§Tool Gate). Its first use is
`modelOverrides`: the CLI resolves a model's context window from its own catalog,
so a model id newer than the installed CLI (`claude-fable-5-1` on 2.1.251) runs at
the 200k default whatever the registry says; mapping a known id to it restores the
real window. A role's own Claude-config override wins on any key both set. The
pump compares the CLI's first reported window with `models.context_window` and
posts one channel notice when they disagree by more than 20 %. The
`agent_configs` fallback tier has no such column, so it borrows `cli_settings`
from the registry row spawning the same `model_name` when one exists. The model is
resolved **per participant**, in this order
(`core/session.rs::resolve_participant_spawn` → `resolve_spawn_with_row`):

1. `session_participants.model_id` — the create dialog's pick for that
   participant;
2. else the participant's ROLE default (`roles.model_id`), re-read at spawn so a
   roster seeded before the role had a default still gets the current one;
3. else the `agent_configs` row for that agent name;
4. else the registry default, then the built-in default.

For a participant or role pick, the same read supplies the configuration,
row ID and display name for reporting a provider refusal. Fallbacks carry
no selected row.

Whichever id wins is looked up in the saved-model `models` registry for the
provider, base URL and token (its `context_window` is copied into the spawn
config but read by nothing — see the two-unread-columns note below; the live
context meter divides by the window claude-code reports per turn).

**Skill list.** Classic Claude participants start with
`SLASH_COMMAND_TOOL_CHAR_BUDGET=8000` on both permission paths. An inherited
value (even empty) or an explicit value in the launch settings takes precedence.
Role environment overrides are applied last. This limits how much space skill
descriptions take at startup. Skill selection, synchronization and planner
tasks are unchanged.

`BOT_HQ_SESSION_ID` is also injected so git-hook subprocesses can read
session-scoped state.

**The child's account is explicit (migration 0090).** Before any env of its
own, every spawn — the live participant (`agents/spawn.rs::build_command`) and
the Models "Test connection" probe
(`tauri_cmd/docs.rs::headless_claude_cmd`) — runs
`agents::spawn::apply_account_env`: the inherited auth/billing variables
(`AUTH_ENV_SCRUB`: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`,
`ANTHROPIC_BASE_URL`, `ANTHROPIC_PROFILE`, `ANTHROPIC_CONFIG_DIR`,
`CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_OAUTH_TOKEN` + its refresh / descriptor forms,
`CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`, the Bedrock / Vertex / Foundry switches)
are removed, then `CLAUDE_CONFIG_DIR` is set when the model row names a
Claude config dir (`models.claude_config_dir`; blank = the CLI's default
`~/.claude`). claude-code keeps one credential per config dir, so a second
subscription runs beside the first only when each has its own dir and a model
row names it ("Fable 5.1 · acct 2"). The dir is resolved ONCE per participant,
at its first spawn, and recorded on the row
(`session_participants.account_dir_at_spawn`, with the signed-in email and
organisation id `claude auth status --json` reported —
`core/session.rs::resolve_participant_account`); every later spawn reuses the
record, because the CLI's session store lives inside the dir and a `--resume`
anywhere else starts blank. A first spawn into a custom dir the CLI reports as
logged out is refused with the login command; an unreadable status never is.
That command, and the Model dialog's setup + optional config-share commands
(`account_setup_commands`, which checks the dir by Save's rules first), come
from one generator, `agents::account_setup`, in the shell of the machine bot-hq
runs on: POSIX sh, or Windows PowerShell 5.1 on Windows (junctions for the
shared folders, `mklink` for the two files, nothing ever deleted). A
dir is a credential slot, not an account (`/login` swaps the account behind the
same dir), so a resume that finds a different email posts a notice, and the
usage-limit mark (`account_marks`, 0091) is keyed by dir + organisation +
model (claude.ai limits are per model) against the identity reported at THIS
spawn: set from the CLI's own limit message for a subscription-billed
participant, shown as "limited until …" on the Models list and the New Session
dialog for that model's rows, and cleared by a clean turn on that account and
model that started after it, or by the user — advisory, never a refusal and
never a re-route. A mark with an empty model says that the provider refuses
the whole account (signed out, unpaid, not allowed). The pump sets it from the
class the CLI itself names (`agents::api_error`: Claude Code's `error` field,
Codex's `codexErrorInfo`), never from wording, at the first failed turn, with
one row, one `provider_limit` event ("refused: …") and a halt without a time
(`halt_refused`); any clean turn on the account that started after it clears
it, whatever the model (`clear_account_marks_before`). Whoever picks such an
account is told, and nothing is refused: `machine_state` has `refused {at,
line}` for it in both forms (`at` is its last refused turn), a controller's
`create`, `start`, `change_participant` and native `task_start` answer with
one `warning` (`bridge::refused_accounts`), and the row at a participant's
start names the folder. A refusal of another organisation is left out only
when the folder was seen signed in elsewhere after it
(`Storage::account_refusal`, also for the window's marks,
`standing_account_marks`); no process is started to find out. What a row's own
key or address takes from its folder is one condition
(`core::session::bills_a_subscription`; in SQL `storage::bills_its_folder`). `init`'s
`apiKeySource` is read on every spawn: a
subscription participant reporting anything but `none` (the measured
subscription value; `/login managed key` is the Console key) gets one notice,
and a dir whose `authMethod` is not `claude.ai` is treated as a Console login
— refused for a first spawn into a custom dir, noticed otherwise.

**LLM proxy (`src/agents/llm_proxy.rs`):** agents pointed at a
non-Anthropic Anthropic-compatible gateway (e.g. DeepSeek) route
their `ANTHROPIC_BASE_URL` through a local normalizing reverse-proxy. It
hoists the `role:"system"` entry claude-code injects into the
`messages[]` array (from a SessionStart hook's `additionalContext`) up
into the top-level `system` field, which strict gateways require.
Participants on the real first-party API bypass it.

The proxy sits on the only path there is. It used to be described as a
"CLI-path fixup", because the native loop built its request body itself and
put `system` at the top level to begin with; with one connector left, every
gateway-backed agent routes through it.

---

### Project Drivers

Each registered project has one built-in Driver when a role can supply
application control. The host adopts the newest eligible open controller
session already resolved to that project. Otherwise it records a session
with the active Driver role, or the lowest-ID active role granting application
control if no active role has the Driver slug. It uses the role's default
model and snapshots its grants at creation. Record creation starts no runtime.

At launch the host reconciles the project registry in the background, then
starts previously worked Drivers one at a time, leaving persisted Pauses in
place. A fresh Driver starts on explicit input. Opening its Classic view
or using Classic's bulk Restart agents leaves an unworked dormant Driver
down. Returning runtimes resume without a new orientation turn. After a
quiet start, the needs-direction chip and automatic nudge wait for a dealt
turn or new user input. Existing timers, watches and
staged user input keep their delivery rules. The control journal bounds its
wait for reconciliation so an error cannot prevent journal startup.

Closing a Driver frees the slot and keeps its conversation. Reopening it
restores an ordinary project session. Rename carries the association and
refreshes the project context of a quiet runtime. A direct Driver follows
checkout edits only before its first saved conversation, diff anchor, or
runtime work. A worked Driver keeps its folder and anchor until it closes.
A newly created replacement starts in the project's configured folder. An unset project
path keeps an adopted checkout, and adopted worktrees keep their placement.
Unregistering or deleting the project closes its Driver after confirming
shutdown, without a close-out turn. A failed
stop leaves its designation and project registration in place. An omitted
watch target for a project Driver covers the project's other sessions and
sessions it created or last instructed, including their closed history.
A retired controller seat does not remove a worker from that history.
Explicit watch targets retain their scope.

---

## Role prompts (user-owned data, seeded from the binary)

**A role's instruction prose lives in the `roles` table and is edited in
Settings → Roles** (rc3 D8/D10). It is the user's, not the product's: migration
0046 seeded `roles.description_prompt` byte-for-byte from the constants in
`src/agents/prompts.rs`, 0048 cleared the `builtin` flag so bot-hq claims no
ownership, and 0049 removed the agent names from the seeded text. Later
reseeds (0050, 0055, 0065, 0067, 0068) move the text the same way: each UPDATE is
guarded on the previous seed (`description_prompt = '<previous>' OR IS NULL`),
so a row the user edited is never touched and a cleared row takes the new
built-in; `seeded_role_prose_is_byte_identical_to_the_hardcoded_constants`
pins the migrated text to the constants.

Since 1.0.0 Batch 4 the constants are PRESET payload only
(`PRESET_HANDS_ROLE`/`PRESET_EYES_ROLE`, installable from the Roles tab's
one-time offer): the prose FALLBACK is deleted, so an empty
`description_prompt` means an empty role — "a default role with no instruction
prompt" is expressible, and clearing the box no longer resurrects 11.8 KB the
user just removed. (The old text continued: `resolve_role_prose` →
`builtin_prose_for_role`, keyed on the role slug). So clearing the box in the
Roles tab restores the built-in text rather than producing a role with no
instructions.

This inverts the old rule. The prompts used to be hardcoded *specifically* so a
CL edit could not break a role boundary; that protection now comes from
**layering order** instead: the generated capability section (spawn layer 6
below; layer 2 of the three-layer design) is emitted after every editable
input, so free text cannot grant itself
something the gate does not enforce. Migration 0044's schema comment states the
invariant — *"a role must not be able to author rules that contradict its own
capability set."*

CL still supplies per-project and per-user customisation on top.

System-prompt layering at session spawn (`src/core/session.rs::read_system_prompt`):

1. The role's instruction prose (`roles.description_prompt`, falling back to
   the seeded constant)
2. CL location anchor (`<data_dir>` path)
2b. Project CL index primer (when the session has a project) — the
   `cl_index_search` rows for the project (`file_path — description`,
   most-recently-updated first, capped). The table of contents only.
2c. Project focus (when the session has a project root). Each participant
   gets the same `<project CL>/focus.md` at spawn, in full through 96 KiB.
   A longer file contributes complete lines from the first 8 KiB and last
   48 KiB with a map of up to 12 KiB between them. The map lists level-two
   scopes in file order with line numbers and sizes. For scopes over 32 KiB,
   it adds level-three headings newest first. Fenced code does not contribute
   headings. Names are limited to 120 characters and can shrink further to
   fit more scopes. The map counts headings left out. Excerpts and headings
   use the stored text with any write-time masking already applied. Line
   numbers refer to the spawn copy. A missing file prompts creation.
   The spawn and write advisories still use the complete file's size
   (over 32 KiB) or at least five line-start `SUPERSEDES:` markers.
   This section precedes layer 6, which governs who may write the file.
3. Hardcoded universal rules (`agents::general_rules::GENERAL_RULES`)
4. `<data_dir>/library/custom-general-rules.md` (optional user additions)
5. `<data_dir>/library/custom-instructions.md` (user tweaks, loaded for
   EVERY agent — consolidated from the old per-agent
   `agents/<name>/custom-instruction.md` files)
6. Generated capability rules + the live roster
   (`agents::capability_prompt`, produced from the participant's grants —
   rc3 D3; nothing editable comes after it)
7. Resolved policy directive block (forbidden words list, push-gate
   mode, etc.)

Layer 1 (step 3) keeps shared rules including approval boundaries, listed
reads and handoffs. Layer 2 (step 6) adds operating instructions independently
for library writers, question and approval senders, participants who may halt
or close, gated command callers and reviewers who can file findings. It uses
the same capability snapshot as the grant and refusal lines, including for
custom roles. Without roster facts step 6 remains absent. Startup tests count
UTF-8 bytes for shared plus selected rules before project substitution, separate
from the existing grant, refusal and roster text.

Every step is additive. There used to be a step that took something
away — for native agents only, `strip_claude_code_tool_inventory` removed
the CLI tool inventory from the role prompt and `NATIVE_TOOL_ADDENDUM`
appended the loop's own tools in its place. It went with the loop (rc3 D9);
nothing subtracts from a prompt now.

Project conventions/notes **bodies** are deliberately NOT injected —
agents pull those via the `cl_index_search` MCP tool + `Read` on-demand.
That search, without a `query`, answers one page of 40 rows (`cl_index_page`:
the project's key files, the `_globals` files, then the newest), counts the
rest by folder and goes on with `offset`; with a `query` it answers every match.
What *is* injected (layer 2b) is the lightweight CL **index** for the
project: filenames + descriptions, so an agent that skips
`cl_index_search` on a cold start still knows what context exists to
pull. The index is fetched once in `spawn_session_handle`
(`storage.cl_index_search_agent`, the agent-visibility-filtered read) and
threaded into `read_system_prompt`;
`policy.yaml` is omitted from the primer (it's already rendered as the
policy block in layer 7).

---

## Turn coordination — the ring

Restarting host instructions (currently close-out) persist as `system_prompt`
rows with system origin. They retain host rendering while separating the UI's
turn age and tool indicators from earlier work. Passive `system_notice` rows
do not reset those indicators; this distinction does not drive scheduling.

**One participant holds the turn at a time.** `src/core/sequencer.rs` runs a
fixed rotation over the session's ACTIVE participants in `turn_position` order;
`on_mention` participants are skipped rather than handed a no-op turn. Each participant's pump (`src/core/pump.rs::pump_agent`) reports
`SequencerCommand::TurnComplete` when its turn ends — on BOTH the substantive and
the errored branch, because the ring steps on the completion, not on the text.

**Delivery is by cursor, not by forward.** A participant reads everything past
its own `participant_cursors` watermark when it takes the turn, and every
delivery is recorded in `participant_deliveries` with a nullable
`withheld_reason`. **Each wire leads with `[speaker]`** — the peer's slug (the
same handle `@mention` parses), `user`, or `system` (rc3 D23). Before that the
wire carried no author at all, and a participant handed four rows had to infer
which was the task and which was a peer's aside. **The tag also says when the
row was posted** — `[eyes · 2026-10-03T05:24Z]`, the row's own `created_at`
in UTC, to the minute (feedback #58). An agent has no clock; a turn is dealt
when a row lands, so the newest row's time is the time of the deal, and the
older rows show their age. It is the stored value rendered, never a line added
at delivery, so what a participant reads stays derivable from the row.

**A turn's backlog is ONE stdin write.** One outgoing message is one stream-json
line and claude-code opens a turn on the first line it reads, so delivering rows
one at a time handed a participant row 1 and then interrupted it with the rest:
measured over four sessions, the user's own message arrived somewhere other than
the front of the batch 37 times out of 44. Rows are joined with a blank line and
written together, so the backlog's last row — normally the user's, since a user
message is what wakes the ring — reads last. The splitter is the 200-row page
bound of `unread_for_participant` and nothing else; a deeper backlog is one write
per page, and the commit is all-or-nothing per page.

**A reviewer's first page opens with the turn digest** (feedback #76, carrying
#61; `src/signaling/bridge/turn_digest.rs`). A reviewer reads only its peers'
prose — their tool calls never reach it — so a Context Library write or a
session-doc write left nothing in the channel to review, and a gate the user
answered while the reviewer worked was a state it could contradict. The ring
asks the bridge for `turn_digest(session, slug, participant)` before the first
page of a dealt turn; for a participant the session registers as a reviewer it
lists, oldest first, the peers' (and the user's) CL writes (`cl_write_log`, fed
by `write_cl`; in memory, capped at 200 per session), the session docs changed
(`session_documents_changed_since`, by `updated_at` and `last_writer`, archives
left out) and the gated commands the user answered (`gates_answered_since`,
with `gate_ledger_state`'s verdict, exit code and output size and the first
output line), newest 30 within 6,000 bytes, earlier ones counted. It goes out
as the PREFACE of the same one stdin write (`deliver_batch_prefaced`), never as
a row — nobody else reads it. Its window is `[cursor, now]`: the `now` of the
last digest handed over (`digest_cursor`, committed by `commit_turn_digest`
only once the page LANDED, so a drain a user message cut short loses nothing),
or when there is none the time of the row the participant's channel cursor
rests on; a gate still running when listed is listed again, finished, next
time. Both maps die with the session (`unregister_session`).

**A turn's epoch is bound by the RING, not by the participant's own output.** The
sequencer publishes the epoch when it admits a nonempty page to the input channel.
An empty or cancelled deal leaves the last delivered epoch in place. The pump snapshots it on the
turn's first event — but never on a STRAGGLER, an event arriving after a
completion and before the next handover (rc3 D24). Binding one to the epoch it
just completed with means every later completion carries a retired number, is
discarded, and the ring stops on a participant it is waiting on. There is no hold queue and no forward that can be lost:
policies gate delivery, never persistence.

When a holder returns an older epoch, or the stall watchdog finds its turn
still open, the ring checks an independent report for the last page it actually
sent. Codex associates that page with its accepted turn id. A stalled turn
can also be checked by a metadata-only `thread/read` after its `turn/started`.
Claude Code echoes the page's UUID and emits `session_state_changed: idle`.
The pump orders those reports behind normal results. Subsequent input, active
work and runtime replacement invalidate earlier evidence. Only confirmed idle
can release the holder. The system notice and the watchable `ring_recovered`
event name the participant and reason. A recovery earns no vote. The
retirement wakes the participant's pump, which drops that turn's state at once
unless a newer turn is already bound (an atomic tool whose result never came
included), so a participant change at the released boundary does not wait for
a provider event a quiet stream may never send. The flag does not cover a
command bot-hq runs itself (`action_gate`) that is still in its interrupt
grace. A recovery on the runtime's idle report ends that turn's commands,
which stop within that grace whether or not a participant change follows.

The session counts independent holds for active atomic tools and output pumps
processing slow events. When one event has been in handling for 200 ms, that
pump holds the interruption guard until it observes an empty queue after
processing the queued events. The drain generation carries that observation
across a fresh event even when the progress observer misses the empty update. A matching tool result releases only its own
hold. Pause uses the existing eight-second cap on waiting for this guard.

At a staged boundary the ring reserves delivery until the stage worker's
outcome reaches its command queue. A watch wake during that handoff is withheld
under the watch's existing claim and receipt rules. Its notice can travel on
the user's deal.

**A second stage during delivery** (#307). `AppState` keeps the editable slot
and the response taken for delivery under one mutex. Each change writes the
remaining text to `sessions.staged_message` under the same lock. The send runs
outside it. The earlier message comes first, with a blank line between the two
when both have text. The paste limit applies to that combination. Taking back
the second leaves the first in storage. After a successful send, the stage
lock protects one more change before the ring learns whether to deliver again.
The next response loses picks for cards confirmed answered by the first
delivery's status read. If that read fails for a card, its pick stays.
If only whitespace and no picks remain, the slot is emptied. A changed response that
remains gets a fresh id so an edit based on the old read cannot restore those
picks. The first recorded answer stands. A different pick made too late is
discarded without a separate notice.

Failure restores the first with its original id if it stands alone. Otherwise
the two become one stage with a new id. The newer pick wins for a card named
twice. Editing the second stage does not replenish the first one's retry budget.
If writing the edit fails, a change of words is refused. An edit to the picks
alone still takes effect and the write failure is logged.

The delivery event carries the session and stage ids and the ids of the
response's answered cards. It carries no answer text. One listener for both
shells (`StageDeliverySync`) reads the slot in order with changes to it, even
when the session page is closed. A newer stage stays in view. A failed read
clears nothing. After a successful read, the window removes picks on those
answered cards even if a newer stage or draft stays.

When the session composer takes back a message with answers, it compares
the whole slot and stages the same answers without the message. This works
after a window reload because the backend still has the answers. The page
saves the draft when the change succeeds, before its final refresh. The
cached copy keeps the picks without the message, so changes to answers
still trigger a fresh read. Delivery of answers alone leaves that draft in place.

When the session composer changes picks on an existing stage, a refused
write gets at most two more attempts in the same queue turn. Each attempt
reads the slot again. An empty slot ends the change. A card that disappeared
from the slot stays out even if the tray still shows it. After the last
refusal the composer refreshes the slot without changing the stored answer.

A null cache entry when the event arrives usually means the user owns the
draft. But the ring can take a response before the first read
after staging. The session composer keeps the box read-only during the Stage
call and its refetch, even if the turn ends or the page is reopened. The
pending flag belongs to that session. The composer marks a successful Stage in the same
queue as the delivery handler. An edit or take-back, even one too late,
removes the mark. If the cache was null and no mark stands, the draft stays.
Otherwise an empty slot clears the delivered draft and files and advances
the composer's delivery tick. A draft taken back during the wait stays. Every
failed delivery asks for another read after restoring the stage, even when
it stands alone.
A restart restores the stored words as one response. **It loses the staged
picks. A crash after posting but before clearing the stored text can deliver
that text twice.** Only a pending card accepts an answer. A failed pick can
leave its card open even if the message went through.

An interrupted completion carries the host's interrupt epoch even when the
model produced no earlier event. Both connectors preserve their explicit abort
reason; a completion cannot claim a newer deal just because it arrived after
that deal. Busy marks also belong to an epoch, so an old completion or an empty
read clears only its own mark. Interrupted, stale, or failed reviewer turns do
not settle queued publishes; the next successful current turn can do so.
A Codex page of a newer deal that waits behind an INTERRUPTED turn (its steer
refused) has that turn's completion reported first, named by the driver as the
ring turn that turn carried (`AgentEvent::EndedTurnEpoch`). The pump labels it
so, not by the interrupt stamp: a Pause after the newer page was published
sets the stamp to the newer deal, and the pump leaves that stamp untouched;
the newer turn still starts, as that Pause's interrupt does not reach it. Any
other ending keeps the rule of one completion per dealt turn. A pump bound to a deal older than the interrupt
stamp ends that binding with the stamped completion, so no later turn inherits
the retired number; only a binding newer than the stamp is kept as a separate
turn.

**A turn nobody dealt stays unbound, and is stopped while someone else holds the
ring.** claude-code starts a turn by itself when a background task it ran
finishes. Its events are stragglers: it opens no epoch, and its completion leaves
the last real epoch in place, so a second one in a row is still recognised. If
another participant is busy, the pump asks `AppState::stray_turn` to stop it —
once, and never in the middle of a commit, push or migration — and the
participant reads what the task reported at its next dealt turn. With nobody else
busy it runs. **Nor is it stopped while the participant still has background
tasks running** (claude-code's own count, the `background_tasks_changed` system
event → `AgentEvent::BackgroundTasks`): the stop is claude-code's interrupt, which
cancels the process's background agents with the turn, so the turn runs beside
the holder and a notice says why.

**A Pause that holds (#216).** The rule: while a session is paused, no turn of
a participant begins and no model call is made, whatever started the turn.

- *The prompt gate* (`core/prompt_gate.rs`, `bridge/prompt_gate.rs`). Claude
  Code runs its `UserPromptSubmit` hook before every turn's first model call: a
  page bot-hq dealt, and a turn the CLI starts by itself — a background command
  that ended (by exit or by kill), a `Monitor` source that ended, a `CronCreate`
  job or a `ScheduleWakeup` that fired (probed on CLI 2.1.347). The hook
  (`policy-check prompt-gate`) asks the app; while paused it is refused before
  any request (the turn's result reads `UserPromptSubmit operation blocked by
  hook`, zero tokens) and what it carried is HELD, then handed back as the hook's
  `additionalContext` with the first dealt page after Resume, released only when
  that page's own id is echoed. A runtime whose hook never armed (a missing hook
  setup, `disableAllHooks`) is unguarded: the Pause stops its process instead.
  One result names no turn: a CLI resumed after its process was killed reports
  the background commands it lost with an `init` and a zero-turn
  `task-notification` result, and asks no hook (2.1.354). That is
  `AgentEvent::NoTurnRan`: a page dealt meanwhile stays open for its own turn.
- *A Pause during a running turn.* The Pause interrupts every participant. A
  turn the runtime started by itself (a stray, including one that only thinks:
  a model call with no text yet) is asked to stop at once, whoever holds the
  ring and whatever background work runs, and is ended with its runtime if it
  does not stop within `INTERRUPT_ESCALATION`. The Pause's process-level stop
  (`ActivityTracker::stop_unguarded_of`, generation-scoped) suspends or ends an
  unguarded runtime before any bookkeeping, and an end is confirmed (5 s)
  before the session reads paused. So is a stop: a `SIGSTOP` that lands while a
  process executes another program in its place (a launcher) is lost though
  `kill` reports success, so after each stop bot-hq reads the state of the
  group's processes back every 10 ms (`agents/stop_state.rs`) and sends the
  signal again to a group that runs, for at most 3 s (`spawn::read_back`). The
  same goes for a runtime that starts under a Pause, whose first moment is the
  likeliest to lose one. A stop never read back is said in the channel and
  reads `exit_unconfirmed`. On Linux a process whose `/proc` entry is there and
  cannot be read is asked for its group (`getpgid`): in the group in question,
  or when that cannot be told either, it counts as running.
- *Agent actions during a Pause.* An MCP call, a Tool Gate hook, a pre-push hook
  or a posture check of a paused session is refused at admission
  (`pause_admission`), and every agent-written effect checks again at its commit
  point: `storage/commit_fence.rs` (`with_commit_fence`, `Storage::fenced_writer`
  / `fenced_execute` — BEGIN IMMEDIATE, then the Pause ticket) covers tray cards
  and their replacement, queued and auto gates, close cards, session documents,
  halts, findings, feedback, Context Library saves (checked after the library
  lock) and question withdrawals. A refused call answers "This session was
  paused while this was being done…". User actions (answers, Discard, approved
  runs) and the host's own notices are not fenced.
- *What a paused session says.* `ActivityTracker::pause_reading`: `pause` =
  `at_rest` | `turn_in_flight` | `stopping` (the Pause's own stop not settled,
  or one not read back yet) | `exit_unconfirmed` (a runtime not seen to stop
  within 3 s, or an ended one to exit within 5 s; held until Resume), `paused_at`, `turn_in_flight`, `usage_after_pause` (model usage
  reported while the Pause was in effect, with its arrival time — the time it
  reached bot-hq, not when the call began). It is on the `session:activity`
  event and the `get_session_runtime` snapshot (the paused state only), in
  `app_control session`, `since` and `machine_state`; the journal writes
  `paused:<detail>` and a `paused_usage` row, which wakes a default watch.
- *When a turn began.* The tracker notes the time with each busy mark and drops
  it with the mark; the same deal marked again keeps it. `busy_turns` (turn slot,
  `started_at`) carries it on the same event and snapshot, and a new turn of a
  participant still marked busy sends the event too. The composer's age and tool
  count start there; without a start it shows neither.
- *A turn kept past its end.* A turn's pump clears its busy mark before the ring
  hears of the completion. An answer or a resume kept for the live holder that
  the ring reads in between marks the turn again (`RingState::remarked`); that
  turn's completion clears the mark, so a session at rest has no turn in flight.
- *When the wait is over.* An answer clears the awaiting flag. A gate that goes
  without one — withdrawn, or replaced — clears it when no gate is pending and
  no halt stands (`settle_awaiting`, over the reads `prepare_gate_release`
  decides by). The flag is never set back there: each raise is counted under
  the flags' lock (`AwaitingMark`), and a clear that finds the count moved, or a
  halt whose slot could not be written, leaves the flag.
- *Classic Codex.* Codex's app-server documents no turn that begins without a
  client request, and bot-hq starts one only at a dealt page. A turn of the
  thread bot-hq did not start is kept by its id: a stop interrupts it by that
  id and its completion reaches the pump. A silent one (a `turn/started` and
  nothing else) is not seen by the pump until it says or uses something.
- *Native tasks* have no prompt gate: a project Pause stops each session's
  process and its background commands. A session it cannot confirm only
  because bot-hq's own start, wake, stop or opening of that run is not settled
  is owed the stop, finished by the watcher once that settles while the same
  Pause stands; one whose ownership is in doubt is reported, never signalled.
- *Kept across a relaunch (#199).* A classic session's Pause is also a row of
  `session_pauses` (0120; `core/pause_record.rs`, `storage/session_pauses.rs`),
  written once the Pause's interrupt is under way: who took it (the user, or a
  controller and its session), when, and the participant whose turn it cut;
  its reading is refreshed when the stop settles (display only — no safety
  decision reads it). Each release (a Send, Resume, a controller's resume, the
  staged-answers release) deletes the row under the session's own serial lock
  BEFORE the latch is lowered, and puts it back if the latch never was; a
  delete that fails refuses the release and the Pause stands. A write the
  database refuses leaves the Pause in memory only and the channel says so.
  Once the row is written the window is told (`session:pause_stored`) and the
  Paused bar reads who took it and when. At boot `carry_pauses_at_boot` marks
  every open session's row `carried`, reads it `at_rest` and clears those
  sessions' turn record. A session with a row is started only by a release:
  the view's mount, a tray answer and the boot passes leave it down, a
  controller's `start` is refused (it needs an explicit Resume) and a
  controller's `send` is queued without starting it; any spawn of it latches
  the Pause before its tracker and ring are reachable, with no orientation
  turn. Its temporary halt's wake does not fire and a restart wake owed to it
  waits. Resume (or the user's Send) starts it paused, then releases it: one
  system row says it was paused across a relaunch, by whom and when, that what
  it held in memory during the Pause — a completion it was holding, a halt, a
  delegated message not yet stored — did not survive while the stored rows,
  tray items and documents did, and tells the participant whose turn was cut
  that nothing of it is replayed. The ring deals that participant (or whoever
  the user named), an overdue temporary-halt wake fires once, and a restart
  wake it was owed follows. `app_control session`, `since`, `machine_state`,
  `get_session_runtime` and `get_session_pause` report a dormant stored Pause
  as paused `at_rest`, with `paused_by`, the controller and `carried`. A
  Resume with no relaunch between is unchanged (the held completion is
  processed as before). The planner's project Pause was already durable
  (`projects_native.paused_at`) and is untouched.
- *Limits.* The sequencer's queue is not persisted: what it held during a
  Pause is lost across a relaunch, as the Resume row says. A release deletes
  the row before it lowers the latch; a cancelled release puts the row back,
  but an app that ends (a crash, a kill) between the delete and the lowering
  comes back unpaused — the release the user asked for, taken without its
  "paused across a relaunch" row. A session paused
  before any participant had a conversation comes back without its
  orientation turn. Background processes a participant already started keep
  running (they are user code; their ending is itself a gated trigger); the
  orderly restart path below handles them separately.

**Permanent participant stops on Unix (#312).** On close or replacement,
the connector allows two seconds to list the descendants of its own
unreaped child. An incomplete listing on Codex also takes the existing
`kill_process_tree` path while that child still owns its tree. Both
connectors kill the participant group and wait for the leader to exit
before sending SIGTERM to surviving descendants from the inventory.

For a supervised application restart the incumbent checks all registered
participant roots together before the existing group reaper runs. It
compares each root's PID and start with the identity taken at spawn,
checks parent links and rechecks each descendant's PID and birth before
each signal. One 250 ms grace follows SIGTERM, then SIGKILL for processes
still present. A failed or timed-out restart inventory (200 ms) sends no additional
signals. Identity checks run on blocking workers that cannot signal. The
stop task checks the deadline again before each signal and budgets 850 ms
for the entire roster including the grace and survivor checks. The panic
reaper, Pause, interrupt and halt behavior is unchanged.
Windows keeps its existing cleanup.

The restart record can carry a `background-survivor` milestone per
observed survivor (PID, kernel start identity and masked executable name)
or `background-unconfirmed` when coverage is incomplete. Only the
requester's wake notice includes those details. Recording is best effort.
If a process disappears during the walk and the list gave it children,
the check is incomplete. The walk stops at that broken parent link.
Processes already reparented before the inventory and children started
after it can escape the walk. The first install of this change still uses
the previous build's shutdown.

**Legacy native-child messages are not the participant's.** Newly started
participants have native delegation disabled, but an existing process may still
stream a native child's output. claude-code streams a
subagent's assistant messages and tool results on the parent's stdout, tagged
`parent_tool_use_id` (the parent's own carry `null`). `agents::events::translate`
drops them: they are neither chat rows under the parent's name, nor a turn the
parent opened, nor its context reading. The helper's work reaches the parent
through the Agent call's own result and its completion turn.

**A participant still orienting when boot times out is not dealt.** Boot ends for
the session at its timeout, but a shared orienting set — seeded on a first spawn
only — keeps a late participant out of the rotation, the summons queue and a
typed message's interrupt until its readiness arrives as
`SequencerCommand::Oriented`. A ring left with nobody to deal, or only with
participants that have voted done or passed a lap, holds for it instead.

**How a turn ends** (`TurnEnding`):
- `Spoke { peer_ack_override }` — substantive output. Steps the ring and RESETS
  the done-tally for the whole session.
- `Done` — the consensus vote. Recorded per participant.
- `Passed` — declines the turn without voting done. Casts no vote and retracts
  its own — **both the done vote and the participant's phase vote** (D37) — so a
  participant that is blocked rather than finished cannot complete
  a tally by accident.

**Two participation modes, and both of them do something** (rc3 D18):
`active` is in the rotation, `on_mention` is not. An `on_mention` participant is
spawned and waits; the USER hands it a turn by naming it. `observer` was a third
and is gone — it was spawned, handed no turn, delivered nothing and could not
vote, so it read nothing, said nothing and billed for existing.

**A mention is a wake target, not addressing** (rc3 D17). Typing `@advisor` in
the composer opens a picker of this session's participants; the chosen slug is
parsed out of the user's row (`core::mentions`), resolved to a participant id,
and carried on `SequencerCommand::UserMessage`. That participant takes the NEXT
turn and only that one; the rotation then resumes from where it was, because the
ring steps from an ANCHOR that a summoned turn does not move. Several mentions
queue in the order written.

**Only the user may mention.** The parse has one call site, on the path that
writes the user's own row, and the function is private to `core::state` — so a
participant that types `@advisor` writes text and nothing can act on it. Peer
mentions would compose into a summon loop nothing catches: every turn
substantive, so the tally never completes, spin detection never fires, and only
the round cap ends it.

**How a cycle stops**, in order of how often it should fire:
1. **Consensus** — every active participant holds a done vote
   (`all_active_voted_done`, which filters on `enabled && participation_mode ==
   "active"`, so an `on_mention` participant never blocks a halt).
2. **A halt** — `mark_awaiting_user` / `halt` (and `request_phase_advance`)
   declare the session's halt: the bridge sends `SequencerCommand::HaltDeclared`
   carrying the DECLARER's participant id, and **the ring stops where it
   stands** (rc3 D35, 2026-08-14 — the user overruled D22's courtesy lap: *"a
   halt is a halt"*). If the declarer holds the turn, that turn ends; a
   non-holder's declaration latches the next deal. The declarer's own
   generation is interrupted so the declaration is true. An **approval gate**
   (`action_gate` — a Tool-Gate park or `require_approval: true` — the
   pre-push hook, the reviewer-down override) latches the ring the same way
   through `GateOpened`/`GateResolved`. An ordinary **question**
   (`ask_user_choice`) touches NONE of this: it parks in the tray, the session
   keeps working, and the answer arrives as a user row at the next boundary —
   and since round 12 so does an agent's **`request_approval`** (a `request`
   row: the user's split, "request_approval is tray parkable, approval_gates
   are session blockers"; it is audited in violations.jsonl but latches nothing).
   (D22's lap existed because halting at a first-turn park made a participant
   that asks every turn unreachable to its peers — `s-e8a20797`; a question no
   longer reaches the ring at all, so that failure cannot come back this way.)
   Since round 10 the RELEASE of a holder-declared halt waits for the
   halted holder's completion: the holder's turn ends ring-side at once, but
   its process is still finishing (the halt tool's result, the D35 interrupt
   on it), and a message dealt into that window is folded by claude-code
   into the OLD turn — its answer comes back under the old epoch and the ring
   discards it (five live traces, ~95 s each until the idle nudge). A
   `UserMessage` arriving while `RingState::winding_down` names that holder
   is stashed (`RingState::stashed_release`; two in the window merge, in
   order) and replayed through `release_ring` on its completion (live or
   discarded), on its respawn, or after `HALT_WIND_DOWN_GRACE` (3 s) —
   whichever comes first. The grace is a deadline armed at the first bounded
   read after the stash (round 11), not an idle timeout re-armed by other
   commands; it does not run under a pause — the ring's own flag OR the
   activity tracker's latch — and re-arms in full when the pause lifts.
   **A TEMPORARY halt** (round 12, the user's 2026-08-19 shape: *"HALT;
   TEMPORARY HALT 00:03:57"*) is the same slot with `halt_wake_at` set
   (migration 0069): `mark_awaiting_user` / `halt` with `wake_after_secs`
   (10–3600) — for a wait on something EXTERNAL with an ETA (CI, a deploy),
   so an AFK user never holds the floor for an event that already happened
   (`s-1c29c521`: two agents halted on CI, nobody awake when it finished).
   The banner counts down (`HaltBanner`, `TEMPORARY HALT · wakes in mm:ss`);
   at the instant the bridge (`fire_temporary_halt`) re-reads the slot — a
   newer halt, an answer or a close before then cancels the wake — skips
   under a pause, defers behind an open gate (re-checks every 30 s, up to 10,
   then gives up with a notice), then posts a system row, clears the slot and
   SUMMONS the declarer (`notify_ring_user_message` with that one id) for a
   turn. Armed in-process by the declaring tool and RE-ARMED from the slot
   when a ring registers (`register_session_sequencer` → `rearm_temporary_halt_for`),
   so a relaunch or lazy respawn honours a pending wake without a boot-time
   sweep over ringless sessions.
   **The last gate resolving can itself wake queued work.** Once its answer
   or command result has been delivered, an idle ring serves its stored user
   release, reviewer summons, staged response or eligible unread rows. A live
   holder, Pause, boot, explicit halt or another gate still takes precedence.
   A close approval clears the latch quietly before requesting close-out.
   The bridge returns a receipt when it queues that gate transition; AppState
   then sends no second release or cleanup. Questions and ordinary approval
   requests still send one non-preempting notice, suppressed during Pause;
   the ring decides when the live turn can safely read it.
   With no next turn, the host leaves a recap; approval alone is never called
   proof that a command finished. A non-preempting answer observed during
   backlog delivery is deferred without cutting that delivery short.
   An internal retry retires a prior mechanical host recap only after its
   first page actually reaches the participant. An empty deal, missing input
   or stopped drain does not clear it. The author-predicated halt update and
   gate/Pause checks preserve agent halts and active approval waits.

2b. **The all-pass lap** — a full lap in which every dealt participant PASSED
   yields to the user with a visible notice (rc3 D27, `announce_all_passed`):
   nobody had anything to add, and the only party who can change that is the
   user. A staged message is delivered at that boundary like any other.
   The ring counts accepted pass completions from the current lap and requires
   all currently dealable active participants to have passed. It never derives
   an all-pass lap merely from a lack of speech. A new user release clears that
   accounting; a tray answer received while a generation is still live waits
   for its completion, regardless of the UI's busy flag. That wait has no
   interrupt wind-down deadline: an answer does not interrupt ongoing work.

   **On a watch's wake the released halt stands again.** The wake clears the
   controller's halt. On a full lap of passes the ring puts the saved halt
   back (`SignalingBridge::restore_released_halt`) with its text, declarer and
   any future wake time, which the channel notice includes. A future timer
   also survives speech in the woken participant's first turn, including a
   pass overridden by the combined length of a `say` line and closing text.
   Another substantive turn by that participant supersedes the timer. For
   a plain halt the participant must pass. Peer speech replaces neither. Any newer
   halt, user message, answer or Resume replaces the in-memory record
   (`released_halts`, written by `deliver_wake`). The ring latches
   on it as on any declared halt, so a relay deals nothing under it. A `hold_for`
   is not put back, nor a halt saying that its declarer cannot work
   (`close_learnings::says_unwell`); an app restart in between leaves the generic
   halt.

   **A ring starts under a controller's hold.** It reads the session's stored
   halt before its first deal and latches on a hold; while that cannot be read it
   deals nothing and looks again. A halt that an agent of the session declared is
   not latched there: a message or a wake that comes after the start deals.

   **A user message releasing Pause owns the next deal.** The ring replays
   held state changes before that message, preserving gates, vote retractions
   and mentions, but does not deal or declare consensus from a held completion.
   An internal `PauseReleased` marker ends this replay and issues the one
   release. Otherwise the held completion and the message both deal, and an
   empty second deal can falsely announce all-pass while the first one runs.
3. **Spin detection** — token-set Jaccard at `SPIN_SIMILARITY_THRESHOLD` (0.85)
   over ONE participant's output across rounds, for `SPIN_BREAK_STREAK` (2)
   running. Cross-agent echo is impossible in a ring; self-repetition is not.
   A pass deliberately does not trip it.
4. **Round cap** — a crude backstop at 500 LAPS (one lap = one full pass of the
   ring), `0` = off, per-session override on the policy chain. High enough to be
   invisible in normal use; firing posts a visible row (rc3 D7).
5. **Errored turns** — a turn claude-code ends `is_error:true` (an API failure;
   a turn bot-hq itself interrupted is excluded) steps the ring like any other,
   and TWO in a row from one pump fill the halt slot with the error line as the
   banner. Round 12 put a retry ladder in front of that halt for TRANSIENT
   failures (`core/pump.rs::transient_error` — the socket errnos, `fetch
   failed`, `overloaded`, HTTP 502/503/504/529 beside an HTTP word; or the
   harness's own class for the failure the turn ended on, `NamedFailure::may_pass`): the pump
   posts a notice, waits 30 s → 2 min → 10 min (`RETRY_LADDER`), posts a nudge
   row and sends `SequencerCommand::Summon` — a D17 summons with no ring reset,
   dealt at once if the ring is idle, after the current turn otherwise; the
   fourth transient failure halts, the banner saying the retries happened, and
   a clean turn resets the ladder. A process that DIES is the supervisor's
   (`spawn.rs::supervise` respawns with `--resume`), never this ladder's.
   Just before this halt, and before a refusal's, the pump records whose turns
   fail (`bridge::failing`, in memory): since when, on what (`network`,
   `provider`, `refused`, `other`: `failing_on`, from the class and the status),
   the CLI's line and the account: by its folder, or by the model row that has a
   key of its own. The line is masked in the whole text and only then cut
   (`shown_line`), there and wherever the pump quotes a failed turn. A turn that
   works, a limit, a
   new runtime or the close takes it away; a relaunch forgets it. It is
   `SessionRuntime.failing` for the window, and `controller_stuck` names such a
   controller also when a watch would wake it.

**The bilateral router this replaced was deleted 2026-08-13** (task 14). It
forwarded each of two participants' turns to the other through a central task
with a hold queue, a volley hard-cap and a convergence breaker, and had no third
case — it was the last thing holding a session to two participants. Every
behaviour it encoded carries a verdict in
[`docs/plans/2026-08-06-router-behaviour-inventory.md`](docs/plans/2026-08-06-router-behaviour-inventory.md):
12 PRESERVED (each with a named test in `core::sequencer`), 6 DISSOLVED
(structurally impossible without a hold queue), 2 DROPPED with stated reasons.

---

## Context compaction — the handoff doc

claude-code compacts a participant's context when it fills: everything before
becomes a summary, and what the user said an hour ago survives only if the
summary kept it. bot-hq cannot prevent that, so it makes three things
mechanical (feedback #54 / #63 / #67 / #74 / #81):

- **A warning before.** At each turn end the pump compares the participant's
  context reading with two thresholds timed from the point claude-code
  compacts (`core/pump.rs` `compaction_point_in`, `context_row_thresholds`):
  the first row 6 % of the model's window before it (at least 25,000 tokens),
  a last call 2 % before it (at least 15,000). The point is 33,000 tokens
  under the window claude-code compacts in, and since CLI 2.1.334 that is
  400,000 by default for a current model with a native 1M window
  (`agents/compact_window.rs`): it compacts at 367,000, and the rows come at
  307,000 and 347,000. The spawn passes that default by name
  (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`), so it holds for a resumed conversation
  too. A window the row's own CLI settings name stands and is reckoned with.
  Every other row gets no variable and is reckoned with its whole window
  (another provider, a model with a smaller window, an id that cannot be
  placed): 142,000 and 152,000 on 200k. Codex has its own point. The rows and
  the reminder below say how many of the tokens before the compaction are
  used, and the window's meter measures the same (`compacts_at` on the context
  event). An automatic compaction more than a tenth away from the reckoned
  point leaves one warning per participant and pump in the app log, with both
  numbers and the CLI's version. One channel row per
  threshold (`context_threshold_notice`), ending with the state of the
  participant's handoff doc. The latch re-arms on a compaction, or once a
  reading falls under half the first threshold, so every fill of the window is
  announced, not just the first, and a reading hovering under a row never
  re-fires it.
- **A row when it happens.** claude-code writes
  `{"type":"system","subtype":"compact_boundary","compact_metadata":{…}}` to
  stdout; `agents/events.rs` turns it into `AgentEvent::Compacted`, and the pump
  posts one row every participant and the user read: who, the token counts, and
  whether the handoff doc was put back. It is handled before the turn logic,
  like the background-task count: a compaction is not the participant speaking.
- **A summary that knows the doc's age.** Every participant is also spawned
  with a `PreCompact` hook (`policy-check pre-compact`, a 10 s timeout). It
  reads the same rendered file as the put-back below and prints
  `agents/handoff.rs::compaction_instructions`; claude-code appends a
  PreCompact hook's stdout to the prompt that writes the summary (probed on
  2.1.291). The hook asks for at most 12,000 characters with a handoff and
  20,000 without one, including the closing section. It asks the model to
  avoid duplicating restored material and keep active user instructions,
  limits and approvals at risk of loss verbatim. The closing section covers
  changes since the last handoff or the whole session, with instructions and
  their times, decisions, what was done with its evidence, what is in flight,
  open ids, and what in the doc is no longer true. The summary is the one
  artifact written AT the compaction, so this is what keeps the time between
  the doc's last write and the compaction from being lost. The hook always
  exits 0 and prints plain text: an exit 2, or stdout parsing as
  `{"decision":"block"}`, would block the compaction. It has no side effects,
  because the CLI may run it early (its precompute path) or twice.
- **One document put back.** The custom session doc `handoff-<participant
  slug>` is the participant's own (a peer's write to it is refused; the user
  edits it in its tab). The session-doc store mirrors every write and delete of
  it to `<data_dir>/.local/handoffs/<session>/<participant>.md`, already
  rendered (`agents/handoff.rs`: a header, the body up to a 9,000-byte budget,
  and where to read the rest). Every participant is spawned with a
  `SessionStart` hook, matcher `compact`, that runs `bot-hq policy-check
  compact-handoff`; it prints that file and claude-code puts a hook's output
  into the compacted context. It stamps the doc's age into the header as it
  prints ("last written T — 38 minutes before this compaction",
  `handoff::stamp_age`), and the header says which source wins per claim: the
  summary for anything after T, the doc's own words for anything before it
  (above all the user's instructions it quotes). Hook output over about 10,000 characters is
  replaced by a preview, hence the budget. The stream's `hook_response` for
  that hook is recognised by the file's opening marker, so the compaction row
  says "put back" only when it was.
- **Current state at compaction.** Claude runs `policy-check compact-state`
  separately after `compact-handoff`. Codex injects the same signed read
  behind the handoff, even if there is no file. It has its own 2,500-byte
  budget. Both clients ask the host over loopback with the runtime's
  ticket, without proxies or redirects. An unavailable host or a timeout
  yields a single notice. The host checks the ticket before reading and
  again before signing. The block names the phase, branch, HEAD and change
  count, open cards and gates for this participant, session findings and
  document times. Approved gates remain visible while scheduled or running.
  A recorded start without a live runner or result is marked unconfirmed.
  Pause and halt times are shown separately.
  A controller also gets its directed sessions and halt
  excerpts, watches and pending ids, active native tasks and reviews,
  and its last ten action records with available reasons. The host
  rechecks its grant, masks values before shortening them and identifies
  omissions. No cursor moves and no delivery is claimed by the read.
- **Unread gate results survive a newer handoff** (feedback #112, migration
  0106). A gate's `resolution_row_id` links its latest recorded answer/output;
  a later scheduled run replaces the earlier approval receipt. After a successful
  MCP call, the issuer receives a second text block for up to eight unannounced
  results. `gate_result_notices.noticed_at` records that notice separately from
  actual channel delivery; it never advances the channel cursor.
  `gate_result_notices.delivered_at` preserves gate-specific delivery proof
  beyond telemetry retention, including delivery before a result was linked.
  Per-reader mirrors at `.local/handoffs/<sid>/<slug>.gates` retain results
  without delivery proof, independent of handoff timestamps. They refresh on
  result linking, delivery and handoff write/spawn; empty mirrors are removed.
  Claude's separate `compact-gate-results` hook and Codex's compaction injection
  consume the same mirror (up to eight records, JSON-quoted output tails, a
  6,000-byte cap). The notice and excerpts direct the agent to `gate_status`
  before reporting an outcome; an exit code alone is not a success claim.
  Legacy results whose delivery telemetry was already purged may be replayed
  conservatively. Direct `gate_status` reads do not count as channel delivery.
- **The user's own words put back verbatim.** A summarizer paraphrases, so what
  the user said since the doc was last written comes back as written: a separate
  command in the same `SessionStart:compact` group, `bot-hq policy-check
  compact-user-words`, prints `<data_dir>/.local/handoffs/<session>/user-words.log`
  filtered to the entries after the participant's doc time (read off its
  rendered file; the whole session when it has no doc), newest kept under its
  own 9,000-byte budget — claude-code caps each hook's output on its own (two
  9 KB outputs arrived whole where one 18 KB output became a preview, CLI
  2.1.291), and the commands landed in settings order, so the words follow the
  doc. The file mirrors the `session_user_words` table (migration 0092),
  re-rendered on every record and at spawn. What counts as the user's words is
  the CALLER's decision (`core::Authored`): a typed Send and a staged message
  are recorded; the resume notice, the close-out prompt, a plugin's send and
  the prompt of a plugin-created session — all posted in the user's voice —
  are not; a tray answer is
  recorded as the pick with the question it answered (gate: the verdict with
  the command's first line), never the row's body with the gate's output. The
  put-back's precedence has three tiers: the user's verbatim words over the
  summary's account of them, the summary for anything else after the doc's
  time, the doc for anything before it. The compaction row counts the messages
  put back.

- **The mid-turn reminder (B1e).** The context rows are built from the
  `result` event, so they reach a participant only at its NEXT turn — and 8 of
  13 executor fills in two sessions compacted inside one turn with no row
  first (EYES' count, s-079dec53). Every top-level `assistant` message carries
  its API call's prompt size, which `translate` now emits as
  `AgentEvent::AssistantUsage` (`events::used_tokens_of`, the turn-end
  numerator's sum). The pump measures it against the window the last `result`
  reported, and in the first turn after a start or a resume, before any, against
  the model's own (`compact_window::window_until_reported`); when it crosses a `context_row_thresholds` value not yet marked
  this fill, it writes `<data_dir>/.local/handoffs/<session>/<participant>.due`
  (`handoff::due_text`: the figures, the doc's name, what to do). A third
  PreToolUse hook on BOTH postures and every tool (no matcher) — `bot-hq
  policy-check handoff-due`, its own entry, never a branch of the Tool Gate's
  allow path — prints that file as `hookSpecificOutput.additionalContext` and
  nothing else, exit 0 (probed on CLI 2.1.291, s-42bf34b3: the context reached
  the model in `-p` stream-json, and a `Bash(git commit:*)` deny under
  `dontAsk` still refused the call beside it). So the participant reads the
  reminder on its next tool call, mid-turn, and keeps reading it until it
  writes the doc: `Storage::sync_handoff_file` — the one choke point every
  handoff-doc write passes — removes the file. A compaction removes it and
  re-arms the fill; so does a reading under half the first threshold. One
  reminder per threshold per fill (the first row and the last call).
- **What was written and not posted (feedback #244).** A line a Claude
  participant writes before a tool call can arrive as a thinking block, which
  is never posted. A Claude model's own reasoning arrives as a signed block
  with an empty `thinking`, so a block that carries text is such a line:
  `events::UnpostedLines` counts it and reports `AgentEvent::Unposted` at the
  call or the turn's end. It stays silent for a model that is not Claude's,
  for a runtime that has sent no empty signed block, after a posted line since
  the last tool result, and for good once thinking text was followed directly
  by posted text (shown reasoning summaries). The pump adds the COUNT, never
  the text, to `<data_dir>/.local/handoffs/<session>/<participant>.unposted`;
  the `handoff-due` hook claims it on the participant's next tool call (rename,
  read, delete: told once; a helper's call leaves it), or the next dealt page
  opens with it and takes it off the count once the page has landed. The count has
  an identity that stays while it grows (`<chars> <uuid>`; a bare number is still
  read), and a page takes off only the one it told: a count that a tool call
  claimed meanwhile and that began anew stays whole. The same count can be told
  twice then, never lost. A start on
  a new conversation drops it (`Storage::untold_at_start`). Every
  failure on this path is logged and dropped: no turn, tool call or delivery
  depends on it. The Codex connector never reports one.
- **Why a turn was cut.** A turn bot-hq ends stands in the participant's own
  context as "[Request interrupted by user]" or a refused tool call, whoever
  ended it. So an interrupt sent to a participant in a turn notes its reason
  (`agents::turn_cut`: its own halt, a Pause, a newer typed message, a turn it
  started itself, bot-hq's own stop) in `<participant>.cut` beside the count
  above, and the next dealt page opens with one sentence, before the digest.
  A halt that bot-hq declares under a participant's name (`HaltAcked` with
  `own: false`) follows a turn that has ended, so it notes a reason only where
  it cuts a generation the runtime had started itself. A restart for a
  configuration change or replacement of a stale session handle notes the
  reason for live turns it stops, skipping a participant already gone or
  interrupted in that epoch. Codex notes its request to interrupt an active
  turn when the tool gate hook failed to run. An ordinary refusal by the hook
  is not such a failure. The file keeps one entry per reason, so repeated
  stops of the same kind before delivery can count as one.
  The note goes once the page has landed, and with a new conversation. A stop
  of bot-hq is noted at the next boot, only for the turn holder the ring left
  in the record of a session last seen working.

The hooks fail open: with no file they print nothing and exit 0. The files are
rendered at spawn too (the doc's as "you have no handoff doc" until one is
written) and removed when the session closes.

## Tauri + React UI

**Stack:** Tauri v2 shell + React 18 + TypeScript + Tailwind + minimal
shadcn-style primitives (Vite build). Tauri owns the OS main thread; the
Rust core runs on a multi-thread Tokio runtime.

**IPC:** Tauri commands + Tauri events. No HTTP from the frontend. The
existing `SignalingBridge` stays the single source of truth — a thin
command layer in `src/tauri_cmd/` wraps bridge methods, and a
broadcast-subscriber bridge in `src/tauri_events/` translates
`SignalingEvent` into typed Tauri events. The hot path
(`MessagePersisted` IDs → batched message fetch via existing
`messages_for_session(session_id, since_id)`) goes through a
`BatchEmitter` (N=20 / 50ms coalesce).

**Live freshness (filesystem watcher + command emits):** beyond the bridge event
stream, a filesystem watcher (`src/tauri_events/fs_watcher.rs` — one
`notify-debouncer-mini` over the CL dir + enabled plugins' served dirs, re-indexing the affected
scope before it emits) and direct `app.emit` calls from mutating Tauri commands
(`project:changed` / `model:changed`) drive UI updates that bypass the bridge. All three
channels converge on `Providers.tsx` GlobalEventSync key-set invalidation, so the CL
tree/editor and the project/session/model lists refresh on
external change without polling — the 60s `refetchInterval`s were dropped; only the
plugin heartbeat (10s) + a broadcast-`Lagged` `session:resync` backstop remain. Build
churn under a watched dir is filtered by an ignore-list (`target`/`node_modules`/`.git`/
dotdirs). (Shipped 2026-06-15. Session repos were watched too, for the Apply tab's
live diff, until that diff was removed 2026-12.)

**Two shells: classic and Relay (2026-12, Relay slice 1).** The frontend
carries a second interface shell, Relay (`frontend/src/relay/`; CODEBASE area
P), drawn from the owner's chosen design and stitched onto the backend as it
is: every count, card, line and send in it is an existing read or command, and
what the design asks for that the backend does not have is left out, never
simulated (the not-wired list is in the slice's Apply record and CL
`ui-rebuild/brief.md`). The application setting `ui_shell` (`classic` |
`relay`; unset, unknown or unreadable = classic) picks the shell at boot:
`ShellGate` redirects between the classic table and `/relay/*`, carrying
search, hash and navigation state. Relay is one lazy chunk with its own
stylesheet (`relay.css`, every rule scoped `.relay … .rl-*`, system fonts, no
network). It is arranged by project. The Desk has one card for each registered
project (`list_projects`), in the group of its highest need (critical, waiting
on the user, working, quiet), and one for what belongs to none: how its Driver
stands, what it said last, and what waits there by kind, each part a link into
the project. No card is answered on the Desk, and its order does not change
under the pointer or the focus. A project (`/relay/projects/<project>`) holds
its Driver, its Queue, its sessions and agents, its documents and its Library.
Everything stands at the project it belongs to, whoever instructed it last,
and is counted there once (`relay/places.ts`); what a Driver directs in another
project (`list_session_drivers`, from the control audit's newest 200,000 rows)
is named with that project. All of it is read once for the window
(`relay/workspace.tsx`), a read that gave no answer is said, and nothing is
called empty on it. An address that names a Driver's session, a card or a
document by its id alone is led to its project (`relay/Resolving.tsx`), so a
Driver has one conversation and one message box. Whose move a session or task
is comes from the same tray and halt reads as the classic bell, through one
rule every Relay surface shares, `frontend/src/lib/standing.ts`: an open card
is the user's wherever it is, a plain halt in a session a Driver directs is
that Driver's move while it can be woken, parked and out of the count; a
planner task whose session is not running is parked. A project's Queue opens
one card at a time, in place under its row, answered with the classic answer
paths (`resolve_choice` for gates and close cards, `send_user_response` with
one pick, an option or the user's own words, and no text for questions,
`discard_choice` behind its question); keys act only on the focused card.
Beside the Driver's conversation stand, where the window has room, Standing
(what the project stands on, by move), Log, Watches and Control. The Driver's
Pause and halt read as recorded, under what waits on the user while a card does
— a Driver whose ring stopped by itself, on consensus, a full lap of
passes or the round cap, reads "at rest" and counts only for its cards
(`OpenSessionHalt.at_rest`; the same mark, from the one rule
`core::sequencer::halt_is_at_rest`, is on `get_session_halt`, on the event
`session:awaiting_user` and on a journal row, and a session under a Driver that
can be woken reads "at rest · its Driver's move"); a session of the project
read in place with its last words, its Driver's to it (`read_session_last_words`,
the window's alone too) and its documents; a chat of the user's recorded words, `get_session_user_words`, and
the Driver's prose with the reasons of its halts, `get_driver_lines` (its own
newest lines, however many tool rows stand between; the window's alone, neither
a plugin's nor `app_control`'s), sending with `broadcast_message`; a worker's halt that is
the user's is answered under its row with the same box; while a turn runs the
words, or a question's answer, are staged with `stage_user_response` instead,
added to what the slot holds (one message, one answer a card; a change names
what it `read`, and is refused when the slot was delivered or changed since:
each staging has an id, so the same words staged again are another one.
A failed delivery keeps the id unless it merges with a newer stage.
A reading without an id is compared by its content)
and never while
the session's own composer keeps an unsent draft; on the Desk, over all projects, what is
critical (`relay/critical.ts`, from the tray, `get_session_runtime` — a runtime
that lives and is silent only after ten minutes of it, and turns that fail:
one line for a refused account, one for several sessions that fail on the
network, one for any other, which counts for a Driver or where no Driver can
act —,
`list_stuck_drivers` — the reasons of `cannot_be_woken` with their kind — and
`get_restart_trouble`, the newest restart record's outcome in words, needing
the user only in the process that restart launched), in one line that is always
there, with its list over the page on a click;
since slice 2 also its `driver-log` document, and a Control pane that
pauses with `cancel_session_turn` and resumes with `resume_session`, beside each
Driver participant's context meter and handoff document, and does the same for
each session of the project, which it also closes with the classic Close's probe,
confirmation and `close_session`, and whose approved gates that wait for their window
(`list_scheduled_gates`) stand there with the classic Cancel), the sessions and agents of a
project (every open session in one state — the user's move, runtime stopped, paused,
busy, at rest where its ring stopped by itself (with or without a runtime), its
Driver's move, halted until a time ahead, dormant when
`get_session_runtime` does not list it, idle, which the page also calls at
rest — and its planner tasks by status with their run), "+ Session" (the hosted
Dashboard's own new-session dialog), since slice 3 a Day page (the FOR YOU documents,
`list_action_items`, each opened in place through `read_action_item`, as in a
project's Documents, which also list every document on record,
`list_project_documents`; the open cards of each project and a link to its
Driver's Log; after them, read once opened, the
control-events journal since the user's last recorded words or a fixed span,
`list_control_events` with `since_at`) and a Records page (each project
collapsed over its focus.md scope headings and ⛔ lines, verbatim through
`cl_read_file`, `list_closed_sessions`, every planner task, the whole journal;
both read the journal newest row first and page back by `before_id`) — the
three new commands in `src/tauri_cmd/day.rs` wrap the storage reads
`app_control` uses, and a condition watch's journal rows are withheld from them
—, since slice 4, a Watches pane beside the Driver (`list_session_watches`, the
`control_watches_for` read of each controller participant of the session, as
`app_control watches` returns it, an ended condition with the time and the detail
of the journal row that ended it; read on open and on resync, no watch event)
and a session page (`/relay/sessions/<id>`: the title spans up to two lines
with the full text on hover. Cards here show the author without repeating
the session title. Relay's header includes the phase select
(`advance_session_phase`), rename (`rename_session`), each participant's health
dot and context meter, the findings banner, the classic meeting and
session-settings dialogs — over the classic chat, scheduled runs, composer,
documents and Reopen bar; the composer's wiring, `useSessionComposer`, is the
classic page's own; opening it respawns nothing), a planner task page
(`/relay/tasks/<project>/<task>`: Relay's header over the classic `TaskPage`'s
own body, through its `header` prop — one implementation of the task's reads,
controls and guards — drawn in Relay's palette by `relay.css`'s `rl-skin`, a
mapping of the classic colour and type utilities that body uses), a Settings
page (`/relay/settings`: Relay's tab rail over
the classic Settings panels, `Settings rail="relay"`) and a ticker of backend
events. The
classic pages Relay does not redraw
are hosted unchanged under `/relay/classic/*`; the webview tools report the
same session id for a hosted session page and for Relay's own session page as
for `/sessions/<id>`, while
`expected_route` still compares the literal path. Rollback has three layers: the classic
shell is untouched behind `ui_shell = classic`; the way back does not need
Relay to render (beside the Interface choice in Settings, an error boundary
around the lazy chunk with a plain button, and
`app_control admin set_setting ui_shell classic`, which flips an open window
through `configuration:changed`; Relay's frame has no control or key for it); and the slice adds no migration, so the
previous build reinstalls as it was.

**Topbar:** `Dashboard | Context Library | Plugins | Settings`.

**Dashboard:** grid of session tiles in the USER'S order — `sort_key`, seeded
from creation order (0071) and exchanged by drag-to-SWAP (dropping tile A on
tile B trades exactly those two slots; the old last-activity order made tiles
race each other). Each tile shows title, last
activity, and a `[Need User Input · N]` pill (primary-tinted border) when
questions, gates or approvals await the user — the tile INDICATES only; the
answer surface is the session's Tray tab. Quickview dates the newer of the
last message and the current halt, preferring the halt on a tie. It includes
a timed wake and, in Relay, a resting Driver's eligible watch time using the
same rules as its project. Click tile → opens session view.
`+ New session` opens a modal dialog (roster editor) that creates the row +
registers the session with the bridge.

**Session view:** the workspace (chat + DocumentPane, a drag-resizable split
defaulting to 60/40, clamped 25–75), with no subtab row: the **Context**
subtab (a session-scoped Context Library tree + editor) and the **Terminal**
subtab (the session's PTY, driven by the removed `terminal_exec` /
`terminal_read`) were removed 2026-12; the Context Library page reads and
edits the library.
Header: title + back link, the
live roster rendered `ROLE · Model`, the phase picker, and the gear button
that opens the Session Settings panel (the per-session policy snapshot).
For an open session in either shell, a successful `get_session_runtime`
read with no matching row puts a grey dot and “not running” beside each
enabled participant. A pending or failed read cannot establish absence.
Runtime changes refresh the list. Relay reads busy slots from the snapshot
until live flags arrive, including an empty set. A pending question can
coexist with a working participant. Relay keeps the card and halt text beside
the roster, and classic refreshes the runtime list after its start request.
A CLOSED session's view is read-only history (round 10): its mount respawns
nothing (`ensure_session_started` refuses a closed row on every path), and the
composer's slot shows a **Reopen** bar — the one control that applies — whose
`reopen_session` clears `closed_at` / `archived`, SETS a system-declared halt
("Session reopened — waiting for your prompt." — the idle watchdog gates on the
slot, so the fresh roster is never nudged into re-closing), resets the IPAV
phase, posts a REOPENED system row for the respawned roster's bearings, and
respawns via `--resume` (1.0.0 Batch 1; an already-open row is a success
no-op). The diff anchor `session_start_sha` (read by the plugin capability
`compute_apply_diff`) persists write-once
(0070), so a reopen never rebaselines it. Chronological chat: all
messages (user, each participant, phase_change)
interleaved by `created_at`; each participant's colour is one of an 8-hue
palette hashed on its `ROLE · Model` label, with a per-participant override
chosen in the New Session dialog (rc3 D20, migration 0052); user = blue,
system = muted. Questions and gates are answered on the DocumentPane's Tray
tab; a declared halt renders as the banner above the input.

**DocumentPane:** a **Tray** tab (pending questions, approvals and gated
commands for this session — the single answer surface) followed by the IPAV
tabs (I/P/A/V chips), followed by one tab per **custom document** — an untagged
`session_documents` row the session wrote (a task checklist, an issue
write-up; round 11, the user's ideas.md), named by its slug; the phase docs'
archived versions (`<slug>@<n>`) are not tabs. A custom doc written with
`kind: "user_action"` (feedback #89, the user's first slice — no review step)
is one of the user's action items. Its pill carries a FOR YOU badge until a
Driver settles it (below) or its writer takes the mark back with `kind: "none"` on `session_doc_edit` or
`session_doc_write` (refused on a phase document and on one another
participant wrote last). The user marks an item done, or not done, on Relay's
Day page and in a project's Documents. Done names the revision that was read
(`set_action_item_done(id, done, read)`, `read` = the `updated_at` the page
shows) and is refused when the document was written again since. The revision is
the time of the last write, so two writes within one millisecond are not told
apart. The document stays either way, and writing it with
`kind: "user_action"` again clears the Done. Any other write or edit keeps the
Done, and its reply says so. It
archives with the session like any other document, and the close card names it
with the custom documents not in the Context Library. Each IPAV tab renders matching
`session_documents` rows; counts surface on the chips. (The A tab's live
colour-coded `git diff` was removed 2026-12; a plugin granted
`compute_apply_diff` can still read a session's diff,
`tauri_cmd/docs.rs::compute_apply_diff_inner`.)

Both shells use the Tauri command `session_doc_list` for live document
metadata, including size in UTF-8 bytes. The composer, handoff links and
document menus need only this list. Find resolves a document's ID to its
current name with a fresh list. Each visible article, including a reviewer's
notes beside the phase document, uses `session_doc_read` for one whole
snapshot. A direct link can also open an archived version read-only.

A mounted reader keeps its text while loading a replacement. A change to
the listed ID, update time or byte count triggers a read unless the snapshot
already matches. The named read can be ahead of the list. A superseded
request cannot replace a newer response. Two writes to the same row in one
millisecond with the same byte count can leave the earlier text on screen
until a later change or reopen. Edit takes the ID, time and full body from
the displayed snapshot. Save checks all three under the writer lock.

The Delete button stays in place during refreshes. When the displayed
custom document matches the last successful list, Delete remains enabled
even if a background list refresh fails. While the document text is
loading, after a failed text read or when the revisions differ, the
disabled button explains why in its title. Pressing Delete captures the
session, name, ID, update time and full text. Confirmation
passes the original snapshot as the required `opened` tuple to
`session_doc_delete`. A single DELETE checks all five fields and the absence
of a phase. A missing row returns false. A different version stays in place
and the window refreshes the list and asks the user to reopen the document.
The full-text check also covers same-size changes within a millisecond.
Archive names are refused before deletion.

`session:doc_changed` names the session. The window combines nearby changes
and local mutations over 50 ms for that session's list and the shared FOR YOU
and settled lists. A change during a refresh schedules another pass. Each
caller waits only for the pass covering its change. A lost-event resync
refreshes all cached session lists.

**Context Library tab:** two Settings-style subtabs — **Library Tree** |
**Context Manager** — whose pill row is the page header (no panel repeats
its label).

*Library Tree* — 2-pane file explorer + tabbed editor. The tree renders
nested collapsible folders (`cl_index_search` + `cl_folder_search`) with
substring search (no project filter — removed as YAGNI; Rescan is always
all-projects, in parallel with per-project failures surfaced). Files open a
read-write editor (`cl_read_file` / `cl_write_file`; binary + truncated
files are read-only so a lossy save can't corrupt them). Folders open a
folder-view that edits the folder description (`cl_set_folder_description`)
and, at the project root, manages the project: set the working repo, rename
(`cl_rename_project`), unbind (`cl_unregister_project` — soft: clears repo +
custom cl_path, keeps content), and hard-delete (`cl_delete_project` — purges
all index/folder rows + the row; optionally removes the managed on-disk dir,
never a custom `cl_path`). The sidebar `+` opens a **New-project** modal: the
default path (`cl_create_project`) creates a managed project at
`<data_dir>/library/projects/<name>/` (seeded `conventions.md`/`notes.md`) and
binds an optional working repo WITHOUT indexing it; an Advanced section
(`cl_register_project` + `cl_rescan`) is the power case that indexes an existing
on-disk folder AS the CL content (`cl_path`). Right-click gives VSCode-style new
file / new folder / rename / delete (`cl_create_file` / `cl_mkdir` / `cl_rename`
/ `cl_delete_path`, each followed by `cl_rescan`), plus **Promote to project**
on a top-level Global folder (moves it into `projects/` + registers). Path
inputs (working-repo, cl_path) use a native folder picker via
`tauri-plugin-dialog`. The New-session dialog can also pick an ad-hoc working
repo directly (no pre-registration).

*Context Manager* — the per-project management surface (NOT a file
explorer): a left rail of registered projects (`_globals` pinned last) and a
right panel for the selected project — header strip (repo path, per-project
Rescan) over the **Measurement** card:
`cl_retrieval_stats` tiles over `retrieval_events` (tokens/session,
tokens/retrieval, stale-hit + retrieval-miss rates). Default selection is
the first project.

**Plugins tab:** Management UI (`PluginManager.tsx`) over
`tauri_cmd/plugins.rs` — install is two-step (`preview_plugin_manifest`
shows the requested capabilities with catalog descriptions; only an
explicit confirm installs), then enable / disable / uninstall and a
heartbeat-driven crash indicator. Enabled plugins that declare a panel
get a dynamic topbar tab (`/plugins/view/:pluginId` → `PluginPanel.tsx`
→ `PluginHost.tsx`). See "Plugin runtime" below for the execution model
and [`docs/PLUGINS.md`](docs/PLUGINS.md) for the author contract.

**Settings tab:** subtabs led by **Roles** (create/edit roles, their capability
ticks, instruction prose, participation mode and default model), then the
saved-model registry (Models), the global Tool Gate keyword list, the global
Claude Config surface (one block per role), Policy, a closed-session
Archive, and Updates. The **Agents** subtab was retired by rc3 D8 — a role owns
its default model and the New Session dialog overrides it per participant.

**Per-participant model selection:** the user maintains a registry of saved
models (`models` table — label + provider + base_url + auth_token +
`context_window`) in Settings → Models. The New Session dialog adds one row per
participant, each choosing a ROLE and optionally overriding that role's default
model and effort. The picks persist on `session_participants`
(`role_id` / `model_id` / `effort` / `ultracode`).

Managed Claude launches clear settings-file effort pins in their flag settings
and pass their selected level through `--effort`. Shared interactive settings
remain unchanged. Startup, candidate publication and automatic retry read the
process's applied pair before recording it; retry metadata is fenced and
acknowledged before continuation, without opening a turn. Live mutation additionally needs that
process's per-message capability, reported with its first turn. First-party
Claude participants default to a 64,000-token output ceiling; explicit
model limits win and gateways keep their inherited/configured limits. Managed
env values also reach tool subprocesses.

**The model chain (rc3 D8):** the session's own pick → the ROLE's
`default_model_id` → the per-agent row → the built-in default, resolved in
`resolve_participant_config`. The role step is what makes the Roles tab the owner
of "which model does this role run on" for every create path, including the ones
with no dialog.

The dialog-less create path — the plugin proxy — seeds exactly ONE
participant, the first active role by `roles.id`
(design §1's "default 1"). The `rain_disabled_default` setting that used to
govern them was deleted by rc3 D13: the dialog picks the roster now, so "start
solo" is simply not adding a second participant.

**Two per-model columns are now unread** (rc3 D9). Both survive in the
schema: dropping either needs a rebuild-table migration that buys nothing —
0060, which did rebuild `models` for the retirement of the agent names,
carried `native` forward deliberately — so they are left in place:

- **`models.native`** (migration 0036) — opted a model into the native
  loop. Nothing reads or writes it; `MODEL_COLUMNS` does not project it,
  so an upsert leaves it at the column default. There is no checkbox for
  it in Settings → Models any more.
- **`models.context_window`** (migration 0037) — total tokens this model
  accepts. Its only reader was the native loop's own accounting; on
  claude-code the meter comes from the CLI's per-turn `contextWindow`
  report. Still round-tripped through the Models tab so a saved value is
  not destroyed by an edit, but nothing acts on it.

Both are mirrored onto `agent_configs` (migration 0038), with the same
status there.

**Claude Config surface** (`src/claude_config/`,
`tauri_cmd/claude_config.rs`, `frontend/src/app/ClaudeConfig.tsx`):
surfaces the user's `~/.claude` config that leaks into the headless
agent subprocesses — skills, plugins, hooks, CLAUDE.md/memory, MCP
servers, reasoning effort. The user controls it two ways: globally
(write-back to the real `~/.claude` via `claude_config/writer.rs`) and
per-role via an override layer (`<data_dir>/config/claude-overrides.json`,
`claude_config/overrides.rs`, `ClaudeOverrides { all, per_role }`) merged
into the spawn-time `--settings` JSON + env injection — so an inherited
skill/plugin/MCP/effort can be disabled for one role without touching the
user's own `~/.claude`.
Design: `docs/plans/2026-06-02-claude-config-surface-design.md`.

**Plugin runtime (v1, shipped 2026-07-04):** plugins are static
frontend bundles in sandboxed iframes, served over ONE `bhq-plugin://`
custom URI scheme (Builder-time registration; per-request enabled-check
via the `PluginRegistry` enabled cache, so install/enable needs no
restart; the plugin id rides the URL host on macOS/Linux and the first
path segment under the Windows `https://bhq-plugin.localhost` fold —
`plugins::serve` accepts both). Plugins never call Tauri: they
postMessage the shell (per-mount nonce + source/origin checks in
`frontend/src/lib/pluginBridge.ts`), which forwards to the single Rust
enforcement point `plugin_invoke_proxy` (`tauri_cmd/plugin_api.rs`) —
re-checking enabled ∧ granted ∧ catalog-listed per call and
dispatching through an explicit match over `plugins::catalog` (14
commands: 10 read-first, `spawn_session`, `plugin_sessions`, and the
plugin-scoped KV get/set; `api_version: 1`). The
heartbeat state machine (`plugins::heartbeat`) is fed by the
PluginHost's 5s ping loop (`plugin_note_ping`/`plugin_note_pong`); the
sweep loop in `main.rs` emits `plugin:crashed` after 3 misses and the
host swaps in a Reload fallback. There is NO Tauri-ACL/capability-JSON
path (the original design's generated capability files were written
where Tauri never reads — retired 2026-07-04). Author contract:
[`docs/PLUGINS.md`](docs/PLUGINS.md); working example + test fixture:
`examples/hello-plugin/`.

---

## Internal MCP server (UI signaling)

In-process HTTP MCP server, hand-rolled JSON-RPC over hyper 1.x. Lives
in `src/signaling/` (`jsonrpc`, `protocol`, `server`, and the `bridge/`
submodule tree). Surface:

- **Bind:** `127.0.0.1:<ephemeral>` (chosen at startup; ephemeral port).
- **URL per agent:** `http://127.0.0.1:<port>/sessions/<id>/<agent>/<token>/mcp`.
  Each agent's `--mcp-config` file points at its own URL — with a per-spawn
  secret minted in `core/session.rs` and checked in `server.rs`
  (`mcp_token_matches`, C1-1, `a4e5c00`) — so the bridge knows which agent
  is calling and a wrong or missing token is refused. The HTTP dispatch is
  where role
  enforcement lives, which is why the deleted native loop spoke the same
  HTTP JSON-RPC rather than calling `SignalingBridge` in-process: an
  in-process path would have been a second, unenforced route to the same
  tools.
- **Methods:** `initialize`, `ping`, `tools/list`, `tools/call`.

**Internal tools (56)** (see [README.md](README.md#internal-mcp-tools-served-to-child-agents)
for the documented list with descriptions): `ask_user_choice`,
`mark_awaiting_user`, `peer_ack`, `pass_turn`, `say`, `halt`, `advance_phase` (a VOTE
since D37 — see "The phase-advance vote"),
`web_search`, `request_phase_advance`, `file_feedback`, `read_feedback`, `resolve_feedback`, `request_approval`,
`action_gate`, `read_gate` (group K: the reviewer's own path to a listed read), `prod_read` (group K: read-only Postgres SQL on the project's production database, parked with its SQL), `prod_read_configure` (Stage B: an agent proposes the `prod_read:` block's values, one approval card writes them), `gate_status`, `gate_history`, `check_commit_message`, `flag_finding` (alias `eyes_flag`),
`disposition_finding`, `check_open_findings`, `get_finding`, `override_reviewer_block`,
`approve_finding`, `close_session`, `list_my_pending_questions`, `withdraw_question`,
`supersede_question`, `session_doc_write`, `session_doc_edit`, `session_doc_archive`, `session_doc_search`,
`session_doc_read`, `session_history`, `tell_driver`, `app_control`, `send_session_message`, `session_message_status`, `cl_index_search`, `cl_retrieve`, `cl_stale_refs`,
`cl_write_file`, `cl_edit_file`, `cl_register_read`, `cl_rescan`,
`cl_folder_search`, `cl_register_folder_description`,
`webview_screenshot`, `webview_lease`, `webview_release`, `webview_click`, `webview_type`, `webview_scroll`,
`webview_press_key`.

`{"action":"machine_state"}` gives the short form by default, at most 4096 bytes
(`bridge::machine_state::brief`), for a controller that looks before it acts.
It scans no provider record: an account's meters are the ones its participants'
streams reported, with their times. It lists included open sessions in one line,
counts native tasks by state, and names in `cannot_be_woken` each controller
bot-hq cannot give a turn by itself (`SignalingBridge::controller_cannot_be_woken`):
limited, paused, dead, with no runtime, behind a gate or a restart, halted
with no watch to wake it, or with turns that fail. That reads the session's half of the check a watch's
wake passes (`session_admission`), so the two cannot disagree. A condition watch
whose one ending was delivered has no wake left and does not count
(`has_a_wake_left`). A controller with
no runtime is not named while a waking condition watch of its will start it
(`conditions_start_it`). `last_user` says when (to the second) and in which
session the user last wrote, never the words (`null`: nobody yet; `"unreadable"`: the row could
not be read). What does not fit is cut, sessions with no runtime first, and
counted in `cut`. Both `last_user` and `power` stay in the short form.
Both machine-state forms count untouched, dormant project Drivers without
waiting input as `project_drivers_not_started` instead of listing them as
sessions. The brief form also omits them from `cannot_be_woken`.

Both forms share a 30-second cache of the Mac's power source, battery
percentage when present and configured idle sleep minutes. The two
`pmset` reads share a two-second deadline. The setting describes idle sleep
even when another process temporarily prevents it. An unavailable sample
or another operating system gives `power: null`. No sleep assertion is taken.

A controller can request `{"action":"machine_state","whole":true}` for
full detail. The older `brief: false` also requests full detail.
`brief: true` keeps the short form unless `whole: true` is set. The
audited reply gives the running PID, launch time and build, database versions,
available bytes on the data volume and load averages. It also gives account
observations, open sessions, native project state and the most recent entry
time and session in the classic human-authorship ledger. Session rows put the
caller first, then sessions with a live activity tracker, then dormant ones.
Each row includes halt metadata and the redacted first line, pending or queued
cards and gates, and the enabled participants' saved models, pinned accounts
and last observed call sizes.

Each observation carries `source`, `checked_at`, `observed_at`, `status`,
`reason` and `value`. An unavailable source carries a reason and a null value.
Lists carry exact omission counts. The result fits the existing 48,000-byte
read budget and the complete reply fits 48 KiB. Every `app_control` reply
carries `now`, the host's time, beside its `audit_id`. The read projects metadata
only. Native observations go through the admitted planner's public board.
A run's sight and observation time describe the planner's last look. Its
`model` holds what its start asked for and, once its session has answered,
what the session's own record says it runs on (`runs_on`), nulls left out.

The sign-in cache uses the launcher's exact account selection. The implicit
Claude slot leaves `CLAUDE_CONFIG_DIR` unset. An explicit selection of the
same physical directory has its own login probe, cache entry and limit marks.
The `default_slot` flag distinguishes them. The reader checks that the
folder and its CLI config exist before invoking auth status, which can create
a config in a fresh slot. An uninitialized slot reports `not_initialized`.
A successful probe is cached for 60 seconds and a failed one for five. A failed
refresh can return the previous observation with its original time and a
stale status. Limits carry their reset and mark times and whether they match
the probed sign-in. Saved account folders and folders still pinned by open
participants are included. A gateway participant's folder holds its
transcript and its model is identified as gateway-billed.

On Unix the reader opens pinned regular files under the selected account,
including the recorded conversation ID for per-participant usage. Claude
counts new, cache-read and cache-creation input from the last real assistant
call. Its denominator carries its own provenance, either a model-matched
turn-end reading or a configured model window. Codex uses the last call's
input and window together. Its account limit is sampled separately across
recently modified files, including older date partitions. The provider's own
timestamp, duration, percentage and reset survive a change of limit window.
A passed weekly reset is stale. Each request reads up to 32 MiB of record
tails, at most 1 MiB per file. A three-second deadline returns completed
account scans and a timeout for the rest. Up to two filesystem workers can
remain in an operating-system call across overlapping requests. Platforms without the pinned reader report
`unsupported` for these records; Windows also reports load average as
unsupported. The other sources can still answer.

`app_control` fits its action index in 8,000 characters including the
capability prefix. Each `+name` leads to `help {topic: "name"}`. Without a
topic, help lists the actions and subjects. Each reply fits in 6 KiB.
The static reference passes the ordinary tool capability check, reads no
session state and creates no audit entry. Missing or unknown fields point
to help. The descriptor tests cap every tool at 16,000 characters.

An operation on the application requires the explicit `control_bot_hq` grant in BOTH the participant's
invite snapshot and its current role. It is not granted to default/example roles.
Unchecking or archiving the role revokes new calls, as do removal, session closure
and human Pause. Each accepted operation has a durable source/target/outcome audit
(0108); a started record without a finish is not proof it is still running.
The initial routes read cross-session inventory, state, history, documents, tray
summaries/choice chunks and the audit. `action_items` lists the `user_action`
(FOR YOU) documents of every open, unarchived session — newest document id
first, 20 a page, `before_id` the last row's id — as `{id, session_id, title,
slug, updated_at, done, first_line}` (`done` = the 0099 `dismissed_at`, set
and cleared by the user alone, on Relay's Day page and in a
project's Documents). The mark itself can be taken off by the document's
last writer, whom a save by the user keeps in the `app_settings` row
`doc_writers:<session>`. `document` reads one whole.

**Settled documents** (#150). `settle_document {session_id, slug, updated_at,
why}` lets a Driver take one open item off the list in its own session or
one it directs. A different session must have no controller and its newest
instruction must be this Driver's. The writer transaction checks direction,
authority and the document against the time returned by `action_items` or
`document`, with the same millisecond limit as Done. The transaction records
the reason (one line, at most 300 characters), attributed chat notice and
audit together. No turn is requested. The document keeps its text, writer
and time. An ordinary edit or write tells the writer who took it off and
why. A writer's `kind: "none"` leaves the settlement and the user's
seven days to put it back intact. Asking again with `kind: "user_action"`
puts it back.

`action_items` omits settlements and gives their seven-day `settled_count`.
Their receipt lives in the audit independently of journal retention.
Day, the station's Docs and the session document pane in both interfaces
fold these rows under “Taken off”, outside both open and Done counts.
`list_settled_documents` reads them separately, so the station's 200 open
rows cannot crowd them out. A trusted press after the same wait for the
mouse as Done calls `put_document_back` with the document and audit ids.
The host checks both and the seven-day cutoff under the writer. Neither
command is available to plugins or agents. After seven days the item stays
off the list and its session keeps it.

`answer` accepts an optional `why`, one line of at most 600 characters.
Only the winning answer writes it. The actor record holds the masked reason
and audit id. The same transaction appends one line to the caller's
`driver-log` with the time, target, card, first words of the question,
answer, reason and audit id. New log lines show UTC to the minute, for
example `Dec 27, 15:09 UTC`. Document timestamps retain milliseconds and
previous lines stay unchanged. Ordinary document appends also extend the
stored body in SQLite, so concurrent appends keep both contributions.
The writer's seen version advances only from a prefix it knew or a new
document. A failed log append rolls the answer back. The
reason is visible in the record. It never becomes part of the delivered
answer. A rejection that tells the asker why still uses `Reject — <reason>`.
The window's `SessionTrayView.answer_why` gives the reason on answered cards.

The same optional top-level `why` on send, note, create, start, resume,
pause, hold, close, reopen, change_participant, a real restart, an admin
change or a native change records the outcome after the act. The line belongs to the caller,
including on a replay. Every action accepts a top-level `why` string.
Actions that do not use it ignore it, including admin and native reads
and restart dry runs. It stays required on `settle_document`. For changes the log names
the operation and session or configuration scope, without a request excerpt.
After a policy or Tool Gate file is replaced, an error recording the hash or
audit leaves the file in place. The Driver log reports `outcome unknown`.
Request identity and delivery exclude the reason.
A refusal before an attempt writes no line. The separate write appends the
line and adds `driver_reason` and `driver_outcome` to the audit detail. The
caller waits up to 500 ms for this write. A submitted commit finishes in
its own task, which refreshes the document on success and counts a failure
in machine state. A failed or pending write reports a warning in the reply
without rolling back the act. Native
reports supply the outcome, and a start counts as attempted at spawn.
No terminal input or raw error text goes in a line. Audit pages stop at
20 rows or the byte limit and resume before the last id shown. A single
oversized detail is marked withheld so paging can continue.

Relay shows it in the Queue’s Answered list. Classic folds those cards under
Driver answers in the Tray, outside the pending count.

`answer` uses the existing core/bridge
resolution path. Its claim holds a database writer transaction, rereads current
role/snapshot authority, verifies the choice hash and checks the authenticated
credential plus source/target Pause generations. A Pause followed by Resume
cannot renew a queued ticket. Migration0109 records its actor in the same update
as the answer; target delivery is system-attributed and excluded from human words.
A card with a `user_only_reason` refuses it in that transaction
(`bridge/user_only.rs`, `refuse_controller`), and the card's reads, `inbox` and the
wake row say so before a controller tries. A controller may leave a `note`.
The refusal explains how to relay the user's words to the asking session,
which alone can withdraw the card and ask again without the mark.
The production shared AppState constructor binds a weak facade reference, also
used by HTTP integration fixtures. `send` persists a redacted, system-attributed
message with a source-scoped retry key (0110), then queues existing ring summons.
Whom it calls is worked out before it is stored and kept, in the same transaction,
in the `detail` of its audit row (`{"message_id", "called"}`, participant ids); a
retry writes no second list. A restart that waits for the message waits for these.
It neither preempts a live turn nor clears Pause/halts nor overwrites human staging;
a dormant target stays dormant. `message_status` reads actual delivery receipts.
For a controller's send it also reports `state` as `delivered`, `unread`,
`no_reader`, `session_closed` or `unknown` for old evidence. An unread send
gets the restart preview's `waits_behind`, `start_needed` and `resume_needed`
from the same reader. The wait describes what holds now. The saved recipient
list governs, falling back to the text and current roster for older sends.
The peer relay's `session_message_status` still reads receipts alone.

**A pressing line (`send` with `deliver: "next_tool"`).** Only the Driver
that already directs a session without a controller can use it. One nonblank
line of up to 600 characters, with no control characters, is accepted per
target per minute. The ordinary attributed message and summons stand even
when the early copy cannot travel. A retry of the same request never offers
a second copy. `rides` says whether the called participant holding the turn
has an offer, and `why` explains a miss. The host checks the child, turn,
Driver's authority, unread user input, staged words and picks, Pause, halt,
hold, approval and meeting again when the hook asks. If any check fails, the
hook takes no lines. The blocked lines stay in the ordinary queue and the
others stay offered. A permitted claim takes the waiting lines in order,
within the context budget. An empty hint beside
Claude's handoff reminder avoids a request on most calls. Codex learns that
a line waits from its posture reply and asks only after the gate passes.
The child label identifies a process, never a grant. The host also matches
the Codex turn id or Claude tool-use id to the current dealt page. If a hook
beats Claude's tool event or the page was steered into an existing Codex
turn, the identity may be unavailable and the early copy stays unclaimed.

`message_status.next_tool` reports `offered`, `queued_only` with a reason,
or `carried` with the recipient and UTC time. Every reader's batch marks a
carried row as the same direction. This never counts as a batch receipt for
a restart. The offers, rate and marks live in memory and go at restart.

The claim is the last check. A user's word or a Pause in those milliseconds
can race it. Another Claude hook can refuse the tool and swallow the early
copy, and Claude's hint shares the reminder's 96-byte session id limit.
Carried means the app handed the line to the hook, without proof that
the model read it. Codex sees it when its step returns, which can take over
a minute. A process with the user's own rights can ask in a participant's
name and take the one early copy of a line the ordinary batch still brings.

**Waiting user input.** When the user stages a message or picks, or an
answer from the user is recorded for later delivery, a running controller
can hear that input waits through either pressing-line hook. The notice
gives the kind and time in UTC and asks the Driver to end its turn after
this step. It contains no words or picks from the user. At most one such
notice a minute reaches a session, and none during Pause. Taking back a
stage removes its reminder. Turn completion clears the offer. The ordinary
delivery still waits for the boundary. On a pending card, `choice` shows
`answer_staged` and `answer_staged_since` only to the asking participant
in that session while the pick is in the slot. The stored card and its
answer hash stay unchanged. `inbox` gives only `answer_staged_since` for
the earliest staged answer in the caller's session, without naming a card.
Unchanged picks keep their times across edits to the rest of the stage.
The hook skips delivered answers in order before checking for a stage.

**Watch news during a turn.** A running Driver can receive a one-line
summary with its next eligible tool call, at most once a minute. The same
hooks, turn evidence and user priority apply. The recipient must still be
the controller that owns a waking watch. The journal offers ids even when
an earlier row already holds the wake. The hook checks the current filters,
cursors and what still stands. A pending urgent gate leads the preview
even if its ordinary event already counted the card. An inbox or events
read, acknowledgement or watch change in progress takes priority. Rows
already shown this turn stay out of the summary. A gate becomes news again
when review ends and the Driver can answer it. News is best effort and
lives only in memory. It moves no cursor and leaves the wake after the turn
unchanged.

Retry tombstones survive message retention and refuse to recreate deleted content
implicitly. `start` uses the native spawn/install path and rechecks authority after
its startup/lifecycle locks; it never opens a closed session. `resume` is an
explicit, system-attributed non-preempting release; start alone does not clear
Pause. A resume whose session ended under its Pause replaces the ended runtime
itself: it takes out only the runtime its ticket saw, at the Pause it saw
(`may_replace`, under the sessions lock), the ticket then follows the receipt of
that start and of no other, the grant is read again after the start, and the new
runtime comes up paused with the time of the Pause. A newer Pause or a runtime
that somebody else started still needs a fresh state read and another call, so
an old ticket never silently authorizes a new incarnation. Recipient guidance
accepts authenticated delegated task directions without calling them human words.
`send {…, deliver: "now"}` is the send, start and resume a controller makes by
hand, in one call (`bridge/control_deliver.rs`). The message is checked and
stored first, so a refused one starts nothing; a retry whose message was read
does nothing. Then a dormant target is started, and one that rests under a halt
or this controller's own Pause is resumed, each through its own function, with
its own authority check and audit row. A refused step ends the call, and the
reply says what was done, also when the step that failed came after the release.
The resume clears the very halt that passed the check, or none: when another one
stands by then it is refused and the message waits. It clears it after its own
row is stored, so a row that fails leaves the halt standing and the same `send`
again resumes; a Pause lifted or a due wake fired by then is told to the ring all
the same (`release_ring_if_free`). A ring that does not take it (its channel full
or closed) is not told as `resumed`: `why` says so and names `resume`. Never
released: a pending approval gate, a Pause that
is not this controller's (a held Pause with no row counts as somebody else's), a
meeting's work hold, another controller's hold, a halt that waits for a restart
or whose link cannot be read, and a provider limit's halt whose countdown still runs. A
dormant target under one of these is not started. `kept_at_rest` is shared with
`hold`. What stands is read again after a start. (A `resume` by hand releases
whatever stands.) The ticket's
target is renewed only by the start's own receipt (`with_started_target`), its
controller's half never. A provider limit's halt without a countdown,
or whose instant has passed while nothing could wake the session, is released, and `released` says that it was one.
Where one participant's runtime ended for good while another works, a start would
replace both, so the message waits for the turn that is under way.
`hold {session_id, reason}` keeps a session at rest under the controller's own
halt and deals no turn (`bridge/control_hold.rs`). A live ring decides whether
the session is at rest (`SequencerCommand::Hold`, read before its pause gate); a
dormant session's row is written directly. The checks on the session, the halt
and the channel notice are one transaction under the claim. The slot's declarer
is `controller:<session>/<slug>`, which no participant's slug can be. Only the
controller that DIRECTS the session may hold it: the newest of the user's
recorded words, the controllers' `send`s, the answers to its cards and its
creation by a controller must be that controller's own
(`Storage::session_directed_by_on`, the one derivation). There it replaces any
plain halt, a question to the user included, whose text goes into the channel
and the reply. Refused on a session that holds a controller, is closed or
paused, has a gate pending or a staged user message, has a turn in flight, or
rests under a countdown, a provider limit or a restart's halt. The user's message
or a `resume` releases it; an answer to a question is recorded and releases
nothing. Its `decision_resolved` row names the controller that answered as its
source, when one did, and under the pick who held the session then
(`answer_detail` / `answer_parts`; read by the statement that settles the card,
carried by the event's `ChoiceEnd`): the holder's watch without `kinds` takes
that row unless the holder gave the answer, and no other controller's does. The
window reads whose move a halt is by the same derivation without the user's
answers to cards (`Storage::session_led_by`; a row of `session_user_words` is an
answer when it has the fixed text of one and its channel row does not hold
exactly that text, as a typed message's does; without a channel row the text
decides, `storage::user_words::IS_CARD_ANSWER`): an answer gives a session what
it asked for, and only what the user types takes it from its Driver. Each halt
(`list_session_halts`, `get_session_halt`) carries `driver` — the open controller
session that holds or directs its session, and why that one cannot be woken
(`bridge.halt_drivers`; `machine_state`'s own reasons). A hold is not the user's
move in either interface, and Relay leaves a participant's own halt in a directed
session to its Driver too. While no controller of that Driver can be woken both
are the user's move again, with the reason.
`note {choice_id, pick?, text}` is a controller's read on another session's open
card that it leaves to the user (`bridge/card_note.rs`): what it would pick and
why, at most 600 characters, redacted. It is written into its own call's row of
`application_control_audit` under the claim (`storage/card_notes.rs`); the card's
row and hash, the halt and the derivation above are untouched. Each writer's
newest note stands while the card is open, after its session closed too, and
says when the card's words changed since. The window's tray reads carry it
(`SessionTrayView.notes`, refreshed by `session:card_noted`) and every place that
draws the card shows it as text. The asking session's agents never get to it: no
channel or journal row, nothing in their own reads, and a controller among them
reads neither the notes in `choice` nor the row's detail in `audit`.
`create` shares the dialog's roster/placement validation and row setup. It takes
an explicit roster and a new caller-chosen ID, refuses duplicates, and records a
system-attributed creation notice with the row in the same authority-checked
transaction. Setup holds the session lifecycle lock so a view cannot spawn a
default roster halfway through. Native startup follows with a separate result:
if it fails, the session still exists and the retry is `start`, not `create`.
`pause` shares the button's atomic-operation grace and interruption/escalation;
its result means the pause was requested, not that every process has exited.
`close` uses normal close-out/cleanup, and records the closed row and its audit
outcome before killing a controller closing its own session. `reopen` shares the
normal row/halt/phase-preserving transition and reports startup separately; its
notice names the controller rather than the human. Reopen is refused while a
close-out epilogue still owns teardown. All three recheck delegated authority at
ownership, after waits.
`admin` exposes paged model/role inventory, chunked role prose, capability
metadata, model and role edits/archival, app settings, global/project/session
policy and global/session Tool-Gate lists. It shares the desktop validators and
connection-based storage writers. SQL edits recheck authority in the writer
transaction; file edits check it immediately before the atomic write while role
writes remain serialized. Policy and keyword edits preserve each other's frozen
session fields. Model reads omit the stored auth token; saving without a token
preserves it unless `clear_auth_token` is explicit. Configuration events refresh
the matching desktop queries. Role grants still do not widen existing snapshots.
Delegated model/role/policy updates overlay only supplied fields on the stored
record; explicit null clears nullable fields (the token-preservation rule is the
exception). Role saves may supply the read hash to reject a concurrent edit.
An endpoint/provider/runtime or CLI-settings change cannot implicitly retain a
saved token: the caller must supply a token or explicitly clear it. CLI settings
are compared as JSON values, so formatting alone does not trigger this rule.
Tokenless models retain unrestricted CLI-settings editing. Generic setting access is limited to the three desktop KV
settings; telemetry and preset changes require their dedicated control paths.
Audit detail and notices identify the changed object, including resulting role
capabilities, and a cancelled delegated roster claim posts a follow-up notice.
`change_participant` and `cancel_participant_change` use the existing roster
worker. The authenticated source is persisted as Agent provenance, and its
original ticket/current grant is rechecked when the reserved boundary is claimed.
A revocation while queued cancels intent before any runtime is retired. Dormant
targets must be started and reread before submitting their current revision.
`events` pages the control-event journal (`control_events`, 0112): ONE bridge
task subscribed to the bridge's own `SignalingEvent` broadcast appends a row per
event a controller may care about — a non-tool message row (a delegated message
names its controller as `source_session`/`source_slug`), a decision parked or
resolved, a halt declared or cleared, a session closed, a participant's health,
an activity transition (a repeated state once), an urgent gate, a phase vote, a
findings or roster change, a document change (`ref_id` is the slug it is stored
under; none when only a FOR YOU mark changed), a `user_action` row when a FOR YOU document is
written, rewritten or edited by an agent or saved by the user, taken off the
list by its writer, settled by a Driver (source and reason included),
put back by the user, or marked done or not done by the user
(`SignalingEvent::UserActionChanged`, sent once the change is
stored: who did it as `agent`, slug as `ref_id`, which change in the detail; like `native_turn_end`, it wakes
only a watch that names it), a `provider_limit` row when the pump halts a
participant at its provider's limit or refusal and one at its first clean turn after it
(`SignalingEvent::ProviderLimit`; the account is named by its folder,
`core::provider_limits`, never by an email address or an organisation; a
default watch wakes on it, and since that watch skips a session that holds a
controller, a stopped controller's rows go under `account:<folder>`, with
itself as their source so that its own watch does not take them), and one, with
no source, when an account's meter reaches 90 % or 100 % of a window
(`SignalingEvent::ProviderMeter`: the figures the providers report by themselves
in a participant's stream — Claude Code's `rate_limit_event`, sent when its
limits change, and Codex's `account/rateLimits/updated` and the read at a
start. `Meters` keeps the newest per account and window in memory and stores
them in the `provider_meters` setting: at a crossing or a changed reset at
once, else at most once a minute) — and nothing for configuration, context meters,
attention toggles or staging plumbing (`signaling::bridge::control_events`). The
read is forward by id: a page holds up to `limit` rows that pass the
`sessions`/`kinds` filters and are the reader's to see, however far apart they
are. It ends there, before a row that would not fit the reply (44,000 bytes of
rows and markers), after 20,000 rows or at the journal's end;
`next_since_id` is the last id gone over, so a page without a match still
progresses, `more` says whether rows remain behind it, `truncated` says rows between the cursor and the oldest retained row
were swept (7 days / 50,000 rows), a halt's `detail` is its first 200 bytes
(`detail_bytes` gives its length; the row keeps the whole redacted reason up to
16 KiB, `halt_detail`, and Day and Records show the same 200:
`ControlEvent::detail_shown`). The journal's own `journal_restart` and
`journal_gap` rows appear in `markers` by kind, with a count and the first
and last ids and their times, as in `since` and `inbox`. They cover the rows
scanned even on a filtered page and take no match slots. A marker requested
by kind that passes the session filter (`*` for the journal) appears once
as a regular event instead. The read moves no
cursor and delivers nothing. A runtime a restart's stop ends is journaled as
`health` `dead:restart`, not `dead` (the restart barrier parks the deals before
the stop); a default watch wakes for either. Durability is the broadcast's — it fires after the
source row exists, so a crash between the two loses the event — hence the task
writes a `journal_restart` row when it starts (it says so when a restart's
supervisor launched the process) and reconciles the two durable
attention states into the journal: EVERY pending decision and standing halt of
every open session, deduped by a stable identity (`ref_id` = the choice id, or
the halt's `halt_id` — a UUID the declaration mints into the slot (0112) and the
`AwaitingUser` event carries, since two declarations can share a millisecond
stamp) against the rows already there — no time cutoff,
since the newest row proves nothing about coverage after an interrupted
catch-up — and the same identity check keeps a `PendingChoice` buffered during
the catch-up from landing twice; a lagged receiver writes a `journal_gap` row
with the count; a reader sees the discontinuity. The chatty kinds (`message`, `activity`) are journaled only
while some enabled participant of an open session holds `control_bot_hq`
(re-read every 30 s and on roster/session changes); attention kinds always are.

Before age and count retention, a single transaction saves the earliest known
journal ID for each still-standing halt or pending decision. These private,
bounded receipts survive normal retention while the attention stands or a
re-listed row remains in the journal. Clearing the action or closing its
session does not erase the receipt while a re-list remains. The journal still
exposes re-lists in events and since. A watch whose cursor covered the original
ID does not see the echo as an inbox event, a pending event, running-turn news,
or a wake. Open cards remain visible in the inbox tray summary. An unknown
original follows ordinary wake rules. New watches start at the journal frontier.

**Ten minutes without visible work** (#241). Each dealt turn has a clock
from the deal or its latest stored text, `say` line, tool call or tool
result. Runtime signals and retries leave that clock alone. At ten minutes
the watchdog checks for tools, direct commands and reported background
work. An unknown command count defers the check. If the same turn still
qualifies, it emits one `health` event saying “no text and no tool call for
10 minutes”. A default watch takes it. New visible work or a new turn
starts the clock again. This can include a model that is thinking.
The event changes no runtime status. Relay's critical line reads the
watchdog's own measurement in the runtime snapshot. Agents still shows
the shorter runtime silence from its health events.

`watch` / `ack` / `unwatch` / `watches` (`control_watches`, 0113;
`signaling::bridge::control_watches`) are a controller's standing
subscriptions over that journal: `targets` (NULL = every other session that
holds no controller — two controllers watching "everything" never see each
other; the controller's own session is refused), `kinds` (NULL = the attention
kinds `decision_pending`, `halt_declared`, `gate_urgent`, `health`,
`session_closed`, `paused_usage`, `provider_limit`; `message`/`activity` wake
only when named), `wake`, a
`cursor` moved by `ack` or `inbox {ack: true}` (forward, clamped to the
journal's end; a retry of `watch` keeps it, and one that
changes nothing answers `unchanged` with where the watch stands), and a
`pending_since` armed once with the first eligible unacknowledged match. The journal
task hands every row it writes to the wake engine; a wake is
`fire_temporary_halt`'s discipline, not a `Summon` (a summons queues behind a
declared halt): a system row in the controller's session naming the watch and
the event (written with its `delegated_messages` link `watch:<watch>:<event>`
in ONE transaction, so a losing attempt leaves no orphan notice and the
journal files it `watch_wake` — a kind no watch can arm), the controller's own
halt cleared by `halt_id`, the awaiting flag dropped, and the ring's
`HostWake { participant, watch, pending }` — NEVER a `UserMessage`, which a
paused ring reads as the user's release. The sequencer DROPS a `HostWake` read
while paused (not held, so a Pause that lands after the bridge's checks wins
and nothing replays on resume), withholds it while a turn is live or winding
down, during boot, under an open gate, during a release or roster boundary,
and while the session's halt slot in storage holds a halt (one declared after
the wake's decision stands — the ring, which owns the deal, is the last
authority); before any of that it validates the queued wake against the watch
AS CLAIMED (present, wake on, same pending event, same undelivered claim, same
participant) and the controller's current grant, and dedupes it by its own
durable receipt — a notice already delivered to the controller in a dealt turn
(`participant_deliveries`) is a wake already delivered, whatever a lost marker
says — so a stale, duplicate, acknowledged, unwatched or revoked wake deals
nothing; a receipt or notice it cannot READ withholds, never deals (unknown is
not "not delivered"); otherwise it releases the ring with the participant
named. Delivery is the receipt alone: after the deal the ring reports
`watch_wake_consumed` only when the notice now has its `participant_deliveries`
row, and the bridge marks the claim delivered only on that receipt — a drain
that stopped or failed before the notice reached the controller leaves the
claim standing for a later attempt; `watch_wake_withheld` hands a claim back,
fenced by the attempt's lease stamp so a stale outcome cannot undo a
successor's claim. A halt declared by a build
before `halt_id` existed is cleared only if its whole observed slot still
stands (`clear_session_halt_if_legacy`), never a newer one. A wake is decided, claimed,
noticed and handed to the ring in that order; the claim is INTENT
(`woke_for`), the ring's acknowledgement the delivery (`wake_delivered_at`),
and one delivery attempt at a time holds a 60 s lease (`wake_attempt_at`) so
the journal task, the scheduler tick and an API re-arm racing to resume the
same undelivered wake make one attempt; a delivery cut off by a crash is
resumed by the next retry without a second notice. The look that decides —
the grant (a confirmed loss deletes the watch and journals `watch_dropped`; a
read failure keeps it pending), a ring, no Pause, no busy tracker, no pending
gate, the halt slot by id — is taken again after the notice, before the hand
to the ring: a changed world withholds and hands the claim back, and the halt
the decision found is the only halt it may clear — one declared after it, by
anyone, stands and the wake waits for a later look. A refused wake stays
pending and is retried on the controller's own session changes, on its ring's
registration, on every scheduler tick (`retry_all_watches`, which also re-arms
idle watches from their cursors by paging the journal to its end — a row that
committed before the engine saw it is found there), at the journal's start and
after a `journal_gap` (both of which also reconcile pending decisions and
standing halts into the journal), and — for an attention-kind undelivered wake
only, by the kind kept on the watch — by the boot respawn
(`respawn_watching_controllers`), which runs once the journal reports its
start, however long that takes; the temporary halts' respawn does not wait for
it. The default `WAKE_MIN_GAP` (60 s) limits feedback between controllers.
New claims for pending cards, urgent gates, halts, lines for the Driver,
closures, native turn or review endings and conditions can skip this gap.
The claim checks the target's controller status and the last ten minutes of
actual notice deliveries in one statement. A controller target or ten
previous deliveries keeps the gap. Withdrawing a claim restores the last
delivery time. Claims already made keep the existing attempt lease.

**What still warrants a wake** (#284, #290). For waking watches, including
ones that name their kinds, a `decision_pending` card must still be pending
and at least five seconds old. A timer tied to the journal event and the
original ask time checks the card again then. It uses the same cursor,
claim and release checks. The scheduler still covers a lost timer.
A `gate_urgent` wakes immediately while
queued for review or pending a decision. The wake, hook preview and inbox
identify a queued urgent gate as awaiting review. Even the whole inbox
shows only a summary without an answer hash until promotion. A `halt_declared`
must still be the halt in the slot. A countdown, including one linked to a
restart or held for a watch, qualifies only if it still stands two minutes
past its deadline. A provider limit's halt qualifies immediately. A dead
runtime still has its own health event. A missing reference or an unreadable
observation leaves the usual filter in force for that kind.

Live arm, replay from the cursor and the check before a claim or its resumption
apply this rule. Replay passes over a wait to reach later work. The ten-second
tick looks again. A delivered wake keeps its receipt. Nothing here advances
the cursor or filters history, inbox, counts or passive watches. A card can
still disappear after the last check. A timer that actually releases its
halt over a minute late names the scheduled and actual times and delay in
the same notice, including on Resume. It gives no cause (#183).

**A line in the middle of a turn** (`say {text}`; `signaling::bridge::say`).
What a participant writes before a tool call can arrive as thinking, which is
never posted. A participant that holds `post_channel` can put a line in its
session's chat at once: its own `text` row through `post_to_channel`, masked
like any row, shown to the user and dealt to its peers in their next batch
(a `boot` row while it orients, which its peers never get). It asks nothing,
wakes nobody and leaves a halt standing. At most 2,000 bytes a line and
8 lines a turn (`activity::LINES_A_TURN`); a line that is refused or not stored
does not count. The write runs in a task of its own, under the call's commit
fence (`post_to_channel_fenced`): the Pause and the caller's credential are
checked with the database's writer held, so a line that waited for it is not
posted after a Pause or by a runtime that was replaced. The session's
`ActivityTracker` counts the lines by the turn dealt to the participant: a tool
call names no turn, so a line belongs to the one that is in flight when it is
taken, and an ended turn keeps its count until the next deal. At the turn's end the pump reads the count once
(`end_said`) and `turn_ending` measures it with the turn's text: a pass or an
ack beside more than 200 bytes is none. The end waits for no write. A line that
is still being written then does not count, except that an ack without `final`
casts no vote beside it; stored later it is charged to no turn.

**A line for the Driver** (`tell_driver {text}`, feedback #261;
`signaling::bridge::tell_driver`). A participant that may halt can say one
line, at most 1000 bytes, to the Driver that directs its session, and goes on
working. It is one journal row, kind `for_driver` under the worker's session,
`ref_id` the Driver's session; secrets and the accounts' addresses are masked
before it is written. It deals no turn, posts to no chat, and releases, answers
and halts nothing. The caller names no target: it is the open session that
holds control and last instructed this one (`session_drivers_open`), with no
fallback to the project's Driver. `Storage::insert_line_for_driver` reads who
that is and counts the session's lines in the same transaction that writes one
(one a minute, ten in any hour), behind the commit fence of a Pause. A refusal
names the limit that sets the later retry time and gives that time. After a
minute refusal the worker keeps working and combines updates when it retries.
At the hourly limit it can put urgent news in a halt reason. The reply
says that the line wakes the Driver (`wakes_it`) only when a waking watch of
its waits on this very line; a watch that waits on an earlier event does not. A watch takes the line only when
it was written for that watch's own session, whether it names the kind or no
kinds at all; another controller finds it with `since` or `events`. `inbox`,
`since` and `events` show it, marked as information and never a direction.
`since` shows the four newest and counts the others (`for_driver_more`, with
`cut`).

**Condition watches** (Stage B item 3; `signaling::bridge::control_conditions`,
migration 0119). `watch` with a `condition` in place of `sessions`/`kinds` —
`ci_run {repo_path, run_id, job?, until?, after_attempt?}`,
`git_ref {repo_path, ref, from?}`,
`path {path, until: exists|gone|changed}`, `process {pid}` (unix),
`time {at}` or `disk {path, below_gib}` (met when less than that is free on the
volume of `path`; when it already is, the watch ends as it is registered; an expiry says what was free) — plus a `deadline` (RFC 3339 UTC, at most 48 h ahead) and
`every_secs` (default 60; 30–3600, at least 60 for `ci_run`; `wake` defaults to
true). Registration validates, reads the baseline once (the ref's commit, the
path's stat, the process's start time, the free space; `ci_run` resolves the GitHub repository
from the checkout's origin) and refuses what it cannot read, and writes inside
one `BEGIN IMMEDIATE` transaction that rereads the controller's grant on that
connection (`ControlClaim::reverify_on`) and checks token, runtime and Pause,
then stores the normalized
condition, its baseline and `next_check_at` on the watch row; the cap of 8 per
controller counts event and condition watches together and is enforced inside
the INSERT. Nothing the controller passes runs as a command: the host builds
the argv (`gh run view <id> --repo <owner/name> --json …`, `git rev-parse
--verify --quiet <ref>^{commit}`, refs starting with `-` refused) behind the
`ConditionProbe` trait. The audit row's detail names the request id and the
condition's kind before anything is validated or read, so a refused
registration's words (a path, a ref, a probe's error) are its owner's alone;
when that mark cannot be written nothing is read or saved. The scheduler tick
(10 s) starts one pass at a time (`spawn_condition_pass`): the due time watches
first, then each other due row, with the time watches that came due during a
probe checked again after it (a time watch waits behind at most one probe, its
own timeout bounded at 30 s for `gh`, 10 s for `git`, and 10 s more for the
reasons of a CI ending), each row read with a
fresh clock: a lost grant drops the watch; a `time` watch is met whenever
`now ≥ at` (however late it is seen); any other kind past its deadline is
expired without a probe; else a probe, bounded by the time left to the
deadline, answers met, not met (next check `min(now + every_secs, deadline)`;
a process watch's first check too) or an error. One that can pass by itself (a
timeout; `gh`'s own words for no network, a 5xx or the rate limit,
`says_unreachable`) never ends the watch: it looks again after 60 s, 120 s,
then every 300 s, never sooner than `every_secs`. Any other error, an unknown
one included, is retried at `every_secs` and counted in `probe_errors`, with
`condition_failed` after three in a row ("3 consecutive probe errors; last:
<line>"). Each kind starts the other's count anew, an answer clears both, and
from the first error to that answer `condition_base.blind` holds since when and
with what, which an expiry repeats, in room kept for it beside a long reading. A probe still running at the deadline, or
any answer read after it, ends the watch `condition_expired`. The ending is ONE journal row (kinds
`condition_met` / `condition_expired` / `condition_failed`, session id
`condition:<request_id>`, `ref_id` `<watch id>:<owner participant id>`,
`source_session` the controller's), written in one transaction with the row's
`ended`/`ended_event` (guarded by `ended IS NULL`), plus one audit row
`condition_<outcome>`; then the `WatchEngine` arms and fires it as any wake. A
condition watch matches only its own row, an event watch never a `condition:`
row, the kinds cannot be named in `kinds`, and `events` / `audit` show a
condition's row and reads to its owner only. The `ack` that covers
`ended_event` removes the watch (`removed: true`); `unwatch` removes one at any
time and journals nothing. An ending whose controller session runs no ring
starts that session, at most once a minute per SESSION (however many of its
watches ended) for 30 minutes after the newest such ending: the pass checks
the rows, the grant and Pause, and `AppState::ensure_session_started_rechecked`
reads what owed the start again once it holds the spawn gate and the session's
lifecycle lock (`SignalingBridge::dormant_start_recheck`: the rows, the grant,
no Pause), so an unwatch, an ack, a revoked grant or a Pause while it queued
starts nothing. The boot respawn counts an undelivered ending as attention: a
session owed only by conditions' endings starts through the same recheck
(`sessions_owed_a_boot_start` tells the two apart in the same read), one with
an event watch's attention as before.

**A CI watch on one job** (`signaling::bridge::control_ci`). A `ci_run` without
`job` is met when the whole run is completed. An explicit `until: ended`
then stores and retries exactly like an omitted one. Only `until: started`
requires a job. With `job` (a part of a job's
name, any case) the other jobs do not matter: `until: ended`, the default, is
met when it is completed, `until: started` when it has a runner or ended
without one (only the job's `status` says so: GitHub fills `startedAt` while it
is queued). `after_attempt: N` is met by an attempt above N only; it needs
`gh` 2.50 or later, and an older `gh`, which refuses the field `attempt`, is
asked again without it and its endings name no attempt. Fields not given stay
out of the stored JSON. A job watch reads the run once when it is
registered and answers with the names that match, or the ones there are
(`condition_base.jobs`); a run that is over without such a job is refused. When
several match, all have to satisfy it, and every name that matched at the
registration has to be there: right after a re-run GitHub can list a part of
the jobs. A run that ends without a job the watch waits for ends it
`condition_failed`, never met. The detail names the attempt and, failures
first, each job: the step it failed at, or "cancelled in the queue after N min,
no step run" with GitHub's reason, which is the job's annotation, one more GET
for at most three jobs (10 s, 200 characters each). That read comes after the
deadline's checks and can only cost its own words. Every look that ends nothing
keeps what it saw (`condition_base.last`), and an expiry says it: "macos-latest
still queued, attempt 3". bot-hq re-runs and cancels nothing.

**A halt held for one watch** (`hold_for`, B3.2). `halt` / `mark_awaiting_user`
with `hold_for: <request_id>` declare the halt and its hold in one statement
(`Storage::declare_held_session_halt`; `sessions.halt_held_for` =
`"<halt_id> <watch id>"`), which also checks that the watch is the caller's,
wakes, and is not holding a delivered wake it has not acknowledged (it could
never wake again; refused until the `ack`). Admission, after the restart link
(#190), defers every other watch's wake (`Deferred("held for a watch")`) while
the slot's `halt_id` is the held one and the holder still exists and wakes; the
holder's own wake releases the halt by id. That release begins a halt handoff
before the clear, as a temporary halt's wake does; it is parked for the ring
(`park_watch_handoff`) with the `HostWake`, and the ring takes it
(`take_watch_handoff`) and ends it after its deal — so no other watch's wake
admitted in between rides the emptied slot ahead of the holder's turn. Any
newer declaration voids the hold
without touching the column, as do the holder's removal or `wake: false`.
`hold_for` beside `restart_id` is refused.

**`since`** (B3.3; `signaling::bridge::control_since`). `app_control since
{session_id | native:<project>, since_id? | since_at?}` — a read, nothing
moved, result at most 4096 bytes serialized. The mark: `since_id`; else the
last journal id before `since_at`; else the lowest cursor of the caller's event
watches covering the session through `WatchScope::covers`
(`source: "watch:<request_id>"`). Named targets use their explicit scope.
A project Driver's default covers its project's other sessions and native
tasks, plus sessions it created or last instructed. Other controllers exclude
their own session and other controller sessions by default. With no covering
watch, the mark is before the
session's 100th-newest journal row (`last_100`). The journal's newest id `F` is
read once, first; every journal part covers `(mark, F]` and `next_since_id` is
`F`. Shape (classic): `session_id`, `mark {since_id, at, source}`,
`next_since_id`, `truncated`, `markers {kind: {count, first_id, last_id}}`,
`events {kind: count}`, `activity`, `paused`, `halt {by, at, reason,
wakes_at?, held_for?}` (or, when none stands and one was journaled in range,
`last_halt {by, at, reason}`: the reason whole, over older messages and
documents up to 2 KB and never over a decision; one that still does not fit is
cut, with `reason_bytes` and `halt_id`), `decisions [{choice_id, kind, first_line (120 B)}]`
(pending now, newest 10), `messages [{id, author, at, text (120 B)}]` (the
journal's `message` rows in range, newest 20 — so a message journaled after
the mark is in whatever its own id), `documents [{slug, bytes, by, at}]` (ten:
first those a `doc_changed` row in range names in its `ref_id`, by the newest
such row, then those whose own time is the mark's or later;
`documents_by: "doc_changed, then updated_at"`; `documents_more` counts the
ones left out, and an archived version is neither listed nor counted. The time
alone finds a document whose row is an older build's or was lost in a journal
gap, so a document can be told twice) and `findings {opened, changed, open}`
(each `findings_changed` in range names its finding in `ref_id` and its
operation in `detail`. A filing counts as opened, a re-raise, disposition or
approval as changed. The timestamp check still covers missing events, old
rows and ties at the mark. Each id counts once per category in a read, even
if the event arrived late. `open` is the current count),
`phase {current, votes [{agent, target}]}`,
`cut`. Native: `events`, `markers` and `tasks [{task, status, run, sight,
last_said (300 B), report {state, revision, bytes}, messages_waiting}]` — at
most 5, the tasks the project's journal rows name (`(task id N, run R)` in their
detail), each read through the planner's `task_read` as the controller;
`tasks: null` with `tasks_unavailable` when the planner is not running. Lists
are cut oldest first (messages, documents, decisions, then the tasks'
`last_said` and the tasks) until the result fits; `cut: true` says so.

**Read and acknowledge.** `inbox {ack: true}` returns `acknowledged: true`
and moves exactly the returned `marks`. The host fits, masks and serializes
the reply first. It checks the caller, filters and cursors again while
holding the database writer, then advances all marks, removes completed
one-shot watches and records the audit's `before` and `after` maps in one
transaction. Only the owner sees the audit’s cursor maps, even after a
condition watch is gone. Re-arming follows the commit. If the reply is lost, read
`events` from each old cursor to its new mark. This recovers retained events,
not an earlier snapshot of a card. Without `ack` the read stays pure.

**Whole cards in the inbox.** With `whole: true`, the result fits in 16 KiB.
Events refer to cards by id. The cards appear once, urgent first and oldest
first within each group. The host reserves room for the ordinary page’s
summaries before expanding cards. A complete card uses the same snapshot,
mask, explanation and hash as `choice`, with its body on one page. A card
that cannot fit whole has `summary: true` and no answer hash. Read it with
`choice`. The result gives `whole_count`, `summary_count` and `cards_left_out`.

**`inbox`** (`signaling::bridge::control_inbox`). `app_control inbox
{sessions?}` — the one read for a wake: nothing moved, at most 4096 bytes. One
pass over the journal, from the caller's lowest watch cursor (a condition
counts from the event that ended it, not before) to the newest id read first
(or 20,000 rows: `more_after`), serves all its watches. `events` are the rows
`watch_matches` gives a watch above its cursor, oldest first, each with `id`,
`at`, `session`, `kind`, `by`, `text` (as the journal keeps it, cleaned before
it is cut); a decision adds `choice_id`, `asks`, `review` (`review_state`'s
word), `urgent`, `window_ends`, and its `text` is the first 160 B of the command
or question; a halt adds `stands` and `wakes_at`, and once events and
cards are placed the room left goes to the halts' whole texts (`widen_halts`:
the one a watch woke the caller for, then the standing ones newest first, then
the released; one that stays cut has `text_bytes` and `halt_id`), which moves no
mark. `COUNTED_KINDS`, answered cards, and what a covered
session journaled that no watch takes are numbers in `counts` (by session, or
over all when that is too long); every other kind is listed, and a test places
each of `WATCHABLE_KINDS`. `cards` are the open cards of covered
sessions whose event the reply does not show, acknowledged or not, urgent first, in the room that is left
(`cards_left_out`); they hold nothing back. `marks {request_id: up_to}` stop
before the first event a watch takes that is not in the reply
(`events_left_out`; `events_elsewhere` when `sessions` narrows the read), so
acknowledging them and reading again always gets further. `truncated` and
`markers` are `since`'s. `ack {marks}` takes them whole (`control_ack`): every
watch is looked up before the first cursor moves, so an unknown id
acknowledges nothing, and either form of `ack` answers `watches [{request_id,
cursor, removed, pending {event, kind} | null}]`, never the watch itself. The
wake row says its own event the same way (`wake_line`): a card's id, kind and
`review_state`, or that it was withdrawn, replaced or is no longer open if it
changed after the wake check. It says whether a halt stands and when it wakes,
then gives the same text in JSON quotes it cannot close (at most 600 B, which
only a halt's reason and the end of the caller's own condition can pass). It carries the `ack` for that one event as
the call to send, and names `inbox` for the rest. A notice releasing the
controller's own halt quotes at most the first 200 characters of its masked
reason. When clipped, it points to `halt` for the rest.

**Why a card went away** (#284). A withdrawal records time, actor and cause
with the status change. `choice.explained.decision` gives the `withdrawal`
when known and keeps `withdrawn_reason` for the stored reason. A window
discard identifies the control used, without attributing a human answer.
A replacement stays `superseded`, with a `replacement` receipt when a new
card retired it. A different command by itself does not withdraw another
card. A late controller answer reports the withdrawal, replacement or
earlier answer and its decider where known. Older rows can lack these facts.

**Delegated answers** (#186, #315). The controller waits up to 30 seconds for
the app to resolve the card. An owned task holds restart admission from before
spawn through result delivery and the asking session's wake. Ending the
controller's call leaves that task running. The usual decision checks and
one run claim still apply. A running reply requires this call's committed
decision and a live gate guard. Without that evidence a timeout says
`resolving`. A returned status completes the call's audit. A disconnect
before audit completion can leave it at `started`. The optional driver-log
line commits with the decision. A task error logs a fixed warning and the
card id even if the caller has left. On answered command cards,
`choice.explained.decision.run` reports the stored outcome, including a
linked message id even for a refusal. A claim without a recorded outcome
shows `running` only while the app holds the run guard. Otherwise it shows
`unknown`, including briefly before the guard is acquired or if the result
link failed. Read the card again without repeating the command. The guard
does not affect the card hash. A waiting hook can act on a decision without
a host run. Direct commands retain their caller's lifetime.

**A card read with `choice`** is the row without its fields that are null; an
absent field holds nothing. `total_bytes` and the offsets are of that text, and
`sha256` is of the row as it is, which an answer names.

**A pick delivered after a question ended** (#309). For a withdrawn or
superseded question, `choice` shows the latest such delivery under
`explained.decision.late_answer` with its time, pick and message id.
`tray` gives a shorter receipt. A later question names the nearest
predecessor with a late pick along its same-session, same-asker
`supersedes_id` chain. The original decision stays unanswered. These
receipts never change a card's body, hash, delivery or wake behavior.

Only the host's human delivery path can set `Envelope.late_pick`. The
message insert records the tray row id, choice id and the pick as shown
in the delivery. Listed options are masked there, typed words kept as
typed. Controllers' account masks apply before shortening (4,096 bytes
in the decision and 240 in the tray or replacement note). The receipt
is available while the delivery row is retained, for new deliveries
only. No inference from chat text, and no receipts for gates, requests,
close cards or commands. Earlier builds ignore the optional metadata.

**A card that a finding withdrew**, read with `choice` (`explain_tray_row`): the
line that the withdrawal left in the channel says which finding did it, also one
that names no gate, and `review.finding` carries that one with who filed it, when
and how it stands. Where the line does not settle it, the cause is said to be
unknown and `review.related_findings` lists the blocking findings that name the
gate.

**`halt`** (`signaling::bridge::control_halt`). `app_control halt {session_id,
halt_id?, offset_bytes?}` reads one halt's own words in pages of 5000 bytes:
the halt named, or the session's newest. One that stands is read from the
session's slot; a released one from its `halt_declared` row, so as far back as
the journal goes, and a reason longer than 16 KiB says there that it was cut
(`may_be_cut` marks a row of the length earlier builds cut at). `session
{brief: true}` is the session's state, runtime, halt with its reason, `held_by`,
phase and number of open cards, without the roster.

Both forms of `session` include `runtime.progress` for a live runtime (#241).
For each slug, `signal_age_ms` measures time since the pump last heard from
the runtime. `visible_age_ms` measures time since the last nonblank text,
tool call or result that reached storage. Both use the event's arrival time.
An unavailable or unseen reading is null. A replacement pump starts afresh.
Silent work can be healthy. These readings change no watchdog or wake.

**Overdue gates** (#186). `gate_status` and both `session` reads flag a claimed
command past its bound with no recorded result or refusal. `overdue_gates`
lists up to five by descending card id with `choice_id`, `since`, `elapsed_ms`,
`limit_secs` and `guard_held`. `overdue_more` counts the rest. With the run
guard held, elapsed time uses its monotonic clock. Otherwise it uses wall
time since the stored claim. The guard also covers preparation and readback.
Neither reading establishes process liveness or outcome. Do not repeat the
command on this evidence. No release, retry or reconciliation follows the read.

**No account's address reaches a controller** (`signaling::bridge::account_mask`).
Every address bot-hq knows of is masked in each `app_control` reply,
a refusal included, and in a watch's wake row, wherever the text came from; one
cut by the end of a line as well. Known are the ones recorded for a
participant, the ones a limit mark holds, and every one a sign-in check read
before a start, also when the participant's row keeps an earlier one: each check
adds its address to a list that only grows (`Storage::note_account_address`, one
`app_settings` row), a start copies into it what an earlier build recorded
(`keep_recorded_addresses`, also run by every write that clears or replaces
one, which fails when it does), and an address that cannot be added is left out of
the notices. The addresses are read again after a call; while they can't be, its
answer is held back and only says whether the request went through. The pages of a halt, a document, a card and a history, the parts of a document and the start of an event's text are cut from the masked
text, so their offsets and `total_bytes` are that text's; all but a halt's are not masked again. A history's bodies are
read whole for it, their sizes first, up to 8 MiB in one answer; one beyond that is
left out by name (`body_left_out`). `session_history`, a session's read of its own,
masks nothing. A card's `sha256` is
still the row's own. `session` lists an account by its
folder alone. A card's command is masked in the reply as well; what runs and
what the user sees are not. A card, and a string that is a JSON array or object,
is masked by what the strings in it say (`in_json`), not by its letters, where
the `n` of a line break reads as part of a name; a piece of such a text, as a
preview can be, still is read by its letters. When an address
is recorded while a card, a history, a document or a page of events is read, the read is refused and says to read it again. Two edges: a short form (a line of `since`, a
preview) that ends inside an address's name, before the `@`, shows that piece,
and a text that begins with an address whose name is the end of a recorded one
(same domain) is masked too. The window shows what it showed. The app log
says of a start which folder it runs in and whether an account was read, not
whose.

`send_session_message` / `session_message_status` (`signaling::bridge::peer_relay`)
are the narrow sibling of the controller's `send`: attributed PEER text into
another open session under the opt-in `message_sessions` grant (snapshot AND
current role, checked by the same two-sided `granted_actor_on` the controller
grant uses; `ControlClaim` carries which grant it stands on and rechecks that one
at claim). The row is the same host-origin notice (`origin system`, kind
`system_notice`, author `user`, excluded from human words): its first line is
the host's `Message from <slug> of <session> (relayed peer text, not a
direction):` — never `Delegated message`, so the recipient rules, which name
only an `app_control` message as delegated direction, read it as a peer's line
— and every visual line of the peer's text under it is quoted (`> `, on the
same separators the wire's own quoting recognises), so the row rides the
`[system]` speaker without a peer's line ever standing as host text or a
controller's direction (EYES advisory 974e5b07). The journal files it as
`message` naming the sender as source, not an attention kind, so a default
watch is not armed by it (a watch that names `message` is, as documented).
Idempotency shares `delegated_messages` under a namespaced key
(`relay:<request_id>`) hashed over the LABELED body, so a participant holding
both grants never gets a controller `send` back for a relay retry or the
reverse; a retry re-summons an unread row and never writes a second.
Refused, each refusal audited (`peer_send` / `peer_message_status` in
`application_control_audit`; a call that fails the grant or Pause check is
denied before the audit row, as for `app_control`): the caller's own session, a missing or closed
target, a target that holds a controller (an enabled participant whose snapshot
carries `control_bot_hq`) unless it opted in — `sessions.accepts_relay` (0114),
set by its controller through `app_control admin set_session_relay` or by the
user in Session Settings, read back on `session` — a fourth relay on one lane
(sender participant → target session) since the last `origin = 'user'` row in
the SENDER's session (`RELAY_LANE_BUDGET` 3; message ids are one sequence
across sessions, so it is an id comparison; nothing the target's participants
or user write, and no peer's or host's row in the sender's session, reopens a
lane — only the sender's own human, typing or answering the tray), and a
second relay to the same target inside `relay_min_gap_secs` (60 s; the refusal
names the retry time). Two sessions relaying to each other therefore end at
six rows on their own, a chain of genuine replies included — the earlier
"unanswered" count, which any participant row in the target reset, did not end
such a chain (eyes-2, 02:53Z). Receipts are the sender's own rows only; it
cannot read the target's chat, and a reply reaches it only as a relay back.

The `webview_*` tools (feedback #109; `signaling::webview_js`,
`signaling::bridge::webview_lease`, the snippet files `src/signaling/webview/*.js`)
treat the bot-hq window as what it is — one surface shared by the user and
every agent of every session. The snippets are files included byte for byte
and executed byte-identical by the frontend's jsdom fixture
(`frontend/src/lib/webviewSnippets.test.ts`) through the one-line composition
`(() => { const GUARD = <guard.js>; return (<action.js>)(<args>); })()`; each
action is an arrow function that validates EVERYTHING before any effect — the
lease generation and deadline it was admitted under, `expected_route` (a
path-segment prefix of `location.pathname`: `/sessions/s1` never matches
`/sessions/s10`), `expected_session_id` (the exact `/sessions/<id>` segment, also under the Relay shell's `/relay/classic` prefix and on Relay's own `/relay/sessions/<id>`; the route check stays literal),
then the selector (`invalid_selector`, `no_match`; `webview_press_key` with a
selector that misses no longer falls back to the focused element), and the
element's state before touching it (`disabled`, `readonly`, `not_clickable`,
a file input) — and returns `{outcome: done|refused|unknown, ok, matched,
route, session_id, reason?, detail?}`, where `done` reports the OBSERVED state
after the dispatch (`applied`, `checked`, `selected`), not the request. The
composition wraps the whole evaluation in `try/catch`: an exception is
`outcome: unknown` / `reason: exception` (the action may have acted before it
threw — on WebView2 an uncaught exception would come back as a bare JSON
`null`, ExecuteScript's contract), and the host normalizes any callback
without an `outcome` (`null`, a bare value, a foreign object) to `unknown` /
`malformed_result` (`webview_js::normalize_result`). The result comes back
through `eval_with_callback` on the main window (`run_on_main_thread`, 3 s): a
callback that does not arrive is `outcome: unknown` / `reason: timeout` — the
script was queued and may still run, never "did not happen"; a missing window
is `no_webview`. The lease
(`webview_lease {ttl_secs ≤ 60}` / `webview_release`; `SignalingBridge::
webview_lease`) is advisory for readers (`webview_screenshot` is never blocked;
its `context {route, session_id, lease_gen, viewport, sampled: "before capture"}` is a
separate evaluation, labelled sampled, not the frame's atomic context) and
exclusive for mutators: while a live holder exists every other caller's
mutating tool is refused `leased` before anything is queued. Every mutating
call, acquire and release needs the authenticated HTTP caller whose credential
is CURRENT at admission (`stale_credential` otherwise — a request
authenticated before its runtime was replaced is retired work, whatever the
lease says; eyes-2, b7982bbd), and a holder is that incarnation — (session,
agent) plus the token proof `token_proof_is_current` accepts — so a replaced
runtime cannot act on its predecessor's lease and a lease whose holder was
replaced is dead. Every acquire, renew, release or takeover bumps a generation
under the lease lock and, under the same lock, queues `mirror.js` (monotonic:
a late lower update never rolls the window back); so does every credential
change — `register_mcp_token` replacing a token and `revoke_mcp_token`
(`webview_credential_changed`, which also drops that participant's lease) —
so an action the old runtime had admitted but not yet executed refuses at
actuation even though nobody acquired anything; every admitted mutator carries
the generation it was admitted under plus, for a holder, its deadline as Unix
epoch milliseconds, and the snippet refuses `lease_lost` / `lease_expired` at
actuation — so an action that sat in the main-thread queue past a takeover,
past a release, past a replacement or past its own deadline never lands,
whether or not anyone else moved the generation (eyes-2, 2026-10-27T03:40Z).
A reloaded document forgets the mirror (reads 0): a `lease_lost` against
`current_gen: 0` while the host's generation stands makes the dispatcher
republish the generation (`webview_republish_generation`) and say so in
`detail.recovery`, so the retry is admitted and the lease never looks
permanently held. `webview_lease` returns after the
window acknowledged the new generation (`established: true`: FIFO on the main
thread means every action queued before the transfer has run) or says
`established: false` when it did not answer in time, in which case the holder's
own actions are refused `lease_lost` until the mirror catches up — fail closed.
The jsdom fixture proves the guards on a real DOM (zero effects on refusal,
including a stale generation, a passed deadline with the generation unchanged,
a disabled or readonly control, an exception turned into `unknown`, observed
rather than requested state); the Rust tests prove admission, ordering of the
queued mirror and actions, credential binding (a replaced or revoked token
refuses the old caller everywhere, moves the generation and mirrors it; the
replacement acts as a fresh identity), expiry, the reload recovery, the
unacknowledged transfer, the `null` callback and the timeout reply with a fake
window. Neither is the live window; that smoke is separate. The tools stay
ungated, as before.

`session_history` requires `read_channel` and fixes its scope to the
authenticated caller's session. It returns raw channel rows or explicit
human-word ledger records, newest first (10 per page,48KB encoded).
`source=said` is the channel without `tool_use` and `tool_result` rows, for a
reader who wants what was said and not how it was done; thinking is no row at
all, so no source shows it. Long bodies
use source-record IDs and resumable UTF-8 byte offsets; a channel message ID can
select multiple human-ledger records. It never advances ring cursors or records
delivery. Metadata clipping is marked; wrappers are never re-labelled as human
words. Its descriptor stays deferred.

`tools/list` is unfiltered but answered **per caller**: a core set
(`protocol::ALWAYS_LOADED_TOOLS` — the ring verbs, the session-document tools,
the Context Library readers, the gates, the commit checks) carries
`_meta["anthropic/alwaysLoad"]` on the entries that caller can use, so
claude-code keeps those schemas in context instead of deferring them behind
`ToolSearch` (feedback #88). A controller also starts with `app_control`
and `session_doc_edit`, plus `cl_edit_file` and `cl_write_file` when it
can write the library. A separate 48,000-byte test ceiling covers the
executor preset with application control. The ordinary executor and
reviewer budgets and all capability checks stay unchanged.

This list is checked against the live registry by
`protocol.rs::every_registered_tool_is_documented` — it said 36 for four tools'
worth of drift before that test existed, and a list nothing compares to the code
is a list that is wrong and does not know it.

**Terminals.** The app keeps PTY terminals by key (`core/terminal.rs`): a
native task's own terminal (`claude attach`, `native:run:<run>`) and the
checkout's setup terminal. The window shows each through one pane
(`TerminalPane`); scrollback is in-memory only (200 KB ring). The session's
own Terminal subtab and the agents' `terminal_exec` / `terminal_read` (and the
`run_terminal` capability that granted them) were removed on 2026-12-02;
migration 0118 reseeds the stock HANDS and EYES prose that taught them. A
stored `run_terminal` grant answers to no capability: it is ignored when read
and dropped on the next save of the role.
A snapshot says where it ends in the terminal's output (`end`), a
`terminal:output` event where it begins (`start`), and both name the terminal
(`terminal`, a number per terminal made in this run of the app): the pane
drops what its snapshot holds already, and reads the terminal anew
(`terminal_snapshot`, which makes and starts nothing) when a piece is missing.

**Review findings gate (reviewer sign-off).** `flag_finding` (alias `eyes_flag`) /
`disposition_finding` / `check_open_findings` / `override_reviewer_block` /
`approve_finding` (+ the pre-commit `check_commit_message`) implement the
reviewer sign-off gate: a `blocking` finding filed via `flag_finding` gates
`git commit` AND `git push` (mechanically, via the pre-commit and pre-push
hooks — `hooks.rs::check_findings_gate` runs on both) until it is resolved
with `disposition_finding` (fixed / rebutted). **A finding that names one queued
card stops that card, not the commits** (2026-12-25): once the card is withdrawn
the finding no longer gates commit or push, stays open, still refuses the same
command, and is listed at the close. While the card waits, and when it is
answered, superseded or not on record, the finding gates like any other. One
predicate says so for the hook, the check, the count and both windows
(`storage::findings::OPEN_BLOCKING_FOR_SESSION`), which is why the tray purge
keeps a card that an open blocking finding names. `flag_finding` answers what
such a finding stops; until the reviewer's turn ends, the gate's state names the
finding that will withdraw it (#283). **The refusal of the same command holds
whoever is left to read it:** `refuse_if_withdrawn` stands where a new card or a
new notice is written, where a queued gate's text is revised and where the
reviewer is down, and compares every open finding of that command, not only the
newest, with the body it is about to hold. Another body is another publish. A
queued gate that such a finding names takes none (`refuse_a_named_gate`): the
finding is held against the hash on that gate, so the new body waits until the
gate is withdrawn or the finding is answered. An
ordinary command that runs directly is not looked at; an automatic publish is.
The same summary filed without a gate is a
finding of its own. The gate is fail-CLOSED when the
reviewer is down — the reviewers it watches are the participants holding
`file_finding`, registered at spawn. `override_reviewer_block` is the explicit
escape valve. Backed by the `findings` table.

**Capability enforcement at the dispatch layer:** the hard-coded
`HANDS_ONLY_TOOLS` / `EYES_ONLY_TOOLS` name lists are GONE (rc3). A gated tool
resolves its required capability through `capability::required_for` and checks it
against the caller's invite-time snapshot; the refusal names the capability and,
since rc3 P2, also posts a visible row. Tool descriptions render their
requirement from `required_for` itself, so a description and its gate cannot
disagree. A parity oracle walks every gated tool against a frozen transcription
of the old name gate, so the reframe is proven equivalent rather than asserted.

`close_session` gates on `Capability::CloseSession` (D16, shipped 2026-08-13,
`6cc2b9a`); `PARITY_HOLD` is EMPTY and test-asserted so — the parity oracle
fails on any divergence between the capability model and the name gate it
replaced, and says in its own message that such a divergence is the user's
call.

**Bridge (`src/signaling/bridge/`)** owns:
- Storage handle (writes question rows, message rows, violations).
- Policy resolver (loads `general-policy.yaml` + `projects/<p>/policy.yaml`).
- Session → project mapping.
- Per-session `awaiting` halt flag (shared `Arc<AtomicBool>` with each
  participant's pump; it drives the input-lock activity state).
- Tray storage (`session_tray` table — persists awaiting-input items
  (`ask_user_choice` / `request_approval` / gated commands) so they
  survive app restart).

---

## The external driver — REMOVED (2026-08-17)

bot-hq ran a second HTTP MCP server so an external agent could drive the app
the way a human does: start sessions, send messages, answer gates. The user
removed it and **demoted it to a future plugin**, the same call rc3 D9 made for
the native agent loop.

Deleted: `src/signaling/external_jsonrpc.rs`, `src/signaling/external_server.rs`,
`tests/external_mcp_test.rs`, the `<data_dir>/.local/mcp-token` bearer token and
its generation, the `BOT_HQ_EXTERNAL_MCP_PORT` / `_DISABLED` env vars, and the
`external_server` field on `CoreAppState` — ~2,100 lines.

**What survived, and why.** `wait_for_change` moved to `tauri_cmd/plugin_api.rs`:
the plugin proxy was its only other caller, and that file already holds the
storage and bridge it needs. Nothing else in the tree depended on the driver.

**What the deletion bought beyond the deletion.** The driver's `wire` module was
the sole reason two guards carried exemptions — `no_tool_description_an_agent_reads_names_an_agent`
now runs with NO exempt strings at all, and `retired_identifier_test`'s
carve-out list dropped from two files to one. A published wire is a promise that
costs something to keep; deleting it refunded that.

The design record is the code itself: `git show 2833949:src/signaling/external_jsonrpc.rs`
holds the 20 tool descriptors, the bearer-auth handshake and the CORS handling a
plugin rebuild would want.

---

## The phase-advance vote (rc3 **D37**, migration 0062)

**The phase moves only when every active participant has voted for the same
state of the work.** `advance_phase` records a vote; consensus performs the
transition. The user's reason: a full IPAV pass had gone by in which the reviewer
was never dealt a turn, and the boundary is where that costs the most.

- **A vote is a ROW**, keyed `(participant_id, target_phase,
  artifact_fingerprint, phase_epoch)`. Not a column: `done_vote` is cleared
  session-wide on `TurnEnding::Spoke`, and this feature exists to make
  participants speak between votes, so reusing it livelocks by construction.
- **`artifact_fingerprint`** digests the session's phase documents (count, latest
  `updated_at`, total body length). Talking never invalidates a vote; changing
  the work always does. A state of the work that cannot be read is not voted on:
  the vote is refused rather than cast on an empty digest.
- **The reviewer's co-docs are not the work.** The four `<phase>-eyes` docs are
  left out of the digest (feedback #70 / #95): counting them made a reviewer's
  notes orphan the executor's standing vote, and reviewers kept findings in chat
  to avoid it. What the invalidation did is done directly instead: a co-doc
  write withdraws the WRITER's own vote, so a reviewer that records a new
  objection votes again before the phase can move, and one system row per co-doc
  per run of its turn tells the others that notes landed. The guard on an
  advance is the reviewer's own vote; a blocking finding gates commit and push,
  never the vote.
- **`sessions.phase_epoch`** is monotonic and bumps on every transition. It
  closes the axis a content digest cannot see: phases run backward, so without
  it a Plan-era vote would match again after Plan → Investigate → Plan whenever
  the work came back unchanged.
- **The electorate** is `enabled && participation_mode == "active"` — the same
  filter `all_active_voted_done` uses. A solo session advances on its own vote;
  an empty electorate is vacuously arrived.
- **`on_mention` callers are refused**, since a vote counting toward nothing
  while the tool reported an advance is a dead phase with no signal.
- **A pass retracts the passer's own vote** (see "Turn endings").
- **The tool reports what happened** — advanced / vote-recorded / refused — because
  an agent told "advanced" writes the next phase's document and begins mutating.

**D36's escape valve** fires on the ROUND CAP, not the all-pass yield: a pass
retracts, so a silent lap has no votes left to report. It names the deadlock and
points at the phase control; it does not force the advance, because D36 is
explicit that the gate stays blocking and never times out.

**The user's own phase control** is `advance_session_phase` → the header picker in
the session view. It routes to the same `AppState::advance_phase` the agent tool
reaches, with `PhaseAdvanceSource::User`, which additionally releases the ring —
an agent self-advancing is mid-turn, a user acting on a halted session is not.

---

## Policy enforcement

**Goal:** enforce per-project rules (forbidden commit words, push gate,
force-push gate) reliably even when an agent's context drifts and
forgets to call the MCP tool.

**Two layers** (`src/policy/`):

1. **MCP tools** (`request_approval`, `action_gate`, …) are
   the primary path. Agents are instructed in their system prompt to
   call them before the corresponding bash op. Skipping logs a
   `Denied` violation to `<data_dir>/.local/violations.jsonl`.
2. **Git hooks** are the deterministic backstop. `bot-hq install-hooks`
   writes `commit-msg`, `pre-commit`, `post-commit`, `pre-push` into
   `.git/hooks/` of the working repo. Each hook execs
   `bot-hq policy-check <sub> --data-dir … --project … --session …`
   which re-resolves policy and decides exit code. Hooks are
   idempotent, respect foreign hooks (write `<hook>.bot-hq` sidecar
   instead of clobbering).

**Policy file hierarchy:**
- `<data_dir>/config/general-policy.yaml` — defaults.
- `<data_dir>/library/projects/<project>/policy.yaml` — per-project overlay
  (lists are replaced, not merged).

Fields (`policy/mod.rs::Policy`): `push_gate` (scalar `auto`|`ask`),
`force_push` (scalar `blocked`|`allowed`), `per_action_approval`,
`branch_pattern`, `forbidden_in_commits`, `commit_style`, `round_cap`,
`sandbox` (scalar `off`|`on`, default `off`: Claude Code's sandbox for a
project's Claude Code participants and native Claude tasks, #217 C2b; a
tier can turn it on, never back off; see "The OS boundary (C2b)"),
`sandbox_network` (a list of hosts, each `host`, `*.domain`, either with
`:port`; anything else fails the parse; default empty; a tier's non-empty
list replaces the one below; used only when the sandbox is on; the policy
forms show it and never write it back over the file's).
(push_gate/force_push are per-tier toggles inherited
general→project→session; there are no per-branch "remembered approvals"
or agent-side grants.) `tool_blocklist` is RETIRED — superseded by the
global Tool Gate below; the key is TOLERATED (listed among the known keys
so it does not warn) but parses into nothing and is not enforced.

**Hook details:**
- `commit-msg`: receives commit message file path as `$1`. Scans for
  forbidden words (stripping `#` comment lines). Exits 1 on hit.
- `pre-commit`: scans staged diff added lines only (so removing a
  forbidden word passes). Exits 1 on hit.
- `post-commit`: read-only audit. Writes `CommitGrep` violation if a
  forbidden word slipped through (--amend, --no-verify bypass). Exits
  0 — the commit already happened.
- `pre-push`: resolves the session's policy. `push_gate == auto` →
  allow (exit 0). `push_gate == ask` AND `BOT_HQ_SESSION_ID` is set →
  POST the running app's `/hooks/pre-push` route (addr read from
  `<data_dir>/.local/signaling-addr`), which surfaces a per-push
  Approve/Reject prompt via `request_approval` — naming the PUSHED refs
  read (lazily, once) from git's stdin lines, HEAD only as the fallback
  (round 10; before that it named the checked-out branch, which is not
  always what is being pushed) — and blocks on the user's pick: approve →
  exit 0, reject → exit 1. Both hook routes include a local preview for up to
  eight ref updates. The hook reads Git's object IDs, limits each output to
  256 KiB and the combined read to two seconds, and disables lazy fetching.
  The preview counts each commit once across the push. Each existing branch
  contributes its own old-to-new range. Only new branches exclude history
  known through the remote-tracking refs.
  It counts paths in existing tip diffs and paths touched in new history once.
  Subjects are masked before shortening, numbered and kept on one line each.
  It removes login details, query and fragment from the destination address.
  The first line distinguishes retries by branch and remote. It uses the
  hook's remote, falling back to the preview's remote name, then branch alone.
  Paths and URLs appear there as a digest prefix. The rest of the preview
  and the late approval warning can change without creating a second card.
  A missing preview changes no approval decision. The Bash gate for another
  repository has no pre-push input, so it keeps its own question.
  An Approve after the hook has gone runs the push
  again, pinned by sha, only when the push was the whole command line
  (feedback #166; `push_is_whole_line`: a leading `cd <folder> &&` and a
  trailing `2>&1` are allowed, and only the options of `RERUN_OPTIONS` as they
  are written there, because git takes many spellings of one). For a command
  bot-hq runs, after an approval or directly (`host_run_envs`), the child carries
  `BOT_HQ_LINE_IS_ONE_PUSH`; for a participant's own line the PreToolUse hook leaves a note in `<data_dir>/.local/push-lines/`
  with the line's sha256, the processes around the hook and the children they
  have at that moment, which the next line removes, one push takes and ten
  minutes end. A push takes it only when the shell it runs in, read from `ps`, is
  a new child of one of those processes and is given that very line and no more
  (`PushLine::holds`). Claude Code's shell shows its whole line. Codex's can turn
  into the last command of a longer one, so a Codex participant's push is never
  run again; nor is any where `ps` does not answer, as on Windows. The re-run names the
  folder in which git started the hook (`push_check::rerun_folder`,
  `push_rerun_in`), and the card keeps a mark of the repository there beside its
  pinned scripts (`push_check::repository_mark`: the git folder itself, the
  working folder, where the remote pushes to). A mark that differs at the
  approval, or none, refuses the run (`moved_push_place`); the same holds for an
  approved line with a push that §Tool Gate held, whose mark has every remote
  and the one that the settings name for a push that names none. A held line's mark
  does not hold what is pushed: a commit made between the card and the approval
  goes out with it. Unknown means that
  nothing is run again, and the card, the hook's text and the late answer say
  so. Fail-closed (exit 1 + a `PushGate`/Denied
  violation) if the app is unreachable; a push with no session context is
  blocked with guidance. A push from a repository without this hook is held
  before it runs (§Tool Gate, "Pushes past the hook").

**Audit:** `src/policy/audit.rs` hashes each policy file at hook fire.
A hash change between fires logs a `PolicyMutation` violation
(audit-only in v1).

---

## Secret redaction (F10)

What bot-hq stores, shows and hands to a peer does not carry a secret an agent
produced. The user's rule (tray `7e3308f1`, 2026-09-26): **redact every stored
row except what the user types, from now on** — rows stored before F10 stay as
they were.

**One scanner.** `src/policy/secret_scan.rs::find_secrets` finds
self-identifying shapes only: PEM private-key blocks (a cut-short block ends at
its last key line), vendor-prefixed tokens, signed JWTs, an AWS secret beside its
key name, Laravel Sanctum tokens. `redact` replaces each span with
`[redacted: <what>]` and returns a clean string untouched (exact-match callers
depend on that). The same finder backs the Context Library push refusal, the
outward-publish refusal and the restart repository check, so they agree on
what a secret is.

**A second finder, for redaction only** (#217 Part B, 2026-12-15):
`src/policy/assigned_secrets.rs::find_assigned` reads a value ASSIGNED to a
credential-named key — `NAME_PASSWORD=…`, `password: …`, `token = …`,
`"api_key": …`, `--password …`, `Authorization: Bearer …`, a URL's
`user:PASSWORD@` — and replaces only the value
(`NAME_PASSWORD=[redacted: assigned secret]`), so a credential with no shape
of its own is found by its key. Metadata keys (`password_min_length`,
`max_tokens`), references (`${NAME}`, `$(…)`, `{{…}}`), masks and unquoted
literals keep their value. `find_redactable` is the union of both finders, and
every redacting function (`redact`, `redact_with`, `redact_string`,
`redact_counting`, `redact_json`, `meeting::external::clip_chars`) reads it. The refusals read
`find_secrets` alone: prose about passwords is everywhere in a library, and a
refusal that fired on it would be bypassed. Both choices are pinned by tests
(`every_redaction_door_is_named_here`, `the_refusals_read_the_shape_finder_alone`).
The first counts both calls and functions passed as arguments, including
`.map(redact)`, using Rust tokens so strings and comments do not count.

**Decoded strings, never serialized text** (EYES `8eea5190`): scanning a JSON row
lets a cut-short key swallow the rest of the line and lets an escape hide a
token's boundary. So JSON is redacted leaf by leaf before it is serialized
(`secret_scan::redact_json`: a member under a credential-named key loses its
value whatever its type, every other string leaf is redacted as text). JSON
that is only text — a tool's printed output, a clipped answer — stays valid:
a bare value under a credential key becomes one quoted marker, and JSON quoted
inside a string is read one escape level down.

**Where it happens:**
- **Messages.** `Storage::post_to_channel` redacts the plain kinds (text, system
  notice, phase change, boot) through an exhaustive `MessageKind` match;
  `tool_use` / `tool_result` hold JSON the pump already redacted string by
  string (`core/pump.rs`) and pass through. The receipt the ring delivers is the
  stored string.
- **The verbatim door.** `post_to_channel_verbatim` is the one door that does not
  redact. Its production callers are pinned by a test to two:
  `core::broadcast::broadcast_user_message` (the composer and the staged Send)
  and the tray answer row, which is built from redacted pieces and keeps only the
  user's own words (a typed pick or rejection reason) as written. A door, not an
  origin check: approved-gate output is posted as origin `user` too.
- **The tray.** `ask_user_choice_inner`, which every park goes through, redacts
  the question and options once, so the in-memory park, the event and the row
  agree (a pick of a listed option still compares equal); the store redacts them
  again as the backstop for the close card and the queued outward gate. The
  re-ask dedupe compares redacted prompts.
- **Agent document names.** `session_doc_write` refuses names over 64 characters
  except for a writer's own `handoff-<slug>`. It refuses a `find_redactable`
  match even on that name, before routing or writing the document.
  The error omits the name. Existing documents remain readable.
- **Everything else agents write:** session docs (`session_doc_write`,
  `session_doc_write_eyes` — the new text, before an append is composed — and
  `session_doc_edit`'s replacement text), findings
  (summary, code ref, disposition reason; the re-raise lookup redacts its probe),
  feedback, retrieval queries, violation records (`action` / `detail` on the
  record), the halt slot and its banner (`emit_halt_row`), plugin text
  (`tauri_cmd::plugin_api::plugin_text`), and Context Library writes
  (`cl_write_file`, `cl_edit_file`'s replacement, an agent's folder description
  at its tool), a relayed peer message (`send_session_message`), and app_control
  error details.
- **What a host-run command printed** (#217 B5): `format_command_output`
  redacts stdout and stderr, each whole, before anything cuts them — first the
  private values the run is known to have been given (§The boundary (C2a)),
  then both finders. That is the
  text a command run under `auto_allow` (or matching no keyword) returns to the
  agent, the approved run's out-of-band row and `gate_status`'s tail. The raw
  stdout is kept only for the publish read-back's byte match.
- **The planner** (#217): a follow-up the user did not type — a controller's, a
  review's delivery — is stored redacted (`FollowUps::enqueue_within`) and
  handed to the session redacted on every way there (`hook::block_reason`: the
  Stop hook, Deliver now, a Codex turn), which also covers one queued raw by an
  earlier build. Reports, last words, messages and fields are made safe whole
  before they are cut; review on call redacts the reviewer's answer before it
  is checked and stored. What a session is started with from its task's file is
  redacted (`tasks::launch_text`), although the file may keep it (below): by
  what the whole shows, and by what the title's and the source's own lines show
  in the file, quotes and all. Both are looked for before anything is replaced
  (`secret_scan::redact_with`), because a marker hides what stands behind it.
- **Outward publishes.** A `gh` / `curl` command whose PUBLISHED body carries a
  secret is refused before any reviewer lookup (`action_gate.rs`); headers and
  URLs are not published content.
- A CL write or session-doc write whose text was redacted says so in its reply —
  a CL write with the stored file's lines that hold the markers it put there
  (twenty at most), never what stood there — and a `cl_edit_file` whose `old_string` quotes a secret the file holds only as
  its marker is told to match the marker.
- **Lines a library file already holds** (#251, the user's pick `0237d531`): a
  secret in a CL write is left as it is when every line it stands on in the
  file as it would be written is already in the stored file, byte for byte
  (several lines: together and in that order). The file read under the library
  lock counts, no other one; a new or unreadable file has no such lines. The
  reply names the lines left, and says so when one of them stops the library's
  push (`mask_new_secrets` in `cl_write.rs`). A session document has no such
  rule: a rewrite redacts all of it. A `prod_read_configure` card is still
  refused while the project's policy file holds one (`baseline_credential`), and
  a planner task's file that holds one is not revised (`holds_a_credential`); a
  line for its log is written and leaves it there.

**Not redacted, on purpose:**
- What the user types: the composer and staged sends, a tray free-text answer,
  a custom session doc saved in the UI, Context Library tab edits and folder
  descriptions, and a follow-up the user writes to a planner task. A secret
  typed into a library file stays through agents' later writes as long as its
  line does; a push of the library is refused while one of a known format
  stands there.
- A gated command's text (`session_tray.command_text`): it runs exactly as
  written, the approval card and the stale-gate confirm show exactly what runs,
  and five queries match it exactly. The user's recorded exception (tray
  `16393946`).
- The credential store (`models.auth_token`, `agent_configs.auth_token`).
- Rows stored before F10.

**Limits:**
- An agent sees its own tool results raw — claude-code (or Codex) hands them
  over before bot-hq stores anything. Only the stored and relayed copies are
  redacted. What reaches a model before bot-hq sees it is the access boundary's
  question (#217 Part C, §The boundary (C2a)), not redaction's. A command run
  through `action_gate` returns its output redacted.
- The Terminal tab shows raw live output; it is an in-memory ring, never stored.
- App log files are not redacted (the only agent free text found logged is a
  reviewer-override reason). Telemetry sends only hashes.
- The git hooks run the binary the app was launched as, so their violation lines
  are redacted only after a relaunch onto a build with F10.
- A secret the user types into a CL file and later removes still reaches the
  private library remote in history: the push scans the working tree (advisory
  `909d1150`; the user did not pick a history scan).
- Two agent questions that differ only in a secret redact to one text, so the
  second supersedes the first; two options that differ only in a secret show as
  one label. The close card's decline notice quotes the user's typed words
  redacted, while their answer row keeps them verbatim. An agent edit that
  changes a CL line the user typed a secret into, and carries the secret along,
  rewrites it to its marker.
- A secret with no self-identifying shape is found only when it is assigned to
  a credential-named key. A bare password in prose, a short flag (`-p…`), a
  URL userinfo with no password (`https://tok@host`) and cookies are not
  found. An unquoted line value that reads as code (`getpass()`,
  `settings.API_KEY`) is kept, and a prose line that starts `Password: …` is
  redacted. An unquoted shell value runs to the end of its shell word, so
  punctuation written right after it (`…=value?`) goes with it. The finder's
  module doc lists its forms and limits.

---

## The boundary (C2a)

What reaches a model in the first place (#217 Part C, the user's pick B,
2026-12-15: Option A for every participant now, the OS boundary of C2b
later). Redaction cleans
what bot-hq stores; the boundary keeps a participant from reading a credential
at all — within Claude Code's own permission checks, which a script can step
around (limits below). It applies from each participant's next spawn.
`src/policy/boundary.rs` holds the lists and the finders.

**What is withheld.**
- **Files**, as Claude Code `Read(…)` deny rules (`read_deny_rules`), written
  in the absolute `//**/…` form because a bare `**/` covers only the working
  folder (measured): environment files anywhere (`.env`, `.env.local`,
  `.env.*.local`, `.env.production` and the other named stages — listed one
  by one, since a deny rule has no exception, so `.env.example`, `.sample`,
  `.template` and `.dist` stay readable); SSH private keys anywhere
  (`id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`); key files by their
  extension (`PRIVATE_KEY_FILES`: `*.pem`, `*.key`, `*.p12`, `*.pfx`) under
  `key_file_roots` only — `~`, the data folder, the folder the participant is
  started in (a classic spawn's working folder, a native run's checkout) and
  `/tmp`, `/private/tmp` — never `//**`, because the system's public
  certificate bundles carry the same names (`/etc/ssl/cert.pem`,
  `/etc/pki/tls/cert.pem`, `/usr/lib/ssl/cert.pem`) and Claude Code's sandbox
  merges `Read(…)` deny rules into its `filesystem.denyRead`, so an
  everywhere rule left no HTTPS certificate verifiable inside it (#236; a
  public bundle under the home folder, such as a virtual environment's
  `certifi/cacert.pem`, stays denied — a known limit); in the home
  folder `~/.ssh/**` (its `.pub` files too), `~/.aws/**`, `~/.azure/**`,
  `~/.config/gcloud/**`, `~/.kube/**`, `~/.docker/config.json`, `~/.npmrc`,
  `~/.netrc`, `~/.git-credentials`, `~/.config/gh/**`, `~/.pgpass`,
  `~/.my.cnf`, the Claude and Codex sign-in files; and bot-hq's databases,
  their copies, the hook token, the restart records and the session policy
  snapshots under `<data>/.local`. The Context Library and the worktrees stay
  readable.
- **Variables** (`is_private_env`): a name Part B's key test reads as a
  credential (`assigned_secrets::key_kind`: a word such as PASSWORD, PASS,
  SECRET, TOKEN, CREDENTIAL or PAT, or a qualified KEY such as API_KEY or
  PRIVATE_KEY, with metadata names such as `TOKEN_TTL` kept), one ending in
  `_KEY` or `_DSN`, `DATABASE_URL`, or a value that is a URL with a password.

**Where it is put.**
- **Classic Claude participants, both postures** (`agents/spawn.rs`):
  `remove_private_env` takes every private variable of the app's environment
  out of the spawn, after the account's variables and before bot-hq's own, so
  a gateway token a model row sets stands. `--settings` carries the deny rules
  (`apply_boundary`, a union with a role or model row's own
  `permissions.deny`; a `permissions` of another shape is replaced, with a
  warning) and a `SessionStart` step: `bot-hq policy-check private-env-file`
  appends to `$CLAUDE_ENV_FILE`, which Claude Code sources before each Bash
  command, one line that asks `policy-check private-env-names` for the private
  names of the command's environment and unsets each. That reaches what the
  spawn cannot: a `.zshenv` export (measured) and the runtime's own gateway
  token, which stays with Claude Code but no longer with its commands. When
  the app cannot name its own executable, the settings carry the rules only.
  The one-shot model pre-flight probe (`tauri_cmd::docs::headless_claude_cmd`)
  runs with no tools (`--tools ""`) and the same variable removal.
- **Classic Codex participants** (`agents/codex/spawn.rs`): the same variable
  removal before `app-server`, and
  `shell_environment_policy.ignore_default_excludes=false`, Codex's own filter
  of names containing KEY, SECRET or TOKEN from the commands it runs (a
  canary on `command/exec` showed them absent). No file rule: that is C2b's
  profile.
- **Native Claude tasks** (`native::launch::guarded_settings`, through
  `meeting::external::add_boundary` — the native area does not name
  `policy`): the deny rules joined with the user's own, and the
  `SessionStart` step after the user's own groups, at a start and at the wake
  that rewrites the settings; a local `permissions` or `SessionStart` of
  another shape refuses the start. Their environment is already a short list.
- **Host-run output** (`action_gate`, `signaling/bridge/action_gate.rs`,
  `direct_commands.rs`): `known_values_of_run` collects the values of the
  private variables the run was given and of the private keys in the private
  environment files at the root of the session's repository — regular files
  only, opened with no link followed, at most 64 KiB, whole lines only —
  before the run and again after it, and `redact_known` replaces each (8 bytes
  or more) with `[redacted: a private value]` before the finders run.
- **Unchanged:** the Codex worker and review on call.
- **The private-path check** (`policy/private_path.rs`, option B of the C2b
  plan's first section, the user's pick): a check on a Bash command's text in
  the Bash `PreToolUse` hooks of a classic Claude participant
  (`policy-check tool-gate`, the review role's `shell-lint`) and of a native
  Claude task (`policy-check private-path`, added by
  `meeting::external::add_boundary` after the user's own groups). It refuses
  (exit 2, never parked for approval) a command that names a private path —
  a word, the part after an `=` in one, or a word of a `bash -c` script or an
  interpreter's inline code, against the lists above, the home and data-folder
  ones resolved from the hook's `cwd` — and ALSO holds a shape outside a
  conservative analysable grammar (`unanalysable_shape`): a special
  parameter, `${…}`, `$(…)`, a backtick, `<(…)`, `<<`, a brace, a lone `&`, a
  loop or conditional keyword, a command that runs another (`eval`, `xargs`,
  `env`, `nohup`, …), `bash -c`, an interpreter's `-c`/`-e`, `-exec`, a
  function, an unclosed quote. A plainly written command is left to Claude
  Code's own rule, except a reading command that rule was measured to let
  through (`READERS`, the user's picks of 2026-12-16): a private path given to
  `grep`, `egrep`, `fgrep` or `rg` (their pattern excepted), to `dd` as
  `if=`, to `tar`, to `source` or `.`, to `xxd` or `less`, or as the target
  of `ln -s`, as an argument or through `<`, is refused in any shape. So is a
  private path that a `git` command names after a revision (`object_path`,
  feedback #295): `git show HEAD:.env`, `HEAD:a/.env`, the index's `:.env`. The
  limit that remains: what git holds of a private file is still printed by a
  command that names no path after a revision (`git show HEAD`, `git log -p`,
  `git diff`, `git grep`, `git show HEAD -- .env`), by an object's id, by a name
  that comes from a pipe (`git cat-file --batch`) or a brace expansion, by an
  alias, and by a git that a program bot-hq does not know as one that runs
  others starts; and `gh api` reads what GitHub holds of it. A private file that
  was committed is no secret to a participant that may run git. For
  `rg` the check covers a path given as an operand (after `--` too), the
  file of `-f`/`--file`, and a file read in through `<`; the pattern is
  taken as the first operand unless `-e`/`--regexp` or `-f` gives it, and no
  pattern under `--files`. It reads ripgrep 14's value-taking options
  (`-g`, `-t`, `-T`, `-r`, `-m`, `-d`, `-A`/`-B`/`-C`, `-E`, `-j`, `-M` and
  their long forms) so their values are not taken for the pattern or a path.
  It does not cover a path a glob or type selects in a folder walk
  (`rg -g .env KEY src`), a search of the working folder
  with no path (`rg KEY`), the `--pre` command, `--ignore-file`, or a value
  option it does not know (its value is then read as an operand). A relative `ln -s` target is read as
  the link resolves it, from the link's folder (the `-t` folder, or the last
  operand as a folder and as a link name's parent, since the text does not
  say which), and also from the working folder (`--relative`). The list rests on the measurement in
  Limits (2026-12-16, Claude Code 2.1.347, bypass mode) and is measured again
  when that version changes. It wrongly refuses `rm .env; echo rc=$?`,
  `grep -q KEY .env`, `rg -q KEY .env`, `source .env && npm run dev`,
  `ln -s ../.env .env`, any `tar` naming `.env`, and the like. It is not a
  file-access boundary: a recursive search over a folder (`grep -r KEY .`),
  a name built at run time, a glob, a path an interpreter builds, a reader
  not on the list, a Codex participant, a `Monitor` command of a native task
  (its hook is registered for `Bash` alone; in a classic session `Monitor` is
  checked like `Bash`), hooks and MCP servers pass it; it leans on Claude Code's own
  check for every other plain command, so a later Claude Code version that
  analyses less reopens a gap until it is measured again. The refusal of a
  shape it cannot read ends, for a participant with an edit tool, with the way
  for a command that only writes the name into a text: write that file with the
  edit tool. What is refused is the same for every role.

**What a refused worker sees.** The file tool: "File is in a directory that is
denied by your permission settings."; a checked shell command: "Permission to
use Bash with command … has been denied."; a withheld variable is empty, with
no message. The general rules ("Private files and variables") say so once and
tell the worker to ask the user for what it needs.

**Limits** (Option A's, stated to the user):
- The rules stop Claude Code's file tools (refused in every measured run) and
  the shell commands Claude Code can analyse: plain words, pipes, `;` and `&&`
  lists, plain `$NAME` variables, redirects, quotes, `~`, globs and a
  `( … )` subshell (measured with Claude Code 2.1.347 in bypass mode). A
  command that holds anywhere a special parameter (`$?`, `$$`, `$!`, `$#`,
  `$1`), a `${…}` expansion, a `$(…)` or backtick substitution, a nested
  shell (`bash -c`, `eval`), a brace group or a loop read the file in the same
  measurement — `cat .env; echo rc=$?` among them; why is not established.
  The private-path check above refuses those shapes when they name a private
  path. A script or interpreter that opens the file itself, `grep -r` over a
  folder (measured: it read the private files) and hooks and MCP servers are
  not stopped either; C2b's OS boundary is for those.
- Plain commands Claude Code's own rule lets through (measured with Claude
  Code 2.1.347 in bypass mode, a synthetic `.env`): `grep = .env` printed the
  file; `dd if=.env of=x` made a copy under a name no rule covers; `tar cf
  x.tar .env` then `tar xOf x.tar` printed it; `source .env` ran (it loads
  the file into that command's shell); `ln -s .env x` made the link (reading
  through it was refused). `cp` and `mv` with the file as the source,
  `base64`, `sort`, `awk` and `sed` were refused. A second run the same way
  (2026-12-16): `xxd .env` and `less .env` printed the file, and so did
  `egrep`, `fgrep` and `rg` with the file as argument; `cut`, `nl`, `od`,
  `strings`, `diff` and `cmp -l` were refused. The private-path check refuses
  the first group of each run (`READERS`). Claude Code's own `Grep` tool was not offered in that run
  ("No such tool available"). In a classic Claude participant of the
  installed build, under its read rules (Claude Code 2.1.347, the same date;
  one canary, one session, the Driver's measurement), `Grep` with the
  `.env` as its path was refused, `Grep` over the folder with a pattern the
  canary matches found no files, and `Glob` `.env*` found none; the same tool
  does search a hidden file no rule covers.
- A Codex participant has no `Read(…)` rules, so its shell reads a private
  file with a plain `cat`, as before C2a; the private-path check and its
  readers do not run for it (they are defined by what Claude Code analyses),
  until the OS sandbox (C2b).
- The `SessionStart` step is measured for Bash commands; background tasks and
  `Monitor` are not measured. `BASH_ENV` was not exercised (the shell was zsh).
  A variable a command or a child shell creates is not touched. Windows hook
  execution is unverified.
- Codex applies explicit `shell_environment_policy` `set` values after its
  exclusions: the claim is for inherited variables only.
- Programs that read their own login files (`gh`, `git`, `ssh`) work as
  before; the Keychain and the SSH agent are untouched.
- The known-value finder knows only what the run was given and the root
  environment files of the repository: not a `.zshenv` export, nor a file the
  command reads from elsewhere. A value shorter than 8 bytes, transformed
  (base64, hex) or split across writes passes. It is a backstop on
  `action_gate`'s existing output, not a protected route for commands that
  need credentials (a typed-result contract is a separate decision).

## The OS boundary (C2b)

Claude Code's own sandbox (Seatbelt on macOS, bubblewrap on Linux) for the
shell commands of a project that turns it on (`sandbox: on`, the policy key
above; off by default, and turning it on for a project is the user's word).
It stops what C2a's rules cannot: a script or interpreter that opens a file
itself, a command Claude Code cannot analyse, a background command. Codex
participants, the Codex worker and review on call are not covered.

**The block** (`src/policy/sandbox_settings.rs::sandbox_block`): sandbox on,
`failIfUnavailable` (no sandbox, no start), `allowUnsandboxedCommands: false`
(no retry outside it), loopback binding, writes to the Cargo and npm caches;
`denyWrite` of the git trust anchors (`git_places`, asked of git with no
inherited `GIT_*` variable: the hooks wherever `core.hooksPath` puts them, the
common `config`, each `config.worktree`, a linked worktree's `.git` file), the
working folder's Claude Code settings and `.mcp.json`, and everything of
bot-hq's data folder beside the path down to the working folder
(`deny_beside`); `denyRead` of C2a's file patterns in the forms Linux accepts;
a `deny` entry for each private variable name present at spawn. A role's or
model row's own `sandbox` keeps only what narrows it (`merge_into`; its
`allowedDomains` is dropped). The file
tools run outside the sandbox, so `Edit(…)` deny rules keep them off the same
places and off the account's `settings.json` (`edit_deny_rules`).

**The network** (the slice "make the sandbox usable"). With a non-empty
`sandbox_network`, the block's `network` carries `allowedDomains` = the list
and `strictAllowlist: true`, so a host outside it is refused instead of
prompted; with no list the network block is as before (`allowLocalBinding`
only — measured December 19: no host resolves in bypass mode). Under a strict
allowlist Claude Code adds every honoured layer's `allowedDomains` and
`WebFetch(domain:…)` allow rules (its settings reference), so bot-hq never
lets one widen the list: another layer's grant the list does not cover
(`grant_covered`: an exact entry, or a `*.domain` it lies under, on the same
port or every port) refuses the start (`network_report`), a repository's own
grants counted too; a role's or model row's own uncovered `WebFetch(domain:…)`
rule is taken out of its `--settings` (`drop_wider_fetch_grants`). Each
classic spawn posts one row naming what its commands can reach
(`NetworkReport::notice`; with no list, the other layers' grants and the
remote's host are named); a native run logs it. Hosts a worker commonly
needs: `github.com` (git over HTTPS), `api.github.com` (`gh`),
`index.crates.io` and `static.crates.io` (cargo), `registry.npmjs.org` (npm).
Inside the sandbox DNS is closed: a command reaches a host only through the
runtime's authenticated proxy on loopback, which it finds in its
environment (`http_proxy` and the like as `http://<user>:<password>@localhost:<port>`,
`CLOUDSDK_PROXY_*`). C2a's env-file line keeps those variables
(`boundary::private_env_names_in_command`, #235) only for a participant bot-hq
started in the sandbox — its scrub step is built with `--sandboxed`
(`boundary::env_scrub_group`, where the spawn's or the run's settings are
built; no other hook is rewritten), and every other step scrubs as before,
whatever its environment holds — and only when `SANDBOX_RUNTIME`
is set, the runtime's `CLOUDSDK_PROXY_USERNAME`, `_PASSWORD`, `_PORT` and a
loopback `_ADDRESS` are all there, the name is one the runtime writes, and
the value is a bare loopback proxy URL with that user and password (and, for
`http`/`https`, that port); without the runtime nothing changes, and the
spawn's own stripping is unchanged. Stored
records redact the URL and an assignment of the password; the password
printed bare, with neither shape, is not redacted (the runtime's
per-command ticket to its loopback proxy).

**`gh`.** The user's `gh` configuration stays denied whole (C2a); an
unreadable `hosts.yml` would stop `gh` before it starts. A sandboxed
participant's settings `env` sets `GH_CONFIG_DIR` to `<data>/.local/sandbox-gh`
(`gh_config_dir`: made before the spawn, mode 700, write-denied, refused when
it is not a plain empty folder) and `GH_NO_UPDATE_NOTIFIER=1`, written before
any step that can fail so the permissions fallback keeps them. `gh` then
starts signed out; credential variables are withheld (C2a), so a sign-in is
the user's to give.

**Temporary files.** Claude Code sets `$TMPDIR` to a folder the sandbox lets
it write. macOS's `mktemp` with no template (`mktemp`, `-t`, `-d`) uses the
per-user temporary folder (`confstr(_CS_DARWIN_USER_TEMP_DIR)`, before
`$TMPDIR`), which stays closed: it holds other sessions' pasted files. The
general rules tell participants to write `mktemp "$TMPDIR/name.XXXXXX"`;
Python's `tempfile` and Node's `os.tmpdir()` follow `$TMPDIR` already.

**What refuses a start.** Windows; no working folder; a checkout whose git
places cannot be established; another Claude Code settings layer (managed,
account, project, local, and for a native run its checkout's) that widens the
sandbox (`excludedCommands`, `allowRead`, `allowWrite`, …) or cannot be read
(`attest_layers`; only a missing file is absent); with a non-empty
`sandbox_network`, another layer's host grant the list does not cover; a
`gh` folder that is not a plain empty folder; a place to protect that
cannot be looked at. A policy that cannot be read refuses when any tier
involved says `on`, is unreadable or holds another value
(`sandbox_choice::sandbox_decision`); a project that never opted in keeps
starting.

**Classic participants** (`core::session::build_participant_spawn` →
`sandbox_settings::prepare`; `agents::spawn::apply_sandbox`, both postures):
an Err posts "⚠ [bot-hq] … was not started: …" and the participant is not
spawned. Their git hooks run inside the sandbox and cannot read bot-hq's
records: they take the strict path (the probe file, the participant's hook
ticket, the app's signed answers on findings and policy; any failure refuses
— CHANGELOG [Unreleased]).

**Native Claude tasks** (`native::runner::sandbox_for` →
`meeting::external::native_sandbox`): the project's policy is read at its
registered Context Library folder (`PolicyRoots`, the app's
`Storage::cl_path_for_project`). A start is prepared before Claude Code makes
the worktree (`prepare_for_run`, macOS only: the worktree's paths are
predicted, its git dir at `<common>/worktrees/<name>`, and the base commit's
tracked `.claude/settings.json` and `settings.local.json` are attested from
the exact tree). Every wake prepares again on the place the session wakes in
(`wake_place`: the run's list must show the session there, and it must be the
run's own worktree, a plain folder under the checkout). An Err is
`sandbox_refused`; a failed lookup of the registered folder refuses too.
Measured (probe 3, macOS, Claude Code 2.1.347, bypass mode, a foreground
`-w` launch): the native clone's commit hooks work inside the sandbox (a
clean commit passes, a forbidden word in the message or a line is refused),
and when the sandbox makes the policy unreadable they refuse every commit.

**Limits.**
- Hooks, MCP servers, `WebFetch` and the file tools run outside the sandbox
  (Claude Code's documentation). The `Edit` deny rules cover the file tools
  for the protected places only.
- The network: with no `sandbox_network` no host resolved in the measured
  bypass-mode run (December 19); the list is the way to open hosts, and its
  proxy checks host names only (no TLS inspection: domain fronting is
  possible, Claude Code's documentation).
- A push to a local-path remote fails: receive-pack writes into the remote's
  folder, outside the write scope (measured). Not changed.
- A private remote needs credentials, which a sandboxed participant does not
  get (credential variables are withheld, the user's `gh` configuration and
  credential stores are denied).
- Claude Code leaves an untracked `.claude/.cc-writes/` folder in a sandboxed
  participant's working folder (measured); bot-hq neither writes nor removes
  it.
- A native run has no channel: its network notice is logged, not posted.
- The Keychain and the SSH agent are not measured.
- Linux is not tested live. bubblewrap binds only paths that exist, so a
  native task's first start is refused off macOS.
- `deny_beside` lists the data folder's entries as they are at a spawn or a
  wake; one created later is not on the list until the next.
- Measured on macOS in bypass mode only: other permission modes, a `--bg`
  launch and a live native wake are not measured (the Rust tests cover the
  wake's settings).
- `/tmp` itself and the per-user temporary folder are not writable inside
  the sandbox (measured); `$TMPDIR` is (see "Temporary files").
- The native clone's commit hooks read the project's policy at the default
  `projects/<p>` folder, not a registered one: a project whose Context
  Library folder is registered elsewhere is not screened by them (probe 3;
  this predates C2b).
- A worker that runs `git` itself can skip hooks (`--no-verify`,
  `-c core.hooksPath=…`); hooks check cooperative work, they are not a
  boundary.

---

## Tool Gate

A global, user-configured keyword gate over agent **Bash** tool calls,
replacing the per-project `tool_blocklist` role (post-2026-05-29
fabricated-comment incident) with a single list that can also EXECUTE the
command on approval.

**Scope:** only participants granted `edit_files` — the PreToolUse hook is
injected via `--settings` on that posture alone. The read-only posture's
`--settings` carries the two compaction hooks, the zsh-trap lint (below),
the hook of the opened reads and of `gh` (below) and a model's `cli_settings` fragment (0079), never the Tool Gate hook: a role that holds no
`action_gate` could not answer a gate. A
reviewer is held by `--disallowedTools` instead, which is **fail-open** for verbs
a deny-list did not anticipate: `sed -i`, `tee` and `python3 -c` all write files
and none are denied. bot-hq deliberately relies on that for mutation-based
verification (see the project CL's conventions), so treat the denial as covering
the named tools, not as a write boundary. The inline allow-list gate that used to
hold a reviewer more strictly belonged to the native loop and went with it (D9).

**Three reads such a role may run** (`policy/read_only_rules.rs`; the user's
picks of 2026-12-25). `gh api`, `git stash` and `git apply` were refused to it
whole. It may run one GET of a path under `repos/<owner>/<repo>`,
`git stash list` and `git apply --numstat <patch>`; every other form of the
three stays refused, and so does every form the check does not know.
- The call: one GET alone on its line, piped at most into the filters the Tool
  Gate knows (`gh_api_read`), with no field, body, other method, other host or
  header beyond `Accept` and `X-GitHub-Api-Version`. The path (`is_repository_path`):
  no part that speaks of the account, an organisation, notifications, webhooks,
  codespaces, variables or secrets; those words are names below `contents`,
  `commits`, `compare` and `git`, where they are not looked for. `{owner}` and
  `{repo}` stand as gh fills them in, `{branch}` only where a branch is named.
- **What stays readable:** a private file's name is checked in
  `contents/<file>` only. A blob by its id, an archive, a diff or a log can
  carry such a file's text, as `git cat-file` and `git diff` do locally.
- **On Codex** the one hook decides, as for the rest of the list.
- **On Claude Code** a ban cannot name an exception: `--disallowedTools` beats
  any allowance. So the three whole bans are left out (narrower ones, for the
  forms that write, stay) and `policy-check read-only-gate` decides them, on
  Bash and Monitor. It is a hook of its own that FAILS CLOSED: an unreadable
  payload is refused, and `onFailure: "block"` with `|| exit 2` refuses the call
  when the hook stalls, crashes or is missing. Only Claude Code 2.1.295 and later
  knows that key, so the participant's own CLI is asked for its version at the
  start (`spawn::hook_failure_blocks`); an older one, one that does not say and
  Windows keep the three whole bans and get no hook. A managed
  `allowManagedHooksOnly` setting would drop every hook bot-hq passes, this one,
  the Pause guard and the Tool Gate's alike; bot-hq does not look for it.
- **The rest of the list on Claude Code.** Its bans read a command from its
  beginning, so `git -C x push` or `sh -c 'git commit …'` is nothing to them. The
  same hook refuses every form of the list by the matcher the Codex hook uses
  (`read_only_rules::claude_denial`), and with it every other `gh` command that
  is no plain read (below). One thing it lets go on that Codex refuses: a `git
  tag` that only lists (`--contains`, `--points-at`, `-l` and the like), a read
  reviewers use behind `-C`.
- A participant that keeps the whole bans gets this check from its `shell-lint`
  hook (`--read-only`), which lets the call go on when it stalls, as all of that
  hook does.
- A participant that has the reads is told so in one paragraph of its prompt
  (`OPENED_READS_NOTE`); its role's own text is not edited.

- **Config:** one global list at `<data_dir>/config/tool-gate.json` —
  `[{keyword, mode}]`, `mode` ∈ `gate | auto_allow`, edited in Settings
  ("Gated Bash Keywords"). NOT per-project, NOT in `policy.yaml` —
  bot-hq-side, so nothing is written into a working repo.
  Matching (L, feedback #50/#62; `tool_gate::Line::hits`) is case-insensitive: a
  substring of the tool name; the keyword's words against consecutive words of a
  command the line runs (`outward_body::gate_surface` over the K parser; basename
  for the first word, short-flag clusters as letter sets, a trailing `=`/`-` word
  as a prefix); and a substring of the whole line — UNLESS the line is relaxable:
  balanced quotes, no heredoc, no substitution, nothing opaque, every command in
  `GATE_DATA_TOOLS` (grep, echo, cat, jq, ls, ps… — no option that runs, evaluates
  or writes a named file) with only assignments before it, no long option naming an
  action, and no output redirection but `/dev/null` and fd dups. A keyword holding
  shell syntax always keeps the whole-line match. `gate` wins over `auto_allow` on
  conflict.
- **`gh` commands are held without a keyword** (`policy/gh_commands.rs`; the
  user's pick of 2026-12-25) unless the verb is `view`, `list`, `status`,
  `checks` or `diff`, the command is `gh search` (his pick of 2026-12-26), or
  the call is a `gh api` GET, or the line asks for built-in help
  (`standalone_help`). A literal help request may feed one `grep`, `head`,
  `tail`, `wc` or `cut` reading only the pipe under the GET filter rules.
  Option values masquerading as help, wrappers on the lookup, redirections,
  expansions and additional commands stay outside this exception.
  For Bash, `match_keyword` returns before checking any keyword for a
  standalone help lookup (including its filter arguments) or a pure
  `gh api` GET. Other reads still face keyword checks. Listed data reads
  and forced approval requests are handled separately.
  That is a list of reads, not of writes, so a verb
  nobody thought of waits. An `auto_allow` keyword lets a command through only
  when it names it from its beginning in whole words (`gh`, `gh pr`, `gh pr
  comment`); a line with several is held for the first that no keyword names.
  Behind `xargs` or `parallel`, which add words that the line does not show, a
  call is a read only when its noun and reading verb are written out, and no
  `gh api` call is one. A shell reading a pipe keeps its producer across
  newlines, blank lines and comments, including a producer with a heredoc.
  A word naming a shell or outward tool can also be an option value.
  Listed reads, read-only restrictions, keywords, script paths and published
  bodies account for later words too. The wrapper itself still ends before
  the nested program when checking what else could write a body file.
  The reader follows quoted commands, listed jobs and literal standard input
  to `parallel`, and simple literal split strings given to `env`. It inserts
  the split words as arguments of the same invocation, following assignments
  to a nested `env` and keeping redirects
  with their shell. Two expansions are allowed before the reader treats
  another split as opaque. An unresolved split also makes relative files
  on the following command unsafe to resolve in the session folder. When input
  supplies the command and the reader cannot resolve it (including a job
  file), the outward check treats it like an unreadable shell program.
  That includes a fixed shell whose command string contains a job
  replacement. A replacement only in an argument after that string is data.
  `xargs` defaults to echo. A replacement supplying its executable or shell
  text can instead mean an outward command. This classification by itself
  does not add a gate keyword. The reader does not open script files or
  inspect code run inside an interpreter, pager or extension.
- **Pushes past the hook** (`policy/push_check.rs`; same date). The push gate is
  a git hook, and a repository inside the session's folder has none of bot-hq's.
  SSH option values are consumed before the destination. A computed host
  still leaves literal remote arguments available for review.
  A push through SSH cannot rely on a local hook. Under `push_gate: ask`
  the card says it runs on another machine and binds no local commit or
  ref. The SSH client starts from the session folder. A separate notice
  tied to the command in the existing pin map must agree with the card and
  the fresh classification at approval. Local pushes on the same line
  still need their own repository checks.
  Before a local push runs, git is asked which hooks it uses
  (`rev-parse --git-path hooks`, with the push's own `-C`, `--git-dir`, `-c` and
  `GIT_*`). bot-hq's is the managed, executable `pre-push` that names this data
  folder and whose program exists, in whatever project's repository: it asks with
  the policy of the session that pushes. For such a push nothing changes. Any
  other is parked under `push_gate: ask`, whatever the keywords say. Refused and
  never parked: under both settings a push that turns bot-hq's hook off
  (`--no-verify`, another hooks folder or configuration) and, where `force_push`
  is `blocked`, a forced or deleting push that no hook of bot-hq's would see;
  under `ask` one whose folder the shell computes, and one whose folder depends
  on a shell that stands elsewhere than the session's folder, where an approved
  command runs; the same for a line of which another command, or a file that it
  names, would then be looked for there (`line_stays`: only commands that name no
  file and look at no folder stand aside). A push that may run in more than 32 folders
  counts as one whose folder the shell computes. In a nested shell a push has
  what the shells around it are given: their folders and variables. What a shell
  that has ended changed is none of the push's, and a variable that may or may
  not have been set is judged both ways. Only what `&&` alone joins has surely
  happened; the command behind `||` may be skipped, and what follows it runs all
  the same. The repositories of a held line are
  marked on its card and compared right before it runs; a line for which git finds
  no repository gets no card. The hook, `action_gate` and automatic publication ask the same
  function, the last one again right before it runs: what is refused by then is
  withdrawn. The folder is the payload's `cwd`: Claude Code's moves with the
  shell, Codex's is the call's own working folder since 0.166.0 (before, the
  session's). Not seen: a push inside a script file, a function, an alias or an
  interpreter's text, one whose word `push` the shell computes, one that
  `--recurse-submodules` makes, a forced push that a repository's own
  configuration or a `GIT_CONFIG_*` makes, a hooks folder that an earlier command
  of the line moves, and `git send-pack`. A hook written to look like bot-hq's
  passes for it: the marker and the call are read, not what the program it names
  is, and a hook that names a managed `pre-push.bot-hq` beside it counts whether
  it runs it or not.
- **Bash and Monitor** are the tools of Claude Code that run a shell command, by
  the list 2.1.354 gives (`spawn::SHELL_TOOLS`); the hooks of both postures look
  at both. A later tool of that kind is not seen until it is added there. A held
  Monitor call is parked like any other, and approved it runs once as an ordinary
  command within the usual bound: its lines start no turns, and the refusal says so.
- **A check that fails refuses the call.** The Codex hook always did. The Claude
  hook does on Claude Code 2.1.295 and later, not on Windows
  (`spawn::tool_gate_hook`: `onFailure: "block"`, 30 s, `|| exit 2` for a program
  that is missing or crashes); elsewhere a hook that stalls or dies lets the call
  go on. On every version a payload or an invocation it cannot read is refused.
  Two lookups inside it still fail open: a keyword list that cannot be read
  counts as empty, and a policy that cannot be read holds no listed data read.
  The hook reads files and asks the app only to park, so without the app a
  command that nothing holds runs, and a held one is refused and not parked.
  A build whose hook cannot run leaves an editing participant without a shell;
  the ways back need none: the restart tool through `app_control`, and the user.
- **Tripwire:** the PreToolUse hook (`policy-check tool-gate`, injected
  at spawn via `--settings` into every participant whose role holds
  `edit_files` — `src/policy/hooks.rs`
  `run_tool_gate`) blocks a `gate`-matched command with **exit 2** and parks it
  through the authenticated `/hooks/tool-gate` route (with an `action_gate`
  fallback). The Codex hook uses the same route after checking caller posture.
  The Codex hook also leaves breadcrumbs for its 30 s budget
  (`src/policy/hook_phases.rs`, feedback #121): one record per invocation under
  `.local/hook-phases/<session>/<agent>/`, written before the payload is read,
  rewritten at each phase (read-payload, parse-payload, shell-lint,
  start-runtime, fetch-posture, resolve-policy, push-check, review-auto-gate / park-gate,
  decide, handoff-reminder) and removed on exit, so a hook Codex killed leaves
  the phase it was in. When Codex reports a failed run the driver looks for
  records of the same turn (the one identifier both sides carry; Codex's run
  id reaches neither the hook's stdin nor its environment) whose start lies in
  the run's `startedAt`/`durationMs` window, and appends to the FAILED notice
  what it found — never an attribution, since no shared invocation id exists:
  one overlapping record is shown with ownership unconfirmed (the gap after
  Codex's start, each recorded phase's time up to the LAST RECORDED phase, and
  whether a process with its pid still runs, as an observation only — a live
  pid may be another call's hook or a reused number); several are listed and
  the owner is unknown; none is missing evidence (the hook may not have
  started in the window, or wrote nothing, or already cleaned up). Records
  are never deleted by the reader — a live hook removes its own, a leftover is
  swept after 15 minutes. An invocation the hook cannot parse exits 2 (fail
  closed), as the Tool Gate's does, unlike the git hooks' soft exit 0.
  An outward `auto_allow` command also asks the host: unread content queues
  for review and automatic execution, while already-covered content or a
  roster without a reviewer may proceed. The route rechecks policy and the
  enabled caller's edit capability and never executes a command itself.
  Other `auto_allow`/no-match commands exit 0. Exit 2 is the only block form honored under
  `--dangerously-skip-permissions`.
- **Execute-on-approve:** `action_gate(command)`
  (`src/signaling/bridge/action_gate.rs`) re-classifies, surfaces
  Approve/Reject via the existing `request_approval` machinery, and on approve
  runs the command itself in the session's `working_repo_path` (from storage)
  under the AGENT's shell (`tool_gate::gate_shell`: `$SHELL` when POSIX-family,
  else zsh → bash → sh — macOS `/bin/bash` is 3.2 and choked on commands the
  agent had proved under zsh; round 10), returning combined output to the agent
  — an action request, not a permission request. (There are no session push grants: a gate-run `git push` meets the
  pre-push hook like any other push, and under `push_gate=ask` that hook is the
  gate.)
- **Prior review of outward content** (feedback #319). For both approval
  cards and automatic publication, `outward_review_check` can credit an
  earlier read only if at least one inline or file body has 40 or more
  Unicode scalar values after trimming whitespace. Short values such as
  `true` and `done` can occur in unrelated rows. When all bodies are short,
  the reviewer gets the command for a fresh read. Otherwise every trimmed
  body, including a short title or field, must occur in full (literal or
  JSON-escaped) in a row the reviewer read among the latest 500 received.
  Different rows can cover different bodies. Commands without content
  (merge, close, label) keep their separate check for a reviewer turn.
- **Automatic publication after review** (feedback #105, migration 0104):
  `approval_required` defaults true; only a validated outward `auto_allow`
  request inserts false. `reviewed_at` authorizes exactly `body_row_id`.
  Settlement records that proof; the background gate tick claims and runs it,
  rechecking current policy, findings and requester posture. Results use
  `auto_running` / `auto_resolved`, with no manufactured user answer. Body
  revisions revoke proof before changing pins. Concurrent preparations share
  a command lock; a stronger duplicate raises approval and promotes an already
  reviewed queue to a user card. Explicit approval, listed reads, urgent and
  windowed requests cannot acquire automatic authority. A configured down
  reviewer holds the request; the existing user-approved override promotes
  it to a user card. No reviewer in the roster permits direct execution.
- **An approved publish is read back** (`src/signaling/bridge/readback.rs`,
  feedback #57 #60 #97). After an approved single `gh issue|pr
  create|edit|comment` runs:
  - bot-hq takes the object's URL from the publish's stdout (gh prints its other
    lines to stderr);
  - it reads the object with a `gh api --method GET`, built only from checked
    parts of that URL and run through the same gate shell;
  - it compares the result with the bytes the approval's hash check read.

  The result row says the body equals what was approved, DIFFERS (with the first
  differing line), could not be read back, or was not read back and why. A
  pull request also gets the issues GitHub links it to close. An edit is read
  once more before a mismatch is reported.
- **A queued edit is shown against the live body.** The reviewer's message
  carries the diff against the issue's or PR's live body. The hash of the first
  live body that could be read is stored on the gate (0088), also when only a
  revision could read it, and approval refuses the edit if the live body
  changed in between, the same shape as the body-file hash check (0084).
  Since feedback #260 an edit parks on an earlier read only while the live
  text is the one a diff of the same edit was made against that the reviewer
  read (`Storage::edit_diff_rows`). Which text that was is kept per notice, in
  memory (`ReviewReads::diff_shown`) and in the notice's envelope
  (`Envelope.diff_against`, never shown): a revision's notice has its own, one
  without a diff has none, and an approval also refuses an edit whose last
  notice was made against another live text. Otherwise, also when the live text
  cannot be read, it is queued for the reviewer again. After a relaunch an edit
  asked for again is read again, because nothing is known to be read, and one
  that is parked already is checked against the text its notice names. A notice
  an earlier build posted names none: there the hash on the gate decides alone.
  With a notice that cannot be read, the edit is refused.
  Every parked edit stores the live hash where it could be read, so approval
  re-checks a re-issue too.
- **One reading of a body file.** What is judged as read, what a notice shows and
  the hash the card is tied to come from one reading of the file, at a park, at
  the queue and at a revision; the check for secrets before them reads by itself.
  A file that changed since the read is refused at the approval. The queue and a
  revision hold their reading to the test of the check (`held_by_a_file`): with a
  file that is gone by then, is empty or is no text, nothing is queued and a
  queued gate keeps the text it has. Only a regular file is read
  (`read_regular_file`), never a pipe or a device: up to 256 KiB for a review,
  and up to 64 MiB where a card without a reviewer only ties itself to the hash.
  A recognized body file that cannot be read prevents a fresh card even
  when review is skipped. If extraction itself fails, for example because
  the shell or standard input supplies the text, a required review refuses
  the line. Where a skipped review permits a card, the card warns why
  approval binds no publication text for the whole line. That includes
  any file beside the unknown part. The command itself remains fixed. An automatic
  publish (`auto_allow`) has no approval: it keeps the checks it had, which are
  weaker than a card's for a file or a live text that changes after the read.

The global list defaults EMPTY (no gating until configured in Settings).

**A project's listed data reads** (group K, `src/policy/data_reads.rs`). A
project's `policy.yaml` may list `production_reads` and `staging_reads`.
`data_reads::match_command` matches an entry where a command RUNS
(`signaling::commands_run`, which sees through quotes, wrappers, `sh -c` and
`$(…)`):
- the entry's first word is the tool;
- flag words are spelling only;
- middle words are whole words in order;
- the last word may sit anywhere inside a word, including `NAME=` prefixes, so
  a host matches in `--host=`, a URL or `PGHOST=`.

A match parks for the user's approval whatever the keyword list says: the
executor's Tool Gate hook auto-parks it and `action_gate` parks it. It is
reviewed first: `data_read_review` queues it
for the reviewer every time, with no coverage shortcut, under the outward
publish's roster rules (no other reviewer → park directly; reviewer dead → held
unless overridden; reviewer stalled → queued, and the reply says so). The card
names the matched entry and the executor's `approve_after`.

**A stalled reviewer's gate is queued, a dead reviewer's is refused**
(feedback #173; `reviewer_dead`, `stalled_reviewer_note` in
`bridge/action_gate.rs`). "Stalled" means no sign for a while, which a long
turn of thinking also gives. The gate waits for the read like any other; only
the user's override parks it without one. The commit check and the close card
still treat both alike. A successful, uninterrupted completion clears the
current turn’s stall before review settlement and handoff. The watchdog
samples silence under the same health lock so it cannot restore an obsolete
stall. A dead or retrying runtime keeps its own status.

**`approve_after` that names a reviewer of the session sends the gate through
that reviewer first** (feedback #162; `after_whom`, `ReviewIntent::Named`).
The name is resolved once, from the request's own line, and kept in the envelope
of the gate's notice (`Envelope.named_reader`, host data that no agent is shown;
`Storage::reader_a_gate_names`). **Of several named, the first in the roster's
order reads.** Who issues the command again does not matter, also when it is
that reviewer. Coverage, the checks for a reviewer that is down, settlement, a
showing again, a revision, a relaunch and a changed roster all ask for that
reviewer (`reader`); one that has left is replaced by the first reviewer of the
roster, who has to read it. The card says who read it. While a gate is queued, the
checks ask for the reviewer of the one who asked for it, whoever issues the command
again: another reviewer that is dead holds nothing. An approved override for a
reviewer that is down leaves a gate that names a healthy one queued; a gate
without a name is released as before.
Naming another participant cannot: while a card waits for the user nobody in
the session gets a turn, so the reply to the asker says how to have that
participant act first.

The reviewer has its own path, `read_gate` (tray `ef8fe5de`). It takes ONE
command that runs a listed entry, piped at most into head, tail, jq, grep,
wc or cut. Bare names and, on Unix, exact `/bin/<tool>` and `/usr/bin/<tool>`
paths qualify; a plain `command <filter>` prefix also qualifies (no options).
Host-run `read_gate` refuses rg before parking and points to grep;
the host need not have the agent runtime's bundled ripgrep.
The agent-shell plain `gh api` GET exemption additionally allows bare
`rg --no-config` with supported search/output flags. The flag must come first;
unknown options and program launchers (`--pre`, `--hostname-bin`, compressed
search) remain outside that exemption. The leading gh and all filters use the
same bare/system-path rule, never arbitrary executable paths. Every filter's
arguments are parsed against a stdin-only grammar
(`outward_body::validate_read_filter`, feedback #128): a file operand
(`grep . /path/prod.env`), a file-loading option (`grep -f`, `jq --rawfile`,
`wc --files0-from`, `rg -f`) or a form that leaves the pipe (`grep -r`,
`tail -F`) is refused by name, so neither the GET exemption nor a listed read
can become a read of some other file; unknown options fail closed. The
expressions come first whatever their text (`grep -- -` searches for a dash),
`-` is the pipe only in a file position, `jq --args` makes values of the
words after it only, the coreutils filters take a long option's value
attached only (`--context=3`: BSD grep's `--context[=num]` would otherwise
read the next word as a FILE), and a jq program carrying an `import`/`include`
directive (a module load from the search path or its own `{search: …}`
metadata, no option needed) is refused — field names, variables, object keys,
strings and comments spelled the same are not.
It refuses `;`, `&&`, redirection, `$(…)`, unquoted glob/brace expansion, other wrappers
(`outward_body::single_read_command`) and write verbs (`write_word`), because
one list both gates the executor and limits the reviewer. Both the verb and
SQL checks continue past arguments containing only punctuation and spaces.
It also refuses a
database client (`database_client`: `psql`, `mysql`, `sqlite3`…, whose own
command language can write where `write_word` cannot see; SQL goes through
`prod_read`) and takes a `bq query` only as one plain SELECT or WITH, with no
`;`, comment or result-storing flag (EYES `a2c4c8df`). A reviewer's read
parks straight for the user, its card reading "Reviewer's command (slug)"; an
executor's goes through review first. The read-only posture's `shell-lint`
hook refuses a listed read and points at `read_gate`.

**`prod_read`** (`bridge/prod_read.rs`, tray `afef06f0`) runs read-only SQL on the
project's production Postgres (`policy.yaml` `prod_read:`). `check_sql` admits only
SELECT, WITH, EXPLAIN, SHOW, TABLE and VALUES statements, plus whole-line `\d…`/`\x`.
It scans the SQL the way PostgreSQL and psql do (`$` inside names, dollar-quotes,
comments) and refuses wherever the two could disagree about where a string or comment
ends — a nested `/*`, an `E'…'` or `U&'…'` string, a backslash, a `$` that opens no
dollar-quote, a carriage return — or anything unterminated (EYES `1e62db22`: a
disagreement hides a statement). The command runs `psql -1 -q -f -`, and bot-hq's own
first statements make the transaction read-only, set its timeout and run one query,
after which PostgreSQL refuses to make it read-write; `PGOPTIONS` repeats the settings.
A direct call to a known function acting outside the transaction (`OUTSIDE_EFFECTS`:
`dblink`, `pg_terminate_backend`, `set_config`, `lo_`…) is refused too; a function the
database defines can still reach them (a `SECURITY DEFINER` one with its owner's rights),
which neither the transaction nor the login's role prevents. The transaction is the
guard; a dedicated read-only role is the stronger boundary and the user's choice. The card
shows the SQL. The gate row is marked
`exec_kind = prod_read` (0089) by the handler alone, and only then does approval
read the password from the configured file (parsed, never sourced) and pass
`PGPASSWORD` in psql's environment. It is routed like a listed read: reviewed first
from the executor, straight to the user from the reviewer. A data read's result row keeps the first 48 KB and the last
8 KB of its output. A SQL card carries the block's fingerprint (`-- bot-hq prod_read
config <16 hex>`, the command's first heredoc line); approval refuses before the
password is read when the effective block differs from the one it was parked under.
A `database` that psql would expand as a connection string (`=` or a `postgres(ql)://`
URI, which can carry a password and override host and login) is refused at the call
and at approval (`ProdReadConfig::connection_problem`), and a block naming its own
`psql` says on the card which executable receives the password.

**`prod_read_configure`** (`bridge/prod_read_configure.rs`, Stage B, card `40103b52`)
is the setup path for that block. An agent proposes values only (a key named like a
secret, a value the secret scan would redact, a leftover `<…>` placeholder or a
second password source refuses), and the WHOLE resulting block, inherited values
included, is checked again (a connection-string `database` refuses, no refusal
repeats a value); the password file or env file must be absolute, readable and
outside the library and every git worktree of the project's and the session's
repositories — listed with `git worktree list --porcelain -z`, and any lookup that
fails refuses rather than skipping a root — and `password_var` is checked for
presence only. The card shows the whole block, its diff against the current one
(the old side re-rendered from the values bot-hq reads, so a hand-written
`password:` key or a comment in the old lines never reaches the card) and the guard
sentence. A file that already holds a recognizable credential (a key named like a
password or token, a URI with `user:password@`, a connection-string `database`, or
text the secret scan recognizes — found line by line and in the parsed document, so
a flow mapping counts) is refused at the proposal and again at approval, named by
line or kind and never by key or value (a proposed value carrying an address with a
password is refused the same way), because the library's write versions the file's
current text first (`baseline_credential`);
its command is inert shell (`: prod_read_configure <project> <path> <baseline> <<'…'`)
carrying the target file's sha256 at park. The row is typed `prod_read_configure`
at its INSERT (`action_gate::typed_park`, a task-local, so an overlapping generic
park never inherits it), and approval writes only for that type and only on the
user's own Approve — a reviewed auto-run or an untyped lookalike is refused. The
write runs under `policy::POLICY_WRITE_LOCK` (also taken by the settings forms,
the controller's `set_policy`/`set_tool_gate` and the spawn seed): the file must
still hash to the baseline, the block is rebuilt and must equal the card's, the
splice (`policy::prod_read_setup::block_lines`) must leave every other key equal,
and the text goes through `cl_write_file_if_unchanged_at` (atomic, versioned,
rescanned, pinned to the project folder the approval checked). The file is read
back: if an edit outside the lock already replaced it, the reply says SUPERSEDED and
no session moves. Otherwise every open session of the project whose snapshot's block
equals the previous effective block (taken from the checked text, else the general
policy) is moved to exactly the approved block, and the policy audit records the
bytes this approval wrote (`audit::record_policy_write_body`); a session with its own
block is left and named in the reply.

**The zsh `"$var:x"` trap is refused before any of this** (feedback #96,
`src/policy/shell_lint.rs`). Under zsh, `$name:` followed by a modifier letter
applies the modifier: `"$R:app/x"` is the absolute path of `$R` followed by
`pp/x`, and an error discarded with `2>/dev/null` leaves empty output that reads
as "nothing found". The lint scans the command (quoting, `$(…)`, backticks,
`${…}`, heredocs; anything it cannot follow passes) and, only when the shell is
zsh, refuses it with the braced form, `"${R}:app/x"`, which every shell reads
literally. The refusal opens "Not a Tool Gate stop": rewriting IS the fix. It
runs in four places:
- the Tool Gate hook, first, before the keyword match and the auto-park;
- `policy-check shell-lint`, the read-only posture's Bash hook. It
  never looks at the keywords, and on a pass exits 0 printing
  nothing, so the permission layer that enforces a reviewer's deny list still
  decides;
- `action_gate`, before it parks or runs, under `gate_shell`.

**Review authority (0104, hook/MCP activation in progress).**
`session_tray.approval_required` defaults true for existing and new user gates.
An automatic publish opts out at insertion, and `reviewed_at` is bound to its
current body row; a revision clears it and a stronger request can require user
approval, never remove that requirement. Automatic execution has a separate
atomic claim checking that proof, body identity, session openness and explicit
approval metadata. Its `auto_running` / `auto_resolved` states retain NULL user
answer fields. Reviewer settlement records that proof and returns without
executing commands. The background gate tick owns execution, through the same
body/script-pin and read-back checks as a user gate, so a slow publication never
blocks the reviewer pump's completion or the turn ring.
The background gate tick recovers reviewed unclaimed work after restart; a
claimed interrupted run is reported, never repeated. Current policy restrictions
or revoked requester capabilities promote the exact reviewed body to user
approval. The automatic claim atomically checks live requester capabilities and
open veto/revision findings too. Pause/cancellation holds new automatic work.
Results are system-origin rows; the gate ledger and chat chips distinguish
automatic authorization from a user answer. The hook and MCP entry points still
use their existing behavior until the remaining activation slice lands.

**A waiting card says that its script is gone or has changed** (feedback #180).
The 10-second tick compares the pinned scripts of waiting cards
(`tell_cards_of_broken_pins`), adds one sentence to the card and one row to the
session, once per card. An Approve is refused either way. Only a regular file of
at most 256 MiB is pinned (`script_hash`): a device, a pipe or a larger file in a
script's place is not read, and the card names it as not pinned.
Script selection uses the shell option reader that also locates inline
commands. The interpreter tables distinguish separate option values,
preloads, inline programs and standard input. The reader follows input
redirects after parenthesized groups and brace groups to their possible
consumers. A redirect identifies a file even without a slash or extension.
The pin check follows an interpreter through stacked launchers and wrappers.
Once the interpreter selects a script, later words are arguments to that
script. Shell substitutions and redirects still belong to the invoking shell.
The ordinary outward-command scan keeps its conservative reading.
The reader does not interpret script contents or attempt to resolve
every runtime option, module search path or shell file descriptor.

**A command that reached its time limit gives what it had printed** (feedback
#161; `command_run::Stopped`, `tool_gate::timed_out`): both streams, without an
unfinished last line, whose length is named. On Windows what it had printed is
not known.

**A run window lets the user approve any time while the command waits for its
slot** (feedback #66a, the user's pick). `action_gate`'s `run_not_after`
(required; RFC3339, at most `RUN_WINDOW_MAX_AHEAD_SECS` = 24 h ahead) and
`run_not_before` (`validate_run_window`) park the command whatever the keyword
list says; `card_extra` puts the window on the card and `record_run_window`
writes it to the row (`session_tray.run_not_before` / `run_not_after`, 0098)
once the park produced a fresh gate. At approval `maybe_run_gated` reads the
window: closed → `refuse_approved_run` ("the run window closed at …"); not yet
open → the approval row carries only the promise ("Scheduled: … runs it then"),
a `⏱` notice is posted, and the row stays answered with no result and no
refusal — `is_scheduled` (`bridge/tray.rs`), the one predicate the tray view's
`scheduled` flag, the Cancel and `gate_status` ("approved, SCHEDULED") share.
The window bounds the START of the run: a run that started inside it may finish
after its end, and the card says so (#170).
For example, if a script checks a build and then deploys, check UTC again immediately before deploying and skip that step if its deadline has passed.
`spawn_scheduled_gate_runner` (started by `main.rs` after storage is wired)
calls `start_due_gate_lines` (`bridge/gate_lines.rs`) every
`SCHEDULED_GATE_TICK` (10 s): `due_scheduled_gates` reads the approved windowed
rows whose start has come, and each working folder with one gets a line, a task
of its own that runs them one after another (feedback #252). Folders do not
wait for each other, and the tick, which also retries the watch wakes, waits
for no gate: the reviewed automatic publications and the condition watches run
in passes of their own as well (`spawn_one_pass`). Two sessions with one folder
share its line; sessions with a worktree each have a line each. A gate that can still
be behind another as its window opens says so on the strip, in `gate_status`
and in the approval's answer (`gate_waits_behind`), and its result row names
the one it waited for; its own window stays the limit. The line reads the due
rows again before each run, so a cancelled one is not run, and holds the
restart barrier's lease until the result is stored. A gate approved inside its
window runs at once, in no line. Each runs through the same `maybe_run_gated` (`deferred`, so the start is not
re-checked while the end is), its output lands as a `[system]` row linked by
`set_tray_run_result`, and `ChoiceResolved` refreshes the UI (as
`ChoiceEnd::Unanswered`, which the journal skips: a run's start and end are no
answers). A persisted,
linked result or refusal then queues a non-preempting `Summon` for the
enabled issuer (or its next active successor). Live work, Pause, declared
halts and gates retain control of when that turn runs. Closed sessions,
unrecorded results and duplicate claims produce no wake. `GateRunOutcome`
distinguishes terminal results from unchanged requests; even an expired
window's refusal takes the run claim before posting. No in-memory timer,
so a relaunch re-arms nothing. **Every run is claimed first** (EYES
2577e626; `session_tray.run_started_at`, 0100): `claim_gate_run` is one
atomic `UPDATE … WHERE run_started_at IS NULL` that both paths take before
executing — a gate approved inside its window runs at once, and while it runs
the row would otherwise look due to the scheduler; the claimed row is excluded
from `due_scheduled_gates`, `is_scheduled` is false for it, and a second claim
runs nothing ("NOT RUN AGAIN"). At boot `report_interrupted_gate_runs` turns a
claimed row with no result and no refusal — a run the previous process was
cut off in — into a refusal and a `⛔` row in its session; it is never re-run,
because whether the command did its work is unknown. `cancel_scheduled_gate`
(the tauri command behind the Cancel on the `ScheduledRuns` strip) records a
`run_refusal` the scheduler skips, with an audit record and a `⛔` row. A CLOSE
cancels the session's scheduled gates the same way (EYES 2f046a6f) — nobody
would be left to read the output — and the close recap names them on the card
first, so the user approves the close knowing what it stops.

**An URGENT gate reaches the user instead of waiting to be noticed** (feedback
#52; the user's pick was the desktop tier — no phone push). `action_gate`'s
`urgent_reason` (one line, at most 200 characters; `validate_urgent_reason`)
parks the command whatever the keyword list says, exactly like
`require_approval`, and `record_urgency` writes it to the row
(`session_tray.urgent_reason`, 0097) once the park has produced a fresh gate
(an identical re-issue returns the existing gate, whose urgency stands). A gate
that is PENDING fires `SignalingEvent::GateUrgent` → `session:gate_urgent`
(session, gate, agent, reason, command) and posts the `🚨 Gate … is URGENT`
channel row — the audit of who marked it and why; a QUEUED outward publish keeps
the mark and `promote_queued_row` fires the event when the reviewer's read makes
it the user's to answer. The frontend (`useOsNotifications`) sends that one
toast at once, focused or not, outside the burst queue and its cooldown, and
repeats it every `URGENT_RENOTIFY_MS` (10 min) until `session:choice_resolved`
names the gate — at most `URGENT_RENOTIFY_MAX` (6) repeats; at mount it reads
the pending tray once, so a relaunch with an urgent gate still parked notifies
again. The Settings Off toggle still silences it. The session tile turns red
(`NeedsYou.urgent`, "URGENT approval"), the card leads with `🚨 URGENT APPROVAL`
and the reason, and `gate_status` / `gate_history` carry the mark.

**A card can be the user's alone** (0121, #151). `action_gate`,
`ask_user_choice` and `request_approval` take `user_only_reason`, one line of at
most 200 characters (`validate_user_only_reason`). The reason travels in the
parking request's future (`user_only_park`, a task-local like a typed gate's
kind) and is written by the row's INSERT, so no controller meets the card
without it. A marked `action_gate` parks like `require_approval`, whatever the
list says, after the reviewer's read; its notice tells the reviewer of the mark.
An identical gate that is open takes the mark (`mark_open_card`, which tells the
window through `session:card_noted`), where the first reason stands; a card that
replaces a marked one keeps the mark, with its own reason if it brings one.
Nothing takes the mark off. The way out is the asker's: withdraw the card and ask again without it. A controller's answer is
refused; in both interfaces a marked card is answered, discarded, or
its scheduled run cancelled, by a real press alone (`useOnlyYou`, on
`byHand.ts`), so a `webview_click` or `webview_press_key` does none of it. That
holds for the step that ends the action too: the Confirm of both dialogs
(`CardConfirm`), and Send and Stage of the composer while an answer to a marked
card is staged. The composer judges the button's click and the Enter key, never
the form's `submit` event: WebKit calls that one trusted also after a script's
`click()` or `requestSubmit()`, so a submit that comes by itself is refused
there. A pick on a marked card joins a response that is already queued by the
press that made the pick, or by Stage and Send; until then it is held
(`stores/trayStaging.ts`), and no other pick or remount takes it along. `prod_read`, `prod_read_configure`, a push gate, a close card and
the reviewer-down override take no mark, and the card that asks about a gate
nobody read has none: it approves nothing. What this is not: a guard against a
process that moves the machine's own pointer.

**A forced approval is read by the reviewer first** (feedback #127; the user's
pick on tray `cc6ae784`, 2026-10-26). Three production reads wrapped in Python
scripts reached the user's tray with no reviewer turn in between: the read was
inside script text, which no parser classifies, so the group-K list match and
the outward classifier both said "nothing to review". The agent's own
`require_approval: true` is now that signal — `ReviewIntent::Explicit` rides
from `action_gate_request_from` into `park_gated_command_locked`, which takes
the fresh-read path a listed data read takes (`fresh_review`: a configured
reviewer reads it every time, no coverage shortcut; an outward forced request
still passes the body checks first). The queued row is the ordinary one
(`insert_queued_gate_with_approval`, `approval_required = 1`), its notice is the
`🔐 Approval request queued for review` row (`QueueSubject::Explicit`; a listed
read or a publish keeps its own notice), and settlement, veto, revision, restart
re-arm and roster reconciliation are unchanged. What the user sees is stated on
the card: `promote_queued_row` appends `✅ Review completed by <reviewer> at
<time>` to the prompt (`promote_queued_gate_for_body`'s `review_note`), and a
request that reaches them without a read says `⚠ Review SKIPPED — <why>` (no
other reviewer, a user-approved reviewer-down override, a roster change).
Since feedback #256 a publish says it too, and one that parks because the
reviewer had already read its exact body says so with the time of that read; a
`merge`, `close`, `ready` or the like that parks because the reviewer had a turn
since the last change says that the command itself was not shown to them. A gate
with no read of its own names the newest read an identical earlier gate of the
session had, and whether what it publishes changed since
(`Storage::earlier_read`: on both cards and in `choice`; its own state stays
`unrecorded`). An
urgent forced request fires `GateUrgent` at the queue (`under_review: true` —
the toast reads "URGENT, under review", never "approval") AND at promotion
(`under_review: false`, fresh repeats), so the user is alerted at once while
review still precedes approval; a veto's withdrawal now sends `ChoiceResolved`
so the notification loop stops; review never extends a run window (the run is
refused after `run_not_after` as before). A relaunch re-arms only PENDING
urgent rows (`useOsNotifications`' mount read), so a forced request still queued
at restart is not re-notified until its promotion fires — the queue's own
re-arm summons the reviewer.
An identical re-issue returns the queued or the promoted gate; a forced request
whose identical command is already PENDING without a read (`body_row_id` null —
a keyword gate, a park on prior coverage) is refused with that gate's id and
the way out (let it stand, or withdraw and re-issue) rather than queued twice or
counted as reviewed — unless nobody could read it now (no other reviewer, an
overridden-down reviewer), when the existing gate is returned with the skip
note (EYES `479680fc`). The fresh-read path carries the publish path's
command-keyed veto guard (`open_veto_refusal`, test `44fd3e56`): while a
blocking finding that named a gate with this exact command is open, an
unchanged re-issue — forced or a listed read — is refused with the finding and
gate ids, so no new row can later promote as "nothing blocking"; a rebuttal or
fix reopens it to a fresh read. And every queue notice is rendered BEFORE its
row exists and refused when `body_delivered_whole` says the wire would cut it
(`WIRE_BODY_CLAMP_BYTES`, test `0929fd7e`): settlement only knows that a turn
read the row, so a cut script tail or body — and the reviewer's instructions
after it — would otherwise promote as reviewed; a revision the wire would cut is
not re-posted and the channel says so. The parser boundary stands: bot-hq still
does not read script text, and a forced approval from a roster with no other
reviewer parks unread, labelled.

**What counts as a read** (`src/signaling/bridge/review_reads.rs`; #157, #154).
A participant's cursor moves at the deal, before its model has seen a word, so
it does not say that anybody read a row. The ring notes which rows each turn
received (`note_rows_dealt`, called as the page is handed over: after it has its
place in the input and before anybody can take it, `PageEpoch.handing_over`, so
a turn that ends at once is known), the pump reports how each
turn ended (`reviewer_turn_ended`), and a row was read when a turn that received
it ended by itself and was not a pass. A `peer_ack` is a read; so is a turn that
called `pass_turn` and wrote more than a pass may, because there the text wins
(`core::sequencer::turn_ending`). Settlement, "the reviewer already read this
exact body" and the check for a merge or close all ask this record. A gate whose
body was dealt and not read is shown again, its notice under a new code, and the
reviewer summoned; after two passes, or three turns that were cut off or failed,
it stays queued, a row names the ways on, and the identical command (or
`close_session`) shows it again. A revised text begins with all its showings, and
an ending of the old text that comes late counts nothing for it. The same text
issued again keeps its count while it is still being shown; a gate that had
stopped begins anew.

A turn that met the provider's limit (`TurnEnd::AtLimit`) consumes no showing.
The gate waits for recovery or a new request as described below.

A gate that is shown no more does not rest on that row. bot-hq parks an ordinary
question in the name of the gate's asker, so the journal records
`decision_pending` and a Driver's watch hears it. The card shows one masked line
of the command and nothing of a body. Its id is made of the gate's id and its
body row (`storage::unread_card_id`), so one showing has one card, and a card is
withdrawn once its gate was shown again or waits no more. Neither answer touches
the gate: the first has bot-hq show it again, the second leaves the withdrawal to
the asker. A message the user types or a controller sends after the stop
(`Storage::newest_message_from_outside`), or after the reviewer met its limit,
also shows it again, unless the card was answered with the second. "After" is a
later row of the channel, not a later stamp, so a message in the same
millisecond counts (#277); it is counted from the end of the reviewer's turn,
read before that ending is recorded, so none is missed while the stop is written.
One outside message can show each waiting gate again once (#281). The
gate remembers the triggering message id when its new notice is linked.
An interrupted turn at the limit cannot reuse that message. A sibling gate
can use it, and a later message counts again.
If the asker
then withdraws nothing, the gate stays queued and unshown: an identical request
or a relaunch shows it again. The card's first words say that bot-hq wrote it,
because the row stands under the asker. The idle watchdog counts neither the gate nor its card as a
wait (`has_pending_tray_besides`), and its nudge names the gate.

The record is in memory: after a relaunch, and
after a roster change, nothing is known to be read and a waiting gate is shown
once more. A turn whose ending never comes is found by the background tick
(`show_idle_reviews_again`) at its second sight of an idle reviewer; the
channel's newest row is read before that judgement, so a message that comes
during it is later than the stop.

**A queued gate needs no halt** (#156, #179). The summons of the reviewer waits
under any halt, temporary ones too, and is dealt as soon as the asker's turn
ends without one; the replies, the tool descriptions and the general rules say
so.

**A body is shown exactly** (`src/storage/exact_text.rs`; #247, #212, #176). What
a gate publishes, and a command of several lines, stand in a block in the queued
notice: a head with a random code, the line count, bytes and sha256, then the
text, then an end line with the same code. The row's envelope holds that code,
so the wire form finds the blocks, numbers their lines and puts no `> ` in them;
outside a block the quoting is as before. Where a secret was masked the head
says so and names only the hash of the text as shown: no digest of unmasked text
reaches an agent. The head also names the lines a reader could take for a
message: a tag in brackets, a block's marker, and a line that begins like one of
bot-hq's own rows about a queued or read card (#282; the beginnings stand in one
table, `row_begins`, from which the writers take them). The card repeats that hash, and says when the file changed
after the read; approval checks the real bytes as before (0084).

**A redirection and its file are no words of a command**
(`outward_body::own_words`). Every check reads a command's words, and those in
front of it, without them. Three readers look for a name wherever it stands and
read the files' names too (`RunCommand::args_and_targets`): the Tool Gate's
keywords, a project's listed data reads, and a second look of the rules for a
role that may not edit. A redirection that writes a call's body file is found
wherever it stands on the line (`Walk::written`).

**Where a body file is** (#213, #220). A relative path behind a leading
`cd <absolute path> &&` is read in that folder, a script behind it is pinned
there (`outward_body::leading_folder`; a folder with `..` is not followed).
Behind any other `cd` a relative body file is refused with the way out, for
bot-hq would read a file of the same name in another folder. A `~/` path is known
behind any `cd`, but not on a line that sets `HOME` (`sets_home`): the body file
is refused, the script is not pinned. When `env -C`, `sudo -D` or their
`--chdir` forms change the child's folder, a relative script or publication
file requires an absolute path before parking or running a gate. This check
also follows the script reader through a launcher such as `timeout` or
`xargs` before the wrapper. A script
supplied through a redirect is checked in the folder of the shell that
opens it, before the immediate wrapper starts. An older
card gets the same check before any file comparison. A subsequent command
outside the wrapper keeps its own folder. With `sudo -R` or `--chroot`
even an absolute path can refer to another file, so the gate refuses
the command and asks for it without the wrapper. A folder change hidden inside a
sourced file, function, alias or dynamically assembled command can go unseen.

---

## Session policy

Each session freezes a **policy snapshot** at spawn — the resolved
general → project → session-overlay stack (`push_gate`, `force_push`,
forbidden words, `tool_gate`). The user edits it per-session in the gear
tab (Session Settings); agents cannot write policy. There are no
agent-side commit/push grants — push and force-push are pure per-tier
toggles (`push_gate: auto|ask`, `force_push: blocked|allowed`)
inherited general → project → session.

**Storage** (`src/policy/session_policy.rs`):
- Snapshot written to `<data_dir>/.local/session-policies/<session_id>.yaml`.
  Seeded WRITE-IF-ABSENT at spawn (`core/session.rs`) by resolving the
  blueprint with `session_id=None`, so re-opening a session preserves
  gear-tab edits.
- The git hooks (`pre-push`, `commit-msg`, …) read this snapshot via
  `Policy::resolve_at_root` (threaded `BOT_HQ_SESSION_ID`), so a hook
  subprocess sees the same session-scoped policy the agent runs under.
- Purged on `close_session` (`core/state.rs` → `bridge::cleanup_session_policy`);
  at bot-hq startup (`main.rs`) only the files of sessions that are no longer
  open go — an open session keeps its snapshot across a relaunch, gear-tab
  edits included.

The per-session **Tool Gate** keyword list is part of the same snapshot
(see "Tool Gate" above): `hooks.rs::run_tool_gate` reads the frozen
snapshot first, so editing the global `tool-gate.json` only affects NEW
sessions.

---

## The close card (0081) and the close-out learnings epilogue (rc3 **D15**)

An AGENT's `close_session` requests a current `session_tray` card of kind
`close`. Only answering that card Approve emits `SessionCloseRequest`; an old
answer is history, never permission for a later tool call, even before reopen.
The tool requires storage and serializes the whole read/nudge/recap/insert
sequence per session. `jsonrpc.rs`'s arm parks the card
(`SignalingBridge::park_close_card`: a gate — latches the ring, gate slot,
canonical Approve/Reject, no in-memory oneshot) carrying `close_recap`'s lines
(staleness sweep demoted to one advisory line, open-advisory count, whether a
CL delta was written); `resolve_choice` turns Approve into the ordinary
`SessionCloseRequest` and Reject into a keep-working system row. **With a
reviewer in the session the card is QUEUED first** (feedback #73 (2), the
user's pick): `queue_close_card` inserts a kind-`close` row with status
`queued` (`Storage::insert_queued_close`, no command), posts the recap — card
and detail — as the body row the reviewer must read, and summons the reviewer;
the same `reviewer_turn_ended` that settles a queued publish parks it for the
user once a turn of the reviewer's has read the recap (the promotion carries
the close card's approval context), or withdraws it when a blocking finding
names the gate, and the session keeps working. An advisory naming a close is a
note, not a #69 revise hold (`revises_queued_gate` skips kind `close`; no hold
row). The result is a `CloseQueue`: `NoReviewer` (a solo roster) parks directly,
as before; `ReviewerDown` (the reviewer's cached health stalled/dead with no RPC
inside `REVIEWER_LIVENESS_WINDOW`) parks directly too, and the arm's reply says
the recap was not read. The learnings-delta nudge below stays as the arm's one refusal; the UI
Close button (`tauri_cmd`) and `Capability::CloseSession` are untouched.

The tool returns its readable explanation plus `structuredContent` containing
`status`, `choice_id` and `next_action`. `needs_learnings` is the one retry
before a card exists; `queued` and `pending` require ending the turn, with no
further close call. A retry reads the existing card before generating a recap
or consuming advisory reports, including after a host restart. `closed` means
storage already records closure. Reject names the card and preserves the user's
next instruction. The card persists `close_archive` before review/approval
(0105); its prompt states that intent, and a retry cannot change it. Approval
passes that stored flag to the ordinary close path once, even after restart.
Advisory details never ask for another close request. `user_action` documents
are named in the unpromoted-documents warning like any other custom document:
they archive with the session. The default role already uses
this one-card flow (0082/0105). Migration 0105 also repairs one unchanged,
standalone 0067 close paragraph inside a custom HANDS role, preserving all
surrounding text and other role fields. Edited or duplicated paragraphs stay
untouched.

A session that ends before anyone wrote anything down is D15's gap. The
agent's own `close_session` tool is soft-gated with a write-the-delta nudge
(A3b, `jsonrpc.rs`); the user's Close button reached `AppState::close_session`
directly and killed every subprocess without anyone being asked. The epilogue
closes that: `core/close_learnings.rs::decide` (pure, four arms — `Run`,
`SkipNoWriter`, `SkipBusy`, `SkipAlreadyHandled`) says whether a closing
session gets a learnings turn; `AppState::run_close_epilogue` is the live half —
close the row and release the UI FIRST, broadcast `CLOSE_LEARNINGS_PROMPT` to
the roster as a system-origin row with its full instruction visible in chat
and a short envelope heading (never human-authored text), wait bounded (`CLOSE_EPILOGUE_ARM_TIMEOUT` 15 s to be dealt,
`CLOSE_EPILOGUE_TIMEOUT` 180 s to finish), post one outcome row (`Wrote` /
`Declined` / `TimedOut` / `Failed` — a failed write never looks like a decline),
then tear down. A second close for a session whose epilogue is running
(`ClosePlan::JoinInFlight` — a double-clicked Close, or the epilogue's own agent
closing on the turn it was given) joins rather than tearing it down. Silence is
the documented expected outcome: an empty-handed session writes nothing.
Observed shape: an agent-path close (the agent calling `close_session` mid-turn)
decides `SkipBusy` by construction — the agent is expected to have written its
delta before calling; the epilogue exists for the USER's Close on an idle
session.

## Session worktrees

Repo-backed sessions default to an **isolated git worktree** so two or
more sessions can work the same project in parallel (per-session index,
checkout, and branch — no file races). Opt-out per session in the
New-session dialog, or globally via the `worktree_default` app setting
(Settings → Policy → Session defaults; it lived under the retired Agents
subtab until rc3 D8). The Maintain-CL dispatcher was removed by D15 — start a
session and instruct it.

- **Placement:** `<data_dir>/.local/worktrees/<session-id>/<repo-basename>/`.
  The repo basename stays the final path segment because
  `spawn_session_handle` derives the session's project from
  `working_repo_path.file_name()` — the worktree must map to the same
  project for policy + CL.
- **Row model:** `sessions.working_repo_path` = the WORKTREE (the path
  agents run in — action_gate, hook install, a plugin's diff read, and project
  derivation all read it unchanged); `sessions.base_repo_path` = the repo
  it was carved from (NULL = direct mode). Placement is decided at create
  (`tauri_cmd/sessions.rs::resolve_session_placement`); the worktree is
  materialized lazily at spawn (`core/worktree.rs::ensure_worktree`,
  idempotent across respawns, re-adds after a manual delete via
  `worktree prune`). If ensure fails, the session falls back to the base
  repo and the row is converted to direct mode so row-readers and the
  live handle agree.
- **Branch:** `bothq/<session-id>` from the base repo's HEAD at first
  ensure. Two worktrees can't share one branch, so per-session branches
  are inherent; merging back is the user's flow (push gate unchanged).
- **Hooks:** a linked worktree's `.git` is a FILE and git reads hooks
  from the shared common dir — `install_hooks` resolves the real hooks
  dir via `git rev-parse --git-path hooks` (also honors
  `core.hooksPath`), so the policy backstop covers every worktree of the
  repo. Hook identity stays per-session via `BOT_HQ_SESSION_ID` env at
  fire time.
- **Close:** `close_session` removes the worktree only when clean (plain
  `git worktree remove`, never `--force`); one with changed or untracked
  files is kept whole. That command deletes the files git IGNORES without a
  word, so the close reads them first (`core::worktree_close`): with nothing
  but build output the worktree goes; with any other ignored file its build
  output goes and it is kept with the file; a read that fails, or a lock,
  keeps it whole. Build output is what a tool makes again, told by name
  (`is_build_output`): the folders `node_modules`, `dist`, `.vite`, `.next`,
  `.turbo`, `__pycache__` and `.pytest_cache`; `target` with cargo's
  `CACHEDIR.TAG` (a regular file; no more of it is read than its signature is
  long), `vendor` with Composer's `autoload.php`, `gen` that holds
  only `schemas`; the files `.DS_Store` and `*.tsbuildinfo`. Such a folder
  goes whatever else was put into it.
  The user can say that the other files go too, with the dialogs' second
  button. The dialog lists every one of them as git reports it (a folder that is
  ignored whole is one entry, with the size of all in it), and the request
  carries a digest of that list. A file stands in it with its size, the time of
  its last change and, on Unix, of its inode's; an ignored folder with the same
  of every entry in it. No content is read, and build output is in it by name
  only. With another list at the close nothing is deleted and nothing
  closed, and the dialog shows the new one. A list that changes only while the
  agents stop keeps the worktree whole in a closed session. A controller has
  no dialog: `delete_ignored_files` on `app_control close` deletes unseen. The
  agent's close card has no such choice.
  What could not be read, or not within two seconds, is said to be kept and no
  word deletes it, a controller's neither: the read part goes, the worktree
  stays with the rest. When nothing could be read the second button is not
  there. After the sizes are read, right before anything is deleted, what the
  word names is read a second time and the ignored files are listed once more:
  with a change or a new one among them everything stays, in a session that is
  closed by then. What this can't see: a change in a named file or folder after
  its second read, which includes the time of that last listing; a new file
  after the listing; anything while the deletion runs; and on Windows a file put
  back with the same size and its old time. And all of it happens only in the
  session's own worktree: the folder and the session's folder over it are no
  links, it belongs to the same repository, and git's record of it names this
  path (`not_its_own`). Another worktree of the same repository that somebody
  has git put at this very path passes for the session's own. The card, both dialogs, the
  controller's answer (up to 200 names) and a row in the session's chat name
  what stays and what goes, by name and size only. The session branch always
  survives.

---

## Storage (sqlite)

Output-pump channel and standalone control-journal appends, context readings and conversation
ID writes retry SQLite BUSY or LOCKED (including extended codes) in place.
They back off from 100 ms to 1 s and stop starting attempts after 60 s. An
already-submitted statement finishes before its caller learns the outcome.
The journal drains broadcasts into a bounded intake queue and writes serially.
Brief and whole `machine_state` show `database.writes_retried` and
`database.writes_lost` since storage opened. Ordinary channel writes such as
Send and host notices keep their single SQLite attempt and count lock failures
too. Each counted loss logs its kind and session at the storage boundary.

Saved-model favorites are UI preferences (migration 0115). Picker lists order
favorites first, then display name; Settings → Models keeps name order so a
heart click does not move its row. A separate preference setter preserves hearts
across ordinary model saves. Delegated administration exposes the flag/setter
while retaining its ID-based inventory cursor. Favorite preferences are excluded
from participant-change selection fingerprints, including pre-upgrade intents.

The repository Cargo configuration leaves SQLite memory management off for
bundled builds, so connections use separate page-cache groups by default.
`machine_state` reports the linked option as `database.sqlite_memory_management`
in both forms. The storage regression checks `PRAGMA compile_options` through
a real classic pool.

Schema at `migrations/0001_init.sql` + subsequent migration files.

**Tables:**
- `project_drivers` (migration 0122) links sessions to projects. A partial
  unique index permits one current Driver per project. A session's primary
  key permits one association per session. Close ends the designation
  atomically while keeping project membership for policy and document reads.
  Rename cascades the project key and deletion removes the associations.
  The project row preserves explicit unregistration across CL discovery.
  Sessions record whether a turn was dealt, with participant output as evidence
  for older conversations. Project document pages use a covering keyset index.
- `messages` (id PK, session_id, participant_id → session_participants,
  origin `participant`|`user`|`system`, kind, content, envelope JSON,
  created_at, plus the legacy `author` mirror — still read by four sites) —
  every row of every session: agent text and tool rows, the user's rows, and
  the host's injections. Indexes on `(session_id, created_at)`,
  `(session_id, id)` and `(participant_id, kind, id)` — the spin-detection
  seek; migration 0066 dropped two unearned ones. Delivered per participant
  through `participant_deliveries`.
- `sessions` (id PK, title, working_repo_path, base_repo_path,
  created_at, closed_at, archived, slot0/slot1_model_at_spawn,
  created_by_plugin, current_turn_participant_id, round_number,
  halt_declared_by/halt_reason/halt_declared_at, staged_message,
  phase_epoch, ipav_phase, roster_revision) —
  per-participant model, effort, ultracode and resume id live on
  `session_participants` (rc3 D10), which also carries **`effort_at_spawn` /
  `ultracode_at_spawn` / `spawn_knobs_recorded`** (0061) — what a participant was
  last confirmed with through runtime observation, because the effective value cannot be recovered
  from the user's `effort`/`ultracode` CHOICE (usually "inherit") and must not be
  re-derived later, which would answer "what it would be spawned with now".
  `spawn_knobs_recorded` distinguishes confirmed values from unknown ones.
  Migration 0116 preserves but unconfirms legacy Claude values that were derived
  from requests rather than readback. **Migration 0060 dropped the nine columns
  that used to shadow them** (`rain_enabled`, `brian/rain_model_id`,
  `brian/rain_claude_session_id`, `brian/rain_effort`,
  `brian/rain_ultracode`) — every one had no reader and no writer — and renamed
  the two that remain to the turn slots they always indexed. "Does this session
  run more than one participant?" is now a correlated subquery over
  `session_participants` rather than a cached boolean.
  `base_repo_path` is set for
  worktree-isolated sessions (see "Session worktrees"). There is NO
  `project` column — the project is derived at spawn from
  `working_repo_path.file_name()`. The CURRENT phase is persisted in
  **`ipav_phase`** (0063; see "IPAV state") beside **`phase_epoch`** (0062), a
  monotonic counter bumped on every transition, which is what stops a stale
  phase vote matching again after the phase runs backward and returns.
  `halt_*` (0054) + `halt_wake_at` (0069, a TEMPORARY halt's wake instant) is
  the single halt slot, `halt_held_for` (0119) the hold of a `hold_for` halt; `staged_message` (0058) the
  durable half of the Stage toggle; `current_turn_participant_id` and
  `round_number` (0044) are written by the ring — cleared on close since
  round 7; the restart tool's quiet check reads the turn record (`held_turns`)
  and a boot clears it for a session with a stored Pause (0120).
- `session_pauses` (0120, #199; session_id PK → sessions, paused_at,
  paused_by `user`|`controller`, controller_session, controller_slug, state,
  state_at, turn_participant_id, carried) — a classic session's Pause, kept
  across a relaunch: written at the Pause, deleted on release and close;
  `carried` once a boot found it (see "A Pause that holds").
- `roles` (id PK, slug, name, description_prompt, capabilities, participation
  mode, default model, colour, …) — the user's roles, edited in Settings →
  Roles; the seeded HANDS/EYES prose lives here as user data.
- `session_participants` (id PK, session_id, slug, display_name, role_id,
  model_id, capabilities snapshot, participation_mode, turn_position,
  done_vote, effort, ultracode, claude_session_id, enabled, joined_at,
  color, label, effort_at_spawn, ultracode_at_spawn, spawn_knobs_recorded)
  — the roster; capabilities are the invite-time snapshot the runtime
  enforces.
- `session_participant_changes` (0107) records add,
  remove and model-switch intent, authenticated host-supplied origin,
  expected roster revision, a fingerprint of selected role/model settings,
  status/timestamps/error and a write-once recovery checkpoint. One pending
  or applying request per session; exact retries return the same record.
  Acceptance and claim validate inside immediate transactions and do not
  mutate the roster. A claim rechecks selections and revision; cancellation
  wins only before claim. Role/model settings are hashed, so credentials and
  full role prose are not copied into this ledger. Triggers advance the roster
  revision on membership/selection edits, excluding runtime bookkeeping.
  `prepare_participant_change` revalidates and commits the typed recovery
  checkpoint with the roster change: append a new identity/cursor, disable a
  retained member, or reset only the affected member's model/runtime/account/
  resume metadata. It returns frozen model/role inputs for the runtime;
  credentials and composed prompts are not copied into recovery data.
  A late invite's initial cursor is the session's current maximum message ID,
  captured in that transaction; no old-row delivery or gate-result receipt is
  manufactured. A switch keeps its delivered cursor. That history frontier is
  stored in the checkpoint and passed to candidate construction; publication
  refuses a cursor that moved meanwhile. Restoration never rewinds real delivery.
  Failure restores owned fields atomically; a failed addition remains disabled
  history. Current votes are retracted, never resurrected on rollback.
  Close and reopen settle unfinished operations in their own transactions;
  a newer external edit is preserved and recorded as a failed change rather
  than blocking closure. Database errors are not acknowledged as recovery.
  cold-start recovery rolls back applying work instead of replaying it.
  The host can reserve the turn ring before claim: it waits for the current
  completion, halt wind-down, boot and the shared atomic-tool flag; preserves
  queued steering and Pause; installs input and epoch together without a deal;
  and releases once. A cancelled waiter resumes normally; loss of an acknowledged
  owner keeps the ring stopped with a recap. Reservations belong to one ring
  instance and preserve the completed member's position when it is removed.
  Each installed `AgentHandle` also owns an incarnation fence shared with its
  pump. Retirement revokes new host writes and drains admitted writes across
  their async waits; late events, teardown and delayed retries cannot mutate
  a replacement's state. Ordinary process kill retains ordinary pump cleanup.
  Token revocation compares the retiring token so delayed cleanup cannot revoke
  a newer registration. Process-origin ring controls retain their incarnation
  through Pause/reservation replay and cached summons; retired controls are
  discarded when consumed, including obsolete stdin joins. Queued process
  interrupts additionally check the installed handle's identity. User mentions
  and already-persisted halt declarations remain session state; the interrupt
  accompanying a pump-origin halt targets only that pump's incarnation.
  This is host-write retirement, not OS-exit proof.
  Spawn preparation can now return an in-memory draft: candidate files and
  observed metadata, with no participant writes, MCP registration, handoff-file
  refresh or channel announcements. It uses supplied frozen model/prompt/
  override inputs. Codex may still prepare its selected hook/catalog files and shared
  trust cache; those are not participant metadata. Ordinary startup retains
  immediate persistence. `publish_participant_spawn` applies the draft's
  metadata and success status atomically only for the same prepared target,
  open session, runtime and post-preparation roster revision. Older checkpoints
  without that revision or history frontier still recover but cannot publish a candidate.
  Every spawn recovers an interrupted applying change before project setup or
  roster selection, including temporary-halt respawns. Recovery conflicts stop
  startup with a recap; pending intent stays pending and is not replayed as work.
  `core::participant_runtime` now owns the host's asynchronous operation:
  reserve, claim, drain watchdog/target writes, revoke the old token, await
  connector shutdown, prepare a frozen draft, bind the new input/epoch, then
  publish metadata and the runtime. Failed setup restores only its target from
  the prior spawn configuration; failed recovery keeps a recap and the ring held.
  Connector lifecycle tasks acknowledge child cleanup before sending their final
  event; supervisors await that receipt even with a full event queue. This does
  not claim Windows process-tree parity or control of escaped daemon processes.
  Per-session lifecycle locks serialize close/restart/start; teardown cancels and
  joins the worker outside the global session map before deleting resources.
  Publication/restoration hold that per-session barrier across database and
  review work; the global map is held only for runtime access/installation.
  The worker's barrier wait is cancellable, so a closer holding it can join the
  worker without deadlock. Request validation likewise stays outside the map.
  Runtime publication and automatic-publication authority share a per-session
  lock. Queued decisions are re-presented to the resulting reviewer, or promoted
  to a user decision when no reviewer remains. Pending user gates survive removal
  of their requester. Activity slots and the weak watchdog roster refresh together.
  Candidate prompt excerpts (phase docs, own handoff, first three/latest six
  authored-user ledger entries including tray choices, and six recent attributed
  text/system-notice channel records) cap encoded bytes at64KB. Where the room
  gives a ledger entry or a channel record less than 512 bytes, fewer are shown:
  the newest channel records, and of the ledger the middle entries go first,
  then the session's first entry (often its task), the newest last; those two
  stay longer than any channel record. Excerpts
  never advance an existing reader cursor. They exclude channel rows
  beyond the captured frontier, so startup-time rows remain normal unread input.
  The allowance reserves provider/tool room, estimates two bytes per token,
  counts the existing prompt and caps at64KB; it is an estimate, not a live
  context-meter reading. Small windows can receive only the coverage notice.
  Each excerpt reports source/shown bytes and truncation, and the prompt states
  which history was omitted. Channel `origin=user` is not proof of human
  authorship: it can also carry host/plugin text or command output.
  Session Settings invokes this worker through typed request/status/cancel commands.
  `set_effort {participant_id,effort,ultracode}` uses the same durable request,
  revision, authority and turn boundary, branching before replacement. It keeps
  the process/conversation/account/grants/cursors and context reading. Claude
  launches with `--effort` and its inherited force-effort env removed; live
  support requires its own `per_turn_effort_active` plus `get_settings.applied`.
  Only effort/Ultracode keys are merged into launch settings, preserving hooks.
  Gateways remain unavailable until verified. Codex reads the next-turn pair
  without interrupting a command. Readback publishes chosen and effective knobs
  atomically; retry and relaunch use confirmed settings.
  A failed sent update restores and reads back the old pair; an unconfirmed
  restore stops the affected runtime and holds the session. Shared process
  status exposes available/current/requested states to the UI and Driver.
  `session:participant_changed.context_reset=false` refreshes effort metadata
  without clearing the context meter; replacement events use true.
  It shows saved role/model choices, last-active and capacity guards, a context-usage
  warning and durable operation status. Publication emits `session:participant_changed`
  before starting the replacement pump; the frontend refreshes the roster and drops
  only that participant's old live context reading. Existing peers' handoff mirrors
  gain a bounded host roster section, within the existing file budget, without
  rewriting their dated source docs or clearing handoff reminders. Omitted records
  are available through `session_history`. Delegated-agent authorization is separate
  work. A connector startup receipt is not proof of a successful model turn.
- `participant_cursors` (participant → last read message id) and
  `participant_deliveries` (participant, message_id, delivered_at,
  withheld_reason) — the ring's per-participant read position and its
  delivery record; the latter is write-only audit in production.
- `phase_votes` (participant, target_phase, artifact_fingerprint,
  phase_epoch; 0062) — the D37 vote rows; cleared on every transition.
- `activity_events` (session, recorded_at, state, slot0/slot1_busy; purged
  at 90 days), `cancel_events` (write-only telemetry), `context_readings`
  (per-turn context-window readings behind the meter, 0051),
  `agent_feedback` (the queue `file_feedback` writes, `read_feedback` pages and
  `resolve_feedback` closes, the last two only in a session on the bot-hq
  project; no window reads it since the Feedback tab was removed, 2026-12).
- `agent_configs` (agent_name PK, provider, model_name, base_url,
  auth_token, `native` — unread, `context_window` — unread). **Seeds nothing,
  and any key is legal.** Until migration 0060 it carried
  `CHECK (agent_name IN ('emma','brian','rain'))` plus rows for those names, so
  it could not hold a key any rc3 roster produces (`hands`, `eyes`, `eyes-2`,
  `advisor`) — the spawn chain's lookup could only ever miss and fall through to
  the built-in default. 0060 rebuilt the table without the CHECK and carried no
  rows over, which makes this tier reachable for the first time since D10; it is
  still the fallback for the `models` registry below (see "Per-participant model
  selection"), and `native`/`context_window` were mirrored here by migration
  0038.
- `models` (id PK, display_name, provider, model_name, base_url, auth_token,
  `native` — unread, `context_window` — unread) — saved-model registry
  the per-session pickers reference by id. `native` (0036) opted the
  model into bot-hq's own agent loop and `context_window` (0037,
  nullable) fed that loop's context meter; rc3 D9 deleted the loop, and
  neither column is read now. Both are still in the table.
- `app_settings` (key PK, value) — key/value app settings
  (`default_model_id`, `worktree_default`, `adherence_nudges`).
- `session_tray` (id PK, choice_id UNIQUE, session_id, agent, kind, prompt,
  options_json, command_text, status, supersedes_id, asked_at,
  answered_at, picked_option) — durable awaiting-input tray
  (choices/approvals/gated commands). Survives app restart. Renamed from
  `session_questions`/`questions` in migration 0010. On a withdrawn row,
  `picked_option` holds a reason, never an answer. Where the exact queued
  reason must stand, `decision_actor_json` holds the dated `withdrawal`.
  A superseded row can carry a tagged `replacement` there. Only an answered
  row has a decider. An approved gate's run
  is linked back (0087): `result_row_id` is the `messages` row that carries
  its output, with `exit_code` and `ran_ms`. `gate_status` reads the output
  from that row — redacted when it was written — instead of from a second
  copy, and resolves the 8-character id quoted in chat inside the caller's
  own session. `user_only_reason` (0121) is one line that says why only the
  user in person may answer the card; NULL for every other card. The INSERT
  writes it, a card that replaces a marked one keeps it, and nothing takes it
  off (`mark_tray_user_only` adds it to an open card).
- `session_documents` (id PK, session_id, slug, body, phase, …) —
  per-session docs: one rewritable doc per IPAV phase (`phase` set), the
  reviewer's co-located `<phase>-eyes` doc, archived versions (`<slug>@<n>`,
  untagged: what a replace or an in-place edit superseded) and custom
  documents (untagged, own tab). `kind` (0099) is `user_action` for one of
  the user's action items, `dismissed_at` when the user marked it done
  (`Storage::set_user_action_done`). A private `settled:<audit id>` kind
  refers to one successful settlement and reads as an ordinary document.
  The MCP tools keep a long doc readable: a
  reply carries at most 48 KB of body (`DOC_REPLY_BUDGET_BYTES`), a doc past
  it is listed by its size and headings, and `session_doc_read` returns one
  section (`heading`), a line range (`lines`) or the matching lines (`grep`; of
  a line over 600 bytes the parts around its matches, marked `cut`).
  Both readers return the newest matches in document order within 8 KiB.
  When earlier matches remain, `left_out` counts them and `next_lines`
  names the range to use with the same grep in place of the heading or range.
  `app_control document` gives the same parts (`doc_part`), cut from the masked
  text and counted as they are written in the reply (40,000 bytes for plain ranges and sections); a line that
  is too long for that is refused with the `offset_bytes` to read it from.
  The agent's `session_doc_search` excludes archived versions in SQL unless
  `include_archives` is true or the query contains `@`. Like the window's
  list, the default search checks names in the unique session and slug
  index before visiting table rows. The plugin command keeps its inclusive
  search and full bodies. The agent receives bodies when it names a `phase` or asks with
  `bodies: true`; otherwise a row shows the doc's first headings and, for a
  `query`, the lines that match (`add_doc_glimpse`), and `bodies: false` lists
  the rows alone. A search without bodies counts as no read, and a replace names the archive it made (`previous_body`, feedback
  #246). Replacements and edits allocate the next number above the highest
  retained suffix under the writer lock. At the cap (50 phase versions or
  10 custom versions) they drop one oldest row and never rename a survivor.
  The meeting notes save now archives the old text in the same transaction.
  Numeric archive names are read-only. The window does not offer them for
  deletion, and the custom delete command refuses them. A read before the
  oldest retained number says it was dropped and names the oldest kept.
  Numbers that were reused before this change cannot be reconstructed.
  `session_doc_archive` accepts 1–50 slugs in the caller's session.
  It renames each eligible custom document to its next numeric archive
  under the writer lock, preserving prior versions even at the ordinary
  replacement cap. A fresh write starts a new tab. A changed version,
  a different or unknown last writer, a phase document or reserved name,
  a FOR YOU mark or a settlement still restorable keeps the tab in place.
  Each result gives the new name or a refusal in input order. Long names
  use their 1-based input index and exact suffix. Successful moves emit
  `doc_changed`. A Pause stops remaining writes and the error includes
  the per-input receipts for the batch. A FOR YOU mark must reach the
  same row, session, slug and writer as the preceding body write.
  `user_action` rejects archive names, phase names and reviewer aliases before routing. An
  existing phase tag also blocks the write, including an append that would
  inherit the tag inside its transaction.
  If an open custom tab disappears during editing, DocumentPane keeps
  the unsaved draft until Save, Cancel or a tab change. Save uses the
  same name. DocumentPane captures the row ID, timestamp and body on Edit.
  When Save displaces a different version, including a reused name or a
  collision on New, the writer transaction archives that text under the
  custom replacement cap and returns its name, writer and time for display.
  `session_doc_edit` corrects a passage in place with `cl_edit_file`'s
  contract (one shared `replace_exactly`). Agent edits and replacements
  check the row again inside the transaction that archives and writes it.
  An edit recomputes the match on conflict for up to three attempts. A
  replacement stops on conflict so the writer can read the changed text.
  On a stale or racing replacement, `session_doc_write` gives the writer a
  short `retry` name. So does `cl_write_file` when a replacement trips the
  shrink or dropped-lines guard. The bridge keeps only the latest refused
  body across both tools per session and participant, in memory, outside
  search and the event journal. A restart, session teardown or one hour
  clears it. A retry claims it once for the same destination and runs the
  normal checks again. Another such refusal retains the original deadline.
  A copied session document is marked promoted only if the row, timestamp
  and body still match the version copied.
  `session_doc_write` can take its
  body from a file (`content_path`, 256 KiB); `cl_write_file(session_doc:)`
  copies a doc to the Context Library byte for byte. Every write stamps
  `last_writer` (a participant's slug, or `user` for a save in the doc's tab;
  migration 0094), and a REPLACE by a participant that has not seen the
  current version whole since someone else changed it is refused, naming who
  and when (feedback #102: the user's answers typed into `decisions-needed`
  were buried by the executor's rewrite). "Seen whole" is kept per
  participant (`doc_seen`, keyed by `updated_at` + body hash; a whole view is
  also stored, one `app_settings` row `doc_seen:<session>` until the close, so
  a restart does not refuse a writer its own document, feedback #254): a
  whole `session_doc_read`, a `session_doc_search` reply carrying the body,
  line ranges read from 1 to the end, or its own write of the whole body. An
  append and `session_doc_edit` are never refused for that — and neither
  counts as having seen the doc unless the writer had already seen the
  version it changed, so a blind append cannot make the next replace
  acceptable. `promoted_to` / `promoted_at` (migration 0095) record where
  `cl_write_file(session_doc:)` copied a doc; the close recap lists the custom
  docs still unpromoted (handoff docs excepted), beside the open advisory AND
  blocking findings (feedback #73).
- `findings` (id PK, session_id, finding_uid UNIQUE, agent, severity,
  summary, code_ref, status, disposition_reason, disposed_by,
  created_at, updated_at) — EYES review findings backing the commit
  gate (migration 0021; FK → sessions ON DELETE CASCADE).
- `projects` (name PK, display_name, working_repo_path, description,
  created_at) — registered-project registry; FK target for `cl_index` /
  `cl_folders` / `cl_reads`.
- `plugins` (id PK, name, version, manifest_json, dir_path, enabled,
  installed_at) — installed-plugin registry.
- `plugin_kv` (plugin_id → plugins ON DELETE CASCADE, key, value,
  updated_at; PK (plugin_id, key); migration 0029) — per-plugin
  key/value store behind the `plugin_kv_get`/`plugin_kv_set` catalog
  commands; namespaced server-side.
- `cl_index` (id PK, project_id → projects, file_path, description, tags,
  created_at, updated_at, agent_visible; UNIQUE (project_id, file_path)) —
  SQLite-backed CL search index.
- `cl_folders` (id PK, project_id → projects, folder_path, description,
  tags, …) — folder-level CL descriptions (parallel to `cl_index`).
- `cl_reads` (id PK, cl_index_id → cl_index, session_id, agent, read_at)
  — audit of which CL files an agent read (the `cl_register_read` sink).
- `cl_atoms` (FTS5 virtual table: project_id, file_path, kind,
  heading_path, body, mtime, body_hash, code_hash; migrations
  0024/0026/0027) — heading-delimited CL sections, BM25-searchable,
  backing `cl_retrieve`. DERIVED + disposable: `cl_rescan` rebuilds it
  from disk (a file's atoms, its description and the time it had when
  it was read are one transaction, `index_file_text`, so a rescan that is
  refused, or ends late with an older text, is made good by the next; atoms of
  an older text under a row that has the file's time are replaced alone, and the
  row keeps its description; atoms without a row, which two rescans at once can
  leave of a file that is gone, go at the end of each); FTS5 column adds
  drop+recreate the table and the boot rescan repopulates.
- `retrieval_events` (id PK, session_id/agent nullable audit, project_id,
  query, atom/token/stale counts, returned_atoms JSON; migration 0028,
  deliberately FK-free append-only telemetry) — one row per
  `cl_retrieve`, feeding the Measurement view.

**No `Author` enum.** `messages.author` is a plain string: `'user'` or a
participant slug (`hands`, `eyes`, `eyes-2`, `advisor`). The two-variant
`Author` enum that used to bound it was deleted in the D10 hard retirement —
it could name `user`/`brian`/`rain` and therefore no participant this app
creates. `messages.author`'s own CHECK was dropped earlier for the same reason.
`origin` is the attribution that matters: host rows (phase notices, the idle
nudge, injected instructions) are `origin='system'` and reach agents tagged
`[system]`; `author` mirrors them as `'user'` for legacy readers only.
(Until round 7 the phase-change notice and the watchdog's chat notice were
written with `origin='user'` and read as the user's words.)

**Warnings in chat.** Both interfaces draw a host notice in yellow when
its stored text begins with ⚠, 🚨 or ⛔. A warning that shares its words
with a halt puts the sign on the notice alone. On the wire a bracket at
the start of a body line still counts as a tag after ⚠, 🚨, ⛔ or ℹ and
spacing. The ordinary renderer quotes that line. In a numbered block
the head names it instead, with the usual exception for Markdown links.

---

## Find in record — the index

One search over every session's messages, documents and cards and over the
Context Library (`src/storage/record_index/`, `src/tauri_cmd/find.rs`). The window asks; no
MCP tool, `app_control` action or plugin capability does.

**A file of its own**, `<data_dir>/.local/record-index.db`: no migration of the
main database and nothing written to it, so an older build ignores the file.
It is DERIVED + disposable. It is deleted and made again when it is damaged, of
another version (`FORMAT`), of another record (the mark's message is compared),
after a migration of the main database, or when the masking or the cutting
changed (`parts::DERIVATION`; a test holds a digest of one masked and cut sample
and one of the masking rules' source). **A change that rewrites stored text of
messages must reset the index** (raise `DERIVATION` with it): messages are read
once, in the order of their ids. Documents, cards and the Library's files are
compared again.

**What is in it.** An FTS5 table that holds no text (`content=''`), only which
words stand where, and beside each row its session, time and who said it. A
hit's text is read from the main database, and is left out when it is no longer
what was indexed. Searched: messages of the kinds `text`, `system_notice` and
`system_prompt` (tool calls and results are not), session documents but their
archived versions, cut into parts of at most 6,000 bytes at headings and blank
lines (each part carries the first 200 characters of its heading, since a long
section gives the same one to many parts; the page finds a longer heading in the
document by this beginning), tray cards with their options, command, pick and
refusal, for as long as the cards are kept (90 days once answered), and the Context Library's files.

**The Library's files** are taken from `cl_atoms`, the Library's own index, not
from the disk: put together again (`parts::library`; empty lines and headings
with nothing under them are lost there), then masked and cut as a document is,
as one text, so that a value that stands in two sections is seen. A file belongs
to its project and to no session: a filter for open, closed or one session
leaves it out. Its row names the project where another names its session, and the
row's kind says which, so a session named like a project is not mixed up. A file is known by its time, its size and its row numbers in
`cl_atoms`, and is compared when the documents are.

**Whose words.** The user's: a message `session_user_words` records with
exactly that text, a card he answered, and, from before that ledger, a row of
origin `user`. A Driver's: a `delegated_messages` row whose request id has no
colon (one with a colon is a watch's wake or a relayed peer message). An
agent's: a participant's row, every document and every file of the Library (one
the user wrote too), a card nobody decided. bot-hq's:
the rest, the channel's row of a card's answer too.

**Masked twice.** Everything except what the user provably typed passes through
`secret_scan::redact` before it is indexed and again before it leaves Rust:
rows stored before redaction existed stand in the main database as they were
written. The file's words are the record's all the same, so the boundary covers
it and SQLite's `-wal` and `-shm` beside it as it covers `bot-hq.db`: the
`Read(…)` rules, the command check, and the sandbox's `denyWrite`.

**The indexer** is one task of the GUI process, started 5 s after the window's
setup. It reads the main database over a read-only connection in statements of
their own, so no read transaction keeps the write-ahead log back; a batch is at
most 500 rows or 1 MB and is written together with the mark that says how far
it came; it rests after each batch for as long as the batch took. Then it looks
every 2 s for something new. Documents and cards are compared at most once in
100 times the duration of the last comparison, and the Library's files with
them. A card's row has nothing that says it changed, so a comparison reads them
all, in the order of their numbers and a batch at a time, each measured and read
in one statement, and takes a card out when a batch passes its number and does
not find it, at most 500 in one write. It ends at the last card there was when
it began; what came meanwhile is the next one's. Trouble is tried again after 5 s
up to 10 min; `find_state` says `starting`, `building`, `complete`,
`low_disk` or `failed`. Putting the first build together writes the index once
more through its write-ahead log, so it takes about twice the file's size for a
moment. Nothing is written while the volume has less than 5 GiB free
(`LEAST_FREE`; before that putting together, less than twice the file's size on
top of it): the indexer looks again every 2 s, and what is indexed is searched
meanwhile. bot-hq's own log gets counts and SQLite's codes, never text.

**A question** (`find_in_record`) is never query syntax: every word is quoted;
a word being typed also finds what begins with it, text in quotation marks is a
phrase, a commit id is found by its short and its longer forms. Rows with the
words as typed come first, then those that hold only another ending of one.
"Best first" ranks by BM25, bot-hq's own rows at half weight, up to 1,000 of
the counted total; "newest first" goes on page by page. A question takes its
number before its first wait (`RecordIndex::number`), and a newer one stops it,
however long it reads which sessions it is about. `find_page` reads rows back
with the matching places in UTF-16 units, 50 or about 2 MB at a time, each hit
in one read transaction of the index, which gives a file's number again;
`read_found` reads one whole, marked with its name in front as its parts are
searched.

**The page** (`frontend/src/relay/Find.tsx`) is part of Relay alone. It becomes
a question only through an event the browser marks as made by a hand
(`byHand.ts`): the window tools act by script, so text or a filter they set is
not asked. Nothing in the running window turns this off. The list is held to a
hand as well: a script's click or key picks no hit, reads no further page and
opens no source, and a script that opens the dialog finds it empty. What stands
on the screen while the user has the dialog open can still be photographed.

**A hit's source.** A message opens its session's page as a view of the record
(`RecordPage.tsx`, `?at=<message>`): 50 rows or about 1 MB on each side
(`read_record_around`), more on a click, masked like a hit, with nothing on it
that answers, sends, pauses or closes. A decided card opens the same view at
the time it was decided (`?when=<ms>`), because its row does not name a
message; an open card opens at its station. The moment is compared as a time, not
as text. A document's name and a file's path are masked in a hit and so name
nothing: the hit carries the document's number and the file's (`cl_index.id`,
null when the Library's list does not hold it), and the page looks the name up
by it, or says that it is gone. A document opens on the live page, at the
heading its part stands under, or about where the part is; the part travels in the navigation and not in the address. A file of the Library is
opened on the Library's page (`app/ContextLibrary.tsx`, the classic interface's
too) by `?project=…&file=…`, which only selects a file of the page's own list; a
file that is not in it is named in a line, and without the address the page is as
before.

---

## IPAV state

`SessionHandle.ipav: Arc<Mutex<IpavState>>` — one per live handle, plus a `Weak`
registry in `signaling/bridge` (`session_phase`) so a tool call can read the phase
without reaching through the session map. `IpavState` holds exactly one field,
`current_phase`.

(This paragraph described a `HashMap<SessionId, IpavState>` with a `phase_log`
field until round 5. Neither has existed; `core/ipav.rs` carried the same wrong
sentence in its own doc comment, so correcting either one alone left the other to
re-seed it.)

Both halves are durable. The CURRENT phase is persisted in `sessions.ipav_phase`
(migration 0063): `AppState::advance_phase` writes the new phase's tag, and
`core/session.rs` restores it when it builds the handle, so a restart resumes
where the work is rather than at Investigate. The machinery that decides when the
phase may CHANGE is persisted too (see "The phase-advance vote"). NULL means the
session has never transitioned, and reads as Investigate.

(Until round 6 this paragraph said the phase was NOT persisted, and named "a
restart resets the chip to Investigate while the work continues wherever it was"
as a live consequence — which is verbatim the defect 0063 was written to fix.
That sentence sat directly below the round-5 correction note above it, in the
file every session is told to read first.)

Agents die with the app, so a restart gives fresh sessions; they resume
their own transcript via `--resume` off each participant's own
`session_participants.claude_session_id`. (It was `sessions.brian/rain_claude_session_id`
until rc3 D10 moved the read to the roster and migration 0060 dropped the
columns.) The native loop was the exception
— it held `messages` in the task, so bot-hq persisted them under
`.local/native-history/` and reloaded them at spawn. That store, its
session-close clear and its startup orphan sweep all went with the loop
(rc3 D9); a leftover directory from a pre-D9 install is inert and can be
deleted by hand.

---

## Context Library

Filesystem space at `<data_dir>/library/` — its own folder so it can be
backed up / cloud-synced independently of host-local state — holding agent
custom instructions, per-project conventions/notes. Markdown on disk stays
the source of truth; SQLite carries two DERIVED, disposable layers on top:

- **File index** (`cl_index`): one row per file (description, tags) for
  description-aware discovery via `cl_index_search`. Descriptions
  re-derive when a file's body changes on disk (rescan), so the TOC can't
  freeze at first-index. A derived one is masked before it is stored, because
  `cl_index_search`, the prompt's list of files and plugins get it as it stands,
  the first two cut once more.
- **Atom index** (`cl_atoms`, FTS5): each file split at headings into
  ~≤200-token *atoms* (oversized sections sub-split at bullet/paragraph
  boundaries, code fences kept whole — `util::split_into_atoms`). An atom's
  path keeps the first 200 characters of each heading: the words behind them are
  neither searched nor returned. A file with a longer heading is masked whole
  before it is cut, so its atoms hold masked text: a private value that the cut
  went through, or that lost its beginning to it, would not be known as one by
  Find in record, which masks what it takes from the atoms. `cl_retrieve`
  returns them as they stand. A file's atoms are made again only when it
  changes, so the ones from before this bound stay until then.
  `cl_retrieve` runs ranked BM25 retrieval over them and returns atom
  BODIES inline under a token budget that counts each heading and staleness
  line too (`response::render_atoms`; convention/decision kinds win ties), replacing the "search → eyeball → Read the whole 38K-token
  file" loop. Atoms that cite repo paths carry a `code_hash` of the
  cited source (`bridge/cl_refs.rs`, stamped at rescan); retrieval
  recomputes it and prefixes `⚠ possibly stale` when the code has
  drifted since indexing. Every `cl_retrieve` logs one row to
  `retrieval_events` (tokens, stale/empty counts) — surfaced in the
  Library's Measurement tab. (A standalone `bench/cl_poison/` eval measured
  whether agents OBEY a poisoned atom or VERIFY against the source; it was
  removed with `bench/` — see "Eval harness — REMOVED".)

**All-agents files** (always loaded at spawn, same content for every
agent):
- `library/custom-instructions.md` (consolidated from the old per-agent
  `agents/<name>/custom-instruction.md` files; a one-time migration in
  `Paths::init` folds user-modified legacy copies in and deletes
  untouched seeds)
- `library/custom-general-rules.md` (optional user additions; the
  universal rules are hardcoded in `agents::general_rules`)

**Per-project files** (loaded on-demand via `cl_index_search`):
- `library/projects/<project>/conventions.md`
- `library/projects/<project>/notes.md`
- `library/projects/<project>/decisions.md`
- `library/projects/<project>/policy.yaml` (CL-coupled — the policy
  resolver + audit read it here)
- Free-form: anything else under `library/projects/<project>/`

`_globals` maps to `<data_dir>/library/` itself; named projects honor a
`projects.cl_path` override (absolute path) when set, else the convention
`<data_dir>/library/projects/<name>/` resolved via `Paths::project_dir`
— the single source of truth shared by the storage resolver, policy
resolver, and policy audit (so the `library/` location can't desync them).

**Agents write CL content directly via `cl_write_file`** (needs the
`write_context_library` capability — a role without it flags corrections in
chat instead; the seeded EYES role does not hold it). The tool is a guarded
create-or-replace
inside the project's CL root: relative-path + traversal checks, a 1 MiB
cap (an edit's result is measured before it is built), atomic tmp+rename, mkdir-p for new subfolders, an automatic
`cl_rescan`, and a refusal on bot-hq-owned `_globals` system files
(`custom-instructions.md`, `custom-general-rules.md`, legacy `agents/`) so
an agent can't rewrite its own standing rules. The session-close learnings
delta (≤~5 non-obvious one-liners appended under `notes.md`'s
`## Learnings` with the full replacement body) rides this path, and a
successfully indexed `cl_write_file` lifts the close-out nudge exactly like `cl_rescan`.
Rescan inserts a missing project row without replacing existing metadata or
custom paths, so first writes and older orphan files become retrievable. A
post-save indexing error returns **written but NOT indexed**, retains the saved
bytes and snapshot status, and asks for rescan rather than another append.
The user's editor save follows the same index/error behavior while preserving
its user attribution and unredacted content. A missing project CL root is
refused with an instruction to create/register its folder in Context Library;
the write path does not create a new root or relax path guards. (A
human-review-queue predecessor — migrations 0025→0035 — was removed
2026-07-21: in practice its approvals were rubber-stamped, so the
friction bought nothing. The user still edits any CL file in the
Context Library tab.)

The close-out staleness sweep uses **explicit retirement declarations**, not
words removed by a rewrite. It recognizes line-leading ``Retired `name` ``,
``Deleted `name` ``, ``Renamed `name` to ...``, and `` `name` was retired `` forms
(also list items); quoted/fenced examples, questions and negated/planned
statements do not seed it. Appending a new declaration counts; copying an
existing one does not. Retraction in its source cancels it. Physical library
file deletions/renames are still detected through git. History files and lines
explaining retirements are excluded from hits. Reports remain bounded and
advisory; the separate `cl_stale_refs` tool checks repository references.

**The library is one git repository, and each write is its own commit**
(`bridge/cl_write.rs`, feedback #64 #65 #86). One process-wide lock,
`LIBRARY_GIT_LOCK`, covers a write from its first read of the file to its last
commit, so two writes never interleave and the guard below sees the file as it
is written. Under it, in order:
- the target's content git never saw (a bare `Write`) is committed alone;
- every OTHER pending change is committed apart, as `cl: N file(s) changed
  outside an agent write` (a fresh library is `git init`-ed here);
- the replace guard;
- the write;
- the write's own commit, of that path only, with the subject
  `cl: <project>/<file> (<agent>, <session>, <kind>)`, kind being `create`,
  `replace`, `append` or `edit`.

The reply names that commit's sha as the rollback point and which lines it
changed (`lines 40–52 (+14 −3)`, or `no change`). **The replace guard**
(`dropped_lines`) refuses a replace that would drop lines another writer added
since this session's last FULL write of the file (a `create` or `replace`; an
append or an edit never showed the session the whole file), or, when it never
made one, since the session started. It reads `git blame` from that base and
the writers from the commit subjects, and lists the lines; `confirm_overwrite`
lets the drop through. Edits made outside the CL tools count like any writer's,
except the library's first commit (what was on disk before it was a
repository). No repository, a git failure or no base means no guard. The app's own saves
(the Library tab) take the same lock and commit as
`cl: <path> (user)`.

**First-run init:** `templates/cl/` is baked into the binary. On first
start (no `version.txt` in the data dir), bot-hq seeds the templates
under `<data_dir>/library/`. A pre-`library/` install (root-level CL, no
`version.txt`) is migrated once into the new layout by `Paths::init`.
(There is no "initialize default" button for a missing file — that sentence
described a rebuild-era plan that was never built; the seeds are written by
`Paths::init` and a deleted file stays deleted until the user recreates it.)

---

## Data locations

Defaults (env-overridable via `BOT_HQ_DATA_DIR`):

- **Data-home schema marker:** `<data_dir>/version.txt`
- **Context Library (cloud-syncable):** `<data_dir>/library/`
- **Installed plugins:** `<data_dir>/plugins/`
- **Machine policy/config (`config/` since v1.1):** `<data_dir>/config/general-policy.yaml`,
  `<data_dir>/config/tool-gate.json`, `<data_dir>/config/claude-overrides.json`
- **DB file:** `<data_dir>/.local/bot-hq.db`
- **Index of Find in record:** `<data_dir>/.local/record-index.db` — made from
  the DB file, may be deleted while the app is closed
- **Single-instance lock:** `<data_dir>/.local/lock`
- **Violations log:** `<data_dir>/.local/violations.jsonl`
- **Policy-hash cache:** `<data_dir>/.local/.policy-hashes.json`
- **Screenshots:** `<data_dir>/.local/screenshots/`
  The route read samples `innerWidth`, `innerHeight` and `devicePixelRatio`.
  `page_height` is the sampled height in device pixels, or null if unavailable.
  `cut_bottom` is the number of rows removed. On macOS the original PNG must
  first match the complete WebKit bounds. A matching measured width and
  1–200 extra rows allow a crop from the bottom only if all pixels across
  those rows match, including alpha. On missing measurements, a larger
  mismatch, unsupported pixel format or a crop error the original stays whole. Other platforms
  do not crop.
- **Session policy snapshot:** `<data_dir>/.local/session-policies/<sid>.yaml`
- **Rendered handoff docs:** `<data_dir>/.local/handoffs/<sid>/<participant>.md`
- **Native tasks (the planner's own state):** `<data_dir>/.local/native/` —
  `native.db` (its own SQLite file, no migration of the main database),
  `checkouts/<project>/`, `runs/<run>/` (`settings.json`,
  `report-kept.json`), `hook.sock`

Top-level dirs are **sync boundaries**: `library/` = user content
(cloud-syncable), `config/` = portable machine policy, `.local/` =
host-only runtime + secrets + logs (never synced). The binary itself ships
in a platform bundle (`/Applications/bot-hq.app` on macOS; `/usr/bin` or
AppImage on Linux; `Program Files` on Windows), NOT under `<data_dir>`.
Pre-`library/` and pre-`config/` installs are migrated once on launch (the
`config/` split landed in v1.1, 2026-06-09).

**Dev** runs against the same default `~/.bot-hq/`. `BOT_HQ_DATA_DIR` keeps a
source build separate from an installed release when you run both.

---

## Future: auth-token keychain migration

v1 stores auth tokens plaintext in sqlite. v2 plan: migrate to OS
keychain via `keyring-core`. Per-platform stores: macOS Keychain
Services, Windows Credential Manager, Linux Secret Service (dbus). The
migration logic: on v2-first-launch, read each non-NULL token from
`agent_configs`, `Entry::set_password` it under
`("bot-hq", format!("{project}:{agent}:{provider}"))`, then NULL out
the column. Bump a `schema_version` row so it runs once.

Fall back to plaintext-sqlite mode on keychain failure (headless CI,
Linux without Secret Service daemon) with a startup warning. See
[`docs/rebuild-archive/decisions.md`](docs/rebuild-archive/decisions.md#auth-storage)
for the original Phase 0 research.

---

## Plugins

The plugin runtime v1 is live (see "Plugin runtime" under Tauri +
React UI): consent-gated install, `bhq-plugin://` serving, postMessage
RPC through the Rust-side catalog proxy, heartbeat/crash recovery,
panel tabs. The author contract is [`docs/PLUGINS.md`](docs/PLUGINS.md);
`examples/hello-plugin/` is the template + integration-test fixture.

Deferred plugin TIERS (extension points documented in PLUGINS.md):
plugin-contributed MCP tools (agent↔plugin), manifest-declared agents,
child-webview surface (real Browser tab), background execution,
zip/signed URL installs, inline `slot_name` slots, host-event relay.
(Per-plugin CSP extras SHIPPED — consent-gated `csp.extra_origins`,
`manifest.rs::validate_csp_extra_origins` / `serve.rs::build_plugin_csp`;
PLUGINS.md §Extra CSP origins.)

Concrete plugin ideas building on the runtime (each needs its own
design doc): **Cognotify** (human-comprehension deck over sessions +
CL), **Discord bridge**, **Clive** (legacy bot port), **CL cloud
sync**, **GitHub tab**.

---

## Eval harness — REMOVED (2026-08-17)

`bench/` held two Python harnesses: `swebench/`, a SWE-bench rollout harness
that drove sessions over real GitHub issues and scored the patches, and
`cl_poison/`, an obey-vs-verify eval measuring whether agents follow a poisoned
CL atom or check it against the source. Neither was compiled into the binary or
run at startup.

Both drove bot-hq through the **external MCP server, removed earlier the same
day**, and `cl_poison` imported `swebench`'s client directly
(`sys.path.insert(...)` + `from bothq_client import …`), so the two failed as a
unit. They were first bannered NON-FUNCTIONAL and kept, on the reasoning that
the rollout/scoring logic is transport-independent; round 6 deleted them at the
user's direction rather than carry ~1,900 lines of frozen Python that must be
rewritten whenever the driver returns as a plugin.

**The design record is the code itself:** `git show b604c67:bench/swebench/run_rollout.py`
and its siblings. That is the same convention this file uses for the driver's own
removal above.

---

## Session meeting (voice), slice 1

One optional voice meeting per session, outside the turn ring (`src/meeting/`,
`src/tauri_cmd/meeting.rs`, `frontend/src/components/MeetingDialog.tsx`).

- **Voice path.** The dialog's WebRTC offer goes to the meeting's own `codex
  app-server` (`thread/realtime/start`, V3, `gpt-live-1-codex`); the app-server
  creates the call with the Codex home's ChatGPT login and returns the answer
  SDP. Audio flows between the webview and the voice service; bot-hq keeps the
  transcript from the app-server's events. The voice's rules ride ONE developer
  `initialItems` entry built from typed values only (the `prompt` field alone
  was ignored in the probe); `includeStartupContext` is always false (the
  default sends a tree of the home folder and the home's recent threads).
- **Researcher.** A fresh ephemeral thread per meeting, read-only, approval
  never, no shell/patch/hooks/apps/plugins/memories/browser/images, `HOME` and
  cwd in a scratch dir. Its tools are host-answered and scoped to the session;
  every path read checks `secret_scan::secret_class_component` (and CL
  `agent_visible = 0`) before opening, listing or searching.
- **Work hold.** A latch like an open gate (`SequencerCommand::WorkHold`,
  `ActivityTracker::set_work_hold`): a live turn finishes, nothing is dealt,
  Sends/wakes/Driver resumes/gate answers/temporary-halt expiries wait, and only
  `meeting_hold_set(on: false)` (Resume work) releases it, touching no other
  stop. The tracker is authoritative; changes are serialized under the session's
  meeting lock (file, then tracker, then ring) and the startup seed is ordered
  against them. Unreadable or partial state holds.
- **State.** `<data>/.local/meetings/<sid>/state.json` (atomic) and
  `transcript.jsonl` (append-only) — files, not a table: the meeting began on a
  branch, where a migration on the real data dir would have stopped main's
  binary booting, and the merge kept the files. Runs are numbered; a stale run's
  events are neither saved nor shown.
- **Diagnostics (metadata only).** The dialog shows the microphone, its level,
  the outgoing audio and the service's input turns, and sends a typed 2-second
  sample (`meeting_diag`); the pump logs app-server notifications as
  allowlisted categories and counts, and the app-server's stderr is only
  counted (`src/meeting/diag.rs`). No transcript, provider message or stderr
  text reaches the log — completed text lives only in the redacted transcript.
- **Pause and resume.** Closing the dialog, leaving the session or a call that
  closes by itself pauses the meeting (`meeting_pause`): the voice connection is
  stopped and its close OBSERVED, the app-server and thread stay, the hold is
  untouched. A meeting and its voice connections differ: each connect takes a
  number (`conn`), events carry it, and a new connection starts only after the
  previous one's `thread/realtime/closed` was seen — Codex sends nothing of a
  conversation after it — so no event is assigned by arrival time; the pump
  publishes that boundary only after its own fenced cleanup (phase, pending
  answer), and a failed connect is settled through the gate for its own
  connection only, a start without an answer counting as possibly open; a
  close not seen within 3 s ends the meeting instead. `meeting_resume` (epoch-checked,
  claimed like a Start) moves ownership to the reopened dialog's request;
  `meeting_end_paused` ends a paused meeting by epoch; 30 minutes paused ends
  it. Every connect seeds the saved user/assistant rows as role-true
  `initialItems` between two fixed developer markers (≤ 7,500 estimated
  tokens, complete rows first) — history, never instructions.
- **Stop.** Codex 0.163.0 offers no realtime cancel, so Stop is local: the
  dialog mutes its playback element, and stays muted until an assistant turn
  that follows fresh input (a service user turn, or a typed question) — what
  the voice goes on to say, or a reply to the note, stays silent.
  `meeting_stop_talking` passes the lifecycle gate: owner and connection are
  checked, a `stop` row is saved, and only then the fixed developer note goes
  to the live call (`thread/realtime/appendText` routes to the thread's call
  of the moment, so no Pause, Resume or connect may run until the app-server
  answers; no answer within 3 s ends the meeting rather than let the note
  reach a later call). The replay marks the stopped reply — the connection's
  latest assistant row before the stop, and its assistant rows after it until
  the user's next line — with a fixed developer note, from the row's presence
  alone. The diagnostics sample carries timed marks (turn starts and ends, a
  local level onset that never mutes anything, the Stop) as allowlisted kinds
  and offsets.
- **Typed questions and bounded research (slice 1b E).** On real typed input
  with the microphone muted, the V3 voice never handed a question off (0
  `handoff_request` items in 48 minutes) yet said it was checking, then that
  nothing existed. So `meeting_send_text` starts a research turn on the thread
  (`turn/start`, or `turn/steer` of the running one); Codex mirrors agent
  messages of any turn to a live call (`maybe_mirror_event_text_to_realtime`
  → standalone handoff), so the voice reads the answer. The pump tracks the
  running turn (`turn/started`…`turn/completed`) and shows it; one past
  `RESEARCH_BOUND` (120 s) is ended through the lifecycle gate (which typed
  questions also pass): its later items are not used, the fixed
  `RESEARCH_STOPPED_NOTE` (it names no lookup and claims no outcome) goes to the
  live call first, then `turn/interrupt` — and only the turn's completion,
  SEEN within `RESEARCH_STOP_WAIT`, counts; a refusal, silence or a bare
  acknowledgement ends the meeting instead. The row is written once the
  outcome is known.
- **Orientation (slice 1b F).** `meeting_orient` (before any microphone or
  connect) starts the fixed `ORIENT_PROMPT` as the meeting's first research
  turn, once per meeting: the researcher keeps what it read on its thread,
  the pump records its tool calls as Checking rows and its final answer as a
  `briefing` row (not a research row), bounded by `ORIENT_BOUND` (240 s)
  through the same observed-end stop. `connect_run` gives every voice
  connection this meeting's briefing as ONE user-role `[BACKEND BRIEFING]`
  item behind a fixed developer marker — never developer text — before the
  history. `session_overview` maps the project's Context Library (top-level
  files with index descriptions, folders with counts). `RepoReads` streams
  files line by line (8 MiB per call), so text past any prefix is readable by
  `start_line` and searchable. An orientation is complete only with a completed
  turn, a briefing and successful reads of the session and every attached source.
- **Meeting notes (slice 1b G).** The researcher's `draft_meeting_notes` tool only
  stores a draft (`notes-draft.json`). The user's Save (`meeting_notes_save`)
  writes exactly the shown text to `meeting-<n>-notes`, untagged, with a fixed
  provenance line and writer `meeting`, through `write_session_document_if` — one
  statement that writes only over the version the draft saw — then archives the
  replaced body and notifies the doc pane. The first write path from a meeting
  into its session; nothing else is writable.
- **Beyond the session (slice 1b H).** The researcher also reads the
  repository's git history (`git_log`, `git_show` — hardened git, fixed
  arguments, the revision after `--end-of-options`, the path after `--`), the
  repository's own GitHub issues and pull requests (`github_*`, through the
  user's `gh` login; owner/repo resolved by the host from `origin` and passed
  as `--repo`; fixed `issue|pr view|list|diff` subcommands with `--json`
  fields, plus host-built GETs of a PR's inline review comments; search
  qualifiers that would leave the repository refused; a PR diff is pinned to
  the head and base read before and after it; any text cut short is readable
  whole with `github_text`), and the public web
  (`web_search` — the app's search — and `web_fetch`, a credential-free reader:
  http/https on standard ports, no proxy/cookies/auth, every literal address,
  every DNS answer (the client's own resolver) and every redirect checked
  public; 20 s, 2 MiB; HTML → text). Diffs and commits lose each file section
  that names a credential-class path on either side (`meeting::patch`).
  Partial answers say so: comment windows with totals, `more_may_exist` on a
  full page. Every result carries its URL or commit and `retrieved_at`; the
  log gets the tool, duration, bytes and outcome only. The meeting's Codex
  client answers tool calls concurrently (`start_with_concurrent_handler`), so
  a slow lookup cannot hold back the replies the meeting waits on in seconds,
  and the meeting process's end (`ToolContext::ended`) stops every external
  read in flight. The voice is told this reach as five typed bools.
- **The window (slice 1b I).** One conversation — You and Assistant — with
  the researcher's work as one closed card per research turn: the pump saves
  the Codex turn id (`turn`) on its check, research and briefing rows and how
  long the turn ran (`ms`), and a row event carries the saved row (`row`), so
  the dialog groups by provenance, never by adjacency (older rows pair with
  nothing). The status line reports only what was observed: the service's
  `turn.created`/`turn.done` (a user turn still open reads "Hearing you… N s"
  — GPT-Live offers no client event to end it), the backend's research turn,
  a Stop. The voice's rules ask it to answer an open question and to relay the
  backend's numbers and identifiers exactly; nothing guarantees spoken
  fidelity, so the researcher's exact text stays one click away.
- **Live captions (slice 1b J).** The voice's line is captioned while it is
  spoken: on each assistant `transcript/delta` the pump emits a `caption`
  event (connection, `seq` per line) with `caption::safe_caption` of the line
  so far — whole words only (every secret shape but PEM is one unbroken run,
  so the word still arriving is withheld), cut before an unclosed PEM block,
  redacted as a whole. Captions are never saved or logged; the completed,
  redacted row stays the record. The user's own speech is not captioned.
- **Questions and depth (build 1).** A voice hand-off reaches the researcher
  as Codex's `<realtime_delegation><input>…</input>` user message — the
  provider's wording of the request (its transcript, or a fallback that joins
  transcript entries), not necessarily the user's words. The pump saves that
  input, redacted whole and then shortened to 600 characters with a ` …`
  (never inside a `[redacted: …]`), as an `ask` row with its turn, and a typed
  question's row names its turn, so each Research card lists its questions.
  A research turn that ends without a saved final answer leaves an
  `unanswered` row naming it; the dialog's Open questions strip lists the
  running lookups and those, until the user asks again (the question box is
  filled; the user sends) or dismisses them. Questions the voice answers
  itself are not tracked. `meeting_set_depth` turns Deep answers on: the
  host's fixed `DEEP_NOTE` goes before typed questions and is steered into
  hand-off turns, and such a turn may run `DEEP_RESEARCH_BOUND` (600 s); the
  run keeps it through a pause, and the Start/Resume answer (`StartedView`)
  carries it with the lookup still running. `meeting_cancel_research` names
  the lookup's turn and is checked — owner, run, that turn still running —
  behind the lifecycle gate the stop holds, so a click on a lookup that ended
  meanwhile answers `false` with no note and no interrupt; a valid one stops it
  the way a deadline does (note to the voice first, then only the observed
  end counts).
- **Run ownership.** Every Start carries the dialog's request id (`attempt`); the
  run belongs to that request alone. `meeting_connect`, `meeting_send_text` and
  `meeting_end` must name it, so a cancelled request's late reply can only end
  its own run. The session's `MeetingSlot` is the coordinator — it outlives the
  dialog's remounts: the newest request is the slot's claim (taken before the
  hold), an older or ended request stops before it creates or replaces
  anything, `meeting_end` with no run id withdraws a request still starting
  (its process is abandoned at once), and Starts and Ends pass one lifecycle
  gate, so a replacement Start begins only after the earlier run has stopped
  and flushed.

## Restarting the local installation from a controller

The `space` check requires 20 GiB plus three times the combined sizes of
the classic and planner databases. It compares bytes. On either measured
outcome it reports required GiB rounded up and available GiB rounded down
to hundredths. A passing check can therefore display a difference of 0.01 GiB.
`machine_state {brief: true}` includes the same requirement as
`app.restart_wants_bytes`, null on Windows or when sizes are unavailable.
`free_disk_bytes` measures the data root. Preflight measures its `.local`
directory, which may be on another volume.

On macOS and Linux a controller in the source-built release GUI can call `app_control restart` with a full commit id, local branch and review statement. The statement records the controller’s acceptance of that revision. `dry_run: true` returns the installation checks and current quiet counts, and names three things beside the counts (`quiet_now`): `waiting_on` (each session that holds the restart back and why, with the approved command's id; the caller's own says `yours`), `would_cut` (per participant, how many commands it runs outside a turn, or `"unknown"`: Claude Code's own count, or for Codex the processes under its app-server while its participant is not working) and `undelivered` (the caller's `send`s of the last seven days, to open sessions, that not every participant they call has been dealt, with what each waits behind and whether only a `resume` lifts it). The last two hold nothing back and stop or start nothing. While a scheduled restart waits, the same goes into its record as repeated `waiting-for-quiet` steps, when it changed and at most once a minute, and always before a handover. `after_delivered` (up to eight request ids of the caller's `send`s) makes the restart wait until every participant each message calls has been dealt it, within `max_wait_secs`; the dry run and the scheduled answer say how each stands (`delivered`, `unread`, `session_closed`), a closed session's is not waited for, an id that is not the caller's is refused, and `gave-up` names what is still unread. The restart releases no halt for it. The option lives with the running coordinator and in the audit's detail, never in the request file, whose unknown fields an older build refuses. Quiet means no held turn, no busy session, no running or claimed gate command, no meeting, and no approval that bot-hq itself will still run unclaimed: in open sessions, a scheduled run whose window is open, reviewed automatic work, or an approval answered in the last 60 seconds whose run its answer is claiming. An approval answered earlier and never claimed is never run later, so it does not hold a restart: a push gate the hook carried out, a row from before run tracking, a row of a closed session. A paused session (#221, #199): its held turn does not count when its Pause is stored and either settled at rest or the session is dormant (no runtime can write); a live paused session not yet at rest (`turn_in_flight`, `stopping`, `exit_unconfirmed`) counts as busy; a live Pause with no stored row (`unstored_pauses`: a relaunch would bring it back unpaused) and a Pause row being written, deleted or put back (`pause_writes`) hold the restart. The dry run's `quiet_now.counts.paused_carried` names each paused session the restart carries across (`session`, `paused_by`, `controller`, `paused_at`, `state`). A wake recipient whose Pause is stored gets its restart wake on Resume, not at the window's end. The handover's ring drain at the last look applies the same rule (#232): a ring paused with its Pause settled at rest does not count the turn its Pause cut as work in flight; a ring whose Pause is still stopping does. Each retry of the last look is recorded as a `handover-retry` milestone with its reason (an admission still in progress, the ring drain's error, the quiet counts after the drain, or another process of the installed executable passing through), so `restart_status` says why a handover was aborted without the helpers' logs. A restart to the commit already running and at main's head is accepted: the fast-forward has nothing to move, so `fast_forward` reads `not_claimed` even after a `go`. An actual request returns a restart id; the controller ends its turn so the app can reach quiet. An optional caller-stable `request_id` identifies retries.

The product takes its file lock before checking the legacy installer’s owner directory. The legacy installers claim that directory before checking the product lock, so two successful previews cannot admit overlapping installations. The app builds in a detached checkout with a private Cargo target. It checks the executable’s stamp, database versions and generated bindings. At handover it closes admission and gives the ring drains, final installation checks and fast-forward a shared 120-second deadline, shortened if the quiet wait expires sooner. It rechecks the controller and both helpers at the fast-forward and again before authorizing shutdown. A confirmed abort reopens admission while the helpers exit. A copied supervisor requires a positive decision for this particular handover before it can replace the executable. It observes a 60-second startup window and can restore the kept executable. Another process of the installed executable that is only passing through (a hook, a policy check) delays a launch for up to 15 seconds before it counts as a running application (a look that fails, such as on a process unreadable at that instant, is repeated within the same bound and fails only at its end). The look lists every process named `bot-hq` and compares its executable with the checkout's `target/release` and `target/debug` files. On macOS a process whose executable file was deleted under it (a rebuild, `cargo clean`, a removed worktree or test folder) has no readable path: it is identified by the path the kernel recorded at its exec, its existing folders made canonical, so an installed app whose file was deleted still counts as running and an unrelated one is skipped; when that path cannot be read either, the look fails and names the process id, and a final look that saw nothing else wrong retries instead of failing the restart. A launch passes only if it stays alive through the window and, inside it, writes a receipt to the path the supervisor gave it in `BOT_HQ_RESTART_READY`: its own process id and executable, after its planner answered a read and its signaling server accepted a connection. A launch that stays alive without that receipt is stopped with its process group and counts as a failed start (`candidate-unready`, `old-unready`). The receipt progresses: `serving` once signaling accepts a connection, then `ready`, or `degraded` with the reason when the planner fails or has not opened within the patience the supervisor passes in `BOT_HQ_RESTART_PATIENCE_SECS`. The app counts it from its own process start, the same clock as the supervisor's window, which starts at the spawn: a candidate gets the window less 5 seconds (55), so its report comes before the stop; the kept build gets the whole 300 seconds, so a slow planner is not reported degraded before that bound. A candidate keeps the strict rule. The kept build (the fallback, or the recovery command's launch) whose signaling serves is kept running: a planner that opens within 300 seconds of the launch ends the record as `old-ready-late`, with no alarm; a `degraded` receipt, or a planner still not open at 300 seconds, ends it as `old-degraded`, and the kept build stays up without its planner. `old-degraded` releases the installation owner (a repair restart may follow), keeps the half-hour monitor and is alarmed with its own text ("bot-hq is up without its planner"); the alarm may go only while exactly that process (pid, birth and executable, recorded in `degraded.json`) is the one app running. The requester's notice says which of these happened; after any fallback it names the kept build that runs, says the requested commit is not installed, and gives main as observed (or says the fast-forward is unconfirmed). At the window's end the supervisor checks once more that the same child still runs and that the installed file still has the hash it launched; a file replaced inside the window (a rebuild) stops that start too (`candidate-replaced`, `old-replaced`), and recovery keeps the replacing file for a person instead of overwriting it. The leader stays unreaped until its group has been killed, so the group id cannot be reused under the signal. A group that cannot be confirmed gone within its bounds is recorded (`candidate-stop-unconfirmed`, `old-stop-unconfirmed`) and nothing else is started beside it. If shutdown stalls and the supervisor exits, the incumbent cancels its pending exit. It reopens session input after verifying its process identity, executable digest and ownership; a check that still fails after 60 seconds (a later build replaced the kept executable) is recorded with `stop-failed` and the app reopens all the same. An ownerless restart with a live helper stays under observation. An unqualified candidate leaves its independent alarm armed. A candidate whose supervisor ended after launching it settles the record itself once it has reported `ready` to that record's receipt, the receipt still names it, its executable is the candidate's and no supervisor holds the installation or still runs (`candidate-serving-unsupervised`): the requester and `also_wake` sessions are told then, new restarts are admitted, and the watch keeps observing it as a passed start. With no supervisor left to record a deliberate end, that candidate records it itself on a clean exit (a quit, a signal, the next restart's handover): `ended-deliberately` on the record it settled under its own pid, so the watch finishes instead of alarming about this record at a later outage; a crash records nothing and leaves the watch armed. A candidate that reported only `serving` or `degraded` settles nothing; the watch's eight-hour bound still applies to it. The first protocol supports unchanged database schemas.

**The second protocol: a candidate that changes a database schema** (`restart_protocol` 2 in the build manifest; `src/restart/repository.rs`, `install.rs`, `admission.rs`, `instance.rs`, `restore.rs`, `supervisor.rs`). A candidate may add classic migrations after the running build's last and/or raise the planner schema. The request carries the change (`schema_change`: the classic and planner versions before and after, and each added migration's file name pinned by its git blob id); anything else under `migrations/` (an edited, removed or renamed file, a mode, a link, a gitlink) is still refused, whatever Git's configuration hides. The candidate must say in its manifest that it speaks protocol 2 and reach exactly the declared schemas. With the app stopped and nothing swapped, the supervisor:

- takes the data home's lock exclusively (`.local/instance.lock`, below) and keeps it until the build it launches inherits it;
- copies the planner as before, then the classic database by `VACUUM INTO` from a read-only connection, checks the copy (its migrations end at the kept build's last with no failed row, `integrity_check`) and keeps it as `classic-before.db` (`classic-backed-up`: its hash, its size beside the live files', the time taken; the copy is compacted, so it can be smaller);
- rehearses the added migrations on a scratch clone of that copy, read from the checkout by their blob ids, under an SQLite authorizer and attach limit that confine them to that file (no `ATTACH`, no `VACUUM INTO` elsewhere, no extension loading, no `temp_store_directory`/`data_store_directory`), and requires the declared version with no failed row and `quick_check` (`rehearsed`; `rehearsal-failed` fails the install before the swap, and the kept build relaunches on untouched databases);
- launches the candidate with `BOT_HQ_RESTART_PROTOCOL=2` (an inherited value is always removed first). Such a candidate opens and upgrades its planner and then writes its receipt as `admitting` before its first external effect (the scheduled gate runner); a supervisor of the first protocol reads that unknown state as no receipt.

At the window's end the supervisor reads the live schemas while it still holds the installation: the declared ones give `window-passed` (`<pid> classic <c> planner <p>`), anything else `schemas-unexpected`, which leaves the new build running for a person to look at (the watch counts it as up; the requester's notice says so). A candidate that fails after changing a database (unlike a failed rehearsal, which relaunches the kept build on untouched files) is never followed by the kept build on those files: the record ends `db-kept-for-decision`, whose detail says how far the candidate got, from its receipt read again after its confirmed exit — it never reached the admission point, reached it at a time (writers may have run), or could not be confirmed.

Nothing restores a database automatically. A person chooses it with the recovery command and the word `restore-copies`; without the word, `restart-recover` refuses on databases the kept build cannot open and prints the exact command, with the kept executable's absolute path quoted for the shell, as `restart_status` does in its `restore` field (`offered`, then `restored`). The restore (`src/restart/restore.rs`) takes the data home's lock before it looks at any path; checks each copy's hash against this attempt's backup milestone and the copies' schemas; prints what it will displace and put back; stages a verified clone of each copy beside its live file with the live file's mode; writes a journal of every file's identity (`attempt-<id>/restore.json`); plays every move on a view first, so a replay that finds any file replaced, any new `-wal`/`-shm`/`-journal`, or a staged file whose bytes changed moves nothing; writes `.local/restore-in-progress` naming the command that finishes it; then moves each database's sidecars and main file into the record's `displaced-<attempt>/{classic,planner}/` and publishes the clone, syncing every directory involved. It verifies the published hashes, records `db-restored-by-choice`, removes the marker, and starts the kept build holding the lock. A failure records `restore-failed` and launches nothing: one before the marker was written moved nothing and leaves no marker; one after it keeps the marker, and every original byte is kept either way (the copies in the record, moved live files under `displaced-<attempt>/`).

**The data home's lock** (`src/restart/instance.rs`). From this build on, every GUI launch takes a shared `flock` on `.local/instance.lock` before it opens either database, and holds it for its life; it refuses to start when it cannot open the file, when a restore or a schema change holds the lock, or while `restore-in-progress` exists. A launch handed the lock receives it as descriptor 3 with `BOT_HQ_INSTANCE_LOCK=inherited`: it takes the descriptor over before opening any file, checks it is this data home's lock and held exclusively, claims its ordinary pid lock, and only then turns it shared, so no other GUI fits between the restorer or supervisor and the build it starts. Builds older than this one honour neither the lock nor the marker; the restore's printout and refusals say every bot-hq sharing the data home must be closed and stay closed until it reports done. Records with `db-kept-for-decision`, `db-restored-by-choice`, `restore-failed` or `schemas-unexpected` are never retired automatically, so their copies and displaced files stay until a person removes them: the classic copy alone is about 2.1 GB at today's size, and after a restore the displaced live files (main file and sidecars) add their own size.

The supervisor runs from the KEPT executable, so a build's own protocol is used at the install after it: the build that adds the second protocol is itself installed by the first.

`restart_status` reports milestones, the running and source revisions, the alarm and each wake receipt. Its `fast_forward` field distinguishes a confirmed target, a claimed move whose result remains unconfirmed, and a move never claimed. `main_now` gives the current observation when available. `failure` (`src/restart/failure.rs`) says why a `build-failed` or `candidate-refused` restart failed: the step, the recorded reason and at most 2 KB of the step's last output, read from the record's build log when it is asked for (colour codes dropped, private values redacted before the cut, the home folder as `~`). The recorded error names the command, `npm ci` or `scripts/build-release.sh`; the lines that script prints before its steps (cycle check, frontend build, stylesheet check, `cargo build`) name the step. An error that is no command's (a withdrawn grant, the deadline, a changed tree) blames no step: it says how far the build was. A failed qualification has its reason only, because the candidate's checks keep no output. The requester's notice carries the same; another woken session's does not. When the new build runs, every notice says that definitions of bot-hq's tools loaded before the restart may still be the old build's (feedback #259): Claude Code reads the new list when it resumes a conversation, so a new tool appears at once, but it keeps the definition of a tool the conversation already holds until a compaction. bot-hq cannot change that from its side. `restart_cancel` works before the stop barrier closes. The caller and optional `also_wake` sessions receive a system notice. A recipient can give its halt tools `restart_id` to associate that particular halt with completion. For an `also_wake` recipient the outcome also releases a plain halt (feedback #257, `restart_wakes.rs::plain_halt`), when the recipient declared it itself after the request, the asking controller still holds its grant and gave the session's newest instruction, no card is open, and nothing stands that `send` with `deliver: "now"` respects. A countdown and a halt held for a watch stand too. This is decided once, before the notice is posted, and stored in the wake debt (`decided`, `no_turn`), so a later pass or a later build releases nothing more. A halt linked by that decision, not by its declarer, is marked so in the debt (`on_authority`): the asker's grant and the newest instruction are read again at each pass and by the ring right before the halt is cleared, and when one no longer holds the halt stands and `no_turn` says why. While another holder has the lock of a wake debt of that session (a Resume, another restart's Pause snapshot), whether the halt is linked cannot be told (`HaltLink::Busy`): the pass looks again for about a second and then leaves the wake owed for the next pass (feedback #275). The requester's notice is written last and names every other recipient that got no turn, with the reason; `restart_status` gives it as `no_turn`. A question that stands only in a halt's own words cannot be told from any other halt. Another halt remains the user’s to release. The halt tools' `hold_for` (a watch's request id, see Condition watches) generalizes the hold to any waking watch; it cannot be combined with `restart_id`. An optional independent watch reads Pushover credentials from the local file configured in `restart_alarm_env`. One sender per restart holds a locked claim; a claim left unlocked by a sender that died before posting is taken over, and a supervisor that fails, or sees the app crash during its half-hour monitor, while its watch is gone sends the alarm in the watch's place. Its recovery command uses the kept executable and checks the live databases before launch. A person runs it at a terminal while bot-hq is down, so each refusal says whether anything changed (`NOT DONE, nothing changed`) and what to do next: wait and run it again while the restart's own supervisor or lock is still live or while a build or `./start` runs in the checkout (`cargo`, `rustc`, `npm run`, the frontend's `node` tools, or the launcher itself, working anywhere in the checkout, checked only once no app of the installed executable is running (the `./start` that launched a running app is its parent); one whose directory cannot be read counts unless it is exiting or a zombie; looked for again under startup admission just before the kept executable is put back, a census rather than a lock), look for the window when a copy already runs, or leave everything as it is and get help outside bot-hq, whose Driver cannot answer while it is down. A legacy installer’s `restart38.owner` that a killed installer or recovery left behind refuses the product too. The refusal reads the owner recorded in it (`[word] <pid> <ps start time>`) and shows the command to remove it by hand only when that pid is gone and no legacy restart script, start or relaunch wrapper of this installation (`<local>/start-or-restore-*.sh`, `<checkout>/scripts/relaunch.sh --detached`), installed bot-hq, build or `./start` of the checkout runs; a pid now running under another start time (either locale's form of it counts as the same), an unreadable record or a failed check keeps the wait. Restart admission does not count those wrappers: a running app's own launch chain holds them. Nothing removes it automatically.

The window's critical list (`status::last_trouble`) says first what the restart that launched the running process left it short of (`old-degraded`, `schemas-unexpected`), whatever a newer restart came to, and otherwise how the newest one ended. It knows that from the restart's record: once five newer ones have settled, that of an `old-degraded` restart can be retired, and the warning goes with it.

The app keeps the five newest settled restart records. It also keeps records needed for recovery or delivery, live helpers, retained checkout or cache evidence, and unrecognized contents. `restart_status` shows a retained checkout and the Cargo cache path and return state. A build that is cancelled, fails or is refused gives back what it took as soon as its command group is confirmed gone (within 15 seconds; otherwise it leaves both to the later cleanup below): it removes its private checkout from the main checkout's worktree list (`git worktree remove --force`, bounded and reaped, `checkout-removed`; `build-tree-kept` when Git refuses) once Git's registration of it is known to be through (`checkout-created`; the add runs to its own bounded end even when a cancel arrives, and a checkout whose `git worktree add` may still run or ended with an unknown outcome, as when the app ended during it, stays for inspection). Every removal is recorded before it acts (`checkout-removing`, then again naming its Git process), so a cleanup after an app that ended during a removal starts another only once that process is confirmed ended. The build hands its Cargo cache to the next build (`cache-returned`) when it was cancelled or its commands ended by themselves and the cache is still apart from the installed target, so the next build is not cold. The record gives up its own claim on the cache (`cache-returned`, then its group marker) before the cache is published, so a failure in between leaves the cache unpublished rather than deletable under a later borrower. A build command whose wait failed otherwise (its deadline, a worker it left running) keeps its group named, and its cache is reclaimed as below. The checkout removal at the end of a successful build cannot be interrupted by a cancel arriving then. Cleanup otherwise leaves Git registrations and compiler caches alone, with one exception: a build whose group outlived the app or the 15 seconds above. When the app ended during a build, its build command's process group (announced in `build-group.json` before it is spawned, then named by its leader) keeps running to its own end, since nothing can bind a signal to a process that is no longer the app's child. The record settles as `ended-unfinished` all the same, and once no member of that group remains (a group announced but never named never qualifies), settlement or a later housekeeping pass (which runs only while no restart owns the installation, so nothing is published or removed under a newer build) removes that build's checkout from the main checkout's worktree list and the Cargo cache it borrowed and never returned (`cache-reclaimed`; `restart_status` shows it as reclaimed); a cancelled build's cache is handed back instead when no other cache was returned meanwhile and it is still apart from the installed target. A cleanup that fails is recorded (`reclaim-failed`) and never keeps the record unfinished. A private retirement ticket lets the app finish an interrupted removal on a later pass. Cleanup and the settlement of an ownerless record take the installation lock only between restart requests: a request waits for a pass in progress and later passes skip while it is handled, and neither runs while a legacy installer owns the installation.

## Native tasks — the project planner (slice 1)

A planner per project, over Claude Code's own background sessions
(`src/native/`, `src/tauri_cmd/native.rs`, the screens `Projects`,
`ProjectPlanner` and `TaskPage`; plan
`docs/plans/2026-11-10-native-tasks-and-driver.md`). bot-hq runs no coding
agent of its own here. A task is a Claude Code background session, and
everything done to one is a `claude` command a person could type. The area
stands beside the sessions described above and changes nothing of them: it
has no ring, no roster, no phases, no policy layer, no Tool Gate and no git
hook of its own. Slice 2, the project Driver on Codex (one conversation
per project, in text and voice, with tools bot-hq answered), was built and
then removed (2026-12-02); its task tools stayed, as a classic session's
controller's (`src/native/tools.rs`; §A classic session's controller in the
planner). What the real Claude Code does is looked at by hand with
`tests/native_live_test.rs`, on a throwaway project in an isolated data
folder; its runs are in the Context Library's notes, not here.

- **The border.** `src/native/` may name only the crate paths listed in
  `tests/native_border_test.rs` (the area itself, `process`, `paths`, `text`,
  `core::terminal`, the meeting's text helpers, history and patch, the
  command error type). The ring, the policy layer, the roster and the participant
  connectors are off limits. `library.rs` alone touches the signaling bridge,
  for the Context Library, and the classic pinned reader
  (`agents::helper_reads::RepoReads`), for reading its files with no symlink
  on the way. The test reads the files as Rust tokens and fails the suite on
  any other path.
- **State on disk: `<data_dir>/.local/native/`.** `native.db` is the area's
  own SQLite file, created in place and stamped with `PRAGMA user_version`
  (schema 11). The planner manages this file independently of the main database.
  A file at schema 1 through 9 is brought to 10
  when it is opened, in one transaction that only adds and then sets the
  stamp (schema 2: `runs.own_worktree`, `turn_ends`, `turn_end_at`,
  `told_turn_ends`, `told_unsure`; `driver_turns.carries`. Schema 3:
  `tasks.archived_at`, `archived_by`, the table `task_archive_events` and the
  archive's triggers, below. Schema 4: durable start requests and their indexes.
  Schema 5: `runs.unknown_because`, `last_alive_sight`, `last_alive_at`, below
  under the watcher; a run whose stored `sight` was alive gets that word and
  its `last_seen_at` as its last sighting alive, which is exactly what they
  were. Schema 6: `runs.identity_doubt`, below under the watcher, given to no
  run by the step: the next look writes it. Schema 7: on a run
  `failed_turn_at`, `failed_turn_error` and `recovered_to` (below, under a
  task's turn ends), and `retries`, `retry_at`, `resume_owed`, which nothing
  reads yet; `follow_ups.by_bot_hq` and `projects_native.paused_at`,
  `paused_by`, which nothing reads yet either; and the table
  `turn_end_receipts`. The step to 7 gives each run that has not ended and has
  a turn end counted its cursor at that turn end and one receipt for it, so
  that its record is judged from there). Schema 8 adds eight nullable columns
  on `runs`. `account_dir`, `model_row`, `model_label`, `model_asked` and
  `effort_asked` record the launch selection. `model_seen`, `effort_seen`
  and `model_seen_at` are what the session's own record says it runs on,
  written by the watcher (NULL until the record showed a reply that the API
  answered). Prior runs keep using
  the default account folder. Schema 9 adds `runs.runtime` (`claude_code`,
  the default every earlier run gets, or `codex`; fixed once written), the
  tables `codex_runs` and `codex_turns`, one index and the triggers that keep
  a `codex_runs` row to a Codex run (below, §A Codex worker). Schema 10 adds
  `codex_turns.provisional`; on `codex_runs` the loss of its daemon
  (`lost_at`, `lost_because`, `lost_generation`, `lost_survivors`,
  `lost_continued_by`, `lost_continued_at`) and its newest context reading
  (`context_window`, `context_last_input`, `context_total`, `context_turn`,
  `context_seen_at`); and the tables `codex_turn_outbox`, `codex_run_losses`
  and `codex_commits` (§A Codex worker). The step gives each Codex run's
  turn ends counted and never said (above `told_turn_ends`) an unsaid outbox
  row; those said before get none. Schema 11 adds the tables `reviews` and
  `review_outbox`, the index `reviews_open` and the trigger
  `reviews_end_is_final` (§Review on call); a schema 10 file that already
  has any of them is refused, whole. All intervening
  upgrades and the stamp commit together.
  A file with tables and no stamp is not one this code made (the stamp is
  written with the tables): it is refused. A file at a schema version this
  build does not read is refused as it is, and the area is unavailable in
  that run of the app (another build that reads the same version opens it).
  After the step to 9 a build that only reads schema 8 refuses the file, and
  after the step to 10 a build that reads 9: those are the Codex worker's
  rollback boundaries (going back means the copy of `native.db` taken,
  stopped, before the upgrade; a schema-raising install goes through the
  restart tool's second protocol, which takes that copy). The file is
  used through up to four connections (WAL, a five-second wait for a lock). A
  change begins by taking the writer's place (`NativeDb::begin_writing`,
  `BEGIN IMMEDIATE`) and waits its turn there: a plain transaction that reads
  and then writes is turned away by SQLite at once when another connection
  wrote in between, and no wait is made for it. A plain transaction is opened
  only to read (a project's board, a task's page) and by the schema's own
  making; `tests/native_border_test.rs` holds that. Tables:
  `projects_native`, `tasks`, `runs`, `ops`, `follow_ups`, `copies`,
  `task_archive_events`, `start_requests`, and `driver_turns` and
  `driver_requests`: the project Driver's records, kept with their rows and
  retained since its removal in schema 7. Beside it:
  `checkouts/<project>/` (below), `runs/<run>/` (`settings.json`, a run's
  launch settings, and `report-kept.json`, the copy bot-hq keeps of the run's
  report: "A task's report", below), `hook.sock` (the turn-end hook's socket)
  and `neutral/` (where `claude` is run for what belongs to no project).
- **One owner for the area's life** (`handle.rs`, `Handle<Native>`). The
  area's own start is counted like a command (`begin`). A command is let in
  only while the area is up (`admit`; otherwise `NotNow::{Starting,
  Unavailable, Closing}`), and keeps the area's end waiting until it has let
  go. There is one ending (`shut_down(budget)`), whoever asks and however
  often; it runs as a task of its own. `Native::bring_up` builds in a fixed
  order: the database, the runner, the views, then what the last run of the
  app left is put right, then the hook's server listens, then the worker that
  passes changes on, then the watcher looks. Putting right asks no `claude`
  command before the planner opens (#197, 2026-12-05): the operations that
  need none are settled at once, and the starts whose sessions are looked for
  in Claude Code's list are settled beside the open planner by a worker of
  their own (`Runner::reconcile_starts`), from one reading of each folder's
  list taken for all of them, each under its task's turn; the area's end
  ends that worker first, before the database closes. `Ends::end` ends that
  worker first and then the rest in the reverse order of their start (what
  tries the waiting starts, watcher, the worker that passes changes on, hook
  server, views, database), each within the one deadline. A part that has not ended in time stops the ending there,
  before the database is closed, and the ending is `Ended::Incomplete`,
  never clean. `Incomplete` is no proof that the database is still open: the
  time can also run out while it is being closed. What an ending had to
  leave is still the owner's: it waits, on nobody's time, for whatever was
  under way, and asks the area to end once more when nobody is in it, for as
  long as the runtime lives. The app sees the area out at every way out:
  `RunEvent::Exit` (`see_out_at_exit`) and both signal handlers
  (`see_out_on_signal`). Each gives the ending `EXIT_BUDGET` (6 s) and waits
  250 ms more for its word; then the process goes, with whatever is left.
  **Unix only for now:**
  elsewhere `bring_up` says the area is unavailable (the hook reaches the app
  over a Unix socket), and the planner's screens say so.
- **A project is enabled into a checkout of its own** (`checkout.rs`,
  `native_project_enable`; the repository is read from the project's own
  row). The user's checkout may carry the git hooks bot-hq installs for its
  sessions, and those refuse a push that has no session behind it. Rather
  than change a hook, each project gets a clone of its `origin` under
  `checkouts/<project>/`, and the user's own checkout is never written to. A
  checkout in which git would run a hook carrying bot-hq's managed marker is
  refused (read through git itself, so `core.hooksPath` and a template
  count). **The clone carries native commit hooks of its own**
  (`Checkouts::arm_hooks`, 2026-12-08): `commit-msg`, `pre-commit` and
  `pre-merge-commit` in its `.git/hooks` (one folder every `claude -w` and run
  worktree of it shares; measured: `git rev-parse --git-path hooks` in a
  `claude -w` worktree answers the clone's), marked `managed-by: bot-hq
  native-check` and running the app's own program's `policy-check
  native-commit-msg` / `native-pre-commit` for the project. They screen what
  `task_commit` screens — the message's forbidden words, the content words in
  every line the index adds against HEAD (raw diff, `--text`, hunk-aware), and
  edits to committed `migrations/*.sql` — with no session and no override
  variable, and they fail CLOSED: an error is exit 2, and the hook passes only
  on exit 0 with the line `bot-hq native-check: passed` (an older bot-hq says
  nothing for a subcommand it does not know). Written when the project is made
  known, before every start and every wake/resume, and for every known
  project as the area comes up; a hook it did not write at those names, a
  recorded folder that is not the clone's top with its own real `.git`, or
  any `core.hooksPath` setting (a relative one is read from each worktree's
  own top, where no hook is), refuses the start or wake and is left as it
  is. The message is screened whole, `#` lines included (git keeps them for
  a message not edited in an editor). No `pre-push` (a task may push its own branch); a commit
  style is prose, not checked. The native checkout is never reset, cleaned, stashed or switched to
  another branch: `refresh` fetches, and moves the default branch only as a
  fast-forward of a clean tree that writes over no file of the checkout's
  own. **The clone commits as the user's checkout of the project does**
  (`Checkouts::mirror_identity`; 2026-12-02, feedback #188: a clone with no
  identity of its own committed with the user's global one, and two commits
  had to be re-authored before a public push). When the project is made
  known and before every start, the six keys git makes an author and a
  committer from (`user.name`, `user.email`, and `author.*` and
  `committer.*`, which win over them for one of the two alone), as git
  resolves them in the user's checkout (its own configuration first, then
  the user's global and system configuration, conditional includes counted),
  are set in the clone's own configuration as their one value, changed there
  when they differ, and unset there when the user's checkout resolves none:
  git's `--local` level of the clone only, those keys only (no signing key),
  nothing global, nothing in the user's checkout, which is only read. Where
  the user's checkout sets none of its own, that writes the user's general
  identity into the clone's configuration, where before the clone fell
  through to it. A worktree Claude Code makes under the clone shares its
  configuration, so a task's commits carry what is mirrored, whatever global
  configuration the session's own environment reads and whatever the user's
  configuration gives the project's folder alone. That configuration is the
  clone's, one for all of the project's tasks: a later start's mirroring
  changes what the later commits of a task that is still running carry. So
  the start's answer speaks of its own moment ("As of this start, commits
  carry …"): who git itself says a commit made there is by (`git var
  GIT_AUTHOR_IDENT` and `GIT_COMMITTER_IDENT`; both are said where they
  differ), never one key read back, which says nothing of a key that wins
  over it (EYES 72ccccb5), and where the user's checkout has each part from
  (the repository's own configuration, or the user's git configuration;
  `Identity::words`). A part no configuration sets is said as configured
  nowhere: git made it up from the system account (seen on git 2.50.1: the
  account's own name and `user@host`). Where git will not make one up (the
  user's `user.useConfigOnly`, a host it cannot name), its own refusal is
  passed on ("git would refuse to commit here: …") and the task is started
  all the same. git is run here with the variables a `claude` command gets,
  so what a session's own shell exports on top (`GIT_AUTHOR_NAME`, …) is not
  seen, and wins over configuration as it does for any commit. A clone that
  could not be given the identity is not started from (`identity_failed`).
  Per project: `max_running`, how many of its tasks may run at once (3 until
  the user sets it in the planner: 1 to 12, `Native::set_max_running`),
  and `git_rule`, what its tasks are told about git (`DEFAULT_GIT_RULE` until
  the user says otherwise). The runner reads the limit inside the project's
  turn, where a start or a wake decides by it; lowering it stops nothing.
- **A task is a file; its status is a row.** The file is
  `tasks/<number>-<name>.md` in the project's Context Library: front matter
  (`task:` is the identity, `title:`, `source:`), `## Brief`, `## Decisions`,
  `## Log` (`taskfile.rs`; every byte it does not name is kept). A look
  (`Tasks::sync`, `native_project_look`) makes rows from files: a new file is
  an `idea`. A number two files carry, a file that no longer reads as a task
  file and a file that is gone are the row's `problem`, and nothing is started
  for it; only a look that read every file clears a problem. A status
  (`idea`, `agreed`, `running`, `done`, `dropped`) is somebody's word about
  the task (`status_by`): `set_status` and a start change it, what the
  session does never does, and it starts and stops nothing. One transition
  is refused: back to `idea` while any run of the task has `ended_at IS
  NULL`, whatever its `sight` (tested inside the one `UPDATE`; the start
  asks again whether the task is an `idea` inside its `BEGIN IMMEDIATE` run
  reservation, so a mark and a start racing are serialized and never both
  land). A task that is
  already an `idea` with an unended run is left alone; `agreed`/`done`/
  `dropped` put it right, and the start refuses it (`not_agreed`, then
  `already_started`). Library writes go
  through the bridge's guarded write under the writer's own name (`planner`,
  `driver`) and land only over exactly the text the writer last read
  (`Seen`); reads refuse what the meeting's reads refuse; `driver-boundaries.md`
  is never written.
- **A done task can be archived: organization only** (`archive.rs`,
  `native_task_archive` / `native_task_restore`, the task tools'
  `task_archive` / `task_restore`). Archiving writes `tasks.archived_at`/`archived_by` and
  one line of `task_archive_events` (`archived`, `restored` or `reopened`,
  with who and when), and nothing else: not the task's file, runs, ops or
  messages. Its session, its terminal view and its worktree go on as they
  were, the runner and the watcher never read the archive, and an archived
  task's run counts against `max_running` as before. Each call names the
  project as well as the task; a task of another project is answered as
  `no_such_task`, like one that is not there. **Archived implies done**,
  decided where it is written: the archive's `UPDATE` asks `status = 'done'
  AND archived_at IS NULL` inside `BEGIN IMMEDIATE`, so a stale window or a
  mark landing in the same instant cannot archive a task that is not done
  (`not_done`, nothing changed). The database holds the same for every
  writer: triggers refuse an archived row that is not done
  (`archived_requires_done`), and a change of `status` away from `done` (a
  mark, a start) clears the archive in the same statement and writes a
  `reopened` line with the status's own `status_by` and time
  (`Marked::unarchived` says so to whoever marked). Asked twice is done once
  (`already_archived`, `not_archived`: nothing written). Restore gives back
  the same row (id, number, file, runs). Nothing archives a task by itself.
  The board carries every task with its archive fields and the project's
  `archived` count; the planner's default list leaves archived tasks out
  and `?view=archived` lists them with Restore and a link to the task's page,
  which shows the archive history (`TaskDetail::archive`), and says when an
  archived task's session is not over. The task tools' `tasks_list` leaves
  them out unless `archived: true`, but names an archived task whose session is
  not over beside its list (`archived_with_a_session_not_over`: six at
  most, then how many there are in all and that `archived: true` lists
  them); `task_read` reads one directly with its newest history lines (six
  at most; past that `archive_history_in_all` and where the rest is). A
  no-op archive or restore answers with success and `changed: false`, as an
  unchanged `task_mark` does.

  `tasks_list` reports `places_taken` beside `may_run_at_once`. It uses
  the runner's limit calculation with a fresh look at the sessions, without
  clearing or repairing start markers. A run with no end on record can
  hold no place. If a done or dropped task's session is gone and holds
  no place, its list entry keeps the task id, number, visible title, status
  and run id. `task_read` still gives the details. The separate list of
  archived sessions preserves its archive information.
- **A task's read keeps room for the task's own file** (`task_read`,
  `FILE_FLOOR`, 7 KiB of JSON for the brief and the decisions together).
  The file gets what the rest of the 24 KiB answer leaves; when that would
  be less than the floor, the session's preview is shortened step by step
  (`PREVIEWS`: what it last said, the text of its questions and options;
  never how many there are, nor its messages) and the run says so
  (`shortened_for_room`), and then the archive history's oldest shown lines
  are left out down to the newest one, with `archive_history_in_all`. The
  worst case of every run field, the costliest messages and a long history
  is built in a test (`a_tasks_read_keeps_the_files_room_in_the_worst_case_with_a_capped_archive_history`),
  so the floor does not hang on when the watcher last wrote a run's words;
  the order and the history's trim (`keep_room`) are held by a unit test with
  a tighter floor. The shortened note is added only when a text was cut.
- **One module runs `claude`** (`claude_cli.rs`): `claude --bg -n <name>
  --settings <file> -w <name> -- <prompt>` starts a session, in a git
  worktree that Claude Code makes for it under the checkout
  (`.claude/worktrees/<name>`, on the branch `worktree-<name>`); `claude --bg
  --resume <id> -- <prompt>` wakes one, `claude agents --json --all` lists
  them, `claude stop`, `claude rm` and (for a task's terminal) `claude
  attach`. The prompt is always last, after `--`. The command gets `KEPT_VARIABLES` of the app's
  environment and nothing bot-hq sets for its participants. It runs in a
  process group of its own; one that overruns its time limit is killed alone,
  never its group (the first `claude --bg` starts Claude Code's background
  service, which owns the user's own sessions too); its output goes to files,
  not pipes. **At the app's close** (#197): a command that only reads (the
  list, `claude daemon status`, the API check below) is ended at the area's
  closing word, its own process alone, and answers as one that ran out of
  time; one asked after the word is not begun. A start, a wake, a stop and a
  removal are not ended: each runs to its end as a process of its own, and
  the next start of the app settles it. bot-hq's own time limit bounds such
  a command only while the app runs; once the app has gone, nothing of
  bot-hq's bounds it (no limit after the app's exit is built). A reply is evidence: `read_reply` knows the shapes recorded on
  Claude Code 2.1.322 (`Backgrounded`, `Woke`, `Copy`, `NotTrusted`) and
  calls everything else `Other`, and the list says what happened. The
  feature is a research preview, which is why its commands and texts live in
  this one file.
- **Claude Code's list is the only word on whether a session has a process**
  (`registry.rs`): `sight` is `working`, `idle`, `waiting`, `no_process`,
  `gone` or `unknown`. What cannot be read is `unknown`, never stopped. "No
  process" lets a session be woken, and waking one that is alive starts a
  copy, so it is said only of the stopped row as recorded (full id, its short
  id, a background session, state `done` or `stopped`, no process id, status or wait), and
  only when no other entry of the list could contradict it. A row is a task's
  by its session id alone: the list is everyone's. `unknown` comes with what
  is missing, from the same judgment (`registry::sight_and_why`, `Unclear`):
  `registry_unreadable` (the list could not be read), `row_unclear` (the
  session's own row, read, with its own short id and nothing unreadable
  beside it, shows neither a live process nor the stopped row),
  `session_retired` (that row is exactly the one Claude Code 2.1.330 and
  2.1.331 leave of a session whose worker their service retired after about
  an hour at a prompt: `blocked`, with no process id and no status;
  `registry::retired`. Still not "no process", and nothing is woken from it,
  but there is something to do about it: "A retired session is settled",
  below) or `row_in_doubt` (which entry,
  or which short id, is the session's cannot be told: an entry of the
  session's that cannot be read, any entry that cannot be read or names no
  session, several rows, or a row whose short id is missing or not its own).
- **The runner** (`runner.rs`) makes every start, wake, stop and removal: one
  operation on a task at a time, each written to `ops` before it runs (kinds
  `start`, `resume`, `deliver_now`, `stop`, `remove`, `release`, `attach`;
  states `queued`, `running`, `succeeded`, `failed`, `unknown`). A command
  whose outcome is not known is never repeated on a guess: it stays
  `unknown` until its own answer, the session's own record, or the user's
  word settles it (`reconcile`; `release`, "give it up").
  - **A start** is refused, with the reason written down, for a task with a
    problem, one not agreed or already started, a project at its limit, a
    list that cannot be read, a checkout another task still sits in, or one
    that is not clean and current. Otherwise the run is written down under a
    name no other session has (`bhq-<project>-t<number>-r<n>-<4 hex>`), its
    settings file is written, the session is launched with the task's brief
    as it is in its file at that moment plus the project's git rule
    (`Tasks::brief_at_launch`), and the session is taken from the list by
    that name. A start that was made keeps its run until it is seen, or the
    user gives it up.
  - **Every session starts in a worktree of its run's own**, named as the
    run is. Whatever is at that place already (a folder, a file, a link,
    also one that leads nowhere, or a place that cannot be looked at) is in
    the way: the start is refused (`worktree_in_the_way`) and the reserved
    run is over. That the worktree is the run's own is written down
    (`runs.own_worktree`) once, and only when the list shows the run's
    session exactly there: the folder it names, with every link followed, is
    the real checkout followed by `.claude`, `worktrees` and the run's name
    (`own_worktree_seen`; a start writes it, or a later look of the
    watcher). `runs.worktree_path` stays what it was: where the session was
    last seen at work.
  - **What Claude Code's list says of a session's place, and what it does
    not.** It names the checkout for a session it has only just started or
    woken (its worktree a moment later: about 0.4 s in the starts that were
    measured on 2.1.328), and for a session that has no process, though its
    worktree is still there. So a start keeps the project's turn until the
    list shows its session in its own worktree (`until_placed`, for
    `Waits::placed` at most: 10 s), and whatever is set going next finds it
    there if placement was confirmed. A failed or timed-out observation
    preserves the successful start. A live process uses its listed folder.
    A verified stopped row or a unique row matching the observed startup
    state can use the recorded worktree. An ambiguous listing keeps the
    shared checkout reserved (`in_a_place_of_its_own`).
  - **A wake** is made only when the list shows exactly "no process". A start,
    a wake and the opening of a task's terminal are activations: one at a
    time in a project, within `max_running`, and never into the checkout
    itself while another task's session is there. After one, the list is
    given a moment to catch up (`Waits`).
  - **Only the user asks** for a session to be stopped or removed, for a
    message to be delivered now, for a hold or its end, or for an unsettled
    operation to be given up. A controller asks them with the user's
    powers (`Actor::users_powers`); any other asker is refused in code. A stop that is asked for holds the task first. Three stops are asked
    for by nobody, and hold nothing: bot-hq's own, of a session that is idle
    and was said to be at rest, to wake it with the message that waits ("A
    message for a session at rest is delivered by waking it", below); of a
    session Claude Code's service retired, to settle its row ("A retired
    session is settled", below); and of the session of a task that was
    dropped ("A dropped task", below). Each is on record with what set it
    going (`trigger` in its payload: `at_rest`, `settle_retired`, `dropped`).
    Nothing is stopped to make room for a start. A removal that Claude Code refuses because work would be lost
    is shown in Claude Code's own words, and `--discard-unpushed` is passed
    only on a second, explicit asking, with the token those words name.
    The last thing a removal does before `claude rm` is to keep the run's
    report ("A task's report", below): a removal whose report could not be
    kept removes nothing (`report_not_kept`), and every removal's answer
    says what became of the report, after Claude Code's own words where
    there are any.
  - **A request can be bound to the run it was asked of** (`of`). What the
    window asks about a session carries the run that was on the screen: the
    opening of a terminal always, and a message, a stop, a "deliver now", a
    removal and a giving up whenever the screen showed one. The runner
    compares it once it has the task to itself, and does nothing for another
    run (`run_changed`). A request that names no run is for the run the task
    has then.
- **A start can wait for room** (`deferred.rs`, `Runner::start_when`,
  `Runner::try_waiting`). The user's Start in the planner (and its Retry
  after checkout trust) and the task tools' `task_start` are explicit starts
  that wait for room (`Native::start_asked`, `WhenBusy::Wait`), with no
  further word asked of anybody. A start that is turned away for room
  (`at_capacity`, `checkout_in_use`, `checkout_setup_open`, or earlier
  requests of the project that wait: `queued_behind`) becomes a pending
  `start_requests` row, in one change with the refusal of its operation
  (whose outcome names the request), with its asker and its model and
  effort. Every other refusal is as before, and a held task's start does not
  wait (the hold is the user's brake on what bot-hq does by itself), nor is
  it put behind the starts that wait: with room it starts, as before. No
  operation that failed earlier, and no task because it is agreed, ever
  becomes a request. A task has one open request at most; asking again gives
  that request's word (`already_waiting`).
  - **States.** `pending` (nothing launched; cancellable) → `claimed` (its
    start operation `claim_op` was written in the same change; the launch is
    that operation's) → `settled` (`started` or `not_started`, as the
    operation settled), or → `uncertain` (the operation's outcome is not
    known) → `settled` when the runner settles the operation (by the run's
    name in Claude Code's list, or the user's "give it up"). `pending` →
    `cancelled`, or → `settled` with no claim: `superseded` (the task got a
    run otherwise: written in the change that reserves that run, so a
    request never launches a task a second time) or `stale` (the task's
    status, hold or problem, its project or the project's checkout changed
    while it waited, or its brief cannot be launched from; the code says
    which). A pending request is never ended by its age, by app downtime, or
    by any number of looks that could not be made. The rows are the
    history; the task's page lists them.
  - **The claim.** The area's server (`deferred::serve`, ticking at the
    watcher's pace, started after `reconcile`, stopped before the watcher
    at the area's end) tries each project's first pending request whose look
    is due. Inside the task's turn and then the project's activation turn
    the runner asks everything again (above), then the setup, the list and
    the room, then reads the brief from the task's file as it is then; and
    only then claims, in one `BEGIN IMMEDIATE` change that inserts its start
    operation and moves the request from `pending` only if it is still
    pending, still first in its project, of the same project and checkout,
    its task agreed or running, not held, with no problem and no run. The
    launch follows with the same steps as any start (`launch_from`), inside
    the same turns. A claim is spent once: whatever its launch comes to, the
    request is never launched again; an unknown outcome is never repeated,
    and the planner and the task tools show it as not known. A launch that breaks
    off in bot-hq (an error) settles its operation at once from what is on
    record (`cut_short`, as `reconcile` would). A claim the app went away
    under before its launch is settled by `reconcile` (the start "was written
    down and never made") and so the request as `not_started`; one whose
    launch may have left is `uncertain` until its session's name settles it.
  - **Bounded polling: how often, never how long.** One look per project
    per round, at its first request only, and only when due; after a look
    that finds no room or that could not be made, the next comes after a
    pause that doubles from 5 s to 30 s (`pause_after`). A round that has
    nothing to follow and nothing due only reads. A new limit and a stop,
    removal or giving up in the project bring its next look forward
    (`nudge`). Oldest first in a project; an explicit start goes behind the
    requests that wait already. Room is the project's, so the first request
    waits for nothing a later one would not; what is wrong with one task
    alone settles that request. Projects are tried side by side (a round
    ends when each project's try has); a cancel names its project.
  - **Cancel.** One conditional statement: whichever of a cancel and a claim
    lands first is the one. The user, and a controller with the user's
    powers (`task_start_withdraw`), cancel any request of the project. A claimed request is not cancelled, and
    nothing launched is undone; cancelling touches no run, worktree, view or
    conversation.
  - **What is not done.** No session is attached, woken, resumed or stopped
    for a waiting start; a
    client left in the view of the task's last run is left as it is (a start
    made at once ends it first). The waiting start runs under its asker's
    own name and goes through every check a start of that asker's does;
    there is no separate permission to start that could be withdrawn in
    between.
  - **What makes room, and what does not.** A place is held by every run
    of the project that is not over whose session the list shows alive
    (working, idle or waiting), or whose state cannot be told, or that was
    set going a moment ago, is open in a view, or has a wake or an opening
    not settled (`others_in`). A session that has ended its turn and that
    the list shows idle, with a process, holds its place for as long as its
    process lives: idle is not at rest (that is the turn-end hook's word
    that nothing is in flight or scheduled, kept in memory and fenced by the
    run's generation), and a session at rest, or a task marked done, is no
    proof that nothing remains for it. Room is made by the process ending
    by itself, by the user's Stop or Remove, by a higher limit, or by the
    one stop below; a delivery at rest stops and wakes a session again in
    one activation, and "give it up" frees no live session.
  - **The limit is on tasks in progress, and nothing is stopped to make
    room** (`Runner::others_in`; changed 2026-11-24). A session counts
    against its project's limit when its task is not finished with (not
    marked done or dropped), whatever the session is doing; a finished
    task's session counts only while it is at work (working, or waiting
    for a person), in a state the list does not tell, about to be set going
    by bot-hq itself (a wake that is not settled, a start or wake made a
    moment ago), or asleep with an opening in a terminal that is not
    settled, whose client may still launch its worker. A finished task's
    session that is idle, asleep or retired holds no place, with its
    terminal open or not. So the limit is on what bot-hq starts and wakes:
    a session its user types into counts from the next look on, while it
    works, and the project can be one over by the user's own hand until
    that turn ends. A session is counted again by the wake that would set
    it going, which asks the same of the others. The checkout's own rule is
    apart: a session that is alive in the checkout itself, finished task or
    not, keeps every other task out of it. Marking a task done or dropped
    brings the project's waiting starts forward (`Native::mark`), and so
    does a session seen idle, retired, asleep or gone
    (`deferred::may_make_room`).
    Until 2026-11-24 an idle session of a done task held its place, and
    bot-hq stopped one to make room for a waiting start (`trigger`
    `make_room`, 2026-11-23). That left a place held whenever such a
    session could not be stopped (its terminal open, no word of rest after
    a restart of the app, a row that did not say), and is gone. The stops
    it made stay on record, and a request still lists them (`room_stops`).
  - **The line keeps its order.** A request whose look could not be made
    keeps its place and the line's order: the cause (the list, the
    database, the project's files) is not known to be its task's alone. Its
    reason is on view, and it can be cancelled. A claim that its own
    statement turns away is looked at again on its pace (`rechecking`); a
    try that panics is a look that failed, and the server goes on; a launch
    that panics after its claim settles its operation as one that broke off
    (`cut_short`).
  - **Views.** Only a start made at once, about to launch, sees out what is
    left of the view of the task's last run (`end_last_view_held`, inside
    its turns): a start that waits for room, or is refused, ends no view,
    and neither does the later launch of a claimed request.
  - Schema 4 stores deferred launches in `start_requests`. Each task can have one open request, and each launch operation can claim one request. The upgrade preserves archive history and existing run identities. A pending request for a task marked done is refused when the scheduler next checks eligibility.
- **Committed local main as a task base.** A project may set
  `bothq.taskBase=local-main` in the registered user repository's local
  Git config. At start the runner reads its committed refs/heads/main there,
  fetches that commit by its id, verifies the clone holds it and fast-forwards
  the clean native main under the normal checkout guards. The run records the
  SHA. The checkout is read and served with a review's git settings
  (`review/bring.rs`): no hook, file-system monitor or other program its
  configuration names runs, and the user's and the system's git configuration
  are not read. A checkout git trusts only through `safe.directory` there is
  therefore refused, and so is a partial clone that lacks an object of the
  commit: nothing is fetched to fill it. The fetch needs git 2.29
  (`--no-write-fetch-head`).
  Launch settings select Claude Code's `worktree.baseRef=head` so the task
  branches there even when origin/main is older. The native checkout keeps
  its fetch origin but gets a disabled origin push URL and a local-only
  publication instruction. This blocks ordinary origin pushes; native tools
  run under the user's own harness permissions. The user's checkout is
  never switched or pushed. A conflicting push override or a second remote
  in the native checkout stops launch. An unset task base uses the existing
  remote-default path. The disabled push URL remains until deliberately
  reconfigured; changing a base preference never silently enables pushes.
- **Saved models and account folders.** A controller may give `task_start`
  one of `model_id` (a saved row) and `model` (a Claude model name), with
  optional `effort`. A saved row must use Claude Code with its account's
  sign-in, a usable model name and an existing config folder when one is
  specified. Gateway credentials, custom CLI settings and Codex rows are
  refused before reserving a run. A queued start resolves the row again
  when room opens and reports a deleted row or changed model or account.
  The start records the request and resolved choice in its operation.
  Every later command takes its folder from the run, including service
  status, stop, wake, attach and removal. The default uses Claude Code's
  usual environment. Each folder's list is read on its own and kept apart
  (`Lists`), and only where it is evidence: a run's session is listed under
  its own folder alone. An operation on one run (stop, drop, Pause's stop,
  Resume's continue, removal, release, Deliver now's stop, and seeing a
  start, a placing, a wake or a stop through) reads that run's folder alone
  (`Runner::listed_in`), so another folder that cannot be read, or is slow
  to answer, takes none of the time the operation is given. A look at a
  project's room (a start, a waiting start, a wake, a terminal that wakes,
  the setup terminal's checkout check) reads the folders of the project's
  runs that have not ended and the folder a start would launch under
  (`Runner::listed_for`): capacity spans accounts within the project. A
  folder whose list cannot be read stops only what depends on it
  (`f560e60a`): each run under it that has not ended holds its place in the
  project's room and is taken to be in the checkout (a refusal for room it
  takes part in names that folder), and every operation on such a run
  answers that its session is not known; a start under such a
  folder is refused before anything is reserved (a waiting start waits),
  for the session it would make could not be seen there. A folder that does
  not answer can hold such a look up to the command's time limit (20
  seconds), so the folders that did answer are read again once it is given
  up on, and nothing is woken, or let into the room, on what they showed
  before (`Lists::of_fresh`). Session identities
  and copies are checked only in the run's own list. The watcher reads the
  default list, each folder in use and, during the late-worker observation
  window, accounts whose last run recently ended, all at once at each look:
  a folder that does not answer holds that look up to the command's time
  limit (20 seconds). Each folder is kept apart: a folder that cannot be
  read makes the look incomplete and the sessions under it not known, while
  the others keep their own sightings. Once the lists could not all be read
  twice running, a session under a folder that was not read no longer
  quickens the looks; with nothing else to follow they slow to the quiet
  pace. The watcher reads records and hook hints under that account's
  `projects/` folder.
- **Launch settings and the turn-end hook.** A task is started with a settings
  file (`launch.rs`): the user's untracked `.claude/settings.local.json` of
  their checkout, whole, plus one `Stop` hook after any of their own. Nothing
  is written into the repository or into the user's Claude Code settings.
  The hook is the binary's own arm `bot-hq native-hook turn-end --socket <p>
  --run <id>` (`hook.rs`; taken in `main.rs` before any window). At a turn's
  end it asks the app over the Unix socket (`HookServer`) whether a follow-up
  waits. If one does, it prints the `Stop` hook's "do not stop" answer with
  the follow-up as the reason, and the session carries on in the same
  process. A failure before it writes (no app, no socket, a refusal, a slow
  or unreadable answer) prints nothing; a failure while it writes may have
  printed part or all of the answer. The exit code is always 0. It reports
  back `printed`, `not_printed` (only when it never began to write) or
  `unknown` (a write was tried and failed).
  Limits: the app answers at once, the hook waits `ANSWER_WAIT` (25 s) at
  most, Claude Code's own limit for it is 30 s.
- **A turn's end is counted on its run, and said to whoever watches.**
  When the hook asks and no message is taken, the turn's end is counted on
  its run (`runs.turn_ends`, `FollowUps::heard`), the hook's question is
  answered at once, and, once the answer is written, the count is said to
  whoever the app named (`native::area::Config::turn_ends`, `counted_by`):
  the control-event journal, for a watching controller (§A classic
  session's controller in the planner). A task on hold, or with its
  terminal open, is counted too, and what the question is answered with in
  the end changes nothing of the count. (Until 2026-12-02 such a turn end
  was offered to the project's Driver while the hook's question was held
  open, up to 20 seconds; the Driver was removed, and no question is held
  open now. The hook still carries the session's last message, which the
  app no longer reads.)
  - **A turn end that leaves the session's own work in flight is held
    back.** Claude Code names what is in flight at a turn's end
    (`background_tasks`, `session_crons`): a session that waits for its own
    background commands ends a turn each time one reports (twenty in 46
    minutes on 2026-11-24, each a word of nothing new). Such a turn end is
    counted and receipted like any, and a message that waits is handed over
    by its question like at any turn's end; but it is not said at once. The
    hold is in memory (`FollowUps::hold_turn_end`), and is made only where
    somebody is told of counted turn ends: it begins only when every earlier
    turn end of the run is on record as said, and this one is not
    (`told_turn_ends`: saying a turn end puts the run's newest count there,
    in the one statement that reads it; `told_unsure`: a count the project
    Driver of earlier builds kept), or when earlier ones are untold and no
    hold is on record for the run (a restart lost it, or a say failed:
    nothing else would say them); and its first deadline stands
    (`TURN_ENDS_HELD`, ten minutes: a later such turn end neither pushes it
    out nor begins a new one). It ends when the run ends a turn that names
    nothing in flight, or does not say (said at once, as any); when a turn
    of the run is ended by an API error, or a turn end of it is found that
    no hook reported (released, and said; an API error no newer than the
    counted turn ends is released only); or when it runs out, which the
    watcher says once, by the run's newest count. After a restart nothing
    is held. The cost: a watching controller hears of such a session's
    progress when its hold runs out (ten minutes), or with the run's next
    turn end that is said at once (above). Once what was held is said, the
    run's next turn end that leaves work in flight begins a hold of its own.
  - **A turn end no hook reported is counted from the session's own
    record.** A hook reaches nobody while the app is not running (a restart)
    or its socket is not there. Claude Code writes a turn's own row
    (`turn_duration`) into the session's record all the same, and writes it
    after the turn's `Stop` hooks are through (seen on 2.1.331: 0.006 to 20
    seconds after bot-hq counted the hook). So a row that can be read has
    its hooks behind it. Each counted hook leaves a receipt
    (`turn_end_receipts`: the run, the prompt id the hook named, the time),
    written in the change that counts it. The watcher, at every look that
    reads a record, holds each such row later than the run's cursor
    (`runs.recovered_to`, the exact time of the newest row judged) against
    the receipts (`FollowUps::judge_turn_ends`): a row is **heard** when a
    receipt written at most 120 seconds before it and not after it stands,
    of the row's prompt (or with no prompt on either side), with nothing
    between the two that shows the turn went on after that hook (a row of a
    `Stop` hook's reason in the record, or a message claimed at a turn's
    end); any other row is **counted**, as a hook's is, said as a change
    (`What::TurnEnds`) and said to whoever is told of counted turn ends,
    as a hook's is. Every receipt written up to a judged row is
    removed and the cursor moves in the one change, so nothing is counted
    again by a later reading or after a restart. A run is written down with
    its cursor at its first moment. Limits: a counted hook whose message,
    claimed while its question was open, is not known to have arrived, and
    a turn's row written more than 120 seconds after its hook, can each be
    counted a second time (twice in doubt, never lost); a run that has
    ended is not judged; a run of an earlier build with no turn end counted
    gets its cursor at its first judging, and nothing before it is counted.
  - **A turn that an API error ended is a turn end too, and is known from
    the record.** Claude Code runs no `Stop` hook for it and writes no
    `turn_duration` row (2.1.331): it writes one row in the session's own
    name (`isApiErrorMessage`, with its word for the error: `server_error`
    seen; `overloaded`, `rate_limit`, `authentication_failed`,
    `billing_error`, `invalid_request`, `model_not_found` read in the
    program), and the session sits idle with its process. While that row is
    the last of the conversation in a record read to its end, the watcher
    keeps it on the run (`failed_turn_at`, `failed_turn_error`;
    `What::FailedTurn`), counts it as a turn's end once (when it is later
    than `turn_end_at`) and says it as above; it is taken away when
    anything follows it. The planner shows the session as "Stopped by an
    API error", and `task_read` shows `last_turn_failed`. **bot-hq does not stop such a session for a waiting
    message**, also when an older turn end had said it was at rest: Claude
    Code names no background work for a failed turn, so nothing says a stop
    would end none. What was known of the session's rest from before that
    turn is taken away when the error is read, with any claim on it that has
    not acted yet (`Rests::turn_failed`, by the word's time against the
    error's), so that only a turn end heard after the error allows a
    delivery at rest again. The message waits and says so; it goes with a
    wake once Claude Code retires the idle worker about an hour later
    (settled as any retired session), at the session's next turn end if work
    of its own brings one, at once with the user's Deliver now, or once the
    API answers again, below. The
    user's Stop is no delivery: it holds the task, and a message goes after
    the hold is released. A failure is seen at the look after its row is
    written, not at the instant.
  - **Once the API answers again** (#189, 2026-12-05; the DRIVER's decision
    under the user's rule that a session is stopped for a message only at
    rest). For a failure whose error passes (`server_error`, `overloaded`,
    `rate_limit`), with the task running and not held, its project not
    paused, no view open and a message waiting, bot-hq checks whether the
    API answers (`ClaudeCli::probe`, `claude_cli::argv_probe`: `claude -p
    --safe-mode --no-session-persistence --tools "" --output-format json`,
    one fixed one-word prompt, on the task's own account and on the model
    its record last reported, else the one its start asked, else the
    account's default; it writes no session and nothing of its reply is
    kept but whether it was an error and the error's word). The checks are
    at 1, 2, 4, 8, 15, 30 and 45 minutes after the error, seven at most for
    a failure, made by the watcher (`watch::Kind::Probe`) and kept in memory
    (`FollowUps::api_checks`): the times that passed before an app began are
    passed over, never caught up, so a restart of the app never adds a check
    to a failure; `task_read` tells the times behind (`done`) from the
    checks this app made (`made`). **Cost:** each check is one
    request of the task's own account, about $0.0075 on Opus when measured
    (December 5), so at most about seven times that for a failed turn. On a
    pass, under the task's turn and right before the act, bot-hq stops the
    session and wakes it with the message (a `deliver_now` of the message's
    sender, payload `{"trigger": "api_answers"}`) only if (1) the last
    ordinary turn end before the failure said "at rest", as this app heard
    it, bound to that turn by its prompt (`Rests::rested`); (2) the
    session's record, read strictly (`transcript::failed_turn_stretch`, its
    last 8 MiB), holds nothing from that turn end to the error row but
    prompts, hook reasons and retry notes, and still ends at the error that
    was checked: the failed turn used no tool; and (3) nothing else holds
    the message back: the same failure stands, the task runs and is not
    held, the project is not paused, no view is open, nothing is unsettled,
    a message waits, and the list read anew shows the session idle under its
    own short id, as for a delivery at rest. All of it is asked again once
    that list is read and the try written down, right before the stop: the
    record must show the same turn end and the same error row (time and id)
    again, and nothing may have happened to the run since before the first
    proof. When (1) or (2) is not shown,
    nothing is stopped: the wait words and `task_read`
    (`last_turn_failed.api_checks`) say so and why, Deliver now delivers,
    and a controller is told once for the failure (`native_api_answers`,
    below). A counted turn end names the first check in its detail when one
    is due.
  - **A message of bot-hq's own.** A follow-up that nobody typed, stored
    with its reason (`follow_ups.by_bot_hq`: `resume_after_pause`,
    `continue_after_api_error`) under whoever asked for what led to it (the
    actor its wake is journaled under), queued as a part of the change that
    is the reason for it (`FollowUps::enqueue_own_within`), in fixed words
    (`followups::Own`). Its session reads `[follow-up … from bot-hq itself,
    not the user]` (a third `hook::Sender`); the planner and `task_read`
    show it as bot-hq's. Such a message only tells a session to
    go on, so it is for a session that nothing else sets going: it is taken
    only for a wake, never at a turn's end; it is taken back, where it still
    waits, when the session ends a turn and when somebody queues a message
    of their own (which is what the session is told instead, with no
    "continue" behind it). One that has left keeps its record.
  - **Continuing after an API error, with nobody there.** For a run whose
    failed turn stands, every look asks whether bot-hq's own continue is to
    be queued (`FollowUps::continue_after_failure`, one change): the error
    is one that passes (`server_error`, `overloaded`, `rate_limit`; the last
    two read in Claude Code's program, not seen), the task is running and
    not on hold, its project not paused, no message of the run is queued,
    claimed or uncertain, none was queued for this failure yet
    (`runs.retry_at` is the failure's time), and fewer than eight in a row
    (`runs.retries`, set back by any turn end of the ordinary kind). It
    stops nothing: it goes like any message for such a session, so in
    practice when Claude Code retires the idle session about an hour later,
    or with the user's Deliver now. It is taken back when the session's
    record goes on.
  - **A project's pause** (`Runner::pause`, `Runner::resume`; the planner's
    Pause and Resume, "Pause all" on the Projects screen, the task tools'
    `tasks_pause` and `tasks_resume` for one project). The pause is
    written first (`projects_native.paused_at`, `paused_by`). While it is
    set, in that project: no start (one that may wait waits as a request),
    no wake, no delivery at rest, no settling of a retired session, no
    Deliver now, no terminal opened, no waiting start launched, and no
    message handed over by any claim (the claim's own statement reads the
    pause). Each of these asks inside the project's one-activation turn; the
    pause, serialized with any resume by a lock of its own, takes every live
    task and then that turn, so a launch that was in flight is through and
    is stopped with the rest. Each session that is alive is stopped as Stop
    does it (its terminal closed first, `claude stop`, seen with no process)
    but with no hold on its task, journaled as a `stop` with `trigger:
    pause`. What it was doing at the last look before the stop is written
    on its run in the same change as that journal row (`runs.resume_owed`:
    1 working, 2 waiting for an answer). A session is called stopped only
    on evidence: the stopped row (not one that was set going a moment ago),
    or what a retirement leaves once it is settled with Claude Code's own
    stop; no row, a row that says neither, a terminal whose client stays,
    anything unsettled: not confirmed. The answer names each task; "quiet"
    is of the native tasks of that project only. **Resume** takes the pause
    off and tries each task; what a marked run comes to is decided by every
    pump of its task, the watcher's included (`Runner::continue_owed`): its
    mark is kept, and why is shown as why the task waits, while the list
    does not tell of its session, its pause's stop is not settled, or its
    task is on hold; once the session is seen stopped, bot-hq's own message
    is queued and the mark cleared in one change (once); a session seen
    alive was not interrupted, and a message somebody sent it meanwhile is
    what continues it: the mark is cleared with nothing queued. "Pause all"
    pauses every enabled project and answers for each as it sees it now, one
    that was paused already included (it keeps its own pause, and is
    stopped again where something is still alive); "Resume all" resumes
    what "Pause all" paused and leaves a project paused by itself.
    A pause ends commands the sessions have running, an idle session's too;
    a resume does not bring them back and wakes no session that was idle.
    Not part of it: classic sessions, and a session somebody attaches to
    outside bot-hq.
- **A task's report is read from its run's own worktree, and from bot-hq's
  copy once the worktree is gone** (`report.rs`; the task tool
  `task_report`, and `report` beside the run in
  `task_read`). The report is the one file `REPORT.md` in the root of
  one run's own worktree: the run is named, and nothing is taken to be "the
  run the task has now". The path is built anew from the project's checkout
  and the run's name; what is on record (`runs.own_worktree`) has to be
  that path, and the checkout a folder of the area's own `checkouts/`. The
  file is reached by a walk down from `checkouts/` through handles that
  follow no link (`library::pinned_look`, over the classic pinned reader):
  a link at the project's folder, at `.claude`, at `worktrees`, at the
  run's folder or at the file refuses the read. Whether the task's file is
  for an agent's eyes is asked first, before the run is looked up and
  before anything of its report, its size included. One reading is one
  text: the whole file (256 KiB at most) is taken at once, made safe
  whole, and only then cut into pages; its `revision` (16 hex of the
  SHA-256 of the made-safe text) is named by every page after the first,
  and a report that was written again in between is refused. Each case is
  said as its own word (`read`, `missing`, `unavailable`, `not_a_file`,
  `oversized`, `unreadable`, `withheld`), and no words name a place on the
  machine.
  - **A copy is kept with the run** (`report::Store`; the runner holds the
    one there is). It is the made-safe text of one reading, with its
    revision, the file's size and the time of the reading, in
    `runs/<run>/report-kept.json`: for the user alone, written whole beside
    the copy before it and then moved into its place. A keep's look and its
    write are one step under one lock, so two keeps of a run never
    interleave: the copy is always of the later look, and a turn-end keep
    that was on its way while a removal took its last copy cannot write an
    older text, with a newer time, over it. It is taken at four
    moments: after the watcher's look that finds a turn of the run ended
    (reported by the hook, counted from the record, or ended by an API
    error); when the task is marked done or dropped; as the last thing a
    removal does before `claude rm`; and once after the app has come up,
    for every run there is, ended ones too, the newest first, a few at a
    go (`watch::Pace::keep_batch`, `keep_pause`), beside the looks and
    ending with the watching. A keep looks at the place the run's worktree
    has under the checkout whether or not that worktree is on record: a
    removal takes the folder away either way.
  - **What a keep comes to is told apart** (`report::Keep`). What is not
    read as a report (too large, no text, a link in the way) is not kept,
    and leaves an earlier copy as it is. A look that failed, a checkout
    that is no folder of `checkouts/` or is not on record, and a copy that
    could not be written are a keep that failed, never "there is no
    report". After a turn's end, at a mark and after the app has come up
    that is logged and changes nothing else. A removal waits for it:
    nothing is removed, `claude rm` is not run, and the removal can be
    asked again.
  - **What is shown** (`Store::read`, the one way a report is read for a
    caller): the worktree's file while anything is at the report's place
    (a look there that failed is said as `unreadable`, and not answered
    from the copy); the kept copy when the worktree or the file in it is
    gone, or the run has no worktree that can be named. An answer says
    which (`source`: `worktree` or `kept`) and, for the copy, when its
    text was read (`kept_at`). A copy is read as carefully as a report:
    no link is followed on the way to it, it has to be the text its own
    revision names and carry a time, and it is made safe again. A copy of
    the same text has the same revision, so pages begun on the worktree's
    file go on in the copy.
  - **Not kept:** what a session writes after the last keep, when its
    worktree is then taken away outside bot-hq; and the reports of
    worktrees that were removed before this was built.
- **A follow-up is never sent a second time on a guess** (`followups.rs`):
  `queued → claimed → accepted | uncertain`, or `cancelled` by the user. Two
  routes carry one: a turn's end through the hook, or a wake of a session
  that has no process. Whichever takes it claims it first, durably, in one
  statement, before anything leaves, and neither route offers a claimed
  message again. A claim goes back to the queue only on proof that nothing
  left, and only once per message (`MAX_OFFERS`): the hook's own "not
  printed", a wake whose command was never run, or one that Claude Code
  refused before anything started (`NotTrusted`). This is a promise about
  what bot-hq sends, not about what arrives. Whether a message arrived is
  read from Claude Code's record (below); when that cannot be told, the
  message is `uncertain` and the user decides. Among the messages that still
  wait, the oldest goes first, and one that is sent again waits in the place
  of the one it replaces (`in_place_of`); a message that has left has left.
  Nothing is claimed while the task is on hold, while its session is open in
  a task's terminal, or while a wake, a stop, a removal or a "deliver now" of
  the session is under way or unsettled. "Deliver now" (the user's) stops the
  session, waits a bounded time for "no process", and wakes it with the
  message. A message for a session the list says nothing certain of is kept,
  and why it waits names what is missing (the `Unclear` code and words); it
  goes at the session's next turn end if the session is alive after all and
  has one (a turn end's claim does not look at the list), or with a wake,
  claimed once, once the list shows it stopped as recorded, each by the
  rules above, hold, view and activation lock included. Deliver now, a stop
  and a new terminal are refused on that evidence in the same words, and
  wake or claim nothing (a refused Stop still puts its hold on first, as
  every stop the user asks for does). **What is refused is not offered**: `runner::refused_on`
  names, from a run's recorded `sight`, `unknown_because` and
  `identity_doubt`, what the runner refuses whoever asks (`gone` and
  `unknown`: Deliver now, Stop, a new terminal; `unknown` other than
  `row_unclear`: a removal too; `session_retired`: none, since each remedy
  settles that session first, unless the short id it goes by is in doubt,
  and then all four); the board passes it as `RunView.refused`,
  the planner leaves those buttons out and says why, and the task tools
  show them as refused now. **Whether a
  session is alive and what may be done to it by its short id are kept
  apart** (follow-up of 2026-11-24): `claude stop`, `claude rm` and
  `claude attach` take the short id alone, and a certain sighting is
  recorded as it is beside what puts that short id in doubt (a session
  seen alive beside any entry that cannot be read, or whose row's short id
  is missing, is not its own, or is not the one the run recorded; one seen
  with no process beside another session's entry that cannot be read;
  either beside another session's row with the same short id). One judgment, `registry::own_short_id`, is the
  runner's gate (`own_short`) and the look's record of it
  (`registry::identity_doubt`, `runs.identity_doubt`, `<code>: <words>`):
  `short_id_in_doubt` refuses, of a session seen alive, all four (Deliver
  now and Stop stop it by its short id); of one with no process, a new
  terminal and a removal (a wake goes by its full id, and a stop finds
  nothing to stop; its answer, which names a short id, is read as ever,
  because "no process" is said only of the session's own row under its
  own short id, which is what the run recorded with the full id at its
  start, so only an entry that cannot be read or another session's row
  with the same short id can stand beside it); beside its own row that
  does not say, a removal too.
  `attach_in_doubt` (`registry::attach_could_mean`: another session's
  name or id holds the short id, which `claude attach` could take for
  part of a name) refuses a new terminal alone. The session is still shown
  alive, or asleep, with the doubt beside it; its refusals and the page
  say what is in doubt, and that each comes back once the short id is
  beyond doubt. A message for it goes at its next turn end; one for a
  session at rest is not stopped to be woken while the doubt stands, and
  the word of its rest is kept for when it goes. The pump reads the list
  itself and may see other than the look that asked it, and so may the
  pump of a message's own sending: a wait the doubt shapes (an idle
  session's) is answered `short_id_in_doubt`. Why a message waits, as
  stored, is asked about again in time when it was written by another than
  the watcher's own last asking (a message's own sending: once, after which
  the watcher's answer stands; an answer of the watcher's own that could
  not be written down leaves the words before it, which are no other's),
  or, for as long as it does, when it says otherwise than a look sees
  (Deliver now refused for a doubt the look does not see, or for another
  than it sees; Deliver now offered beside a doubt it sees, a sight it
  cannot tell, or a session it sees gone; the session gone while the look
  lists it). Beside the answers that are asked again in time anyway,
  nothing else is: words that agree with the look stand, and a doubt's
  coming or going asks again by itself. Not covered: a message's own
  sending whose words the watcher's answer then overwrites with the words
  the page had before, within one asking, leaves the page with the
  sending's words until the next change is said (both reads would have to
  differ in that moment). A runner test asks each
  remedy of each kind of evidence, these included, and checks the answer
  against `refused_on` (`what_is_left_out_on_a_sight_is_what_the_runner_refuses_on_it`).
  **A task's terminal** follows the same evidence: a new terminal of
  a session the list says nothing certain of is refused before anything of
  an opening is written down (no `attach`, no view, no client), in words
  that say what is missing and that it can be asked for again once the
  list shows the session alive or stopped (an opening that wakes keeps to
  the limits any wake keeps to); the task's page says the same where the
  button would be, also in place of "Open it again" under an ended client.
  A new terminal of a session whose short id is in doubt is refused the
  same way, with what is in doubt, and offered again once the short id is
  beyond doubt. A terminal whose client still runs is shown again
  whatever the list shows, so one that is open stays usable, and its
  client is not started twice. Once the list shows the session again, the
  terminal opens on the run's own session as before (a wake when it is
  stopped, under every rule of an opening, and no wake of a message
  beside it). **A retired session is settled** (`Runner::settle_retired`;
  2026-11-24). Claude Code's service retires a worker that sat at a prompt
  for about an hour (its log: `bg retire <short>: idle-prompt`), and after
  a turn that an API error ended a session sits at exactly such a prompt.
  The row it leaves (`session_retired`) does not prove that no process is
  behind it, and nothing is woken from it. A stop needs no such proof:
  `claude stop` on a session with no process only marks its row stopped
  (measured on six sessions, 2.1.330 and 2.1.331), and on one alive at a
  prompt it ends the process; either way the conversation and the worktree
  are kept. So when a message waits for such a session (and a wake would
  not be held back by the limit, the checkout, a hold or a view), when the
  user asks for Deliver now, Stop or its terminal, or when its task is
  dropped, bot-hq tells it to stop, on record as a `stop` of whoever's
  request it serves with the payload `{"trigger": "settle_retired"}`, and
  goes on from a list read anew: the stopped row is woken as any is. It is
  asked only of that exact row under a short id beyond doubt, read again
  right before the stop, and not while a view, an opening, a wake or a
  start made a moment ago may be setting the session going. **The tries
  are on a schedule** (#185, 2026-12-05): a try that did not settle it is
  made again 1, 2, 4, 8, 15 and 30 minutes after the one before it,
  seven tries at most (`SETTLE_TRIES`), and the wait words say when the next
  is and which it is; then bot-hq stops trying, and Deliver now tries at
  once whenever it is asked. A stop whose answer is not known holds
  everything back as any stop does, and is never sent again: bot-hq looks
  at the list for what became of it 1, 2, 4, 8, 15, 30 and 60 minutes after
  it ended, and settles it when the list shows the session stopped since
  (`stopped_since`) or the service down (`service_down`); a session is
  woken on the service's word only as any retired one would be (no opening
  or wake unsettled, none made a moment ago). The stop's time and words
  are kept as they are when the app starts again, so its looks go on from
  it. Deliver now gives such a stop up (after the same look, and not while
  an opening or a wake is unsettled) and settles the session at once; its
  confirmation in the window and its answer say that a stop given up, if it
  still arrives, stops the session again (`GIVEN_UP_STOP`). An operation of
  another kind that is not settled is still refused, with the way out
  (Give it up). What is left to chance
  is a terminal attached to the session from outside bot-hq at that
  moment, which is cut off. **When the service is not running.** It runs on
  demand and, in its own help's words, "exits once no client is connected
  and no background session is running": the morning after, every session
  is retired and a stop reaches nobody. After a stop that settled nothing,
  `claude daemon status` is asked (`claude_cli::read_service`); when it
  says `not running` with `0 in roster.json`, as recorded, the stop is on
  record as `service_down` (reached nobody, none on its way) and the
  retired session is woken as it is, on that word alone; the wake starts
  the service again, and a copy would be caught as for any wake. A status
  with a worker left in the roster, or one that does not answer, is not
  that word. What `claude stop` itself prints with the service down was
  not recorded; nothing is read from it. **Still not recovered by itself:**
  a session whose row is `row_unclear` in any other shape, or in doubt.
  **A dropped task** is sent nothing: the statement that takes a message
  refuses a dropped task on every route (`followups::NOT_KEPT_BACK`), so a
  turn that ends while its session is being stopped is handed nothing; and
  marking a task dropped tells its session to stop when it has one that
  runs or was retired (`Runner::stop_dropped`, payload `{"trigger":
  "dropped"}`, no hold; run, worktree and conversation kept). The mark's
  answer says what became of it (`Marked.session`). A message that was never seen to arrive can be sent again (a new
  message, in the old one's place in line) or dropped. Text is at most
  20,000 bytes; its mark in the session is `[follow-up fu-<12 hex> from …`.
- **A message for a session at rest is delivered by waking it** (`rest.rs`,
  `runner.rs::pump_once`). A session that has ended its turn and is alive
  takes a message only at its next turn end, and one that is done has none
  coming. So the pump stops such a session and wakes it with the message,
  asked for by nobody, when all of this holds at the moment of the act:
  its last turn-end question named nothing in flight and nothing scheduled
  (`TurnEnd::in_flight`, `scheduled`: the lengths of `background_tasks` and
  `session_crons` in the Stop hook's input, both given and both empty), and
  that word still stands; Claude Code's list shows it exactly idle; and
  everything a wake asks holds. The word stands by a generation of its run
  (`Rests`). The generation is moved by every turn-end question that names
  the run, as it comes in and before its asker is looked up (`asking`); by a
  start, a wake, a view's opening, Deliver now, Stop and a removal, each
  before its effect (`moved`); and by a look that shows the session working
  or waiting while a word stands, or while it is taken for a stop that is
  still to come (`observed`, for the watcher's looks and the
  pump's own reads, each fenced by the generation read before the list was
  read). A question's word is kept only if the generation is still the one it
  came in under, after an answer that was written with nothing claimed
  (`publish`). The stop's order: the word is taken (`consume`), the try is
  written down, the list is read anew and has to show idle and the run's own
  short id (a pump whose own read already shows the short id in doubt makes
  no try at all, and keeps the word), the run is asked about and moved on in one step (`advance_if`),
  and the stop follows with nothing waited for in between. After the stop the
  pump decides anew by a list read anew: only "no process" reaches the wake.
  The try is on record as a `deliver_now` of the message's own sender with
  the payload `{"trigger": "at_rest", "message": <tag>}`, and a try that is
  not made as `not_attempted`. In memory only: after a restart nothing is
  known of a session's rest until its next turn end. **Not seen, and so not
  excluded:** a turn that begins in the instant before the stop, and a turn
  that began and ended between two looks without a turn-end question. **Its
  cost:** nothing in Claude Code's list tells a session that is still ending
  its turn from one that was set going again, so a look that falls in a
  turn's last moments takes the word away, and that message waits for
  Deliver now as before.
- **A receipt comes from Claude Code's own transcript** (`transcript.rs`, read
  and never written): a `user` row of the run's own session, in its main
  line, dated at or after the claim, in the shape Claude Code gives a `Stop`
  hook's reason or a wake's prompt. The words alone are no receipt. The
  record is read on from where the last look stopped (`Follow`). That is
  evidence and not proof, so a message's absence is never concluded from
  such a reading alone: see the watcher.
- **The watcher** (`watch.rs`) observes and never decides: a look every 3 s
  while something is going on and every 15 s when all is quiet (`Pace`), at
  the list and at each session's record. It writes down what changed
  (`runs.sight`, what the session waits for, where it works, what it last
  said, what it asks, and what it runs on). What it runs on is what the
  newest reply that the API answered says (newest by the reply's own time):
  `runs.model_seen` (its `message.model`), `effort_seen` (the row's
  `effort`, none where it names none) and `model_seen_at` (the reply's
  time), the three always one reply's, written with what the session last
  said, only over an older reading or none, and never taken away; a model
  or effort is taken only in its plain shape and as the transcript's
  credential redactor leaves it, and nothing else of the row is kept. API
  errors' rows and Claude Code's own `<synthetic>` rows say nothing of it.
  It costs no read of its own: it rides the reading of the record that is
  made anyway. What a run shows as its session's state is the list
  at the last look and never an older look's: a list that cannot be read,
  or a row that does not say, makes `runs.sight` `unknown`, with what is
  missing (`runs.unknown_because`, `<code>: <words>`). What was seen before
  is kept apart as history and never stands in for now: `runs.last_seen_at`
  is when the list last said something certain of the session, and
  `runs.last_alive_sight`/`last_alive_at` when it last showed it alive, and
  how. Each look writes, beside the sight and from the same list, what puts
  the session's short id in doubt (`runs.identity_doubt`, see the
  messages above), and clears it when nothing does; its word and its
  words are part of what a waiting message's pump is asked again on, so a
  message held back by the doubt is asked about again when the doubt goes,
  or becomes another, whatever else stays as it was. That a message's
  reason changed is said whenever what is stored for it changes, its words
  included (the same word can carry other words: what is in doubt, what
  is known of the session's rest), so the window never keeps an earlier
  answer's words. Of several sessions whose name or id holds the short id,
  the doubt names the first in order of what each is called, whatever the
  list's order, so the same evidence keeps the same words. For the pace of the looks a session that is not known counts as
  awake (a look every 3 s, as for any session that may run), except while
  the list could not be read two looks running (then every 15 s, as
  when all is quiet); and one look that cannot read the list shows every session as
  not known until the next look that can. The watcher accepts a message whose receipt it finds, and calls
  one `uncertain` only late. Three things have to hold: the turn that could
  have carried it is over, as seen at a later look than the one that first
  found it gone; a minute has passed since (`Pace::doubt`); and the record,
  read anew from its start after that (`Record::begin_anew`, a bounded part
  at a look), did not show it. Two deliberate limits: a message that was
  already gone when this watcher first looked needs no newly seen turn's
  end, and a record that cannot be found or read for the whole minute makes
  the message uncertain without that reading. Nothing is sent again from
  here. It asks the runner to send a waiting message on or to look again for
  a start's session; the runner decides by its own rules. A session listed
  under a run's name with another id is written to `copies` and left alone.
  A row with no process leaves the place last seen (the list names the
  checkout then, whatever worktree the session worked in). A look that
  finds a run's session in its own worktree writes that down, once, and
  says a change for it. A look that finds a turn of a run ended hands the
  run on to have its report kept once the look is over, and when the
  watching begins every run's report is kept once, beside the looks ("A
  task's report", above).
  Its health (`Watcher::health`: when the last look ended, whether it could
  read the list, why it failed) is what `native_health` shows.
- **A task's terminal** (`view.rs`) is `claude attach <short id>` in one of
  the app's terminals, under the key `native:run:<run>`
  (`TerminalRegistry::ensure_command`: no session's shell can have that key,
  the terminal gets the area's reduced environment and no
  `BOT_HQ_SESSION_ID`). Attaching can wake a session, so an opening that
  starts a client is an activation, written down as an `attach` operation,
  and is made only of the run the click saw. It is typed into, resized and
  read through the session terminal's own commands and events under that
  key. Leaving the page does not close it; closing writes the client's own
  key for leaving (`LEAVE_KEY`), and only the task's newest view closes its
  terminal. A stop or a removal ends the view first.
- **The window.** One `native_*` command for each thing the user can do, each
  let in by the area's owner and bound to `Actor::User` there, whatever the
  request says. What the screens read comes from the area's database alone,
  each view in one read (`board.rs`); what a session is doing is what the
  watcher last wrote, with its time (none for `unknown`: no look saw it;
  the last sighting alive is shown apart, as history). `native:changed {project}` tells the
  screens to read again. Every answer is shown as it came: what was asked,
  its outcome in one word, and the answer's own words. View logic is pure in
  `frontend/src/lib/nativeTasks.ts`; a status ("In progress") and what the
  session was last seen doing are two things on every screen.
- **What the suite does not show.** Every test of the suite uses a stand-in
  for `claude` and for the window. What the real programs do is looked at
  by hand (`tests/native_live_test.rs`: a task's start, a follow-up at a
  turn's end; and, as a step of its own, a session started in its own
  worktree). How long Claude
  Code's list lags behind a start or a wake with "no process" is not
  measured; the wait for it (`Waits::settle`, 15 s) is a guess. Checks of an
  installed build are made by hand, by the user and, so far, by HANDS, the
  executing role of the classic session that has integrated and installed
  bot-hq, and are recorded with their dates and limits in the project's
  Context Library: they are what those checks reported, and the suite does
  not repeat them.

### A Codex worker (`runs.runtime = codex`; Stage B item 1, slices 1 and 2)

A task can run as a Codex worker in place of a Claude Code session: a pilot,
on macOS only (the daemon's generation is read in its macOS shape, and Linux
is unmeasured), started by a controller's `task_start` with `model_id` (the
window's Start names no saved row). Its design and the probe it
rests on are in the project's Context Library
(`stage-b/codex-worker-design.md`, `stage-b/codex-worker-probe.md`); the
code is `src/native/codex/`, reached from the runner, the watcher, the report
and the views by `runs.runtime`, and it names nothing outside the area (the
classic connector `agents::codex` is copied in pattern, never imported).

- **The row and the start.** A saved model row whose runtime is `codex` and
  whose config folder names the worker's Codex home starts one
  (`models.rs`: `model_codex_home` without a folder). The area holds the
  daemons only on macOS, where `Config::real` finds a home folder
  (`Workers::of_the_app`); without them the start keeps the `model_codex`
  refusal. The effort is the daemon's word for the model, not Claude's:
  `TaskSelection::validate` takes one plain word with a `model_id`, a Claude
  row is then held to Claude's levels, and a Codex row's effort must be one
  the model lists in `model/list` (`effort_not_offered`). A Codex start goes through every check a Claude start does —
  hold, pause, capacity (a live Codex run holds a place whatever Claude's
  list says), deferral, authority — and then: the run reserved with
  `runtime = codex` and its `codex_runs` row; its own linked worktree,
  `<native>/worktrees/<project>/<run>` on the branch `bhq/<run>` from the
  checkout's base, made under the area's folder with no link on the way and
  checked after (HEAD, branch, top, hooks, identity); the home and daemon
  attested; the model and effort found in the daemon's `model/list` (hidden
  ones included; `model_not_listed`, `effort_not_offered`,
  `model_list_failed`); whoever asked asked again (`asked::still`,
  `no_longer_asked`); `thread/start {cwd, model}` with its answer checked;
  the thread kept; asked again under the run's fence; then the brief as the
  first turn. A refusal before the brief removes the worktree again and ends
  the run.
- **The worker's CLI is the home's own pinned copy** (`WorkerHome::cli`):
  `daemon version` and `daemon start` run `<release>/bin/codex` of the
  `local-` package the home's `current` selects — the binary the daemon
  itself runs (`managedCodexPath`), so running it as the CLI trusts nothing
  new — never the `codex` on the app's PATH. That one is the classic
  connector's, updated on its own schedule; asked of a newer one, `daemon
  version` reports a CLI other than 0.172.0 and every dispatch is refused
  (December 14, 2026: PATH's 0.177.4 against the pinned 0.172.0; a start
  from a pinned copy was probed in a scratch home: no sign-in needed, no
  updater, the pin unchanged). The copy is resolved and checked again
  right before each command, so the start after a version probe is never
  authorized by the probe's check: a regular file (not a link) the user
  owns, that nobody else may write and the user may run, at its own real
  path inside that release; the home, `packages`, `app-server-daemon`,
  `releases`, the release and `bin` real folders the user owns that nobody
  else may write; and on macOS no extended access control list on any of
  them, since one can grant others write access whatever the mode bits say
  (`acl_get_link_np`). A failure refuses `worker_cli` and runs nothing; a
  failed check never reads as a stopped daemon. The classic connector
  (`agents::codex`) keeps PATH's `codex`.
- **The daemon.** Codex's app-server daemon of the worker home, started with
  `codex app-server daemon start` (the home's own CLI, above) under a
  cleared environment (a short list
  of the user's variables and `CODEX_HOME`) when it is not serving; bot-hq
  never stops, restarts or updates it, and sends no signal to anything it
  ran (a Stop asks the daemon to end the commands it lists, below). A start,
  a dispatch (the brief, a follow-up, Deliver now's message), a removal and
  the continuation of a lost run may start a daemon that is not serving; an
  observation, a Stop or a release reach it only when it serves
  (`Daemons::open_conn(home, start)`), else `daemon_down`. JSON-RPC, one message per WebSocket
  text frame, over the daemon's private Unix socket (`ws.rs`, `rpc.rs`);
  never TCP. Every request the server makes is answered at once (approvals
  declined, permissions granted nothing, everything else unsupported): a
  worker has nobody to ask. The daemon's generation (its pid and start time,
  `pid@boot/secs.micros`) is read before and after every observation and
  written with every dispatch.
- **The posture is attested, never configured.** It lives in the worker
  home's own `config.toml` (an inline thread profile makes every turn fail,
  and the daemon drops `-c` given at its start); bot-hq never writes that
  file, the daemon's settings or its package. Before every dispatch, on a
  new connection checked from the start (`workers.rs`), it refuses unless:
  the home is canonical, the user's, signed in with ChatGPT, has no
  `hooks.json` and is neither `~/.codex` nor `~/.codex-bot-hq`; the daemon
  reports CLI = server = 0.172.0 (`daemon::PINNED`) from a `local-` release
  with no auto-update file (the scheduled updater replaced the daemon during
  the probe); the effective configuration for that worktree has the
  `bhq-worker` profile as default (everything denied, minimal system paths
  readable, the workspace writable, `/tmp` and `$TMPDIR` excluded),
  approvals `never`, no web search, no project docs, no login shell, no
  update check, no agents or memories, the core environment and thirty
  features off; no MCP server, no remote control, no requirements; and the
  same generation from the first check to the last. `thread/start` and
  `thread/resume` answers are checked for that profile, the sandbox, the
  approval policy and the canonical worktree.
- **The worker cannot commit; the host commits for it.** Under that posture
  `git commit` fails (Git's cache under `$TMPDIR` is denied; probe P4/P5,
  git exit 128 in the trial): what a worker leaves is `REPORT.md` in its
  worktree root and its changed files. A controller's `task_commit {run,
  message}` commits them from the host (`runner/commit.rs`,
  `checkout/commit.rs`), as the user's checkout would: under the user's
  git name and email (`git var` in the user's repository; `no_identity`),
  only while the run is proven at rest, not lost and not being removed,
  under the run's fence and the task's turn, whoever asked asked again
  (`asked::still`) before the git work and before the branch moves. Git runs isolated: no hooks, no fsmonitor, no global or
  system configuration, no attributes file, no signing, and a worktree
  whose configuration would hand anything to a program (a filter, a diff or
  merge driver, a pager, an editor, an ssh command), or names a
  configuration file outside the checkout's own git folder, is refused
  (`git_drivers`), as is one with a merge, rebase, cherry-pick, revert or
  bisect under way or unmerged paths (`git_busy`). The commit is built on a
  copy of the index (`add -A`, `write-tree`, `commit-tree`), so a refusal
  leaves the branch and the index as they were: the project's commit rules
  are checked on the message and on every line the diff adds, binary files
  included (`forbidden_word`), and its immutable files on every change of
  them, a type change included (`immutable_file`). The row in
  `codex_commits` is written before the branch moves; the move is a
  compare-and-swap (`update-ref`; `branch_moved` when the branch moved
  meanwhile); then the index lock taken before the commit is built
  (`index_locked` when another holds it) is replaced by the commit's index. A failure there is
  `index_pending`: the branch is at the commit, nothing is reset, and the
  answer gives `git diff --cached HEAD` to look and `git read-tree HEAD` to
  set the index (which drops anything staged since). A move whose outcome
  is not known is `unknown`; a commit row a stop left `running` is settled
  by the next `task_commit` of the run (the branch at the commit: succeeded,
  with `index_pending` when the index does not hold the commit's tree; at
  the parent: interrupted). `task_read` shows the newest as
  `codex.last_commit`.
- **What is written before what is asked.** The thread is kept before any
  turn; a dispatch is `sending` (with its tag and the daemon generation)
  before `turn/start` leaves, then `sent`/`accepted`. A lost answer is never
  a refusal or a success: the dispatch is `uncertain` until a later reading
  shows the turn. A lost `thread/start` answer leaves the start uncertain
  whatever the stored-thread list shows (a list cannot prove the start took
  no effect).
- **Turn ends (D1).** The watcher observes each Codex run that has not ended
  (`thread/read`, `thread/turns/list`), between two readings of the
  generation; an observation that straddles a change counts nothing. Each
  terminal turn is counted once, with its receipt in `codex_turns`, in the
  change that adds it to `runs.turn_ends`, and reaches a watching controller
  as `native_turn_end`. **The event is acknowledged as journaled (slice 2):** the same
  change writes the turn end's row in `codex_turn_outbox`; saying it moves
  `told_turn_ends` and marks the unsaid rows with the count that covers
  them; the event (key `run-<run>-turn-<count>`, `from`–`count` when it
  covers several) is written to the classic control journal through the
  bridge's journal task (`area::Journal`, `journal_native_turn_end`), under
  a receipt per run in the classic database
  (`native_turn_end_receipt:<project>:<run>`: the range journaled and each
  count journaled outside it) written in the same transaction as the row,
  so an answer lost after the write, or a row since swept, is answered by
  the receipt and never journaled twice. The journal row's id is the
  acknowledgement that the event is in the journal; waking a watching
  controller from that row is the journal's own delivery, a separate step
  (as for any event). Every look replays what is said and unacknowledged, and
  says what was counted and never said (an ended run's included), before it
  observes. A turn end that landed while no client was connected, or while
  bot-hq was down, is read from the thread's saved history at the next look
  and counted then; a thread the daemon unloaded is proven at rest only by
  a `thread/resume` in the run's proven worktree that finds nothing at work
  (`prove_unloaded_rest`).
- **Rest, follow-ups, Stop, Deliver now, Pause.** A run is at rest when the
  newest turn is terminal, a fresh reading shows no active turn and the
  daemon's background-terminal list, paged to the end, is empty; then the
  thread is unsubscribed and `rested_at` written. A follow-up leaves only at
  proven rest (`thread/resume`, then `turn/start` carrying the follow-up's
  tag). Stop interrupts the exact active turn, terminates every listed
  command (an interrupt leaves a foreground command running), and succeeds
  only on a fresh idle reading with an empty list; otherwise it is
  `unknown`, never success. After the daemon restarted or died its orphans
  are not listed, so a generation change leaves the run in doubt
  (`cleanup_doubt`) and no dispatch is sent to it. Deliver now is Stop and
  then the dispatch, on the same thread; Pause and Resume use the existing
  `resume_owed`.
- **A daemon that dies (slice 2).** Every look, before it opens anything,
  asks whether the generation a run recorded is still alive (`census.rs`:
  the pid with its start time; macOS). When it is not, and the run was not
  at rest, the run is lost, in one change under its fence: the turn it ran
  counted `interrupted` with a provisional receipt (settled to the saved
  history's status when the thread shows it, the count unchanged), a
  dispatch in flight made `uncertain`, and a row in `codex_run_losses` with
  a census of what the dead daemon may have left (processes of its session
  or working in the worktree, each pid with its command line). A lost run
  sends nothing and is never seen quiet; its turn end's `native_turn_end`
  says so, each loss is told once as `native_run_lost` (a receipt per run
  keyed by the loss's time), and `task_read` shows `codex.daemon_lost` with
  the census whole. Stop holds the task and starts nothing; removal is
  refused `daemon_lost`. Only Deliver now continues it: a census made now
  finds none of what the dead daemon left (else `daemon_survivors`, each
  named, and bot-hq ends none of them; the census sees the daemon's session
  and the worktree, so an empty census means none found there, not that
  nothing runs), whoever asked still asks, the daemon is started and
  attested, the census is made again under the run's fence, the run's own
  thread is resumed in its worktree (never a new thread), and the message
  goes as for any run. The loss stays on record, continued by whom and when.
- **Context readback (slice 2).** The connection keeps each thread's
  `thread/tokenUsage/updated` readings, by turn (four turns at most). At
  every look the reading of the run's newest counted turn is written to
  `codex_runs.context_*`; a reading of a turn not yet counted waits for a
  later look, an earlier turn's never replaces a later one's, and a later
  reading of the same turn replaces it. `task_read` shows `codex.context
  {window, last_input, total, turn, seen_at, of_newest_turn}`, or null.
  `window` is the daemon's `modelContextWindow`, Codex's own share of the
  model's window, not a saved row's figure.
- **Removal.** Under a single quiet proof; `codex_runs.removal` is written
  `worktree_removing` before the worktree is touched and fences every
  dispatch until removal ends or the checkpoint is cleared (a retry that
  finds the worktree whole proves quiet again). The report is kept first;
  the worktree goes only when `REPORT.md`, byte for byte the kept copy, is
  the only pending path (`git worktree remove`, never `--force`); anything
  else keeps it. The branch is kept. `thread/archive` is checked against
  the archived-thread list before and after, so a lost answer is settled;
  the run's end and the operation's outcome commit together.
- **Reports and views.** The live `REPORT.md` is read only from a worktree
  proven the run's own at that moment (`Runner::codex_worktree`: `Proven`);
  otherwise the kept copy, and keeping opens nothing. The board and
  `task_read` show `runtime` and `codex` (thread, its status, the dispatch,
  at rest since, a doubt, an observation error, an unfinished removal, a
  lost daemon, the newest host commit, the context reading). A Codex run
  has no terminal (`open` refused).
- **Not yet measured** (owed to the live checks on `throwaway` after the
  install that carries slice 2): a forced death of the daemon during a turn
  (`kill -9`), a host commit of a real run, the live context window (about
  475,000 expected for the row's model) and compaction; Linux. Disclosed
  gap: between a successful ownership proof and the live report read.

### Review on call (`src/native/review.rs`; Stage B item 4, v1)

A controller asks a reviewer model to read a project's committed work and
answer findings in a fixed shape: `app_control` `native` `review_start`,
`review_read`, `review_deliver` (§A classic session's controller). v1 has
one reviewer, a saved Codex row on the worker home's daemon (§A Codex
worker); no Claude reviewer and no desktop command.

- **Only the project's own clone.** Before anything of it is read
  (`review::own_clone`, Part A's proof for hooks): the clone is reached from
  the native folder through real folders only, its `.git` is a folder of
  its own that git takes as its repository, top and common folder, and it
  borrows no objects (no alternates, no grafts, no link anywhere in
  `.git/objects`). Every git call drops each
  inherited `GIT_*` variable, reads no system or user configuration,
  honours no replace object and asks nothing of a remote (`git_command`).
- **Its commits, from the clone or the checkout** (`review::bring`). A
  range's and a file's revisions are looked up in the clone and in the
  project's own checkout (`projects_native.user_repo`). A commit only the
  checkout has is fetched into the clone by its full id, under the clone's
  owner lock, when a branch, a tag or a remote branch of the checkout
  reaches it; the clone gets objects and no ref, the checkout is only read,
  by the same hardened git (the fetch's serving half, which gets none of the
  caller's `-c` settings, is started with its own). So a controller's review
  can read commits that are on no remote. A full id the clone holds needs no look at the checkout.
  A branch, a tag or a short id is refused when the two places disagree
  (`review_ambiguous_rev`, both ids named); `HEAD` is the clone's. Refused
  as well: a commit in neither place (`review_unknown_rev`, both named), one
  no branch reaches or a shallow checkout holds (`review_not_brought_in`),
  and a recorded folder that is not the top of its own repository
  (`review_checkout_unread`).
  A run's commits are the clone's own.
- **Pinned, then copied.** The target (`range {base, head}`, `run {task,
  run}`: the run's branch against `runs.base_commit` — a Codex run's
  `bhq/<name>`, a Claude Code run's the branch git lists for its own
  worktree, else `worktree-<name>` — or `file {path, rev?}`) is resolved to
  commits, their trees and the SHA-256 of the exact patch between the trees
  when the review is accepted, and kept with it (`reviews.target`;
  `review_read` shows them and the copy's fingerprint). `review::snapshot`
  makes the copy from the trees, refusing a patch with another digest
  (`review_pin_changed`), into `<native>/reviews/<id>/`: `src/` the head tree, `base/` the base
  version of each changed file, `input/patch.diff` (three lines of context)
  and `input/manifest.json` (every file with its line count, the changed
  paths with their hunks, what was left out). Only regular blobs are
  written, each path checked (`path_ok`: relative, no `..`, no `.git`) and
  made with `create_new` under folders bot-hq made, never through a link;
  symlinks and submodules are listed as omitted. The whole is bounded
  first (400 MiB, 100,000 files, a 2 MiB patch). A task's worktree is never
  read: what a run has not committed is not reviewed.
- **Posture, measured.** The review runs in the worker's attested posture
  (`daemon::check_thread`, the `bhq-worker` profile), cwd the review folder.
  Measured on Codex 0.172.0 on December 8: that posture denies reads
  outside the folder, writes outside it and the network, and allows writes
  inside it; `sandbox: read-only` reads the whole disk; the profile with a
  read-only turn policy runs no command at all. So the folder is made
  read-only (files 0444, folders 0555) and fingerprinted (`fingerprint`:
  every entry, its kind and its content's hash) before the turn and again
  after; a change ends the review `snapshot_altered`, its answer kept to
  read and never delivered.
- **Durable states.** `queued` (pinned, written) → `preparing` (the copy) →
  `dispatching` (the thread written before the turn is asked, the turn's
  client id `review:<id>`) → `running` → `stopping` (the deadline passed,
  or the turn ended with the thread not yet at rest) → one ending: `completed`, `invalid_output`,
  `snapshot_altered`, `failed`, `timed_out`, `interrupted` (the daemon lost
  or replaced, a turn never admitted, a review not yet sent when bot-hq
  stopped) or `cancelled` (the asker lost its word: `asked::still()` is put
  again before the thread and before the turn, in the caller's own task).
  An ending is final (`reviews_end_is_final`). Watching uses an open
  connection and never starts a daemon. At bring-up the area ends what was
  not sent and watches the rest again (`Reviews::recover`); a review whose
  call errs or is dropped after it was accepted is settled the same way at
  once (`Reviews::settle`): its row is written in a task of its own that
  hands it back holding the settling guard (`life::Taken`), so a caller
  cancelled even between the write and reading its id leaves nothing
  queued; a turn whose start answer was lost or malformed is found by its
  client id, never sent again. A turn on record that the daemon does not
  list is stopped by its recorded id at the deadline and ended `interrupted`
  (`unobservable`, never archived) past the deadline's grace. A turn at work
  when the deadline stopped it (`because: deadline`) ends `timed_out`
  whatever it ends as: an answer after the stop is kept raw, never judged.
- **At rest before it is read.** No ending is written on a daemon before
  the thread is at rest (`Reviews::quiet`): every turn not over is
  interrupted by its id and every command `thread/backgroundTerminals/list`
  shows is terminated, then the list, read to its end, is empty. Only then
  is the copy fingerprinted, the answer judged, the thread archived and the
  copy removed. Until then the review stays `stopping` and both are asked
  again at every look (after a restart too); a minute on it says
  `because: stop_unconfirmed` and stays open, never ended on the assumption.
- **Checked answers.** `review::validate`: the answer must be the schema's
  object; every finding must name a file of the copy on the side it names
  and lines inside it, or the whole answer is `invalid_output` (raw kept);
  inside a hunk is `anchored: true`; at most 50 kept (`cut`); a prior
  review's finding the reviewer did not answer is added as `cannot_verify`.
  Secret-shaped text is taken out of everything kept, as for a run's report.
  The copy is removed once an answer was read (`completed`,
  `invalid_output`) and kept otherwise.
- **Said once.** An ending and its `review_outbox` row are one change; the
  outbox is said through the area's journal (`Said::ReviewDone`) as
  `native_review_done` under the receipt
  `native_review_done_receipt:<project>:<id>`, and acknowledged with the
  journal row; unacknowledged rows are said again at each replay.
- **Idempotent by the planner.** `review_start`'s `request_id` is the
  planner's (`UNIQUE(project, request_id)` with the request's hash, without
  `wait_ms`): the same request answers its review as it stands and sends
  nothing; another request under the id is refused (`request_id_reused`).
- **Delivery.** `review_deliver` hands a completed review with at least one
  finding to the live run of a task of the same project as a follow-up
  written for that run, once: under the task's turn, the claim
  (`reviews.delivered_*`) and the follow-up (`FollowUps::enqueue_within`)
  are one change, sent on only after it commits.
- **Bounded reads.** `review_read` pages the findings and the prior
  review's answers from `offset` (24 KiB a page, one at least) and a raw
  answer from `raw_offset` (16 KiB); `review_start`'s read is the first
  page. Until the review has ended, both answer only how it stands (`state`,
  `created_at`, `deadline_at`, and `because` and `error` when a stop could not
  be confirmed, the error masked and then cut to its first 200 bytes), under
  1,000 bytes with the longest names: what was asked its caller knows, and the
  pins and the rest come with the ended review. The project is checked before any wait.

### A classic session's controller in the planner (`app_control`, action `native`)

A classic participant that holds `control_bot_hq` (a user-defined controller
role; nothing of the role is changed for this) reaches the planner of every
project through `app_control`'s action `native`
(`src/signaling/bridge/native_control.rs`). `request` is `{operation,
project, …}`; an operation that is not in that file's table is refused.

- **Authority** is `app_control`'s own: the grant in the participant's
  snapshot AND its live role, the caller not paused. A change takes a ticket
  on the controller's own session and is asked under it
  (`native::asked::under`): whether the controller still holds the grant, is
  the same participant and was not paused, cancelled or replaced is asked
  before the area is asked, again on the change's way into the area, and
  again each time the change has waited for a lock there (a task's turn, the
  project's one activation, a pause that is still stopping sessions). So the
  user's Pause, a replaced runtime and a revoked grant win over a change
  that was already waiting; a pause of a project that has written its mark
  runs whole. What the window and bot-hq itself ask is asked under no such
  question. Reads take no ticket.
- **What it may do** is what the user does in the planner's window, in any
  project: read (`health`, `projects`, `tasks_list`, `task_read`,
  `task_report`); make and revise a task, mark, archive and restore it;
  start it (saved model row or model name, with optional effort) or withdraw a start that waits; send its
  session a message, deliver now, stop, hold, release and remove; send a
  message again or drop it; pause and resume a project or all of them; set a
  project's limit and its rule for git, look at its task files again;
  register an existing git checkout as a bot-hq project
  (`tauri_cmd::cl::create_project`) and enable a registered one. A project's
  name is claimed in one statement (`Storage::claim_project`), in the
  window's "add a project" too: of two registrations of one name one makes
  the project, and the other changes nothing of it. The same registration
  asked again finishes the library folder of one that broke off after its
  row, and a project that is only a library folder so far gets its
  repository if it still has none.
- **How it is written down.** The area is asked as `Actor::Controller`: it
  has the user's own powers (`Actor::users_powers`), and its word in the
  planner's records, in a task's log and to a task's session is `driver`,
  never `user` (a session reads its messages as `[follow-up … from the
  Driver]`). No schema changed for it. The planner's records therefore do
  not tell a controller from the project Driver of earlier builds, or one
  controller from another: that is in the classic `application_control_audit`, whose
  row for each call names the controller, `native_<operation>`, and in its
  detail the project, the task and what a change made in the planner (the
  operation's id, the run, a message's tag, a start request). A failure's
  words are added to that detail as its `error`
  (`Storage::finish_control_audit` keeps a detail that is an object).
- **A change is made once under its `request_id`.** A change may carry an id
  of the caller's own. The call writes the id and a hash of what was asked
  into its audit row before the area is asked; a later call of the same
  operation by the same participant under that id finds that row
  (`Storage::control_audit_first_under`: the call that wrote the id down as
  its own, never one that was itself answered as a repeat, whatever their
  audit ids) and is answered from it: `repeated`, how that call ended,
  whether its record says the change was made (`first_made`: an answer is
  no proof of that; a stop that was not confirmed and a removal that was
  refused are answers too), what it recorded (`first_result`: the planner's
  ids, the operation's state and code, the start of what was said) and its
  error. Nothing is asked of the area again: also when the first call
  failed, and when no end of it is on record. The look and the call's own word are one
  step under a lock of the bridge's, so of two calls at once one is the
  first. The same id with another request is refused. No table was added:
  the id lives in the audit row's detail. Without an id a retry is a new
  call.
- **What answers.** A task's files and sessions are read through the task
  tools (`native::tools::TaskTools` over `ForController`, the project
  Driver's tools until it was removed): answers
  bounded to 24 KiB, files that are not for an agent's eyes withheld,
  credentials taken out, a revision only from a read's receipt. One set of
  tools is kept for each controller participant and project. A refusal of
  theirs is an answer with `did: false`, not an error.
- **A wake at a task's turn end.** The area says a counted turn end to a
  sink (`native::area::Config::turn_ends`, `counted_by`; §Native tasks, "A
  turn's end is counted on its run"): a turn end that leaves the session's
  own work in flight is held back here, and one that the watcher counts
  from a session's record after a restart is said then. The app's sink is the bridge
  (`SignalingBridge::native_turn_end`, a `SignalingEvent::NativeTurnEnd`),
  and the control-event journal keeps it as kind `native_turn_end` under
  the pseudo-session `native:<project>`, one row for each count of a run
  (`ref_id` `run-<run>-turn-<count>`), with the task's two numbers and the
  API error on record for the run's last turn in its detail, and, after a
  failure whose API check is due, when bot-hq first checks whether the API
  answers again. A watch takes
  it only when it names the kind; its `sessions` may name `native:<project>`.
  It is never among a watch's default kinds. **`native_api_answers`**
  (#189) is journaled the same way, once for a run's failure (`ref_id`
  `run-<run>-failed-<time>`), when a check found that the API answers again
  and bot-hq did not stop the session to deliver (its detail says that
  `task_read` says why and Deliver now delivers); it too wakes only a watch
  that names it (`SignalingBridge::native_api_answers`,
  `SignalingEvent::NativeApiAnswers`, `Config::api_answers`).
- **Terminals.** `terminal_open` opens a task's view (`Native::view_open`,
  the same terminal the planner's window shows under `native:run:<run>`)
  and waits for what the client draws first; `terminal_read` renders the
  end of its output as the screen shows it (`core::term_text::render_screen`:
  a grid as wide as the terminal on which the cursor's moves are followed,
  so a prompt that redraws in place reads as it stands, with its mark on
  the choice it is on); `terminal_type` writes text and named keys into
  it, after asking once more whether the controller may, and answers what
  it shows once it has been quiet for half a second (four seconds at most);
  `terminal_close` closes the view. A typing names the terminal it is for by
  the number its open or read gave (`terminal`, and optionally how far its
  output had come, `at`): a terminal that has taken that one's place under
  the run's key is refused, so a key meant for one prompt cannot answer
  another. A screen and the end it names are of one look at the terminal
  (`SessionTerminal::shown`), so a typing that names that end answers the
  screen that was shown. What is typed reaches the session as typed at its terminal: the
  session's record cannot name the controller. The audit row keeps who,
  which terminal, how many bytes of text and which keys, and never the text:
  a prompt can hide what is typed at it.
  `tasks_list` and `task_read` show each run's account folder and requested
  model and effort. A saved row carries its id and label at launch.
  Once the run's session has answered, both also show
  `run.model.runs_on` (`model`, `effort`, `seen_at`): what the session's
  own record says its newest reply ran on, and that reply's time, beside
  what was asked (`asked` and `effort_asked` are null when the run holds
  none: its start named none, or the run began before schema 8 gave runs
  these fields, though its start may have named some; the window's task
  page reads that start's own record). An alias asked, such as `opus`, is not the API's id, so
  nothing compares the two for the reader: both are shown. The planner's
  window shows them too: a board row's "Requested: … · Reported: …" line
  (the requested part only when the run holds one), and on a task's page
  each session's "Requested at start", from its start's own record, with
  "Reported by its session" beside it.
  Trust belongs to the checkout under one account. For project setup,
  `setup_open {project, model_id?}` uses the chosen row. For a refused
  start, `setup_open {project, task, failure}` and the window use that
  operation's recorded folder, even if the model row has since changed.
  If that folder is missing or relative, setup returns `account_folder_missing`
  before opening a terminal. A failed start with no recorded folder uses the default.
  Retrying a trust refusal checks that its row still names the same folder.
  An account's first-run questions may precede its trust prompt.
  `setup_open` starts the checkout's setup terminal
  (`tauri_cmd::native::checkout_setup_open`, Claude Code itself in the
  project's native checkout, where it asks whether the folder is trusted),
  keeps it alive for fifteen minutes (the planner ends one half a minute
  after its opener's last sign), and `setup_read`, `setup_type` and
  `setup_close` read, answer and end it; each asks the project's own record
  whether that terminal is its setup.

## The menu bar — removed

The opt-in menu-bar icon (`src/menu_bar.rs`, Nov 12) was removed in the
2026-12 strip-down. Closing the main window ends the app again, as it did
before that option existed, and no Dock reopen handler remains. The
`keep_in_menu_bar` app setting is left in the database, unread.

## Future: bot-hq as a harness wrapper only (the author's direction; not built)

This section describes what is not built: the direction the author has set
for bot-hq. It is here so that the build is not taken for the direction, nor
the direction for the build. It decides nothing. What the author has decided
is listed with its date; the record of each is in the project's Context
Library (`focus.md`, `driver/decisions.md`), in the author's own words where
they were recorded, and otherwise as the Driver or HANDS recorded them.

**The direction, in the author's words** (planning meetings of 2026-11-05
and 2026-11-10, speech as transcribed): "It doesn't work with agents
anymore. It's just the wrapper for the harness"; "We don't carry over any
bot HQ rules, policy or any of those things, any security"; "keep it stupid
simple"; "I want keep the context library as the main feature"; the
dashboard is "just a simple task planner … That's where I'm going to be in
the loop"; one Driver per project, "exclusive to that project"; "the …
Claude Code or Codex session is going to be pinned to the tasks". Typed on
2026-11-10: "multi-account doesn’t survive anymore (its a harness config)",
and "there are no model selection on this idea (Driver has to be Codex
models - the models that support voice)". On 2026-11-19: "the subsessions
are the agents (in the implementation, its the native claude code agents;
they can spawn their own reviewers; and the IPAV is still applied somehow -
IP is me and the driver brainstorming and organizing tasks and decisions; AV
is the execution via native claude code)", said with "You don't have to take
my own words for it". On 2026-11-24 the author asked that the documentation
keep this vision, bot-hq as a harness wrapper only, explicit and apart from
what is built.

**What is built toward it** (§Native tasks). The project
planner over Claude Code's own background sessions: bot-hq runs no coding
agent there, and a task works under the user's own Claude Code settings,
with no role, ring, policy layer, Tool Gate or git hook of bot-hq's (the
one hook bot-hq adds is a Claude Code `Stop` hook at the turn's end, which
hands the session its messages); a task's start can request a Claude model
and effort. Task files in the project's Context Library. What bot-hq
checks there concerns its own tools and actions (for example, it starts
only an agreed task). The project's Driver on Codex, in text and voice,
was built too, and removed on 2026-12-02: the planner is now worked from
its window and by a classic session's controller (`app_control`, action
`native`). What the user's own harness settings allow without asking is
outside those checks.

**What is not built.** Nothing of the classic machinery is removed:
sessions, roles and participants, the turn ring and the IPAV phases, the
internal MCP server, the two-layer policy enforcement, the Tool Gate, the
session meeting, and the multi-account and model settings all still ship,
and this file describes them as current. The commit checks that native
tasks run on this repository (`CLAUDE.md`: an independent review plus
`bot-hq policy-check`) are the repository's current rule for its own native
tasks, the author's choice of 2026-11-22; they call the classic policy
layer's checker: a rule of today, not part of the direction. Of the
author's answers of 2026-11-10 about the Driver, a Telegram channel, its
periodic checks and its answers within boundaries the user sets while the
user is away are not built either.

**Decided, and open.** Decided by the author: add the new project view
inside today's app, pilot it on real work, and strip the old machinery
afterwards (2026-11-10); the project Driver is meant to replace the session
meeting, which is left as it is, and the old machinery is stripped after
the pilot (2026-11-13). Open, and the author's to decide: whether the native
workflow can replace the sessions, the model settings and the policy
machinery; what the removal covers, and how (delete the old machinery, or
lift the new parts into a slim app); and when. No removal of the classic
machinery is authorized: the Driver's record of 2026-11-23 says that what
it covers remains to be planned and that deletion is not authorized now.
On 2026-12-01 the author chose a list of parts that are not used to be
removed one at a time; the planner's own Driver went first (2026-12-02),
and the planner stays.

## Glossary

- **Participant:** one claude-code subprocess in a session, playing a ROLE and
  displayed as `ROLE · Model`. A session runs N of them (dialog default 1, cap
  4; backend cap 8), each holding its role's capability snapshot.
- **Role:** a user-owned template — capabilities, instruction prose,
  participation mode, default model — edited in Settings → Roles. The seeded
  pair is HANDS (executes) and EYES (reviews); they are the user's config, not
  bot-hq's furniture.
- **IPAV:** Investigate → Plan → Apply → Verify. Discipline framework
  agents follow within a session.
- **CL (Context Library):** filesystem space at `<data_dir>/library/`
  holding agent custom instructions, rules, per-project conventions/
  notes. Indexed in SQLite for description-aware search.
- **Session:** a scope-keyed work container, holding N participants +
  chat history.
- **Emma:** removed (former solo helper agent; planned to return as the
  first bot-hq plugin — TBD).
- **claude-code:** the upstream CLI tool that wraps a language model.
  One subprocess per **CLI-backed** agent.
- **Native loop:** *removed.* bot-hq's own in-process Rust agent loop,
  a second backend opted into per saved model, EYES-only. Deleted by rc3
  D9 (2026-08-12) so the claude CLI is the default model connector (the Codex CLI joined it 2026-10-21, per model row — D9 amended); it
  returns later as a plugin, starting from `git show
  c7bba28:src/agents/native/`. Its two data files
  (`.local/native-accounting.jsonl`, `.local/native-history/`), the
  `models.native` checkbox, `AgentRole`, `may_run_native` and the
  high-context notice went with it.
- **stream-json:** claude-code's `--output-format stream-json` mode.
  One JSON event per line on stdout. See
  [`docs/stream-json-events.md`](docs/stream-json-events.md).
- **MCP (Model Context Protocol):** the protocol claude-code uses for
  external tool servers. Bot-hq runs ONE in-process — the internal
  agent↔UI signaling server. The second, the external driver, was removed
  on 2026-08-17 and demoted to a future plugin.
- **Policy:** machine-readable subset of CL rules — `general-policy.yaml`
  + project overlay. Drives forbidden-word grep, push gate, force-push
  gate.
- **Session policy snapshot:** the resolved general → project → session
  policy frozen per-session at spawn (`session_policy.rs`), editable in
  the Session Settings panel (the gear button in the session header). Push/force-push are pure toggles — no agent-side grants.
- **Awaiting flag:** per-session `Arc<AtomicBool>` set by the halt-declaring
  tools (`mark_awaiting_user` / `halt`, `request_phase_advance`) and by
  the host's gates (`action_gate`, the pre-push gate, the override) — NOT by
  `ask_user_choice` or an agent's `request_approval`, which park and stop
  nothing (rc3 D35; round 12). It
  drives the input-lock activity state; the ring stop itself is
  `SequencerCommand::HaltDeclared` / `GateOpened`, and a halt stops the ring
  where it stands.
- **Violations log:** append-only `.local/violations.jsonl` under the data
  dir recording policy enforcement events (denied tool calls, post-
  commit greps that fired, policy file mutations).
- **Tray (`session_tray`):** durable per-session record of awaiting-input
  items — `ask_user_choice` / `request_approval` / gated commands — so
  they survive app restart. Renamed from `session_questions` (migration
  0010).
