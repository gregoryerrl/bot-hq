//! **Layer 2 of an agent's system prompt — generated, never authored.**
//!
//! The design (§2) splits a spawned agent's prompt into three layers: core
//! rules (layer 1, `general_rules`), capability-derived rules (layer 2, here),
//! and the role's free-text prose (layer 3, `roles.description_prompt`). Only
//! layer 3 is stored on the role — migration 0044 says why in the schema
//! itself: *"a role must not be able to author rules that contradict its own
//! capability set."*
//!
//! Two rc3 decisions are implemented here.
//!
//! **D3 — the denials are generated from the ABSENT capabilities**, not
//! deleted and not hand-written. Reading design §2 literally ("lacks it → the
//! text is absent rather than misleading") deletes the explicit refusals, and
//! an agent then discovers each boundary by making a call that fails.
//! Hand-writing them is the drift §2 exists to prevent — CL
//! `learnings-2026-08-04` records *"a prompt can order a call a guard
//! refuses"*, three times in one session. Generating BOTH directions from one
//! `CapabilitySet` means this section and the tool gate never describe
//! different grants: both decode `session_participants.capabilities` with the
//! same [`CapabilitySet::from_json`], so neither can be talking about a set the
//! other does not have. The refusal `signaling::jsonrpc::gate_refusal` returns
//! is literally [`Phrasing::deny`], so an agent that trips a gate reads back
//! the sentence this section already gave it.
//!
//! **What that does NOT buy is that every line is enforced.** A capability is
//! only as binding as its enforcement site, and as of 2026-08-12 the seventeen
//! do not all have one:
//!
//! | | enforced where |
//! |---|---|
//! | every tool in [`capability::required_for`], `close_session` included (rc3 D16; `jsonrpc::PARITY_HOLD` is empty) | the tool gate, per call |
//! | `edit_files` | spawn: the child's permission posture + which MCP servers it inherits |
//! | `read_channel` | `session_history` calls; ordinary turn delivery remains instruction-carried |
//! | `post_channel` | `say` calls; a turn's own text remains instruction-carried |
//! | `run_bash` | described here only |
//!
//! The instruction-carried permissions are why the preamble in [`render`] tells the agent to
//! treat a refusal as binding rather than promising that the call would fail.
//! Wording it the other way would be the exact defect this module was written
//! against, pointed in the opposite direction.
//!
//! **D4 — peer names come from the live roster.** "Rain (EYES) can file
//! BLOCKING findings on your work" is a roster fact, not a constant. A session
//! with different or more participants has to describe itself truthfully.
//!
//! **A new `Capability` variant cannot silently go unmentioned.** [`phrasing`]
//! matches exhaustively, so adding one fails to COMPILE until its permission
//! line, its denial line and its third-person label are all written.

use super::capability::{Capability, CapabilitySet};

/// How one capability is worded, in all three places layer 2 needs it.
///
/// Held together in one struct, produced by one exhaustive `match`, so the
/// three can never be written for different capabilities or drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phrasing {
    /// Second person, listed under "You may". A phrase, not a sentence — the
    /// heading supplies the verb.
    pub grant: &'static str,
    /// Second person, listed under "You may not". Names the refused tool, and
    /// what to do instead when there is something else to do.
    pub deny: &'static str,
    /// Third person, used when describing a PEER's capability set.
    pub peer: &'static str,
}

