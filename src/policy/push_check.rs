//! A `git push` whose own hook would not ask.
//!
//! The approval of a push is a git hook that bot-hq installs in a session's
//! repository. A clone or a submodule inside the session's folder has none, so
//! a push from there went out with no card. This check reads the command line
//! before it runs, asks git which hooks each push in it uses, and holds the
//! push for the same approval when they are not bot-hq's. It asks nothing about
//! a push whose hook asks: that hook goes on deciding.
//!
//! "bot-hq's hook" is one that asks in THIS session: the managed `pre-push` of
//! any repository that names this data folder. It resolves the policy of the
//! session in its environment, whatever project it was written for.
//!
//! Not seen: a push inside a script file, a function, an alias of git's or an
//! interpreter's text; one whose word `push`, or whose program behind a wrapper,
//! the shell computes; one that `--recurse-submodules` makes in a submodule;
//! what a repository's own configuration, or one in `GIT_CONFIG_*`, turns into a
//! forced push; a hooks folder that an earlier command of the same line moves.
//! A push through SSH has no local repository or trusted local push hook.
//! `git send-pack` runs no hook in any repository and is not held. Nor is a
//! hook told from bot-hq's that is written to look like it: one with its marker
//! and its call as the first line that is no comment, with any file that exists
//! as the program; or one that only names such a file beside it
//! (`pre-push.bot-hq`), whether it runs it or not.

use std::path::{Component, Path, PathBuf};

use super::read_only_rules::DATA_TOOLS;
use super::{ForcePushMode, Policy, PushGateMode};
use crate::signaling::{commands_run, RunCommand, ShellKind, Word};

/// What becomes of a line with such a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushVerdict {
    /// Not run and not parked; the text says what to do.
    Refuse(String),
    /// It waits for the user's approval; the text is the card's reason.
    Hold(String),
}

/// Where a line is judged.
pub struct PushPlace<'a> {
    pub data_dir: &'a Path,
    /// `None` when it cannot be read; then nothing is taken as allowed.
    pub policy: Option<&'a Policy>,
    /// The folder the line would run in.
    pub shell: &'a Path,
    /// The session's folder, where bot-hq runs an approved command. Asked only
    /// for a line that is held.
    pub session: &'a dyn Fn() -> Option<PathBuf>,
}

const WRITE_IT_OUT: &str = "NOT RUN: bot-hq cannot tell which repository this push runs in, because the shell computes \
    the folder. Write the folder out: `cd <folder> && git push …`.";

const HOOK_MUST_RUN: &str = "NOT RUN: bot-hq's push hook must run, and this command turns it off (`--no-verify`, another \
    hooks folder, or another git configuration). Push without that. Nothing was parked.";

/// What the card of a held push says ([`PushVerdict::Hold`]): by this it is
/// known as one when it is answered, whatever the check would say by then
/// ([`card_says_held`]).
const HELD: &str = "whose push hook is not bot-hq's, so it is held for approval";

pub(crate) const SSH_NOTICE: &str = "This push runs on another machine through SSH. Approval binds no local commit or ref";
// A NUL cannot occur in a filesystem path. Keep this notice separate from
// every local repository on the same card.
pub(crate) const SSH_NOTICE_KEY: &str = "\0ssh-push";

pub(crate) fn card_says_remote(card: &str, command: &str) -> bool {
    card.split_once(&format!("`{command}`")).is_some_and(|(_, reason)| reason.starts_with(&format!("\n\n{SSH_NOTICE}")))
}

/// Whether a card's text says that `command` is held as a push. The reason
/// stands behind the command, which can hold the same words.
pub(crate) fn card_says_held(card: &str, command: &str) -> bool {
    card.split_once(&format!("`{command}`")).map_or(card, |(_, reason)| reason).contains(HELD)
}

/// Whether `command` can hold a push at all, before anything is asked about it.
/// The shell joins `pu"sh"` and `pu\sh` to the same word.
pub fn may_push(command: &str) -> bool {
    command.replace(['"', '\'', '\\', '\n'], "").contains("push")
}

/// Judge every push of `command`; `None` when none of them needs anything.
pub fn check(command: &str, place: &PushPlace) -> Option<PushVerdict> {
    judge(command, place, &mut Vec::new())
}

/// An SSH notice if held remotely, plus every local repository held, each
/// with its [`repository_mark`]; empty when it is not held. `Err` is why no
/// approval could stand for it: the line is refused, or git finds no repository
/// in one of the folders.
pub fn held_places(command: &str, place: &PushPlace) -> Result<Vec<(String, String)>, String> {
    let mut folders = Vec::new();
    match judge(command, place, &mut folders) {
        None => return Ok(Vec::new()),
        Some(PushVerdict::Refuse(why)) => return Err(why),
        Some(PushVerdict::Hold(_)) => {}
    }
    folders.iter().map(|where_| {
        let HeldPlace::Local(folder) = where_ else {
            return Ok((SSH_NOTICE_KEY.into(), "ssh".into()));
        };
        match repository_mark(folder, None) {
            Some(mark) => Ok((folder.display().to_string(), mark)),
            None => Err(format!(
                "NOT RUN: git finds no repository in {}, where this push may run, so an approval could not say what it \
                 stands for. Nothing was parked. Make the repository first, in a line of its own, and write the push as \
                 `cd <folder> && git push …`.",
                folder.display()
            )),
        }
    }).collect()
}

/// What tells the repository in `folder` from another one that lies there
/// later: its git folder (the folder itself, not only its path), its working
/// folder, and where `remote` pushes to; for `None` where every remote does, and
/// which one the settings name for a push that names none, on a branch or not.
/// `None` when git finds no repository there. What is pushed is no part of it.
pub fn repository_mark(folder: &Path, remote: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let git_dir = git_says(folder, &["rev-parse", "--absolute-git-dir"])?;
    let top = git_says(folder, &["rev-parse", "--show-toplevel"]).unwrap_or_default();
    let pushes_to = match remote {
        // A push can name a place in the remote's stead.
        Some(remote) => git_says(folder, &["remote", "get-url", "--push", "--all", remote]).unwrap_or_else(|| remote.to_string()),
        None => {
            // Read from the settings and not from the branch: a detached HEAD
            // has none, and a branch without a commit is no ref yet.
            let head = git_says(folder, &["symbolic-ref", "-q", "HEAD"]);
            let branch = head.as_deref().and_then(|head| head.strip_prefix("refs/heads/"));
            let of_branch = |setting: &str| git_says(folder, &["config", "--get", &format!("branch.{}.{setting}", branch?)]);
            // In git's own order. With none of them it takes `origin` or the
            // only remote there is.
            let chosen = of_branch("pushRemote")
                .or_else(|| git_says(folder, &["config", "--get", "remote.pushDefault"]))
                .or_else(|| of_branch("remote"));
            format!("{}\0{}", git_says(folder, &["remote", "-v"])?, chosen.unwrap_or_default())
        }
    };
    #[cfg(unix)]
    let itself = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&git_dir).ok().map(|m| (m.dev(), m.ino()))?
    };
    #[cfg(not(unix))]
    let itself = std::fs::metadata(&git_dir).and_then(|m| m.created()).ok()?;
    Some(format!("{:x}", Sha256::digest(format!("{git_dir}\0{itself:?}\0{top}\0{pushes_to}"))))
}

/// The folder in which a push that asks now can be run again: `folder`, the
/// one its hook runs in, when git finds the push's own repository there with
/// nothing but the folder to go by, and the folder can be written into a
/// command.
pub fn rerun_folder(folder: &Path) -> Option<String> {
    let out = crate::process::command("git").current_dir(folder).args(["rev-parse", "--absolute-git-dir"]).output().ok()?;
    let own = String::from_utf8(out.stdout).ok().filter(|_| out.status.success())?;
    let found = git_says(folder, &["rev-parse", "--absolute-git-dir"])?;
    let top = git_says(folder, &["rev-parse", "--show-toplevel"])?;
    (same_folder(Path::new(own.trim_end_matches(['\n', '\r'])), Path::new(&found)) && same_folder(Path::new(&top), folder) && is_plain_folder(&top))
        .then_some(top)
}

/// Whether a shell takes `folder` between double quotes as it is written.
pub(super) fn is_plain_folder(folder: &str) -> bool {
    !folder.contains(|c: char| c.is_control() || matches!(c, '"' | '$' | '`' | '\\' | '!' | '%'))
}

/// What git prints in `folder` when no variable of the caller's says which
/// repository it is; `None` when it fails.
fn git_says(folder: &Path, args: &[&str]) -> Option<String> {
    let mut git = crate::process::command("git");
    git.current_dir(folder).args(args).stdin(std::process::Stdio::null());
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            git.env_remove(name);
        }
    }
    let out = git.output().ok().filter(|out| out.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim_end_matches(['\n', '\r']).to_string())
}

enum HeldPlace { Local(PathBuf), Ssh }

/// [`check`], with the local folders and SSH notice for the held pushes.
fn judge(command: &str, place: &PushPlace, held_in: &mut Vec<HeldPlace>) -> Option<PushVerdict> {
    judge_with(command, place, held_in, Push::runs_own_hook, same_folder)
}

