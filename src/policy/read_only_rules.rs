//! What a participant WITHOUT `Capability::EditFiles` may not do — one list,
//! two enforcers.
//!
//! On claude-code the list is enforced by the CLI's own permission layer:
//! `build_command` renders it as `--disallowedTools` under `--permission-mode
//! dontAsk` ([`claude_disallowed_tools`]). On Codex there is no such layer —
//! a participant runs under `danger-full-access` with approvals off — so the
//! PreToolUse hook (`policy-check codex-gate`) is the ONLY enforcer, and it
//! decides from the same constants through [`command_denial`] and
//! [`tool_denial`]. The two renderings are derived from one source so they
//! cannot drift (the "derive, don't restate" rule: a test that restates the
//! list has pinned a falsehood before).
//!
//! The Codex matcher has to do what claude-code's prefix patterns do for free
//! and more: it looks at every command a line RUNS (through `&&`, `;`, `|`,
//! `sh -c '…'`, `env`, `$(…)` — `signaling::commands_run`) and skips git's
//! global options (`git -C . push`, `git -c k=v push`), because a reviewer
//! that can type `cd x && git push` has every chance to.
//!
//! claude-code's own patterns read a command from its beginning, so there a
//! hook judges the list a second time, by the same matcher
//! ([`claude_denial`]).
//!
//! Three kinds have a read that passes: `gh api` for one repository, `git
//! stash list` and `git apply --numstat`. A ban cannot tell them from the
//! rest, so on claude-code that hook alone decides these three (`policy-check
//! read-only-gate`); a participant whose Claude Code cannot be trusted to stop
//! a call when that hook fails keeps the whole bans.
//!
//! Of `gh` every command is refused that is no plain read (`gh_commands`). The
//! bans name the usual writing verbs; the rest, and what a wrapper hides from a
//! ban, is the hooks' on both connectors.

use super::gh_commands;
use crate::signaling::{commands_run, gh_api_read, GhApiGet, RunCommand};

/// Mutating `git branch` forms. Read forms (bare / `--show-current` / `-a` /
/// `-r` / `--list` / `--contains`) fall through. 2026-06-17: replaced the
/// blanket `Bash(git branch:*)` deny that was false-blocking EYES's read-only
/// listing.
pub const GIT_BRANCH_WRITE_VERBS: &[&str] = &[
    "-d",
    "-D",
    "--delete",
    "-m",
    "-M",
    "--move",
    "-c",
    "-C",
    "--copy",
    "-f",
    "--force",
    "-u",
    "--set-upstream-to",
    "--unset-upstream",
    "--track",
    "--no-track",
    "--edit-description",
];
/// Full-noun git mutations — no read form worth preserving, so the noun is
/// denied. `commit` and `push` first: they are the two every reviewer tries.
pub const GIT_DENIED_NOUNS: &[&str] = &[
    "commit",
    "push",
    "checkout",
    "switch",
    "reset",
    "merge",
    "rebase",
    "add",
    "stash",
    "restore",
    "rm",
    "tag",
    "cherry-pick",
    "apply",
];
/// Mutating `gh pr` verbs (read forms — view/diff/list/status/checks — fall through).
pub const GH_PR_WRITE_VERBS: &[&str] = &[
    "create", "edit", "close", "reopen", "merge", "ready", "review", "comment", "lock", "unlock",
    "delete", "checkout",
];
/// Mutating `gh issue` verbs (read forms — view/list — fall through).
pub const GH_ISSUE_WRITE_VERBS: &[&str] = &[
    "create", "edit", "close", "reopen", "comment", "delete", "transfer", "pin", "unpin", "lock",
    "unlock", "develop",
];
/// Mutating `gh release` verbs (read forms — view/list — fall through).
pub const GH_RELEASE_WRITE_VERBS: &[&str] = &["create", "edit", "delete", "upload", "download"];
/// Mutating `gh repo` verbs (read forms — view — fall through).
pub const GH_REPO_WRITE_VERBS: &[&str] = &[
    "create", "edit", "delete", "fork", "sync", "rename", "archive", "clone",
];
/// The `gh` nouns denied by write verb, in rendering order.
pub const GH_WRITE_VERBS: &[(&str, &[&str])] = &[
    ("pr", GH_PR_WRITE_VERBS),
    ("issue", GH_ISSUE_WRITE_VERBS),
    ("release", GH_RELEASE_WRITE_VERBS),
    ("repo", GH_REPO_WRITE_VERBS),
];
/// Tool names a read-only role may not call: claude-code's file editors and
/// its sub-agent tool, and Codex's file editor (`apply_patch`, which the
/// hook also sees as `Edit`/`Write` per the Codex hooks doc).
pub const DENIED_TOOL_NAMES: &[&str] = &["Edit", "Write", "NotebookEdit", "Agent", "Workflow", "Task", "apply_patch"];

/// Native delegation is unavailable to every participant.
pub const NATIVE_DELEGATION_TOOL_NAMES: &[&str] = &["Agent", "Workflow", "Task"];

/// Keep scheduling, communication and workspace changes within bot-hq's turn
/// and session controls, even for a participant allowed to edit files.
const OUT_OF_TURN_TOOL_NAMES: &[&str] = &[
    "ScheduleWakeup", "CronCreate", "CronDelete", "CronList", "RemoteTrigger",
    "SendMessage", "ListAgents", "PushNotification", "SavePlugin", "ReportFindings",
    "EnterWorktree", "ExitWorktree",
];

pub fn claude_participant_denials() -> String {
    [NATIVE_DELEGATION_TOOL_NAMES, OUT_OF_TURN_TOOL_NAMES].concat().join(" ")
}

