# Native tasks and the project Driver — Implementation Plan

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** a per-project planner inside the app that starts, follows and steers native Claude Code background sessions, plus one text Driver per project on Codex.

**Architecture:** a new area `src/native/` behind an import border, with its own SQLite file and one module that runs the `claude` command. Existing files are touched additively only; no existing hook, policy or session behaviour changes.

**Tech Stack:** Rust (tokio, sqlx-sqlite, portable_pty), the `claude` and `codex` CLIs, React + TypeScript, vitest.

**After the build:** what was built is described in `ARCHITECTURE.md` (§Native tasks, §The menu bar) and placed in `CODEBASE.md` (area O). Where they and this plan differ, the plan is history and they are what the code does.

**Where the design lives:** the design, its measurements and the review record are in the planning session's documents, not in this repository. Where "corrections after review" and a task disagree, the corrections win.

---

## Build plan, slices 1 and 2

I'm using the writing-plans skill to create this plan. At the start of Apply the same text, with client names removed, is committed as `docs/plans/2026-11-10-native-tasks-and-driver.md` (the repo is public).

**Goal:** a per-project planner inside today's app that starts, follows and steers native Claude Code background sessions, plus one text Driver per project on Codex.
**Architecture:** a new area `src/native/` with a hard import border, its own SQLite file, and one module that runs the `claude` command. Nothing existing changes behaviour; edits to existing files are additive and listed in T0.
**Tech stack:** Rust (tokio, sqlx-sqlite, portable_pty via `core::terminal`), the `claude` 2.1.3xx and `codex` 0.163 CLIs, React + TypeScript, vitest.

**Rules for every task:** failing test first, then the code, then `cargo test <filter>` (or `npx vitest run <file>`), then one commit (`check_commit_message` and `check_open_findings` first; imperative subject; no push). After each group: the five gates of the project conventions. Every new source file gets its row in `CODEBASE.md` in the same commit (`tests/codebase_map_test.rs` fails otherwise). No client name in code, tests or commit messages.

## T0 — what existing files are touched, and how (all additive)
`src/lib.rs` (`pub mod native;`) · `src/main.rs` (a `native-hook` CLI arm beside `policy-check` at :62–74; `.manage(Arc<NativeState>)` beside :546–549; the opt-in menu-bar preference) · `src/core/terminal.rs` (a keyed constructor; `spawn` at :161 and `TerminalRegistry::ensure` at :582 keep their behaviour) · `src/tauri_specta_gen.rs` (`collect_commands!`) · `src/tauri_events/types.rs` (two event names) · `Cargo.toml` (tauri `tray-icon`) · `frontend/src/Router.tsx` · `frontend/src/app/Shell.tsx` · `frontend/src/Providers.tsx` · `frontend/src/app/SessionTerminalTab.tsx` (extract a generic pane; the wrapper and its test stay) · `CODEBASE.md`, `ARCHITECTURE.md`, `CHANGELOG.md`.
**Not touched:** `migrations/` and the main database (the previous binary must still boot), `src/policy/`, `src/core/sequencer.rs`, `src/agents/spawn.rs`, `src/agents/codex/spawn.rs`, any installed git hook.

## Slice 1 — tasks run natively
**T1. The border.** Create `src/native/mod.rs` (area doc only) and `tests/native_border_test.rs`. Test `native_area_imports_only_what_it_may`: for every file under `src/native/`, every `crate::` path it names must start with one of `crate::native`, `crate::process`, `crate::paths`, `crate::text`, `crate::core::terminal`, `crate::agents::codex::client`, `crate::meeting::{github,web,external,history,patch}`, `crate::tauri_cmd::error`; `crate::signaling::bridge` is allowed in `src/native/library.rs` only. A second test plants a forbidden import in a string and proves the detector catches it. Commit: `test: fence the native area's imports`.

**T2. The area's own database.** `src/native/db.rs`: `NativeDb::open(path)`, `NativeDb::memory()`, schema v1 created by `CREATE TABLE IF NOT EXISTS` under `PRAGMA user_version = 1`; file `<data>/.local/native/native.db`. Tables: `projects_native`, `tasks`, `runs`, `ops`, `follow_ups`, `copies`, `driver_turns` (columns as in the handoff's draft). Tests: opens twice without change; `UNIQUE(project, number)`; a task with no run; states refuse unknown values. Commit: `feat: add the native area's own database`.

