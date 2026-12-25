//! What the program's first argument asks for.
//!
//! bot-hq's window opens on the live data folder, so a word it does not know
//! must not open it (feedback #196: `bot-hq --version`, typed as a probe,
//! started the app). Every start there is gives no argument at all, and what
//! a system may add on its own begins with `-` or is a path: those keep
//! opening the window. Only a bare word is refused.

/// One command of the program, a first argument that is not the window's.
#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    pub does: &'static str,
    /// Runs for a moment beside the app or its agents, and starts nothing that
    /// needs the environment this process was launched with.
    pub short_lived: bool,
    /// Prints for the terminal it was typed in, which on Windows has to be
    /// attached first.
    pub prints: bool,
}

/// Every command `main` runs.
pub const COMMANDS: &[Command] = &[
    Command { name: "build-info", does: "print what this build is (--json)", short_lived: true, prints: true },
    Command { name: "export-bindings", does: "write the frontend's TypeScript bindings", short_lived: true, prints: true },
    Command { name: "install-hooks", does: "install bot-hq's git hooks in a repository", short_lived: true, prints: true },
    Command { name: "native-hook", does: "answer a planner task's Claude Code hook", short_lived: true, prints: false },
    Command { name: "policy-check", does: "check a commit, a push or a command against the policy", short_lived: true, prints: true },
    Command { name: "restart-recover", does: "recover from a restart that did not finish", short_lived: false, prints: true },
    Command { name: "restart-supervisor", does: "carry out a restart (bot-hq starts it itself)", short_lived: false, prints: true },
    Command { name: "restart-watch", does: "watch a restart (bot-hq starts it itself)", short_lived: true, prints: true },
];

/// What the first argument asks for.
#[derive(Debug)]
pub enum First<'a> {
    /// The window, as with no argument at all.
    Window,
    Command(&'static Command),
    Version,
    Help,
    /// A bare word that is no command: nothing is started for it.
    Unknown(&'a str),
}

/// Sort the program's arguments (`args[0]` is the program) by the first one.
pub fn first(args: &[String]) -> First<'_> {
    let Some(word) = args.get(1).map(String::as_str) else {
        return First::Window;
    };
    match word {
        "--version" => return First::Version,
        "--help" => return First::Help,
        _ => {}
    }
    if let Some(command) = COMMANDS.iter().find(|c| c.name == word) {
        return First::Command(command);
    }
    let bare = !word.is_empty()
        && !word.starts_with('-')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if bare {
        First::Unknown(word)
    } else {
        First::Window
    }
}

/// What `--help` prints, and what follows the refusal of an unknown word.
pub fn usage() -> String {
    let width = COMMANDS.iter().map(|c| c.name.len()).max().unwrap_or(0);
    let mut text = String::from("Usage: bot-hq [command]\n\nWith no command, bot-hq opens its window.\n\nCommands:\n");
    for c in COMMANDS {
        text.push_str(&format!("  {:width$}  {}\n", c.name, c.does));
    }
    text.push_str("\nOptions:\n  --version  print the version\n  --help     print this text\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(word: Option<&str>) -> String {
        let args: Vec<String> = std::iter::once("bot-hq").chain(word).map(String::from).collect();
        match first(&args) {
            First::Window => "window".into(),
            First::Command(c) => format!("command {}", c.name),
            First::Version => "version".into(),
            First::Help => "help".into(),
            First::Unknown(w) => format!("unknown {w}"),
        }
    }

    #[test]
    fn a_bare_word_that_is_no_command_is_refused() {
        for word in ["frobnicate", "build_info", "version", "help", "Policy-Check", "restart", "42", "a"] {
            assert_eq!(sorted(Some(word)), format!("unknown {word}"));
        }
        assert_eq!(sorted(Some("--version")), "version");
        assert_eq!(sorted(Some("--help")), "help");
        for c in COMMANDS {
            assert_eq!(sorted(Some(c.name)), format!("command {}", c.name));
        }
    }

    /// A start refused by mistake leaves bot-hq down until its user looks: what
    /// a system or a launcher may pass opens the window as it always did.
    #[test]
    fn every_start_of_the_window_still_opens_it() {
        assert_eq!(sorted(None), "window");
        for given in [
            "", " ", "-psn_0_1", "-", "--", "-v", "-h", "--versions", "--no-sandbox", "/tmp/notes.md", "notes.md",
            "./notes", "C:\\Users\\me\\notes", "C:notes", "file:///tmp/notes", "bot-hq://open", "two words", "größe",
        ] {
            assert_eq!(sorted(Some(given)), "window", "{given:?}");
        }
    }

    /// `./start` and the relaunch script's fallback run the program with no
    /// argument. (What a restart passes is held where it launches:
    /// `restart::supervisor`, `restart::handover`.)
    #[test]
    fn the_launch_scripts_pass_no_argument() {
        for (name, script) in [
            ("start", include_str!("../start")),
            ("scripts/relaunch.sh", include_str!("../scripts/relaunch.sh")),
        ] {
            let runs: Vec<&str> = script.lines().map(str::trim).filter(|l| l.starts_with("\"$BIN\"")).collect();
            assert_eq!(runs.len(), 1, "{name}: {runs:?}");
            assert!(runs[0].starts_with("\"$BIN\" 2>&1 | tee "), "{name}: {}", runs[0]);
        }
    }

    #[test]
    fn the_usage_names_every_command() {
        let text = usage();
        for c in COMMANDS {
            assert!(text.contains(&format!("  {} ", c.name)), "{} is missing:\n{text}", c.name);
        }
        assert!(text.contains("--version") && text.contains("--help"));
    }

    /// `main` compares the first argument with names in quotes. A command that
    /// is not in [`COMMANDS`] would be refused before `main` came to it.
    #[test]
    fn the_list_holds_every_command_main_runs() {
        let source = include_str!("main.rs");
        let dispatch = source.split("struct StartupState").next().unwrap();
        let mut run: Vec<&str> = dispatch
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("//") && (l.contains("args[1] == ") || l.contains("args.get(1)")))
            .flat_map(|l| l.split('"').skip(1).step_by(2))
            .collect();
        run.sort_unstable();
        run.dedup();
        let listed: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        assert_eq!(run, listed);
    }
}
