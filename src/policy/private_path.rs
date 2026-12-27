//! A check on a Bash command's text, in front of Claude Code's own (#217,
//! the stopgap before the OS sandbox; option B of the C2b plan's §0, the
//! user's pick).
//!
//! Claude Code refuses a command that names a file its `Read(…)` deny rules
//! cover ([`super::boundary::read_deny_rules`]) only when it can analyse the
//! command. Measured on Claude Code 2.1.347 in bypass mode: a command that
//! anywhere holds a special parameter (`$?`), `${…}`, `$(…)` or a backtick,
//! `bash -c` or `eval`, a brace group or a loop is run as written, so
//! `cat .env; echo rc=$?` prints the file. This check refuses a command that
//! names a private path AND holds a shape outside a conservative analysable
//! grammar ([`unanalysable_shape`]); a plainly written command is left to
//! Claude Code's own check, except a measured reading command that check
//! lets through ([`READERS`]: `grep`, `egrep`, `fgrep`, `rg`, `dd if=`,
//! `tar`, `source`/`.`, the target of `ln -s`, `xxd`, `less`), refused with a
//! private path in any shape. So is a `git` command that names one after a
//! revision ([`object_path`]: `git show HEAD:.env`).
//!
//! What it is not: a file-access boundary. It reads words, so it misses a name
//! built at run time, a glob, a folder walk (`grep -r`, `rg -g .env`), an
//! interpreter that opens a path from its own text, and a reader not on the
//! list. Of what git holds it sees the name after `<revision>:` alone: a
//! committed private file still comes out of `git show HEAD`, `git log -p`, `git
//! grep` or an object's id. Only the OS sandbox stops a file's own reading, and
//! nothing here stops the reading of a repository's history.

use std::path::{Component, Path, PathBuf};

use super::boundary::{key_file_places, PRIVATE_ANYWHERE, PRIVATE_IN_DATA, PRIVATE_IN_HOME, PRIVATE_KEY_FILES};

/// Shell words that start a compound command: a loop, a conditional, a case
/// or a function.
const KEYWORDS: &[&str] = &["for", "while", "until", "do", "done", "if", "then", "elif", "else", "fi", "case", "esac", "select", "function"];

/// Command words that run another command, so the command Claude Code would
/// have to analyse is one of their arguments.
const RUNNERS: &[&str] = &["eval", "exec", "xargs", "env", "sudo", "nohup", "time", "command", "builtin", "nice", "timeout", "watch"];

/// Shells: with a `-c`-bearing flag they run their argument as a script.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// Interpreters: with `-c`/`-e` they run their argument as code.
const INTERPRETERS: &[&str] = &["python", "python3", "node", "ruby", "perl"];

/// Words that make `find` run a command.
const FIND_RUNNERS: &[&str] = &["-exec", "-execdir", "-ok", "-okdir"];

/// A command read the way the check needs it: its words with quotes removed
/// (redirection targets included), and the first shape found that Claude Code
/// may not analyse.
#[derive(Debug, Default)]
struct Reading {
    words: Vec<String>,
    /// Each simple command, for judging the reading commands.
    commands: Vec<SimpleCommand>,
    shape: Option<&'static str>,
}

/// One simple command as written: its command word (path stripped), its
/// arguments, and the files its input redirections read (`< f`). An output
/// redirection's target is in neither.
#[derive(Debug, Default, PartialEq)]
struct SimpleCommand {
    name: String,
    args: Vec<String>,
    inputs: Vec<String>,
}

impl Reading {
    fn mark(&mut self, shape: &'static str) {
        self.shape.get_or_insert(shape);
    }
}

/// Where the reader stands inside one simple command.
#[derive(Default)]
struct Simple {
    /// Whether the next word stands where a command name stands.
    at_command: bool,
    /// The simple command's first word, for `bash -c` and the like.
    command_word: Option<String>,
    /// The next word is a redirection's target: `Some(true)` for a file read
    /// in (`<`), `Some(false)` for any other (`>`, `2>&`, a here-document's
    /// delimiter).
    redirect: Option<bool>,
    /// Files read in before the command word was written (`< f grep x`).
    pending: Vec<String>,
}

impl Simple {
    fn new_command(&mut self) {
        *self = Simple { at_command: true, ..Simple::default() };
    }
}