**T3. Task files.** `src/native/taskfile.rs`: `parse(text) -> TaskFile { number, title, source, brief, decisions, log }`, `render`, `append_log_line`. Identity is the `task:` number in the front matter. `src/native/library.rs`: `read(project, rel)`, `write(project, rel, content, append)` over the bridge's library functions with writer label `driver` or `planner`; it refuses `driver-boundaries.md` for writes. Tests: round trip; a renamed file keeps its task; unknown sections preserved; the boundaries refusal. Commit: `feat: read and write task files in the library`.

**T4. The `claude` wrapper.** `src/native/claude_cli.rs`: `trait ClaudeCli { fn launch(&self, cwd, name, settings, prompt) -> CliReply; fn resume(&self, cwd, session_id, prompt) -> CliReply; fn agents(&self) -> Result<String>; fn stop(&self, short_id) -> CliReply; fn remove(&self, short_id, discard: Option<&str>) -> CliReply; }`, `RealClaude` (through `crate::process::command`; environment reduced to HOME, USER, LOGNAME, SHELL, TERM, LANG, PATH; each call time-bounded), `argv_launch` = `["--bg","-n",name,"--settings",file,"--",prompt]`, `argv_resume` = `["--bg","--resume",id,"--",prompt]`, `read_reply(text) -> Reply::{Backgrounded{short,name}, Woke{short}, Copy{of,new}, NotTrusted, Other}`. Tests on argv (the prompt is always after `--`, no variadic option before it) and on the four reply texts recorded in evidence §4, §21, §22. Commit: `feat: wrap the claude background-session commands`.

**T5. Reading the registry.** `src/native/registry.rs`: `parse(json) -> Vec<AgentRow>`, `sight(read: Result<&[AgentRow]>, session_id) -> Sight::{Working, Idle, Waiting(String), NoProcess, Gone, Unknown}`. Rules: a failed read is `Unknown`; a missing row is `Gone`; `NoProcess` only for a row that matches the FULL session id and carries no pid; `copies_of(rows, name, session_id)` = rows with our name and another id. Tests from the rows recorded in evidence (§4, §8, §11, §22) plus unreadable JSON. Commit: `feat: read session state from claude agents`.

**T6. The native checkout.** `src/native/checkout.rs`: `ensure(project, user_repo, dest) -> Checkout` (clone from the user repo's `origin` URL when absent), `managed_hooks(dest) -> Vec<PathBuf>` (any hook carrying `managed-by: bot-hq policy-check` refuses the checkout), `refresh(dest) -> Base { branch, commit }` (`git fetch origin`; the base is what `origin/<default>` points at; a clean default branch is fast-forwarded; a dirty or unexpected tree is left alone and reported; never reset, never clean), `local_settings(user_repo) -> Option<Value>` (reads the user's untracked `.claude/settings.local.json`, read-only). Tests with temp repos: clone from a bare remote; a planted managed hook refuses; a dirty tree is untouched and reported; the base commit is the remote's; a broken local settings file is reported, not fatal. Commit: `feat: keep a native checkout per project`.

**T7. Launch settings and the hook arm.** `src/native/launch.rs`: `write_settings(run, local: Option<Value>, socket, exe) -> PathBuf` = the user's local settings merged under `hooks.Stop: [{hooks:[{type:"command", command:"<exe> native-hook turn-end --socket <p> --run <id>", timeout:<wait+5>}]}]` (hook arrays are concatenated, never replaced). `src/native/hook.rs`: `run(args, stdin) -> i32` reads the hook's JSON, asks the app over the Unix socket, prints `{"decision":"block","reason":"[follow-up <tag> from <the Driver|you, through bot-hq>] <text>"}` or nothing; every failure prints nothing and exits 0. `main.rs` arm `native-hook`. Tests: merge keeps the user's hooks; the arm prints nothing when the socket is absent, refuses, or times out; the printed JSON parses. Commit: `feat: start tasks with a launch-only settings file`.

**T8. Follow-ups, delivered once.** `src/native/followups.rs`: `enqueue(run, text, from) -> tag`, `claim_at_turn_end(run) -> Option<FollowUp>` (oldest queued; none while held; state → claimed with route and time, written before the reply leaves), `mark_seen(tag)`, `requeue_unseen(run, transcript)` (a claimed message whose tag is not in the transcript after the turn that claimed it ended goes back to queued). The socket server lives here: one request, one reply, bounded. Tests: order; one per turn end; a second arriving while the first is being carried out goes at the next turn end, including with `stop_hook_active: true`; claim then crash then restart → requeued once, never doubled; held → none. Commit: `feat: queue follow-ups and deliver each once`.

