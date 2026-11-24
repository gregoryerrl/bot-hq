# bot-hq

**Agents you define. Roles you enforce. You orchestrate.**

bot-hq is a desktop app for running AI-assisted coding sessions you can actually
trust. Instead of one assistant working unchecked, you define **roles** — what each
one may do, what model it runs on, how it is briefed — and a session runs however
many of them the work needs. The usual shape is one that writes code and one that
reviews it adversarially. You sit above them as the conductor: approving the risky
steps, steering the work, and reading exactly what each participant investigated,
planned, did, and verified.

It's built for people who want the speed of AI coding without giving up oversight: a
clear workflow, a project knowledge base your agents read before they touch
anything, and guardrails that stop the embarrassing mistakes before they ship.

> Desktop app for macOS, Linux, and Windows. Free and open source (MIT).
>
> **[⬇ Download the latest release](https://github.com/gregoryerrl/bot-hq/releases)**

---

## Why bot-hq?

A single AI coding assistant is fast but unaccountable — it can confidently ship a
plausible-looking bug, forget your project's conventions, or rewrite a file you
didn't want touched. bot-hq is built around three ideas that fix that:

- **Review, not a lone agent.** A session runs the roles the work needs — typically
  one that writes and one that reviews it adversarially — and real review catches
  what the author misses, especially when the reviewer runs a *different* model and
  gives a genuine second opinion instead of an echo.
- **A shared, durable knowledge base.** Your conventions, gotchas, and project
  memory live in one place the agents read *before* they start — so they begin
  informed, not cold.
- **You stay in the loop on what matters.** Pushes, risky commands, and flagged
  problems pause for your approval. Everything else just flows.

---

## The roles you orchestrate

A session spawns participants from roles you configure. A fresh install starts
with a neutral Agent role and offers this optional example pair:

|                    | **HANDS**                                       | **EYES**                                          |
| ------------------ | ----------------------------------------------- | ------------------------------------------------- |
| Role               | Executes: writes code, runs commands, commits    | Reviews: reads the work, pushes back hard         |
| Can edit files?    | Yes                                              | No — the capability is unticked                   |
| Think of it as     | Your pair-programmer                             | Your reviewer / second opinion                    |

Both examples are ordinary rows in **Settings → Roles**: rename them, rewrite
their instructions, retick their capabilities, or add roles of your own. Ordinary
participant grants are snapshotted at invitation and govern MCP tools and spawn
permissions. Driver control also checks the current role: unchecking it revokes
new control calls. A participant is shown as `ROLE · Model`, never as a persona.

**Change agents during a session.** Open the session's Settings gear to add a saved
role/model, remove an agent, or change its model/provider/account. Requests wait for
the current turn; pending requests can be cancelled. A model change starts fresh
context with bounded session excerpts and can consume substantial usage. Other
agents keep their context; stored history and pending decisions remain available.

**You are the orchestrator.** You give the task, answer the questions participants
park for you, approve the steps that need a human, and decide when the work is
done. They don't run off on their own; you conduct.

**Roles can run on different models.** A reviewer that doesn't share the author's
blind spots catches more — cross-model diversity buys a real second opinion instead
of an echo chamber.

---

## How a session flows: IPAV

Every substantial task walks through four phases — **Investigate → Plan → Apply →
Verify** — and you can watch it happen.

1. **Investigate** — the agents gather facts: read the code, the docs, your project
   notes. Nothing changes yet.
2. **Plan** — the executing role proposes an approach (which files, what changes,
   the tradeoffs); the reviewer reviews it *before* any code is written.
3. **Apply** — the executing role produces the work: the edits, commits, commands.
4. **Verify** — the result is checked against the plan: tests run, output read, an
   adversarial proof-read.

Each phase leaves behind a **session document** — a short write-up of what was
found, planned, done, or verified. The session view has an **I / P / A / V tab** for
each phase, so you can open any one and read the agents' own account instead of
scrolling back through chat. The Apply tab also renders a live, color-coded `git
diff` of the session's work, so you can eyeball the real changes at a glance.

IPAV isn't bureaucracy — it's there so an AI change can't ship on momentum. The plan
gets reviewed before the code exists; the result gets verified before it's called
done.

---

## The Context Library

This is the part most AI tools are missing. The **Context Library** is a curated
knowledge base your agents read *before* they start working — the things that aren't
in the code and that a fresh assistant would never know:

- **Conventions** — how *this* project does commits, tests, formatting, branching.
- **Gotchas** — the trap that bit you last time, the test that's flaky, the file
  that looks dead but isn't.
- **Project memory** — decisions you made and why, so they don't get re-litigated
  every session.

Each project gets its own space (`conventions.md`, `notes.md`, `decisions.md`, and
anything else you add). It's indexed for fast, description-aware search, and the
agents are disciplined to consult it *first* — so a perfectly correct fix doesn't
ship in the wrong house style.

You curate it in the **Context Library tab**: a file tree plus an editor, with
folders, search, and per-project organization. The agents read it on demand and
write to it through one guarded path — `cl_write_file`, capability-gated,
confined to the project's library folder, versioned on every write (the library
is a git repo) and re-indexed at once — typically a short "what I learned" delta
at the end of a session, which you can keep or prune. The knowledge base stays
yours.

