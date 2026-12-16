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
    # Git Bash on windows-latest has no unzip, and its tar is GNU tar (no zip
    # support), so let PowerShell's Expand-Archive unpack it. Paths go through
    # the environment, never into the PowerShell command text.
    # shellcheck disable=SC2016 # PowerShell expands these, not bash
    QFO_ZIP="$(cygpath -w "$dir/edgedriver.zip")" QFO_DIR="$(cygpath -w "$dir")" powershell -NoProfile -NonInteractive -Command \
      '$ErrorActionPreference = "Stop"; Expand-Archive -LiteralPath $env:QFO_ZIP -DestinationPath $env:QFO_DIR -Force'
    if [ ! -f "$dir/msedgedriver.exe" ]; then
      echo "::error title=e2e tools::msedgedriver.exe missing after unpacking the download"
      exit 1
    fi
    # Microsoft publishes no checksums for these downloads, so check the
    # driver's Authenticode signature instead: it must be valid and Microsoft's
    # before it runs. (The job holds no secrets; this guards the test result.)
    exe=$(cygpath -w "$dir/msedgedriver.exe")
    # shellcheck disable=SC2016 # PowerShell expands these, not bash
    signer=$(QFO_EXE="$exe" powershell -NoProfile -Command \
      '$s = Get-AuthenticodeSignature -LiteralPath $env:QFO_EXE; "$($s.Status)|$($s.SignerCertificate.Subject)"' | tr -d '\r')
    case "$signer" in
      "Valid|CN=Microsoft Corporation,"*) echo "msedgedriver signature: valid, Microsoft Corporation" ;;
      *)
        echo "::error title=e2e tools::msedgedriver.exe is not validly signed by Microsoft (got '$signer')"
        exit 1
        ;;
    esac
    "$dir/msedgedriver.exe" --version
    echo "QFO_NATIVE_DRIVER=$exe" >> "${GITHUB_ENV:-/dev/null}"
    ;;
  *)
    echo "::error title=e2e tools::no WebDriver for the system webview on $(uname -s)"
    exit 1
    ;;
esac

cargo install tauri-driver --locked --version "$TAURI_DRIVER_VERSION"
