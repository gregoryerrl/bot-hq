//! Fixed conditions, independent of installed policy. No shell, git or
//! filesystem lookup on any word of a command.
use super::{judge_with, PushPlace, PushVerdict};
use crate::policy::{
    data_reads, presets, private_path, read_only_rules, tool_gate, GateMode, Policy,
};
use std::io::{BufRead, Write};
use std::path::Path;

fn decisions(command: &str, cwd: &Path) -> [&'static str; 6] {
    // Same lists as data_reads::tests. Missing push policy means ask and
    // block force. No repository has a trusted hook here.
    let policy = Policy {
        production_reads: vec![
            "gcloud logging read".into(),
            "gcloud run".into(),
            "bq".into(),
            "psql -h pg-prod-primary-".into(),
        ],
        staging_reads: vec!["psql -h pg-staging-replica-".into()],
        ..Policy::default()
    };
    let home = crate::paths::home_dir().ok();
    let data = home.as_ref().map(|h| h.join(".bot-hq"));
    let place = PushPlace {
        data_dir: Path::new("."),
        policy: None,
        shell: cwd,
        session: &|| Some(cwd.to_owned()),
    };
    let push = judge_with(
        command,
        &place,
        &mut Vec::new(),
        |_, _, _, _| false,
        |a, b| a == b,
    );
    [
        if crate::signaling::is_outward(command) {
            "outward"
        } else {
            "pass"
        },
        match tool_gate::match_keyword("Bash", command, &presets::starter_gate_keywords()) {
            Some(GateMode::Gate) => "gate",
            Some(GateMode::AutoAllow) => "auto",
            None => "pass",
        },
        if private_path::private_path_refusal(
            command,
            Some(cwd),
            home.as_deref(),
            data.as_deref(),
            Some(cwd),
            true,
        )
        .is_some()
        {
            "refuse"
        } else {
            "pass"
        },
        if read_only_rules::command_denial(command).is_some() {
            "refuse"
        } else {
            "pass"
        },
        data_reads::match_command(&policy, command).map_or("pass", |r| r.kind.label()),
        match push {
            Some(PushVerdict::Hold(_)) => "hold",
            Some(PushVerdict::Refuse(_)) => "refuse",
            None => "pass",
        },
    ]
}

#[test]
fn env_launcher_adds_a_pin_only() {
    for command in ["timeout 3 env -S 'python3 task.py'", "timeout 3 env python3 task.py"] {
        assert_eq!(decisions(command, Path::new("/workspace")), ["pass"; 6]);
        assert_eq!(crate::signaling::executed_scripts_split(command).0, ["task.py"]);
    }
    assert!(crate::signaling::executed_scripts_split("echo env python3 task.py").0.is_empty());
}

#[test]
#[ignore = "requires a local JSONL input and a new output file"]
fn replay_reader_decisions() {
    let input =
        std::fs::File::open(std::env::var_os("READER_INPUT").expect("set READER_INPUT")).unwrap();
    let output =
        std::fs::File::create_new(std::env::var_os("READER_OUTPUT").expect("set READER_OUTPUT"))
            .unwrap();
    let mut out = std::io::BufWriter::new(output);
    #[derive(serde::Deserialize)]
    struct Line {
        command: String,
        cwd: String,
    }
    for (index, line) in std::io::BufReader::new(input).lines().enumerate() {
        let row = index + 1;
        let line: Line = line
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| panic!("invalid row {row}"));
        let result = decisions(&line.command, Path::new(&line.cwd));
        writeln!(out, "{row} {}", result.join(" ")).unwrap();
    }
    out.flush().unwrap();
}

