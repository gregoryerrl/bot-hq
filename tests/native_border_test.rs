//! The native area (`src/native/`) may lean only on a short list of crate
//! paths. This test reads every file under it and fails on anything else, so
//! the border in the plan (`docs/plans/2026-11-10-native-tasks-and-driver.md`,
//! T1) is held by the suite, not by habit.
//!
//! Each file is read as Rust tokens (`proc_macro2`), so a comment or the
//! contents of a string are never code here, wherever they are placed.
//! Checked:
//! - every `crate::…` path must sit under an entry of `ALLOWED`, or, in
//!   `library.rs` alone, under an entry of `LIBRARY_ONLY`;
//! - `crate::` followed by a group, a glob or a macro variable is refused
//!   outright: at the root each can hide a path;
//! - a `super` chain that climbs above `crate::native`, `crate as …`,
//!   `extern crate`, the library's own name (`bot_hq::`), `include!`, and a
//!   `path = …` key in any attribute (`#[path]`, also inside `cfg_attr`) are
//!   refused: each is another way to name the rest of the crate;
//! - a file that does not lex is refused.
//!
//! What it cannot see: what an allowed module re-exports, a type that arrives
//! by inference without being named, and a path a macro assembles from pieces.

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

const AREA: &str = "src/native/";
const ALLOWED: &[&str] = &[
    "crate::native",
    "crate::process",
    "crate::paths",
    "crate::text",
    "crate::core::terminal",
    "crate::agents::codex::client",
    "crate::meeting::github",
    "crate::meeting::web",
    "crate::meeting::external",
    "crate::meeting::caption::safe_caption",
    "crate::meeting::history",
    "crate::meeting::patch",
    "crate::tauri_cmd::error",
];
/// For `library.rs` and no other file: the bridge, for the library's guarded
/// write and its index; what the bridge keeps of the library's last push
/// (two plain types, so that every kind of outcome is matched by name); the
/// rule the meeting's reads refuse by; and the pinned reader with what one
/// look of it found, for a whole file from one read and a walk that follows
/// no symlink. All are single items, not modules. (`crate::signaling::bridge`
/// itself is a private module and cannot be named from here; the types are
/// re-exported.)
const LIBRARY_ONLY: &[&str] = &[
    "crate::signaling::SignalingBridge",
    "crate::signaling::LibraryPushSeen",
    "crate::signaling::LibraryPushKind",
    "crate::meeting::tools::cl_exclusion",
    "crate::agents::helper_reads::RepoReads",
    "crate::agents::helper_reads::Looked",
];
const LIBRARY_FILE: &str = "src/native/library.rs";

#[derive(Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// `::`
    Sep,
    Punct(char),
    Open(Delimiter),
    Close(Delimiter),
    Literal,
}

/// The file's tokens in reading order, groups opened out.
fn flatten(stream: TokenStream, out: &mut Vec<Tok>) {
    let mut joint_colon = false;
    for tree in stream {
        let was_joint_colon = std::mem::take(&mut joint_colon);
        match tree {
            TokenTree::Ident(name) => {
                let name = name.to_string();
                out.push(Tok::Ident(name.strip_prefix("r#").unwrap_or(&name).to_string()));
            }
            TokenTree::Punct(p) if p.as_char() == ':' && was_joint_colon => {
                out.pop();
                out.push(Tok::Sep);
            }
            TokenTree::Punct(p) => {
                joint_colon = p.as_char() == ':' && p.spacing() == Spacing::Joint;
                out.push(Tok::Punct(p.as_char()));
            }
            TokenTree::Literal(_) => out.push(Tok::Literal),
            TokenTree::Group(group) => {
                out.push(Tok::Open(group.delimiter()));
                flatten(group.stream(), out);
                out.push(Tok::Close(group.delimiter()));
            }
        }
    }
}

