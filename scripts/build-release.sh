#!/usr/bin/env bash
# Build in an explicit private Cargo target. The caller installs the result.
set -euo pipefail
cd "$(dirname "$0")/.."

: "${CARGO_TARGET_DIR:?set CARGO_TARGET_DIR to an isolated directory before building}"
# The first worktree is the main checkout, even when this script runs in a
# linked one. Read its NUL-delimited path so whitespace is preserved.
if ! IFS= read -r -d '' main_record < <(git worktree list --porcelain -z) ||
   [[ $main_record != "worktree "* ]]; then
  echo "cannot identify the main checkout's installed target" >&2
  exit 1
fi
installed="${main_record#worktree }/target"
mkdir -p -- "$CARGO_TARGET_DIR"
if [[ "$CARGO_TARGET_DIR" -ef "$installed" ||
      "$CARGO_TARGET_DIR/release" -ef "$installed/release" ||
      "$CARGO_TARGET_DIR/release/bot-hq" -ef "$installed/release/bot-hq" ]]; then
  echo "CARGO_TARGET_DIR shares the installed release target; choose an isolated directory" >&2
  exit 1
fi

# The restart tool reads these step lines in its build log and names the
# failed step by them (src/restart/failure.rs has the same four).
(
  cd frontend
  echo "bot-hq build step: cycle check"
  node scripts/check-import-cycles.mjs src
  echo "bot-hq build step: frontend build"
  npm run build
)

echo "bot-hq build step: stylesheet check"
# Vite names the entry stylesheet index-<hash>.css. A purged Tailwind
# build still exits zero but its stylesheet is only about 5 KB.
shopt -s nullglob
styles=(frontend/dist/assets/index-*.css)
if (( ${#styles[@]} != 1 )); then
  echo "expected one entry stylesheet in frontend/dist/assets" >&2
  exit 1
fi
bytes=$(wc -c < "${styles[0]}")
if (( bytes < 15000 )); then
  echo "entry stylesheet is only ${bytes} bytes" >&2
  exit 1
fi

echo "bot-hq build step: cargo build"
commit=$(git describe --always --dirty --abbrev=40 --exclude='*')
BOTHQ_BUILD_COMMIT="$commit" cargo build --locked --release --features devtools
[[ -x "$CARGO_TARGET_DIR/release/bot-hq" ]] || {
  echo "cargo did not produce an executable bot-hq" >&2
  exit 1
}
