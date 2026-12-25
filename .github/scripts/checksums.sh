#!/usr/bin/env bash
# Writes SHA256SUMS for every file in a release folder (sha256sum format, sorted by name).
# Usage: checksums.sh <folder>
# Anyone can check a download with: sha256sum -c SHA256SUMS --ignore-missing
set -euo pipefail

dir=${1:?usage: checksums.sh <folder>}
cd "$dir"

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum -b -- "$1"; else shasum -a 256 -b -- "$1"; fi
}

files=()
while IFS= read -r f; do files+=("$f"); done < <(
  find . -maxdepth 1 -type f ! -name 'SHA256SUMS*' ! -name '*.minisig' ! -name '*.pub' -print \
    | sed 's|^\./||' | LC_ALL=C sort
)
if [ "${#files[@]}" -eq 0 ]; then
  echo "::error title=Checksums::no files in $dir" >&2
  exit 1
fi
: > SHA256SUMS
for f in "${files[@]}"; do
  case "$f" in
    *$'\n'* | *\\*) echo "::error title=Checksums::unsafe file name: $f" >&2; exit 1 ;;
  esac
  # "<hash> *<name>" (binary mode) becomes the usual "<hash>  <name>".
  hash_file "$f" | sed 's/ \*/  /' >> SHA256SUMS
done
echo "SHA256SUMS: ${#files[@]} files"
cat SHA256SUMS