/// Space-joined `Bash(<tool> <verb>:*)` deny patterns for a deny-by-write-verb
/// tool. Read forms (no listed verb) fall through to allowed `Bash`.
fn deny_write_verbs(tool: &str, verbs: &[&str]) -> String {
    verbs
        .iter()
        .map(|v| format!("Bash({tool} {v}:*)"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every `git stash` verb but `list`, for the bans of a role whose hook opens
/// that one.
const GIT_STASH_OTHER_VERBS: &[&str] = &[
    "push", "save", "pop", "apply", "drop", "clear", "branch", "create", "store", "show", "export", "import",
];
/// The options of `git apply` that make it write even beside `--numstat`.
const GIT_APPLY_WRITE_OPTIONS: &[&str] = &[
    "--apply", "--index", "--cached", "-3", "--3way", "--reject", "-N", "--intent-to-add", "--build-fake-ancestor",
];
/// The usual spellings of a `gh api` call that is no read. `-X` alone is not
/// among them, because `-X GET` is one.
const GH_API_WRITE_WORDS: &[&str] = &[
    "-X P", "-X D", "-X p", "-X d", "-XP", "-XD", "-Xp", "-Xd", "--method P", "--method D", "--method p",
    "--method d", "--method=P", "--method=D", "--method=p", "--method=d", "-f", "-F", "--field", "--raw-field",
    "--input", "graphql", "/graphql",
];

/// The bans a role keeps beside the hook `policy-check read-only-gate`, in
/// place of the three whole ones: a ban beats everything, so a whole ban
/// would refuse the reads too. They name what a pattern can name; the hook
/// decides.
///
/// A `*` before a word reaches over the whole line, a pipe's filters included
/// (measured on Claude Code 2.1.354). So a one-letter option is banned at the
/// first place alone: behind it, `-f*` would refuse `… | cut -f1`, `-F*` would
/// refuse `… | grep -F x` and `-3*` would refuse `… | head -3`. A field of the
/// API call holds a `=`, which tells it from those filters; the price is that
/// `… | grep -F a=b` is refused.
fn opened_bans() -> Vec<String> {
    let mut bans = vec!["Bash(git stash)".to_string(), "Bash(git stash -*)".to_string()];
    bans.push(deny_write_verbs("git stash", GIT_STASH_OTHER_VERBS));
    for (tool, words) in [("git apply", GIT_APPLY_WRITE_OPTIONS), ("gh api", GH_API_WRITE_WORDS)] {
        for word in words {
            bans.push(format!("Bash({tool} {word}*)"));
            if word.len() > 2 {
                bans.push(format!("Bash({tool} * {word}*)"));
            }
        }
    }
    bans.extend(["Bash(gh api * -f*=*)", "Bash(gh api * -F*=*)"].map(str::to_string));
    bans
}

/// claude-code's `--disallowedTools` value for a read-only role: the static
/// denies (file editors/native delegation + `git commit` / `git push`), the
/// verb-denied `git branch`, the full-noun git mutations, the verb-denied `gh`
/// nouns, and `gh api` — the POST/PATCH/DELETE escape hatch.
/// Tools with a read form worth keeping (`git branch`, `gh`) are denied BY
/// WRITE VERB rather than by blanket noun, so the read forms fall through to
/// the allowed `Bash` (deny wins over allow).
///
/// `opened`: the participant's hook judges `gh api`, `git stash` and `git
/// apply` ([`claude_denial`]), so their whole bans give way to narrower ones.
/// Without that hook the three stay banned whole.
pub fn claude_disallowed_tools(opened: bool) -> String {
    let mut parts = vec!["Edit Write NotebookEdit".to_owned(), claude_participant_denials()];
    // `commit` and `push` come before the branch verbs, as the list always
    // read; the rest of the nouns follow it.
    parts.push("Bash(git commit:*)".to_string());
    parts.push("Bash(git push:*)".to_string());
    parts.push(deny_write_verbs("git branch", GIT_BRANCH_WRITE_VERBS));
    parts.extend(
        GIT_DENIED_NOUNS
            .iter()
            .filter(|n| !matches!(**n, "commit" | "push"))
            .filter(|n| !(opened && matches!(**n, "stash" | "apply")))
            .map(|n| format!("Bash(git {n}:*)")),
    );
    for (noun, verbs) in GH_WRITE_VERBS {
        parts.push(deny_write_verbs(&format!("gh {noun}"), verbs));
    }
    if opened {
        parts.extend(opened_bans());
    } else {
        parts.push("Bash(gh api:*)".to_string());
    }
    parts.join(" ")
}

/// A denied tool call, as the Codex hook refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// The command the line runs that was denied (one of several, maybe), or
    /// the tool name.
    pub command: String,
    /// The rule it hit, as the deny list spells it (`git push`, `gh pr merge`).
    pub rule: String,
    /// For a kind with reads that pass: which do.
    pub hint: Option<String>,
}

/// Whether a read-only role may call a tool of this name at all.
pub fn tool_denial(tool_name: &str) -> Option<Denial> {
    DENIED_TOOL_NAMES
        .iter()
        .find(|n| **n == tool_name)
        .map(|n| Denial { command: n.to_string(), rule: format!("the {n} tool"), hint: None })
}

/// The first command a Bash line RUNS that a read-only role may not run —
/// through `&&`, `;`, `|`, `sh -c '…'`, `env`, `$(…)` (`signaling::commands_run`)
/// and past git's and gh's global options — or `None` when every command the
/// line runs is a read.
pub fn command_denial(command: &str) -> Option<Denial> {
    denials(command, false).into_iter().next()
}

/// [`command_denial`] as a hook judges it on Claude Code, whose own bans see
/// `git push` and not `git -C x push`. A `git tag` that only lists passes the
/// hook; the ban goes on refusing it where the line begins with it.
///
/// `opened`: whether the reads of the three kinds are open to this participant
/// ([`claude_disallowed_tools`]). Where they are not, no refusal names them.
pub fn claude_denial(command: &str, opened: bool) -> Option<Denial> {
    let mut denial = denials(command, true).into_iter().next()?;
    if !opened && matches!(denial.rule.as_str(), "gh api" | "git stash" | "git apply") {
        denial.hint = None;
    }
    Some(denial)
}

/// One denial for each command of the line that has one.
fn denials(command: &str, for_claude: bool) -> Vec<Denial> {
    if gh_commands::standalone_help(command) {
        return Vec::new();
    }
    let runs = commands_run(command);
    let redefined = gh_commands::is_redefined(command, &runs);
    let judge = |run: RunCommand| {
        let change = gh_commands::change(&run);
        // A redirection's file is no word of the command. Read with it too:
        // that refuses no less than before.
        let full: Vec<_> = run.words.iter().map(|word| word.text.clone()).collect();
        let rule = rule_for(&run.tool, &run.args, 0)
            .or_else(|| rule_for(&run.tool, &full, 0))
            .or_else(|| rule_for(&run.tool, &run.args_and_targets, 0))
            .or_else(|| change.as_ref().map(|c| c.said.clone()))?;
        let hint = match rule.as_str() {
            "gh api" => match gh_api_read(command) {
                Some(call) if is_repository_read(&call) => return None,
                _ => Some(GH_API_HINT.to_string()),
            },
            "git stash" | "git apply" => match git_read(&run) {
                Ok(()) => return None,
                Err(word) => Some(git_hint(&word)),
            },
            "git tag" if for_claude && only_lists_tags(&run) => return None,
            // The line only names gh: `echo gh pr merge`.
            _ if for_claude && run.tool == "gh" && change.is_none() => return None,
            _ => change.map(|c| gh_hint(&c.said)),
        };
        let mut words = run.prefix_and_targets;
        words.push(run.tool);
        words.extend(run.args_and_targets);
        Some(Denial { command: words.join(" "), rule, hint })
    };
    let mut found: Vec<Denial> = runs.into_iter().filter_map(judge).collect();
    if redefined {
        found.push(Denial { command: command.trim().to_string(), rule: "gh".to_string(), hint: Some(gh_hint("gh")) });
    }
    found
}

/// Added at the end of the prompt of a role these reads are open to. A role's
/// own text is the user's and can still call the three blocked.
pub const OPENED_READS_NOTE: &str = "## Three commands with a read that passes\n\nWhatever a text above says of these \
    three: `gh api` reads of a path under `repos/<owner>/<repo>`, `git stash list` and `git apply --numstat <patch>` \
    pass; every other form of these three is refused.";

/// What of `gh api` passes, for the refusal of the rest.
const GH_API_HINT: &str = "`gh api` is open to you only as a read of a repository: one GET whose path begins with \
    `repos/<owner>/<repo>`, alone on its line, piped at most into head, tail, jq, grep, rg --no-config, wc or cut. No \
    field, body, other method, other host, or header but Accept and X-GitHub-Api-Version, and no path about an \
    account, an organisation, notifications, webhooks, variables or secrets. Ask the participant that may edit for \
    anything else.";

fn gh_hint(said: &str) -> String {
    format!(
        "`{said}` is not one of the reads your role may run ({}). Ask the participant that may edit: there it \
         becomes a card.",
        gh_commands::READS_SAID
    )
}

fn git_hint(word: &str) -> String {
    format!(
        "Of `git stash` and `git apply` you may run only `git stash list` and `git apply --numstat <patch>`, with the \
         options bot-hq knows; `{word}` is not one of them."
    )
}

/// The call reads one repository and says nothing about the account behind
/// the sign-in. Its shape (one GET, nothing the shell computes, known filters
/// behind it) is [`gh_api_read`]'s; this is what a role that may not edit is
/// held to beyond that.
fn is_repository_read(call: &GhApiGet) -> bool {
    !call.fields
        && !call.other_host
        && !call.more_words
        // The answer's headers name what the sign-in may do.
        && !call.prints_headers
        && call.headers.iter().all(|h| ["accept", "x-github-api-version"].contains(&h.to_ascii_lowercase().as_str()))
        && is_repository_path(&call.endpoint)
}

/// Parts of a repository's path that are about the account (`notifications`,
/// `subscription`, `codespaces`), about its organisation (`teams`), or whose
/// answer can hold a credential (`hooks`, `variables`). Every part beginning
/// with `secret` or `organization-` is refused beside them.
const CLOSED_PARTS: &[&str] = &["notifications", "subscription", "codespaces", "teams", "hooks", "variables"];

/// Below these the parts are names in the repository (files, branches,
/// commits), and a source folder is often called `hooks`.
const NAMES_BELOW: &[&str] = &["contents", "commits", "compare", "git"];

/// Whether `endpoint` is `repos/<owner>/<repo>` or a path below it that
/// [`CLOSED_PARTS`] leaves open. Everything it does not know is refused, so
/// that no spelling leads out of the repository.
fn is_repository_path(endpoint: &str) -> bool {
    let path = endpoint.split(['?', '#']).next().unwrap_or_default();
    // gh itself drops one leading slash.
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.chars().any(|c| !c.is_ascii_graphic() || matches!(c, '%' | '\\')) {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let ["repos", owner, repo, below @ ..] = parts.as_slice() else { return false };
    let is_name = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if parts.iter().any(|p| matches!(*p, "" | "." | ".."))
        || !(is_name(owner) || matches!(*owner, "{owner}" | ":owner"))
        || !(is_name(repo) || matches!(*repo, "{repo}" | ":repo"))
    {
        return false;
    }
    let root = below.first().map(|p| p.to_ascii_lowercase()).unwrap_or_default();
    let names_below = NAMES_BELOW.contains(&root.as_str());
    below.iter().enumerate().all(|(i, part)| {
        // gh writes the checkout's own names in place of these.
        if part.contains('{') || part.starts_with(':') {
            let after = i.checked_sub(1).map(|k| below[k]).unwrap_or_default();
            return matches!(*part, "{branch}" | ":branch")
                && ["branches", "commits", "heads", "compare"].contains(&after);
        }
        let lower = part.to_ascii_lowercase();
        let closed =
            CLOSED_PARTS.contains(&lower.as_str()) || lower.starts_with("secret") || lower.starts_with("organization-");
        if i > 0 && names_below {
            root != "contents" || !super::private_path::is_private_name(part)
        } else {
            !closed
        }
    })
}

/// Whether this run is one of the two git reads; else the word that is none.
fn git_read(run: &RunCommand) -> Result<(), String> {
    if !matches!(run.program.as_str(), "git" | "/bin/git" | "/usr/bin/git") {
        return Err(run.program.clone());
    }
    if let Some(before) = run.prefix_and_targets.first() {
        return Err(before.clone());
    }
    let Some(args) = &run.written_args else {
        return Err("a word the shell computes".to_string());
    };
    // Never grant the exception from a truncated argument list.
    if args.len() != run.words.len() {
        return Err("an ambiguous program name".to_string());
    }
    let mut words = args.iter().map(String::as_str);
    let verb = loop {
        match words.next() {
            Some("-C") if words.next().is_some() => {}
            Some("--no-pager") => {}
            Some(verb @ ("stash" | "apply")) => break verb,
            other => return Err(other.unwrap_or("git").to_string()),
        }
    };
    let rest: Vec<&str> = words.collect();
    match verb {
        "stash" => stash_list(&rest),
        _ => apply_count(&rest),
    }
}

/// The options that make a `git tag` a list. git refuses one that creates,
/// moves or deletes a tag beside any of them.
const GIT_TAG_LIST_OPTIONS: &[&str] =
    &["-l", "--list", "--contains", "--no-contains", "--points-at", "--merged", "--no-merged"];

/// Whether this run is a `git tag` that lists: one of those options, and
/// beside them only options that shape a list. `--sort` and `--format` count
/// with their `=` alone: `git tag --sort --list v1` creates a tag.
fn only_lists_tags(run: &RunCommand) -> bool {
    let mut words = run.words.iter().map(|w| w.text.as_str());
    loop {
        match words.next() {
            Some(global) if GIT_GLOBAL_WITH_VALUE.contains(&global) => {
                words.next();
            }
            Some(global) if global.starts_with('-') => {}
            Some("tag") if run.tool == "git" => break,
            _ => return false,
        }
    }
    let options: Vec<&str> = words.filter(|w| w.starts_with('-')).collect();
    let lists = |option: &str| GIT_TAG_LIST_OPTIONS.contains(&option.split('=').next().unwrap_or(option));
    let shapes = |option: &str| {
        matches!(option, "-i" | "-n" | "--column")
            || option.strip_prefix("-n").is_some_and(is_number)
            || ["--sort=", "--format=", "--column="].iter().any(|shape| option.starts_with(shape))
    };
    options.iter().any(|o| lists(o)) && options.iter().all(|o| lists(o) || shapes(o))
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `git stash list` runs `git log` over the stash's own log and writes
/// nothing under these options; `--output=<file>`, which that takes too, does.
fn stash_list(args: &[&str]) -> Result<(), String> {
    match args.first() {
        Some(&"list") => {}
        other => return Err(other.map_or_else(|| "git stash".to_string(), |w| w.to_string())),
    }
    let mut rest = args[1..].iter();
    while let Some(&a) = rest.next() {
        let known = if a == "-n" {
            rest.next().is_some_and(|v| is_number(v))
        } else if let Some(n) = a.strip_prefix("--max-count=").or_else(|| a.strip_prefix("-n")) {
            is_number(n)
        } else if let Some(f) = a.strip_prefix("--format=").or_else(|| a.strip_prefix("--pretty=")) {
            is_plain_format(f)
        } else {
            a == "--oneline" || a.starts_with("--date=") || a.strip_prefix('-').is_some_and(is_number)
        };
        if !known {
            return Err(a.to_string());
        }
    }
    Ok(())
}

/// A format that starts no program: `%G…` runs the signature program, and
/// `%+G`, `%-G` and `% G` are the same with a sign between, so no `G` at all.
/// A name git does not bring itself can be one that its configuration defines.
fn is_plain_format(format: &str) -> bool {
    const BUILT_IN: &[&str] = &["oneline", "short", "medium", "full", "fuller", "reference", "email", "raw"];
    BUILT_IN.contains(&format) || (format.contains('%') && !format.contains('G'))
}

/// `git apply --numstat` counts a patch's lines instead of applying it. Only
/// these options stand beside it, each spelled whole: git takes a shortened
/// one, and several others switch applying on again or take the next word.
fn apply_count(args: &[&str]) -> Result<(), String> {
    for a in args {
        let known = matches!(*a, "--numstat" | "--stat" | "--summary" | "-z" | "-R" | "--reverse" | "-")
            || a.strip_prefix("-p").is_some_and(is_number)
            || (!a.is_empty() && !a.starts_with('-') && !super::private_path::is_private_name(a));
        if !known {
            return Err(a.to_string());
        }
    }
    if args.contains(&"--numstat") {
        Ok(())
    } else {
        Err("git apply without --numstat".to_string())
    }
}

/// The rule a `(tool, args)` hits, looking through the wrappers the splitter
/// leaves in place (`xargs git rm`, `timeout 30 git push`, `nohup`, `nice`,
/// `command`, `exec`, `sudo`): the wrapped command is the one examined.
fn rule_for(tool: &str, args: &[String], depth: usize) -> Option<String> {
    match tool {
        "git" => git_rule(args),
        "gh" => gh_rule(args),
        _ if depth < 4 => {
            if let Some((inner, rest)) = unwrap_wrapper(tool, args) {
                return rule_for(&inner, rest, depth + 1);
            }
            // An UNKNOWN wrapper (`find … -exec git push`, `arch -arm64 git
            // push`, `xcrun`, `flock`, `stdbuf`, `caffeinate`, …): any word
            // whose basename is `git` or `gh` starts a command, except under
            // a tool that only prints or searches its arguments — `echo git
            // push` and `grep -rn git push` are text (EYES 80c076c8).
            if DATA_TOOLS.contains(&tool) {
                return None;
            }
            let at = args.iter().position(|a| {
                let base = a.rsplit('/').next().unwrap_or(a);
                base == "git" || base == "gh"
            })?;
            let inner = args[at].rsplit('/').next().unwrap_or(&args[at]).to_string();
            rule_for(&inner, &args[at + 1..], depth + 1)
        }
        _ => None,
    }
}

/// Tools whose arguments are text, never a command to run.
pub(super) const DATA_TOOLS: &[&str] = &[
    "echo", "printf", "cat", "grep", "egrep", "fgrep", "rg", "ag", "ack", "less", "more", "head",
    "tail", "awk", "sed", "sort", "uniq", "wc", "tr", "cut", "tee", "diff", "jq", "yq", "man",
    "which", "type", "whereis", "file", "stat", "ls", "basename", "dirname", "realpath", "test",
    "true", "false", "sleep", "date", "env",
];

/// Wrapper options that take a value as the next word, per wrapper.
const WRAPPER_VALUE_FLAGS: &[(&str, &[&str])] = &[
    ("xargs", &["-I", "-n", "-P", "-L", "-d", "-s", "-E", "-a", "--max-args", "--max-procs", "--delimiter", "--arg-file", "--replace"]),
    ("nice", &["-n", "--adjustment"]),
    ("timeout", &["-s", "--signal", "-k", "--kill-after"]),
    ("sudo", &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U", "-T"]),
    ("doas", &["-u", "-C"]),
    ("watch", &["-n", "--interval", "-d"]),
];

/// `(wrapped tool, its args)` when `tool` is a wrapper that runs its
/// remaining words as a command.
pub(super) fn unwrap_wrapper<'a>(tool: &str, args: &'a [String]) -> Option<(String, &'a [String])> {
    let known = matches!(
        tool,
        "xargs" | "nohup" | "timeout" | "nice" | "time" | "command" | "exec" | "builtin" | "sudo"
            | "doas" | "watch" | "env"
    );
    if !known {
        return None;
    }
    let value_flags = WRAPPER_VALUE_FLAGS
        .iter()
        .find(|(w, _)| *w == tool)
        .map(|(_, f)| *f)
        .unwrap_or(&[]);
    let mut i = 0;
    // `timeout DURATION cmd`: the duration is a positional word.
    let mut positional_to_skip = usize::from(tool == "timeout");
    while i < args.len() {
        let a = args[i].as_str();
        if value_flags.contains(&a) {
            i += 2;
            continue;
        }
        if a.starts_with('-') || (tool == "env" && a.contains('=')) {
            i += 1;
            continue;
        }
        if positional_to_skip > 0 {
            positional_to_skip -= 1;
            i += 1;
            continue;
        }
        let inner = a.rsplit('/').next().unwrap_or(a).to_string();
        return Some((inner, &args[i + 1..]));
    }
    None
}

/// git's global options that take a value as the NEXT word (`git -C dir push`).
const GIT_GLOBAL_WITH_VALUE: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--exec-path",
    "--super-prefix",
    "--config-env",
    "--list-cmds",
    "--attr-source",
    "--shallow-file",
];

fn git_rule(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if GIT_GLOBAL_WITH_VALUE.contains(&a) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            // `--git-dir=x`, `--no-pager`, `-p`, `-Cdir`: one word, skipped.
            i += 1;
            continue;
        }
        let verb = a;
        if GIT_DENIED_NOUNS.contains(&verb) {
            return Some(format!("git {verb}"));
        }
        if verb == "branch" {
            return args[i + 1..].iter().find_map(|w| {
                GIT_BRANCH_WRITE_VERBS
                    .iter()
                    .find(|v| w == *v || w.starts_with(&format!("{v}=")))
                    .map(|v| format!("git branch {v}"))
            });
        }
        return None;
    }
    None
}

/// gh's global options that take a value as the next word.
const GH_GLOBAL_WITH_VALUE: &[&str] = &["-R", "--repo", "--hostname"];

fn gh_rule(args: &[String]) -> Option<String> {
    let mut words = args.iter().map(String::as_str);
    let mut noun = None;
    while let Some(a) = words.next() {
        if GH_GLOBAL_WITH_VALUE.contains(&a) {
            words.next();
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        noun = Some(a);
        break;
    }
    let noun = noun?;
    if noun == "api" {
        return Some("gh api".to_string());
    }
    let (_, verbs) = GH_WRITE_VERBS.iter().find(|(n, _)| *n == noun)?;
    let verb = words.find(|a| !a.starts_with('-'))?;
    verbs.contains(&verb).then(|| format!("gh {noun} {verb}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Claude rendering keeps the existing write bans alongside the
    /// shared exclusions (`eyes_denies_*` in `agents::spawn` iterate
    /// the same consts): static denies, the verb-denied `git branch`, the
    /// full-noun git mutations, the verb-denied `gh` nouns, and `gh api`.
    #[test]
    fn the_claude_rendering_is_the_shipped_disallowed_list() {
        let list = claude_disallowed_tools(false);
        let padded = format!(" {list} ");
        for fixed in ["Edit", "Write", "NotebookEdit", "Agent", "Workflow", "Task", "Bash(git commit:*)", "Bash(git push:*)", "Bash(gh api:*)"] {
            assert!(padded.contains(&format!(" {fixed} ")), "{fixed} missing from {list}");
        }
        for verb in GIT_BRANCH_WRITE_VERBS {
            assert!(list.contains(&format!("Bash(git branch {verb}:*)")), "{verb}");
        }
        for noun in GIT_DENIED_NOUNS {
            assert!(list.contains(&format!("Bash(git {noun}:*)")), "{noun}");
        }
        for (noun, verbs) in GH_WRITE_VERBS {
            for verb in *verbs {
                assert!(list.contains(&format!("Bash(gh {noun} {verb}:*)")), "gh {noun} {verb}");
            }
        }
        // Read forms are NOT denied: a blanket noun would kill them.
        assert!(!list.contains("Bash(git branch:*)"));
        assert!(!list.contains("Bash(gh pr:*)"));
        assert!(!list.contains("Bash(git status"));
    }

    /// Claude's own tool names and Codex's: a file edit is denied whatever
    /// the connector calls it.
    #[test]
    fn a_read_only_role_may_not_edit_through_any_tool_name() {
        for name in ["Edit", "Write", "NotebookEdit", "Agent", "Workflow", "Task", "apply_patch"] {
            assert!(tool_denial(name).is_some(), "{name} must be denied");
        }
        for name in ["Read", "Grep", "Bash", "mcp__bot-hq-signaling__session_doc_write", "exec_command"] {
            assert_eq!(tool_denial(name), None, "{name} is not a file edit");
        }
    }

    /// The forms EYES listed (plan-eyes P5): every command the line RUNS is
    /// examined, so a shell, a wrapper, a `cd` or git's global options in
    /// front of the verb change nothing.
    #[test]
    fn a_denied_git_verb_is_found_wherever_the_line_runs_it() {
        let denied = [
            "git push",
            "git push origin main",
            "cd /tmp/x && git push",
            "echo a; git push",
            "sh -c 'git push'",
            "bash -c \"git commit -m x\"",
            "env git push",
            "env GIT_TRACE=1 git push",
            "git -C . push",
            "git -c core.editor=true commit -m x",
            "git --no-pager -C /tmp/x --git-dir=/tmp/x/.git push",
            "git branch -D old",
            "git branch --set-upstream-to=origin/main",
            "git checkout -b feature",
            "git stash",
            "git tag v1",
            "git cherry-pick abc",
            "git apply p.diff",
            "true && (git reset --hard HEAD)",
            "ls | xargs git rm",
            "$(git push)",
            // Wrappers the splitter does not know (EYES 80c076c8).
            "find . -name '*.rs' -exec git push \\;",
            "arch -arm64 git push",
            "xcrun git push origin main",
            "flock /tmp/l git push",
            "stdbuf -oL git push",
            "caffeinate -i git push",
            "nice -n 5 caffeinate gh pr merge 1",
        ];
        for cmd in denied {
            let d = command_denial(cmd);
            assert!(d.is_some(), "{cmd:?} must be denied");
        }
        let allowed = [
            "git status",
            "git log --oneline -5",
            "git diff HEAD~1",
            "git show HEAD:README.md",
            "git branch",
            "git branch --show-current",
            "git branch -a",
            "git branch --list 'codex*'",
            "git branch --contains abc",
            "git -C /tmp/x status",
            "git fetch origin",
            "git rev-parse HEAD",
            "git stash list",
            "git apply --numstat p.diff",
            "echo 'git push' > notes.txt",
            "grep -n 'git push' src/*.rs",
            "cat git-push.log",
            "ls",
            // Text, not a command: a data tool's arguments. (`printf '%s' gh pr
            // merge` is NOT here: the splitter starts a command at any `gh`
            // word, the Tool Gate's own rule, so a read-only role is refused
            // it too — a false positive worth less than a missed wrapper.)
            "echo git push",
            "grep -rn git push src",
            "wc -l git-push.log",
        ];
        for cmd in allowed {
            assert_eq!(command_denial(cmd), None, "{cmd:?} is a read");
        }
    }

    /// `gh` by write verb: the reads fall through, every write verb and `gh api`
    /// (the POST/PATCH escape hatch) are denied, global flags before the noun
    /// skipped.
    #[test]
    fn a_denied_gh_verb_is_found_and_the_reads_fall_through() {
        let denied = [
            "gh pr merge 12",
            "gh pr create --title x",
            "gh -R owner/repo pr comment 12 --body hi",
            "gh --repo owner/repo issue close 3",
            "gh release create v1",
            "gh repo delete x",
            "gh api repos/o/r/issues -f title=x",
            "gh api -X PATCH repos/o/r",
            "cd x && gh pr merge 1",
            "sh -c 'gh issue create -t x'",
        ];
        for cmd in denied {
            assert!(command_denial(cmd).is_some(), "{cmd:?} must be denied");
        }
        let allowed = [
            "gh pr view 12",
            "gh pr list",
            "gh pr diff 12",
            "gh pr checks 12",
            "gh issue view 3",
            "gh issue list --state open",
            "gh release view v1",
            "gh repo view",
            "gh run list",
            "gh auth status",
        ];
        for cmd in allowed {
            assert_eq!(command_denial(cmd), None, "{cmd:?} is a read");
        }
    }

    /// The refusal names the command it found and the rule, so the reviewer
    /// learns what was denied rather than guessing from a bare exit code.
    #[test]
    fn a_denial_names_the_offending_command() {
        let d = command_denial("cd x && git -C . push origin main").expect("denied");
        assert_eq!(d.command, "git -C . push origin main");
        assert!(d.rule.contains("git push"), "{}", d.rule);
        let d = command_denial("gh pr merge 1").expect("denied");
        assert!(d.rule.contains("gh pr merge"), "{}", d.rule);
        let d = command_denial("gh api -X POST x").expect("denied");
        assert!(d.rule.contains("gh api"), "{}", d.rule);
    }

    /// The kept ban that refuses `command` on Claude Code: `*` stands for any
    /// text of the whole line, a `:*` at the end for nothing or more words.
    fn kept_ban(command: &str) -> Option<String> {
        fn hits(pattern: &str, text: &str) -> bool {
            match pattern.split_once('*') {
                None => pattern == text,
                Some((before, after)) => text
                    .strip_prefix(before)
                    .is_some_and(|rest| rest.char_indices().map(|(at, _)| at).chain([rest.len()]).any(|at| hits(after, &rest[at..]))),
            }
        }
        let bans = opened_bans().join(" ");
        let mut patterns = bans.split("Bash(").filter_map(|ban| ban.trim_end().strip_suffix(')'));
        patterns
            .find(|pattern| match pattern.strip_suffix(":*") {
                Some(words) => command == words || command.starts_with(&format!("{words} ")),
                None => hits(pattern, command),
            })
            .map(str::to_string)
    }

    /// What was measured on Claude Code 2.1.354, and what a ban still names.
    #[test]
    fn the_kept_bans_name_the_forms_that_write() {
        for (command, ban) in [
            ("gh api -f a=b repos/o/r/pulls", "gh api -f*"),
            ("gh api repos/o/r/pulls -f a=b", "gh api * -f*=*"),
            ("gh api repos/o/r/pulls -F body=@x", "gh api * -F*=*"),
            ("gh api repos/o/r/pulls --input f", "gh api * --input*"),
            ("gh api repos/o/r/pulls -X POST", "gh api * -X P*"),
            ("git stash drop", "git stash drop:*"),
            ("git stash", "git stash"),
            ("git apply --numstat --cached x.patch", "git apply * --cached*"),
            ("git apply -3 x.patch", "git apply -3*"),
        ] {
            assert_eq!(kept_ban(command).as_deref(), Some(ban), "{command}");
        }
        // The hook alone refuses these.
        for command in ["gh api repos/o/r/pulls -X \"POST\"", "git apply --numstat x.patch -3", "git apply x.patch"] {
            assert_eq!(kept_ban(command), None, "{command}");
            assert_refused(command);
        }
    }

    /// Both enforcers give one answer: the Codex hook through
    /// [`command_denial`], the Claude hook through [`claude_denial`]. No ban
    /// that Claude Code keeps beside its hook refuses the command either.
    fn assert_passes(command: &str) {
        assert_eq!(kept_ban(command), None, "{command:?} is an open read");
        assert_eq!(command_denial(command), None, "{command:?} is an open read");
        assert_eq!(claude_denial(command, true), None, "{command:?} is an open read");
    }

    fn assert_refused(command: &str) {
        assert!(command_denial(command).is_some(), "{command:?} must be refused");
        let d = claude_denial(command, true).unwrap_or_else(|| panic!("{command:?} must be refused by the hook that decides"));
        assert!(d.hint.is_some(), "{command:?} says what passes");
    }

    #[test]
    fn a_read_of_one_repository_passes() {
        for command in [
            "gh api repos/o/r",
            "gh api /repos/o/r",
            "gh api \"repos/o/r\"",
            "gh api repos/o/r/pulls/1",
            "gh api -X GET repos/o/r/pulls",
            "gh api --method GET repos/o/r/pulls",
            "gh api 'repos/o/r/issues?state=open'",
            "gh api 'repos/o/r/contents/a?ref=x..y'",
            "gh api 'repos/{owner}/{repo}/pulls'",
            "gh api 'repos/:owner/:repo/pulls'",
            "gh api 'repos/{owner}/{repo}/branches/{branch}'",
            "gh api 'repos/{owner}/{repo}/commits/{branch}/check-runs'",
            "gh api -H 'Accept: application/vnd.github.raw' repos/o/r/contents/README.md",
            "gh api -H 'X-GitHub-Api-Version: 2022-11-28' --paginate --slurp repos/o/r/issues",
            "gh api repos/o/r --jq .name",
            "gh api repos/o/r -q .name --cache 1h",
            "gh api repos/o/r/pulls | jq '.[].number' | head -5",
            "gh api repos/o/r/pulls | cut -f1",
            "gh api repos/o/r/pulls | grep -F x | cut -d: -f 2",
            "/usr/bin/gh api repos/o/r",
            // About the repository.
            "gh api repos/o/r/keys",
            "gh api repos/o/r/invitations",
            "gh api repos/o/r/collaborators",
            "gh api repos/o/r/installation",
            "gh api repos/o/r/traffic/clones",
            "gh api repos/o/r/actions/runners",
            "gh api repos/o/r/security-advisories",
            // Names in the repository, not the places of that name.
            "gh api repos/o/r/contents/frontend/src/hooks/useCards.ts",
            "gh api repos/o/r/contents/secrets/README.md",
            "gh api repos/o/r/commits/hooks",
            "gh api repos/o/r/git/ref/heads/hooks",
            "gh api repos/o/r/contents/.env.example",
        ] {
            if command.starts_with('/') && !cfg!(unix) {
                continue;
            }
            assert_passes(command);
        }
    }

    #[test]
    fn a_gh_api_call_that_is_no_plain_read_is_refused() {
        for command in [
            "gh api -X POST repos/o/r/issues -f title=x",
            "gh api repos/o/r/issues -f title=x",
            "gh api -X GET repos/o/r/issues -f state=open",
            "gh api repos/o/r/issues -F body=@notes.md",
            "gh api --method DELETE repos/o/r/git/refs/heads/x",
            "gh api -XDELETE repos/o/r",
            "gh api --method=PATCH repos/o/r",
            "gh api -X delete repos/o/r",
            "gh api repos/o/r/issues --input body.json",
            "gh api repos/o/r/issues --input -",
            "gh api graphql -f query='{viewer{login}}'",
            "gh api graphql",
            "gh api /graphql",
            "gh api GraphQL",
            "gh api -H 'X-HTTP-Method-Override: DELETE' repos/o/r",
            "gh api -H 'Authorization: token x' repos/o/r",
            "gh api -iXPOST repos/o/r/issues",
            "gh api --some-new-flag repos/o/r",
            "gh api -i repos/o/r",
            "gh api --include repos/o/r",
            "gh api --verbose repos/o/r",
            "gh api --hostname other.example repos/o/r",
            "gh api --hostname=other.example repos/o/r",
            "gh api repos/o/r/pulls user",
            "gh -R o/r api repos/o/r",
            "gh api",
            // The line around it.
            "gh api repos/o/r/pulls && gh api -X DELETE repos/o/r",
            "gh api repos/o/r/pulls; rm x",
            "gh api repos/o/r/pulls > out.json",
            "gh api repos/o/r/pulls | tee out.json",
            "gh api repos/o/r/pulls | sh",
            "gh api repos/o/r/pulls | xargs gh api -X DELETE",
            "gh api repos/o/r/pulls | jq --rawfile k f .",
            "gh api repos/o/r/pulls | grep -f patterns.txt",
            "gh api repos/o/r/pulls | python3 -c 'print(1)'",
            "echo $(gh api -X POST repos/o/r/issues)",
            "gh api repos/o/r/pulls &",
            "cd x && gh api repos/o/r",
            "gh api repos/o/r\ngh api user",
            "GH_HOST=other.example gh api repos/o/r",
            "GH_CONFIG_DIR=/tmp/x gh api repos/o/r",
            "GH_REPO=o/other gh api 'repos/{owner}/{repo}'",
            "HTTPS_PROXY=http://x gh api repos/o/r",
            "env gh api repos/o/r",
            "xargs gh api -X DELETE < list",
            "sh -c 'gh api -X POST repos/o/r/issues'",
            "find . -exec gh api repos/o/r \\;",
            "./gh api repos/o/r/pulls",
            "/tmp/bin/gh api repos/o/r/pulls",
            // A word the shell computes.
            "gh api \"repos/o/r/pulls/$n\"",
            "gh api \"repos/$x\"",
            "gh api \"repos/o/r/$(cat f)\"",
            "gh api \"repos/o/r/`cat f`\"",
            "gh api repos/{owner,x}/r",
            "gh api repos/{owner}/{repo}",
        ] {
            assert_refused(command);
        }
    }

    #[test]
    fn a_path_that_is_no_repositorys_is_refused() {
        for path in [
            // Other roots.
            "user", "/user", "user/emails", "user/keys", "user/repos", "user/orgs", "user/installations", "issues",
            "notifications", "/notifications", "notifications/threads/1", "orgs/acme", "orgs/acme/members",
            "organizations", "teams/1", "users/someone", "search/code?q=x", "gists", "rate_limit", "meta", "events",
            "repositories/123", "app", "installation/repositories", "enterprises/x", "/", "",
            // Look-alikes.
            "repos", "repos/", "repos/o", "repos/o/", "repos//r", "reposx/o/r", "Repos/o/r", "REPOS/o/r",
            "%72epos/o/r", "repos%2Fo%2Fr", " repos/o/r", "repos\\o\\r", "//repos/o/r", "//user", "///user",
            "repos/o/r/", "repos/o/r//user", "repos/o/r x/pulls",
            // Dot parts, plain and encoded.
            "repos/../user", "repos/o/r/../../../user", "repos/o/r/..", "repos/./../notifications", "repos/./r",
            "repos/o/r/%2e%2e/%2e%2e/%2e%2e/user", "repos/o/r/.%2E/.%2e/%2E./user", "repos/o/..%2f..%2f..%2fuser",
            "repos/o/r/..\\..\\..\\user", "/repos/o/r/%2E%2E/%2E%2E/%2E%2E/notifications",
            // Full addresses.
            "https://api.github.com/user", "https://api.github.com/repos/o/r", "https://other.example/repos/o/r",
            "http://api.github.com/repos/o/r", "HTTPS://api.github.com/user",
            "https://api.github.com@other.example/repos/o/r", "api.github.com/repos/o/r",
            // Placeholders in another place than their own.
            "{owner}/{repo}", "orgs/{owner}", "users/{owner}", "repos/{owner}/{repo}/../../../user",
            "repos/{owner}/../../user", "repos/{repo}/{owner}", "repos/{branch}/r", "repos/o/{branch}",
            "repos/o/r/{owner}", "repos/o/r/{branch}", "repos/o/r/{other}",
            // About the account, its organisation, or with a credential in the answer.
            "repos/o/r/notifications", "repos/o/r/notifications?all=true", "repos/o/r/notifications#x",
            "repos/o/r/notifications/", "repos/o/r/Notifications", "repos/o/r/%6eotifications",
            "repos/o/r/subscription", "repos/o/r/teams", "repos/o/r/codespaces", "repos/o/r/codespaces/secrets",
            "repos/o/r/codespaces/secrets/public-key", "repos/o/r/actions/organization-secrets",
            "repos/o/r/actions/organization-variables", "repos/o/r/actions/secrets", "repos/o/r/actions/%73ecrets",
            "repos/o/r/actions/secrets/NAME", "repos/o/r/actions/secrets?per_page=1",
            "repos/o/r/environments/prod/secrets", "repos/o/r/dependabot/secrets", "repos/o/r/secret-scanning/alerts",
            "repos/o/r/SECRET-scanning/alerts", "repos/o/r/secret-scanning/alerts/1/locations", "repos/o/r/hooks",
            "/repos/o/r/hooks", "repos/o/r/hooks/1/config", "repos/o/r/hooks/1/deliveries",
            "repos/o/r/actions/variables", "repos/o/r/environments/prod/variables",
            "repos/o/r/branches/main/protection/restrictions/teams",
            // A private file by its name.
            "repos/o/r/contents/.env", "repos/o/r/contents/config/.env.production", "repos/o/r/contents/k/id_rsa",
            "repos/o/r/contents/certs/x.pem", "repos/o/r/contents/.env?ref=main",
        ] {
            assert_refused(&format!("gh api '{path}'"));
        }
    }

    #[test]
    fn the_two_git_reads_pass() {
        for command in [
            "git stash list",
            "git stash list -5",
            "git stash list -n 5",
            "git stash list -n5",
            "git stash list --max-count=5",
            "git stash list --oneline",
            "git stash list --format=%gd",
            "git stash list --format='%H %gs' --date=iso",
            "git stash list --pretty=format:%h",
            "git stash list --pretty=medium",
            "git -C /tmp/x stash list",
            "git --no-pager stash list",
            "/usr/bin/git stash list",
            "cd /tmp/x && git stash list; git status",
            "git stash list | wc -l",
            "git stash list 2>/dev/null",
            "git stash list 2>&1 | head -3",
            "git apply --numstat x.patch",
            "git apply x.patch --numstat",
            "git apply --numstat --stat --summary -z -p2 -R x.patch y.patch",
            "git apply --reverse --numstat -",
            "git diff | git apply --numstat",
            "git apply --numstat < x.patch",
            "git apply --numstat x.patch | head -3",
            "git apply --numstat x.patch | cut -f3",
            "git -C sub apply --numstat '../a b.patch'",
        ] {
            assert_passes(command);
        }
    }

    #[test]
    fn every_other_git_stash_and_apply_is_refused() {
        for command in [
            "git stash", "git stash -u", "git stash -k", "git stash -p", "git stash -m x", "git stash --all",
            "git stash --staged", "git stash push", "git stash save x", "git stash pop", "git stash apply",
            "git stash drop", "git stash clear", "git stash branch b", "git stash create", "git stash store x",
            "git stash export --print", "git stash import x", "git stash show", "git stash show -p",
            "git stash list --output=/tmp/x", "git stash list --output /tmp/x", "git stash list --no-walk",
            "git stash list --anything-new", "git stash list -Sx --pickaxe-all", "git stash list stash@{0}",
            "git stash list 'stash@{0}'", "git stash list -- path", "git stash list -p", "git stash list -p --ext-diff",
            "git stash list -p --textconv", "git stash list -n x", "git stash list -n", "git stash list -5x",
            "git stash list --format=%G?", "git stash list --format=tformat:%GS", "git stash list --pretty=format:%+GK",
            "git stash list --format='% GK'", "git stash list --format=mine", "git stash list --format=",
            "git stash list --pretty", "git stash list --form=%h", "git stash list $x", "git stash list \"$x\"",
            "git stash list --date=$x", "git stash -- list", "git stash --list", "git stash List",
            "git stash list && git stash drop", "git stash list; git stash pop",
            "git stash list | xargs -n1 git stash drop", "echo $(git stash clear)",
            "git -C other stash drop", "git -c x=y stash list", "git -c x=y stash pop", "git --git-dir=.git stash list",
            "git --git-dir=.git stash clear", "git --work-tree=x stash list", "git --exec-path=/tmp/x stash list",
            "git --config-env=a=b stash list", "git -p stash list", "git -C \"$x\" stash list",
            "GIT_EXTERNAL_DIFF=x git stash list", "GIT_DIR=x git stash list", "env git stash list",
            "timeout 5 git stash list", "timeout 5 git stash drop", "find . -exec git stash drop \\;",
            "./git stash list", "/tmp/bin/git stash list", "sh -c 'git stash drop'",
            // apply
            "git apply x.patch", "git apply --check x.patch", "git apply --stat x.patch", "git apply --summary x.patch",
            "git apply --numstat --apply x.patch", "git apply --apply --numstat x.patch",
            "git apply --numstat --index x.patch", "git apply --numstat --cached x.patch",
            "git apply --numstat -3 x.patch", "git apply --numstat --3way x.patch", "git apply --numstat --check x.patch",
            "git apply --numstat --no-numstat x.patch", "git apply --directory --numstat x.patch",
            "git apply --exclude --numstat x.patch", "git apply --include --numstat x.patch",
            "git apply --whitespace --numstat x.patch", "git apply --numstat --whitespace=fix x.patch",
            "git apply --numstat --exclude=x x.patch", "git apply --numstat --include=x x.patch",
            "git apply --numstat --directory=x x.patch", "git apply -- --numstat", "git apply x.patch -- --numstat",
            "git apply --numstat -- x.patch", "git apply --numstat --ap x.patch", "git apply --numstat --ind x.patch",
            "git apply --numstat --cach x.patch", "git apply --numstat --3 x.patch", "git apply --numstat --rej x.patch",
            "git apply --num x.patch", "git apply --numstat --build-fake-ancestor=/tmp/i x.patch",
            "git apply --numstat --reject x.patch", "git apply --numstat -N x.patch",
            "git apply --numstat --intent-to-add x.patch", "git apply --numstat --unsafe-paths x.patch",
            "git apply --numstat -p x.patch", "git apply --numstat \"$x\"", "git apply --numstat *.patch",
            "git apply --numstat id_rsa", "git apply --numstat a/.env",
            "git apply --numstat x.patch && git apply x.patch", "xargs git apply < list",
            "find . -name '*.patch' -exec git apply {} \\;", "git -C other apply x.patch",
            "git -c apply.whitespace=fix apply --numstat x.patch",
        ] {
            assert_refused(command);
        }
    }

    /// Each of the three reads is judged with what stands behind `&>file`.
    #[test]
    fn both_outputs_in_one_redirection_open_none_of_the_three() {
        for op in ["&>", "&>>", "&> ", "&>|", ">&|"] {
            for command in [
                format!("git apply --numstat x.patch {op}out --apply"),
                format!("git apply --numstat {op}out --index x.patch"),
                format!("git stash list {op}out --output=x"),
                format!("git stash {op}out drop"),
                format!("git apply {op}out x.patch"),
                format!("gh api repos/o/r {op}out -X DELETE"),
            ] {
                assert_refused(&command);
            }
        }
        for command in [
            "git stash list &>/dev/null",
            "git stash list &>>out -5",
            "git apply --numstat x.patch &>out",
            "git apply --numstat &>out x.patch",
            "git log &>out -5",
        ] {
            assert_passes(command);
        }
    }

    /// Nor does the name of a redirection's file make another command of one
    /// that is refused.
    #[test]
    fn the_name_of_a_redirections_file_opens_nothing() {
        for op in [">", "2>>", "&>", "<"] {
            for command in [
                format!("git {op}status push"),
                format!("git {op}log commit -m x"),
                format!("git -C {op}x sub push"),
                format!("xargs {op}echo git push"),
                format!("timeout 5 {op}cat git commit -m x"),
                format!("gh {op}pr issue close 5"),
            ] {
                assert!(command_denial(&command).is_some(), "{command}");
                assert!(claude_denial(&command, true).is_some(), "{command}");
            }
            for command in [format!("git {op}out status"), format!("git log {op}out -5"), format!("git status {op}push")] {
                assert_eq!(command_denial(&command), None, "{command}");
            }
        }
    }

    /// Only the three opened kinds say which of their reads pass, and only to
    /// a participant they are open to.
    #[test]
    fn a_refusal_names_the_reads_only_where_they_are_open() {
        for command in ["echo git stash drop", "echo gh pr merge", "gh pr view 1", "gh search prs x", "ls"] {
            assert_eq!(claude_denial(command, true), None, "{command:?}");
        }
        let d = claude_denial("git log -1 && git stash drop", true).expect("the second command is looked at too");
        assert_eq!(d.command, "git stash drop");
        assert!(d.hint.unwrap().contains("`drop` is not one of them"));
        for command in ["git stash drop", "git apply x.patch", "gh api user"] {
            assert!(claude_denial(command, true).unwrap().hint.is_some(), "{command}");
            assert_eq!(claude_denial(command, false).expect(command).hint, None, "{command}");
        }
        assert_eq!(claude_denial("git push", true).unwrap().hint, None);
        assert_eq!(command_denial("git push").unwrap().hint, None);
    }

    /// Every git form the bans are made from is refused by the hook as well,
    /// in the spellings no ban sees.
    #[test]
    fn a_banned_git_form_is_refused_to_claude_in_every_spelling() {
        let nouns = GIT_DENIED_NOUNS.iter().map(|n| n.to_string());
        let forms: Vec<String> = nouns.chain(GIT_BRANCH_WRITE_VERBS.iter().map(|v| format!("branch {v}"))).collect();
        assert!(forms.len() > 25, "{forms:?}");
        for form in forms {
            for command in [
                format!("git {form} x"),
                format!("git -C other {form} x"),
                format!("git --git-dir=other/.git {form} x"),
                format!("git --attr-source HEAD {form} x"),
                format!("git --shallow-file tag {form} x"),
                format!("GIT_DIR=other git {form} x"),
                format!("env git {form} x"),
                format!("sh -c 'git {form} x'"),
                format!("ls | xargs git {form}"),
                format!("timeout 5 git {form} x"),
                format!("cd other; git {form} x"),
            ] {
                for opened in [true, false] {
                    let d = claude_denial(&command, opened).unwrap_or_else(|| panic!("{command:?} must be refused"));
                    assert_eq!(d.rule, format!("git {form}"), "{command:?}");
                }
            }
        }
        for read in ["git -C x log -1", "git -C x branch --list 'a*'", "sh -c 'git status'", "ls | xargs git show", "git -C x show tag"] {
            assert_eq!(claude_denial(read, true), None, "{read:?}");
            assert_eq!(claude_denial(read, false), None, "{read:?}");
        }
    }

    /// The hook lets a `git tag` that lists go on, and none that could write.
    /// Codex keeps refusing every one.
    #[test]
    fn a_git_tag_that_only_lists_passes_the_claude_hook() {
        for command in [
            "git -C x tag --contains abc", "git -C x tag --points-at HEAD", "git -C x tag -l", "git -C x tag --list 'v1*'",
            "git -C x tag -l -n3 --sort=-creatordate --format='%(refname)' --column=never -i", "git --no-pager tag --merged",
            "git -C x tag --no-merged=main --no-contains=abc", "git -C x tag --contains \"$c\" | head -3",
        ] {
            assert_eq!(claude_denial(command, true), None, "{command:?}");
            assert_eq!(claude_denial(command, false), None, "{command:?}");
            assert!(command_denial(command).is_some(), "{command:?} on Codex");
        }
        for command in [
            "git -C x tag", "git -C x tag v1", "git -C x tag -d v1", "git -C x tag -a v1 -m x", "git -C x tag -f v1",
            "git -C x tag --sort=refname v1", "git -C x tag -i v1", "git -C x tag -n v1", "git -C x tag --column v1",
            "git -C x tag --sort --list v1", "git -C x tag --format --list v1", "git -C x tag -l -d v1",
            "git -C x tag --contains abc --force v1", "git -C x tag -F file -l", "git -C x tag -nx -l", "git -C x tag -- -l",
            "git -C x tag -l && git -C x tag v1", "git --shallow-file tag tag v1", "find . -exec git tag -d v1 \\;",
        ] {
            let d = claude_denial(command, true).unwrap_or_else(|| panic!("{command:?} must be refused"));
            assert_eq!(d.rule, "git tag", "{command:?}");
        }
    }

    /// Wherever a line runs it, and with no verb list to be missing from.
    #[test]
    fn a_gh_command_that_is_no_read_is_refused_with_the_reads_named() {
        for (command, said) in [
            ("gh pr merge 1", "gh pr merge"),
            ("sh -c 'gh pr merge 1'", "gh pr merge"),
            ("gh workflow run x.yml", "gh workflow run"),
            ("cd x && gh run rerun 5", "gh run rerun"),
            ("gh auth token", "gh auth token"),
        ] {
            for denial in [claude_denial(command, true), command_denial(command), claude_denial(command, false)] {
                let hint = denial.unwrap_or_else(|| panic!("{command}")).hint.unwrap();
                assert!(
                    hint.starts_with(&format!("`{said}` is not one of the reads your role may run (view, list, status, checks, diff, search).")),
                    "{command}: {hint}"
                );
            }
        }
        for command in ["gh search issues x", "gh run list", "gh pr checks 1"] {
            assert_eq!(claude_denial(command, false), None, "{command}");
        }
    }

    /// What passes writes nothing: each form runs in a repository with a
    /// change, a stage and a stash, and all of it is as before.
    #[cfg(unix)]
    #[test]
    fn the_git_reads_leave_the_repository_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let sh = |script: &str| {
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .current_dir(dir.path())
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        sh("git init -q r && cd r && git config user.name t && git config user.email t@example.com \
            && printf 'a\\n' > f && git add f && git commit -qm one \
            && printf 'b\\n' > f && git stash push -q \
            && printf 'c\\n' > f && git diff > ../x.patch && git checkout -q f \
            && printf 'n\\n' > g && git add g && printf 'd\\n' > h");
        let state = || sh("cd r && cat f g h && git ls-files -s && git rev-parse HEAD stash@{0} && ls -A . .git && git status --porcelain");
        let before = state();
        for (command, says) in [
            ("git stash list", "WIP on"),
            ("git stash list -1 --oneline", "stash@{0}"),
            ("git stash list -n 1 --format='%gd %s' --date=iso", "stash@{"),
            ("git --no-pager stash list --pretty=medium", "Reflog"),
            ("git apply --numstat ../x.patch", "1\t1\tf"),
            ("git apply --stat --summary --numstat -z -p1 ../x.patch", "1\t1\tf"),
            ("git apply -R --numstat ../x.patch", "1\t1\tf"),
            ("git apply --numstat < ../x.patch", "1\t1\tf"),
            ("cat ../x.patch | git apply --numstat -", "1\t1\tf"),
        ] {
            assert_passes(command);
            let out = sh(&format!("cd r && {command}"));
            assert!(out.contains(says), "{command}: {out}");
            assert_eq!(state(), before, "{command} changed something");
        }
    }
}
