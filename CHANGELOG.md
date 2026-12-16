# Changelog

All notable changes to QFO are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- Core for plain drives and folders (`qfo-core`): safe recursive scan (links outside the chosen folders refused),
  tag reading with size limits, a queue with stable ids and undo/redo saved as a versioned file, one-click
  auto-sort, safe destination names, numbered-prefix and sequential-timestamp ordering, preflight checks (free
  space, FAT32 4 GB limit, name and path lengths, name clashes), verified one-at-a-time transfers with conflict
  policies, pause/cancel, a resume journal and read-back verification of contents and order. Errors carry
  `QFO-E1xx` codes with a suggested fix.
- `qfo` command line: `scan`, `sort`, `plan`, `transfer`, `verify`.
- End-to-end, hostile-input (fixed-seed) and 100,000-track tests; cargo-fuzz targets.
- Project scaffold: Rust workspace (`qfo-core`, `qfo-devices`, `qfo-log`, `qfo-cli`), Tauri 2 desktop shell and
  Svelte 5 + TypeScript interface.
- Privacy guard tests that fail the build on new permissions, plugins, networking or analytics libraries, clipboard
  read access, or a looser Content Security Policy.
- CI on Windows, macOS and Linux; security workflows (cargo audit, cargo deny, npm audit, gitleaks, Semgrep,
  OSV-Scanner, CodeQL); Dependabot.
