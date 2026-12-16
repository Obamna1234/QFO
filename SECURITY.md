# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's
private reporting instead: **Security → Report a vulnerability** on this
repository (a private GitHub security advisory). You'll get a reply within
7 days.

Please include what you found, how to reproduce it, and which version or
commit you tested.

## What QFO does to keep you safe

- **No network access.** QFO has no networking code, no telemetry, no
  analytics and no accounts. The app window's Content Security Policy only
  allows Tauri's internal IPC (`connect-src ipc: http://ipc.localhost`).
- **Least-privilege desktop app.** The window can only use Tauri's core
  defaults and a native "open" dialog. No shell, opener, HTTP or updater plugins.
- **Clipboard.** QFO never reads the clipboard and only writes to it when you
  press a Copy button.
- **Guard tests.** `crates/qfo-core/tests/privacy_guard.rs` reads the repo's own
  configuration and fails the build if a permission outside the allow-list, a
  clipboard read permission, a networking crate, an analytics/HTTP npm package,
  an extra plugin, or a looser CSP appears.
- **Automated checks** on every push, pull request and weekly: `cargo audit`,
  `cargo deny` (advisories and licences), `npm audit`, gitleaks, Semgrep,
  OSV-Scanner and CodeQL. GitHub Actions are pinned to commit SHAs and run with
  minimum permissions.

## Supported versions

QFO has not been released yet. Once it is, only the latest release receives
security fixes.