Why it matters: the difference between an assistant that re-asks the same questions
every session and one that already knows how your project works *is* the Context
Library.

---

## Guardrails

bot-hq is the policy layer, so you can let the agents move quickly without letting
them ship something you'll regret:

- **Push approval** — pushes can be set to pause for a one-click Approve / Reject, so
  nothing reaches your remote without you.
- **Review sign-off** — when a reviewer flags a real problem as *blocking*, nobody can
  commit over it until it's resolved or explicitly rebutted.
- **Sensitive commands** — you can gate specific commands by keyword so they ask
  before running.

Enforcement runs at two layers — the agents are told to check, *and* git hooks in
the repo enforce it independently — so a guardrail holds even if an agent's
attention drifts. Every enforcement event is logged for you to review.

---

## Parallel sessions

Each repo-backed session runs in its own isolated **git worktree** by default, on
its own branch. So you can run several sessions on the same project at once —
different features, different agents — with no file collisions between them. Merging
back is your call, through the normal push flow.

---

## Project planner and Driver (development builds)

The current development build (the `[Unreleased]` part of
[`CHANGELOG.md`](CHANGELOG.md); not in a release yet) adds a second area beside the
sessions above, under **Projects** in the top bar (not on Windows yet). It works
differently from a session:

- **A task is one of Claude Code's own background sessions,** started in a git
  worktree of its own from a checkout bot-hq keeps for the project. bot-hq runs
  no coding agent of its own there, and the roles, the turn ring, the guardrails
  above and their git hooks do not apply: the task runs under *your* Claude Code
  settings (permissions, plugins, skills, MCP servers), as any Claude Code session
  would.
- **Each enabled project has a Driver:** one Codex conversation under your own
  Codex login and settings, in text and in voice (not the Driver control a
  session's role can have, above). You plan with it. It writes a task's brief into
  the project's Context Library, starts the task once you have agreed it (a start
  waits while the project is at its limit), is told when the task's turn ends,
  reads the task's `REPORT.md`, follows up, and is instructed to mark the task
  done only after checking the report against the brief, and to read an ambiguous
  or consequential spoken instruction back to you and wait for your confirmation.
  Asking for a stop, a removal or a hold, Deliver now and opening a task's
  terminal stay yours: the Driver has no tool for them, and bot-hq refuses them
  from it. (bot-hq itself stops a session only by its own rules: to deliver a
  waiting message to a session at rest, to settle a session Claude Code retired
  before it is woken, to stop the session of a task that was dropped, or to
  stop an unexpected copy that one of its own wakes started. A project's limit
  counts tasks in progress: a task marked done or dropped holds no place while
  its session is idle or asleep, and nothing is stopped to make room.)
- **What bot-hq checks, and what it does not.** In a Driver turn that took a voice
  hand-over that is not, word for word, what you said last, bot-hq refuses every
  change through its own tools and declines the approvals Codex asks for in that
  turn (an approval for a sub-agent Codex started is put to you as it is). What
  Codex itself runs (its commands, its file edits, MCP tools you configured)
  follows your Codex settings, which bot-hq leaves as they are: whatever they allow
  without asking runs in any turn, outside those checks.