// Inject the two filesystem probes so reader tests never consult a repository.
fn judge_with(
    command: &str,
    place: &PushPlace,
    held_in: &mut Vec<HeldPlace>,
    own_hook: impl Fn(&Push, &Path, bool, &Path) -> bool,
    same: impl Fn(&Path, &Path) -> bool,
) -> Option<PushVerdict> {
    if !may_push(command) {
        return None;
    }
    let asks = place.policy.is_none_or(|p| p.push_gate == PushGateMode::Ask);
    let no_force = place.policy.is_none_or(|p| p.force_push == ForcePushMode::Blocked);
    let runs = commands_run(command);
    // `cp` may be anything on a line that makes a function or an alias.
    let redefines = ["()", "( )", "function", "alias"].iter().any(|made| command.contains(made));
    let mut held = None;
    let mut remote = false;
    let pushes = runs.iter().enumerate().flat_map(|(at, run)| {
        Push::readings(run, &runs[..at], !redefines).into_iter().map(move |push| (at, run, push))
    });
    for (at, run, push) in pushes {
        // Under `auto` a push goes through whatever its hook is, but for what
        // is refused under both settings.
        let refusable = push.skips_hook || !push.overrides.is_empty() || (no_force && push.forced.is_some());
        if !asks && !refusable {
            continue;
        }
        let Some(folders) = push.folders(run, &runs[..at], place.shell) else {
            return Some(PushVerdict::Refuse(WRITE_IT_OUT.to_string()));
        };
        // No local repository can vouch for a hook on another machine.
        // The client still starts in the session folder on approval.
        if push.remote {
            if push.skips_hook || !push.overrides.is_empty() {
                return Some(PushVerdict::Refuse(HOOK_MUST_RUN.to_string()));
            }
            if let Some(forced) = push.forced.as_deref().filter(|_| no_force) {
                return Some(PushVerdict::Refuse(format!(
                    "NOT RUN: this push runs on another machine and {}. The session blocks force pushes.",
                    forcing(forced)
                )));
            }
            if asks {
                if !(place.session)().is_some_and(|session| same(&session, place.shell)) {
                    return Some(PushVerdict::Refuse("NOT RUN: issue the SSH command from the session folder so approval starts the client there.".into()));
                }
                remote = true;
            }
            continue;
        }
        for folder in &folders {
            let asks_here = own_hook(&push, folder, true, place.data_dir);
            if push.skips_hook || !asks_here {
                let would_ask = asks_here || (!push.overrides.is_empty() && own_hook(&push, folder, false, place.data_dir));
                if would_ask {
                    return Some(PushVerdict::Refuse(HOOK_MUST_RUN.to_string()));
                }
            }
            if asks_here {
                continue;
            }
            if let Some(forced) = push.forced.as_deref().filter(|_| no_force) {
                return Some(PushVerdict::Refuse(format!(
                    "NOT RUN: this push runs in {}, whose push hook is not bot-hq's, and {}. The session's force_push \
                     policy is 'blocked' there too. Nothing was parked.",
                    push.place_in(folder).display(),
                    forcing(forced)
                )));
            }
            if !asks {
                continue;
            }
            // An approved command runs in the session's folder: the push, and
            // whatever else is on its line.
            let fixed = push.folders(run, &runs[..at], Path::new("/nowhere")).as_ref() == Some(&folders);
            let others = || line_stays(command, &runs, at, place.shell, !redefines);
            if !(fixed && others()) && !(place.session)().is_some_and(|session| same(&session, place.shell)) {
                let folder = folder.display();
                let rest = if fixed {
                    " An approved line runs in the session's folder, and another command of this line, or a file it \
                     names, would be looked for there too: put every command behind the same `cd … &&` and write files \
                     with their whole path, or issue the push by itself."
                } else {
                    ""
                };
                return Some(PushVerdict::Refuse(format!(
                    "This push runs in {folder}, whose push hook is not bot-hq's, so it needs the user's approval. Issue \
                     it with the folder written out: `cd {folder} && git push …`.{rest}"
                )));
            }
            held_in.push(HeldPlace::Local(push.place_in(folder)));
            held.get_or_insert_with(|| {
                let forced = push.forced.as_deref().map(|word| format!("; {}", forcing(word))).unwrap_or_default();
                format!("this push runs in {}, {HELD}{forced}", push.place_in(folder).display())
            });
        }
    }
    if remote {
        held_in.push(HeldPlace::Ssh);
        let local = held.map(|why| format!(". Also, {why}")).unwrap_or_default();
        return Some(PushVerdict::Hold(format!("{SSH_NOTICE}{local}")));
    }
    held.map(PushVerdict::Hold)
}

/// Whether the whole line means the same wherever it starts: every command of it
/// runs in a folder that the line itself writes out, or looks at none, and so
/// does every redirection. `known`: a program's name says what it is.
fn line_stays(command: &str, runs: &[RunCommand], push: usize, shell: &Path, known: bool) -> bool {
    let known = known && !command.contains(['`']) && !command.contains("$(");
    let bare = |run: &RunCommand| run.program == run.tool || run.program.starts_with("/bin/") || run.program.starts_with("/usr/bin/");
    !names_a_file_beside(command)
        && runs.iter().enumerate().all(|(at, run)| {
            let folders = |start: &Path| Push::default().folders(run, &runs[..at], start);
            if folders(shell).is_some_and(|here| folders(Path::new("/nowhere")) == Some(here)) {
                return true;
            }
            // The push itself is given its folder by its own words.
            let of_git = |word: &String| word.starts_with("GIT_") && word.contains('=');
            known
                && bare(run)
                && run.behind.is_empty()
                && match at == push {
                    true => run.tool == "git" && run.prefix.iter().all(of_git),
                    // `cd ready` looks for `ready` where the line runs.
                    false if matches!(run.tool.as_str(), "cd" | "chdir") => cd_target(run).is_some_and(|to| to.is_absolute()),
                    false => run.prefix.is_empty() && looks_at_no_folder(run),
                }
        })
}

/// Whether a redirection of the line may name a file by a path that counts from
/// where the line runs. One in quotes counts too.
fn names_a_file_beside(command: &str) -> bool {
    let mut rest = command;
    while let Some(at) = rest.find(['<', '>']) {
        let behind = rest[at..].trim_start_matches(['<', '>', '|']);
        let heredoc = rest[at..].starts_with("<<");
        // `2>&1`, `<&-`.
        let duplicate = behind.strip_prefix('&').is_some_and(|fd| fd.starts_with(|c: char| c.is_ascii_digit() || c == '-'));
        let target = behind.trim_start_matches('&').trim_start_matches([' ', '\t', '"', '\'']);
        if heredoc || !(duplicate || target.starts_with('/')) {
            return true;
        }
        rest = behind;
    }
    false
}

/// Whether a command, as it is written, neither reads nor writes a file or a
/// folder: it prints its words, or only what it is piped.
fn looks_at_no_folder(run: &RunCommand) -> bool {
    let words = &run.words;
    // `-5`, `-n5`, `-c`; a value of its own only behind `-n` and `-c`.
    let counts = || {
        words.iter().enumerate().all(|(at, word)| {
            let value = at > 0 && matches!(words[at - 1].text.as_str(), "-n" | "-c");
            let text = word.text.strip_prefix(if value { "+" } else { "-" }).unwrap_or(if value { &word.text } else { "" });
            !text.is_empty() && text.chars().all(|c| c.is_ascii_digit() || (!value && c.is_ascii_alphabetic()))
        })
    };
    // One pattern; no option that takes a file, a folder or a word.
    let searches = || {
        let patterns = words.iter().filter(|w| !w.text.starts_with('-')).count();
        let plain = |w: &&Word| w.text.starts_with('-');
        patterns == 1
            && words.iter().filter(plain).all(|w| w.text.len() > 1 && w.text[1..].chars().all(|c| "EFGPivcnowxqshHlabABCm0123456789".contains(c)))
    };
    match run.tool.as_str() {
        "echo" | "printf" | "true" | "false" | "sleep" => words.iter().all(|word| !word.may_split()),
        "date" => words.iter().all(|word| word.is_literal() && (word.text.starts_with('+') || word.text == "-u")),
        "tr" => words.iter().all(Word::is_literal),
        "cat" => words.is_empty(),
        "head" | "tail" | "wc" => counts() && words.iter().all(Word::is_literal),
        "grep" | "egrep" | "fgrep" => searches() && words.iter().all(Word::is_literal),
        _ => false,
    }
}

fn forcing(word: &str) -> String {
    format!("`{word}` forces it, deletes a branch, or hides which branch it pushes")
}

/// The folders one push may have: git is asked in each of them.
const MOST_FOLDERS: usize = 32;

/// The `export`s in front of one push that may or may not count for it: it is
/// judged with and without each.
const MOST_DOUBTFUL_EXPORTS: usize = 2;

/// The shells `run` has on this machine: from the last `ssh` on, or all.
fn local_shells(run: &RunCommand) -> usize {
    run.around.iter().rposition(|shell| shell.kind == ShellKind::Remote).map_or(0, |at| at + 1)
}

