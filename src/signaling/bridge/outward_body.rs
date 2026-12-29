//! What an OUTWARD command publishes — the content the reviewer must read
//! before it parks for the user.
//!
//! Two questions, answered from the command line alone, before anything runs:
//! - [`is_outward`]: does any simple command in it run `gh` or `curl` — the
//!   tools that publish under the user's identity? Quote-aware and
//!   wrapper-aware: `echo "gh issue"` is not outward; `GH_TOKEN=x gh …`,
//!   `env gh …`, `command gh …` and `bash -c "gh …"` are.
//! - [`extract`]: which files and inline strings does it publish? A body-flag
//!   table PER SUBCOMMAND (feedback #35: `-F` is `--body-file` to
//!   `gh issue create`, `--notes-file` to `gh release create` and `--field` to
//!   `gh api`), and a refusal — never a silent "content-free" — for every form
//!   whose content cannot be read ahead of the run: a body computed by the
//!   shell (`$VAR`, `$(…)`), read from stdin, written by the same command, or
//!   carried by a file-bearing flag the table does not know.
//!
//! A refusal here is the reviewer's guarantee, not a limitation to route
//! around: the alternative is a publish that parks for the user with its
//! content unread.
//!
//! One deliberate exception: a shell running a script bot-hq cannot read
//! (`./gen | bash`, `eval "$CMD"`) is OUTWARD but not refused — it routes to
//! review as content-free, and the reviewer and the user read the command
//! line itself. Refusing it would add no safety (the same script written to a
//! file and run as `bash file.sh` is not opaque) and would leave a gated,
//! non-publishing pipeline un-runnable even with the user's approval.

/// One shell word as the shell would pass it, plus whether any part of it is
/// computed at run time (`$VAR`, `$(…)`, `` `…` ``, `<(…)`) — a value bot-hq
/// cannot read ahead. `op` marks an unquoted redirection operator (`>`, `<<`,
/// `<<<`, …), kept as its own word so a caller can tell `> file` from an
/// argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    pub text: String,
    pub dynamic: bool,
    op: bool,
    /// Some expansion sat OUTSIDE double quotes, so the shell may word-split
    /// or glob the result (`$x` can become `-X POST`). False for a word whose
    /// every expansion was inside `"…"`, which stays one argument.
    pub unquoted_dynamic: bool,
    /// Unquoted glob/brace syntax can expand into extra option words. Keep
    /// this separate from value substitutions for read/publish classification.
    pub unquoted_pattern: bool,
    /// The literal text before the first expansion (`repos/o/r/pulls/` for
    /// `"repos/o/r/pulls/$n"`); the whole text when the word is not dynamic.
    literal_prefix: String,
}

impl Word {
    /// The shell passes it exactly as written.
    pub(crate) fn is_literal(&self) -> bool {
        !self.dynamic && !self.unquoted_pattern
    }

    /// The shell can make more than one argument of it, or none.
    pub(crate) fn may_split(&self) -> bool {
        self.unquoted_dynamic || self.unquoted_pattern
    }

    fn operator(text: String) -> Self {
        Self { literal_prefix: text.clone(), text, dynamic: false, op: true, unquoted_dynamic: false, unquoted_pattern: false }
    }

    /// `&>`, `&>>`, `&>|`: standard output and errors into one file.
    fn is_both_outputs(&self) -> bool {
        self.op && self.text.starts_with('&')
    }

    /// The words an operator takes, itself included: `>&1` and `<&-` name no
    /// file behind them.
    fn operator_width(&self) -> usize {
        let duplicates = self
            .text
            .rsplit_once('&')
            .is_some_and(|(_, fd)| !fd.is_empty() && fd.chars().all(|c| c.is_ascii_digit() || c == '-'));
        if duplicates { 1 } else { 2 }
    }
}

/// One simple command's words, the heredoc BODIES it declared (in order), and
/// whether its stdin is the previous segment's stdout (`a | b`).
#[derive(Debug, Clone, Default)]
struct Segment {
    words: Vec<Word>,
    heredocs: Vec<String>,
    piped_from_prev: bool,
    /// Segment containing the nearest enclosing group’s redirects.
    group_input: Option<usize>,
    /// It stands behind `||`, a line's end between them or not.
    behind_or: bool,
    end: SegmentEnd,
}

/// What ended a segment, as far as a caller needs to know: `&&`, a single `&`
/// (the list before it runs in the background, in a shell of its own), or
/// anything else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum SegmentEnd {
    Open,
    Close,
    And,
    Background,
    #[default]
    Other,
}