#[test]
fn ordinary_commands_keep_their_decisions() {
    // Original lines and common variations using synthetic paths.
    let commands = [
        // CLAUDE.md and CODEBASE.md: checks, bindings and git inspection.
        "cargo test",
        "cargo build",
        "cargo run -- export-bindings",
        "cargo test --test codebase_map_test",
        "cargo test --lib -- signaling::protocol",
        "cargo test --lib | tail -20",
        "cargo build 2>&1 | head -50",
        "git rev-parse HEAD",
        "git -C checkout -c core.fsmonitor=false status --short",
        "git config --get core.hooksPath",
        "git diff --check",
        "git diff --stat | tail -1",
        "git log -1 --oneline",
        "git show --stat HEAD | head",
        "git worktree list --porcelain | grep branch",
        "rg 'fn .*test' src | wc -l",
        "scripts/build-release.sh",
        "scripts/relaunch.sh --dry-run",
        // CI test workflow.
        "npm ci",
        "npm run build",
        "cargo test --no-fail-fast --no-run",
        "cargo test --no-fail-fast",
        "npx vitest run",
        "npx tsc --noEmit",
        "cd frontend && npm ci && npm run build",
        "cd frontend && npx vitest run | tail -10",
        "cd frontend && npx tsc --noEmit",
        "npm run build && cargo test --no-run",
        // scripts/build-release.sh
        "set -euo pipefail",
        r#"cd "$(dirname "$0")/..""#,
        "git worktree list --porcelain -z",
        "IFS= read -r -d '' record < <(git worktree list --porcelain -z)",
        r#"mkdir -p -- "$CARGO_TARGET_DIR""#,
        "node scripts/check-import-cycles.mjs src",
        "(cd frontend && node scripts/check-import-cycles.mjs src && npm run build)",
        "shopt -s nullglob",
        "styles=(frontend/dist/assets/index-*.css)",
        r#"bytes=$(wc -c < "${styles[0]}")"#,
        "commit=$(git describe --always --dirty --abbrev=40 --exclude='*')",
        r#"BOTHQ_BUILD_COMMIT="$commit" cargo build --locked --release --features devtools"#,
        r#"[[ -x "$CARGO_TARGET_DIR/release/bot-hq" ]] || exit 1"#,
        // scripts/relaunch.sh and install-appimage-linux.sh
        "REPO=$(pwd)",
        "sed -n '2,29p' script.sh | sed 's/^# //'",
        "date -u +%Y-%m-%dT%H:%M:%SZ",
        r#"printf '%s\n' "$(date -u)" | head -1"#,
        "command -v sqlite3 >/dev/null || exit 1",
        "while [[ $# -gt 0 ]]; do shift; done",
        r#"APPIMAGE="$(readlink -f "$APPIMAGE")""#,
        r#"echo "extracting $(basename "$APPIMAGE")""#,
        r#"WORK="$(mktemp -d)""#,
        r#"chmod +x "$APPIMAGE""#,
        r#"( cd "$WORK" && "$APPIMAGE" --appimage-extract >/dev/null )"#,
        r#"for lib in "${libs[@]}"; do echo "$lib"; done"#,
        r#"for lib in a b; do if [ -e "$lib" ]; then rm -f "$lib"; fi; done"#,
        "removed=$((removed + 1))",
        r#"mkdir -p "$LIBDIR" "$BINDIR" "$ICONDIR""#,
        r#"mv "$PAYLOAD" "$LIBDIR/squashfs-root""#,
        "cat > launcher <<'LAUNCHER'\n#!/usr/bin/env bash\nexec AppRun \"$@\"\nLAUNCHER",
        "cat > app.desktop <<DESKTOP\n[Desktop Entry]\nName=App\nDESKTOP",
        r#"[ -f "$icon_src" ] && cp -f "$icon_src" "$ICONDIR/app.png""#,
    ];
    assert_eq!(commands.len(), 60);
    for command in commands {
        assert_eq!(
            decisions(command, Path::new("/workspace")),
            ["pass"; 6],
            "{command}"
        );
        let script = "scripts/check-import-cycles.mjs".to_string();
        let expected = match command {
            "node scripts/check-import-cycles.mjs src" => (vec![script], vec![]),
            "(cd frontend && node scripts/check-import-cycles.mjs src && npm run build)" => {
                (vec![], vec![script])
            }
            _ => (vec![], vec![]),
        };
        assert_eq!(
            crate::signaling::executed_scripts_split(command),
            expected,
            "{command}"
        );
    }
}