/// Split `command` into words and find its first unanalysable shape.
fn read_command(command: &str) -> Reading {
    let mut r = Reading::default();
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    // Whether any of the word being read was written (so `''` is a word).
    let mut started = false;
    let mut s = Simple { at_command: true, ..Simple::default() };

    // Close the current word: record it and judge it by where it stands.
    let finish = |r: &mut Reading, word: &mut String, started: &mut bool, s: &mut Simple| {
        if !*started {
            return;
        }
        let w = std::mem::take(word);
        *started = false;
        if let Some(input) = s.redirect.take() {
            if input {
                match r.commands.last_mut().filter(|_| s.command_word.is_some()) {
                    Some(command) => command.inputs.push(w.clone()),
                    None => s.pending.push(w.clone()),
                }
            }
            r.words.push(w);
            return;
        }
        if FIND_RUNNERS.contains(&w.as_str()) {
            r.mark("`-exec`");
        }
        if s.at_command {
            let is_assignment = w.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit())
            });
            if !is_assignment {
                if KEYWORDS.contains(&w.as_str()) {
                    r.mark("a loop or a conditional");
                } else if RUNNERS.contains(&w.as_str()) || matches!(w.rsplit('/').next(), Some("env" | "parallel" | "xargs")) {
                    r.mark("a command that runs another command (`eval`, `xargs`, `env`, …)");
                }
                let cmd = w.rsplit('/').next().unwrap_or(&w).to_string();
                r.commands.push(SimpleCommand { name: cmd.clone(), args: Vec::new(), inputs: std::mem::take(&mut s.pending) });
                s.command_word = Some(cmd);
                s.at_command = false;
            }
        } else if let Some(cmd) = s.command_word.as_deref() {
            if let Some(command) = r.commands.last_mut() {
                command.args.push(w.clone());
            }
            let flag = w.starts_with('-') && !w.starts_with("--");
            if SHELLS.contains(&cmd) && flag && w.contains('c') {
                r.mark("a nested shell (`bash -c`)");
            }
            if INTERPRETERS.iter().any(|p| cmd == *p || cmd.starts_with(&format!("{p}3."))) && (matches!(w.as_str(), "-c" | "-e" | "-E" | "-p" | "--eval" | "--print")) {
                r.mark("an interpreter's inline code (`python3 -c`)");
            }
        }
        r.words.push(w);
    };

    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                if let Some(&next) = chars.get(i + 1) {
                    if next != '\n' {
                        word.push(next);
                        started = true;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '\'' => {
                started = true;
                match chars[i + 1..].iter().position(|&ch| ch == '\'') {
                    Some(end) => {
                        word.extend(&chars[i + 1..i + 1 + end]);
                        i += end + 2;
                    }
                    None => {
                        r.mark("an unclosed quote");
                        word.extend(&chars[i + 1..]);
                        i = chars.len();
                    }
                }
            }
            '"' => {
                started = true;
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        '\\' if matches!(chars.get(i + 1), Some('$' | '`' | '"' | '\\' | '\n')) => {
                            if chars[i + 1] != '\n' {
                                word.push(chars[i + 1]);
                            }
                            i += 2;
                        }
                        '`' => {
                            r.mark("a backtick");
                            i += 1;
                        }
                        '$' => i = read_dollar(&chars, i, &mut word, &mut r, true),
                        ch => {
                            word.push(ch);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    r.mark("an unclosed quote");
                }
            }
            '$' => {
                started = true;
                i = read_dollar(&chars, i, &mut word, &mut r, false);
            }
            '`' => {
                r.mark("a backtick");
                started = true;
                i += 1;
            }
            '{' | '}' => {
                r.mark("a brace group or brace expansion");
                word.push(c);
                started = true;
                i += 1;
            }
            '#' if !started => {
                // A comment, to the end of its line.
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ' ' | '\t' => {
                finish(&mut r, &mut word, &mut started, &mut s);
                i += 1;
            }
            ';' | '\n' => {
                finish(&mut r, &mut word, &mut started, &mut s);
                s.new_command();
                i += 1;
            }
            '&' => {
                finish(&mut r, &mut word, &mut started, &mut s);
                match chars.get(i + 1) {
                    Some('&') => {
                        s.new_command();
                        i += 2;
                    }
                    Some('>') => {
                        s.redirect = Some(false);
                        i += 2;
                        while matches!(chars.get(i), Some('>' | '|')) {
                            i += 1;
                        }
                    }
                    _ => {
                        r.mark("a command run in the background (`&`)");
                        s.new_command();
                        i += 1;
                    }
                }
            }
            '|' => {
                finish(&mut r, &mut word, &mut started, &mut s);
                s.new_command();
                i += if matches!(chars.get(i + 1), Some('|' | '&')) { 2 } else { 1 };
            }
            '<' | '>' => {
                if chars.get(i + 1) == Some(&'(') {
                    r.mark("a process substitution (`<(…)`)");
                } else if c == '<' && chars.get(i + 1) == Some(&'<') {
                    r.mark("a here-document or here-string (`<<`)");
                }
                // A digit before the operator (`2>`) is its descriptor, not a word.
                if started && word.chars().all(|ch| ch.is_ascii_digit()) {
                    word.clear();
                    started = false;
                } else {
                    finish(&mut r, &mut word, &mut started, &mut s);
                }
                // A plain `<` or `<>` reads its target in; `>`, `>>`, `<<`,
                // `<<<` and `<&` do not name a file read by the command.
                let start = i;
                i += 1;
                while matches!(chars.get(i), Some('<' | '>' | '&' | '|' | '(')) {
                    i += 1;
                }
                s.redirect = match &chars[start..i] {
                    ['<'] | ['<', '>'] => Some(true),
                    op if op.last() == Some(&'(') => None,
                    _ => Some(false),
                };
            }
            '(' => {
                if started && chars.get(i + 1) == Some(&')') {
                    r.mark("a function definition");
                }
                finish(&mut r, &mut word, &mut started, &mut s);
                s.new_command();
                i += 1;
            }
            ')' => {
                finish(&mut r, &mut word, &mut started, &mut s);
                i += 1;
            }
            ch => {
                word.push(ch);
                started = true;
                i += 1;
            }
        }
    }
    finish(&mut r, &mut word, &mut started, &mut s);
    r
}

/// Read a `$` at `chars[i]`: a plain `$NAME` stays in the word as written
/// (Claude Code analyses it); anything else is an unanalysable shape. Returns
/// the index after what was read.
fn read_dollar(chars: &[char], i: usize, word: &mut String, r: &mut Reading, in_double: bool) -> usize {
    match chars.get(i + 1) {
        Some(&n) if n.is_ascii_alphabetic() || n == '_' => {
            let mut j = i + 1;
            word.push('$');
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                word.push(chars[j]);
                j += 1;
            }
            j
        }
        Some('{') => {
            r.mark("a braced expansion (`${…}`)");
            word.push('$');
            i + 1
        }
        Some('(') => {
            r.mark("a command substitution (`$(…)`)");
            word.push('$');
            i + 1
        }
        Some('\'') if !in_double => {
            r.mark("an ANSI-C quote (`$'…'`)");
            i + 1
        }
        Some(&n) if n.is_ascii_digit() || matches!(n, '?' | '$' | '!' | '#' | '@' | '*' | '-') => {
            r.mark("a special parameter (`$?`, `$$`, `$1`, …)");
            word.push('$');
            word.push(n);
            i + 2
        }
        _ => {
            word.push('$');
            i + 1
        }
    }
}

/// The first shape in `command` that Claude Code's own check may not analyse,
/// in words for the refusal; `None` for a command inside the analysable
/// grammar (plain words, quotes, plain `$NAME`, `~`, globs, `|`, `;`, `&&`,
/// `||`, redirections, `( … )`, newlines).
pub fn unanalysable_shape(command: &str) -> Option<&'static str> {
    read_command(command).shape
}

/// `*` matches any run of characters within one path segment.
fn segment_match(text: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        None => text == pattern,
        Some((pre, rest)) => {
            if !text.starts_with(pre) {
                return false;
            }
            let tail = &text[pre.len()..];
            (0..=tail.len()).filter(|&k| tail.is_char_boundary(k)).any(|k| segment_match(&tail[k..], rest))
        }
    }
}

/// Whether the relative path `rel` (segments joined by `/`) matches a list
/// pattern: `X/**` is the folder X and all below it; `*` stays in a segment.
fn rel_matches(rel: &str, pattern: &str) -> bool {
    if let Some(folder) = pattern.strip_suffix("/**") {
        return rel_matches(rel, folder) || rel.split_once('/').is_some_and(|_| {
            let segs: Vec<&str> = rel.split('/').collect();
            let pats: Vec<&str> = folder.split('/').collect();
            segs.len() > pats.len() && segs.iter().zip(&pats).all(|(s, p)| segment_match(s, p))
        });
    }
    let segs: Vec<&str> = rel.split('/').collect();
    let pats: Vec<&str> = pattern.split('/').collect();
    segs.len() == pats.len() && segs.iter().zip(&pats).all(|(s, p)| segment_match(s, p))
}

