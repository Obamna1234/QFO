# Changelog

All notable changes to QFO are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- Project scaffold: Rust workspace (`qfo-core`, `qfo-devices`, `qfo-log`, `qfo-cli`), Tauri 2 desktop shell and
  Svelte 5 + TypeScript interface.
- Privacy guard tests that fail the build on new permissions, plugins, networking or analytics libraries, clipboard
  read access, or a looser Content Security Policy.
- CI on Windows, macOS and Linux; security workflows (cargo audit, cargo deny, npm audit, gitleaks, Semgrep,
  OSV-Scanner, CodeQL); Dependabot.
