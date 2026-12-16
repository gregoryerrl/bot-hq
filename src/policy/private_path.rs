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
//! Claude Code's own check.
//!
//! What it is not: a file-access boundary. It reads words, so it misses a name
//! built at run time, a glob, a folder walk, an interpreter that opens a path
//! from its own text, and the plain commands Claude Code itself lets through
//! (measured: `grep`, `dd if=`, `tar`, `source`, `ln -s`). Only the OS sandbox
//! stops those.

use std::path::{Component, Path, PathBuf};

use super::boundary::{PRIVATE_ANYWHERE, PRIVATE_IN_DATA, PRIVATE_IN_HOME};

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
    /// Each argument with the command word of its simple command (path
    /// stripped): where a later list of reading commands would look.
    operands: Vec<(String, String)>,
    shape: Option<&'static str>,
}

impl Reading {
    fn mark(&mut self, shape: &'static str) {
        self.shape.get_or_insert(shape);
    }
}

/// Split `command` into words and find its first unanalysable shape.
fn read_command(command: &str) -> Reading {
    let mut r = Reading::default();
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    // Whether the word being read stands where a command name stands, and
    // whether any of it was written (so `''` is a word).
    let mut at_command = true;
    let mut started = false;
    // The simple command's first word, for `bash -c` and the like.
    let mut command_word: Option<String> = None;

    // Close the current word: record it and judge it by where it stands.
    let finish = |r: &mut Reading, word: &mut String, started: &mut bool, at_command: &mut bool, command_word: &mut Option<String>| {
        if !*started {
            return;
        }
        let w = std::mem::take(word);
        *started = false;
        if FIND_RUNNERS.contains(&w.as_str()) {
            r.mark("`-exec`");
        }
        if *at_command {
            let is_assignment = w.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit())
            });
            if !is_assignment {
                if KEYWORDS.contains(&w.as_str()) {
                    r.mark("a loop or a conditional");
                } else if RUNNERS.contains(&w.as_str()) {
                    r.mark("a command that runs another command (`eval`, `xargs`, `env`, …)");
                }
                *command_word = Some(w.rsplit('/').next().unwrap_or(&w).to_string());
                *at_command = false;
            }
        } else if let Some(cmd) = command_word.as_deref() {
            r.operands.push((cmd.to_string(), w.clone()));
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
    let new_command = |at_command: &mut bool, command_word: &mut Option<String>| {
        *at_command = true;
        *command_word = None;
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
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                i += 1;
            }
            ';' | '\n' => {
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                new_command(&mut at_command, &mut command_word);
                i += 1;
            }
            '&' => {
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                match chars.get(i + 1) {
                    Some('&') => {
                        new_command(&mut at_command, &mut command_word);
                        i += 2;
                    }
                    Some('>') => i += 2,
                    _ => {
                        r.mark("a command run in the background (`&`)");
                        new_command(&mut at_command, &mut command_word);
                        i += 1;
                    }
                }
            }
            '|' => {
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                new_command(&mut at_command, &mut command_word);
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
                    finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                }
                i += 1;
                while matches!(chars.get(i), Some('<' | '>' | '&' | '|' | '(')) {
                    i += 1;
                }
            }
            '(' => {
                if started && chars.get(i + 1) == Some(&')') {
                    r.mark("a function definition");
                }
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                new_command(&mut at_command, &mut command_word);
                i += 1;
            }
            ')' => {
                finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
                i += 1;
            }
            ch => {
                word.push(ch);
                started = true;
                i += 1;
            }
        }
    }
    finish(&mut r, &mut word, &mut started, &mut at_command, &mut command_word);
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
/// name anywhere, a credential place in the home folder, or a private place in
/// bot-hq's data folder.
fn private_name(word: &str, cwd: Option<&Path>, home: Option<&Path>, data_dir: Option<&Path>) -> Option<String> {
    let word = word.trim_end_matches('/');
    if word.is_empty() {
        return None;
    }
    let base = word.rsplit('/').next().unwrap_or(word);
    if PRIVATE_ANYWHERE.iter().any(|p| segment_match(base, p)) {
        return Some(base.to_string());
    }
    let path = if let Some(rest) = word.strip_prefix("~/").or_else(|| word.strip_prefix("$HOME/")) {
        home?.join(rest)
    } else if word == "~" || word == "$HOME" {
        home?.to_path_buf()
    } else if Path::new(word).is_absolute() {
        PathBuf::from(word)
    } else {
        cwd?.join(word)
    };
    let path = normalize(&path);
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

/// The refusal for a Bash `command`, or `None` when it passes: refused only
/// when it holds a shape Claude Code's own check may not analyse AND one of
/// its words (the part after an `=` in one, or a word inside one read as a
/// command: a `bash -c` script, an interpreter's code) names a private path.
/// `cwd` is the command's working folder, from the hook's input.
pub fn private_path_refusal(command: &str, cwd: Option<&Path>, home: Option<&Path>, data_dir: Option<&Path>) -> Option<String> {
    let reading = read_command(command);
    let shape = reading.shape?;
    // Each word, and the words inside it read as a command once more: the
    // script of `bash -c '…'` or `eval "…"`, the code of `python3 -c '…'`.
    let mut words = reading.words.clone();
    words.extend(reading.words.iter().filter(|w| w.contains(|c: char| c.is_whitespace() || "();\"'|&<>".contains(c))).flat_map(|w| read_command(w).words));
    let name = words.iter().find_map(|w| {
        w.split_once('=').and_then(|(_, v)| private_name(v, cwd, home, data_dir)).or_else(|| private_name(w, cwd, home, data_dir))
    })?;
    Some(format!(
        "This command names a private file (`{name}`) in a form bot-hq cannot check: it holds {shape}, \
         which Claude Code's own file rules do not analyse. A plainly written command naming the file \
         is checked in the normal way. If the task needs the file's contents, ask the user. (This is a \
         check on the command's text, not a file-access boundary.)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(command: &str) -> Option<String> {
        private_path_refusal(command, Some(Path::new("/work/repo")), Some(Path::new("/home/u")), Some(Path::new("/home/u/.bot-hq")))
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
            "dd if=.env of=copy",
            "grep = .env",
            "source .env",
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
        let why = private_path_refusal("cat .aws/credentials; echo $?", Some(Path::new("/home/u")), Some(Path::new("/home/u")), None);
        assert!(why.is_some_and(|w| w.contains("~/.aws/credentials")));
        // The same relative path elsewhere is not a home credential.
        assert_eq!(private_path_refusal("cat .aws/credentials; echo $?", Some(Path::new("/work")), Some(Path::new("/home/u")), None), None);
    }

    #[test]
    fn each_argument_is_kept_with_its_command() {
        let r = read_command("FOO=1 /usr/bin/grep -n = .env | sort; dd if=.env of=x");
        assert_eq!(
            r.operands,
            [("grep", "-n"), ("grep", "="), ("grep", ".env"), ("dd", "if=.env"), ("dd", "of=x")]
                .map(|(c, w)| (c.to_string(), w.to_string()))
        );
    }

    #[test]
    fn the_shape_is_named_in_the_refusal() {
        assert!(refused("cat .env; echo $?").unwrap().contains("special parameter"));
        assert!(refused("echo $(cat .env)").unwrap().contains("command substitution"));
        assert!(refused("bash -c 'cat .env'").unwrap().contains("nested shell"));
        assert_eq!(unanalysable_shape("cat .env | head -1; ls ~ *.txt && echo $HOME"), None);
    }
}