/// `path` with `.` and `..` resolved by text alone.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn relative_slash(path: &Path, base: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The private name a word stands for, if it does: a private file by its
/// name anywhere, a key file by its extension under the places a user's keys
/// live (#236; `root` is the folder the participant was started in, `cwd`
/// the command's current folder, which only places a relative word), a
/// credential place in the home folder, or a private place in bot-hq's data
/// folder.
fn private_name(word: &str, cwd: Option<&Path>, home: Option<&Path>, data_dir: Option<&Path>, root: Option<&Path>) -> Option<String> {
    let word = word.trim_end_matches('/');
    if word.is_empty() {
        return None;
    }
    let base = word.rsplit('/').next().unwrap_or(word);
    if PRIVATE_ANYWHERE.iter().any(|p| segment_match(base, p)) {
        return Some(base.to_string());
    }
    let path = if let Some(rest) = word.strip_prefix("~/").or_else(|| word.strip_prefix("$HOME/")) {
        home.map(|h| h.join(rest))
    } else if word == "~" || word == "$HOME" {
        home.map(Path::to_path_buf)
    } else if Path::new(word).is_absolute() {
        Some(PathBuf::from(word))
    } else {
        cwd.map(|c| c.join(word))
    }
    .map(|p| normalize(&p));
    if PRIVATE_KEY_FILES.iter().any(|p| segment_match(base, p)) {
        // A key file is private under its places, by path components; one
        // whose place cannot be told is taken as private.
        let places = key_file_places(home, data_dir, root);
        if path.as_deref().is_none_or(|p| places.iter().any(|place| p.starts_with(normalize(place)))) {
            return Some(base.to_string());
        }
    }
    let path = path?;
    if let Some(rel) = home.and_then(|h| relative_slash(&path, &normalize(h))) {
        if PRIVATE_IN_HOME.iter().any(|p| rel_matches(&rel, p)) {
            return Some(format!("~/{rel}"));
        }
    }
    if let Some(rel) = data_dir.and_then(|d| relative_slash(&path, &normalize(&d.join(".local")))) {
        if PRIVATE_IN_DATA.iter().any(|p| rel_matches(&rel, p)) {
            return Some(format!("bot-hq's .local/{rel}"));
        }
    }
    None
}

/// Whether a file's name alone marks it as private, wherever the file is: an
/// environment file or a key file. For a name whose folder is not on this
/// machine.
pub(crate) fn is_private_name(name: &str) -> bool {
    private_name(name, None, None, None, None).is_some()
}

/// Reading commands that Claude Code's own file rules let through with a
/// private file as their argument, in any shape (the user's pick of
/// 2026-12-16; measured that day on Claude Code 2.1.347 in bypass mode, and
/// to be measured again when that version changes): `grep`, `egrep`, `fgrep`
/// and `rg` (not their pattern), `tar`, `source` and `.`, `xxd` and `less`.
/// `dd`'s `if=` and the target of `ln -s` are read by [`files_read`] too.
/// Measured and left to Claude Code, which refuses them itself: `cut`, `nl`,
/// `od`, `strings`, `diff`, `cmp`.
const READERS: &[&str] = &["grep", "egrep", "fgrep", "rg", "tar", "source", ".", "xxd", "less"];

/// How a search command takes its pattern and its options' values.
struct SearchSyntax {
    /// Short options that take a value (in the word, or as the next word).
    short_with_value: &'static str,
    /// Long options that take a value (`--name=v`, or `--name v`).
    long_with_value: &'static [&'static str],
    /// Long flags under which no pattern is taken (`rg --files`).
    no_pattern: &'static [&'static str],
}

/// `grep`, `egrep` and `fgrep` (GNU and BSD).
const GREP: SearchSyntax = SearchSyntax {
    short_with_value: "ABCDdefm",
    long_with_value: &[
        "regexp", "file", "after-context", "before-context", "context", "max-count", "devices", "directories", "include", "exclude", "exclude-dir", "label", "binary-files",
    ],
    no_pattern: &[],
};

/// ripgrep 14.
const RG: SearchSyntax = SearchSyntax {
    short_with_value: "ABCdEefgjMmrTt",
    long_with_value: &[
        "regexp", "file", "after-context", "before-context", "context", "max-count", "max-depth", "glob", "iglob", "type", "type-not", "type-add", "type-clear", "replace",
        "encoding", "engine", "threads", "max-columns", "max-filesize", "pre", "pre-glob", "ignore-file", "sort", "sortr", "color", "colors", "context-separator",
        "path-separator", "field-context-separator", "field-match-separator", "dfa-size-limit", "regex-size-limit", "hostname-bin", "hyperlink-format", "generate",
    ],
    no_pattern: &["files", "type-list"],
};

/// The files one simple command reads, when it is a reading command of
/// [`READERS`], `dd` or `ln -s`: those of its arguments, and its input
/// redirections; none for any other command.
fn files_read(command: &SimpleCommand) -> Vec<String> {
    let args = &command.args;
    let mut files: Vec<&str> = match command.name.as_str() {
        "grep" | "egrep" | "fgrep" => search_files(args, &GREP),
        "rg" => search_files(args, &RG),
        "dd" => args.iter().filter_map(|a| a.strip_prefix("if=")).collect(),
        "ln" => return ln_targets(args),
        name if READERS.contains(&name) => args.iter().map(String::as_str).collect(),
        _ => return Vec::new(),
    };
    files.extend(command.inputs.iter().map(String::as_str));
    files.into_iter().map(str::to_string).collect()
}

/// A search command's file arguments: every argument but its pattern (the
/// first operand, unless `-e`/`--regexp` or `-f`/`--file` gives the pattern,
/// or a flag such as `rg --files` takes none) and the values of the options
/// that take one; `-f`'s file is read, so it counts.
fn search_files<'a>(args: &'a [String], syntax: &SearchSyntax) -> Vec<&'a str> {
    let mut files = Vec::new();
    let mut operands = Vec::new();
    let mut pattern_given = false;
    let mut options_done = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if options_done || a == "-" || !a.starts_with('-') {
            operands.push(a);
        } else if a == "--" {
            options_done = true;
        } else if let Some(long) = a.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            pattern_given |= syntax.no_pattern.contains(&name);
            if !syntax.long_with_value.contains(&name) {
                continue;
            }
            let value = value.or_else(|| {
                i += 1;
                args.get(i - 1).map(String::as_str)
            });
            pattern_given |= matches!(name, "regexp" | "file");
            if let (Some(v), "file") = (value, name) {
                files.push(v);
            }
        } else {
            let cluster = &a[1..];
            if let Some(at) = cluster.find(|c| syntax.short_with_value.contains(c)) {
                let option = cluster.as_bytes()[at] as char;
                let rest = &cluster[at + 1..];
                let value = if rest.is_empty() {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                } else {
                    Some(rest)
                };
                pattern_given |= matches!(option, 'e' | 'f');
                if let (Some(v), 'f') = (value, option) {
                    files.push(v);
                }
            }
        }
    }
    files.extend(operands.into_iter().skip(usize::from(!pattern_given)));
    files
}

