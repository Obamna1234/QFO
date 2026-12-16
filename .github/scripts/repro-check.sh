#!/usr/bin/env bash
# Reproducible-build check: builds the qfo command-line tool twice from the same commit, in two different
# folders, with SOURCE_DATE_EPOCH set to the commit time and the build folders remapped out of the binary,
# then compares the SHA-256 of the two binaries. They must be identical.
#
# With --gui it also builds the desktop app binary twice (no installers) and reports whether those match;
# that result is information only (see docs/RELEASING.md), it does not fail the check.
#
# Usage: repro-check.sh <work folder> [--gui]
set -euo pipefail

work=${1:?usage: repro-check.sh <work folder> [--gui]}
gui=${2:-}
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$work"
work=$(cd "$work" && pwd)
commit=$(git -C "$root" rev-parse HEAD)
SOURCE_DATE_EPOCH=$(git -C "$root" log -1 --format=%ct "$commit")
export SOURCE_DATE_EPOCH CARGO_INCREMENTAL=0
cargo_home=${CARGO_HOME:-$HOME/.cargo}
exe=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) exe=".exe" ;; esac

sha() { if command -v sha256sum > /dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

build() { # build <name>: a clean copy of the commit, built in its own folder
  local dir="$work/$1"
  rm -rf "$dir"
  mkdir -p "$dir"
  git -C "$root" archive --format=tar "$commit" | tar -x -C "$dir"
  local src=$dir ch=$cargo_home
  if command -v cygpath > /dev/null; then src=$(cygpath -w "$dir"); ch=$(cygpath -w "$cargo_home"); fi
  (
    cd "$dir"
    export RUSTFLAGS="--remap-path-prefix=$src=/qfo --remap-path-prefix=$ch=/cargo"
    cargo build --release --locked -p qfo-cli > "$work/$1-cli.log" 2>&1
    if [ "$gui" = "--gui" ]; then
      npm ci --ignore-scripts > "$work/$1-npm.log" 2>&1
      npx tauri build --ci --no-bundle > "$work/$1-gui.log" 2>&1
    fi
  )
}

echo "Commit $commit, SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH"
build a
build b
a=$(sha "$work/a/target/release/qfo$exe")
b=$(sha "$work/b/target/release/qfo$exe")
echo "qfo CLI, build A: $a"
echo "qfo CLI, build B: $b"
{
  echo "### Reproducible build ($(uname -s))"
  echo
  echo "| Binary | Build A | Build B | Same |"
  echo "|---|---|---|---|"
  echo "| qfo (CLI) | \`${a:0:16}…\` | \`${b:0:16}…\` | $([ "$a" = "$b" ] && echo yes || echo NO) |"
} > "$work/summary.md"
status=0
if [ "$a" != "$b" ]; then
  echo "::error title=Reproducible build::the qfo CLI differs between two builds of the same commit"
  status=1
fi
if [ "$gui" = "--gui" ]; then
  ga=$(sha "$work/a/target/release/qfo-app$exe")
  gb=$(sha "$work/b/target/release/qfo-app$exe")
  echo "| qfo-app (GUI, information only) | \`${ga:0:16}…\` | \`${gb:0:16}…\` | $([ "$ga" = "$gb" ] && echo yes || echo no) |" >> "$work/summary.md"
  [ "$ga" = "$gb" ] || echo "::notice title=Reproducible build::the desktop app binary differs between builds (see docs/RELEASING.md)"
fi
cat "$work/summary.md"
exit $status