/// Split `command` into simple-command segments the way a POSIX shell would:
/// `'…'` literal; `"…"` with `\` escaping `" \ $ \``; `\` outside quotes;
/// `;`, `&`, `|`, `&&`, `||`, `(`, `)` and newlines end a segment; `#` at a
/// word start comments to end of line. Heredoc bodies (`<<DELIM` … `DELIM`)
/// are CAPTURED on the segment that declared them, never parsed as commands
/// here — whether they are a script depends on who reads them (see
/// [`simple_commands`]). `$(…)`, `${…}`, backticks and `<(…)`/`>(…)` are
/// consumed whole and mark the word dynamic.
fn segments(command: &str) -> Vec<Segment> {
    let chars: Vec<char> = command.chars().collect();
    let mut segs: Vec<Segment> = Vec::new();
    let mut seg = Segment::default();
    let mut cur = String::new();
    // The word being built: `dynamic` once any expansion is seen, `unquoted`
    // once one is seen outside double quotes, `prefix` the text before the
    // first one (see [`Word`]).
    let mut word = WordState::default();
    let mut started = false;
    // (delimiter, strip leading tabs, index of the declaring segment)
    let mut pending_heredocs: Vec<(String, bool, usize)> = Vec::new();
    let mut next_piped = false;
    let mut next_or = false;
    let mut i = 0;

    #[derive(Default)]
    struct WordState {
        dynamic: bool,
        unquoted: bool,
        pattern: bool,
        prefix: Option<String>,
    }
    impl WordState {
        fn expansion(&mut self, cur: &str, quoted: bool) {
            self.dynamic = true;
            self.unquoted |= !quoted;
            if self.prefix.is_none() {
                self.prefix = Some(cur.to_string());
            }
        }
    }
    fn finish(cur: &mut String, word: &mut WordState, started: &mut bool, seg: &mut Segment) {
        if *started {
            let text = std::mem::take(cur);
            let literal_prefix = word.prefix.take().unwrap_or_else(|| text.clone());
            seg.words.push(Word {
                text,
                dynamic: word.dynamic,
                op: false,
                unquoted_dynamic: word.unquoted,
                unquoted_pattern: word.pattern,
                literal_prefix,
            });
        }
        *word = WordState::default();
        *started = false;
    }
    // Consume a balanced `open … close` span starting AT `open` into `cur`.
    fn consume_balanced(chars: &[char], mut i: usize, cur: &mut String, open: char, close: char) -> usize {
        let mut depth = 0usize;
        while i < chars.len() {
            let c = chars[i];
            cur.push(c);
            i += 1;
            if c == open {
                depth += 1;
            } else if c == close {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
        }
        i
    }
    // Consume a `$(…)` / `${…}` / `` `…` `` span starting at `i` (pointing at
    // `$` or a backtick) into `cur`; returns the index after it.
    fn consume_expansion(chars: &[char], mut i: usize, cur: &mut String) -> usize {
        if chars[i] == '`' {
            cur.push('`');
            i += 1;
            while i < chars.len() && chars[i] != '`' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    cur.push(chars[i]);
                    i += 1;
                }
                cur.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                cur.push('`');
                i += 1;
            }
            return i;
        }
        cur.push('$');
        i += 1;
        match chars.get(i) {
            Some('(') => consume_balanced(chars, i, cur, '(', ')'),
            Some('{') => consume_balanced(chars, i, cur, '{', '}'),
            _ => i, // `$NAME` — the name reads as ordinary word chars
        }
    }
    let end_segment = |seg: &mut Segment, segs: &mut Vec<Segment>, piped_next: bool, next_piped: &mut bool, next_or: &mut bool| {
        let mut done = std::mem::take(seg);
        done.piped_from_prev = *next_piped;
        done.behind_or = std::mem::take(next_or);
        segs.push(done);
        *next_piped = piped_next;
    };

    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => {
                finish(&mut cur, &mut word, &mut started, &mut seg);
                i += 1;
            }
            '\n' => {
                finish(&mut cur, &mut word, &mut started, &mut seg);
                // `||` at a line's end goes on in the next one.
                let or_goes_on = next_or && seg.words.is_empty();
                // A line break before the consumer is not another stage.
                // Still collect pending heredocs on their original producer.
                if !next_piped || !seg.words.is_empty() {
                    end_segment(&mut seg, &mut segs, false, &mut next_piped, &mut next_or);
                }
                next_or = or_goes_on;
                i += 1;
                // Heredoc bodies start on the line after their operator; each
                // is captured onto the segment that declared it.
                for (delim, strip_tabs, owner) in std::mem::take(&mut pending_heredocs) {
                    let mut body = String::new();
                    loop {
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' {
                            i += 1;
                        }
                        let raw: String = chars[start..i].iter().collect();
                        let at_end = i >= chars.len();
                        if !at_end {
                            i += 1;
                        }
                        let line = if strip_tabs { raw.trim_start_matches('\t').to_string() } else { raw };
                        if line == delim {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                        if at_end {
                            break;
                        }
                    }
                    if let Some(s) = segs.get_mut(owner) {
                        s.heredocs.push(body);
                    }
                }
            }
            '&' if chars.get(i + 1) == Some(&'>') && chars.get(i + 2) != Some(&'(') => {
                // `&>file`, `&>>file`: one redirection, and what stands behind
                // its target still belongs to this command.
                finish(&mut cur, &mut word, &mut started, &mut seg);
                let mut op = String::from("&");
                i += 1;
                while i < chars.len() && matches!(chars[i], '>' | '|') {
                    op.push(chars[i]);
                    i += 1;
                }
                seg.words.push(Word::operator(op));
            }
            ';' | '&' | '|' | '(' | ')' => {
                finish(&mut cur, &mut word, &mut started, &mut seg);
                // A single `|` (or `|&`) pipes into the next segment; `||`,
                // `&&`, `;`, `&` and parens do not.
                let pipe = c == '|' && chars.get(i + 1) != Some(&'|');
                if c == '(' { seg.end = SegmentEnd::Open; }
                if c == ')' { seg.end = SegmentEnd::Close; }
                if c == '&' {
                    seg.end = if chars.get(i + 1) == Some(&'&') { SegmentEnd::And } else { SegmentEnd::Background };
                }
                end_segment(&mut seg, &mut segs, pipe, &mut next_piped, &mut next_or);
                next_or = c == '|' && !pipe;
                i += 1;
                if c == '&' || c == '|' {
                    while i < chars.len() && matches!(chars[i], '&' | '|') {
                        i += 1;
                    }
                }
            }
            '<' | '>' if chars.get(i + 1) == Some(&'(') => {
                // Process substitution `<(…)` / `>(…)`: a command whose output
                // becomes a path — dynamic, and recursed into by the caller.
                finish(&mut cur, &mut word, &mut started, &mut seg);
                started = true;
                word.expansion(&cur, false);
                cur.push(c);
                i = consume_balanced(&chars, i + 1, &mut cur, '(', ')');
            }
            '<' | '>' => {
                // The number of `2>` belongs to the operator, which becomes an
                // `op` word without it.
                let number = started && !cur.is_empty() && cur.bytes().all(|b| b.is_ascii_digit()) && {
                    let from = i - cur.len();
                    chars[from..i].iter().copied().eq(cur.chars())
                        && (from == 0 || matches!(chars[from - 1], ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')'))
                };
                if number {
                    cur.clear();
                    started = false;
                }
                finish(&mut cur, &mut word, &mut started, &mut seg);
                let mut op = String::new();
                op.push(c);
                i += 1;
                while i < chars.len() && matches!(chars[i], '<' | '>' | '|') {
                    op.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && chars[i] == '&' {
                    // `>&2`, `<&0`: an fd dup, not a segment separator.
                    op.push('&');
                    i += 1;
                    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '-') {
                        op.push(chars[i]);
                        i += 1;
                    }
                    if op.ends_with(">&") && chars.get(i) == Some(&'|') {
                        // zsh's `>&|file`.
                        op.push('|');
                        i += 1;
                    }
                }
                let heredoc = op.starts_with("<<") && !op.starts_with("<<<");
                let strip_tabs = heredoc && i < chars.len() && chars[i] == '-';
                if strip_tabs {
                    op.push('-');
                    i += 1;
                }
                seg.words.push(Word::operator(op));
                if heredoc {
                    // The delimiter word follows (quotes around it are removed).
                    while i < chars.len() && matches!(chars[i], ' ' | '\t') {
                        i += 1;
                    }
                    let mut delim = String::new();
                    while i < chars.len() && !matches!(chars[i], ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')') {
                        if !matches!(chars[i], '\'' | '"' | '\\') {
                            delim.push(chars[i]);
                        }
                        i += 1;
                    }
                    seg.words.push(Word { text: delim.clone(), dynamic: false, op: false, unquoted_dynamic: false, unquoted_pattern: false, literal_prefix: delim.clone() });
                    pending_heredocs.push((delim, strip_tabs, segs.len()));
                }
            }
            '#' if !started => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\\' => {
                started = true;
                if let Some(&next) = chars.get(i + 1) {
                    if next != '\n' {
                        cur.push(next);
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '\'' => {
                started = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    cur.push(chars[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                started = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    match chars[i] {
                        '\\' if matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`' | '\n')) => {
                            if chars[i + 1] != '\n' {
                                cur.push(chars[i + 1]);
                            }
                            i += 2;
                        }
                        '$' | '`' => {
                            word.expansion(&cur, true);
                            i = consume_expansion(&chars, i, &mut cur);
                        }
                        other => {
                            cur.push(other);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '$' | '`' => {
                started = true;
                word.expansion(&cur, false);
                i = consume_expansion(&chars, i, &mut cur);
            }
            '*' | '?' | '[' | ']' | '{' | '}' | '^' | '~' | '#' => {
                started = true;
                word.pattern = true;
                cur.push(c);
                i += 1;
            }
            other => {
                started = true;
                cur.push(other);
                i += 1;
            }
        }
    }
    finish(&mut cur, &mut word, &mut started, &mut seg);
    end_segment(&mut seg, &mut segs, false, &mut next_piped, &mut next_or);
    inherit_group_input(&mut segs);
    segs
}

fn input_files(words: &[Word]) -> impl Iterator<Item = &Word> {
    words.windows(2).filter(|w| w[0].op && matches!(w[0].text.as_str(), "<" | "<>")).map(|w| &w[1])
}

/// A redirect following a closing group belongs to the group, not the
/// next command. As with several input descriptors on a single command,
/// keep every possible file. Only consumers of stdin use this list.
fn inherit_group_input(segs: &mut [Segment]) {
    let mut parens = Vec::new();
    let mut braces = Vec::new();
    let mut groups = Vec::new();
    for (i, seg) in segs.iter().enumerate() {
        for w in seg.words.iter().take_while(|w| w.unquoted_pattern) {
            match w.text.as_str() {
                "{" => braces.push(i),
                "}" => if let Some(start) = braces.pop() { groups.push((start, i)); },
                _ => break,
            }
        }
        match seg.end {
            SegmentEnd::Open => parens.push(i + 1),
            SegmentEnd::Close => if let Some(start) = parens.pop() { groups.push((start, i + 1)); },
            _ => {}
        }
    }
    for (start, end) in groups {
        let (before, tail) = segs.split_at_mut(end);
        let Some(after) = tail.first() else { continue };
        if !after.words.iter().any(|w| w.op && w.text.starts_with('<')) { continue; }
        // Inner groups close first. Their closing segment points to the
        // next outer group, so even a large heredoc is kept only once.
        for consumer in &mut before[start..] {
            consumer.group_input.get_or_insert(end);
        }
    }
}

fn input_sources<'a>(seg: &'a Segment, segs: &'a [Segment]) -> impl Iterator<Item = &'a Segment> {
    std::iter::successors(Some(seg), |s| segs.get(s.group_input?))
}

/// The command texts inside a dynamic word's substitutions — `$(…)`,
/// backticks, `<(…)`, `>(…)` — so `URL=$(gh pr create …)` is analysed like
/// the `gh` it runs. `${…}` is a parameter, not a command.
fn substitution_bodies(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let paren_open = match chars[i] {
            '$' | '<' | '>' => chars.get(i + 1) == Some(&'('),
            _ => false,
        };
        if paren_open {
            let mut depth = 0usize;
            let mut j = i + 1;
            let start = j + 1;
            while j < chars.len() {
                match chars[j] {
                    '(' => depth += 1,
                    ')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            out.push(chars[start.min(j)..j.min(chars.len())].iter().collect());
            i = j + 1;
        } else if chars[i] == '`' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j] != '`' {
                j += 1;
            }
            out.push(chars[start..j.min(chars.len())].iter().collect());
            i = j + 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Words that only precede the real command: shell keywords and grouping
/// (`!`, `{`, `then`, `do`, …), `NAME=value` assignments, and the transparent
/// wrappers `env`, `command`, `exec`, `builtin`, `nohup`, `time`, `sudo` with
/// their flags. Other wrappers (`timeout 30 gh`, `xargs gh`, `nice gh`,
/// `find -exec gh`) are caught by [`simple_commands`]' any-position rule.
fn skips_to_command(words: &[Word]) -> usize {
    // `> out gh …` is legal shell, and so is `env -C > out folder gh …`.
    let own = own_positions(words);
    own.get(command_position(words, &own)).copied().unwrap_or(words.len())
}

fn command_position(words: &[Word], own: &[usize]) -> usize {
    let mut i = 0;
    while i < own.len() {
        let t = words[own[i]].text.as_str();
        if matches!(
            t,
            "!" | "{" | "}" | "if" | "then" | "else" | "elif" | "fi" | "do" | "done" | "while"
                | "until" | "coproc"
        ) {
            i += 1;
            continue;
        }
        if is_assignment(t) {
            i += 1;
            continue;
        }
        // The transparent wrappers, each with ITS OWN value-taking flags
        // (`time -p` and `command -p` are booleans; `sudo -p PROMPT` and
        // `exec -a NAME` take values) — one shared list would swallow the
        // command word as a flag value (EYES 7cc26d55).
        let tool = basename(t);
        if matches!(tool, "command" | "builtin" | "nohup" | "time" | "exec" | "env" | "sudo") {
            i += 1;
            while i < own.len() && words[own[i]].text.starts_with('-') {
                let option = &words[own[i]].text;
                i += 1 + usize::from(wrapper_option(tool, option).0);
                if option == "--" { break; }
            }
            continue;
        }
        break;
    }
    i
}

/// Look past launchers without scanning the same wrapper suffix twice.
/// Stop at an actual interpreter, even if its arguments name more wrappers.
fn script_boundary(words: &[Word], primary: usize, starts: &mut Vec<usize>) -> usize {
    let own = own_positions(words);
    let mut i = own.partition_point(|&at| at < primary);
    let mut program = primary;
    let mut argv = None;
    while let Some(&at) = own.get(i) {
        let tool = basename(&words[at].text);
        if at == program && (GATE_DATA_TOOLS.contains(&tool) || READ_ONLY_TOOLS.contains(&tool)) {
            break;
        }
        if at == program && (SCRIPT_RUNNERS.contains(&tool) || SHELLS.contains(&tool)) {
            if at != primary {
                starts.push(at);
            }
            if script_args::has_script(tool, &own_words(&words[at + 1..])) {
                return at;
            }
            // Inline code and modules keep the conservative suffix scan.
            if at != primary { break; }
        }
        if at == program && matches!(tool, "timeout" | "nice" | "watch" | "doas" | "xargs") {
            // Use the same option values and timeout duration as the read
            // rules. Reuse one argv for a stack of launchers.
            let args = argv.get_or_insert_with(|| own_texts(words));
            if let Some((_, rest)) = crate::policy::read_only_rules::unwrap_wrapper(tool, &args[i + 1..]) {
                i = own.len() - rest.len() - 1;
                program = own[i];
                continue;
            }
        }
        if matches!(tool, "env" | "sudo" | "exec" | "time" | "command" | "builtin" | "nohup") {
            i += command_position(words, &own[i..]);
            let Some(&child) = own.get(i) else { break };
            program = child;
            if words[child].text.contains('/') && !words[child].dynamic {
                starts.push(child);
            }
        } else {
            i += 1;
        }
    }
    words.len()
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

// Includes BSD env's -P search path. The split-string reader and the
// primary command cursor must skip the same values.
const ENV_VALUE_OPTIONS: &str = "uCSaP";

/// Whether a wrapper option consumes another word and whether it changes
/// the child's directory. Stop at the first letter that takes a value:
/// later letters are data, even when they resemble another option.
fn wrapper_option(tool: &str, option: &str) -> (bool, Standing) {
    if !matches!(tool, "env" | "sudo") {
        return (tool == "exec" && option == "-a", Standing::Known);
    }
    if let Some(long) = option.strip_prefix("--") {
        let key = long.split('=').next().unwrap_or("");
        if tool == "sudo" && key == "chroot" {
            return (!long.contains('='), Standing::ChangedRoot);
        }
        let value = key == "chdir" || match tool {
            "env" => matches!(key, "unset" | "argv0" | "split-string"),
            _ => matches!(key, "user" | "group" | "prompt" | "close-from" | "host" | "role" | "type" | "other-user" | "command-timeout"),
        };
        // A split option still present after expand_env was unresolved.
        // It can change the folder for a separately visible suffix.
        let uncertain = key == "chdir" || (tool == "env" && key == "split-string");
        return (value && !long.contains('='), if uncertain { Standing::Unknown } else { Standing::Known });
    }
    let (values, directory) = if tool == "env" { (ENV_VALUE_OPTIONS, 'C') } else { ("ugpCDhrtUTR", 'D') };
    for (index, letter) in option.char_indices().skip(1) {
        if values.contains(letter) {
            let change = if letter == 'R' { Standing::ChangedRoot }
                else if letter == directory || (tool == "env" && letter == 'S') { Standing::Unknown }
                else { Standing::Known };
            return (index + 1 == option.len(), change);
        }
    }
    (false, Standing::Known)
}

/// Only inspect wrapper options before the program, never its arguments.
fn wrapper_folder(prefix: &[String]) -> Standing {
    let mut at = 0;
    let mut folder = Standing::Known;
    while let Some(word) = prefix.get(at) {
        at += 1;
        if is_assignment(word) { continue; }
        let tool = basename(word);
        if GATE_DATA_TOOLS.contains(&tool) || READ_ONLY_TOOLS.contains(&tool) { break; }
        if !matches!(tool, "env" | "sudo" | "exec") { continue; }
        while let Some(option) = prefix.get(at).filter(|s| s.starts_with('-')) {
            let (value, changes) = wrapper_option(tool, option);
            folder = folder.max(changes);
            at += 1 + usize::from(value);
            if option == "--" { break; }
        }
    }
    folder
}

impl Cmd {
    fn parent_folder(&self) -> Standing {
        self.around.iter().fold(Standing::Known, |folder, outer| {
            folder.max(wrapper_folder(&outer.words))
        })
    }

    fn wrapper_folder(&self) -> Standing {
        self.parent_folder().max(wrapper_folder(&self.prefix))
    }

    fn scripts(&self) -> impl Iterator<Item = (String, Standing)> {
        use script_args::ScriptFile;
        let mut files = Vec::new();
        let tool = self.tool.as_str();
        if SHELLS.contains(&tool) || SCRIPT_RUNNERS.contains(&tool) {
            let args = own_words(&self.args);
            files = script_files(tool, &args, &self.input);
            if args.len() != self.words.len() {
                files.extend(script_files(tool, &self.words, &self.input));
            }
        } else if matches!(tool, "source" | ".") {
            if let Some(w) = self.words.first().filter(|w| !w.dynamic) {
                files.push(ScriptFile::Operand(w.text.clone()));
            }
        }
        // The top-level path scan sees the wrapper, not its child.
        if (self.behind.is_empty() || self.wrapper_child) && self.program.contains('/') && (self.wrapper_folder() != Standing::Known
            || self.prefix.iter().any(|word| basename(word) == "env") && !self.program.contains(['$', '`'])) {
            files.push(ScriptFile::Operand(self.program.clone()));
        }
        // An enclosing shell can itself have been launched in another
        // folder. The immediate wrapper starts after redirection.
        let parent = self.parent_folder();
        let child = parent.max(wrapper_folder(&self.prefix));
        files.into_iter().filter_map(move |file| match file {
            ScriptFile::Operand(path) if child != Standing::Known || looks_like_file(&path) => Some((path, child)),
            ScriptFile::Operand(_) => None,
            // The redirect itself identifies a file, even without an extension.
            ScriptFile::Redirect(path) => Some((path, parent)),
        })
    }
}

/// Refuse before consulting a same-named local file. A wrapper affects
/// only its child, not a later independent command in the parent shell.
pub(super) fn wrapper_path_refusal(command: &str) -> Option<&'static str> {
    let mut relative = false;
    // Keep the original body boundaries. Extra interpreter candidates can
    // split an outward tool's arguments, so check script paths as well.
    for c in simple_commands(command, 0).into_iter().chain(script_commands(command)) {
        match c.wrapper_folder() {
            Standing::Known => continue,
            Standing::ChangedRoot => return Some("NOT RUN: the command changes its filesystem root. Even absolute paths can name different files. Issue it without the wrapper."),
            Standing::Unknown => {}
        }
        let mut bodies = OutwardBodies::default();
        if matches!(c.tool.as_str(), "gh" | "curl") {
            let _ = extract_one(&c.tool, &c.words, &mut bodies);
        }
        relative |= bodies.files.iter().any(|path| !is_fixed_path(path))
            || (!c.shell_argument && c.scripts().any(|(path, folder)| folder != Standing::Known && !is_fixed_path(&path)));
    }
    relative.then_some("NOT RUN: a wrapper changes the working directory. Give the body file or script by its absolute path.")
}

/// The basename of a command word: `/opt/homebrew/bin/gh` → `gh`.
fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Read exemptions trust bare names and exact Unix system-tool paths, never
/// arbitrary executables whose basename happens to name a filter.
fn read_program_name(program: &str) -> Option<&str> {
    if !program.contains('/') {
        return Some(program);
    }
    if cfg!(unix) {
        return program.strip_prefix("/bin/").or_else(|| program.strip_prefix("/usr/bin/"))
            .filter(|name| !name.contains('/'));
    }
    None
}

const OUTWARD_TOOLS: &[&str] = &["gh", "curl"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];
const MAX_NESTING: usize = 4;

/// One simple command found in a command line. `opaque` marks a shell that
/// runs a script bot-hq cannot read (a computed `-c` string, or stdin piped
/// from something other than a literal `echo`/`printf`/heredoc) — it might
/// publish anything, so it counts as outward.
#[derive(Debug, Clone)]
struct Cmd {
    tool: String,
    program: String,
    /// Selected by the launcher walk, even when another program precedes it.
    wrapper_child: bool,
    /// The broad scan still examines a shell name in a script's arguments
    /// for outward commands. It supplies no additional script path there.
    shell_argument: bool,
    // Keep the shorter reading too. What looks like the next program
    // may actually be an option value of this one.
    args: Vec<Word>,
    all_targets: Vec<String>,
    opaque: bool,
    /// See [`RunCommand::prefix`].
    prefix: Vec<String>,
    /// See [`RunCommand::prefix_and_targets`].
    prefix_and_targets: Vec<String>,
    /// See [`RunCommand::words`].
    words: Vec<Word>,
    /// See [`RunCommand::behind`].
    behind: Vec<String>,
    /// See [`RunCommand::chain`].
    chain: usize,
    /// See [`RunCommand::around`].
    around: Vec<Around>,
    /// Every file its simple command opens for reading (`<file`), before its
    /// words or behind them. Which one is its stdin is not told apart: the
    /// number of `3<file` is not kept.
    input: Vec<Word>,
}

/// A shell (`sh -c`, `eval`, `ssh`, a quoted command of `parallel`) that a
/// command runs in, as the line starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Around {
    /// The words of its simple command in front of it: assignments, `env -C
    /// x`, `xargs -I%`, `find . -execdir`.
    pub words: Vec<String>,
    /// The commands of its script have a [`RunCommand::chain`] above this,
    /// and every command before it has none above.
    pub floor: usize,
    /// The [`RunCommand::chain`] it is started in.
    pub chain: usize,
    /// What it hands its script to.
    pub kind: ShellKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellKind {
    /// `eval`: no shell of its own, so what the script changes stays changed.
    Same,
    /// A child: what the script changes ends with it.
    Child,
    /// `ssh`: another machine, which inherits nothing.
    Remote,
}

/// Every simple command `command` runs, as `(tool, args)`, looking through:
/// command substitutions in ANY word (`URL=$(gh pr create …)`); grouping and
/// keywords; every word naming an outward tool or a shell at ANY position —
/// so `timeout 30 gh …`, `xargs -I{} gh …`, `find … -exec gh … \;` and
/// unknown wrappers are caught without a wrapper table (a command's args end
/// where the next such word starts); `sh -c "…"`, `eval …` and
/// `ssh host '…'` strings; and a shell's stdin script — its own heredoc or
/// herestring, or a literal `cat <<EOF` / `echo` / `printf` piped into it.
fn simple_commands(command: &str, depth: usize) -> Vec<Cmd> {
    chained_commands(command, depth, &mut Walk::default(), &[])
}

fn script_commands(command: &str) -> Vec<Cmd> {
    chained_commands(command, 0, &mut Walk { pin_scripts: true, ..Walk::default() }, &[])
}

/// What one walk over a line and the scripts in it counts and collects.
#[derive(Default)]
struct Walk {
    /// Extra interpreter candidates belong only to script selection.
    pin_scripts: bool,
    /// The number the last `&&` chain got.
    last_chain: usize,
    /// Every file a redirection may write: one in front of its command, behind
    /// a group (`{ …; } >f`) or alone empties it as well.
    written: Vec<String>,
}

impl Walk {
    fn next_chain(&mut self) -> usize {
        self.last_chain += 1;
        self.last_chain
    }
}

/// What a shell without `&>` (dash, a plain POSIX `sh`) runs behind it: to that
/// one the `&` ends the command, the redirection stands alone, and the words
/// behind its target, up to the next such `&`, are a command of their own,
/// unless they begin with an option. No word is in two of them.
fn read_without_both_outputs(seg: &Segment) -> Vec<Segment> {
    let mut pieces = seg.words.split(Word::is_both_outputs);
    let left = pieces.clone().count() - 1;
    pieces.next();
    pieces
        .enumerate()
        .filter_map(|(at, piece)| Some((at + 1 == left, piece.get(1..)?)))
        .filter(|(_, rest)| own_words(rest).first().is_some_and(|first| !first.text.starts_with('-')))
        .map(|(last, rest)| Segment {
            words: rest.to_vec(),
            end: if last { seg.end } else { SegmentEnd::Background },
            ..Segment::default()
        })
        .collect()
}

/// [`simple_commands`] in the shells `around`, as a part of `walk`.
fn chained_commands(command: &str, depth: usize, walk: &mut Walk, around: &[Around]) -> Vec<Cmd> {
    let segs = segments(command);
    for words in segs.iter().map(|seg| &seg.words) {
        // `>&2` names no file.
        let writes = |w: &Word| w.op && w.operator_width() > 1 && (w.text.starts_with('>') || w.is_both_outputs());
        let targets = (0..words.len()).filter(|&at| writes(&words[at])).filter_map(|at| words.get(at + 1));
        walk.written.extend(targets.map(|target| target.text.clone()));
    }
    let mut out = Vec::new();
    let mut chain = walk.next_chain();
    let readings = segs.iter().enumerate().flat_map(|(idx, seg)| {
        std::iter::once((idx, std::borrow::Cow::Borrowed(seg)))
            .chain(read_without_both_outputs(seg).into_iter().map(move |rest| (idx, std::borrow::Cow::Owned(rest))))
    });
    for (idx, mut seg) in readings {
        let unresolved = command_sources::expand_env(&mut seg, walk.pin_scripts);
        let seg = seg.as_ref();
        let words = &seg.words;
        // Behind `||` a command may be skipped, and what follows its `&&` runs
        // all the same: it has a number of its own.
        if seg.behind_or {
            chain = walk.next_chain();
        }
        // A part of a pipe can run in a shell of its own.
        let own_chain = chain;
        if seg.behind_or || seg.end != SegmentEnd::And || seg.piped_from_prev || words.iter().any(Word::is_both_outputs) {
            chain = walk.next_chain();
        }
        if words.is_empty() {
            continue;
        }
        // Substitutions run first, wherever they sit — even in an assignment.
        if depth < MAX_NESTING {
            for w in words.iter().filter(|w| w.dynamic) {
                for inner in substitution_bodies(&w.text) {
                    out.extend(chained_commands(&inner, depth + 1, walk, around));
                }
            }
        }
        // Where commands start: the primary command, plus every later word
        // that names an outward tool, a shell, `eval` or `ssh`.
        let primary = skips_to_command(words);
        let mut starts: Vec<usize> = Vec::new();
        if primary < words.len() {
            starts.push(primary);
        }
        // Keep the launcher's selections distinct from shell and outward
        // names found by the conservative scan below. The cursor advances
        // in word order, so the selected indices are already sorted.
        let mut children = Vec::new();
        let argument_boundary = if walk.pin_scripts {
            script_boundary(words, primary, &mut children)
        } else {
            words.len()
        };
        starts.extend_from_slice(&children);
        // Every word, not only those after `primary`: a mis-read wrapper flag
        // must not hide the command word it swallowed (EYES 7cc26d55).
        for (k, w) in words[..argument_boundary].iter().enumerate() {
            if w.op || k == primary || (k > 0 && words[k - 1].op && words[k - 1].operator_width() > 1) {
                continue;
            }
            let b = basename(&w.text);
            if OUTWARD_TOOLS.contains(&b) || SHELLS.contains(&b) || matches!(b, "eval" | "ssh") {
                starts.push(k);
            }
        }
        // Wrappers can receive their entire command through an input.
        let mut unknown = unresolved.is_some();
        if starts.is_empty() { starts.extend(unresolved); }
        for name in ["parallel", "xargs"] {
            let Some(k) = command_sources::wrapper(words, primary, name) else { continue };
            if k > argument_boundary { continue; }
            let args = &words[k + 1..];
            let prefix = own_texts(&words[..=k]);
            let (scripts, opaque) = match name {
                "parallel" => command_sources::parallel_scripts(seg, k, idx, &segs),
                _ => (vec![], command_sources::xargs_program(args)),
            };
            unknown |= opaque || (depth >= MAX_NESTING && !scripts.is_empty());
            if unknown && starts.is_empty() { starts.push(k); }
            if depth < MAX_NESTING && !scripts.is_empty() {
                let shell = Around { words: prefix, floor: walk.last_chain, chain: own_chain, kind: ShellKind::Child };
                let around = [around, &[shell]].concat();
                for script in scripts {
                    out.extend(chained_commands(&script, depth + 1, walk, &around));
                }
            }
        }
        starts.sort_unstable();
        starts.dedup();
        // A long run of SSH-looking operands must not recursively expand
        // every overlapping suffix. The first full reading covers the rest.
        let mut read_ssh_suffix = false;
        for (n, &k) in starts.iter().enumerate() {
            let end = starts.get(n + 1).copied().unwrap_or(words.len());
            let tool = basename(&words[k].text).to_string();
            let args: Vec<Word> = words[k + 1..end].to_vec();
            let mut opaque = unknown && n == 0;
            let within = |floor: usize, kind: ShellKind| {
                [around, &[Around { words: own_texts(&words[..k]), floor, chain: own_chain, kind }]].concat()
            };
            if depth < MAX_NESTING {
                match tool.as_str() {
                    t if SHELLS.contains(&t) => {
                        let short = shell_script(t, &args, seg, idx, &segs);
                        let full = (end < words.len()).then(|| shell_script(t, &words[k + 1..], seg, idx, &segs));
                        for input in std::iter::once(&short).chain(full.as_ref().filter(|v| **v != short)) {
                            match input {
                                ShellScript::Text(script) => out.extend(chained_commands(script, depth + 1, walk, &within(walk.last_chain, ShellKind::Child))),
                                ShellScript::Opaque => opaque = true,
                                ShellScript::None => {}
                            }
                        }
                    }
                    "eval" => {
                        if args.iter().any(|w| w.dynamic) {
                            opaque = true;
                        } else {
                            let s = own_words(&args).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
                            out.extend(chained_commands(&s, depth + 1, walk, &within(walk.last_chain, ShellKind::Same)));
                        }
                    }
                    "ssh" => {
                        // Keep the old reading, but never drop the remote
                        // program's own options (such as a push's force flag).
                        let own = own_words(&args);
                        let full = (!read_ssh_suffix && end < words.len()).then(|| own_words(&words[k + 1..]));
                        read_ssh_suffix = true;
                        let mut scripts = Vec::new();
                        for argv in std::iter::once(&own).chain(full.as_ref()) {
                            let tail = ssh_command(argv);
                            for omit_options in [true, false] {
                                let mut parts = Vec::new();
                                for word in tail.iter().filter(|w| !omit_options || !w.text.starts_with('-')) {
                                    if word.dynamic {
                                        opaque = true;
                                        parts.clear();
                                        break;
                                    }
                                    parts.push(word.text.as_str());
                                }
                                let script = parts.join(" ");
                                if !script.is_empty() && !scripts.contains(&script) {
                                    scripts.push(script);
                                }
                            }
                        }
                        for script in scripts {
                            out.extend(chained_commands(&script, depth + 1, walk, &within(walk.last_chain, ShellKind::Remote)));
                        }
                    }
                    _ => {}
                }
            }
            let shell_argument = !walk.pin_scripts && k > primary && SHELLS.contains(&tool.as_str())
                && SCRIPT_RUNNERS.contains(&basename(&words[primary].text))
                && words[primary..k].iter().all(Word::is_literal)
                && script_args::has_script(basename(&words[primary].text), &own_words(&words[primary + 1..k]));
            out.push(Cmd {
                tool,
                program: words[k].text.clone(),
                wrapper_child: children.binary_search(&k).is_ok(),
                shell_argument,
                args,
                all_targets: texts_and_targets(&words[k + 1..]),
                opaque,
                prefix: own_texts(&words[..k]),
                prefix_and_targets: texts_and_targets(&words[..k]),
                words: own_words(&words[k + 1..]),
                behind: own_texts(&words[primary.min(k)..k]),
                chain: own_chain,
                around: around.to_vec(),
                input: input_sources(seg, &segs).flat_map(|s| input_files(&s.words)).cloned().collect(),
            });
        }
    }
    out
}

/// Skip SSH options and exactly one destination. A value-taking letter
/// consumes the rest of its cluster or the next word. Only substitutions
/// in the remote words make the remote program itself dynamic.
fn ssh_command(mut words: &[Word]) -> &[Word] {
    while let Some((word, rest)) = words.split_first() {
        let text = word.text.as_str();
        if text == "--" {
            return rest.get(1..).unwrap_or_default();
        }
        if !text.starts_with('-') || text == "-" {
            return rest;
        }
        words = rest;
        if let Some(at) = text.find(|c| "BbcDEeFIiJLlmOoPpQRSWw".contains(c)) {
            if at + 1 == text.len() {
                words = words.get(1..).unwrap_or_default();
            }
        }
    }
    &[]
}

mod command_sources;
mod script_args;
use script_args::{script_files, shell_program, Program};

#[derive(PartialEq, Eq)]
enum ShellScript {
    /// The script is readable: parse it as commands.
    Text(String),
    /// The shell runs a script bot-hq cannot read.
    Opaque,
    /// No script from the command line (a script FILE, or an interactive shell).
    None,
}

/// What script a shell invocation runs, from its args and stdin: `-c STRING`;
/// else, with no script-file operand, stdin — a herestring, its own heredoc,
/// or a literal producer piped into it.
fn shell_script(tool: &str, args: &[Word], seg: &Segment, idx: usize, segs: &[Segment]) -> ShellScript {
    match shell_program(tool, &own_words(args), &mut Vec::new()) {
        Program::Text(Some(s)) if s.dynamic => ShellScript::Opaque,
        Program::Text(Some(s)) => ShellScript::Text(s.text.clone()),
        Program::Text(None) | Program::File(_) => ShellScript::None,
        Program::Input => stdin_script(seg, idx, segs),
    }
}

fn inline_input(seg: &Segment) -> Option<ShellScript> {
    let herestring = seg.words.iter().rposition(|w| w.op && w.text == "<<<");
    if let Some(h) = herestring.and_then(|at| seg.words.get(at + 1)) {
        return Some(if h.dynamic { ShellScript::Opaque } else { ShellScript::Text(h.text.clone()) });
    }
    (!seg.heredocs.is_empty()).then(|| ShellScript::Text(seg.heredocs.join("\n")))
}

fn stdin_script(seg: &Segment, idx: usize, segs: &[Segment]) -> ShellScript {
    if let Some(text) = inline_input(seg) {
        return text;
    }
    if seg.piped_from_prev {
        let Some(prev) = idx.checked_sub(1).and_then(|p| segs.get(p)) else {
            return ShellScript::Opaque;
        };
        let start = skips_to_command(&prev.words);
        let producer = prev.words.get(start).map(|w| basename(&w.text)).unwrap_or("");
        let rest = own_words(prev.words.get(start + 1..).unwrap_or_default());
        return match producer {
            "cat" if !prev.heredocs.is_empty() => ShellScript::Text(prev.heredocs.join("\n")),
            "echo" | "printf" if rest.iter().all(|w| !w.dynamic) => ShellScript::Text(
                rest.iter()
                    .filter(|w| !(producer == "echo" && w.text.starts_with('-')))
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => ShellScript::Opaque,
        };
    }
    input_sources(seg, segs).skip(1).find_map(inline_input).unwrap_or(ShellScript::None)
}

/// OUTWARD classifier: does the command line run `gh` or `curl` anywhere —
/// or a shell whose script cannot be read (see [`Cmd::opaque`])? `git push`
/// is deliberately absent: the pre-push hook owns it end to end.
pub(crate) fn is_outward(command: &str) -> bool {
    if crate::policy::gh_commands::standalone_help(command) {
        return false;
    }
    simple_commands(command, 0)
        .iter()
        .any(|c| c.opaque || (OUTWARD_TOOLS.contains(&c.tool.as_str()) && !is_gh_api_get(c)))
}

/// Is this simple command a `gh api` GET — a read that publishes nothing
/// (feedback #83)? gh's own rule: a request is a GET unless a field or body
/// flag (`-f`, `-F`, `--field`, `--raw-field`, `--input`) makes it a POST,
/// unless `-X GET` / `--method GET` says GET regardless; `graphql` is always a
/// POST (and can be a mutation); any other explicit method is a write; an
/// `X-HTTP-Method-Override` header may turn the request into one; a value the
/// shell computes could be any of these. Every doubt reads as "not a GET".
///
/// Flags are an exact allow-list, never "anything else is a switch" (EYES
/// d2f1cdc4): gh's parser splits combined short flags, so `-iXPOST` is `-i -X
/// POST` and `-iFbody=hi` is `-i -F body=hi` — a write that an unknown-flag
/// shrug once classed as a pure read. And a field read from a FILE (`-F
/// k=@path`, `--input path`) sends that file's contents to GitHub, so it is
/// never a read whatever the method.
///
/// One value the shell computes IS allowed: the ENDPOINT, when it is a
/// double-quoted word whose literal start is not a flag and cannot become
/// `graphql` — `gh api "repos/o/r/pulls/$n"` (s-8762e38a: such a read was
/// queued as a publish and summoned the reviewer). Double quotes keep it one
/// argument, so whatever `$n` holds, gh sees one endpoint under the same
/// method. An unquoted `$x` can word-split into `-X POST`, so it stays out;
/// so does any expansion in a flag's value. The endpoint is a URL path, never
/// a body: nothing the variable holds leaves the machine as content.
///
/// Behind `xargs` or `parallel` no call is one: a method or a field can come
/// with the words they add ([`gets_more_words`]).
fn is_gh_api_get(c: &Cmd) -> bool {
    gh_api_get(c).is_some()
}

/// Whether `xargs` or `parallel` starts this command, or a shell it runs in,
/// and so gives it words that the line does not show.
fn gets_more_words(c: &Cmd) -> bool {
    let adds = |words: &[String]| {
        let mut words = words.iter().map(|w| basename(w)).skip_while(|w| w.contains('='));
        let first = words.next().unwrap_or_default();
        !GATE_DATA_TOOLS.contains(&first) && std::iter::once(first).chain(words).any(|w| matches!(w, "xargs" | "parallel"))
    };
    adds(&c.behind) || c.around.iter().any(|shell| adds(&shell.words))
}

/// What a `gh api` GET holds beside its endpoint, for a caller that allows
/// less than every read (`policy::read_only_rules`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GhApiGet {
    /// The endpoint as written.
    pub endpoint: String,
    /// A second word that is no option.
    pub more_words: bool,
    /// A field, which an explicit GET sends as a query parameter.
    pub fields: bool,
    /// `--hostname`: another server than the one gh is signed in to.
    pub other_host: bool,
    /// The names of the headers given, without their values.
    pub headers: Vec<String>,
    /// The answer's headers, or the whole exchange, are printed.
    pub prints_headers: bool,
}

/// [`is_gh_api_get`], with what the call holds.
fn gh_api_get(c: &Cmd) -> Option<GhApiGet> {
    if c.tool != "gh" || read_program_name(&c.program) != Some("gh") || c.opaque || gets_more_words(c) {
        return None;
    }
    // Not a redirection's target: gh is not given it.
    let short = own_words(&c.args);
    if short.len() != c.words.len() {
        gh_api_from_words(&short)?;
    }
    gh_api_from_words(&c.words)
}

fn gh_api_from_words(own: &[Word]) -> Option<GhApiGet> {
    let args: Vec<&Word> = own.iter().collect();
    if args.first().map(|w| w.text.as_str()) != Some("api") {
        return None;
    }
    let args = &args[1..];
    // A wildcard/brace word can become --method/--field after this check.
    // This predicate also decides publication review outside read_gate.
    if args.iter().any(|w| w.unquoted_pattern) {
        return None;
    }
    let dynamic: Vec<usize> = (0..args.len()).filter(|&i| args[i].dynamic).collect();
    let dynamic_index = match dynamic.as_slice() {
        [] => None,
        [i] if quoted_endpoint_shape(args[*i]) => Some(*i),
        _ => return None,
    };
    let mut method: Option<String> = None;
    let mut found = GhApiGet::default();
    let mut endpoint: Option<(usize, &str)> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].text.as_str();
        let value_of = |i: &mut usize| -> Option<String> {
            // `--flag=value` or `--flag value`; `-Xvalue` or `-X value`.
            if let Some((_, v)) = a.split_once('=').filter(|_| a.starts_with("--")) {
                return Some(v.to_string());
            }
            if a.len() > 2 && !a.starts_with("--") {
                return Some(a[2..].to_string());
            }
            *i += 1;
            args.get(*i).map(|w| w.text.clone())
        };
        if a == "-X" || a == "--method" || a.starts_with("-X") || a.starts_with("--method=") {
            match value_of(&mut i) {
                Some(m) => method = Some(m.to_ascii_uppercase()),
                None => return None,
            }
        } else if a == "--input" || a.starts_with("--input=") {
            // A body read from a file (or stdin): a file's contents leave the
            // machine. Never a read.
            return None;
        } else if a == "--field" || a.starts_with("--field=") || (a.starts_with("-F") && !a.starts_with("--")) {
            // A typed field: `@path` sends a file's contents — never a read.
            let v = match value_of(&mut i) {
                Some(v) => v,
                None => return None,
            };
            if v.split_once('=').is_some_and(|(_, val)| val.starts_with('@')) {
                return None;
            }
            found.fields = true;
        } else if a == "--raw-field" || a.starts_with("--raw-field=") || (a.starts_with("-f") && !a.starts_with("--")) {
            // A literal field: a query parameter under an explicit GET.
            if value_of(&mut i).is_none() {
                return None;
            }
            found.fields = true;
        } else if a == "-H" || a == "--header" || a.starts_with("--header=") || (a.starts_with("-H") && a.len() > 2) {
            let v = match value_of(&mut i) {
                Some(v) => v,
                None => return None,
            };
            if v.to_ascii_lowercase().contains("x-http-method-override") {
                return None;
            }
            found.headers.push(v.split(':').next().unwrap_or_default().trim().to_string());
        } else if matches!(a, "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache" | "-p" | "--preview")
            || a.starts_with("--jq=") || a.starts_with("--template=") || a.starts_with("--hostname=")
            || a.starts_with("--cache=") || a.starts_with("--preview=")
        {
            // A value-taking flag that does not change the method.
            if !a.contains('=') {
                i += 1;
            }
            found.other_host |= a.starts_with("--hostname");
        } else if matches!(a, "-i" | "--include" | "--paginate" | "--silent" | "--verbose" | "--slurp") {
            // The known switches, exactly. Anything else that starts with a
            // dash — a combined short flag such as `-iXPOST`, a flag this
            // table does not know — is not a GET.
            found.prints_headers |= matches!(a, "-i" | "--include" | "--verbose");
        } else if a.starts_with('-') {
            return None;
        } else if endpoint.is_none() {
            endpoint = Some((i, a));
        } else {
            found.more_words = true;
        }
        i += 1;
    }
    let Some((endpoint_index, endpoint)) = endpoint else { return None };
    // The one computed word, if any, must be the endpoint itself — not a
    // flag's value the loop consumed, not a second positional.
    if dynamic_index.is_some_and(|d| d != endpoint_index) {
        return None;
    }
    if endpoint.trim_start_matches('/').eq_ignore_ascii_case("graphql") {
        return None;
    }
    match method.as_deref() {
        Some("GET") => {}
        Some(_) => return None,
        None if found.fields => return None,
        None => {}
    }
    found.endpoint = endpoint.to_string();
    Some(found)
}

/// May this computed word stand as a `gh api` endpoint (see
/// [`is_gh_api_get`])? Every expansion inside double quotes, a literal start
/// that is not empty and not a flag, and a start that `graphql` does not
/// begin with — `"gra$x"` could become `graphql`, `"repos/$o"` cannot.
fn quoted_endpoint_shape(w: &Word) -> bool {
    if w.unquoted_dynamic {
        return false;
    }
    let prefix = w.literal_prefix.trim_start_matches('/');
    !prefix.is_empty()
        && !w.literal_prefix.starts_with('-')
        && !"graphql".starts_with(&prefix.to_ascii_lowercase())
}

/// The folder a command line starts in when its FIRST command is a literal
/// `cd <absolute path> &&` (#213, #220): relative paths after it resolve
/// there. `None` for every other form: a relative or computed folder, `;` or
/// `||` instead of `&&`, a `cd` inside parentheses, a line with a part in the
/// background (`cd /x && a & b` runs `b` in the folder the line began in), or
/// a folder with a `..` in it, which the shell resolves by name and the file
/// system through a link's target.
///
/// Not seen: a script read with `source`, a function or an alias that changes
/// the folder, and `env -C`.
///
/// What follows a later `;` or `||` runs even when the `cd` failed, and then
/// in the session's folder. It cannot fail for a file bot-hq resolved there:
/// every caller reads the file through this folder, at the park and again at
/// the approval, and refuses or leaves it unpinned when it is not readable.
pub(crate) fn leading_folder(command: &str) -> Option<String> {
    let segs = segments(command.trim_start());
    let first = segs.first()?;
    let [cd, folder] = first.words.as_slice() else { return None };
    let literal = |w: &Word| !w.op && !w.dynamic && !w.unquoted_pattern;
    (literal(cd)
        && cd.text == "cd"
        && literal(folder)
        && std::path::Path::new(&folder.text).is_absolute()
        && !folder.text.split('/').any(|part| part == "..")
        && first.end == SegmentEnd::And
        && !segs.iter().any(|s| s.end == SegmentEnd::Background))
    .then(|| folder.text.clone())
}

/// Where the shell stands, as far as bot-hq can follow it, while it walks a
/// line's commands.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    /// In the session's folder, or in the line's [`leading_folder`].
    Known,
    /// After any other `cd` or `pushd`.
    Unknown,
    /// Strongest uncertainty: even absolute paths change their meaning.
    ChangedRoot,
}

impl Standing {
    /// The step over command `index`, a `cd` or `pushd`: the line's leading
    /// `cd` leaves the folder known, any other one does not.
    fn after_cd(self, index: usize, leading: bool) -> Self {
        if leading && index == 0 { self } else { Self::Unknown }
    }
}

/// A path no `cd` changes: absolute, or under the home folder.
fn is_fixed_path(path: &str) -> bool {
    std::path::Path::new(path).is_absolute() || path.starts_with('/') || path.starts_with("~/")
}

/// Whether `command` gives `HOME` another value anywhere, so that a `~/` path
/// in it may name another file than under bot-hq's own home folder. Read from
/// the text, quoted scripts included, and rather too often than too seldom.
/// Not seen: a file it sources, an `eval` that builds the name, and the forms
/// that name `HOME` without a `=` behind it (`for HOME in …`, `printf -v HOME`).
fn sets_home(command: &str) -> bool {
    let assigned = command.match_indices("HOME").any(|(at, name)| {
        let before = command[..at].chars().next_back();
        let rest = &command[at + name.len()..];
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '{'))
            && (rest.starts_with('=') || rest.starts_with("+="))
    });
    assigned
        || simple_commands(command, 0)
            .iter()
            .any(|c| matches!(c.tool.as_str(), "unset" | "read") && c.words.iter().any(|w| w.text == "HOME"))
}

