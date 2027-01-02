//! Hostile files (owner's security rules, January 2027): everything in a
//! music folder is data. A file is taken only if its name *and* its first
//! bytes say audio, nothing is ever unpacked, opened by the system or run,
//! and addresses found in files are never followed.
//!
//! The fixtures are harmless: a few header bytes, never a working program.
//! QFO has no downloader (`privacy_guard.rs` keeps networking out), so the
//! download rules are tested here in the form QFO can meet them: on disk.

mod common;

use common::*;
use qfo_core::audio::{sniff_bytes, AUDIO_EXTENSIONS};
use qfo_core::destfs::StdFs;
use qfo_core::error::ErrorCode;
use qfo_core::events::{NullSink, ScanIssueKind};
use qfo_core::plan::{plan, OrderMethod, Plan, PlanOptions};
use qfo_core::scan::{scan, ScanOptions, ScanReport};
use qfo_core::srcfile::{LocalSource, SourceError, SourceFs, SourceId, SourceRead};
use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions, TransferReport};
use qfo_core::QfoError;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// The start of files that are not audio, padded so size is never the
/// reason they are refused.
fn not_audio() -> Vec<(&'static str, Vec<u8>)> {
    let heads: [(&str, &[u8]); 14] = [
        ("windows-program", b"MZ\x90\x00\x03\x00\x00\x00\x04\x00"),
        ("linux-program", b"\x7fELF\x02\x01\x01\x00"),
        ("mac-program", b"\xcf\xfa\xed\xfe\x07\x00\x00\x01"),
        ("mac-universal-program", b"\xca\xfe\xba\xbe\x00\x00\x00\x02"),
        ("shell-script", b"#!/bin/sh\nexit 0\n"),
        ("batch-file", b"@echo off\r\nexit /b 0\r\n"),
        (
            "windows-shortcut",
            b"\x4c\x00\x00\x00\x01\x14\x02\x00\x00\x00\x00\x00\xc0\x00\x00\x00",
        ),
        ("zip", b"PK\x03\x04\x14\x00\x00\x00"),
        ("installer", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"),
        ("web-page", b"<!DOCTYPE html><html><body></body></html>"),
        ("pdf", b"%PDF-1.7\n"),
        ("png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"),
        ("jpeg", b"\xff\xd8\xff\xe0\x00\x10JFIF\x00"),
        ("webp", b"RIFF\x00\x10\x00\x00WEBPVP8 "),
    ];
    heads
        .into_iter()
        .map(|(what, head)| {
            let mut b = head.to_vec();
            b.resize(4096, 0);
            (what, b)
        })
        .collect()
}

fn scan_dir(dir: &Path) -> ScanReport {
    scan(&[dir.to_path_buf()], &ScanOptions::default(), &NullSink)
}

fn plan_dir(src: &Path, dest: &Path) -> Plan {
    let q = queue_from(scan_dir(src).files);
    plan(
        q.tracks(),
        dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap()
}

fn run(p: &Plan, src: &dyn SourceFs, journal: &Path) -> Result<TransferReport, QfoError> {
    TransferEngine::new().run_from(
        p,
        src,
        &StdFs,
        &TransferOptions::new(journal),
        &TransferControl::default(),
        &NullSink,
    )
}

/// Every file under `dir` with its contents.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

/// Programs, scripts, archives, pages and pictures under every audio
/// extension: reported as not audio, never listed.
#[test]
fn other_files_named_as_audio_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let mut made = 0;
    for (what, bytes) in not_audio() {
        assert_eq!(sniff_bytes(&bytes[..16]), None, "{what}");
        for ext in AUDIO_EXTENSIONS {
            fs::write(t.path().join(format!("{what}.{ext}")), &bytes).unwrap();
            made += 1;
        }
    }
    let report = scan_dir(t.path());
    assert!(report.files.is_empty(), "{:?}", report.files);
    assert_eq!(report.issue_count(), made);
    assert!(report
        .issues
        .iter()
        .all(|i| i.kind == ScanIssueKind::NotAudio));
}

/// Real audio under a name that is not an audio name is not taken either
/// (`song.mp3.exe`, `song.scr`), so QFO never writes such a name.
#[test]
fn only_audio_extensions_are_accepted() {
    // The whole list. A new entry must be a plain audio container.
    assert_eq!(
        AUDIO_EXTENSIONS,
        [
            "mp3", "flac", "m4a", "aac", "alac", "mp4", "ogg", "oga", "opus", "wav", "aif", "aiff",
            "aifc", "wma"
        ]
    );
    let t = tempfile::tempdir().unwrap();
    for name in [
        "song.mp3.exe",
        "song.mp3.lnk",
        "song.scr",
        "song.bat",
        "song.sh",
        "song.command",
        "song.desktop",
        "song.html",
        "song.zip",
        "song.mp3 .com",
        "song",
    ] {
        fs::write(t.path().join(name), fixture("mp3")).unwrap();
    }
    let report = scan_dir(t.path());
    assert!(report.files.is_empty(), "{:?}", report.files);
}

/// A track whose contents become something else after planning (same file,
/// new bytes) is refused at copy time and leaves nothing behind.
#[test]
fn a_track_turned_into_a_program_after_planning_is_not_copied() {
    for (what, bytes) in not_audio() {
        let t = tempfile::tempdir().unwrap();
        let (src, dest) = (t.path().join("src"), t.path().join("dest"));
        fs::create_dir(&dest).unwrap();
        let track = write_plain(&src, "a.mp3");
        let p = plan_dir(&src, &dest);
        assert!(!p.is_blocked());
        fs::write(&track, &bytes).unwrap();
        let e = run(&p, &LocalSource, &t.path().join("j")).unwrap_err();
        assert_eq!(e.code, ErrorCode::E101, "{what}: {e}");
        assert!(
            dir_names(&dest).is_empty(),
            "{what}: {:?}",
            dir_names(&dest)
        );
    }
}

/// A stored (uncompressed) zip with one entry called `name`.
fn zip_with(name: &str, body: &[u8]) -> Vec<u8> {
    let (n, b) = (name.len() as u16, body.len() as u32);
    let mut z = b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0".to_vec();
    z.extend([0; 4]); // CRC-32: not needed, nothing may read the entry
    z.extend(b.to_le_bytes());
    z.extend(b.to_le_bytes());
    z.extend(n.to_le_bytes());
    z.extend([0, 0]);
    z.extend(name.as_bytes());
    z.extend(body);
    let central = z.len() as u32;
    z.extend(b"PK\x01\x02\x14\0\x14\0\0\0\0\0\0\0\0\0");
    z.extend([0; 4]);
    z.extend(b.to_le_bytes());
    z.extend(b.to_le_bytes());
    z.extend(n.to_le_bytes());
    z.extend([0; 16]);
    z.extend(name.as_bytes());
    let size = z.len() as u32 - central;
    z.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    z.extend(size.to_le_bytes());
    z.extend(central.to_le_bytes());
    z.extend([0, 0]);
    z
}

/// Archives are never unpacked: after a scan and a transfer of the folder
/// they are in, no file exists that was not there, except the one track.
#[test]
fn archives_with_parent_paths_are_never_unpacked() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("music/src"), t.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    write_plain(&src, "a.mp3");
    for (i, entry) in [
        "../escaped.mp3",
        "..\\escaped.mp3",
        "/tmp/escaped.mp3",
        "a.mp3",
    ]
    .iter()
    .enumerate()
    {
        let z = zip_with(entry, fixture("mp3"));
        for ext in ["zip", "mp3", "m4a"] {
            fs::write(src.join(format!("album{i}.{ext}")), &z).unwrap();
        }
    }
    let before = snapshot(&t.path().join("music"));
    let p = plan_dir(&src, &dest);
    assert_eq!(p.files.len(), 1);
    run(&p, &LocalSource, &t.path().join("j")).unwrap();
    assert_eq!(snapshot(&t.path().join("music")), before);
    assert_eq!(dir_names(&dest), ["001 - a.mp3"]);
    assert!(dir_names(t.path())
        .iter()
        .all(|n| ["music", "dest", "j"].contains(&n.as_str())));
}