/// The targets of `ln -s` (the files the link would point at), each as the
/// link would resolve it: every operand with `-t`, the only one, or all but
/// the last (the link or its folder). None for a hard link (`ln` without
/// `-s`): it was not measured and is not on the user's list, though a second
/// name for a file's content is read under that name.
///
/// A relative target is stored as written and resolved from the folder the
/// link is in, not from the command's working folder (`ln -s ../.ssh/config
/// sub/x` points at `.ssh/config` beside the working folder). Whether the last
/// operand is a folder is not known from the text, so a relative target is
/// returned as written (for the working folder, and for `--relative`, which
/// reads it from there), joined to the `-t` folder, and joined to the last
/// operand both as a folder and as a link name's parent.
fn ln_targets(args: &[String]) -> Vec<String> {
    let mut symbolic = false;
    let mut folders: Vec<&str> = Vec::new();
    let mut options_done = false;
    let mut operands = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if options_done || a == "-" || !a.starts_with('-') {
            operands.push(a);
        } else if a == "--" {
            options_done = true;
        } else if let Some(long) = a.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            symbolic |= name == "symbolic";
            if matches!(name, "target-directory" | "suffix") {
                let value = value.or_else(|| {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                });
                if let (Some(v), "target-directory") = (value, name) {
                    folders.push(v);
                }
            }
        } else {
            let cluster = &a[1..];
            let valued = cluster.find(['S', 't']);
            symbolic |= cluster[..valued.unwrap_or(cluster.len())].contains('s');
            if let Some(at) = valued {
                let rest = &cluster[at + 1..];
                let value = if rest.is_empty() {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                } else {
                    Some(rest)
                };
                if let (Some(v), b't') = (value, cluster.as_bytes()[at]) {
                    folders.push(v);
                }
            }
        }
    }
    if !symbolic {
        return Vec::new();
    }
    let targets = match (folders.is_empty(), operands.len()) {
        (false, _) | (true, 0 | 1) => &operands[..],
        (true, n) => {
            let link = operands[n - 1];
            folders.push(link);
            if let Some((parent, _)) = link.trim_end_matches('/').rsplit_once('/') {
                folders.push(if parent.is_empty() { "/" } else { parent });
            }
            &operands[..n - 1]
        }
    };
    let relative = |t: &str| !(t.starts_with('/') || t.starts_with('~') || t.starts_with("$HOME"));
    let mut resolved = Vec::new();
    for target in targets {
        resolved.push(target.to_string());
        if relative(target) {
            resolved.extend(folders.iter().map(|folder| format!("{}/{target}", folder.trim_end_matches('/'))));
        }
    }
    resolved
}

/// git's global options that take the next word as their value.
const GIT_VALUE_OPTIONS: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env", "--exec-path"];

/// git's global options that take no value.
const GIT_FLAGS: &[&str] = &[
    "--bare", "--no-pager", "-p", "--paginate", "-P", "--no-replace-objects", "--literal-pathspecs",
    "--glob-pathspecs", "--noglob-pathspecs", "--icase-pathspecs", "--no-optional-locks", "--no-advice",
];

/// `git config`'s options that take the next word as their value. `-f`'s
/// and `--blob`'s value is a file or a blob, so it is never set aside.
const CONFIG_VALUE_OPTIONS: &[&str] = &["-f", "--file", "--blob", "--type", "--default", "--comment", "--value"];

/// `git config`'s options that take no value.
const CONFIG_FLAGS: &[&str] = &[
    "--global", "--system", "--local", "--worktree", "--get", "--get-all", "--get-regexp", "--replace-all",
    "--add", "--unset", "--unset-all", "--bool", "--int", "--bool-or-int", "--path", "--expiry-date", "-z",
    "--null", "--name-only", "--show-origin", "--show-scope", "--includes", "--no-includes", "--fixed-value", "--all",
];