/// The body files of `command` that a relative path names after a `cd` bot-hq
/// cannot follow, or a `~/` path on a line that sets `HOME`. The file bot-hq
/// would read is not surely the one that publishes, so the caller refuses the
/// publish and names the way out.
pub(crate) fn body_files_out_of_reach(command: &str) -> Vec<String> {
    let leading = leading_folder(command).is_some();
    let own_home = !sets_home(command);
    let mut standing = Standing::Known;
    let mut out: Vec<String> = Vec::new();
    for (index, c) in simple_commands(command.trim_start(), 0).iter().enumerate() {
        match c.tool.as_str() {
            "cd" | "pushd" => standing = standing.after_cd(index, leading),
            "gh" | "curl" if standing == Standing::Unknown || !own_home || c.wrapper_folder() != Standing::Known => {
                let standing = standing.max(c.wrapper_folder());
                // A form the extractor refuses is refused by its own caller.
                let mut bodies = OutwardBodies::default();
                let _ = extract_one(&c.tool, &c.words, &mut bodies);
                out.extend(bodies.files.into_iter().filter(|f| {
                    if standing == Standing::ChangedRoot { true }
                    else if f.starts_with("~/") { !own_home } else { standing == Standing::Unknown && !is_fixed_path(f) }
                }));
            }
            _ => {}
        }
    }
    out.dedup();
    out
}

/// A program of the operating system, named by its full path: not a script
/// whose text the approver needs to be told about.
pub(crate) fn is_system_program(path: &str) -> bool {
    cfg!(unix)
        && ["/bin/", "/sbin/", "/usr/bin/", "/usr/sbin/"]
            .iter()
            .any(|dir| path.strip_prefix(dir).is_some_and(|name| !name.is_empty() && !name.contains('/')))
}

/// Interpreters whose first positional argument is a script FILE to run.
const SCRIPT_RUNNERS: &[&str] = &["python", "python3", "node", "ruby", "perl", "php", "deno", "bun"];

fn looks_like_file(word: &str) -> bool {
    word.contains('/') || word.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// The local script files `command` RUNS, as written (feedback #55): `bash
/// X` / `sh X` (and the other shells), `python3 X` and the like, `source X` /
/// `. X`, and a path executed directly (`./deploy.sh`, `/tmp/check.sh`,
/// `~/bin/x`). Only a literal word that looks like a file — a slash or an
/// extension — counts as an operand. A redirect names a file by itself.
/// `bash -c '…'`, `python3 -c`, `python3 -m mod`, a
/// script piped in and a bare command name do not; one read with `<` does.
/// Flags before the script are skipped (`bash -x X`, `bash -o pipefail X`;
/// [`script_files`]). Each is hashed when the gate
/// parks and re-hashed at approval, like a publish's body files, so the user
/// approves the script as it was, not whatever the path holds later.
///
/// Split into the scripts whose path bot-hq can resolve and those it cannot.
/// It can: an absolute path anywhere, a `~/` one on a line that does not set
/// `HOME` ([`sets_home`]), and a relative one before any
/// `cd` or after the line's [`leading_folder`] alone. A relative script after
/// any other `cd` resolves against a directory only the command knows, so it
/// is never pinned (EYES: `cd sub && ./run.sh` could otherwise pin a
/// root-level `run.sh` and miss an edit to `sub/run.sh`). A path named on both
/// sides of such a `cd` stands in both lists: they are two files.
pub(crate) fn executed_scripts_split(command: &str) -> (Vec<String>, Vec<String>) {
    let mut out: Vec<String> = Vec::new();
    let mut after_cd: Vec<String> = Vec::new();
    let command = command.trim_start();
    let leading = leading_folder(command).is_some();
    let own_home = !sets_home(command);
    let mut note = |standing: Standing, path: &str| {
        let known = standing != Standing::ChangedRoot &&
            if path.starts_with("~/") { own_home } else { standing == Standing::Known || is_fixed_path(path) };
        let sink = if known { &mut out } else { &mut after_cd };
        if !sink.iter().any(|s| s == path) {
            sink.push(path.to_string());
        }
    };
    let mut standing = Standing::Known;
    for (index, c) in script_commands(command).into_iter().enumerate() {
        if c.tool == "cd" || c.tool == "pushd" {
            standing = standing.after_cd(index, leading);
            continue;
        }
        for (path, wrapper) in c.scripts() {
            note(standing.max(wrapper), &path);
        }
    }
    // Directly executed paths: a command word with a slash (`./x.sh`,
    // `/tmp/x.sh`, `~/bin/x`) at the start of a segment or after `&&`/`;`/`|`.
    // A `cd` bot-hq cannot follow puts the relative ones after it out of reach.
    let mut standing = Standing::Known;
    for (index, seg) in segments(command).into_iter().enumerate() {
        let own = own_words(&seg.words);
        let Some(head) = own.iter().find(|w| !w.text.contains('=')) else { continue };
        if head.text == "cd" || head.text == "pushd" {
            standing = standing.after_cd(index, leading);
            continue;
        }
        if head.dynamic {
            continue;
        }
        let t = head.text.as_str();
        if t.starts_with("./") || t.starts_with('/') || t.starts_with("~/") || t.starts_with("../") {
            note(standing, t);
        }
    }
    (out, after_cd)
}

/// Of the letters behind a shell's `-` or `+`: those that are options, and how
/// many of the words that follow are their values. bash and dash take one for
/// each `o` (bash for each `O` too) wherever it stands (`-oe pipefail`); zsh and
/// ksh read the rest of the word as the value of `o`, or the next word when
/// nothing is left (`-opipefail`, `-eo pipefail`).
fn shell_letters<'a>(tool: &str, letters: &'a str) -> (&'a str, usize) {
    if matches!(tool, "zsh" | "ksh") {
        return match letters.split_once('o') {
            Some((before, value)) => (before, usize::from(value.is_empty())),
            None => (letters, 0),
        };
    }
    (letters, letters.matches(['o', 'O']).count())
}

/// Is `command` a pure `gh api` READ (feedback #83, the user's standing
/// decision of 2026-10-12): ONE `gh api` GET, piped at most into the
/// read-only filters, including agent-shell rg — no continuation, no redirection, no
/// shell, nothing the shell computes? Such a command runs without approval
/// whatever the Tool Gate keyword list says (`tool_gate::match_keyword`).
pub(crate) fn is_gh_api_read(command: &str) -> bool {
    gh_api_read(command).is_some()
}

/// [`is_gh_api_read`], with what the call holds.
pub(crate) fn gh_api_read(command: &str) -> Option<GhApiGet> {
    single_read_command_in(command, true).ok()?;
    let cmds = simple_commands(command, 0);
    let read = gh_api_get(cmds.first()?)?;
    cmds[1..]
        .iter()
        .all(|c| read_program_name(&c.program).is_some_and(|name| READ_FILTERS.contains(&name)) && !c.opaque)
        .then_some(read)
}

/// The file `command` writes TEXT into without running anything (feedback
/// #83, item 4): one `echo` / `printf` / `cat`-heredoc, redirected with `>`
/// or `>>` to a literal path, with no continuation, no pipe and nothing the
/// shell computes. The approval card then says the text is written, not run
/// — a `printf` that assembled a production `psql -h …` line into a script
/// once cost the user an approval that decided nothing. `None` for anything
/// else (a cut on the side of silence, never a wrong "only writes").
pub(crate) fn text_only_write_target(command: &str) -> Option<String> {
    if command.lines().count() > 1 && !command.contains("<<") {
        return None;
    }
    let segs = segments(command);
    // One command: a heredoc's body lines leave an empty trailing segment.
    let segs: Vec<&Segment> = segs.iter().filter(|s| !s.words.is_empty()).collect();
    let [seg] = segs.as_slice() else { return None };
    if seg.words.iter().any(|w| w.dynamic) {
        return None;
    }
    let head = basename(&seg.words.first()?.text);
    let producer = match head {
        "echo" | "printf" => true,
        "cat" => !seg.heredocs.is_empty(),
        _ => false,
    };
    if !producer {
        return None;
    }
    // Exactly one redirection, `>` or `>>`, to a literal file; the only other
    // operators allowed are the heredoc's own (`<<`, `<<-`).
    let ops: Vec<(usize, &Word)> = seg
        .words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.op && (!w.text.starts_with("<<") || w.text.starts_with("<<<")))
        .collect();
    let [(at, op)] = ops.as_slice() else { return None };
    if op.text != ">" && op.text != ">>" {
        return None;
    }
    let target = seg.words.get(at + 1)?;
    if target.op || target.dynamic || target.text.starts_with('&') || target.text.starts_with("/dev/") {
        return None;
    }
    Some(target.text.clone())
}

/// The content an outward command publishes: body FILES (paths as written,
/// resolved by the caller) and INLINE strings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OutwardBodies {
    pub files: Vec<String>,
    pub inline: Vec<String>,
}

impl OutwardBodies {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.inline.is_empty()
    }
}

/// How one VALUE-TAKING flag's value is published. A flag absent from a
/// table is a boolean: it never consumes the next word (gh's `-c` takes a
/// value on `issue close` and none on `pr review` — one shared table would
/// swallow the `-b` that follows it).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carries {
    /// The value is a path whose CONTENT publishes (`--body-file`).
    File,
    /// The value itself publishes (`--body`, `--title`).
    Inline,
    /// `gh api -F k=v`: `v` inline, or `@path` → a file.
    FieldTyped,
    /// `gh api -f k=v`: `v` inline, literally (no `@` expansion).
    FieldRaw,
    /// `curl -d v`: `v` inline, or `@path` → a file.
    CurlData,
    /// `curl --data-raw v`: `v` inline, literally.
    CurlRaw,
    /// `curl --data-urlencode v`: `content`, `=content`, `name=content`
    /// inline; `@file` / `name@file` → a file.
    CurlUrlencode,
    /// `curl -F k=v`: `v` inline, or `@path` / `<path` → a file.
    CurlForm,
    /// Takes a value that is not published (`--repo`, `-H`, `--jq`).
    Skip,
}

type FlagTable = (Vec<(&'static str, Carries)>, Vec<(&'static str, &'static str)>);

const FILL: &str = "publishes commit messages the reviewer has not read — pass --title and --body-file instead";
const TEMPLATE: &str = "publishes a template body the reviewer has not read — pass --body-file instead";

/// The value-taking flags of one `gh <group> <sub>` / `curl` invocation, and
/// the flags whose published content cannot be read up front (refused, with
/// the reason). Checked against gh 2.x's flag sets per subcommand.
fn flag_table(tool: &str, group: &str, sub: &str) -> FlagTable {
    use Carries::*;
    let repo = [("--repo", Skip), ("-R", Skip)];
    let body = [("--body", Inline), ("-b", Inline), ("--body-file", File), ("-F", File)];
    let mut flags: Vec<(&'static str, Carries)> = repo.to_vec();
    let mut refused: Vec<(&'static str, &'static str)> = Vec::new();
    match (tool, group, sub) {
        ("gh", "issue", "create") | ("gh", "pr", "create") => {
            flags.extend(body);
            flags.extend([
                ("--title", Inline), ("-t", Inline), ("--recover", File),
                ("--assignee", Skip), ("-a", Skip), ("--label", Skip), ("-l", Skip),
                ("--milestone", Skip), ("-m", Skip), ("--project", Skip), ("-p", Skip),
                ("--base", Skip), ("-B", Skip), ("--head", Skip), ("-H", Skip),
                ("--reviewer", Skip), ("-r", Skip),
            ]);
            refused.extend([("--template", TEMPLATE), ("-T", TEMPLATE)]);
            if group == "pr" {
                refused.extend([("--fill", FILL), ("--fill-first", FILL), ("--fill-verbose", FILL), ("-f", FILL)]);
            }
        }
        ("gh", "issue" | "pr", "edit") => {
            flags.extend(body);
            flags.extend([
                ("--title", Inline), ("-t", Inline), ("--milestone", Skip), ("-m", Skip),
                ("--base", Skip), ("-B", Skip),
                ("--add-assignee", Skip), ("--remove-assignee", Skip), ("--add-label", Skip),
                ("--remove-label", Skip), ("--add-project", Skip), ("--remove-project", Skip),
                ("--add-reviewer", Skip), ("--remove-reviewer", Skip),
            ]);
        }
        ("gh", "issue" | "pr", "comment") | ("gh", "pr", "review") => flags.extend(body),
        ("gh", "pr", "merge") => {
            flags.extend(body);
            flags.extend([
                ("--subject", Inline), ("-t", Inline), ("--author-email", Skip), ("-A", Skip),
                ("--match-head-commit", Skip),
            ]);
        }
        ("gh", "issue" | "pr", "close" | "reopen") => {
            flags.extend([("--comment", Inline), ("-c", Inline), ("--reason", Skip), ("-r", Skip)]);
        }
        ("gh", "release", "create" | "edit") => {
            flags.extend([
                ("--notes", Inline), ("-n", Inline), ("--notes-file", File), ("-F", File),
                ("--title", Inline), ("-t", Inline), ("--target", Skip), ("--tag", Skip),
                ("--discussion-category", Skip), ("--notes-start-tag", Skip),
            ]);
            refused.push(("--notes-from-tag", "publishes a tag message the reviewer has not read — pass --notes-file instead"));
        }
        ("gh", "api", _) => {
            flags.extend([
                ("--input", File), ("-F", FieldTyped), ("--field", FieldTyped),
                ("-f", FieldRaw), ("--raw-field", FieldRaw),
                ("-X", Skip), ("--method", Skip), ("-H", Skip), ("--header", Skip),
                ("-q", Skip), ("--jq", Skip), ("-t", Skip), ("--template", Skip),
                ("-p", Skip), ("--preview", Skip), ("--hostname", Skip), ("--cache", Skip),
            ]);
        }
        ("gh", "gist", _) => {
            flags.extend([
                ("--desc", Inline), ("-d", Inline), ("--add", File), ("-a", File),
                ("--filename", Skip), ("-f", Skip), ("--remove", Skip), ("-r", Skip),
            ]);
        }
        ("curl", _, _) => {
            flags = vec![
                ("-d", CurlData), ("--data", CurlData), ("--data-ascii", CurlData),
                ("--data-binary", CurlData), ("--data-urlencode", CurlUrlencode), ("--json", CurlData),
                ("--data-raw", CurlRaw), ("--form-string", CurlRaw),
                ("-F", CurlForm), ("--form", CurlForm), ("-T", File), ("--upload-file", File),
                ("-b", Skip), ("--cookie", Skip), ("-c", Skip), ("--cookie-jar", Skip),
                ("-H", Skip), ("--header", Skip), ("-X", Skip), ("--request", Skip),
                ("-u", Skip), ("--user", Skip), ("-o", Skip), ("--output", Skip),
                ("-A", Skip), ("--user-agent", Skip), ("-e", Skip), ("--referer", Skip),
                ("-m", Skip), ("--max-time", Skip), ("-w", Skip), ("--write-out", Skip),
                ("-K", Skip), ("--config", Skip), ("-x", Skip), ("--proxy", Skip),
            ];
        }
        _ => {}
    }
    (flags, refused)
}

/// A value the reviewer cannot read ahead: stdin.
fn is_stdin(path: &str) -> bool {
    matches!(path, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")
}

/// Tools that only READ the files they name — a body file one of them
/// mentions in the same command line is not being rewritten under review.
const READ_ONLY_TOOLS: &[&str] = &[
    "cat", "wc", "head", "tail", "grep", "rg", "ls", "stat", "md5", "md5sum", "shasum",
    "sha256sum", "diff", "test", "[", "file", "echo", "printf", "true", "less", "bat",
];

/// The content every outward simple command in `command` publishes, or the
/// reason it cannot be known before the run (a mandatory read refuses the park).
pub(crate) fn extract(command: &str) -> Result<OutwardBodies, String> {
    extract_with_cause(command).map_err(|(_, refusal)| refusal)
}

// Keep the card's explanation independent of the refusal's wording. Only
// fixed text goes into this warning, never a shell value or a file name.
type ExtractionError = (&'static str, String);

pub(super) fn unknown_body_reason(command: &str) -> Option<&'static str> {
    extract_with_cause(command).err().map(|(cause, _)| cause)
}

fn extract_with_cause(command: &str) -> Result<OutwardBodies, ExtractionError> {
    let mut walk = Walk::default();
    let commands = chained_commands(command, 0, &mut walk, &[]);
    let mut out = OutwardBodies::default();
    // Paths a NON-outward simple command may write: every redirection target,
    // and every argument of a tool not known to be read-only. Shell wrappers
    // (`bash -c "…"`, `eval`) are skipped — their inner commands are analysed
    // on their own.
    // With the program an argument was given to: only of a redirection does
    // bot-hq know that it writes (#175).
    let mut written: Vec<(String, Option<&str>)> = walk.written.into_iter().map(|file| (file, None)).collect();
    for Cmd { tool, args, words, .. } in &commands {
        if matches!(tool.as_str(), "gh" | "curl") {
            // Compare argument words on both sides. Redirections occupy
            // tokens in args but never in words. Preserve file checks too:
            // the short reading can name a file refused only at open time.
            let mut short = OutwardBodies::default();
            if own_positions(args).len() < words.len() {
                extract_one(tool, args, &mut short)?;
            }
            let first = out.files.len();
            extract_one(tool, words, &mut out)?;
            if !out.files[first..].starts_with(&short.files) {
                return Err(("ambiguous body file", "the command has conflicting body file readings. Write the file path unambiguously.".into()));
            }
            continue;
        }
        if SHELLS.contains(&tool.as_str())
            || matches!(tool.as_str(), "eval" | "ssh")
            || READ_ONLY_TOOLS.contains(&tool.as_str())
        {
            continue;
        }
        // The wrapper itself is not a second writer of its child's body.
        written.extend(args.iter().filter(|w| !w.op).map(|w| (w.text.clone(), Some(tool.as_str()))));
    }
    // A body file this same command line writes (`cat > b.md <<EOF … && gh
    // … --body-file b.md`): the file on disk NOW is not what publishes.
    for file in &out.files {
        let name = basename(file);
        let same = |w: &str| {
            w == file || w == name || (!name.is_empty() && w.ends_with(&format!("/{name}")))
        };
        let given: Vec<Option<&str>> = written.iter().filter(|(w, _)| same(w)).map(|(_, program)| *program).collect();
        if given.contains(&None) {
            return Err(("the same command writes a body file", format!(
                "the body file `{file}` is written by this same command, so what publishes is \
                 not what is on disk now — write the file in one call, then publish in another"
            )));
        }
        if let Some(Some(program)) = given.first() {
            return Err(("another step could change a body file", format!(
                "the same command gives the body file `{file}` to `{program}`, and bot-hq cannot tell \
                 whether that writes it, so what publishes may not be what is on disk now — run \
                 `{program}` in a call of its own, also when it only checks the file, then publish in another"
            )));
        }
    }
    Ok(out)
}

fn extract_one(tool: &str, args: &[Word], out: &mut OutwardBodies) -> Result<(), ExtractionError> {
    // A redirection may stand between an option and its value.
    let args = own_words(args);
    // `gh <group> <sub>`: the first two positionals.
    let (group, sub) = if tool == "gh" {
        let mut pos = args.iter().filter(|w| !w.text.starts_with('-'));
        (
            pos.next().map(|w| w.text.as_str()).unwrap_or(""),
            pos.next().map(|w| w.text.as_str()).unwrap_or(""),
        )
    } else {
        ("", "")
    };
    let (table, refused) = flag_table(tool, group, sub);
    let gist_create = tool == "gh" && group == "gist" && sub == "create";
    let takes_value = |flag: &str| table.iter().find(|(f, _)| *f == flag).map(|(_, c)| *c);

    let mut i = 0;
    let mut positional_index = 0usize;
    let mut only_positionals = false;
    while i < args.len() {
        let w = &args[i];
        let text = w.text.as_str();
        if only_positionals || !text.starts_with('-') || text == "-" {
            // For `gh gist create`, every positional after the subcommand is a
            // FILE that publishes.
            if gist_create && positional_index >= 2 {
                if w.dynamic {
                    return Err(dynamic_refusal("the gist file"));
                }
                if is_stdin(text) {
                    return Err(stdin_refusal("gh gist create -"));
                }
                out.files.push(text.to_string());
            }
            positional_index += 1;
            i += 1;
            continue;
        }
        if text == "--" {
            only_positionals = true;
            i += 1;
            continue;
        }
        // Resolve the word to (flag, attached value) — `--flag=value`, a long
        // flag alone, or a short-flag CLUSTER (`-sSd @f`, `-d@f`, `-XPOST`):
        // booleans in a cluster pass, and the first value-taking flag takes
        // the rest of the cluster or, when nothing is left, the next word.
        let resolved: Option<(String, Option<String>)> = if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((n, v)) => (format!("--{n}"), Some(v.to_string())),
                None => (text.to_string(), None),
            };
            if let Some((_, why)) = refused.iter().find(|(f, _)| *f == name) {
                return Err(("an option supplies text bot-hq cannot inspect in advance", format!("`{name}` {why}")));
            }
            if takes_value(&name).is_some() {
                Some((name, attached))
            } else if name.ends_with("-file") || name == "--input" {
                return Err(("a file option is not recognized", format!(
                    "`{name}` carries a file this check does not know how to read — publish \
                     with --body-file / --notes-file so the reviewer can read it first"
                )));
            } else {
                None // a boolean long flag
            }
        } else {
            let cluster: Vec<char> = text[1..].chars().collect();
            let mut hit = None;
            for (k, c) in cluster.iter().enumerate() {
                let flag = format!("-{c}");
                if let Some((_, why)) = refused.iter().find(|(f, _)| *f == flag) {
                    return Err(("an option supplies text bot-hq cannot inspect in advance", format!("`{flag}` {why}")));
                }
                if takes_value(&flag).is_some() {
                    let rest: String = cluster[k + 1..].iter().collect();
                    hit = Some((flag, (!rest.is_empty()).then_some(rest)));
                    break;
                }
            }
            hit
        };
        let Some((flag, attached)) = resolved else {
            i += 1;
            continue;
        };
        let carries = takes_value(&flag).unwrap_or(Carries::Skip);
        let (value, dynamic, consumed) = match attached {
            Some(v) => (v, w.dynamic, 1),
            None => match args.get(i + 1) {
                Some(next) => (next.text.clone(), next.dynamic, 2),
                None => (String::new(), false, 1),
            },
        };
        i += consumed;
        if carries == Carries::Skip {
            continue;
        }
        if dynamic {
            return Err(dynamic_refusal(&format!("`{flag}`")));
        }
        publish_value(&flag, carries, value, out)?;
    }
    Ok(())
}

fn dynamic_refusal(what: &str) -> ExtractionError {
    ("the shell supplies part of it at run time", format!(
        "the value of {what} is computed by the shell at run time ($VAR / $(…) / backticks), \
         so the reviewer cannot read it first — write the content to a file and pass it with a \
         file flag"
    ))
}

fn stdin_refusal(what: &str) -> ExtractionError {
    ("part of it comes from standard input", format!(
        "`{what}` reads the body from stdin, which the reviewer cannot read first — write it to \
         a file and pass the path"
    ))
}

/// Record what one content-carrying flag value publishes.
fn publish_value(flag: &str, carries: Carries, value: String, out: &mut OutwardBodies) -> Result<(), ExtractionError> {
    let field_value = |v: String| v.split_once('=').map(|(_, v)| v.to_string()).unwrap_or(v);
    match carries {
        Carries::File => {
            if is_stdin(&value) {
                return Err(stdin_refusal(&format!("{flag} {value}")));
            }
            out.files.push(value);
        }
        Carries::Inline | Carries::CurlRaw => out.inline.push(value),
        Carries::FieldRaw => out.inline.push(field_value(value)),
        Carries::FieldTyped => {
            let v = field_value(value);
            match v.strip_prefix('@') {
                Some(path) if is_stdin(path) => return Err(stdin_refusal(&format!("{flag} …=@{path}"))),
                Some(path) => out.files.push(path.to_string()),
                None => out.inline.push(v),
            }
        }
        Carries::CurlData => match value.strip_prefix('@') {
            Some(path) if is_stdin(path) => return Err(stdin_refusal(&format!("{flag} @{path}"))),
            Some(path) => out.files.push(path.to_string()),
            None => out.inline.push(value),
        },
        Carries::CurlUrlencode => {
            // curl's rule: an `@` before any `=` means `[name]@filename`.
            let at = value.find('@');
            let eq = value.find('=');
            match at {
                Some(a) if eq.is_none_or(|e| a < e) => {
                    let path = &value[a + 1..];
                    if is_stdin(path) {
                        return Err(stdin_refusal(&format!("{flag} @{path}")));
                    }
                    out.files.push(path.to_string());
                }
                _ => out.inline.push(match eq {
                    Some(e) => value[e + 1..].to_string(),
                    None => value,
                }),
            }
        }
        Carries::CurlForm => {
            let v = field_value(value);
            match v.strip_prefix('@').or_else(|| v.strip_prefix('<')) {
                Some(p) => {
                    // `@file;type=…` — the path ends at the first `;`.
                    let p = p.split(';').next().unwrap_or(p);
                    if is_stdin(p) {
                        return Err(stdin_refusal(&format!("{flag} …=@{p}")));
                    }
                    out.files.push(p.to_string());
                }
                None => out.inline.push(v),
            }
        }
        Carries::Skip => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The Tool Gate's view of a line (L: feedback #50, #62's second half)
// ---------------------------------------------------------------------------

/// Tools whose arguments are text and never run — the only commands a line
/// may hold for the Tool Gate to stop matching a keyword inside their quoted
/// arguments (`grep -E 'gh api|psql'`). EYES' rule (s-3158eb35): no option
/// that executes, evaluates, or writes to a path named on the command line,
/// each checked against its man page (macOS, 2026-10-04) and against what the
/// agent's own Bash runs (`type`): claude-code wraps `grep` over a bundled
/// ugrep and hands its acting options (`--filter`, `--pager`, `--view`,
/// `--config`) to `/usr/bin/grep`, and [`names_an_action`] keeps a line with
/// such an option unrelaxed in any case.
/// - grep, egrep, fgrep: select and print lines; `-f FILE` reads.
/// - echo, printf: print their arguments (bash `printf -v` sets a variable).
/// - cat, head, tail, wc, cut, tr, nl, fold, fmt, column, od, hexdump: read
///   files or stdin, write stdout.
/// - jq: a JSON filter with no command execution or file output.
/// - diff, cmp, comm: compare, write stdout.
/// - ls, stat, ps: list or format.
/// - test, `[`, true, false, basename, dirname, realpath, readlink, which,
///   type, pwd: evaluate or print paths. Not `cd`: zsh runs `chpwd` hooks on
///   every change of directory (direnv, version managers; EYES 9392b713).
///
/// Left out on purpose: rg (`--pre`), ack (`--pager`), ag, less and more
/// (`!`, `+cmd`), man (`-P`), sort (`-o`, `--compress-program`), uniq (an
/// output operand), yq (`-i`), base64 (`-o`), xxd (an output operand), file
/// (`-C` writes), date (`-s`), touch, mkdir, tee, sed, awk, find, xargs, git,
/// env, sudo, ssh, and every shell and interpreter.
const GATE_DATA_TOOLS: &[&str] = &[
    "grep", "egrep", "fgrep", "echo", "printf", "cat", "head", "tail", "wc", "cut", "tr", "nl",
    "fold", "fmt", "column", "od", "hexdump", "jq", "diff", "cmp", "comm", "ls", "stat", "ps",
    "test", "[", "true", "false", "basename", "dirname", "realpath", "readlink", "which", "type",
    "pwd",
];

/// A long option naming an action (`--pre=…`, `--filter`, `--pager`,
/// `--exec`): a data tool given one, or a shell alias mapping a data tool's
/// name onto a tool that has one (`alias grep=rg`), might run or write
/// something, so the line keeps the whole-line match.
fn names_an_action(arg: &str) -> bool {
    let Some(name) = arg.strip_prefix("--") else { return false };
    let name = name.split('=').next().unwrap_or(name).to_ascii_lowercase();
    ["pre", "filter", "pager", "view", "config", "exec", "command", "output", "save", "edit"]
        .iter()
        .any(|act| name.contains(act))
}

/// Whether `command`'s quotes close the way a shell would close them. An
/// ANSI-C `$'…'` string, whose backslash escapes this does not follow, counts
/// as not closing (the line keeps the whole-line match).
fn quotes_balance(command: &str) -> bool {
    if command.contains("$'") {
        return false;
    }
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            // A guard would read better to clippy, but a guard that consumes
            // the iterator is a side effect hidden in a condition.
            #[allow(clippy::collapsible_match)]
            '\'' => {
                if !chars.by_ref().any(|d| d == '\'') {
                    return false;
                }
            }
            '"' => loop {
                match chars.next() {
                    None => return false,
                    Some('\\') => {
                        chars.next();
                    }
                    Some('"') => break,
                    Some(_) => {}
                }
            },
            _ => {}
        }
    }
    true
}

/// What the Tool Gate matches a Bash line against (L): every command the
/// line runs, as words (the segment's words before it, its tool, its
/// arguments; a second time without its redirections' targets when it has
/// some), and whether the line is RELAXABLE — the one shape in which a
/// keyword stops matching as a substring of the whole line:
/// - the parser accounts for all of it: the quotes close, there is no
///   heredoc, no script it cannot read (`opaque`), and no command or process
///   substitution;
/// - every command is one of [`GATE_DATA_TOOLS`], with nothing but
///   `NAME=value` assignments before it, and no argument that is a long
///   option naming an action ([`names_an_action`]);
/// - nothing is written to a file (`>`, `>>`, `>|`, `<>`, `>&file`; only
///   `/dev/null` and fd duplications like `2>&1`), since written text can be
///   run later.
///
/// Anything else is not relaxable, and the whole-line match stays exactly as
/// it was (EYES' conditions, s-3158eb35).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GateSurface {
    pub commands: Vec<Vec<String>>,
    pub relaxable: bool,
}