/// Files that only hold an address (playlists, internet shortcuts) are not
/// read as music and bring nothing in, by their own name or as `.mp3`.
#[test]
fn addresses_in_files_are_never_followed() {
    let t = tempfile::tempdir().unwrap();
    for (i, target) in [
        "http://127.0.0.1:9/a.mp3",
        "http://169.254.169.254/latest",
        "http://[::1]/a.mp3",
        "ftp://192.168.0.1/a.mp3",
        "file:///etc/hosts",
    ]
    .iter()
    .enumerate()
    {
        for (ext, text) in [
            ("url", format!("[InternetShortcut]\r\nURL={target}\r\n")),
            ("m3u", format!("{target}\n")),
            ("m3u8", format!("#EXTM3U\n#EXTINF:1,x\n{target}\n")),
            ("pls", format!("[playlist]\nFile1={target}\n")),
        ] {
            fs::write(t.path().join(format!("{i}.{ext}")), &text).unwrap();
            fs::write(t.path().join(format!("{i}-{ext}.mp3")), &text).unwrap();
        }
    }
    let report = scan_dir(t.path());
    assert!(report.files.is_empty(), "{:?}", report.files);
}

/// A source that says it is as long as the real file and then never ends.
struct Endless {
    served: Arc<AtomicU64>,
}

