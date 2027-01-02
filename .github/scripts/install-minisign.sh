#!/usr/bin/env bash
# Installs one exact minisign release on a Linux CI runner: the author's own static build, checked against
# the SHA-256 below before anything is unpacked. The hash was taken from a file whose signature by minisign's
# author was verified by hand.
#
# 0.12 on purpose: signatures made by minisign 2.x cannot be checked with the 0.11 / 0.12 that Linux
# distributions ship, so people could not verify a download. Changing the version means changing the hash too,
# and repeating the compatibility check (sign with the new version, verify with the distributions' one).
#
# Usage: install-minisign.sh [folder to install into, default /usr/local/bin (with sudo)]
set -euo pipefail

VERSION=0.12
SHA256=9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73
MAX_BYTES=5000000

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) arch=x86_64 ;;
  Linux-aarch64) arch=aarch64 ;;
  *) echo "::error title=minisign::no pinned build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/minisign.XXXXXX")
trap 'rm -rf "$work"' EXIT
curl -sSfL --proto '=https' --proto-redir '=https' --retry 3 --max-filesize "$MAX_BYTES" -o "$work/minisign.tar.gz" \
  "https://github.com/jedisct1/minisign/releases/download/$VERSION/minisign-$VERSION-linux.tar.gz"
if ! printf '%s  %s\n' "$SHA256" "$work/minisign.tar.gz" | sha256sum -c --quiet -; then
  echo "::error title=minisign::the download does not match the pinned SHA-256; nothing was installed" >&2
  exit 1
fi
# Only the one program is unpacked.
tar -xzf "$work/minisign.tar.gz" -C "$work" --warning=no-unknown-keyword "minisign-linux/$arch/minisign"
if [ $# -gt 0 ]; then
  mkdir -p "$1"
  install -m 755 "$work/minisign-linux/$arch/minisign" "$1/minisign"
else
  sudo install -m 755 "$work/minisign-linux/$arch/minisign" /usr/local/bin/minisign
fi
echo "minisign $VERSION installed (SHA-256 checked)"