pub(crate) fn gate_surface(command: &str) -> GateSurface {
    let cmds = simple_commands(command, 0);
    let commands = cmds
        .iter()
        .flat_map(|c| {
            let line = |prefix: &[String], args: Vec<String>| [prefix.to_vec(), vec![c.tool.clone()], args].concat();
            // A redirection's target does not come between a keyword's words.
            let redirects = c.words.len() != c.all_targets.len() || c.prefix.len() != c.prefix_and_targets.len();
            let own = redirects.then(|| line(&c.prefix, own_texts(&c.words)));
            [Some(line(&c.prefix_and_targets, c.all_targets.clone())), own]
        })
        .flatten()
        .collect();
    GateSurface { commands, relaxable: relaxable(command, &cmds) }
}

fn relaxable(command: &str, cmds: &[Cmd]) -> bool {
    if cmds.is_empty() || !quotes_balance(command) {
        return false;
    }
    for seg in segments(command) {
        if !seg.heredocs.is_empty() {
            return false;
        }
        for (k, w) in seg.words.iter().enumerate() {
            if w.dynamic && !substitution_bodies(&w.text).is_empty() {
                return false;
            }
            if !w.op {
                continue;
            }
            let op = w.text.as_str();
            if op.starts_with("<<") && !op.starts_with("<<<") {
                return false;
            }
            if op.contains('>') {
                // `>&2`, `2>&1`, `>&-`: an fd duplication — `[n]>&` and digits
                // or `-`, nothing else. `>&file`, `&>`, `&>>` and every other
                // form write a file (EYES 9392b713).
                let dup = op
                    .split_once(">&")
                    .is_some_and(|(_, fd)| !fd.is_empty() && fd.chars().all(|c| c.is_ascii_digit() || c == '-'));
                let target = seg.words.get(k + 1).map(|t| t.text.as_str());
                if !dup && target != Some("/dev/null") {
                    return false;
                }
            }
        }
    }
    cmds.iter().all(|c| {
        !c.opaque
            && GATE_DATA_TOOLS.contains(&c.tool.as_str())
            && c.prefix_and_targets.iter().all(|p| {
                p.split_once('=')
                    .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
            })
            && c.words.iter().all(|w| !names_an_action(&w.text))
    })
}

/// One command a line runs, as the shell would run it: the tool's basename,
/// its argument words, and the segment's words before it. The file a
/// redirection names is a word of neither; only the two `…_and_targets` hold
/// it, for a reader that looks for a name wherever it stands and never takes a
/// word for less than it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunCommand {
    pub tool: String,
    /// The program as the line names it: a path stays a path.
    pub program: String,
    pub args: Vec<String>,
    /// The words the program itself is given, redirections left out; `None`
    /// when the shell computes one of them (a value, a glob, a brace, `~`).
    pub written_args: Option<Vec<String>>,
    /// The entire suffix, including every redirection target.
    pub args_and_targets: Vec<String>,
    /// The words of its simple command before this command's own: assignments
    /// like `PGHOST=…`, wrappers.
    pub prefix: Vec<String>,
    /// `prefix` with the files that redirections among them name.
    pub prefix_and_targets: Vec<String>,
    /// Every word behind the program to the end of its simple command,
    /// redirections left out. `args` ends at the next word that names a shell
    /// or an outward tool, so `cd x/gh` has no `args`.
    pub words: Vec<Word>,
    /// The words from the simple command's own program up to this one, empty
    /// when this IS that program: `xargs -n1` before the `gh` it starts, and
    /// `grep` before a `gh` that is only text.
    pub behind: Vec<String>,
    /// Commands of one number are joined by `&&` alone, in one shell: each of
    /// them runs only when all before it succeeded.
    pub chain: usize,
    /// The shells it runs in, the outermost first.
    pub around: Vec<Around>,
    /// A `gh api` call that is a recognised GET.
    pub is_api_get: bool,
    /// `xargs` or `parallel` adds words to it that the line does not show.
    pub gets_more_words: bool,
}

/// Where the words of `words` stand that are no redirection and no file that
/// one names.
fn own_positions(words: &[Word]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if !w.op {
            out.push(i);
        }
        i += if w.op { w.operator_width() } else { 1 };
    }
    out
}

/// `words` without the redirections and their targets.
fn own_words(words: &[Word]) -> Vec<Word> {
    own_positions(words).into_iter().map(|at| words[at].clone()).collect()
}

/// [`own_words`] as texts.
fn own_texts(words: &[Word]) -> Vec<String> {
    own_positions(words).into_iter().map(|at| words[at].text.clone()).collect()
}

/// `words` as texts, without the redirections' operators only.
fn texts_and_targets(words: &[Word]) -> Vec<String> {
    words.iter().filter(|w| !w.op).map(|w| w.text.clone()).collect()
}

/// [`RunCommand::written_args`] of a command's words.
fn written_args(args: &[Word]) -> Option<Vec<String>> {
    own_words(args).into_iter().map(|w| w.is_literal().then_some(w.text)).collect()
}

/// Every command `command` runs — through quotes, wrappers, `sh -c` and
/// `$(…)`, as [`simple_commands`] finds them — for the project's data-read
/// lists (`policy::data_reads`, group K): matched where a command RUNS,
/// never on text inside a quoted argument.
pub(crate) fn commands_run(command: &str) -> Vec<RunCommand> {
    simple_commands(command, 0)
        .into_iter()
        .map(|c| RunCommand {
            is_api_get: is_gh_api_get(&c),
            gets_more_words: gets_more_words(&c),
            words: c.words,
            behind: c.behind,
            chain: c.chain,
            around: c.around,
            tool: c.tool,
            program: c.program,
            written_args: written_args(&c.args),
            args: own_texts(&c.args),
            args_and_targets: c.all_targets,
            prefix: c.prefix,
            prefix_and_targets: c.prefix_and_targets,
        })
        .collect()
}

/// Filter names shared by the read validators; host-run `read_gate` excludes
/// agent-shell rg. `sort -o FILE` and `uniq IN OUT` write, so neither is here
/// (EYES, s-3158eb35).
// rg additionally passes the option parser below; its executable alone is
// not a read-only guarantee (--pre/--hostname-bin launch programs).
const READ_FILTERS: &[&str] = &["head", "tail", "jq", "grep", "rg", "wc", "cut"];

/// A bounded rg filter, independent of the caller's config file. Require the
/// disabling flag FIRST so it cannot actually be a regexp/option value.
/// Unknown options fail closed, including future command-launching flags.
/// Feedback #128: the words left over are ONE pattern (none when `-e` gave
/// it) — a second one is a path rg would search instead of its pipe, and
/// `-f FILE` reads its patterns from a file — both refused.
fn validate_rg_filter(args: &[Word]) -> Result<(), String> {
    if args.first().map(|w| w.text.as_str()) != Some("--no-config") {
        return Err("an rg filter must begin `rg --no-config` (config files can launch programs)".into());
    }
    let mut rest = args[1..].iter();
    let mut pattern_given = false;
    let mut operands: Vec<(&str, bool)> = Vec::new();
    while let Some(word) = rest.next() {
        let arg = word.text.as_str();
        if arg == "--" {
            // Remaining words are patterns/paths, never options.
            operands.extend(rest.by_ref().map(|w| (w.text.as_str(), false)));
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            match name {
                "no-config" | "line-number" | "no-line-number" | "ignore-case" |
                "case-sensitive" | "smart-case" | "fixed-strings" | "word-regexp" |
                "line-regexp" | "invert-match" | "only-matching" | "count" |
                "count-matches" | "quiet" | "no-messages" | "with-filename" |
                "no-filename" | "heading" | "no-heading" | "column" | "byte-offset" |
                "json" | "null" | "null-data" | "text" | "crlf" | "multiline" |
                "multiline-dotall" | "pcre2" | "stats" | "passthru" | "trim" |
                "no-trim" | "line-buffered" | "block-buffered" | "no-ignore" |
                "hidden" | "files-with-matches" | "files-without-match" => {
                    if value.is_some() { return Err(format!("rg filter option `--{name}` takes no value")); }
                }
                "file" => return Err(file_option_refusal("rg", "--file")),
                "regexp" | "max-count" | "after-context" | "before-context" |
                "context" | "glob" | "iglob" | "type" | "type-not" | "replace" |
                "threads" | "max-columns" | "encoding" | "color" | "colors" |
                "context-separator" | "field-match-separator" | "field-context-separator" |
                "sort" | "sortr" | "engine" | "path-separator" | "regex-size-limit" |
                "dfa-size-limit" | "max-depth" | "max-filesize" => {
                    if value.is_none() && rest.next().is_none() {
                        return Err(format!("rg filter option `--{name}` needs a value"));
                    }
                    pattern_given |= name == "regexp";
                }
                _ => return Err(format!("unsupported rg filter option `--{name}`")),
            }
        } else if let Some(shorts) = arg.strip_prefix('-').filter(|s| !s.is_empty()) {
            for (at, flag) in shorts.char_indices() {
                if flag == 'f' {
                    return Err(file_option_refusal("rg", "-f"));
                }
                if "emABCgrtTjME".contains(flag) {
                    // A value consumes the rest of its cluster, or the next
                    // word. A regexp containing -z/--pre is data, not a flag.
                    if at + flag.len_utf8() == shorts.len() && rest.next().is_none() {
                        return Err(format!("rg filter option `-{flag}` needs a value"));
                    }
                    pattern_given |= flag == 'e';
                    break;
                }
                if !"nNiIsSvFwxocqlLaUbHPu0".contains(flag) {
                    return Err(format!("unsupported rg filter option `-{flag}`"));
                }
            }
        } else {
            operands.push((arg, false));
        }
    }
    operands_transform_the_pipe("rg", &operands, if pattern_given { 0 } else { 1 }).map(|_| ())
}

/// `a \`tool\` filter option \`flag\` that reads a file` — the refusal for an
/// option that loads a file beside the pipe (`grep -f`, `jq --rawfile`).
fn file_option_refusal(tool: &str, flag: &str) -> String {
    format!("a `{tool}` filter option `{flag}` that reads a file")
}

/// Feedback #128: the words a filter is left with after its options are its
/// expressions (grep's pattern, jq's filter — `expressions` of them at most,
/// whatever their text: `grep -- -` searches for a dash) and then FILES: the
/// filter reads those instead of its pipe, so any such word is refused by
/// name. In a file position `-` is the pipe itself, and a word flagged as a
/// value (`jq … --args a b`: only the words AFTER the switch) is literal
/// data. Returns the expressions, for a grammar that inspects them.
fn operands_transform_the_pipe<'a>(
    tool: &str,
    operands: &[(&'a str, bool)],
    expressions: usize,
) -> Result<Vec<&'a str>, String> {
    let mut found = Vec::new();
    for (word, value) in operands {
        if found.len() < expressions {
            found.push(*word);
            continue;
        }
        if *word == "-" || *value { continue; }
        return Err(format!("a `{tool}` filter that reads a file (`{word}`), not its pipe"));
    }
    Ok(found)
}

/// The module directive a jq PROGRAM carries, if any: `import "path" as
/// $x [meta];` / `include "path" [meta];` load `path.jq` / `path.json` from
/// the search path or the directive's own `{search: …}` metadata — a file
/// read with no command-line option at all (eyes-2 `ce2cbc3e`). Per jq's
/// grammar a directive is the bare keyword followed by a string literal (`"…"`
/// or `@fmt "…"`), so `.import`, `$import`, `{import: 1}`, strings and
/// comments are left alone; string interpolation (`"\(…)"`) is scanned as
/// code so a keyword cannot hide inside it.
fn jq_module_directive(program: &str) -> Option<&'static str> {
    let bytes = program.as_bytes();
    // One frame per nesting: `None` is code at the top level, `Some(depth)`
    // is code inside a `\(…)` interpolation with that many open parens.
    let mut code: Vec<Option<usize>> = vec![None];
    let mut in_string = false;
    let mut i = 0;
    let mut previous = b' ';
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            match b {
                b'\\' if bytes.get(i + 1) == Some(&b'(') => {
                    in_string = false;
                    code.push(Some(0));
                    i += 2;
                    continue;
                }
                b'\\' => { i += 2; continue; }
                b'"' => { in_string = false; previous = b'"'; }
                _ => {}
            }
            i += 1;
            continue;
        }
        match b {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' { i += 1; }
                previous = b' ';
                continue;
            }
            b'"' => { in_string = true; previous = b'"'; }
            b'(' => {
                if let Some(Some(depth)) = code.last_mut() { *depth += 1; }
                previous = b;
            }
            b')' => {
                match code.last_mut() {
                    Some(Some(0)) => {
                        // The interpolation closes: back into its string.
                        code.pop();
                        in_string = true;
                    }
                    Some(Some(depth)) => *depth -= 1,
                    _ => {}
                }
                previous = b;
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') { i += 1; }
                let word = &program[start..i];
                if matches!(word, "import" | "include") && previous != b'.' && previous != b'$' {
                    // The path is a string literal, possibly after whitespace
                    // or a comment; a keyword used as an object key is not one.
                    let mut j = i;
                    loop {
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() { j += 1; }
                        if bytes.get(j) == Some(&b'#') {
                            while j < bytes.len() && bytes[j] != b'\n' { j += 1; }
                            continue;
                        }
                        break;
                    }
                    if matches!(bytes.get(j), Some(b'"') | Some(b'@')) {
                        return Some(if word == "import" { "import" } else { "include" });
                    }
                }
                previous = b'a';
                continue;
            }
            b if b.is_ascii_whitespace() => {}
            _ => previous = b,
        }
        i += 1;
    }
    None
}

/// The argument grammar of one read-only filter, for [`validate_read_filter`].
/// Only forms that transform stdin are listed; everything unlisted fails
/// closed, so a future file-loading option is refused until it is read here.
struct FilterGrammar {
    /// Short flags that take no value, as cluster characters.
    short_flags: &'static str,
    /// Short flags whose value is the rest of the cluster or the next word.
    short_values: &'static str,
    /// Short flags that read a file or leave the pipe (`grep -f`, `grep -r`).
    short_files: &'static str,
    /// Long options that take no value (`--name`; `--name=x` is refused).
    long_flags: &'static [&'static str],
    /// Long options with that many values (`--name=x`, or `--name x` unless
    /// `long_values_attached`).
    long_values: &'static [(&'static str, usize)],
    /// A long value must be attached (`--context=3`): the coreutils dialects
    /// differ on whether a value is optional (BSD grep's `--context[=num]`
    /// would take `name` as the pattern and the next word as a FILE), and only
    /// the attached spelling means the same thing everywhere.
    long_values_attached: bool,
    /// Long options whose value is only ever attached (`--color[=WHEN]`).
    long_optional: &'static [&'static str],
    /// Long options that read a file or leave the pipe.
    long_files: &'static [&'static str],
    /// Options that supply the expression, so no positional one is expected.
    expression_options: &'static [&'static str],
    /// Long options after which every further positional word is a value.
    value_switches: &'static [&'static str],
    /// How many positional expressions the filter takes (pattern, jq filter).
    expressions: usize,
    /// The expression is required (grep without a pattern is an error).
    requires_expression: bool,
    /// A cluster of digits is a count (`grep -2`, `head -5`), not flags.
    numeric_cluster: bool,
}

fn filter_grammar(tool: &str) -> Option<FilterGrammar> {
    Some(match tool {
        "grep" => FilterGrammar {
            short_flags: "abcEFGhHiIlLnoPqsTUuvwxyZz",
            short_values: "ABCme",
            short_files: "fdDrR",
            long_flags: &[
                "extended-regexp", "fixed-strings", "basic-regexp", "perl-regexp", "ignore-case",
                "no-ignore-case", "invert-match", "word-regexp", "line-regexp", "count",
                "files-with-matches", "files-without-match", "only-matching", "quiet", "silent",
                "no-messages", "byte-offset", "with-filename", "no-filename", "line-number",
                "line-buffered", "initial-tab", "null", "null-data", "text", "binary",
                "unix-byte-offsets", "no-group-separator",
            ],
            long_values: &[
                ("regexp", 1), ("max-count", 1), ("after-context", 1), ("before-context", 1),
                ("context", 1), ("binary-files", 1), ("label", 1), ("group-separator", 1),
            ],
            long_values_attached: true,
            long_optional: &["color", "colour"],
            long_files: &[
                "file", "recursive", "dereference-recursive", "directories", "devices", "include",
                "exclude", "exclude-from", "exclude-dir",
            ],
            expression_options: &["-e", "--regexp"],
            value_switches: &[],
            expressions: 1,
            requires_expression: true,
            numeric_cluster: true,
        },
        "head" | "tail" => FilterGrammar {
            short_flags: if tool == "tail" { "qvzr" } else { "qvz" },
            short_values: "nc",
            short_files: if tool == "tail" { "fFs" } else { "" },
            long_flags: &["quiet", "silent", "verbose", "zero-terminated"],
            long_values: &[("lines", 1), ("bytes", 1)],
            long_values_attached: true,
            long_optional: &[],
            long_files: &["follow", "pid", "retry", "sleep-interval", "max-unchanged-stats"],
            expression_options: &[],
            value_switches: &[],
            expressions: 0,
            requires_expression: false,
            numeric_cluster: true,
        },
        "cut" => FilterGrammar {
            short_flags: "nswz",
            short_values: "bcfd",
            short_files: "",
            long_flags: &["complement", "only-delimited", "zero-terminated"],
            long_values: &[("bytes", 1), ("characters", 1), ("fields", 1), ("delimiter", 1), ("output-delimiter", 1)],
            long_values_attached: true,
            long_optional: &[],
            long_files: &[],
            expression_options: &[],
            value_switches: &[],
            expressions: 0,
            requires_expression: false,
            numeric_cluster: false,
        },
        "wc" => FilterGrammar {
            short_flags: "lwcmL",
            short_values: "",
            short_files: "",
            long_flags: &["lines", "words", "bytes", "chars", "max-line-length"],
            long_values: &[("total", 1)],
            long_values_attached: true,
            long_optional: &[],
            long_files: &["files0-from"],
            expression_options: &[],
            value_switches: &[],
            expressions: 0,
            requires_expression: false,
            numeric_cluster: false,
        },
        "jq" => FilterGrammar {
            short_flags: "rcesnajRMCS",
            short_values: "",
            short_files: "fL",
            long_flags: &[
                "raw-output", "compact-output", "exit-status", "sort-keys", "slurp", "null-input",
                "ascii-output", "join-output", "raw-input", "monochrome-output", "color-output",
                "tab", "seq", "stream", "stream-errors", "unbuffered", "raw-output0",
            ],
            long_values: &[("indent", 1), ("arg", 2), ("argjson", 2)],
            long_values_attached: false,
            long_optional: &[],
            long_files: &["from-file", "rawfile", "slurpfile", "argfile", "library-path", "run-tests"],
            expression_options: &[],
            value_switches: &["args", "jsonargs"],
            expressions: 1,
            requires_expression: false,
            numeric_cluster: false,
        },
        _ => return None,
    })
}

/// Feedback #128: a read-only filter is admitted only in forms that transform
/// its PIPE. Its arguments are parsed against [`filter_grammar`]: a file
/// operand (`grep . /path/prod.env`), a file-loading option (`grep -f`, `jq
/// --rawfile`, `wc --files0-from`) or a form that leaves stdin (`grep -r`,
/// `tail -F`) would turn the GET exemption or a listed read into a read of
/// that file. Unknown options fail closed, as the rg parser's do. rg keeps
/// its own parser ([`validate_rg_filter`]).
fn validate_read_filter(tool: &str, args: &[Word]) -> Result<(), String> {
    let Some(g) = filter_grammar(tool) else {
        return Err(format!("a pipe into `{tool}`, which is not a supported read-only filter"));
    };
    let mut rest = args.iter();
    let mut operands: Vec<(&str, bool)> = Vec::new();
    let mut expression_given = false;
    let mut values = false;
    while let Some(word) = rest.next() {
        let arg = word.text.as_str();
        if arg == "--" {
            operands.extend(rest.by_ref().map(|w| (w.text.as_str(), values)));
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            if g.long_files.contains(&name) {
                return Err(file_option_refusal(tool, &format!("--{name}")));
            } else if g.long_flags.contains(&name) {
                if value.is_some() {
                    return Err(format!("a `{tool}` filter option `--{name}` given a value"));
                }
            } else if let Some((_, count)) = g.long_values.iter().find(|(n, _)| *n == name) {
                if g.long_values_attached && value.is_none() {
                    return Err(format!(
                        "a `{tool}` filter option `--{name}` without its value attached (`--{name}=…`)"
                    ));
                }
                let needed = count - usize::from(value.is_some());
                if rest.by_ref().take(needed).count() < needed {
                    return Err(format!("a `{tool}` filter option `--{name}` without its value"));
                }
            } else if g.long_optional.contains(&name) {
                // `--color` alone and `--color=never`; a following word is
                // not its value.
            } else if g.value_switches.contains(&name) {
                values = true;
            } else {
                return Err(format!("an unsupported `{tool}` filter option `--{name}`"));
            }
            expression_given |= g.expression_options.contains(&&*format!("--{name}"));
        } else if let Some(shorts) = arg.strip_prefix('-').filter(|s| !s.is_empty()) {
            if g.numeric_cluster && shorts.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            for (at, flag) in shorts.char_indices() {
                if g.short_files.contains(flag) {
                    return Err(file_option_refusal(tool, &format!("-{flag}")));
                }
                if g.short_values.contains(flag) {
                    // The value is the rest of the cluster, or the next word.
                    if at + flag.len_utf8() == shorts.len() && rest.next().is_none() {
                        return Err(format!("a `{tool}` filter option `-{flag}` without its value"));
                    }
                    expression_given |= g.expression_options.contains(&&*format!("-{flag}"));
                    break;
                }
                if !g.short_flags.contains(flag) {
                    return Err(format!("an unsupported `{tool}` filter option `-{flag}`"));
                }
            }
        } else {
            operands.push((arg, values));
        }
    }
    let expressions = if expression_given { 0 } else { g.expressions };
    let found = operands_transform_the_pipe(tool, &operands, expressions)?;
    if g.requires_expression && !expression_given && found.is_empty() {
        return Err(format!("a `{tool}` filter without a pattern"));
    }
    if tool == "jq" {
        if let Some(directive) = found.iter().find_map(|program| jq_module_directive(program)) {
            return Err(format!(
                "a `jq` filter whose program loads a module (`{directive}`), which reads files beside its pipe"
            ));
        }
    }
    Ok(())
}