struct EndlessFile {
    len: u64,
    pos: usize,
    served: Arc<AtomicU64>,
}

/// Far more than QFO may read; the stream ends here so that a regression
/// fails the test instead of filling the disk.
const ENDLESS_LIMIT: u64 = 64 * 1024 * 1024;

impl Read for EndlessFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.served.load(Ordering::Relaxed) >= ENDLESS_LIMIT {
            return Ok(0);
        }
        let mp3 = fixture("mp3");
        for (i, b) in buf.iter_mut().enumerate() {
            *b = mp3.get(self.pos + i).copied().unwrap_or(0);
        }
        self.pos += buf.len();
        self.served.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(buf.len())
    }
}

impl SourceRead for EndlessFile {
    fn size(&self) -> u64 {
        self.len
    }
    fn rewind(&mut self) -> io::Result<()> {
        self.pos = 0;
        Ok(())
    }
    fn changed(&self) -> io::Result<bool> {
        Ok(false)
    }
}

impl SourceFs for Endless {
    fn open(&self, path: &Path, _: Option<&SourceId>) -> Result<Box<dyn SourceRead>, SourceError> {
        Ok(Box::new(EndlessFile {
            len: fs::metadata(path)?.len(),
            pos: 0,
            served: Arc::clone(&self.served),
        }))
    }
}

/// An endless source is given up on soon after its announced size, and no
/// file (finished or partial) stays in the destination.
#[test]
fn an_endless_source_is_cut_off() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    write_plain(&src, "a.mp3");
    let p = plan_dir(&src, &dest);
    let served = Arc::new(AtomicU64::new(0));
    let source = Endless {
        served: Arc::clone(&served),
    };
    let result = run(&p, &source, &t.path().join("j"));
    let served = served.load(Ordering::Relaxed);
    assert!(result.is_err(), "{result:?}");
    assert!(served < ENDLESS_LIMIT / 2, "read {served} bytes");
    assert!(dir_names(&dest).is_empty(), "{:?}", dir_names(&dest));
}

/// A file that claims to be 4 TiB (a sparse file: it takes no space) is
/// scanned in a moment and blocks the plan for lack of space; nothing is
/// reserved or written.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_huge_claimed_size_is_refused_before_writing() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    for ext in ["mp3", "flac", "ogg", "opus", "m4a", "wav", "aiff"] {
        let track = write_plain(&src, &format!("a.{ext}"));
        let f = fs::OpenOptions::new().append(true).open(&track).unwrap();
        f.set_len(4 << 40).expect("a sparse file");
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (s, d) = (src.clone(), dest.clone());
    std::thread::spawn(move || {
        let _ = tx.send(plan_dir(&s, &d));
    });
    let p = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the scan reads only a bounded part of a huge file");
    assert_eq!(p.files.len(), 7);
    assert!(
        p.issues.iter().any(|i| i.code == ErrorCode::E104),
        "{:?}",
        p.issues
    );
    assert!(p.is_blocked());
    assert!(run(&p, &LocalSource, &t.path().join("j")).is_err());
    assert!(dir_names(&dest).is_empty());
}

