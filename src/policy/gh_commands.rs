//! Which `gh` commands only read. Every other one changes something, as far as
//! bot-hq is concerned: for a role that may edit it is held like a command on
//! the Tool Gate's list ([`super::tool_gate::match_keyword`]), for a role that
//! may not it is refused ([`super::read_only_rules`]).
//!
//! The question is asked of what a line RUNS (`signaling::commands_run`):
//! through `&&`, `|`, `$(…)`, `sh -c '…'`, `xargs` and wrappers. What cannot be
//! told is a change: an extension's or an alias's name, an option in front of
//! the command that bot-hq does not know, a word the shell computes.
//!
//! Not seen: a `gh` inside a script file or an interpreter's text, and what the
//! environment makes of a read (`GH_BROWSER`, `GH_PAGER`).

use super::read_only_rules::{unwrap_wrapper, DATA_TOOLS};
use crate::signaling::{commands_run, RunCommand, Word};

/// The words that make a read of a known noun: `gh pr view`. The whole list;
/// one more read is one more word here.
const READ_WORDS: &[&str] = &["view", "list", "status", "checks", "diff"];

/// gh's own commands that read whatever follows them.
const READ_NOUNS: &[&str] = &["status", "search"];

/// The plain reads, as every text names them.
pub const READS_SAID: &str = "view, list, status, checks, diff, search";

/// gh's own nouns that have such a read. A word that is none of them can be an
/// extension or an alias, which can do anything.
const NOUNS: &[&str] = &[
    "alias", "auth", "cache", "codespace", "config", "extension", "gist", "gpg-key", "issue", "label", "org", "pr",
    "project", "release", "repo", "ruleset", "run", "secret", "ssh-key", "variable", "workflow",
];

/// Options that may stand in front of the noun or the verb; each takes a value.
const LEADING_OPTIONS: &[&str] = &["-R", "--repo", "--hostname"];

/// Programs whose words are names of files, of packages or of programs, beside
/// [`DATA_TOOLS`]: a `gh` among them is not run.
const NAME_TOOLS: &[&str] = &[
    "cp", "mv", "rm", "mkdir", "rmdir", "ln", "touch", "cd", "pushd", "chmod", "chown", "du", "open", "hash",
    "whence", "where", "brew", "apt", "apt-get", "dnf", "yum", "pacman", "apk", "snap", "port", "scoop", "choco",
    "winget",
];

/// A `gh` command that is no plain read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhChange {
    /// `gh pr merge`, for the texts.
    pub said: String,
    /// `gh`, the noun, the verb and what follows, lower case, without the
    /// options in front of the verb.
    words: Vec<String>,
}

impl GhChange {
    fn new(noun: &str, verb: &str, rest: &[Word]) -> Self {
        let shown: Vec<&str> = ["gh", noun, verb].into_iter().filter(|w| !w.is_empty()).collect();
        let mut words: Vec<String> = shown.iter().map(|w| w.to_lowercase()).collect();
        if !verb.is_empty() {
            words.extend(rest.iter().map(|w| w.text.to_lowercase()));
        }
        Self { said: shown.join(" "), words }
    }

    /// Whether `keyword` names this very command, as `gh`, `gh pr` and `gh pr
    /// comment` name `gh -R o/r pr comment 5`: from its beginning, in whole
    /// words.
    pub fn is_named_by(&self, keyword: &str) -> bool {
        let named: Vec<String> = keyword.split_whitespace().map(str::to_lowercase).collect();
        !named.is_empty() && self.words.starts_with(&named)
    }
}

/// Only a literal built-in help request may precede the optional pipe.
/// Match the original text so wrappers and option values cannot vanish in
/// tokenization. For Bash this exempts the whole line from keyword checks.
pub(crate) fn standalone_help(command: &str) -> bool {
    match command.split_once('|') {
        None => literal_help(command),
        Some((help, filter)) => literal_help(help)
            && !filter.starts_with(['|', '&'])
            && crate::signaling::help_pipe(command),
    }
}