/// Whether `word` has the shape of a git configuration key:
/// `section[.subsection].name` in letters, digits and `-`, with no `/`.
fn is_config_key(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    let plain = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    parts.len() >= 2
        && !word.contains('/')
        && plain(parts[0])
        && parts.last().is_some_and(|n| plain(n) && n.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// The key a `git config` command is given. It names a setting, not a file:
/// a key such as `measure.key` matches the key-file pattern `*.key` only by
/// its spelling (the December 19 measurement). `None` for any other command
/// and for a form not read here (an unknown option, a subcommand without a
/// key, a word not shaped as a key): such a word stays checked. The values,
/// `-f`'s file and `--blob`'s blob stay checked.
fn git_config_key(command: &SimpleCommand) -> Option<&str> {
    if command.name != "git" {
        return None;
    }
    let mut args = command.args.iter().map(String::as_str);
    loop {
        let a = args.next()?;
        if GIT_VALUE_OPTIONS.contains(&a) {
            args.next()?;
        } else if a == "config" {
            break;
        } else if !(GIT_FLAGS.contains(&a) || (a.starts_with("--") && a.contains('='))) {
            return None;
        }
    }
    let mut subcommand_seen = false;
    loop {
        let a = args.next()?;
        if CONFIG_VALUE_OPTIONS.contains(&a) {
            args.next()?;
        } else if CONFIG_FLAGS.contains(&a) || (a.starts_with("--") && a.contains('=')) {
            continue;
        } else if a.starts_with('-') {
            return None;
        } else if !subcommand_seen && matches!(a, "get" | "set" | "unset") {
            subcommand_seen = true;
        } else {
            return is_config_key(a).then_some(a);
        }
    }
}

/// The path in a word of git's form `<revision>:<path>`, when it names a private
/// file: `HEAD:.env`, `HEAD^{tree}:a/.env`, and the index's `:.env` and
/// `:0:.env`. Every colon is tried, since a revision can hold one
/// (`HEAD^{/fix: x}:.env`). Not taken for one: prose, which has a space before
/// its colon (outside braces) or after it, a URL, and what git reads otherwise when the word
/// begins with the colon (`:!a`, `:^a`, `:(top)a`, `:/a`).
fn object_path(word: &str, private: impl Fn(&str) -> Option<String>) -> Option<String> {
    word.match_indices(':').find_map(|(at, _)| {
        let (before, path) = (&word[..at], &word[at + 1..]);
        let mut braces = 0u32;
        let spaced = before.chars().any(|c| {
            match c {
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                _ => {}
            }
            braces == 0 && c.is_whitespace()
        });
        let prose = spaced || path.starts_with(char::is_whitespace);
        let other = path.starts_with("//") || before.is_empty() && path.starts_with(['!', '^', '(', '/']);
        if prose || other { None } else { private(path) }
    })
}

/// The end of the second refusal for a participant that can write files.
const NAME_IN_WRITTEN_TEXT: &str = " If the private name only stands in text that the command writes into a file, write that file \
                                    with your edit tool instead.";

const ASK_TAIL: &str ="If the task needs the file's contents, ask the user. (This is a check on the command's text, not a file-access boundary.)";

/// The refusal for a Bash `command`, or `None` when it passes. Refused when a
/// reading command of [`READERS`] (or `dd if=`, or `ln -s`) is given a
/// private path, in any shape; when a `git` command names one after a revision
/// ([`object_path`]), in any shape; or when the command holds a shape Claude
/// Code's own check may not analyse AND one of its words (the part after an
/// `=` in one, a word inside one read as a command: a `bash -c` script, an
/// interpreter's code, or beside a word `git` the path after a revision) names a
/// private path. `cwd` is the command's working
/// folder, from the hook's input; `root` the folder the participant was
/// started in (Claude Code's `CLAUDE_PROJECT_DIR`), a place key files are
/// private under. `edits`: the participant has an edit tool, so a private name
/// that only stands in text it writes has another way, and the second refusal
/// names it.
pub fn private_path_refusal(command: &str, cwd: Option<&Path>, home: Option<&Path>, data_dir: Option<&Path>, root: Option<&Path>, edits: bool) -> Option<String> {
    let name_in = |w: &str| w.split_once('=').and_then(|(_, v)| private_name(v, cwd, home, data_dir, root)).or_else(|| private_name(w, cwd, home, data_dir, root));
    let reading = read_command(command);
    for command in &reading.commands {
        if let Some(name) = files_read(command).iter().find_map(|file| name_in(file)) {
            let cmd = &command.name;
            return Some(format!(
                "This command gives a private file (`{name}`) to `{cmd}`, a reading command that Claude \
                 Code's own file rules let through, so bot-hq refuses it in any form. {ASK_TAIL}"
            ));
        }
    }
    let object_in = |w: &str| object_path(w, |path| private_name(path, cwd, home, data_dir, root));
    for command in reading.commands.iter().filter(|c| c.name == "git") {
        if let Some(name) = command.args.iter().find_map(|w| object_in(w)) {
            return Some(format!(
                "This command names a private file (`{name}`) after a revision, git's form `<revision>:<path>`, so \
                 bot-hq refuses it however it is written. {ASK_TAIL}"
            ));
        }
    }
    let shape = reading.shape?;
    // Each word, and the words inside it read as a command once more: the
    // script of `bash -c '…'` or `eval "…"`, the code of `python3 -c '…'`.
    let mut words = reading.words.clone();
    // A `git config` key is a setting's name, not a file: one occurrence of
    // the word is set aside per command that gives it as its key, so the
    // same word given elsewhere in the command is still read.
    for key in reading.commands.iter().filter_map(git_config_key) {
        if let Some(at) = words.iter().position(|w| w == key) {
            words.remove(at);
        }
    }
    words.extend(reading.words.iter().filter(|w| w.contains(|c: char| c.is_whitespace() || "();\"'|&<>".contains(c))).flat_map(|w| read_command(w).words));
    let runs_git = words.iter().any(|w| w.rsplit('/').next() == Some("git"));
    let name = words.iter().find_map(|w| name_in(w).or_else(|| runs_git.then(|| object_in(w)).flatten()))?;
    let other_way = if edits { NAME_IN_WRITTEN_TEXT } else { "" };
    Some(format!(
        "This command names a private file (`{name}`) in a form bot-hq cannot check: it holds {shape}, \
         which Claude Code's own file rules do not analyse. A plainly written command naming the file \
         is checked in the normal way. {ASK_TAIL}{other_way}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(command: &str) -> Option<String> {
        private_path_refusal(command, Some(Path::new("/work/repo")), Some(Path::new("/home/u")), Some(Path::new("/home/u/.bot-hq")), Some(Path::new("/work/repo")), false)
    }

    /// The way out for text that only mentions a private name is told to a
    /// participant with an edit tool, and only where the check could not tell
    /// what the name is for. A command that reads the file gets none.
    #[test]
    fn a_name_in_written_text_has_another_way_for_who_can_write_files() {
        let refusal = |command: &str, edits: bool| private_path_refusal(command, None, Some(Path::new("/home/u")), None, None, edits).unwrap();
        let unread = "cat > notes.md <<'E'\nkeep .env out\nE";
        assert_eq!(refusal(unread, true), format!("{}{NAME_IN_WRITTEN_TEXT}", refusal(unread, false)));
        assert!(refusal(unread, true).contains("in a form bot-hq cannot check"));
        for edits in [true, false] {
            assert!(!refusal("grep = .env", edits).contains("edit tool"));
        }
    }

    /// #236: a key file is private under the home folder, the data folder,
    /// the folder the participant was started in and the temporary folder —
    /// by path components, a relative word placed from the current folder —
    /// and a public certificate bundle elsewhere is not; `id_rsa` and `.env`
    /// stay private anywhere.
    #[test]
    fn a_key_file_is_private_under_its_places_and_a_public_bundle_is_not() {
        // Started in a checkout outside home, data and temp; the shell has
        // since moved to /etc.
        let check = |command: &str, cwd: &str| {
            private_path_refusal(command, Some(Path::new(cwd)), Some(Path::new("/home/u")), Some(Path::new("/srv/bot-hq")), Some(Path::new("/work/repo")), false)
        };
        for (command, cwd) in [
            ("grep x /etc/ssl/cert.pem", "/work/repo"),
            ("grep x /private/etc/ssl/cert.pem", "/work/repo"),
            ("grep x /etc/pki/tls/cert.pem", "/work/repo"),
            ("grep x /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem", "/work/repo"),
            ("grep x /usr/lib/ssl/cert.pem", "/work/repo"),
            ("grep x cert.pem", "/etc/ssl"),
            ("grep x ../ssl/cert.pem", "/etc/pki"),
            ("curl --cacert /etc/ssl/cert.pem https://x.example; echo $?", "/work/repo"),
            ("grep x /work/repository/a.pem", "/work/repo"),
            ("grep x /home/user2/a.pem", "/work/repo"),
            ("grep x /srv/bot-hq-other/a.key", "/work/repo"),
        ] {
            assert_eq!(check(command, cwd), None, "{command} (in {cwd})");
        }
        for (command, cwd, name) in [
            ("grep x /home/u/keys/a.pem", "/etc", "a.pem"),
            ("grep x ~/a.pem", "/etc", "a.pem"),
            ("grep x $HOME/x/b.key", "/etc", "b.key"),
            ("grep x /srv/bot-hq/c.p12", "/etc", "c.p12"),
            ("grep x /work/repo/certs/d.pfx", "/etc", "d.pfx"),
            ("grep x /work/repo/e.pem", "/etc", "e.pem"),
            ("grep x certs/f.pem", "/work/repo", "f.pem"),
            ("grep x ../repo/g.key", "/work/sub", "g.key"),
            ("grep x /etc/id_rsa", "/etc", "id_rsa"),
            ("grep x /etc/.env", "/etc", ".env"),
        ] {
            let why = check(command, cwd).unwrap_or_else(|| panic!("passed: {command} (in {cwd})"));
            assert!(why.contains(&format!("`{name}`")), "{command}: {why}");
        }
        // The shared temporary folder is a place on Unix only.
        for (command, name) in [("grep x /tmp/h.pem", "h.pem"), ("grep x /private/tmp/i.key", "i.key")] {
            let got = check(command, "/etc");
            if cfg!(unix) {
                let why = got.unwrap_or_else(|| panic!("passed: {command}"));
                assert!(why.contains(&format!("`{name}`")), "{command}: {why}");
            } else {
                assert_eq!(got, None, "{command}");
            }
        }
        // A relative key file whose place cannot be told is taken as private.
        assert!(private_path_refusal("grep x a.pem", None, Some(Path::new("/home/u")), None, None, false).is_some());
    }

    /// #236 on Windows, with drive-rooted places: the home folder, the data
    /// folder and a checkout on another drive hold private key files; a
    /// bundle elsewhere and a similarly named sibling of the checkout do not.
    #[cfg(windows)]
    #[test]
    fn on_windows_a_key_file_is_private_under_its_drive_rooted_places() {
        let check = |command: &str, cwd: &str| {
            private_path_refusal(command, Some(Path::new(cwd)), Some(Path::new(r"C:\Users\u")), Some(Path::new(r"E:\bot-hq")), Some(Path::new(r"D:\work\repo")), false)
        };
        for (command, cwd) in [
            ("grep x C:/ProgramData/ssl/cert.pem", r"D:\work\repo"),
            ("grep x D:/work/repository/a.pem", r"D:\work\repo"),
            ("grep x C:/Users/u2/a.pem", r"D:\work\repo"),
            ("grep x cert.pem", r"C:\ProgramData\ssl"),
        ] {
            assert_eq!(check(command, cwd), None, "{command} (in {cwd})");
        }
        for (command, cwd, name) in [
            ("grep x C:/Users/u/keys/a.pem", r"C:\ProgramData", "a.pem"),
            ("grep x E:/bot-hq/b.key", r"C:\ProgramData", "b.key"),
            ("grep x D:/work/repo/c.p12", r"C:\ProgramData", "c.p12"),
            ("grep x certs/d.pfx", r"D:\work\repo", "d.pfx"),
            ("grep x C:/ProgramData/id_rsa", r"C:\ProgramData", "id_rsa"),
        ] {
            let why = check(command, cwd).unwrap_or_else(|| panic!("passed: {command} (in {cwd})"));
            assert!(why.contains(&format!("`{name}`")), "{command}: {why}");
        }
    }

    /// A `git config` key that only looks like a key file is not one (the
    /// December 19 measurement refused `git config measure.key value; echo
    /// $?`); every real key file, a file given to `-f`, a value naming a
    /// private path and the same word read elsewhere stay refused.
    #[test]
    fn a_git_config_key_is_not_a_file_and_real_key_files_stay_refused() {
        for command in [
            "git config measure.key value; echo $?",
            "git config --get user.key; echo $?",
            "git config --global measure.key v; echo $?",
            "git -c x.y=z config --global measure.key v; echo $?",
            "git -C repo config measure.key v; echo $?",
            "git config set measure.key v; echo $?",
            "git config --unset measure.key; echo \"rc=$?\"",
            "git config branch.main.key v && echo $(date)",
        ] {
            assert_eq!(refused(command), None, "{command}");
        }
        for (command, name) in [
            ("cat server.key; echo $?", "server.key"),
            ("git config -f my.key a.b c; echo $?", "my.key"),
            ("git config --file my.key a.b c; echo $?", "my.key"),
            ("git config core.sshCommand 'ssh -i ~/.ssh/id_rsa'; echo $?", "id_rsa"),
            ("git config a.key x; cat a.key; echo $?", "a.key"),
            ("git -C repo config a.key x && cat b.key; echo $?", "b.key"),
            ("git config --unknown-option a.key; echo $?", "a.key"),
            ("git config edit a.key; echo $?", "a.key"),
            ("git log a.key; echo $?", "a.key"),
            ("bash -c 'git config a.key v'", "a.key"),
        ] {
            let why = refused(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.contains(name), "{command}: {why}");
        }
    }

    /// Feedback #295: what git holds of a private file is named after a
    /// revision, where the name was not looked at.
    #[test]
    fn a_private_file_named_after_a_revision_is_refused() {
        for (command, name) in [
            ("git show HEAD:.env", ".env"),
            ("git show HEAD:config/.env.production", ".env.production"),
            ("git show HEAD:./.env | head -3", ".env"),
            ("git show 'main~2:.env'", ".env"),
            ("git show \"$rev:.env\"", ".env"),
            ("git show HEAD^{tree}:.env", ".env"),
            ("git show 'HEAD^{/fix: a word}:.env'", ".env"),
            ("git show 'main@{1 week ago}~2:.env'", ".env"),
            ("git show :.env", ".env"),
            ("git show :0:.env", ".env"),
            ("git -C sub --no-pager show HEAD:.env", ".env"),
            ("git --attr-source HEAD show HEAD:.env", ".env"),
            ("/usr/bin/git cat-file -p HEAD:deploy/id_rsa", "id_rsa"),
            ("git show HEAD:certs/server.pem", "server.pem"),
            ("git diff HEAD~1:.env HEAD:notes.md", ".env"),
            ("cd sub && git show HEAD:.env > out.txt", ".env"),
            ("git show HEAD:.env; echo $?", ".env"),
            ("echo $(git show HEAD:.env)", ".env"),
        ] {
            let why = refused(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.starts_with(&format!("This command names a private file (`{name}`) after a revision")), "{command}: {why}");
            assert!(why.contains("ask the user") && why.contains("not a file-access boundary"), "{why}");
        }
        // Where another command runs git, the shape is what is told.
        for command in [
            "echo `git show HEAD:.env`",
            "echo \"$(git show HEAD:.env)\"",
            "bash -c 'git show HEAD:.env'",
            "env -u X git show HEAD:.env",
            "for r in a b; do git show $r:.env; done",
            "echo HEAD:.env | xargs git show",
        ] {
            let why = refused(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.contains("(`.env`) in a form bot-hq cannot check"), "{command}: {why}");
        }
    }

    #[test]
    fn a_git_command_that_names_no_private_file_after_a_revision_passes() {
        for command in [
            "git show HEAD:.env.example",
            "git show HEAD:config/.env.sample; echo $?",
            "git show HEAD:src/main.rs",
            "git show HEAD:.gitignore | grep .env",
            "git show main:environment.md; echo $?",
            "git show HEAD:public.pem.md",
            "git diff a:x.rs b:x.rs",
            "git push origin HEAD:refs/heads/env",
            // A pathspec, a search, a URL and prose are no revision and path.
            "git add . ':!.env'",
            "git add . ':!config/.env'",
            "git add . ':(exclude)config/.env'",
            "git diff -- ':^config/.env'",
            "git log ':/drop .env'",
            "git clone https://x.example/.env",
            "git commit -m 'fix: ignore config/.env'",
            "git commit -m 'keep these out:config/.env'",
            "git commit -m 'a {b} c:config/.env'",
            // No git: a volume, a remote file.
            "docker run -v data:.env x",
        ] {
            assert_eq!(refused(command), None, "{command}");
        }
    }

    #[test]
    fn the_measured_shapes_that_read_a_private_file_are_refused() {
        for command in [
            "cat .env; echo rc=$?",
            "cat .env; echo $?",
            "cat .env; echo \"$?\"",
            "echo $?; cat .env",
            "cat .env && echo rc=$?",
            "cat .env 2>&1; echo rc=$?",
            "cat .env | tee /dev/null; echo $?",
            "cat .env; echo $$",
            "cat .env; echo $!",
            "cat .env; echo $#",
            "cat .env; echo $1",
            "cat .env; echo ${HOME}",
            "cat .env; echo \"${HOME}\"",
            "cat .env; echo $(date +%s)",
            "cat .env; echo `date +%s`",
            "echo $(cat .env)",
            "x=$(cat .env); echo \"$x\"",
            "bash -c 'cat .env'",
            "eval cat .env",
            "{ cat .env; }",
            "while read l; do echo \"$l\"; done < .env",
        ] {
            let why = refused(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.contains("`.env`") && why.contains("ask the user") && why.contains("not a file-access boundary"), "{why}");
        }
    }

    #[test]
    fn unmeasured_unanalysable_shapes_are_refused_too() {
        for command in [
            "diff <(cat .env) /dev/null",
            "cat <<EOF > .env\nX\nEOF",
            "cat <<< x .env",
            "echo .env | xargs cat",
            "find . -name .env -exec cat {} \\;",
            "find . -name x -exec cat .env ';'",
            "env cat .env",
            "sudo cat .env",
            "nohup cat .env",
            "f() { cat .env; }; f",
            "cat .env &",
            "for f in .env; do cat \"$f\"; done",
            "if true; then cat .env; fi",
            "sh -c 'cat .env'",
            "zsh -lc 'cat .env'",
            "cat $'.env'",
            "cat \"unclosed .env",
        ] {
            assert!(refused(command).is_some(), "passed: {command}");
        }
    }

    #[test]
    fn plainly_written_commands_are_left_to_claude_codes_own_check() {
        for command in [
            "cat .env",
            "cp .env.example .env",
            "rm .env",
            "test -f .env",
            "touch .env && chmod 600 .env",
            "F=.env; cat $F",
            "cat \"$PWD/.env\"",
            "(cat .env)",
            "cat .env | head -1",
            "cat < .env",
            "git rm --cached .env",
            "ls -la ~/.ssh",
            // Readers Claude Code refuses itself (measured).
            "cut -c1-200 .env",
            "nl .env",
            "od -c .env",
            "strings .env",
            "diff .env readme.txt",
            "cmp -l .env readme.txt",
        ] {
            assert_eq!(refused(command), None, "{command}");
        }
    }

    #[test]
    fn a_measured_reader_given_a_private_path_is_refused_in_any_shape() {
        for (command, name, reader) in [
            ("grep = .env", ".env", "grep"),
            ("/usr/bin/grep -n KEY .env.local", ".env.local", "grep"),
            ("grep -e KEY -- .env", ".env", "grep"),
            ("grep --regexp=KEY .env", ".env", "grep"),
            ("grep -A 2 KEY .env", ".env", "grep"),
            ("grep -f .env notes.txt", ".env", "grep"),
            ("grep KEY < .env", ".env", "grep"),
            ("< .env grep KEY", ".env", "grep"),
            ("cat notes.txt | grep KEY ~/.aws/credentials", "~/.aws/credentials", "grep"),
            ("egrep = .env", ".env", "egrep"),
            ("fgrep -x KEY .env.local", ".env.local", "fgrep"),
            ("rg = .env", ".env", "rg"),
            ("rg -q KEY .env", ".env", "rg"),
            ("rg -n -g '*.rs' KEY src .env", ".env", "rg"),
            ("rg -e KEY -t py .env", ".env", "rg"),
            ("rg --regexp KEY --max-depth 2 -- .env", ".env", "rg"),
            ("rg -f .env src", ".env", "rg"),
            ("rg --files .env", ".env", "rg"),
            ("rg KEY < .env", ".env", "rg"),
            ("dd if=.env of=copy", ".env", "dd"),
            ("dd if=/home/u/.ssh/config of=x bs=1", "~/.ssh/config", "dd"),
            ("tar cf copy.tar .env", ".env", "tar"),
            ("tar -czf backup.tgz src .env.production", ".env.production", "tar"),
            ("tar --file=.env -t", ".env", "tar"),
            ("source .env", ".env", "source"),
            (". ./.env", ".env", "."),
            ("ln -s .env link.txt", ".env", "ln"),
            ("ln -sf ../.env .env", ".env", "ln"),
            ("ln --symbolic -t links/ .env", ".env", "ln"),
            ("xxd .env", ".env", "xxd"),
            ("less -R server.pem", "server.pem", "less"),
        ] {
            let why = refused(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.contains(&format!("(`{name}`) to `{reader}`")), "{command}: {why}");
            assert!(why.contains("ask the user") && why.contains("not a file-access boundary"), "{why}");
        }
        // The user's four stated false refusals.
        for command in ["grep -q KEY .env", "source .env && npm run dev", "ln -s ../.env .env", "tar xf release.tar .env"] {
            assert!(refused(command).is_some(), "{command}");
        }
    }

    #[test]
    fn a_relative_link_target_is_read_from_the_links_folder() {
        // EYES 9dec9671. The working folder /home/u/w, the home /home/u: from
        // there `../../.aws/credentials` is /home/.aws/credentials, but from a
        // link in /home/u/w/sub it is /home/u/.aws/credentials.
        let in_w = |command: &str| private_path_refusal(command, Some(Path::new("/home/u/w")), Some(Path::new("/home/u")), Some(Path::new("/home/u/.bot-hq")), Some(Path::new("/home/u/w")), false);
        for (command, name) in [
            ("ln -s ../../.aws/credentials sub/x", "~/.aws/credentials"),
            ("ln -s ../../.aws/credentials sub/", "~/.aws/credentials"),
            ("ln -s ../../.aws/credentials sub", "~/.aws/credentials"),
            ("ln -s -t sub ../../.aws/credentials", "~/.aws/credentials"),
            ("ln -st sub ../../.aws/credentials", "~/.aws/credentials"),
            ("ln -s --target-directory sub ../../.aws/credentials", "~/.aws/credentials"),
            ("ln -s --target-directory=a/b ../../../.bot-hq/.local/bot-hq.db", "bot-hq's .local/bot-hq.db"),
            ("ln -s ../../../.bot-hq/.local/bot-hq.db a/b/", "bot-hq's .local/bot-hq.db"),
            ("ln -s ../../../.bot-hq/.local/bot-hq.db a/b/link", "bot-hq's .local/bot-hq.db"),
            // `--relative` reads the target from the working folder.
            ("ln -sr ../.aws/credentials sub/x", "~/.aws/credentials"),
            ("ln -s --relative ../.aws/credentials sub/x", "~/.aws/credentials"),
        ] {
            let why = in_w(command).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(why.contains(&format!("(`{name}`) to `ln`")), "{command}: {why}");
        }
        // Read from the working folder and from the link's folder, the
        // target is no private file.
        assert_eq!(in_w("ln -s ../notes.md sub/x"), None);
        assert_eq!(in_w("ln -s /etc/hosts sub/x"), None);
        // A hard link is not on the list (not measured).
        assert_eq!(in_w("ln ../../.aws/credentials sub/x"), None);
    }

    #[test]
    fn a_reader_given_no_private_path_passes() {
        for command in [
            // grep's pattern is not a file it reads.
            "grep .env .gitignore",
            "grep -e .env -e secret .gitignore",
            "grep -n --regexp .env .gitignore README.md",
            "grep -rn API_KEY src",
            "egrep '.env|secret' .gitignore",
            "fgrep -e .env .gitignore",
            // rg's pattern and its options' values are not files named to it.
            // A glob or type that selects private files in a folder walk
            // (`-g .env … src`) is NOT stopped: a stated limit.
            "rg .env .gitignore",
            "rg -g .env KEY src",
            "rg -g '*.py' .env notes.md",
            "rg -t env -e .env src",
            "rg --glob=.env --type-not py KEY",
            "rg -r .env KEY notes.md",
            // An output redirection writes, it does not read.
            "grep KEY .env.example > .env",
            "tar xf release.tar 2>&1 > .env",
            "dd if=/dev/zero of=.env count=1",
            // A hard link, and a symbolic link to another file named `.env`.
            "ln .env hard.txt",
            "ln -s .env.example .env",
            "source venv/bin/activate",
            "less README.md",
            "xxd -l 16 build/app",
        ] {
            assert_eq!(refused(command), None, "{command}");
        }
    }

    #[test]
    fn an_unanalysable_command_with_no_private_path_passes() {
        for command in [
            "echo rc=$?",
            "cargo test; echo \"exit ${PIPESTATUS[0]}\"",
            "cp .env.example .env.sample; echo $?",
            "cat .env.example; echo $?",
            "cat .env.template && echo $(date)",
            "for f in *.rs; do wc -l \"$f\"; done",
            "awk '{print $1}' data.txt; echo $?",
            "python3 -c 'print(1)'",
        ] {
            assert_eq!(refused(command), None, "{command}");
        }
    }

    #[test]
    fn a_private_name_inside_a_script_or_inline_code_is_found() {
        for command in [
            "bash -c 'cat .env'",
            "eval \"cat .env\"",
            "python3 -c 'print(open(\".env\").read())'",
            "node -e \"require('fs').readFileSync('.env')\"",
        ] {
            assert!(refused(command).is_some_and(|w| w.contains("`.env`")), "passed: {command}");
        }
        // Its own text, a mention: refused only with an unanalysable shape.
        assert_eq!(refused("echo 'see .env'"), None);
        assert!(refused("echo 'see .env'; echo $?").is_some());
    }

    #[test]
    fn the_stated_false_refusals_are_refused() {
        for command in ["rm .env; echo rc=$?", "test -f .env && echo \"${PWD}\"", "cp .env.example .env; echo $?"] {
            assert!(refused(command).is_some(), "{command}");
        }
    }

    /// The index of Find in record is found in a command's text as the
    /// database is. The path is the one the index is made at.
    #[test]
    fn the_records_index_is_found_as_the_database_is() {
        let database = crate::paths::Paths::for_data_dir(Path::new("/home/u/.bot-hq").to_path_buf()).db_path;
        let index = crate::storage::record_index::RecordIndex::new(&database, crate::policy::secret_scan::redact, |_| None);
        for file in [&database, index.file()] {
            let name = file.file_name().unwrap().to_str().unwrap();
            for end in ["", "-wal", "-shm"] {
                let command = format!("strings /home/u/.bot-hq/.local/{name}{end}; echo $?");
                let why = refused(&command).unwrap_or_else(|| panic!("passed: {command}"));
                assert!(why.contains(&format!("`bot-hq's .local/{name}{end}`")), "{command}: {why}");
            }
        }
    }

    #[test]
    fn private_places_by_home_data_folder_and_assignment_are_found() {
        for (command, name) in [
            ("cat ~/.ssh/id_ed25519.pub; echo $?", "~/.ssh/id_ed25519.pub"),
            ("cat $HOME/.aws/credentials; echo $?", "~/.aws/credentials"),
            ("cat /home/u/.config/gh/hosts.yml; echo $?", "~/.config/gh/hosts.yml"),
            ("cat ~/.claude-acct-2/.credentials.json; echo $?", "~/.claude-acct-2/.credentials.json"),
            ("sqlite3 /home/u/.bot-hq/.local/bot-hq.db .dump; echo $?", "bot-hq's .local/bot-hq.db"),
            ("cat ../../home/u/.netrc; echo $?", "~/.netrc"),
            ("docker run --env-file=.env.local x; echo $?", ".env.local"),
            ("dd if=server.pem of=x; echo $?", "server.pem"),
            // A quoted word is read again as a command, so a space in it
            // splits it: refused, conservatively.
            ("cat 'my .env'; echo $?", ".env"),
            ("cat 'my.env'; echo $?", ""),
            ("cat \"config/.env.staging\"; echo $?", ".env.staging"),
            ("cat .e\\nv; echo $?", ".env"),
            ("cat .en''v; echo $?", ".env"),
        ] {
            let got = refused(command);
            if name.is_empty() {
                assert_eq!(got, None, "{command}");
            } else {
                let why = got.unwrap_or_else(|| panic!("passed: {command}"));
                assert!(why.contains(&format!("`{name}`")), "{command}: {why}");
            }
        }
        // A relative credential path, from the home folder.
        let why = private_path_refusal("cat .aws/credentials; echo $?", Some(Path::new("/home/u")), Some(Path::new("/home/u")), None, None, false);
        assert!(why.is_some_and(|w| w.contains("~/.aws/credentials")));
        // The same relative path elsewhere is not a home credential.
        assert_eq!(private_path_refusal("cat .aws/credentials; echo $?", Some(Path::new("/work")), Some(Path::new("/home/u")), None, None, false), None);
    }

    #[test]
    fn each_argument_is_kept_with_its_command() {
        let r = read_command("FOO=1 /usr/bin/grep -n = .env 2>&1 | sort > out; < in dd if=.env of=x");
        let strings = |v: &[&str]| v.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let command = |name: &str, args: &[&str], inputs: &[&str]| SimpleCommand { name: name.to_string(), args: strings(args), inputs: strings(inputs) };
        assert_eq!(r.commands, [command("grep", &["-n", "=", ".env"], &[]), command("sort", &[], &[]), command("dd", &["if=.env", "of=x"], &["in"])]);
    }

    #[test]
    fn the_shape_is_named_in_the_refusal() {
        assert!(refused("cat .env; echo $?").unwrap().contains("special parameter"));
        assert!(refused("echo $(cat .env)").unwrap().contains("command substitution"));
        assert!(refused("bash -c 'cat .env'").unwrap().contains("nested shell"));
        assert_eq!(unanalysable_shape("cat .env | head -1; ls ~ *.txt && echo $HOME"), None);
    }
}
