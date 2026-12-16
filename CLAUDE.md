# Working rules for this repo (QFO)

These apply to every Claude session that works in this repository.

## Security (non-negotiable)
- **Never** create or change a workflow, script or file that outputs, uploads, prints, encrypts-and-uploads, or "backs up" any
  secret (signing keys, certificates, passwords, API keys, tokens) – not as an artifact, release asset, log line, issue,
  comment or commit, not even password-protected or "temporary". This repo is public: Actions artifacts and logs can be
  downloaded by anyone signed in to GitHub.
- If the owner asks for a key or password back: say GitHub never shows saved secrets again, and that the only copies are the
  ones the owner keeps privately (password manager / USB). Do not extract them.
- Never commit keys or certificates (`*.p12`, `*.pfx`, `*.pem`, `*.key`, `*.b64` key files), passwords or API keys.
- Signing and other release secrets live in the protected GitHub environment `release` (deployment branches: `main`;
  tags: `v*`) and are only given to builds of `main` and release tags – never to other branches or pull requests.
  Any job that needs them declares `environment: release`. Never pass them with `secrets: inherit` to branch or PR builds.
- Never trigger on `pull_request_target`, and never run code from a pull request with secrets available.
- Pin every third-party GitHub Action to a full commit SHA with a version comment. Give each workflow and job the minimum
  permissions. Pass workflow inputs and event data through `env:`, never `${{ }}` directly inside `run:` scripts.
- Every release gets an independent security review of what changed since the last release.

## Privacy (non-negotiable)
- QFO sends no data anywhere: no networking crates or npm HTTP/analytics libraries, no telemetry, no accounts.
- The clipboard is written only when the user presses a Copy button, and never read.
- `crates/qfo-core/tests/privacy_guard.rs` enforces these rules. Do not loosen an allow-list (Tauri permissions,
  plugins, CSP, crates, npm packages) without the owner's explicit approval.

## Releases
- Tests and builds run on every push. Nothing is published without the owner's go-ahead.
- **Ask the owner before any release.** Publish only after every test has passed on that exact commit **and** the owner
  says "release it". Beta first.
- Ask the owner before any version bump.
- Delete temporary branches once they are merged into `main`.

## Checks to run before committing
```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm ci && npm run build
```