/// Whether what `step`, a command in front of `run`, changes in its shell is
/// changed for `run`: they share the shell, or `run`'s was started from it.
fn reaches(step: &RunCommand, run: &RunCommand) -> bool {
    let shared = step.around.iter().zip(&run.around).take_while(|(a, b)| a == b).count();
    step.around[shared..].iter().all(|shell| shell.kind == ShellKind::Same)
}

/// Whether `run` runs only when `step` has succeeded.
fn surely_before(step: &RunCommand, run: &RunCommand) -> bool {
    step.chain == run.chain || run.around[local_shells(run)..].iter().any(|shell| shell.chain == step.chain)
}

/// One `git push` as the line writes it.
#[derive(Default)]
struct Push {
    remote: bool,
    /// `-C <folder>` and `env -C <folder>`, in their order; `None` in place of
    /// one the shell computes.
    moves: Vec<Option<PathBuf>>,
    /// The same for each shell the push runs in, with the shell's
    /// `Around::floor`.
    shells: Vec<(usize, Vec<Option<PathBuf>>)>,
    /// Options and variables that say which repository: `--git-dir`, `GIT_DIR`.
    location: Settings,
    /// Those that can say where its hooks lie: `-c`, `GIT_CONFIG_…`, `HOME`.
    overrides: Settings,
    /// `--no-verify`.
    skips_hook: bool,
    /// The word that forces it or deletes a branch.
    forced: Option<String>,
    /// The `export`s that may not have happened, or not for this push.
    doubtful: usize,
}

#[derive(Default)]
struct Settings {
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl Settings {
    fn is_empty(&self) -> bool {
        self.args.is_empty() && self.env.is_empty()
    }
}

// An unquoted SSH command may also be seen as words of its outer
// wrapper. Only follow known wrapper positions, never a folder named ssh.
fn starts_ssh(words: &[String]) -> bool {
    let Some((first, mut args)) = words.split_first() else { return false };
    let mut tool = first.rsplit('/').next().unwrap_or(first).to_string();
    loop {
        if tool == "ssh" { return true; }
        let Some((inner, rest)) = super::read_only_rules::unwrap_wrapper(&tool, args) else { return false };
        tool = inner;
        args = rest;
    }
}

impl Push {
    /// The push `run` makes, if it makes one, with every set of variables it
    /// may have.
    fn readings(run: &RunCommand, before: &[RunCommand], known: bool) -> Vec<Self> {
        let Some(mut push) = Push::of(run, before, known, 0) else { return Vec::new() };
        if push.doubtful > MOST_DOUBTFUL_EXPORTS {
            push.moves.push(None);
            return vec![push];
        }
        let others = (1..1u32 << push.doubtful).filter_map(|without| Push::of(run, before, known, without));
        let others: Vec<Self> = others.collect();
        std::iter::once(push).chain(others).collect()
    }

    /// The push `run` makes, if it makes one; `before` are the line's commands
    /// in front of it. `known`: a program's name says what it is. `without`: a
    /// bit for each of the doubtful exports that is left out.
    fn of(run: &RunCommand, before: &[RunCommand], known: bool, without: u32) -> Option<Self> {
        let words = run.words.as_slice();
        // Behind a wrapper bot-hq need not know: `timeout 5 git push`. A
        // program the shell computes is taken for git: `$g -C inner push`.
        let named = words.iter().position(|w| w.text.rsplit('/').next() == Some("git"));
        let computed = named.is_none() && run.program.contains(['$', '`']);
        let git = match named {
            _ if run.tool == "git" || computed => 0,
            _ if DATA_TOOLS.contains(&run.tool.as_str()) => return None,
            named => named? + 1,
        };
        // `cp bin/git push` names a file.
        if git > 0 && known {
            let texts = words[..git - 1].iter().map(|w| &w.text);
            let front: Vec<String> = run.behind.iter().chain([&run.program]).chain(texts).cloned().collect();
            if super::gh_commands::only_names(&front) {
                return None;
            }
        }
        let mut push = Push::default();
        push.remote = local_shells(run) > 0 || run.around.iter().any(|s| starts_ssh(&s.words))
            || (git > 0 && starts_ssh(&std::iter::once(run.program.clone())
                .chain(words[..git].iter().map(|w| w.text.clone())).collect::<Vec<_>>()));

        let mut rest = words[git..].iter();
        let verb = loop {
            let word = rest.next()?;
            let text = word.text.as_str();
            match text {
                "-C" => push.moves.push(rest.next().and_then(folder_of)),
                "-c" => push.overrides.args.extend(["-c".to_string(), push_value(&mut push.moves, rest.next())?]),
                "--config-env" | "--git-dir" | "--work-tree" | "--namespace" | "--attr-source" | "--shallow-file" => {
                    let value = push_value(&mut push.moves, rest.next())?;
                    push.option(format!("{text}={value}"));
                }
                _ if text.starts_with('-') => {
                    if !word.is_literal() {
                        push.moves.push(None);
                    }
                    push.option(text.to_string());
                }
                _ => break word,
            }
        };
        if computed && !(verb.is_literal() && verb.text == "push") {
            return None;
        }
        push.forced = push.overrides.args.iter().find(|setting| forces(setting)).cloned();
        push.overrides.args.retain(|setting| config_env(setting).is_none_or(|(name, _)| !leaves_hooks(name)));
        let rest = rest.as_slice();
        let pushes = |words: &[Word]| words.iter().any(|w| w.text == "push");
        match verb.text.as_str() {
            "push" => push.read_options(rest),
            "subtree" if pushes(rest) => {}
            // It runs in every submodule.
            "submodule" if rest.iter().any(|w| w.text == "foreach") && rest.iter().any(|w| w.text.contains("push")) => {
                push.moves.push(None);
            }
            text if !verb.is_literal() && (text.contains("push") || pushes(rest)) => push.moves.push(None),
            _ => return None,
        }
        // `find … -execdir` runs in the folder of what it finds.
        if run.tool == "find" {
            push.moves.push(None);
        }
        // What the push inherits, the oldest first: of two values of one
        // variable the later counts. Another machine inherits nothing.
        let mut exports = Vec::new();
        for step in before.iter().filter(|step| matches!(step.tool.as_str(), "export" | "declare" | "typeset")) {
            let sets = |w: &Word| w.text.split_once('=').is_some_and(|(name, _)| push.settings_of(name).is_some());
            if !reaches(step, run) || !step.words.iter().any(sets) {
                continue;
            }
            if !surely_before(step, run) {
                push.doubtful += 1;
                if without.checked_shr(push.doubtful as u32 - 1).is_some_and(|bits| bits & 1 == 1) {
                    continue;
                }
            }
            exports.push(step);
        }
        let mut exports = exports.into_iter().peekable();
        for shell in &run.around[local_shells(run)..] {
            while let Some(export) = exports.next_if(|export| export.chain <= shell.floor) {
                push.read_environment(export.words.iter().map(|w| w.text.as_str()).collect());
            }
            let mut moves = push.read_environment(shell.words.iter().map(String::as_str).collect());
            if shell.words.iter().any(|word| matches!(word.as_str(), "-execdir" | "-okdir")) {
                moves.push(None);
            }
            push.shells.push((shell.floor, moves));
        }
        for export in exports {
            push.read_environment(export.words.iter().map(|w| w.text.as_str()).collect());
        }
        // The program too: `env --chdir x git push` reads as a run of `x`.
        let own = run.prefix.iter().chain([&run.program]).map(String::as_str);
        let moves = push.read_environment(own.chain(words[..git].iter().map(|w| w.text.as_str())).collect());
        push.moves.splice(0..0, moves);
        Some(push)
    }

    /// One of git's own options in front of the verb.
    fn option(&mut self, text: String) {
        if text.starts_with("--config-env") {
            self.overrides.args.push(text);
        } else if text == "--bare" || text.starts_with("--git-dir") || text.starts_with("--work-tree") {
            self.location.args.push(text);
        }
    }

    /// Whether a variable says something of this push: `true` when it can say
    /// where the hooks lie, `false` when it says which repository.
    fn settings_of(&self, name: &str) -> Option<bool> {
        // The variables that git's own `--config-env` reads.
        let named = || self.overrides.args.iter().any(|setting| config_env(setting).is_some_and(|(_, given)| given == name));
        match name {
            "GIT_DIR" | "GIT_WORK_TREE" | "GIT_COMMON_DIR" | "GIT_NAMESPACE" => Some(false),
            "HOME" | "XDG_CONFIG_HOME" => Some(true),
            _ => (name.starts_with("GIT_CONFIG") || named()).then_some(true),
        }
    }

