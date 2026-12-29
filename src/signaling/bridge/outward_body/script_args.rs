//! Select a shell's command text or the files that should be pinned on a
//! gate. Redirections have already been taken out of the argument list.
use super::{shell_letters, Word, SHELLS};

pub(super) enum Program<'a> {
    Input,
    Text(Option<&'a Word>),
    File(&'a Word),
}

fn reads_input(text: &str) -> bool {
    let fd = text
        .strip_prefix("/dev/fd/")
        .or_else(|| text.strip_prefix("/proc/self/fd/"));
    matches!(text, "-" | "/dev/stdin")
        || fd.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The command string and the script pin must agree about which words
/// are option values. In particular, -s leaves subsequent positionals for
/// the program on stdin. A -c in the same cluster selects command text.
pub(super) fn shell_program<'a>(
    tool: &str,
    args: &'a [Word],
    startup: &mut Vec<&'a Word>,
) -> Program<'a> {
    let mut at = 0;
    let mut input = false;
    let mut command = false;
    while let Some(word) = args.get(at) {
        let option = word.text.as_str();
        if !option.starts_with(['-', '+']) {
            break;
        }
        at += 1;
        if matches!(option, "--" | "-") {
            break;
        }
        if matches!(option, "--rcfile" | "--init-file") {
            startup.extend(args.get(at));
            at += 1;
        } else if !option.starts_with("--") {
            let (letters, values) = shell_letters(tool, &option[1..]);
            if option.starts_with('-') {
                input |= letters.contains('s');
                command |= letters.contains('c');
            }
            at += values;
        }
    }
    match args.get(at) {
        word if command => Program::Text(word),
        Some(word) if !input && !reads_input(&word.text) => Program::File(word),
        _ => Program::Input,
    }
}

#[derive(Clone, Copy)]
enum OptionKind {
    Switch,
    Value,
    Preload,
    Inline,
    Script,
    Directory,
}

/// Python permits short switches before -W, -X, -c or -m. Attached
/// values end a cluster, so e.g. a c inside a warning category isn't -c.
fn python_option(option: &str) -> OptionKind {
    use OptionKind::*;
    if option == "--check-hash-based-pycs" {
        return Value;
    }
    if !option.starts_with("--") {
        for (i, c) in option.char_indices().skip(1) {
            match c {
                'c' | 'm' => return Inline,
                'W' | 'X' => return if i + 1 == option.len() { Value } else { Switch },
                _ => {}
            }
        }
    }
    Switch
}

/// Only an exact value-taking option consumes the next word. Attached
/// values (including --name=value) normally take no further argument.
fn option_kind(tool: &str, option: &str) -> OptionKind {
    use OptionKind::*;
    match (tool, option) {
        ("python" | "python3", _) => python_option(option),
        ("node" | "bun", "-e" | "--eval" | "-p" | "--print") => Inline,
        ("node" | "bun", "-r" | "--require" | "--import") => Preload,
        ("node", "--loader" | "--experimental-loader") => Preload,
        (
            "node",
            "-C"
            | "--conditions"
            | "--input-type"
            | "--title"
            | "--env-file"
            | "--env-file-if-exists"
            | "--icu-data-dir"
            | "--openssl-config"
            | "--redirect-warnings"
            | "--diagnostic-dir"
            | "--trace-event-categories"
            | "--trace-event-file-pattern"
            | "--unhandled-rejections"
            | "--max-old-space-size"
            | "--inspect-port"
            | "--dns-result-order"
            | "--experimental-default-type"
            | "--experimental-specifier-resolution",
        ) => Value,
        ("ruby", "-C") | ("bun", "--cwd") => Directory,
        ("ruby" | "perl", "-I") => Value,
        ("ruby", "-r") => Preload,
        ("ruby", "-E" | "-F" | "--encoding" | "--external-encoding" | "--internal-encoding") => {
            Value
        }
        ("ruby" | "perl", s) if !s.starts_with("--") => {
            for (i, c) in s.char_indices().skip(1) {
                match c {
                    'e' => return Inline,
                    'E' if tool == "perl" => return Inline,
                    'I' => return if i + 1 == s.len() { Value } else { Switch },
                    // The remaining letters can be a value, not switches.
                    'M' | 'm' | 'F' | 'i' | 'r' | 'x' | 'E' => break,
                    _ => {}
                }
            }
            Switch
        }
        ("php", "-c" | "--php-ini" | "-d" | "--define" | "-z" | "--zend-extension") => Value,
        ("php", "-r" | "--run" | "-R" | "--process-code") => Inline,
        ("php", "-f" | "--file" | "-F" | "--process-file") => Script,
        ("deno", "-c" | "--config" | "--import-map" | "--cert" | "--location" | "--seed") => Value,
        ("bun", "--preload") => Preload,
        (
            "bun",
            "-c"
            | "--config"
            | "--env-file"
            | "--conditions"
            | "--origin"
            | "--port"
            | "--loader"
            | "--target"
            | "--tsconfig-override"
            | "--main-fields"
            | "--extension-order",
        ) => Value,
        _ => Switch,
    }
}