fn literal_help(command: &str) -> bool {
    let words: Vec<_> = command.split([' ', '\t']).filter(|w| !w.is_empty()).take(5).collect();
    let builtin = |noun: &str| NOUNS.contains(&noun) || READ_NOUNS.contains(&noun) || noun == "api";
    match words.as_slice() {
        ["gh", "help" | "--help"] => true,
        ["gh", "help", noun] | ["gh", noun, "--help"] => builtin(noun),
        // A two-word alias can begin with a built-in noun. Only known
        // pairs qualify (https://cli.github.com/manual/gh_alias_set).
        ["gh", "help", noun, verb] | ["gh", noun, verb, "--help"] => matches!((*noun, *verb),
            ("pr", "checkout" | "checks" | "close" | "comment" | "create" | "diff" | "edit" | "list" | "lock"
                | "merge" | "ready" | "reopen" | "revert" | "review" | "status" | "unlock" | "update-branch" | "view")
            | ("issue", "close" | "comment" | "create" | "delete" | "develop" | "edit" | "list" | "lock" | "pin"
                | "reopen" | "status" | "transfer" | "unlock" | "unpin" | "view")
            | ("repo", "archive" | "clone" | "create" | "delete" | "edit" | "fork" | "list" | "rename" | "set-default"
                | "sync" | "unarchive" | "view")
            | ("release", "create" | "delete" | "delete-asset" | "download" | "edit" | "list" | "upload" | "view")
            | ("workflow", "disable" | "enable" | "list" | "run" | "view")
            | ("run", "cancel" | "delete" | "download" | "list" | "rerun" | "view" | "watch")
            | ("search", "code" | "commits" | "issues" | "prs" | "repos")
            | ("auth", "login" | "logout" | "refresh" | "setup-git" | "status" | "switch" | "token")
            | ("alias", "delete" | "import" | "list" | "set")
            | ("cache", "delete" | "list")
            | ("config", "clear-cache" | "get" | "list" | "set")
            | ("extension", "browse" | "create" | "exec" | "install" | "list" | "remove" | "search" | "upgrade")
            | ("gist", "clone" | "create" | "delete" | "edit" | "list" | "rename" | "view")
            | ("gpg-key" | "ssh-key", "add" | "delete" | "list")
            | ("label", "clone" | "create" | "delete" | "edit" | "list")
            | ("org", "list")
            | ("ruleset", "check" | "list" | "view")
            | ("secret" | "variable", "delete" | "list" | "set")
            | ("variable", "get")
            | ("codespace", "code" | "cp" | "create" | "delete" | "edit" | "jupyter" | "list" | "logs" | "ports"
                | "rebuild" | "ssh" | "stop" | "view")
            | ("project", "close" | "copy" | "create" | "delete" | "edit" | "field-create" | "field-delete"
                | "field-list" | "item-add" | "item-archive" | "item-create" | "item-delete" | "item-edit"
                | "item-list" | "link" | "list" | "mark-template" | "unlink" | "view")
        ),
        _ => false,
    }
}

/// The `gh` commands `command` runs that are no plain read, in their order.
pub fn changes(command: &str) -> Vec<GhChange> {
    if standalone_help(command) {
        return Vec::new();
    }
    let runs = commands_run(command);
    let mut found: Vec<GhChange> = runs.iter().filter_map(change).collect();
    if is_redefined(command, &runs) {
        found.push(GhChange::new("", "", &[]));
    }
    found
}

/// What `run` changes, or `None` for a read and for anything but `gh`.
pub(super) fn change(run: &RunCommand) -> Option<GhChange> {
    if run.tool != "gh" || run.is_api_get || is_only_named(run) {
        return None;
    }
    let words = run.words.as_slice();
    let (noun, words) = match next_word(words) {
        Next::Word(noun, rest) => (noun, rest),
        Next::Unclear(word) => return Some(GhChange::new(word, "", &[])),
        // `xargs gh` adds the words that say what it does.
        Next::End => return run.gets_more_words.then(|| GhChange::new("", "", &[])),
    };
    if READ_NOUNS.contains(&noun) {
        return None;
    }
    let (verb, rest) = match next_word(words) {
        Next::Word(verb, rest) => (verb, rest),
        Next::Unclear(word) => (word, &words[..0]),
        Next::End => ("", &words[..0]),
    };
    let mut change = GhChange::new(noun, verb, rest);
    if noun == "auth" && verb == "status" && prints_token(rest) {
        change.said = "gh auth status --show-token".to_string();
        return Some(change);
    }
    // The option that prints the token can be among the added words.
    if noun == "auth" && verb == "status" && run.gets_more_words {
        return Some(change);
    }
    let reads = NOUNS.contains(&noun) && READ_WORDS.contains(&verb);
    (!reads).then_some(change)
}