**T9. Transcripts.** `src/native/transcript.rs`: `locate(session_id, hint: Option<&Path>)` (the hook's `transcript_path` first, else `~/.claude/projects/*/<id>.jsonl`, newest), `last_assistant_text`, `pending_question`, `has_tag`, `user_turn_after(ts)`. Tests on fixture lines shaped like the ones copied in `/tmp/pivot-probe/evidence/transcripts*` (with identifiers removed). Commit: `feat: read a session's transcript`.

**T10. The runner.** `src/native/runner.rs`: one mutex per task, every operation journaled in `ops` before it runs. `start(task, by)`: refresh checkout → name `bhq-<project>-t<number>-r<n>-<4 hex>` → write settings → `launch` → confirm the id in the registry under that name → `runs` row with `base_commit`. `follow_up(task, text, from)`: enqueue, then `pump`: `NoProcess` → resume and confirm the SAME id is alive; anything else → leave queued. `deliver_now(task)` (user only): stop → wait for `NoProcess` (bounded; on timeout nothing more is done) → resume. `stop`, `remove` (Claude Code's own refusal text is passed through; the discard token only on the user's second, explicit click), `hold`. `reconcile(op)` for `unknown`. Copies: stop, record in `copies`, keep everything. Tests with a fake `ClaudeCli`: lost launch reply → found by name; `NotTrusted` → `needs_trust`; resume returns `Copy` → stopped, kept, task flagged; registry unreadable → no resume; cap of running tasks; two operations on one task never interleave. Commit: `feat: run native tasks one operation at a time`.

**T11. Watching.** `src/native/watch.rs`: every 3 s, one `agents` read for all runs → sight, worktree path, last line, `seen` follow-ups, new copies → `native:changed`. Idle with no process is shown as asleep, not failed. Tests: sight transitions emit once; an unreadable registry changes nothing. Commit: `feat: watch native runs`.

**T12. The task terminal.** `src/core/terminal.rs`: `TerminalRegistry::ensure_command(key, cmd, cwd, app)` and a constructor that does not set `BOT_HQ_SESSION_ID`; the existing `spawn`/`ensure` call the same inner code with today's behaviour. Keys `native-run-<id>`. `src/tauri_cmd/native.rs`: `native_task_view_open(task_id) -> TerminalOpenView` (`claude attach <short>` in the checkout, reduced environment; marks the run attached), `native_task_view_close` (ends the attach client only). Tests: the existing terminal tests unchanged and green; a keyed terminal has no session variable; open/close flips the attached flag and holds follow-ups. Commit: `feat: show a task's session in a terminal`.

**T13. Commands and events.** `src/tauri_cmd/native.rs`: `native_projects`, `native_project_enable`, `native_tasks`, `native_task_create`, `native_task_detail`, `native_task_set_status`, `native_task_start`, `native_task_follow_up`, `native_task_hold`, `native_task_deliver_now`, `native_task_stop`, `native_task_remove`; registered in `collect_commands!`; event `native:changed`. Test: the command set constructs; views serialize. Commit: `feat: expose native tasks to the window`.

**T14. The screens.** `frontend/src/components/TerminalPane.tsx` (extracted; `SessionTerminalTab` wraps it), `frontend/src/app/Projects.tsx`, `ProjectView.tsx` (tasks by status; each row: title, observed state, last line and age, waiting follow-ups; buttons open, follow up, hold, deliver now with its warning, stop), `TaskView.tsx` (brief, log, terminal), `frontend/src/lib/nativeTasks.ts` (pure view logic). Route `projects` and `projects/:project`, one nav link, one `Providers` line. Tests: view logic (state words, which buttons show); "deliver now" asks before acting; the planner refetches on `native:changed`. The four guard sweeps cover the new files. Commit: `feat: add the project planner`.

**T15. Menu bar, opt-in.** A preference "keep running in the menu bar when the window is closed", off by default; a liveness mark for the watcher (and, in slice 2, the Driver). Test: default leaves window-close behaviour unchanged. Commit: `feat: optionally keep running in the menu bar`.

**T16. Docs and gates.** `CODEBASE.md` area O, `ARCHITECTURE.md` section, `CHANGELOG.md`; then the five gates.

## Slice 2 — the Driver, in text
**T17. The Driver's process.** `src/native/driver/mod.rs`: `DriverHost::start(project)` spawns `codex app-server --listen stdio://` through `crate::process::tokio_command` with an explicit `CODEX_HOME` (the user's own), the project's repo as cwd, and no model, sandbox or feature override; `initialize`, `account/read`, `thread/start` with `developerInstructions`, `dynamicTools` and `approvalPolicy: "never"`; what the reply says about sandbox and approval is kept and shown. A fresh thread per app run, seeded by T19. Uses `CodexClient::start_with_concurrent_handler`. Tests through `tokio::io::duplex` (the client's own test pattern): requests in order; a tool call answered; process exit ends the host cleanly. Commit: `feat: host one Codex conversation per project`.