fn ident(toks: &[Tok], at: usize) -> Option<&str> {
    match toks.get(at) {
        Some(Tok::Ident(name)) => Some(name),
        _ => None,
    }
}

fn under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with("::"))
}

/// How many modules below `crate::native` a file's own module sits.
fn depth_below_area(file: &str) -> usize {
    let rel = file.strip_prefix(AREA).unwrap_or(file);
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.last() == Some(&"mod.rs") {
        parts.len() - 1
    } else {
        parts.len()
    }
}

/// What `file` says that it may not, one entry per offence.
fn violations(file: &str, src: &str) -> Vec<String> {
    let stream = match TokenStream::from_str(src) {
        Ok(stream) => stream,
        Err(e) => return vec![format!("does not read as Rust tokens ({e}), so it cannot be checked")],
    };
    let mut toks = Vec::new();
    flatten(stream, &mut toks);
    let depth = depth_below_area(file);
    let mut out = Vec::new();

    for at in 0..toks.len() {
        match &toks[at] {
            Tok::Ident(name) if name == "crate" => {
                if toks.get(at + 1) == Some(&Tok::Sep) {
                    let mut path = String::from("crate");
                    let mut next = at + 2;
                    while let Some(segment) = ident(&toks, next) {
                        path.push_str("::");
                        path.push_str(segment);
                        if toks.get(next + 1) != Some(&Tok::Sep) {
                            break;
                        }
                        next += 2;
                    }
                    if path == "crate" {
                        out.push("`crate::` followed by a group, a glob or a macro variable (it can hide a path)".into());
                        continue;
                    }
                    let allowed = if LIBRARY_ONLY.iter().any(|root| under(&path, root)) {
                        file == LIBRARY_FILE
                    } else {
                        ALLOWED.iter().any(|root| under(&path, root))
                    };
                    if !allowed {
                        out.push(path);
                    }
                } else if at > 0 && ident(&toks, at - 1) == Some("extern") {
                    out.push("extern crate".into());
                } else if ident(&toks, at + 1) == Some("as") {
                    out.push("crate as … (renames the crate root)".into());
                }
            }
            Tok::Ident(name) if name == "super" => {
                let continues = at >= 2 && toks[at - 1] == Tok::Sep && ident(&toks, at - 2) == Some("super");
                if continues {
                    continue; // counted from the chain's first `super`
                }
                let mut chain = 1;
                let mut next = at + 1;
                while toks.get(next) == Some(&Tok::Sep) && ident(&toks, next + 1) == Some("super") {
                    chain += 1;
                    next += 2;
                }
                if chain > depth {
                    out.push(format!("`super` ×{chain} climbs above crate::native (this file sits {depth} below it)"));
                }
            }
            Tok::Ident(name) if name == "bot_hq" && toks.get(at + 1) == Some(&Tok::Sep) => {
                out.push("bot_hq::… (the library named from inside itself)".into());
            }
            Tok::Ident(name) if name == "include" && toks.get(at + 1) == Some(&Tok::Punct('!')) => {
                out.push("include! (can pull in a file from outside the area)".into());
            }
            Tok::Punct('#') => {
                let mut open = at + 1;
                if toks.get(open) == Some(&Tok::Punct('!')) {
                    open += 1;
                }
                if toks.get(open) != Some(&Tok::Open(Delimiter::Bracket)) {
                    continue;
                }
                let mut level = 0usize;
                for i in open..toks.len() {
                    match &toks[i] {
                        Tok::Open(_) => level += 1,
                        Tok::Close(_) => {
                            level -= 1;
                            if level == 0 {
                                break;
                            }
                        }
                        Tok::Ident(key) if key == "path" && toks.get(i + 1) == Some(&Tok::Punct('=')) => {
                            out.push("a `path = …` attribute (can pull in a file from outside the area)".into());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read src/native") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn native_area_imports_only_what_it_may() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src/native"), &mut files);
    assert!(!files.is_empty(), "the walk found no file under src/native");
    let mut bad = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let src = fs::read_to_string(&file).expect("read source");
        for what in violations(&rel, &src) {
            bad.push(format!("{rel}: {what}"));
        }
    }
    assert!(bad.is_empty(), "the native area reaches outside its border:\n{}", bad.join("\n"));
}

#[test]
fn the_detector_catches_what_it_must() {
    let file = "src/native/runner.rs";
    for forbidden in [
        "use crate::core::sequencer::RingState;",
        "use crate::policy::hooks;",
        "fn f() { let x = crate::agents::spawn::build_command(cfg); }",
        "use crate::agents::codex::spawn::CodexSpawn;",
        "use crate::storage::Storage;",
        "use crate::signaling::SignalingBridge;",
        "use crate::signaling::LibraryPushSeen;",
        "use crate::signaling::bridge::SignalingBridge;",
        "use crate::meeting::tools::cl_exclusion;",
        "use crate::agents::helper_reads::RepoReads;",
        "use crate::meeting::runtime::command;",
        "use crate::meeting::webhooks::x;",
        "use crate::core;",
        "use crate::*;",
        "use crate::{paths, policy};",
        "use crate::meeting::{github, runtime};",
        "use crate::agents::codex::{client, spawn};",
        "use crate::r#policy::hooks;",
        // Spacing, line breaks and comments between tokens change nothing.
        "use crate ::policy::hooks;",
        "use crate\n    ::policy\n    ::hooks;",
        "use crate /* note */ ::policy::hooks;",
        "use crate // note\n    ::policy::hooks;",
        "include /* note */ !(\"../policy/hooks.rs\");",
        // A quote character and a `//` inside a string cannot hide what follows.
        "fn f() { let a = '\"'; let u = \"//\"; let x = crate::policy::hooks::run(); }",
        // The other ways to name the rest of the crate.
        "use crate as root;",
        "extern crate self as me;",
        "use super::super::policy::hooks;",
        "use bot_hq::policy::hooks;",
        "fn f(y: T) { let x: ::bot_hq::policy::Thing = y; }",
        "#[path = \"../policy/hooks.rs\"]\nmod borrowed;",
        "#[cfg_attr(all(), path = \"../policy/hooks.rs\")]\nmod borrowed;",
        "include!(\"../policy/hooks.rs\");",
        "macro_rules! m { () => { $crate::policy::hooks::run() } }",
        "macro_rules! m { ($a:ident) => { crate::$a::run() } }",
        // What cannot be read cannot be passed.
        "fn broken( {",
    ] {
        assert!(!violations(file, forbidden).is_empty(), "not caught: {forbidden}");
    }
    for allowed in [
        "use crate::native::db::NativeDb;",
        "use crate::native::{db, registry};",
        "use crate::native::*;",
        "use crate::process::command;",
        "use crate::core::terminal::TerminalRegistry;",
        "use crate::agents::codex::client::{CodexClient, ServerAnswer};",
        "use crate::meeting::web::WebTools;",
        "pub(crate) fn f() {}",
        "use super::db::NativeDb;",
        "mod tests { use super::*; }",
        "fn f() { let s = include_str!(\"schema.sql\"); }",
        "#[derive(Debug)]\nstruct S { path: String }\nfn f(s: S) -> String { let path = s.path; path }",
        // Comments and strings are not code.
        "// use crate::policy::hooks;",
        "/// see crate::policy::hooks for the gate this area does not use\nfn f() {}",
        "/* use crate::policy::hooks; */ fn f() {}",
        "fn f() {} // crate::policy::hooks",
        "fn f() -> &'static str { \"use crate::policy::hooks;\" }",
    ] {
        let found = violations(file, allowed);
        assert!(found.is_empty(), "wrongly caught: {allowed} -> {found:?}");
    }

    // `super` is measured against where the file sits.
    assert!(!violations("src/native/mod.rs", "use super::policy::hooks;").is_empty());
    assert!(violations("src/native/driver/tools.rs", "use super::super::db::NativeDb;").is_empty());
    assert!(!violations("src/native/driver/tools.rs", "use super::super::super::policy::hooks;").is_empty());
    assert!(!violations("src/native/driver/mod.rs", "use super::super::policy::hooks;").is_empty());

    // The bridge, its record of the library's last push, the meeting's read
    // rule and the pinned reader are `library.rs`'s alone: those items, and
    // nothing beside them in their modules.
    for item in [
        "use crate::signaling::SignalingBridge;",
        "use crate::signaling::LibraryPushSeen;",
        "use crate::signaling::LibraryPushKind;",
        "use crate::meeting::tools::cl_exclusion;",
        "use crate::agents::helper_reads::RepoReads;",
    ] {
        assert!(violations(LIBRARY_FILE, item).is_empty(), "library.rs may use: {item}");
    }
    for beside in [
        "use crate::signaling::start_signaling_server;",
        "use crate::signaling::{SignalingBridge, SignalingEvent};",
        "use crate::signaling::bridge::SignalingBridge;",
        "use crate::meeting::tools::ToolContext;",
        "use crate::meeting::tools::{cl_exclusion, ToolContext};",
        "use crate::meeting::tools;",
        "use crate::agents::helper_reads;",
        "use crate::agents::helper_reads::tool_specs;",
        "use crate::agents::helper_reads::{ExcludeFn, RepoReads};",
        "use crate::agents::spawn::build_command;",
        "use crate::policy::hooks;",
    ] {
        assert!(!violations(LIBRARY_FILE, beside).is_empty(), "library.rs reached: {beside}");
    }
}

/// The one fact the area shares with the policy layer without naming it:
/// the marker in a git hook that the policy layer installed. The area may
/// not name `crate::policy`, so `src/native/checkout.rs` writes the marker
/// down a second time, and nothing but this keeps the two together. Hooks
/// installed by the policy layer itself have to be the hooks the native
/// checkout finds, and so refuses to work beside.
#[cfg(unix)]
#[tokio::test]
async fn the_native_checkout_finds_the_hooks_the_policy_layer_installs() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, data, home) = (dir.path().join("repo"), dir.path().join("data"), dir.path().join("home"));
    for made in [&repo, &data, &home] {
        fs::create_dir_all(made).unwrap();
    }
    // Git as nobody's: no global or system configuration can move the hooks elsewhere.
    let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
        ("PATH".into(), std::env::var_os("PATH").unwrap()),
        ("HOME".into(), home.clone().into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
    ];
    let init = std::process::Command::new("git").current_dir(&repo).args(["init", "-q"]).env_clear().envs(env.iter().cloned()).output().expect("git runs");
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    let report = bot_hq::policy::hooks::install_hooks(&repo, &data, Some("pilot")).unwrap();
    let mut installed = report.installed.clone();
    installed.sort();
    assert!(!installed.is_empty(), "the policy layer installed no hook: {report:?}");

    let found = bot_hq::native::checkout::Checkouts::with_env(env).managed_hooks(&repo).await.unwrap();
    let mut found: Vec<String> = found.iter().map(|hook| hook.file_name().unwrap().to_string_lossy().into_owned()).collect();
    found.sort();
    assert_eq!(found, installed, "the native checkout does not find the hooks the policy layer installs: the marker is written down in both, and has changed in one");
}

/// The other fact the area shares with the classic connectors without
/// naming them: what marks a Codex home as one bot-hq manages for its
/// participants. The area may not name `crate::agents::codex::home`, so
/// `src/native/driver/host.rs` writes that mark down a second time. The
/// hooks file the participant connector itself writes has to be one the
/// Driver's home check refuses: under such a home every tool call of the
/// Driver would be put to bot-hq's gate.
#[test]
fn the_drivers_home_check_refuses_the_home_the_participant_connector_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (managed, own) = (dir.path().join("codex-bot-hq"), dir.path().join("codex"));
    fs::create_dir_all(&own).unwrap();
    bot_hq::native::driver::host::check_home(&own).expect("a home the connector has written nothing into");

    let written = bot_hq::agents::codex::home::write_hooks_json(&managed, Path::new("/Applications/bot-hq"), Path::new("/Users/someone/.bot-hq")).unwrap();
    assert_eq!(written, managed.join("hooks.json"));
    let refused = bot_hq::native::driver::host::check_home(&managed).expect_err(
        "the Driver's home check passes the home the participant connector writes: the mark is written down in both, and has changed in one",
    );
    assert!(format!("{refused:#}").contains("manages"), "{refused:#}");
}

