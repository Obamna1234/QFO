# Releasing QFO, and the test pipeline behind it

Nothing is published without the owner's go-ahead (CLAUDE.md). The release workflow only ever makes a
**draft**; the owner publishes it by hand after the release review.

## Workflows

| Workflow | When | What it does | Secrets |
|---|---|---|---|
| `ci.yml` | every push to main, every PR | format, clippy, unit/integration tests (incl. privacy guard, upgrade-data tests), frontend build and tests, on Linux, Windows, macOS | none |
| `e2e.yml` | push to main, PR, by hand | end-to-end UI test of a test build on Linux (Xvfb) and Windows: every step PASS / FAIL / BLOCKED / SKIPPED with a screenshot, then the seeded "difficult user". macOS: launch-and-survive smoke test and the CLI end-to-end test | none |
| `simulate.yml` | weekly, by hand | builds the release app, installers and CLI on all three systems, uses the CLI on a messy library, opens the release app, installs / updates / uninstalls it (Linux .deb, Windows NSIS), runs the UI journey with a new seed. Logs and screenshots kept 14 days | none |
| `health.yml` | daily, by hand | dependencies resolve from the lockfiles, cargo audit, cargo deny, npm audit, the CLI builds and a small transfer is byte-identical. Fails loudly | none |
| `reproducible.yml` | push to main, weekly, by hand | builds the CLI twice in different folders and compares the hashes (optionally the app binary too) | none |
| `release-signing-test.yml` | changes to the release scripts, by hand | signs and verifies a stand-in release with throwaway minisign keys made at run time; tampering, a wrong key and a wrong password must be caught | none |
| `test-build.yml` | by hand only | the installers as a release builds them, kept 7 days as a run artifact for device checks (`docs/DEVICES.md`); unsigned, not a release | none |
| `release.yml` | a pushed `v*` tag (to retry: *Re-run all jobs* on that run) | gate, build installers on three systems, checksums, signature, **draft** release | `MINISIGN_SECRET_KEY`, `MINISIGN_PASSWORD` (only in the `sign` job, environment `release`) |

Reusable logic is in `.github/scripts/*.sh` (shellcheck-clean). The end-to-end driver is `e2e/run.mjs`.

## Making a release (owner)

1. Ask for and approve the version bump (CLAUDE.md); the workflow never bumps versions.
2. Make sure `ci.yml` and `e2e.yml` are green on the exact commit on `main`, and the independent security
   review of the changes since the last release is done.
3. Tag it: `v0.2.0-1` for a beta (a number after the dash: Windows `.msi` allows nothing else), `v0.2.0`
   for stable. Push the tag. (To retry a failed run, use *Re-run all jobs* on the tag's run; the workflow
   cannot be started by hand, so it never builds a ref other than the pushed tag.)
4. The gate refuses unless the tag's commit is on `main`, its `release.yml` is `main`'s own, `ci.yml`
   and `e2e.yml` passed on it, the
   versions in `tauri.conf.json`, `package.json` and `Cargo.toml` equal the tag's, and
   `docs/minisign.pub` exists.
5. Approve the `sign` job's deployment to `release` (required reviewer) once the gate and builds passed.
6. Review the draft: files, `SHA256SUMS`, `SHA256SUMS.minisig`. Publish it by hand only after saying
   "release it".

### One-time setup (mandatory)

The workflow cannot protect the signing key by itself: whoever can push a `v*` tag chooses the
`release.yml` that runs for it, and the `release` environment accepts any `v*` tag. A tag on a commit that
is not on `main`, with a changed `release.yml`, would get the key. Two GitHub settings close this, and
**both are required** before the first release (finding P-M2):

- **Required reviewer on the `release` environment.** Settings > Environments > `release`:
  - Deployment branches and tags: *Selected branches and tags*, `main` and `v*` only.
  - *Required reviewers*: add yourself (the owner). Every signing run then waits for your approval in
    the Actions tab. Before approving, check that the run's commit is the one you tagged and that the
    gate job passed.
- **A tag ruleset, so only the owner can make release tags.** Settings > Rules > Rulesets > *New ruleset* >
  *New tag ruleset*:
  - Name `release tags`, enforcement *Active*, target tags matching `v*`.
  - Rules: *Restrict creations*, *Restrict updates*, *Restrict deletions* (and *Block force pushes*).
  - Bypass list: only *Repository admin* (you). No apps, no other roles, no deploy keys.

