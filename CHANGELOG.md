# Changelog

Releases, newest first — [Keep a Changelog](https://keepachangelog.com/) shape.
Work between releases accumulates under **[Unreleased]**; a release moves that
block under its version heading. Development history before 1.0.0 lives in git
and in `docs/rebuild-archive/`.

## [Unreleased]

**Clean turns clear account limits without scanning the participant table.**
When no mark matches, the check leaves the SQLite writer available. When a
mark clears, its address is kept in the same transaction.

**Pause releases a stale wait when output catches up.** A new event arriving
after an empty queue no longer inherits the earlier event's wait.

**Failed window commands are named in the app log.** The log records the
command name, with repeated failures suppressed between warnings. A driver-log
line discarded before commit or whose commit fails counts as a lost write in
machine state. The reply can return while the log commit finishes.

**Parallel database reads contend less.** The bundled SQLite build now uses
separate page-cache groups for its connections. Machine state reports whether
the linked library enables SQLite's memory-management option.

**Linux Pause can confirm a process stopped during launch.** When the kernel
shows a parent is waiting for its stopped child to finish starting, Pause can
recognize that the group is at rest.

**Participant output and journal writes retry when SQLite is busy.** A contended write has
time to finish before the next row proceeds. Machine state shows retry and loss
counts, including lock failures on Send and other channel writes that get one try.

**Pause accounts for slow participant output.** If a slow write holds up a
participant's output, Pause waits up to eight seconds for it to catch up. A
commit or push that just started is less likely to be interrupted.

**Project Drivers stay quiet across restarts.** Re-listed halts and decisions
remain in the journal without waking a watch that already acknowledged the
original. Classic Restart agents leaves unworked dormant Drivers down, and
quiet startup waits for a turn or new input before showing needs direction.
The project editor explains when a worked Driver keeps its checkout. Classic
Rescan all projects includes registered projects without indexed files.

**Relay is arranged by project.** The Desk has one card for each registered
project: how its Driver stands, what it said last and what waits for you there,
by kind. A project opens on its Driver, with its Queue, its sessions and agents,
its documents and its Library beside it. What waits for you across all projects
stays in the top bar, and Day lists the open cards of each project. The Driver
radio, the global Queue and the global Agents page are gone; old links lead to
the project they belong to.

**A project's documents are all in one place.** The list includes closed
sessions and older versions, and a document is read when you open it.

**A project's pages in Relay, after a first look.** Everything in a Driver's
conversation opens at the newest row and scrolls. A reviewer's notes open at
themselves, above the document they are about. The way back from a document, a
session or a task finds the list as you left it, with its filter and what you
had opened. A document for you that could not be read offers Try again. For you says how many documents match among those read so far. A
Driver that has never worked reads Ready whatever waits in its project, Day says
which projects it lists, and the whole head of a Desk card opens its project.
An old link to a Driver's session that names no readable place in the record now
leads to the project too.

**The way back in Relay keeps what you had open.** A document you read on Day
still stands open, at the same lines, when you come back to it. In Everything of
a Driver's conversation, so do an opened group of tools and a raw text in it. In
a project's documents, All and For you each keep their place also when a
document above it was still being read as you switched. Where you were inside a
document that you then closed in the other list, you stand at its row.

**Messages in Everything no longer overlap.** After the way back from Lines, a
scroll or a fold could draw the next rows over the message you had been reading,
or leave a gap under it.

**A chat that is at its newest line says so.** When you fold a group of tools at
the end of a chat, it follows what comes next again. Before, "Jump to latest"
stayed there and new lines did not come into view. This holds in both
interfaces.

**A chat opened again at once misses no message.** One that arrived within
seconds of the chat's first read could be missing when you closed the chat and
opened it again. This holds in both interfaces.

**A group of tools stays open when older messages load.** You stay at the
passage you were reading in it, also when earlier calls join the group or the
output you read moves to its call.

**Everything opens again where you read, however far back.** After "Load 300
older", the way back from Lines could land on another message. You stand at the
same lines now, also when new ones came meanwhile. The newest 3,300 messages of
a chat you leave stay loaded. Further back they are read again, and until the
one you were at is there, you see the oldest message loaded so far.

**One Driver that could not be read no longer clouds the whole Desk.** Its own
project's card says "not fully read" and stands apart, and the others say what
they are. bot-hq asks again within seconds instead of half a minute.

**Rescan all projects means all of them.** In the Library it takes every project
whatever you have typed into the search, and waits until the file index has
loaded.

**Registered projects get a built-in Driver.** Existing controllers can keep
their conversations as project Drivers. Drivers that have worked return when
the app starts, while a new Driver runs when it receives its first input.
Drivers watch their own projects and sessions they direct by default. Project
document history includes closed sessions and archived versions.

Opening a Classic view keeps an unworked Driver dormant until explicit
input. Worked Drivers keep their checkout so their saved conversation and
diff anchor remain usable. The next Driver takes the project's current folder.
Unregistering or deleting a project confirms its Driver has stopped before
changing the registration. Project Driver watches keep closing events and
unacknowledged history for sessions they directed.
Both machine-state reads count untouched dormant Drivers without waiting input
separately so they leave room for halted workers.

**Short comments and API fields get a fresh review.** If every published value is shorter than 40 characters after trimming whitespace, the gate asks the reviewer to read the command. A word like `done` in an earlier message can no longer clear a comment for approval or automatic publication on its own.

**The Desk clock updates on the minute and half minute.** The shared timer realigns after a delay so a new ticker entry no longer routinely appears a minute ahead of the clock.

Relay now labels a question with a single option “Question · 1 option” in the Queue and at a Driver’s station.

**Halt banners give clearer directions in both interfaces.** With no question open, a halt waiting on you asks for a message. A timed halt explains that it wakes by itself and a message resumes it sooner.

**Drivers can check the Mac’s power before a long wait.** Both machine views show the power source, battery percentage when available, and idle sleep setting. A warning explains that sessions, host commands and timed halts stop while the Mac sleeps. This read leaves sleep settings alone and never keeps the Mac awake. Power information is unavailable on Linux and Windows.

**Approved commands survive a Driver’s turn ending.** When a Driver approves a parked command, the app finishes the run and delivers its result even if the call disconnects. After 30 seconds the Driver can move on and check the card for the outcome. The command keeps its own time limit.

**GitHub CLI help skips Tool Gate keywords.** A built-in lookup such as `gh pr review --help` can run alone or feed one `grep`, `head`, `tail`, `wc` or `cut` that reads only the pipe. Adding another command restores the usual keyword checks. An explicit request for approval still opens a card.

**A watch update can keep its countdown.** If the woken participant gives an update and the ring then passes a full lap, the session restores the interrupted timer and shows when it will wake. A new halt, a user response or another update by that participant still replaces it.

**A Driver who cannot answer an “only you” card now sees how to relay your request.** Only the asking session can withdraw the card and ask again without the mark.

**Script arguments no longer add spurious file checks.** In `python3 driver.py env python3 task.py`, only `driver.py` runs. Stacked launchers still trigger the folder check when an inner wrapper changes directories.

**A launcher keeps the folder check for scripts.** A command such as `timeout 3 env -C sub python3 task.py` now asks for an absolute script path, just as it would without `timeout`.

**Push approvals stay separate for different remotes.** Retrying a push replaces the waiting card for that branch and destination, even when the preview changes.

**Drivers can include a reason on any request.** A top-level `why` no
longer causes reads, watches or restart previews to fail. Actions that
already record reasons still do. Other actions ignore them.

**A CI watch can explicitly wait for the whole run to end.** With no job
named, `until: ended` works like leaving `until` out, even on a retry.
Only `until: started` needs a job.

**Workers can send their Driver ten updates an hour.** The one-minute gap
still applies. A worker that tries too soon hears when to combine its updates
and send them, and keeps working in the meantime.

**Opening sessions with many documents takes less work.** Both interfaces
load the list of current documents and fetch text only for the ones on
screen. Updates in one session leave other sessions' document lists alone.
If someone else edits a document while you work, Save now gives you a link
to read the version it set aside.

**Delete checks the version you read.** If the document changes while you
decide, the new version stays in place. Reopen it and read it before trying
again. Delete is unavailable while the text refreshes or if the read fails.

**Review follows nested environment commands after assignments.** Script checks also recognize an interpreter launched through another program and redirected input files without extensions.

**Redirected scripts keep the opening shell’s folder.** When a wrapper changes folders, approval still checks the file the shell opened for input. A script passed as a filename follows the wrapper.

**The reader checks folder changes inside environment split strings.** Quoted values keep their argument boundaries, and options inside the string get the same checks as options outside it.

**Environment settings no longer hide a folder change.** An assigned value that looks like a program name no longer stops the reader before it checks the wrapper.

**Gates refuse commands that change the filesystem root.** An absolute path inside a different root can point to a different file from the one reviewed.

**The reader recognizes the BSD environment search path.** It follows a split command after the search path and still checks a script passed to an interpreter.

**Review checks shell templates in parallel jobs.** A fixed shell name no longer hides a command supplied by job input. Extra arguments to a fixed shell program stay data.

**Gates ask for absolute paths when a wrapper changes folders.** A file in the session folder can no longer stand in for a relative script or publication file used in the other folder. The check also applies to waiting cards.

**SSH options no longer hide a remote push.** A port or jump host before a variable destination no longer prevents review of the literal command that follows.

**Approval checks more script files for changes.** The reader follows input redirected to a group of commands and recognizes more interpreter options. It distinguishes an option value from the script that follows it.

**Standalone GitHub CLI help skips publishing review.** The exception applies only to a literal help request for a built-in command. Explicit gate keywords still apply.

**SSH push cards say where the push runs.** The card explains that approval binds no local commit or ref. A local push on the same line keeps its repository checks.

**Read checks continue past punctuation.** An argument containing only spaces and symbols no longer hides a later write verb or SQL statement.

**Option values no longer cut a command short.** When an option value looks like a shell or publishing tool, the reader also checks the remaining arguments for restricted operations, scripts and text to publish.

**Review follows more commands through wrappers.** The reader checks commands piped to `parallel` and literal split strings given to `env`. It distinguishes ordinary data arguments from input that supplies a command.

**Review follows a pipe onto the next line.** A shell reading a command from a pipe receives the same checks even when blank lines or comments follow the pipe.

**Agents can retry a refused replacement without sending the text again.** If a document changed or a Context Library replacement would drop other work or shrink the file too far, the writer gets a short name for the proposed text. Only the latest refusal per writer in a session is kept, in memory for up to an hour. All checks run again on retry.

**A finished review clears a stall immediately.** A reviewer who finishes a quiet turn normally can review the next card without waiting for the watchdog. A dead reviewer stays marked dead.

**Archived document numbers stay with their text.** Once an older version drops out of history, its number no longer points to another edit. A read of a dropped version names the oldest one kept.

**Push cards show what would go out.** The Git hook adds the remote and its address without login details, a commit count, up to five recent subjects and a changed-file count. It flags non-fast-forward updates and names deletions. If local Git cannot supply a preview, the approval still works. Retrying the same push replaces its pending card even when the preview changes.

**Drivers can wake sooner for a card.** If a question is still open after five seconds, its own timer checks whether the Driver can wake. Cards, urgent gates, halts, lines for the Driver, closures, native turn and review endings and conditions can bypass the usual minute between wakes. The gap stays for controller sessions and after ten wakes on the same watch in ten minutes.

**Session headers show when a session isn’t running.** In Relay and classic, a grey dot and “not running” appear beside each enabled participant when the runtime list confirms the session is absent. The header updates when the session starts. Until the first live update, Relay uses the runtime snapshot to show a busy or paused session. If a question is waiting while someone is working, the header shows both.

**macOS screenshots can trim an empty bottom band.** The screenshot tool trims up to 200 extra rows at the bottom only when the width matches the measured page and every pixel in the band is the same color. The tool reports the sampled height and number of rows removed.

**Background commands on macOS and Linux.** When a session closes, a participant is replaced or bot-hq restarts, it also tries to stop that participant’s commands in separate process groups. The restart requester sees which processes were still running at shutdown or whether the check was incomplete. This takes effect on restarts initiated by the updated build.

**The Driver log flags an uncertain configuration change.** If saving a policy or Tool Gate file succeeds but recording the change fails, the log says “outcome unknown.”

**Long role names keep their handoff.** The 64-character limit exempts only the writer’s own handoff name. The masking check still applies.

**FOR YOU items always have a tab.** An agent cannot mark an archive name such as `draft@1` as an action item.

**Edits made while a message comes back are kept.** Changing or undoing an answer still works after a failed refresh. A slow refresh can no longer overwrite new typing or bring back words you erased. If you stage the message again and it goes out immediately, the box clears so you cannot send it twice.

**Agents get a warning before an unsafe document name is saved.** Names longer than 64 characters or containing text that would be masked are refused. Older documents remain readable.

**More room for answers in Relay.** A session title takes at most two lines. Hover to read it in full. Cards on the session’s page keep the author and omit the repeated title.

**A session keeps the name of the model it started with.** If a saved model changes during startup, a later provider refusal still names the row that supplied the configuration.

**Drivers can explain configuration changes.** `app_control admin` accepts an optional `why` for changes. The Driver’s log records the operation, outcome and reason without copying configuration values.

**Driver log times are easier to scan.** New entries use a short UTC date and time such as `Dec 27, 15:09 UTC`. Earlier lines stay as written.

**FOR YOU is limited to custom documents.** Marking a phase document now fails before it changes the text, even if the writer omits the phase.

**Session previews show the latest update.** Quickview compares the last message with the current halt, shows how long ago it happened and includes scheduled wake times. In Relay it also shows when a watch will wake a resting Driver.

**Taking a message back keeps its staged answers.** Even after a window reload, you can edit the message while its answers stay queued for delivery.

**Save keeps intervening edits.** If someone writes to a document after you open the editor, Save keeps their text in an archive and shows who wrote it, when, and the archive name. Creating a document under an existing name also keeps the displaced text.

**Shorter startup instructions.** Participants now receive the detailed
steps for asking questions, requesting approval, halting, closing, writing the
library, routing commands and reviewing work according to their permissions.
Everyone still sees the shared safety rules. Permissions are unchanged.

**Claude Code participants start with fewer tools.** Sessions omit twelve
native tools that can schedule work, communicate outside the session record,
save plugins or switch worktrees. Monitoring, task tracking and search stay
available under the same permissions.

**Claude Code starts with shorter skill descriptions.** In sessions, the
skill list gets an 8,000-character budget by default. You can still call
every skill. An explicit budget takes precedence. Planner tasks are unchanged.

**Staged stays available after a turn ends.** In a paused or idle
session, use Staged to take a message back and edit it. After a fast
delivery, Enter, Send and Stage wait for confirmation or your first edit.

**A delivered message can no longer be sent twice during cleanup.**
In both interfaces the session composer clears delivered text before
you can edit it or send it again with Enter or Send.

**The Planner names both Claude Code and Codex** as options for a
task’s session in both interfaces.

**The station tabs stay put when you switch panes.** The tuned Driver
shows the same status above every pane. Read a halt in Standing or Chat,
or hover over the station for a preview. Opening a card still folds
the stations.

**Relay confirms a staged answer only on the card you answered.**
During a turn, an unanswered card explains what will happen if you
answer now. The message box tells you where to take back an answer.

**Long focus files now have a map.** When a project’s `focus.md` exceeds
96 KiB, agents see the opening, a list of scopes with line numbers and
sizes, and the latest entries. They can find work in the middle without
loading the entire file. Smaller files still appear in full.

**A late pick stays visible to Drivers** (#309). If you answer a question
after it was replaced or withdrawn, the Driver can see what you picked
and when. The replacement points back to that answer. Your words still
reach the asking session and do not approve anything.

**Relay counts open cards**, including those with a staged answer.
The age and “only you” mark stay visible as a card’s title shortens.
For a closed session, look for the card in Find in record. The tuned
station keeps its rest time when Chat shows its last message.

**Expand chat on the Desk** gives the tuned Driver’s conversation the
centre of the window. Read a card or document alongside it, or follow
another station. With Chat expanded, open a worker’s session to reply
to it. **Back to Desk** restores the grid, its filter and your
place. Relay remembers the layout for this run. Other pages and small
windows keep the regular radio. If a narrow window leaves only a card
or document in the radio, widening it restores your place in Chat.
Both layouts keep your place when older messages drop out, the middle
of the conversation changes or a new halt replaces the one you are reading.

**Session tiles label the opening time.** In both interfaces, “Opened”
makes clear that the age is measured from session creation. Relay names
reviewers by their label or role where known and otherwise keeps the
recorded name. It leaves out the current model on a past review.

**Control starts with the Driver’s context reading.** The percentage
says how close the context is to compaction or, when that limit is
unknown, how much of the window is used. Saved readings show the time
recorded. Live readings show when the window received them.

**Click a station’s card count to open its only card or see the list.**
Each row shows the asking session, age and any “only you” mark. If an
open card leaves, the station and Queue show its recorded outcome when
available. A replacement waits for you to select it.

**Take it back checks the answer you saw.** If the pick changed, Relay
shows the new answer and waits for another click. An earlier read can
no longer bring a withdrawn answer back.

**The radio leaves more room for Chat.** A quiet status shares the
heading. Warnings keep their own line. Other stations keep their height when a
wake time or activity changes.

**A delivered message stays protected if its confirmation fails.**
Both interfaces retry twice. If needed, **Check again** repeats the full
delivery check, as does the next resync. The composer blocks a second
send while the check is unresolved.
A later edit or a message taken back stays yours.

**Documents are easier to scan on Day and at a station.** Each row
shows the name and time, a one-line preview and the source session.
Open the row to read it. **Taken off** now sits above the list and names
the Driver. Expanding it makes Done wait for the mouse to move again.

**Staged answers are marked in the Queue and at the station.** Cards
and Standing show which answers will be delivered when the turn ends.
The Queue includes a staged count when every relevant session has
answered. Drafts do not count. If the check fails, Relay holds sends
and offers **Check again**. Routine background reads keep the previous
answer visible. Only a slow first check shows “Checking…”. A late
take-back cannot restore the draft of a settled card. You can take back
an empty option too.

**Relay distinguishes a turn from a tool waiting for a result.** A
timed halt stays visible while the session waits for a tool. When a
Driver has a wake scheduled, Standing tells you a message can resume it
sooner. You can expand the original record of an automatic stop.

**The Desk shows what your Drivers ask under All and Your move.**
Open a request directly from the list above the work items. The tiles
keep their order.

**Relay keeps drafts while the window is open.** Each station message
and each version of a card has its own draft in memory. Drafts disappear
on restart. The session page’s message stays separate. A failed send
keeps the text. An added warning leaves your draft in place. A pending
answer stays locked across updates, even for an empty option or if you
leave and come back. Taking back a message puts it before any
station draft. When a card is settled, its draft goes too.

**Relay keeps the radio tuned while you browse.** Opening a project,
task or session keeps your station, pane, open card and choice to show
the stations. If that station disappears, Relay names it and leaves the
message box closed until you pick a station. When “No Driver” empties,
Relay shows a note without raising an alert. A link to a particular
station, card or document still takes you there.

**A shorter wake notice.** Drivers see the first 200 characters of the
halt being released and can read the full reason with `halt`.

**The task list says how many places are taken.** Drivers see the count
used by the project limit. Finished tasks whose sessions are gone get a
short row. `task_read` still shows their details.

**Machine state is short by default.** Drivers get up to 4 KB unless they
ask for full detail with `whole: true` or `brief: false`.

**Drivers start with their everyday tools.** Claude Code loads application
control and document editing from the first turn, including after compaction.
Library editing and writing load too when the Driver has that grant.

**A working Driver hears that your input is waiting.** A tool call can
carry a reminder to finish the step and end the turn, once a minute.
Your words still land between turns. The Driver that asked a question can
also see when you staged an answer without seeing what you picked. Its
inbox gives the time of the earliest answer waiting in its own session.

**Put away several document tabs at once.** A participant can archive up
to 50 of its own custom documents in one call. Each result gives the
archive name or explains why the tab stayed open. The text remains
readable and a new document can reuse the original name. If a tab is
put away while you edit it, your unsaved text stays in the editor.
Save writes it under the same name. If Pause interrupts a batch,
the reply still shows which documents moved.

**Compaction snapshots show unfinished approved commands.** The snapshot
distinguishes a scheduled command, a live run and an unconfirmed result.
A worker's Pause and halt each show their own time.

**Current state after compaction.** Claude and Codex get a dated snapshot
of their session and working copy alongside the handoff. Drivers also see
the sessions they direct, pending watches, planner activity and recent
actions. The snapshot has its own space and leaves the handoff intact.

**Shorter compaction summaries.** The Claude hook asks for at most 12,000
characters with a handoff or 20,000 without one, including the closing
section. These are instructions to the model, not a hard cutoff.

**Drivers can record why they acted.** An optional reason on messages,
notes, session changes, restarts and planner changes goes into the
Driver’s log alongside the outcome. The receiving session gets the
message alone. A warning about the log does not undo the action.
The log refreshes after each saved entry, and long reasons fit across
multiple audit pages.

**Document edits preserve concurrent additions.** An edit retries against
the updated text. A whole replacement stops if the document changes while
the replacement is being prepared.

**Journal pages summarize restarts and gaps.** Drivers see how many
occurred and when the first and last occurred. To read the individual
entries, request the kind in `events`.

**Document searches show the newest matches first.** Both readers keep
the lines on each page in document order. Each page fits in 8 KiB and
gives the number of earlier matches and the range to read next.

**A Driver hears when a turn shows no work for ten minutes.** Runtime
signals alone no longer hide that interval from a waking watch or Relay’s
critical line. A tool or command still running defers the notice. A model
that is thinking can also reach this threshold.

**A Driver can hear about waiting work during its turn.** The next eligible
tool call can carry a short summary of new work on its waking watches,
at most once a minute. Urgent gates lead the preview and wake a Driver
immediately, even during review. The inbox labels gates under review and
withholds their answer hashes. Settled gates no longer wake a Driver.

**A refused account is known at once.** When a provider refuses an account
(the plan ended, a payment is due, the sign-in is gone), its participant
stops at the first failed turn, with no retry. The row, the halt and the
Driver's event name the account by its folder, quote the provider and say
whose move it is. The whole account stays marked until a clean turn on it.
bot-hq now reads the CLI's own word for the error, not only its wording.
A Driver that puts a session, a participant or a task on such an account is
told so with the answer, and its machine read shows the refusal. The Models
list and the New Session dialog show it on every row of the account.

**The critical line names turns that fail.** When bot-hq has halted a session
after failed turns, Relay's critical line says so until a turn works: a Driver
whose turns fail, with a way into its chat; one line for a network that several
sessions fail on; one line for each refused account, or model row with a key of
its own, with what to do about it. A session under a Driver that can act is
named and not counted, as is any while it cannot be read who directs it. What
bot-hq quotes of a failed turn is masked before it is shortened. A Driver's
machine read lists a controller whose turns fail in `cannot_be_woken`, also
when a watch would wake it. Nothing is retried, woken or switched by itself
that was not before.

**A Driver can record why it answered a card.** The optional reason stays
with the answer and goes into the Driver's log in the same call. The asking
session receives the answer on its own. Read the reason in the Queue under
Answered or in the classic Tray under Driver answers.

**A Driver can acknowledge its inbox in the same call.** With `ack: true`
the reply says how far each watch advanced. Events that did not fit stay
pending. The audit keeps the old cursors in case the reply is lost.

**A Driver can read small cards in its inbox.** With `whole: true` the
inbox brings complete cards and their answer hashes in up to 16 KiB.
Larger cards stay as summaries and say so. The ordinary inbox keeps its
4 KiB limit.

**The Driver can read the whole action list.** Claude Code cut the long
`app_control` description before the inbox and restart instructions. The
short index now names every action. Ask for `help` to list topics or
`help {topic: "conditions"}` to read one. Field errors point to help.

**A Driver can take a settled document off your list.** It can do this in
its own session or one it directs, for the version it read. The document
stays in its session. For seven days, open **Taken off** on Day, at the
station or in the session to see who took it off and why. **Put it back**
returns it to your list. Only you can mark it Done.

**A Driver can send a pressing line during a turn.** One short direction per
minute can reach a working participant with a tool call. It interrupts no
command and stays in the next batch. The user’s input and session stops take
priority when the hook asks. The receipt says when the app handed it over.

**An agent can put a line in the chat in the middle of its turn.** What an agent writes just before a tool call is sometimes treated as thinking and never shown, so an answer or a warning could wait for the end of a long turn or be lost. The new tool `say` posts such a line at once. You see it immediately, the other agents read it in their next turn, and nothing stops or wakes for it. A line has at most 2,000 bytes and a turn eight lines. They count as what the turn said, so an agent that said something substantial cannot pass the turn as empty.

**The short machine read says when you last wrote.** `machine_state {brief: true}` now has `last_user`, the time and the session of your last message, without its words. A Driver needed the whole machine read for that, which is many times as long.

**A review that still runs answers in a few words.** `review_start` and `review_read` repeated the whole request and its explanation while a review was open. They now say only how it stands, and give everything once it has ended.

**A card reads shorter for a Driver.** `app_control choice` leaves out the fields of a card that hold nothing. The hash that an answer names is still that of the whole card.

**One resume is enough when a paused session's agents have ended.** When the agents of a session ended while a Driver's Pause stood, the Driver's `resume` or `send` with `deliver: "now"` started them, then mistook its own start for somebody else's and refused. A second call was needed, and the Pause showed the time of that start. The first call now releases the Pause, and the Pause keeps its own time also when a release is given up. A newer Pause, a runtime that somebody else started and a withdrawn grant refuse the call as before.

**A part of a document costs a part.** `app_control document` can give one section, a range of lines or the lines that match a search, as `session_doc_read` does, instead of pages from the start. A search shows a matching line of more than 600 bytes as the pieces around its matches, since a document with long lines gave whole paragraphs for one word. The accounts' addresses are masked before the document is cut or searched.

**A session's history can be read without its tool calls.** `source: "said"` in `session_history` and in `app_control history` gives the texts and notices of a session and leaves out tool calls and their results, so a page of ten holds ten things that were said. Masking, paging and who may read are as before.

**A filtered read of the event journal finds its rows in one call.** `app_control events` read the next 100 rows and then dropped those that did not pass the filters, so a Driver looking for one session's rows could walk through several empty pages. The limit now counts the rows that pass. A call goes over at most 20,000 rows, `next_since_id` names the last of them, and the new field `more` says whether any remain. A page of long texts ends before it is too long for a reply.

**A second staged message survives the first one's delivery.** If the first sends, the second keeps its words and answers to other cards. A pick for a card already confirmed answered no longer triggers an empty retry. If you changed your pick too late, the recorded answer stands without a separate notice. If the first send fails, the messages retry together in order, with the newer pick on a card you picked twice. Before clearing a draft, both interfaces read what is still staged. A restart restores the words together. It loses staged picks and can repeat a message if the app stopped between sending it and clearing it.

**Fewer unnecessary Driver turns.** A card must still be pending after five seconds to wake a Driver. Urgent alerts remain immediate. A worker's countdown stays quiet unless the halt still stands two minutes past its deadline. Plain halts, provider limits and dead runtimes still wake the Driver. When a countdown ends more than a minute late, the notice gives both times and the delay.

**A Driver can see what is waiting.** Message receipts explain a wait and whether a session needs a start or a resume. Both session views distinguish time since a runtime signal from time since visible work. The session and gate status flag an overdue command with no result and say whether bot-hq still holds the run guard. Its outcome is unknown. Do not run it again on that evidence. Restart checks report required and available disk space, and the brief machine read gives the requirement in bytes.

**Cards say more about what happened.** New withdrawal records give the time, actor and reason. A late answer tells you what happened instead. One outside message can bring each waiting gate back to its reviewer once, even if the next turn is interrupted at a provider limit. When review is skipped and the published text cannot be determined, the card says why approval binds no text. Run-window guidance now calls for a fresh time check before a later step with a deadline.

**A late finding still counts.** A Driver's summary includes findings whose journal events arrived after the last read even when the underlying writes happened earlier. Participants also get a reason on their next page when a session restart, replacement of a stale runtime or a failed Codex gate hook interrupted their work.

**A Driver's hold keeps a session still, also across a start.** A session that a Driver holds could be dealt a turn after it was started or bot-hq was restarted, and a message sent "now" could release a hold that another Driver had placed in the same moment. The hold is read when a session starts, and a message releases only the halt that was checked for it. A hold on a session that does not run is refused while a message of yours is staged there, as it was for a running one. When a "now" message was stored and a later step fails, the answer says what was done.

**A restart waits for the readers a message was sent to.** A Driver can let a restart wait until its message was read. When the reader had left the session meanwhile, bot-hq counted the message as read, and a participant added later counted as a reader. Whom a message calls is now kept with it. A message that calls nobody, or whose reader is gone, is named instead of counted as read, and so is one older than 89 days, whose receipts may be gone.

**A restart does not release a halt on an authority that has ended.** When a restart decided to wake a session out of its halt, and the grant of the Driver that asked was withdrawn or you wrote to the session before the wake arrived, the session was woken all the same. Both are checked again right before the halt is released.

**A Driver is told once, and truly, how a card ended.** The finished run of an approved command was reported like a second answer, and an answer could name whoever held the session a moment after you gave it.

**A Driver's list of what waits leaves no card out.** `inbox` could drop an open card, and not count it, when the event that announced it did not fit on the page.

**A halted Driver whose last condition watch has already woken it counts as one that nothing will wake.** That watch still counted as a wake to come.

**A watch on free disk space ends at once when there is too little already.** Before, the first look came after its interval, and a watch with a shorter deadline ended without having said it. A watch that ends at its deadline keeps room to say that it could not read anything, however long the last reading was.

**Your save of a document leaves it to the agent that wrote it.** After you saved a document that was for you, any agent could take it off your list. Only its writer can now. A document you saved before this version stays as it was.

**A planner task stays with the Driver that wrote it last.** A `task_write` that saved nothing made its sender the task's Driver.

**No page of a history cuts an account's address in two.** `app_control history` cut a long message into pages before it masked the addresses, so a piece of one could stand at a page's edge. The pages are cut from the masked text now. One answer reads up to 8 MiB of long messages for that; one beyond it is named and left out.

**A session starts without reading what other sessions wrote.** To count your messages in it, bot-hq walked through every message without a participant in the time the session spans. It looks up the session's own now, which takes a very long session some hundredths of a second.

**On Linux a Pause is not confirmed over a process bot-hq could not read.** Such a process was taken for an ended one.

**A script's first command is shown also behind a long header.** Where the documents for you are listed, a script with more than 4,096 characters of comments showed its first line only.

**The warning that bot-hq runs short of something stays while it does.** After a restart that left bot-hq without its planner, or with other database versions than it had declared, the warning went away when a newer restart waited, was cancelled or failed. It stays until another bot-hq runs.

**"Close and delete these too" deletes what you were shown.** The word you gave was bound to the names and sizes in the list. A file in an ignored folder that was replaced by another of the same size went with it unseen. Now the list knows of every file in such a folder when it was last changed. If it is another list when you confirm, nothing is closed and you are shown the new one. A folder that could not be read within two seconds says "could not be read in time, kept" and no button deletes it; the session closes and its worktree stays with that folder. bot-hq looks a last time right before it deletes. If something changed or came by then, nothing is deleted: the session is closed already, its worktree stays, and a line in its chat says so. What changes after that last look, while the deletion runs, is not noticed.

**A close deletes only in the session's own worktree.** When the folder at that place had become a link or another checkout, build output and ignored files could be deleted there. bot-hq now checks first that the folder is this session's worktree, and deletes nothing when it is not. A folder counts as cargo's build output only when its mark is an ordinary file.

**A secret in quotes in a task's file does not reach the task.** A credential that stood in the quoted title or source of a planner task was recognised by its quotes and went unmasked into the text a task starts with, where the quotes are gone. It is masked now.

**An edit that would grow a library file past 1 MiB is refused before it is built.** Replacing a short text at many places with a long one could take a great deal of memory first.

**A Driver does not read an account's address.** The address of an account that a session changed to, or of a Console sign-in, was in no list and stood in the notices a Driver reads. Every address that bot-hq reads at a sign-in check is masked for it now. A Driver that reads a long halt, document or card in parts no longer finds an address in two halves. A long message that it reads in parts from a session's history still can hold one there. Notices written before this version, about an address that was never recorded, stay as they are.

**The app log names no account's address.** At each start of a participant it says the folder, and whether an account was read. A start that is refused because the folder is signed in with a Console account names the folder too, not the address. Older log files are not changed.

**A library file is searched as it is now.** When the search index took a file's time but not its new text, the old text was found until the next change of the file. The next look puts it right now.

**An agent's line to its Driver goes to the Driver of that moment, and its answer is true.** When another Driver took the session over at the same time, the line went to the former one. The agent is also no longer told that its line wakes the Driver while an earlier event there still waits. A Driver that asks what changed is told how many more lines there were than it is shown, and a halt that comes while it reads no longer hides the one before.

**A slow database names itself in the log.** When reads or writes got a connection only after more than two seconds, one line says for which database, how many there were, how long the longest waited and how many connections that database may have. A wait that ends without a connection is not counted.

**The checks that read a command read it as the shell does.** Several things misled the checks that hold a push or a `gh` command, and the three reads that a role without editing rights may run. A redirection of both outputs at once was taken for the command's end, so what stood behind it was judged as another command. The name of the file that a redirection writes or reads was taken for a word of the command; the same mistake could hide from the reviewer which file a call publishes, or which script a card runs. A script that a shell runs behind some of its options was not kept on the card either, so a change to it after the request went unseen. And a device or a pipe in a script's place is no longer read, which could stop the app; the card says that it is not pinned. A change of folder that the shell may skip counted as made. The command that `parallel` runs was not read behind another program. A push in a nested shell was judged without what the outer command gives that shell. And a `gh` call to which `xargs` or `parallel` adds words was judged by the words on the line alone; it waits for your approval now unless its noun and a reading verb are written out, and every `gh api` call of that kind waits. A line with very many changes of folder in front of a push is refused, where it could use up the app's memory.

**A late Approve pushes from the repository the push was made in, or not at all.** When you approve a push whose command has already ended, bot-hq runs it again. That second run started in the session's folder, also when the push was made in another one. It names the push's own folder now, and the card keeps a mark of the repository there: when the folder is gone or holds another repository, or its remote points elsewhere, nothing runs and the answer says why. The same check stands before a command that waited for you because of a push in a second repository. There it also notices when the settings name another remote for a push that names none. A command whose repository git does not find gets no card, and one written in another folder than the session's is refused when something else on its line depends on that folder. A push made only to try it out is never run again, however that is written, nor is one with an option that bot-hq does not know or that a second run would lose. Whether a push stood alone is read from the shell that runs it, no longer from the push alone, so one inside a script or a longer command is not run again. That is read from the running processes: it does not prove which of an agent's calls made the push. The cost: a card from an earlier version, every push on Windows and every push of a Codex participant is not run again after its command has ended; the card says so.

**Two wrong refusals of a push are gone.** A push whose setting git reads from a variable was refused as one that turns bot-hq's hook off, and copying a file named `git` could be held as a push.

**An edit on GitHub is approved against the text its difference was shown for.** When an edit of an issue or a pull request was revised while it waited, or the live text could not be read at first, your approval could rest on a difference made against another live text, and a later change on GitHub could be overwritten. Each shown difference now belongs to the live text it was made against: only that pair counts as read, and an approval refuses the edit when the live text is another one, or when bot-hq cannot tell which one was shown. This holds after a restart of bot-hq too; an edit that is asked for again then is read once more. An edit that runs without a card keeps the one check it had.

**A published file is read once.** A file that changed between the reviewer's read and your card could be recorded as if it had been read. The text that is judged, shown and tied to the card is now one reading of the file, so an approval refuses a file that changed since. A publish whose file is gone, empty or no text by the time it is shown is not queued, and a waiting card keeps the text it has.

**A path that is no ordinary file stops nothing.** bot-hq read whatever a command named as the text to publish. A pipe or a device could keep it waiting, or fill its memory. It reads ordinary files only now, up to 256 KiB for a review and up to 64 MiB for a card that nobody reviews; a publish with anything else is refused. Without a reviewer such a publish still got a card, one that was not tied to any text, so your approval could send whatever stood in the file by then.

**A card that waits for a named reviewer waits for that one.** An agent can say after whose read a card is to come. With several reviewers in a session the first of them read it all the same. Now the one that is named reads; of several named, the first in the session's order; and when the named one has left, the first reviewer, who then has to read it. The card stays with them when they issue the command again themselves, also while another reviewer is down. An approved override for a reviewer that is down no longer releases a card that waits for one who is well, and the override's card says so.

**A quick reviewer's read counts.** A reviewer that answered within a moment of being shown a text could be done before bot-hq had noted that the text was shown, and the card went on waiting.

**A revised text is shown as often as a new one.** The showings that the old text had used up no longer count against it, so the card that says nobody reads a text does not come too early.

**A withdrawn command stays withdrawn.** When a reviewer's objection withdraws a card, the same command is refused until the objection is answered. It could still reach you when the reviewer had left, when an override was active, when it was asked for without a read, or when a waiting card was revised back to the withdrawn text. An earlier objection counts as much as the newest. While the reviewer's turn goes on after an objection, the waiting card takes no other text: until now the corrected text could be refused in the place of the withdrawn one. Another text is still another publish, and an ordinary command that needs no card still runs.

**A push you approve late runs also when it began as a direct command.** bot-hq runs a push again after a late approval only when it knows that the push was the whole command. A command that ran without a card of its own was not told so.

**A Driver reads why a card was withdrawn.** For a card that a reviewer's objection ended, a Driver was told that no reviewer had been asked. It now reads that a finding withdrew the card, which one, who filed it and how it stands.

**The advisories are listed also while the reviewer is down.** An agent that asked for their texts before a commit got only the verdict about the reviewer.

**No text that went unseen is dropped from the count.** What an agent writes and nobody sees is counted and told to it. When two ways of telling it crossed, new characters could be taken off unsaid. An older version of bot-hq cannot read a count that this one wrote, and drops it.

**What you staged is not mixed up with the same words staged before.** A page that still knew an earlier staged message could take back, or write over, a newer one with the same text. Each staging is its own now.

**A message you type counts as yours when it quotes an answer.** One that read like bot-hq's own record of an answered card was taken for that answer, so a session's next halt was shown as its Driver's move. It is your instruction now.

**A reviewer can read a repository on GitHub, a patch's numbers and the stash.** A role that may not edit files was refused every `gh api` call, `git stash list` and `git apply --numstat`. It may run these reads now: one `gh api` GET of a path under `repos/<owner>/<repo>`, with none about your account, your organisations, your notifications, webhooks, variables or secrets. Everything else of the three stays refused. On Claude Code this needs version 2.1.295 or later; on Windows and with an older version nothing changes.

**A card can be yours alone.** An agent can mark a question or an approval that no Driver may answer for you, with one line that says why. The card shows "Only you:" and that line. A Driver's answer to it is refused; its read beside the card works as before. In both interfaces only your own click or key answers or discards such a card, or cancels the run you approved for a time slot, never a press that an agent makes through the window tools, so you answer it at the Mac. The mark stays: when it is wrong, the agent that asked takes the card back and asks again. Cards for a push, for closing a session and for a read of production data cannot carry it. This changes the database: an older version of bot-hq cannot open it afterwards.

**A finding about one card stops that card, not the commits.** When a reviewer objected to one text that was to be published, no commit was possible either until the objection was answered. Now the card is withdrawn, commits go on, the same command stays refused, and the objection stays open and is listed when the session closes. An objection to the code stops commits as before. A card that is about to be withdrawn says so.

**The warning at a shown text knows bot-hq's own rows.** A text that a reviewer checks can hold a line that looks like a message. The warning named lines in brackets; it now also names lines that begin like a row of bot-hq's, such as "Reviewer:" or "Gate 1a2b3c4d".

**A message counts also while bot-hq decides to give up a waiting text.** One that arrived in the short time in which bot-hq judged that nobody reads the text was taken for an earlier one, and the text was not shown again. It is shown now.

**The refusal over a private file's name says what to do when the name only stands in a text.** An agent that writes a text naming such a file through a shell command is told to write it with its edit tool. What is refused has not changed.

**A private file is refused out of git's history too, when it is named.** An agent that could not run `cat .env` could run `git show HEAD:.env` and read what was committed of it. A git command that names a private file after a revision is refused now; `.env.example` and the like stay readable. What remains: a command that prints a whole commit or a difference (`git show HEAD`, `git log -p`) shows such a file with the rest, and so does a read of the repository on GitHub. A secret that was ever committed counts as read, and is changed at its source.

**A screenshot by an agent shows bot-hq and nothing else.** On macOS the picture is now drawn from bot-hq's own page. Before, it was a piece of the screen, so another app's window or a dialog that stood over bot-hq was in it. The window is no longer brought to the front for it, it works while bot-hq is covered or minimised, and it needs no Screen Recording permission. The title bar and native menus are not in the picture. On Linux with X11 and ImageMagick the picture is of bot-hq's own window; with other programs it is still a piece of the screen.

**A mistyped command no longer opens the app.** `bot-hq` followed by a word it does not know prints its commands and ends with code 2. `--version` and `--help` print and end. None of them touches your data. Every other way of starting bot-hq is as before.

**A slow machine no longer fails the frontend tests.** A test may run 20 seconds and a wait inside it 5 seconds before it counts as hung. Before, it was 5 seconds and 1 second, and a loaded machine reached both.

**A watch survives a short outage.** When GitHub or the network does not answer, a Driver's watch keeps trying until its deadline, less often after a few tries. Before, three failed looks in a row ended it. The watch says since when it could not read anything, and so does its last word if the deadline comes first. An error that does not pass by itself still ends it after three.

**An agent is told who ended its turn.** When bot-hq stopped an agent in a turn, because of the agent's own halt, a halt of bot-hq's, a Pause, a newer message or a stop of bot-hq, the agent saw only "interrupted by user" or a refused call, and could take it for your refusal. Its next turn now opens with one sentence that says why the last one ended.

**Closing a session deletes no file without saying so.** A session's worktree was removed when nothing in it was uncommitted, and the files git ignores went with it: a report, a log, an environment file. Now only build output goes. With any other ignored file in it the worktree stays, and the close dialog, the close card, a Driver's answer and the session's chat name what stays and what goes, with sizes. "Close and delete these too" in the dialog deletes those files as well: the dialog lists every one of them, and when the list has changed by the time you press, nothing is deleted or closed and the new list is shown. A Driver can say the same without a list, and its answer names what was deleted.

**A library file is indexed also while the database is busy.** After a write or a save, and after a change made outside bot-hq, the index step is tried again for some seconds when another write is in the way. Before, the answer was "written but NOT indexed" at the first try.

**Every `gh` command that changes something waits for your approval.** Until now only the ones that a keyword of your Tool Gate list names did. Now each `gh` command waits that is not a plain read: view, list, status, checks, diff or `gh search`. Starting a CI run (`gh workflow run`) is one of them. The price: some that change nothing wait too, above all `gh run watch` and `gh auth token`. An auto-allow keyword that names the command (`gh`, `gh pr`, `gh pr comment`) lets it run after the reviewer's read, as before. A role that may not edit files is refused all of them. bot-hq does not see a `gh` that a script file or another program runs.

**A push from a second repository asks as well.** Where pushes wait for your approval, a git hook in the session's repository asks. A clone, a submodule or another repository inside the session's folder has no such hook, so a push from there went out without a card. It waits for your approval now, and so does one from a repository whose own push hook is not bot-hq's. Three things are refused with the way out: a push that turns bot-hq's hook off (`--no-verify`, another hooks folder), also where pushes need no approval; a forced or deleting push past the hook where the session blocks force pushes; and a push whose folder only the shell knows. bot-hq does not see a push inside a script file, a git alias or another program.

**A command that Claude Code's Monitor tool runs is checked like any other.** Monitor runs a shell command in the background and wakes the agent at each line it prints. bot-hq looked at Bash commands only, so a `gh` command, a push or a private file's name in a Monitor call met no check. It meets the same ones now, for every role. One that waits for your approval then runs once, as an ordinary command.

**A command does not run when the check before it fails.** When bot-hq's check of a command stalled, crashed or was missing, Claude Code ran the command all the same. It refuses the command now, after 30 seconds at most, as Codex does. This needs Claude Code 2.1.295 or later; on Windows and with an older version it stays as it was, except that a call the check cannot read is refused everywhere.

**A reviewer's git changes are refused in every spelling.** A role that may not edit files was refused `git push`, `git commit` and the like only where the command began with them; `git -C folder push` or `sh -c 'git commit …'` went through on Claude Code. They are refused now however they are written, as on Codex. Lists of tags (`git -C folder tag --contains …`) still pass.

**A card that is yours alone also ends by your own press.** On a card marked "only you" the first press had to be yours, and a press that an agent makes through the window tools could still finish what you had begun: send or stage the answer you had picked, or press Confirm in the dialog that discards the card or cancels its run. That press must be yours too now, in both interfaces. When it is not, nothing is sent, a line says so, and your text and your picks stay. An answer that you had picked and not sent could also join a queued message when you picked another one later, or opened the page again; on a marked card it waits for your Stage or Send. Cards without the mark and plain messages are as before.

**Relay: the tuned station stays in view when the stations change their order**, and no click of the mouse lands on a card that moved away under it because a line above grew or shrank. The mouse has to move first then, whatever made the change.

**Relay: an answered card tells of the reviewer's read once.** Where a warning stood under bot-hq's own line about that read, the card told of it twice.

**Relay: the ticker names a planner task on its own project's line.** When two projects changed at nearly the same time, the task of one could be named on the line of the other.

**The question that closes a session belongs to that session.** In the classic interface you could ask to close one session and open another before its files were listed. The list and the button then stood on the other session's page, and the button would have closed that one. The question goes now when you open another session, and an answer that comes late is dropped. The same holds for a title that you are typing and for the error of its rename: Enter could give the typed title to the session opened since.

**Relay: a message and an answer staged right after each other both wait.** The second was refused as if somebody else had changed what waits, and had to be sent again. They are taken one after the other now. The message box on a session's page takes its turn with them too: a pick made there no longer drops an answer that you stage in the Driver radio at the same moment, and does not bring one back that you just took back.

**What you took back is not sent, and what was sent does not come back.** An answer that waited alone for the turn's end was still delivered when you undid it in the tray: nothing was left to stage, and bot-hq refused that change and kept the old one. It is taken out now. And when a message was delivered at the moment you pressed "Staged" to edit it, its words stood in the box again as if unsent. The box drops them now and says that nothing is staged any more. "Staged" takes back only what the box shows: when something else is staged since, it says so and shows that first. Both hold in the classic interface and in Relay.

**Relay: a halt's reason stays in the Driver's Chat after the halt ends.** Where another participant had declared the halt, its words went from the Chat with it. What this window has seen stays now, until bot-hq restarts.

**What a page shows is up to date in more places.** An opened session at a station reads its last words again when bot-hq says something in it. The findings banner follows when a card is answered. A session's page opens on its newest document also when that list comes late.

**A document with an appended part is drawn as one text.** A link whose address stood in the earlier part was drawn as plain words in the part appended last.

**The box that gives a session its own worktree stays as you set it.** In the New Session dialog a slow answer from the settings could put your choice back.

**Relay: the wait for the mouse counts from your click.** After a click that opened a card, the first movement of the mouse only marked where it started, so a hand that went straight to the answer could be asked to move again. The distance counts from the click now. It is the same distance, and it is still needed. Done at a document for you also waits again when the text under it has just been drawn or has changed.

**Relay: a model that thinks no longer calls you.** The critical line named a session as silent after 90 seconds without output, and long thinking looks the same. It names one only after ten minutes now, and says for how long. Before that the session's own row in Agents says "silent for 3m: thinking, or stuck". A silence that began before the window opened has no known length and stands in Agents only. A stopped runtime stands in the critical line at once, as before.

**Relay: Done acts on the text you have read.** A document for you that was written again while you had it open could be taken off the list with its new text unseen. Done waits until you have read it again, and a line says so. A rewrite that arrives while you press is seen as well: bot-hq takes Done only for the text you read, and refuses it with a line when the document was written again since.

**Relay: Find in record opens what it found.** A document or a file of the Context Library whose name holds a masked value could not be opened from its hit; it opens now. When it is gone since the search, a line at the hit says so. "Show the whole document" marks the same places as the hit did, those matched with the document's name too. An older question that was slow to start no longer takes the place of a newer one. A session opens at the right moment also where a message's time was written in another form. A file that is written again while its hit is read no longer looks like damage to the search.

**The search index keeps up with less work.** It read every card at once each time it looked for changes; it reads them in small batches now. A document or a file with an endless heading no longer makes the index many times its size: a heading is kept up to 200 characters. The same holds for the headings that an agent gets with a section of the Context Library: words behind the first 200 characters of a heading are not searched there, and the section's text is unchanged, except that private values in a file with such a heading are masked there. A file that is already indexed keeps its headings until it changes.

**A Library file's description holds no private value.** bot-hq makes a file's description of its title or its first line, and agents and plugins get it with the list of files. A password or a key in that line was shown as it stands. It is masked now before the description is stored. A file that is already in the list keeps its description until it changes.

**Relay: a watch says when and with what it ended.** In the Driver radio's Watches an ended watch said only that it had happened. It gives the time and what was seen.

**Relay: a session opened at a station counts its open cards.** Where the session had also halted, only the halt was named and the card that waits for you was not.

**A code block does not hide the part appended last.** Whether an appended part stands inside a code block was judged by counting fences, so a block that shows another fence as text could hide the part, or cut the block in two. The block's own fence decides now.

**Relay: a finished task that asks you something is counted.** A planner task that is agreed, done or dropped can still have a session that waits for you. The Desk and Agents said "Nothing waits on you" then. It is counted now, stands on the Desk, and in Agents above the folded finished ones.

**Relay: words that say what is true.** A session's page said "Halted · its Driver's move" beside a card that waits for you; it says "Halted" there. The last entry of the Driver radio says how many tasks no open Driver directs and of which projects, not that no Driver directs a project's tasks. While a Driver's turn runs, the words of its last halt, which has ended, begin with "before this turn:" at its station and in Agents.

**Relay: small things from the eleventh look.** A halted session's row in Agents begins with how long ago it halted. A session's row in Control says "only you" before its reason, as the other rows do. Where only one kind of thing waits at a station, Standing says its number once. In a session's chat a participant's change of model or effort is drawn calm and by the participant's name, with its list behind "show the whole notice". A long log that is cut inside a code block marked with `~~~` is drawn right.

**Relay: a message taken back stands in one box.** A staged message that you took back at a station stood in the session's own box too, ready to go out a second time. It moves to the box where you took it back. Even if you leave the station before the words arrive, they stay in its draft in memory. The session page keeps its own draft.

**A chat's yellow lines are its warnings.** Every line of bot-hq's own in a session's chat was yellow. Yellow is now only one that begins with a warning sign, in both interfaces, and it names the participant by its role.

**More warnings carry the sign.** Chat now flags failed deliveries, changes and turns,
trouble saving a halt or Pause, activity during Pause, a lost worker or restart supervisor,
and a library push refused by the secret scan. It also flags sessions that bill two
accounts or start before `prod_read` is ready. Agents see a quote mark before
a line inside a message that imitates a system warning.

**Relay: a line says from when it is.** A session that works tells its latest line with its age, "before this turn:" where the turn that runs has said nothing yet, and in colour only where it has. A line written before a participant's change of model names no model. The station of a Driver at rest says at what time a watch of its own wakes it, unless something holds that wake back. Agents says of a halt that wakes by itself since when it stands and why, and puts the newest halt first under "Its Driver's move".

**Relay: small things from the twelfth look.** Beside a card that is gone, the Queue says how many others wait in its list. The help of a message box says "Enter stages" beside Stage, and so does the classic box. A watch names the CI run, the path or the process it waits for. Standing at No Driver does not repeat the line above it.

**Relay: small things from the thirteenth look.** A halted session at a station says how long ago it halted, in Standing and in Control, and the newest halt stands first; two sessions of one work item share a row there and a tile on the Desk, which tell the newer halt. A withdrawn card says when in your clock, and who by the name the session's page uses. A Driver at rest that a watch wakes says when also while its station is not tuned in, and in Agents. A notice in a session's chat has its time, and what stands between backticks in it is drawn as code. Beside an open card a session's chat keeps more of its height, and the card scrolls. A session's row in Agents shows the first eight characters of a commit's hash, the whole of it on hover.

**Relay: five small words and places.** "Show the whole document" in Find in record goes to the match you were at, not to the first of its part. A card that was withdrawn no longer says that it waits for the reviewer. An answered request lists the option you did not pick. The log says when the usage during a Pause was reported.

**Relay: a Driver's Chat has room.** Between the stations and the message box about four lines of it stood in view. A station you are not tuned to takes one line now, or a few where its words are long: its name, whether a card is open there, its state and "Yours". All of the tuned one stays in view. At 1400 by 900 the Chat shows twice as much as before, and in a smaller window more than that. "Yours" is yellow only while something waits on you.

**Relay: no halt hides a card.** In a station's Standing the Driver's halt stood first, and a long one pushed your cards out of view. While a card is open the cards stand first, and the halt stands whole under what waits on you. On a session's page an open card has its full height where the window has room for it, and the lines of the chat give way first; before, it scrolled by a few pixels.

**Relay: Agents says how a session stands before anything it wrote.** Where a session halted with a long reason, whether anything of it ran stood behind that reason, out of view. It comes first now. A session's row and the line over its page also say "only you" of its cards, or of how many of them, that nobody but you may answer.

**Relay: one name for one thing.** A planner task whose session is gone read "In progress" on its page and "Started, nothing running now" in Agents, and a hold was "On hold" in one place and "Held" in the other: Agents' words stand everywhere in Relay now. The line over a session's documents gives the age of the document it names; before, it could be read as the age of the newest one. At a station, an opened session says once that it is at rest, its title does not stand twice, two sessions of one work item are called "Session 1" and "Session 2" as on the Desk, and the versions that a rewrite of a document put away are not listed or counted.

**Relay: the Desk's tiles line up.** A project's long name took two lines and pushed that tile's title down. It is cut now, and stands whole when the mouse rests on it. Where a tile names a document for you, a long name is cut and not the count behind it. A paused session's tile says "paused" at its foot too.

**Relay: every row says which card is yours alone.** The words "only you" stood on the opened card only. They stand now on each row that leads to one: at a station, in the Queue's list, on Day, on a session's page and on the Desk, and in the critical line. A tile also says when another of its cards carries them, and an answered card that it did.

**Relay: a session says one thing about itself in Agents.** A session that rests stood under "Its Driver's move" with the words "at rest; not running". It stands under "At rest" now, also when nothing of it runs. A station and its Control say that the Driver is working whenever the message box under its Chat does. Yellow at a station is only for what waits on you: a halt that wakes by itself is not yellow any more.

**Relay: small things that misled or stood in the way.** The answered cards are those of the open sessions, and the Queue says so. An opened one tells the reviewer's read once, in your own time, and gives the options that were not picked their bullets. "↓ Jump to latest" stands under the Chat's lines, not over them. The arrow of an opened row is at its first line. The head of a tile keeps its age and its mark on one line. Records lists the projects of the sessions that a Driver directs among those with an open Driver. A session's page no longer draws a line under an open question that only counts it.

**Relay: an answered card tells the whole of it.** Its line begins with who answered: "You answered: …" or "The Driver “…” answered: …". Under a command it says who read it and when, and how it ended: well, with an error, or out of time, with its exit code. What the record does not hold is not said. An opened question lists the options that were not picked, or all of them where you answered in your own words.

**Relay: a halt that wakes by itself is not shown as one that waits.** A session halted until a time stood in Agents among the idle ones, and elsewhere as "halted". The Desk, the stations and Agents say "halted, wakes by itself at 14:05" now, and Agents has a group for them. bot-hq wakes no session that is paused or does not run: there they say "halted, its wake set for 14:05".

**Relay: Pause and "Close…" on a session's page wait for the mouse.** They do so at a Driver's station; on a session's own page Pause acted at once. Both take a click there only once the mouse has moved. When the files that a close would delete have changed, the question with the new list is a new one: it waits again, and a second press of Return does not answer it.

**Relay: the Desk's "Your move" is in order.** What your Drivers ask stands first, then the work items, and the documents, which hold nothing up, last. A work item that is there only for a document says "1 document" in place of its move. The critical line, there and over the stations, says what is wrong before the title, so that a long title no longer hides it.

**Relay: "+ Session" starts with the project of the Driver you are tuned to.** Pick another, or none, as before. The role's own model and effort have one name there, "Role default".

**Relay: code is easier to read.** An option of a card draws what stands between backticks as code. In both interfaces, the line of a tool call breaks between its words and not after a hyphen, and "raw" shows a text of several lines with its line breaks, not as one line with `\n` in it.

**Relay: more that was unclear or in the way.** A station's Chat has "↓ Jump to latest" once you scroll up; on a session's page, in both interfaces, that button no longer covers "raw". An empty date in Find in record reads "any day", where it showed today's date. A watch on free disk space says what it waits for. The bottom line names the planner task that changed; where it cannot tell, it says that something in the planner changed. Day says "29 open, the newest 20 shown". Records lists the projects with an open Driver first. The list of stations cannot scroll sideways any more: a long name wraps, and a station's line has two lines. A card breaks a very long word, such as a file's sha256 or the name on "View", instead of growing past its place. A card's dashed outlines stay inside the card, and Done is no longer as tall as its row.

**A Driver's read of what changed leaves nothing out at its edge.** `app_control since` left out a document or a finding written in the same millisecond as the mark it starts from. Such a one is told now, and told again in every read that starts from a mark of that time; a document's time in the reply is then the mark's. (#276)

**A review counts only when the reviewer read it.** A command that waits for a review went on to your card when the reviewer's turn was over, also when the reviewer had passed that turn or the turn had been cut off or had failed. It goes on now only after a turn that received the whole text, ended by itself and was not a pass. Otherwise the text is shown to the reviewer again: after two passes, or three turns that broke off, it stays queued, a line in the chat says how to go on, and a question in your tray, which says that bot-hq wrote it, asks whether to show it again or to drop it. That question approves nothing: nothing runs without the read. A message from you or from a Driver into the session shows the text to its reviewer again too, unless you chose to drop it, and the reminder an idle session gets names the command that waits. A turn that met the provider's limit does not count; the text is shown again when the reviewer works again. The same rule holds where a text the reviewer already had needs no new read, and for the check before a merge or a close. After a restart of bot-hq a waiting command is shown to its reviewer once more.

**A message in the very moment a waiting text was given up still counts.** A text its reviewer had not read, and that bot-hq showed nobody any more, is shown again when you or a Driver send a message. A message that arrived in the same millisecond as the last pass, or as the reviewer's provider limit, was taken for an earlier one and left the text where it was. What came first is now told by the order of the messages, not by the clock.

**A participant that joins on a small context window still reads the latest messages.** One that is added or changes its model starts with excerpts of the session's record. On a window of about 100,000 tokens the six latest channel messages, a Driver's directions among them, were all left out as soon as six no longer fitted, and on a slightly longer prompt your own words were too, all nine at once. As many of the newest as fit are shown now, and of your own words the session's first message and your newest stay longest.

**A card says what the reviewer saw.** It names the time of the read and says that the whole text was received. For a merge, a close and the like, where the command itself is not shown first, the card says so.

**What is published is shown exactly as it is.** The text a reviewer checks stood in the chat with small marks in some of its lines, which looked like a part of it, and a line in it could look like a message. It stands now in a marked block with numbered lines, its size and its sha256; the card names the same sha256 and says when the file changed after the read.

**A text file behind a leading `cd` is found.** A command that begins with `cd <folder> &&` and names its text file by a relative path is read in that folder. Behind any other `cd` it is refused, with the way out: bot-hq would have read another file of the same name. The same goes for a text file under `~/` where the command itself sets `HOME`; a script named that way is listed as not pinned. bot-hq does not see a `HOME` set by a file the command sources or by an `eval`.

**A command that waits for a review needs no halt.** The replies said that a halt was fine, but a halt keeps the reviewer from reading. They now say to end the turn without one.

**A command that ran out of time shows what it had printed.** Its output was lost, so nobody could tell how far it had come. An unfinished last line is left out and its length named. On Windows the output is still not known.

**A late Approve of a push runs it again only when the push was the whole command.** When the push stood in the middle of a longer command, bot-hq ran the push and left the rest undone. Now it runs nothing then, and the card says so beforehand; the command is run again from the push on. The same goes for a push from a script and for any other whose command line bot-hq does not know.

**A card names a script that is gone.** When a script that a waiting command runs is deleted or changed, the card and the chat say so within seconds. Before, only your Approve found out.

**A reviewer that thinks for long no longer stops a request.** A command that needs its read was refused while the reviewer gave no sign for a while. It waits for the read now, and the reply says so. A reviewer that has ended still refuses it.

**"Approve only after" a reviewer does what it says.** The reviewer reads the command before the card reaches you. When it names another agent, the reply to the one that asked says that this agent gets no turn while the card waits.

**A time slot's card says what the slot limits.** The command starts only inside it; once started it may finish after its end.

**The refusal of a command that hands its text file to a program says the way out.** bot-hq cannot tell whether that program writes the file, so the check goes in a call of its own.

**The commit check sees every added line.** An added line that itself began with two pluses was not looked at.

**Relay: Find in record.** Press `/`, or the button on Records, and search every session at once, open and closed: what you, the Drivers and the other agents said, the sessions' documents, cards with what was decided, and the files of the Context Library. Numbers, file names, paths, commit ids and phrases in quotation marks are found as they are written; other forms of an English word are found too. Filters narrow it to a project, a kind, who said it, open or closed sessions, one session or a span of days. ↑ and ↓ go through the hits, the reader beside the list shows each one whole with its matches marked, and Enter opens its source: a message in its session's chat, on a page that only shows the record; a document at the part that matched; an open card at its station, a decided one in the chat at the time of the decision. A file of the Library opens on the Library's page. The search takes only what your own hand types and picks: an agent that can drive the window gets no answer from it. Three files that the classic interface uses too were changed for it, and there the way back is the build before this one, not the interface switch: `ContextLibrary.tsx` (an address can name a file to open), `DocumentPane.tsx` (a document can open at a place) and `Markdown.tsx` (matches can be marked).

**bot-hq makes a search index over the record.** It is what Find in record asks. The index is made in the background after the start, in a file of its own beside the database, takes a third to a half of the size of the text it covers, and is kept up to date. While the disk has less than 5 GB free it writes nothing, says so, and goes on when there is room. An older build ignores the file, and it may be deleted while bot-hq is closed. What looks like a secret is masked before it is indexed, except in what you typed yourself, and agents are kept from the file as from the database.

**A Codex task that left something running is told when its hold is over.** While work of its own still runs, a task's turn end is held back for ten minutes at most, then its Driver is told. For a Codex task every look at the task began the ten minutes anew, so the Driver heard only when that work ended. The first ten minutes stand now.

**Starting a long session no longer waits on a count.** At each start bot-hq counted what you had typed in the session by reading all of its rows, which took more than a second on a long one. It reads only the rows it counts now. A participant whose role is named "user" no longer counts as you there.

**A restart wakes the sessions it should.** When bot-hq started another program at the wrong moment, a session that had halted for a restart was taken for one that waits for something else: it got the notice of the restart, no turn, and the Driver was told a wrong reason. The lock behind that is let go in time now. The same happened when the session was resumed, or another restart was prepared, in the moment the wake was decided; bot-hq looks again now before it decides. A Driver whose message or hold meets that moment is told to try again, not that the halt waits for a restart.

**The test suite spends less time on its databases.** Nearly every backend test opens an in-memory database, and each ran all migrations again. A test process now migrates one and copies it for each test. The app opens its own database as before.

**What changed since a mark names every document.** A document saved just before a Driver looked, whose event was written down just after, was missing from `app_control since` for good: only its time was compared. The event names the document now, and `since` lists it by that. It lists ten documents and says how many more there are.

**A worker can tell its Driver something without stopping.** To say that a first part was ready, a session had to halt, and stood still until its Driver came. It can now send its Driver one line and go on working: at most one a minute and four an hour. A watch of that Driver that covers the session and may wake it does so, and the reply says whether one does; without one the Driver finds the line when it next looks. It reads it as information. Nothing is released or answered by such a line, and the user's own cards and halts are not touched by it.

**A Driver can wait for the disk to run low.** `app_control watch` takes a condition `disk {path, below_gib}` and wakes the Driver when less than that is free. Two builders once filled the disk before anybody looked.

**Agents read less to find the same.** A search of the session's documents lists each document's headings and the lines that match, and carries whole documents only when a phase is named or the bodies are asked for. The Context Library's index answers its 40 most useful rows and counts the rest by folder. The check before a commit names the open advisories by id instead of repeating their text; a finding that blocks the commit still comes with its text. Each of them says how to get the rest.

**Refusals that say what to do.** A call that lacks a field names the fields that did arrive. `app_control` says in one line which field an action needs. A refused rewrite of a document says that its text was not kept and how to hand it over from a file.

**A card without a recorded read says which kind it is:** older than the record of reviewers' reads, or parked without a reviewer being asked.

**A planner session that Claude Code's service had retired can be woken again.** Since a newer Claude Code prints "not running" elsewhere, bot-hq no longer understood that the service was down, and a message to such a session never left.

**A Driver reads a worker's halt whole.** What a worker says when it stops, often its report, reached the Driver cut at 200 bytes, so the Driver read the session's history for the rest. The Driver's read after a wake now has the words whole when they fit in it, and says how to read the rest when they do not. A halt's words can be read for 7 days after it was released. A Driver can also ask for a session's state without its roster. Day and Records show the start of a halt, as before.

**An account's email address stays out of what a Driver reads.** A notice that names the account a session bills is written in that session's chat, and a Driver that read the chat read the address too. The addresses of the accounts bot-hq has started agents on are masked in everything a Driver reads through bot-hq's control tool. The account's folder still says which account it is. The window shows the addresses as before.

**A session says what it is at.** After an agent took back its own approval card, its session went on reading as waiting for you while it worked. And a session that had stopped could go on reading as if a turn were still running, when an answer reached it just as its last turn ended; a restart then waited for a turn that was over.

**A review on call finds the commits it is asked about.** A review of a range or a file was refused, or read an older commit, when the project's native clone stood behind the project's own checkout. bot-hq now looks in both, and brings a commit that only the checkout has into the clone. The checkout is only read and nothing is pushed. A branch or a short id that means different commits in the two is refused with both ids, and a refusal says where bot-hq looked. For every project with the planner on, a review that a controller asks for can therefore read commits that are not on the project's remote.

**Relay: a session under a Driver is read where it stands.** In a station's Standing, a session that is not your move led to its own page. It opens in place now: what it does, its halt, the last words in it and its Driver's last words to it, all whole, and its documents, each of which opens there too. What leads to another page is marked with an arrow. There is no message box, because it is its Driver's move; when it becomes yours while it is open, it stays open and the box appears.

**Relay: "halted" and "at rest" mean two things.** A session halts when it says something and waits. It rests when every participant passed and nobody asked anything. The bottom line said "stopped" for both, and a resting session said "nothing to add without you" although its Driver goes on with it. Both words are used by one rule now, on the Desk, at a station, in Agents, on a session's page, in the journal and in the bottom line. A resting session shows its newest line. The bottom line also says whose halt ended.

**Relay: Agents tells more on each row.** A halted session shows what it halted with. A paused one says who paused it and since when. One that works or rests shows its newest line and how old it is; a Driver's row shows the Driver's own.

**Relay: your answer is not shown as a session's words.** After you answered a card, "Tray answer …" stood on the session's tile as its latest line. It says "nothing said since it was last written to" until the session speaks again.

**A long command breaks between its words.** In a card's command, a chat or a document, `--repo` or `!=` could stand half on one line and half on the next. A line of code now goes on at a space or after a mark such as `/` or `,`, and only a piece longer than the whole line is broken inside. The command stands there whole, and what you copy is the command as it was. In both interfaces.

**Relay: Records lists a project's scopes, and each opens to its whole text.** An opened project showed its ⛔ lines, and one of them could fill the page. It is a list now: the scope's heading and how many ⛔ lines it has. A click on one shows what the project's focus file says of it, word for word; a very long one shows its beginning, and a button shows the rest. A scope that says when it was opened no longer stands among the dated entries.

**Relay: on Day the cards come first, and open beside it.** The Drivers' cards stood under a page of documents, although only a card holds a session up. They stand above them now. A card on Day opens at its Driver's station, as on the Desk, and you stay on Day. The heading says how many of the open documents are listed so far, "20 of 28 open".

**Relay: a planner task names its Driver.** Its page, its row in Agents and its tile on the Desk say which Driver directs it; on the page the name leads to that Driver's chat. The page draws code in messages as code, its message field says what it is for, and the log says that its times are in UTC.

**A planner task says what ends the run of a session that is gone.** The page said that "Back to an idea" comes back once the session is over, which a gone session never is. It names the button now: "Remove its session…" ends the run. What that button asks first is said of the session at hand: the worktree of a gone session stays, that of any other goes with it, and a Codex run keeps its branch. For a Codex run the page no longer says "not yet" under what it ran on: bot-hq does not record that. In both interfaces.

**Relay: earlier lines are read in the Chat.** Where a Driver's Chat began, a link led to the whole session for the rest. "Show earlier lines" reads them in place now, up to 1,000 of your words and 1,000 of the Driver's, and the line you were at stays where it is.

**Relay: more that was unclear or moved.** Closing a dialog no longer scrolls the page behind it, in both interfaces. On a card that waits for the mouse, Discard and "Open the session" are drawn as waiting too. A card for a command with a time slot said "Runs only from … until …"; the slot is for the start, and it says now that a command once started may finish after it. The keys 1 to 9 stand at the end of an option, so there is no gap before the words of a card that does not have the focus. A station's Log says over it when it was last written. Its Control says how many planner tasks are not in its count of sessions. The bottom line names the session whose card left the queue. The Desk's last line counts what the filter shows, out of all. A long session title wraps beside the buttons where there is room, and a tile's short title leaves no empty line.

**Sessions says how many are open.** It said "active", also of sessions at rest. In the New session dialog the effort field no longer cuts "The role's" short. In both interfaces.

**A task that starts from local `main` runs nothing of your checkout.** For a project set to `bothq.taskBase=local-main`, bot-hq reads the checkout and takes its `main` with the settings of a review on call: no hook, no file monitor and no other program that the checkout's git configuration names is started. The setting itself is still read from the repository's own configuration. Such a start now needs git 2.29 or newer, as a review on call does.

**Relay: a Driver's Chat keeps what was said while it works.** The Chat read the session's newest 200 rows, and every tool call is a row: after half an hour of a Driver's work your words and its answers were gone, and the pane said "Nothing said between you and this Driver yet." It reads the Driver's own last 200 lines now, its halts among them, however many tool calls stand between. Your own words are never left out because the Driver's lines start later; where they do, one line says so. The sentence stands only where really nothing was said.

**Relay: a station's line is the Driver's own.** It showed the session's last message, so your answer to a card stood there as if the Driver had said it. It shows the Driver's last words now, a halt's reason included, and when it said them.

**Relay: small things put right.** A card's row stops at four lines, so a long question does not push the next card out of view. In the Queue, "Answered" opens a card's question and command whole, and the open list says how many options a question has. The stations come back once the last card at one is answered. "No Driver" says whole which projects' tasks no Driver directs. A long session title no longer takes a line for itself in the journal and in "Answered". An open document's row does not repeat its first line, and "its session's page" under it looks like the link it is. The bottom line says "stopped" where it said "halted" for a Driver at rest. A Codex task is no longer explained as a Claude Code one.

**What a wrapped line of code goes on with is indented,** in documents, chats and a card's command, so that one long command does not look like two. Nothing scrolls sideways.

**A card reads as it was written.** What an agent names between backticks in a question is drawn as code in Relay. A Driver's read on a card begins "Driver's read" in both interfaces and names the Driver's session after it: under the session's own title it looked like one more line of the card.

**Relay: the Desk keeps your place and tells more.** The filter you picked stays while you answer a card or read a session. A tile shows two lines of what its Driver last wrote, for the first often holds only who writes. The bottom line says when a chat has a new message; other events stand there for three seconds first.

**Relay: a document's link on a tile works each time.** After you closed the document at its station, the same link did nothing. A link that was still waiting for the stations no longer takes you away from what you opened meanwhile.

**Relay: a planner task stands under the Driver that directs it.** Tasks stood only by their project, so those of a project without a Driver of its own were under "No Driver" while a Driver of another project wrote, started and answered them. A task now stands under the last Driver that did, as a session does, while that Driver is open. "No Driver" says why something stands there.

**Relay: a station's Control is short enough to scan.** Each session's row carried its whole halt, so the Driver's context and its handoff lay far down. A row has two lines of it now; the whole stands in Standing. The pane says what "Close…" does before you click it, and in how many work items its sessions stand, which is what Standing counts.

**Relay: the colour of running work is kept for running work.** In a station's Standing and Control, halted, held and parked rows were written in the same green as what is being worked.

**Relay: Records shows what was added to a project's focus last.** Entries with a date in their heading were only counted, although they often replace what the scopes above them say. They are listed now under the scopes, the file's last one first, and the page says that they can replace what stands above.

**Relay: a session's documents open on their newest part.** Agents add to a document at its end, and the page showed its oldest lines first. It opens now on the part added last, and each document that was added to has a "Newest part" button. When the session has gone on for more than an hour since its newest document, a line over it says how old that document is.

**Another tab of a session's documents starts at its top.** It stood as far down as the document you had just left, in both interfaces.

**Relay: a Driver's earlier halts stay in its Chat.** What a Driver says when it stops went out of its Chat once the halt was over, although it is often its longest answer. Its Chat now keeps those words among its lines, as far back as it reads; of several halts in a row it shows the last and says how many came before. While a Driver is halted, its station counts the halt as its last message.

**Relay: one count of what waits on you.** The Desk said "No session or task waits on you" while a Driver's station said "Yours 25", because only the station counted the documents for you. The Desk's headline, Agents and each station now count the same things and name them: cards to answer, halted sessions, tasks that ask, documents for you. "Nothing waits on you" is said only when the documents are read too. "Your move" on the Desk also finds a work item with a document for you; the item keeps its own mark.

**Relay: a station's Standing stays short.** It listed every document for you before what is watched and parked. One line now says how many there are and leads to Docs.

**Relay: Day shows the cards a Driver's sessions wait on.** Under "Drivers" it said "No open cards" while a session that Driver directs waited on your answer. It lists the same cards as the Driver's station now, and names the session each comes from.

**The chat stays at its newest line when a card comes.** A card, a halt or a growing message box under a session's chat made the chat lower and left its newest lines below the edge, without "Jump to latest". A chat that stood at its end stays there now, in both interfaces; one you scrolled up stays where you read.

**Code is shown as it is typed.** `->`, `!=` or `>=` in a command or a code block was drawn as one sign, which misleads who types it again. Each character stands for itself now, in both interfaces.

**Relay: a card's key answers only what you can see.** A card at a station takes the keyboard when it opens, also when its command or question is so long that its answers stand below the pane, and A, X or a number answered it all the same. Such a press now brings the answers into view and the button asks for the key again; the next press answers. A key held down counts as one press.

**Relay: a button that waits for the mouse looks as if it waits.** It is drawn as a dashed outline until the mouse has moved: the answers of a card, Pause and "Close…" in Control, Done of a document. Only the card that has the focus shows its keys (A, X, 1 to 9), so of one card open in two places you see which one they answer.

**Relay: you see whose session Pause and "Close…" act on.** A session opened in a station's Control goes to the top of the pane, its name over its buttons, and the question that "Close…" asks names the session. Done, Pause and "Close…" also wait for the mouse again when something above the pane comes or goes.

**Relay: a document for you can be read whole where it opens.** At a station and on Day, a list in a document was drawn as columns side by side, which ran out of view and took Done with them. Lists, headings and code now stand as they do on the document's own page.

**Relay: Pause, "Close…" and Done wait for the mouse.** A click that opened or closed a row could put one of these buttons under a mouse that had not moved, and the next click paused a session or marked a document done. After a click they now take another only once the mouse has moved.

**Relay: a document that opens is brought into view.** It is shown from its row on, at the top of the pane, also when a tile or Standing leads to it.

**An agent's write to a library file leaves the lines the file already holds.** bot-hq masks what looks like a secret in what an agent writes to the Context Library. When an agent rewrote a file, that also masked lines you had typed yourself and it had only copied. A line the file already holds is left now, exactly as it stands; one new or changed character makes it the agent's, and it is masked as before. The agent is told which lines were left. The same holds when the planner adds a line to a task's log; the task's session is still started without such a value. The cost: a raw value in a library file is no longer cleaned by a later rewrite. While one of a known format stands there, such as a GitHub token, the library is not pushed to its remote.

**Relay: a card at a station waits for the mouse when anything above it changes.** An approval that arrived above an open question moved the question's answers under a mouse that had not moved, and the next click could give another answer. The card takes no click now until the mouse has moved, as it already did when it opened.

**Relay: a card says why it did not take a click.** A click made before the mouse had moved did nothing, without a word. "Move the mouse first" now stands at the pointer.

**Relay: a staged message cannot be sent twice.** When the turn ended between Relay's reading of what was staged and its change of it, a message just delivered could be staged again, or handed back as if it had not been sent. Such a change is refused now, and says so.

**Relay: a document's link works a second time.** After you had gone to another tab of a session's documents, a second click on the same link did nothing.

**A Driver is told who cancelled a scheduled command.** When you cancelled a run, the message to the Driver named the one who had approved it as the one who answered. It says now that you cancelled it.

**Old answered cards are cleared at the start again.** One old card that a newer card had replaced made the whole clearing fail at each start. Such a card now stays until the newer one goes, and the log names it.

**Relay: the message box stands still when a turn ends.** Its field and button moved, and the button changed its width. What the button does now is said in one place, of one height. A Driver without a project goes by its own name in the radio instead of "No project", which stood right above "No Driver".

**Relay: "Your move" on the Desk names what a Driver itself asks.** Under the headline "2 cards to answer" that filter could say "Nothing here", because a Driver has no tile. Its cards, or its halt, now stand there and open at its station.

**Relay: a session's page with open cards fits its window.** The message field and its button stood below the edge. One card stands whole at a time now, before the halt, and the others are rows under it; both scroll while the field stays. After an answer no other card takes its place until you pick it, and the documents beside no longer open on the same card.

**Relay: a card open at a station has the radio's height.** The list of stations left it so little room that no option of a long question was in view. The list is put away while a card is open, with a button to show it.

**Relay: a Driver's halt stands in its Chat.** What a Driver says when it stops was only in Standing, so its Chat ended with an older line. The halt's words now stand among the chat's lines at their time, and stay above your answer while the chat is open.

**Relay: a click that opens a card can no longer answer it.** With one card open and the pane scrolled down, a click on the next card's row put one of that card's answers under the mouse, its question out of view; a second click there sent it. A card that opens is now shown from its row on, and in the Queue from its top. No card takes a click until the mouse has moved, or its wheel has turned, since the card came or something on it or beside it changed: a Driver's note, say, which moves the options down. The keyboard works as before. An open card's row is two lines at most.

**An agent can rewrite its own document after a restart of bot-hq.** What each agent had read whole was forgotten at every restart, so its next rewrite was refused and the document read again first. It is kept now until the session closes. A document that you or another agent changed since is still protected.

**An approval says when its text was read before.** A command asked for again named no read, although the reviewer had read the same one minutes earlier. The card now names that earlier approval, its reader and its time, or says that what it publishes has changed since. An approval that reached you without a reviewer says so.

**An edit asked for again cannot overwrite a change nobody saw.** When the text of a GitHub issue or pull request had changed since the reviewer saw the edit's diff, the edit was refused, and asking again put it straight on your approval card: the reviewer was not shown the new diff, and the text was not checked again before the edit ran. The reviewer now reads the new diff first, also when a waiting edit is revised, and an approved edit is checked against the text it was asked for wherever bot-hq could read that text. An edit whose text did not change still reaches you without a second read.

**A session that waited for a restart goes on when the restart ends.** When a restart gave up or its build failed, a session named in it that had stopped plainly got the message and no turn, and stayed at rest. Its stop is now released for that message if the session made it after the restart was asked for, the Driver that asked still directs it, and nothing else holds it: no card, Pause, hold or countdown. The Driver is told which sessions got no turn, and why.

**The message after an install says that tool texts can be old.** A Driver that went on after an install could still see the old build's description of bot-hq's tools, without the new fields, until its context was compacted. That comes from Claude Code. The message now says so, and where the new fields are named.

**A scheduled command no longer waits for another project's.** Approved commands with a run window ran one at a time in all of bot-hq, so a slow one could use up another session's window and delay a Driver's wake. Now only commands of the same working folder wait for each other, in the order of their windows, and a publication that hangs holds up none. Two sessions of one project with a worktree each no longer wait for each other. The card says so, and a scheduled run names the one in front of it. A window stays what you approved: a command whose turn comes after the end is refused.

**A library write says on which lines something was masked.** When bot-hq stores a marker in place of a secret in what an agent writes to the Context Library, the reply names the stored file's lines that hold it, so the writer can look there at once. It said only how many.

**A list of session documents without their text.** An agent can ask for the document list alone instead of every body, and a rewrite says under which name the earlier version was kept.

**A missing Pause guard is said to last.** When bot-hq's Pause guard did not run for an agent, the line in the chat now says that this lasts until that agent is restarted, not for one turn.

**A controller's replies carry the time.** Each reply of `app_control` says when bot-hq answered, so a Driver dates what it read instead of guessing.

**Relay: cards are answered at the Driver's station.** A row in the radio's Cards pane opens the whole card under it, with the exact command, the reviewer's read and the same buttons and keys as in the Queue; a card on the Desk opens there too. An open card and what you typed on it stay while a new session is read, a card takes the keyboard only when you pick it, and the second click of a double click decides nothing. A last station, "No Driver", holds the sessions and tasks no open Driver directs, while there are any.

**Relay names what is critical first.** One line at the top of the Driver radio and on the Desk says how many things stop work until you act, and the first of them: an approval marked urgent, a participant that stopped after errors, a Driver at its provider's limit or with nothing to wake it while a session waits for it, and a restart that left bot-hq short of something. In the radio a click opens the whole list, each with the way to it. The line is always there, so nothing under it moves. A silent runtime, an idle session that asked for nothing and a failed restart that changed nothing are named, not counted. When a read behind the list gives no answer, that is said.

**Relay: a tile on the Desk says more of the work.** Beside whose move it is stands since when. Under it, where there is one, stand the last line its Driver wrote to it and the newest document for you, which opens at the Driver's station.

**Relay: pause, resume or close any session from its Driver's station.** The radio's Control lists the sessions under the station. A click on one opens its Pause, Resume and Close, the same as on its page. A command you approved that waits for its time stands under its session, with its Cancel. "No Driver" has the pane too.

**The journal no longer shows a restart as a row of failures.** An install's restart ends every runtime, and each of them read "stopped after errors". They now read "stopped for the restart", folded into one line, and the start after it "bot-hq restarted, as planned".

**Relay: the documents for you are read at the Driver's station.** While a session under it has one open, a station counts it in "Yours", shows "Docs" with their number beside that, and lists them in a pane of their own, where a row in Standing opens them too. A row there or on Day opens the document in place, and Done stands beside it. When a document is written again while you read it, that is said and your text stays until you ask for the new one.

**A Driver can tell you what it would pick on a card.** `app_control note` puts a Driver's read beside another session's card: what it would pick and why, in at most 600 characters. You see it on the card in both interfaces, as text. It answers nothing and releases nothing, and the session that asked never sees it.

**Relay: a long question reads as text, with its options in view.** It was set as a headline, which pushed the options off the screen. A row in the radio or on Day that shows only a card's first line ends in "…", counts a question's options and has the arrow of a row that opens. "No Driver" names the project whose tasks stand there.

**Relay: a session's page no longer opens on an agent's handoff.** That note is the agent's to itself, and was often the newest document.

**Relay: write to a session where it stands.** A halted session under a Driver's station opens in place, with its whole reason and a message box. While a session works, the box and a question's card stage what you send instead of refusing it: it is delivered when the turn ends, and until then it stands there with "Take it back". A message and the answers to several cards can wait together, and each is taken back by itself; none replaces another. Nothing is staged from there while an unsent message stands in the session's own box. If bot-hq restarts before the delivery, the message is kept, and a staged answer has to be given again on its card, which is still open.

**Relay: a question takes your own words, and a card can be discarded.** Both needed the session's page before. Your words are sent as the answer by the button beside them. Discard asks first and sends nothing to the agent.

**Relay: a session stays its Driver's after you answer a card in it.** An answer made the session's next halt read "Your move", although its Driver goes on directing it. Only a message you write to the session does that now.

**Relay: small corrections of the look.** Buttons under a list no longer touch it on Day and in the radio's Watches. The Planner and Plugins pages are as wide as Sessions, with the scrollbar at the edge. An empty Queue says so once. Records no longer lists the library's own folder as a project. Settings' Interface tab has a title. Explanations on the task page and in Settings are in the reading font.

**Relay: every open project has a colour of its own.** Two projects could stand on the Desk in the same colour, or in two blues hard to tell apart. While the palette has one left, no two on the page share one.

**Relay: Agents says states in the words of the other pages.** "Busy", "Idle", "Dormant" and "Runtime stopped" now read "Working", "At rest", "Not running" and "Stopped after errors". A working session's row shows its newest line.

**Relay: a tile on the Sessions page says what its session does.** A paused session read like one with nothing to do. It now says "paused", and one with a turn at work says "working".

**The sessions' tiles show the newest line as plain text.** It carried Markdown's asterisks and stopped after one line; it has two now, in both interfaces.

**The planner says how many sessions run.** The Projects page said of finished tasks too that they had "a session that is not over". It now says how many sessions were seen running, beside how many tasks may run at a time.

**Settings: texts and fields put right, in both interfaces.** Texts named a gear panel and a dashboard that Relay does not have, and spoke of Claude Code where Codex takes part too. Dates are short, with the whole time on hover. A role's participation mode and its MCP choices can be read whole. The New session dialog claims no effort level before a role is picked.

**Relay: the latest-event line says first what happened.** The line under the Desk began with the session's title, and a long title cut off the event. The event now stands first, and a planner event names its project.

**Relay: a project's scopes in Records are readable.** Their ⛔ lines stood as raw Markdown, with asterisks and links as typed. They are drawn as formatted text now, word for word.

**Relay: the journal speaks plain words.** Rows showed states such as `awaiting_user`, message numbers and ids. They now say what happened, name a participant by role and model and a closed session by its title, and put the question beside an answer. Rows that tell you nothing to act on, such as an agent going to work or a document written, stand as one line with their count, which opens.

**Relay: the Queue's Answered goes back as far as it has cards.** It drew the newest 50 and stopped. "Older" now shows the next 50. A fourth filter, "The rest", holds the cards that neither you nor a Driver is named for, and says what they are. An answer of yours reads "you", as on the filter.

**Relay: a long notice of bot-hq folds in the chat.** On a session's page a notice shows its first line, with "show the whole notice" under it. A Driver's message shows the first line of what the Driver wrote.

**Relay: a session's page opens on what is new.** Beside the chat it opened on the document of the session's phase, however old. It now opens on the newest document. That choice is made once: what arrives later does not move you.

**Relay says what a participant's coloured dot means.** The session's page writes it out: "retrying after an API error", "silent, possibly stuck" or "stopped after errors", and since when if bot-hq saw it happen. A Driver station's Control shows the last context reading on record, with its time, until the first turn after a start of bot-hq gives a new one.

**Relay: the halt banner's last line agrees with its first.** Under "its Driver's move" it still asked you to answer. It now says that the Driver goes on with the session and that a message from you resumes it too. Code in a recap is drawn as code, and an opened recap leaves the chat most of the page.

**Relay: a running turn takes one line on a session's page, and Pause stands once.** The line broke into columns when it was long, and Pause was both beside it and at the top of the page. It is now at the top only.

**A task whose session is gone offers no message box.** A message to a session that Claude Code no longer lists reached nobody. The page says so once, in the classic shell and in Relay, and no longer shows "seen just now" beside "Gone".

**A turn's age counts from the turn's start.** The line "is working · 1h 46m · 212 tools" was worked out from the chat, and ran through a halt, a restart and a wake into the turns before. bot-hq now notes when it hands a turn to a participant, and the age and the tool calls count from there, in the classic session page and in Relay. Where no start is known the line shows no age. "212+ tools" means that older messages of the turn are not loaded.

**"Passed — nothing to add this round" no longer stands as a session's last word.** An agent's pass was shown as the latest line of a session on the Desk, on the Sessions list and at the Driver radio's stations, and as whole bubbles in the radio's chat. They show the last thing somebody said.

**Relay counts the documents that wait for you.** The Desk could say "Nothing waits on you" while For you documents were open. Their number now stands on the Day tab, on Day's heading and beside the Desk's headline, which says "No session or task waits on you" when that is all it means. Documents of closed sessions are not in the number. Day lists the documents in the order of the time it shows, and a script shows its first command instead of `#!/bin/bash`.

**Relay says what a Driver station's rings mean.** Under its line a station says "working now", "tuned in" and how long ago its last message was. Parked and "its Driver's move" no longer have the colour of a halt that needs you.

**Relay: a session stands under the Driver that directs it.** The radio put every session under its project's Driver, so a Driver that works across projects showed "Yours 0 · Watching 0", and "No Driver session open for …" named projects a Driver was working on. A session now stands under the last Driver that instructed it, while that Driver's session is open; what you type or answer in it does not move it. Standing says which project a session of another project belongs to.

**Relay: a paused tile says who paused it and since when.** It said only "paused". A planner task that is finished and still on hold says "done · on hold" instead of "held".

**A Driver's message can start or resume its session in the same call.** `app_control send` takes `deliver: "now"`: the message is stored, a session that is not running is started, and one that rests under a halt or under that Driver's own Pause is resumed. The reply says what was released: who declared the halt, when, and the start of its reason. It never releases an approval gate, the user's Pause, another Driver's Pause or hold, a meeting's hold, a halt that waits for a restart, or a provider limit's countdown; the message then waits, and the reply says for what. Without the field, `send` works as before.

**A Driver can wait for one job of a CI run.** `app_control watch` on a `ci_run` takes `job`, with `until: started` or `ended`, and `after_attempt`. A Driver that waits for the macOS job hears when it gets a runner or ends, without waiting for the others, and an attempt it already knows does not wake it. The ending says which step failed, or that GitHub cancelled the job in its queue and why; a watch that runs out of time says where the job stood.

**A restart whose build failed says why.** `restart_status` and the notice to the Driver that asked now name the step that failed (`npm ci`, the import-cycle check, the frontend build, the stylesheet check, `cargo build`, or the check of the built program) and show the last lines of its output, at most 2 KB, with private values removed. Before, they said only that a build command had failed and named a log file no Driver may open.

**Relay: a task's page starts with its result, and Models shows whole ids.** A planner task now shows what its session last said first, drawn as formatted text, then the status buttons in one row (hold the pointer over one for its help) and the brief; the terminal, the messages and the history come after. In Settings, a model's id is written whole with its account under it, Delete is no longer the loudest button of a row, and the Tool Gate page has its title.

**Relay: lists that line up, and your answers apart from the Drivers'.** The rows of Agents and Records stand in columns, and each session's row names its project. Records says in a line what "Archived" means beside "closed". In the Queue, Answered can show only what you answered, or only what a Driver answered.

**Relay: a session's page gives its room to the chat and the documents.** Its head took almost a third of the page; it is two lines now, with Pause and Close among the other buttons. The documents name their phases in full instead of I, P, A and V, and the others are in one menu, with those meant for you first. "2 advisories open" is a link that shows what the findings say. With a dialog open, a letter key no longer moves the page behind it.

**Relay: every page wears Relay's look, and "+ Session" opens where you are.** A session's page, Settings, the New session dialog, Sessions, Planner, Library and Plugins kept the classic navy and orange inside Relay; they have Relay's colours, type and rounded corners now. The classic interface looks as before. "+ Session" opens the dialog over the page you are on instead of taking you to Sessions; Cancel leaves you there, and a session you create opens at once.

**Relay: the frame says where you are and how to go back.** A session and a task have a link back to the page you opened them from. The Sessions, Planner, Library and Plugins buttons keep their names on a smaller window. The button and the key that went back to the classic interface are gone from Relay's frame: Settings → Interface still switches. The Settings button is marked while Settings is open. The line at the bottom says the latest event in plain words. The keyboard map stands in the middle, and has G for Agents and R for Records.

**Relay: one way to write a time, and names instead of ids.** A time is "14:05" today and "Dec 21 14:05" before that, on your clock; hold the pointer over it for the whole of it. Before, one page wrote seconds and AM/PM, another a 24-hour clock, and an approval's time slot was in UTC. In what happened, an answer given while a Driver held the session names that Driver by its session's title.

**Relay: the Driver radio is easier to write in and to read.** The message box grows with your text, Shift+Enter starts a new line, and a `/` promptcode is sent as its prompt; its help shows only while you write. Watches says each watch in one sentence ("Wakes this Driver when a CI run ends"), with the raw record one click away. Control links to the Driver's handoff instead of drawing all of it. Purple now means one thing there: a halt that waits for you.

**Relay: a tile with two sessions numbers them.** Both links read "Session" before; they are "Session 1" and "Session 2" now, oldest first. Ten projects have a colour of their own instead of four.

**Relay: every page says the same thing about whose move it is.** The Desk, the Driver radio, Agents, a session's page and the Sessions list could each say something else about one session. They now follow one rule: an open card is yours wherever it is; a halt is yours unless a Driver directs that session and can act; a Driver that stopped with nothing to ask is at rest. The counts name what they count ("1 card to answer · 2 halted · 1 task asks") on the Desk and on Agents, and the Queue's badge counts cards only. A station names an open card before anything else and counts it under Yours; at rest, it says since when and shows the Driver's last message. Projects without a Driver share one line.

**Relay: a task with nothing running no longer looks watched.** A planner task whose session is asleep, retired or gone is parked on the Desk, and stands under "Started, nothing running now" on Agents and Records. A task whose session asks you something is your move.

**Relay: Day starts with what is yours, and the journal starts at now.** Day shows your For you list first, then the Drivers' cards; an entry of the list now opens the document itself, and its preview is plain text ending at a whole word; what happened, row by row, is behind a button below them. There and on Records the newest row stands on top, "Older rows" goes back, and each row says what happened in words. Records has a button to each of its parts, shows each project as one line you can open, lists only real scopes (dated log entries are counted), and names the projects without a focus file on one line.

**Relay: a tile says what is needed, and an answered card says what it was.** On the Desk a tile shows the card's question or the first line of the halt's reason instead of "halted — your move", and long titles stop at two lines. The Queue's list shows two lines of each question. On its Answered side every row shows the command that was asked about, links to its session, names the Driver that answered by its session's title, and always has a time; the key hint shows only where a card can be answered.

**A Codex agent stopped by its usage limit comes back by itself.** bot-hq now reads the reset time in Codex's message ("try again at …"), as it already did in Claude Code's. The agent is resumed a minute after that time, at most three times in a row, and the session's halt says when; before, it waited for your message, and Settings showed a limit "until" five hours later whatever the real time was. A message without a time, or with one more than eight days ahead, still waits for you.

**Settings and the session lists say what holds now.** The Interface tab marks the interface in use, in either one. A usage limit whose reset has passed is no longer listed under Models. A session's id is shown whole, so two sessions no longer look the same in Archive. The New session dialog names both the claude and the codex CLI, and Notifications says where the window shows what waits on you, and that your system can still block a notification bot-hq sends.

**Relay: Agents no longer lists every finished task.** A project's done and dropped tasks are one row with their count; click it to see them.

**Relay: the Driver radio draws lists, tables and code.** The Driver's chat, its log and its handoff showed Markdown's stars and pipes; they are now drawn as they are on a session's page. A very long log shows its newest part, with a link to the whole document.

**Relay: pages open at their top and stay in place.** A page used to open wherever the last one was scrolled to; it now starts at its top. The Library, Sessions, Planner and Plugins pages fill the window and scroll inside it, so the Library's tabs and search box no longer leave the screen. The Queue's heading and its Open / Answered switch stay in sight above a long list. The landscape's clock and the "… ago" labels are right the moment you come back to a page. Settings opens at the tab you had open last.

**Relay: each Send says where it goes, and a phase change asks first.** On a session's page two message boxes stand side by side: the session's now says "Send to session" and the Driver radio's "Send to Driver", and each box names its reader. Picking another phase in the menu no longer changes it at once; the page asks, and only the button moves it.

**A Driver reads what woke it in one call.** `app_control inbox` shows, in at most 4 KB, everything the Driver's watches hold that it has not acknowledged: each approval with its command and how the reviewer's read stands, each halt with its reason, each runtime that died. It also lists the cards still open that the Driver had set aside, and says how far each watch can be acknowledged without skipping anything the answer left out. One `ack` with those `marks` then acknowledges all of them, and answers in one line per watch. The row that wakes the Driver says what its event stands on now: the card's id and whether the reviewer has read it, or whether the halt still stands and when it wakes. It carries the exact call that acknowledges it.

**Sessions that work on bot-hq can read its feedback queue.** Agents file what gets in their way with `file_feedback`, and nothing could show them the queue. `read_feedback` lists the open rows, newest first, or shows one row whole. It works only in a session on the bot-hq project and changes nothing.

**Some of bot-hq's answers to agents are shorter.** Repeating a `watch` that changes nothing is answered in one line. `cl_retrieve` keeps to the size asked for with its headings counted; before, it could return well over half as much again. The advice to reorganize a long focus.md comes once per session, not with every edit.

**A restart can wait until a message was read.** `app_control restart` takes `after_delivered`, up to eight request ids of the caller's own messages. The restart then also waits until the participants each message calls have been given it, within `max_wait_secs`, and says which are still unread when it gives up. It releases no halt: a halted target still has to be resumed.

**A restart's dry run names what it waits for and what it would cut.** `app_control restart` with `dry_run: true` gave numbers only. It now names each session that holds the restart back and why, each participant with commands still running outside a turn (which the stop would end), and the caller's own messages that nobody they call has read yet, with what each waits behind and whether it needs a `resume`. The last two do not hold the restart back. A scheduled restart writes the same into its record while it waits.

**A restarted agent process no longer counts the dead one's background tasks.** When a Claude Code agent's process was started again after an API error, bot-hq kept the old process's number of background tasks. A turn that agent then started out of its turn was left running, as if stopping it would cancel work that no longer existed. The number now starts again with the process, and each change is written to the app log.

**Relay: a halted session with a Driver no longer counts as yours (#248).** A session that halted with no open card, and whose newest instruction came from an open Driver session, now reads "halted · its Driver's move": parked on the Desk, out of the landscape's count, and in a group of its own on the Agents page. An open card or approval is still yours wherever it is, and so is a halt in a session you directed last. While its Driver cannot be given a turn (paused, stopped by its provider's limit, not running, halted with nothing to wake it), the halt is yours again and says why.

**Relay: a Driver that stopped with nothing to ask reads "at rest".** When a Driver session's turns ended by themselves — everyone passed a full lap, everyone voted done, or the round cap was reached — its station, its Standing pane and the Agents page say "At rest", and it is left out of "N Driver sessions need you". A halt the Driver declared itself, a fault bot-hq reports, and its open cards count as before.

**An agent is told when a line it wrote was not posted (#244).** When a Claude agent's line before a tool call arrives as thinking, bot-hq now tells that agent, with its next tool call or at its next turn, how many characters nobody saw, so it can say them again. The line itself is still not posted. Codex agents and gateway models never get the notice.

**A Codex participant at rest no longer reads as working after a restart (#239).** A resumed Codex thread reports its last turn's usage again before any turn runs, and bot-hq took that for a running turn until the participant's next one ended. It no longer does.

**A Pause checks that a runtime really stopped (#250).** Where a Pause stops a Claude Code process (one its guard does not cover), a stop signal could be lost while that process was just starting, and the session still read as paused and at rest. bot-hq now reads the processes' state back, sends the stop again if one still runs, and says so in the chat and in the paused bar when it cannot confirm the stop.

**A session dealt to right after a restart keeps its Pause guard.** A Claude Code agent that had a background command running when bot-hq closed reports that lost command when it starts again. When its first message arrived at the same moment, bot-hq took the report for that message's finished turn, said "the Pause guard did not run", and from then on a Pause stopped that agent's process instead of holding its turns. The report now ends no turn.

**A question a watch interrupted comes back.** When a watch wakes a halted controller and everyone then only passes, the halt the wake released stands again, with its text, its author and its countdown if that is still ahead. Before, a generic "nobody had anything to add" took its place and the question was gone from the banner.

**A controller can hold a session at rest.** `app_control hold` puts a session its Driver directs under that Driver's own halt, with a reason, without giving any agent a turn. It is refused where your words are the newest instruction, and it never replaces an approval, a Pause, a countdown or a provider limit's halt. A halt it does replace stays readable in the session's chat. Your message still releases the session; your answer to a card in it is recorded, starts nothing there, and wakes the Driver that holds it. No desktop notification asks for you. Both interfaces show it as "held at rest by its Driver" and leave it out of what needs you, unless that Driver cannot be given a turn: then it counts as yours, with the reason.

**A controller is told when a provider's limit stops a participant.** When a participant is stopped by its provider's limit, and again when it works after it, a controller's watch wakes with the account's folder, the reset and the time bot-hq resumes the participant (`provider_limit`, among a watch's default kinds). A stopped Driver is told to the other Drivers the same way.

**A controller is told before an account runs out.** bot-hq now keeps what Claude Code and Codex report of an account's five-hour and weekly windows, and tells a controller's watch once when one reaches 90 % and once at 100 %, with its reset. The figures survive a restart of bot-hq.

**A short machine read for controllers.** `machine_state` with `brief: true` answers in at most 4 KB: the running build and free disk, each account's sign-in, limits and meters, every open session in one line, native tasks by state, and which Drivers cannot be given a turn and why. The full read is unchanged.

**The general rules say where a line that must be seen goes (#244).** A line an agent writes just before a tool call can arrive as thinking, which bot-hq never posts. The rules every classic participant starts with now say to put what matters in the turn's closing text or the halt's reason.

**Relay: mark a FOR YOU document done (#249).** Each document in Day's "For you" list has a Done button. The done ones leave the list and stay behind "Done · N", where Not done brings one back. The document itself is not touched, and only you can mark one: agents have no command for it. An agent that changes a document you marked done is told it stays off your list, and how to ask again.

**An agent can take its own FOR YOU document off your list (#249).** `session_doc_edit` and `session_doc_write` accept `kind: "none"`: the document stays, its tab no longer says FOR YOU. Only for a document of its own; writing it with `kind: "user_action"` again puts it back, not done. The control-event journal records each change, a Done of yours included, as `user_action`.

**Relay: the Driver radio's chat opens at its newest line.** Fixed: the Chat pane opened at the top of the lines it had read, hours back, with the newest below the fold. It now opens at the end and follows new lines; scroll up to read and it stays where you are until you return to the end.

**Relay: a Settings page.** Relay's Settings button opens `/relay/settings`: Relay's own tab rail over the very same Settings panels (Roles, Models, Claude Config, Tool Gate, Policy, Interface, Promptcodes, Archive, Updates, Notifications, Diagnostics), `?tab=` links included. The panels' forms are unchanged and keep the classic look; the classic Settings page is one link away.

**Relay: a planner task page.** A planner task opens in Relay at `/relay/tasks/<project>/<task>`: Relay's header — its number and title, project, status, a hold or an archive, what its session was last seen doing — over the classic task page's own body, so its file, runs, messages, controls and their confirmations are exactly the classic page's. That body is drawn in Relay's dark palette and type (colours and fonts only, its confirmations included). "Open the classic page" and "The project's planner" lead to the classic pages inside Relay. Relay's links to a task — the Desk, Agents and Records — now open this page.

**Relay: a session page.** A session opens in Relay's own look at `/relay/sessions/<id>`: its title, project and phase, who is in it and who is working, its state in words with Pause, Resume and Close, its chat, the composer, its open cards and its documents. The chat, the composer and the documents are the classic page's own components, and the composer sends exactly as the classic page does (one shared wiring): staged answers travel with the message, an approval takes the composer's place until it is answered (and a gate's body file opens to be read before Approve, here and in the Queue). Until the session's cards have been read — or when that read fails — the composer is not offered, since an approval may be waiting; a meeting's work hold shows above it. The header also carries what the classic header does: the phase you can advance (a refusal says why), Rename, each participant's health dot and context meter, the open findings, the voice meeting and Session settings (roster and policy, the classic dialogs); scheduled runs show above the composer with their Cancel, and a closed session shows the classic Reopen. A participant's context history and the resizable split stay on the classic page, one link away ("Open the classic page"). Opening the page starts nothing; a message from you starts a dormant session, as it always has. Every Relay link to a session — the Desk, Agents, Day, Records, the radio and a card — now opens this page.

**Relay: a Driver's watches.** The Driver radio gains a Watches pane: each watch the tuned Driver's controllers hold, as stored — an event watch with the sessions and kinds it names and what is pending, a condition watch with its condition verbatim, its checks, deadline, probe errors and how it ended. One read-only command backs it, over the same stored read a controller's `app_control watches` returns. No schema change.

**Settings has an Interface tab.** The Classic / Relay choice moves from the foot of Settings → Policy to a tab of its own, Interface (also `?tab=interface`), in the classic window and in Relay's hosted Settings alike; the control and its setting are unchanged.

**Relay: Day and Records.** Day ("While you were away", key D) reads the control-events journal since your last recorded words — or 1, 4, 12 or 24 hours back, and says which span it shows — with counts by kind over the rows read so far and every row whole, paged; the FOR YOU documents of the open sessions; and each Driver's open cards (each opening in the Queue) with a link that opens its Log on the radio. Records lists each project's open scopes and their ⛔ lines exactly as its focus.md has them (the whole file in the hosted Context Library), the closed and archived sessions, every planner task with archived ones included, and the whole journal from its start. Three read-only commands back them — the FOR YOU documents, your last recorded words, and the journal page — each the same read a controller's `app_control` already uses (moved into storage so both share it); a condition watch's journal rows stay its controller's. No schema change. Fixed: a Driver's Log on the radio opens at its newest end.

**Relay: Agents, a Driver's log and controls, and "+ Session".** An Agents page lists every open session by state — awaiting you, busy, paused (and how the Pause stands), runtime stopped, idle (a temporary halt with its wake time), dormant — and every planner task by status with its run as last seen; each row opens its classic page inside Relay. The Driver radio gains Log (the Driver's `driver-log` document) and Control: Pause, Resume and Close through the classic session's own commands (Close asks first and says how many uncommitted files are kept), each Driver participant's context meter and its handoff document. "+ Session" opens the classic New session dialog inside Relay. Nothing here answers a card; no backend change. Fixed: a Desk task now opens its own page (it linked by the task's number, which could open another task).

**A second interface, Relay, can be switched on beside the classic one.** Settings → Interface: Classic / Relay (or a controller's `app_control admin set_setting ui_shell relay`). Relay is the dark design picked from the UI candidates, wired to the same records the classic window reads: a Desk of work items (sessions and planner tasks grouped by the issue or pull-request number in their titles, each saying whose move it is and why), a Queue that shows one open card at a time with its exact command and the reviewer's read and answers it as the classic session does, a Driver radio with one station per Driver session (its Pause or halt as recorded, a provider limit's with its wake time; your recorded words and the Driver's lines; a Send that never answers a card and waits while the Driver's turn runs), a landscape counting what needs you, and a ticker of events. The classic pages it does not redraw (sessions, planner, library, plugins, settings) open inside it unchanged. Keys: H, Q, J/K, Enter, `?`, Esc; A/X and 1–9 only on the focused card. The classic interface stays the default and is unchanged; the same Interface choice inside Relay, a plain button if Relay fails to draw, or `set_setting ui_shell classic` return to it. Two new read-only commands back it — the open Driver sessions, and a session's record of your own words — and the tray's existing view now also says who answered each card.

**A sandboxed participant's HTTPS connections verify (#236).** Key files named by their extension (`*.pem`, `*.key`, `*.p12`, `*.pfx`) are now refused in the home folder, bot-hq's data folder, the folder the participant was started in and the shared temporary folder, instead of everywhere. The system's public certificate bundles carry the same names (`/etc/ssl/cert.pem` on macOS), and inside Claude Code's sandbox a refused file cannot be opened at all, so `git`, `curl` and package downloads could not check any certificate, whatever hosts the project listed. Environment files and SSH private keys (`id_rsa` and the like) stay refused everywhere. A certificate bundle that lives in the home folder, such as a Python virtual environment's `certifi/cacert.pem`, is still refused: point `SSL_CERT_FILE` or `REQUESTS_CA_BUNDLE` at `/etc/ssl/cert.pem` there.

**A sandboxed participant's commands reach the hosts its project lists (#235).** Inside Claude Code's sandbox a command connects only through the sandbox's own proxy on the machine, which it finds in its environment; bot-hq's removal of password-bearing variables took those away too, so even a listed host could not be reached. The sandbox's own proxy variables are now kept, and only those: only for a participant bot-hq started in the sandbox, and only when they point at the machine itself and carry the sandbox's own user, password and port. Everything else is removed as before, and nothing changes for a project with the sandbox off. What bot-hq stores of a command's output removes the password from that proxy's address (the host and port stay visible) and from an assignment of it; the password printed bare, with neither shape around it, is not redacted (a known limit: it is the sandbox's own per-command pass to its proxy, not a credential of yours).

**A project can list the hosts its sandboxed participants' commands may reach.** A new policy key, `sandbox_network`, takes a list of hosts (`github.com`, `*.example.com`, `db.example.com:5432`); anything else fails the policy's parse. With a list, Claude Code's sandbox lets commands reach those hosts and refuses every other host instead of asking; with no list, nothing changes. Claude Code also lets commands reach hosts that other settings files allow, so a start is refused when another settings file allows a host the list does not cover, naming the host and the file, and a role's or model's own wider web-fetch grant is left out of its settings. Each sandboxed participant's start posts one row naming what its commands can reach. The policy forms show the list; it is set in the policy file. It is used only when `sandbox: on`.

**`gh` starts inside the sandbox.** Before, it stopped at once, because its configuration lives in a folder the boundary denies. A sandboxed participant now gets an empty configuration folder of its own (private to the user, protected from writes, made before the participant starts) and no update check; `gh` runs signed out. The user's own `gh` configuration stays denied.

**Sandboxed participants are told how to write temporary files.** On macOS a plain `mktemp` uses a per-user temporary folder the sandbox keeps closed (it holds other sessions' pasted files); the rules now say to write `mktemp "$TMPDIR/name.XXXXXX"`. They also say which hosts the commands reach and that a missing host or sign-in is the user's to grant.

**`git config some.key value` is no longer refused as a key file.** The check on commands that name a private file read a configuration key ending in `.key` as a key file when the command also held a shape it cannot analyse (such as `; echo $?`). A key in the place git reads one is now set aside; a real `.key` file in the same command, a `-f`/`--file` argument, or a key in any other place is still refused.

**A controller's Resume of a session paused across a relaunch works in one call, and the Pause keeps its time (#234).** The first `resume` of such a session started it and then refused ("target session was paused, cancelled or restarted"), leaving it started and still paused; a second call released it. The release now checks the controller's claim against the runtime its own start inserted, at that runtime's Pause then: a runtime another caller put in its place, or a newer Pause, is still refused. The started session's readers also showed the relaunch's time as `paused_at`; they now show the time the Pause was taken.

**Three tests that failed now and then on GitHub's runners or under a full suite are steadier (#224, #226, #233).** Each test had assumed a timing the machine does not promise; the behaviour they check is unchanged. The checkout setup tests read on when Claude Code has not drawn its first screen yet, as a controller does; the restore test's simulated kill lets go of the data home's lock as a real one would, so a process another test starts at that moment cannot keep it; the Pause test waits for the stop to settle instead of a fixed 400 ms.

**An install no longer loops while a session is paused in the middle of a turn (#232).** A session paused while a participant held the turn passed the restart tool's quiet check once its Pause was stored and at rest, but the handover's last look asked every session's ring whether work was in flight, and a paused ring still answered yes for the turn its Pause had cut: every handover was aborted about ten seconds apart until the restart gave up. The last look now carries a settled Pause as the quiet check does; a Pause still stopping still holds the restart. Each retried handover now leaves a `handover-retry` milestone saying why, and a paused session no longer piles up one held restart notice per retry. An install run by a build before this one still loops on such a session: close it, or resume it, before that install.

**A Pause is kept across a relaunch of the app, and a settled Pause no longer holds up an install (#199, #221).** A session's Pause is now stored when you (or a controller) take it and deleted when it is released, so an install, a crash or a quit brings the session back paused: it is not started, none of its participants takes a turn, its temporary halt's wake does not fire, a controller's `send` is queued without starting it and a controller's `start` is refused until you resume it. The Paused bar says who took the Pause and when, and "kept across a relaunch" when it was. When you resume (or send), the session is started and told once that it was paused across a relaunch and that what it held in memory during the Pause — a completion it was holding, a halt, a delegated message not yet stored — did not survive, while stored rows, tray items and documents did; the participant whose turn the Pause cut is dealt the next turn and told nothing of that turn is replayed; an overdue halt wake fires once; a restart notice owed to it comes then. A Resume with no relaunch between works as before. If the Pause cannot be stored, it holds in memory only and the session says so; if its record cannot be deleted, Resume is refused and the Pause stands. An app that ends (a crash, a kill) in the instant after a Resume or Send has deleted the record, before the session is released, comes back unpaused, without the "paused across a relaunch" row. The restart tool no longer waits for a session paused in the middle of a turn once its Pause is stored and at rest (or the session is not running): the dry run names each paused session it carries across (`quiet_now.counts.paused_carried`: the session, who paused it, the controller, when, and the state). A Pause still stopping, one held in memory only (`unstored_pauses`) or one whose record is being written (`pause_writes`) still holds the restart. Readers (`app_control session`, `since`, `machine_state`) report a stopped, stored Pause as paused at rest with who took it and `carried`. This is a database change (classic migration 120, `session_pauses`): its install uses the restart tool's second protocol. A Pause held before this version is installed is not kept by the install that brings it.

**A Bash command that names a private file in a shape Claude Code does not check is refused.** Claude Code's own rules stop `cat .env`, but a command that also holds `$?`, `${…}`, `$(…)`, a backtick, `bash -c`, `eval`, a brace group or a loop was run as written, so `cat .env; echo rc=$?` printed the file. bot-hq's Bash hook now refuses such a command when one of its words names a private file (the same list as below, the home-folder and bot-hq data-folder places included), for classic Claude participants (editing and review) and planner tasks on Claude Code. The refusal says the command names a private file in a form bot-hq cannot check, that a plainly written command is checked in the normal way, and to ask the user if the task needs the file. A plainly written command such as `cp .env.example .env`, `rm .env` or `test -f .env` is unchanged; `rm .env; echo rc=$?` is refused for its shape only. The reading commands Claude Code's own rules were measured to let through (December 16, Claude Code 2.1.347, bypass mode; measured again when that version changes) are refused with a private file in any form: `grep`, `egrep`, `fgrep` and `rg` (a file, not their pattern), `dd if=`, `tar`, `source` and `.`, `xxd`, `less`, and the target of `ln -s`. That wrongly refuses `grep -q KEY .env`, `rg -q KEY .env`, `source .env && npm run dev`, `ln -s ../.env .env` and any `tar` naming `.env`; the worker is told to ask you. This is a check on the command's text, not a file-access boundary. Not stopped: a recursive search over a folder (`rg` with a glob such as `-g .env`, or with no path, included), a name built at run time, a glob, a path an interpreter builds, and a reader not on the list; `cut`, `nl`, `od`, `strings`, `diff` and `cmp` were refused by Claude Code itself. A Codex participant's shell reads a private file with a plain `cat`, as before this boundary, until the OS sandbox.

**Git hooks that cannot read bot-hq's records now refuse unless the running app answers.** bot-hq keeps a small probe file in its data folder, written at launch before any hook is installed. A commit hook that reads it back exactly checks as before. A commit hook that cannot read it (a sandbox denies it, or it is missing or changed) does not read the database or the policy files: it asks the running app for the session's open blocking findings and its policy, with its participant's own ticket and a fresh nonce, and acts only on an answer the app has signed for that exact request. No session, no ticket, no app, no answer within 2 seconds, or an answer that is not signed for the request refuses the commit. A push from such a place goes the same way: the app's signed answers on findings and policy first, the force-push rule, then the session's push gate. Under `ask` the app parks the usual Approve/Reject card and the hook waits up to 30 minutes for its signed decision. A hook whose participant is replaced before its card is written writes none and replaces no other card; a card already written is withdrawn as soon as the hook stops waiting or its participant is replaced. The card carries no command, so a late Approve never runs a push on its own. Such a hook redeems no re-run approval; the app's own re-run of an approved push runs where its hook reads the records. An app that has no signing key parks no card. Any failure on that way refuses the push and says so; it never falls back to reading the database. A person's commit with the app closed is unchanged while the probe is readable. Hooks can still be skipped by whoever runs `git` (`--no-verify`): they check cooperative work, they are not a boundary.

**A policy key for Claude Code's sandbox, off by default.** A policy file may say `sandbox: on`. A general or project policy can turn it on, and a tier below cannot turn it back off. Any value other than `on` or `off` fails the policy's parse, as `push_gate` does. The Policy page shows it read-only. With it on, each Claude Code participant of the session runs its shell commands in Claude Code's sandbox (Codex participants are not affected). Its settings turn the sandbox on, refuse to start without it, and never retry a command outside it. Commands may bind to the local machine's network and write the Cargo and npm caches. They may not write the repository's hooks (wherever `core.hooksPath` puts them), its git config, a worktree's `.git` file, the project's Claude Code settings or `.mcp.json`, or bot-hq's data folder outside the participant's own working folder. They may not read the private files bot-hq already keeps from the file tools, and the private variables are denied to them. The file tools, which Claude Code runs outside the sandbox, are kept off the same places and off the account's own Claude Code settings. A sandbox a role or model row brings keeps only what narrows it; the rest is left out and logged. The participant is not started, and the session gets a notice saying why, on Windows, without a working folder, when git cannot say where a checkout's hooks and config are, when the managed, account or project Claude Code settings say anything that would widen the sandbox (`excludedCommands`, `allowRead`, `allowWrite`, …) or cannot be read, or when a place it must protect cannot be looked at. When a session's policy cannot be read at all (a file fails its parse), a Claude Code participant is started only if every policy file involved plainly does not say `sandbox: on`. If one says `on`, holds another value, or is not valid YAML, the participant is not started and the session gets a notice naming the file. A project that never turned the sandbox on keeps starting as before with an unrelated broken key. A session's own policy snapshot that exists but cannot be read or is not valid YAML also stops the participant, even where the rest of the policy reads normally: it may be the only place the sandbox was turned on.

**Planner tasks on Claude Code follow a project's `sandbox: on` too.** The project's policy is read where its Context Library folder is registered, as for its sessions. A task's start writes the sandbox into its settings before Claude Code makes the task's worktree, for the worktree's own paths, and every wake writes it again for the place the session wakes in. A start is refused (`sandbox_refused`, with the reason) off macOS, where the first worktree's protections cannot be verified; when the user's local Claude Code settings, the account's, the native clone's, or the settings files the task's base commit carries would widen the sandbox or cannot be read; and when the policy cannot be read and may say `on`. A wake is refused when Claude Code's list does not show the session in the task's own worktree, or that worktree is gone or reached through a link. Measured on macOS: the native clone's commit hooks work inside the sandbox (a clean commit passes; a forbidden word in a message or an added line is refused), and if the sandbox ever left them unable to read the policy they would refuse every commit. Not changed: the native clone's commit hooks still read the project's policy from the default library folder, so a project whose Context Library folder is registered elsewhere is not screened by them.

What the sandbox does not cover, for sessions and tasks alike: hooks, MCP servers, `WebFetch` and the file tools run outside it (the file tools are kept off the protected places by their own rules); the network is not limited; the Keychain and the SSH agent are not measured; nothing was measured on Linux, in a permission mode other than bypass, or for a background launch; `/tmp` cannot be written inside it.

**A command that writes several assignments in one quoted string keeps all of them in its record.** A `printf 'A_PASSWORD=…\nB_TOKEN=…\nMAX_TOKENS=…'` stored before this change held only the first key and its marker: the value was read past each written `\n` to the closing quote, so the other keys, their values and everything after the string were lost from the stored command (nothing private was kept). Inside a quoted string a value now ends at a written `\n`, `\r` or `\t` that the next `NAME=` or `Name:` follows, and each following key is read on its own; any other written escape stays part of the value.

**Participants can no longer read credential files or inherit credential variables through Claude Code's own tools.** From each participant's next spawn, a classic Claude Code participant (editing or review) and a planner task on Claude Code have their file tools, and the shell commands Claude Code can analyse, refuse environment files (`.env`, `.env.local`, `.env.production` and the like; `.env.example`, `.sample`, `.template` stay readable), key files (`*.pem`, `*.key`, `id_rsa` and the like), the credential folders and files of the home folder (`~/.ssh` — its public keys too — `~/.aws`, `~/.azure`, `~/.config/gcloud`, `~/.kube`, the Docker config, `~/.npmrc`, `~/.netrc`, `~/.git-credentials`, `~/.config/gh`, `~/.pgpass`, `~/.my.cnf`), the Claude and Codex sign-in files and bot-hq's own databases; the refusal reads "File is in a directory that is denied by your permission settings." Variables whose names read as credentials (a password, secret or token name, a qualified key such as `API_KEY`, a name ending in `_KEY` or `_DSN`, `DATABASE_URL`) or whose value is a URL with a password are not passed to classic participants, and a session-start step removes them again before each Bash command of a Claude Code participant, so one set in `.zshenv` is gone too; a Codex participant's commands keep Codex's own filter of such names on. What `action_gate` prints back is cleaned of the private values the run was given and of those in the repository's root `.env` files, taken before and after the run. Every participant is told once what is withheld, and to ask the user when a task needs it. The one-shot check of a model row's settings now runs with no tools and without those variables. Not stopped (until the OS boundary of the next stage): a shell command Claude Code cannot analyse — measured: one that holds a special parameter such as `$?`, a `${…}`, `$(…)` or backtick expansion, `bash -c`, `eval`, a brace group or a loop, so `cat .env; echo rc=$?` reads the file; a script or interpreter that opens such a file itself, `grep -r` over a folder, hooks and MCP servers; a Codex participant's file access; the Codex worker and review on call.

**A Pause now holds: while a session is paused, none of its participants starts a turn or makes a model call, whatever started the turn.** Before, a Claude Code participant could start a turn by itself while paused — when a background command it ran ended, when a `Monitor` source ended, when a `CronCreate` job or a `ScheduleWakeup` fired — and run it to the end. Each such turn is now refused before its first model call by a prompt hook bot-hq gives every participant, and what it carried is kept and handed to the participant with its first turn after Resume. A participant whose hook is not in force is stopped at the process instead. A Pause that lands while such a turn runs stops it (and ends the participant's runtime if it does not stop), and the turn's end notice says whether it was stopped, finished by itself, or its process ended. What a paused session's agents had asked for and had not yet done is refused, again at the moment it would be written: cards, gated commands, close cards, documents, halts, findings, feedback, Context Library saves and withdrawals ("This session was paused while this was being done…"); your own answers and approvals are not affected. The window and a controller's readings say how a Pause stands — at rest, a turn still stopping, a stop still settling, or a stopped runtime not seen to exit — and any model usage reported while paused is recorded and journaled as `paused_usage`, which wakes a controller's default watch. A Codex participant's turn that bot-hq did not start is interrupted by its own id. A project's Pause in the planner that could not confirm a session because bot-hq's own start or wake of it was still under way now finishes that stop once it settles, while the same Pause stands. A self-started turn that opened before the Pause and was cut by the Pause's own interrupt, with nothing said between, gets the same end notice. A Pause is now also kept across a relaunch of the app (#199, the entry above).

**A Codex participant compacts its context before the backend refuses it.** Its compaction point was placed from the window Codex reports (964,500 tokens of a 1,050,000-token row), above the point where the backend refuses a model call (refusals came above 918,612), so Codex never compacted and a long session ran into the refusal; a resumed thread got no point of bot-hq's at all. bot-hq now treats 85 % of the row's window as the room a thread may fill and has Codex compact 33,000 tokens below it (859,500 for a 1,050,000-token row), on a new thread and on a resumed one alike, for every Codex row that sets a context window; the window the meter and the context rows read is that room, so the handoff rows come before the compaction. A turn the backend still refuses for a full context fails as before; it is not dealt again by itself. The handoff is put back after a compaction whichever of Codex's two signals it gives (`thread/compacted` or its replacement, a `contextCompaction` item), once per compaction. The compaction row says what happened to it: put back, or, when Codex refused to take it, held for the front of the participant's next dealt page (before, it said its post-compaction hook had not reported). The context rows no longer say claude-code compacts a Codex participant's context.

**A credential written as an assignment is redacted too, not only one with a recognizable shape.** A worker printed a developer's credentials in its tool output as plain `NAME_PASSWORD=value` lines; they carried no vendor prefix, so bot-hq stored them as written. Now a value assigned to a credential-named key — in a shell or environment line, YAML, INI or TOML, JSON (also printed inside text, or quoted inside a string), a long command-line flag, an `Authorization` or `X-…-Key` header, or a URL's `user:password@` — is replaced by `[redacted: assigned secret]`, and only the value: the record still says which key it was. Keys that describe a secret rather than hold it (`password_min_length`, `max_tokens`), references such as `${NAME}` or `$(…)`, masks and unquoted `true`/`null` keep their value. This applies wherever bot-hq already redacted: channel rows, tool calls and results, session documents, findings, feedback, the tray and halt banner, Context Library writes, the violations log, relayed messages, and the planner's reports, messages and review deliveries. Three doors are new: the output a command run through `action_gate` returns to the agent (it was raw when the command ran without approval); a follow-up a controller or a review sends to a planner task, stored and handed over redacted (also one queued before this build); and a message relayed between sessions. What you type stays as written, a follow-up you write to a task included, and so does a gated command's text. The Context Library push, the publish refusal and the restart check still refuse only on a recognizable shape, so prose about passwords never blocks them. Rows stored before this build are not changed. Not found: a password in plain prose, a short flag such as `-p…`, and cookies.

**The macOS test job has 75 minutes.** It took 47 min 53 s of its 50-minute limit on main's last run; the Ubuntu and Windows jobs keep 40.

**On Linux, a restart no longer fails its build because the new copy is briefly busy.** The restart tool runs the build it has just copied to ask what it is. On Linux that could be refused with "Text file busy" for a moment, while another program bot-hq had just started still held the copy open, and the restart then failed. That refusal is now tried again for up to 2 seconds; every other refusal still fails the build as before.

**A controller can ask for a review of a project's committed work (review on call, macOS).** `app_control` `native` `review_start {project, request_id, target, model_id, effort?, prior_review_id?, deadline_secs?, wait_ms?}` has a reviewer on a saved Codex row read a range of commits, what a task's run committed on its branch since it branched, or one file whole. bot-hq pins the target to commits once, copies them out of the project's native clone into a read-only folder of the review's own (the head tree, the base versions of the changed files, the patch and a manifest; regular files only, every path checked, the whole bounded before anything is sent), and sends one turn on the worker home's daemon in the worker's posture, with an output schema. The answer is checked by bot-hq itself: each finding (priority P0–P3, title, impact, evidence, path, side, lines) must name a file and lines of that copy, or the whole answer is kept raw as `invalid_output`; a finding outside the change is kept, marked `anchored: false`; a copy the reviewer changed ends the review `snapshot_altered`. Only the project's own native clone is read (reached through real folders, its own `.git`, no borrowed or linked object store), with every git setting from bot-hq's environment and the user's configuration left out; the pins carry the trees and the exact patch's digest, and the copy must match them. Nothing of a review is judged, archived or removed until its thread is at rest: every command it started is ended and none is listed; until then the review stays `stopping` and says `stop_unconfirmed` after a minute. `review_read` shows a review, its pins and its findings a bounded page at a time (`offset`, `raw_offset`), `review_deliver {project, review, task, run}` queues a completed review's findings as a follow-up for that task's live run, once (the claim and the follow-up are one change), and `prior_review_id` has a later review say of each earlier finding whether it is fixed. Each review's end is journaled as `native_review_done` for a watching controller, once, whatever answer was lost; a review that was running when bot-hq stopped is watched again when it comes up, and one whose call was dropped or failed after it was accepted is settled at once. A turn still at work at the deadline is stopped and the review ends `timed_out`, even if an answer comes after the stop (kept to read, never delivered). The same `request_id` again answers the review it made and sends nothing. A review carries no merge or publication authority. The planner's database goes to schema 11 (`reviews`, `review_outbox`): a build before this one refuses the upgraded file, and installing it goes through the restart tool's second protocol.

**A native task's own commits are screened by the project's policy.** Each project's native clone now carries commit hooks of its own (`commit-msg`, `pre-commit`, `pre-merge-commit`), shared by every worktree a task works in: a commit whose message or added lines carry one of the project's forbidden words, or that edits a committed migration, is refused, as a Codex worker's `task_commit` already was. The checks fail closed — an error, a policy that cannot be read or an older bot-hq refuses the commit rather than letting it through. bot-hq writes them when a project is enabled, before every start, wake and resume, and for every project when the app comes up; it never writes over a hook it did not write, nor into a hooks folder outside the clone.

**A restart can install a build that changes a database schema (macOS, Linux).** `app_control restart` now accepts a reviewed commit that adds classic migrations or raises the planner schema, where it refused one before; any other change under `migrations/` is still refused. It takes effect at the install after the build that carries it, since the restart runs from the build being replaced. With bot-hq stopped, the restart keeps a checked copy of both databases in its record, rehearses the added migrations on a copy confined to that file, and only then installs the new build; a failed rehearsal keeps the running build on untouched databases. The new build counts as started only at the schemas it declared (`schemas-unexpected` otherwise, left running for you to look at). If it fails after changing a database, the running build is not started on the changed files: the record says how far the new build got, and `restart_status` and the recovery command give the one command that puts both databases back from the copies (`restart-recover <attempt> <hash> restore-copies`), which discards every change made since the copies and keeps the files it replaces in the record. Nothing is restored without that command. Every bot-hq from this build on holds `.local/instance.lock` while it runs and will not start during a restore or a schema change; builds older than this one do not, so close every bot-hq sharing the data home before you restore. Restart records that hold such a decision are never removed automatically.

**A Codex worker's turn ends reach the control journal, a dead daemon is noticed, and bot-hq can commit its work.** A Codex worker's turn end that lands while bot-hq has no connection to its daemon, or while bot-hq is not running, is counted at the next look from the thread's saved history; a thread the daemon unloaded is proven at rest by resuming it in its own worktree. A controller's `native_turn_end` for a Codex run is now kept until the control journal has it: each counted turn end is written down with its count, said, and asked of the journal again at every look until the journal answers that it holds the event, and a per-run receipt makes sure it is journaled once whatever answer was lost (waking a watching controller from the journal is a separate step, as for any event). When a worker's daemon dies while its run is not at rest, the next look counts the turn it ran as interrupted (settled later from the saved history), records what the dead daemon may have left still running (each process by pid and command line), and tells a controller watching `native_run_lost` once per loss; `task_read` shows `codex.daemon_lost`. Nothing is sent to a lost run, Stop starts nothing and removal is refused; Deliver now continues it only when a census made then finds none of what the dead daemon left in its session or the run's worktree (`daemon_survivors` names each process found, and bot-hq ends none of them), then starts the daemon, resumes the run's own thread and delivers the message. A watcher, a Stop or a release no longer starts a daemon that is not serving. A controller can commit a Codex run's worktree with `app_control` `native` `task_commit {project, task, run, message}`: on the run's branch, as the user's checkout would commit (the user's name and email), only while the run is at rest, with no hooks and none of git's configured programs, the project's commit rules checked on the message and every added line and its immutable files on every change; a refusal leaves the branch and the index as they were, and `task_read` shows the newest commit (`codex.last_commit`), with the command that sets the index when only that is left to do. `task_read` also shows the newest context reading of the run's counted turns (`codex.context`: the window the daemon reports, the last call's input, the total, and whether it is of the newest turn). The planner's database goes to schema 10 (`codex_turn_outbox`, `codex_run_losses`, `codex_commits`, the loss and context columns): a build before this one refuses the upgraded file, and installing it goes through the restart tool's second protocol.

**A native task can run as a Codex worker (pilot, macOS).** A saved model row whose runtime is Codex now starts a task too, from a controller's `task_start` with `model_id` (the planner's Start names no saved row). The row names the worker's Codex home as its config folder (a row without one is refused, `model_codex_home`). The task then runs in Codex's own app-server daemon of that home, which bot-hq starts when it is not serving and never stops, restarts or updates, over the daemon's private socket (never TCP). Before every brief or message leaves, bot-hq checks from the start, on a connection of its own: the home (canonical, signed in, no hook file, never `~/.codex` or `~/.codex-bot-hq`), the daemon pinned at Codex CLI 0.172.0 with its updater removed, the posture in the home's own `config.toml` (the `bhq-worker` permission profile with workspace writes only, approvals never asked, no web search, no project docs, no login shell, no agents or memories, the core environment, thirty features off, no MCP server) and the same daemon throughout; bot-hq never writes that file. The model must be one the daemon lists (`model_not_listed`), and an effort one it lists for that model (`effort_not_offered`): Codex's words, such as `ultra`, not Claude's. A start whose controller loses its grant while the daemon is asked sends nothing (`no_longer_asked`). The worker works in a worktree of its own under bot-hq's native folder, on the branch `bhq/<run>` from the checkout's base, and cannot commit by itself: what it leaves is `REPORT.md` and its changed files, the report read and kept like a Claude task's (bot-hq commits the files on request, below). Its turn ends are counted once each and reach a watching controller as `native_turn_end`; follow-ups wait for the run to be proven at rest; Stop interrupts the turn and ends every command the daemon lists, and says `unknown` rather than stopped when it cannot see them all end (after the daemon restarted, for one); removal keeps the branch, removes the worktree only when nothing but the kept report is in it, and archives the thread. The task's page and `task_read` show the runtime and the thread; a Codex run has no terminal. The planner's database goes to schema 9 (`runs.runtime`, `codex_runs`, `codex_turns`): a build before this one refuses the upgraded file. Elsewhere than macOS a Codex row is still refused (`model_codex`).

**A controller can wait on a condition bot-hq checks itself.** `app_control` `watch` takes a `condition` in place of `sessions`/`kinds`: a CI run finishing (`ci_run`), a Git ref moving (`git_ref`), a path appearing, disappearing or changing (`path`), a process ending (`process`) or a time coming (`time`), with a `deadline` at most 48 hours ahead and `every_secs` between checks (60 by default). bot-hq checks it on its own schedule — nothing the controller passes runs as a command — and ends the watch with one event only its controller sees: `condition_met` with what happened (a CI run's conclusion and each job's), `condition_expired` when the deadline passes first (a check still running at the deadline, or answering after it, counts as passed), or `condition_failed` after three failed checks in a row. The event wakes the controller like any watch, and the `ack` that covers it removes the watch. A controller whose session is not running is started for it, as at boot, at most once a minute per session; what owed the start is checked again once the start holds the session's locks, so an `unwatch` or `ack` meanwhile starts nothing. A refused registration's details (a path, a ref, an error) are shown in the audit to its controller only. Condition and event watches count together toward the eight a controller may hold.

**A halt only one watch can release.** `halt` and `mark_awaiting_user` take `hold_for`, the request id of one of the caller's waking watches: while that halt stands, only that watch's wake, the halt's countdown or the user releases it, and another watch's event waits and wakes the controller after. The hold ends with a newer halt, the watch's removal or its `wake: false`. A watch that has woken the controller and is not yet acknowledged cannot hold a halt, and `hold_for` cannot be combined with `restart_id`.

**One read of what changed.** `app_control` `{"action":"since","session_id":…}` answers in at most 4096 bytes what changed in a session since a mark — `since_id`, `since_at`, the caller's own watch cursor for that session, or otherwise its last 100 journal events: event counts by kind, the activity and the halt (with what holds it), pending decisions, the newest messages, changed documents, findings, the phase and its votes, and `next_since_id` for the next read. For `native:<project>` it reads the tasks those events name: status, run, sight, what the task last said, its report and waiting messages. Nothing moves: it is a read.

**A native task's message goes once the API answers again.** When an API error that passes (`server_error`, `overloaded`, `rate_limit`) ends a task's turn and a message waits, bot-hq now checks whether the API answers again, 1, 2, 4, 8, 15, 30 and 45 minutes after the error (seven checks at most for a failure). Each check is one short request of the task's own account and model, about $0.0075 on Opus, so at most about seven times that for a failed turn; it writes nothing to the session. When the API answers, bot-hq stops the session and wakes it with its message only if the turn before the error ended at rest and the session's record shows that the failed turn used no tool, checked again right before it acts. Otherwise nothing is stopped: the task's wait and `task_read` (`last_turn_failed.api_checks`) say that the API answers and why bot-hq did not act, Deliver now delivers, and a controller watching the new event kind `native_api_answers` is told once. A counted turn end names when the first check is made.

**A retired task session is settled on a schedule, and Deliver now gets through.** When a stop bot-hq sends to settle a session Claude Code's service retired does not settle it, bot-hq now tries again 1, 2, 4, 8, 15 and 30 minutes later, seven tries at most, and the task's wait says when the next try is; Deliver now tries at once. A settle stop whose outcome is not known is never sent again: bot-hq looks for what became of it on a schedule and settles it when Claude Code's list shows the session stopped or its service down. Deliver now no longer stays refused behind such a stop: it gives it up and settles the session at once (not while an opening or a wake of the session is unsettled), and its confirmation always says, in one sentence, that it gives such a stop up and that the stop, if it still arrives, stops the session again.

**The planner opens without waiting on `claude`.** At start, the starts the last run of the app left unsettled are now settled beside the open planner, from one read of each account's session list, instead of one `claude agents` call after another before the planner answered (each could take 20 seconds when `claude` hung). When the app closes, the planner's `claude` reads in flight are ended at once instead of running on after the app; a start, wake, stop or removal under way still runs to its end, and the next start of the app settles it.

**An unfinished `prod_read` block is said at the start.** When a session starts for a project whose `prod_read:` block still holds `<…>` placeholders, its channel gets one notice naming the policy file's absolute path, the block's lines and the fields left to fill, and saying who fills them: the user at this Mac, or an agent proposing the values with `prod_read_configure`. A project without a block, or with a filled one, gets no notice. The Context Library's editor shows the same in one line above a project's `policy.yaml`.

**A `prod_read` card runs only against the block it was parked under.** Each card now carries a fingerprint of the project's `prod_read:` block (target, login and password source). If the block changed between the card and your Approve, the query is not sent and no password is read; the row says so and the agent re-issues the query. Cards parked before this build refuse the same way. A `prod_read` card is also marked as one from the moment it exists, never a moment later.

**An agent can propose a `prod_read` block, and one Approve writes it.** The new `prod_read_configure` tool takes the block's values — database, login, where the password is read from, host, port, sslmode, timeout, psql — never the password itself. bot-hq checks them first: no placeholder left, the password file or env file is an absolute path you can read that is not inside the Context Library or a git worktree of the project, and the named variable is present in the env file (its value is never read into anything). It then parks one card showing the whole block, its diff against the current one, and that every query runs in one read-only transaction, with a dedicated read-only role the stronger boundary. Approve writes the block into the project's `policy.yaml` (versioned in the library, every other line kept) and moves the project's open sessions that used the old block to the new one; the reply names the lines and any session left with its own block. A card whose file changed after it was parked writes nothing, and a `prod_read` card parked under the old block refuses. A `database` written as a connection string (which could carry a password or point psql elsewhere) is refused here and by `prod_read` itself, a `policy.yaml` that already holds a password, token or `user:password@` address is refused until you remove it by hand (bot-hq would otherwise version it in the library's history), the card never shows the old block's raw lines (only the values bot-hq reads), and a block that names its own `psql` says on every SQL card which program receives the password. Saves from the policy forms, the controller and a session's start now take turns with this write, so overlapping saves no longer undo each other.

**A refused `prod_read` says where, who and what next.** When a project has no `prod_read:` block, or its block still holds `<…>` placeholders, the refusal now names the policy file's absolute path, the block's lines and the fields left to fill, says that you — the person at this Mac, not a teammate — fill them, and points to `prod_read_configure` for a one-card proposal. When the block that applies is the session's own (its policy taken at start, which differs from the project's now), the refusal points to that file or a new session instead, since a project card would not change it; when a project inherits the general policy's unfinished block, it says a project card takes a whole block. The tool's description and the agents' production-data rules now say the read-only transaction is the guard, so the login need not be a dedicated read-only role (that role stays the stronger boundary and your choice); drafted blocks use `<database login>`.

**A worker's FOR YOU document reaches the controller.** A delegated controller can list, with `app_control` `{"action":"action_items"}`, the FOR YOU documents of every open session — newest first, 20 a page, each with its session, title, slug, time and first line — and read one with `document`. A watch that names the new event kind `user_action` wakes the controller when such a document is written, rewritten or edited by an agent, or saved by you; a watch that names no kinds is not woken by it.

**Machine and account state in one read.** A delegated controller can use
`app_control` with `{"action":"machine_state"}` to see the running build,
disk and load, account expiry and limit observations, open sessions and
their participants' last call sizes, native runs, waiting starts and holds,
and when the user last wrote in a classic session. Sources carry timestamps
and failures have explicit reasons. The read omits private conversation and
credential fields.

**Controller restarts on macOS and Linux.** A controller can preview or schedule installation of a reviewed commit from the local release checkout with `app_control restart`. The app builds while sessions continue working. At a quiet boundary it transfers startup and rollback to a detached supervisor. `restart_status` reports the observed outcome and recipient receipts. `restart_cancel` requests cancellation until the final stop barrier closes. A named recipient can associate its halt with `restart_id` to resume on completion. A launched build counts as started only when it reports, inside its startup window, that its planner and signaling server answer; one that stays up without serving is stopped, and the kept build is started in its place. The app retains the five newest settled restarts and preserves outstanding recovery, delivery and build artifacts.

**A stopped restart build gives back what it took.** When a restart's build is cancelled with `restart_cancel`, fails, or produces a build that is refused, its private checkout no longer stays registered as a Git worktree of your checkout, and its compiler cache is handed back for the next restart's build to reuse instead of being deleted. Both happen once the build's own processes are confirmed gone; a checkout whose creation or removal may still be under way is left in place for you to inspect.

**The recovery command gives the installation back when it refuses.** When `restart-recover` refuses (a build still running, an app already up, the wrong executable, databases it cannot confirm), it now releases the installation lock at once, so running it again right away is not told that another restart owns the installation.

**A restart is no longer held up by approvals that will never run.** The quiet wait before a restart counted every approved command that bot-hq had not started, including push approvals your Git hook carried out itself, approvals from before runs were tracked, and approvals in closed sessions. On a long-used data home that count never reached zero, so a restart could only give up. It now counts only what bot-hq will still run: a scheduled command whose window is open, reviewed automatic work, and an approval given in the last minute whose run is starting.

**Files you hide from agents stay hidden on Windows.** The controller's task tools compared a library path's text with the index, so on Windows (`tasks\b.md` against `tasks/b.md`) a file you had hidden from agents could be read through them. Paths are now compared part by part on every system. A library path that goes through a file (`tasks/a.md/more`) is refused on Windows as it already was on macOS and Linux, instead of reading as a missing file.

**A restart retires a legacy wrapper started through a link.** On Linux systems where `/bin` is a link to `/usr/bin` (Ubuntu since 20.04), a legacy `relaunch.sh` started as `/bin/bash …` runs as `/usr/bin/bash`, and the restart took it for an unknown process and refused to retire it. A first word that names the same program by another path is now recognised; the script, `--detached` and the process's identity are checked as before.

**A restart records its alarm outcome even while the app starts other programs.** A restart's milestone lock could stay held for a moment by a program the app was just starting, so an alarm's outcome (sent, failed, or not confirmed) could go unrecorded in `restart_status`. The lock is now released as soon as each milestone is written, and the watch logs the reason when one still cannot be.

**Tests run in full on every platform in CI.** The `test` workflow now runs every test binary when one fails (`--no-fail-fast`, also through `scripts/test-windows.ps1`), and runs the frontend tests and type check as separate steps whenever the frontend build succeeded, so a red run reports everything that fails. It can also be started by hand on any branch (`workflow_dispatch`), for example on a branch before it is installed.

**Release builds.** Set `CARGO_TARGET_DIR` to an isolated directory to build with `scripts/build-release.sh` while the app is running. The executable reports its compiled commit, profile and database schema versions with `bot-hq build-info --json`. `bot-hq export-bindings [output-file]` can write the generated bindings to a temporary file for comparison.

**Removed: the planner's own Driver.** The project Driver (one Codex conversation per project, in text and voice, beside a project's tasks) is gone, with its panel and voice in the window, its Codex request cards, its tools, instructions and daily notes, the hand-over of a task's turn end to it, and its five operations for a controller (`driver_status`, `driver_history`, `driver_say`, `driver_interrupt`, `driver_end`). The planner works from its window as before, and a classic session's controller works it through `app_control`'s action `native` with the task tools the Driver had (`tasks_list`, `task_read`, `task_report`, `task_write`, `task_mark`, `task_archive`, `task_restore`, `task_start`, `task_start_withdraw`, `task_follow_up`, `tasks_pause`, `tasks_resume`), whose answers are as before (two pause notes no longer mention the Driver's voice link or connection). A task's turn end is still counted, held back while the session's own work is in flight, and journaled as `native_turn_end` for a watching controller; the hook's question is now answered at once. That removal retained the planner's schema 7 and its unread `driver_turns` and `driver_requests` tables; nothing in a project's `driver/` library folder is touched. The menu bar's line no longer counts Driver conversations or requests. Where an entry below names the project's Driver, that part went with it.

**Removed: managed helper sub-agents.** The `delegate_tasks` and `helper_result` tools and the Roles tab's **Sub-agent development** capability are gone, with the helpers' own Claude and Codex startup. A role that held the capability keeps its other grants (the stored grant is no longer read, and is dropped when the role is next saved); batches already recorded stay in the database, unread, and a session's `helpers` document stays as it is. Native Agent/Workflow/Task delegation stays disabled for every newly started participant.

**A native task commits with the identity your own checkout of the project commits with.** The checkout bot-hq keeps for a project had no git identity of its own, so a task's commits carried your global `user.name` and `user.email`, whatever your own checkout of the project sets (a personal address, for a repository whose own checkout commits with another: two commits had to be re-authored before a public push on December 1). When a project is put on the planner and before every start, bot-hq now reads what git resolves in your checkout of the project for `user.name` and `user.email`, and for `author.*` and `committer.*` where you use them (its `.git/config` first, then your global configuration, a conditional include for the project's folder counted), and sets the same in its own checkout's `.git/config`. Nothing is written to your global git configuration or to your checkout. A task's worktree shares that configuration, so its commits carry it; so do the later commits of a task that was already running when a newer start mirrored a change. The start's answer says who git itself reports as the author at that moment (and as the committer, where that is another), and where it comes from: the repository's own identity, or your git configuration when your checkout sets none of its own. Where nothing sets one, it says that git made one up from the system account, or passes on git's refusal to commit. A signing key is not mirrored.

**A task's report outlives its worktree.** A task's `REPORT.md` is written, uncommitted, into the worktree of its run, and that worktree goes when the run's session is removed: the report went with it unless somebody had carried it into the library first. bot-hq now keeps the report's text with the run in its own data folder (`.local/native/runs/<run>/report-kept.json`: the text as a controller is shown it, so with anything of a credential's shape taken out, readable by you alone). It is kept when a turn of the run ends, when the task is marked done or dropped, right before a removal runs `claude rm`, and once for every run when the app comes up (in the background, the newest runs first). `task_report` and `task_read` read the worktree's file while it is there and the copy once the worktree or the file is gone, and say which: `source` is `worktree` or `kept`, and a copy carries `kept_at`, the time its text was read. A copy of the same text has the same `revision`, so pages begun on the file go on in the copy. A removal whose report could not be kept (the look failed, or the copy could not be written) removes nothing, says why (`report_not_kept`) and can be asked again; every removal's answer now says what became of the report. Limits: a report over 256 KiB, or one that is no text or stands behind a link, is not kept, as it is not read (the removal says so, and an earlier copy stays); what a session writes after the last keep is lost if its worktree is then taken away outside bot-hq; and reports of worktrees that were removed before this build are not brought back.

**A classic controller (the Driver role) can run the project planner of every project.** A participant whose role holds full application control (`control_bot_hq`) had no way into the planner: native tasks could be started and steered only from the window or by the project's own Driver. `app_control` has a new action, `native`, with what the window offers for any project: list the projects and a project's tasks, read a task and its run's report, make and revise a task, mark, archive and restore it, start it (with a model and an effort) or withdraw a start that waits, send its session a message, deliver now, stop, hold, release and remove, send a message again or drop it, pause and resume a project or all of them, set a project's limit and git rule, register an existing git checkout as a project and put it on the planner. Nothing of the role was changed; a session that is open gets the action when the app is restarted. The planner writes down what a controller does as a Driver's, never as yours, and does not tell it from the project's own Driver: which controller it was is in the application-control audit, beside the ids of what each change made. Not offered: a task's terminal, Claude Code's own trust prompt for a new checkout (yours to answer in the planner), the project Drivers' conversations. Nothing wakes a controller when a task's turn ends in the first build of this; see the next entry.

**A controller can use a task's terminal, and answer Claude Code's trust prompt for a new checkout.** Through `app_control`'s action `native`: `terminal_open`, `terminal_read`, `terminal_type` and `terminal_close` for a task's session (the same terminal the planner shows), and `setup_open`, `setup_read`, `setup_type` and `setup_close` for the terminal in which Claude Code asks whether a project's new checkout is trusted, so that a controller can bring a newly enabled project to its first task without you. What a controller types into a session's terminal reaches the session as if typed there: its record does not name the controller (the application-control audit does), which is why instructions belong in a message and the terminal is for a prompt's keys.

**A controller can read a project's own Driver and hand it words.** (Removed before release with the planner's own Driver, above.) `driver_status`, `driver_history`, `driver_interrupt` and `driver_end` through `app_control`'s action `native`, and `driver_say`: the controller's words reach the Driver as a message of bot-hq's own that names the controller, and are kept in the Driver's record as `automated`, never as yours. A request card of Codex's in a Driver's conversation is still yours to answer.

A terminal is read as its screen shows it, with a prompt's mark on the choice it is on (Claude Code's trust prompt starts with its mark on "No, exit": measured on 2.1.332).

**A controller's change in the planner can be retried safely.** A change through `app_control`'s action `native` may carry a `request_id`. Asked again under the same id (after a reply that was lost), it is not made again: the answer says that it is a repeat, how the first call ended and what it made. The same id with another request is refused.

**A controller can be woken when a native task's turn ends.** The planner's turn ends are now in the control-event journal as `native_turn_end`, under the session id `native:<project>`: the turn ends that are said (one that leaves nothing of the session's own in flight, one an API error ended, one counted from the session's own record, or a held one whose hold ran out). A controller's `watch` takes them when it names that kind, for one project (`sessions: ["native:<project>"]`) or all, and wakes it once for the first one it has not acknowledged, as for any event. Existing watches are not changed: the kind is never among a watch's defaults.

**A session Claude Code retired no longer stalls its task, or its project.** Claude Code's service retires a background session that sat at a prompt for about an hour, and a session sits at such a prompt after a turn that a network or API error ended. Its row in Claude Code's list then reads `blocked` with no process, which bot-hq showed as **Not known** and refused to touch: no Deliver now, no Stop, no terminal, no wake, and every later start of the project kept out of the checkout. Five tasks stalled that way between November 22 and 24, and each needed a command typed in a terminal. Now such a session reads **Retired**, and bot-hq settles it with Claude Code's own `claude stop` (which keeps the conversation and the worktree) whenever something needs it: a message that waits for it, your Deliver now or Stop, opening its terminal, or dropping its task. From there it is woken as any sleeping session is. When Claude Code's background service is not running at all (it exits by itself once no session runs), the stop reaches nobody; bot-hq then asks `claude daemon status`, and on its word that the service is down with no worker left wakes the session as it is. A retired session that has a worktree of its own on record no longer keeps other tasks out of the project's checkout. Not covered: a row that is unclear in any other shape stays not known, as before.

**A turn that ends while bot-hq is not running is no longer lost.** A task's session tells bot-hq that its turn ended through a hook, and a hook reaches nobody while the app is restarting. On November 24 a task finished its turn during a four-minute restart: it was never counted, and its Driver was never told. Claude Code writes every turn's end into the session's own record, after its hooks have run, so bot-hq now reads those rows at every look and holds each against a receipt it keeps for every turn end a hook reported; a row with no receipt is counted and told to the Driver like any turn end it was not told of. Nothing is counted twice by reading the record again or by another restart. The first start of this build also looks back from each live session's last counted turn end, so a turn that ended during the restart that installs it (or an earlier one) is found. Two limits: a turn's row written more than two minutes after its hook, and a hook whose message is not known to have arrived, can each be counted a second time; a turn end is found within seconds of the app's start, not at the instant. The native database moves to schema 7 (columns and one table added in place); a build of an earlier schema no longer opens it.

**A turn that an API error ended is shown, and told.** When a network or API error ends a session's turn, Claude Code runs no hook for it, and the session sits idle exactly as after a finished turn; bot-hq showed it as **Idle** and said nothing (one task sat that way for hours on November 24). bot-hq now reads the error from the session's own record: the task shows **Stopped by an API error** with the kind of error and what makes it go on, it is counted as a turn end, and the Driver is told and sees it in its task list and `task_read`. A message for such a session says why it waits. bot-hq does not stop the session for the message by itself, because nothing says whether a command the session started is still running; the message goes when Claude Code retires the idle session about an hour later (bot-hq then settles and wakes it), or at once with your **Deliver now**, which does stop it. **Stop** is not a delivery: it holds the task, and a message goes after you release the hold. For an error that passes by waiting (the server could not be reached, overload, a rate limit) bot-hq queues one message of its own that tells the session to continue: it stops nothing either, so it goes when Claude Code retires the session, about an hour on, or with your Deliver now; it is taken back if the session goes on by itself or you send it something yourself, and bot-hq stops after eight in a row.

**Pause a project's tasks, and resume them.** Before a change of network, **Pause** on a project's planner (or **Pause all** on the Projects screen, or asking a controller) stops every session of that project's tasks and keeps everything in it still: nothing is started, woken or sent anything until you resume. It asks first, because it interrupts turns and ends commands the sessions have running, an idle session's too; conversations and worktrees are kept. The answer names each task and says "every session seen stopped" only when bot-hq saw each one stopped: a session it could not tell of, a terminal that would not close, or something unsettled is said as not confirmed. **Resume** continues exactly the sessions that were interrupted while working or waiting for an answer, each with a message that says it comes from bot-hq itself; a session that was idle stays asleep, and a message you sent during the pause is what continues its session, with nothing added. What could not be continued at once (Claude Code's list unreadable while the network changes, for one) is kept and continued by itself once it can be told. Not part of a pause: classic sessions.

**The Driver is no longer told of every step of a session that waits for its own work.** (The Driver was removed before release, above. The hold stays, for a controller woken by turn ends.) A session that runs its tests in the background ends a turn each time one reports: twenty times in 46 minutes for one task on November 24, and the Driver answered each with nothing new. A turn end that leaves the session's own commands running is still counted, and a message you sent is still handed over at it, but the Driver is told of that run only when it ends a turn with nothing left running, when a turn of it fails, or ten minutes after the first such turn end, in one message. The cost: up to ten minutes before the Driver hears of such a session.

**The Driver calls a task by the number you see.** (Removed before release with the planner's own Driver, above.) bot-hq's own messages to a Driver named a task by its internal id ("task 31 (run 33)" for task 11), and the Driver repeated that to you. They now name the task by its number in the project and give the ids its tools take as ids. Its instructions also say now: a task's two numbers; that a sleeping, stopped or retired session goes on when it is sent a message, and one stopped by an API error is not stopped for a message; that a start with no room waits and a task marked done or dropped frees its place; and that work you have settled is started without waiting for a decision the work itself is meant to inform.

**The limit counts tasks in progress.** A task marked done or dropped holds no place while its session is idle, asleep or retired, whether or not its terminal is open; a task that is not finished with holds its place while its session lives. Marking a task done or dropped therefore makes room at once, and the waiting starts are looked at right away. bot-hq no longer stops a done task's idle session to make room (added November 23): it could not stop one whose terminal was open, or after a restart of the app, and the place stayed held. The cost is that idle sessions of finished tasks stay alive until Claude Code retires them, so more processes than the limit can exist; and a session you type into yourself counts while it works, so a project can be one over its limit by your own hand until that turn ends. A session that is alive in the checkout itself still keeps other tasks out of the checkout. Stops made for room before this change stay in each task's history.

**A dropped task does nothing more.** Dropping a task now tells its session to stop when it has one that runs or was retired (no hold is put on; its run, worktree and conversation are kept), and says what became of that beside the mark, in the planner and to the Driver. Nothing is sent to a dropped task's session: a message for it is kept and says why, also when its turn ends while it is being stopped, and goes if the task is agreed again.

**What a session is doing now, kept apart from what it did before.** The planner and the Driver no longer show an earlier look's word as what a task's session is doing now. When Claude Code's list of sessions cannot be read, or shows a session's row in a shape that says neither that it runs nor that it is stopped — as Claude Code 2.1.330 does for a background session whose idle worker it retired (`blocked`, with no process id and no status) — the session reads **Not known**, with exactly what is missing; when it was last seen alive, and how, is shown apart as history and never as a sign that it runs now. A message for such a session is kept and says why it waits: it goes at the session's next turn end if the session turns out to be alive, or with a wake that sends it once as soon as the list shows it stopped, still respecting a hold, an open terminal and the project's one-at-a-time starts. Meanwhile the planner offers no **Deliver now**, **Stop** or new terminal — bot-hq would refuse each on that evidence, and the page says so — and the Driver is shown the same and told never to suggest them. The task's terminal, which could not be opened in that state before either (the button was offered and then refused), now says where its button would be what keeps a new terminal back and that it is offered again as soon as the list shows the session alive or stopped; a terminal that is already open stays usable throughout, and once the session is seen again its terminal opens on the same session and conversation. bot-hq does not wake such a session by itself: nothing it can read proves that the session's process is gone for good. The native database moves to schema 5 (three columns on a run, added in place); a build of an earlier schema no longer opens it.

**Whether a session runs, kept apart from what may be done to it.** Stop, Deliver now, a new terminal and a removal reach a session through its short id, and bot-hq refuses them whenever that short id could reach another session: Claude Code's list has an entry it cannot read, another session's row has the same short id, the row's short id is not the one the run recorded, or (for a terminal) another session's name holds it. A session seen working, idle or waiting in that state is still shown as such, but the planner, the task's page and the Driver no longer offer, or suggest, what bot-hq would then refuse. They say what is in doubt, and that each remedy comes back once it is not. A session that is asleep keeps its Deliver now (a wake goes by the full session id), and a terminal that is already open stays usable. A message for such a session waits for its next turn end; one for a session at rest is held until the doubt goes, and then delivered as before. The native database moves to schema 6 (one more column on a run, added in place); a build of an earlier schema no longer opens it.

**Archive done tasks.** A done task can be archived from its row in the planner or from its page, so the planner's list keeps to the work that is open. Archived tasks are left out of the list by default; **Archived** beside **Tasks** lists them, each with when it was archived and by whom, **Restore**, and a link to its page and full history. Archiving is organization only: a session of the task goes on, its terminal stays open, its worktree stays where it is, and it still counts against how many tasks may run at once. Only a done task can be archived — bot-hq checks this itself, so an out-of-date page or a Driver request for a task that was reopened changes nothing — and archiving or restoring twice does nothing the second time and says so. Restoring gives back the same task with its file, sessions and history. Marking an archived task anything but done takes it out of the archive at the same moment, and its page says so. Each task's page keeps the archive history (archived, restored, or taken out by a status change; who; when). The project Driver has the same: `task_archive` and `task_restore` for its own project only, `tasks_list` with `archived: true` for the archive, and `task_read` showing an archived task with its history. When the Driver reads a task, the task's own brief and decisions now always keep their room: a long session preview (last words, questions) is shortened first, and says so, and a long archive history shows its newest lines with how many there are in all. Nothing is archived for you: existing done tasks stay in the list until you archive them. The native tasks database moves to schema 3 on first open (columns and a history table added; nothing rewritten); a build from before this change no longer opens it afterwards.

**A start waits for room.** Starting a task from the planner, or by a controller's `task_start`, when the project is at its limit or its checkout is taken no longer just refuses: the start waits, with no extra question. It is kept on disk as a start request (it survives restarts and downtime of any length), shows why it waits (naming the sessions that hold the project's places: an idle session holds its place until it ends or is stopped, and bot-hq stops one only as the next entry says), and is started by bot-hq itself once there is room, oldest first, after checking the task again; nothing is launched before that, and a start whose launch is not known is never tried again. A waiting start can be cancelled (the user or a controller any, a controller with `task_start_withdraw`); one already claimed is not undone. Earlier refused starts and agreed tasks are never started by themselves, and a held task's start does not wait. The task page lists each request and what came of it. The new table is integrated as one versioned migration after the archive work's schema 2 → 3 (contract in ARCHITECTURE.md).

**A done task's idle session makes room for a waiting start.** (Replaced before release by "The limit counts tasks in progress", above: nothing is stopped to make room any more.) When a project is at its limit, its first waiting start can now have one session stopped to make room, without anybody asking: a session whose task is marked done, that Claude Code's list shows idle with a process as the run's own background session beyond doubt, whose last turn end said nothing is in flight or scheduled (and nothing has happened to it since), with no hold, no open terminal or opening, nothing else unsettled and no message waiting, on its way or unconfirmed, and only when stopping it alone makes room. A project where nothing could be stopped waits exactly as before (the waiting start's brief is not even read for it). Everything is checked again just before the stop is written down (in the same statement that requires the request to be still waiting and first in line) and once more just before it is sent; a turn end, activity, a message, a hold or a view arriving before that last check leaves the session alone. One session per look, and none while an earlier such stop is not known. The stopped session keeps its run, worktree and conversation, and can be woken again; the waiting start is launched in the same step once a fresh look shows the room, and only once. A cancel before the stop is written down stops nothing; a cancel after it keeps the start from launching but does not undo the stop. Both task pages show the stop and what came of it — stopped, not attempted, could not be run, or not known (a session still seen running told apart from a stop that could not be confirmed, and the request then says only what is known of the stop) — including after a restart, when a stop that was about to be sent is shown as not known. A stop whose command answered but whose session was not yet seen without a process is settled by a later look that sees it so (recorded as "no process seen later", since that look cannot tell this stop from anything else that ended the session); one whose answer is not known waits for your "give it up", which keeps what the stop had come to. After a restart nothing is stopped until a session's next turn end says it is at rest. The Driver sees the newest three stops under a waiting request's `room_stops`. No database change: the record is the stop operation's own.

**Linked pull requests.** (Removed before release with the planner's own Driver, above.) The project Driver could read a specific PR from another repository when its exact GitHub pull request URL is authorized on a `linked-pr` line in the project’s user-owned `driver-boundaries.md`. The permission covers that one PR and grants no repository listing or write access.

**First project session.** **Set up checkout** opens Claude Code’s native trust prompt from the project page, even before its first task. If Claude Code needs workspace trust, the blocked task now shows **Trust checkout**. It opens Claude’s native prompt in the planner. **Retry task** closes setup and retries that same task with its saved launch options. A controller can request a Claude model and effort when starting native tasks (`task_start`).

**The Driver starts from what bot-hq actually read.** (Removed before release with the planner's own Driver, above.) Every Driver conversation now begins with one startup record that bot-hq reads itself, before the Driver's first reply: the project's handoff (`driver/handoff.md`, or the classic transfer guide `driver/classic-session-handoff.md` when the first is absent), the tasks that are blocked right now (a start waiting for checkout trust, a hold, a message never seen to arrive, a session asking you something) and what the Driver can and cannot do. Anything bot-hq could not read is labelled as not read, so the Driver cannot present it as read: a missing handoff, one you hid from agents, or one that failed to load. The record is bounded (at most 9 KB; a long handoff keeps its start and says it was cut), goes to the Codex thread (the voice is given no records and asks the Driver), and is read and given again after Codex compacts a long conversation. A turn the voice hands to the Driver now knows the project's handoff and blockers even though it carries none of bot-hq's other records.

**Voice is held to what actually ran.** (Removed before release with the planner's own Driver, above.) While voice is on, bot-hq tells the voice when a Driver turn failed or was interrupted (the voice hears what the Driver said, but nothing tells it the turn broke off), and when a change such as starting a task was refused or its outcome could not be confirmed, listing what each change in that turn came to: done, refused, not known, or (for a task that is already running) not started again. Work that was done stays done even when the turn failed or was interrupted afterwards, including the Driver's own file changes and commands. A change whose outcome bot-hq could not confirm may have happened (a task start Claude Code did not clearly report, a step cut off when you interrupt the Driver, a save that broke off in the middle of writing, or a new task whose file was saved but not recorded), so the voice is told not to call it failed and not to try it again, and the Driver's own tool answer now says the same instead of a plain error. Refusals made before anything was written, such as editing a task from an out-of-date read or a rewrite that would drop more than half of a file, still say plainly that nothing was written. When the voice says it read, checked, started or saved something and nothing in the conversation supports it, bot-hq adds a line beside that reply in the panel and tells the voice whether the work is still pending, not known yet, failed, or was never done, asking it to correct itself (or, if it was passing on a record, to say where the information came from). Facts it relays from the startup record (which the Driver holds), such as its handoff and the blocked tasks it lists, are not flagged. bot-hq cannot stop speech that is already playing, and it catches the plain ways of claiming work, not every wording.

**The voice no longer prompts the Driver with its own words.** (Removed before release with the planner's own Driver, above.) The voice was opened with bot-hq's project records given to it as if you had said them. So after a typed question and its spoken answer, it could hand one of those records back to the Driver as your request, and the Driver answered itself.

The voice now opens with bot-hq's fixed words alone. The project's records, files and earlier conversations stay with the Driver as untrusted reference data, and never reach the voice as your words or as instructions. The voice is told to hand over only what you say, exactly as you said it, and to ask the Driver about the project: it says that it is checking, then gives the Driver's answer. While voice is on, the Driver is also told, in bot-hq's own words, that what the voice hands over is the voice's account of what you said.

bot-hq now tells which Driver turns took your typed or spoken words. It goes by what Codex itself reports, never by what a message says. That you spoke is not taken as a request: a voice hand-over counts as yours only when it is, word for word, what you said last (case, punctuation and how a number is written aside), and your words count for one hand-over only. In any turn that took a hand-over that does not count as yours, whether the voice started that turn or added the hand-over to a running one, every change made through bot-hq's own tools is refused. The same holds while such a hand-over is not yet judged, for example while your words are still coming in. Refused means no task is started, marked, written, archived, restored or withdrawn, nothing is written to the library, and no follow-up or lookup is sent. An approval Codex asks for in such a turn is not shown to you either: bot-hq declines it, and its record says it was not put to you. Questions Codex asks you are still shown. The turn can still read and answer, and the panel says why. To make a change by voice, say it in one go and let the voice hand it over as you said it. The voice is told to hand over your words exactly, including your "yes" to its readback. Or type the change.

The startup record that the Driver's Codex thread is given is now marked as context, the way Codex marks its own untrusted context. Codex no longer counts it as your approval, including Codex's automatic approval reviewer. It stays reference data, not an instruction.

Limits:
- A typed request that Codex adds to such a turn while it runs is refused too, with words that say so. It works once that turn is over.
- A spoken request is refused, and you say it again or type it, when the voice hands it over in its own words, joins it with another, or hands it over after you said something else or while you are still talking. It is also refused when the voice service reports none of your words until after the hand-over, and when you say anything more before the Driver takes it in (for example while the Driver is busy). If you press Stop, nothing you said before it counts for a later hand-over.
- Speech the voice service reports as yours is taken as yours, an echo of the voice's own audio included.
- A spoken request that Codex could not take (for example while it compacts the conversation) does nothing, and your words count for a later hand-over. A request of yours that Codex has not taken in stops counting as soon as you say anything more, so the voice repeating it after your "No, don't" changes nothing, whichever order Codex reports it in; your own repeat does count. One order cannot be told apart: when Codex dropped your request (one of your hooks blocked it, or it failed to pass it on) and the voice repeats it by itself with nothing said in between, and Codex reports the repeat's message before the repeat itself. The repeat then counts for the moment until Codex reports it, normally before the Driver has started on it; from then on that turn changes nothing. In the same way, if you say a request again while the Driver is still working on it, the rest of that turn changes nothing; say it again or type it once the Driver is done.
- What Codex itself runs (its commands, its file edits, MCP tools you configured) follows your own Codex settings, which bot-hq leaves as they are. Whatever those settings allow without asking, Codex can run in any turn, including one the voice started by itself, and bot-hq cannot stop it. Codex's own approval reviewer counts every voice hand-over as yours. To have every such change put to you while you use voice, keep the Driver's Codex sandbox read-only, or its approvals asking with you as the reviewer.
- bot-hq's own messages to the Driver (a task's turn end, a lookup's report) still reach Codex as turn input, which Codex records as yours. Their words are fixed and ask for nothing, and what a session said travels as untrusted context.

Typed questions and requests in turns of their own, your own speech and the voice controls work as before.

(Removed before release with the planner's own Driver, above.) Quick research could search and read tracked local text files with line citations, including on projects without an external MCP configuration.

**Requested model and effort on a task's page.** Each session of a task shows the Claude model and effort its start requested, as that start saved them: the live session in its card, earlier ones under **Earlier sessions**. They are labelled as requested, and beside each stands what that session reported running on (see **what a run actually runs on**, under Added). A value the start left out reads "none requested"; a session started before selections were saved reads "not recorded", with nothing filled in.


The native task runner can use committed local `main` for a project with
unpublished work. Set `bothq.taskBase=local-main` in the registered
repository's local Git configuration. The runner fast-forwards its own
checkout, sets the launch worktree base to its current HEAD, and disables
origin pushes in the native clone. Other projects continue to start from
the remote default branch.

**No replanning while a task's session is not over.** A task can no longer go **Back to an idea** while it has a session that has not ended — whether that session is working, idle, asleep, not seen, or not yet seen to start. The task's page no longer offers the button then, and says why; bot-hq itself refuses the change too, so a page from before the start or a Driver request changes nothing. Agree, Done and Drop work as before, and the way back to an idea returns once the session is over. A task that was already put back to an idea while its session went on is not started a second time: mark it agreed, done or dropped to put it right, which leaves its session as it is.


**Quick research outside the planner.** (Removed before release with the planner's own Driver, above.) A project Driver can start a short lookup through a native Claude research worker. You can keep speaking or typing while it checks the configured read-only MCP sources. The result returns to the same conversation with its source references. Only work you agree to track goes on the planner. Ending the conversation cancels its running lookup.


**Spoken conversations with the project Driver.** (Removed before release with the planner's own Driver, above.) Opening an enabled project connects its Driver to voice on the same thread as text chat. The microphone and spoken replies start enabled. Mic, Mute Driver and Volume control input and playback independently. The panel shows live captions and keeps finished speech in the conversation. A project tool’s text response preserves exact identifiers for reference.

(Removed before release with the planner's own Driver, above.) The Driver could save an explicit decision in the project's `driver/decisions.md`. An entry includes the source turn’s date, the user’s words and the Driver’s interpretation. Corrections link to an earlier entry and preserve it.

**Project planner (native tasks), slice 1.** A **Projects** link in the top
bar opens a planner per project, over Claude Code's own background sessions:
bot-hq runs no agent of its own there. Enable a project and bot-hq keeps a
checkout of its own for it, so your checkout and its git hooks are not
touched. A task is a file in the project's Context Library
(`tasks/<number>-<name>.md`: a brief, decisions, a log) with a status you
give it (idea, agreed, in progress, done, dropped). **Start** launches one
Claude Code background session for an agreed task, with the task's brief and
your own local Claude Code settings for the project. The planner shows what
each session was last seen doing (working, idle, waiting for you, asleep,
gone, not known) and when, the end of what it last said, and what it asks. A
message to a running task is handed to its session at the end of the
session's turn, or by waking a session that sleeps, and is never sent a
second time on a guess: whether it arrived is read from Claude Code's own
record, and when that cannot be told, you decide. You can put a task on
hold, have a message delivered now (that stops the session first, and asks
before it does), send again or drop a message that was never seen to arrive,
stop a session, and remove one; work that was not pushed is thrown away only
on a second, explicit asking, under Claude Code's own words. A task's page
shows its session's own terminal (`claude attach`), its messages, its file,
and everything that was asked of it with its outcome. Every answer is shown
as it came; an outcome that is not known is said to be not known, and
nothing is repeated on a guess. What you ask of a session is asked of that
session, and of no later one. The classic sessions are unchanged: no
existing hook, policy or session behaviour changes, and the planner keeps a
database of its own, so an earlier build still starts on the same data. Not
on Windows yet.

**Project Driver, in text (native tasks, slice 2).** (Removed before release,
above; its task tools stay, as a controller's.) Beside a project's tasks
there is now a conversation with that project's Driver: one Codex
conversation, started under your own Codex login and settings by your first
message to it. bot-hq picks no model for it and changes nothing of your Codex
configuration. The Driver reads and writes the project's Context Library and
its task files, lists and reads the tasks, says what a task's status is (on
record as the Driver's word), starts a task that is agreed, sends a task's
session a message, reads the issues and pull requests of the project's
repository, and searches the web. It has no tool to stop or remove
a task, to deliver a message at once, or to put a task on hold: those stay
yours, and the file `driver-boundaries.md` is yours to write and its to read.
With every message bot-hq gives the Driver a short record of the project (its
tasks, its library's files, the Driver's own notes of earlier days, the last
turns), as data and never as instructions. What Codex asks you (to run a
command, to change files, a question) appears as a card in the panel, with
the change it reported, and is answered only by you, once the card is on
screen. Stopping a turn and ending the conversation ask first. A message is
saved before it is handed to Codex; what became of the hand-over is told only
as far as it is known, and a message whose answer was lost is asked about
again under the same id, never sent twice on a guess. When a task's session
ends a turn and the Driver is at rest, bot-hq tells the Driver, with what the
session last said and the task's brief: the session is kept from going idle
for at most 20 seconds, and a message the Driver sends it in that time
reaches it at once. A Driver that is busy is told of that turn end later
(below). A conversation ends with the app, or when you end it; the next one
is told of the last turns.

**A message for a task that has ended its turn (native tasks).** A message for
a session that had ended its turn and sat idle used to wait until you pressed
Deliver now. bot-hq now delivers it by itself when it can tell that the session
is at rest: Claude Code named nothing in flight and nothing scheduled at the
session's last turn end, bot-hq has done nothing to the session and seen it do
nothing since, and Claude Code's list shows it idle at that moment. It then
stops the session and wakes it with the message, as Deliver now does, and the
task's history shows that as bot-hq's own try for your message (or the
Driver's), with what it came to. bot-hq does not stop a session that it sees
working or waiting. Where it cannot tell, the message waits as before, the task
says why, and Deliver now sends it: after a restart of bot-hq, after a turn that
left background work or a schedule, with a Claude Code that does not name them,
and when the session was seen working after its turn's end, which a look in the
turn's last moments also is. What bot-hq does not see can be cut off or stopped
by such a delivery: a turn that begins in the instant before the stop, and a
turn that began and ended between two of its looks without a turn end reported
(interrupted, or failed). The project's Driver still cannot ask for Deliver now;
its messages go the same way as yours.

**The Driver sees the messages a task was sent (native tasks).** (The Driver
was removed before release, above; a controller's `task_read` shows them so.)
The Driver used
to be shown how many messages a task's session had, never what they said or who
sent them, and judged the session's report against the task's brief alone.
Reading a task now shows it the newest messages of the task's run, each with
who sent it as bot-hq recorded that, and where it stands, said as what is
known: a message that was claimed for delivery and never seen to arrive may
have reached the session, also after it was dropped or sent again. A message
that bot-hq records as yours is your word to that session for that run, and
part of what the Driver checks its report against. It is nothing more than
that, and a text that only claims to be yours proves nothing.

**Tasks side by side, a task's report, and turn ends that are kept (native
tasks).** Four changes to how a project's tasks and its Driver work together.
- **Every task starts in a worktree of its own.** Claude Code makes it when the
  session starts, under the name of the task's run. A session used to begin in
  the project's checkout and move only when it first wrote, so a second task
  could not start while the first was still reading: it now starts right behind
  it. A task's branch is named after its worktree, `worktree-<the run's name>`
  (for example `worktree-bhq-pilot-t2-r1-f46f`); a session can still make a
  branch of another name for a pull request.
- **The Driver reads a task's report itself.** (The Driver was removed before
  release, above; a controller reads the report so, through `task_report`.)
  A task that gathers information
  is briefed to write what it found to `REPORT.md` in the root of its worktree.
  The Driver reads that file for one task and one run, whole, in pages; nobody
  has to carry it into the library. (As first built, bot-hq kept no copy and
  a report went with its worktree when the session was removed; it keeps one
  now: "A task's report outlives its worktree", above.) A report over 256 KiB
  is not read, and the report of a task whose file you hid from agents is not
  shown.
- **A turn end is no longer lost on a Driver that was busy or away.** (Removed
  before release with the Driver, above: turn ends are still counted, and a
  controller hears of them through the control-event journal.) Each turn
  end of a task's session is counted when it happens. What the Driver was not
  told of at that moment, bot-hq tells it once it is at rest, in one message of
  its own that lists them by task and run, twelve at most. A turn end begins no
  conversation: with none, they wait, and the first turn of your next
  conversation is followed by that message. When it is not known whether a
  message reached the Driver, the turn ends it named are not told a second
  time by themselves. A turn end while bot-hq is not running is not counted.
- **How many tasks run at a time is yours to set,** per project, from 1 to 12,
  in the planner (it was three). Lowering it stops nothing: it is asked only
  when a task is started or a sleeping session woken.

The planner's own database moves to a new layout by itself when this build
first opens it; nothing in it is removed. A build from before this one cannot
open it afterwards: with such a build the planner says it is unavailable, and
the rest of bot-hq works.

**Keep bot-hq in the menu bar** — added on Nov 12 and removed before release
(2026-12): closing the window ends bot-hq, as it did before.

**Session meeting (voice), slice 1.** A
**Meeting** button on a session opens a dialog where you talk with a read-only
voice assistant about that session's work. It runs Codex's realtime voice
(WebRTC, your ChatGPT login through a Codex model row's home) with a Codex
researcher behind it that can only read this session's messages, documents,
your own recorded words, earlier meetings, the project's Context Library and the
repository. Credential files and pages hidden from agents are refused before
anything is opened. Starting a meeting holds the session's work by default: the
current turn finishes, then nothing new starts until you press **Resume work**
in the banner above the composer — closing the meeting keeps the hold. The
transcript is saved per session and shown again when you reopen the dialog.
Closing the meeting dialog, or leaving the session, now pauses the meeting
instead of ending it: the voice call stops, and reopening the dialog offers
**Resume meeting**, which continues the same meeting. **End meeting** really
ends it; so do closing the session, quitting the app, and 30 minutes paused.
Every meeting start or resume gives the voice the session's earlier
conversation from the saved transcript (your lines and its lines, nothing
else), and the dialog says how much it was given; the transcript is divided by
meeting. The dialog shows what the meeting hears: the microphone in use, its live
level, how much audio was sent and how many input turns the voice service
registered; the same figures (never any words) go to the bot-hq log, so a
microphone problem can be traced. Asked what it can do, the voice says plainly that it can talk,
draft wording and read this session (and the project's repository and Context Library when they
are attached), but cannot edit, save, run or post anything. **Stop talking** (or the `S` key
outside a text field) silences the voice at once: it is told you did not hear the rest, the
transcript marks where you stopped it, and it stays silent until it answers what you say or type
next. The voice service cannot be told to cancel a reply, so Stop silences rather than cancels,
and later meetings are told which replies you stopped. The voice still notices your spoken
interruptions on its own; the timing of both is logged as numbers, for tuning how quickly it
yields. **Typed questions now always reach the meeting's researcher**: on a real session the voice,
given typed questions with the microphone muted, said "checking" for 27 minutes without ever
looking anything up, then reported that nothing existed — so a typed question now goes straight to
the researcher, whose cited answer appears in the transcript and is read out by the voice. The
dialog shows "researching… N s" only while a lookup really runs; one that runs past two minutes is
ended — the voice is told first to say it could not check, its late result is not used, and the
transcript says so once the end is seen; a lookup that cannot be seen to end ends the meeting (the
transcript and the work hold are kept). While a lookup is being ended, a typed question waits. (Its late research items stay out of the
transcript; speech Codex already handed to the voice is not mechanically suppressed.) **A meeting now
prepares before it talks**: Start shows "Orienting… N s" while the researcher reads the session, its
project's Context Library and code — the sources it reads appear in the transcript — and writes a
briefing the voice is given on every connection, Resume included (a Resume does not prepare again).
The researcher answers briefly by default and explains in depth when asked (purpose, how it works, an
example, what went wrong, the decision), and looks in the Context Library and code for how things
work. Long Context Library and repository files are now readable and searchable to the end (a match far
along a very long line too). Preparation counts as complete only when it finished, wrote a briefing and
actually read the session and every attached source; otherwise the dialog names what is missing.
**Meeting notes**: say or type "save the meeting notes", or press **Prepare notes** — the researcher
drafts them from this meeting's transcript (decisions, ideas, open questions), the dialog shows the
draft editable with where it will go, and only your **Save to this session** writes it, exactly as
shown, as the session document `meeting-<n>-notes`. A save never buries someone else's later edit of
that document: it is refused until a fresh draft is made over it. A document name
that does not quite match is answered with the closest names. **The meeting can now dig past the
session**: ask about an issue or pull request and its researcher reads it on GitHub (the project
repository's own, through your `gh` login) with its comments, reviews, inline review comments, the
changes under review and CI checks — a long comment or review it summarised can be read whole, and a
diff read while the pull request moved is read again; ask why code is the way it is and it reads the git history; ask
about outside documentation and it searches the web and opens the page it relies on. Everything is
read-only; changes to credential files are never shown, even in a diff or a commit; local and
private network addresses are never opened; a partial list or comment thread is said to be partial;
every answer carries its link and when it was read. Web searches and pages are not written to the
bot-hq log. A search that is cut off part way now always closes its hidden window, and the next search
never reads the previous one's page; no search writes its query to the bot-hq log. **The meeting window
reads as one conversation**: You and Assistant, with each lookup folded into one Research card (how
many checks it made and how long it took) that opens to the researcher's exact answer and its checks —
no more separate "Found" and "Meeting" lines saying the same thing. A status line says what the voice is
doing — Hearing you (with seconds, so you can see when it is still taking your turn), Researching,
Speaking, Listening — with the microphone figures behind Details. The transcript stops jumping to the
bottom while you read back, a dropped voice connection says so, a typed question is kept if it could
not be sent, and a newer notes draft never overwrites the edits you are making. The voice is also told
to answer a question you are still waiting on instead of replying "I'm here", and to repeat its
backend's numbers and names exactly. **Live captions**: what the voice is saying appears above the
question box while it speaks, in large type (three sizes), the sentence being said in full contrast and
the earlier ones receding; the finished line stays a few seconds. A word is shown only once it is
complete and the caption is redacted as a whole, so a secret can never flash up partly; captions are
not saved — the transcript keeps the finished lines as before. **Open questions**: each lookup's card lists the questions it is answering — what
you typed, and what the voice handed to its researcher (the voice's wording of your question) — and a
strip shows every lookup still running, with its seconds and a **Cancel** that stops only that lookup.
A lookup that ends without an answer stays in the strip as **Not answered**, with **Ask again** (it puts
the question back in the box for you to send, never over a question you have not sent) and **Dismiss**. Questions the voice answers itself, without
a lookup, are not tracked. **Quick or Deep answers**: choose Deep and every question is investigated
thoroughly — more sources, cross-checked, a structured answer — with up to ten minutes each; the choice
lasts through a pause and shows again on Resume. The voice now thinks with you: it brainstorms, weighs options and gives its own view directly,
saying when something is its idea, and goes to its researcher for facts about the project; asked for
something it cannot do, it says so and what would make it possible. A paused meeting's research model is
shown fixed (End the meeting to choose another). Leaving and reopening a session while a meeting is still starting cannot stop
the new meeting: each Start owns its own run, and a newer Start waits until an
older one has fully stopped. Meeting state is kept in files under
`.local/meetings/`, not the database.

Deferred (owed, not cancelled): sending a confirmed decision to the work
session, the project CL recap, Discord reads and CI job logs, a Claude researcher, on-Mac speech, Windows/Linux audio, and the
`com.apple.security.device.audio-input` entitlement a signed, hardened dmg
needs before its microphone works.

A second connector is on its way in: OpenAI's Codex CLI beside claude-code,
chosen per saved model, so one session can run a Claude model and a GPT
model side by side. Migration 0102 applies on first launch.

Managed sub-agent development is in verification. (The helpers were removed
before release, above; native delegation stays disabled.) Roles now offers an opt-in
**Sub-agent development** capability: up to two read-only helpers, selected by
saved model/account, usable by either parent runtime. Claude-connector models
include configured gateways; Codex helpers are supported on Unix. Starts return
immediately; bounded status waits and stable request IDs prevent duplicate
launches after a lost reply. Helpers stop with their parent's turn and leave
recent evidence in one bounded document; retained findings and compact traces
remain readable by reviewers. Final findings survive long commentary and file
results. The parent still integrates and verifies the
work. Codex helpers require explicitly disabled MCP servers with empty inventories;
only built-in empty listing calls are allowed. Newly started Claude participants
no longer expose native Agent/Workflow/Task delegation, with or without the checkbox;
the checkbox grants managed helpers only. Existing processes adopt this at restart.

### Added

- A controller can start a native task on a saved Claude Code model row with
  `task_start {project, task, model_id, effort?}`. The run keeps its chosen
  config folder for startup, trust, session commands, terminal and transcript
  reads. If that folder disappears before checkout trust setup, the planner
  reports `account_folder_missing` before launching Claude. Task reads show
  the saved row and requested settings. The planner
  upgrades its database from schema 7 to 8 in one transaction. Older runs use
  the default account folder.

- **Native tasks: what a run actually runs on.** The watcher now writes down,
  from a session's own record, the model and effort of its newest reply that
  the API answered, with that reply's time (`runs.model_seen`, `effort_seen`,
  `model_seen_at`, which schema 8 reserved). It reads nothing extra: the
  reading rides the record's ordinary reading, and a run's reading only ever
  moves to a newer reply. Nothing of the conversation is kept: a model id and
  an effort word in their plain shapes, never one the credential redactor
  would change. `task_read` and `tasks_list` show it as `run.model.runs_on`
  (`model`, `effort`, `seen_at`) beside what the start asked for (a run
  begun before schema 8 holds no asked fields, whatever its start named),
  and `machine_state` shows the same `model` on each run it lists. In the
  planner, each task on the board shows "Requested: … · Reported: …" with
  the reply's time (the requested part only when the run holds one), and a
  task's page shows "Reported by its session" beside each session's
  "Requested at start". Nothing compares the two for you: an alias asked,
  such as `opus`, is not the API's id.

- Session Settings can change an agent's effort after its current turn while
  keeping the conversation. The Driver has the same control. Changes remain
  requested until confirmed; Claude requires per-message support reported by
  that process, and unverified gateways show an unavailable reason. Ultracode
  is a separate supported flag. A failed change restores the previous setting;
  if restoration cannot be confirmed, the affected runtime stops with a recap.
- Saved models have a heart in Settings → Models. Favorites appear first in
  model pickers; the settings list stays in name order while hearts are toggled.
  Favorites survive ordinary model edits and can also be set by a Driver.
- Application control gained `events`: a forward, cursor-paged read of a new
  durable control-event journal (migration 0112) that records, for every open
  session, non-tool message rows, decisions parked and resolved, halts declared
  and cleared, urgent gates, participant health, activity changes, phase votes,
  document/findings/roster changes and session closes. It is a pure read — no
  cursor moves, nothing is delivered — and says when events may be missing: a
  `journal_restart` row marks each start (every pending decision and standing
  halt not yet journaled is re-listed after it, identified by choice id or a
  per-declaration halt id so nothing is listed twice), a `journal_gap` row counts
  dropped broadcasts, both ride every page as `markers` whatever the filters,
  and `truncated` flags a cursor older than the 7-day / 50,000-row retention. The
  chatty kinds are journaled only while some session holds the
  application-control grant.
- Application control gained `watch`, `ack`, `unwatch` and `watches`
  (migration 0113): a controller subscribes to the journal — by default every
  other session without a controller, for the attention kinds (a decision
  parked, a halt declared, an urgent gate, a participant's health, a session
  closed) — and, with `wake`, the first unacknowledged matching event wakes it
  once: a system row names the watch and the event, its own halt is released
  (never a newer one) and its ring is dealt, provided it is idle, not paused,
  holds no pending gate and is still granted; a revoked grant drops the watch.
  Acknowledging is explicit and per watch (`ack`, forward only); a read never
  acknowledges. A watch never covers the controller's own session and a wake's
  own rows never arm a watch, so two controllers watching everything do not
  wake each other; naming each other's sessions for messages can still loop,
  rate-limited to one wake per watch per minute. The wake is handed to the
  ring as its own command, never as a user message: a paused ring drops it,
  a ring with a live turn, an open gate or a standing halt withholds it, and
  the ring's own acknowledgement is what counts as delivery, so a Pause, a
  newer halt, a new turn or a revocation that lands late always wins and a
  wake whose delivery was cut off is resumed, never repeated. A dormant
  controller whose pending event is an attention kind is respawned at boot
  like a temporary halt, once the journal has re-armed the watches from what
  it kept.
- Roles offers an opt-in **Cross-session messaging** capability: a participant
  that holds it can send attributed text into another open session with
  `send_session_message` and read the delivery receipts of its own messages with
  `session_message_status`. The target's participants read a host row that opens
  `Message from <slug> of <session> (relayed peer text, not a direction):` with
  the text quoted line by line under it — a peer's line, never a user
  instruction and never the controller's delegated direction, whatever the
  quoted lines say — queued behind the target's live turn, gates, Pause and
  declared halts; a dormant target reads it when started. A stable request id
  makes retries safe (a changed text under the same id is refused). To keep two
  sessions from feeding each other turns, a sender may relay to one target
  three times between two things its own user says in the sender's session
  (nothing the other session writes back reopens that), at most once a minute,
  and reaches a session that holds an application controller only after that
  session opted in (migration 0114; its user ticks it in Session Settings, its
  controller sets it with `app_control admin set_session_relay`). Every admitted
  call, accepted or refused, is audited beside the application-control actions.
  No role is granted it by default.
- The `webview_*` tools treat the bot-hq window as the shared surface it is.
  Every action now answers for itself — `done`, `refused` (with the reason:
  the window shows another route or session, the selector matched nothing or
  was invalid, another agent holds the lease) or `unknown` when the window did
  not answer in time (the action may still run) — instead of a blind
  `{ok: true}`; `expected_route` and `expected_session_id` refuse an action
  before it lands on a page the caller did not mean; a key press with a
  selector that matches nothing no longer lands on whatever has focus; and
  `webview_lease` / `webview_release` give one agent the exclusive right to
  mutate the window for up to a minute, bound to its current credential and
  rechecked at the moment each action would act, so a click queued past a
  takeover, past a runtime replacement or past the lease's deadline never
  lands. A disabled or readonly control is refused before it is touched, a
  successful `webview_type` reports the value the element actually holds, and
  a script that throws or answers without an outcome is reported as unknown
  rather than as success. The screenshot reply names the route and session the
  window showed just before the capture.

### Removed

- **The dashboard's "Your action items" panel.** A document an agent writes
  for you to act on still opens under its FOR YOU tab in the session, but it
  is no longer listed on the dashboard and has no Mark done / Undo. It is
  archived with its session like any other document, so the close card now
  names it among the custom documents not in the Context Library.
- **Settings: the Violations and Feedback tabs.** Enforcement events are still
  logged to `violations.jsonl` in the data directory, and agents still file
  harness feedback (`file_feedback`) and close it with a reason
  (`resolve_feedback`); neither has a page in the app any more, and a closed
  feedback row can no longer be reopened from the app.
- **The TL;DR button on a session document**, and the one-shot background
  summary it ran.
- **The Apply tab's coloured `git diff`.** The Apply tab shows the Apply
  documents only; read a session's changes in its commits or your own git
  client. bot-hq no longer watches session repositories for file changes. A
  plugin granted `compute_apply_diff` can still read a session's diff.
- **A session's Context subtab** (the session's project library tree and
  editor). The Context Library page is where its files are read and edited.
- **A session's Terminal subtab, and the agents' `terminal_exec` and
  `terminal_read`.** The session view is the workspace alone. A native task's
  terminal and the checkout's setup terminal are unchanged. Roles lose the
  **Run the terminal** capability: a role that held it keeps its other grants,
  and the stale grant is dropped the next time the role is saved. Migration
  0118 updates the stock HANDS and EYES instructions that taught the terminal;
  a role whose instructions you edited yourself is left as it is, so remove
  its terminal lines by hand if you want them gone.

### Fixed

- **The reminder before a compaction comes before it again.** Claude Code
  2.1.334 began to compact its current 1M models at about 367,000 tokens,
  while bot-hq still waited for 907,000 to warn an agent. For 25 days no agent
  was told to write its handoff document in time. bot-hq now sets that point
  itself, at Claude Code's own default, so the cost stays as it is and a
  resumed conversation keeps to it too. The warnings come at 307,000 and
  347,000 tokens and say how many of the 367,000 are used. A window that a
  model's own Claude CLI settings name still counts. Models of another
  provider and smaller windows are treated as before. If Claude Code moves the
  point again, the app log says so.
- **The context meter shows how close a compaction is.** It read 36 % of a
  million just before an agent's context was summarised. It now measures up to
  that point, and its tooltip gives the tokens used, the point and the window.
- **A Codex worker keeps working when the `codex` on your PATH is updated.**
  bot-hq asked the worker daemon's version, and started it, with the `codex`
  found on the app's PATH; once that CLI was newer than the worker's pinned
  0.172.0, every Codex worker message and every review on call was refused
  (`daemon_version`), although the worker home's daemon still ran the pinned
  package. bot-hq now runs the worker home's own pinned copy of the CLI (the
  `bin/codex` of the package the home selects, the program the daemon itself
  runs), so the `codex` on your PATH, which the classic Codex participants
  keep using, can be updated freely. Before each command bot-hq checks that
  copy: a regular file you own, that nobody else may write and you may run,
  under folders from the worker home down that nobody else may write, and on
  macOS with no access control list on any of them (one can let others write
  whatever the permissions say). A copy that fails a check is refused
  (`worker_cli`), with what to do, and nothing is run. A version mismatch now
  names the program that was asked.

- **A participant stopped by a provider limit resumes at the reset the limit
  names.** When Claude Code's own limit message names a reset this Mac can
  read (for example `resets 12:40pm (Asia/Manila)`), the halt is now a
  temporary one: its banner names the reset in UTC, and bot-hq resumes the
  participant one minute after it, with a row saying the halt ended. A
  message from you still releases it sooner. A resumed turn that meets the
  limit again is re-armed with its own row; after three resumed turns bot-hq
  stops and leaves the session to you, and says so. A limit message with no
  readable reset, or one whose reset has already passed, halts as before.
  The count of resumes starts again when bot-hq is relaunched; each try is
  still made only at a reset the provider names. A limit turn no longer
  counts toward the "two errors in a row" halt, which used to replace the
  limit's own. A session you Paused is not resumed while bot-hq runs; a
  Pause is not kept across a relaunch, so a relaunch can resume it.
- **A watch no longer wakes a controller out of a halt it should keep.**
  A halt declared with a `restart_id` stays until the restart's own wake (or
  its countdown) releases it, and a provider-limit halt stays until its
  reset wake or you release it; a matching watch event waits and wakes the
  controller once, after that. A watch notice also no longer rides on the
  turn a temporary halt's countdown or a restart's wake deals.
- **A temporary halt's countdown wakes only the halt it was set for.** A
  newer halt that replaced it, even one ending at the same moment, is left
  alone; two countdowns for one halt wake it once; and the wake is no longer
  lost if the session's turn order could not take it at that moment — the
  halt stays until it can.
- **Native tasks: a config folder whose list of sessions cannot be read no
  longer stops the tasks of other folders.** A task's own operations (Stop,
  drop, Pause, Resume's continue, removal, Deliver now's stop, and seeing a
  start, a wake or a stop through) read its own folder's list alone. A start,
  a wake and a terminal that wakes read the folders of the project's tasks
  and the one the start would run under. A folder that only another project
  uses is not read for them, so one that cannot be read, or answers slowly,
  holds up nothing of the rest. Within a project, a task whose folder cannot
  be read holds its place: it is counted as running and as in the shared
  checkout, a refusal for room it takes part in names the folder whose list
  could not be read, and only its own operations answer that its session is
  not known. The project's other tasks are stopped, paused, resumed, woken and
  removed as before, and the watcher goes on seeing them. Once a folder that
  does not answer is given up on, the folders that did answer are read
  again, so a session set going meanwhile is not woken a second time. A
  start under a folder whose list cannot be read is refused before anything
  is launched (a waiting start waits), where it could be launched before and
  then said to be not known.

- A session can accept messages and watch wakes again when its runtime confirms
  the holder's turn has already ended. Recovery posts a system notice and a
  `ring_recovered` event for controller watches. A silent participant keeps its
  turn while its runtime is active or its state is unknown. A staged response
  and a watch wake at the same boundary now share a delivery, and an empty
  deal can no longer leave the next completion carrying its turn number.

- A Codex participant that is dealt a new turn while its interrupted turn is
  still ending no longer loses the new turn's ending. The interrupted turn's
  completion is reported under its own turn number before the new page starts,
  so the new turn steps the ring as usual instead of ending in a recovery
  notice; if the new turn cannot start, it ends as a failed turn. A Pause in
  that moment can no longer make the interrupted turn's ending close the new
  turn before it has started. For either connector, an interrupt stamped for a
  newer deal than the turn a participant's output was tied to now ends that
  tie, so later turns no longer carry the older number.

- After the ring releases a participant whose runtime reported idle, adding or
  changing a participant no longer waits for that participant's next event.
  An atomic step it started (a commit, push or migration) whose result never
  arrived held such a change until that participant's runtime sent anything
  further.

- **Settings → Notifications no longer reads a test as shown.** bot-hq can
  request a notification but cannot see whether it was displayed:
  macOS drops it while bot-hq's permission there is off, and the permission
  check cannot see that. After **Send test notification** the panel now says
  so, and where to allow bot-hq (System Settings → Notifications → bot-hq).
- **Native tasks: a start, a message or another change no longer fails now and
  then with "database is locked".** The planner's own database is used through
  several connections, and a change that read before it wrote was turned away
  outright when another part of bot-hq (its look at Claude Code's sessions, a
  turn end's hook) wrote in between; no waiting was done for it. Every change
  now takes the writer's place as it begins and waits its turn. It was found
  in tests under load: with a look every 5 milliseconds a task's start failed
  in 9 of 80 runs, and in none of 120 afterwards. In the app the look comes
  every 3 seconds, so it will have been rare; no one had reported it.
- The session **Terminal** tab no longer shows text twice when it is opened
  while output is flowing, and reads the terminal anew when a piece of its
  output did not arrive. It shares one pane with the planner's task terminal.
- A rejected push now tells the pushing agent the decision as it was made and
  who made it. The pre-push hook's reply carries the pick verbatim ("Reject —
  <reason>", the shape the card's reason field and a Driver's `answer` both
  send) and the decider — the user, or the delegated controller by slug and
  session — and the hook prints both in the `git push` output instead of a
  fixed "Push rejected by the user". The decision is also a row in the channel
  for a human's answer on a live hook, as it already was for a controller's.
  The application-control tool description says how a reason reaches the
  executor. Before this, a controller's rejection reached the executor as
  "rejected (no reason given)" and cost a decision round trip (feedback #140,
  #142).
- A delegated controller's `send` to a session that is still booting is
  delivered when the session reaches READY. Its summons now waits for boot to
  end — even when its target has already oriented while the rest of the roster
  is still reading — and is dealt once boot ends, after a held user message or
  staged text, and never past an open gate, a Pause or a standing halt; an
  invalid summons still deals no turn. READY says "The message sent during boot
  goes to them now" for a controller's message too. Before this the task sat
  queued behind "nobody takes a turn until you do" until the controller sent it
  again (feedback #138).
- A controller's default watch no longer wakes on every health flip. With
  `kinds` omitted, `health` matches only a runtime that died; the stall
  watchdog's running↔stalled flips (90 s without a tool event, routine for a
  slow reasoning model) and the supervisor's retrying state wake nothing. A
  watch that names `health` still receives every transition. A pending health
  event an earlier build armed is re-checked on the next retry and disarmed
  without moving the acknowledgement cursor; one it had already claimed but
  never delivered is retired the same way once no live attempt holds it (a
  wake the controller was actually dealt stays delivered), so a boot no longer
  respawns the controller for it; a dead runtime after it still wakes. The
  halt tools no longer attach the "you already had an unanswered
  halt" note when the new or the standing halt is temporary — re-declaring an
  external wait is the documented pattern, not a restatement (feedback #144).
- A gate card records the reviewer's read as data. A queued publish promoted
  after the reviewer's read keeps `reviewed_at` and gains `reviewed_by`
  (migration 0117); both clear on every revision and stay empty when the read
  was skipped. An automatic publication's earlier read keeps its own time and
  reader when it is promoted to the user's card; a read from before readers
  were recorded stays without a name rather than crediting whoever reviews the
  session now. The card shows "Reviewed by eyes · 09:16Z", "Reviewed · 10:00Z —
  reader not recorded", "Review skipped" or "No reviewer step (push gate)"; a
  row with no recorded provenance shows nothing rather than being called
  unreviewed. A controller's `choice` read gains an `explained` object beside
  the raw row: the review state, the body files the review covered and whether
  they still match now (the pinned digest is one hash over every file's path
  and bytes, not a file's sha256; an approval refuses a changed or missing
  file), the live body an edit replaces, and the decision with who made it —
  named only for an answer whose record says so: the user, or the delegated
  controller; a withdrawal reports the host's reason and no decider, and an
  unreadable answer record leaves the decider unknown. `gate_status` names the
  reviewer on a pending card (feedback #143).
- A role that cannot edit files can now be given your Claude Code MCP servers,
  one server at a time. Settings → Roles has an MCP servers section: per
  server, Inherit (which says what it resolves to), Forward for this role, or
  Off for this role. Settings → Claude Config's Force forward, a no-op until
  now, forwards a server to every role; a role's own choice wins for that
  role, so an editing role can still turn one off. A forwarded server is also
  allowed in the restricted role's tool list — the config alone would have
  handed it a server whose tools it could not call. A server is forwarded
  whole, writes included; an unreadable roster still gets none, Codex
  participants get no user MCP servers, and the change reaches participants
  spawned after it. Before this a Driver asked to check a team channel had no
  Discord (feedback #141).
- A question answered while its asker was still mid-turn no longer leaves the
  session halted on a wait the answer had already met. The ring holds such an
  answer until the turn ends; if the asker declared a halt in that window —
  "waiting on the pick" — the halt now yields when the held answer is
  delivered: it is cleared by its exact id and declarer, the session stops
  awaiting the user, and the asker is dealt its answer. A halt anyone else
  declared, the host's, an older id-less one, or a newer declaration that
  landed meanwhile still stands, and the held input waits — the ring stays
  halted, whatever else asks for a turn — for the user's next message; so does
  a controller's message held the same way. Before this the
  ring moved on while the stale halt kept the session "awaiting" and stopped
  an approved gate's output from waking anyone (feedback #133).
- A Codex participant's TEMPORARY halt no longer kills the job it is waiting
  on. Declaring `mark_awaiting_user` / `halt` with `wake_after_secs` still
  interrupts the declarer's turn (and the deadline still reaps a turn that
  will not end), but the commands its own exec sessions are running are kept
  through to the wake; a plain halt, a preempt, a stray turn, a failed gate
  hook, a replacement and a close stop them as before. Pause now stops such a
  kept job even when the participant is idle — after the atomic-command
  grace, since what still runs after a turn ended is not known to be a plain
  command — and an app-server whose processes cannot be told apart is reaped
  rather than guessed at. bot-hq's own host commands still stop on any
  interrupt; on Windows there is no process-tree walk, as before. Before
  this, following the external-wait rule killed a running test suite
  (feedback #139).
- A controller's watch set to `wake: false` now records its pending event:
  `watches` shows the first unacknowledged matching event, for sessions created
  after the watch too, and nothing wakes the controller — no notice, no turn,
  its halt left standing, no boot respawn. A retry or a wake on/off change
  keeps the watch's pending event and its delivery record (turning wake on
  wakes once for the tracked event; a delivered wake is not repeated), while
  a change of sessions or kinds re-derives it. A passive watch is dropped when
  its controller loses the grant, as a waking one is (feedback #135).
- A gated command in a session with no working repo is refused when it is
  issued — "has no working_repo_path … cannot run here, so nothing was
  parked" — instead of parking a card whose approval could only end in "could
  not start". This covers action_gate, the Tool Gate's park, read_gate,
  prod_read and an outward publish queued for review; gates already parked are
  untouched. `gate_status` now says it reads this session's gates only
  (feedback #134).
- Settings → Roles and Settings → Claude Config never save Claude overrides
  over a store they have not read. Both write the whole store, so an edit made
  while the saved overrides were still loading, or after the read failed,
  replaced every other role's entries; the Roles controls now wait (and say
  why), Claude Config's Save refuses with the reason, and two quick edits in
  Roles are written one after the other over a fresh read. A
  `claude-overrides.json` that exists but cannot be read or parsed is now an
  error both editors show, with the file left as it is — it used to load as an
  empty store, which the next save would have written over it. Spawning still
  treats such a file as empty, so a participant is never blocked by it.
- Context Library writes and rescans now register a missing project before
  indexing its files, preserving existing project metadata and custom paths.
  A file saved before an indexing failure returns "written but NOT indexed"
  with a rescan recovery step and its snapshot status; it no longer reports
  ordinary success or lifts the close-out learnings gate. User editor saves
  also report this partial result. Rescanning recovers orphan files without
  rewriting their contents. Driver tool guidance now names action-specific
  arguments, history page limits and inferred project scope.
  A missing project CL folder refuses with a create/register step instead of
  a generic canonicalization error.
- Managed Claude agents now neutralize settings-file effort pins and record
  the effort their process actually reports at startup and after a retry.
  On this installation, live effort changes under `afcf738` always failed
  because shared settings forced max; earlier spawn records held requests,
  not observations. Migration 0116 preserves those values but marks old Claude
  records unconfirmed. An unconfirmed parent requires explicit helper effort
  (the helpers were removed before release, above).
  Before the first turn, current effort remains visible and live changes say
  when support can become available. Pin errors name the conflicting source.
- First-party Claude agents (and helpers, removed before release) default to a 64,000-token output
  ceiling so high effort has more room for thinking and text. Explicit model
  limits win, and gateway limits stay inherited or explicitly configured.
  Interactive settings stay unchanged. The managed empty effort override and
  output ceiling also reach commands run by the agent; empty effort means no
  pin, rather than an absent environment variable.
- The application-control tool now advertises its event/watch actions and
  typed cursors, filters and wake flag. Native clients can request a waking
  watch, acknowledge it and page events with the expected argument types,
  rather than sending undeclared fields as strings and failing to deserialize.
- (Removed before release with the helpers, above.) A managed helper now
  reasons at its parent's recorded effort unless the task
  names one (`effort`: low, medium, high, xhigh or max); until now every helper
  ran at the Claude CLI's built-in default while its parent ran at `max`, the
  one way delegation could quietly lower the quality behind the parent's
  output. Each helper's effort is recorded in the helpers document, a retry of
  a batch recorded before the field existed still finds it, and Codex now
  accepts `xhigh` (the level an ultracode parent records) for helpers and
  participants alike instead of silently sending no effort. The brief every
  helper reads also demands the exact search behind any claim of absence or
  completeness, and the tool tells the parent to re-run — and widen — that
  search: verifying citations catches a helper's wrong claims, not its misses.
- A gated or direct host command now starts with SIGINT and SIGQUIT at their
  defaults whatever launched bot-hq. A process started as a shell background
  job (`cmd &` in a script) has those two signals ignored, the ignore survives
  into every child, and a POSIX shell cannot trap a signal that was ignored on
  entry — so such a command's shell would never see the graceful interrupt
  that precedes the SIGTERM two seconds later, and its own `trap … INT`
  cleanup would never run. In the app this was narrow: bot-hq installs its own
  SIGINT handler at startup, which a child resets to default, so only SIGQUIT
  and a command started before that handler were affected. Where it actually
  bit was the test suite run as a background job (feedback #129); the spawner
  no longer depends on its launcher either way, and a subprocess regression
  pins it.
- When Codex gives up on bot-hq's gate hook (`hook timed out after 30s`), the
  notice now says where the time went: the hook keeps a per-invocation record
  of the phase it is in (reading the payload, the posture call, policy files,
  parking the gate…) and removes it on exit, and the host reads the records
  of the same turn that overlap Codex's run. The two carry no shared
  invocation id, so nothing is attributed: one overlapping record is shown
  with ownership unconfirmed — the gap after Codex's start, each recorded
  phase's time up to the last recorded phase, and whether a process with its
  pid still runs, as an observation — several are listed with the owner
  unknown, and none means the evidence is missing (the hook may not have
  started in the window, or wrote nothing, or already cleaned up). Records
  are kept as evidence, not consumed. A `codex-gate` invocation the hook
  cannot parse now exits 2 instead of letting the call through.
- A forced approval (`action_gate` with `require_approval: true`) is read by
  the reviewer before it reaches your tray, whatever the command's shape —
  scripts included, which bot-hq does not parse. Three production reads
  wrapped in Python scripts had reached the tray with no review turn (#127).
  The card now says whether the review happened and by whom, or why it was
  skipped (no other reviewer, a reviewer-down override, a roster change). An
  urgent forced approval notifies you at once and again when it parks; review
  never extends a run window. An explicit local approval now waits one review
  turn too. An identical re-issue returns the same gate; one already parked
  without a read is named in the reply instead of queued twice. A command a
  reviewer vetoed is refused unchanged until the finding is answered (listed
  reads too), and a review notice too large to reach the reviewer whole is
  refused before anything queues.
- Close-out turns no longer inherit the preceding turn's displayed age or
  unanswered tool indicator. Restarting host prompts remain system-attributed
  in chat; passive notices do not reset the display. Before new agent output,
  the prompt's time is the fallback, not an exact turn-start measurement.
- Plain `gh api` GETs can pipe into `rg --no-config` with supported search and
  output flags in agent shells without an extra approval. Host-run `read_gate`
  refuses rg before parking and points to grep, since agent-bundled tools may
  not exist on the host. The flag must come first;
  config-driven execution, program-launching options and unknown flags are not
  included in this exemption.
  Read pipelines also refuse unquoted glob/brace expansion, which can insert
  extra options; quote regexes and GitHub placeholder/query paths.
  The exemption accepts bare gh/filter names, exact Unix /bin and /usr/bin
  tool paths, and a plain `command <filter>` prefix. Arbitrary executables
  such as ./rg or /tmp/head cannot impersonate a read-only tool.
- Read-only filters on a plain `gh api` GET or a listed read now transform
  only their pipe: a file operand (`grep . /path/prod.env`), a file-loading
  option (`grep -f`, `jq --rawfile`, `wc --files0-from`, `rg -f`) or a form
  that leaves stdin (`grep -r`, `tail -F`) keeps normal gate handling instead
  of riding the exemption, and the refusal names the file or option. Unknown
  filter options are refused rather than assumed harmless; `-` still means the
  pipe in a file position. A long option's value must be attached for the
  coreutils filters (`--context=3`), since BSD and GNU disagree on optional
  values, and a jq program that `import`s or `include`s a module is refused
  (that loads files with no option at all). Every recorded `gh api` command
  classified as before.
- Messages sent to agents quote bracket-led body lines at visual line starts, including untimed and
  phase-like tags, fullwidth brackets, Unicode line separators, and invisible
  prefix formatting. Stored content stays unchanged, and the escaped view
  keeps its delivery cap. This guards transcript framing, not arbitrary
  instructions embedded in untrusted text.
- A body's first line stays unquoted when it shares the real speaker header's
  line; phase, banner or prefix framing puts it at a new line and enables quoting.
  This preserves host notices and review-notice deduplication without exempting
  a sender or trusting later forged tags. Full host instructions remain visible
  in chat; idle and close-out instructions use a short trusted heading.
  Close-out prompts are attributed to the system, never to the human.
- bot-hq's own MCP connection now allows 660 seconds for a tool reply, so a
  permitted direct command can complete beyond the clients' previous 60-second
  cutoff. Command bounds stay at 120 seconds by default and 600 maximum; other
  MCP servers keep their configured timeouts. A stalled bot-hq tool may now hold
  its caller for up to 11 minutes.
- Direct host commands stop when their issuing runtime is interrupted, retired
  or closed, even if its native MCP client leaves the HTTP request open. Atomic
  commands and outward publications retain an eight-second finish grace across
  interrupt sources; time already spent deferring Pause counts toward it.
  Routine direct outcomes get a one-line receipt without rebroadcasting output.
  A stopped caller gets the actual result if it finishes during grace, or an
  explicit unknown outcome with cleanup requested if interrupted. Grace never
  starts new work after a caller disconnects. Approved background gates keep
  their existing lifecycle.
- On Unix, host-run commands own a detached session. A command bound or cancelled
  request now stops the whole process group, allowing two seconds each after
  interrupt and termination signals before force-killing. This gives clients a
  chance to cancel remote work; it does not guarantee a remote query stops.
  Git commits, pushes and migrations therefore stop at their bound instead of
  continuing as orphaned children. Signal-based app stop/relaunch also kills
  running host commands, including approved commands. Normal window close/Cmd-Q
  and Windows descendant cleanup are not covered by this change.

- Codex models that require code mode can discover and call application tools,
  including managed helpers (removed before release, above). Startup no
  longer excludes MCP tools from that
  route, and runtime instructions explain how to find and call them.

- A failed close no longer leaves a stale close-out claim that interferes with
  later closes. Reopen reports that close-out is still finishing while its
  teardown owns the session, preventing an old close from killing a reopened
  session. The claim releases after cleanup on either success or failure.


- **A respawned reviewer drops the old process's dead status.** Its new event
  pump publishes current liveness at startup, so a healthy replacement does
  not become commit-blocking again when its last tool call is a minute old.
  Retired pumps cannot reset the replacement's health; an actual exit still
  marks it dead and blocks commits.

- **Codex account folders work through filesystem aliases.** Hook identity
  checks accept the same file through paths such as `/tmp` and `/private/tmp`
  or a directory symlink. The configured account path stays unchanged, and
  cached trust preserves the exact key and hash Codex reported. Different
  files, hook positions, commands, events and matchers remain rejected.
- **A fresh daily report no longer retires yesterday's code vocabulary.**
  The close-out sweep now requires an explicit retirement declaration or a
  library file actually removed or renamed. Dropping names, filenames or
  timestamps from an EOD produces no warning. Current references to an
  explicitly retired name still report; historical records and retirement
  explanations are preserved. The separate repository-reference scan remains
  available through `cl_stale_refs`.
- **Codex participants know project startup hooks need manual recovery.**
  Their startup guidance states that project `.claude` hooks are not loaded
  automatically and tells them to check required handoff markers and follow
  the project's recovery instructions without claiming a hook ran.
- **Gate results stay visible when a handoff is newer than their completion.**
  The issuer receives a once-per-result notice on a subsequent MCP reply,
  and both connectors restore bounded result excerpts after compaction
  until the turn ring delivers them. A notice does not mark the result read.
  Delivery proof survives telemetry cleanup; rejected/refused gates and
  later scheduled results use the same receipt path. Full output remains
  available through `gate_status`.
- **A close approval belongs to its card.** An old Approve can no longer
  authorize a later close request after new work or a rejection. Concurrent
  requests share one current card. “Close and archive” is now stored on that
  card and survives review, retry and restart; a retry cannot change what the
  user is being asked to approve. An unchanged old shipped close paragraph
  is upgraded inside customized HANDS instructions; surrounding custom text,
  edited paragraphs and capabilities are preserved.
- **Close responses describe the card that actually exists.** The tool now
  reports its status, card ID and next action as structured data alongside
  its explanation. Repeated calls return the same queued or pending card,
  including after a restart. Advisory details no longer tell the agent to
  retry while a card is open; general guidance uses the single close card.
  User action documents are identified as remaining on the dashboard after
  closure, rather than included in the scratch-document archive warning.
- **Automatic and scheduled command results display as host notices.** They
  no longer appear in the chat as if the user had written their output.
- **Scheduled command results wake the agent that requested them.** The
  result is recorded before queuing a turn, which waits behind live work,
  Pause, declared halts and other approvals. A removed requester passes
  delivery to an active participant; closed sessions receive no wake.
  Duplicate run claims produce no extra result or wake.
- **An internal retry clears the old host halt banner when work arrives.**
  A resumed turn no longer appears halted under an earlier automatic recap.
  Empty or interrupted deliveries keep the recap; agent-declared halts,
  Pause and pending approvals keep their hold.
- **Queued reviews resume when the blocking gate resolves.** A reviewer
  waiting behind a push approval no longer needs an extra user message to
  get its turn. Gate answers are recorded before scheduling resumes;
  each answer wakes the ring once, without a phantom follow-up turn.
  Closing clears the gate without starting more project work. A session
  with no queued work gets a recap, and a running command stays identified
  as running.
- **Tray answers wait for the current turn to finish.** A stale idle indicator
  could let an answer replace a working turn or falsely halt the session.
  Scheduling now checks the actual turn owner. A new answer also starts fresh
  pass accounting, so an earlier all-pass halt cannot swallow it.
  Answers wait for the turn to end even when it takes several minutes;
  Pause remains the way to interrupt it immediately.
- **An interrupted turn cannot finish a newer turn.** A completion arriving
  after a new deal keeps the interrupted turn's identity, including when the
  old turn had not produced output. Its busy flag cannot clear the new turn's,
  and an interrupted or failed review cannot release a queued publish.
  After a transient review failure, the publish waits for the retried turn
  to complete successfully.
- **Resuming after Pause hands out one turn.** An interrupted completion
  held by Pause used to hand out the new message before the resume itself
  handed it out again. That could show an all-pass halt while an agent was
  working, or start two agents at once. Held outcomes are now recorded
  before the resume makes its one deal; pending gates and mentions survive.
- **The first message after a relaunch lands.** Opening a session that
  was dormant (after a relaunch, or one nobody had looked at) starts its
  agents in the background, and a message sent in those seconds failed
  with "no live session" and had to be sent again. Send now waits for the
  agents to be up — the same wait a staged tray answer gets, before any
  answer is recorded.
- **A gate id quoted in chat shows how its run ended.** The chip beside a
  gate id read "approved" even when the approved command then failed, timed
  out or was refused at run time; it now reads "ran", "exit N", "timed out"
  or "refused" (with the reason in its tooltip), and "approved" only while
  the run has not ended.
- **A respawned participant's first turn counts.** When a session's roster
  came back (opening the session, a relaunch) a Codex participant announced
  itself before any turn was dealt, and that announcement was taken for the
  start of a turn — so its first real turn ended as a completion the ring
  threw away, and the session sat stalled until the idle watchdog nudged
  it. Nothing said before the ring deals a turn opens one now.
- **Session Settings survive a relaunch.** The per-session policy snapshot
  (the gear tab's Tool-Gate keywords and push toggles) was wiped for every
  session at startup, so each relaunch reset what you had allowed in an
  open session. Only closed sessions' snapshots are cleared now.

### Added

- **Driver control groundwork (in progress).** Roles has an explicit application
  control grant, never enabled by default. Its first API reads sessions, history,
  documents, decisions and an attributed action audit across sessions. Current
  role revocation and human Pause are checked on each call. Gate/question answers
  now share the normal claim/execution/wake path with the controller's identity;
  a queued answer loses to Pause, revocation or replacement, and requires the
  exact choice hash read by the controller. Delegated answers never become
  recorded human words. Delegated messages now queue without interrupting
  workers or replacing the human's staged text; stable request IDs prevent
  duplicate posts, and receipt lookup reports actual delivery. Pause, gates
  and declared halts remain holds. Fresh model contexts also carry bounded
  recent channel excerpts with source attribution, so delivered Driver directions
  do not disappear merely because they are not human-authored. The same history
  cutoff keeps startup-time messages out of this snapshot. Controllers can now
  start dormant open sessions and explicitly resume started sessions without
  interrupting a live worker. Closed sessions still require reopening; start
  does not lift Pause. Recipient guidance recognizes authenticated delegated
  directions while keeping human attribution separate. Controllers can also
  create sessions with the dialog's participant and worktree choices. The result
  distinguishes creation from startup failure; an existing ID cannot be
  overwritten, and queued creation loses to Pause or permission revocation.
  Creation also rejects unknown explicit model IDs instead of silently falling
  back, and rejects misspelled participant fields.
  Controllers can now pause, close/archive and reopen sessions through the normal
  application controls. Self-pause and self-close record their outcomes before
  interruption; reopening preserves history and phase and leaves an explicit
  halt for the next direction. Driver administration now covers models, roles,
  app settings, policies and Tool-Gate keywords, using the desktop validation
  rules and preserving frozen session settings. Saved model tokens are kept
  unless explicitly replaced or cleared; endpoint, provider, runtime and CLI
  settings changes require explicit credential intent when a token is stored.
  Partial edits preserve unmentioned role instructions,
  account/model fields and policy rules, and role saves can reject stale hashes.
  Audit records identify the changed role, model, setting or policy scope.
  Internal telemetry/preset state cannot be changed through the generic settings
  endpoint. Roster changes use the same safe
  boundary as the Session Settings controls; revocation while queued cancels
  them before a process is replaced and posts a cancellation follow-up.
  Configuration changes refresh the desktop.
  Event watches, relay and shared-webview controls are still being connected.


- **Agents can retrieve older records from their own session.** The
  `session_history` tool pages raw channel history or the recorded human
  instructions and tray choices separately. Long records can be read in
  bounded chunks. Retrieval requires channel-read permission and changes
  neither the turn cursor nor delivery receipts; context-transfer prompts
  point to it for omitted text.

- **Add, remove and change agents in Session Settings.** Choose a saved role
  and model, or switch an existing agent to another model, provider or account.
  Changes wait for a completed turn; pending requests can be cancelled, and
  progress or failure remains visible after reopening Settings. The last active
  agent cannot be removed. Other agents keep their conversations; history,
  findings and pending gates stay available after removal.
  Model changes start fresh context with bounded, attributed excerpts and a
  usage warning. Startup failure restores the prior configuration and runtime;
  an unrecoverable failure leaves a recovery recap. Current roster facts are
  refreshed in compaction handoffs without changing their author dates, and
  only the affected agent's live context meter is reset.
- **Auto-allowed publications still receive review.** Both connectors and
  `action_gate` queue unread publication content for the reviewer, then the
  background worker runs it without a user approval card. The queue survives
  restarts, checks the body, scripts and current policy, and reports automatic
  execution without inventing a user answer. Forced approvals, listed data
  reads, urgent requests and run windows still require approval. Retries share
  one gate; a stronger request revokes automatic execution. A session without
  a reviewer can run directly; a configured reviewer that is down cannot be
  silently skipped. Review completion never waits for the command to finish.
- **A saved model names the CLI it runs through.** The Model dialog has a
  **Runtime** field — Claude Code (the claude CLI, as before) or Codex
  (OpenAI's Codex CLI). For a Codex row the account field is its **Codex
  home** (the `CODEX_HOME` whose ChatGPT sign-in it bills; give bot-hq a
  home of its own, never `~/.codex`), the dialog shows the one-time
  `codex login` command for it, and the Claude CLI settings field is
  hidden. The list marks Codex rows. The New Session dialog's account
  quick-select stays a Claude-account swap and leaves Codex rows where you
  put them.
- **A participant on a Codex row runs through the Codex CLI.** One
  `codex app-server` process per participant, driven over its JSON-RPC
  protocol, so a session can pair a Claude model with a GPT model (Fable and
  Astra, say) and both take turns in the same ring, read the same documents
  and call the same bot-hq tools. The account it bills is the ChatGPT
  sign-in of its Codex home (recorded at its first spawn, like a Claude
  participant's config dir); its context meter reads the window Codex
  reports; a usage limit, a lost sign-in or a full context is said in the
  channel the way a Claude participant's is. **Test** on a Codex row checks
  the home's sign-in and that the model is one the account offers.
- **A Codex row's context window is the one Codex runs the model at.**
  Codex's own defaults are small (272,000 tokens; 500,000 on GPT-6.1 Sol)
  and well under the API's published windows, and its catalog caps any
  override at 872,000 on the ChatGPT models. bot-hq hands the row's value
  over as `model_context_window` together with a model catalog — Codex's
  own, with the row's window on the row's model — so the published window
  (1,050,000 on the GPT-6 and GPT-5.6 models) is what the model runs at; a
  context of 853,000 tokens was served to GPT-6 Astra this way. Codex keeps
  5% of it back and the meter sees the rest; bot-hq places Codex's
  compaction point below that so the handoff rows come first. A value Codex
  does not take gets the session one notice naming the value it runs.
- **The Tool Gate and the reviewer's deny list hold on Codex.** Codex has
  no permission layer of its own that bot-hq can lean on, so bot-hq writes
  one hook into the Codex home and that hook is the only gate: it asks the
  running app which role is calling, applies the Tool Gate's keywords (and
  parks the command for you) for an executor, and the read-only deny list —
  no commits, pushes, branch or tree mutations, no `gh` writes, no file
  edits — for a reviewer, through every shell form (`cd x && git push`,
  `sh -c '…'`, `xargs`, git's global options). It refuses, loudly, whenever
  it cannot decide (the app not running, an unknown caller) and before
  every turn bot-hq checks Codex still lists and trusts it. Terminal
  sessions (which could carry commands past the hook), Codex's own
  sub-agents, app connectors, plugins, goals, image generation, worktrees,
  browsers and memories are switched off for participants. (The sub-agent
  tools need their own switch: on Codex 0.163.0 the model catalog turns
  them on regardless of the feature flags, and the first Fable + Astra
  session still saw them — bot-hq now sets `agents.enabled=false` too.)
- **Interrupting a Codex participant does not wait for its command.** Codex
  answers an interrupt at once but lets the running command finish, so a
  message typed during a long build would have waited for the build. bot-hq
  now gives the turn a moment (longer mid-commit or push), then stops the
  participant's own Codex process and resumes its thread on the next
  message. The interrupt itself names the turn it stops: without that
  Codex refused every interrupt and only the fallback ever stopped a
  participant (found in the first live sessions, 2026-10-21); a gate hook
  that fails to run now gets the same deadline, and an idle participant is
  not asked to interrupt anything. And because Codex ends the interrupted
  turn but lets its command run on (a Pause left a `sleep 180` running),
  bot-hq now stops the command itself when the turn ends — at once, or
  after the same grace mid-commit or push — before the next turn starts;
  on Windows, where bot-hq cannot walk the process tree, the command still
  runs on. After Codex compacts a participant's
  context, bot-hq puts its handoff document and your words since back, as
  it does for a Claude participant; a used-up ChatGPT usage window is said
  where the session starts. **Test** on a Codex row leaves nothing running:
  the probe's short-lived app-server (the native binary under npm's `codex`
  wrapper) is reaped with its whole process group, on every exit path.
- **An agent can relaunch bot-hq and come back to its session.**
  `scripts/relaunch.sh --from <session> --delay 20` stops the app, rebuilds
  it and launches it again from outside the agent's own process group (the
  app's exit kills that group), refusing while any other session is
  mid-turn. The agent declares a temporary halt first; at boot bot-hq now
  respawns every open session that holds a wake instant, so the halt
  re-arms and its expiry deals the agent its next turn. The same boot step
  fixes a quieter gap: a halt that expired while the app was down (an agent
  waiting on CI, say) used to wake nobody until you opened the session.

## [1.0.10] — 2026-10-19

One look across the app: the chat reads as a conversation, the session header
is two rows, the document tabs wrap, and buttons, fields, chips, dialogs, type
and icons each have one style. A FOR YOU document can be marked done where you
read it. No database migrations: a 1.0.9 database opens unchanged. 1.0.9
stayed a draft, so from 1.0.8 this release carries 1.0.9's changes too, and
migrations 0087–0101 apply on first launch.

### Added

- **A document waiting on you can be marked done where you read it.** A
  FOR YOU document (one an agent wrote for you to act on) could only be put
  away from the dashboard's "Your action items" list. Its own header now has
  **Mark done**; once done it says when, and **Undo** puts it back on the
  list. The dashboard's list follows either way.

### Changed

- **The chat reads as a conversation.** Each run of an agent's tool calls
  is one quiet line — "3 tools · Bash ×2, Read · 14s · 1 failed", or the
  call itself when there is one — instead of a pill of raw JSON per call
  and per result. Open it for one line per call with the first line of its
  result, a mark for passed, failed or running, the files it wrote, a
  thumbnail for a screenshot (never its base64), and the raw call behind
  "raw". A failure is never hidden by the fold. Your own messages sit on
  the right in your blue; the agents' stay on the left under their colour.
  bot-hq's notices are upright and show their warning once.
- **The session header is two rows that never break a participant.** The
  first holds Dashboard, the title, the phase and the actions; the second,
  the session id, the worktree, the account and one chip per participant
  (its colour, ROLE · Model, health, context and backlog), wrapping between
  chips. The account you bill shows once when everyone bills the same one;
  when they differ, each chip carries a short tag (`default`, `acct-2`).
- **The document tabs wrap** onto a second line instead of scrolling
  sideways, so nothing in the app scrolls sideways any more.
- **One look for the parts every screen shares.** Buttons, fields, chips,
  tabs and dialogs each have one style now:
  - buttons are outlined with mono labels, and never submit a form by
    accident;
  - every input, select and text box is one boxed field;
  - status chips share one shape and one set of tints;
  - every modal has the same frame — a close button, a body that scrolls on
    its own and actions that stay in view — and Escape closes only the
    topmost one;
  - every Settings page is one width, with its scrollbar at the window's
    edge.
- **One type scale and one icon set.** The app uses the design's five type
  sizes and nothing else, message prose is set in Inter and data in
  JetBrains Mono, help text is a quiet slate instead of beige, and the text
  glyphs (✕ ▸ ⚠ ✓ ⏸ …) and emoji that stood in for icons are drawn from one
  icon set. The participant colours are tuned to the navy theme, keeping
  their names.

### Fixed

- **A chat opened on a long session starts at its newest message** instead
  of somewhere above it, and opening a run of tool calls keeps its line
  where you clicked.
- **A text selection dragged out of a Context Library dialog no longer
  closes it** when released over the dimmed background.
- **A command's glob or shell syntax is no longer offered as a file to
  view** ("View *.test.tsx").

### Deferred

- **Tailwind CSS 4** (Dependabot #8), as in 1.0.9.
- **The chat composer** keeps its own field metrics; every other input is the
  boxed field.
- **The new look on Windows** is checked by CI's Windows suite, not yet by eye
  on a Windows machine.
- The rest of 1.0.9's Deferred list stands: the review-notes notice, the
  Windows gaps and glib 0.18.

## [1.0.9] — 2026-10-18

A second Claude account beside the first, gates that run inside a time window
or take their command from a file, a handoff that survives a context compaction,
production reads behind your approval, the feedback queue closed from inside
a session, a UI pass, and Windows without a console window. Migrations
0087–0101 apply on first launch (1.0.8 shipped through 0086). Windows users:
`docs/WINDOWS-TESTING.md` lists what to check on your machine.

### Added

- **A second Claude subscription can run beside the first.** A saved model
  can name a Claude config dir (Settings → Models → "Claude config dir"), the
  folder a second account is signed in to; leave it blank for the account in
  `~/.claude`. A participant on that model is started in that folder and bills
  that account, so one session can run on account 2 while another runs on
  account 1 at the same time — pick the "· acct 2" rows in the New Session
  dialog, or set them as a role's default for the day. The dialog shows which
  account each participant will bill, and an "Account" pick above the rows
  moves every participant to the same model on that account where one is
  saved (and names the rows it could not move). A participant keeps the folder
  it started in for its whole life, so resuming never crosses accounts; the
  session header shows the account each participant is on. The Model dialog
  shows the one-time terminal command that signs the account in to its
  folder (`claude auth login --claudeai`) — bot-hq never runs it — and "Test
  connection" on such a row checks that folder's login. Nothing moves work to
  another account on its own.
- **A usage limit is remembered per account and model.** When claude-code
  reports a limit, the account and model that hit it are marked with the
  reset time it gave
  (`resets 8pm`, `resets Oct 5 at 2pm`, read in your machine's time zone). The
  Models list and the New Session dialog say "limited until …" on the rows
  that bill that account on that model (an exhausted Fable says nothing
  about the same account's Opus), a session that starts on it is told once,
  and the mark clears by itself when a later turn on that account and model
  completes — or with a click. It is only ever a warning: nothing is refused and nothing is
  re-routed. The weekly-limit wording is now recognised too (it used to slip
  past the detector).
- **A participant that is not billing its subscription is called out.** If
  claude-code reports that an API key reached a subscription participant (an
  `apiKeyHelper` or an `env` entry in a shared settings file, say), the chat
  says so once at start. A second folder signed in through the Console
  (API-usage billing) rather than the claude.ai login is refused for a new
  participant; in `~/.claude`, or for a resumed participant, it is called out
  instead. Known limit: the check accepts only the
  values claude-code 2.1.284 was measured to report for a subscription
  (`authMethod` `claude.ai`, `apiKeySource` `none`); if a later CLI renames
  them, a new participant's start in a second folder is refused and every
  other start gets the notice — each names the value it saw, so the cause is
  visible rather than silent.
- **A participant keeps its bearings across a context compaction.** Each
  participant has one handoff document, `handoff-<its name>` (for example
  `handoff-hands`), which it writes like any session document and you can read
  and edit in its own tab. When claude-code compacts that participant's
  context, bot-hq puts the document back into it, so the hand-over no longer
  depends on you asking for it or on a peer noticing.
- **The compaction summary carries what happened since the handoff was
  written.** When claude-code compacts a participant, bot-hq now tells the
  summary to end with everything since the participant's handoff document was
  last written: what you said, verbatim and with its time, the decisions, what
  was done and how it was checked, what is in flight, and what in the handoff
  is no longer true. So the hand-over stays current even when the handoff was
  written an hour before the compaction. The handoff put back after the
  compaction now says how long before it the document was written ("last
  written 05:40 — 38 minutes before this compaction") and which source wins
  for what: the summary for anything after that time, the document's own
  words for anything before it.
- **A `gh api` read runs without approval, and a command that only writes a
  file says so.** A `gh api` call with no field, body or method that makes it
  a write — gh's own rule for a GET — is a read like `gh pr view`: it is no
  longer treated as a publish the reviewer must read first, and by your
  choice it runs without approval whatever the Tool Gate keyword list says,
  when it is one command piped at most into head, tail, jq, grep, wc or cut.
  Every write shape still gates: a `-f`/`-F`/`--field`/`--raw-field`/`--input`
  field, `graphql`, `-X`/`--method` with anything but GET, a method-override
  header, a pipe into a shell, or another command on the same line. And when
  a parked command only writes text into a file — a `printf` assembling a
  script, a heredoc — the approval card now says so, so an Approve that runs
  nothing in that text is not mistaken for one that does.
- **A temporary halt can wait up to 48 hours.** `wake_after_secs` on
  `mark_awaiting_user` and `halt` was capped at an hour, so an overnight CI run
  or tomorrow's cron meant re-declaring every hour — and a participant that
  did not left the session halted on you instead. The cap is now 172,800 s
  (48 h); the session tile names the day when the wake is not today ("wakes
  tomorrow 14:05", "wakes Oct 14 14:05"), and the banner's countdown already
  counts hours.
- **A long command can be handed over as a file, with a bound for its run.**
  `action_gate` takes `command_path` — an absolute path whose whole text is the
  command (up to 256 KiB, read once) — so a multi-line script no longer has to
  be squeezed into inline text. The file's text is treated exactly like a typed
  command: the same shell lint, the same approval rules (a file holding a
  `gh issue comment` still waits for the reviewer's read), the same shell runs
  it, and editing the file after parking changes nothing. The reply names the
  file, its size and its sha256, and `gate_status` repeats the hash on every
  gate so what was parked can be checked against the file. `timeout_secs`
  (1–600) bounds an approved command's run; the default stays 120 s, and the
  running mark and `gate_status` say the bound. A long command is echoed to the
  agents as its first lines plus its size and hash — in the reply, in
  `gate_status` and in the answer row — while your approval card keeps the
  full text, so a 256 KiB script no longer costs every participant its whole
  length three times over.
- **What you said comes back word for word after a compaction.** Beside the
  handoff document, bot-hq now puts back everything you typed, staged or
  answered in the tray since that document was last written (the whole
  session's, for a participant with no document), exactly as you wrote it —
  a summary paraphrases, and an instruction paraphrased is an instruction
  changed. The participant is told these words outrank the summary's account
  of them. Only your own words count: bot-hq's resume notice and close-out
  prompt, a plugin's message and a command's output are not put back as yours;
  a tray answer comes back as your pick with the question it answered. The
  newest messages are kept when they do not all fit, and the compaction row
  says how many came back.
- **A compaction is announced in the chat.** A row says whose context was
  compacted, how many tokens it went from and to, and whether its handoff
  document was put back, so the other participants know to check that it
  still holds the session's standing instructions.
- **Agents are told the time.** Every message an agent receives now shows
  when it was posted, in UTC, so an agent reads the time from its newest
  message instead of estimating it. Estimated times had been ending up in
  handoffs and reports.
- **An agent can read what an approved command produced.** Asking for a
  gate's status now returns its exit code, how long it ran and the end of its
  output, and while it is still running says for how long. The reviewer can
  ask too, using the short id shown in the chat. Before, the output reached
  the agent that issued the command only at its next turn, and the reviewer
  had no way to fetch it.
- **An agent can take back a command it no longer wants** while it is still
  waiting for the reviewer's read, so it does not go on to prompt you.
- **A project can list its production and staging reads.** In its policy, a
  project may list the commands that read production or staging data (for
  example `gcloud logging read`, `bq`, `psql -h <host>`). A command that runs
  one of them — in an agent's Bash, an approved command or the terminal — now
  parks for your approval, after the reviewer reads it, and the card says which
  entry matched. A mention of the command in other text does not count. An
  agent can add "approve only after X" to the card when the read depends on an
  earlier step.
- **A read-only SQL query on production, with the SQL on the card.** A
  project can configure its production Postgres database in its policy
  (host, database, user, and where the password lives). An agent's
  `prod_read` then parks a query for your approval with the SQL itself on the
  card, not wrapped in shell. Only reading statements are accepted, the whole
  query runs as one read-only transaction with a time limit, and the password
  is never in the command: it is read from your file when you approve. A
  setting still holding a `<placeholder>` counts as unset: the call is refused
  at once, naming the settings to fill in. SQL
  that could be read two ways (a nested comment, an escape string, a
  backslash) is refused, and bot-hq's own first statements fix the
  transaction as read-only before yours run. Calls to functions that act
  outside the transaction (ending other sessions, `dblink`, changing settings)
  are refused. A read-only database user is still the real boundary: a
  function your database defines can reach outside the transaction.
- **The reviewer can ask for its own production read.** It had no way to park
  a read for your approval, so it either ran production reads directly or
  routed them through the agent it was reviewing. A new `read_gate` tool takes
  one listed read (piped at most into a read-only filter like `head` or `jq`,
  and with no write verb such as delete or deploy) and parks it for you, marked
  as the reviewer's read. It does not take a database client like `psql`, whose
  own commands it cannot check (`prod_read` is the path for SQL), and takes a
  `bq query` only as one plain SELECT or WITH. A listed read typed straight
  into the reviewer's Bash is stopped and pointed there.
- **A publish you approved is read back.** After an approved `gh` issue, pull
  request or comment publish runs, bot-hq reads what landed on GitHub and
  says in the result whether it equals what was reviewed, or where it first
  differs. A pull request also says which issues GitHub will close with it.
  Reviewers had been checking every publish by hand. For an edit, the
  reviewer now sees the diff against the text currently on GitHub, and the
  approved edit is not run if that text changed after the review.
- **A zsh command that would not do what it says is stopped before it runs.**
  Under zsh, `"$name:x"` with certain letters after the colon changes the
  value instead of adding a colon (`"$R:app/x"` becomes the absolute path of
  `$R` followed by `pp/x`), and with its errors discarded such a command just
  prints nothing, which reads as "nothing found". Such a command is now refused
  with the corrected form — in an agent's own commands, the reviewer's
  included, in commands you approve, and in the session terminal.
- **A Context Library replace no longer silently deletes another session's
  lines.** When an agent rewrites a whole file and its new version leaves out
  lines another session (or you) added since that agent last wrote the whole
  file, the write is refused and the lines are listed with who wrote them. The
  agent keeps them, changes only its own part, or confirms the deletion. This
  is the shared EOD file's case, where one session's redraft removed the other
  session's half.
- **Session documents stay usable when they grow.** Five changes to the
  document tools agents use:
  - A document can be corrected in place (`session_doc_edit`), instead of
    being rewritten whole or having a correction appended under the wrong
    text. The version before the edit is kept.
  - Listing a session's documents no longer returns every full body: a reply
    carries at most 48 KB, and a larger document is listed with its size and
    its headings.
  - One section of a document can be read by its heading, or a range of
    lines; a document too large to return whole answers with its outline.
  - A document's body can come from a file, so an agent can give the reviewer
    the test output it cites without re-typing it.
  - A document can be copied to the Context Library exactly as written, which
    is how a reviewer's handoff or an approved draft outlives the session.
- **A bot-hq session can close the feedback queue's rows, with the reason.**
  Rows agents filed with `file_feedback` could only be marked from the
  Feedback panel, so a session that shipped a fix could not close its row and
  stale rows piled up (27 at the last count, most of them long done). A new
  tool, `resolve_feedback`, closes a row as done (naming the commit) or
  dismissed (naming whose decision), from a session on the bot-hq project
  only; the panel shows the reason under the row and who closed it, named
  from that session's roster. Moving a row with the panel's buttons clears
  its reason, so a reason never describes a closure it was not written for.
  Migration 0101 adds the two columns.

### Changed

- **A policy can let file content name what a commit message may not.** One
  list, "Forbidden words in commits", screened both the message and the lines
  a commit adds, so a project inheriting a vendor's name from the general
  policy could not commit a comment citing `CLAUDE.md` or a path under
  `~/.claude-acct-2` (feedback #103). A policy may now carry a second list,
  "Forbidden words in file content" (`forbidden_in_content`, in Settings →
  Policy and in the YAML), that the pre-commit hook uses for the added lines
  instead — set it to just the attribution trailer in the general policy and
  the trailer stays out of source while the filename passes; the message scan
  is unchanged. Nothing changes until you set it. A project that carries its
  own message list keeps screening its content with that list unless it sets
  a content list too, so a general content list never loosens a project's
  own words. The agents' policy block says which words the content scan
  refuses, including for a policy with a content list only.
- **An agent's credentials are explicit.** Every agent, and the one-shot
  summarizer and "Test connection" probe, now starts with the inherited
  auth and billing variables cleared (`ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, the OAuth token variables, the
  Bedrock / Vertex / Foundry switches, `CLAUDE_CONFIG_DIR`) before bot-hq sets
  its own. A key exported in the shell that launched bot-hq used to reach the
  agents and bill it silently. A gateway model's own token and URL are set
  after the clearing and are unaffected.
- **The file viewer follows a participant to its folder.** Tool results of a
  participant on a second account live under that account's folder; the
  viewer now looks there.
- **A Tool Gate keyword that is only text no longer parks.** Keywords were
  matched anywhere in a command line, so a `grep` for "gh api" in your notes,
  or an `echo` that mentions `rm -rf`, waited for your approval like the
  command itself. A keyword appearing only as text given to a read-and-print
  tool (grep, echo, printf, cat, head, tail, wc, cut, tr, jq, diff, ls, ps
  and a few more), on a line that runs nothing else and writes no file, no
  longer parks. Everything else matches as before: a line with a shell, an
  interpreter, `$(…)`, a heredoc, any other tool or a file write keeps the
  whole-line match. Keywords now also catch other spellings of the command
  they name: `rm -fr` for `rm -rf`, and `git clean -df` for `git clean -f`.

- **`terminal_read` and `terminal_exec` return the terminal's text as the
  screen shows it.** They returned the raw bytes: colour and mode codes, the
  shell's prompt redraws, and its echo of a typed line (`p` + backspace +
  `python3`), and agents pasted that into chat as evidence. Escape codes are
  now removed, and carriage returns, backspaces and line erases are applied.
  `terminal_read` takes `raw: true` for the bytes as they came.

- **An agent's core bot-hq tools are ready from its first turn.** The turn
  verbs, the session-document tools, the Context Library readers, the gates
  and the commit checks no longer need a lookup before their first use, at
  the start of a session or after a compaction. The less common tools still
  load on demand.
- **The "user hasn't heard from you" reminder is off for agents.** It made
  agents post short status lines mid-turn that you, and then the other
  participants, had to read past. The line under the message box now shows
  what the working participant is running instead, in the tool call's own
  words, with how long it has run. Launch bot-hq with
  `CLAUDE_CODE_SILENT_TURN_REMINDER` set to keep the reminder.
- **The context warning comes while the handoff can still be written, and
  repeats after a compaction.** The rows came at 85 % and 95 % of the window,
  once per session. claude-code compacts 33,000 tokens short of the window
  (96.7 % of 1M, 83.5 % of 200k), so on a 200k window neither row ever came
  before the compaction, and on 1M one long turn often ran from under 95 %
  straight past it. The rows are now timed from that point: the first about
  6 % of the window before it (907,000 of 1M, 142,000 of 200k), a last call
  about 2 % before it (947,000, 152,000). They appear each time the context
  fills again, and say how far off the compaction is and when the
  participant's handoff document was last written.

### Fixed

- **A `gh api` read whose endpoint holds a shell variable no longer summons
  the reviewer.** `gh api "repos/o/r/pulls/$n"` — a GET with the number in a
  variable, inside a loop or not — was classed as an outward publish and
  queued for the reviewer's read before it could park for you, although
  nothing in it publishes. A double-quoted endpoint with a literal start is
  now read as the GET it is (the quotes keep it one argument whatever the
  variable holds); it still parks for your approval like any other gated
  `gh api`, and the no-approval read path still refuses every computed value.
  An unquoted variable, a computed flag value or body, or a start that could
  become `graphql` or a flag stays outward.
- **Two more provider refusals pause the participant instead of halting the
  session.** `Your organization has disabled Claude subscription access for
  Claude Code · Use an Anthropic API key instead …` (seen 2026-10-14) and the
  `402 … would exceed your available credits given your current in-flight
  requests` error (2026-10-17) were not in the limit detector: both
  participants erred one after the other and the session halted on
  "back-to-back errored turns". They are now read as limits with no reset
  time — the participant pauses on you at the first sighting, the account
  and model are marked, and the peers are told not to take over its work.
- **claude-code's own limit lines pause the participant, whatever their
  wording.** A session on Fable ended on `You've reached your Fable limit.
  Switch to another model, or manage usage credits at … to continue.`
  (2026-10-18): the detector did not know the line, so the session halted on
  back-to-back errored turns and no limit mark was set. claude-code's own
  messages are now read against its own list of limit openings — the
  included Fable allowance, a model that requires usage credits, the monthly
  spend limit, the team's shared budget, the organisation and seat-type
  refusals — and against the tail it puts on every such line, so the
  participant pauses on you at the first sighting and the account and model
  are marked (no reset time is named, so the mark says since when). Only
  claude-code's own messages are read this way: an agent writing the same
  words is still just talking, and the CLI's warnings ("You've used …",
  "You're close to …") are not limits.
- **The close card reads as a close, and the strips above the input box
  stay in bounds.** The card an agent parks when it thinks the work is done
  was dressed as a generic "APPROVAL · is blocked until you answer" with
  Approve/Reject buttons, although Approve closes and archives the session
  and the typed text becomes the agent's next instruction. It now says
  "CLOSE SESSION?", its buttons are "Close session" and "Keep open", and the
  text box says what the words are for. A gate's request — a close recap can
  run to a thousand characters — is clamped to four lines with a "show the
  full request" toggle (expanded, it scrolls in its own box), so it no longer
  squeezed the chat to nothing; the header row and the scheduled-run rows
  wrap on a narrow pane instead of pushing their buttons out of the box. A
  scheduled run's Cancel asks first ("Cancel this scheduled run?") and shows
  the command it withdraws. "View <file>" from Approval details closes the
  details first, so the viewer no longer opens behind it with one Escape
  closing both.
- **Windows: no console window beside the app.** The Windows build was a
  console program, so a black console window came up with bot-hq, and closing
  it quit the app and every running agent with it. The release build is now a
  windowed program: only the bot-hq window opens, and every program it starts
  (claude, git, Git for Windows' shell, gh) runs without a console window of
  its own. The git hooks and the Tool Gate, which run bot-hq's own `.exe`,
  still read and print through the pipes they are given, and print to your
  terminal when you run them there. Every release build now checks the pipes
  on Windows before it is published; the terminal is one of the checks in
  `docs/WINDOWS-TESTING.md`, made on a Windows machine. A debug build stays a
  console program, so `cargo run` keeps its log in the terminal.
- **Switching away from unsaved edits asks first.** Picking another role in
  Settings → Roles, opening another file in a session's Context tab, or
  closing the session settings drawer threw away what you had typed without a
  word — the editor simply remounted. Each now asks "Discard changes?", with
  Cancel keeping your edits. The drawer closes three ways — its close button,
  Escape and a click outside it — and all three ask; a click outside it now
  closes it at all, because the page behind is dimmed as the dialog it is.
- **Keyboard focus is visible everywhere, and motion respects the system
  setting.** Only the main button style showed a focus ring; a session tile,
  a tab, a close button or a "View file" button took focus with no sign of
  it. Every focusable control now shows a one-pixel ring when reached from
  the keyboard (a mouse click leaves none); the full-bleed editor and the
  terminal are left alone. The bare "×" buttons in the New Session and Model
  dialogs are proper 28 px icon buttons. A reduced-motion setting stops the
  pulses and spinners.
- **A usage limit reads as a warning and says since when.** The limit line
  under a model row and beside a New Session participant was muted grey like
  a hint; it is in the warning colour while the limit stands. A mark with no
  reset time ("You're out of usage credits") said only "no reset time
  given"; it says since when it has stood ("limited since 12:08 PM"), and a
  reset is given to the minute without seconds and with the date only when
  it is not today. The Models list's Clear button reports a failure instead
  of failing silently. The New Session dialog says why Create is greyed out
  ("Give the session a title", "Pick a role for every participant") instead
  of leaving you to find the gap, and the first-run tip names the shortcut
  your machine uses (Ctrl+N off macOS). One module now holds the
  account-and-limit rules the list and the dialog had each copied.
- **Names instead of identifiers, times that keep counting, copy that points
  at real controls.** The notification bell listed "Session s-69ef19"; it
  lists the session's title. A tray card's kind read as its tool's name
  (CHOICE, REQUEST); it reads "Question", "Approval request". Four plugin
  error banners that started with an internal error kind are the one error
  banner the rest of the app uses. "x ago" labels on chat rows and session
  tiles froze at whatever they said when they rendered ("just now" for an
  hour in an idle session); they tick every 30 seconds on one shared clock
  and show the exact local time on hover, and a tile no longer prints its age
  twice. The bare "✕" in the session header, which ends the agents and
  archives the session, is a labelled "Close session…" button. Two help texts
  dropped notes about bot-hq's own development history; the Context
  Library's empty state pointed at a disabled Rescan and the Promote dialog
  at a button that does not exist — both name the Register button. The
  diagnostics consent wraps instead of cutting off its "What is sent" link,
  and a session tile's chip row wraps instead of clipping its age at three
  columns. The bell no longer pulses whole for hours — only its count does,
  and not under a reduced-motion setting.
- **Screens say "loading" while they load, and an error reads as text.** A
  cold open of a session flashed "Session not found." until the row arrived;
  the Feedback panel, the document tabs, the tray tab, the Roles pane and the
  Context tab showed their empty-state copy during the fetch and after a
  failed one. Each now shows a placeholder while loading, the error when the
  read failed, and the empty copy only when the answer was empty. Four
  places that caught an error from bot-hq (cancelling a scheduled run,
  dismissing an action item, a Diagnostics endpoint call, opening the
  Terminal tab) printed `[object Object]`; they print the message. The
  Feedback panel names who filed a row as `ROLE · Model` from that session's
  roster instead of an internal name, and its filters are labelled. The
  confirm dialog's body scrolls, so a long plugin install consent no longer
  pushes its buttons off the window. The Settings tab row wraps instead of
  clipping its last tabs on a narrow window (and `?tab=notifications` /
  `?tab=diagnostics` now open those tabs), and the window has a minimum size
  of 1024 × 540.
- **An agent is reminded to write its handoff mid-turn, not only between
  turns.** The context warnings were posted when a turn ended, so an agent
  whose context filled inside one long turn — most of the executor's did, in
  the two sessions measured — compacted without ever reading one. bot-hq now
  reads each API call's prompt size as the turn runs; when it passes a warning
  point and the agent's handoff document has not been written since, every
  tool call the agent makes carries a one-paragraph `[bot-hq]` reminder with
  the figures and the document's name, until the agent writes it. A
  compaction clears the reminder. The reminder is context only — it never
  allows or refuses a tool call; the Tool Gate and the reviewer's deny list
  decide those exactly as before.
- **A document an agent leaves for you to act on survives the session.** The
  end-of-day message, a time-tracker entry, a follow-up note — drafts you post
  under your own name — lived in session documents that were archived with the
  session, so an agent copied them into the project's handoff file by hand to
  keep them reachable. An agent can now write such a document with
  `kind: "user_action"`: its tab is badged FOR YOU, and the dashboard shows a
  **Your action items** panel listing every such document from every session,
  open or closed, with its first line, Open (which lands on the document's
  tab) and Dismiss. Dismissed items leave the list and the document stays;
  an agent that rewrites one lists it again. No review step in this first
  slice — that is the second half of the suggestion, still to decide.
- **Approve a command any time; it runs inside its window.** Some commands may
  run only in a slot — a production merge in the six minutes a deploy cannot
  hurt anything — and until now the agent waited for the slot in a shell loop,
  parked the gate as it opened, and your approval raced the clock (on
  2026-10-01 a merge approved one minute late was refused and waited another
  hour). An agent can now park a command with a run window
  (`action_gate(run_not_before, run_not_after)`; the end is required and at
  most 24 hours ahead). The card shows the window; you approve whenever you
  see it. Approved before the window opens, the command is scheduled: a
  "⏱ Scheduled" line above the input shows when it runs, in how long, with a
  Cancel that takes the approval back, and bot-hq runs it at the start,
  unattended, posting the output as a `[system]` row linked to the gate.
  Approved inside the window it runs at once; after the window closes it is
  refused and says so. A relaunch loses nothing — the due runs are read from
  the table. `gate_status` reports "scheduled" until the run. A command runs
  once and only once: the run is claimed before it starts, so the scheduler
  never runs a command that an approval inside the window is already running,
  and a run that bot-hq was quit in the middle of is reported at the next
  start — not run again, since whether it did its work is unknown. Closing a
  session cancels its scheduled runs (nobody would be left to read the
  output); the close card says which, so you can reject the close instead.
- **An urgent gate finds you instead of waiting to be noticed.** On 2026-10-01
  an agent parked the cancel and the rollback for a job overrunning a shared
  API budget at 06:23Z; you approved them at 08:18Z, because nothing told you
  they were waiting. An agent can now mark a gate urgent with a one-line
  reason (`action_gate(urgent_reason)`). The command parks whatever the Tool
  Gate list says, the OS notification fires at once even while bot-hq is the
  focused window, and it repeats every ten minutes until you answer — at most
  six times. The session's tile turns red and names the urgent approval, the
  card leads with the reason, and a `🚨` row in the chat records who marked it
  and why. A relaunch with an urgent gate still parked notifies again. No
  phone push — this is the desktop tier you picked — and the Settings
  notifications toggle still silences everything.
- **The reviewer's turn opens with what its peer's prose could not show it.**
  A reviewer receives only what the other participants write in the channel;
  their tool calls never reach it, so a Context Library write or a session-doc
  write was invisible to review, and a gate you answered while the reviewer was
  working was a state it could later contradict. A participant holding the
  finding capability now gets a short `[bot-hq]` digest at the start of each
  dealt turn — its peers' (and your) CL writes and session-doc changes, and the
  gated commands you answered, each with its time, writer, verdict and first
  output line — in front of the rows it reads, never as a chat row: nobody
  else receives it. The newest 30 items within 6,000 bytes are listed and
  earlier ones counted; a gate still running when listed is listed again when
  it finishes.
- **The reviewer reads the close recap before you see the close card.** An
  agent's `close_session` used to park the card for you at once, so an
  advisory the reviewer would have raised, or a correction it had not relayed
  yet, raced your Approve. With a reviewer in the session the close is now
  queued for its read first — the recap is posted to it and it is summoned —
  and the card parks for you only after the reviewer's turn ends with the
  recap read; a blocking finding naming the close keeps the session open
  instead, and an advisory naming it is a note — it never holds the close the
  way it holds a publish for a revision. A session with no reviewer parks the
  card as before, and so does one whose reviewer is stalled or dead: the
  agent's reply then says the recap was not read.
- **A gate id in the chat shows the gate's state beside it.** An agent's
  "waiting on your approval of `236473a7`" used to stand after you had already
  approved it. An 8-character gate id quoted in a chat message now carries a
  small chip — pending, approved, rejected or withdrawn — read from this
  session's gates, so a stale status line is contradicted where it is read.
  Only a token that is one of this session's gates gets a chip; a short commit
  sha, which shares the shape, does not.
- **A tray question that names a session document links to it.** When an
  agent parks a question and writes the document's name in backticks
  ("Approve the key questions? They are in `key-questions`"), the tray card
  now shows the named documents as links that open their tab — a phase doc's
  or a custom one's — so you can read what you are approving without hunting
  for the right tab. No new tool parameter: the name in the prose is the link.
- **The reviewer can ask for a revision of a queued publish without blocking
  it.** An advisory finding that names a queued outward publish now holds it
  queued — not withdrawn, not parked for you — until the executor changes the
  body and re-issues the same command; the new body is re-posted for the
  reviewer's read, the advisory is settled as fixed with that on the record,
  and the publish parks for you once read. One approval publishes the
  corrected text instead of a publish and a second gated edit; blocking
  findings stay reserved for real defects. A re-issue with the body unchanged
  re-posts nothing.
- **A gated command that runs a script approves the script as it is, not the
  path.** `bash /tmp/check.sh` used to show you one line and run whatever the
  file held when you approved. The scripts a command runs (`bash X`, `sh X`,
  `python3 X`, `source X`, `./X` and the like) are now hashed when the gate
  parks — the card names them with their hash — and re-hashed at approval: a
  script changed in between is refused ("NOT RUN: the script changed after it
  was parked"; re-issue to pin the new version), and a pinned one that went
  missing is named. A script that could not be read when the gate parked — one
  the command itself creates, a path only the command's `cd` resolves — is not
  pinned: the card says so and it runs as it is, with a note. `~/x` means your
  home. Inline `-c` text, modules and stdin scripts are not files and are not
  pinned.
- **A session's gates have a ledger.** `gate_history` lists the session's
  gated commands newest first — each one's short id, time, issuer, state
  (queued for the reviewer, pending your approval, approved with its exit code,
  run time and output size, rejected with your words, withdrawn) and the
  command, with secrets redacted — so a participant whose context was
  compacted can reuse an approved command shape verbatim instead of parsing
  its transcript from disk, and "did that run?" has one place to look.
  Read-only; `gate_status` still gives one gate's output.
- **The close card names what would archive unnoticed.** Besides the open
  advisory findings, the recap now lists the open BLOCKING findings (the
  commit gate holds them against a commit, not against a close) and the custom
  session documents never promoted to the Context Library, or changed since
  they were — approved content that lives only in a session doc, such as the
  key questions that once had to be copied by hand at close — with the one
  call that carries a doc over byte for byte. A doc promoted with `cl_write_file(session_doc:)` is
  remembered as promoted, and where to. Handoff documents are left out on
  purpose: they are per-session by your decision.
- **Renaming or deleting a project takes its search index with it, and waits
  for its sessions.** The Context Library's retrieval index (`cl_atoms`) has no
  link to the project row, so a renamed project's atoms kept the old name and
  stopped answering, and a deleted project's stayed behind — 116 rows from two
  deleted projects were still answering `cl_retrieve`. A rename now repoints
  them and a delete removes them, orphans are swept at startup, and a project
  with an open session is neither renamed nor deleted until that session is
  closed (the refusal names it).
- **An agent's rewrite can no longer bury what you typed into a session
  document.** When you answer inside a document in its tab and a participant
  then replaces that document without having read your version, the replace
  is now refused, naming you (or the peer) and the time of the change; the
  participant reads the document whole and writes again, or appends, or edits
  only its part. Every document records who last changed it. (The twelve
  answers you wrote into `decisions-needed` on 2026-10-12 vanished this way —
  into the archive, where they were found later.)
- **A write to focus.md says what the file has become.** The reply to any
  `cl_write_file` of a project's `focus.md` now ends with its size, its
  line-start `SUPERSEDES:` count and how many appends it has had since its
  last replace, and — past the same thresholds the spawn-time warning uses —
  the reorganize advice itself, at the moment something can be done about it
  rather than at the next spawn, where nothing can.
- **Agents are told their thinking is never shown.** Several short status
  texts a participant "wrote" never reached the chat or its peers; they were
  the model's reasoning, which bot-hq never posts (and claude-code's own
  transcript had no text for them either). The rules now say so — a status, a
  finding or an answer that exists only in reasoning was never said — and a
  redacted reasoning block (one with no text) no longer risks taking the real
  text beside it down with it.
- **Open advisory findings are listed in full, and one can be read whole.**
  `check_open_findings` named only a count of open advisories, and the close
  card showed the start of each one with no way to read the rest. The commit
  check now lists each open advisory with its id and full text (they still
  never block), the close recap no longer cuts them at 140 characters, and a
  new `get_finding(id)` returns one finding whole — its text, where it points,
  who filed it, its status and disposition. And the close card says when the
  participant that asked to close is still acting on the recap's detail, so an
  Approve is not mistaken for a safe one while it finishes — a marker, not a
  hold.
- **The close-out staleness sweep reports terms, not vocabulary.** It flagged
  263 lines at one close — "follow-up", "byte-identical", "re-read", "1st",
  found in other projects' notes — none of them a thing to fix. Now a plain
  hyphenated word and an ordinal count only when the old text backticked them
  (an underscore, two hyphens or a non-ordinal digit still make a term); a
  write to a root-level library file has its words looked for in the root
  files and the session's own project only, never in another project's
  library (a retired filename is still found anywhere); and each hit names
  the write that retired the term.
- **The staleness report no longer lists a whole library as missing for a
  folder git tracks nothing under.** A project whose folder sits inside a
  bigger repository that tracks no file there (a mods folder under
  `~/Projects`, say) used to get an empty corpus, so `cl_stale_refs` reported
  every identifier in its Context Library as gone. The report now refuses
  such a folder with a configuration message that names the repository it
  sits in and what to do (register that repository's own folder, or commit
  the project's files). A folder that IS tracked inside a bigger repository
  still gets its report.
- **The staleness report reads the whole repository, and says what it read.**
  It used to search only ten source extensions (Rust, TypeScript, SQL, TOML,
  JSON, YAML, …) — 2 of one project's 121 tracked files, and nothing of a
  Python, shell, PHP or Makefile project — so every identifier in those
  libraries came back as "missing". It now reads every tracked file except
  prose (`.md`, `.markdown`, `.mdx`, `.rst`, `.txt`, `.adoc`), skipping files
  over 2 MiB and files that are not text, and the report opens by saying how
  many files it searched and what it skipped. A bot-hq tool name
  (`cl_index_search`, say) is never reported as a symbol missing from another
  project's code. The "code moved since written" section's lines no longer
  run together.
- **A temporary halt wakes on time after the Mac sleeps.** Its timer used to
  be one sleep for the whole delay on a clock that stands still while the
  machine sleeps, so a 30-minute halt declared before the lid closed woke 30
  minutes after it reopened. The timer now waits a minute at a time and
  re-reads the wall clock, so a session wakes at most a minute late, and a
  halt that was replaced or released ends its timer early. The row posted
  when a wake is skipped behind an open approval gate no longer runs its
  words together.
- **A model the claude CLI does not know runs at the window the registry
  says.** For a model id that is not Claude's own (OpenRouter, DeepSeek, …)
  the CLI only ever used its own 200k default, whatever the model row's
  Context window said — `xiaomi/mimo-v2.6-pro` on a 1.1M row compacted four
  times in one afternoon (2026-10-07). The row's Context window now reaches
  the CLI at spawn (as `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, which the CLI
  honours exactly for such ids and ignores for Claude ids), on both the
  executor's and the reviewer's spawn and in "Test connection". The DeepSeek
  V4 Pro row (1,000,000) moves off the 200k default with it. The channel
  notice and the Model dialog no longer recommend `modelOverrides` for a
  gateway model: mapping one onto a Claude id makes the CLI send that Claude
  model's request profile, and OpenRouter answers `400 Mid-conversation
  reasoning effort (configuration_update) is not supported` — the 1.0.8
  advice was right only for a Claude id newer than the CLI's catalog (the
  Fable case), which the notice now says, with what the mapping's key is. A
  gateway model with no Context window on its row is now called out once per
  spawn instead of silently running at the default.
- **A session on a gateway model survives a tool call the model got wrong.**
  Through OpenRouter, MiMo once answered with a tool call that had no id and
  no name; claude-code dutifully recorded a result for it, and from then on
  every request replayed the pair and the gateway refused the whole
  conversation (`400 messages[43]: tool messages must include a non-empty
  string tool_call_id`) until the session was halted. The gateway proxy now
  removes such a call before forwarding and turns its result into a note that
  the call did not run (after the message's remaining tool results, never
  leaving a message empty), so the next request goes through and the
  participant can issue the call again. The transcript is left as it was; a
  conversation already poisoned heals on its next request.
- **On Windows, the second account's setup commands are PowerShell.** The
  Model dialog's sign-in and share commands, and the command bot-hq names
  when it refuses to start a participant in a logged-out folder, were written
  for macOS/Linux shells and did not run on Windows. They now come from one
  place in the shell of your machine: on Windows, PowerShell 5.1 commands
  that put `CLAUDE_CONFIG_DIR` back afterwards (even if you press Ctrl+C) and
  share the folders as junctions. On every platform the share step never
  deletes anything, and running it again skips what is already linked. The
  dialog also checks the folder before it shows any command, so a `~` path
  shows the reason instead of a command that would sign in somewhere else.
- **The Add/Edit model dialog fits the window.** It had no height limit, and
  once the Claude config dir field and its setup commands were added it grew
  taller than the window: the title and Save were cut off and nothing
  scrolled. It now opens at the New session dialog's size, in two columns
  that scroll on their own, with Cancel, Save and any error always in view.
  A text selection dragged out of the dialog no longer closes it.
- **The composer's working line now shows what is running.** It reads a
  turn's age, its tool count and the running tool from the chat, but looked
  the rows up under the participant's slot rather than its name. In the app it
  read "0 tools" and named no running tool, and a turn's age counted from when
  the line appeared. Found in the first live check after the relaunch.
- **Opening a session's Terminal tab no longer types onto its command line.**
  The tab replays the terminal's history when it opens, and the terminal view
  answered every query a program had left in that history (a CLI asking for
  the cursor position or the background colour) a second time. The answers
  landed on the shell's command line as stray characters such as `1;2c`. The
  replay now sends nothing to the shell except keys you type meanwhile;
  queries that arrive live are still answered.
- **`terminal_exec` no longer types into a program that holds the terminal.**
  A command was written into the session terminal whether the shell was at
  its prompt or not, so a pager left open, a server started in the background
  of the visible terminal, or a password prompt received it as input. It is
  now refused, naming the program. An agent can still type a line into a
  program it started there on purpose (a Python prompt) by saying so
  (`to_job`), but never into a password prompt such as `sudo` or `ssh`, even
  one further along a pipeline (`cat x | sudo tee f`).
- **`terminal_exec` waits for a command to finish.** It returned at the first
  0.7 s of silence, so a command that starts slowly — a test run after a few
  quick `git` lines — came back without its results, and a second call was
  needed to read them. It now waits until the shell is back at its prompt (on
  macOS and Linux), and when a command still holds the terminal at the time
  limit, the note names it: a pager or a prompt waiting for input.
- **A reviewer writing down its findings no longer cancels the executor's
  phase vote.** Review notes in a `<phase>-eyes` document used to count as a
  change to the work, so the executor had to vote again each time, and
  reviewers kept findings in the chat to avoid that. The notes now withdraw
  only the reviewer's own vote, and a line in the chat says that notes landed.
- **A reviewer's document write can no longer land in the executor's phase
  document.** Writing to `plan-eyes` (or to `plan`) without naming the phase
  appended the review into the executor's plan while reporting that it had
  written `plan-eyes`. Such a write now always goes to the reviewer's own
  document, and an executor's write to a reviewer's document is refused.
- **A phase vote is refused when the state of the work cannot be read,**
  instead of being cast on an empty state that every other vote would match.
- **Agents are no longer told to add a co-author trailer your policy
  forbids.** The claude CLI instructs every agent to end commits with one;
  when your commit policy forbids it, bot-hq now switches the CLI's
  attribution off for that session, so the instruction never reaches the agent.
  A policy that does not forbid it changes nothing.
- **An agent's background helpers are no longer cancelled while another
  participant holds the turn.** A helper's messages arrived on its parent's
  output and read as the parent starting a turn of its own, which 1.0.8 stops
  while someone else holds the turn — and that stop cancelled every helper the
  parent had running. Helper messages are now recognised and kept out of the
  chat, and a self-started turn is not stopped while the agent still has
  background work running; a notice says why instead.
- **A helper's messages no longer appear in the chat as the agent's own words,**
  and no longer replace the agent's context-meter reading with the helper's.
- **A plugin sending to, or waiting on, a session that was closed gets a clear
  "closed" error** instead of "no live session", which a plugin could not tell
  from a passing failure. The session's history stays readable.
- **A participant that passes no longer marks its earlier phase votes as
  withdrawn.** Only the current round's ballots are retracted; the ones that
  carried an earlier phase change stay in the audit history as cast.
- **Context Library history says who changed what, and each entry holds only
  what it names.** Each agent write is now its own commit, named for the
  session and the kind of write (`cl: _globals/eod-tldr.md (hands, s-43584072,
  replace)`). Your own edits used to ride the next agent's snapshot under that
  agent's name; they now get a commit of their own first, and a save from the
  app's editors is committed as yours straight away. The reply to a write says
  which lines it changed. Two writes to the same file can no longer interleave
  between reading it and writing it.

### Security

- **Two development dependencies of the telemetry worker were updated**
  (Dependabot #7 `source-map-js` 1.2.1 → 1.2.2, #9 `undici` and `wrangler`).
  The worker under `packaging/telemetry-worker` is deployed on its own and is
  not part of the app; nothing bot-hq ships was affected.

### Deferred

- **Tailwind CSS 4** (Dependabot #8): a migration to its CSS-first
  configuration, not a version bump — its CI is red on all three platforms.
- **The design-system consolidation** the 1.0.9 UI survey found: one button
  face, one input and switch, one dialog shell, the participant palette and
  greys, the type scale, spacing and radius tokens, icons for glyphs, a
  Settings page wrapper and the chat's typography — a visual pass of its own.
- **Collapsing the "review notes written" notice** (one chat row per reviewer
  note, up to 30 a session): kept, because it is how the executor learns to
  read the notes.
- **Windows:** a Terminal-tab shell that has exited can still look alive
  (ConPTY delivers no end-of-file); `terminal_exec`'s screen-size reply with
  no Terminal tab mounted; child-process reaping through a Job Object. The
  console-window change is checked by CI over pipes only — the launch, the
  absence of console flashes and a hook printing in a terminal are the
  Windows-machine checks in `docs/WINDOWS-TESTING.md`.
- **glib 0.18** (RUSTSEC-2024-0429), pinned by Tauri's GTK3 stack on Linux —
  unchanged from 1.0.8.

## [1.0.8] — 2026-09-27

Stray turns, secrets in what bot-hq stores (F10), and two dependency
advisories (sessions s-02101415 and s-5482dfff). No migrations. F10: every
row an agent writes is stored with its secrets redacted; what you type stays
as you wrote it. Where and why: ARCHITECTURE.md §Secret redaction.

### Fixed

- **A second self-started turn in a row no longer takes an old turn
  number.** claude-code starts a turn by itself when a background task it
  ran finishes — a push that waited on your approval, for one. The first
  such turn, completing unbound, wiped the number the next one is checked
  against, so a second in a row bound itself to a retired turn and kept it
  through the ring's later deals; the halt that ended it was then reported
  as an error.
- **An errored turn's notice no longer says its text was lost.** Everything
  a turn writes is in the chat before the turn ends; the notice now says the
  turn ended in an error, quotes its last line, and points up at what it
  wrote.
- **A participant still orienting when boot times out stays out of the ring
  until it is ready.** Boot's timeout notice promised "the rest join the
  rotation as they finish", but the ring dealt them anyway: their
  orientation was cut short and reported as a turn while their real turn
  ran beside the next holder's. The ring now passes over them — in the
  rotation, for a mention, and for a typed message's interrupt — and deals
  them as soon as they report ready. When everyone else has voted done or
  passed, it waits for them with a notice instead of re-dealing a finished
  participant or yielding on a false "every participant passed".

### Changed

- **A self-started turn is stopped while another participant holds the
  turn.** A background task waking one participant mid-lap no longer leaves
  two working at once: the turn is stopped with a notice, and the
  participant acts on what the task reported at its next turn. A commit,
  push or migration in flight is never cut — the stop waits for it, and is
  skipped if it runs long. With nobody else busy, as when the session is
  waiting on you, nothing changes.

### Security

- **Everything an agent writes is stored with its secrets redacted, from now
  on**: chat messages, host notices, tray questions and options, session docs,
  findings, feedback reports, search queries, the violations log, halt reasons,
  text a plugin sends in, and agent writes to the Context Library. Each secret
  becomes `[redacted: <what>]`; rows stored before this stay as they were.
- **What you type is kept as written** — the composer, a staged message, a
  free-text tray answer or rejection reason, a custom doc you save, and your
  edits in the Context Library tab — since you may be handing an agent a token
  on purpose.
- **A gated command is kept as written**, as a recorded exception: it runs
  exactly as written, and the approval card shows exactly what will run.
- **An agent is told when its write was stored with markers** (a Context
  Library write or a session doc), and an edit that quotes a secret the file
  holds only as its marker is told to match the marker.
- **A secret a command printed is no longer stored in plain text.** Tool
  output and every string of a tool call's input are redacted before the
  row is stored — each self-identifying secret becomes `[redacted: <what>]`
  — and the row stays valid JSON. An approved command's output is redacted
  before it reaches the chat, so the agent that asked and its peers never
  receive the secret (a command the Tool Gate runs without asking returns
  its raw output to the agent, as a plain command does; only the stored copy
  is redacted).
- **A Laravel Sanctum API token is recognised as a secret** (the shape of
  the Laravel Cloud token printed on 2026-09-04), in redaction and in the
  Context Library push check. AWS's documentation example key is not.
- **An outward publish whose body carries a secret is refused**, whoever
  is reviewing — including a session with no reviewer and an approved
  reviewer override. Only published content is scanned; a secret in a
  request header is not.
- **rustls 0.23.45** — RUSTSEC-2026-0285 (TLS 1.3 handshake messages
  accepted across encryption levels). bot-hq is a TLS client only.
- **react-router 7.18.4** — an open redirect through a backslash in
  `<Link>`/`useNavigate`, and constructor injection in `deserializeErrors`.
  The app renders nothing on a server; `npm audit` now reports no runtime
  vulnerabilities.
- **The telemetry worker's deploy tooling** (wrangler, sharp and, through
  wrangler, miniflare) moves past three high advisories (Dependabot #6). The
  worker has development dependencies only, so nothing deployed changes.

### Deferred

- **glib 0.18** (RUSTSEC-2024-0429, an unsound `VariantStrIter`) is pinned
  by Tauri's GTK3 stack on Linux; Dependabot's security update fails on
  every run until Tauri moves to gtk-rs 0.20.

## [1.0.7] — 2026-09-25

Fixes for the accumulated agent-feedback queue (items #10–#45, sessions
s-84c59f27 and s-bdc7d2de). Four migrations apply at the next launch: 0083
(`findings.gate_id`), 0084 (`session_tray.body_sha256`), 0085
(`session_tray.run_refusal`) and 0086 (the Pause snapshot on
`cancel_events`).

### Fixed

- **A body only the executor had handled no longer counts as reviewed.**
  The outward-publish coverage check searched every row, including the
  executor's own tool rows, which no reviewer ever receives — a body merely
  written with a tool parked for your approval as if reviewed. Coverage now
  reads only the rows the reviewer's backlog delivered, clamped at the
  200 KB wire cut, and a publish that parks on prior review says so in the
  chat, naming the covering row (feedback #40).
- **A reviewer's blocking finding can name the publish it vetoes.**
  `flag_finding` takes an optional `gate_id`: a queued publish's id
  withdraws only that one, `"none"` withdraws none, and no id keeps the
  withdraw-everything default. Only open findings veto; a publish withdrawn
  by a finding is re-reviewed rather than re-parked on its old coverage;
  while a targeted finding is open, re-issuing the exact command is refused
  unless its body file changed; and the withdrawal notice no longer tells
  the executor to clear an unrelated finding first (feedback #42/#43).
- **Every outward body form reaches the reviewer.** Release notes
  (`--notes-file`, `--notes`), `gh api` fields read from a file, curl data,
  gist files, `-b` and `--body=` are extracted per `gh` subcommand and for
  curl; bodies that cannot be read up front — computed by the shell, read
  from stdin, written by the same command, `pr create --fill`, templates,
  unknown file flags — are refused instead of parking as content-free. The
  outward check also sees through env prefixes, `env`/`command`/`sudo`,
  `sh -c`/`eval`, scripts fed to a shell, command substitution, grouping
  and wrappers such as `timeout`, `xargs` and `find -exec` (feedback #35).
- **A reviewer that goes down no longer strands queued publishes.** The
  down-reviewer refusal comes before "already queued", and approving
  `override_reviewer_block` releases queued publishes to you as their own
  cards marked unreviewed — except any the reviewer had vetoed, which are
  withdrawn. The override prompt now says it also waives publish review
  (feedback #32).
- **An approved publish whose body file changed after review does not run.**
  The body files are hashed when a publish parks or queues and re-hashed at
  your Approve; a change or a missing file refuses the run with a chat row,
  and `gate_status` reports "approved but NOT RUN" (feedback #22).
- **`gate_status` says RUNNING** while an approved command is still
  executing, instead of "output delivered" (feedback #15).
- **The approval card shows why a command was gated** — the matched keyword
  and its column, and a prior rejection — on the card face, including for
  queued publishes (feedback #29).
- **A blocked push says why.** A 30-minute approval timeout now says the
  card is still live and not to re-issue the push; a token mismatch names
  the build mismatch; only an unreachable app says "not running"
  (feedback #36).
- **Context Library writes keep a real rollback point.** Content a CL file
  held that never reached git is committed alone before a write replaces
  it; if that snapshot fails, the write is refused. "Nothing to commit" is
  decided by git, a failed commit is reported as a failure, library git
  ignores signing config and repo hooks, and writes are serialised
  (feedback #27/#28).
- **The close-out staleness sweep reports stale references, not
  vocabulary.** Words count as retired terms only when backticked or
  code-shaped; filenames and anchored paths count; CL files deleted or
  renamed during the session are swept for; files the session wrote are
  skipped for words only; a restored term is dropped (feedback #21/#38).
- **`cl_rescan` reports rows it found already current** (`unchanged`), and
  says the file watcher keeps the index current (feedback #20/#24).
- **A message sent while the agents are booting waits for boot to end, and
  READY comes first.** Staged or typed, a plugin's first prompt, or Resume —
  anything that arrives during boot is held until every participant has
  oriented, instead of dealing a turn nothing could complete. READY is posted
  before the message box unlocks and before the held message goes out, and it
  says the message goes out now rather than asking for a task. A typed Send
  during boot no longer interrupts the agents' orientation, and boot counts
  each participant once, so one that answers twice cannot end boot early
  (feedback #10).
- **A merge commit is screened for its own lines only.** While a merge is in
  progress, the pre-commit content scan checks only the lines new to every
  parent — conflict resolutions and new text — so a forbidden word someone
  already committed on the other branch no longer forces `--no-verify`; the
  post-commit check follows the same rule. The commit-message check is
  unchanged, and a configured external diff tool can no longer blank the scan
  (feedback #39).
- **Dashboard cards and the notification bell show every kind of wait.**
  An approval waiting, a halted session ("halted — your move", with its
  reason) and questions are each named on their own, where before only
  questions showed; a temporary halt shows a muted "wakes 14:05" until its
  wake time passes.
- **Dashboard cards can now be swapped.** Dragging one card onto another
  swaps them — the drag now runs on pointer events, since the app window
  never delivered the browser's own drop event — and a plain click still
  opens the session.
- **A participant colour you pick is yours alone.** Picked hues leave the
  rotation, the new-session dialog marks a colour another participant picked
  as taken, and two participants that would display the same name are
  numbered at creation — "Reviewer", "Reviewer 2" (feedback #11/#12).
- **Error halts give advice for the error they saw.** Only a context
  overflow advises a fresh session; an upstream failure says the retries
  are spent; an unknown cause says so. A failed turn with no text reports
  the result's subtype and HTTP status, a refused connection is retried,
  and the banner counts the participant's error halts and its last clean
  turn (feedback #17/#18/#19).
- **claude-code's own error text is a notice, not the agent speaking**, and
  so are the retry supervisor's notes (feedback #17).

### Added

- **Custom session docs keep their earlier versions**: a replace archives
  the previous body as `slug@n` (the newest 10 kept), and
  `session_doc_read` takes `grep` and `lines` for a selective read; archives
  stay out of an agent's `session_doc_search` unless asked for
  (feedback #37).
- **A run of passes is one compact chat line** — the `pass_turn` call and
  result rows are hidden and consecutive passes read "passed — A · B"
  (feedback #13).
- **The starter Tool Gate gates history rewrites** (`git filter-branch`,
  `git filter-repo`, `git reflog expire`, `git gc --prune`).
- **A long turn says it is working.** The composer's status line reads
  "HANDS is working · 12m · 37 tools" (taken from the chat, so it survives
  a reload mid-turn), a staged message shows that it lands when the turn
  ends, and a turn past twenty minutes posts one row saying so and that
  Pause interrupts it (feedback #44/#45).
- **A Context Library write warns when another session wrote the same file
  in the last fifteen minutes** (feedback #44).
- **Pause records what the turn was doing.** Pressing Pause posts a row
  such as "Paused while hands held the turn (23m 10s in): 1 tool running
  (Bash, started 4m 02s ago); last activity 3m 52s ago", and the cancel
  record keeps the same facts for later diagnosis (feedback #44).
- **The footer shows which build is running.** "bot-hq v1.0.6 · 9bb7e53"
  replaces the old copyright line, with the build profile, program file,
  build time, data folder and database version on hover. A "restart
  pending" chip appears when the program file changed since launch — the
  git hooks already run the new one — and "rebuild needed" when it is gone;
  "N working" counts the sessions a relaunch would interrupt.

### Changed

- **The Tool Gate settings copy states the snapshot rule**: a session
  copies the global list when it spawns (feedback #33/#34).
- **The universal rules teach the shell traps** that produced false checks:
  a native claude-code's `find`/`grep` wrappers, zsh's `"$r:path"` modifier,
  unquoted globs, and a pipeline's exit status (feedback #41, #27/#28).
- **The frontend builds with vite 8, vitest 5 and @vitejs/plugin-react 6**
  (supersedes Dependabot #4). The build target stays at the old browser floor,
  so older Linux webviews keep loading the app, and Node 22.12 is now the
  minimum.
- **Release builds stamp their commit**: `./start --release` and the release
  workflow pass it to the build for the footer; the signing guide now says to
  uncomment only the `APPLE_*` lines of the workflow's live `env` block.

## [1.0.6] — 2026-09-09

The first release built from the public repository,
[`gregoryerrl/bot-hq`](https://github.com/gregoryerrl/bot-hq). The
repository starts from a single commit; development history before it stays
in a private archive, and this changelog is the public record of it. No
feature changes — the release exists so that the public tree, the published
bundles and the update check all describe the same source.

### Changed

- **Two migration comments are worded neutrally**, and the app repairs the
  checksums of installs that applied the earlier wording. sqlx refuses a
  database whose stored digest for a migration differs from the one the
  build embeds, so a reworded comment alone would have stopped every
  existing install at launch; the repair that already brought Windows'
  CRLF-stamped databases forward now recognises the superseded digests too
  and rewrites them before the migrator runs. A digest it does not recognise
  still fails, as before.
- **The universal rules' halt-reason example**, a test fixture and two
  archived planning documents no longer name a specific hosting platform or
  project.

### Removed

- **Unused captured fixtures** under `docs/stream-json-samples/`;
  `docs/stream-json-events.md` documents the schema, and no test loaded them.

### Fixed

- **The release workflow attaches the bundles it built.** 1.0.5's run
  reported success with an empty draft release: the two-job shape
  introduced in 1.0.5 downloads every platform's artifact into one
  directory, where `upload-artifact` had rooted each at `target/`, so the
  attach step's flat globs matched nothing and `fail_on_unmatched_files`
  was off. The globs recurse now and an empty match fails the job. 1.0.5's
  four bundles were attached from the run's artifacts by hand, with their
  checksums recorded in the release notes.

### Security

- Bundles are unsigned, as before; the checksums in each release's notes
  are the only integrity signal. The in-app update check only notifies —
  it never downloads or installs — so verify a download against them
  before opening it.

## [1.0.5] — 2026-09-06

The hardening release. A security sweep of the repository and the running
app (2026-09-06) found no credential anywhere in the code or its history,
but it did find that the app's two loopback listeners trusted anything that
reached them. Everything below under **Security** closes that; the rest is
the week-35 friction work that was already queued, the Windows CI job
finally going required, and a handful of small fixes.

### Security

- **The signaling server refuses callers it did not spawn.** A session/agent
  pair with no secret registered used to be let through (an upgrade-
  continuity choice that no longer had a client), which meant any local
  process — or a web page that found the port — could invent a pair and
  reach the ungated tools, including the ones that click in the app's own
  window. It now refuses, and every route refuses browser-originated
  requests outright (the `Origin` / `Sec-Fetch-*` headers a browser cannot
  omit). Verified against the real claude-code client's request headers.
- **The hook routes need a per-launch secret.** The git pre-push and
  Tool-Gate hook subprocesses now present a token bot-hq mints at startup
  (`<data_dir>/.local/hook-token`, user-only); without it, the routes that
  park an approval card in your tray are refused — before, anything on the
  machine could park a card under an agent's name. The signaling address
  file is user-only now too. A hook binary older than the running app gets a
  401 whose text says which binary to rebuild.
- **The gateway proxy forwards only to gateways you configured.** The local
  proxy that normalizes requests for non-Anthropic gateways took its
  destination from the request itself; it now forwards only to an upstream a
  spawn resolved from your model settings, and refuses browser-shaped
  requests.
- **A plugin manifest cannot write outside its own directory.** On a URL
  install, `entry` is validated like every served path (no absolute path,
  `..`, backslash, drive prefix or percent-encoding), and the write site
  re-checks the joined path.
- **A content security policy on the main window**, and the web inspector
  is no longer compiled into release builds (`./start` keeps it for local
  runs). Verified live across the dashboard, a session, the terminal,
  settings and a plugin panel.
- **bot-hq's own git invocations ignore config-named programs.** The Apply
  diff, the untracked listing, worktree operations and the stale-refs scan
  run git with `core.fsmonitor`, hooks, external diff and textconv drivers
  disabled, so a repository delivered with a hostile `.git/config` runs
  nothing when a session merely opens it. (`.gitattributes` filters still
  run on checkout — disabling them would break Git LFS; a registered
  repository remains trusted code, see `SECURITY.md`.)
- **CI runs with read-only tokens and sha-pinned actions**; only the job
  that attaches release bundles holds `contents: write`; the Pages deploy
  skips itself while the repository is private.
- **The Context Library push scanner catches more shapes**: bare `sk-` keys,
  Google, Stripe, GitLab, Hugging Face and npm tokens, signed JWTs, an AWS
  secret key beside its config key, and the `.env.<stage>` / `.envrc`
  filenames it used to miss.
- **`SECURITY.md`**: how to report a vulnerability, and the trust boundary
  in plain terms.
- Dependencies: the one compiled `cargo audit` advisory (quick-xml, via
  plist) is closed; the non-breaking npm fixes are taken.

### Added

- **`cl_edit_file` — an in-place Context Library correction.** An agent
  that had to change three lines of a 38 KB file could only re-emit the
  whole file or append a correction 296 lines below the claim it replaced
  (feedback #30; ~60–70k output tokens spent that way in one session). The
  new tool replaces `expect_occurrences` (default 1) exact occurrences of
  `old_string` with `new_string` in an existing file, refusing and naming
  the count when it differs, behind every `cl_write_file` guard: traversal,
  the 1 MiB cap on the result, the >50 %-shrink refusal without
  `confirm_shrink`, protected `_globals` and agent-invisible files, the
  status-flip lint, the retired-term diff, the atomic write, the git
  snapshot (named in the reply), the index rescan, the close-out gate lift
  and the private-remote push. Same capability as `cl_write_file`
  (`write_context_library`); the parity oracle records it as a sanctioned
  divergence the user chose. `cl_write_file` also accepts `content_path` —
  an absolute path whose UTF-8 text is the body, capped at 1 MiB by stat
  before it is read — so a body built on disk is handed over instead of
  re-typed. The general rules, the tool descriptions and the close-out
  prompt now say: append for new sections, edit for corrections, a full
  replacement only for a restructure.

- **A participant's context passing 85 % and 95 % is announced in the
  channel.** Four of the seven dissected sessions ran the executor past
  92 % of its window with nothing in the channel saying so — the header
  pill is not something the user is necessarily watching, and "can you
  compact?" is not something bot-hq can act on. The pump now posts one
  system row per band ("⚠ hands's context is at 90 % (900000 of 1000000
  tokens) as of its last turn — the point to hand off to a successor
  session is near"), a state line about the named participant rather than
  an instruction to whoever is mid-turn. The latch ratchets and never
  lowers: an auto-compaction drops the meter but does not re-arm the row,
  so a session hovering at 95 % is told once, not every turn; a respawn
  starts over. A zero or missing window says nothing. The header pill's
  own colours (warn at 70 %, critical at 90 %) are unchanged.

### Changed

- **An outward publish the reviewer has not read is queued, not refused.**
  The 1.0.3 outward-review precondition refused an `action_gate` park on a
  `gh` / `curl` command until the reviewer had been dealt a turn and had read
  the exact body — teaching a two-turn ritual ("end your turn, then park on
  your next"). Measured over the seven client-project sessions of Aug 31 – Sep 5:
  83 refused attempts, one deadlock (#32 — each typed user message restarted
  the rotation at the executor, so the reviewer was never dealt), three idle
  nudges caused by the ritual, and a 25 KB issue body re-emitted into a
  session doc to count as delivered. A refused park is now a durable tray row
  with `status = 'queued'` (`session_tray.body_row_id`, migration 0080):
  bot-hq posts the body to the channel for the reviewer, summons them for the
  next turn, and flips the row to the user's `pending` card only after the
  reviewer's cursor has passed that body row — a blocking finding filed in
  between withdraws it instead, with a system row saying so. The same gate id
  carries through; `gate_status` reports `queued`. A queued row latches
  nothing and renders nowhere (the tray read carries an explicit status
  allow-list), counts as pending for the idle watchdog, is deduplicated on an
  identical re-issue, is re-summoned when a ring registers after a relaunch,
  and is named in the channel and withdrawn at close. Correctness refusals —
  reviewer down, empty or unextractable body — still refuse. The executor may
  halt while a publish is queued; the "end your turn bare" instruction is
  gone from the hook's and the tool's text, though the general rules keep the
  older ritual as a fallback until the mechanism is proven live.

- **An agent's `close_session` parks a close card instead of closing.** The
  tool was gated on the capability alone; "once the user approves the close"
  was prose, and two closes in the week of Aug 31 had no approval — one
  re-used an "if all green, reclose" given before a reopen ("reopening again,
  please don't close without my permission"), the other fired 90 seconds
  after "before you close, draft me a message". Now an agent close needs a
  user Approve on a close card given since the session was last (re)opened
  (`sessions.reopened_at`, migration 0081, compared with
  `COALESCE(reopened_at, created_at)`); otherwise it parks a `close` card in
  the gate slot — Approve closes through the ordinary close path (the
  close-out epilogue unchanged), Reject keeps the session open and tells the
  executor to keep working, the typed answer being the next instruction. The
  three close nudges collapse into that card's recap: the staleness sweep is
  demoted to a one-line advisory (every hit measured this week was
  vocabulary), the open-advisory count rides along, and the learnings-delta
  nudge stays as the one refusal on a session that wrote no CL delta — a
  close now costs at most two tool calls and one click instead of four
  calls. The UI Close button and who holds `close_session` are untouched.
  **If you have edited the HANDS role prose**, note that the matching prose
  change (migration 0082 — "call `close_session`; it parks the card") only
  reseeds a row that still carries a shipped seed byte-for-byte, so your
  customized row keeps the older "park `ask_user_choice("Close session?")`,
  then close" ritual and a close costs two clicks until you press reset to
  the shipped default in Settings → Roles (the tab already shows "Differs
  from the shipped default" on such a row) or paste the new paragraph in.

- **A reopen keeps the IPAV phase** instead of resetting it to nothing. The
  1.0.0 reset assumed a reopen "almost always starts a new task"; five of
  the six reopens in the dissected week came within ten minutes of the close
  and continued the same work, the roster never re-voted its way back, and
  the executor drew the "editing before Apply" nag on legitimate
  continuation edits. Recorded in the project CL's decisions log.
- **Every participant's prompt names its bot-hq session id** (in the
  participants section, with the note that the claude session id is a
  different string) — five CL clip files had cited a claude id prefix as the
  session because the id lived only in an environment variable.
- **`cl_write_file` reports its snapshot**: the reply carries the short sha
  of the library commit it took (the rollback point to record), says "no new
  snapshot" when the content was already there, and says "NO SNAPSHOT TAKEN"
  when versioning failed — a session had recorded a stale `git log` commit
  as its rollback point before a full-file replace because a write had
  never been snapshotted and nothing said so. Library pushes are serialised
  so two writes in one turn no longer race the remote ref.
- **Tool Gate refusals and approval cards name the keyword that matched and
  the column it hit**, so a destructive literal inside a grep pattern (a
  read-only verification) is recognisable as a data-string match at a
  glance — the match itself is unchanged. A re-parked command the user
  rejected earlier now carries that verdict on its card instead of reading
  as a first ask.
- **`cl_index_search` rows are slimmer and say how big each file is.** The
  boot call every participant makes was the one constant in the week's boot
  context (25–28 KB, 14 of 14 boots, ~490 bytes a row). Each row now carries
  `project`, `file_path`, `description` (capped at 160 characters), `bytes`
  (the file's current on-disk size, from a stat at call time — absent when
  the file is gone) and `updated_at` cut to whole seconds; `tags` only when
  the file has any; and `abs_path` only when the file is NOT at
  `<library>/projects/<project>/<file_path>` — every root-level `_globals`
  row and any project with a custom library path — so the resolved location
  agents once constructed wrongly is still handed over exactly where it
  differs. No row is dropped: the prompt's CL primer is 12 rows with 100-
  character descriptions and no `_globals`, so the boot call is not
  redundant with it. The tool description and the BOOT text now steer
  toward `cl_retrieve` for anything not needed end to end, stated as a
  bytes-to-tokens conversion rather than a threshold.

- The GitHub repository is private as of this release (0 stars, 0 forks, 0
  watchers at the time). While it is, the Homebrew cask cannot download the
  DMG — install from the release page with `gh release download` — and the
  Pages site is down. Client engagements once named in eight files carry
  neutral labels now; two applied migrations (0039, 0080) keep a slug each
  in a comment, since applied migrations are immutable.

### Fixed

- **An approved gated command that is still executing no longer draws an
  idle nudge** — the watchdog counts it as pending until its output lands.
- **A discarded errored turn is announced** with one system row (who, the
  last error line, that the ring moved on) instead of persisting the error
  text as if the agent had said it and silently dropping whatever the turn
  was asked to do.
- **A model the claude CLI does not recognise no longer runs silently at a
  200k window.** A saved model can now carry "Claude CLI settings" (Settings
  → Models; `models.cli_settings`, migration 0079) — a JSON object bot-hq
  merges into every participant's `--settings` at spawn, reviewer included
  (the read-only posture never received a `--settings` argument before). Its
  first use is `modelOverrides`: the CLI takes a model's context window from
  its own catalog, so `claude-fable-5-1` on CLI 2.1.251 ran 40 minutes at
  200k and auto-compacted three times while the header showed 1M
  (2026-09-03). Mapping a model id the CLI knows to the new one restores the
  real window; a role's own Claude-config override still wins on any key both
  set, and a row that is not a JSON object is refused at save and ignored at
  spawn so the Tool-Gate hook riding the same argument can never be lost.
  Companion: the pump now compares the CLI's reported window with the
  registry's and posts one channel notice naming both numbers and the fix
  when they disagree by more than 20 %, and the CLI's own
  `unrecognized_model` stderr line is logged at WARN.

- **The Windows CI job is required.** Its only failures were the five
  ConPTY-bound terminal tests (now ignored on Windows by name, with the
  reason in the attribute) and two tray tests racing a 20 ms sleep (now
  awaiting the call they were waiting for) — so a red Windows job means
  something.
- **A chat link to a claude-code tool result opens in the viewer.** The
  files claude-code spills to `~/.claude/projects/…/tool-results/` for this
  session's own participants are viewable; nothing else under `~/.claude`
  is. Every viewer root now has a rule for what stays hidden below it — the
  repository's `.env*`, `.git/`, key and credentials files are refused while
  `.github/`, `.gitignore` and the like stay viewable.
- **`cl_stale_refs` reports 4 claims on this project's library instead of
  25**: the dated round files count as history, and a symbol whose
  "deleted"/"renamed" sits on the next wrapped line is read as retired.
- The hook body quotes the bot-hq binary path on Unix, so an install under
  a path with a space no longer breaks every hook.

### Deferred

- Enforcing `Content-Type: application/json` on the signaling server (logged
  only this release; the observed client always sends it).
- Gating the `webview_*` tools behind a capability (a parity-oracle decision
  for the user; with fail-closed auth they are reachable only by registered
  agents).
- `react-router-dom` 7 (an open-redirect advisory with no reachable sink in
  a Tauri webview; the fix is a major bump) and the vite 7 / vitest 4 dev
  tooling majors.
- The history rewrite plus the GitHub Support ticket for the six immutable
  `refs/pull/*/head` refs — required before the repository goes public
  again; "scrubbed" is not "clean".
- The in-repo Homebrew cask (`packaging/homebrew/bot-hq.rb`) stays at 1.0.4:
  the tap cannot serve a private repository's release assets, so there is
  no DMG checksum to record. Bump it and copy it to the tap when the
  repository is public again.
- macOS signing + notarization, the AppImage/RPM work, Windows child-process
  reaping and the ConPTY EOF path — unchanged from 1.0.1's list.

## [1.0.4] — 2026-09-01

The work-scope release: sessions kept losing the thread between days — each
one re-interpreting what the project was actually working on, with the
knowledge living in voice calls, chat scroll, and post-hoc reconstructions.
This release gives every project a durable, user-readable answer. It is also
the first tagged release since 1.0.2, so installed apps pick up 1.0.3's
review-layer work with it.

### Added

- **Per-project `focus.md` — the work-scope knowledge base.** A project CL
  may now carry a `focus.md` holding the work scopes currently in flight —
  one section per open scope (a project can run several at once): what is
  actually being worked on plus the absolute truths established about it,
  each with its provenance (what was measured, when, and as which identity),
  written to be read by the user directly, not as agent shorthand. When it
  exists, its whole body rides every participant's system prompt at
  spawn — reviewer included, since scope-watch is now a named review
  dimension; when it doesn't, the prompt carries a one-line creation trigger
  instead. The universal rules gained the full discipline: open a scope's
  section at the Plan boundary (defaulting to opening one when a scope's
  length is unknown), append truths as you learn — each entry naming its
  scope, corrections opening with line-start `SUPERSEDES:` markers —
  reorganize only at a Plan boundary, and clear PER SCOPE once that scope
  settles (graduate its residue to the project CL, remove its section,
  `confirm_shrink: true`; the file survives for the scopes still open) —
  never at close-out, where writers are context-poorest. Oversized bodies
  render head + tail around a loud truncation marker (the tail carries the
  newest truths), and a size or supersession-density advisory schedules the
  reorganize. Distilled from the 2026-08-31 client-project session dissection,
  where the scope's knowledge lived in a voice call and a post-hoc
  reconstruction.

## [1.0.3] — 2026-08-27

The review-layer release: a full-day dissection of why agent errors were
reaching the user found the turn ring silently starving the reviewer in 49%
of two-participant sessions (137 flagged gaps, worst 478 minutes, always the
reviewer's side), a review channel with no reverse direction, and advisory
findings dying undispositioned at close (92%). Everything here follows from
that diagnosis, and the fixes were field-verified live before release: the
same session shape that starved its reviewer for 97 minutes in the morning
dealt it within one second, all afternoon.

### Fixed

- **Tray and gate answers no longer reset the turn rotation to the front.**
  Every approval used to re-deal the executor, so an executor chaining gate
  parks starved the reviewer of turns entirely — both errors that shipped to
  GitHub from the measured session went out inside such a window. A typed
  message still resets (the user steering); an answer releases the ring and
  steps onward from the anchor, so the participant after the asker is served.
- **Anti-starvation backstop:** on every user-row deal, any active
  participant sitting on 10+ undelivered peer texts is served one pre-empting
  turn through the summons queue — covers the typed-message-chain shape the
  root fix cannot.
- **Phase-doc routing keys on reviewer shape** (`file_finding` without
  `edit_files`), so granting an executor `file_finding` — the reverse review
  channel — no longer reroutes its I/P/A/V docs into the reviewer co-doc slot.
- **Chat file links no longer point at paths quoted inside command text.** A
  path inside a quoted query, grep pattern, or pasted output became a
  clickable candidate the viewer then refused; bare-path extraction now
  qualifies whole shell words only.

### Added

- **Outward-publish review precondition:** a gated `gh`/`curl` command may
  park for approval only after the session's reviewer has been *delivered*
  its content (full-body match, file or inline; content-free mutations check
  the turn timeline instead). The refusal teaches the two-turn ritual; a
  solo roster skips the check loudly; a downed reviewer is escaped by the
  existing user-approved override; an unchanged body re-parks after a reject
  without re-review.
- **Starvation visibility:** the session roster shows an amber
  `N unread` chip when a participant crosses the summons threshold — computed
  backend-side from the scheduler's own constant, so the UI and the ring
  cannot disagree. 137 flagged gaps went undiagnosed because a starved
  reviewer was indistinguishable from a quiet one.
- **Open advisory findings surface at session close:** `close_session`
  lists them once before proceeding (never blocking), and the findings
  banner counts them while the session runs. Field-verified at first
  contact: all 7 of the measured session's advisories were dispositioned in
  the final minute instead of archiving silently.
- **"Set all" on Gated Commands** (global Settings and the session gear):
  one control flips every keyword row between Gate and Auto-allow.
- **HANDS role guidance for the reverse review channel** (suggested-pair
  prose): when the role holds `file_finding`, prefer advisory severity for
  reviewer-directed findings — a blocking finding the executor files gates
  its own commits.

## [1.0.2] — 2026-08-26

Hotfix for the Windows upgrade path. The items 1.0.1 deferred "to 1.0.2"
(PTY death, DSR responder, the Windows CI job going required, AppImage
de-bundling, Job Object reaping, macOS signing) are untouched here and carry
to the next release.

### Fixed

- **Windows: upgrading from any 1.0.0-rc / 1.0.0 install no longer exits at
  launch** with "migration 1 was previously applied but has been modified".
  Those builds came off a CRLF checkout and stamped CRLF migration checksums;
  1.0.1 embedded the same migrations with LF endings and refused every
  upgraded database within a second, before any window (fresh installs and
  macOS/Linux were never affected — no migration had changed). Migration
  checksums are now line-ending independent, and a database stamped by a
  CRLF build is repaired in place on first open (one INFO log line names the
  rewrite). One-way: once this build has opened a database, 1.0.0 and
  earlier Windows builds refuse it with the same message — do not roll back
  past this release after upgrading.
- **Windows: untouched HANDS/EYES no longer show "Differs from the shipped
  default"** on installs upgraded from a 1.0.0-rc / 1.0.0 build. Those builds
  stored the role prose with Windows line endings, so the Roles tab compared
  it against the shipped default and found every line changed — offering a
  diff of the whole prose and a Reset that rewrote all of it — when nothing
  but the line endings differed. A one-shot migration normalises the stored
  prose (the roles' edit timestamps do not move), and the comparison and the
  diff now ignore line endings.

### Added

- **A native error dialog when bot-hq fails before its window opens** — a
  data-dir problem, a failed migration, "bot-hq is already running" from a
  second launch, a port that will not bind. It carries the full error chain
  and names the log directory (saying so when logging had not come up yet);
  the same text goes to the log at ERROR level and, as before, to stderr
  with exit code 1. Skipped on a non-interactive Windows window station
  (service, OpenSSH session, non-interactive scheduled task — a message box
  there would block unseen) and when `BOT_HQ_NO_STARTUP_DIALOG=1` is set
  for headless or scripted launches.

## [1.0.1] — 2026-08-26

### Fixed

- **Windows: approved gated commands actually run.** The Tool Gate resolved no
  shell in a GUI process (`sh` is not on PATH), so every *approved* command
  failed with "program not found" — confirmed in the shipped 1.0.0 build. The
  gate now resolves its shell from Git-for-Windows.
- **Windows: agents spawn with the user's MCP servers.** `HOME` is unset on
  Windows, so user-level config paths resolved to nothing and agents silently
  got zero user MCP servers; panic telemetry also hashed paths unredacted. A
  portable home resolver (with a standing guard test) replaces every direct
  `HOME` read.
- **Windows: `terminal_exec` submits with a carriage return** (consoles ignore
  a bare LF). Known limit: if the Terminal tab was never opened, the ConPTY
  startup query has no responder and the tool can still stall — deferred with
  the PTY work below.
- **Windows: Context Library keys are forward-slashed everywhere**, with a
  one-shot in-place migration for databases written before the fix.
- **Linux: the AppImage opens a window on modern Mesa** via
  `scripts/install-appimage-linux.sh`, which strips the payload's stale
  Wayland client libraries (the underlying packaging defect — the AppImage
  still bundles them — is deferred; see below). The silent no-window failure
  is documented in `docs/FEDORA-LINUX-COMPAT.md`.
- **Linux: spawned processes no longer inherit the AppImage's environment.**
  The launcher's `LD_LIBRARY_PATH`/`PYTHONHOME`/etc reached every child, which
  broke host `git` over HTTPS, `curl`, `python3` and made `gsettings` return
  wrong answers inside sessions. A structural scrub (`src/appimage_env.rs`)
  drops payload-rooted entries at all four spawn sites; source builds are
  untouched.
- **Linux: native controls (dropdowns, scrollbars) render dark on dark
  desktops** — `:root { color-scheme: dark }`, measured against a forced
  light GTK theme with two independent probes.
- **`webview_screenshot` works off macOS.** It hardcoded
  `/usr/sbin/screencapture` on every platform (and its error text pointed at
  a macOS settings pane). Now platform-gated: macOS `screencapture`; Linux
  tries Spectacle → grim → ImageMagick → gnome-screenshot; Windows returns an
  explicit unsupported error.
- **Chat-stream file viewer opens `~/...` paths and Context Library files.**
  Tilde paths were treated as repo-relative (ENOENT with a misleading
  message), and the library was outside the viewer's allowed roots. Dotted
  entries under the library (`library/.git/**`) stay unreadable. Limit: a
  project whose CL lives at a custom `cl_path` outside `~/.bot-hq/library` is
  still outside the viewer's scope.
- **Windows notifications: the app can now tell you they're off.** The
  Settings test button reads the `ToastEnabled` master switch (the one signal
  that carries information — the plugin's permission API is a compile-time
  constant on desktop) and warns when Windows has toasts disabled OS-wide.

### Added

- **Starter safety defaults, offered once** (mirrors the roles offer): a
  basic Tool Gate keyword list (destructive commands only — `rm -r`, `sudo `,
  disk writers, `git reset --hard`, `git clean -f`) and a basic general
  policy (`push_gate: ask`, `force_push: blocked`, empty commit word-list
  with commented examples). Offered on fresh installs and on upgrades that
  never wrote the config file; an existing config suppresses its offer and is
  never overwritten (asserted byte-identical). Cards on Settings → Tool Gate
  and Policy; a dismissible Dashboard banner deep-links to them. Note: the
  escalation keyword also catches `sudo dnf` / `sudo apt` — edit the list to
  taste; and a project policy cannot relax `push_gate` back to `auto` (use
  the session's gear toggle).
- **New Context Library projects seed three structured starters** —
  `conventions.md`, `notes.md`, and (new) `decisions.md`, with section
  headings instead of one-line stubs.
- **Reopening a session says when no learnings delta was recorded** for its
  project, softly (an interrupted close and a deliberate write-nothing are
  indistinguishable on disk). In practice the note is rare on actively-worked
  projects: any CL write for the project since the session began counts.
- **Fail-loud webview startup watchdog**: if no page finishes loading within
  30s the app says so on stderr, in the log, and as a `webview_launch_failed`
  diagnostics event — the 1.0.0 Fedora failure produced no text at all.
  Startup only: a webview that loads and later dies is not covered.
- **Role prose view-diff and reset-to-default** against the shipped example
  pair (the 1.0.0 release-notes promise). Reset fills the editor; you still
  save.
- **CI test jobs** (`.github/workflows/test.yml`): `cargo test` + the
  frontend suite on ubuntu-22.04 and macOS as required jobs — no CI ran any
  tests through 1.0.0. The Windows job runs the full fail-closed suite but is
  advisory (`continue-on-error`) until the five known ConPTY failures are
  fixed or named: **the first Windows run of this workflow names the failing
  tests — annotate them by measured name, then flip the job to required**
  (tracked under Deferred below).

### Changed

- `PLAN.md` and `PROGRESS.md` are retired — 1.0.0 closed the build-out. This
  changelog carries what changes per release; `ARCHITECTURE.md`/`CODEBASE.md`
  say what bot-hq is and where things live; git history carries the rest.
- Telemetry/watchdog call-site guard tests scan only uncommented lines — a
  `//` comment-out now fails them. Narrower hole, not closed: a `/* */` block
  would still pass.

### Deferred to 1.0.2

- **Windows Terminal-tab PTY death** (an exited shell looks alive; ConPTY
  delivers no EOF) and the **DSR responder** for `terminal_exec` without a
  mounted Terminal tab — needs live Windows mileage.
- **Windows CI job → required**, once the first run on main names the five
  failing tests and they are annotated by measured name.
- **AppImage de-bundling** (stop shipping `libwayland-*` + `libepoxy`) and/or
  an **RPM** — the bundled-WebKit-vs-host-libstdc++ crash cannot be fixed
  from this repo and is the third independent argument for a distribution
  package.
- **Windows child-process reaping** via a Job Object (new unsafe FFI — lands
  only behind the Windows CI job).
- **macOS signing + notarization** — consciously deferred by the user at
  1.0.0 and again here (Gatekeeper banner-only by choice). The how is in
  `docs/SIGNING.md` (cert → repo secrets → uncomment the workflow's `APPLE_*`
  env); doing it removes the right-click-Open friction and unblocks a future
  auto-updater.

## [1.0.0] — 2026-08-25

First public release: the agent harness — sessions with user-defined roles,
IPAV phase discipline with per-phase documents, the two-layer policy
enforcement (MCP tools + git hooks), Tool Gate approvals, Context Library
with indexed retrieval, session terminal, plugin runtime, opt-in diagnostics,
and the packaged installers (macOS universal `.dmg`, Windows NSIS `.exe`,
Linux `.deb`/AppImage) with the Homebrew tap.