/// The single source for every capability's prompt wording.
///
/// **This match is the compile-time guarantee.** It is exhaustive, so a new
/// [`Capability`] variant makes this file fail to compile until someone decides
/// what the agent is told when it holds the capability AND what it is told when
/// it does not. There is no arm that can absorb a new variant silently.
pub fn phrasing(cap: Capability) -> Phrasing {
    use Capability::*;
    match cap {
        ReadChannel => Phrasing {
            grant: "read the session channel — every message posted after your cursor is \
                    delivered to you",
            deny: "read the session channel — you are delivered only what is handed to you \
                   directly, so never reason about messages you did not receive",
            peer: "reads the channel",
        },
        PostChannel => Phrasing {
            grant: "post to the session channel — what you write on your turn reaches the \
                    other participants and the user",
            deny: "post to the session channel — nothing you write reaches the other \
                   participants",
            peer: "posts to the channel",
        },
        AskUser => Phrasing {
            grant: "ask the user a question with `ask_user_choice(question, options)` — it \
                    parks and returns at once; the pick arrives later, out of band",
            deny: "ask the user anything — `ask_user_choice` is refused for you; surface the \
                   question to a participant who holds it",
            peer: "asks the user questions",
        },
        ParkApproval => Phrasing {
            grant: "ask the user's yes/no on an action of yours with `request_approval(kind, \
                    action, question, options)` — it parks in the tray and blocks nothing; a \
                    command that must not run unapproved goes through `action_gate(command, \
                    require_approval: true)`, the gate that blocks",
            deny: "park an approval — `request_approval` is refused for you",
            peer: "parks approvals",
        },
        SupersedeQuestion => Phrasing {
            grant: "replace one of your own parked questions with `supersede_question`",
            deny: "supersede a parked question — `supersede_question` is refused for you",
            peer: "supersedes parked questions",
        },
        Halt => Phrasing {
            grant: "yield the session to the user with `halt(reason)` or \
                    `mark_awaiting_user(reason)`",
            deny: "halt the session — `halt` and `mark_awaiting_user` are refused for you; say \
                   you are blocked and let a participant who can yield do it",
            peer: "halts the session for the user",
        },
        CloseSession => Phrasing {
            grant: "close the session with `close_session`, once the user has approved the \
                    close",
            deny: "close the session — `close_session` is refused for you",
            peer: "closes the session",
        },
        ControlBotHq => Phrasing {
            grant: "act as the user's delegated controller through `app_control`; actions across sessions are attributed to you. The grant includes your own session's decisions and enforcement settings, and the project planner's native tasks in every project (action `native`). Use it only for the user's actual task; never claim your messages or decisions were written by the human. Revocation and human Pause still apply",
            deny: "control bot-hq or other sessions as the user — `app_control` is refused for you",
            peer: "holds delegated user-level control of bot-hq",
        },
        MessageSessions => Phrasing {
            grant: "send attributed peer text into another open session with `send_session_message(session_id, request_id, text)` and read its receipts with `session_message_status` — it lands as a host-origin notice naming you and your session, never as the user's words or a direction; it queues behind the target's turns, gates, Pause and halts, never starts a dormant session, and a session holding a controller takes it only after opting in; one message per target per minute, and three per target between two things your own user says in your session",
            deny: "message another session — `send_session_message` is refused for you; a session document or the user relays instead",
            peer: "sends attributed messages to other sessions",
        },
        FileFinding => Phrasing {
            grant: "file a review finding with `eyes_flag(severity, summary)` — a `blocking` \
                    one mechanically gates commit and push until it is dispositioned",
            deny: "file a review finding — `eyes_flag` is refused for you; raise the problem \
                   in the channel instead",
            peer: "files review findings",
        },
        ApproveFinding => Phrasing {
            grant: "approve a finding with `approve_finding`",
            deny: "approve a finding — `approve_finding` is refused for you",
            peer: "approves findings",
        },
        DispositionFinding => Phrasing {
            grant: "clear a blocking finding with `disposition_finding(finding_id, status, \
                    reason)` — the commit gate holds until you do",
            deny: "clear a blocking finding — `disposition_finding` is refused for you; one \
                   filed against your work stays until a participant who holds it resolves it",
            peer: "clears blocking findings",
        },
        OverrideReviewerBlock => Phrasing {
            grant: "request a reviewer-block override with `override_reviewer_block` — it \
                    parks an Approve/Reject decision for the user; the override takes \
                    effect only on their Approve",
            deny: "request a reviewer-block override — `override_reviewer_block` is refused \
                   for you",
            peer: "requests reviewer-block overrides (the user approves them)",
        },
        EditFiles => Phrasing {
            // No tool name, for the reason spelled out at `RunBash` below.
            grant: "edit files — creating them, changing them and deleting them, with whichever \
                    call your runtime's own tool list names for it",
            deny: "edit files — every write call your runtime offers is blocked for you; \
                   propose the change instead of making it",
            peer: "edits files",
        },
        RunBash => Phrasing {
            // **Names no TOOL, on purpose.** The original reason was that the
            // two runtimes spelled this one differently — claude-code exposes
            // `Bash`, the native loop exposed `run_command` — so naming the CLI
            // tool here promised one of them a call it did not have.
            //
            // rc3 D9 deleted the second runtime, and this wording deliberately
            // did NOT change with it. The rule now rests on the reason that was
            // always also true: layer 2 is GENERATED from a `Capability`, which
            // is a bot-hq concept, while the CLI's tool names are hand-written
            // into `prompts.rs`. Naming them in both places puts one rule in two
            // editable sources, which is the drift D3 exists to prevent — and
            // that is not hypothetical here: a merge in which one branch removed
            // the names from the constant while another removed them from layer 2
            // shipped an EYES briefing that refused three tools nothing named.
            // See `core::session::tests::role_deny_prose_removed_from_the
            // _constant_is_regenerated_by_layer_2`, which is what caught it.
            //
            // Also deliberately not "run any shell command". `RunBash` is one
            // grant with no read-only variant, while the spawn path can hand a
            // participant a `--disallowedTools` list that denies the mutating
            // forms (`build_read_only_disallowed_tools`). Wording the grant as
            // unconditional would make this section — which claims to be the
            // authority — overclaim against a restriction that really applies.
            grant: "run shell commands, within whatever your spawn's tool denies and the Tool \
                    Gate allow — your runtime's own tool list names the call and says how far \
                    it reaches",
            deny: "run shell commands — every shell call your runtime offers is blocked for you",
            peer: "runs shell commands",
        },
        GatedBash => Phrasing {
            grant: "route a Tool-Gate-blocked command through `action_gate(command)` for the \
                    user's approval — it parks and returns at once",
            deny: "route a gated command — `action_gate` is refused for you, so a command the \
                   Tool Gate blocks is simply unavailable; never reword one to slip past the \
                   gate",
            peer: "routes gated commands for approval",
        },
        WriteContextLibrary => Phrasing {
            grant: "write to the Context Library with `cl_write_file`, `cl_edit_file` \
                    and `cl_register_folder_description`",
            deny: "write to the Context Library — `cl_write_file`, `cl_edit_file` and \
                   `cl_register_folder_description` are refused for you; surface the \
                   correction in the channel instead",
            peer: "writes to the Context Library",
        },
    }
}

