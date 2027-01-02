# Testing report: QFO 0.1.0, pre-release (16 December 2026)

This report records how QFO was tested and hardened before its first release. Its sections follow
"Testing and hardening" 1–7 in the project brief. The security side (threat model, every attack, every
finding with its fix and commit) is in [`docs/SECURITY-REVIEW.md`](docs/SECURITY-REVIEW.md).

Everything here was run on the branch `m6-pipeline`. Linux was tested directly. Windows and macOS were
tested through GitHub Actions only. No real phone has been connected yet.

## Test counts

Counted on 16 December 2026 at commit `063b29c`.

| Suite | Count | How to run |
|---|---|---|
| Rust tests, whole workspace | **372** (371 run, 1 ignored by default: the release-mode transfer-rate test) — all pass | `cargo test --workspace --locked` |
| &nbsp;&nbsp;`qfo-core` | 185 (69 unit; `e2e.rs` 46, `privacy_guard.rs` 32, `hostile.rs` 24, `repo_hygiene.rs` 5, `upgrade_data.rs` 4, `perf.rs` 4, `reorder_cases.rs` 1) | `cargo test -p qfo-core` |
| &nbsp;&nbsp;`qfo-devices` | 75 (52 unit incl. the fake-USB MTP tests; `phone_e2e.rs` 17, `hostile_phone.rs` 6) | `cargo test -p qfo-devices` |
| &nbsp;&nbsp;`qfo-log` | 54 (29 unit; `redaction.rs` 12, `caps.rs` 6, `free_text_guard.rs` 2, `planted_secrets.rs` 2, `seeded_leaks.rs` 2, `panic_hook.rs` 1) | `cargo test -p qfo-log` |
| &nbsp;&nbsp;desktop app (`qfo-app`) | 46 (`src-tauri/src/app_tests.rs`: commands, grants, phones, sessions, transfers) | `cargo test -p qfo-app` |
| &nbsp;&nbsp;`qfo` CLI | 11 (5 unit; `cli.rs` 6) and 1 doc-test | `cargo test -p qfo` |
| Frontend unit tests (vitest) | **134** in 7 files — all pass | `npm test` |
| End-to-end UI journey | **22 steps**, each PASS / FAIL / BLOCKED / SKIPPED with a screenshot; 22/22 strict locally on Linux | `node e2e/run.mjs` (see section 5) |
| Fuzz targets | **5**: `queue_json`, `sanitize_name`, `m3u_write`, `read_tags`, `mtp_dataset` | `cd fuzz && cargo +nightly fuzz run <target>` |

The release-mode performance test:
`cargo test --release -p qfo-core --test perf -- --ignored --nocapture`.

## Workflows and CI matrix

| Workflow | Runs on | When | What |
|---|---|---|---|
| `ci.yml` | ubuntu-22.04, windows-latest, macos-latest | every push and PR | `cargo fmt --check`, `clippy -D warnings`, all Rust tests (incl. privacy guard, upgrade data), `svelte-check` + build, vitest |
| `e2e.yml` | Linux (Xvfb) and Windows: UI journey + difficult user, strict (`QFO_E2E_STRICT=1`); macOS: launch smoke test + CLI e2e | push to main, PR, by hand | the real test build driven through `tauri-driver` |
| `security.yml` | ubuntu | push, PR, weekly | cargo audit, cargo deny, npm audit, gitleaks, Semgrep, OSV-Scanner |
| `codeql.yml` | ubuntu | push, PR, weekly | CodeQL for JS/TS, Rust and Actions |
| `health.yml` | ubuntu | daily | lockfiles resolve, audits, CLI builds, a tiny transfer is byte-identical; fails loudly |
| `simulate.yml` | Linux, Windows, macOS | weekly | release build, CLI on a messy library, release app stays open 25 s, install / update / uninstall (.deb, NSIS), UI journey with a new seed |
| `reproducible.yml` | all three | push to main, weekly | builds the CLI twice and compares hashes |
| `release-signing-test.yml` | ubuntu | release script changes | sign and verify with throwaway minisign keys; tampering, wrong key and wrong password must fail |
| `release.yml` | all three | pushed `v*` tag only | gate, build, checksums, signature, **draft** release |

All third-party actions are pinned to commit SHAs. Workflows have minimum permissions. Inputs go
through `env:`. Details: [`docs/RELEASING.md`](docs/RELEASING.md).

