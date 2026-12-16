# QFO (Quick File Organiser)

QFO is a free, open-source desktop app for Windows, macOS and Linux that copies
music to a phone, USB stick or external drive **in exactly the order you choose**.

File explorers copy files in whatever order they like, so phones and players often
show tracks jumbled. QFO lets you add audio files from any drive or device, arrange
them (by hand or with one-click sorting by artist, album, disc and track), and
transfer them so the destination keeps that order.

> **Status: in development.** There is no release yet. Milestone 1 (project
> scaffold, CI and security checks) and the milestone 2 core (ordering and
> verified transfers to folders, USB sticks, external drives and SD cards,
> usable from the `qfo` command line) are in review. Phones and the desktop
> interface come in later milestones.

## Privacy promises

QFO is in development; these are design rules, enforced as each feature lands.

- **No tracking, no analytics, no ads, no accounts.**
- **Works offline and sends no data anywhere.** Automated tests
  (`crates/qfo-core/tests/privacy_guard.rs`) fail the build if:
  - a networking crate (HTTP clients, TLS, WebSocket, QUIC, e.g. `reqwest`,
    `hyper*`, `rustls*`, `*-tls`, `openssl*`, `*tungstenite*`) is in the
    desktop app's dependencies, or `socket2` is a direct dependency;
  - QFO's own Rust code uses network APIs (`std::net`, `tokio::net`,
    `TcpStream`, `TcpListener`, `UdpSocket`, Unix sockets), or turns on
    tokio's `net`/`full` features or tauri's TLS features;
  - an analytics, telemetry or HTTP-client npm package is added;
  - the app gets a permission or plugin outside a short allow-list, a remote
    capability, or a Content Security Policy that connects anywhere but Tauri's
    own IPC or allows `unsafe-*` sources.
- **Reads and writes only the files and devices you select** (planned).
- **Clipboard** (planned): QFO will only write to the clipboard when you press a
  Copy button, and never read from it. No clipboard permission is granted yet.
- **Logs** (planned): kept on your device, in memory, size-limited, and scrubbed
  of personal details before you copy them.

## Building from source

Requirements:

- [Rust](https://rustup.rs) (stable, 1.94 or newer)
- [Node.js](https://nodejs.org) 22 or newer
- Linux only: WebKitGTK and friends, for example on Ubuntu/Debian:

  ```sh
  sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev
  ```

Then:

```sh
npm ci
npm run build          # type-checks (svelte-check) and builds the UI into dist/
cargo test --workspace # unit tests and privacy guard tests
npm run tauri dev      # run the desktop app
npm run tauri build    # build an installer for your platform
```

## Command line

The `qfo` command runs the core without the desktop app (useful for testing):

```sh
qfo scan ~/Music/Album --out queue.json      # find audio files, read tags
qfo sort queue.json                          # artist > album > disc > track
qfo plan queue.json --dest /media/USB/Music --method both
qfo transfer queue.json --dest /media/USB/Music --method both --journal-dir ~/.local/share/qfo
qfo verify --journal-dir ~/.local/share/qfo --dest /media/USB/Music  # read back: hashes and order
```

Methods: `numbered-prefix` (`001 - name.mp3`), `timestamps` (names kept,
modification times one step apart in order) or `both`. Files are always
copied one at a time in order, checked with BLAKE3 after writing (read back
from the drive, not the operating system's cache, where the platform allows),
and a stopped transfer resumes where it left off. `plan --journal-dir` reports
files an earlier QFO transfer left in the folder; `transfer --replace-earlier`
removes those (only once the new files are verified, and only if unchanged).
Add `--json` for machine-readable output.

## Project layout

| Path | What it is |
| --- | --- |
| `crates/qfo-core` | File list, ordering and transfer logic; privacy guard tests |
| `crates/qfo-devices` | Device detection (drives, phones) |
| `crates/qfo-log` | In-memory activity log and privacy scrubber |
| `crates/qfo-cli` | Command-line interface (`qfo`) |
| `fuzz` | cargo-fuzz targets (nightly; not part of the workspace) |
| `src-tauri` | Desktop app shell (Tauri 2; package and binary `qfo-app`, shown as QFO) |
| `ui` | Interface (Svelte 5 + TypeScript + Vite) |

## Security

See [SECURITY.md](SECURITY.md) for how to report a vulnerability privately.

## Licence

[MIT](LICENSE) © QFO contributors
