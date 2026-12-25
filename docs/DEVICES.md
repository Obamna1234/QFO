# Devices: drives and phones

QFO sends music to two kinds of device:

- **Drives**: USB sticks, SD cards, external disks. The system mounts them as
  folders; QFO lists them every 2 seconds (`crates/qfo-devices/src/volumes.rs`)
  and copies files with renames and `fsync`.
- **Phones and players over MTP** (Media Transfer Protocol), new in milestone 4.
  Android phones in "File transfer" mode are the main case. They are not
  folders on the computer. QFO talks to them itself
  (`crates/qfo-devices/src/phone/`).

> **Tested only against a simulated phone.** No real phone was connected while
> milestone 4 was built. Everything below about how phones behave comes from the
> MTP specification and Android's MTP code, and the code was tested against
> `MockPhone`, an in-memory phone that can fail on purpose (see "What was tested").
> The checklist at the end is the first test on a real phone.

## How QFO reaches a phone

| System  | How                                                   | Extra software |
|---------|-------------------------------------------------------|----------------|
| Windows | Windows Portable Devices (WPD), the API Explorer uses | none           |
| macOS   | QFO's own small MTP client over USB (`nusb`)          | none           |
| Linux   | QFO's own small MTP client over USB (`nusb`)          | none (see udev rules) |

All three sit behind one trait, `PhoneBackend`: list devices, show storages with
free and total space, list a folder, create a folder, send a file in pieces (with
progress and cancel), read a file back in pieces, delete a file and set a file's
date. `PhoneFs` sits on top of that and makes a phone something the transfer
engine can read from and write to.

### Why QFO has its own MTP client on macOS and Linux (not libmtp)

The plan allowed either libmtp or a small MTP/PTP client of our own over `nusb`.
QFO uses its own client:

- **Licence.** libmtp is LGPL-2.1. `deny.toml` does not allow LGPL, and adding
  it would loosen an allow-list. CLAUDE.md says that needs the owner's approval.
- **No C, no system package.** libmtp needs libusb and a system package on
  every OS, or a bundled copy built in CI. `nusb` is pure Rust (MIT/Apache) and
  reads the USB device list from sysfs (Linux) or IOKit (macOS).
- **Small and auditable.** QFO uses about a dozen MTP operations. The client
  (`phone/ptp.rs` and `phone/usb.rs`) is about 1,800 lines of blocking Rust,
  tests included, with no `unsafe`. Every length and count a
  phone sends is checked before anything is allocated. The parsers
  (`phone/ptp.rs`) have unit tests for truncated and oversized input and a
  cargo-fuzz target (`fuzz/fuzz_targets/mtp_dataset.rs`).
- The Rust options were weaker: the `libmtp-rs` wrappers are old, and the
  pure-Rust `mtp-rs` crate is large (about 38,000 lines, async), changes
  quickly and uses `unsafe` in many places.

**No network.** `nusb` can watch for hot-plug events, but on Linux that opens
a netlink socket. QFO doesn't use it. It reads the USB device list every 2
seconds instead. The privacy guard (`crates/qfo-core/tests/privacy_guard.rs`)
fails the build if QFO's own code uses nusb's watcher, `nusb::hotplug`, the
`socket` function (called, imported or renamed, from any crate), any
address or protocol family (`AF_*`, `PF_*`), `SOCK_*` socket types,
`rustix::net` or `nix::sys::socket`, also when a path is split over lines.
The existing ban on `std::net` and other socket types still applies.

## What the user sees

Each phone appears in the Devices sidebar with a phone icon, for example
"Galaxy S24 · Phone (MTP) · 31.2 GB free". A ready phone has two actions:

- **Add music** opens QFO's own phone browser. Pick folders or tracks, or add
  the folder you are in. Tracks keep the queue's usual sorting and tags. While
  QFO looks through the phone it shows how many tracks it found, and **Stop**
  ends the search without adding anything. To read a track's tags QFO fetches
  at most 16 MB of it (in 1 MB pieces, the last few kept); a file that needs
  more is named from its file name instead. A phone decides what its
  folders contain, so the search has limits of its own: at most 300,000
  entries and 64 MB of paths, each folder entered once (a folder a phone
  lists inside itself is skipped), and at most 64 MB of folder listings
  kept, keyed by object id rather than by path. Past a limit QFO says the
  search stopped and adds what it found. Of the files it skips, the first
  1,000 are kept with their reason and the rest only counted (this holds
  for drives too).
- **Send here** opens the same browser as a folder picker, with **New folder**.
  The music goes into the folder you are in.

The system's file dialogs can't open a phone, so QFO lists its contents
itself. The interface only gets opaque tokens for the folders and files the
backend listed (128 random bits each, so one can't be guessed from another),
and it sends only those tokens back. A phone path never comes from the
webview.

Picking in QFO's own browser is not enough on its own, because the browser is
part of the interface. Before QFO reads from a phone or writes to it, the
backend asks in a dialog of the operating system, which the interface can't
answer:

- **Add music**: "Add music from the phone?", listing the phone and the
  folders or tracks picked ("Galaxy S24: Music/Album"). Cancel adds nothing.
- **Send here**: "Send music to the phone?", naming the phone and the folder.
  Cancel leaves the destination as it was.
- **Replace** (or "replace earlier QFO files") when files on the phone would
  be replaced: "Replace files on the phone?", with the folder and how many
  files. Cancel doesn't start the transfer. Keep both and Skip don't ask.

Only a yes grants the phone folder (`src-tauri/src/grants.rs`).

When a phone can't be used, the sidebar says why, how to fix it, and shows the
error code:

| State | Code | Message (fix) |
|---|---|---|
| Locked / not in File transfer | QFO-E121 | "The phone is locked or not set to File transfer." (Unlock the phone, pull down its notifications, tap the USB notification and choose "File transfer".) |
| Busy, Linux | QFO-E120 | "Another program is using the phone." (Close the file manager window showing it, or unmount it, then try again.) |
| Busy, macOS | QFO-E120 | "Another program is using the phone (Android File Transfer, Smart Switch or Image Capture)." (Quit them, then try again.) |
| No access | QFO-E107 | "QFO is not allowed to open the phone." (Linux: needs the MTP udev rules, see below.) |
| iPhone / iPad | QFO-E123 | "iPhone isn't supported." (iPhones and iPads do not let other programs copy music onto them over USB: only Apple's Music app or Finder can.) |
| Other | QFO-E199 | "The phone did not answer." (Unplug it and plug it in again.) |

QFO recognises an iPhone or iPad cheaply: Apple's USB vendor id plus a
still-image interface. It does not try to talk to it.

## Per-OS behaviour

### Windows

- WPD is a COM API. One worker thread owns all WPD objects, and the rest of
  QFO sends it jobs.
- The phone can stay open in Explorer at the same time. WPD shares it.
- QFO lists WPD devices every 2 seconds. Devices whose protocol isn't MTP are
  skipped, because USB drives also show up in WPD as "MSC". Apple devices are
  listed as not supported.
- A file is created with its name, size and modification date in one call
  (`CreateObjectWithPropertiesAndData`). Abandoning the file calls `Revert`, so
  WPD drops it.
- Dates sent to a phone (MTP dates are local time) use the time zone's
  offset on that date, including summer time and the rules for that year,
  not today's offset.
- **Compile-checked only.** The Windows code is checked with
  `cargo clippy --target x86_64-pc-windows-gnu` and has never run.

### macOS

- QFO claims the phone's MTP interface while it is plugged in. If Android File
  Transfer, Samsung Smart Switch or Image Capture holds it first, QFO shows
  "busy" and tries again every few seconds.
- On Apple-silicon Macs, macOS may ask "Allow accessory to connect?" the first
  time. The user must allow it.
- **Compile-checked only** (`cargo clippy --target x86_64-apple-darwin`).

### Linux

- GNOME (gvfs-mtp) and KDE (kio-mtp) open a phone as soon as it is plugged in.
  QFO then shows QFO-E120: "Another program is using the phone. Close the file
  manager window showing it, or unmount it, then try again." On GNOME, the
  phone can be ejected in Files; on KDE, closing Dolphin's phone view is usually
  enough.
- **udev rule.** Normal users can only open a USB device if a udev rule allows
  it. Many desktops already install one for phones (libmtp's
  `69-libmtp.rules`, pulled in by gvfs or KDE). QFO's .deb and .rpm also
  install their own, `/usr/lib/udev/rules.d/69-qfo-mtp.rules`
  (`src-tauri/linux/69-qfo-mtp.rules`, owner decision, December 2026). It is
  kept narrow:
  - It covers whole USB devices with a PTP/MTP interface (class 06/01/01), and
    Android's MTP interface (ff/ff/00) from the main phone makers only.
  - It only adds `uaccess`, which gives access to the person signed in at
    the computer while they are signed in. It sets no group or mode and runs
    no program.
  - The package runs no install scripts. udev picks up the new rule by
    itself, so it applies from the next time the phone is plugged in.
  - `repo_hygiene.rs` keeps the rule narrow, and `udevadm verify` checks its
    syntax.

  Without a rule, QFO shows QFO-E107 ("not allowed to open the phone").
- Built and tested here against `MockPhone` only. The real USB path has not
  been run.

### While QFO is running (macOS and Linux)

MTP lets only one program hold a phone at a time. QFO therefore holds it
only while it uses it (owner decision, December 2026):

- When a phone is plugged in, QFO opens it briefly to read its name and free
  space.
- After 20 seconds in which nothing asked the phone for anything, QFO closes
  the session and lets the phone go. A file manager can then open it. The
  sidebar keeps showing the phone with what it said last.
- Browsing the phone or starting a transfer opens it again, which takes a
  second or two. A transfer keeps the phone open from start to end, both
  when sending to it and when reading music from it.
- A locked phone stays open, so QFO notices the moment it is unlocked.
- If another program took the phone meanwhile, QFO says "Another program is
  using the phone" (QFO-E120) and tries again on its own every few seconds.
- Phones number their files afresh for every session. QFO's file ids name the
  session they belong to, so an id from an earlier session is refused. It is
  never mistaken for another file. Open the folder again if that happens.

Tests: `usb_tests.rs`, the "open only while it is used" section.

On Windows, Windows Portable Devices shares the phone with Explorer, so none
of this is needed there.

A phone is opened on a thread of its own, so a slow or silent phone never
holds up the device list or other phones; it appears once it is open. One
request to a phone (command, data, answer) may take 60 seconds in all,
however slowly the phone sends its answer; past that it is cancelled. A
phone that can't be opened, or whose connection broke, is tried again
after 4 seconds, then 8, 16 and so on up to 5 minutes, until it is ready
or unplugged. A request the phone answers with "device busy" (Android
does this for a moment, say while its media scanner runs) is asked again
up to 5 times, half a second apart, before it counts as an error.

## How a transfer to a phone works

The same engine and checks as for drives (`crates/qfo-core/src/transfer.rs`,
"Phones" section), with these differences:

- **One file at a time, in order, written in place.** A rename costs an extra
  request, so QFO doesn't write `*.qfo-part` files on a phone for new files.
  It checks space, names and conflicts before starting, then writes each file
  under its final name. A file that fails or is cancelled part way is deleted.
  On macOS and Linux QFO cancels the MTP transaction properly (a Cancel
  Request, then waiting for the phone to say it is ready, then resetting the
  USB pipes); it no longer sends the rest of the file as zeros first. A
  request that times out is cancelled the same way, so a phone that was only
  slow can go on; one that can't cancel is let go and opened again.
- **Pause lets go of the phone.** MTP has one connection per phone, and a
  file being sent holds it. Pausing in the middle of a file abandons that
  file (cancelled and deleted) and sends it again from the start on resume,
  so the phone can be browsed while the transfer is paused. Other requests
  wait at most 15 seconds for a file being sent ("QFO is sending a file to
  the phone"). On Windows, a WPD call that gets no answer within 60 seconds
  fails, and later calls fail at once until the phone answers again.
  A partial file left by a pulled cable is found and replaced on resume,
  because the journal marks it as in progress.
- **Replace never deletes first.** A file that replaces one already on the
  phone is sent as `name.qfo-part`, read back and verified. Only then is the
  old file renamed to `name.qfo-old`, the new one renamed to `name`, and the
  old one deleted. If the phone refuses the new name, the old file gets its
  name back. A full phone, a pulled cable or a cancel leaves the old file as
  it was. Renaming uses MTP's ObjectFileName property (WPD: the original file
  name). A phone that can't rename files never has one replaced: the check
  says so, and Replace keeps both (the new file gets a number).
- **Verify.** Each file is read back from the phone and its BLAKE3 hash is
  compared. The order check reads the folder again at the end.
- **Resume.** The journal is keyed by the phone's device key and storage id.
  The device key is 128 bits of BLAKE3 over maker, model and serial number,
  keyed with a random salt made once per installation (the file
  `phone-key-salt` in the app's data folder), so the same phone has another
  key on another computer. The raw serial number is never stored, logged or
  sent to the interface. Keys from before this change (16 hex digits) are
  no longer recognised: an older unfinished transfer to a phone can't be
  resumed and starts again.
- **Phone reconnected.** A maker, model and serial number can be faked, so
  a destination phone that was unplugged (or locked), or that comes from
  the last session, is not written to until the user agrees again in a
  system dialog naming the phone and the folder. Phones
  renumber their objects on every connection, so QFO finds files by name, not
  by id.
- **Numbered names** work as on a drive.
- **Ordered dates.** QFO sends each file's modification date together with the
  file. Android's MTP server applies it. After each file QFO reads the date
  back. If the phone kept another date, QFO says so once (QFO-E122) and spaces
  the files 2 seconds apart instead, so the order the files arrived in
  (Android's "date added", in whole seconds) still follows the queue. Even
  when dates are kept, files on a phone are written at least 1 second apart
  for the same reason. If the
  phone can't keep dates at all, the plan says so before starting: "ordered
  dates only" is refused (error), and "Both" warns.
- **Default method for phones: Both** (numbered names and ordered dates).
- Phone sources work the same in reverse: phone to USB stick, phone to this
  computer. A track added from a phone is refused if the file on the phone
  changed (size or date) since it was added. Files of 4 GB or more are read
  with their real size (MTP's ObjectSize property, 64 bits); if the phone
  can't tell it, the file is refused instead of being copied cut at 4 GB.
- **Not from a phone to the same phone.** MTP gives one connection per phone,
  and a file being sent holds it, so the phone can't be read at the same time.
  The check refuses such tracks (QFO-E109: "Copy the music to this computer
  first, then from there to the phone."). Phone to another phone works.

## Player ordering: what to check on a real phone

These behaviours could not be checked without a phone:

1. **Samsung Music, Folders view.** Does it sort by file name, by track number
   tag, or by date? With "Both", the numbered names should win either way.
2. **Samsung Music, Tracks view, sorted by "Date added".** Android's media index
   records "date added" in seconds, when the file arrives. QFO waits at least
   1 second between files on a phone so this order matches the queue.
3. **My Files (Samsung) and Files by Google.** Sorted by name, should match.
   Sorted by date modified, should match if the phone kept the dates QFO sent
   (QFO reads them back and tells you if not).
4. **Playlist.** Does Samsung Music pick up the `.m3u8` file QFO writes next
   to the tracks?

## What was tested

- `MockPhone` end-to-end (`crates/qfo-devices/tests/phone_e2e.rs`): each method
  to a phone; a phone that ignores dates (the notice and the 1-second pacing);
  one that claims to keep dates but doesn't; unplugged mid-file then resume;
  storage full; corrupt readback detected; cancel mid-file leaves nothing;
  conflicts on a phone; scan from a phone and copy to the computer; a phone
  file changed after adding is refused; hostile names from a phone (`..`,
  slashes, `C:\`, markup) made safe; busy or unplugged phones.
- App level (`src-tauri/src/app_tests.rs`): computer to phone and back, the
  phone browser with tokens only (unknown or another phone's tokens refused,
  hostile folder names refused), a locked phone, and restart and resume to a
  phone.
- Parsers: unit tests and the `mtp_dataset` fuzz target (5 million runs
  without a crash before the commit).
- Privacy guard: phone and USB code can't open sockets.
- **Not run on any real device:** the USB client (macOS/Linux) and WPD
  (Windows). Both only compile cleanly.

## 10-minute check with a Samsung Galaxy

Needs: the phone, its USB cable, a test build of QFO, and 20 tracks from one
album with track numbers in their tags.

**Getting a test build (Windows):**

1. On GitHub, open the repository's **Actions** tab, choose **Test build**
   on the left, then **Run workflow**. Pick the branch (`main` once the pull
   requests are merged) and click **Run workflow**.
2. Wait about 20 minutes for the run to go green. Open it, scroll to
   **Artifacts** and download **QFO-test-build-Windows**. You need to be
   signed in to GitHub. It is kept for 7 days.
3. Unzip it. Run `QFO_…_x64-setup.exe`. The installer is not code-signed, so
   Windows SmartScreen says "Windows protected your PC". Click **More info**,
   then **Run anyway**. `SHA256SUMS.txt` lists the files' checksums, as the
   build log shows them.

A test build is not a release: nothing is signed or published.

1. **Plug in** the phone and unlock it. QFO's sidebar should show it within
   2–4 seconds as "Galaxy … · Phone (MTP) · … free". If it says "locked or not
   set to File transfer", pull down the notifications, tap the USB notification
   and choose **File transfer**. The entry should become ready within a few
   seconds.
   - Linux: if it says "Another program is using the phone", eject the phone in
     the file manager and wait 4 seconds.
   - macOS: quit Android File Transfer or Smart Switch if they open.
2. **Browse.** Click **Add music** on the phone. Check that you can open
   Music, go back with the path at the top, and that only music and folders
   are listed. Cancel.
3. **Numbered names.** Add the 20 tracks from the computer. Arrange them in a
   non-alphabetical order (for example, reverse). Click **Send here** on the
   phone, open Music, create a folder **QFO Test 1**, choose **Send here**,
   then **Transfer** with **Numbered file names**. Wait for "verified".
4. **Ordered dates.** Same tracks and order, new folder **QFO Test 2**, method
   **Keep names, copy in order**. Note whether QFO showed a QFO-E122 notice.
5. **Both.** New folder **QFO Test 3**, method **Both** (the default).
6. **Resume.** New folder **QFO Test 4**, start a transfer, unplug the cable
   halfway, plug it back in, unlock, choose File transfer, then **Resume**.
   It should finish without duplicates or leftover partial files.
7. **Check on the phone:**
   - **Samsung Music → Folders** → each QFO Test folder: is the order the one
     you arranged? Also check Tracks sorted by date added.
   - **My Files → Internal storage → Music → QFO Test 1–4**: sort by name, then
     by date modified. Is the order right?
   - Is the playlist (`QFO Test 3.m3u8`) shown in Samsung Music's playlists?
8. **Back to the computer.** Add the tracks from **QFO Test 3** with
   **Add music**, send them to a folder on the computer, check they verify.
9. **Report:** OS, phone model and Android version; for each folder, whether
   Samsung Music and My Files show the right order; any QFO-E codes shown; and
   screenshots of anything odd. Error codes and messages never contain the
   phone's serial number.