**T18. The Driver's tools.** `src/native/driver/tools.rs`: `library_search`, `library_read`, `library_write`; `tasks_list`, `task_write`, `task_mark` (recorded as marked by the Driver), `task_start`, `task_read`, `task_follow_up`; `github_issue`, `github_pr`, `github_list`, `github_text` (the meeting's readers on the project's repo); `web_search`, `web_fetch`. No stop, no remove, no deliver-now. Tests: each tool's refusals (a path outside the project's library; the boundaries file; an unknown task); `task_start` goes through the runner; every answer is clipped and redacted like the meeting's. Commit: `feat: give the Driver its tools`.

**T19. Instructions and memory.** `src/native/driver/prompts.rs` (fixed rules: never state the user said something they did not; never invent a date or deadline; start tasks only after the user says the list is settled; a task is done only after its report was checked against the brief; the boundaries file is read-only; keep task files and the library notes current) and `driver/memory.rs` (`digest(project)`: library file names with descriptions, tasks with stored status and observed state, the last daily summary, the last 20 turns; `write_daily_summary`). Stored text reaches the model as data items, never inside the fixed instructions. Tests: the digest is bounded; a task title cannot land in the instruction text. Commit: `feat: orient the Driver from the project's files`.

**T20. Talking to it.** Commands `native_driver_send(project, text)`, `native_driver_history`, `native_driver_status`; event `native:driver`; `turn/start`, or `turn/steer` when a turn is running; every turn saved in `driver_turns`. `frontend/src/components/DriverChat.tsx` (`ChatMessage`, `ChatInput` with only `onSend`, `Markdown`) beside the planner. Tests: a send while a turn runs steers; history survives a restart; the chat shows who said what. Commit: `feat: talk to the project Driver in text`.

**T21. The end-of-turn moment.** When a task's turn-end request arrives and nothing is queued, the Driver gets one bounded turn (default 20 s; the hook's own limit 30 s) with the task's last message and brief. A `task_follow_up` made in time is claimed by that request; a late one stays queued; a busy or absent Driver releases the hook at once. Tests: in time; late; Driver down; two tasks ending together each get their own answer. Commit: `feat: let the Driver read each turn's result`.

**T22. Docs, gates, and the check-in.** Docs as T16; the five gates; an isolated release build; then a restart through an approval card, and the checks of §11 on the real app with the user: first native start in the pilot project (trust prompt, local settings in effect inside the task's worktree, no trailer, what reached the remote), a follow-up by each path, quit and reopen, the Driver's "check movements", "settled, go ahead", and a resumed-thread probe.

## What this plan deliberately leaves for the check-in
Whether project settings loaded at start still apply after the task moves into its worktree (T7 folds the local file into the launch file so it does not depend on that; the check still looks). Discord for the Driver: through the user's existing connector if Codex can start it; tried at T22, not promised. Whether a resumed Codex thread keeps its tools.



# Part 2 — corrections after review (HANDS). Where this section and a task above disagree, this section wins.

**C1. One delivery protocol for both routes; no automatic retry on a missing marker (EYES-2 6ab53cd6).** Replaces the state machine in T8 and the resume step in T10.
- States: `queued` → `claimed` → `accepted` | `uncertain`; `cancelled` by the user. There is no `requeue_unseen`.
- A message is claimed (durably, with its route `turn_end` or `resume` and the run id) BEFORE anything leaves bot-hq, on either route. A claimed message is never offered again by either route, so a resume cannot race the turn-end hook for the same message. `pump` claims before it calls `resume`; the hook server claims before it replies.
- `accepted` needs the native record, not just a tag somewhere in the text. Turn-end route: the transcript row Claude Code writes for hook feedback (the user-type row beginning "Stop hook feedback:") carrying this message's tag, in THIS run's session, after the claim time. Resume route: the resumed prompt's own user row carrying the tag, same conditions. The reader follows the transcript when it is relocated (the hook's `transcript_path` first, then the search by session id) and treats a partial last line as not yet readable.
- `uncertain`: a claim with no native record after the bounded wait (turn ended and 60 s passed, or the app restarted with the claim open, or the transcript is unreadable). bot-hq does nothing further on its own. The planner shows it as "may or may not have reached the task", with the text, and two user buttons: send again (a NEW message with a new tag) or drop.
- Automatic re-offer happens only on affirmative non-delivery evidence: the hook arm reported that it printed nothing (socket reply never delivered), or the resume command exited with an error before starting a session and the registry shows no new process for that session.
  - *Superseded in review, and not what was built:* the second case. A wake that ran and ended with an error proves nothing, whatever the registry shows, for the session may have taken the prompt first. As built, a wake's message goes back to the queue only when the command was never run, or when Claude Code refused the folder before anything started; otherwise its claim stands, and the session's own record or the user settles it.
- Added tests: accepted before the transcript shows it (delayed visibility) → stays claimed, then accepted, never re-sent; crash after native acceptance and before the host recorded it → accepted on restart from the transcript; resume racing a turn-end claim → exactly one route holds the claim; partial, unreadable and relocated transcripts → uncertain, never re-sent; affirmative non-delivery → re-offered once.

**C2. The Driver answers Codex's own requests explicitly and keeps the user's Codex settings (EYES-2 f2cfe67f).** Replaces the request handling and the `approvalPolicy` line in T17.
- The Driver passes its own complete handler to `CodexClient::start_with_concurrent_handler` and never returns `None`, so the client's legacy fallback (`answer_server_request`: declines approvals and answers a user-input request with text pointing at `ask_user_choice`) is never reached. Existing callers of the client are unchanged.
- `item/tool/call` → the Driver's tools. A native approval or permission request, or a request for user input → shown to the user in the Driver panel as a pending request with its exact text; answered only by the user's click; nothing is answered in the user's name. If no window can show it within the bound, the request is answered with a refusal whose text says truthfully that nobody was available, and the panel records that. Any other method → a JSON-RPC "method not supported" error, recorded.
- No `approvalPolicy`, sandbox, model or feature override is passed at `thread/start`: the user's own Codex configuration decides. What the reply reports (sandbox type, approval policy, model) is stored and shown in `native_driver_status`.
- Added tests: a `requestUserInput` reaches the panel and the model receives only the user's own answer; an approval request under the configured policy reaches the panel; with no window the truthful refusal is sent and recorded; no test path reaches the legacy fallback (a test fails if the Driver's handler returns `None`).

**C3. Registry reads use `claude agents --json --all`** (T4, T5, T10, T11), so a completed or stopped session's row is present when the no-process predicate is evaluated.

**C4. Smaller fixes (EYES).** One timing rule: the turn-end wait is 20 s and the hook's own `timeout` is 30 s, in slice 1 and slice 2 alike (T7, T21). §8's prose is narrowed to T1's list: the new area does not use the main storage at all. T17: the Driver's working directory is the user's own project checkout, used read-only. The schema of T2:
```
projects_native(project TEXT PRIMARY KEY, checkout_path TEXT NOT NULL, remote_url TEXT NOT NULL, git_rule TEXT, max_running INTEGER NOT NULL DEFAULT 3, created_at TEXT NOT NULL)
tasks(id INTEGER PRIMARY KEY, project TEXT NOT NULL, number INTEGER NOT NULL, file_path TEXT NOT NULL, title TEXT NOT NULL,
      status TEXT NOT NULL CHECK(status IN ('idea','agreed','running','done','dropped')), status_by TEXT, status_at TEXT,
      hold INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(project, number))