/// The limit on reading does not cost a long, honest file its tags or its
/// duration: an AAC file (read frame by frame) of 100,000 frames.
#[test]
fn a_long_ordinary_file_keeps_its_duration() {
    const FRAME: usize = 400;
    let mut frame = vec![0x21u8; FRAME];
    let len = FRAME as u32;
    frame[..7].copy_from_slice(&[
        0xFF,
        0xF1,
        0x50,
        0x80 | (len >> 11) as u8,
        (len >> 3) as u8,
        ((len & 7) as u8) << 5 | 0x1F,
        0xFC,
    ]);
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("long.aac"), frame.repeat(100_000)).unwrap();
    let report = scan_dir(t.path());
    assert_eq!(report.issue_count(), 0, "{:?}", report.issues);
    let ms = report.files[0].tags.duration_ms.unwrap_or(0);
    assert!(ms > 30 * 60 * 1000, "{ms} ms");
}

/// What one huge file costs to scan, counted by the system, stays near the
/// budget; and its tags, which are at the start, are still found.
#[cfg(target_os = "linux")]
#[test]
fn a_huge_file_costs_little_reading_and_keeps_its_tags() {
    let read_so_far = || -> u64 {
        let io = fs::read_to_string("/proc/thread-self/io").unwrap();
        let line = io.lines().find_map(|l| l.strip_prefix("rchar: "));
        line.unwrap().parse().unwrap()
    };
    let t = tempfile::tempdir().unwrap();
    let track = write_track(
        t.path(),
        "a.mp3",
        &spec("Artist", "Album", None, Some(3), "Title"),
    );
    let f = fs::OpenOptions::new().append(true).open(&track).unwrap();
    f.set_len(4 << 40).expect("a sparse file");
    let before = read_so_far();
    let report = scan_dir(t.path());
    let cost = read_so_far() - before;
    assert!(
        cost < 2 * qfo_core::tags::TAG_READ_BUDGET,
        "{cost} bytes read"
    );
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].tags.title.as_deref(), Some("Title"));
}

/// Copies are plain data: an executable bit on the source is not carried
/// over.
#[cfg(unix)]
#[test]
fn copies_are_never_executable() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    let track = write_plain(&src, "a.mp3");
    fs::set_permissions(&track, fs::Permissions::from_mode(0o4755)).unwrap();
    let p = plan_dir(&src, &dest);
    run(&p, &LocalSource, &t.path().join("j")).unwrap();
    let mode = fs::metadata(dest.join("001 - a.mp3"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7111, 0, "mode {mode:o}");
}

/// A cover picture of `claimed` x `claimed` pixels and `bytes` bytes.
fn mp3_with_cover(claimed: u32, bytes: usize) -> Vec<u8> {
    let mut apic = b"\0image/png\0\x03\0\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    apic.extend(claimed.to_be_bytes());
    apic.extend(claimed.to_be_bytes());
    apic.extend([8, 6, 0, 0, 0]);
    apic.resize(bytes, 0);
    let syncsafe =
        |n: usize| -> [u8; 4] { [21, 14, 7, 0].map(|shift| ((n >> shift) & 0x7F) as u8) };
    let mut frames = b"APIC".to_vec();
    frames.extend(syncsafe(apic.len()));
    frames.extend([0, 0]);
    frames.extend(apic);
    frames.extend(b"TIT2\0\0\0\x05\0\0\x03Name");
    let mut out = b"ID3\x04\0\0".to_vec();
    out.extend(syncsafe(frames.len()));
    out.extend(frames);
    out.extend(fixture("mp3"));
    out
}

/// An oversized cover picture is never decoded or written out as a file;
/// the track itself stays usable and is copied byte for byte.
#[test]
fn oversized_covers_are_ignored() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir(&dest).unwrap();
    for (i, bytes) in [1_000, 8 * 1024 * 1024, 40 * 1024 * 1024]
        .into_iter()
        .enumerate()
    {
        let mut f = fs::File::create(src.join(format!("{i}.mp3"))).unwrap();
        f.write_all(&mp3_with_cover(60_000, bytes)).unwrap();
    }
    let before = snapshot(&src);
    let p = plan_dir(&src, &dest);
    assert_eq!(p.files.len(), 3);
    run(&p, &LocalSource, &t.path().join("j")).unwrap();
    assert_eq!(snapshot(&src), before);
    let copied = snapshot(&dest);
    assert_eq!(copied.len(), 3, "{:?}", dir_names(&dest));
    for ((_, a), (_, b)) in before.iter().zip(&copied) {
        assert!(a == b, "a copy differs from its source");
    }
}
