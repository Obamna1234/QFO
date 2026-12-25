# Security review: QFO 0.1.0, pre-release (16 December 2026)

This is the security review and penetration test of QFO before its first release. It covers
milestones 2 to 6 and two whole-app "break-it" cycles, on the branch `m6-pipeline` (all work since
`main`'s initial commit). The full test record, including QA and player testing, is in
[`TESTING.md`](../TESTING.md).

The rule for this pass: **no fix ships unless the full test suite still passes**, so hardening cannot
quietly break a working feature.

## Scope

- Version `0.1.0` (not released). Rust workspace (`qfo-core`, `qfo-devices`, `qfo-log`, `qfo-cli`),
  the Tauri 2 desktop app (`src-tauri`), the Svelte interface (`ui/`), the end-to-end harness (`e2e/`),
  the GitHub Actions workflows and release scripts.
- Platforms: Linux was tested directly. Windows and macOS were tested through CI only (see
  "Accepted risks").
- Phones: tested against `MockPhone` (an in-memory phone that can fail on purpose) and a fake USB
  transport. No real phone has been connected yet.

## Threat model

### What QFO touches

| | What |
|---|---|
| **Reads** | Audio files and folders the user picks or drops; their tags (ID3, Vorbis/Ogg, MP4, FLAC, AIFF, WAV; not WMA); queue files (`.json`) the user opens; its own saved session, journal and manifest; files on a phone over MTP; mounted-drive lists from the OS. |
| **Writes** | Copies of audio files and an optional `.m3u8` playlist into the destination the user chose; `*.qfo-part` temporary files there; a `.qfo-lock` file in the destination while a transfer runs; its journal, manifest and session in the app data folder; queue files and log files only where the user saves them; the clipboard only when the user presses **Copy to clipboard**. |
| **Executes** | No external programs. The desktop window runs the bundled interface in the system webview (WebKitGTK, WebView2, WKWebView), which starts its own helper processes. |
| **Connects to** | Nothing. No networking code, no telemetry, no accounts. Phones are reached over USB (MTP) or Windows Portable Devices, never over a network. Network drives and shares are refused (QFO-E118). |

### Attackers considered

1. **Hostile files on a USB stick or folder**: crafted names (traversal, reserved names, bidi
   overrides, control characters), crafted tags (oversized, bad encodings, markup), decompression
   bombs, truncated or corrupt audio, playlists, links and FIFOs, and files swapped after they were
   added.
2. **A malicious USB device pretending to be a phone**: lying sizes, endless or looping folder trees,
   hostile names, slow or silent answers, malformed MTP containers.
3. **A compromised webview**: script running in the app window (for example through a web engine bug)
   calling QFO's backend commands directly.
4. **A hostile saved queue, journal, manifest or session file**: edited to point at private files,
   other folders, or to make QFO delete things.
5. **Supply chain**: a bad crate, npm package or GitHub Action; a malicious tag or pull request in the
   release pipeline; leaked secrets.

Also in scope: personal data leaking through the troubleshooting log or clipboard (user names, home
folders, file names, tags, device names, serials).

## Method

1. **Lock in behaviour first.** Before each hardening round, end-to-end tests of the working features
   were written (`crates/qfo-core/tests/e2e.rs`, `crates/qfo-devices/tests/phone_e2e.rs`,
   `src-tauri/src/app_tests.rs`, the UI journey in `e2e/run.mjs`), so a security fix could not silently
   break a feature.
2. **Separate agents for separate jobs.** Each milestone had an independent code review and either a
   penetration test (milestones 2, 4 and 5) or a "difficult user" QA pass (milestone 3). Two whole-app
   break-it cycles followed in milestone 6, each with QA and a pipeline review. A retest round checked
   the milestone 2 fixes.
3. **Fix one finding at a time.** Each fix is its own commit, named by its finding ID, with a regression
   test where one is possible.
4. **Run the full suite after each fix**: `cargo fmt --check`, `cargo clippy -D warnings`,
   `cargo test --workspace`, `npm ci && npm run build`, `npm test`.
5. **Retest.** The milestone 2 retest confirmed every milestone 2 fix (and found the N1–N5 items
   below). Cycle 2 confirmed every cycle 1 fix.

## Attacks tried

| Attack | Before the fix | Result now |
|---|---|---|
| ID3v2 compressed frame, 1 GB of zlib in 1 MB (zip bomb) | 1,092 MB peak memory on scan; 3 frames 3.2 GB | Compressed frames are never inflated. Peak 3.6 MB |
| 1 GB Ogg comment packet; 256 MB ID3 tag | 957 MB / 499 MB peak memory | Tags declared over ~16 MB are skipped; the file name is used |
| Emoji-heavy tags (4 × 1,024 emoji per track) | Queue could grow past what load accepts | Each field capped at 512 UTF-8 bytes, 2 KiB per track |
| 20,000 garbage names from a fixed seed (brackets, separators, null bytes, Unicode) into the name sanitiser | — | No crash; no result contains a path separator |
| Path traversal names: `../../etc/passwd`, `..\..\Windows\System32`, `C:\x`, `CON`, `nul.png`, null bytes | — | Every result stays inside the destination folder |
| Hostile names end to end, and playlists | — | Playlists never contain paths or traversal; names are made safe |
| Truncated, zero-byte, random-byte and corrupt audio files | — | No panic, no memory growth; files skipped or tags fall back to the name |
| Source file swapped for a symlink after scanning | `~/.ssh/id_rsa` was copied | Opened without following links; must be the same file (device, inode, size, time) |
| Source file swapped for a FIFO | `open()` hung, could not be cancelled | Opened non-blocking; only regular files accepted |
| Queue file edited to list `/etc/passwd` and an SSH key | QFO copied them | Every entry must be a regular audio file that sniffs as audio |
| Journal edited to point at another folder | Deleted `<other>/<name>.qfo-part` | Journal must match the plan's destination; clean-up only there |
| Manifest edited to list `notes.txt`, wrong-size files, links elsewhere | — | Nothing deleted: only unchanged QFO-kind regular files are replaced |
| FIFO and `/dev/zero` link planted in the destination | — | Read-back and replace do not hang |
| Link planted at the atomic-write temporary name | Followed | Temporary files created exclusively with unpredictable names |
| `next_id = u64::MAX` in a queue | Debug panic / duplicate ids | Rejected; ids above 2^53 refused |
| ESC/OSC sequences and newlines in names printed by the CLI | Terminal control, forged lines | Control and bidi characters escaped |
| UNC paths, `\\?\UNC\`, `\\.\`, mapped network drives, NFS/SMB mounts | Accepted | Refused (QFO-E118) |
| Right-to-left override in tags and file names (U+202E before `gnp.exe` displays as `exe.png`) | Spoofed text in the track table and dialogs | Bidi controls stripped and text isolated on every UI surface |
| Hostile phone: 16 MB `.mp3` that makes the tag reader seek backwards | 16.6 GB requested; Add hung, uncancellable | Per-file read budget with a chunk cache; Add can be stopped |
| Hostile phone: deep tree of long names (20,000 entries) | 1.46 GB memory | Visited-object set, byte budget, lower entry cap for phones |
| Hostile phone: 1 million entries | 1.29 GB, mostly scan issues | First 1,000 issues kept, the rest counted |
| Phone that answers one packet per 29 s, or never | Held everything; 30 s stall every poll | 60 s limit per request; phones opened off the watcher thread; back-off |
| MTP container with no zero-length packet; header length `0xFFFFFFFF` | 30 s stall | Containers read by header length |
| Phone file of 4 GB or more | Truncated, yet "verified" | Real 64-bit size read; refused if unknown |
| Copy from a phone to the same phone | 10-minute stall, then zeros written | Refused in the plan |
| Raw sockets through `libc::socket(PF_NETLINK, …)`, `rustix::net`, `nix::sys::socket` | Missed by the privacy guard | Guard bans them, with self-tests |
| Compromised webview gives itself phone access | Allowed; tokens sequential (138 of 200 guessable) | Phone source/destination and Replace on a phone need a native dialog from Rust; random 128-bit tokens |
| Compromised webview loops preview → copy | Clipboard written without a press | Copies only the latest preview, once, as shown, at most once a second (documented trust limit) |
| Log privacy: seeded harness, 6,000 sessions / 12,000 exports with planted names, paths, tags, serials | 27.0% of exports leaked something | 0.0%. Seeds 1, 42, 0xdeadbeef, 987654321, 31337, 0xdeadbeef01 also clean |
| Log scrubber DoS: 100,000 names starting "The"; 200,000 entries | 0.5 s per entry; 158 MB | Trie matching, scrubbing outside the lock, memory cap (then hide all names) |
| Hostile log entries trying to forge lines or break the log view | — | Newlines and controls neutralised (`redaction.rs`) |
| Two app instances, or two CLI runs with different journal folders, to one folder | Second run overwrote the first's files | OS lock on the journal and a lock in the destination folder itself |
| Network monitoring (strace) through full automated sessions | — | No network sockets except the WebDriver loopback used by the tests; no `execve` except WebKit's own processes |
| Clipboard monitoring | — | Never read; written only on Copy; content equals the preview |
| Fuzzing: `queue_json`, `sanitize_name`, `m3u_write`, `read_tags`, `mtp_dataset` | — | Millions of runs each, no crash (`mtp_dataset` 7.31 million) |
| Release pipeline: a `v*` tag on a commit outside `main` with a changed `release.yml` | Could reach the signing key | Gate checks; required reviewer and tag ruleset documented as mandatory |
| CodeQL: cache poisoning in `release.yml` via `workflow_dispatch` | Alert | No hand start; builds only the pushed tag's own commit; no caches |

## Findings and fixes

Severity is the one given when the finding was raised. "Base" means the fix is in the tree of commit
`280a0f8`: the history before that commit is not in this clone (it is grafted), so the individual
milestone 2 fix commits cannot be listed. Commit IDs are short SHAs on `m6-pipeline`.

### High

| ID | What | Why it mattered | Fix | Commit | Regression test |
|---|---|---|---|---|---|
| H1 (M2 pen test) | ID3v2 compressed-frame decompression bomb | A 1 MB file used 1 GB of memory (3.2 GB with 3 frames); a stick of such files could crash the computer | `lofty` without default features, so compressed frames are never inflated | Base | `hostile.rs` `id3_compressed_frame_bomb_is_not_inflated` (bomb generated in the test) |
| R-H1 (M2 review) | exFAT timestamps one second apart | Many players read only the 2-second DOS field, so tracks tied in pairs and order was lost | 2-second step on FAT and exFAT | Base | `e2e.rs` `timestamps_survive_fat_and_exfat_rounding` |
| R-H2 (M2 review) | Verification read from the OS cache | "Verified" could mean only that memory matched | Drop or bypass the cache before reading back (Linux `posix_fadvise`, macOS `F_NOCACHE`, Windows unbuffered); the report says where bytes came from | Base | `e2e.rs` `transfer_with` (R-H2 check) |
| Q1 (M3 QA) | Resume failed after a real unplug and replug (E112, part file "in the way") | The promised resume did not work in the most common failure | Part file info kept unless removal really succeeded | `856992a` | `e2e.rs` `resume_after_unplug_and_replug` |
| Q2 (M3 QA) | Transfer time grew with the square of queue size | 100k queue ran at ~24 files/s | Append-only journal log with compaction | `6e61422` | `perf.rs` (100k queue now 1,638 files/s, release mode) |
| RH1 (M4 review) | Phone to same phone stalled 10 minutes, then wrote zeros | Corrupt files on the phone | Refused in the plan; MockPhone enforces one transaction at a time | `8cfc7d5` | `phone_e2e.rs` |

### Medium

| ID | What | Why it mattered | Fix | Commit | Regression test |
|---|---|---|---|---|---|
| M1 (M2) | Oversized Ogg comment packet / ID3 tag read whole | 957 MB / 499 MB memory | Container header pre-check; skip tags over ~16 MB | Base | `hostile.rs` `oversized_tags_are_not_read` |
| M2 (M2) | Source swapped for a link or FIFO after scanning | Copied `~/.ssh/id_rsa`; FIFO hung forever | `O_NOFOLLOW`/`O_NONBLOCK` (reparse-point flag on Windows), fstat, identity match | Base | `hostile.rs` `source_swapped_for_a_link_is_not_followed`, `…_fifo_does_not_hang` |
| M3 (M2) | Queue JSON could name any readable file | Copied `/etc/passwd`, SSH key | Entries must be regular files that sniff as audio | Base | `hostile.rs` `tampered_queue_cannot_send_private_files` |
| R-M3 (M2) | Skipped files kept old times | Order broken under timestamp methods | Times re-set on skipped files | Base | `e2e.rs` `conflict_skip` |
| R-M4 (M2) | Stale copies from earlier runs mixed in | Old and new sets interleaved | Per-destination manifest; option to replace the earlier set | Base | `e2e.rs` `earlier_transfer_files_can_be_replaced` |
| R-M5 (M2) | Two processes shared one journal | One run could delete another's live part file | One journal per destination, OS file lock | Base | `e2e.rs` `second_engine_cannot_disturb_a_running_transfer` |
| R-M6 (M2) | Auto-sort split albums when album artist was missing on some tracks | Wrong order | Group by album and source folder; share the album artist | Base | `sort.rs` unit tests |
| Q3 (M3) | Window froze 58 s during a transfer (leaked file dialogs) | App looked hung | Dialogs destroyed after use | `d2b786b` | Unit test; measured freeze now 0.01 s |
| Q4, R7 (M3) | Closing mid-transfer: no prompt, state lost | Lost work, no resume | Confirm on close; session saved; resume offered | `3f78b05` | `app_tests.rs`, `state.test.ts` |
| Q5 (M3) | Toolbar clipped at 900×600 | Undo, Redo, Search unreachable | Responsive layout | `09dcbb8` | Screenshots at 900×600 (no automated test) |
| R1 (M3) | Delete during search removed hidden selected tracks | Data the user could not see was removed | Acts on shown selection only | `06d9abf` | `logic.test.ts`, `state.test.ts` |
| R2 (M3) | "Already running" right after a transfer ended | Next transfer refused | Busy cleared before the end event | `4efd425` | `app_tests.rs` |
| R3 (M3) | Screen-reader focus pointed at an unrendered row | Screen reader lost its place | Only rendered rows named | `0b4397f` | `logic.test.ts` |
| RM1 (M4) | No MTP cancel; abandoning padded with zeros | Minutes of zeros; phone stuck | Class Cancel Request, status poll, clear halts, delete partial | `25bb942` | `usb_tests.rs` |
| RM2 (M4) | Phone files ≥ 4 GB truncated yet verified | Silent data loss | 64-bit size property; refuse if unknown | `6daa731` | `usb_tests.rs`, `phone_e2e.rs` |
| RM3 (M4) | MTP reads relied on short packets | 30 s stalls; framing confusion | Read by header length | `5a2873d` | `usb_tests.rs` |
| RM4 / SM2 (M4) | Replace on a phone deleted the old file first | Lost the original if the upload failed | Upload under a temp name, verify, then swap; else Keep both | `0793f23` | `phone_e2e.rs`, `hostile_phone.rs` |
| RM5 (M4) | A hung or paused phone blocked everything | App unusable until unplug | Timeouts; pause releases the phone | `0e4b115` | `usb_tests.rs`, `phone_e2e.rs` |
| RM6 / SL2 (M4) | Webview could grant itself phone access; guessable tokens | Compromised window could read or write a phone | Native confirmation from Rust; random 128-bit tokens | `14d890d` | `app_tests.rs` |
| SM1 (M4) | One hostile `.mp3` on a phone hung Add forever | Denial of service, uncancellable | Read budget, chunk cache, cancellable Add | `b338c6b` | `hostile_phone.rs` |
| S0 (M5) | Names, paths and tags formatted into free-text log messages | 27% of seeded exports leaked personal data | (a) typed fields only; (b) conservative scrubbing of uncontrolled text | `aed89c0`, `4683729` | `free_text_guard.rs`, `redaction.rs`, `seeded_leaks.rs` (`a290da1`) |
| R1–R3, P-M1, P-M3, P-L1 (M5) | Unquoted paths with spaces, quoted names, bare names, multi-word folders, `file://` and percent-encoded paths leaked | Same | Covered by S0 | `4683729` | `redaction.rs` |
| R4, P-L5 (M5) | No Unicode normalisation (NFD `josé`); zero-width characters | Names leaked in another form | NFC + case fold; invisible characters stripped | `f1f6197` | `redaction.rs` |
| R5, P-L2 (M5) | Scrubber memory uncapped (158 MB at 200k entries) | Memory exhaustion | Byte cap; when full, hide all names | `00580a3` | `caps.rs` |
| P-M2 (M5) | Any 1–8 character "extension" kept verbatim (`.Sarah`) | Names leaked | Only known extensions kept | `7c78163` | `redaction.rs` |
| R6 (M5, low–medium) | Stale preview copied after toggling names | Copied text differed from what was shown | Copy only the latest preview, as shown | `8d52019` | `app_tests.rs`, `logview.test.ts` |
| C1-M1 (cycle 1) | Second instance's UI stuck at 0% | Misleading state | Run that ends before start answers shown as ended | `80d28ba` | `app_tests.rs`, `state.test.ts` |
| C1-M2 (cycle 1) | Resume loop with a stale error, no Skip/Remove | Dead end | Newest error shown; Skip and Remove offered | `4952fe2` | `app_tests.rs`, `state.test.ts` |
| C1-M3 (cycle 1) | Webview crash froze the window; running transfer invisible | Could not stop a transfer | Reload on web-process termination; windowed track data | `fcbe114` | `app_tests.rs`, e2e step (Linux) |
| C1-M4 (cycle 1) | "Verified in order" while the folder as a whole was mixed | False success on the core promise | Order check covers the whole folder; earlier set replaced by default | `fdf1103` (+ `5122428`) | `e2e.rs` `a_second_set_in_the_same_folder_is_not_reported_as_in_order`, e2e step |
| P-M1 (cycle 1 pipeline) | Blocked e2e steps did not fail the run | Release gate could pass on a broken app | `QFO_E2E_STRICT=1` in CI | `b9f626c` | `e2e-lib.test.ts` |
| P-M2 (cycle 1 pipeline) | `release` environment accepted any `v*` tag | Push access or a leaked token could reach the signing key | Required reviewer and tag ruleset documented as mandatory; gate checks `release.yml` equals `main`'s | `d10097d` | — (owner setting) |
| C2-M1 (cycle 2) | Restored queue lost if the user clicked during start-up | 100k-track session overwritten | Actions wait for restore; never save over an unrestored session | `7390516`, `aa4cf35` | `app_tests.rs`, `state.test.ts`, e2e step |

### Low

| ID | What | Fix | Commit | Test |
|---|---|---|---|---|
| L1, L5 (M2) | CLI terminal escape injection; panic on closed pipe | Escape controls; quiet on EPIPE | `280a0f8` | `cli.rs` |
| L2 (M2) | Tampered journal cleaned part files elsewhere | Destination must match plan | `d336ee2` | `hostile.rs` |
| L3 (M2) | Track id overflow | `checked_add`; ids ≤ 2^53 | `3c39dd0` | `queue.rs` unit test |
| L4 (M2) | 100k scan wrote a 55 MB queue that load rejected | Compact JSON; consistent limits | `aea0c0f` | `perf.rs` |
| R-L7 – R-L12 (M2) | Part-file clean-up window, damaged journal dropped silently, resume trusted Done entries, FAT DST shift, NTFS/FAT up-case clashes, missing tests | Each fixed separately | `1bd3557`, `4d699d4`, `ea5f99e`, `2125073`, `77b4c38`, `17dd603` | `e2e.rs` |
| N1 – N5, UNC, write_atomic (M2 retest; severity not recorded) | Replace-earlier could touch non-QFO files; tag caps in bytes; destination reads could hang on FIFOs; `verify` said OK for unfinished transfers; replugged drive refused on Unix; UNC paths accepted; predictable temp file | Each fixed separately | `7ef3b5d`, `bdf9e16`, `c9c94c9`, `8e0cac9`, `507a7fe`, `8efa116`, `c0f9d3b` (+ wording `94f80b0`) | `hostile.rs`, `e2e.rs`, `cli.rs`, `perf.rs` |
| Q6–Q13 (M3) | Doubled `.m3u8`; stale "Sending"; progress reset on resume; Start while paused; triple dialogs; deleted folder shown as disconnect; leftover parts counted against space; binary name clash | Each fixed | `2d2437f`, `7dea987`, `af05aff`, `fed80f8`, `498d915`, `31577cc`, `f93a8cc` | `e2e.rs`, `app_tests.rs`, vitest |
| R4, R5, R8–R11 (M3) | Windows Music folder; network drives accepted (now refused, E118); pause status overwrite; lost Alt+Arrow presses; drive kinds and stale free space; missing tests | Each fixed | `674cd67`, `f6857da`, `0ddb6c0`, `53c9ad9`, `9b3d679`, `f6cb18c`, `a4fbfb0` | `app_tests.rs`, vitest, `reorder_cases.rs` |
| R6 (M3) | `dialog:allow-open` permission no longer used | Removed with the owner's approval (December 2026), with the unused `@tauri-apps/plugin-dialog` npm package; the allow-lists now hold `core:default` and no npm plugin | M7 branch | `privacy_guard.rs` |
| RL1–RL4, SL1, SL4, SS1, SS2, RT (M4) | Cancelled transaction retried forever; Windows DST offset; busy phone failed transfer; unsalted 64-bit phone key; hostile tree memory; privacy guard missed raw sockets; slow device (suspected); 1M-entry listing; no USB tests | Each fixed | `88ba391`, `fab308b`, `3f2a803`, `53389bd`, `99ae72e`, `019f73a`, `a0699a6`, `8a7f1af`, `a451e23` | `usb_tests.rs`, `hostile_phone.rs`, `privacy_guard.rs`, `app_tests.rs` |
| R7–R11, P-L3, P-L4 (M5) | Computer name and other home forms; curly apostrophes; over-scrubbing common words; lost log reset; panic hook under lock; trie DoS; clipboard loop | Each fixed | `8b15301`, `1e1049c`, `012eaf5`, `912cd6c`, `37d5825`, `8c780b7`, `8d52019` | `redaction.rs`, `caps.rs`, `panic_hook.rs`, `logview.test.ts` |
| C1-L5 – C1-L10, C1 note (cycle 1) | E107 dialog stuck; RLO in table; paused after cancel; stale date preview; raw byte counts; FAT name refusal shown as read-only; CLI exit codes | Each fixed | `29b18bd`, `add07b9`, `23dd4ba`, `41a9ee7` (+ `063b29c`), `98bebdf`, `c4b7ca8`, `0c37a00` | `app_tests.rs`, `e2e.rs`, `cli.rs`, vitest |
| P-L1 – P-L8 (cycle 1 pipeline) | CI-green check too loose; tag moved during a run; weak clipboard check; NaN seed; fixed sleeps; unsigned msedgedriver; unquoted glob; npm install scripts in release | Each fixed | `79aa076`, `fac289c`, `1a40e18`, `e3a17e3`, `ac16ec0`, `806fb54` | `e2e-lib.test.ts` |
| C2-L2 – C2-L5, nits (cycle 2) | E107 dead end; RLO reversed dialog text; inconsistent skip counts; lock per journal folder only; CLI `--help`; silent bad `QFO_SEED` | Each fixed | `c897d6c`, `d51b212`, `280d809`, `13acb0f`, `5bfacc8`, `b3b9431`, `063b29c` | `app_tests.rs`, `display.test.mjs`, `e2e.rs`, `cli.rs`, `seeded_leaks.rs` |
| CI-1 – CI-3 (cycle 2) | Windows e2e had no `unzip`; literal RLO in the repo (Semgrep); CodeQL alerts in `release.yml` and `e2e/` | Expand-Archive; escapes only; tag-only release without caches; hardened harness | `5958470`, `a508cc9`, `bcb8d29`, `8eb0b88`, `cc9810d` | `repo_hygiene.rs`, `e2e-files.test.mjs` |

## Dependency audit

| Check | Where | Status |
|---|---|---|
| `cargo audit` | `security.yml` (push, PR, weekly), `health.yml` (daily) | Runs in CI; no open advisory is recorded in the review notes. Unmaintained notices are warnings |
| `cargo deny` (advisories, licences, bans, sources) | `security.yml`, `health.yml`; `deny.toml` | Licence allow-list (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, CC0, MPL-2.0, BSL-1.0); no LGPL; `ignore = []` |
| `npm audit --audit-level=high` | `security.yml`, `health.yml` | Runs in CI; no open advisory is recorded in the review notes |
| OSV-Scanner | `security.yml`; `osv-scanner.toml` | One ignore, below |
| Lockfiles | `Cargo.lock`, `package-lock.json`; `--locked` / `npm ci` | Builds use locked versions; Dependabot weekly with a 7-day cooldown |
| Actions | all workflows | Pinned to commit SHAs with version comments |

**RUSTSEC-2024-0436 (`paste`, unmaintained) is ignored in OSV-Scanner until 2027-06-30.** It is a
notice, not a vulnerability. `paste` 1.0.15 is a compile-time proc-macro pulled in by `lofty`; it is not
in shipped code paths, and `lofty` offers no maintained replacement yet. The ignore has an expiry so it is
looked at again (commit `5aeeffe`).

The latest results of these jobs on GitHub for the final commit must be checked there before a release;
this report only records what the review notes show.

## Static analysis and secret scanning

- **CodeQL** (`codeql.yml`, push, PR, weekly) for JavaScript/TypeScript, Rust and the workflows
  themselves. `.github/codeql/codeql-config.yml` leaves out **only `e2e/`**: it is the test harness
  that talks to `tauri-driver` on 127.0.0.1, and CodeQL treats every WebDriver answer as untrusted
  network data. The harness was hardened first (one `mkdtemp` work folder, exclusive file creation,
  open-then-fstat, screenshots checked as bounded PNGs, fixed report names). Only the "network data
  written to file" alert on the report itself remained, with no sanitizer CodeQL accepts. Adding any
  other path needs the owner's approval; `repo_hygiene.rs` checks the config.
- **Semgrep** (`p/default`, `p/rust`, `p/typescript`; `--metrics=off --error`). Justified `unsafe`
  blocks (Windows COM, `libc` calls) carry `nosemgrep` notes with reasons. The bidi-character rule
  caught a literal RLO in `e2e/run.mjs`; all such characters are now written as escapes (`a508cc9`),
  checked by `repo_hygiene.rs`.
- **gitleaks** on every push and PR. `.gitleaksignore` has three fingerprints, all test data that is
  not a secret, each tied to an old commit where the literal existed:
  - a fake `BEGIN OPENSSH PRIVATE KEY` header with no key material in `hostile.rs` (the test now
    builds it at run time, `0128061`);
  - a made-up 32-hex-digit phone key in an activity-log test, in two commits (now built at run time,
    `5ac86bd`).
- **Own guard tests**: `privacy_guard.rs` (32 tests: networking crates and APIs including raw sockets,
  npm analytics/HTTP packages, Tauri permissions and plugins allow-list, CSP, no clipboard read
  permission), `free_text_guard.rs` (no free text into the log except listed places),
  `repo_hygiene.rs` (no bidi characters, CodeQL and release workflow rules).

## Accepted risks and limitations

- **No real phone tested.** The macOS/Linux USB MTP client and the Windows WPD code have run only
  against `MockPhone` and a fake transport. WPD and the macOS USB path are compile-checked only. The
  Samsung Galaxy checklist in [`docs/DEVICES.md`](DEVICES.md) is the first real test.
- **No real FAT32, exFAT or NTFS kernel mounts tested.** FAT behaviour was tested with `fusefat`
  (FUSE) and simulated rounding in tests. APFS and NTFS limits were not tested on real volumes.
- **Windows and macOS apps were exercised only through CI** (unit and integration tests on all three;
  e2e UI journey on Windows; launch smoke test and CLI e2e on macOS). No hands-on use.
- **Read-back cannot bypass a drive's own internal cache.** QFO avoids the OS cache where the platform
  allows, but a USB stick's controller may answer from its own buffer.
- **Unsigned installers.** Installers are not code-signed (SmartScreen and Gatekeeper will warn). The
  `SHA256SUMS` file is signed with minisign. Installers are not reproducible; the CLI binary is.
- **Webview trust model.** The backend cannot tell a real click from script in a compromised window.
  Phone access and Replace on a phone now need a native confirmation dialog from Rust. Clipboard
  copies are limited (latest preview, once, as shown, at most once a second) but not prevented; the text
  is always the scrubbed log. Documented in `SECURITY.md`.
- **WMA tags are not read.** WMA/ASF files are accepted by content sniffing, but `lofty` has no ASF
  support; their names are used instead.
- **The log scrubber over-redacts by design.** Unknown words in system error text show as `<text>`.
  Tags shorter than 3 characters are not hidden elsewhere in free text.
- **Screen-reader use was not tested with a real screen reader** (ARIA roles, live regions and focus
  were checked in code and tests).
- **The release pipeline depends on two owner settings** (required reviewer on `release`, `v*` tag
  ruleset). Until they are set, the signing key is not protected against someone with push access.

## Changes after the review: the owner's decisions (December 2026)

| Change | What it means for security | Guarded by |
|---|---|---|
| `dialog:allow-open` and `@tauri-apps/plugin-dialog` removed | The webview can open no dialog. File dialogs are opened from Rust only, as before. The allow-list is smaller. | `privacy_guard.rs` |
| Phones are open only while QFO uses them (macOS, Linux) | The phone is held for less time. Object ids now name their MTP session, so an id from an earlier session is refused instead of reaching another file. | `usb_tests.rs` |
| Linux packages install `69-qfo-mtp.rules` | This grants `uaccess` (the signed-in user at the seat) to PTP/MTP devices, and to Android MTP interfaces from known phone makers. It sets no mode, group or program, and the packages run no install scripts. | `repo_hygiene.rs`, `udevadm verify` |
| `test-build.yml` (by hand only) | Builds installers without test hooks and keeps them 7 days as a run artifact. No secrets are used, no cache, read-only token. | `main.rs` tests (no test hooks, `npm ci --ignore-scripts`) |
| e2e builds pass the WebDriver's WebView2 arguments through the API (Windows) | This is only in builds with `e2e-hooks`, which can't compile without debug assertions and which release scripts refuse. | `release_builds_have_no_test_hooks` |
