# Security policy

## Reporting a vulnerability

Please **do not describe security problems in a public issue.** Use GitHub's
private reporting instead: **Security → Report a vulnerability** on this
repository (a private GitHub security advisory).

If private reporting is not available to you, open an issue that only asks for
a private contact (no details of the problem), and we will get in touch.

We aim to reply within a week.

Please include what you found, how to reproduce it, and which version or
commit you tested.

## What QFO does to keep you safe

- **No network access.** QFO has no networking code, no telemetry, no
  analytics and no accounts. The app window's Content Security Policy only
  allows Tauri's internal IPC (`connect-src ipc: http://ipc.localhost`).
- **Least-privilege desktop app.** The window can only use Tauri's core
  defaults and a native "open" dialog. No shell, opener, HTTP or updater plugins.
- **Clipboard.** QFO never reads the clipboard. It writes to it in one place
  only: **Copy to clipboard** in the troubleshooting log's preview, which puts
  exactly the scrubbed text you were shown on the clipboard. The window is
  granted no clipboard permission; the app writes the text itself.

  *Trust note:* the app cannot tell a real button press from a call made by
  code running in its own window. If that window were ever compromised (for
  example through a bug in the web engine), the code could ask for previews
  and copy them, writing the log to the clipboard without a press. To limit
  this, the app copies only the latest preview, each preview at most once,
  only as it was shown (with or without file names, as the switch shows), and
  at most once a second. The copied text is always the scrubbed log: home
  folders, user names, the computer's name, devices, serials and tags are
  hidden even with "Include full file names" on, and nothing is ever sent
  anywhere.
- **Guard tests.** `crates/qfo-core/tests/privacy_guard.rs` reads the repo's own
  configuration and fails the build if a permission outside the allow-list, a
  clipboard read permission, a remote capability, a networking crate or network
  API in QFO's own code, tokio networking or tauri TLS features, an
  analytics/HTTP npm package, an extra plugin, or a looser CSP appears.
- **Automated checks** on every push, pull request and weekly: `cargo audit`,
  `cargo deny` (advisories, licences, banned crates and sources), `npm audit`, gitleaks, Semgrep,
  OSV-Scanner and CodeQL. GitHub Actions are pinned to commit SHAs and run with
  minimum permissions.

## Supported versions

QFO has not been released yet. Once it is, only the latest release receives
security fixes.