/// One other participant, as the roster knows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFact {
    /// Already composed by the display rule —
    /// [`participant_display_name`](crate::storage::participant_display_name),
    /// e.g. `EYES · Claude Opus 5`. Composed by the caller rather than here so
    /// the prompt and every other surface that names a participant share one
    /// implementation of that rule (rc3 D10).
    pub name: String,
    /// The per-session handle. This is what a user types to address the
    /// participant, and what distinguishes two participants that play the same
    /// role on the same model — their `name` is then identical by construction.
    pub slug: String,
    /// The peer's invite-time snapshot, so the section can say what to hand
    /// them without naming a tool they do not hold.
    pub capabilities: CapabilitySet,
}

/// Everything layer 2 renders from: one participant's own grants plus the rest
/// of the live roster.
///
/// Assembled at spawn from `session_participants` — never from an agent name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterFacts {
    pub name: String,
    pub slug: String,
    pub capabilities: CapabilitySet,
    /// The other ENABLED participants, in turn order.
    pub peers: Vec<PeerFact>,
    /// The bot-hq session id (`s-…`), rendered so an agent cites THIS id and
    /// not its claude session id: five CL clip files from s-571791b5 named
    /// "session `s-2cbcd173`" — the executor's `claude_session_id` prefix, a
    /// session that does not exist — because the id lived only in an env var.
    /// Empty = not rendered (older callers / tests).
    pub session_id: String,
}

/// `**HANDS · Claude Opus 5** (`hands`)` — the display rule's output, plus the
/// handle that addresses it.
///
/// The handle is carried because the name is not unique: two participants of one
/// role on one model render identically, and the slug is what tells them apart
/// (and what `@mention` parses).
fn titled(name: &str, slug: &str) -> String {
    format!("**{name}** (`{slug}`)")
}

const WRITE_CONTEXT_LIBRARY: &str = r#"
## Writing the Context Library

- Only write the delta at close for real learnings a future session needs. Save it before requesting the close card. These writes are direct and permanent without review. At most about five one-line NON-OBVIOUS discoveries (gotchas, inferred conventions, location pointers). Skip anything grep finds in seconds. Point to existing repo maps instead of duplicating them. No learning means no write or marker.
- To promote a session doc to the shared CL on user request use `cl_write_file(project, file_path, content)` with the full body or `session_doc: "<slug>"` in place of content for a byte-for-byte copy. That write is the promotion. This keeps traversal and size guards, atomic writes, snapshots and rescan.
- Use a descriptive path for a new file. `cl_write_file` creates missing parents inside the project root, refuses protected `_globals` system files, reindexes automatically and lifts the close-out gate without `cl_rescan`. Use absolute `content_path` for an on-disk body. Register a folder summary with `cl_register_folder_description(project, folder_path, description, tags?)`.
- Add to an existing file with `mode: "append"` and just the delta. It follows a blank line. Reserve default full replacement for restructuring. Always read its CURRENT body right before writing and keep existing content verbatim. Never drop it.
- Correct stale passages in place with `cl_edit_file(project, file_path, old_string, new_string, expect_occurrences?)` under the same guards. The exact count must match (default one) or the tool reports it without changing anything. See the focus exception below.
- Status words need same-turn evidence. Cite the message, merge or query beside the status. Without direct proof leave it pending and dated. Never infer resolution from adjacent events.
- Keep `decisions.md` append-only, preserve the user's voice and keep the library concise so the user can prune it in the CL tab.

