#!/usr/bin/env bash
# Launch-and-survive smoke test (UniFetcher style): starts the app, checks it is still running after
# <seconds> (default 25) and takes a screenshot, then closes it. Works for release builds (no test hooks),
# so it also covers macOS, where WKWebView has no WebDriver.
# On Linux run it under a display (xvfb-run). The app uses a throwaway data folder where the system allows it
# (Linux), unless QFO_SMOKE_USE_DATA=1 (the install / update test opens the user's saved session).
#
# Usage: smoke-launch.sh <app binary> <output folder> [seconds]
set -euo pipefail

app=${1:?usage: smoke-launch.sh <app binary> <output folder> [seconds]}
out=${2:?usage: smoke-launch.sh <app binary> <output folder> [seconds]}
secs=${3:-25}
mkdir -p "$out"
out=$(cd "$out" && pwd)
home=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/qfo-smoke.XXXXXX")
trap 'rm -rf "$home"' EXIT

screenshot() {
  case "$(uname -s)" in
    Linux) import -window root "$out/$1.png" 2> /dev/null || true ;;
    Darwin) screencapture -x "$out/$1.png" 2> /dev/null || true ;;
    MINGW* | MSYS* | CYGWIN*)
      powershell -NoProfile -Command "Add-Type -AssemblyName System.Windows.Forms,System.Drawing;
        \$b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds;
        \$i = New-Object System.Drawing.Bitmap \$b.Width, \$b.Height;
        [System.Drawing.Graphics]::FromImage(\$i).CopyFromScreen(\$b.Location, [System.Drawing.Point]::Empty, \$b.Size);
        \$i.Save('$(cygpath -w "$out/$1.png")')" 2> /dev/null || true ;;
  esac
}

# Linux reads XDG_DATA_HOME, so the smoke test never touches a real session there.
if [ "${QFO_SMOKE_USE_DATA:-}" != 1 ]; then
  export XDG_DATA_HOME="$home/data"
fi
"$app" > "$out/app-output.log" 2>&1 &
pid=$!
echo "Started $(basename "$app") (pid $pid); waiting ${secs} s"
sleep "$secs"
screenshot "smoke-after-${secs}s"
if kill -0 "$pid" 2> /dev/null; then
  echo "PASS: still running after ${secs} s"
  kill "$pid" 2> /dev/null || true
  wait "$pid" 2> /dev/null || true
  exit 0
fi
code=0
wait "$pid" || code=$?
echo "::error title=Smoke test::$(basename "$app") stopped within ${secs} s (exit code $code)"
tail -n 40 "$out/app-output.log" || true
exit 1