/// Whether `command` is ONE simple command, optionally piped into
/// [`READ_FILTERS`] — the only shape the reviewer's `read_gate` takes (group
/// K, EYES: the lists find a listed command INSIDE a longer line, so
/// `gcloud logging read x; rm -rf ~/d` would otherwise reach the user's
/// Approve as "the reviewer's read"). No `;`, `&&`, `||`, `&`, redirection,
/// heredoc, value the shell computes, or shell. Only a plain `command` prefix
/// on a filter is accepted; other wrappers refuse. `Err` says which.
pub(crate) fn single_read_command(command: &str) -> Result<(), String> {
    single_read_command_in(command, false)
}

// rg may be supplied by the agent runtime, not the host executing read_gate.
fn single_read_command_in(command: &str, agent_shell: bool) -> Result<(), String> {
    if command.contains('\n') {
        return Err("more than one line".to_string());
    }
    let segs = segments(command);
    check_read_segments(&segs, agent_shell, READ_FILTERS)
}

/// The caller matched the literal help command and a single pipe operator.
/// Use the GET reader's argument rules, with exactly one of these filters.
pub(crate) fn help_pipe(command: &str) -> bool {
    if command.contains('\n') || !quotes_balance(command) {
        return false;
    }
    let segs = segments(command);
    segs.len() == 2 && check_read_segments(&segs, false, &["grep", "head", "tail", "wc", "cut"]).is_ok()
}

fn check_read_segments(segs: &[Segment], agent_shell: bool, filters: &[&str]) -> Result<(), String> {
    let Some(first) = segs.first() else {
        return Err("no command".to_string());
    };
    for (i, seg) in segs.iter().enumerate() {
        let Some(head) = seg.words.first() else {
            return Err("more than one command (`;`, `&&`, `||` or `&`)".to_string());
        };
        if !seg.heredocs.is_empty() {
            return Err("a heredoc".to_string());
        }
        if seg.words.iter().any(|w| w.op) {
            return Err("a redirection".to_string());
        }
        if seg.words.iter().any(|w| w.dynamic) {
            return Err("a value the shell computes (`$VAR`, `$(…)`, backticks)".to_string());
        }
        if i > 0 {
            if !seg.piped_from_prev {
                return Err("more than one command (`;`, `&&`, `||` or `&`)".to_string());
            }
            // `command grep` bypasses an agent-shell function. No options or
            // other wrappers: only this plain builtin form is admitted.
            let filter_words = if head.text == "command" { &seg.words[1..] } else { &seg.words[..] };
            let Some(program) = filter_words.first() else {
                return Err("a command wrapper without a filter".into());
            };
            let Some(tool) = read_program_name(&program.text).filter(|tool| filters.contains(tool)) else {
                return Err(format!(
                    "a pipe into `{}`, which is not a supported read-only filter (head, tail, \
                     jq, grep, rg --no-config, wc, cut; bare name or Unix /bin or /usr/bin path)", program.text
                ));
            };
            if tool == "rg" {
                if !agent_shell {
                    return Err("an agent-shell-only rg filter; use grep for host-run read_gate commands".into());
                }
                validate_rg_filter(&filter_words[1..])?;
            } else {
                validate_read_filter(tool, &filter_words[1..])?;
            }
        }
        if seg.words.iter().any(|w| w.unquoted_pattern) {
            return Err("a value the shell computes (unquoted glob, brace or tilde syntax)".into());
        }
    }
    let lead = &first.words[0].text;
    let tool = basename(lead);
    if lead.contains('=')
        || SHELLS.contains(&tool)
        || matches!(
            tool,
            "eval" | "ssh" | "sudo" | "env" | "command" | "exec" | "builtin" | "xargs" | "time"
                | "nohup" | "timeout" | "nice" | "watch"
        )
    {
        return Err("a wrapper, an assignment or a shell in front of the command".to_string());
    }
    Ok(())
}

/// Verbs that make a command a WRITE, for the reviewer's `read_gate` (EYES:
/// one list both gates the executor and limits the reviewer, and a broad
/// entry like `gcloud run` or `bq` also covers `gcloud run deploy` and
/// `bq rm`). Not exhaustive — cheap.
const WRITE_VERBS: &[&str] = &[
    "delete", "deploy", "rm", "remove", "update", "create", "set", "insert", "drop", "truncate",
    "alter", "apply", "patch", "put", "write", "cp", "mv", "add", "destroy", "import", "replace",
    "cancel", "execute", "restart", "stop", "start", "kill", "enable", "disable", "grant", "revoke",
    "upload", "rollback", "migrate", "scale", "resize", "reset", "undelete", "purge", "prune",
    // EYES `a2c4c8df`: `gcloud scheduler jobs pause`, `bq load`/`mk`/`extract`,
    // `gcloud storage objects compose`. A bare `run` cannot be one: `gcloud
    // run` is a command group.
    "pause", "resume", "load", "mk", "extract", "compose", "trigger", "invoke", "publish", "submit",
    "send",
];

/// SQL that writes, as the first keyword of an argument that is a statement.
const SQL_WRITES: &[&str] = &[
    "insert", "update", "delete", "drop", "alter", "truncate", "create", "grant", "revoke", "merge",
    "copy", "call", "vacuum", "reindex", "cluster", "refresh",
];

/// No identifier in this argument says nothing about the next one.
fn first_identifier(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .find(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
}

/// The first write word in `command`'s first command, if any: a plain
/// argument word holding one of [`WRITE_VERBS`] (`gcloud run jobs delete x`,
/// `bq rm t`), or an argument that is a SQL statement starting with a write
/// (`bq query "DELETE FROM t"`). Flags are skipped, and a filter expression
/// is not a statement (`severity>=ERROR AND textPayload:"failed to create"`
/// starts with `severity`).
pub(crate) fn write_word(command: &str) -> Option<String> {
    let first = simple_commands(command, 0).into_iter().next()?;
    if let Some(word) = bq_query_write(&first) {
        return Some(word);
    }
    for word in first.words.iter().filter(|w| !w.op && !w.text.starts_with('-')) {
        let text = word.text.trim();
        if text.chars().any(char::is_whitespace) {
            let Some(lead) = first_identifier(text) else { continue };
            if SQL_WRITES.contains(&lead.as_str()) {
                return Some(lead);
            }
            continue;
        }
        for token in text.split(|c: char| !c.is_ascii_alphanumeric()) {
            let token = token.to_ascii_lowercase();
            if WRITE_VERBS.contains(&token.as_str()) {
                return Some(token);
            }
        }
    }
    None
}

/// For `bq query`, what could make it write (EYES `a2c4c8df`): a flag that
/// stores or schedules the result (`--destination_table`, `--append_table`,
/// `--replace`, `--schedule`), a `;` (a script of several statements), a
/// comment (where a statement's first word could hide), or SQL whose first
/// word is not SELECT or WITH.
fn bq_query_write(cmd: &Cmd) -> Option<String> {
    if cmd.tool != "bq" {
        return None;
    }
    let words: Vec<&str> = cmd.words.iter().filter(|w| !w.op).map(|w| w.text.as_str()).collect();
    let at = words.iter().position(|w| *w == "query")?;
    for flag in words.iter().filter(|w| w.starts_with("--")) {
        let name = flag.trim_start_matches('-').split('=').next().unwrap_or("");
        if name.starts_with("destination") || matches!(name, "append_table" | "replace" | "schedule") {
            return Some(format!("--{name}"));
        }
    }
    for word in &words[at + 1..] {
        if let Some(marker) = [";", "--", "/*", "#"].into_iter().find(|m| word.contains(m) && !word.starts_with("--")) {
            return Some(marker.to_string());
        }
        if word.starts_with('-') || !word.chars().any(char::is_whitespace) {
            continue;
        }
        let Some(lead) = first_identifier(word) else { continue };
        if lead != "select" && lead != "with" {
            return Some(lead);
        }
    }
    None
}

/// Database clients `read_gate` does not take: each runs its own command
/// language, where a write hides from [`write_word`] — `psql -c 'select 1;
/// delete …'`, `\!`, `-f x.sql` (EYES `a2c4c8df`). A query on production
/// Postgres goes through `prod_read`.
const DATABASE_CLIENTS: &[&str] =
    &["psql", "mysql", "mariadb", "sqlite3", "mongosh", "mongo", "redis-cli", "sqlcmd"];

/// The database client `command`'s first command runs, if it is one of
/// [`DATABASE_CLIENTS`].
pub(crate) fn database_client(command: &str) -> Option<String> {
    let first = simple_commands(command, 0).into_iter().next()?;
    DATABASE_CLIENTS.contains(&first.tool.as_str()).then_some(first.tool)
}

// ---------------------------------------------------------------------------
// The publish an approved command makes — what it is read back against
// ---------------------------------------------------------------------------

/// Which GitHub object a single `gh` publish writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GhPublishKind {
    IssueCreate,
    PrCreate,
    IssueEdit,
    PrEdit,
    IssueComment,
    PrComment,
}

impl GhPublishKind {
    /// It REPLACES a body that exists (`edit`, or a comment's
    /// `--edit-last`) rather than creating one — what the read-back's retry
    /// and the reviewer's live-body diff are for.
    pub(crate) fn replaces(self, edit_last: bool) -> bool {
        matches!(self, Self::IssueEdit | Self::PrEdit)
            || (edit_last && matches!(self, Self::IssueComment | Self::PrComment))
    }

    /// A pull request's own body, whose closing references GitHub reports.
    pub(crate) fn is_pr_body(self) -> bool {
        matches!(self, Self::PrCreate | Self::PrEdit)
    }
}

/// The body a publish sends: a file's content, or text on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublishedBody {
    File(String),
    Inline(String),
}

/// One `gh issue|pr create|edit|comment`, as an approved command makes it
/// (feedback #57 #60 #97): what to read back, and what to compare it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GhPublish {
    pub kind: GhPublishKind,
    /// The issue or PR the command names (`5`, a URL, a branch); `None` for
    /// a create.
    pub target: Option<String>,
    /// `--repo` / `-R`.
    pub repo: Option<String>,
    pub body: PublishedBody,
    /// `gh … comment --edit-last`.
    pub edit_last: bool,
}

/// The publish `command` makes, when bot-hq can read it back — or the reason
/// it cannot, which the gate's result says in one line (EYES, s-3158eb35: a
/// publish with no read-back must not look like one that matched).
///
/// Only ONE simple command, and only `gh issue|pr create|edit|comment` with
/// one body: with a second command in the line (`gh … ; echo <url>`) the
/// output could name the wrong object, and `gh issue edit 1 2 3` prints its
/// URLs in no fixed order (gh 2.81 runs the edits in parallel). A command
/// that sets its own gh environment (`GH_TOKEN=…`, `GH_HOST=…`) publishes as
/// another identity or host, which a read as the default one may not see.
pub(crate) fn gh_publish(command: &str) -> Result<GhPublish, String> {
    const ONLY: &str = "only a single `gh issue|pr create|edit|comment` is read back";
    let commands = simple_commands(command, 0);
    let [cmd] = commands.as_slice() else {
        return Err(if commands.len() > 1 {
            "the approved command runs more than one command, so its output may name another \
             object"
                .to_string()
        } else {
            ONLY.to_string()
        });
    };
    if cmd.opaque || cmd.tool != "gh" {
        return Err(ONLY.to_string());
    }
    // Only the words BEFORE `gh` set its environment (`GH_TOKEN=… gh`, `env
    // GH_HOST=… gh`): a body that mentions `GH_TOKEN=` is not one.
    let sets_gh_env = segments(command).iter().any(|s| {
        own_words(&s.words)
            .iter()
            .take_while(|w| basename(&w.text) != "gh")
            .any(|w| {
                w.text.split_once('=').is_some_and(|(name, _)| {
                    name.starts_with("GH_") || name.starts_with("GITHUB_")
                })
            })
    });
    if sets_gh_env {
        return Err(
            "the command sets its own gh environment (`GH_…=` / `GITHUB_…=`), so a read as the \
             default identity and host may not see what it published"
                .to_string(),
        );
    }
    let args = own_words(&cmd.words);
    let mut positional = args.iter().filter(|w| !w.text.starts_with('-'));
    let (group, sub) = (
        positional.next().map(|w| w.text.as_str()).unwrap_or(""),
        positional.next().map(|w| w.text.as_str()).unwrap_or(""),
    );
    let kind = match (group, sub) {
        ("issue", "create") => GhPublishKind::IssueCreate,
        ("pr", "create") => GhPublishKind::PrCreate,
        ("issue", "edit") => GhPublishKind::IssueEdit,
        ("pr", "edit") => GhPublishKind::PrEdit,
        ("issue", "comment") => GhPublishKind::IssueComment,
        ("pr", "comment") => GhPublishKind::PrComment,
        _ => return Err(ONLY.to_string()),
    };
    let (table, _) = flag_table("gh", group, sub);
    let takes_value = |flag: &str| table.iter().any(|(f, _)| *f == flag);
    let mut operands: Vec<String> = Vec::new();
    let mut bodies: Vec<PublishedBody> = Vec::new();
    let mut repo = None;
    let mut edit_last = false;
    let mut only_operands = false;
    let mut i = 0;
    while i < args.len() {
        let w = &args[i];
        let text = w.text.as_str();
        if only_operands || !text.starts_with('-') || text == "-" {
            operands.push(w.text.clone());
            i += 1;
            continue;
        }
        if text == "--" {
            only_operands = true;
            i += 1;
            continue;
        }
        // `--flag=value`, `--flag value`, `-Xvalue`, `-X value`.
        let (flag, attached) = match text.strip_prefix("--") {
            Some(long) => match long.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_string())),
                None => (text.to_string(), None),
            },
            None => {
                let mut chars = text.chars();
                chars.next();
                let first = chars.next().map(|c| format!("-{c}")).unwrap_or_default();
                let rest: String = chars.collect();
                (first, (!rest.is_empty()).then_some(rest))
            }
        };
        if flag == "--edit-last" {
            edit_last = true;
            i += 1;
            continue;
        }
        if !takes_value(&flag) {
            i += 1; // a boolean (or a cluster of them)
            continue;
        }
        let (value, consumed) = match attached {
            Some(v) => (v, 1),
            None => match args.get(i + 1) {
                Some(next) => (next.text.clone(), 2),
                None => (String::new(), 1),
            },
        };
        i += consumed;
        match flag.as_str() {
            "--body" | "-b" => bodies.push(PublishedBody::Inline(value)),
            "--body-file" | "-F" => bodies.push(PublishedBody::File(value)),
            "--repo" | "-R" => repo = Some(value),
            _ => {}
        }
    }
    // The first two operands are the group and the subcommand.
    let targets = operands.get(2..).unwrap_or_default();
    if targets.len() > 1 {
        return Err(
            "the command names several issues or pull requests, whose URLs gh prints in no fixed \
             order"
                .to_string(),
        );
    }
    let body = match bodies.len() {
        1 => bodies.remove(0),
        0 => return Err("the command publishes no body to compare".to_string()),
        _ => return Err("the command passes more than one body".to_string()),
    };
    Ok(GhPublish { kind, target: targets.first().cloned(), repo, body, edit_last })
}

