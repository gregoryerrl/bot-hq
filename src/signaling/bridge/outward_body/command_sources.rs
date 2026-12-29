//! Commands supplied as input to a wrapper. Never open an input file.
use super::{
    basename, own_words, quotes_balance, stdin_script, Segment, ShellScript, Word, GATE_DATA_TOOLS,
    READ_ONLY_TOOLS, SHELLS,
};

/// A wrapper name in the arguments of a search or display tool is data.
/// Only the first occurrence counts, to avoid re-reading the same suffix.
pub(super) fn wrapper(words: &[Word], primary: usize, name: &str) -> Option<usize> {
    let k = super::own_positions(words)
        .into_iter()
        .find(|&k| basename(&words[k].text) == name)?;
    if let Some(program) = words.get(primary).map(|w| basename(&w.text)) {
        // A trailing name after an interpreter's script operand is an
        // argument to the script. It does not launch a second stdin reader.
        if k > primary
            && k + 1 == words.len()
            && super::SCRIPT_RUNNERS.contains(&program)
            && !super::script_files(program, &own_words(&words[primary + 1..k]), &[]).is_empty()
        {
            return None;
        }
        if k > primary && (GATE_DATA_TOOLS.contains(&program) || READ_ONLY_TOOLS.contains(&program))
        {
            return None;
        }
    }
    Some(k)
}

/// env inserts split words into its own argument list. Preserve redirect
/// tokens on the original segment, including a redirect between -S and its
/// value. Return the wrapper index for a split that must be treated as opaque.
pub(super) fn expand_env(seg: &mut std::borrow::Cow<'_, Segment>, pin_scripts: bool) -> Option<usize> {
    if !seg.words.iter().any(|w| basename(&w.text) == "env") {
        return None;
    }
    const MAX_SPLITS: usize = 2;
    let mut uncertain = None;
    for pass in 0..=MAX_SPLITS {
        let words = &seg.words;
        let Some(env) = wrapper(words, super::skips_to_command(words), "env") else {
            return uncertain;
        };
        let mut positions = super::own_positions(words).into_iter().filter(|i| *i > env);
        loop {
            let Some(at) = positions.next() else {
                return uncertain;
            };
            let option = &words[at];
            let text = &option.text;
            if text == "--" {
                return uncertain;
            }
            if !text.starts_with('-') {
                if super::is_assignment(text) || basename(text) == "env" {
                    continue;
                }
                // An outer env may launch e.g. timeout before the env that
                // actually splits the script command. Keep the ordinary
                // outward scan unchanged.
                if pin_scripts && !super::SCRIPT_RUNNERS.contains(&basename(text)) && !SHELLS.contains(&basename(text)) {
                    let next = positions.by_ref().find(|&i| {
                        let name = basename(&words[i].text);
                        name == "env" || super::SCRIPT_RUNNERS.contains(&name) || SHELLS.contains(&name)
                    });
                    if next.is_some_and(|i| basename(&words[i].text) == "env") {
                        continue;
                    }
                }
                return uncertain;
            }
            let short = (!text.starts_with("--"))
                .then(|| {
                    text.char_indices()
                        .find(|(_, c)| super::ENV_VALUE_OPTIONS.contains(*c))
                })
                .flatten();
            let mut retained = None;
            let attached = if let Some(value) = text.strip_prefix("--split-string=") {
                Some(value)
            } else if text == "--split-string" {
                None
            } else if let Some((index, 'S')) = short {
                if index > 1 {
                    let mut flag = option.clone();
                    flag.text.truncate(index);
                    flag.literal_prefix.clone_from(&flag.text);
                    retained = Some(flag);
                }
                text.get(index + 1..).filter(|tail| !tail.is_empty())
            } else {
                if super::wrapper_option("env", text).0 {
                    if positions.next().is_none() {
                        return uncertain;
                    }
                }
                continue;
            };
            let (value, remove) = match attached {
                Some(value) => (value, None),
                None => {
                    let Some(value_at) = positions.next() else {
                        return Some(env);
                    };
                    if !words[value_at].is_literal() {
                        return Some(env);
                    }
                    (words[value_at].text.as_str(), Some(value_at))
                }
            };
            // env's escapes, substitution and comment rules differ from
            // shell syntax. Only parse the common literal subset.
            if pass == MAX_SPLITS
                || !option.is_literal()
                || value.trim().is_empty()
                || !quotes_balance(value)
                || value.contains([
                    '\\', '$', '#', '\n', '\r', ';', '|', '&', '<', '>', '(', ')', '`',
                ])
            {
                return Some(env);
            }
            let mut parts = super::segments(value);
            let Some(split) = parts.pop() else {
                return Some(env);
            };
            if !parts.is_empty()
                || split.words.is_empty()
                || split.words.iter().any(|w| w.op || w.dynamic)
            {
                return Some(env);
            }
            // Keep the original conservative decision about computed
            // arguments, while still inspecting the literal split program.
            if own_words(&words[env + 1..]).iter().any(|w| !w.is_literal()) {
                uncertain = Some(env);
            }
            let words = &mut seg.to_mut().words;
            if let Some(i) = remove {
                words.remove(i);
            }
            words.splice(at..=at, retained.into_iter().chain(split.words));
            break;
        }
    }
    uncertain
}