runs(id INTEGER PRIMARY KEY, task_id INTEGER NOT NULL REFERENCES tasks(id), name_tag TEXT NOT NULL UNIQUE, claude_session_id TEXT UNIQUE, short_id TEXT,
     base_commit TEXT, launch_settings_path TEXT, transcript_path TEXT, worktree_path TEXT, branch TEXT,
     sight TEXT NOT NULL DEFAULT 'unknown', waiting_for TEXT, last_line TEXT, last_seen_at TEXT, started_at TEXT, ended_at TEXT)
ops(id INTEGER PRIMARY KEY, task_id INTEGER NOT NULL, run_id INTEGER, kind TEXT NOT NULL CHECK(kind IN ('start','resume','deliver_now','stop','remove')),
    requested_by TEXT NOT NULL CHECK(requested_by IN ('user','driver')), payload TEXT,
    state TEXT NOT NULL CHECK(state IN ('queued','running','succeeded','failed','unknown')), outcome TEXT, started_at TEXT, finished_at TEXT)
follow_ups(id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL REFERENCES runs(id), tag TEXT NOT NULL UNIQUE, text TEXT NOT NULL,
           from_actor TEXT NOT NULL CHECK(from_actor IN ('user','driver')),
           state TEXT NOT NULL CHECK(state IN ('queued','claimed','accepted','uncertain','cancelled')),
           claim_route TEXT CHECK(claim_route IN ('turn_end','resume')), claimed_at TEXT, accepted_at TEXT, created_at TEXT NOT NULL)