### Maintaining focus.md

- At Plan create a missing section for substantive work from the plan, seeding the file if needed. Include scope, ⛔ exclusions, established truths and open questions with owners. Open one for work lasting beyond this session and whenever unsure.
- At phase boundaries append new truths immediately via `cl_write_file(mode: "append")`. Name the scope. Never reconstruct at close. Append corrections too with a line-start `SUPERSEDES:` marker naming the replaced claim. No bullet, quote or indent, or the advisory cannot count it.
- Fold entries and correction chains into clean per-scope sections by replacement only at Plan or during clearing, never at close-out as a general rewrite.
- Once a scope is merged and settled, move durable truths to `notes.md`, decisions to `decisions.md` and other knowledge where it belongs. Remove only that section and announce it to the user. Clear even a first-session scope if settled at close. Pass `confirm_shrink: true` for every removal because the shrink guard applies over 50%. Preserve remaining scopes. The last removal clears the file.
"#;

const ASK_USER: &str = r#"
## Question discipline — asking the user

- Use `ask_user_choice(question, options)` for a user decision that needn't stop work. Ask only what evidence, CL and policy cannot settle. Batch related choices into one question. Put costs and constraints in each option and include any competing peer proposal verbatim with attribution.
- Report progress in chat without checkpoint polls. If idle without direction, offer real options with your recommendation. When a menu would be guesswork have the halt holder yield for direction.
"#;

const PARK_APPROVAL: &str = r#"
## Requesting approval

Use `request_approval` for a tray decision on an action of yours, with your own answer labels. Wait for approval before that action. Use a blocking gate instead for production access or any command that must run only on approval.
"#;

const HALT: &str = r#"
## Declaring a halt