/// xargs has a default echo command. Only input that supplies an executable
/// or a shell program here is command text, not ordinary appended data.
pub(super) fn xargs_program(args: &[Word]) -> bool {
    let args = own_words(args);
    let mut replacement = None;
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        let t = arg.text.as_str();
        if !t.starts_with('-') {
            break;
        }
        at += 1;
        match t {
            "--" => break,
            "-I" | "-J" => {
                replacement = args.get(at).map(|w| w.text.as_str());
                at += 1;
            }
            "-i" | "--replace" => replacement = Some("{}"),
            "-n" | "-P" | "-L" | "-a" | "-d" | "-s" | "-E" | "--arg-file" | "--max-args"
            | "--max-procs" | "--delimiter" => at += 1,
            _ => {
                if let Some(key) = t
                    .strip_prefix("-I")
                    .or_else(|| t.strip_prefix("-J"))
                    .or_else(|| t.strip_prefix("--replace="))
                {
                    replacement = Some(key);
                }
            }
        }
    }
    let Some(program) = args.get(at) else {
        return false;
    };
    let from_input =
        |w: &Word| replacement.is_some_and(|key| !key.is_empty() && w.text.contains(key));
    if from_input(program) {
        return true;
    }
    for (i, w) in args.iter().enumerate().skip(at) {
        if SHELLS.contains(&basename(&w.text)) {
            for (n, flag) in args.iter().enumerate().skip(i + 1) {
                if !flag.text.starts_with('-') {
                    break;
                }
                if !flag.text.starts_with("--") && flag.text.contains('c') {
                    return args.get(n + 1).is_none_or(from_input);
                }
            }
        }
    }
    false
}

/// A fixed shell executable can still take its command text from the
/// input. Use the shell's option cursor, so values and positionals after
/// the command string are not mistaken for executable text.
fn parallel_shell_input(words: &[Word], replacement: Option<&str>) -> bool {
    let replaced = |s: &str| {
        replacement.is_some_and(|key| !key.is_empty() && s.contains(key))
            || s.split_once('{')
                .is_some_and(|(_, rest)| rest.contains('}'))
    };
    let checks = |args: &[Word]| {
        // In a plain display template these are operands, not a shell
        // invocation. Keep checking any compound or computed template.
        if args
            .first()
            .is_some_and(|w| matches!(basename(&w.text), "echo" | "printf"))
            && args.iter().all(|w| {
                !w.dynamic
                    && !w
                        .text
                        .contains([';', '&', '|', '`', '$', '\n', '(', ')', '<', '>'])
            })
        {
            return false;
        }
        args.iter().enumerate().any(|(i, word)| {
            let tool = basename(&word.text);
            if !SHELLS.contains(&tool) {
                return false;
            }
            match super::shell_program(tool, &args[i + 1..], &mut Vec::new()) {
                super::Program::Text(Some(program)) => replaced(&program.text),
                super::Program::Text(None) => true,
                _ => false,
            }
        })
    };
    if checks(words) {
        return true;
    }
    // The complete shell invocation may be one quoted template.
    words.first().is_some_and(|w| {
        w.text.contains(char::is_whitespace)
            && super::segments(&w.text)
                .iter()
                .any(|seg| checks(&own_words(&seg.words)))
    })
}