The local checks before every commit (from `CLAUDE.md`):

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm ci && npm run build
```

---

## 1. Security review and penetration testing

**Done.** Three penetration tests (milestones 2, 4, 5), a code review every milestone, a milestone 2
retest, and two whole-app break-it cycles with pipeline reviews. Full results, method and threat model:
[`docs/SECURITY-REVIEW.md`](docs/SECURITY-REVIEW.md).

| Brief item | What was done | Where it is tested now | Result |
|---|---|---|---|
| Threat model | Reads, writes, executes, connects to; five attacker types | `docs/SECURITY-REVIEW.md` | Written |
| Path traversal and symlinks | `../`, `..\`, `C:\x`, absolute paths in names and playlists; links outside chosen folders; files swapped for links after scanning; planted links in the destination | `hostile.rs` (`path_traversal_names_stay_inside_the_folder`, `links_outside_the_roots_are_refused`, `source_swapped_for_a_link_is_not_followed`, `planted_temp_links_are_not_followed`, `playlists_never_contain_paths`) | All stay inside the chosen folder; links refused |
| Malicious file names | 20,000 seeded garbage names; very long names; `CON`, `NUL`; RLO and homoglyphs; control characters; shell metacharacters | `hostile.rs` `sanitizer_survives_20000_garbage_names`, `hostile_file_names_end_to_end`; vitest `display.test.mjs` | No crash, no separator in any result; bidi controls stripped in all UI text |
| Malicious metadata | Oversized fields, bad encodings, markup, emoji floods, 256 MB ID3 tags, 1 GB Ogg comments | `hostile.rs` `oversized_tags_are_not_read`, `emoji_tags_are_capped_in_bytes`, `random_bytes_into_the_tag_reader` | Capped; no large allocations |
| Hostile audio files | Truncated, zero-byte, corrupt headers, ID3 zlib bomb | `hostile.rs` `malformed_audio_never_panics_or_balloons`, `id3_compressed_frame_bomb_is_not_inflated` | Bomb peak memory 1,092 MB (3.2 GB with 3 frames) → 3.6 MB |
| Files that are not what their name says (January 2027) | Programs, scripts, archives, pages and pictures named as audio; archives with parent paths; files that only hold an address; endless and huge sources; oversized covers | `hostile_files.rs`, `hostile_phone.rs` `other_files_named_as_audio_on_a_phone_are_refused` | Refused or bounded; nothing is unpacked, opened or run |
| Tools CI downloads (January 2027) | Edge driver against its published SHA-256 and its signature; minisign pinned by version and SHA-256; Dependabot cooldowns | `supply_chain.rs` | Kept by tests |
| Debugger and Copy button | Seeded leak harness; redaction tables; hostile entries; clipboard monitored in the e2e journey | `seeded_leaks.rs`, `planted_secrets.rs`, `redaction.rs`, `caps.rs`, `free_text_guard.rs`; e2e step "Preview the log and copy it" | 6,000 sessions / 12,000 exports: 27.0% leaked → 0.0%; seeds 1, 42, 0xdeadbeef, 987654321, 31337, 0xdeadbeef01 clean. Clipboard never read, written only on Copy, equals the preview |
| Command injection, deserialisation, external programs | No external programs are run. Queue, journal, manifest and session files are size-limited, versioned and validated; tampered files tested | `hostile.rs` `tampered_queue_cannot_send_private_files`, `damaged_queue_files_never_panic`, `damaged_journals_never_panic`, `planted_manifest_entries_delete_nothing` | Refused safely |
| No network calls | strace through full automated sessions; static guard | `privacy_guard.rs` (networking crates and APIs, raw sockets, npm analytics/HTTP, CSP) | No network sockets except the WebDriver loopback used by the tests; no `execve` except WebKit's own processes |
| Permissions | Runs as a normal user; window allow-list `core:default` + `dialog:allow-open`; backend uses only user-granted paths (QFO-E107 otherwise); network drives refused (QFO-E118); phone access needs a native confirmation | `privacy_guard.rs`, `app_tests.rs` | Holds. `dialog:allow-open` is unused but kept until the owner approves removing it |
| Dependency audit | cargo audit, cargo deny, npm audit, OSV-Scanner; lockfiles; Dependabot | `security.yml`, `health.yml` | One OSV ignore: RUSTSEC-2024-0436 (`paste`, unmaintained, compile-time only) until 2027-06-30 |
| Static analysis, secrets | CodeQL (only `e2e/` excluded, with reason), Semgrep, gitleaks (3 test-data fingerprints) | `codeql.yml`, `security.yml`, `repo_hygiene.rs` | All findings fixed or documented |
| Reproducible builds, checksums, signatures | CLI binary built twice and compared; `SHA256SUMS` signed with minisign; signing tested with throwaway keys | `reproducible.yml`, `release-signing-test.yml` | CLI reproducible; frontend build deterministic; app binary not yet checked; installers not reproducible (bundlers stamp times); installers not code-signed |

**Re-run:** `cargo test --workspace --locked`; `QFO_SEED=<n> cargo test -p qfo-log --test seeded_leaks`
for other seeds (an unreadable seed fails the run).

**Open:** real Windows/macOS network monitoring was not done by hand (CI only). Code signing of
installers is a cost decision for the owner (`docs/RELEASING.md`).

## 2. Fuzzing and exploit testing

**Done.** Five cargo-fuzz targets (nightly, outside the workspace, in `fuzz/`):

| Target | What it feeds | Runs | Result |
|---|---|---|---|
| `queue_json` | queue file parser and validation | millions | No crash |
| `sanitize_name` | destination name sanitiser | millions | No crash |
| `m3u_write` | playlist writer | millions | No crash |
| `read_tags` | tag reader (all formats) | millions | No crash |
| `mtp_dataset` | MTP object-info and container parsing from a phone | 7.31 million | No crash |

`fuzz/artifacts/` is empty: no crash inputs were found. Seeded hostile tests complement the fuzzers
(`hostile.rs`, `hostile_phone.rs`, the fake USB transport in `crates/qfo-devices/src/phone/usb_tests.rs`
for missing zero-length packets, bad header lengths, timeouts and cancels).

Every crash, hang or memory blow-up found by the pen tests (ID3 bomb, Ogg packet, FIFO hangs, hostile
phone tag seeking, endless phone trees, scrubber DoS) has a regression test; see the security review.

**Re-run:** `cd fuzz && cargo +nightly fuzz run read_tags -- -max_total_time=600` (any target).

**Open:** fuzzing is not run in CI; it was run by hand during the milestones. Settings and session
files are covered by the hostile and upgrade tests, not by a fuzz target of their own.

## 3. Functional and "difficult user" testing

**Done** in the milestone 3 QA pass (with seeded "chaos" runs, seeds 7 and 42, 400 actions each), and
again in break-it cycles 1 and 2 against the whole app. The e2e journey ends with a seeded difficult
user: 400 random actions (`QFO_SEED`, `QFO_ACTIONS`), then checks nothing was lost and the app
restarts with everything in place.

| Brief item | What was tested | Result | Test now |
|---|---|---|---|
| Unplug mid-transfer | Real unplug/replug of a USB drive; disconnect before a file; phone unplugged (MockPhone) | Resume failed (Q1) → fixed; resume cleans its part file | `e2e.rs` `resume_after_unplug_and_replug`, `disconnect_before_a_file_starts`; `phone_e2e.rs` |
| Fill the destination | Disk full mid-transfer; not enough space up front | Stops cleanly; no partial files | `e2e.rs` `disk_full_mid_transfer_leaves_no_partial_files`, `not_enough_space_is_caught_before_writing` |
| Eject, rename, move while in use | Source moved, changed during copy, replaced by a link or FIFO; destination folder deleted | Resume loop (C1-M2) and E107 dead end (C2-L2) → fixed: Skip and Remove offered | `e2e.rs` `source_changed_during_copy`, `missing_source_stops_cleanly`, `a_removed_destination_folder_is_not_a_disconnect`; `app_tests.rs` |
| Two external devices, same device | Phone ↔ computer, phone → phone (refused, RH1), destination inside the source | Works; same-phone refused | `phone_e2e.rs`; `e2e.rs` `same_device_and_destination_inside_source` |
| 100,000+ files, duplicates, identical names | 100k-file app stress; identical names from different folders | Add 2.6 s, sort 0.6 s, transfer 127 s; all 100,020 files verified independently. Transfer rate went from 24 to 1,638 files/s (Q2) | `perf.rs`; `e2e.rs` `identical_names_from_different_folders` |
| Nested folders, links, network paths, read-only | Deep folders (capped), links outside roots refused, UNC/network refused | As designed | `hostile.rs` `deep_folders_are_capped`, `network_and_device_paths_are_refused_on_windows`; `app_tests.rs` |
| Repeated clicks, two transfers, cancel, close mid-transfer | Triple-click dialogs (Q10), two instances (C1-M1), two CLI runs (C2-L5), cancel while paused (C1-L7), close mid-transfer (Q4), click during restore (C2-M1) | All fixed | `app_tests.rs`, `e2e.rs` `one_transfer_per_destination_folder_whatever_the_journal_folder`, `cancel_pause_and_single_transfer`; e2e steps |
| Crash or power loss mid-transfer | Simulated crash points in the journal, stop between rename and journal save | Resume is correct | `e2e.rs` `journal_log_replay_and_crash_points`, `stop_between_rename_and_journal_save` |
| Reorder, undo, redo fast | Fast Alt+Arrow (R9), undo/redo in the journey and difficult user | Fixed | `state.test.ts`, `reorder_cases.rs` (shared JS/Rust cases) |
| Odd file systems and limits | FAT32 4 GB limit, name and path lengths, NTFS/FAT case clashes, FAT/exFAT 2-second times, DST on FAT; `fusefat` for a FAT mount | Checked in plan; emoji name refused by fusefat now explained (C1-L10) | `e2e.rs` `fat32_limits_are_checked`, `fat32_rejects_files_of_4_gib`, `names_that_clash_on_ntfs_get_distinct_names`, `timestamps_survive_fat_and_exfat_rounding` |
| Bad metadata, mixed albums, multi-disc, compilations, partial albums | Messy library in e2e; sort unit tests | Albums stay together (R-M6 fixed) | `sort.rs` tests; e2e "Auto-sort" |
| Non-English names and tags | Japanese, Arabic, accents and emoji in the e2e library; Chinese characters, Arabic and Japanese in Rust tests (sort, naming, hostile, e2e, scrubber) | Work end to end | e2e library (`e2e/lib/library.mjs`); `sort.rs` `non_english_text`; `e2e.rs`, `hostile.rs` |
| Low memory, slow or failing disks | Webview out of memory with 10k tracks (C1-M3, fixed); slow and silent phones simulated; corrupted read-back | Webview reloads and re-syncs; slow phones time out | `e2e.rs` `corrupted_read_back_is_caught`; `usb_tests.rs`; e2e "window's content stops" step (Linux) |

**Re-run:** `cargo test --workspace`; the e2e journey with a new seed:
`QFO_SEED=<n> QFO_ACTIONS=400 node e2e/run.mjs` (needs a debug build with `--features e2e-hooks`,
`tauri-driver` and the webview's driver; see `e2e.yml`).

**Open:** real FAT32, exFAT, NTFS and APFS kernel mounts were not tested (FAT only via `fusefat`). A
slow USB 2.0 stick, files locked by another program, sleep or shutdown of a real computer during a
transfer, and changing settings during a transfer are not recorded as tested.

## 4. Core-promise verification

**After every transfer QFO reads the destination back** and checks:

- **Contents:** BLAKE3 of every file against the source, read from the drive rather than the OS cache
  where the platform allows (Linux `posix_fadvise(DONTNEED)`, macOS `F_NOCACHE`, Windows unbuffered).
  The report says where the bytes came from.
- **Order:** the order a player would see, by name and by modification time, for the **whole
  destination folder** (not just the files QFO wrote). If other audio files are mixed in, QFO says so
  instead of reporting an unqualified success (C1-M4).
- An unfinished transfer is never reported as verified (`qfo verify` exits non-zero).

Evidence:

| Check | Test | Result |
|---|---|---|
| Each method (numbered names, ordered dates, both): order and checksums on disk | `e2e.rs` `transfer_numbered_prefix`, `…_sequential_timestamps`, `…_both`; e2e journey steps 7–9 check files on disk independently of QFO | Pass |
| Sources never modified | `e2e.rs` `sources_are_never_modified` | Pass |
| Corrupted read-back and tampering detected | `e2e.rs` `corrupted_read_back_is_caught`, `verify_detects_tampering_and_order_problems` | Pass |
| A second set in the same folder is not reported as in order | `e2e.rs` `a_second_set_in_the_same_folder_is_not_reported_as_in_order`; e2e step 10 | Pass |
| FAT/exFAT 2-second rounding keeps strict order | `e2e.rs` `timestamps_survive_fat_and_exfat_rounding` | Pass |
| Phone transfers verified by reading back over MTP | `phone_e2e.rs` (MockPhone) | Pass (simulated only) |
| 100,020 files independently verified after the stress transfer | app stress run | All match |
| Byte-identical CLI transfer on all three systems | `cli-e2e.sh` (macOS in `e2e.yml`), `health.yml` | Pass in CI |
| Auto-sort: partial albums, multi-disc, missing track numbers, compilations, inconsistent tags | `sort.rs` unit tests; e2e "Auto-sort" with the messy library | Pass |

**Limit:** read-back cannot get past a drive's own internal cache.

### Player behaviour

QFO writes files one at a time in queue order, so directory-entry order also follows the queue. Which
signal each player uses is not known for certain without the device.

| Player | What it likely sorts by | Verified | Pending |
|---|---|---|---|
| Samsung Music, Folders view | file name, track tag or date | On disk: names and dates are in order (all methods) | Real Galaxy: [`docs/DEVICES.md`](docs/DEVICES.md) checklist step 7 |
| Samsung Music, Tracks by "Date added" | time the media index saw the file (seconds) | QFO waits ≥ 1 s between files on a phone (MockPhone tests) | Real Galaxy checklist step 7 |
| Samsung My Files / Files by Google | name, or date modified | Names in order; dates read back and checked, notice if the phone drops them (QFO-E122) | Real Galaxy checklist step 7 |
| Samsung Music playlists | `.m3u8` next to the tracks | Playlist written with names only, no paths (`hostile.rs`) | Real Galaxy checklist step 7 |
| Car stereo / USB MP3 player (FAT) | often directory-entry order, sometimes name | Sequential writes; numbered names; 2-second FAT times in strict order | Not tested on a real device or real FAT mount; not in the checklist yet |
| VLC (desktop) | usually name | Numbered names sort correctly | Not tested in VLC |

QFO recommends **Both** (numbered names and ordered dates), which covers name- and date-sorting
players. Which method works best on each player cannot be documented until the real-device checks are
done.

## 5. Cross-platform and quality testing

| Brief item | What was done | Result | Open |
|---|---|---|---|
| Full suite on Windows, macOS, Linux | `ci.yml` matrix: ubuntu-22.04, windows-latest, macos-latest | CI failures on Windows/macOS were fixed in each milestone (CRLF, clippy lints, `unzip` missing on Windows, Semgrep) | Check the latest runs on GitHub for the final commit |
| Unit, integration, end-to-end UI | 372 Rust tests, 134 vitest, 22-step UI journey via WebDriver on Linux and Windows; macOS launch smoke + CLI e2e | 22/22 strict locally on Linux | macOS has no WebDriver for WKWebView, so no UI journey there |
| High-DPI, window sizes, dark and light | Screenshots at normal size, 900×600 minimum and high-DPI, light and dark (milestone 3) | Toolbar clipping at 900×600 fixed (Q5) | Manual screenshots only |
| Keyboard-only, screen reader | Keyboard reordering, undo/redo, focus checks; ARIA roles, live regions; `aria-activedescendant` bug fixed (R3) | Pass | Not tested with a real screen reader (Orca, NVDA, VoiceOver) |
| Install, update, uninstall | `simulate.yml`: Linux `.deb` and Windows NSIS, updating from the last published release | Workflow in place | No release exists yet to update from; macOS has no installer step |
| Upgrade of saved data | Earliest queue, journal and session formats load | Pass | `upgrade_data.rs`, `upgrade-test.sh` |
| Performance and memory | 100k-track queue and transfer; webview memory with 10k tracks (383 MB before C1-M3) | 100k: add 2.6 s, sort 0.6 s, transfer 127 s; journal 24 → 1,638 files/s; window freeze 58 s → 0.01 s | — |

**Re-run:** push a branch, or run `e2e.yml` / `simulate.yml` by hand in the Actions tab.

## 6. Proven test patterns reused

| Pattern (source repo) | In QFO |
|---|---|
| Hostile input with a fixed seed, 20,000 garbage names (RomCrate) | `hostile.rs` `sanitizer_survives_20000_garbage_names` |
| Path traversal list (RomCrate) | `hostile.rs` `path_traversal_names_stay_inside_the_folder` |
| Malformed and bomb files; playlists pointing outside (RomCrate) | `hostile.rs` (ID3 bomb, Ogg, truncated files), `playlists_never_contain_paths` |
| Lock in behaviour first; fix one at a time; full suite after each (RomCrate) | Method of every round; one commit per finding ID |
| `docs/SECURITY-REVIEW.md` (RomCrate) | [`docs/SECURITY-REVIEW.md`](docs/SECURITY-REVIEW.md) |
| Secrets and logs redacted, with tests (RomCrate, UniFetcher) | `qfo-log` scrubber; `redaction.rs` (links with passwords, ports, queries; tokens; hex IDs; paths) |
| Pipeline hygiene: 3-OS CI, audits, Dependabot, SHA pins, minimum permissions, inputs via env (RomCrate) | `ci.yml`, `security.yml`, `dependabot.yml`; `repo_hygiene.rs` checks workflow rules |
| Weekly real-user simulation (RomCrate) | `simulate.yml` |
| Stream big files; atomic "already running" flag (RomCrate) | Streaming BLAKE3 copy and verify; one transfer per destination (OS locks) |
| Seeded difficult user, ~400 actions, other seeds allowed (Sevbify) | e2e journey, `QFO_SEED`, `QFO_ACTIONS` |
| Junk-text list everywhere (Sevbify) | `redaction.rs` `junk_text_list`; e2e difficult user types junk into fields |
| Upgrade test (Sevbify) | `upgrade_data.rs`, `upgrade-test.sh`, `e2e/upgrade-check.mjs` |
| Static checks on own code (Sevbify) | `privacy_guard.rs`, `free_text_guard.rs`, `repo_hygiene.rs` |
| After-build e2e with screenshots, PASS/FAIL/BLOCKED/SKIPPED, restart check (Sevbify) | `e2e/run.mjs` (strict in CI: blocked fails the run) |
| Daily health check (Sevbify) | `health.yml` |
| Locked, hash-checked dependencies (Sevbify) | `Cargo.lock` and `package-lock.json` with integrity hashes; `--locked`, `npm ci --ignore-scripts` in CI and release |
| Smoke test: still running after 25 s; byte-identical transfer; install over last release (UniFetcher) | `smoke-launch.sh`, `cli-e2e.sh`, `simulate.yml` |
| Privacy guard with allow-lists (UniFetcher) | `privacy_guard.rs` |
| Unsafe-option scanner (UniFetcher) | Not needed as such: QFO runs no external programs; the privacy guard and Semgrep cover command execution |
| Weekly dependency scan, `SECURITY.md` (UniFetcher) | `security.yml` (weekly), [`SECURITY.md`](SECURITY.md) |
| Release signing test with throwaway keys (UniFetcher) | `release-signing-test.yml` |

## 7. Fix loop and release gate

Every finding was logged in the round's findings list, fixed in its own commit named by its ID,
retested, and given a regression test where one is possible (a few UI layout fixes rely on screenshots).

### Break-it cycles run

| Round | Agents | Highest severity found | Status |
|---|---|---|---|
| Milestone 2 | code review, pen test, retest | High (H1, R-H1, R-H2) | All fixed; retest confirmed; retest items N1–N5 fixed |
| Milestone 3 | code review, difficult-user QA | High (Q1, Q2) | All fixed (R6 left by decision, needs owner) |
| Milestone 4 | code review, pen test (hostile phone) | High (RH1) | All fixed |
| Milestone 5 | code review, privacy pen test | Medium | All fixed; leak rate 27.0% → 0.0% |
| Cycle 1 (whole app) | QA, pipeline review | Medium | All fixed |
| Cycle 2 (whole app) | QA, CI review | Medium | All fixed; cycle 1 fixes confirmed |

### Release gate status

- **No known Critical or High issues. All Medium and Low findings found so far are fixed.** The last
  full pass (cycle 2) found no Critical or High issues.
- The automated release gate (`release.yml`) refuses unless the tag's commit is on `main`, its
  `release.yml` is `main`'s, the latest push-to-main runs of `ci.yml` and `e2e.yml` passed on it, the
  versions match the tag, and `docs/minisign.pub` exists. It only makes a **draft**.

**Still needs the owner:**

1. **Real Galaxy check**: the 10-minute checklist in [`docs/DEVICES.md`](docs/DEVICES.md), and ideally
   a FAT32 USB stick in a car stereo or MP3 player.
2. **GitHub settings** (mandatory, `docs/RELEASING.md`): a required reviewer on the `release`
   environment (deployment branches `main` and tags `v*` only); a tag ruleset so only the owner can
   create, update or delete `v*` tags; private vulnerability reporting turned on (Security → Report a
   vulnerability, used by `SECURITY.md`).
3. **Signing key**: make a minisign key on your own computer, put it and its password into the
   `release` environment secrets, commit only `docs/minisign.pub`.
4. **Decisions**: removing the unused `dialog:allow-open` permission; whether to pay for installer code
   signing; keeping a phone's MTP session open while it is plugged in; shipping a udev rule on Linux.
5. **Approval**: of the version bump, of this report, and the words "release it" after every test has
   passed on the exact commit. Beta first.