Known limits, among others: a session whose row in Claude Code's list is unclear in
any shape but the one a retirement leaves is shown as not known, and bot-hq does not
recover it by itself (the retired one, `blocked` with no process id and no status,
is settled with Claude Code's own stop when something needs it); one order in which Codex reports a voice hand-over cannot be told apart,
so the voice repeating a request Codex dropped can count as yours until Codex
reports the repeat; speech the voice service reports as yours is taken as yours, an
echo of the Driver's own audio included, and as of 2026-11-24 no physical-audio
check of that has been reported since the voice's provenance changes. Details:
[`ARCHITECTURE.md`](ARCHITECTURE.md) §Native tasks and the `[Unreleased]` block of
`CHANGELOG.md`.

**Where this is headed: a direction, not a plan.** The author's stated vision is
bot-hq as a harness wrapper only: the Context Library at the centre, a simple task
planner, one Driver per project, and the work done by the harness's own sessions,
without bot-hq's own rules, policy layer or agents ("It doesn't work with agents
anymore. It's just the wrapper for the harness"). The planner and the Driver are the
part built toward it. Stripping the old machinery after a pilot on real work is
the author's decided direction, but what it covers and when are not planned, and
nothing has been removed: the sessions, roles and guardrails described above are
what bot-hq is today ([`ARCHITECTURE.md`](ARCHITECTURE.md) §Future).

---

## Install

### Just want to run it

On macOS, Homebrew is the one-liner:

```sh
brew install --cask gregoryerrl/bot-hq/bot-hq
```

Or grab the latest build for your platform from the **[releases
page](https://github.com/gregoryerrl/bot-hq/releases)**, then see
[`INSTALL.md`](INSTALL.md) for per-platform notes — including the first-launch
Gatekeeper step on macOS, since builds are currently unsigned.

Once it's running, **[`docs/MANUAL.md`](docs/MANUAL.md)** is the user
manual — first-run setup, roles, driving sessions, the safety model, and
every Settings tab.

You'll also need the [`claude-code`](https://claude.com/claude-code) CLI installed
and authenticated — bot-hq drives it under the hood, one process per agent.

### Build from source

```bash
git clone https://github.com/gregoryerrl/bot-hq.git
cd bot-hq
cp .env.example .env                    # defaults are fine; see the table below
(cd frontend && npm install)            # React frontend deps (Vite + Tauri CLI)
cargo install tauri-cli --version '^2'  # one-time, if `cargo tauri` is missing
cargo tauri dev                         # builds the UI + opens the desktop window
```

Prerequisites: **Rust** (latest stable), **Node 22+ / npm**, and the **`claude-code`
CLI** (authenticated, `2.x` or newer), on **macOS / Linux / Windows**.

For a release build: `cargo tauri build` (bundles the app under
`target/release/bundle/`).

---

## For developers

bot-hq is a single Rust binary: a **Tauri v2** shell + **React 18 + TypeScript +
Tailwind** UI, with the Rust core on a Tokio runtime. Every agent is a
`claude-code` subprocess wired over stream-json — the CLI is bot-hq's only model
connector. An in-process MCP server handles UI signaling
access; storage is sqlite; policy is enforced by MCP tools plus git hooks.

The canonical docs go deeper than this README:

- **[`ARCHITECTURE.md`](ARCHITECTURE.md)** — what bot-hq is, in depth: process
  model, the in-process MCP server, storage schema, policy layer, glossary.
- **[`CHANGELOG.md`](CHANGELOG.md)** — what changed per release, plus what's
  deferred.

The original rebuild design + roadmap are preserved under
[`docs/rebuild-archive/`](docs/rebuild-archive/).

<details>
<summary><b>Repo layout</b></summary>

```
bot-hq/
├── Cargo.toml / tauri.conf.json / build.rs
├── CLAUDE.md / ARCHITECTURE.md / CHANGELOG.md / CODEBASE.md   ← canonical docs (CODEBASE.md = the area map)
├── frontend/              React 18 + TypeScript + Tailwind UI (Vite)
│   └── src/{app,components,hooks,stores,lib}/   pages, components, hooks, zustand stores, tauri bindings
├── src/
│   ├── main.rs            entry point — tokio runtime, Tauri builder, CLI dispatch
│   ├── paths.rs           data-dir resolution + first-run init + single-instance lock
│   ├── agents/            claude-code subprocess + stream-json I/O + prompt composition (role prose seeds; the live prose is the roles row)
│   ├── core/              sessions, the turn ring + per-participant pumps, activity, broadcast, worktrees, terminal
│   ├── signaling/         in-process MCP HTTP server (UI tools) + SignalingBridge
│   ├── storage/           sqlite (messages, sessions, participants, session_tray, roles, models, cl_index, …)
│   ├── policy/            policy resolution, git-hook installer, session policy snapshots, tool gate, secret scan, violations log
│   ├── plugins/           plugin manifest parser, registry, catalog, asset serving, heartbeat watcher
│   ├── tauri_cmd/         #[tauri::command] wrappers over bridge/storage methods
│   ├── tauri_events/      bridge subscriber → BatchEmitter → typed app.emit
│   └── tauri_specta_gen.rs  TypeScript binding generation (tauri-specta)
├── migrations/            0001_init.sql + later migrations
├── templates/cl/          baked-in default CL (used on first run)
└── docs/
    ├── design/            Industrial Terminal design spec + screen mocks
    ├── stream-json-events.md     claude-code CLI event schema (empirical)
    └── rebuild-archive/          original rebuild design + roadmap + decisions
```

</details>

<details>
<summary><b>Configuration (environment variables)</b></summary>

Env vars read at startup:

| Var                            | Default             | Purpose                                        |
| ------------------------------ | ------------------- | ---------------------------------------------- |
| `BOT_HQ_DATA_DIR`              | `~/.bot-hq/`        | Context Library + sqlite DB location           |
| `RUST_LOG`                     | `info,bot_hq=debug` | tracing-subscriber EnvFilter                   |

A source build uses the same `~/.bot-hq/` as an installed release. Set
`BOT_HQ_DATA_DIR` (e.g. `~/.bot-hq-dev/`) only if you run both and want them kept
apart — otherwise they share one Context Library, sqlite DB, and instance lock.

</details>

### Architecture in 60 seconds

- **Stack:** single Rust binary — Tauri v2 shell + React 18 UI, with the Rust core
  on a Tokio multi-thread runtime. Tauri owns the OS main thread.
- **One agent backend:** every participant is spawned as `claude -p` in
  stream-json mode, with bot-hq's role prompt appended and a per-agent MCP
  config, and the model swapped via `ANTHROPIC_BASE_URL` /
  `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_MODEL` — which is how a non-Anthropic
  model runs through the same CLI. (A second, in-process Rust agent loop existed
  as an opt-in until rc3 D9 removed it; the CLI is the only connector.)
- **One MCP server:** an **internal** one (UI-signaling tools served to the
  agents) on an ephemeral localhost port
- **Storage:** sqlite via sqlx — messages, sessions, agent/model configs, the
  durable awaiting-input tray, IPAV session documents, plugins, and the searchable CL
  index.
- **Policy enforcement:** two layers over per-project rules (push gate, force-push,
  branch pattern) — MCP tool calls as the primary path, git hooks as a deterministic
  backstop. Audited to `violations.jsonl`.

## Internal MCP tools (served to child agents)

bot-hq exposes a set of UI-signaling tools to each spawned agent (parking questions
for you, requesting approval, reading/writing session docs, searching the Context
Library, advancing the IPAV phase, and so on). A role without the matching
capability is blocked from the
action-taking tools — that role boundary is enforced server-side, not by convention.

<details>
<summary><b>Full internal tool list</b></summary>

| Tool | Purpose |
|---|---|
| `ask_user_choice(question, options)` | Park a structured question for the user. Returns a parked ack; the pick arrives out-of-band. |
| `mark_awaiting_user(reason)` | Declare the session's HALT (D35): the ring stops where it stands, the single halt slot carries the reason, the declarer's own in-flight generation is interrupted, and the user gets the floor. Refused when the reason names a peer (use `halt` for a legitimate user-wait that must mention a role). |
| `peer_ack(final?)` | Say you have converged and end the round instead of bouncing another acknowledgment. A content-free ack (or `final: true`) ends the turn as a DONE vote toward consensus; a substantive turn stays an ordinary turn with the ack recorded as overridden, so a review is never silently downgraded to agreement. |
| `halt(reason?)` | Yield to the user and unlock the chat input (sets awaiting, which outranks busy). Like `mark_awaiting_user` framed as a yield. Needs the `halt` capability. |
| `request_approval(kind, action, question, options)` | The agent's own yes/no (or a choice of ways) on an action of its — any labels. Parks in the TRAY like a question, audited in violations.jsonl, blocks nothing; the host's gates (`action_gate`, the push gate) are the session blockers. |
| `action_gate(command \| command_path, require_approval?, approve_after?, timeout_secs?)` | Run a Bash command the Tool Gate blocked: bot-hq surfaces Approve/Reject and, on approve, executes it in the session repo and returns the output. `command_path` hands over a long script as a file: its text (≤ 256 KiB, read once) IS the command — classified and run exactly like inline text — and the reply and `gate_status` carry its sha256. `timeout_secs` (1–600, default 120) bounds the run. |
| `check_commit_message(message)` | Pre-commit grep of a proposed message against the project's forbidden-words policy. Returns `ok` or `forbidden_word:<w>`. |
| `flag_finding(severity, summary, …)` | Needs `file_finding`. File a review finding; a `blocking` one gates the executor's next `git commit` and `git push` until resolved. (`eyes_flag` is the pre-1.0 name, accepted as an alias.) |
| `disposition_finding(finding_id, status, reason)` | Needs `disposition_finding`. Resolve a finding (`fixed` / `rebutted`), clearing the commit gate. |
| `gate_history(limit?, grep?)` | This session's gate ledger, newest first (default 20, at most 100): each gated command's 8-char id, time, issuer, state (queued / pending / approved + exit code, run time, output size / rejected with the user's words / withdrawn) and the command, redacted. Read-only; `gate_status(id)` gives one gate's output. |
| `get_finding(finding_id)` | Read one finding of this session whole (its full text, where it points, who filed it, status, disposition) by its id or 8+ characters of it. The lists elsewhere abbreviate. Ungated. |
| `check_open_findings()` | Check for unresolved blocking findings before committing. Returns `ok` or the blocking list. |
| `override_reviewer_block()` | Needs `override_reviewer_block`. Escape valve for the fail-closed "reviewer is down" commit block. |
| `approve_finding(finding_id)` | Needs `approve_finding`. Sign off that an escalated fix the executor marked fixed is genuinely resolved. |
| `close_session()` | Ask the host to close this session. |
| `list_my_pending_questions()` | List questions THIS agent has parked but haven't been answered. Used to avoid duplicate retries. |
| `withdraw_question(choice_id)` | Withdraw a stale parked question. |
| `supersede_question(choice_id, …)` | Replace a parked question with a rephrased one (links old→new). |
| `cl_index_search(project, query?)` | Search the SQLite-backed Context Library index — lightweight rows, so an agent can decide what is worth opening. |
| `cl_retrieve(project, query, paths?, budget_tokens?)` | Pull ranked CL CONTENT inline under a token budget, instead of the search-then-read-whole-file loop. The 95% path for getting CL knowledge on a topic. |
| `cl_folder_search(project, query?)` | Search CL folder descriptions (folder-level parallel to `cl_index_search`). |
| `cl_register_read(project, file_path)` | Audit insert recording which CL file the agent read. |
| `cl_register_folder_description(project, folder_path, …)` | Write a CL folder description (needs `write_context_library`). |
| `cl_write_file(project, file_path, content \| content_path \| session_doc)` | Create, replace or append to a CL file directly (needs `write_context_library`; auto-rescans). `session_doc` copies one of the session's documents byte for byte. |
| `cl_edit_file(project, file_path, old_string, new_string, expect_occurrences?)` | Correct a passage of an existing CL file in place — exact old→new, the count asserted — behind every `cl_write_file` guard (needs `write_context_library`). |
| `cl_rescan(project)` | Re-stat a project's CL directory after creating new files. |
| `advance_phase(target)` | Cast your vote to advance the IPAV phase; it moves when every active participant has voted at the same state of the work (D37). |
| `request_phase_advance(target, reason)` | Request a user-acknowledged phase advance before an irreversible step. |
| `session_doc_write(slug, body \| content_path, phase?, mode?)` | Upsert a per-session scratch doc (replace or append); `phase` surfaces it in the IPAV tabs; `content_path` takes the body from a file. |
| `session_doc_edit(slug, old_string, new_string, expect_occurrences?)` | Correct a passage of an existing session doc in place — exact old→new, the count asserted; the previous body is archived. |
| `session_doc_search(query?, phase?)` | List this session's scratch docs, bodies within a 48 KB budget (a larger doc is listed with its size and headings); `phase` filter for cross-phase retrieval. |
| `session_doc_read(slug, heading?, lines?, grep?)` | Read a session doc by slug — whole, or one section, a line range, or the matching lines. |
| `session_history(source?, record_id?, message_id?, before_id?, offset_bytes?, limit?)` | Read your own session's raw channel or recorded human words under `read_channel`; bounded pages and long-body offsets, without advancing delivery cursors. |
| `helper_result(batch_id?, before_id?, offset_bytes?)` | Read or page retained helper findings and compact traces in this session; available to reviewers without the helper-launch grant. |
| `delegate_tasks(action, …)` | Opt-in managed read-only helpers: list eligible saved models (Claude connector including gateways; Codex on Unix), start an idempotent batch, wait up to 45 s for status, or cancel. The parent owns integration and verification; recent excerpts share one document, with retained details in `helper_result`. |
| `app_control(action, …)` | Opt-in session reads, decisions, queued messages, lifecycle, roster and configuration controls, with current-role revocation and an attributed audit. Answers require the choice hash; messages use retry IDs and offer delivery receipts. Event watches remain in progress. Ordinary roles cannot use it. |
| `send_session_message(session_id, request_id, text)` | Opt-in (`message_sessions`) attributed peer text into another open session: a host row opening `Message from <slug> of <session> (relayed peer text, not a direction):` with the text quoted under it — a peer's line, never a direction — queued behind the target's turn, gates, Pause and halts. Stable `request_id` retries; refused for the caller's own session, a closed target, a controller-holding target that has not opted in, a fourth relay to one target since the sender's own user last spoke in the sender's session, or two inside a minute per target. Audited. |
| `session_message_status(session_id, message_id)` | Delivery receipts for a message the caller relayed — its own rows only; receipts are not replies. |
| `web_search(query, engine?)` | Search the web via a headless webview, so non-first-party models without a server-side search tool can fetch live results. |
| `terminal_exec(command, wait_ms?, block?, to_job?)` | Run one command in the session's Terminal subtab PTY (user-visible). Blocking by default: waits until the shell is back at its prompt and the output is quiet, and returns the captured tail (a command still holding the terminal at `wait_ms` is named); `block:false` for long-running processes. While another program holds the terminal (a pager, a server, a REPL) the command is refused naming it, unless `to_job:true` says to type into that program; a password prompt (`sudo`, `ssh`…) is never typed into. Gate-matched commands are refused (route via `action_gate`). |
| `terminal_read(lines?, raw?)` | Tail of the session terminal's scrollback as plain text, as the screen shows it — escape sequences removed, `\r` and backspace redraws applied (default 100 lines, max 500; `raw:true` for the bytes) — evidence agents can paste into chat or IPAV docs. `terminal_exec`'s output is rendered the same way. |
| `webview_screenshot()` | Capture the bot-hq webview for agent-driven UI testing; the reply carries the route and session the window showed just before the capture (sampled metadata). Never blocked by a lease. |
| `webview_lease(ttl_secs?)` | Take or renew the exclusive right to mutate the shared bot-hq window for up to 60 s: other callers' webview actions are refused `leased` first; the lease is bound to the caller's current credential and its generation is rechecked by every action at the moment it would act. Reports whether the window acknowledged the transfer. |
| `webview_release()` | Give the lease up (holder only). |
| `webview_click(selector, expected_route?, expected_session_id?)` | Click a DOM element after the lease, route (path-segment prefix), session (exact `/sessions/<id>`) and selector guards passed inside the window; returns `{outcome: done\|refused\|unknown, ok, matched, route, session_id, reason?}` — `unknown` means the window did not answer and the click may still run. |
| `webview_type(selector, text, expected_route?, expected_session_id?)` | Set an input/textarea/select/checkbox the React-friendly way, same guards and reply; refuses `ambiguous_option`, `no_option`, `bad_checkbox_value`, `not_editable`. |
| `webview_scroll(selector?, y, expected_route?, expected_session_id?)` | Scroll an element or the page, same guards and reply. |
| `webview_press_key(key, selector?, expected_route?, expected_session_id?)` | Dispatch a keypress on the selected element (never falling back to the focused one when the selector misses), or on the active element when no selector is given; same guards and reply. |
| `pass_turn()` | Decline this turn — recorded in the chat so the user sees you were asked and chose to stay quiet. Not the same as being finished: a pass counts toward nothing and cannot settle the session on its own. |
| `file_feedback(kind, title, body)` | File an issue or idea about BOT-HQ ITSELF into a queue a later session works through. Never interrupts the user, never surfaces mid-session. |
| `resolve_feedback(id, status, reason)` | Close a row of that queue as `done` (naming the commit) or `dismissed` (naming whose decision), from a session on the bot-hq project only. The Feedback panel shows the reason and who closed it; the user can reopen the row there. |
| `prod_read(sql \| sql_path, statement_timeout_ms?, approve_after?)` | Read-only SQL on the project's production Postgres (configured in its policy.yaml), parked for the user with the SQL on the card. SELECT/WITH/EXPLAIN/SHOW/TABLE/VALUES only, and SQL that could be read two ways (a nested comment, an escape string, a backslash) or calls a function acting outside the transaction (`pg_terminate_backend`, `dblink`) is refused; one transaction that bot-hq's own first statements make read-only, with a statement timeout; the password is passed in psql's environment at approval, never in the command. Configure a read-only database user: that is the real boundary. |
| `read_gate(command, approve_after?)` | Park ONE read the project's policy lists (`production_reads` / `staging_reads`) for the user's approval — the reviewer's own path. One command, piped at most into head/tail/jq/grep/wc/cut, no write verb, no database client (`psql` and the like: use `prod_read`), and a `bq query` only as one plain SELECT/WITH; from the reviewer it parks straight for the user, marked as the reviewer's read. |
| `gate_status(gate_id)` | Current state of a parked `action_gate` command: pending, approved (with output), or rejected. Read this instead of guessing whether a gated command ran. |
| `cl_stale_refs(project)` | Report CL claims that name code the repo no longer has. Report-only; never edits. |

Role boundary (enforced server-side, from the role's capability ticks — `capability::required_for`
is the one mapping, and there is no name-keyed list any more): a tool is refused to any participant
whose role does not hold the capability it needs — `ask_user_choice` needs `ask_user`;
`mark_awaiting_user` and `halt` need `halt`; `request_approval` needs `park_approval`; `action_gate`
needs `gated_bash`; `supersede_question` needs `supersede_question`; `disposition_finding` and
`override_reviewer_block` need their own; `terminal_exec` needs `run_terminal` (a role without it
reads the terminal via `terminal_read`, never types into it); `flag_finding` needs `file_finding` and
`approve_finding` needs `approve_finding`; `cl_write_file`, `cl_edit_file` and `cl_register_folder_description`
need `write_context_library`; `close_session` needs `close_session` (D16). The seeded pair — HANDS holds the
executing set, EYES the reviewing set — is the user's configuration in Settings → Roles, so a role that
holds both can do both; `peer_ack` and `withdraw_question` are ungated (the latter is scoped to the
asker's own rows).

</details>

## Policy enforcement

Each project can carry a `policy.yaml` under
`<data_dir>/library/projects/<project>/`, layered over a machine-wide
`config/general-policy.yaml`. Fields:

- `push_gate: auto | ask` — `auto` lets pushes through; `ask` makes the `pre-push`
  hook surface a per-push Approve/Reject prompt and block on your pick.
- `force_push: blocked | allowed` — controls `git push --force` /
  `--force-with-lease`.
- `per_action_approval: [prefix]` — bash commands that always ask, with no
  remembered approval.
- `branch_pattern: regex` — branch names must match. Empty = no constraint.
- `forbidden_in_commits: [word]` — words the `commit-msg` and `pre-commit` hooks
  block (whole-word, case-insensitive; a project list REPLACES the general one).
- `commit_style: text` — described to the agent, not mechanically enforced.
- `round_cap: N` — laps of the turn ring before the session halts itself
  (empty = inherit, default 500; `0` = off).

`per_action_approval`, `branch_pattern` and `commit_style` are prompt-facing
guidance; `push_gate`, `force_push`, `forbidden_in_commits` and `round_cap`
are enforced.

**Tool Gate.** Beyond `policy.yaml`, a global keyword list (Settings → "Gated Bash
Keywords") gates agent Bash commands: a `gate` keyword blocks the command and routes
it to the `action_gate` tool (Approve/Reject → bot-hq executes on approve); an
`auto_allow` keyword lets it run with no prompt. A keyword matches a command the line
runs (`gh api …`, also through `bash -c`, `$(…)`, `ssh` and wrappers, and spelled
`rm -fr` for `rm -rf`) and, as before, any text of the line — **except** that a
keyword appearing only as text given to a read-and-print tool (grep, echo, printf,
cat, head, tail, wc, cut, tr, jq, diff, ls, ps and a few more), on a line that runs
nothing else and writes no file, **no longer parks**: `grep -rn 'gh api' src` runs
without a prompt.

**Two layers.** (1) MCP tools (`request_approval`, `action_gate`, …) are
the primary path — agents call them before the corresponding bash op, and skipping
logs a `Denied` violation. (2) Git hooks (`commit-msg`, `pre-commit`, `post-commit`,
`pre-push`), installed in the working repo by `bot-hq install-hooks`, re-resolve the
policy and decide the exit code — a deterministic backstop for when an agent's
context drifts. Hooks are idempotent and respect foreign hooks (write a `.bot-hq`
sidecar instead of clobbering). The audit trail lives at
`<data_dir>/.local/violations.jsonl` (viewer in Settings → Violations).

## Driving bot-hq from another MCP client — REMOVED

bot-hq used to expose a second MCP HTTP server so an external agent could manage
sessions without the GUI. **It was removed on 2026-08-17** and demoted to a future
plugin; the endpoint, its bearer token and the `BOT_HQ_EXTERNAL_MCP_*` env vars
are gone. See `ARCHITECTURE.md` § "The external driver — REMOVED" for what was
deleted and where the design record lives.

## Security caveats (v1)

- **Plaintext auth tokens.** `models.auth_token` (and the legacy `agent_configs.auth_token`) is stored as plaintext
  sqlite at `<data_dir>/.local/bot-hq.db` (default user-only mode bits). Any backup
  of `<data_dir>` (Time Machine, cloud sync, rsync) captures these. Moving to
  the OS keychain is future work.
- **Policy audit is local-only.** `violations.jsonl` is an append-only audit trail;
  nothing ships it off-host. Hook a sidecar reader if you need it centralized.

The trust boundary — what bot-hq trusts, what it does not, and how to report a
vulnerability — is in [`SECURITY.md`](SECURITY.md).

## Testing

```bash
cargo test                          # Rust unit + integration suites
cargo build --release               # production binary
```

The suite covers the lib units plus the signaling and storage integration tests,
the repo guards (`tests/codebase_map_test.rs`, `tests/retired_identifier_test.rs`,
`tests/phase_vote_wiring_test.rs`), and the frontend Vitest suite. Pass counts
drift each commit; CI (`.github/workflows/test.yml`) is the live record.

---

Licensed under [MIT](LICENSE).