With these, a leaked token or another collaborator cannot make a tag that reaches the key, and even a
tag you made cannot sign anything until you approve the run. The gate also checks that the `release.yml`
in the tagged commit is the same as the one on `main` (a harmless second check: a changed workflow could
leave it out, which is why the two settings are the real protection).

- Signing key, made on your own computer (never in CI, never committed):
  `minisign -G -p minisign.pub -s minisign.key`. Put the whole `minisign.key` file into the environment
  secret `MINISIGN_SECRET_KEY` and its password into `MINISIGN_PASSWORD`. Commit only `minisign.pub`, as
  `docs/minisign.pub`. Keep the secret key and password in your password manager / USB stick: GitHub
  never shows a saved secret again.

### Making the signing key on Windows

The secret key and its password never go into a chat, an issue, a commit or a file in the repository.
Only `minisign.pub` is public.

1. Install minisign. Open **PowerShell** and run `winget install jedisct1.minisign`, then close and
   reopen PowerShell. (Or download `minisign-…-win64.zip` from
   https://github.com/jedisct1/minisign/releases.)
2. Make a private folder for the key, for example on a USB stick: `mkdir E:\qfo-key` then `cd E:\qfo-key`.
3. Run `minisign -G -p minisign.pub -s minisign.key`. It asks for a password twice. Use a long one from
   your password manager. Nothing shows while you type.
4. Keep `minisign.key` and the password safe: the password in your password manager, and the key file on
   the USB stick plus a second copy (for example as an attachment in the password manager).
5. On GitHub, go to the repository's **Settings > Environments > release > Add environment secret**:
   - Name `MINISIGN_SECRET_KEY`. For the value, open `minisign.key` in Notepad, select all of it, copy
     it and paste it.
   - Name `MINISIGN_PASSWORD`. For the value, enter the password.
6. Commit `minisign.pub` as `docs/minisign.pub`. You can also paste its contents to Claude, which
   commits it. This file is public and safe to share.

### Checking a download

```sh
minisign -Vm SHA256SUMS -p minisign.pub      # the list is signed by QFO's key
sha256sum -c SHA256SUMS --ignore-missing     # the file you downloaded is on the list
```

## Code signing of the installers

Installers are **not** code-signed (owner decision, December 2026: start with the free baseline of
unsigned installers plus the signed checksum list above). Windows SmartScreen and macOS Gatekeeper warn
until the installers are signed. The options for later:

- Windows: an OV/EV code-signing certificate (roughly USD 200-600 a year, usually on a hardware token or a
  cloud HSM), or Azure Trusted Signing (about USD 10 a month, needs an identity check).
- macOS: an Apple Developer Program membership (USD 99 a year) for a Developer ID certificate and
  notarisation; without it, users must right-click > Open the first time.
- Linux: the signed `SHA256SUMS` covers the `.deb` and `.rpm`.

## Reproducibility

- **qfo CLI: reproducible.** Two builds of the same commit in different folders give the same binary
  (`SOURCE_DATE_EPOCH` = commit time, build folders and the Cargo home remapped with
  `--remap-path-prefix`, LTO with one codegen unit). Checked by `reproducible.yml` on each system.
  The `.tar.gz` around it is written with fixed names, owners and dates where GNU tar is available
  (Linux). On macOS, `tar` is bsdtar, which cannot sort or fix owners: the binary inside is still
  reproducible, but the `.tar.gz` bytes are not (the build log shows a notice). Compare the binary,
  not the archive, there.
- **Frontend (Vite build): deterministic** (two builds give identical files).
- **Desktop app binary: not yet checked by CI.** `reproducible.yml` with *gui* builds it twice and reports
  the result as information only.
- **Installers (.deb, .rpm, .msi, NSIS .exe, .dmg): not reproducible.** The bundlers write the build time
  into the packages (e.g. the `.deb`'s `ar` and `tar` headers), and Windows / macOS installers carry
  timestamps of their own. Their integrity rests on the signed `SHA256SUMS` instead.

## Test hooks

The end-to-end tests drive a **debug** build with the `e2e-hooks` feature (`src-tauri/src/e2e_hooks.rs`):
file dialogs are answered from a file, the app data folder is a test folder, and the test can ask the
window to close as its close button would. The feature is off by default, does not compile without debug
assertions, is never used by `build-release.sh`, `release.yml` or `simulate.yml` (a unit test checks
this), and `build-release.sh` fails if the release binary contains the hook's marker.