copies(id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, claude_session_id TEXT NOT NULL, cwd TEXT, first_seen_at TEXT, stopped_at TEXT, note TEXT)
driver_turns(id INTEGER PRIMARY KEY, project TEXT NOT NULL, channel TEXT NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL, created_at TEXT NOT NULL)
driver_requests(id INTEGER PRIMARY KEY, project TEXT NOT NULL, method TEXT NOT NULL, body TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('pending','answered_by_user','refused_unattended','unsupported')), answer TEXT, created_at TEXT NOT NULL, answered_at TEXT)
```



**C5. A failing Driver handler can never reach the legacy fallback (EYES-2 4965bba0).** Adds to C2 and to T0/T17.
- `src/agents/codex/client.rs` joins T0's list with ONE additive constructor, `start_with_concurrent_handler_and_failure(reader, writer, handler, on_failure)`, where `on_failure: Arc<dyn Fn(&str, &Value) -> ServerAnswer + Send + Sync>`. In it, a handler that returns `None`, panics, or whose worker task fails is answered by `on_failure`, never by `answer_server_request`. The three existing constructors and their behaviour are not edited; the shared reader code takes the fallback as a parameter whose default for those constructors is today's function.
- The Driver's `on_failure` answers every method with a JSON-RPC error saying the request could not be handled by the host, and records it in `driver_requests` as `unsupported`. It never produces an approval decision, a permission grant, or user-input text.
- Tests: a handler that panics on `item/tool/requestUserInput` → the server receives the error, and no byte of the legacy redirect text; the same for an approval request (no decision is sent); a handler whose task is cancelled → the same; the three existing constructors still give today's answers (the client's existing tests unchanged and green).

**C6. Existing files touched beyond T0's list, found while building.** All additive; no existing entry point changes what it does.
- `scripts/test-windows.ps1`: one `--test` line per new file under `tests/`. The repo's own guard (`the_windows_script_names_every_integration_target`) fails without it.
- `Cargo.toml`, `Cargo.lock`: `proc-macro2` as a dev-dependency, so the border test reads source as tokens. It was already in the lockfile.
- `src/signaling/bridge/cl_write.rs`: one new write operation and its entry point, `cl_write_file_if_unchanged`. A replace lands only over the body its writer read, or only where there was no file, compared under the library lock in the same critical section as the write. The native area's writers have no session row, so the session-keyed replace guard has no base for them. `cl_write_file`, `cl_edit_file` and their tests are unchanged.

**C7. The border as built (replaces the list in T1).** Each file under `src/native/` is read as Rust tokens.
- Everywhere in the area: `crate::native`, `crate::process`, `crate::paths`, `crate::text`, `crate::core::terminal`, `crate::agents::codex::client`, `crate::meeting::{github,web,external,history,patch}`, `crate::tauri_cmd::error`.
- In `library.rs` alone, as single items: `crate::signaling::SignalingBridge` (the bridge module itself is private and cannot be named) and `crate::meeting::tools::cl_exclusion` (the rule the meeting's reads refuse by).

**C8. A task number two files carry is held by neither** (adds to T3, T10, T13). `taskfile::index` reports both files; the task has no brief to run from until the user removes or renumbers one. T10 refuses to start such a task.
