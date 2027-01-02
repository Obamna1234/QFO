# Changelog

All notable changes to QFO are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- Milestone 4, phones over MTP: phones appear in Devices with their free space, or with why they cannot be used
  (locked / not in File transfer, held by another program, no access, iPhone not supported). QFO's own phone
  browser adds music from a phone or picks (and creates) a folder on it. Transfers to and from phones use the same
  ordering methods, one file at a time, with read-back verification and resume. Windows uses Windows Portable
  Devices; macOS and Linux use QFO's own small MTP client over `nusb` (no libmtp, no network sockets). Tested
  against a simulated phone only; see `docs/DEVICES.md`.
- Milestone 3, the interface for plain drives: arrange screen with a virtualised track table (100,000 rows),
  mouse and keyboard reordering, multi-select, undo/redo, auto-sort with a key choice, search, open/save
  queue; empty state with a drop zone; transfer options dialog (order methods, recommended method, playlist,
  verify, conflicts, earlier QFO files, free space and FAT32 checks); transfer progress with pause, cancel and
  disconnect / disk-full cards with resume; placeholder settings with light/dark/system appearance. Inter is
  bundled locally (OFL). Screen-reader roles, live regions and focus rings throughout.
- Drive detection (`qfo-devices`) for Windows, macOS and Linux, with plug/unplug updates every 2 seconds.
  Phones (MTP) are listed too since milestone 4.
- Tauri commands as a thin layer over the core. Dialogs run in the backend and drops arrive through the
  window's drag-drop event; the backend only uses files and folders the user chose (QFO-E107 otherwise).
- Frontend unit tests (vitest).
- Core for plain drives and folders (`qfo-core`): safe recursive scan (links outside the chosen folders refused),
  tag reading with size limits, a queue with stable ids and undo/redo saved as a versioned file, one-click
  auto-sort, safe destination names, numbered-prefix and sequential-timestamp ordering, preflight checks (free
  space, FAT32 4 GB limit, name and path lengths, name clashes), verified one-at-a-time transfers with conflict
  policies, pause/cancel, a resume journal and read-back verification of contents and order. Errors carry
  `QFO-E1xx` codes with a suggested fix.
- `qfo` command line: `scan`, `sort`, `plan`, `transfer`, `verify`.
- Milestone 2 review and pen-test fixes: compressed ID3 frames are never inflated and oversized ID3 tags / Ogg
  comment packets are not read (memory bombs); source files are opened without following swapped-in links or
  blocking on FIFOs, and must be the file that was scanned; queue files can only name regular audio files;
  read-back verification bypasses or empties the OS cache and reports where the bytes came from; exFAT uses a
  2-second time step; one journal per destination with an OS lock; a per-destination manifest of files QFO
  wrote, with an option to replace an earlier set; auto-sort keeps albums together when tags differ between
  tracks; safe terminal output in the command line; and smaller fixes (journal and part-file clean-up, id
  limits, compact queue files, daylight-saving changes on FAT, NTFS-style name clashes).
- Hardening: a limit on how much of a file is read for its tags, more permanent tests with hostile files, and
  checksum checks for the tools the tests download. Long AAC files are added faster.
- End-to-end, hostile-input (fixed-seed) and 100,000-track tests; cargo-fuzz targets.
- Project scaffold: Rust workspace (`qfo-core`, `qfo-devices`, `qfo-log`, `qfo-cli`), Tauri 2 desktop shell and
  Svelte 5 + TypeScript interface.
- Privacy guard tests that fail the build on new permissions, plugins, networking or analytics libraries, clipboard
  read access, or a looser Content Security Policy.
- CI on Windows, macOS and Linux; security workflows (cargo audit, cargo deny, npm audit, gitleaks, Semgrep,
  OSV-Scanner, CodeQL); Dependabot.
