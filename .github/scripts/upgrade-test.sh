#!/usr/bin/env bash
# Install / update / uninstall smoke test (UniFetcher style).
#
#   1. Installs the previous build (if one is given) and opens it with a saved session: a queue of real
#      music files and a destination folder, as a user would have left them.
#   2. Installs the new build over it and checks the saved session files are untouched.
#   3. Opens the new build: still running 25 s later; on Linux (tauri-driver), the queue and the destination
#      are restored and a real transfer from the restored session is byte-identical and in order.
#   4. Uninstalls it: the program is gone, the user's own data is kept.
#
# Linux: .deb (sudo apt-get). Windows: NSIS setup .exe, silent (/S). Without a previous build, step 1 is a
# fresh install of nothing, and the test still checks a session saved before the install survives it.
#
# Usage: upgrade-test.sh <new installer> <qfo CLI> <work folder> [previous installer]
# Linux needs a display (xvfb-run), tauri-driver and WebKitWebDriver for step 3's checks.
set -euo pipefail

new=${1:?usage: upgrade-test.sh <new installer> <qfo CLI> <work folder> [previous installer]}
qfo=${2:?usage: upgrade-test.sh <new installer> <qfo CLI> <work folder> [previous installer]}
work=${3:?usage: upgrade-test.sh <new installer> <qfo CLI> <work folder> [previous installer]}
old=${4:-}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
mkdir -p "$work"
work=$(cd "$work" && pwd)
new=$(cd "$(dirname "$new")" && pwd)/$(basename "$new")
[ -n "$old" ] && old=$(cd "$(dirname "$old")" && pwd)/$(basename "$old")
out="$work/report"
mkdir -p "$out"
failed=0
pass() { echo "PASS: $*"; }
fail() { echo "::error title=Install and update test::$*"; failed=1; }
id=io.github.obamna1234.qfo

case "$(uname -s)" in
  Linux) kind=deb; data="${XDG_DATA_HOME:-$HOME/.local/share}/$id" ;;
  MINGW* | MSYS* | CYGWIN*) kind=nsis; data="$(cygpath -u "$APPDATA")/$id" ;;
  *) echo "::error title=Install and update test::not supported on $(uname -s)"; exit 1 ;;
esac

hash_tree() { (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum); }

install() { # install <installer>
  # shellcheck disable=SC2024 # the log is the runner user's own file
  case "$kind" in
    deb) sudo apt-get install -y --allow-downgrades "$1" > "$out/install-$(basename "$1").log" 2>&1 ;;
    nsis) "$1" /S ;;
  esac
}

app_path() {
  case "$kind" in
    deb) dpkg -L qfo 2> /dev/null | grep -m1 '/bin/qfo-app$' ;;
    nsis) find "$(cygpath -u "$LOCALAPPDATA")/QFO" "/c/Program Files/QFO" -maxdepth 1 -name 'qfo-app.exe' 2> /dev/null | head -n 1 ;;
  esac
}

# --- A saved session, as a user would have left it: real music, a sorted queue and a destination.
node "$root/e2e/make-library.mjs" "$work/library" --seed "${QFO_SEED:-20261216}" > /dev/null
"$qfo" scan "$work/library" --out "$work/scan.qfo.json" > /dev/null
"$qfo" sort "$work/scan.qfo.json" --by auto --out "$work/queue.qfo.json" > /dev/null
dest="$work/To the car"
mkdir -p "$dest" "$data/session"
cp "$work/queue.qfo.json" "$data/session/session-queue.qfo.json"
node -e '
  const [file, dest] = process.argv.slice(1);
  const request = { method: "both", playlist: true, verify: true, conflict: "keep_both", replace_earlier: false };
  require("fs").writeFileSync(file, JSON.stringify({ version: 1, name: "Road trip", dest, request }));' \
  "$data/session/session.json" "$(if [ "$kind" = nsis ]; then cygpath -w "$dest"; else echo "$dest"; fi)"

# --- 1. The previous build.
if [ -n "$old" ] && [ -f "$old" ]; then
  if install "$old"; then
    pass "previous build installed: $(basename "$old")"
    QFO_SMOKE_USE_DATA=1 bash "$here/smoke-launch.sh" "$(app_path)" "$out/previous" 10 > "$out/previous-launch.log" 2>&1 ||
      echo "::warning title=Install and update test::the previous build did not stay open (see previous-launch.log)"
  else
    fail "the previous build would not install"
  fi
else
  echo "No previous build given (no earlier release yet): testing a fresh install with a saved session."
fi
before=$(hash_tree "$data/session")

# --- 2. The new build over it.
if install "$new"; then pass "new build installed over the previous one: $(basename "$new")"; else fail "the new build would not install"; fi
app=$(app_path)
if [ -n "$app" ] && [ -x "$app" ]; then pass "app installed at $app"; else fail "no installed app found"; fi
if [ "$(hash_tree "$data/session")" = "$before" ]; then pass "saved session untouched by the install"; else fail "the install changed the saved session"; fi

# --- 3. Open it: running after 25 s, session restored, a real transfer.
if [ "$kind" = deb ] && command -v tauri-driver > /dev/null && command -v WebKitWebDriver > /dev/null; then
  if node "$root/e2e/upgrade-check.mjs" "$app" "$work/queue.qfo.json" "$dest" "$out"; then
    pass "the updated app restored the session and transferred byte-identical files"
  else
    fail "the updated app failed its checks (see upgrade-report.json)"
  fi
else
  # Without a WebDriver: it opens and stays open, and the session files are still there afterwards.
  if QFO_SMOKE_USE_DATA=1 bash "$here/smoke-launch.sh" "$app" "$out" 25; then pass "the updated app runs for 25 s"; else fail "the updated app stopped"; fi
  if [ -f "$data/session/session-queue.qfo.json" ]; then pass "session still there after running"; else fail "session gone after running"; fi
fi

# --- 4. Uninstall: the program goes, the user's data stays.
# shellcheck disable=SC2024 # the log is the runner user's own file
case "$kind" in
  deb) sudo apt-get remove -y qfo > "$out/uninstall.log" 2>&1 || fail "uninstall failed" ;;
  nsis)
    un=$(find "$(dirname "$app")" -maxdepth 1 -iname 'uninstall*.exe' | head -n 1)
    if [ -n "$un" ]; then "$un" /S; sleep 10; else fail "no uninstaller next to $app"; fi
    ;;
esac
if [ -e "$app" ]; then fail "the app is still installed after uninstalling"; else pass "uninstalled: $app is gone"; fi
if [ -f "$data/session/session-queue.qfo.json" ]; then pass "the user's saved queue is kept after uninstalling"; else fail "uninstalling deleted the user's data"; fi

exit $failed
