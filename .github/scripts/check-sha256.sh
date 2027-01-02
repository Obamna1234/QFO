#!/usr/bin/env bash
# Fails unless a file has exactly the given SHA-256.
# Usage: check-sha256.sh <file> <64 hex digits>
set -euo pipefail

file=${1:?usage: check-sha256.sh <file> <sha256>}
expected=${2:?usage: check-sha256.sh <file> <sha256>}
actual=$(sha256sum < "$file" | cut -d' ' -f1)
if [ "${#expected}" -ne 64 ] || [ "$actual" != "$expected" ]; then
  echo "::error title=Checksum::$(basename "$file") does not match its SHA-256 (expected $expected, got $actual)" >&2
  exit 1
fi
echo "$(basename "$file"): SHA-256 matches"