/// The words `parallel` may hand to a shell as they are, of all that stand
/// behind it: its quoted command, or with none in front of the first `:::` each
/// word behind one. Which word is the command and which an option's value
/// (`--colsep ' '`) is not told apart.
pub(super) fn parallel_scripts(
    seg: &Segment,
    k: usize,
    idx: usize,
    segs: &[Segment],
) -> (Vec<String>, bool) {
    let words = own_words(&seg.words[k + 1..]);
    let own: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    const WITH_VALUE: &[&str] = &[
        "-j",
        "-P",
        "-a",
        "-S",
        "-N",
        "-n",
        "-L",
        "-l",
        "-I",
        "-C",
        "-d",
        "-E",
        "-s",
        "--jobs",
        "--arg-file",
        "--sshlogin",
        "--max-args",
        "--max-lines",
        "--colsep",
        "--delimiter",
        "--delay",
        "--timeout",
        "--retries",
        "--joblog",
        "--results",
        "--tagstring",
        "--workdir",
        "--wd",
        "--env",
        "--load",
        "--memfree",
        "--halt",
        "--tmpdir",
        "--shuf-n",
        "--block",
        "--nice",
        "--basefile",
    ];
    let inputs = own
        .iter()
        .position(|w| w.starts_with(":::"))
        .unwrap_or(own.len());
    let (front, inputs) = own.split_at(inputs);
    let mut at = 0;
    let mut uncertain = false;
    let mut replacement = None;
    let mut file = inputs.iter().any(|w| w.starts_with("::::"));
    while let Some(&word) = front.get(at) {
        if !word.starts_with('-') {
            break;
        }
        at += 1;
        if word == "--" {
            break;
        }
        file |= word.starts_with("-a") || word == "--arg-file" || word.starts_with("--arg-file=");
        if word == "-I" {
            replacement = front.get(at).copied();
        } else if let Some(key) = word
            .strip_prefix("-I")
            .or_else(|| word.strip_prefix("--replace="))
        {
            replacement = Some(key);
        }
        if WITH_VALUE.contains(&word) {
            at += 1;
        } else if !matches!(
            word,
            "--bar"
                | "--progress"
                | "--keep-order"
                | "-k"
                | "--line-buffer"
                | "--ungroup"
                | "-0"
                | "--null"
                | "--will-cite"
                | "--no-notice"
        ) && !word.contains('=')
            && !["-j", "-P", "-a", "-N", "-n", "-L", "-S"]
                .iter()
                .any(|prefix| word.starts_with(prefix))
        {
            uncertain = true;
        }
    }
    // Retain the old scan of quoted options even for an ambiguous prefix.
    let mut scripts: Vec<String> = front
        .iter()
        .filter(|w| w.contains(char::is_whitespace))
        .map(|w| w.to_string())
        .collect();
    let program = front.get(at);
    let from_input = program.is_none() || program.is_some_and(|p| p.starts_with('{')) || uncertain;
    if !from_input {
        let shell_input = parallel_shell_input(&words[at..front.len()], replacement);
        return (scripts, words[at].dynamic || shell_input);
    }
    let mut opaque = file || uncertain || program.is_some();
    let mut listed = false;
    for (pos, word) in inputs.iter().enumerate() {
        if word.starts_with(":::") {
            listed = !word.starts_with("::::");
        } else if listed {
            opaque |= words[front.len() + pos].dynamic;
            if word.contains(char::is_whitespace) {
                scripts.push(word.to_string());
            }
        }
    }
    if inputs.is_empty() && !file {
        match stdin_script(seg, idx, segs) {
            ShellScript::Text(text) => scripts.push(text),
            ShellScript::Opaque | ShellScript::None => opaque = true,
        }
    }
    (scripts, opaque)
}
