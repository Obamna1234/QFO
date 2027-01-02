#!/usr/bin/env bash
# Prints the SHA-256 (lower case) that a winget installer manifest publishes for one exact download URL.
# Fails unless the manifest lists that URL once, directly followed by a well-formed SHA-256.
# Usage: winget-sha256.sh <manifest file> <installer URL>
set -euo pipefail

manifest=${1:?usage: winget-sha256.sh <manifest file> <installer URL>}
url=${2:?usage: winget-sha256.sh <manifest file> <installer URL>}

hash=$(URL="$url" awk '
  { sub(/\r$/, ""); sub(/^[ -]+/, "") }
  want { if ($1 == "InstallerSha256:" && NF == 2) print $2; else print "bad"; want = 0 }
  $1 == "InstallerUrl:" && $2 == ENVIRON["URL"] && NF == 2 { want = 1 }
' "$manifest" | tr 'A-F' 'a-f')
if ! printf '%s' "$hash" | grep -Eqx '[0-9a-f]{64}' || [ "$(printf '%s\n' "$hash" | wc -l)" -ne 1 ]; then
  echo "::error title=Checksum::no published SHA-256 for $url" >&2
  exit 1
fi
printf '%s\n' "$hash"