/// A change of the area's own database begins by taking the writer's place
/// (`NativeDb::begin_writing`). A plain transaction that reads and then
/// writes is turned away by SQLite at once when another connection wrote in
/// between ("database is locked"), and the area has several connections.
/// So, outside of its tests, the area opens a plain transaction only where
/// this list says so, and each entry says why it may.
const PLAIN_TRANSACTIONS: &[(&str, usize, &str)] = &[
    ("src/native/board.rs", 2, "a project's board and a task's page: they only read, each from one moment"),
    ("src/native/db.rs", 2, "the schema's own making and its upgrade: nobody else has the database yet"),
];

/// How many plain transactions a file opens outside of its tests: a pool's
/// `begin()` that is awaited, above the file's `mod tests`, in what is no
/// comment line. Blanks and line ends are taken out first, so a call that
/// is written over several lines counts like one that is not.
fn plain_transactions(src: &str) -> usize {
    let own: String = src
        .lines()
        .take_while(|line| !["mod tests", "pub(crate) mod tests", "pub mod tests"].iter().any(|opens| line.starts_with(opens)))
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(|line| line.chars().filter(|c| !c.is_whitespace()))
        .collect();
    own.matches(".begin().await").count() + own.matches(".try_begin().await").count()
}

#[test]
fn a_change_of_the_areas_database_begins_by_taking_the_writers_place() {
    // The count sees what it must, and not what is a comment or a test's.
    assert_eq!(plain_transactions("fn a() {\n    let mut tx = self.db.pool().begin().await?;\n}\n"), 1);
    assert_eq!(plain_transactions("fn a() {\n    let mut tx = pool.begin().await.context(\"x\")?;\n    let other = db.pool().try_begin().await?;\n}\n"), 2);
    assert_eq!(plain_transactions("fn a() {\n    let mut tx = self\n        .db\n        .pool()\n        .begin()\n        .await?;\n}\n"), 1);
    assert_eq!(plain_transactions("fn a() {\n    // a plain one: pool().begin().await\n    let mut tx = self.db.begin_writing().await?;\n    let counted = self.works.begin();\n}\n"), 0);
    assert_eq!(plain_transactions("fn a() {}\n#[cfg(test)]\nmod tests {\n    let mut tx = db.pool().begin().await.unwrap();\n}\n"), 0);

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src/native"), &mut files);
    assert!(!files.is_empty(), "the walk found no file under src/native");
    let mut bad = Vec::new();
    let mut writing = 0;
    for file in files {
        let rel = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let src = fs::read_to_string(&file).expect("read source");
        let found = plain_transactions(&src);
        let may = PLAIN_TRANSACTIONS.iter().find(|(path, ..)| *path == rel).map_or(0, |(_, most, _)| *most);
        if found != may {
            bad.push(format!("{rel}: {found} plain transactions outside its tests, where {may} are expected"));
        }
        writing += src.matches(".begin_writing().await").count();
    }
    assert!(bad.is_empty(), "a change of the native database has to begin with `begin_writing` (or the list above is to say why not):\n{}", bad.join("\n"));
    assert!(writing >= 15, "only {writing} changes begin with `begin_writing`: was the area read at all?");
}