    /// `NAME=value` in front of the command; the answer is the folders of
    /// `env -C <folder>`.
    fn read_environment(&mut self, words: Vec<&str>) -> Vec<Option<PathBuf>> {
        let mut moves = Vec::new();
        let mut in_env = false;
        let mut words = words.into_iter();
        while let Some(word) = words.next() {
            in_env |= word.rsplit('/').next() == Some("env");
            let folder = match word {
                "-C" | "--chdir" if in_env => words.next(),
                _ => word.strip_prefix("--chdir=").filter(|_| in_env),
            };
            if let Some(folder) = folder {
                moves.insert(0, (!folder.contains(['$', '`'])).then(|| PathBuf::from(folder)));
                continue;
            }
            let Some((name, value)) = word.split_once('=') else { continue };
            let Some(of_hooks) = self.settings_of(name) else { continue };
            let settings = if of_hooks { &mut self.overrides } else { &mut self.location };
            if value.contains(['$', '`']) {
                self.moves.push(None);
            }
            let value = value.strip_prefix("~/").and_then(under_home).unwrap_or_else(|| value.into());
            settings.env.push((name.to_string(), value.display().to_string()));
        }
        moves
    }

    /// What stands behind the verb. git takes a long option by any beginning
    /// that is its own, so a beginning of a forcing one counts.
    fn read_options(&mut self, words: &[Word]) {
        const FORCING: &[&str] =
            &["--force", "--force-with-lease", "--force-if-includes", "--mirror", "--delete", "--prune"];
        const WITH_VALUE: &[&str] = &["--repo", "--receive-pack", "--exec", "--push-option", "--recurse-submodules"];
        let mut positional = 0;
        let mut only_positional = false;
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let text = word.text.as_str();
            let mut forced = false;
            if only_positional || !text.starts_with('-') || text == "-" {
                // The first is the remote, the rest are refspecs.
                forced = word.may_split() || (positional > 0 && (!word.is_literal() || text.starts_with(['+', ':'])));
                positional += 1;
            } else if text == "--" {
                only_positional = true;
            } else if text.starts_with("--") {
                let name = text.split('=').next().unwrap_or(text);
                self.skips_hook |= name.len() > "--no-v".len() && "--no-verify".starts_with(name);
                forced = !word.is_literal() || FORCING.iter().any(|option| option.starts_with(name));
                if name == text && WITH_VALUE.contains(&name) {
                    words.next();
                }
            } else {
                // `-uf`; an `o` takes the rest, or the next word.
                let (letters, value) = match text[1..].split_once('o') {
                    Some((letters, value)) => (letters, Some(value)),
                    None => (&text[1..], None),
                };
                forced = !word.is_literal() || letters.contains(['f', 'd']);
                if value == Some("") {
                    words.next();
                }
            }
            if forced && self.forced.is_none() {
                self.forced = Some(text.to_string());
            }
        }
    }

    /// Every folder the push may run in when the line starts in `shell`, or
    /// `None` when the shell computes one or they are more than
    /// [`MOST_FOLDERS`]. A `cd` that the push stands behind with `&&` alone has
    /// surely happened; after any other the push may run where the line was
    /// before, and one in a shell that has ended is none of this push's.
    fn folders(&self, run: &RunCommand, before: &[RunCommand], shell: &Path) -> Option<Vec<PathBuf>> {
        // Without the `.` of `-C .`, for the texts.
        fn go(folders: &mut [PathBuf], moves: &[Option<PathBuf>]) -> Option<()> {
            for step in moves {
                let step = step.as_ref()?;
                folders.iter_mut().for_each(|f| *f = f.join(step).components().collect());
            }
            Some(())
        }
        let mut folders = vec![shell.to_path_buf()];
        let mut shells = self.shells.iter().peekable();
        for step in before {
            while let Some((_, moves)) = shells.next_if(|(floor, _)| step.chain > *floor) {
                go(&mut folders, moves)?;
            }
            if !reaches(step, run) {
                continue;
            }
            match step.tool.as_str() {
                // `chdir` is zsh's other name for `cd`.
                "cd" | "chdir" | "pushd" => {
                    let target = cd_target(step)?;
                    let there: Vec<PathBuf> = folders.iter().map(|f| plain(&f.join(&target))).collect();
                    if surely_before(step, run) && step.prefix.is_empty() {
                        folders = there;
                    } else {
                        folders.extend(there);
                    }
                    // Each such step can double the list.
                    folders.sort();
                    folders.dedup();
                    if folders.len() > MOST_FOLDERS {
                        return None;
                    }
                }
                "popd" => return None,
                _ => {}
            }
        }
        for (_, moves) in shells {
            go(&mut folders, moves)?;
        }
        go(&mut folders, &self.moves)?;
        folders.sort();
        folders.dedup();
        Some(folders)
    }

    /// The place a text names for a push that runs in `folder`: the repository
    /// the line gives by itself, else the folder.
    fn place_in(&self, folder: &Path) -> PathBuf {
        let given = |name: &str| self.location.args.iter().find_map(|arg| arg.strip_prefix(name)?.strip_prefix('='));
        let variable = self.location.env.iter().rev().find(|(name, _)| name == "GIT_DIR").map(|(_, value)| value.as_str());
        given("--git-dir").or(variable).map_or_else(|| folder.to_path_buf(), |given| folder.join(given))
    }

    /// Whether the `pre-push` that git runs for this push in `folder` is
    /// bot-hq's. git itself says where the hooks lie, asked with the push's
    /// own options.
    fn runs_own_hook(&self, folder: &Path, with_overrides: bool, data_dir: &Path) -> bool {
        let mut args = self.location.args.clone();
        let mut env = self.location.env.clone();
        if with_overrides {
            args.extend(self.overrides.args.iter().cloned());
            env.extend(self.overrides.env.iter().cloned());
        }
        let out = crate::process::command("git")
            .current_dir(folder)
            .args(&args)
            .args(["rev-parse", "--git-path", "hooks"])
            .envs(env)
            .stdin(std::process::Stdio::null())
            .output();
        let Some(out) = out.ok().filter(|out| out.status.success()) else { return false };
        // Relative, it counts from `folder`: `../.hooks` in a subfolder.
        let hooks = String::from_utf8(out.stdout).unwrap_or_default();
        let hooks = hooks.trim_end_matches(['\n', '\r']);
        !hooks.is_empty() && super::hooks::is_own_push_hook(&folder.join(hooks).join("pre-push"), data_dir)
    }
}

/// The setting and the variable of a `--config-env=<name>=<variable>`.
fn config_env(setting: &str) -> Option<(&str, &str)> {
    setting.strip_prefix("--config-env=")?.rsplit_once('=')
}

/// Whether a setting has no part in where git finds a repository and its hooks,
/// so that git need not be asked with it: its value need not be on the line.
fn leaves_hooks(name: &str) -> bool {
    const SECTIONS: &[&str] = &[
        "http", "credential", "url", "remote", "branch", "push", "user", "author", "committer", "gpg", "commit", "tag",
        "color", "protocol", "pack", "ssh",
    ];
    let name = name.to_ascii_lowercase();
    let section = name.split('.').next().unwrap_or(&name);
    SECTIONS.contains(&section) || matches!(name.as_str(), "core.sshcommand" | "core.askpass")
}

/// An option's value as text. A computed one leaves the push's folder unknown.
fn push_value(moves: &mut Vec<Option<PathBuf>>, word: Option<&Word>) -> Option<String> {
    let word = word?;
    if !word.is_literal() {
        moves.push(None);
    }
    Some(word.text.clone())
}

/// Whether a setting of the line itself, as `-c` or `--config-env` gives it,
/// makes git force: a refspec that does, or a mirror. The value `--config-env`
/// names is not on the line, so its name is enough.
fn forces(setting: &str) -> bool {
    let named = setting.strip_prefix("--config-env=");
    let (name, value) = named.unwrap_or(setting).split_once('=').unwrap_or((setting, "true"));
    let name = name.to_ascii_lowercase();
    let refspec = name.ends_with(".push") && (named.is_some() || value.starts_with(['+', ':']));
    let mirror = name.ends_with(".mirror") && (named.is_some() || !matches!(value, "false" | "no" | "off" | "0"));
    name.starts_with("remote.") && (refspec || mirror)
}

/// Where a `cd` or `pushd` goes, or `None` when the line does not say.
fn cd_target(run: &RunCommand) -> Option<PathBuf> {
    let mut words = run.words.iter().skip_while(|w| matches!(w.text.as_str(), "-P" | "-L" | "-q" | "-s" | "--"));
    let target = match words.next() {
        None if run.tool != "pushd" => under_home("")?,
        None => return None,
        Some(word) if word.text.starts_with(['-', '+']) => return None,
        Some(word) => folder_of(word)?,
    };
    words.next().is_none().then_some(target)
}

/// The folder a word names, `~/` read as the shell reads it.
fn folder_of(word: &Word) -> Option<PathBuf> {
    if word.is_literal() {
        return Some(PathBuf::from(&word.text));
    }
    if word.dynamic {
        return None;
    }
    let rest = if word.text == "~" { "" } else { word.text.strip_prefix("~/")? };
    (!rest.contains(['*', '?', '[', ']', '{', '}', '^', '~', '#'])).then(|| under_home(rest)).flatten()
}

fn under_home(rest: &str) -> Option<PathBuf> {
    crate::paths::home_dir().ok().map(|home| home.join(rest))
}

