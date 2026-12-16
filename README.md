# QFO (Quick File Organiser)

QFO is a free, open-source desktop app for Windows, macOS and Linux that copies
music to a phone, USB stick or external drive **in exactly the order you choose**.

File explorers copy files in whatever order they like, so phones and players often
show tracks jumbled. QFO lets you add audio files from any drive or device, arrange
them (by hand or with one-click sorting by artist, album, disc and track), and
transfer them so the destination keeps that order.

> **Status: in development.** There is no release yet. Milestone 1 (project
> scaffold, CI and security checks) is in progress.

## Privacy promises

- **No tracking, no analytics, no ads, no accounts.**
- **Works offline and sends no data anywhere.** The app contains no networking
  code; automated tests fail the build if a networking or analytics library, a
  network-capable permission, or a loosened Content Security Policy is added.
- **Reads and writes only the files and devices you select.**
- **Clipboard:** QFO only writes to the clipboard when you press a Copy button,
  and never reads from it.
- **Logs stay on your device**, are held in memory, are size-limited, and are
  scrubbed of personal details before you copy them.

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

## Project layout

| Path | What it is |
| --- | --- |
| `crates/qfo-core` | File list, ordering and transfer logic; privacy guard tests |
| `crates/qfo-devices` | Device detection (drives, phones) |
| `crates/qfo-log` | In-memory activity log and privacy scrubber |
| `crates/qfo-cli` | Command-line interface (`qfo`) |
| `src-tauri` | Desktop app shell (Tauri 2) |
| `ui` | Interface (Svelte 5 + TypeScript + Vite) |

## Security

See [SECURITY.md](SECURITY.md) for how to report a vulnerability privately.

## Licence

[MIT](LICENSE) © QFO contributors
