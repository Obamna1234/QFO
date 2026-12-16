#!/usr/bin/env bash
# Tests the release signing scripts end to end with throwaway keys made here (no real secrets):
# a key with a password and one without, a good release folder, then a tampered file, an unlisted file,
# a wrong key and a wrong password, each of which must be caught.
# Usage: release-signing-test.sh [work folder]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
work=${1:-$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/qfo-signtest.XXXXXX")}
mkdir -p "$work"
work=$(cd "$work" && pwd)
trap 'rm -rf "$work"' EXIT
failed=0
pass() { echo "PASS: $*"; }
fail() { echo "::error title=Release signing test::$*"; failed=1; }
# expect_ok|expect_fail <what> <command...>
expect_ok() { local what=$1; shift; if "$@" > "$work/last.log" 2>&1; then pass "$what"; else fail "$what: $(tail -n 5 "$work/last.log")"; fi; }
expect_fail() { local what=$1; shift; if "$@" > "$work/last.log" 2>&1; then fail "$what (it was not caught)"; else pass "$what"; fi; }

# Throwaway keys: one protected by a password, one made with -W (no password).
pw="throwaway-$RANDOM-$RANDOM"
minisign -G -f -p "$work/pw.pub" -s "$work/pw.key" > /dev/null 2>&1 < <(printf '%s\n%s\n' "$pw" "$pw")
minisign -G -f -W -p "$work/nopw.pub" -s "$work/nopw.key" > /dev/null 2>&1
minisign -G -f -W -p "$work/other.pub" -s "$work/other.key" > /dev/null 2>&1

# A stand-in release: installers and a CLI (made-up bytes), names like the real ones.
make_release() {
  local d=$1
  rm -rf "$d"; mkdir -p "$d"
  head -c 300000 /dev/urandom > "$d/QFO_0.1.0_amd64.deb"
  head -c 200000 /dev/urandom > "$d/QFO_0.1.0_x64-setup.exe"
  head -c 250000 /dev/urandom > "$d/QFO_0.1.0_aarch64.dmg"
  head -c 100000 /dev/urandom > "$d/qfo-0.1.0-x86_64-unknown-linux-gnu.tar.gz"
}

for kind in pw nopw; do
  rel="$work/release-$kind"
  make_release "$rel"
  bash "$here/checksums.sh" "$rel" > /dev/null
  if [ "$kind" = pw ]; then
    MINISIGN_SECRET_KEY=$(cat "$work/pw.key") MINISIGN_PASSWORD=$pw bash "$here/sign-checksums.sh" "$rel/SHA256SUMS" "QFO test v0.1.0"
  else
    MINISIGN_SECRET_KEY=$(cat "$work/nopw.key") MINISIGN_PASSWORD='' bash "$here/sign-checksums.sh" "$rel/SHA256SUMS" "QFO test v0.1.0"
  fi
  expect_ok "$kind key: the signed release verifies" bash "$here/verify-checksums.sh" "$rel" "$work/$kind.pub"
  cp "$work/last.log" "$work/verify.log"
  expect_ok "$kind key: trusted comment kept" grep -qi "trusted comment: QFO test v0.1.0" "$work/verify.log"
  # The secret key never shows up in the output or in the release folder.
  secret_line=$(sed -n 2p "$work/$kind.key")
  if grep -rqF -- "$secret_line" "$rel" "$work/verify.log"; then fail "$kind key: secret key material leaked"; else pass "$kind key: no key material in the release or log"; fi
done

rel="$work/release-nopw"
# 1. A changed download.
cp "$rel/QFO_0.1.0_amd64.deb" "$work/deb.bak"
printf 'x' >> "$rel/QFO_0.1.0_amd64.deb"
expect_fail "a tampered file is caught" bash "$here/verify-checksums.sh" "$rel" "$work/nopw.pub"
cp "$work/deb.bak" "$rel/QFO_0.1.0_amd64.deb"
# 2. A file added after signing.
echo extra > "$rel/evil.exe"
expect_fail "an unlisted file is caught" bash "$here/verify-checksums.sh" "$rel" "$work/nopw.pub"
rm "$rel/evil.exe"
# 3. Changed checksums list (re-made without re-signing).
cp "$rel/SHA256SUMS" "$work/sums.bak"
sed -i.tmp '1s/^./0/' "$rel/SHA256SUMS" && rm -f "$rel/SHA256SUMS.tmp"
expect_fail "an edited SHA256SUMS is caught" bash "$here/verify-checksums.sh" "$rel" "$work/nopw.pub"
cp "$work/sums.bak" "$rel/SHA256SUMS"
# 4. Somebody else's key.
expect_fail "the wrong public key is refused" bash "$here/verify-checksums.sh" "$rel" "$work/other.pub"
# 5. Wrong password, and no key at all: signing must fail, not sign with nothing.
expect_fail "a wrong password is refused" env MINISIGN_SECRET_KEY="$(cat "$work/pw.key")" MINISIGN_PASSWORD=wrong \
  bash "$here/sign-checksums.sh" "$rel/SHA256SUMS"
expect_fail "no key: signing refuses" env MINISIGN_SECRET_KEY='' bash "$here/sign-checksums.sh" "$rel/SHA256SUMS"
# 6. The good release still verifies after all that.
expect_ok "the restored release verifies again" bash "$here/verify-checksums.sh" "$rel" "$work/nopw.pub"
# 7. No temporary key files are left behind.
left=$(find "${RUNNER_TEMP:-${TMPDIR:-/tmp}}" -maxdepth 1 -name 'qfo-sign.*' 2>/dev/null | wc -l)
if [ "$left" -eq 0 ]; then pass "no temporary key files left"; else fail "$left temporary key folders left"; fi

exit $failed