/// `path` without `.` and `..`, by name, as a shell's `cd` reads it.
fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    real(a) == real(b)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::policy::hooks::{install_hooks, is_own_push_hook};
    use std::os::unix::fs::PermissionsExt;

    /// The session's repository with bot-hq's hooks (`own`), a second one in
    /// it without (`own/inner`), and another project's with bot-hq's (`other`).
    struct Place {
        _dir: tempfile::TempDir,
        root: PathBuf,
        data: PathBuf,
        own: PathBuf,
    }

    /// No hook runs: the program that these hooks name is the test itself.
    fn git(folder: &Path, args: &[&str]) {
        let out = crate::process::command("git")
            .current_dir(folder)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn place() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (data, own, other) = (root.join("data"), root.join("own"), root.join("other"));
        for repo in [&own, &own.join("inner"), &other] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-q"]);
        }
        std::fs::create_dir_all(own.join("sub")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        install_hooks(&own, &data, None).unwrap();
        install_hooks(&other, &data, Some("other")).unwrap();
        Place { _dir: dir, root, data, own }
    }

    fn policy(push_gate: PushGateMode, force_push: ForcePushMode) -> Policy {
        Policy { push_gate, force_push, ..Policy::default() }
    }

    fn asks() -> Policy {
        policy(PushGateMode::Ask, ForcePushMode::Blocked)
    }

    impl Place {
        fn judge(&self, policy: &Policy, command: &str) -> Option<PushVerdict> {
            self.judge_from(&self.own, policy, command)
        }

        fn judge_from(&self, shell: &Path, policy: &Policy, command: &str) -> Option<PushVerdict> {
            let session = || Some(self.own.clone());
            check(command, &PushPlace { data_dir: &self.data, policy: Some(policy), shell, session: &session })
        }
    }

    fn held(verdict: Option<PushVerdict>, command: &str) -> String {
        match verdict {
            Some(PushVerdict::Hold(why)) => why,
            other => panic!("{command}: {other:?}"),
        }
    }

    fn refused(verdict: Option<PushVerdict>, command: &str) -> String {
        match verdict {
            Some(PushVerdict::Refuse(text)) => text,
            other => panic!("{command}: {other:?}"),
        }
    }

    /// Steps that may or may not have happened double the folders: past a
    /// bound the line does not say where the push runs.
    #[test]
    fn many_folder_steps_before_a_push_end_at_a_bound() {
        let at = place();
        let steps = |n: usize| (0..n).map(|i| format!("cd step{i}; ")).collect::<String>();
        let command = format!("{}git push", steps(10));
        assert_eq!(refused(at.judge(&asks(), &command), &command), WRITE_IT_OUT);
        let command = format!("{}git push", steps(3));
        held(at.judge(&asks(), &command), &command);
        // The same folder again and again stays two folders. (Without the
        // bound this line takes more memory than any machine has.)
        let again = format!("cd {}; ", at.own.join("sub").display()).repeat(300);
        assert_eq!(at.judge(&asks(), &format!("{again}git push")), None);
    }

    /// A push is the same push with `&>file` in the middle of it.
    #[test]
    fn both_outputs_in_one_redirection_hide_no_push() {
        let at = place();
        for command in
            ["git &>out -C inner push", "git -C inner &>>out push origin main", "timeout 5 git &>out -C inner push"]
        {
            held(at.judge(&asks(), command), command);
        }
        for command in ["git push &>out --no-verify", "git &>out push --no-verify"] {
            assert_eq!(refused(at.judge(&asks(), command), command), HOOK_MUST_RUN, "{command}");
        }
        for command in ["git push &>out", "git push &>>out -u origin main", "git -C inner &>out status"] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    #[test]
    fn a_push_whose_hook_is_not_bot_hqs_is_held() {
        let at = place();
        let inner = at.own.join("inner");
        for command in [
            "git -C inner push",
            "git -C . -C inner push origin main",
            "git --git-dir inner/.git push",
            "git --git-dir=inner/.git --work-tree=inner push",
            "GIT_DIR=inner/.git git push",
            "env GIT_DIR=inner/.git git push",
            "export GIT_DIR=inner/.git && git push",
            "env -C inner git push",
            "env --chdir=inner git push",
            "env --chdir inner git push",
            "cd inner && git push",
            "cd sub/../inner && git fetch && git push -u origin main",
            "cd inner; git push",
            "pushd inner && git push",
            "(cd inner && git push)",
            "cd inner && sh -c 'git push'",
            "sh -c 'cd inner && git push'",
            "cd inner && git add . && git commit -m x && git push | tail -3",
            "timeout 5 git -C inner push",
            "git -C inner subtree push --prefix x origin y",
            "git push && git -C inner push",
            "git -C not-there-yet push",
            "git -C inner pu\"sh\"",
            "git -C inner pu\\sh",
            "git -C inner --attr-source HEAD push",
            "git --shallow-file f -C inner push",
            "$g -C inner push",
            "\"$GIT\" -C inner push origin main",
            "`which git` -C inner push",
            "chdir inner && git push",
        ] {
            let why = held(at.judge(&asks(), command), command);
            assert!(why.ends_with(", whose push hook is not bot-hq's, so it is held for approval"), "{command}: {why}");
            if !command.contains("not-there") {
                assert!(why.contains(&inner.display().to_string()), "{command}: {why}");
            }
        }
        // A policy that cannot be read allows nothing.
        let nobody = || None;
        let unread = PushPlace { data_dir: &at.data, policy: None, shell: &at.own, session: &nobody };
        assert!(matches!(check("cd inner && git push", &unread), Some(PushVerdict::Refuse(_))));
    }

    /// A shell that the line starts hands its script the variables and the
    /// folder it is given itself.
    #[test]
    fn a_push_in_a_shell_is_judged_with_what_the_shell_is_given() {
        let at = place();
        let inner = at.own.join("inner").display().to_string();
        for command in [
            "GIT_DIR=inner/.git sh -c 'git push'",
            "GIT_DIR=inner/.git GIT_WORK_TREE=inner bash -c 'git push origin main'",
            "env GIT_DIR=inner/.git sh -c 'git push'",
            "env -C inner sh -c 'git push'",
            "env --chdir=inner bash -c 'git push'",
            "timeout 5 env -C inner sh -c 'git push'",
            "GIT_DIR=inner/.git eval 'git push'",
            "GIT_DIR=inner/.git sh -c 'timeout 5 git push'",
            "GIT_DIR=inner/.git sh -c 'sh -c \"git push\"'",
            "sh -c 'GIT_DIR=inner/.git sh -c \"git push\"'",
            "GIT_DIR=inner/.git sh <<'X'\ngit push\nX",
            "echo 'git push' | GIT_DIR=inner/.git sh",
            "env -C sub sh -c 'cd ../inner && git push'",
            "GIT_DIR=.git sh -c 'GIT_DIR=inner/.git git push'",
            "export GIT_DIR=.git; GIT_DIR=inner/.git sh -c 'git push'",
            "GIT_DIR=.git sh -c 'export GIT_DIR=inner/.git; git push'",
            "GIT_DIR=inner/.git sh -c 'echo $(git push)'",
        ] {
            let why = held(at.judge(&asks(), command), command);
            assert!(why.contains(&inner), "{command}: {why}");
        }
        // The `cd` counts as one that may have failed.
        let command = "cd sub && env -C ../inner sh -c 'git push'";
        held(at.judge(&asks(), command), command);
        for command in [
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null sh -c 'git push'",
            "env GIT_CONFIG_GLOBAL=x GIT_CONFIG_PARAMETERS=\"'core.hooksPath=/dev/null'\" sh -c 'git push'",
        ] {
            assert_eq!(refused(at.judge(&asks(), command), command), HOOK_MUST_RUN, "{command}");
        }
        for command in [
            "GIT_DIR=$d sh -c 'git push'",
            "env -C \"$d\" sh -c 'git push'",
            "find . -name x -execdir sh -c 'git push' \\;",
        ] {
            assert_eq!(refused(at.judge(&asks(), command), command), WRITE_IT_OUT, "{command}");
        }
        // What a shell that has ended did is none of the push's.
        for command in [
            "sh -c 'cd inner && git fetch' && git push",
            "sh -c 'export GIT_DIR=inner/.git'; git push",
            "cd sub && sh -c 'cd ../inner'; git push",
        ] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
        // Nor does it hide where the push goes.
        for command in [
            "export GIT_DIR=inner/.git; sh -c 'export GIT_DIR=.git'; git push",
            "export GIT_DIR=inner/.git; (export GIT_DIR=.git); git push",
            "export GIT_DIR=inner/.git; true $(export GIT_DIR=.git); git push",
            "cd inner; (cd ..); git push",
            "cd inner && (cd ..) && git push",
            "cd inner; (cd .. && true) && git push",
            "cd inner; true $(cd ..); git push",
            "(cd inner; (cd ..); git push)",
            "export GIT_DIR=inner/.git; false && export GIT_DIR=.git; git push",
            "sh -c 'GIT_DIR=.git sh -c \"export GIT_DIR=.git\"; cd inner && git push'",
            "cd inner; export GIT_DIR=../.git; unset GIT_DIR; git push",
            "export GIT_DIR=.git; cd inner; ssh host 'git push'",
            "export GIT_DIR=.git && cd inner && ssh host 'git push'",
            // `eval` is the shell itself.
            "eval 'cd inner'; git push",
            "eval 'export GIT_DIR=inner/.git'; git push",
        ] {
            held(at.judge(&asks(), command), command);
        }
        // Past two such variables the line does not say what the push is given.
        let exports = |n: usize| format!("{}git push", "export GIT_DIR=.git; ".repeat(n));
        assert_eq!(at.judge(&asks(), &exports(2)), None);
        assert_eq!(refused(at.judge(&asks(), &exports(3)), "three"), WRITE_IT_OUT);
        assert_eq!(refused(at.judge(&asks(), &exports(400)), "many"), WRITE_IT_OUT);
        let sure = format!("{}git push", "export GIT_DIR=inner/.git && ".repeat(9));
        held(at.judge(&asks(), &sure), &sure);
        for command in [
            "sh -c 'git push'",
            "GIT_TRACE=1 sh -c 'git push'",
            "env -C sub sh -c 'git push'",
            "env -C inner sh -c 'cd .. && git push'",
            "env -C inner sh -c 'git status' && git push",
            "GIT_DIR=inner/.git sh -c 'git status'; git push",
            "GIT_DIR=inner/.git sh -c 'GIT_DIR=.git git push'",
            "export GIT_DIR=inner/.git; GIT_DIR=.git sh -c 'git push'",
            "find . -name x -exec sh -c 'git push' \\;",
        ] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    /// The file a redirection names sets no variable and no folder.
    #[test]
    fn the_name_of_a_redirections_file_says_nothing_about_a_push() {
        let at = place();
        let inner = at.own.join("inner").display().to_string();
        for op in [">", "2>>", "&>"] {
            for command in [
                format!("export GIT_DIR=inner/.git; {op}GIT_DIR=.git sh -c 'git push'"),
                format!("export GIT_DIR=inner/.git && {op}GIT_DIR=.git git push"),
                format!("GIT_DIR=inner/.git {op}GIT_DIR=.git git push"),
                format!("env -C {op}sub inner git push"),
                format!("env -C {op}sub inner sh -c 'git push'"),
            ] {
                let why = held(at.judge(&asks(), &command), &command);
                assert!(why.contains(&inner), "{command}: {why}");
            }
            for command in [
                format!("{op}GIT_DIR=inner/.git git push"),
                format!("{op}GIT_DIR=inner/.git sh -c 'git push'"),
                format!("env -C {op}inner sub git push"),
            ] {
                assert_eq!(at.judge(&asks(), &command), None, "{command}");
            }
        }
    }

    /// The command behind `||` is skipped when the one before it succeeds, and
    /// what follows its `&&` runs then too.
    #[test]
    fn a_folder_change_behind_an_or_may_not_have_happened() {
        let at = place();
        let inner = at.own.join("inner").display().to_string();
        let own = at.own.display();
        for command in [
            format!("cd inner && true || cd {own} && git push"),
            format!("cd inner; true || cd {own} && git push"),
            format!("cd inner && true ||\ncd {own} && git push"),
            format!("cd inner && true || # else\n\ncd {own} && git push"),
            format!("cd inner && true || cd {own} && git fetch && git push"),
            format!("cd inner && true || cd {own} && sh -c 'git push'"),
            format!("cd inner && true || cd {own} && sh -c 'git fetch && git push'"),
            format!("sh -c 'cd inner && true || cd {own} && git push'"),
            "export GIT_DIR=inner/.git; true || export GIT_DIR=.git && git push".to_string(),
            "false || cd inner && git push".to_string(),
        ] {
            let why = held(at.judge(&asks(), &command), &command);
            assert!(why.contains(&inner), "{command}: {why}");
        }
        for command in ["git fetch || true && git push", "cd sub || true && git push", "true || (cd sub && git push)", "git push || echo failed"] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    #[test]
    fn a_submodule_and_a_worktree_of_another_repository_are_held() {
        let at = place();
        let inner = at.own.join("inner");
        git(&inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&inner, &["worktree", "add", "-q", "../tree"]);
        git(&at.own, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "./inner", "module"]);
        for command in ["git -C tree push", "cd module && git push"] {
            held(at.judge(&asks(), command), command);
        }
    }

    #[test]
    fn ssh_program_like_operands_keep_the_full_remote_command() {
        let at = place();
        for line in [
            "ssh sh 'git push --force'",
            "ssh -J gh \"$host\" 'git push --force'",
            "ssh -p 22 bash 'git push --force'",
            "ssh -o ssh host 'git push --force'",
        ] {
            assert!(refused(at.judge(&asks(), line), line).contains("forces"), "{line}");
        }
    }

    #[test]
    fn ssh_option_values_do_not_replace_the_host() {
        let at = place();
        for letter in "BbcDEeFIiJLlmOoPpQRSWw".chars() {
            for option in [format!("-{letter} 22"), format!("-{letter}22"), format!("-v{letter} 22")] {
                let line = format!("ssh {option} \"$host\" 'git push --force'");
                assert!(refused(at.judge(&asks(), &line), &line).contains("forces"), "{line}");
            }
        }
        for line in [
            "ssh -o 'ConnectTimeout=5' -p 22 -- \"$host\" 'git push'",
            "ssh -i key -J jump \"$host\" 'git push'",
            "ssh -p 22 \"$host\" git push",
        ] {
            assert!(held(at.judge(&asks(), line), line).contains(SSH_NOTICE), "{line}");
        }
        assert_eq!(at.judge(&asks(), "ssh -p 22 \"$host\" 'echo git push'"), None);
    }

    #[test]
    fn ssh_push_does_not_inherit_the_local_hook() {
        let at = place();
        for command in [
            "ssh host 'git push'", "ssh host git push", "timeout 5 ssh host git push",
            "GIT_DIR=inner/.git ssh host 'git push'", "ssh -p 22 host 'git push'", "ssh host 'cd sub && git push'",
        ] {
            let why = held(at.judge(&asks(), command), command);
            assert!(why.contains("another machine") && why.contains("no local commit or ref"), "{why}");
            assert!(!why.contains(&at.own.display().to_string()), "{why}");
        }
        for command in [
            "ssh host 'git push --force'", "ssh host git push -f", "ssh host 'git push --no-verify'",
            "ssh host 'git push' --force", "ssh host 'git push' --no-verify",
            "ssh host 'git -c core.hooksPath=elsewhere push'",
        ] {
            refused(at.judge(&asks(), command), command);
        }
        refused(at.judge_from(&at.root, &asks(), "ssh host 'git push'"), "different local folder");
        let auto = policy(PushGateMode::Auto, ForcePushMode::Blocked);
        assert_eq!(at.judge(&auto, "ssh host 'git push'"), None);
    }

    #[test]
    fn a_push_whose_hook_asks_is_left_to_it() {
        let at = place();
        git(&at.own, &["commit", "-q", "--allow-empty", "--no-verify", "-m", "one"]);
        git(&at.own, &["worktree", "add", "-q", "../second"]);
        for command in [
            "git push",
            "git push --force origin main",
            "git push origin :gone",
            "cd sub && git push",
            "chdir sub && git push",
            "$g push",
            "git -C sub push",
            "git -C ../second push",
            "git -c user.name=x push",
            // Another project's managed hook asks with this session's policy.
            "git -C ../other push",
        ] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    #[test]
    fn what_is_no_push_is_not_looked_at() {
        let at = place();
        for command in [
            "echo git -C inner push",
            "grep -rn 'git push' inner",
            "git -C inner status",
            "git -C inner stash push",
            "git -C inner commit -m 'push it'",
            "git -C inner config push.default simple",
            "git -C inner log --grep push",
            "cd $x && make push",
            "$tool -C inner status push",
            "cd inner && $tool \"$x\" push",
        ] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    #[test]
    fn hooks_that_a_relative_configuration_names_are_found_from_a_subfolder() {
        let at = place();
        std::fs::rename(at.own.join(".git/hooks"), at.own.join(".hooks")).unwrap();
        held(at.judge(&asks(), "git push"), "without the hooks");
        git(&at.own, &["config", "core.hooksPath", ".hooks"]);
        for command in ["git push", "cd sub && git push"] {
            assert_eq!(at.judge(&asks(), command), None, "{command}");
        }
    }

    #[test]
    fn without_a_push_gate_only_the_refusals_stand() {
        let at = place();
        let free = policy(PushGateMode::Auto, ForcePushMode::Allowed);
        for command in ["git -C inner push", "git -C inner push --force", "git -C \"$d\" push", "cd inner && git push --no-verify"] {
            assert_eq!(at.judge(&free, command), None, "{command}");
        }
        let auto = policy(PushGateMode::Auto, ForcePushMode::Blocked);
        assert_eq!(at.judge(&auto, "git -C inner push origin main"), None);
        refused(at.judge(&auto, "git -C inner push -f"), "forced");
        refused(at.judge(&free, "git push --no-verify"), "the hook must run");
    }

    #[test]
    fn a_forced_push_past_the_hook_is_refused_where_the_policy_blocks_it() {
        let at = place();
        for args in [
            "-f",
            "-uf origin main",
            "--force",
            "--force-with-lease=main origin main",
            "--force-if-includes",
            "--forc",
            "--mirror",
            "--prune origin",
            "-d origin x",
            "--delete origin x",
            "origin +main",
            "origin main :x",
            "origin -- +main",
            "origin \"$branch\"",
            "origin $branch",
            "--repo origin x +y",
            "-o ci.skip origin +main",
        ] {
            let command = format!("git -C inner push {args}");
            let text = refused(at.judge(&asks(), &command), &command);
            assert!(text.contains("own/inner, whose push hook is not bot-hq's") && text.contains("'blocked'"), "{command}: {text}");
            let allowed = policy(PushGateMode::Ask, ForcePushMode::Allowed);
            assert!(held(at.judge(&allowed, &command), &command).contains("forces it, deletes a branch"), "{command}");
        }
        for args in [
            "",
            "origin main",
            "-u origin main:main",
            "--tags --follow-tags -v",
            "-o -f origin main",
            "--push-option --force origin main",
            "-ofd origin main",
            "--no-force-with-lease origin main",
        ] {
            let command = format!("git -C inner push {args}");
            assert!(!held(at.judge(&asks(), &command), &command).contains("forces it"), "{command}");
        }
    }

    /// git reads a forced refspec from the line's own settings too.
    #[test]
    fn a_setting_on_the_line_that_forces_counts() {
        let at = place();
        let auto = policy(PushGateMode::Auto, ForcePushMode::Blocked);
        for setting in [
            "-c remote.origin.push=+main",
            "-c Remote.origin.Push=:gone",
            "-c remote.origin.mirror",
            "-c remote.origin.mirror=true",
            "--config-env=remote.origin.push=X",
            "--config-env remote.origin.mirror=X",
        ] {
            let command = format!("git -C inner {setting} push");
            for policy in [&asks(), &auto] {
                assert!(refused(at.judge(policy, &command), &command).contains("forces it, deletes a branch"), "{command}");
            }
        }
        for setting in ["-c remote.origin.push=main", "-c remote.origin.mirror=false", "-c push.default=simple", "-c user.name=+x"] {
            let command = format!("git -C inner {setting} push");
            assert!(!held(at.judge(&asks(), &command), &command).contains("forces it"), "{command}");
            assert_eq!(at.judge(&auto, &command), None, "{command}");
        }
    }

    #[test]
    fn a_push_that_turns_bot_hqs_hook_off_is_refused() {
        let at = place();
        for command in [
            "git push --no-verify",
            "git push --no-veri origin main",
            "git -C ../other push --no-verify",
            "git -c core.hooksPath=/dev/null push",
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null git push",
            "X=/dev/null git --config-env=core.hooksPath=X push",
        ] {
            for policy in [asks(), policy(PushGateMode::Auto, ForcePushMode::Allowed)] {
                let text = refused(at.judge(&policy, command), command);
                assert_eq!(text, HOOK_MUST_RUN, "{command}");
            }
        }
        // Where no hook of bot-hq's would run there is none to turn off.
        held(at.judge(&asks(), "git -C inner push --no-verify"), "inner");
    }

    #[test]
    fn a_folder_the_shell_computes_has_to_be_written_out() {
        let at = place();
        for command in [
            "git -C \"$d\" push",
            "git -C inn* push",
            "cd $d && git push",
            "cd \"$(cat where)\" && git push",
            "cd - && git push",
            "chdir \"$d\" && git push",
            "$g -C \"$d\" push",
            "cd inner && cd .. && popd && git push",
            "GIT_DIR=$d git push",
            "git --git-dir=\"$d\" push",
            "git submodule foreach 'git push'",
            "find . -name x -execdir git push \\;",
        ] {
            assert_eq!(refused(at.judge(&asks(), command), command), WRITE_IT_OUT, "{command}");
        }
    }

    /// Approved, a command runs in the session's folder, so a card may only
    /// carry one that means the same there.
    #[test]
    fn a_push_from_another_folder_is_asked_for_with_the_folder_written_out() {
        let at = place();
        let inner = at.own.join("inner");
        let text = refused(at.judge_from(&inner, &asks(), "git push"), "bare");
        assert!(text.ends_with(&format!("`cd {} && git push …`.", inner.display())), "{text}");
        let whole = format!("cd {} && git push", inner.display());
        held(at.judge_from(&inner, &asks(), &whole), &whole);
        held(at.judge_from(&at.root, &asks(), &format!("git -C {} push", inner.display())), "-C");

        // Nor may another command of the line then run in another folder.
        let inner = inner.display();
        for line in [
            format!("touch done && git -C {inner} push"),
            format!("cd ready && git -C {inner} push"),
            format!("chdir ./ready; git -C {inner} push"),
            format!("git -C {inner} push && touch done"),
            format!("cd {inner} && git push; touch done"),
            format!("cd {inner} && git push | tee log"),
            format!("cd {inner} && git push | tail > log"),
        ] {
            let text = refused(at.judge_from(&at.root, &asks(), &line), &line);
            assert!(text.contains("another command of this line"), "{line}: {text}");
            held(at.judge(&asks(), &line), &line);
        }
        // Printing is no reason: these look at a file or a folder beside them.
        for line in [
            format!("cat notes; git -C {inner} push"),
            format!("cd {inner} && git push; cat notes"),
            format!("git -C {inner} push | grep -f patterns"),
            format!("git -C {inner} push | grep -r main"),
            format!("git -C {inner} push | grep -R main"),
            format!("git -C {inner} push | grep -inr main"),
            format!("git -C {inner} push | egrep -dr main"),
            format!("git -C {inner} push | grep --recursive main"),
            format!("git -C {inner} push | grep -d recurse main"),
            format!("git -C {inner} push | grep main -r"),
            format!("git -C {inner} push | grep main notes"),
            format!("git -C {inner} push | head -5 notes"),
            format!("git -C {inner} push | wc --files0-from=notes"),
            format!("git -C {inner} push | jq -f filter"),
            format!("git -C {inner} push | rg main"),
            format!("date -r notes; git -C {inner} push"),
            format!("echo *; git -C {inner} push"),
            format!("echo \"$(cat notes)\"; git -C {inner} push"),
            format!("./echo x; git -C {inner} push"),
            format!("PATH=bin echo x; git -C {inner} push"),
            format!("git -C {inner} push > log"),
            format!("cd {inner} && git push >> log 2>&1"),
            format!("git -C {inner} push &> log"),
            format!("git -C {inner} push < answers"),
            format!("echo x > log; git -C {inner} push"),
            format!("./git -C {inner} push"),
            format!("PATH=bin git -C {inner} push"),
            format!("xargs -a list git -C {inner} push"),
            format!("time -o log git -C {inner} push"),
            format!("echo() {{ cat notes; }}; echo; git -C {inner} push"),
        ] {
            let text = refused(at.judge_from(&at.root, &asks(), &line), &line);
            assert!(text.contains("or a file it names, would be looked for there too"), "{line}: {text}");
        }
        for line in [
            format!("cd {inner} && touch done && git push && touch done"),
            format!("cd {inner} && git push 2>&1 | tail -5"),
            format!("cd {inner} && git push > /dev/null; echo done"),
            format!("cd {inner} && cat notes && git push && grep -f patterns log"),
            format!("cd {inner} && git push > /tmp/log 2>&1; echo \"exit $?\""),
            format!("GIT_TRACE=1 git -C {inner} push 2>&1 | grep -iv remote | tail -n 5"),
            format!("git -C {inner} push &>/dev/null; date -u +%H; sleep 1"),
            format!("cd {inner} && sh -c 'cat notes && git push'"),
        ] {
            held(at.judge_from(&at.root, &asks(), &line), &line);
        }
    }

    /// A setting whose value stands in a variable is git's own way to keep it
    /// off the command line: the push's hook is asked for as git finds it.
    #[test]
    fn a_setting_that_a_variable_gives_does_not_hide_the_hook() {
        let at = place();
        for command in [
            "TOKEN=x git --config-env=http.extraHeader=TOKEN push",
            "TOKEN=x git --config-env http.extraHeader=TOKEN push origin main",
            "TOKEN=\"$OTHER\" git --config-env=http.https://example.invalid/.extraHeader=TOKEN push",
            "export TOKEN=x && git --config-env=http.extraHeader=TOKEN push",
            "git --config-env=http.extraHeader=TOKEN push",
            "TOKEN=x sh -c 'git --config-env=http.extraHeader=TOKEN push'",
            "PAGE=cat git --config-env=core.pager=PAGE push",
            "export PAGE=cat && git --config-env=core.pager=PAGE push",
        ] {
            assert_eq!(at.judge(&asks(), command), None, "{command}: its own hook asks");
        }
        for command in ["TOKEN=x git -C inner --config-env=http.extraHeader=TOKEN push", "PAGE=cat git -C inner --config-env=core.pager=PAGE push"] {
            held(at.judge(&asks(), command), command);
        }
        // One that says where the hooks lie does count, and so does its value.
        for command in [
            "HOOKS=/dev/null git --config-env=core.hooksPath=HOOKS push",
            "HOOKS=/dev/null git --config-env CORE.HOOKSPATH=HOOKS push",
            "export HOOKS=/dev/null && git --config-env=core.hooksPath=HOOKS push",
            "HOOKS=/dev/null sh -c 'git --config-env=core.hooksPath=HOOKS push'",
            "git --config-env=core.hooksPath=HOOKS push",
            "TOKEN=x HOOKS=/dev/null git --config-env=http.extraHeader=TOKEN --config-env=core.hooksPath=HOOKS push",
        ] {
            assert_eq!(refused(at.judge(&asks(), command), command), HOOK_MUST_RUN, "{command}");
        }
        let command = "HOOKS=\"$x\" git --config-env=core.hooksPath=HOOKS push";
        assert_eq!(refused(at.judge(&asks(), command), command), WRITE_IT_OUT);
    }

    /// A program that takes names of files is not one that runs git.
    #[test]
    fn a_file_named_git_is_not_a_push() {
        let at = place();
        for command in [
            "cp /usr/bin/git push",
            "cp -p vendor/git push/",
            "mv git push",
            "ln -s /usr/bin/git push",
            "chmod +x bin/git push.sh push",
            "timeout 5 cp git push",
            "ls | xargs cp git push",
            "touch git push",
        ] {
            assert_eq!(at.judge_from(&at.own.join("inner"), &asks(), command), None, "{command}");
        }
        for command in [
            "timeout 5 git -C inner push",
            "mytool git -C inner push",
            "ls | xargs git -C inner push",
            "sudo -u cp git -C inner push",
            "nice cp; git -C inner push",
            "cp a b && git -C inner push",
            "find . -name cp -exec git -C /srv push \\;",
            "cp() { \"$@\"; }; cp git -C inner push",
            "alias cp=env; cp git -C inner push",
        ] {
            assert!(at.judge(&asks(), command).is_some(), "{command}");
        }
    }

    /// The folder a push is run again in is its repository's own.
    #[test]
    fn a_push_is_run_again_only_in_its_repositorys_own_folder() {
        let at = place();
        let named = |folder: &Path| rerun_folder(folder).map(PathBuf::from);
        assert_eq!(named(&at.own), Some(at.own.clone()));
        assert_eq!(named(&at.own.join("inner")), Some(at.own.join("inner")));
        assert_eq!(named(&at.own.join("sub")), None, "not the top");
        assert_eq!(named(&at.own.join(".git")), None);
        assert_eq!(named(&at.data), None, "no repository");
        assert_eq!(named(&at.root.join("gone")), None);
        for name in ["a \"b\"", "$(x)", "a`b", "a!b"] {
            let folder = at.root.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            git(&folder, &["init", "-q"]);
            assert_eq!(named(&folder), None, "{name}");
            assert!(repository_mark(&folder, None).is_some(), "{name}");
        }
        let mark = |folder: &Path| repository_mark(folder, Some("origin"));
        assert_ne!(mark(&at.own), mark(&at.own.join("inner")));
        assert_eq!(mark(&at.own), mark(&at.own));
        assert_eq!(mark(&at.data), None);
    }

    /// A card stands for repositories that git found, each of them, or for none.
    #[test]
    fn a_held_push_without_a_repository_has_no_mark() {
        let at = place();
        let session = || Some(at.own.clone());
        let asks = asks();
        let marked = |command: &str| {
            held_places(command, &PushPlace { data_dir: &at.data, policy: Some(&asks), shell: &at.own, session: &session })
        };
        let inner = at.own.join("inner");
        let mark = repository_mark(&inner, None).unwrap();
        assert_eq!(marked("git -C inner push"), Ok(vec![(inner.display().to_string(), mark)]));
        assert_eq!(marked("git push"), Ok(Vec::new()));
        for command in ["git -C not-there-yet push", "git -C inner push && git -C not-there-yet push", "cd gone; cd inner && git push"] {
            held(at.judge(&asks, command), command);
            let why = marked(command).unwrap_err();
            assert!(why.starts_with("NOT RUN: git finds no repository in ") && why.contains("Nothing was parked"), "{command}: {why}");
        }
        assert_eq!(marked("git -C \"$d\" push"), Err(WRITE_IT_OUT.to_string()));
    }

    /// A push that names no remote goes where the repository's settings say.
    #[test]
    fn a_repositorys_mark_changes_with_the_remote_a_push_would_take() {
        let at = place();
        let inner = at.own.join("inner");
        git(&inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&inner, &["branch", "-M", "work"]);
        for name in ["origin", "other"] {
            git(&inner, &["remote", "add", name, &format!("../{name}")]);
        }
        let mark = || repository_mark(&inner, None).unwrap();
        let named = || repository_mark(&inner, Some("origin")).unwrap();
        let (first, origin) = (mark(), named());
        // Another branch's setting is none of this push's.
        git(&inner, &["config", "branch.idle.remote", "other"]);
        assert_eq!(mark(), first);
        for (setting, to) in [("branch.work.remote", "other"), ("remote.pushDefault", "origin"), ("branch.work.pushRemote", "other")] {
            let before = mark();
            git(&inner, &["config", setting, to]);
            assert_ne!(mark(), before, "{setting}");
        }
        assert_eq!(named(), origin, "a push that names its remote");
    }

    /// The settings are asked also where git has no branch to ask them for.
    #[test]
    fn a_repositorys_mark_holds_the_push_remote_without_a_branch() {
        let at = place();
        let inner = at.own.join("inner");
        git(&inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
        for name in ["origin", "other"] {
            git(&inner, &["remote", "add", name, &format!("../{name}")]);
        }
        let changes = |setting: &str, to: &str| {
            let before = repository_mark(&inner, None).unwrap();
            assert_eq!(repository_mark(&inner, None).unwrap(), before);
            git(&inner, &["config", setting, to]);
            assert_ne!(repository_mark(&inner, None).unwrap(), before, "{setting}");
        };
        git(&inner, &["checkout", "-q", "--detach"]);
        changes("remote.pushDefault", "other");
        changes("remote.pushDefault", "origin");
        // A branch that shares its name with a tag.
        git(&inner, &["checkout", "-q", "-b", "twice"]);
        git(&inner, &["tag", "twice"]);
        changes("branch.twice.pushRemote", "other");
        // A branch with no commit yet, its name with a dot in it.
        git(&inner, &["checkout", "-q", "--orphan", "new.one"]);
        changes("remote.pushDefault", "other");
        changes("branch.new.one.pushRemote", "origin");
    }

    #[test]
    fn a_command_that_quotes_a_held_pushs_card_is_none() {
        let card = |command: &str, reason: &str| format!("Run it?\n\n`{command}`\n\n{reason}.");
        let reason = format!("this push runs in /x, {HELD}");
        let quotes = format!("gh issue create -b 'a push, {HELD}'");
        assert!(!card_says_held(&card(&quotes, "matched `gh`"), &quotes));
        assert!(card_says_held(&card(&quotes, &reason), &quotes));
        assert!(card_says_held(&card("git push", &reason), "git push"));
        // A card that shows the command in another way is read whole.
        assert!(card_says_held(&card("git push", &reason), "git  push"));
    }

    #[test]
    fn a_hook_is_bot_hqs_only_when_it_would_ask_here() {
        let at = place();
        let hook = at.own.join(".git/hooks/pre-push");
        let body = std::fs::read_to_string(&hook).unwrap();
        let write = |path: &Path, body: &str, mode: u32| {
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let own = || is_own_push_hook(&hook, &at.data);
        assert!(own());
        assert!(!is_own_push_hook(&hook, &at.root), "another data folder");
        let program = std::env::current_exe().unwrap().display().to_string();
        for (changed, why) in [
            (body.replace(&program, "/nonexistent/bot-hq"), "the program is gone"),
            (body.replace("\nexec ", "\nexit 0\nexec "), "it ends before it asks"),
            (body.replace("pre-push", "post-commit"), "another hook's text"),
            ("#!/bin/sh\nexit 0\n".to_string(), "not bot-hq's"),
        ] {
            write(&hook, &changed, 0o755);
            assert!(!own(), "{why}");
        }
        write(&hook, &body, 0o644);
        assert!(!own(), "git passes over a hook that is not executable");
        // A project's own hook, with bot-hq's beside it.
        let beside = hook.with_file_name("pre-push.bot-hq");
        write(&beside, &body, 0o755);
        for (wired, counts) in [
            ("#!/bin/sh\n\"$(dirname \"$0\")/pre-push.bot-hq\" \"$@\" || exit 1\nmake lint\n", true),
            ("#!/bin/sh\n# pre-push.bot-hq is not run\nmake lint\n", false),
            ("#!/bin/sh\nmake lint\n", false),
        ] {
            write(&hook, wired, 0o755);
            assert_eq!(own(), counts, "{wired}");
        }
    }
}

#[cfg(test)]
mod reader_replay;
