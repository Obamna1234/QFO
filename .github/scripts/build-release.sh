#!/usr/bin/env bash
# Builds QFO for release from the checked-out commit: the app's installers (tauri build) and the qfo
# command-line tool, copied into one folder with plain names. Never turns on the end-to-end test hooks:
# the script checks the built app has none.
#
# Usage: build-release.sh <output folder> [--no-bundle]
#   --no-bundle  build the app binary only (no installers), e.g. for the weekly simulation
#
# Builds are as reproducible as the tools allow: SOURCE_DATE_EPOCH is the commit time, and the build
# folders are remapped out of the binaries (see docs/RELEASING.md).
set -euo pipefail

out=${1:?usage: build-release.sh <output folder> [--no-bundle]}
bundle=1
[ "${2:-}" = "--no-bundle" ] && bundle=0
mkdir -p "$out"
out=$(cd "$out" && pwd)

version=$(node -p 'require("./src-tauri/tauri.conf.json").version')
os=$(uname -s)
case "$os" in
  Linux) bundles="deb,rpm"; exe="" ;;
  Darwin) bundles="app,dmg"; exe="" ;;
  MINGW* | MSYS* | CYGWIN*) bundles="nsis,msi"; exe=".exe" ;;
  *) echo "::error title=Build::unknown system $os"; exit 1 ;;
esac

SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
export SOURCE_DATE_EPOCH
export CARGO_INCREMENTAL=0
src=$PWD
cargo_home=${CARGO_HOME:-$HOME/.cargo}
if command -v cygpath >/dev/null 2>&1; then
  src=$(cygpath -w "$src")
  cargo_home=$(cygpath -w "$cargo_home")
fi
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$src=/qfo --remap-path-prefix=$cargo_home=/cargo"

if [ "$bundle" = 1 ]; then
  npx tauri build --ci --bundles "$bundles"
else
  npx tauri build --ci --no-bundle
fi
cargo build --release --locked -p qfo-cli

app="target/release/qfo-app$exe"
# The test hooks (src-tauri/src/e2e_hooks.rs) must not be in a release build.
if grep -q "QFO_E2E_DIR" "$app"; then
  echo "::error title=Build::the release app contains the end-to-end test hooks"
  exit 1
fi

copy() { # copy <folder> <file name pattern>; the folder is quoted, only the pattern is expanded
  local f
  for f in "$1"/$2; do
    if [ -e "$f" ]; then
      cp "$f" "$out/"
      echo "  $(basename "$f")"
    fi
  done
}
echo "Release files in $out:"
if [ "$bundle" = 1 ]; then
  copy target/release/bundle/deb "*.deb"
  copy target/release/bundle/rpm "*.rpm"
  copy target/release/bundle/nsis "*-setup.exe"
  copy target/release/bundle/msi "*.msi"
  copy target/release/bundle/dmg "*.dmg"
fi
triple=$(rustc -vV | sed -n 's/^host: //p')
cli="qfo-$version-$triple"
mkdir -p "target/dist-cli/$cli"
cp "target/release/qfo$exe" LICENSE README.md "target/dist-cli/$cli/"
if [ -n "$exe" ]; then
  (cd target/dist-cli && rm -f "$out/$cli.zip" && 7z a -tzip -bd "$out/$cli.zip" "$cli" > /dev/null)
  echo "  $cli.zip"
else
  # Fixed owner, order and dates, so the archive itself is reproducible (GNU tar). macOS's bsdtar
  # lacks --sort: the fallback archive holds the same, reproducible binary, but the .tar.gz bytes
  # differ from build to build (docs/RELEASING.md, Reproducibility).
  if ! tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -C target/dist-cli -cf - "$cli" 2> /dev/null | gzip -n > "$out/$cli.tar.gz"; then
    echo "::notice title=Build::no GNU tar: $cli.tar.gz is not byte-identical between builds"
    tar -C target/dist-cli -czf "$out/$cli.tar.gz" "$cli"
  fi
  echo "  $cli.tar.gz"
fi
ls -la "$out"
