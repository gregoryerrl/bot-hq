//! The native area (`src/native/`) may lean only on a short list of crate
//! paths. This test reads every file under it and fails on anything else, so
//! the border in the plan (`docs/plans/2026-11-10-native-tasks-and-driver.md`,
//! T1) is held by the suite, not by habit.
//!
//! What is checked, on the text with comment lines dropped and the whitespace
//! around `::` removed:
//! - every `crate::…` path must sit under an entry of `ALLOWED`
//!   (`crate::signaling::bridge` in `library.rs` only);
//! - `crate::{…}` is refused outright: a group at the root can hide a path;
//! - a `super` chain that climbs above `crate::native`, `crate as …`,
//!   `extern crate`, the library's own name (`bot_hq::`), `#[path = …]` and
//!   `include!` are refused: each is another way to name the rest of the crate.
//!
//! It is a text scan, not a parser. It errs towards refusing (a forbidden path
//! inside a string or a block comment is refused too), and it does not follow
//! what an allowed module re-exports.

use std::fs;
use std::path::{Path, PathBuf};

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
    "crate::meeting::history",
    "crate::meeting::patch",
    "crate::tauri_cmd::error",
];
const LIBRARY_ONLY: &str = "crate::signaling::bridge";
const LIBRARY_FILE: &str = "src/native/library.rs";

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with("::"))
}

/// The source without its comment lines and without whitespace around `::`,
/// so a path split across spaces or lines reads as one.
fn normalized(src: &str) -> String {
    let code: Vec<&str> = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    code.join("\n").split("::").map(str::trim).collect::<Vec<_>>().join("::")
}

/// Where `word` stands as a whole identifier.
fn word_starts(text: &str, word: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find(word) {
        let at = from + i;
        let end = at + word.len();
        let before = text[..at].chars().next_back().is_some_and(is_ident);
        let after = text[end..].chars().next().is_some_and(is_ident);
        if !before && !after {
            out.push(at);
        }
        from = end;
    }
    out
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
    let text = normalized(src);
    let mut out = Vec::new();

    for at in word_starts(&text, "crate") {
        let after = &text[at + "crate".len()..];
        if let Some(tail) = after.strip_prefix("::") {
            if tail.starts_with('{') {
                out.push("crate::{…} (a group at the root can hide a path)".to_string());
                continue;
            }
            let len = tail.find(|c: char| !(is_ident(c) || c == ':')).unwrap_or(tail.len());
            let path = format!("crate::{}", &tail[..len]);
            let path = path.trim_end_matches(':');
            let allowed = if under(path, LIBRARY_ONLY) {
                file == LIBRARY_FILE
            } else {
                ALLOWED.iter().any(|root| under(path, root))
            };
            if !allowed {
                out.push(path.to_string());
            }
        } else if text[..at].trim_end().ends_with("extern") {
            out.push("extern crate".to_string());
        } else if after
            .trim_start()
            .strip_prefix("as")
            .is_some_and(|rest| !rest.chars().next().is_some_and(is_ident))
        {
            out.push("crate as … (renames the crate root)".to_string());
        }
    }

    let depth = depth_below_area(file);
    for at in word_starts(&text, "super") {
        if text[..at].ends_with("super::") {
            continue; // counted from the chain's first `super`
        }
        let mut chain = 1;
        let mut tail = &text[at + "super".len()..];
        while let Some(next) = tail.strip_prefix("::super") {
            if next.chars().next().is_some_and(is_ident) {
                break;
            }
            chain += 1;
            tail = next;
        }
        if chain > depth {
            out.push(format!("`super` ×{chain} climbs above crate::native (this file sits {depth} below it)"));
        }
    }

    for at in word_starts(&text, "bot_hq") {
        if text[at + "bot_hq".len()..].starts_with("::") {
            out.push("bot_hq::… (the library named from inside itself)".to_string());
        }
    }
    for at in word_starts(&text, "include") {
        if text[at + "include".len()..].trim_start().starts_with('!') {
            out.push("include! (can pull in a file from outside the area)".to_string());
        }
    }
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if squeezed.contains("#[path=") || squeezed.contains("#![path=") {
        out.push("#[path = …] (can pull in a file from outside the area)".to_string());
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
        "let x = crate::agents::spawn::build_command(cfg);",
        "use crate::agents::codex::spawn::CodexSpawn;",
        "use crate::storage::Storage;",
        "use crate::signaling::bridge::SignalingBridge;",
        "use crate::meeting::runtime::command;",
        "use crate::meeting::webhooks::x;",
        "use crate::core;",
        "use crate::*;",
        "use crate::{paths, policy};",
        "use crate::meeting::{github, runtime};",
        "use crate::agents::codex::{client, spawn};",
        "use crate ::policy::hooks;",
        "use crate\n    ::policy\n    ::hooks;",
        "use crate as root;",
        "extern crate self as me;",
        "use super::super::policy::hooks;",
        "use bot_hq::policy::hooks;",
        "#[path = \"../policy/hooks.rs\"]\nmod borrowed;",
        "include!(\"../policy/hooks.rs\");",
        "macro_rules! m { () => { $crate::policy::hooks::run() } }",
    ] {
        assert!(!violations(file, forbidden).is_empty(), "not caught: {forbidden}");
    }
    for allowed in [
        "use crate::native::db::NativeDb;",
        "use crate::native::{db, registry};",
        "use crate::process::command;",
        "use crate::core::terminal::TerminalRegistry;",
        "use crate::agents::codex::client::{CodexClient, ServerAnswer};",
        "use crate::meeting::web::WebTools;",
        "pub(crate) fn f() {}",
        "use super::db::NativeDb;",
        "mod tests { use super::*; }",
        "let s = include_str!(\"schema.sql\");",
        "// use crate::policy::hooks; (a comment line is not an import)",
        "    /// see crate::policy::hooks for the gate this area does not use",
    ] {
        let found = violations(file, allowed);
        assert!(found.is_empty(), "wrongly caught: {allowed} -> {found:?}");
    }

    // `super` is measured against where the file sits.
    assert!(!violations("src/native/mod.rs", "use super::policy::hooks;").is_empty());
    assert!(violations("src/native/driver/tools.rs", "use super::super::db::NativeDb;").is_empty());
    assert!(!violations("src/native/driver/tools.rs", "use super::super::super::policy::hooks;").is_empty());
    assert!(!violations("src/native/driver/mod.rs", "use super::super::policy::hooks;").is_empty());

    // The Context Library bridge is `library.rs`'s alone, and nothing else is.
    let bridge = "use crate::signaling::bridge::SignalingBridge;";
    assert!(violations(LIBRARY_FILE, bridge).is_empty(), "library.rs may use the bridge");
    assert!(!violations(LIBRARY_FILE, "use crate::signaling::server::Server;").is_empty());
    assert!(!violations(LIBRARY_FILE, "use crate::policy::hooks;").is_empty());
}
