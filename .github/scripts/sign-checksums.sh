#!/usr/bin/env bash
# Signs a SHA256SUMS file with minisign, writing SHA256SUMS.minisig beside it.
#
# The secret key comes only from the environment, never from a file in the repository:
#   MINISIGN_SECRET_KEY  the whole minisign secret key file (from the protected `release` environment)
#   MINISIGN_PASSWORD    its password (empty or unset for a key made with `minisign -G -W`)
# The key is written to a private temporary file (mode 600) for as long as minisign needs it, removed when
# this script ends (also on failure), and never printed. Tracing (set -x) is refused.
#
# Usage: sign-checksums.sh <SHA256SUMS> [trusted comment]
set -euo pipefail
set +x
case "$-" in *x*) echo "refusing to run with xtrace on" >&2; exit 1 ;; esac

sums=${1:?usage: sign-checksums.sh <SHA256SUMS> [trusted comment]}
comment=${2:-"QFO release checksums"}
[ -f "$sums" ] || { echo "::error title=Signing::$sums not found" >&2; exit 1; }
if [ -z "${MINISIGN_SECRET_KEY:-}" ]; then
  echo "::error title=Signing::MINISIGN_SECRET_KEY is not set. Add it to the protected release environment." >&2
  exit 1
fi
command -v minisign >/dev/null || { echo "::error title=Signing::minisign is not installed" >&2; exit 1; }

umask 077
keydir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/qfo-sign.XXXXXX")
cleanup() { rm -rf "$keydir"; }
trap cleanup EXIT INT TERM
printf '%s\n' "$MINISIGN_SECRET_KEY" > "$keydir/minisign.key"

# minisign reads the password from standard input when it is not a terminal.
password() { printf '%s\n' "${MINISIGN_PASSWORD:-}"; }
if ! minisign -S -s "$keydir/minisign.key" -m "$sums" -x "$sums.minisig" -t "$comment" \
  > "$keydir/out" 2>&1 < <(password); then
  echo "::error title=Signing::minisign could not sign (wrong or missing MINISIGN_PASSWORD, or a damaged key)" >&2
  exit 1
fi
# The public key that belongs to the secret key, to check the signature straight away.
if ! minisign -R -s "$keydir/minisign.key" -p "$keydir/minisign.pub" > "$keydir/out" 2>&1 < <(password); then
  echo "::error title=Signing::could not derive the public key from the secret key" >&2
  exit 1
fi
minisign -V -q -p "$keydir/minisign.pub" -m "$sums" -x "$sums.minisig"
echo "Signed $sums with key $(sed -n 2p "$keydir/minisign.pub" | cut -c1-16)... (public key id prefix)"
