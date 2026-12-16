#!/usr/bin/env bash
# Installs what the end-to-end UI tests need on a CI runner:
#   Linux:   WebKitWebDriver (webkit2gtk-driver), Xvfb, xclip (to read the clipboard back), ImageMagick
#   Windows: msedgedriver of exactly the installed WebView2 runtime's version (from Microsoft)
#   both:    tauri-driver (pinned version, built from crates.io with its lockfile)
# On Windows it writes QFO_NATIVE_DRIVER=<path> to $GITHUB_ENV.
set -euo pipefail

TAURI_DRIVER_VERSION=2.2.0

case "$(uname -s)" in
  Linux)
    sudo apt-get update -q
    sudo apt-get install -y -q webkit2gtk-driver xvfb xclip imagemagick > /dev/null
    ;;
  MINGW* | MSYS* | CYGWIN*)
    key='HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    version=$(powershell -NoProfile -Command "(Get-ItemProperty -Path '$key').pv" | tr -d '\r')
    if ! printf '%s' "$version" | grep -Eq '^[0-9]+(\.[0-9]+){3}$'; then
      echo "::error title=e2e tools::cannot read the WebView2 runtime version (got '$version')"
      exit 1
    fi
    echo "WebView2 runtime $version"
    dir="${RUNNER_TEMP:-/tmp}/msedgedriver"
    mkdir -p "$dir"
    curl -sSfL --retry 3 -o "$dir/edgedriver.zip" "https://msedgedriver.microsoft.com/$version/edgedriver_win64.zip"
    unzip -q -o "$dir/edgedriver.zip" -d "$dir"
    "$dir/msedgedriver.exe" --version
    echo "QFO_NATIVE_DRIVER=$(cygpath -w "$dir/msedgedriver.exe")" >> "${GITHUB_ENV:-/dev/null}"
    ;;
  *)
    echo "::error title=e2e tools::no WebDriver for the system webview on $(uname -s)"
    exit 1
    ;;
esac

cargo install tauri-driver --locked --version "$TAURI_DRIVER_VERSION"