/// Keep the opener with the path. A startup file and redirected input can
/// have the same name and refer to different files.
pub(super) enum ScriptFile {
    Operand(String),
    Redirect(String),
}

/// Separate and attached file operands share the same path handling.
/// Relative script names follow a known runtime directory. Redirected
/// files were opened by the parent shell and never follow that change.
#[derive(Default)]
struct Selection {
    directory: std::path::PathBuf,
    unknown: bool,
    files: Vec<ScriptFile>,
}

impl Selection {
    fn operand(&mut self, kind: OptionKind, text: &str, literal: bool, input: &[Word]) {
        if matches!(kind, OptionKind::Directory) {
            if std::path::Path::new(text).is_absolute() {
                self.unknown = false;
            }
            self.unknown |= !literal;
            self.directory.push(text);
        } else if literal && reads_input(text) {
            self.stdin(input);
        } else if literal && (!self.unknown || std::path::Path::new(text).is_absolute()) {
            self.files.push(ScriptFile::Operand(
                self.directory.join(text).to_string_lossy().into_owned(),
            ));
        }
    }

    fn stdin(&mut self, input: &[Word]) {
        self.files.extend(
            input
                .iter()
                .filter(|w| !w.dynamic)
                .map(|w| ScriptFile::Redirect(w.text.clone())),
        );
    }
}

pub(super) fn script_files(tool: &str, args: &[Word], input: &[Word]) -> Vec<ScriptFile> {
    select(tool, args, input).0
}

/// Only the main script makes the remaining words its arguments. A
/// preload or startup file alone says nothing about the program.
pub(super) fn has_script(tool: &str, args: &[Word]) -> bool {
    select(tool, args, &[]).1
}

fn select(tool: &str, args: &[Word], input: &[Word]) -> (Vec<ScriptFile>, bool) {
    let mut selected = Selection::default();
    if SHELLS.contains(&tool) {
        let mut startup = Vec::new();
        let program = shell_program(tool, args, &mut startup);
        selected.files.extend(
            startup
                .into_iter()
                .filter(|w| !w.dynamic)
                .map(|w| ScriptFile::Operand(w.text.clone())),
        );
        match program {
            Program::File(word) if !word.dynamic => {
                selected.files.push(ScriptFile::Operand(word.text.clone()));
                return (selected.files, true);
            }
            Program::Input => selected.stdin(input),
            _ => {}
        }
        return (selected.files, false);
    }

    let mut at = 0;
    let mut run = false;
    while let Some(word) = args.get(at) {
        let option = word.text.as_str();
        if !run && matches!(tool, "deno" | "bun") && option == "run" {
            run = true;
            at += 1;
            continue;
        }
        if !option.starts_with('-') || option == "-" {
            break;
        }
        at += 1;
        if option == "--" {
            break;
        }

        let (flag, attached) = if option.starts_with("--") {
            option
                .split_once('=')
                .map_or((option, None), |(key, value)| (key, Some(value)))
        } else if let Some(flag) = option.get(..2).filter(|_| {
            option.len() > 2
                && matches!(
                    (tool, &option[..2]),
                    ("php", "-f" | "-F") | ("ruby", "-C" | "-r") | ("node" | "bun", "-r")
                )
        }) {
            (flag, Some(&option[2..]))
        } else {
            (option, None)
        };
        let kind = option_kind(tool, flag);
        match kind {
            OptionKind::Switch => {}
            OptionKind::Value => at += usize::from(attached.is_none()),
            OptionKind::Inline => return (selected.files, false),
            OptionKind::Preload | OptionKind::Script | OptionKind::Directory => {
                let before = selected.files.len();
                if let Some(value) = attached {
                    selected.operand(kind, value, word.is_literal(), input);
                } else if let Some(value) = args.get(at) {
                    selected.operand(kind, &value.text, value.is_literal(), input);
                    at += 1;
                }
                if matches!(kind, OptionKind::Script) {
                    let main = selected.files.len() > before;
                    return (selected.files, main);
                }
            }
        }
    }
    if let Some(word) = args.get(at) {
        selected.operand(OptionKind::Script, &word.text, !word.dynamic, input);
        return (selected.files, !word.dynamic && !reads_input(&word.text));
    } else {
        selected.stdin(input);
    }
    (selected.files, false)
}