/// Whether `command` replaces the body of an issue or a pull request
/// (feedback #260): any `gh issue|pr edit` on the line that carries a body,
/// also in the forms [`gh_publish`] cannot read back. For those the live text
/// is not known, and the edit goes to the reviewer.
pub(crate) fn replaces_a_body(command: &str) -> bool {
    const BODY: [&str; 4] = ["--body", "--body-file", "-b", "-F"];
    simple_commands(command, 0).iter().filter(|cmd| cmd.tool == "gh").any(|cmd| {
        let words = own_texts(&cmd.words);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let named: Vec<&str> = words.iter().copied().filter(|w| !w.starts_with('-')).collect();
        named.windows(2).any(|w| matches!(w, ["issue" | "pr", "edit"]))
            && words.iter().any(|w| {
                let flag = if w.starts_with("--") { w.split('=').next().unwrap_or(w) } else { w.get(..2).unwrap_or(w) };
                BODY.contains(&flag)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_assignment_keeps_the_nested_split_visible() {
        let command = r#"env -S 'A=1 env -S "gh pr ready 1"'"#;
        assert!(is_outward(command));
        assert!(crate::policy::tool_gate::match_keyword("Bash", command, &[]).is_some());
        assert!(crate::policy::read_only_rules::command_denial(command).is_some());
    }

    #[test]
    fn wrapper_input_belongs_to_the_shell_that_opens_it() {
        for line in [
            "env -C sub sh <task.sh", "env -S '-C sub sh' <task.sh",
            "env -S <task.sh '-C sub sh'", "sudo -D sub python3 - <task.sh",
            "<task.sh env -C sub bash -s arg.sh", "(env -C sub sh) <task.sh",
            "sh -c 'env -C sub sh <task.sh'",
        ] {
            assert_eq!(wrapper_path_refusal(line), None, "{line}");
            assert_eq!(executed_scripts_split(line), (vec!["task.sh".into()], vec![]), "{line}");
        }
        for line in [
            "env -C sub sh task.sh", "env -C sub sh -c 'sh <task.sh'",
            "env -C sub bash --rcfile task.sh <task.sh",
            "sudo -R jail sh <task.sh",
        ] {
            assert!(wrapper_path_refusal(line).is_some(), "{line}");
        }
        let both = executed_scripts_split("env -C sub bash --rcfile task.sh <task.sh");
        assert_eq!(both, (vec!["task.sh".into()], vec!["task.sh".into()]));
        assert_eq!(executed_scripts_split("cd other && env -C sub sh <task.sh").1, ["task.sh"]);
    }

    #[test]
    fn launchers_keep_the_inner_wrappers_folder_check() {
        for wrapper in ["env -C sub", "sudo -D sub", "env -S '-C sub python3'"] {
            let runner = if wrapper.ends_with("sub") { " python3" } else { "" };
            let direct = format!("{wrapper}{runner} task.py");
            let refusal = wrapper_path_refusal(&direct).expect("relative script requires an absolute path");
            for launcher in ["timeout 3", "nice", "nohup", "xargs", "command timeout 3"] {
                let line = format!("{launcher} {direct}");
                assert_eq!(wrapper_path_refusal(&line), Some(refusal), "{line}");
                let absolute = format!("{launcher} {wrapper}{runner} /work/task.py");
                assert_eq!(wrapper_path_refusal(&absolute), None, "{absolute}");
                assert_eq!(executed_scripts_split(&absolute).0, ["/work/task.py"], "{absolute}");
            }
        }
        assert!(wrapper_path_refusal("timeout 3 sudo -R root python3 /work/task.py").is_some());
    }

    #[test]
    fn unresolved_env_split_does_not_pin_a_relative_suffix() {
        for prefix in [r#"env -S "$opts""#, r"env -iS '-C sub\_dir'", r"env --split-string='-C sub\_dir'", "env -S '-S -S' '-C sub'"] {
            let script = format!("{prefix} sh task.sh");
            assert!(is_outward(&script), "{script}");
            assert_eq!(executed_scripts_split(&script), (vec![], vec!["task.sh".to_string()]), "{script}");
            assert!(wrapper_path_refusal(&script).is_some());
            let body = format!("{prefix} gh issue comment 5 --body-file note.md");
            assert_eq!(body_files_out_of_reach(&body), ["note.md"], "{body}");
            assert!(wrapper_path_refusal(&body).is_some());
            assert!(crate::policy::tool_gate::match_keyword("Bash", &body, &[]).is_some());
            assert!(wrapper_path_refusal(&format!("{prefix} sh -c 'sh task.sh'")).is_some());
        }
        assert_eq!(wrapper_path_refusal("env -S '-i sh' task.sh"), None);
    }

    #[test]
    fn split_words_are_environment_arguments_in_the_same_segment() {
        for command in [
            "env -S '-C sub sh task.sh'",
            "env -iS '-u NAME --chdir=sub python3 task.py'",
            "env --split-string='-P /bin -C \"sub dir\" -- sh' task.sh",
            "env -S '-S \"-C sub sh task.sh\"'",
            "env -S '-C sub' sh task.sh",
            "env -S '-i -C sub gh issue comment 5 --body-file note.md'",
        ] {
            assert!(wrapper_path_refusal(command).is_some_and(|s| s.contains("absolute path")), "{command}");
        }
        assert_eq!(body_files_out_of_reach("env -S '-C sub gh issue comment 5 --body-file note.md'"), ["note.md"]);
        assert_eq!(executed_scripts_split("env -S '-u NAME -P /bin -i -- python3' 'my file.py'").0, ["my file.py"]);
        assert_eq!(executed_scripts_split("env -S '-i sh' <task.sh").0, ["task.sh"]);
        assert!(is_outward("env -S '-S -S' 'echo test'"), "a third split stays opaque");
        assert!(is_outward("env -S 'echo' \"$value\""), "retain uncertainty in the suffix");
        assert_eq!(executed_scripts_split("env -S '-i ./task.sh'").0, ["./task.sh"]);
        assert!(!is_outward("env -S '-i -- echo hello'"));
        assert!(crate::policy::tool_gate::match_keyword("Bash", "env -S '-i -u NAME gh pr ready 1'", &[]).is_some());
    }

    #[test]
    fn assignments_do_not_end_the_wrapper_walk() {
        for setting in ["PAGER=/bin/cat", "A=1 B=/usr/bin/grep", "A=/bin/echo"] {
            let script = format!("{setting} env -C sub sh task.sh");
            assert!(wrapper_path_refusal(&script).is_some_and(|why| why.contains("absolute path")));
            assert_eq!(executed_scripts_split(&script).1, ["task.sh"]);
            let root = format!("{setting} sudo -R jail sh /fixed/task.sh");
            assert!(wrapper_path_refusal(&root).is_some_and(|why| why.contains("without the wrapper")));
            let body = format!("{setting} env -C sub gh issue comment 5 --body-file note.md");
            assert_eq!(body_files_out_of_reach(&body), ["note.md"]);
        }
        assert_eq!(wrapper_path_refusal("PAGER=/bin/cat echo env -C sub sh task.sh"), None);
    }

    #[test]
    fn changed_root_invalidates_absolute_paths_too() {
        for prefix in ["sudo -R jail", "sudo -Rjail", "sudo --chroot=jail", "/usr/bin/sudo --chroot jail",
                       "sudo -D sub -nR jail", "sudo -u user -R jail", "env -C sub sudo -R jail"] {
            for path in ["task.sh", "/fixed/task.sh"] {
                let line = format!("{prefix} sh {path}");
                assert!(wrapper_path_refusal(&line).is_some_and(|s| s.contains("without the wrapper")), "{line}");
                let (known, unknown) = executed_scripts_split(&line);
                assert!(!known.contains(&path.to_string()) && unknown.contains(&path.to_string()), "{line}");
            }
            let publish = format!("{prefix} gh issue comment 5 --body-file /fixed/note.md");
            assert_eq!(body_files_out_of_reach(&publish), ["/fixed/note.md"], "{prefix}");
            assert!(wrapper_path_refusal(&publish).is_some_and(|s| s.contains("without the wrapper")));
        }
        for data in ["echo sudo -R jail", "env -u TEST sh task.sh -R data",
                     "sudo -u user gh -R example/repo pr view 1", "sudo -p '-R' sh task.sh"] {
            assert_eq!(wrapper_path_refusal(data), None, "{data}");
        }
    }

    #[test]
    fn bsd_env_search_path_precedes_the_split_string() {
        for prefix in ["env -P /usr/bin", "env -iP /usr/bin", "env -P/bin", "env -P/Scripts"] {
            let command = format!("{prefix} -S 'gh pr ready 1'");
            assert!(is_outward(&command), "{command}");
            assert!(crate::policy::tool_gate::match_keyword("Bash", &command, &[]).is_some(), "{command}");
            assert!(crate::policy::read_only_rules::command_denial(&command).is_some(), "{command}");
            assert_eq!(executed_scripts_split(&format!("{prefix} python3 task.py")).0, ["task.py"]);
            assert!(!is_outward(&format!("{prefix} -S 'echo ready'")));
        }
    }

    #[test]
    fn parallel_replacements_can_supply_shell_programs() {
        for command in [
            "parallel sh -c {} :::: jobs",
            "parallel -j4 bash -ec '{1}' :::: jobs",
            "parallel 'sh -c {}' :::: jobs",
            "parallel -I % sh -c 'echo %' :::: jobs",
            "parallel -I% sh -c % :::: jobs",
            "parallel --replace=JOB bash -o pipefail -c JOB :::: jobs",
            "producer | parallel sh -c {}",
        ] {
            assert!(is_outward(command), "{command}");
        }
        for command in [
            "parallel sh -c 'echo ok' {} :::: jobs",
            "parallel echo {} :::: jobs",
            "parallel echo sh -c {} :::: jobs",
            "parallel 'printf %s sh -c {}' :::: jobs",
            "parallel -I % sh -c 'echo \"$1\"' name % :::: jobs",
        ] {
            assert!(!is_outward(command), "{command}");
        }
    }

    #[test]
    fn wrapper_directory_applies_only_to_its_child() {
        for prefix in ["env -C sub", "env -Csub", "env --chdir=sub", "/usr/bin/env --chdir sub",
            "sudo -D sub", "sudo -Dsub", "sudo --chdir=sub", "/usr/bin/sudo --chdir sub"] {
            let publish = format!("{prefix} gh issue comment 5 --body-file note.md");
            assert_eq!(body_files_out_of_reach(&publish), ["note.md"], "{prefix}");
            for program in ["sh task.sh", "python3 task.sh", "./task.sh", "sh -c 'sh task.sh'"] {
                let line = format!("{prefix} {program}");
                let (pinned, unknown) = executed_scripts_split(&line);
                assert!(!pinned.iter().any(|p| p.ends_with("task.sh")) && unknown.iter().any(|p| p.ends_with("task.sh")), "{line}: {pinned:?} {unknown:?}");
            }
            assert!(executed_scripts_split(&format!("{prefix} sh /fixed/task.sh")).0.contains(&"/fixed/task.sh".to_string()));
            assert!(body_files_out_of_reach(&format!("{prefix} gh issue comment 5 --body-file /fixed/note.md")).is_empty());
            assert!(executed_scripts_split(&format!("{prefix} true; sh task.sh")).0.contains(&"task.sh".to_string()));
        }
        assert_eq!(body_files_out_of_reach("env -C sub -S 'gh issue comment 5 --body-file note.md'"), ["note.md"]);
        assert_eq!(executed_scripts_split("env -C sub -S 'bash task.sh'").1, ["task.sh"]);
        for c in ["echo env -C sub; sh task.sh", "env -u NAME sh task.sh -C sub", "sudo -C 4 sh task.sh", "env -u '-C' sh task.sh"] {
            assert_eq!(executed_scripts_split(c).0, ["task.sh"], "{c}");
        }
    }

    #[test]
    fn grouped_here_strings_match_direct_shell_input() {
        for program in ["sh", "(sh)", "{ sh; }", "(echo start; (sh))"] {
            let command = format!("{program} <<< 'gh pr ready 1'");
            assert!(is_outward(&command), "{command}");
            assert!(crate::policy::tool_gate::match_keyword("Bash", &command, &[]).is_some());
            assert!(is_outward(&format!("{program} <<< \"$text\"")));
            assert!(!is_outward(&format!("{program} <<< 'echo ready'")));
        }
        assert!(!is_outward("(cat) <<< 'gh pr ready 1'; sh"));
        assert!(is_outward("(cat | sh) <<< 'gh pr ready 1'"));
    }

    #[test]
    fn script_options_preserve_the_file_and_its_directory() {
        for (command, expected) in [
            ("php --file=task.php data.txt", "task.php"),
            ("php -ftask.php data.txt", "task.php"),
            ("php --file=- arg.txt <task.php", "task.php"),
            ("node --require=./hook.js task.js", "./hook.js"),
            ("ruby -C sub task.rb", "sub/task.rb"),
            ("ruby -Csub task.rb", "sub/task.rb"),
            ("bun --cwd=sub run task.ts", "sub/task.ts"),
            ("bun --cwd sub run task.ts", "sub/task.ts"),
            ("ruby -C sub - arg.rb <task.rb", "task.rb"),
        ] {
            let (pins, _) = executed_scripts_split(command);
            assert!(pins.iter().any(|p| p.replace('\\', "/") == expected), "{command}: {pins:?}");
        }
    }

    #[test]
    fn interpreter_options_do_not_replace_the_script() {
        for (command, expected) in [
            ("python3 -W ignore -X dev task.py", "task.py"),
            ("python -uW ignore -Xdev task.py", "task.py"),
            ("python3 --check-hash-based-pycs always task.py", "task.py"),
            ("node --conditions debug task.js", "task.js"),
            ("ruby -I lib -r json task.rb", "task.rb"),
            ("perl -I lib task.pl", "task.pl"),
            ("php -c config.ini -d name=value task.php", "task.php"),
            ("php -f task.php -- argument.txt", "task.php"),
            ("deno run --config build.json task.ts", "task.ts"),
            ("bun --preload setup run task.ts", "task.ts"),
            ("python3 -X dev - arg.txt <task.py", "task.py"),
            ("node --input-type module - arg.txt <task.js", "task.js"),
            ("php -f - arg.txt <task.php", "task.php"),
        ] {
            assert_eq!(executed_scripts_split(command).0, [expected], "{command}");
        }
        for command in [
            "python3 -uc 'print(1)' arg.py", "python3 -um http.server arg.py",
            "node --eval 'console.log(1)' arg.js", "perl -ne 'print' arg.pl",
            "php -r 'echo 1;' arg.php", "bash -ec 'echo ok' arg.sh",
        ] {
            assert!(executed_scripts_split(command).0.is_empty(), "{command}");
        }
        assert_eq!(executed_scripts_split("node -r ./hook.js task.js").0, ["./hook.js", "task.js"]);
    }

    #[test]
    fn shells_share_the_option_cursor_for_input_and_inline_programs() {
        for command in [
            "bash -oec pipefail 'gh pr ready 1'",
            "bash -oe pipefail -c 'gh pr ready 1'",
            "bash -oO pipefail extglob -c 'gh pr ready 1'",
            "zsh -opipefail -c 'gh pr ready 1'",
            "echo 'gh pr ready 1' | sh -s -- arg.sh",
            "bash -s arg.sh <<'END'\ngh pr ready 1\nEND",
        ] {
            assert!(is_outward(command), "{command}");
            assert!(crate::policy::tool_gate::match_keyword("Bash", command, &[]).is_some(), "{command}");
            assert!(!executed_scripts_split(command).0.contains(&"arg.sh".into()), "{command}");
        }
    }

    #[test]
    fn group_redirects_reach_only_their_script_consumers() {
        for command in [
            "(bash) <job.sh", "{ bash; } <job.sh", "(echo start; (sh -s arg)) <job.sh",
            "(python3 - arg.py) <job.sh", "(bash) 3<job.sh <&3",
        ] {
            assert_eq!(executed_scripts_split(command).0, ["job.sh"], "{command}");
        }
        assert_eq!(executed_scripts_split("(sh task.sh) <data.txt").0, ["task.sh"]);
        assert!(executed_scripts_split("(cat) <data.txt; sh").0.is_empty());
        assert!(is_outward("(sh) <<'END'\ngh pr ready 1\nEND"));
        assert!(!is_outward("(cat) <<'END'\ngh pr ready 1\nEND\nsh"));
    }

    #[test]
    fn redirects_do_not_hide_a_short_publication_reading() {
        for lead in [">log ", "2>log >out ", ""] {
            let line = format!("gh {lead}issue comment 5 --body-file sh");
            // The original interpretation supplied an empty path. The
            // regular-file check would refuse it even if a file named sh
            // exists. Do not silently switch to publishing that file.
            assert!(extract(&line).is_err(), "{line}");
            let clear = format!("gh {lead}issue comment 5 -R sh --body-file note.md");
            assert_eq!(ok(&clear).files, ["note.md"]);
        }
    }

    #[test]
    fn script_arguments_do_not_launch_more_scripts() {
        for line in [
            "python3 driver.py env python3 task.py",
            "timeout 3 python3 driver.py env python3 task.py",
            "timeout -k 2 3 nice -n 5 python3 driver.py env python3 task.py",
            "env X=y timeout 3 python3 driver.py env -C sub python3 task.py",
            "xargs -n 1 python3 driver.py env python3 task.py",
            "python3 -W ignore driver.py <input.txt env -C sub python3 task.py",
            "env python3 driver.py sh task.sh",
            "python3 driver.py env -S 'python3 task.py'",
            "python3 driver.py sh -c 'python3 task.py'",
        ] {
            assert_eq!(executed_scripts_split(line), (vec!["driver.py".into()], vec![]), "{line}");
            assert_eq!(wrapper_path_refusal(line), None, "{line}");
        }
        assert_eq!(executed_scripts_split("node -r setup.js main.js env python3 task.py").0, ["setup.js", "main.js"]);
        assert_eq!(executed_scripts_split("python3 driver.py $(python3 task.py)").0, ["task.py", "driver.py"]);
        assert_eq!(executed_scripts_split("sh -c 'env python3 task.py'").0, ["task.py"]);
        assert_eq!(executed_scripts_split("xargs env python3 task.py").0, ["task.py"]);
        assert!(is_outward("python3 driver.py gh pr ready 1"));
        assert!(executed_scripts_split("timeout 3 echo python3 driver.py env python3 task.py").0.is_empty());
    }

    #[test]
    fn stacked_launchers_keep_the_inner_directory_change() {
        for line in [
            "env MODE=test timeout 3 env -C sub python3 task.py",
            "env MODE=test timeout 3 env -S '-C sub python3' task.py",
            "timeout 3 env MODE=test timeout 2 env -C sub python3 task.py",
        ] {
            assert!(wrapper_path_refusal(line).is_some(), "{line}");
        }
    }

    #[test]
    fn launchers_keep_directly_executed_paths_behind_wrappers() {
        let refusal = wrapper_path_refusal("env -C sub ./task.sh").expect("a relative executable needs its folder");
        assert!(refusal.contains("absolute path"));
        for launcher in ["timeout 3", "nice", "nohup", "xargs", "command timeout 3"] {
            let relative = format!("{launcher} env -C sub ./task.sh");
            assert_eq!(wrapper_path_refusal(&relative), Some(refusal), "{relative}");
            assert_eq!(executed_scripts_split(&relative).1, ["./task.sh"], "{relative}");
            let absolute = format!("{launcher} env -C sub /work/task.sh");
            assert_eq!(wrapper_path_refusal(&absolute), None, "{absolute}");
            assert_eq!(executed_scripts_split(&absolute), (vec!["/work/task.sh".into()], vec![]), "{absolute}");
        }
        assert!(wrapper_path_refusal("timeout 3 sudo -R root /work/task.sh").is_some());
        assert_eq!(executed_scripts_split("timeout 3 env -C sub echo ./task.sh"), (vec![], vec![]));
    }

    #[test]
    fn script_arguments_do_not_change_the_shell_folder() {
        for line in [
            "python3 driver.py; env -C sub sh task.sh",
            "python3 driver.py && env -C sub sh task.sh",
            "python3 driver.py $(env -C sub sh task.sh)",
            "sh -c 'env -C sub sh task.sh'",
            "python3 driver.py env -C sub gh issue comment 5 --body-file note.md",
            "python3 driver.py sudo -R root sh /work/task.sh",
            "python3 -c 'pass' env -C sub sh task.sh",
            "node -r setup.js -e code env -C sub sh task.sh",
        ] {
            assert!(wrapper_path_refusal(line).is_some(), "{line}");
        }
        let line = "python3 driver.py env -C sub sh task.sh";
        assert_eq!(wrapper_path_refusal(line), None, "{line}");
        assert_eq!(executed_scripts_split(line), (vec!["driver.py".into()], vec![]));
    }

    #[test]
    fn a_script_argument_is_not_a_job_runner() {
        assert!(!is_outward("python3 example.py parallel"));
        assert!(is_outward("timeout 10 parallel"));
        assert!(is_outward("parallel < jobs"));
        assert!(is_outward("xargs -I% sh -c 'echo \"%\"'"));
        assert!(!is_outward("xargs -I% sh -c 'echo \"$1\"' name %"));
    }

    #[test]
    fn an_option_value_that_names_a_program_keeps_the_remaining_arguments() {
        use crate::policy::{data_reads, read_only_rules, Policy};
        let policy = Policy { production_reads: vec!["reader run prod".into()], ..Policy::default() };
        for name in ["sh", "gh", "curl", "ssh", "eval"] {
            let read = format!("reader -p {name} run >result prod");
            assert!(data_reads::match_command(&policy, &read).is_some(), "{read}");
            let git = format!("git -C {name} commit -m text");
            assert!(read_only_rules::command_denial(&git).is_some(), "{git}");
            assert!(read_only_rules::claude_denial(&git, true).is_some(), "{git}");
            assert_eq!(write_word(&format!("reader -p {name} run delete item")).as_deref(), Some("delete"));
            assert!(executed_scripts_split(&format!("bash --rcfile {name} check.sh")).0.contains(&"check.sh".to_string()));
        }
        assert!(is_outward("bash --rcfile sh -c 'gh pr ready 1'"));
        assert!(is_outward("timeout 2 sh -c 'gh pr ready 1'"));
        assert_eq!(ok("gh issue comment 5 -R sh --body-file note.md").files, ["note.md"]);
    }

    #[test]
    fn command_sources_are_distinct_from_data_arguments() {
        let runs = commands_run("env -C sub -S 'git push'");
        let push = runs.iter().find(|run| run.tool == "git").unwrap();
        assert!(push.around.is_empty());
        assert_eq!(push.prefix, ["env", "-C", "sub"]);
        for c in [
            "echo 'gh pr ready 1' | parallel",
            "parallel <<'END'\ngh pr ready 1\nEND",
            "env -S 'gh pr ready 1'",
            "env -Sgh pr ready 1",
            "env --split-string='gh pr ready' 1",
            "timeout 3 /usr/bin/env -iS 'gh pr ready 1'",
        ] {
            assert!(is_outward(c), "{c}");
            assert!(crate::policy::tool_gate::match_keyword("Bash", c, &[]).is_some(), "{c}");
            assert!(crate::policy::read_only_rules::command_denial(c).is_some(), "{c}");
        }
        for c in [
            "producer | parallel", "parallel :::: jobs", "parallel -a jobs",
            "parallel < jobs", "parallel --arg-file=jobs", "parallel --unknown n :::: jobs",
            "parallel {} :::: jobs", "env -S \"$commands\"", "producer | xargs sh -c",
            "xargs -I{} sh -c '{}' < jobs",
        ] {
            assert!(is_outward(c), "{c}");
        }
        for c in [
            "producer | xargs", "xargs -n 1 echo < jobs", "producer | parallel echo",
            "parallel -a jobs echo {}", "parallel echo :::: jobs",
            "env -S 'echo hello'", "env -S 'python3 -u' check.py", "echo parallel",
        ] {
            assert!(!is_outward(c), "{c}");
        }
        for c in ["parallel 'cat .env' ::: one", "/usr/bin/env -S 'cat .env'", "parallel :::: .env"] {
            assert!(crate::policy::private_path::private_path_refusal(c, None, None, None, None, true).is_some(), "{c}");
        }
    }

    #[test]
    fn a_pipe_keeps_its_producer_across_newlines() {
        for join in ["|\n", "|&\n", "|\n\n  ", "| # continue\n  # still here\n"] {
            let line = format!("echo 'gh pr ready 1' {join}sh");
            assert!(is_outward(&line), "{line}");
            assert!(crate::policy::tool_gate::match_keyword("Bash", &line, &[]).is_some());
            assert!(crate::policy::read_only_rules::command_denial(&line).is_some());
            assert!(is_outward(&format!("producer {join}bash")));
            assert!(!is_outward(&format!("echo 'echo ready' {join}bash")));
        }
        let here = "cat <<'END' |\ngh issue comment 5 --body-file note.md\nEND\nsh";
        assert_eq!(ok(here).files, ["note.md"]);
        assert!(!is_outward("echo 'gh pr ready 1' | cat\nsh"));
        assert!(!is_outward("echo 'gh pr ready 1' ||\nsh"));
    }

    fn texts(command: &str) -> Vec<Vec<String>> {
        segments(command)
            .into_iter()
            .map(|s| s.words.into_iter().map(|w| w.text).collect::<Vec<_>>())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// `&>` is one redirection: what stands behind its target belongs to the
    /// same command. Any other `&` still ends it.
    #[test]
    fn both_outputs_in_one_redirection_do_not_end_the_command() {
        for (command, words) in [
            ("tool a &>out b c", vec![vec!["a", "b", "c"], vec!["c"]]),
            ("tool a &> out b", vec![vec!["a", "b"], vec![]]),
            ("tool a&>>out b", vec![vec!["a", "b"], vec![]]),
            ("tool a &>>  out b", vec![vec!["a", "b"], vec![]]),
            ("tool a &>|out b", vec![vec!["a", "b"], vec![]]),
            ("tool a >&|out b", vec![vec!["a", "b"]]),
            ("tool 5 &>out b", vec![vec!["5", "b"], vec![]]),
            ("tool a &>out", vec![vec!["a"]]),
            ("tool a &>/dev/null; other b", vec![vec!["a"], vec!["b"]]),
            ("tool a &>out & other b", vec![vec!["a"], vec!["b"]]),
            ("tool a &>out && other b", vec![vec!["a"], vec!["b"]]),
            ("tool a &>out | other b", vec![vec!["a"], vec!["b"]]),
            ("tool a & other b", vec![vec!["a"], vec!["b"]]),
            ("tool a >out & other b", vec![vec!["a"], vec!["b"]]),
            ("tool a '&>' b", vec![vec!["a", "&>", "b"]]),
            ("tool a \\&\\> b", vec![vec!["a", "&>", "b"]]),
            ("tool \"a &> b\" c", vec![vec!["a &> b", "c"]]),
        ] {
            let runs: Vec<Vec<String>> =
                commands_run(command).into_iter().map(|run| run.words.into_iter().map(|w| w.text).collect()).collect();
            assert_eq!(runs, words, "{command}");
        }
        // The second reading is what a shell without `&>` runs.
        let tools: Vec<String> = commands_run("tool a &>out other b").into_iter().map(|run| run.tool).collect();
        assert_eq!(tools, ["tool", "other"]);
        let ends: Vec<SegmentEnd> = segments("a &>x b & c").iter().map(|s| s.end).collect();
        assert_eq!(ends, [SegmentEnd::Background, SegmentEnd::Other]);
    }

    /// The number of `2>` is no word of the command, and `2>&1` takes none.
    #[test]
    fn a_redirection_takes_its_number_and_its_target_only() {
        for (command, words) in [
            ("tool a 2>&1 b", vec!["a", "b"]),
            ("tool a 2>&- 3>out b", vec!["a", "b"]),
            ("tool 5 >out b", vec!["5", "b"]),
            ("tool 5 2>out b", vec!["5", "b"]),
            ("tool 12>out b", vec!["b"]),
            ("tool a2>out b", vec!["a2", "b"]),
            ("tool '2'>out b", vec!["2", "b"]),
            ("tool >&2 a", vec!["a"]),
        ] {
            let runs = commands_run(command);
            assert_eq!(runs.len(), 1, "{command}");
            let own: Vec<&str> = runs[0].words.iter().map(|w| w.text.as_str()).collect();
            assert_eq!((runs[0].tool.as_str(), own), ("tool", words), "{command}");
        }
        for command in [
            "2>&1 gh pr merge 5",
            ">&2 gh pr merge 5",
            "2>out gh pr merge 5",
            "xargs 2>&1 gh pr merge",
            "sh 2>&1 -c 'gh pr merge 5'",
            "sh -c 2>out 'gh pr merge 5'",
            "eval 2>out gh pr merge 5",
            "ssh >out host gh pr merge 5",
        ] {
            let found = commands_run(command).iter().any(|run| run.tool == "gh" && run.args.starts_with(&["pr".into(), "merge".into()]));
            assert!(found, "{command}");
        }
        // The option behind `2>&1` is read.
        assert_eq!(extract("gh issue comment 5 2>&1 --body-file notes.md").unwrap().files, ["notes.md"]);
        assert_eq!(extract("gh issue comment 5 2>&1 -b text").unwrap().inline, ["text"]);
    }

    /// The publication check reads the whole call, and knows a file that such
    /// a redirection writes.
    /// The words behind one redirection of both outputs end at the next: the
    /// second reading of a line is never longer than the line.
    #[test]
    fn the_second_reading_of_a_line_reads_no_word_twice() {
        let line = format!("true {}", "&>f run x ".repeat(3000));
        let segs = segments(&line);
        let pieces: Vec<Segment> = segs.iter().flat_map(read_without_both_outputs).collect();
        assert_eq!((segs.len(), pieces.len()), (1, 3000));
        assert!(pieces.iter().map(|piece| piece.words.len()).sum::<usize>() <= segs[0].words.len());
        let texts = |command: &str| -> Vec<Vec<String>> {
            let segs = segments(command);
            segs.iter().flat_map(read_without_both_outputs).map(|s| s.words.into_iter().map(|w| w.text).collect()).collect()
        };
        assert_eq!(texts("a &>f b c &>>g -d &>h e"), [vec!["b", "c"], vec!["e"]]);
        assert_eq!(texts("a &>f"), Vec::<Vec<String>>::new());
        let tools = |command: &str| commands_run(command).into_iter().map(|run| run.tool).collect::<Vec<_>>();
        assert_eq!(tools("a &>f b &>g c; d"), ["a", "b", "c", "d"]);
    }

    #[test]
    fn both_outputs_in_one_redirection_hide_nothing_a_call_publishes() {
        for command in ["gh api repos/o/r/issues &>out -f title=x", "gh api repos/o/r &>>out -X DELETE"] {
            assert!(is_outward(command), "{command}");
        }
        for command in ["gh api repos/o/r/issues &>out", "gh api repos/o/r/issues &>out --jq .x", "ls &>out -la"] {
            assert!(!is_outward(command), "{command}");
        }
        let found = extract("gh issue comment 5 &>out --body-file notes.md").unwrap();
        assert_eq!(found.files, ["notes.md"]);
        assert!(extract("cat x &> notes.md && gh issue comment 5 --body-file notes.md").is_err());
    }

    /// The file a redirection names is no word of a `gh api` call, whatever it
    /// is called.
    #[test]
    fn the_name_of_a_redirections_file_makes_no_read_of_a_write() {
        for op in [">", ">>", "2>", "&>", "<", ">|"] {
            for command in [
                format!("gh api repos/o/r -X DELETE {op}--method=GET"),
                format!("gh api repos/o/r -X DELETE {op} -XGET"),
                format!("gh api repos/o/r/issues -f title=x {op}--method=GET"),
                format!("gh api {op}repos/o/r graphql"),
            ] {
                assert!(is_outward(&command), "{command}");
                assert!(!commands_run(&command)[0].is_api_get, "{command}");
            }
            for command in [format!("gh api repos/o/r {op}-XDELETE"), format!("gh api {op}out repos/o/r --jq .x")] {
                assert!(!is_outward(&command), "{command}");
            }
        }
    }

    /// The file a redirection names starts nothing, sets nothing and wraps
    /// nothing, wherever it stands.
    #[test]
    fn the_name_of_a_redirections_file_is_no_word_in_front_of_a_command() {
        for (command, prefix, behind) in [
            (">env gh pr view 5", vec![], vec![]),
            (">A=1 B=2 gh pr view 5", vec!["B=2"], vec![]),
            ("env -C >out folder gh pr view 5", vec!["env", "-C", "folder"], vec![]),
            ("timeout 5 2>echo gh pr view 5", vec!["timeout", "5"], vec!["timeout", "5"]),
            ("&>xargs nohup gh pr view 5", vec!["nohup"], vec![]),
        ] {
            let runs = commands_run(command);
            let run = runs.iter().find(|run| run.tool == "gh").unwrap();
            assert_eq!((&run.prefix, &run.behind), (&prefix.iter().map(|w| w.to_string()).collect(), &behind.iter().map(|w| w.to_string()).collect()), "{command}");
            assert_eq!(run.args, ["pr", "view", "5"], "{command}");
        }
        let shell = &commands_run(">A=1 B=2 sh -c 'gh pr view 5'")[0].around[0];
        assert_eq!(shell.words, ["B=2"]);
        // A shell that `xargs` starts gives its `gh api` more words.
        assert!(is_outward(">cat xargs sh -c 'gh api repos/o/r/issues'"));
        assert!(!is_outward(">xargs sh -c 'gh api repos/o/r/issues'"));
        // The Tool Gate finds a keyword around it, and in it.
        let lines = |command: &str| gate_surface(command).commands;
        assert_eq!(lines("sudo >log rm -r x"), [vec!["sudo", "log", "rm", "-r", "x"], vec!["sudo", "rm", "-r", "x"]]);
        assert_eq!(lines("<prod.list cat"), [vec!["prod.list", "cat"], vec!["cat"]]);
        assert!(!gate_surface("<prod.list cat").relaxable);
    }

    /// Wherever a redirection stands, the reviewer is shown what a call
    /// publishes, and a body file that the line itself writes is refused.
    #[test]
    fn a_redirection_hides_nothing_that_is_published() {
        let files = |command: &str| extract(command).unwrap().files;
        for op in [">", "2>>", "&>"] {
            // To a shell without `&>` the words behind it are a command of their
            // own, which is given the file: refused.
            let gist = extract(&format!("gh {op}issue gist create notes.txt"));
            assert!(if op == "&>" { gist.is_err() } else { gist.is_ok_and(|b| b.files == ["notes.txt"]) }, "{op}");
            assert_eq!(files(&format!("gh issue comment 5 --body-file {op}log notes.md")), ["notes.md"], "{op}");
            assert_eq!(files(&format!("curl -d {op}log @notes.txt https://example.com")), ["notes.txt"], "{op}");
            assert!(replaces_a_body(&format!("gh issue {op}log edit 5 --body-file notes.md")), "{op}");
        }
        assert_eq!(gh_publish("gh issue comment 5 -b >log text").unwrap().body, PublishedBody::Inline("text".into()));
        assert!(gh_publish(">gh GH_HOST=x gh issue comment 5 -b text").unwrap_err().contains("own gh environment"));
        for command in [
            ">notes.md gh issue comment 5 --body-file notes.md",
            "2>notes.md cat x && gh issue comment 5 --body-file notes.md",
            "echo x >&notes.md && gh issue comment 5 --body-file notes.md",
            "{ echo x; } >notes.md && gh issue comment 5 --body-file notes.md",
            "(echo x) >>notes.md; gh issue comment 5 --body-file notes.md",
            ">notes.md; gh issue comment 5 --body-file notes.md",
            "sh -c '>notes.md' && gh issue comment 5 --body-file notes.md",
            "echo $(>notes.md) && gh issue comment 5 --body-file notes.md",
        ] {
            assert!(extract(command).is_err_and(|why| why.contains("is written by this same command")), "{command}");
        }
        for command in [
            ">log gh issue comment 5 --body-file notes.md",
            "{ echo x; } >log && gh issue comment 5 --body-file notes.md",
            "<notes.md wc -l && gh issue comment 5 --body-file notes.md",
            "echo x >&2 notes.md; gh issue comment 5 --body-file notes.md",
            "cat 2>&1 notes.md && gh issue comment 5 --body-file notes.md",
        ] {
            assert_eq!(files(command), ["notes.md"], "{command}");
        }
    }

    /// What a shell runs is found beside any redirection.
    #[test]
    fn a_redirection_hides_no_script_text() {
        for command in [
            "bash -o >out pipefail -c 'gh pr merge 5'",
            "bash -c >out 'gh pr merge 5'",
            "<<<'gh pr merge 5' bash",
            "bash <<<'gh pr merge 5'",
            "printf 2>'#' 'gh pr merge 5' | sh",
            "echo 'gh pr merge 5' 2>/dev/null | sh",
        ] {
            let runs = commands_run(command);
            assert!(runs.iter().any(|run| run.tool == "gh" && run.args == ["pr", "merge", "5"]), "{command}: {runs:?}");
        }
    }

    /// Feedback #260: every edit that carries a body, whatever stands around
    /// it, and nothing that adds text or changes something else.
    #[test]
    fn an_edit_that_replaces_a_body_is_known_in_every_form() {
        for yes in [
            "gh issue edit 5 --body-file b.md",
            "gh pr edit https://github.com/o/r/pull/9 -F b.md -R o/r",
            "gh pr edit my-branch --body=text",
            "gh issue edit 5 -btext",
            "cd sub && gh issue edit 5 --body-file b.md",
            "GH_HOST=ghe.example.com gh issue edit 5 -b text",
        ] {
            assert!(replaces_a_body(yes), "{yes}");
        }
        for no in [
            "gh issue edit 5 --add-label bug",
            "gh issue edit 5 --title 'a title'",
            "gh issue create --title t --body-file b.md",
            "gh issue comment 5 --body 'pr edit'",
            "gh pr view 5",
        ] {
            assert!(!replaces_a_body(no), "{no}");
        }
    }

    /// Feedback #83: gh's own rule decides whether a `gh api` call is a GET,
    /// and only a GET escapes the outward class — EYES' table, both columns.
    #[test]
    fn a_gh_api_get_is_not_outward_but_every_write_shape_still_is() {
        for get in [
            "gh api repos/o/r/issues",
            "gh api -X GET search/issues -f q=x",
            "gh api --method GET repos/o/r/issues -F per_page=5",
            "gh api --method=get repos/o/r/pulls --paginate --jq '.[].number'",
            "gh api repos/o/r/issues/comments/12 -H 'Accept: application/vnd.github+json'",
            "gh api -i repos/o/r",
        ] {
            assert!(!is_outward(get), "a GET publishes nothing: {get}");
            assert!(is_gh_api_read(get), "a pure read: {get}");
        }
        for write in [
            "gh api repos/o/r/issues -f title=x",
            "gh api --input b.json repos/o/r/issues",
            "gh api -XPOST repos/o/r/issues",
            "gh api --method=PATCH repos/o/r/issues/5",
            "gh api --method DELETE repos/o/r/issues/comments/5",
            "gh api graphql -f query='mutation { x }'",
            "gh api /graphql",
            "gh api repos/o/r/issues -H 'X-HTTP-Method-Override: DELETE'",
            "gh api -F body=@notes.md repos/o/r/issues/5/comments",
            "gh api --raw-field body=hi repos/o/r/issues/5/comments",
            "gh api $EP",
            "gh api repos/o/r/issues -X",
            // Combined short flags (EYES d2f1cdc4): gh's parser reads `-iXPOST`
            // as `-i -X POST`, `-iFbody=x` as `-i -F body=x`. An exact flag
            // table refuses them; so does any flag it does not know.
            "gh api -iXPOST repos/o/r/issues/5/comments -iFbody=hi",
            "gh api -iXPOST repos/o/r/issues/5/comments",
            "gh api -if title=x repos/o/r/issues",
            "gh api -iFbody=x repos/o/r/issues/5/comments",
            "gh api -iH 'X-HTTP-Method-Override: DELETE' repos/o/r/issues/5",
            "gh api --unknown-flag repos/o/r",
            // A field or body read from a FILE leaves the machine, GET or not.
            "gh api -X GET -F q=@secrets.txt search/issues",
            "gh api -X GET --input body.json repos/o/r/issues",
            "gh api --input - repos/o/r/issues",
        ] {
            assert!(is_outward(write), "still outward: {write}");
            assert!(!is_gh_api_read(write), "not a pure read: {write}");
        }
        // A GET inside a longer line is a read only when the rest is a read
        // filter: a shell or a second command keeps the whole line gated.
        assert!(is_gh_api_read("gh api repos/o/r | jq .name"));
        assert!(is_gh_api_read("gh api repos/o/r/issues --paginate | grep -c open | head -1"));
        for not_pure in [
            "gh api repos/o/r | sh",
            "gh api repos/o/r && gh issue comment 5 -b x",
            "gh api repos/o/r; rm -rf x",
            "gh api repos/o/r > out.json",
            "gh api repos/o/r | tee out.json",
            "cat x | gh api repos/o/r",
            "timeout 30 gh api repos/o/r",
            "ENV=1 gh api repos/o/r",
        ] {
            assert!(!is_gh_api_read(not_pure), "not a pure read: {not_pure}");
        }
        assert!(is_outward("gh api repos/o/r && gh issue comment 5 -b x"));
        assert!(is_outward("gh api repos/o/r | sh"), "a shell fed from the read is opaque");
        assert!(!is_outward("gh api repos/o/r | jq .name"));
    }

    /// s-8762e38a: a GET whose endpoint is a double-quoted word holding a
    /// variable publishes nothing and no longer summons the reviewer — and
    /// nothing else computed by the shell got in with it. The no-approval
    /// read path keeps refusing every expansion: such a read still parks for
    /// the user.
    #[test]
    fn a_quoted_variable_in_the_endpoint_is_still_a_get_and_nothing_else_is() {
        for get in [
            r#"gh api "repos/o/r/pulls/$n""#,
            r#"gh api "repos/o/r/pulls/${n}/files" --jq '.[].filename'"#,
            r#"gh api "/repos/$OWNER/$REPO" -H 'Accept: application/vnd.github+json'"#,
            r#"gh api -X GET "search/issues?q=$Q""#,
            r#"gh api "repos/o/r/issues/$(cat n.txt)""#,
            "for n in 7 8 9; do gh api \"repos/o/r/pulls/$n\" | jq -r .title; done",
        ] {
            assert!(!is_outward(get), "a GET publishes nothing: {get}");
            assert!(!is_gh_api_read(get), "but it is not a no-approval read: {get}");
        }
        for outward in [
            "gh api repos/o/r/pulls/$n",                       // unquoted: may word-split
            r#"gh api "$EP""#,                                 // no literal start at all
            r#"gh api "/$EP""#,                                // a slash is not a start
            r#"gh api "-$x""#,                                 // could become a flag
            r#"gh api "gra$x""#,                               // could become graphql
            r#"gh api "Graph$x""#,                             // case does not help
            r#"gh api "repos/o/r/issues" -H "X-$h: y""#,       // computed flag value
            r#"gh api "repos/o/r/issues/$n" -f title="$t""#,   // a computed body
            r#"gh api "repos/$o" "repos/$r""#,                 // two computed words
            r#"gh api repos/o/r "extra/$x""#,                  // computed second positional
            r#"gh api "repos/$(gh pr comment 5 -b x)""#,       // the substitution publishes
        ] {
            assert!(is_outward(outward), "still outward: {outward}");
            assert!(!is_gh_api_read(outward), "not a pure read: {outward}");
        }
    }

    #[test]
    fn words_record_where_their_expansions_sat() {
        let w = |cmd: &str| segments(cmd)[0].words.last().unwrap().clone();
        let q = w(r#"gh api "repos/o/r/pulls/$n""#);
        assert!(q.dynamic && !q.unquoted_dynamic);
        assert_eq!(q.literal_prefix, "repos/o/r/pulls/");
        let u = w("gh api repos/$n");
        assert!(u.dynamic && u.unquoted_dynamic);
        assert_eq!(u.literal_prefix, "repos/");
        let mixed = w(r#"gh api "repos/$o"/$r"#);
        assert!(mixed.unquoted_dynamic, "one unquoted expansion taints the word");
        let escaped = w(r#"gh api "repos/\$literal""#);
        assert!(!escaped.dynamic, "an escaped dollar is text");
        assert_eq!(escaped.literal_prefix, "repos/$literal");
        let plain = w("gh api repos/o/r");
        assert!(!plain.dynamic);
        assert_eq!(plain.literal_prefix, "repos/o/r");
    }

    /// Feedback #55: the scripts a command RUNS — a shell or interpreter given a
    /// file, `source`, a path executed directly — and nothing that is not a
    /// file: an inline `-c`, a module, stdin, a bare name.
    #[test]
    fn the_scripts_a_command_runs_are_found_and_nothing_else_is() {
        let scripts = |c: &str| executed_scripts_split(c).0;
        assert_eq!(scripts("bash /tmp/hardcheck.sh"), ["/tmp/hardcheck.sh"]);
        assert_eq!(scripts("bash -x -o pipefail scripts/deploy.sh --dry"), ["scripts/deploy.sh"]);
        assert_eq!(scripts("sh ./check.sh && python3 tools/report.py out.json"), ["./check.sh", "tools/report.py"]);
        assert_eq!(scripts("./deploy.sh prod"), ["./deploy.sh"]);
        // After a `cd`, the path is the command's to resolve, not bot-hq's:
        // listed, but on the unpinnable side.
        assert!(scripts("cd x && ../bin/run.sh").is_empty(), "resolvable: none");
        assert_eq!(executed_scripts_split("cd x && ../bin/run.sh"), (vec![], vec!["../bin/run.sh".to_string()]));
        assert_eq!(executed_scripts_split("cd sub && ./run.sh"), (vec![], vec!["./run.sh".to_string()]));
        assert_eq!(
            executed_scripts_split("bash pre.sh && cd sub && bash ./run.sh"),
            (vec!["pre.sh".to_string()], vec!["./run.sh".to_string()])
        );
        assert_eq!(scripts("source ./env.sh && node scripts/x.mjs"), ["./env.sh", "scripts/x.mjs"]);
        assert_eq!(scripts("ENV=prod /tmp/finalcheck.sh | tee out.txt"), ["/tmp/finalcheck.sh"]);
        for none in [
            "bash -c 'echo hi'",
            "python3 -c 'print(1)'",
            "python3 -m pytest",
            "bash deploy",
            "bash",
            "cat x.sh | sh",
            "gh issue comment 5 --body-file notes.md",
            "bash $SCRIPT",
            "ls -la",
        ] {
            assert!(scripts(none).is_empty(), "{none}: {:?}", scripts(none));
        }
    }

    /// The script is pinned, and not the file that a redirection beside it names.
    #[test]
    fn a_redirection_hides_no_script() {
        for (command, script) in [
            ("bash >out.log scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -o >out.log pipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("python3 2>err.log tools/report.py", "tools/report.py"),
            ("source &>out.log ./env.sh", "./env.sh"),
            (">/tmp/out.log ./deploy.sh", "./deploy.sh"),
            ("bash <scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash 2>err.log <scripts/deploy.sh", "scripts/deploy.sh"),
            ("<scripts/deploy.sh bash -x", "scripts/deploy.sh"),
            ("</tmp/deploy.sh bash", "/tmp/deploy.sh"),
            ("bash scripts/deploy.sh <answers.txt", "scripts/deploy.sh"),
        ] {
            assert_eq!(executed_scripts_split(command), (vec![script.to_string()], vec![]), "{command}");
        }
        assert_eq!(executed_scripts_split(">log cd sub && ./run.sh"), (vec![], vec!["./run.sh".to_string()]));
        assert_eq!(executed_scripts_split("bash -c 'true' <answers.txt"), (vec![], vec![]));
    }

    /// To an interpreter `-` is the program, to a shell the end of its options.
    #[test]
    fn a_lone_dash_is_the_input_or_ends_the_options() {
        for (command, script) in [
            ("python3 -u - prod.env <tools/report.py", "tools/report.py"),
            ("perl -- - prod.env <tools/report.pl", "tools/report.pl"),
            ("bash - scripts/deploy.sh prod.env <answers.txt", "scripts/deploy.sh"),
        ] {
            assert_eq!(executed_scripts_split(command), (vec![script.to_string()], vec![]), "{command}");
        }
    }

    /// The value of `o` is no script, wherever the letter stands in its word.
    #[test]
    fn a_shells_letters_in_one_word_hide_no_script() {
        for (command, script) in [
            ("sh -oex pipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash +oe pipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -oO pipefail extglob scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -oo pipefail errexit scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -oes pipefail prod.env <scripts/deploy.sh", "scripts/deploy.sh"),
            ("zsh -opipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("zsh -eo pipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("ksh -oposix scripts/deploy.sh <answers.txt", "scripts/deploy.sh"),
        ] {
            assert_eq!(executed_scripts_split(command), (vec![script.to_string()], vec![]), "{command}");
        }
    }

    /// A shell's options are not an interpreter's.
    #[test]
    fn a_shells_options_hide_no_script() {
        for (command, script) in [
            ("bash <scripts/deploy.sh -s", "scripts/deploy.sh"),
            ("bash <scripts/deploy.sh -e", "scripts/deploy.sh"),
            ("bash -s prod.env <scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -es -- prod.env <scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash /dev/stdin prod.env <scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash /dev/fd/3 prod.env 3<scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash /dev/shm/deploy.sh", "/dev/shm/deploy.sh"),
            ("bash /dev/shm/deploy.sh <answers.txt", "/dev/shm/deploy.sh"),
            ("bash /dev/fd/../shm/deploy.sh <answers.txt", "/dev/fd/../shm/deploy.sh"),
            ("bash -e scripts/deploy.sh", "scripts/deploy.sh"),
            ("sh -m scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash +x scripts/deploy.sh", "scripts/deploy.sh"),
            ("bash -eo pipefail scripts/deploy.sh", "scripts/deploy.sh"),
            ("python3 -s tools/report.py", "tools/report.py"),
            ("python3 -O tools/report.py", "tools/report.py"),
        ] {
            assert_eq!(executed_scripts_split(command), (vec![script.to_string()], vec![]), "{command}");
        }
        assert_eq!(executed_scripts_split("bash --rcfile ./rc.sh ./x.sh").0, ["./rc.sh", "./x.sh"]);
        for command in ["bash -s prod.env", "bash -s -c true <answers.txt", "perl -e 'print <>' <answers.txt", "python3 -m http.server"] {
            assert_eq!(executed_scripts_split(command), (vec![], vec![]), "{command}");
        }
    }

    /// A file that is opened beside the script's own does not take its place.
    #[test]
    fn a_second_input_hides_no_script() {
        let scripts = |command: &str| executed_scripts_split(command).0;
        for command in [
            "bash <scripts/deploy.sh 3<config.txt",
            "bash 3<config.txt <scripts/deploy.sh",
            "3<config.txt bash <scripts/deploy.sh -x",
            "bash 3<scripts/deploy.sh 4<config.txt <&3",
            "bash <>scripts/deploy.sh 3<>config.txt",
            "python3 <scripts/deploy.sh 3<config.txt",
        ] {
            assert!(scripts(command).contains(&"scripts/deploy.sh".to_string()), "{command}");
        }
        // With a script among its words what it opens is no script.
        assert_eq!(scripts("bash scripts/deploy.sh <answers.txt 3<config.txt"), ["scripts/deploy.sh"]);
    }

    /// #213, #220: the one `cd` bot-hq follows, and the forms it does not.
    #[cfg(unix)]
    #[test]
    fn only_a_leading_literal_cd_joined_by_and_names_the_folder() {
        for (command, folder) in [
            ("cd /srv/app && bash scripts/x.sh", "/srv/app"),
            ("  cd '/srv/my app' && ./x.sh", "/srv/my app"),
            ("cd /srv/app &&\n./x.sh | tee out.txt", "/srv/app"),
            ("cd /srv/app && ./x.sh; echo done", "/srv/app"),
            ("cd /srv/app && ./x.sh || echo failed", "/srv/app"),
            ("cd /srv/app && ./x.sh &> out.txt", "/srv/app"),
            ("cd /srv/app && ./x.sh 2>&1", "/srv/app"),
        ] {
            assert_eq!(leading_folder(command).as_deref(), Some(folder), "{command}");
        }
        for command in [
            "bash scripts/x.sh",
            "cd app && ./x.sh",
            "cd ~/app && ./x.sh",
            "cd \"$DIR\" && ./x.sh",
            "cd /srv/$APP && ./x.sh",
            "cd /srv/* && ./x.sh",
            "cd /srv/link/../app && ./x.sh",
            "cd /srv/app; ./x.sh",
            "cd /srv/app || ./x.sh",
            "cd /srv/app\n./x.sh",
            "cd /srv/app & ./x.sh",
            "cd /srv/app && true & ./x.sh",
            "cd -P /srv/app && ./x.sh",
            "cd /srv/app > /dev/null && ./x.sh",
            "(cd /srv/app && ./x.sh)",
            "{ cd /srv/app && ./x.sh; }",
            "true && cd /srv/app && ./x.sh",
            "X=1 cd /srv/app && ./x.sh",
            "sh -c 'cd /srv/app && ./x.sh'",
            "pushd /srv/app && ./x.sh",
            "cd",
            "",
        ] {
            assert_eq!(leading_folder(command), None, "{command}");
        }
    }

    /// #213, #220: a relative script behind the leading `cd`, and an absolute
    /// or `~/` one behind any `cd`, can be resolved; the rest as before.
    #[cfg(unix)]
    #[test]
    fn scripts_behind_a_cd_are_split_by_whether_their_folder_is_known() {
        for (command, known, unknown) in [
            ("cd /srv/app && bash scripts/x.sh", "scripts/x.sh", ""),
            ("cd /srv/app && ./x.sh --all", "./x.sh", ""),
            ("cd /srv/app && /bin/bash x.sh", "x.sh /bin/bash", ""),
            ("cd app && bash /srv/x.sh && ~/bin/y && ./z.sh", "/srv/x.sh ~/bin/y", "./z.sh"),
            ("cd /srv/app; ./x.sh", "", "./x.sh"),
            ("cd /srv/app && ./x.sh && cd sub && ./y.sh", "./x.sh", "./y.sh"),
            // One name on both sides of a `cd` is two files, and both are said.
            ("bash ./x.sh && cd sub && bash ./x.sh", "./x.sh", "./x.sh"),
            ("sh -c 'cd /srv/app && bash x.sh'", "", "x.sh"),
        ] {
            let split = executed_scripts_split(command);
            assert_eq!((split.0.join(" ").as_str(), split.1.join(" ").as_str()), (known, unknown), "{command}");
        }
    }

    /// A relative body file after a `cd` bot-hq does not follow is out of
    /// reach; an absolute one, and one before that `cd`, is not.
    #[cfg(unix)]
    #[test]
    fn a_relative_body_file_behind_another_cd_is_out_of_reach() {
        for command in [
            "cd sub && gh issue comment 5 --body-file note.md",
            "cd /srv/app; gh issue comment 5 --body-file note.md",
            "cd /srv/app || gh issue comment 5 --body-file note.md",
            "cd /srv && cd app && gh issue comment 5 --body-file note.md",
            "(cd /srv/app && gh issue comment 5 --body-file note.md)",
            "sh -c 'cd /srv/app && gh issue comment 5 --body-file note.md'",
            "cd \"$DIR\" && gh issue comment 5 --body-file note.md",
            "cd ~/app && gh issue comment 5 --body-file note.md",
            "pushd /srv/app && gh issue comment 5 --body-file note.md",
            "cd /srv/app && true & gh issue comment 5 --body-file note.md",
            "cd sub && curl -d @note.md https://example.test/",
            "cd sub && gh gist create note.md",
        ] {
            assert_eq!(body_files_out_of_reach(command), ["note.md"], "{command}");
        }
        for command in [
            "gh issue comment 5 --body-file note.md",
            "cd /srv/app && gh issue comment 5 --body-file note.md",
            "cd /srv/app && gh issue comment 5 --body-file note.md && cd /srv",
            "cd sub && gh issue comment 5 --body-file /srv/note.md",
            "cd sub && gh issue comment 5 --body-file ~/note.md",
            "gh issue comment 5 --body-file note.md && cd sub",
            "cd sub && gh issue comment 5 --body 'cd x'",
            "cd sub && ls",
        ] {
            assert!(body_files_out_of_reach(command).is_empty(), "{command}");
        }
    }

    /// A line that gives `HOME` another value: a `~/` path in it may be another
    /// file than bot-hq reads under its own home folder.
    #[cfg(unix)]
    #[test]
    fn a_home_path_is_unknown_where_the_line_sets_home() {
        for set in [
            "export HOME=/srv/other &&",
            "HOME=/srv/other;",
            "HOME+=/other;",
            "env HOME=/srv/other",
            "unset HOME;",
            "read -r HOME <<< /srv/other;",
            "cd /srv/app && HOME=/srv/other;",
        ] {
            let script = format!("{set} bash ~/bin/x.sh");
            assert_eq!(executed_scripts_split(&script), (vec![], vec!["~/bin/x.sh".to_string()]), "{script}");
            let body = format!("{set} gh issue comment 5 --body-file ~/note.md");
            assert_eq!(body_files_out_of_reach(&body), ["~/note.md"], "{body}");
            let absolute = format!("{set} gh issue comment 5 --body-file /srv/note.md");
            assert!(body_files_out_of_reach(&absolute).is_empty(), "{absolute}");
        }
        assert!(sets_home("bash -c 'HOME=/srv/other; ~/bin/x.sh'"));
        for other in ["ls $HOME &&", "GRADLE_HOME=/srv/g", "echo \"${HOME}\" &&", "MY_HOME=/x;", "cd sub &&"] {
            let script = format!("{other} bash ~/bin/x.sh");
            assert_eq!(executed_scripts_split(&script).0, ["~/bin/x.sh"], "{script}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_program_in_a_system_folder_is_one() {
        for yes in ["/bin/bash", "/usr/bin/shasum", "/sbin/md5", "/usr/sbin/lsof"] {
            assert!(is_system_program(yes), "{yes}");
        }
        for no in [
            "/opt/homebrew/bin/gh",
            "/usr/local/bin/x",
            "/usr/bin/../../tmp/x.sh",
            "/bin/",
            "bash",
            "./bin/x",
            "/tmp/bin/x",
        ] {
            assert!(!is_system_program(no), "{no}");
        }
    }

    /// Feedback #83 (item 4): the card says "only writes text" for exactly the
    /// pure shape — one `echo`/`printf`/heredoc into one file — never for a
    /// line that also runs something or that the shell computes.
    #[test]
    fn only_a_pure_text_write_names_its_file() {
        assert_eq!(text_only_write_target("printf 'psql -h prod.db -c \"select 1\"\\n' > /tmp/read.sh"), Some("/tmp/read.sh".into()));
        assert_eq!(text_only_write_target("echo 'gh issue comment 5' >> notes.txt"), Some("notes.txt".into()));
        assert_eq!(text_only_write_target("cat > /tmp/q.sql <<'EOF'\nselect 1;\nEOF"), Some("/tmp/q.sql".into()));
        for not_pure in [
            "printf 'x' > /tmp/a.sh && sh /tmp/a.sh",
            "printf 'x' > /tmp/a.sh; /tmp/a.sh",
            "echo x | tee /tmp/a",
            "echo x > \"$OUT\"",
            "echo \"$(gh api repos/o/r)\" > out",
            "echo x > /dev/stderr",
            "echo x >&2",
            "cat /etc/passwd > /tmp/p",
            "gh api repos/o/r > out.json",
            "printf 'x'",
        ] {
            assert_eq!(text_only_write_target(not_pure), None, "{not_pure}");
        }
    }

    #[test]
    fn segments_split_like_a_shell() {
        assert_eq!(
            texts(r#"echo "a;b" 'c|d' && gh issue comment 5 --body "x y"; true"#),
            vec![
                vec!["echo".to_string(), "a;b".into(), "c|d".into()],
                vec!["gh".into(), "issue".into(), "comment".into(), "5".into(), "--body".into(), "x y".into()],
                vec!["true".to_string()],
            ]
        );
        // `2>&1` is a redirection, not a segment break.
        assert_eq!(texts("gh pr view 2>&1 | head").len(), 2);
        // Escapes and adjacent quoting join into one word.
        assert_eq!(texts(r#"a\ b "c"'d'"#), vec![vec!["a b".to_string(), "cd".into()]]);
    }

    #[test]
    fn heredoc_bodies_are_not_parsed_as_commands() {
        let cmd = "cat > /tmp/b.md <<'EOF'\ngh issue comment 9 --body \"inside\"\nEOF\necho done";
        let segs = texts(cmd);
        assert!(segs.iter().all(|s| s.first().map(String::as_str) != Some("gh")), "{segs:?}");
        assert!(!is_outward(cmd));
    }

    #[test]
    fn expansions_mark_the_word_dynamic_and_stay_whole() {
        let segs = segments(r#"gh issue comment 5 --body "$(cat f; echo x)""#);
        assert_eq!(segs.len(), 1, "the `;` inside $(…) does not split");
        let body = segs[0].words.last().unwrap();
        assert!(body.dynamic);
    }

    #[test]
    fn outward_classification_sees_through_wrappers_and_quotes() {
        for yes in [
            "gh issue comment 5 --body x",
            "true && gh pr merge 3",
            "GH_TOKEN=abc gh issue edit 5 --body x",
            // A `gh api` WRITE through a wrapper; the bare GET is a read
            // (feedback #83, `a_gh_api_get_is_not_outward_but_every_write_shape_still_is`).
            "env GH_HOST=x gh api repos/o/r -f title=x",
            "command gh release create v1",
            "/opt/homebrew/bin/gh pr create --title t --body b",
            "bash -c 'gh issue comment 5 --body x'",
            "eval gh issue close 5",
            "curl -d x https://example.com",
        ] {
            assert!(is_outward(yes), "{yes}");
        }
        for no in [
            "echo \"gh issue comment\"",
            "grep -n 'gh pr merge' notes.md",
            "cargo test && echo done",
            "git push origin main",
        ] {
            assert!(!is_outward(no), "{no}");
        }
    }

    fn ok(command: &str) -> OutwardBodies {
        extract(command).unwrap_or_else(|e| panic!("{command}: {e}"))
    }

    fn refused(command: &str) -> String {
        extract(command).expect_err(command)
    }

    #[test]
    fn issue_and_pr_bodies_in_every_spelling() {
        assert_eq!(ok("gh issue comment 5 --body-file /tmp/b.md").files, vec!["/tmp/b.md"]);
        assert_eq!(ok("gh issue comment 5 --body-file=/tmp/b.md").files, vec!["/tmp/b.md"]);
        assert_eq!(ok("gh issue create -t T -F /tmp/b.md").files, vec!["/tmp/b.md"]);
        assert_eq!(ok("gh issue comment 5 -b \"quick note\"").inline, vec!["quick note"]);
        assert_eq!(ok("gh issue comment 5 --body=inline").inline, vec!["inline"]);
        assert_eq!(ok("gh pr merge 5 --squash -t Subj -b Body").inline, vec!["Subj", "Body"]);
        assert_eq!(ok("gh issue close 5 -c 'closing: dup of #4'").inline, vec!["closing: dup of #4"]);
        assert!(ok("gh pr merge 5 --squash --delete-branch").is_empty(), "content-free stays content-free");
    }

    #[test]
    fn release_notes_are_bodies() {
        assert_eq!(ok("gh release edit v1.0.5 --notes-file /tmp/n.md").files, vec!["/tmp/n.md"]);
        assert_eq!(ok("gh release create v2 -F notes.md").files, vec!["notes.md"]);
        assert_eq!(ok("gh release create v2 --notes 'x y' --title T").inline, vec!["x y", "T"]);
        assert_eq!(ok("gh release create v2 -n short").inline, vec!["short"]);
        assert!(ok("gh release create v2 --generate-notes").is_empty());
        assert!(refused("gh release create v2 --notes-from-tag").contains("tag message"));
    }

    #[test]
    fn api_fields_follow_gh_semantics() {
        let b = ok("gh api repos/o/r/issues/5/comments -F body=@/tmp/c.md -f title=@literal");
        assert_eq!(b.files, vec!["/tmp/c.md"], "-F reads @file");
        assert_eq!(b.inline, vec!["@literal"], "-f never reads a file");
        assert_eq!(ok("gh api graphql --input /tmp/q.json").files, vec!["/tmp/q.json"]);
        assert!(ok("gh api repos/o/r/issues/5 --jq .body").is_empty(), "a read carries no body");
        assert!(refused("gh api x -F body=@-").contains("stdin"));
        assert!(refused("gh api x --input -").contains("stdin"));
    }

    #[test]
    fn gist_files_are_the_body() {
        let b = ok("gh gist create --desc D notes.md /tmp/two.txt");
        assert_eq!(b.files, vec!["notes.md", "/tmp/two.txt"]);
        assert_eq!(b.inline, vec!["D"]);
        assert!(refused("gh gist create -").contains("stdin"));
    }

    #[test]
    fn curl_data_forms_and_the_cookie_flag() {
        assert_eq!(ok("curl -d @/tmp/p.json https://x").files, vec!["/tmp/p.json"]);
        assert_eq!(ok("curl -d@/tmp/p.json https://x").files, vec!["/tmp/p.json"]);
        assert_eq!(ok("curl --data-raw @literal https://x").inline, vec!["@literal"]);
        assert_eq!(ok("curl -F 'file=@/tmp/a.txt;type=text/plain' https://x").files, vec!["/tmp/a.txt"]);
        assert_eq!(ok("curl -T up.bin https://x").files, vec!["up.bin"]);
        // `-b` is curl's --cookie, not a body: no false refusal.
        assert!(ok("curl -b session=1 https://x").is_empty());
        assert!(refused("curl --data-binary @- https://x").contains("stdin"));
    }

    #[test]
    fn shell_computed_stdin_and_unknown_file_bodies_refuse() {
        assert!(refused("gh issue comment 5 --body \"$(cat f.md)\"").contains("computed by the shell"));
        assert!(refused("gh issue comment 5 --body \"$BODY\"").contains("computed by the shell"));
        assert!(refused("gh issue comment 5 --body-file $F").contains("computed by the shell"));
        assert!(refused("gh issue comment 5 --body-file -").contains("stdin"));
        assert!(refused("gh issue comment 5 -F /dev/stdin").contains("stdin"));
        assert!(refused("gh pr create --fill").contains("commit messages"));
        assert!(refused("gh pr create -f").contains("commit messages"));
        assert!(refused("gh issue create --template-file x.md").contains("does not know"));
    }

    #[test]
    fn a_body_file_written_by_the_same_command_refuses() {
        let cmd = "cat > /tmp/b.md <<'EOF'\nhello\nEOF\ngh issue comment 5 --body-file /tmp/b.md";
        assert!(refused(cmd).contains("written by this same command"));
        // #175: bot-hq knows of no program outside its list whether it writes a
        // file it is given. The refusal stands and says that, and the way out.
        for (first, program) in [("cp draft.md /tmp/b.md", "cp"), ("python3 check.py /tmp/b.md", "python3")] {
            let why = refused(&format!("{first} && gh issue comment 5 --body-file /tmp/b.md"));
            assert!(
                why.contains(&format!(
                    "gives the body file `/tmp/b.md` to `{program}`, and bot-hq cannot tell whether that writes it"
                )),
                "{why}"
            );
            assert!(why.contains(&format!("run `{program}` in a call of its own, also when it only checks the file")), "{why}");
            assert!(!why.contains("is written by"), "{why}");
        }
        // Reading an unrelated file in the same line is fine.
        assert_eq!(ok("cat other.md && gh issue comment 5 --body-file /tmp/b.md").files, vec!["/tmp/b.md"]);
    }

    #[test]
    fn nested_shell_strings_are_extracted_too() {
        assert_eq!(ok("bash -c 'gh issue comment 5 --body-file /tmp/b.md'").files, vec!["/tmp/b.md"]);
    }

    /// EYES 7d3d4f34: a publish inside a script a SHELL reads from stdin —
    /// its own heredoc, a herestring, or a literal producer piped into it —
    /// is outward, and its body is extracted. A heredoc that is only DATA
    /// (`cat > f <<EOF`) still is not.
    #[test]
    fn scripts_fed_to_a_shell_are_parsed_as_commands() {
        let heredoc = "bash <<'EOF'\ngh issue comment 5 --body-file b.md\nEOF";
        assert!(is_outward(heredoc));
        assert_eq!(ok(heredoc).files, vec!["b.md"]);
        let piped = "cat <<'EOF' | bash\ngh issue comment 5 --body-file b.md\nEOF";
        assert!(is_outward(piped));
        assert_eq!(ok(piped).files, vec!["b.md"]);
        assert_eq!(ok("bash -s <<< 'gh issue comment 5 -b hi'").inline, vec!["hi"]);
        assert!(is_outward("echo 'gh pr merge 3' | sh"));
        assert!(is_outward("printf 'gh pr merge 3\\n' | zsh"));
        // A script bot-hq cannot read is outward, fail closed.
        assert!(is_outward("./gen-script | bash"));
        assert!(is_outward("sh -c \"$SCRIPT\""));
        assert!(is_outward("eval \"$CMD\""));
        // Data heredocs and script FILES are not scripts on the command line.
        assert!(!is_outward("cat > /tmp/n.md <<'EOF'\ngh issue comment 9\nEOF"));
        assert!(!is_outward("bash ./scripts/build.sh"));
    }

    #[test]
    fn command_substitutions_are_analysed_as_commands() {
        let cmd = "URL=$(gh pr create -t T --body-file b.md)";
        assert!(is_outward(cmd));
        assert_eq!(ok(cmd).files, vec!["b.md"]);
        assert!(is_outward("echo \"$(gh issue comment 5 -b x)\""));
        assert!(is_outward("echo `gh issue close 5`"));
        assert!(is_outward("diff <(gh api -X POST repos/o/r/dispatches) old.json"));
        assert!(!is_outward("diff <(gh api repos/o/r) old.json"), "a GET in a substitution is still a read (feedback #83)");
    }

    #[test]
    fn grouping_keywords_and_wrappers_do_not_hide_gh() {
        for cmd in [
            "( gh issue comment 5 -b x )",
            "{ gh issue comment 5 -b x; }",
            "! gh pr merge 1",
            "if true; then gh pr merge 1; fi",
            "for i in 1 2; do gh issue close $i; done",
            "timeout 30 gh pr merge 1",
            "xargs -I{} gh issue close {}",
            "nice -n 5 gh pr merge 1",
            "find . -name x -exec gh issue close 5 \\;",
            "ssh host 'gh issue close 5'",
            "caffeinate -i gh release create v1",
        ] {
            assert!(is_outward(cmd), "{cmd}");
        }
        // The wrapper's args end where the gh command starts: its body is
        // extracted, and nothing counts as written by the wrapper.
        assert_eq!(ok("timeout 30 gh issue comment 5 --body-file b.md").files, vec!["b.md"]);
        assert_eq!(ok("xargs -I{} gh issue comment {} -b hello").inline, vec!["hello"]);
    }

    #[test]
    fn curl_urlencode_reads_a_file_when_curl_does() {
        assert_eq!(ok("curl --data-urlencode name@/tmp/v.txt https://x").files, vec!["/tmp/v.txt"]);
        assert_eq!(ok("curl --data-urlencode @/tmp/v.txt https://x").files, vec!["/tmp/v.txt"]);
        assert_eq!(ok("curl --data-urlencode q=hello https://x").inline, vec!["hello"]);
        assert_eq!(ok("curl --data-urlencode '=a@b' https://x").inline, vec!["a@b"]);
        assert!(refused("curl --data-urlencode body@- https://x").contains("stdin"));
    }

    /// EYES 7cc26d55: wrapper flags are per wrapper, and a shell's option
    /// VALUES are not script files.
    #[test]
    fn wrapper_and_shell_option_values_do_not_hide_the_command() {
        assert!(is_outward("time -p gh pr merge 1"));
        assert!(is_outward("command -p gh issue close 5"));
        assert!(is_outward("exec -a name gh pr merge 1"));
        assert!(is_outward("sudo -u me -p pw gh pr merge 1"));
        assert_eq!(ok("bash -o pipefail -c 'gh issue comment 5 --body-file b.md'").files, vec!["b.md"]);
        assert_eq!(ok("bash -eo pipefail -c 'gh issue comment 5 -b x'").inline, vec!["x"]);
        assert!(is_outward("bash -O extglob -c 'gh pr merge 1'"));
        assert!(is_outward("bash --rcfile r.sh -c 'gh pr merge 1'"));
    }

    // --- gh_publish: what an approved publish is read back against ---------

    fn publish(command: &str) -> GhPublish {
        gh_publish(command).unwrap_or_else(|why| panic!("{command:?}: {why}"))
    }

    #[test]
    fn every_issue_and_pr_publish_names_its_kind_target_and_body() {
        use GhPublishKind::*;
        let cases: &[(&str, GhPublishKind, Option<&str>, PublishedBody)] = &[
            ("gh issue create --title t --body-file b.md", IssueCreate, None, PublishedBody::File("b.md".into())),
            ("gh pr create --base main -F b.md", PrCreate, None, PublishedBody::File("b.md".into())),
            ("gh issue edit 63 --body-file /tmp/x.md", IssueEdit, Some("63"), PublishedBody::File("/tmp/x.md".into())),
            ("gh pr edit 62 -b \"new text\"", PrEdit, Some("62"), PublishedBody::Inline("new text".into())),
            ("gh issue comment 5 --body=inline-words", IssueComment, Some("5"), PublishedBody::Inline("inline-words".into())),
            ("gh pr comment https://github.com/o/r/pull/9 --body-file c.md", PrComment, Some("https://github.com/o/r/pull/9"), PublishedBody::File("c.md".into())),
            ("./gh issue comment 5 -Fc.md", IssueComment, Some("5"), PublishedBody::File("c.md".into())),
        ];
        for (command, kind, target, body) in cases {
            let p = publish(command);
            assert_eq!((p.kind, p.target.as_deref(), &p.body), (*kind, *target, body), "{command}");
        }
        let p = publish("gh issue comment 5 --edit-last --repo o/r --body-file c.md");
        assert!(p.edit_last && p.kind.replaces(p.edit_last));
        assert_eq!(p.repo.as_deref(), Some("o/r"));
        assert!(!publish("gh issue comment 5 -b x").kind.replaces(false));
        assert!(publish("gh pr edit 5 -b x").kind.is_pr_body() && !publish("gh pr comment 5 -b x").kind.is_pr_body());
    }

    /// The forms with no read-back say why (EYES, s-3158eb35): a second
    /// command, an unsupported tool or subcommand, several targets, no body,
    /// or a gh environment of its own.
    #[test]
    fn what_cannot_be_read_back_says_why() {
        for (command, why) in [
            ("gh issue comment 5 --body-file c.md; echo https://github.com/o/r/issues/1", "more than one command"),
            ("gh release create v1 --notes-file n.md", "only a single"),
            ("gh pr merge 5 -b x", "only a single"),
            ("curl -d @b.json https://example.com", "only a single"),
            ("gh issue edit 1 2 3 --body-file b.md", "several issues"),
            ("gh pr edit 5 --title t", "no body"),
            ("gh issue comment 5 -b a --body-file b.md", "more than one body"),
            ("GH_TOKEN=x gh issue comment 5 --body-file c.md", "own gh environment"),
            ("env GH_HOST=ghe.example.com gh pr create -F b.md", "own gh environment"),
        ] {
            let err = gh_publish(command).expect_err(command);
            assert!(err.contains(why), "{command}: {err}");
        }
        // A body that MENTIONS a gh variable is not one.
        assert_eq!(publish("gh issue comment 5 -b \"set GH_TOKEN=… first\"").kind, GhPublishKind::IssueComment);
    }

    // --- read_gate's shape (group K) -----------------------------------------

    #[test]
    fn system_and_command_filters_keep_the_read_exemption() {
        let paths = ["/usr/bin/grep -n -E '^@app\\.|route'", "/bin/head -5", "command grep -n route", "command /usr/bin/tail -3"];
        for filter in paths {
            let accepted = cfg!(unix) || filter == "command grep -n route";
            assert_eq!(is_gh_api_read(&format!("gh api 'repos/o/r/main.py?ref=abc' | {filter}")), accepted, "{filter}");
            assert_eq!(single_read_command(&format!("gcloud logging read x | {filter}")).is_ok(), accepted, "{filter}");
        }
        assert_eq!(is_gh_api_read("/usr/bin/gh api repos/o/r | head -1"), cfg!(unix));
        assert!(is_outward("/usr/bin/gh api repos/o/r -X POST"));
        for filter in ["command /tmp/grep x", "command -- grep x", "command -p head -1", "/usr/bin/../bin/grep x", "/usr/local/bin/grep x"] {
            assert!(!is_gh_api_read(&format!("gh api repos/o/r | {filter}")), "{filter}");
        }
    }

    #[test]
    fn read_filters_refuse_arbitrary_executable_paths() {
        for filter in ["./rg --no-config x", "/tmp/x/head -1", "../grep x", "/usr/local/bin/jq ."] {
            assert!(!is_gh_api_read(&format!("gh api repos/o/r | {filter}")), "{filter}");
            assert!(single_read_command(&format!("gcloud logging read x | {filter}")).is_err(), "{filter}");
        }
        assert!(is_gh_api_read("gh api repos/o/r | head -1 | rg --no-config x"));
        assert!(!is_gh_api_read("./gh api repos/o/r"));
        assert!(is_outward("./gh api repos/o/r"), "a local executable is not proof of a GitHub read");
    }

    #[test]
    fn rg_read_filters_accept_search_options_but_not_program_launchers() {
        for filter in [
            "rg --no-config -n '^(async )?(def|class) '",
            "rg --no-config -ni -A2 --before-context 1 -e update",
            "rg --no-config --json --regexp='--pre=literal'",
            "rg --no-config -ne--hostname-bin=literal",
            "rg --no-config -e --no-config --color never",
            "rg --no-config -- --pre",
            "rg --no-config -g '*.rs' -e 'a{1,2}[a-z]*'",
            "rg --no-config -e '^a#'",
            "rg --no-config -e \\*",
        ] {
            let get = format!("gh api repos/o/r/contents/a.py | {filter}");
            assert!(is_gh_api_read(&get), "safe GET filter: {get}");
            let listed = format!("gcloud logging read x | {filter} | head -5");
            assert!(single_read_command(&listed).unwrap_err().contains("use grep"), "{listed}");
        }
        assert!(is_gh_api_read("gh api 'repos/{owner}/{repo}/issues?state=open' | rg --no-config -n open"));
        for command in ["gh api *", "gh api {repos/o/r,--method=POST}"] {
            assert!(!is_gh_api_read(command));
            assert!(is_outward(command), "expanded options may publish: {command}");
        }
        for filter in [
            "rg -n pattern",
            "rg -e --no-config pattern",
            "rg -- --no-config",
            "rg --no-config --pre script pattern file",
            "rg --no-config --pre=script pattern file",
            "rg --no-config --hostname-bin script pattern",
            "rg --no-config --hostname-bin=script --hyperlink-format=default pattern",
            "rg --no-config -z pattern file.gz",
            "rg --no-config -niz pattern file.gz",
            "rg --no-config --search-zip pattern file.gz",
            "rg --no-config --future-exec=script pattern",
            "rg --no-config -e -- --pre=script pattern file",
            "rg --no-config --color",
            "rg --no-config *",
            "rg --no-config {--pre=script,pattern}",
            "rg --no-config [a-z]*",
            "rg --no-config ^excluded",
            "rg --no-config a#",
            "rg --no-config ~",
        ] {
            let get = format!("gh api repos/o/r | {filter}");
            assert!(!is_gh_api_read(&get), "not exempt: {get}");
            assert!(single_read_command(&format!("gcloud logging read x | {filter}")).is_err(), "{filter}");
        }
        for get in [
            "gh api repos/o/r | rg --no-config -n '$PATTERN' > out",
            "gh api repos/o/r | rg --no-config \"$PATTERN\"",
            "gh api repos/o/r | rg --no-config $(echo pattern)",
            "gh api repos/o/r | rg --no-config x && echo done",
            "gh api repos/o/r -X POST | rg --no-config x",
            "gh api repos/o/r * | rg --no-config x",
            "gh api repos/o/r {--method=POST,x} | rg --no-config x",
        ] {
            assert!(!is_gh_api_read(get), "shell/write restrictions remain: {get}");
        }
    }

    /// Feedback #128: a read-only filter transforms its PIPE. A file operand
    /// or a file-loading option would make `gh api … | grep . /path/prod.env`
    /// a read of that file under the GET exemption — and under a listed read
    /// — so every filter's arguments are parsed and only stdin forms pass.
    #[test]
    fn read_filters_transform_only_their_pipe() {
        for filter in [
            "grep -n route", "grep -c open", "grep -i -E 'a|b'", "grep -nE route",
            "grep -A2 -B 1 --context=3 x", "grep -m1 -o 'v[0-9]+'", "grep -e open -e closed",
            "grep --max-count=1 -v x", "grep -2 x", "grep -w -x -F -- -literal",
            "grep --color=never x", "grep --color x", "grep -q x", "grep x -",
            "head -5", "head -n 5", "head -n5", "head -c 100", "head --lines=5",
            "tail -3", "tail -n +2", "tail -n -5", "tail -q -n 1",
            "cut -d, -f1", "cut -d: -f1,3", "cut -c1-10", "cut -f 2 -s", "cut --delimiter=, --fields=1",
            "wc -l", "wc -lw", "wc --lines", "wc -c", "wc -l -",
            "jq .", "jq", "jq .name", "jq -r .title", "jq -rc '.[].id'", "jq --arg k v '.[$k]'",
            "jq --argjson n 1 '.[] | select(.n == $n)'", "jq -n '$ARGS.positional' --args a b",
            "jq -e -S .", "jq --indent 4 .", "jq -s 'length'", "jq . -",
            "jq --args -n '$ARGS.positional' a b", "jq '.import'", "jq '.\"include\"'",
            "jq '\"import x\" + .'", "jq '. # import x'", "jq '. as $import | $import'",
            "jq '{import: .include}'",
            "grep --context=3 x", "grep --regexp=x", "grep -- -", "head -1 -",
            "rg --no-config -n route", "rg --no-config -e a -e b", "rg --no-config -- --pre",
            "rg --no-config x -", "rg --no-config -- -",
        ] {
            let get = format!("gh api repos/o/r | {filter}");
            assert!(is_gh_api_read(&get), "stdin transform: {get}");
            let listed = format!("gcloud logging read x | {filter}");
            assert_eq!(single_read_command_in(&listed, true), Ok(()), "{listed}");
        }
        for (filter, why) in [
            ("grep . /path/prod.env", "not its pipe"),
            ("grep -n x '/Users/me/.ssh/id_rsa'", "not its pipe"),
            ("grep -- x /etc/passwd", "not its pipe"),
            ("grep x y", "not its pipe"),
            ("grep -e x -e y z", "not its pipe"),
            ("grep -f /etc/passwd x", "`-f`"),
            ("grep --file=/etc/passwd x", "`--file`"),
            ("grep -nf /etc/passwd x", "`-f`"),
            ("grep -r secret", "`-r`"),
            ("grep --exclude-from=/etc/passwd x", "`--exclude-from`"),
            ("grep -m", "`-m`"),
            ("grep -c", "without a pattern"),
            ("grep --fancy x", "`--fancy`"),
            ("head /etc/passwd", "not its pipe"),
            ("head -n 5 -- /etc/shadow", "not its pipe"),
            ("tail -3 .env", "not its pipe"),
            ("tail -F /var/log/auth.log", "`-F`"),
            ("tail -f", "`-f`"),
            ("cut -d: -f1 /etc/passwd", "not its pipe"),
            ("cut -f1 -- .env", "not its pipe"),
            ("cut -f", "`-f`"),
            ("wc -l /etc/passwd", "not its pipe"),
            ("wc --files0-from=/tmp/list", "`--files0-from`"),
            ("wc --files0-from /tmp/list", "`--files0-from`"),
            ("jq . /etc/passwd", "not its pipe"),
            ("jq -R . /etc/passwd", "not its pipe"),
            ("jq -f /tmp/x.jq", "`-f`"),
            ("jq --from-file /tmp/x.jq", "`--from-file`"),
            ("jq -rf prog.jq", "`-f`"),
            ("jq --rawfile p /etc/passwd -n '$p'", "`--rawfile`"),
            ("jq --slurpfile p /etc/passwd -n '$p'", "`--slurpfile`"),
            ("jq --argfile p /etc/passwd -n '$p'", "`--argfile`"),
            ("jq -L / 'import \"tmp/data\" as $d; $d'", "`-L`"),
            ("jq --library-path / 'include \"x\"; .'", "`--library-path`"),
            ("jq --run-tests /tmp/t", "`--run-tests`"),
            ("jq --arg k", "`--arg`"),
            // eyes-2 f17a3842: `-` is the pattern here, so the next word is a
            // file; `--args` turns only LATER words into values; BSD grep's
            // `--context[=num]` would make `name` the pattern and read the file.
            ("grep -- - frontend/package.json", "not its pipe"),
            ("jq -r .name frontend/package.json --args", "not its pipe"),
            ("jq -r .name frontend/package.json --jsonargs", "not its pipe"),
            ("grep --context name frontend/package.json", "`--context`"),
            ("grep --max-count 1 x", "`--max-count`"),
            ("head --lines 5", "`--lines`"),
            // eyes-2 ce2cbc3e: the jq program itself can load modules.
            ("jq -nr 'import \"package\" as $p {search:[\"/x/frontend\"]}; $p[0].name'", "`import`"),
            ("jq 'include \"x\" {search: \"/x\"}; .'", "`include`"),
            ("jq '\"\\(include \"x\"; .)\"'", "`include`"),
            ("jq -n 'import @text \"x\" as $x; $x'", "`import`"),
            ("rg --no-config x /etc/passwd", "not its pipe"),
            ("rg --no-config -- - frontend/package.json", "not its pipe"),
            ("rg --no-config -- x /etc/passwd", "not its pipe"),
            ("rg --no-config x .", "not its pipe"),
            ("rg --no-config -e x /etc/passwd", "not its pipe"),
            ("rg --no-config -f /etc/passwd x", "`-f`"),
            ("rg --no-config --file=/etc/passwd x", "`--file`"),
            ("rg --no-config -nf /etc/passwd x", "`-f`"),
        ] {
            let get = format!("gh api repos/o/r | {filter}");
            assert!(!is_gh_api_read(&get), "reads a file: {get}");
            let listed = format!("gcloud logging read x | {filter}");
            let err = single_read_command_in(&listed, true).expect_err(&listed);
            assert!(err.contains(why), "{filter}: {err}");
            if !filter.starts_with("rg") {
                assert!(single_read_command(&listed).unwrap_err().contains(why), "{filter}");
            }
        }
    }

    #[test]
    fn read_gate_takes_one_command_and_pure_filters_only() {
        for ok in [
            "gcloud logging read 'severity>=ERROR' --limit 5",
            "gcloud logging read x | head -5",
            "bq ls --format=json | jq '.[].id' | grep prod | wc -l",
            "psql -h pg-prod-primary-x -c 'select 1' | cut -d, -f1 | tail -3",
        ] {
            assert_eq!(single_read_command(ok), Ok(()), "{ok}");
        }
        for (bad, why) in [
            ("gcloud logging read x; rm -rf ~/d", "more than one command"),
            ("gcloud logging read x && echo done", "more than one command"),
            ("gcloud logging read x || true", "more than one command"),
            ("gcloud logging read x &", "more than one command"),
            ("gcloud logging read x > ~/.zshrc", "redirection"),
            ("gcloud logging read x | sort -o ~/.zshrc", "`sort`"),
            ("gcloud logging read x | uniq in out", "`uniq`"),
            ("gcloud logging read x | sh", "`sh`"),
            ("gcloud logging read $FILTER", "computes"),
            ("gcloud logging read $(cat f)", "computes"),
            ("sh -c 'gcloud logging read x'", "wrapper"),
            ("env CLOUDSDK_CORE_PROJECT=p gcloud logging read x", "wrapper"),
            ("CLOUDSDK_CORE_PROJECT=p gcloud logging read x", "wrapper"),
            ("psql -h h <<'SQL'\nselect 1\nSQL", "line"),
        ] {
            let err = single_read_command(bad).expect_err(bad);
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn write_words_are_found_in_verbs_and_sql_but_not_in_filters() {
        assert_eq!(write_word("bq query ' + + ' 'SELECT 1'"), None);
        assert_eq!(write_word("bq query ' + + ' 'EXPORT DATA'").as_deref(), Some("export"));
        assert_eq!(write_word("gcloud logging read ' + + ' 'UPDATE t'").as_deref(), Some("update"));
        for (command, word) in [
            ("gcloud run jobs delete export", "delete"),
            ("gcloud run deploy web --image x", "deploy"),
            ("bq rm -t ds.t", "rm"),
            ("gcloud storage cp gs://a/b .", "cp"),
            ("gcloud run jobs execute export", "execute"),
            ("bq query --use_legacy_sql=false 'DELETE FROM ds.t WHERE 1=1'", "delete"),
            ("psql -h h -c 'update t set a = 1'", "update"),
            // EYES `a2c4c8df`.
            ("gcloud scheduler jobs pause export", "pause"),
            ("bq load ds.t gs://b/x.csv", "load"),
            ("bq mk -t ds.t", "mk"),
            ("bq extract ds.t gs://b/x", "extract"),
            ("bq query 'SELECT 1; DELETE FROM ds.t WHERE true'", ";"),
            ("bq query '/* x */ DELETE FROM ds.t WHERE true'", "/*"),
            ("bq query --destination_table=ds.copy 'SELECT * FROM ds.t'", "--destination_table"),
            ("bq --format json query 'DECLARE x INT64 DEFAULT 1'", "declare"),
        ] {
            assert_eq!(write_word(command).as_deref(), Some(word), "{command}");
        }
        for read in [
            "gcloud run jobs describe export",
            "gcloud run jobs executions list --job export",
            "gcloud logging read 'severity>=ERROR AND textPayload:\"failed to create\"' --limit 5",
            "bq query --use_legacy_sql=false 'SELECT updated_at FROM ds.t'",
            "bq query --max_rows 10 'WITH x AS (SELECT 1) SELECT * FROM x'",
            "bq show ds.t",
            "psql -h h -c 'select 1'",
        ] {
            assert_eq!(write_word(read), None, "{read}");
        }
        assert_eq!(database_client("psql -h h -c 'select 1' | head").as_deref(), Some("psql"));
        assert_eq!(database_client("/usr/bin/sqlite3 db.sqlite .dump").as_deref(), Some("sqlite3"));
        assert_eq!(database_client("gcloud logging read x"), None);
    }
}