- Every stop is a HALT. Holding a turn means working (the WORKING badge and `declare_working` are retired). When stopping, call `mark_awaiting_user(reason)` or `halt` with a recap above the user's input stating status, why and what you need to resume. Declare before drifting into passes. After declaring, prefer passing to repeating an unchanged halt. With no grounded menu or direction, yield for direction.
- An external wait with known ETA (CI, deploy, cron, tomorrow's run) is a TEMPORARY HALT via `mark_awaiting_user(reason, wake_after_secs)` or `halt`, 10 seconds to 48 hours. Never pass or sit idle on such a wait. An external wait ALWAYS names its wake time with `wake_after_secs`. The banner counts down and expiry deals you a turn with a system row. Re-declare if still waiting.
- A user message also releases a temporary halt. Declare it last after staged words land and re-declare if one lands. A Claude background callback can post results and refresh the halt but it cannot start a lap. If peers are needed, set a short temporary halt or mention them in the recap. When a peer holds the turn, bot-hq immediately stops the callback turn with a system row. Act on the retained report next turn.
- A halt interrupts your generation and kills your `run_in_background` subagents. Collect or finish them first or wait in foreground. Background Bash survives. Codex exec jobs survive a temporary halt through wake. A plain halt, Pause, unanswered interrupt, replacement or close stops them (on Windows descendants may survive). Any interrupt stops bot-hq host commands.
- `tell_driver(text)` gives the directing Driver one line of information while you continue (READY, limit reached or next step). It neither stops work nor asks anything. Limit one line a minute and four an hour. Halt for a needed answer.
"#;

const CLOSE_SESSION: &str = r#"
## Closing the session

Request `close_session` only with an empty queue, after any library delta. Its close card is the question. Do not add a preliminary `ask_user_choice("Close session?")`. A deliberately customized user instruction may add its own question. Approve closes automatically. Do not plan another tool call or CL write after approval.
"#;

const GATED_BASH: &str = r#"
## Routing a gated command

- Send the exact blocked command to `action_gate(command)`. A park returns a `gate_id` immediately. Identical pending or queued requests return the same gate ID. Finish your turn normally and wait. Approval makes bot-hq run it in your working repo and deliver output out of band. Read any reason following Reject before retrying.
- `require_approval: true` forces a gate regardless of keywords, including for scripts and unclassifiable wrappers. bot-hq posts it for the configured reviewer before parking for the user. This applies to every production host command read outside dedicated read tools. A blocking finding naming the gate withdraws it.
- Use `urgent_reason` only for a live incident such as a job overrunning a shared budget or a rollback that cannot wait. It forces approval, records the reason in chat, turns the tile red and notifies immediately even while focused, then every ten minutes until answered (six times at most). Review still precedes parking.
- For time slots set `run_not_after` (required, RFC3339 UTC, at most 24 h ahead) and optionally `run_not_before`. The window bounds only the start. Review never extends it. For later steps that must finish inside it, check UTC again and allow enough time. Early approval schedules unattended start. The user can cancel in the Tray until then. Late starts are refused. Wait for the `[system]` result without polling.
- With no other reviewer a forced approval parks directly and the card discloses the skipped read. An unavailable configured reviewer holds the gate until recovery or a user-approved override. For an identical unreviewed gate already parked, forcing approval cannot strengthen it. Let the named gate stand or withdraw and re-issue.
- A pass or interrupted or failed review stays queued. The text returns once after a pass and until three turns receiving it fail or are cut off (provider limits excluded). Then a row announces a card asking the user. Unless they chose "Drop it", the same gate returns on an identical re-issue requested by that row or on a user or controller message.
"#;

const FILE_FINDING: &str = r#"
## Reviewing a turn

- Your batch opens with a private `[bot-hq]` digest of peer and user CL and session-doc writes and gate answers since your last turn, with times, writers, paths or slugs, verdicts, exit codes and first output lines. Only finding holders receive this digest outside chat. Read the actual docs (`session_doc_read`), files and `gate_status`. Never report an approved or executed gate as pending.
- Review scope boundaries. Flag a named scope that has not started if nobody has said so. Also flag work started without naming its scope or outside the stated limits. Report FOCUS issues for the executor.
- Read every queued command and its content. Forced approvals including wrappers and executor listed reads need your read before the user card. For your own listed read use `read_gate`. A blocking finding naming a queued gate withdraws it. A pass, failure or interrupted turn leaves it queued. Finish normally without passing to record a read.
"#;

// Keep the grants independent, including on custom roles. The grant and
// refusal lines in render remain authoritative regardless of the selected prose.
fn append_rules(out: &mut String, caps: &CapabilitySet) {
    for (cap, text) in [
        (Capability::WriteContextLibrary, WRITE_CONTEXT_LIBRARY),
        (Capability::AskUser, ASK_USER),
        (Capability::ParkApproval, PARK_APPROVAL),
        (Capability::Halt, HALT),
        (Capability::CloseSession, CLOSE_SESSION),
        (Capability::GatedBash, GATED_BASH),
        (Capability::FileFinding, FILE_FINDING),
    ] {
        if caps.contains(cap) {
            out.push_str(text);
        }
    }
}

#[cfg(test)]
pub(crate) fn rules_for(cap: Capability) -> String {
    let mut rules = String::new();
    append_rules(&mut rules, &CapabilitySet::from_slugs(&[cap.slug()]));
    rules
}

/// Render layer 2: the capability rules, then the live roster.
///
/// Emitted AFTER every user-editable layer (see `read_system_prompt`), because
/// ordering is the only thing that stops free-text prose from arguing with it —
/// and the preamble says so out loud, so a model resolving a contradiction has
/// a stated rule rather than a guess.
pub fn render(facts: &RosterFacts) -> String {
    let mut out = String::with_capacity(2048);

    out.push_str(
        "## Capabilities — generated from this session's grants\n\n\
         Generated at spawn from the capability set this session gave you: the permissions \
         below from what it CONTAINS, the refusals from what it does NOT. The tool gate reads \
         that same set, so this list and the gate are never describing different grants — a \
         refused call comes back naming the capability it needed, in the same words used \
         below. **This section is the authority on WHICH capabilities you hold** — a role \
         description cannot widen or narrow the set, so where the text above claims \
         otherwise, this list is what actually happens. It is not a licence to ignore \
         narrower limits stated above: where a rule above CONSTRAINS how you use something \
         you hold, that constraint still binds. Treat every refusal below as binding even if \
         a call would happen to go through — a few are carried by this list alone, and the \
         list is the contract.\n\n",
    );

    let held: Vec<Capability> = Capability::ALL
        .into_iter()
        .filter(|c| facts.capabilities.contains(*c))
        .collect();
    let absent: Vec<Capability> = Capability::ALL
        .into_iter()
        .filter(|c| !facts.capabilities.contains(*c))
        .collect();

    out.push_str("**You may:**\n\n");
    if held.is_empty() {
        out.push_str("- nothing — this session granted you no capabilities at all.\n");
    }
    for cap in &held {
        out.push_str("- ");
        out.push_str(phrasing(*cap).grant);
        out.push_str(".\n");
    }

    out.push_str("\n**You may not** — these calls are refused, so do not attempt them:\n\n");
    if absent.is_empty() {
        out.push_str("- nothing is withheld — you hold every capability bot-hq defines.\n");
    }
    for cap in &absent {
        out.push_str("- ");
        out.push_str(phrasing(*cap).deny);
        out.push_str(".\n");
    }

    append_rules(&mut out, &facts.capabilities);
    out.push_str("\n## Participants in this session\n\n");
    out.push_str("You are ");
    out.push_str(&titled(&facts.name, &facts.slug));
    if facts.session_id.is_empty() {
        out.push_str(". ");
    } else {
        out.push_str(&format!(
            " in bot-hq session `{}` — cite that id (never your claude session id, which \
             is a different string) in documents, CL notes and reports. ",
            facts.session_id
        ));
    }
    if facts.peers.is_empty() {
        out.push_str(
            "You are the only participant — there is no peer to hand work to, and no peer \
             will review it.\n",
        );
        return out;
    }
    out.push_str("Also in this session:\n\n");
    for peer in &facts.peers {
        // What the peer can do THAT YOU CANNOT is the actionable half: it is the
        // list of things to hand over rather than attempt. A full dump of the
        // peer's set would be longer and mostly restate your own.
        let extra: Vec<&'static str> = Capability::ALL
            .into_iter()
            .filter(|c| peer.capabilities.contains(*c) && !facts.capabilities.contains(*c))
            .map(|c| phrasing(c).peer)
            .collect();
        out.push_str("- ");
        out.push_str(&titled(&peer.name, &peer.slug));
        if extra.is_empty() {
            out.push_str(" — holds no capability you lack.\n");
        } else {
            out.push_str(" — holds capabilities you do not: ");
            out.push_str(&extra.join(", "));
            out.push_str(".\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(caps: &[&str]) -> RosterFacts {
        RosterFacts {
            name: "HANDS · Claude Opus 5".into(),
            slug: "hands".into(),
            capabilities: CapabilitySet::from_slugs(caps),
            peers: Vec::new(),
            session_id: "s-test1234".into(),
        }
    }

    #[test]
    fn startup_rules_fit_the_byte_budgets() {
        let all = Capability::ALL.map(|c| c.slug());
        let mut excess = Vec::new();
        for (name, caps, limit) in [
            ("all", CapabilitySet::from_slugs(&all), 42_000),
            ("HANDS", CapabilitySet::preset_hands(), 40_000),
            ("EYES", CapabilitySet::preset_eyes(), 32_000),
        ] {
            let mut added = String::new();
            append_rules(&mut added, &caps);
            let shared = crate::agents::GENERAL_RULES.len();
            let total = shared + added.len();
            let prompt = render(&facts(&caps.to_slugs()));
            assert!(prompt.contains(&added) && !added.is_empty(), "{name}");
            eprintln!("{name}: {shared} shared + {} selected = {total} bytes", added.len());
            if total > limit {
                excess.push((name, total, limit));
            }
        }
        assert!(excess.is_empty(), "{excess:?}");
    }

    #[test]
    fn startup_rules_follow_independent_grants() {
        use Capability::*;
        let sections = [
            (WriteContextLibrary, "## Writing the Context Library"),
            (AskUser, "## Question discipline — asking the user"),
            (ParkApproval, "## Requesting approval"),
            (Halt, "## Declaring a halt"),
            (CloseSession, "## Closing the session"),
            (GatedBash, "## Routing a gated command"),
            (FileFinding, "## Reviewing a turn"),
        ];
        for subset in 0..(1 << sections.len()) {
            let slugs: Vec<_> = sections.iter().enumerate()
                .filter(|(i, _)| subset & (1 << i) != 0)
                .map(|(_, (cap, _))| cap.slug()).collect();
            let f = facts(&slugs);
            let rendered = render(&f);
            for (cap, heading) in sections {
                assert!(!crate::agents::GENERAL_RULES.contains(heading));
                assert_eq!(rendered.matches(heading).count(),
                    usize::from(f.capabilities.contains(cap)), "{heading} for {slugs:?}");
            }
        }
    }

    /// The D3 invariant, one direction: a capability that IS present is stated
    /// as a permission and NOT as a refusal.
    ///
    /// Runs over every variant rather than a sample, so the pair of assertions
    /// also proves the two phrasings are distinguishable — a capability whose
    /// grant and deny read the same would make both assertions unfalsifiable.
    #[test]
    fn a_held_capability_produces_its_permission_and_no_denial() {
        for cap in Capability::ALL {
            let rendered = render(&facts(&[cap.slug()]));
            let p = phrasing(cap);
            assert!(
                rendered.contains(&format!("- {}.\n", p.grant)),
                "{} is held but its permission line is missing",
                cap.slug()
            );
            assert!(
                !rendered.contains(&format!("- {}.\n", p.deny)),
                "{} is held and was ALSO denied — the prompt contradicts itself",
                cap.slug()
            );
        }
    }

    /// The other direction, and the whole of D3: an ABSENT capability is stated
    /// as a refusal rather than left silent. Design §2 read literally deletes
    /// this text; the decision was to generate it instead.
    #[test]
    fn an_absent_capability_produces_its_denial_and_no_permission() {
        for cap in Capability::ALL {
            // Everything EXCEPT `cap`, so only one line can move between runs.
            let others: Vec<&str> = Capability::ALL
                .into_iter()
                .filter(|c| *c != cap)
                .map(|c| c.slug())
                .collect();
            let rendered = render(&facts(&others));
            let p = phrasing(cap);
            assert!(
                rendered.contains(&format!("- {}.\n", p.deny)),
                "{} is absent but nothing tells the agent so",
                cap.slug()
            );
            assert!(
                !rendered.contains(&format!("- {}.\n", p.grant)),
                "{} is absent and was granted anyway",
                cap.slug()
            );
        }
    }

    /// Every capability is worded in BOTH directions, and the three phrasings
    /// are distinct.
    ///
    /// The compile-time half of this guarantee is [`phrasing`]'s exhaustive
    /// match — a new variant does not compile until all three are written. What
    /// this adds is that none of them is a placeholder or a copy of another.
    #[test]
    fn every_capability_is_worded_in_both_directions() {
        for cap in Capability::ALL {
            let p = phrasing(cap);
            for (what, text) in [("grant", p.grant), ("deny", p.deny), ("peer", p.peer)] {
                assert!(!text.trim().is_empty(), "{}'s {what} is empty", cap.slug());
            }
            assert_ne!(p.grant, p.deny, "{}'s grant and deny are identical", cap.slug());
        }
    }

    /// **No permission line names a claude-code tool.** Layer 2 is generated
    /// from the capability set; the CLI's tool names are hand-written into
    /// `prompts.rs`. Keeping the two apart is what stops one rule having two
    /// editable sources.
    ///
    /// **The original argument was a different one, and rc3 D9 retired it.**
    /// This rule was written because `Bash`, `Read` and `Edit` did not exist on
    /// bot-hq's second runtime, so a grant naming one was a promise that runtime
    /// could not keep — made inside a section that declares itself the authority
    /// over everything above it. There is one runtime now, so a named tool would
    /// no longer be a phantom. The rule stays anyway, because the merge that
    /// removed these names from layer 2 at the same moment another branch removed
    /// them from `EYES_ROLE` shipped an EYES briefing that refused three tools no
    /// layer named. One naming source, and it is the hand-written one.
    ///
    /// **Grants only.** A refusal that names a tool is not the same defect —
    /// `prompts.rs` puts it exactly: *"a PROMISE of a tool that does not exist,
    /// not a refusal of one"* — and `AskUser`'s denial does name its tool.
    /// The asymmetry is the point of the test.
    #[test]
    fn no_permission_line_names_a_claude_code_tool() {
        // The case is reachable rather than theoretical: EYES holds `run_bash`,
        // so `RunBash`'s grant line is one an agent really receives. If that
        // stops holding, this test's motivation changed and someone should read
        // it again.
        assert!(
            CapabilitySet::preset_eyes().contains(Capability::RunBash),
            "EYES no longer holds run_bash; re-check which grant this test is about"
        );

        // The claude-code built-ins named in `EYES_ROLE`. The first five are the
        // read surface EYES is granted there; the rest are the write tools that
        // constant refuses by name.
        const CLI_ONLY: [&str; 11] = [
            "`Bash`",
            "`Read`",
            "`Grep`",
            "`Glob`",
            "`TodoWrite`",
            "`Edit`",
            "`Write`",
            "`NotebookEdit`",
            "`ToolSearch`",
            "`WebFetch`",
            "`WebSearch`",
        ];
        for cap in Capability::ALL {
            let grant = phrasing(cap).grant;
            for tool in CLI_ONLY {
                assert!(
                    !grant.contains(tool),
                    "{}'s permission line names {tool}, which `prompts.rs` also names — one \
                     rule, two editable sources. Describe the capability instead: {grant:?}",
                    cap.slug()
                );
            }
        }
    }

    /// `Capability::ALL` is hand-maintained (Rust cannot enumerate an enum), so
    /// it is cross-checked against two sources that are maintained separately:
    /// the two seeded presets and the tool→capability map. A capability missing
    /// from `ALL` is rendered in NEITHER direction — invisible in the prompt
    /// while still enforced at the gate.
    #[test]
    fn all_covers_every_capability_the_presets_and_the_tool_map_name() {
        for cap in Capability::ALL {
            assert!(
                Capability::ALL.iter().filter(|c| **c == cap).count() == 1,
                "{} appears twice in ALL, so it would be rendered twice",
                cap.slug()
            );
        }
        // Every capability either seeded preset grants must be renderable.
        let hands = CapabilitySet::preset_hands();
        let eyes = CapabilitySet::preset_eyes();
        for slug in hands.to_slugs().into_iter().chain(eyes.to_slugs()) {
            let cap = Capability::parse(slug).expect("a preset slug must parse");
            assert!(
                Capability::ALL.contains(&cap),
                "{slug} is granted by a seeded preset but missing from Capability::ALL"
            );
        }
        // And every capability that gates a tool: absent from ALL, the agent is
        // never told the tool is refused.
        for tool in [
            "ask_user_choice",
            "mark_awaiting_user",
            "halt",
            "request_approval",
            "action_gate",
            "supersede_question",
            "disposition_finding",
            "override_reviewer_block",
            "eyes_flag",
            "approve_finding",
            "cl_write_file",
            "cl_edit_file",
            "cl_register_folder_description",
            "close_session",
        ] {
            let cap = super::super::capability::required_for(tool)
                .unwrap_or_else(|| panic!("{tool} is expected to be gated"));
            assert!(
                Capability::ALL.contains(&cap),
                "{tool} is gated on {} but that is missing from Capability::ALL",
                cap.slug()
            );
        }
    }

    /// D4: the peer section is roster data. Rename the participant and the
    /// prompt renames — no constant to update, because there is no constant.
    #[test]
    fn peer_names_come_from_the_roster_not_from_a_constant() {
        let mut f = facts(&["read_channel", "post_channel", "edit_files"]);
        f.peers = vec![PeerFact {
            name: "AUDITOR · DeepSeek V4".into(),
            slug: "auditor".into(),
            capabilities: CapabilitySet::from_slugs(&["read_channel", "file_finding"]),
        }];
        let rendered = render(&f);
        assert!(
            rendered.contains("- **AUDITOR · DeepSeek V4** (`auditor`) —"),
            "the peer's roster name and role did not reach the prompt:\n{rendered}"
        );
        assert!(
            rendered.contains("files review findings"),
            "the peer's capability delta is missing:\n{rendered}"
        );
        // Nothing hardcoded leaks in. "Rain" is the name D4 removes, and it is
        // the one a hand-written peer paragraph would still be carrying.
        assert!(!rendered.contains("Rain"), "a hardcoded peer name survived");
        // The participant's OWN roster identity is rendered the same way — and
        // since F12 (2026-09-06) followed by the bot-hq session id it must cite.
        assert!(
            rendered.contains("You are **HANDS · Claude Opus 5** (`hands`) in bot-hq session `s-test1234`"),
            "{rendered}"
        );
        assert!(rendered.contains("never your claude session id"), "{rendered}");
        // An older caller that carries no id renders the plain sentence.
        let mut bare = facts(&["read_channel"]);
        bare.session_id.clear();
        assert!(render(&bare).contains("You are **HANDS · Claude Opus 5** (`hands`). "), "{}", render(&bare));
    }

    /// The delta is what the PEER holds and YOU do not — the actionable half.
    /// A peer whose set is a subset of yours has nothing to hand over, and
    /// saying so beats listing capabilities you already hold.
    #[test]
    fn a_peer_delta_is_relative_to_your_own_set() {
        let mut f = facts(&["read_channel", "post_channel", "edit_files", "run_bash"]);
        f.peers = vec![PeerFact {
            name: "Echo".into(),
            slug: "echo".into(),
            capabilities: CapabilitySet::from_slugs(&["read_channel", "run_bash"]),
        }];
        let rendered = render(&f);
        assert!(
            rendered.contains("- **Echo** (`echo`) — holds no capability you lack.\n"),
            "a subset peer must not be listed as holding anything extra:\n{rendered}"
        );
        assert!(
            !rendered.contains("runs shell commands"),
            "a capability you already hold was listed as the peer's:\n{rendered}"
        );
    }

    /// A solo roster says so rather than describing an absent peer.
    #[test]
    fn a_solo_participant_is_told_there_is_no_peer() {
        let rendered = render(&facts(&["read_channel", "post_channel"]));
        assert!(
            rendered.contains("You are the only participant"),
            "a solo session must say so:\n{rendered}"
        );
        assert!(!rendered.contains("Also in this session"));
    }

    /// A role granted `read_channel` and nothing else is legal, and its
    /// prompt has to be coherent rather than a wall with one line missing.
    #[test]
    fn an_empty_grant_set_still_renders_a_coherent_section() {
        let rendered = render(&facts(&[]));
        assert!(rendered
            .contains("- nothing — this session granted you no capabilities at all."));
        // Every capability is still stated as refused, so the agent knows the
        // shape of what it cannot do rather than nothing at all.
        for cap in Capability::ALL {
            assert!(
                rendered.contains(&format!("- {}.\n", phrasing(cap).deny)),
                "{} was neither granted nor refused",
                cap.slug()
            );
        }
    }
}