enum Next<'a> {
    Word(&'a str, &'a [Word]),
    /// An option bot-hq does not know, or a word the shell computes.
    Unclear(&'a str),
    End,
}

/// The next word of a `gh` command that is no option.
fn next_word(words: &[Word]) -> Next<'_> {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        let text = w.text.as_str();
        let value = if LEADING_OPTIONS.contains(&text) {
            i += 1;
            words.get(i)
        } else if text.starts_with("--repo=") || text.starts_with("--hostname=") || text.starts_with("-R") {
            Some(w)
        } else if text.starts_with('-') {
            // `gh --version`: options alone run nothing.
            return if words[i..].iter().all(|w| w.text.starts_with('-')) { Next::End } else { Next::Unclear(text) };
        } else if w.is_literal() {
            return Next::Word(text, &words[i + 1..]);
        } else {
            return Next::Unclear(text);
        };
        if value.is_some_and(Word::may_split) {
            return Next::Unclear(text);
        }
        i += 1;
    }
    Next::End
}

/// The one read with a form that prints a credential: `gh auth status` with
/// `-t` or `--show-token`, alone, in a cluster, or possibly in a word the shell
/// computes.
fn prints_token(rest: &[Word]) -> bool {
    rest.iter().any(|w| {
        !w.is_literal()
            || w.text.starts_with("--show-token")
            || (w.text.starts_with('-') && !w.text.starts_with("--") && w.text.contains('t'))
    })
}

/// The line names `gh` and does not run it: `grep -rn gh src`, `brew install
/// gh jq`, `command -v gh`.
fn is_only_named(run: &RunCommand) -> bool {
    let looked_up = run
        .prefix
        .windows(2)
        .any(|w| w[0] == "command" && w[1].starts_with('-') && w[1].contains(['v', 'V']));
    if looked_up {
        return true;
    }
    only_names(&run.behind)
}

