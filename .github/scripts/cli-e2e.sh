#!/usr/bin/env bash
# End-to-end test of the qfo command-line tool, like a user at a terminal: makes the messy test library,
# scans, auto-sorts, plans and transfers with each order method, verifies the destination, runs a transfer
# again (resume: nothing copied twice), and checks every copy is byte-identical and in order on disk.
# Hostile input must give a clean error, never a crash. Logs go to <work>/logs.
#
# Usage: cli-e2e.sh <qfo binary> <work folder> [extra tracks]
# Environment: QFO_SEED (library seed, default 20261216)
set -euo pipefail

qfo=${1:?usage: cli-e2e.sh <qfo binary> <work folder> [extra tracks]}
work=${2:?usage: cli-e2e.sh <qfo binary> <work folder> [extra tracks]}
extra=${3:-0}
seed=${QFO_SEED:-20261216}
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$work"
work=$(cd "$work" && pwd)
qfo=$(cd "$(dirname "$qfo")" && pwd)/$(basename "$qfo")
logs="$work/logs"
mkdir -p "$logs"
failed=0
pass() { echo "PASS: $*"; }
fail() { echo "::error title=CLI end-to-end::$*"; failed=1; }

# timeout(1) is not on macOS: runs a command, killing it after <seconds> (exit 143 then).
with_timeout() { # with_timeout <seconds> <command...>
  local secs=$1; shift
  "$@" &
  local pid=$! code=0
  (sleep "$secs" && kill "$pid" 2> /dev/null) &
  local watcher=$!
  wait "$pid" || code=$?
  kill "$watcher" 2> /dev/null || true
  wait "$watcher" 2> /dev/null || true
  return "$code"
}

run() { # run <log name> <args...>: runs qfo, logs output, returns its exit code
  local name=$1; shift
  local code=0
  "$qfo" "$@" > "$logs/$name.out" 2> "$logs/$name.err" || code=$?
  echo "qfo $* -> exit $code" >> "$logs/commands.txt"
  return "$code"
}

node "$root/e2e/make-library.mjs" "$work/library" --seed "$seed" --extra "$extra" | tee "$logs/library.txt"

"$qfo" --version > "$logs/version.txt" && pass "qfo --version: $(cat "$logs/version.txt")"
if run scan scan "$work/library" --out "$work/queue.qfo.json"; then
  pass "scan: $(node -p 'require(process.argv[1]).tracks.length' "$work/queue.qfo.json") tracks"
else
  fail "scan failed: $(tail -n 3 "$logs/scan.err")"
fi
if run sort sort "$work/queue.qfo.json" --by auto --out "$work/sorted.qfo.json"; then pass "auto-sort"; else fail "sort failed"; fi

for method in numbered-prefix timestamps both; do
  dest="$work/dest/$method"
  journal="$work/journal/$method"
  mkdir -p "$dest" "$journal"
  if run "plan-$method" plan "$work/sorted.qfo.json" --dest "$dest" --method "$method" --journal-dir "$journal" --json; then
    pass "plan ($method)"
  else
    fail "plan ($method) found problems: $(head -c 400 "$logs/plan-$method.out")"
  fi
  if run "transfer-$method" transfer "$work/sorted.qfo.json" --dest "$dest" --journal-dir "$journal" \
    --method "$method" --playlist "Test playlist" --json; then
    pass "transfer ($method)"
  else
    fail "transfer ($method): $(tail -n 3 "$logs/transfer-$method.err")"
  fi
  if run "verify-$method" verify --journal-dir "$journal" --dest "$dest" --json; then
    pass "verify ($method)"
  else
    fail "verify ($method): $(head -c 400 "$logs/verify-$method.out")"
  fi
  if node "$root/e2e/check-dest.mjs" "$work/sorted.qfo.json" "$dest" "$method" > "$logs/check-$method.txt" 2>&1; then
    pass "on disk ($method): $(cat "$logs/check-$method.txt")"
  else
    fail "on disk ($method): $(cat "$logs/check-$method.txt")"
  fi
done

# Running the same transfer again copies nothing twice and still verifies.
method=both
before=$(find "$work/dest/$method" -type f | wc -l)
if run transfer-again transfer "$work/sorted.qfo.json" --dest "$work/dest/$method" \
  --journal-dir "$work/journal/$method" --method "$method" --playlist "Test playlist" --json; then
  after=$(find "$work/dest/$method" -type f | wc -l)
  if [ "$before" = "$after" ]; then pass "transfer again: nothing copied twice ($after files)"; else fail "transfer again: $before -> $after files"; fi
else
  fail "transfer again failed: $(tail -n 3 "$logs/transfer-again.err")"
fi
node "$root/e2e/check-dest.mjs" "$work/sorted.qfo.json" "$work/dest/$method" "$method" > /dev/null 2>&1 ||
  fail "the destination changed after the second transfer"

# Hostile input: clean errors (exit 1 or 2), never a crash (101) or a hang.
printf '{ not json' > "$work/bad.qfo.json"
# A missing folder is reported, and the scan fails with exit 1 (not 0: nothing was scanned).
code=0
with_timeout 60 "$qfo" scan "$work/does-not-exist" > "$logs/scan-missing.out" 2>&1 || code=$?
if [ "$code" -eq 1 ] && grep -q "Missing" "$logs/scan-missing.out"; then
  pass "scan of a missing folder reports it (exit $code)"
else
  fail "scan of a missing folder: exit $code, $(head -c 200 "$logs/scan-missing.out")"
fi
for args in "sort $work/bad.qfo.json" "plan $work/bad.qfo.json --dest $work" \
  "transfer $work/sorted.qfo.json --dest $work/dest/x --journal-dir $work/j --method sideways" "--nope"; do
  code=0
  # shellcheck disable=SC2086 # word splitting is intended: the test paths have no spaces
  with_timeout 60 "$qfo" $args > /dev/null 2>&1 || code=$?
  case "$code" in
    1 | 2) pass "clean error ($code) for: qfo ${args//$work/<work>}" ;;
    *) fail "qfo ${args//$work/<work>} exited $code (expected a clean error 1 or 2)" ;;
  esac
done

# The sources are untouched.
if node -e '
  const { readFileSync } = require("fs"); const { createHash } = require("crypto"); const { join } = require("path");
  const m = JSON.parse(readFileSync(process.argv[1], "utf8"));
  const bad = m.files.filter((f) => createHash("sha256").update(readFileSync(join(process.argv[2], f.rel))).digest("hex") !== f.sha256);
  if (bad.length) { console.error(bad.map((f) => f.rel).join("\n")); process.exit(1); }' \
  "$work/library-manifest.json" "$work/library"; then
  pass "source library unchanged"
else
  fail "source files changed"
fi

exit $failed
