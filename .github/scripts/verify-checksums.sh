#!/usr/bin/env bash
# Checks a release folder: the minisign signature on SHA256SUMS, then every file's checksum, and that no
# file in the folder is missing from SHA256SUMS.
# Usage: verify-checksums.sh <folder> <minisign public key file>
set -euo pipefail

dir=${1:?usage: verify-checksums.sh <folder> <public key file>}
pub=${2:?usage: verify-checksums.sh <folder> <public key file>}
pub=$(cd "$(dirname "$pub")" && pwd)/$(basename "$pub")
cd "$dir"

minisign -V -p "$pub" -m SHA256SUMS -x SHA256SUMS.minisig

if command -v sha256sum >/dev/null 2>&1; then
  sha256sum -c --strict SHA256SUMS
else
  shasum -a 256 -c SHA256SUMS
fi

unlisted=$(find . -maxdepth 1 -type f ! -name 'SHA256SUMS*' ! -name '*.minisig' ! -name '*.pub' -print |
  sed 's|^\./||' | while IFS= read -r f; do
    awk -v f="$f" 'substr($0, 67) == f { found = 1 } END { exit !found }' SHA256SUMS || printf '%s\n' "$f"
  done)
if [ -n "$unlisted" ]; then
  echo "::error title=Checksums::files not in SHA256SUMS: $unlisted" >&2
  exit 1
fi
echo "Signature and every checksum are good."