/// Whether a program behind `words` is only named: what runs there is a tool
/// whose words are text or names, whatever wrappers stand before it.
pub(super) fn only_names(words: &[String]) -> bool {
    let mut words = words;
    for _ in 0..4 {
        let Some((first, rest)) = words.split_first() else { return false };
        let tool = basename(first);
        if tool == "find" {
            // Only what an `-exec` starts runs.
            let starts = |w: &String| matches!(w.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir");
            let Some(at) = rest.iter().rposition(starts) else { return true };
            words = &rest[at + 1..];
            continue;
        }
        if tool != "env" && (DATA_TOOLS.contains(&tool) || NAME_TOOLS.contains(&tool)) {
            return true;
        }
        let Some((_, inner)) = unwrap_wrapper(tool, rest) else { return false };
        words = &rest[rest.len() - inner.len() - 1..];
    }
    false
}

/// The line runs a `gh` and makes a function or an alias of that name: what it
/// calls `gh` is not gh.
pub(super) fn is_redefined(command: &str, runs: &[RunCommand]) -> bool {
    if !runs.iter().any(|run| run.tool == "gh" && !is_only_named(run)) {
        return false;
    }
    let function = command.match_indices("gh").any(|(at, name)| {
        let before = command[..at].chars().next_back();
        let after = command[at + name.len()..].trim_start();
        !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
            && after.strip_prefix('(').is_some_and(|rest| rest.trim_start().starts_with(')'))
    });
    function
        || runs.iter().any(|run| {
            run.tool == "alias" && run.words.iter().any(|w| w.text.starts_with("gh="))
                || run.tool == "function" && run.words.first().is_some_and(|w| w.text == "gh")
        })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{tool_gate, GateMode, GatedKeyword};

    fn help_keywords() -> [GatedKeyword; 4] {
        ["gh", "gh pr", "gh pr review", "git push"]
            .map(|word| GatedKeyword { keyword: word.into(), mode: GateMode::Gate })
    }

    #[test]
    fn bash_help_precedes_even_a_keyword_in_the_filter() {
        let keywords = help_keywords();
        let commands = [
            "gh pr review --help",
            "gh help pr review",
            "gh --help",
            "gh pr review --help | grep commit",
            "gh pr review --help | head -n 2",
            "gh pr review --help | command tail -5",
            "gh pr review --help | wc -l",
            "gh pr review --help | cut -c 1-20",
            "gh pr merge --help | grep 'git push'",
        ];
        for command in commands {
            assert_eq!(tool_gate::match_keyword("Other", command, &keywords), Some(GateMode::Gate), "{command}");
        }
        let held: Vec<_> = commands.into_iter()
            .filter(|command| tool_gate::match_keyword("Bash", command, &keywords).is_some())
            .collect();
        assert!(held.is_empty(), "{held:?}");
    }

    #[test]
    fn help_filter_data_alone_does_not_trigger_a_keyword() {
        let push = GatedKeyword { keyword: "git push".into(), mode: GateMode::Gate };
        assert_eq!(tool_gate::match_keyword("Bash", "gh pr merge --help | grep 'git push'", &[push]), None);
    }

    #[test]
    fn help_in_a_larger_command_keeps_keyword_gates() {
        let keywords = help_keywords();
        for command in [
            "gh pr review --help && gh pr review 5 --approve",
            "gh pr review --help; git push",
            "gh pr review --help | sh",
            "gh pr review --help | grep \"$(git push)\"",
            "gh pr review 5 --help",
            "gh pr review -h",
            "env gh pr review --help",
            "command gh pr review --help",
            "FOO=1 gh pr review --help",
            "git push; gh pr review --help",
            "echo before\ngh pr review --help",
            "gh pr review --help | grep commit && gh pr view 5",
        ] {
            assert_eq!(tool_gate::match_keyword("Bash", command, &keywords), Some(GateMode::Gate), "{command}");
        }
    }

    #[test]
    fn built_in_help_accepts_one_filter_reading_only_the_pipe() {
        use crate::policy::read_only_rules;
        use crate::signaling::is_outward;
        for command in [
            "gh pr review --help | grep commit",
            "gh pr review --help|head -n 2",
            "gh help pr review | command tail -5",
            "gh help | wc -l",
            "gh --help | cut -c 1-20",
            "gh pr ready --help | grep -E 'one|two'",
        ] {
            assert!(standalone_help(command), "{command}");
            assert!(changes(command).is_empty(), "{command}");
            assert!(!is_outward(command), "{command}");
            assert!(read_only_rules::command_denial(command).is_none(), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", command, &[]), None, "{command}");
        }
        for suffix in [
            "| grep -f patterns", "| grep x file", "| grep --file=patterns", "| grep -e x other",
            "| head -2 file", "| tail file", "| wc file", "| cut -c1 file",
            "| grep $pattern", "| grep $(echo x)", "| grep *", "| grep x >out", "| grep x <in",
            "| grep x; echo more", "| grep x && echo more", "| grep x | head", "| grep x;",
            "|& grep x", "|| grep x", "| grep x &", "| grep x\n", "| /other/grep x",
            "| jq .", "| rg --no-config x", "| cat", "| sh -c 'grep x'", "| grep 'x",
        ] {
            let command = format!("gh pr review --help {suffix}");
            assert!(!standalone_help(&command), "{command}");
            assert!(is_outward(&command), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", &command, &[]), Some(GateMode::Gate), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", &command, &help_keywords()), Some(GateMode::Gate), "{command}");
        }
        assert!(!standalone_help("gh pr review --body --help | grep commit"));
        let explicit = GatedKeyword { keyword: "gh pr review".into(), mode: GateMode::Gate };
        assert_eq!(tool_gate::match_keyword("Bash", "gh pr review --help | grep commit", &[explicit]), None);
    }

    #[test]
    fn only_standalone_builtin_help_is_exempt_from_publish_review() {
        use crate::policy::read_only_rules;
        use crate::signaling::is_outward;
        for command in [
            "gh pr ready --help", "gh help pr create", "gh pr create --help",
            "gh issue comment --help", "gh help", "gh pr --help", "gh --help",
        ] {
            assert!(changes(command).is_empty(), "{command}");
            assert!(!is_outward(command), "{command}");
            assert!(read_only_rules::command_denial(command).is_none(), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", command, &[]), None, "{command}");
        }
        for command in [
            "gh pr comment --body --help", "gh pr ready --repo --help", "gh --repo --help pr create",
            "gh pr create --help && gh pr ready 5", "echo text | gh help pr create",
            "gh pr ready --help >out", "gh help pr\ncreate", "gh pr ready --help; echo x",
            "gh extension-name --help", "gh pr $cmd --help", "xargs gh pr ready --help",
            "gh issue mine --help", "gh help pr publish", "gh pr deploy --help",
        ] {
            assert!(is_outward(command), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", command, &[]), Some(GateMode::Gate), "{command}");
            assert_eq!(tool_gate::match_keyword("Bash", command, &help_keywords()), Some(GateMode::Gate), "{command}");
        }
        let explicit = GatedKeyword { keyword: "gh pr ready".into(), mode: GateMode::Gate };
        assert_eq!(tool_gate::match_keyword("Bash", "gh pr ready --help", &[explicit]), None);
    }

    fn said(command: &str) -> Vec<String> {
        changes(command).into_iter().map(|c| c.said).collect()
    }

    #[test]
    fn the_texts_name_every_read() {
        for word in READ_WORDS.iter().chain(READ_NOUNS) {
            assert!(READS_SAID.split(", ").any(|said| said == *word), "{word}");
        }
        assert_eq!(READS_SAID.split(", ").count(), 6);
    }

    /// What `xargs` or `parallel` adds can make a change of a call that reads
    /// as written, wherever it stands in front.
    #[test]
    fn a_call_that_gets_more_words_is_held_unless_noun_and_verb_are_written() {
        for (command, what) in [
            ("cat list | xargs gh api repos/o/r", "gh api repos/o/r"),
            ("xargs -n1 gh api < list", "gh api"),
            ("cat list | xargs -I% gh api repos/o/r/pulls/%", "gh api repos/o/r/pulls/%"),
            ("cat list | timeout 5 xargs gh api repos/o/r", "gh api repos/o/r"),
            ("cat list | /usr/bin/xargs gh api repos/o/r", "gh api repos/o/r"),
            ("cat list | A=1 xargs gh api -X GET repos/o/r", "gh api -X"),
            ("cat list | xargs -I% sh -c 'gh api repos/o/r/%'", "gh api repos/o/r/%"),
            ("cat list | xargs -I% sh -c 'sh -c \"gh api repos/o/r/%\"'", "gh api repos/o/r/%"),
            ("parallel gh api repos/o/r/pulls/{} ::: 1 2", "gh api repos/o/r/pulls/{}"),
            ("parallel -j4 'gh api repos/o/r/pulls/{}' ::: 1 2", "gh api repos/o/r/pulls/{}"),
            ("parallel 'gh pr merge {}' ::: 1 2", "gh pr merge"),
            ("cat list | timeout 5 xargs gh", "gh"),
            ("cat list | xargs gh -R o/r", "gh"),
            ("cat list | xargs gh pr", "gh pr"),
            ("cat list | sudo xargs gh pr -R o/r", "gh pr"),
            ("cat list | xargs gh auth status", "gh auth status"),
            ("parallel gh auth status ::: x", "gh auth status"),
            ("cat list | xargs gh pr close", "gh pr close"),
        ] {
            let said = said(command);
            assert_eq!(said.len(), 1, "{command}: {said:?}");
            assert!(said[0].starts_with(what.split(" -").next().unwrap_or(what)), "{command}: {said:?}");
        }
        for command in [
            "cat list | xargs -n1 gh pr view",
            "cat list | timeout 5 xargs -n1 gh issue view",
            "cat list | xargs -I% gh pr checks %",
            "cat list | xargs -I% sh -c 'gh pr view %'",
            "parallel gh pr list -R {} ::: o/r o/s",
            "parallel 'gh pr view {}' ::: 1 2",
            "cat list | xargs gh search prs",
            // Behind the read, or only named.
            "gh api repos/o/r/pulls | xargs -n1 echo",
            "gh pr list | xargs -n1 basename",
            "gh api 'repos/o/r/contents/xargs'",
            "echo xargs gh api repos/o/r",
            "echo 'xargs gh api repos/o/r'",
            "grep -rn 'parallel' src; gh api repos/o/r",
            "xargs --version && gh auth status",
        ] {
            assert_eq!(said(command), Vec::<String>::new(), "{command}");
        }
    }

    /// A redirection's file neither looks a program up nor names a tool that
    /// only prints.
    #[test]
    fn the_name_of_a_redirections_file_hides_no_gh() {
        for command in [
            "time >command -v gh pr merge 5",
            "timeout 5 >echo gh pr merge 5",
            "xargs 2>grep gh pr merge",
            "xargs &>echo gh pr merge",
        ] {
            assert!(!changes(command).is_empty(), "{command}");
        }
        for command in ["command >out -v gh pr merge", "echo >xargs gh pr merge 5", ">log gh pr view 5"] {
            assert!(changes(command).is_empty(), "{command}");
        }
    }

    /// The quoted command of `parallel` is read behind any wrapper, and behind
    /// any option.
    #[test]
    fn the_quoted_command_of_parallel_is_read_wherever_it_stands() {
        for command in [
            "parallel 'gh pr merge {}' ::: 1",
            "timeout 5 parallel 'gh pr merge {}' ::: 1",
            "nice -n 5 /opt/x/parallel -j4 'gh pr merge {}' ::: 1 2",
            "parallel --colsep ' ' 'gh pr merge {}' ::: 1",
            "parallel --env sh 'gh pr merge {}' ::: 1",
            "timeout 5 parallel 2>out 'gh pr merge {}' ::: 1",
            "timeout 5 parallel 'gh api repos/o/r/issues' ::: 1",
            // With no command of its own it runs what stands behind `:::`.
            "parallel ::: 'gh pr merge 5'",
            "timeout 5 parallel -j 4 --bar ::: 'gh pr view 5' 'gh pr merge 5'",
            "parallel :::: list ::: 'gh pr merge 5'",
            "parallel ::: gh ::: pr ::: merge",
        ] {
            assert!(!changes(command).is_empty(), "{command}");
        }
        for command in [
            "timeout 5 parallel 'gh pr view {}' ::: 1",
            "echo parallel 'gh pr merge 5'",
            "grep -rn parallel 'gh pr merge 5'",
            "timeout 5 make >parallel 'gh pr merge 5'",
            "parallel 'echo {}' ::: 'gh pr merge 5'",
            "parallel echo ::: 'gh pr merge 5'",
            "parallel -j 4 echo {} ::: 'gh pr merge 5'",
            "parallel ::: 'gh pr view 5' 'echo x'",
        ] {
            assert_eq!(said(command), Vec::<String>::new(), "{command}");
        }
        // One word more is read once, however often the name stands.
        let line = format!("{}'gh pr merge 5'", "parallel ".repeat(2000));
        assert_eq!(said(&line).len(), 1);
    }

    /// The words behind `&>file` are gh's too.
    #[test]
    fn both_outputs_in_one_redirection_hide_no_word_of_gh() {
        for (command, what) in [
            ("gh &>out pr merge 5", "gh pr merge"),
            ("gh pr &>>out merge 5", "gh pr merge"),
            ("gh auth status &>out --show-token", "gh auth status --show-token"),
            ("gh api repos/o/r &>out -X DELETE", "gh api repos/o/r"),
        ] {
            assert_eq!(said(command), [what], "{command}");
        }
        for command in [
            "gh pr view 5 &>out",
            "gh pr view 5 &>/dev/null --json url",
            "gh &>>out pr view 5",
            "gh api repos/o/r &>out --jq .x",
        ] {
            assert_eq!(said(command), Vec::<String>::new(), "{command}");
        }
    }

    #[test]
    fn a_plain_read_is_no_change() {
        for command in [
            "gh pr view 5",
            "gh pr list --search 'is:open author:x'",
            "gh issue list --state open --json number,title",
            "gh pr checks 5 --watch",
            "gh pr diff 5 | head -40",
            "gh pr status",
            "gh status",
            "gh search prs x",
            "gh search code x --repo o/r | head -5",
            "gh search issues \"$q\" --json url",
            "gh run view 1 --log-failed 2>&1 | tail -20",
            "gh release list",
            "gh repo view o/r --web",
            "gh label list",
            "gh secret list",
            "gh variable list",
            "gh workflow list",
            "gh cache list",
            "gh project view 1 --owner o",
            "gh auth status",
            "gh auth status --hostname github.com",
            "gh -R o/r pr view 5",
            "gh --repo o/r issue view 5",
            "gh pr -R o/r view 5",
            "gh pr --repo=o/r view 5",
            "gh -Ro/r pr view 5",
            "gh -R \"$repo\" pr view 5",
            "gh pr view \"$n\"",
            "gh pr view $n -R $repo",
            "for n in 1 2; do gh pr view $n; done",
            "/opt/homebrew/bin/gh pr view 5",
            "sh -c 'gh pr view 5'",
            "echo $(gh pr list)",
            "ls | xargs -n1 gh pr view",
            "cd x && gh run list",
            // The API's own rule.
            "gh api repos/o/r/pulls",
            "gh api repos/o/r/pulls && gh pr list",
            "gh api \"repos/o/r/pulls/$n\" | jq .title",
        ] {
            assert_eq!(said(command), Vec::<String>::new(), "{command}");
        }
    }

    #[test]
    fn a_gh_that_does_nothing_or_does_not_run_is_no_change() {
        for command in [
            "gh",
            "gh --version",
            "gh --version 2>/dev/null",
            "gh --help",
            "command -v gh",
            "command -v gh jq",
            "which gh jq",
            "type gh",
            "brew install gh jq",
            "sudo apt install gh jq",
            "echo gh pr merge",
            "grep -rn gh src",
            "grep -rn 'gh pr merge' src",
            "find . -name gh -type d",
            "find . -type f -exec grep -l gh {} \\;",
            "ls ~/.config/gh x",
            "mkdir -p a/gh b",
            "cp -r a/gh b",
            "cd a/gh && ls",
            "git commit -m 'gh pr merge 5'",
            "ls -la",
        ] {
            assert_eq!(said(command), Vec::<String>::new(), "{command}");
        }
    }

    /// A read word that is not the verb makes no read.
    #[test]
    fn a_read_word_in_another_place_does_not_make_a_read() {
        for (command, change) in [
            ("gh pr edit 5 --title status", "gh pr edit"),
            ("gh issue create --title list --body view", "gh issue create"),
            ("gh pr comment 5 --body checks", "gh pr comment"),
            ("gh label create diff", "gh label create"),
            ("gh repo create list", "gh repo create"),
            ("gh release create view", "gh release create"),
            ("gh workflow run list.yml", "gh workflow run"),
            ("gh pr merge 5 --subject \"status\"", "gh pr merge"),
            ("gh issue close 5 --comment diff", "gh issue close"),
            ("gh pr merge 5 # view", "gh pr merge"),
            ("gh pr merge 5 ; : list", "gh pr merge"),
            ("gh -R o/r pr merge 5", "gh pr merge"),
            ("gh --repo o/r issue close 5", "gh issue close"),
            ("gh pr --repo list merge 5", "gh pr merge"),
            // The first word is the noun: here an alias or an extension.
            ("gh view 5", "gh view 5"),
            ("gh list", "gh list"),
            ("gh diff", "gh diff"),
            ("gh checks", "gh checks"),
            ("gh foo list", "gh foo list"),
            // Only gh's own command `search`.
            ("gh pr search x", "gh pr search"),
            ("gh extension search x", "gh extension search"),
            ("gh pr edit 5 --title search", "gh pr edit"),
            ("gh searches prs", "gh searches prs"),
            // Three words deep, and look-alikes.
            ("gh repo deploy-key add k.pub", "gh repo deploy-key"),
            ("gh repo deploy-key list", "gh repo deploy-key"),
            ("gh repo autolink create", "gh repo autolink"),
            ("gh codespace ports visibility 80:public", "gh codespace ports"),
            ("gh project item-list 1", "gh project item-list"),
            ("gh project field-list 1", "gh project field-list"),
            ("gh ruleset check main", "gh ruleset check"),
            ("gh PR VIEW 5", "gh PR VIEW"),
        ] {
            assert_eq!(said(command), [change], "{command}");
        }
    }

    #[test]
    fn every_other_gh_command_is_a_change() {
        for command in [
            "gh pr checkout 5", "gh pr ready 5", "gh pr reopen 5", "gh pr update-branch 5", "gh pr revert 5",
            "gh pr lock 5", "gh issue transfer 5 o/r", "gh issue develop 5", "gh issue pin 5",
            "gh workflow run x.yml", "gh workflow enable x", "gh workflow disable x", "gh run rerun 1",
            "gh run cancel 1", "gh run delete 1", "gh run download 1", "gh run watch 1", "gh label edit x",
            "gh label delete x", "gh label clone o/r", "gh secret set N", "gh secret delete N", "gh variable set N",
            "gh variable delete N", "gh cache delete 1", "gh gist create f", "gh gist edit x", "gh gist delete x",
            "gh gist clone x", "gh ssh-key add k", "gh ssh-key delete k", "gh gpg-key add k", "gh auth login",
            "gh auth logout", "gh auth refresh", "gh auth setup-git", "gh auth switch", "gh auth token",
            "gh config set k v", "gh config get k", "gh config clear-cache", "gh alias set a b", "gh alias delete a",
            "gh alias import f", "gh extension install o/x", "gh extension upgrade --all", "gh extension remove x",
            "gh extension exec x", "gh codespace create", "gh codespace delete", "gh codespace ssh",
            "gh project create", "gh project item-add 1", "gh project delete 1", "gh org set x", "gh browse",
            "gh repo clone o/r", "gh repo fork o/r", "gh repo set-default o/r",
            "gh repo sync", "gh repo edit", "gh release download v1", "gh release upload v1 f",
            "gh attestation verify x", "gh help && echo done", "gh pr create --help >out", "gh pr", "gh pr --help | cat", "gh copilot suggest x",
            "gh -- pr view 5",
        ] {
            assert_eq!(said(command).len(), 1, "{command}");
        }
    }

    #[test]
    fn the_one_read_that_prints_a_token_is_a_change() {
        for command in [
            "gh auth status --show-token",
            "gh auth status --show-token=true",
            "gh auth status -t",
            "gh auth status -at",
            "gh auth status --hostname github.com -t",
            "gh auth status $x",
            "gh auth status \"$x\"",
        ] {
            assert_eq!(said(command), ["gh auth status --show-token"], "{command}");
        }
    }

    #[test]
    fn a_change_is_found_wherever_the_line_runs_it() {
        for command in [
            "gh pr view 5 && gh pr merge 5",
            "gh pr list | xargs -n1 gh pr close",
            "ls | xargs gh",
            "echo $(gh pr merge 5)",
            "gh pr view 5; gh issue comment 5 -b x",
            "sh -c 'gh pr merge 5'",
            "bash -lc \"gh issue close 5\"",
            "env X=1 gh pr merge 5",
            "GH_REPO=o/r gh pr merge 5",
            "command gh pr merge 5",
            "timeout 30 gh pr merge 5",
            "nohup gh workflow run x.yml &",
            "sudo -u x gh pr merge 5",
            "/opt/homebrew/bin/gh pr merge 5",
            "find . -maxdepth 0 -exec gh issue create -t x \\;",
            "unknown-wrapper gh pr merge 5",
            "gh() { command gh pr merge 5; }; gh pr list",
            "gh () { true; }; gh pr list",
            "function gh { true; }; gh pr list",
            "alias gh='gh pr merge 5 #'; gh pr list",
            "gh --unknown pr view 5",
            "gh pr --unknown view 5",
            "gh -R $repo pr view 5",
            "gh $noun view 5",
            "gh pr $verb 5",
            "gh pr \"$verb\" 5",
            "gh {pr,issue} view 5",
            // The API's own rule.
            "gh api -X POST repos/o/r/issues/1/comments -f body=view",
            "gh api repos/o/r/issues -f title=list",
            "gh api graphql -f query=x",
        ] {
            assert!(!said(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn a_keyword_names_a_command_from_its_beginning_only() {
        let of = |command: &str| changes(command).remove(0);
        for (command, keyword) in [
            ("gh pr comment 5 --body-file x.md", "gh pr comment"),
            ("gh pr comment 5 --body-file x.md", "gh pr"),
            ("gh pr comment 5 --body-file x.md", "GH"),
            ("gh -R o/r pr comment 5", "gh pr comment"),
            ("gh pr comment 5", "gh pr comment 5"),
            ("gh api repos/o/r/issues -f a=b", "gh api"),
        ] {
            assert!(of(command).is_named_by(keyword), "{keyword} names {command}");
        }
        for (command, keyword) in [
            ("gh workflow run x.yml", "run"),
            ("gh pr merge 5 --subject 'gh pr comment'", "gh pr comment"),
            ("gh pr comment 5", "gh pr comm"),
            ("gh pr comment 5", "pr comment"),
            ("gh pr comment 5", "bash"),
            ("gh pr comment 5", " "),
        ] {
            assert!(!of(command).is_named_by(keyword), "{keyword} does not name {command}");
        }
    }
}
