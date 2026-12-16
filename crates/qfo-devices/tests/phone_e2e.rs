//! End-to-end tests of phones as transfer sources and destinations.
//!
//! These run against `MockPhone` only (an in-memory phone with fault
//! injection): no real phone is attached in CI. What they prove is QFO's
//! own behaviour (order, verification, resume, clean-up, name safety); how
//! real phones and players behave is checked by hand (docs/DEVICES.md).

use qfo_core::destfs::{DestFs, StdFs};
use qfo_core::error::ErrorCode;
use qfo_core::events::{Event, NullSink, VecSink};
use qfo_core::journal::Journal;
use qfo_core::phonepath::PhonePath;
use qfo_core::plan::{plan_from, OrderMethod, PlanOptions, Severity};
use qfo_core::queue::{NewTrack, Queue, Track};
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::srcfile::LocalSource;
use qfo_core::transfer::{ConflictPolicy, TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
use qfo_devices::phone::fs::{scan_phone, MixedSource, PhoneFs};
use qfo_devices::phone::mock::{ListingOrder, MockFaults, MockPhone};
use qfo_devices::phone::PhoneBackend;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TINY_MP3: &[u8] = include_bytes!("../../qfo-core/tests/fixtures/tiny.mp3");
const STORAGE: &str = "00010001";

/// An ID3v2.3 tag with title, artist, album and track, then a tiny MP3.
fn tagged_mp3(title: &str, artist: &str, album: &str, track: u32) -> Vec<u8> {
    let mut frames = Vec::new();
    for (id, text) in [
        (b"TIT2", title.to_string()),
        (b"TPE1", artist.to_string()),
        (b"TALB", album.to_string()),
        (b"TRCK", track.to_string()),
    ] {
        frames.extend_from_slice(id);
        frames.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
        frames.extend_from_slice(&[0, 0, 0]);
        frames.extend_from_slice(text.as_bytes());
    }
    let n = frames.len() as u32;
    let mut out = b"ID3\x03\x00\x00".to_vec();
    out.extend_from_slice(&[
        ((n >> 21) & 0x7f) as u8,
        ((n >> 14) & 0x7f) as u8,
        ((n >> 7) & 0x7f) as u8,
        (n & 0x7f) as u8,
    ]);
    out.extend_from_slice(&frames);
    out.extend_from_slice(TINY_MP3);
    out
}

/// A tiny MP3 whose contents are unique to `name` (`pad` extra bytes).
fn mp3(name: &str, pad: usize) -> Vec<u8> {
    let mut v = TINY_MP3.to_vec();
    v.extend(name.bytes().cycle().take(pad.max(name.len())));
    v
}

fn phone() -> (Arc<MockPhone>, String) {
    let m = Arc::new(MockPhone::new());
    let key = m.add_galaxy();
    (m, key)
}

fn folder(key: &str, parts: &[&str]) -> PathBuf {
    let mut p = PhonePath::storage_root(key, STORAGE).unwrap();
    for part in parts {
        p = p.join(part).unwrap();
    }
    p.to_path()
}

fn local_queue(dir: &Path, n: usize, pad: usize) -> Queue {
    std::fs::create_dir_all(dir).unwrap();
    for i in 0..n {
        let name = format!("Track {i:02}.mp3");
        std::fs::write(dir.join(&name), mp3(&name, pad)).unwrap();
    }
    let report = scan(&[dir.to_path_buf()], &ScanOptions::default(), &NullSink);
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(NewTrack::from).collect());
    // Reverse the scan order, so queue order is not name order.
    let mut ids = q.ids();
    ids.reverse();
    q.reorder(&ids);
    q
}

fn tracks(q: &Queue) -> Vec<Track> {
    q.tracks().to_vec()
}

fn dest_fs(m: &Arc<MockPhone>, key: &str) -> PhoneFs {
    PhoneFs::for_destination(Arc::clone(m) as Arc<dyn PhoneBackend>, key).unwrap()
}

fn plan_opts(method: OrderMethod, journal: &Path) -> PlanOptions {
    let mut o = PlanOptions::new(method);
    o.journal_dir = Some(journal.to_path_buf());
    o
}

/// A queue of local files sent to the phone with every order method, with
/// the phone listing folders in an order of its own: the files arrive one
/// at a time in queue order, read back equal, and their names and dates
/// follow the queue.
#[test]
fn transfer_to_phone_with_each_method() {
    for (method, listing) in [
        (OrderMethod::NumberedPrefix, ListingOrder::Name),
        (OrderMethod::SequentialTimestamps, ListingOrder::NewestFirst),
        (OrderMethod::Both, ListingOrder::Reversed),
    ] {
        let t = tempfile::tempdir().unwrap();
        let (m, key) = phone();
        m.set_faults(
            &key,
            MockFaults {
                listing,
                ..MockFaults::default()
            },
        );
        m.mkdirs(&key, STORAGE, "Music/Road Trip");
        let q = local_queue(&t.path().join("src"), 6, 300);
        let fs = dest_fs(&m, &key);
        let dest = folder(&key, &["Music", "Road Trip"]);
        let p = plan_from(
            &tracks(&q),
            &dest,
            &plan_opts(method, &t.path().join("j")),
            &LocalSource,
            &fs,
        )
        .unwrap();
        assert!(!p.is_blocked(), "{method:?}: {:?}", p.issues);
        assert_eq!(p.fs.name, "MTP");
        let rep = TransferEngine::new()
            .run_from(
                &p,
                &LocalSource,
                &fs,
                &TransferOptions::new(t.path().join("j")),
                &TransferControl::default(),
                &NullSink,
            )
            .unwrap();
        assert_eq!(rep.copied, 6, "{method:?}");
        let mut on_phone = m.files(&key, STORAGE, "Music/Road Trip");
        // Arrival order (date added) is queue order.
        on_phone.sort_by_key(|f| f.added);
        let names: Vec<&str> = on_phone.iter().map(|f| f.name.as_str()).collect();
        let planned: Vec<&str> = p.files.iter().map(|f| f.dest_name.as_str()).collect();
        assert_eq!(names, planned, "{method:?}");
        for (f, pf) in on_phone.iter().zip(&p.files) {
            assert!(f.complete);
            assert_eq!(f.data, std::fs::read(&pf.source).unwrap());
        }
        if method.renames() {
            assert!(names[0].starts_with("001 - Track 05"), "{names:?}");
        } else {
            assert_eq!(names[0], "Track 05.mp3");
        }
        if method.sets_times() {
            for w in on_phone.windows(2) {
                assert!(w[0].modified < w[1].modified, "{method:?}");
            }
        }
        let v = verify_destination(&rep.journal, &fs);
        assert!(v.ok(), "{method:?}: {:?}", v.problems);
        assert_eq!(v.read_from_device, 6);
    }
}

/// A phone that ignores the dates QFO sends: sequential timestamps alone
/// are refused; with Both the plan warns, and the files are written far
/// enough apart that the phone's own dates follow the order.
#[test]
fn phone_that_ignores_dates() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.set_faults(
        &key,
        MockFaults {
            ignore_mtime: true,
            ..MockFaults::default()
        },
    );
    m.mkdirs(&key, STORAGE, "Music");
    let q = local_queue(&t.path().join("src"), 3, 50);
    let fs = dest_fs(&m, &key);
    assert!(!fs.caps().set_times);
    let dest = folder(&key, &["Music"]);
    let j = t.path().join("j");
    let only_times = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::SequentialTimestamps, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    assert!(only_times.is_blocked());
    assert!(only_times.errors().any(|i| i.code == ErrorCode::E122));
    let both = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::Both, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    assert!(!both.is_blocked());
    assert!(both
        .issues
        .iter()
        .any(|i| i.code == ErrorCode::E122 && i.severity == Severity::Warning));
    let start = Instant::now();
    let rep = TransferEngine::new()
        .run_from(
            &both,
            &LocalSource,
            &fs,
            &TransferOptions::new(&j),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(rep.copied, 3);
    // Two gaps of at least the 2-second step.
    assert!(start.elapsed() >= Duration::from_secs(4));
    let mut files = m.files(&key, STORAGE, "Music");
    files.sort_by_key(|f| f.added);
    for w in files.windows(2) {
        let gap = w[1].modified.duration_since(w[0].modified).unwrap();
        assert!(gap >= Duration::from_secs(2), "{gap:?}");
    }
    assert!(verify_destination(&rep.journal, &fs).ok());
}

/// A phone that accepts dates but quietly keeps its own: QFO notices,
/// says so once, and spaces the remaining files in time.
#[test]
fn phone_that_pretends_to_keep_dates() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.set_faults(
        &key,
        MockFaults {
            lie_about_mtime: true,
            ..MockFaults::default()
        },
    );
    m.mkdirs(&key, STORAGE, "Music");
    let q = local_queue(&t.path().join("src"), 3, 50);
    let fs = dest_fs(&m, &key);
    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &plan_opts(OrderMethod::Both, &t.path().join("j")),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let sink = VecSink::new();
    let rep = TransferEngine::new()
        .run_from(
            &p,
            &LocalSource,
            &fs,
            &TransferOptions::new(t.path().join("j")),
            &TransferControl::default(),
            &sink,
        )
        .unwrap();
    assert_eq!(rep.copied, 3);
    let notices = sink
        .events()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                Event::Notice {
                    code: ErrorCode::E122,
                    ..
                }
            )
        })
        .count();
    assert_eq!(notices, 1);
    let mut files = m.files(&key, STORAGE, "Music");
    files.sort_by_key(|f| f.added);
    for w in files.windows(2) {
        assert!(w[0].modified < w[1].modified);
    }
}

/// The phone is unplugged in the middle of the third file, with the
/// partial file left behind; after plugging it in again (the phone
/// numbers its objects anew), the transfer resumes, removes the partial
/// file and finishes. The journal names the phone by its key only.
#[test]
fn disconnect_mid_transfer_and_resume() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    let q = local_queue(&t.path().join("src"), 5, 20_000);
    let size = std::fs::metadata(&tracks(&q)[0].path).unwrap().len();
    m.set_faults(
        &key,
        MockFaults {
            disconnect_after_bytes: Some(2 * size + size / 2),
            keep_partial_on_disconnect: true,
            ..MockFaults::default()
        },
    );
    let j = t.path().join("j");
    let dest = folder(&key, &["Music"]);
    let fs = dest_fs(&m, &key);
    let p = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::Both, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let mut o = TransferOptions::new(&j);
    o.chunk_size = 4096;
    let err = TransferEngine::new()
        .run_from(
            &p,
            &LocalSource,
            &fs,
            &o,
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E103, "{err}");
    assert_eq!(err.file_index, Some(2));
    m.reconnect(&key);
    let partial = m.files(&key, STORAGE, "Music");
    assert_eq!(partial.len(), 3);
    assert!(partial.iter().any(|f| !f.complete));

    // Resume with a fresh PhoneFs (new connection).
    let fs = dest_fs(&m, &key);
    let p2 = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::Both, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    assert_eq!(p2.resume.map(|r| r.done), Some(2));
    let sink = VecSink::new();
    let rep = TransferEngine::new()
        .run_from(
            &p2,
            &LocalSource,
            &fs,
            &o,
            &TransferControl::default(),
            &sink,
        )
        .unwrap();
    assert_eq!(rep.resumed_from, 2);
    assert!(sink
        .events()
        .iter()
        .any(|e| matches!(e, Event::PartCleanedUp { .. })));
    let mut files = m.files(&key, STORAGE, "Music");
    assert_eq!(files.len(), 5);
    files.sort_by_key(|f| f.added);
    assert!(files.iter().all(|f| f.complete));
    let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
    let mut planned: Vec<String> = p.files.iter().map(|f| f.dest_name.clone()).collect();
    // The third file arrived last (after the resume), the rest in order.
    let third = planned.remove(2);
    planned.push(third);
    let mut sorted_names = names.clone();
    sorted_names.sort();
    let mut sorted_planned = planned.clone();
    sorted_planned.sort();
    assert_eq!(sorted_names, sorted_planned);
    assert!(verify_destination(&rep.journal, &fs).ok());

    // The journal identifies the phone by its key, never its serial.
    for f in std::fs::read_dir(&j).unwrap() {
        let text = std::fs::read_to_string(f.unwrap().path()).unwrap_or_default();
        assert!(!text.contains("MOCKSERIAL01"));
    }
    let journal = Journal::load_for(&j, &dest).unwrap().unwrap();
    assert!(journal.completed);
    assert!(journal.dest_dir.to_string_lossy().contains(&key));
}

/// A storage that is too small is caught by the plan; one that fills up
/// mid-transfer stops cleanly with no partial file and earlier files intact.
#[test]
fn storage_full() {
    let t = tempfile::tempdir().unwrap();
    let m = Arc::new(MockPhone::new());
    let mut spec = qfo_devices::phone::mock::MockSpec::galaxy();
    spec.storages[0].2 = 1_000_000; // 1 MB
    let key = m.add(spec);
    m.mkdirs(&key, STORAGE, "Music");
    let q = local_queue(&t.path().join("src"), 4, 10_000);
    let fs = dest_fs(&m, &key);
    let dest = folder(&key, &["Music"]);
    let j = t.path().join("j");
    let p = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::NumberedPrefix, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    // 16 MB margin: blocked.
    assert!(p.errors().any(|i| i.code == ErrorCode::E104));

    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    let size = std::fs::metadata(&tracks(&q)[0].path).unwrap().len();
    m.set_faults(
        &key,
        MockFaults {
            full_after_bytes: Some(size + size / 3),
            ..MockFaults::default()
        },
    );
    let fs = dest_fs(&m, &key);
    let dest = folder(&key, &["Music"]);
    let p = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::NumberedPrefix, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let mut o = TransferOptions::new(&j);
    o.chunk_size = 4096;
    let err = TransferEngine::new()
        .run_from(
            &p,
            &LocalSource,
            &fs,
            &o,
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E104, "{err}");
    let files = m.files(&key, STORAGE, "Music");
    assert_eq!(files.len(), 1, "only the finished first file");
    assert!(files[0].complete);
    assert_eq!(files[0].name, p.files[0].dest_name);
}

/// A phone that returns different bytes than it was sent is caught, and
/// the bad copy is deleted.
#[test]
fn readback_corruption_is_detected() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    m.set_faults(
        &key,
        MockFaults {
            corrupt_reads_of: Some("Track 03".into()),
            ..MockFaults::default()
        },
    );
    let q = local_queue(&t.path().join("src"), 4, 100);
    let fs = dest_fs(&m, &key);
    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &plan_opts(OrderMethod::NumberedPrefix, &t.path().join("j")),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let err = TransferEngine::new()
        .run_from(
            &p,
            &LocalSource,
            &fs,
            &TransferOptions::new(t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E108);
    let names: Vec<String> = m
        .files(&key, STORAGE, "Music")
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert!(!names.iter().any(|n| n.contains("Track 03")), "{names:?}");
}

/// Cancelling in the middle of a file on a phone leaves no partial file.
#[test]
fn cancel_mid_file_leaves_nothing_behind() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    m.set_faults(
        &key,
        MockFaults {
            write_delay: Some(Duration::from_millis(20)),
            ..MockFaults::default()
        },
    );
    let q = local_queue(&t.path().join("src"), 2, 200_000);
    let fs = dest_fs(&m, &key);
    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &plan_opts(OrderMethod::NumberedPrefix, &t.path().join("j")),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let control = Arc::new(TransferControl::default());
    let c = Arc::clone(&control);
    let mk = Arc::clone(&m);
    let k = key.clone();
    let stopper = std::thread::spawn(move || {
        while mk.uploaded(&k) < 20_000 {
            std::thread::sleep(Duration::from_millis(5));
        }
        c.cancel();
    });
    let mut o = TransferOptions::new(t.path().join("j"));
    o.chunk_size = 4096;
    let err = TransferEngine::new()
        .run_from(&p, &LocalSource, &fs, &o, &control, &NullSink)
        .unwrap_err();
    stopper.join().unwrap();
    assert_eq!(err.code, ErrorCode::E111);
    assert!(m.files(&key, STORAGE, "Music").is_empty());
}

/// Same names already on the phone: keep both writes "name (2)", replace
/// deletes the old file and writes the new one.
#[test]
fn conflicts_on_a_phone() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.put(&key, STORAGE, "Music", "Track 00.mp3", b"old bytes");
    let q = local_queue(&t.path().join("src"), 2, 10);
    let fs = dest_fs(&m, &key);
    let dest = folder(&key, &["Music"]);
    for (policy, expect) in [
        (
            ConflictPolicy::KeepBoth,
            vec!["Track 00 (2).mp3", "Track 00.mp3", "Track 01.mp3"],
        ),
        (
            ConflictPolicy::Replace,
            vec!["Track 00.mp3", "Track 01.mp3"],
        ),
    ] {
        m.remove(&key, STORAGE, "Music", "Track 00 (2).mp3");
        m.remove(&key, STORAGE, "Music", "Track 01.mp3");
        let j = t.path().join(format!("j{policy:?}"));
        let fs = PhoneFs::for_destination(Arc::clone(&m) as Arc<dyn PhoneBackend>, &key).unwrap();
        let p = plan_from(
            &tracks(&q),
            &dest,
            &plan_opts(OrderMethod::SequentialTimestamps, &j),
            &LocalSource,
            &fs,
        )
        .unwrap();
        let mut o = TransferOptions::new(&j);
        o.conflict = policy;
        TransferEngine::new()
            .run_from(
                &p,
                &LocalSource,
                &fs,
                &o,
                &TransferControl::default(),
                &NullSink,
            )
            .unwrap();
        let mut names: Vec<String> = m
            .files(&key, STORAGE, "Music")
            .into_iter()
            .map(|f| f.name)
            .collect();
        names.sort();
        assert_eq!(names, expect, "{policy:?}");
        if policy == ConflictPolicy::Replace {
            let f = m
                .files(&key, STORAGE, "Music")
                .into_iter()
                .find(|f| f.name == "Track 00.mp3")
                .unwrap();
            assert_ne!(f.data, b"old bytes");
        }
    }
    let _ = fs;
}

/// Music on a phone copied to this computer (and so to a USB stick: a
/// stick is a folder on this computer): tags are read from the phone,
/// the files arrive whole and verified.
#[test]
fn scan_from_phone_and_copy_to_computer() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    for (i, title) in ["Neon Harbour", "Slow Satellites", "Gravel and Gold"]
        .iter()
        .enumerate()
    {
        m.put(
            &key,
            STORAGE,
            "Music/Coastline Radio",
            &format!("{title}.mp3"),
            &tagged_mp3(title, "The Paper Lanterns", "Coastline Radio", i as u32 + 1),
        );
    }
    m.put(
        &key,
        STORAGE,
        "Music/Coastline Radio",
        "cover.jpg",
        b"\xFF\xD8\xFF",
    );
    m.set_faults(
        &key,
        MockFaults {
            listing: ListingOrder::Reversed,
            ..MockFaults::default()
        },
    );
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let report = scan_phone(
        &pfs,
        &[folder(&key, &["Music"])],
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(report.files.len(), 3, "{:?}", report.issues);
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(NewTrack::from).collect());
    q.sort(qfo_core::sort::SortOptions::default());
    let titles: Vec<String> = q
        .tracks()
        .iter()
        .map(|t| t.tags.title.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        titles,
        ["Neon Harbour", "Slow Satellites", "Gravel and Gold"]
    );

    let dest = t.path().join("USB STICK/Music");
    std::fs::create_dir_all(&dest).unwrap();
    let src = MixedSource {
        phone: Some(pfs.clone()),
    };
    let j = t.path().join("j");
    let p = plan_from(
        &tracks(&q),
        &dest,
        &plan_opts(OrderMethod::Both, &j),
        &src,
        &StdFs,
    )
    .unwrap();
    assert!(!p.is_blocked(), "{:?}", p.issues);
    let rep = TransferEngine::new()
        .run_from(
            &p,
            &src,
            &StdFs,
            &TransferOptions::new(&j),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(rep.copied, 3);
    let on_phone = m.files(&key, STORAGE, "Music/Coastline Radio");
    for f in &p.files {
        let got = std::fs::read(dest.join(&f.dest_name)).unwrap();
        assert!(on_phone.iter().any(|o| o.data == got));
    }
    assert!(verify_destination(&rep.journal, &StdFs).ok());
    assert!(
        p.files[0].dest_name.starts_with("001 - Neon Harbour"),
        "{}",
        p.files[0].dest_name
    );
}

/// A file on a phone that changed after it was added (another size) is
/// refused as "replaced", like a swapped file on a drive.
#[test]
fn a_phone_file_changed_after_adding_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.put(&key, STORAGE, "Music", "a.mp3", &mp3("a", 10));
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let report = scan_phone(
        &pfs,
        &[folder(&key, &["Music"])],
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(report.files.len(), 1);
    m.remove(&key, STORAGE, "Music", "a.mp3");
    m.put(&key, STORAGE, "Music", "a.mp3", &mp3("a", 500));
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(NewTrack::from).collect());
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let src = MixedSource { phone: Some(pfs) };
    let dest = t.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    let p = plan_from(
        &tracks(&q),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &src,
        &StdFs,
    )
    .unwrap();
    assert!(
        p.errors().any(|i| i.code == ErrorCode::E101),
        "{:?}",
        p.issues
    );
}

/// Hostile names on a phone: names with separators or ".." are never
/// used (reported instead); reserved names, control and bidi characters
/// and 600-character names are made safe when copied to this computer,
/// and nothing is written outside the chosen folder.
#[test]
fn hostile_names_from_a_phone_are_made_safe() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    let long = format!("{}.mp3", "x".repeat(600));
    let hostile = [
        "../../etc/passwd.mp3",
        "..\\..\\Windows\\win.mp3",
        "/abs.mp3",
        "C:\\x.mp3",
        "CON.mp3",
        "nul.mp3",
        "lpt1 .mp3",
        "bell\u{7}\u{1b}[31m.mp3",
        "evil\u{202E}3pm.exe.mp3",
        "zero\u{200B}width.mp3",
        "line\nbreak.mp3",
        " .mp3",
        "a:b*c?.mp3",
        "<b>bold</b>.mp3",
        "' OR 1=1 --.mp3",
        "%s%s%s.mp3",
        long.as_str(),
        "日本語の歌.mp3",
        "🎵.mp3",
    ];
    for (i, n) in hostile.iter().enumerate() {
        m.put(&key, STORAGE, "Music", n, &mp3(&format!("{i}"), 64));
    }
    // A hostile folder name too.
    m.put(&key, STORAGE, "Music/..", "inside.mp3", &mp3("inside", 64));
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let report = scan_phone(
        &pfs,
        &[folder(&key, &["Music"])],
        &ScanOptions::default(),
        &NullSink,
    );
    // Separators and ".." are not usable (four files, "<b>bold</b>" with
    // its '/', and the folder ".."); everything else is.
    let unusable = report
        .issues
        .iter()
        .filter(|i| {
            i.detail
                .as_deref()
                .is_some_and(|d| d.contains("cannot use"))
        })
        .count();
    assert_eq!(unusable, 6, "{:?}", report.issues);
    assert_eq!(report.files.len(), hostile.len() - 5, "{:?}", report.issues);
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(NewTrack::from).collect());
    let src = MixedSource {
        phone: Some(PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>)),
    };
    for method in [
        OrderMethod::NumberedPrefix,
        OrderMethod::SequentialTimestamps,
    ] {
        let dest = t.path().join(format!("out-{method:?}"));
        std::fs::create_dir_all(&dest).unwrap();
        let j = t.path().join(format!("j-{method:?}"));
        let p = plan_from(&tracks(&q), &dest, &plan_opts(method, &j), &src, &StdFs).unwrap();
        assert!(!p.is_blocked(), "{:?}", p.issues);
        let rep = TransferEngine::new()
            .run_from(
                &p,
                &src,
                &StdFs,
                &TransferOptions::new(&j),
                &TransferControl::default(),
                &NullSink,
            )
            .unwrap();
        assert_eq!(rep.copied, q.len());
        let written: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap())
            .collect();
        assert_eq!(written.len(), q.len());
        for e in written {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(qfo_core::naming::is_safe_name(&name), "{name:?}");
            assert!(name.len() <= 255 && name.encode_utf16().count() <= 255);
            assert!(!name.contains(['\u{202E}', '\u{7}', '\n', '/', '\\']));
            let stem = name.split('.').next().unwrap().trim().to_ascii_uppercase();
            assert!(!["CON", "NUL", "LPT1"].contains(&stem.as_str()), "{name}");
            assert!(e.path().parent().unwrap() == dest);
        }
        assert!(verify_destination(&rep.journal, &StdFs).ok());
    }
    // Nothing escaped the temporary folder.
    assert!(!t.path().join("../etc").join("passwd.mp3").exists());
}

/// A phone unplugged before the transfer starts, and an unusable phone
/// (busy, locked): clear errors, nothing written.
#[test]
fn unplugged_or_busy_phones() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    let q = local_queue(&t.path().join("src"), 1, 10);
    let fs = dest_fs(&m, &key);
    let dest = folder(&key, &["Music"]);
    let p = plan_from(
        &tracks(&q),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &LocalSource,
        &fs,
    )
    .unwrap();
    m.disconnect(&key);
    let err = TransferEngine::new()
        .run_from(
            &p,
            &LocalSource,
            &fs,
            &TransferOptions::new(t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E103);
    let err = plan_from(
        &tracks(&q),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &LocalSource,
        &fs,
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::E103);
    m.reconnect(&key);
    m.set_state(&key, qfo_devices::phone::PhoneState::Busy);
    let devices = m.devices();
    assert_eq!(devices[0].state, qfo_devices::phone::PhoneState::Busy);
    assert!(devices[0].storages.is_empty());
    assert!(PhoneFs::for_destination(Arc::clone(&m) as Arc<dyn PhoneBackend>, &key).is_err());
}

/// A file on a phone cannot be copied to the same phone: the file being
/// sent holds the phone's only connection, so reading its source would
/// wait for itself (R-H1: ten minutes on a real phone, then zeros). The
/// plan refuses it, and the engine never tries.
#[test]
fn copying_from_a_phone_to_the_same_phone_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.put(&key, STORAGE, "Download", "a.mp3", &mp3("a", 2000));
    m.mkdirs(&key, STORAGE, "Music");
    let other = m.add(qfo_devices::phone::mock::MockSpec {
        key: qfo_core::phonepath::device_key("Google", "Pixel 8", "OTHER"),
        ..qfo_devices::phone::mock::MockSpec::galaxy()
    });
    m.mkdirs(&other, STORAGE, "Music");
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let report = scan_phone(
        &pfs,
        &[folder(&key, &["Download"])],
        &ScanOptions::default(),
        &NullSink,
    );
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(NewTrack::from).collect());
    let src = MixedSource { phone: Some(pfs) };
    let j = t.path().join("j");
    let opts = plan_opts(OrderMethod::NumberedPrefix, &j);

    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &opts,
        &src,
        &dest_fs(&m, &key),
    )
    .unwrap();
    assert!(p.is_blocked());
    let it = p.issues.iter().find(|i| i.code == ErrorCode::E109).unwrap();
    assert!(it.fix().contains("computer first"), "{}", it.fix());

    // The engine refuses a blocked plan; and even with the check taken
    // away, it never starts such a file.
    let mut forced = p.clone();
    forced.issues.clear();
    let started = Instant::now();
    let e = TransferEngine::new()
        .run_from(
            &forced,
            &src,
            &dest_fs(&m, &key),
            &TransferOptions::new(&j),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::E109, "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(m.files(&key, STORAGE, "Music").is_empty());

    // Another phone is fine.
    let p = plan_from(
        &tracks(&q),
        &folder(&other, &["Music"]),
        &opts,
        &src,
        &dest_fs(&m, &other),
    )
    .unwrap();
    assert!(!p.is_blocked(), "{:?}", p.issues);
    let rep = TransferEngine::new()
        .run_from(
            &p,
            &src,
            &dest_fs(&m, &other),
            &TransferOptions::new(t.path().join("j2")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(rep.copied, 1);
}

/// Replaces "Music/a.mp3" on a phone (whose copy holds `USER-ORIGINAL`)
/// with a bigger local file, with `faults` set after planning; returns
/// the result and what "Music" holds then (name, whether it is the
/// original, whether it is the new file).
type Replaced = (
    Result<qfo_core::transfer::TransferReport, qfo_core::error::QfoError>,
    Vec<(String, bool, bool)>,
    Vec<String>,
);

fn replace_on_phone(faults: MockFaults) -> Replaced {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    let mut orig = TINY_MP3.to_vec();
    orig.extend_from_slice(b"USER-ORIGINAL");
    m.put(&key, STORAGE, "Music", "a.mp3", &orig);
    let src = t.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let mut new = TINY_MP3.to_vec();
    new.extend(std::iter::repeat_n(7u8, 100_000));
    std::fs::write(src.join("a.mp3"), &new).unwrap();
    let r = scan(&[src], &ScanOptions::default(), &NullSink);
    let mut q = Queue::new();
    q.push(r.files.into_iter().map(NewTrack::from).collect());
    let no_rename = faults.no_rename;
    m.set_faults(
        &key,
        MockFaults {
            no_rename,
            ..MockFaults::default()
        },
    );
    let fs = dest_fs(&m, &key);
    let j = t.path().join("j");
    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &plan_opts(OrderMethod::SequentialTimestamps, &j),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let fixes = p.issues.iter().map(|i| i.fix().to_string()).collect();
    m.set_faults(&key, faults);
    let mut o = TransferOptions::new(&j);
    o.conflict = ConflictPolicy::Replace;
    let res = TransferEngine::new().run_from(
        &p,
        &LocalSource,
        &fs,
        &o,
        &TransferControl::default(),
        &NullSink,
    );
    m.reconnect(&key);
    let mut files: Vec<(String, bool, bool)> = m
        .files(&key, STORAGE, "Music")
        .into_iter()
        .map(|f| (f.name, f.data == orig, f.data == new))
        .collect();
    files.sort();
    (res, files, fixes)
}

/// R-M4 / S-M2: Replace on a phone used to delete the old file before
/// sending the new one, so a full phone, a pulled cable or a cancel lost
/// it. The new file is now sent under a temporary name, verified, and
/// only then takes the old one's name.
#[test]
fn replacing_a_file_on_a_phone_never_loses_the_old_one() {
    // It works.
    let (res, files, _) = replace_on_phone(MockFaults::default());
    assert_eq!(res.unwrap().copied, 1);
    assert_eq!(files, [("a.mp3".to_string(), false, true)]);

    // The phone fills up while the new file is sent.
    let (res, files, _) = replace_on_phone(MockFaults {
        full_after_bytes: Some(1000),
        ..MockFaults::default()
    });
    assert_eq!(res.unwrap_err().code, ErrorCode::E104);
    assert_eq!(files, [("a.mp3".to_string(), true, false)]);

    // The cable is pulled while the new file is sent.
    let (res, files, _) = replace_on_phone(MockFaults {
        disconnect_after_bytes: Some(5000),
        ..MockFaults::default()
    });
    assert!(res.is_err());
    assert_eq!(files, [("a.mp3".to_string(), true, false)]);

    // The phone refuses to give the new file the name: the old file gets
    // its name back.
    let (res, files, _) = replace_on_phone(MockFaults {
        failing_rename: Some(1),
        ..MockFaults::default()
    });
    assert!(res.is_err());
    assert!(
        files.contains(&("a.mp3".to_string(), true, false)),
        "{files:?}"
    );
    assert!(
        !files.iter().any(|f| f.0.ends_with(".qfo-old")),
        "{files:?}"
    );
}

/// R-M4: a phone that cannot rename files never has one replaced: Replace
/// keeps both, and the check says so beforehand.
#[test]
fn replace_keeps_both_on_a_phone_that_cannot_rename() {
    let (res, files, fixes) = replace_on_phone(MockFaults {
        no_rename: true,
        ..MockFaults::default()
    });
    assert_eq!(res.unwrap().copied, 1);
    assert_eq!(
        files,
        [
            ("a (2).mp3".to_string(), false, true),
            ("a.mp3".to_string(), true, false)
        ]
    );
    assert!(
        fixes.iter().any(|f| f.contains("Replace keeps both")),
        "{fixes:?}"
    );
}

/// R-M5: a pause in the middle of a file used to hold the phone (its only
/// connection) for as long as the pause lasted, so browsing it waited ten
/// minutes. The file is now let go for the pause (nothing partial stays)
/// and sent again from the start on resume.
#[test]
fn pausing_mid_file_lets_go_of_the_phone() {
    let t = tempfile::tempdir().unwrap();
    let (m, key) = phone();
    m.mkdirs(&key, STORAGE, "Music");
    m.set_faults(
        &key,
        MockFaults {
            write_delay: Some(Duration::from_millis(5)),
            ..MockFaults::default()
        },
    );
    let q = local_queue(&t.path().join("src"), 2, 200_000);
    let fs = dest_fs(&m, &key);
    let p = plan_from(
        &tracks(&q),
        &folder(&key, &["Music"]),
        &plan_opts(OrderMethod::NumberedPrefix, &t.path().join("j")),
        &LocalSource,
        &fs,
    )
    .unwrap();
    let control = Arc::new(TransferControl::default());
    let c = Arc::clone(&control);
    let mk = Arc::clone(&m);
    let k = key.clone();
    let checker = std::thread::spawn(move || {
        while mk.uploaded(&k) < 20_000 {
            std::thread::sleep(Duration::from_millis(2));
        }
        c.pause();
        // While paused, the phone answers other requests, and nothing
        // partial is on it.
        let until = Instant::now() + Duration::from_secs(10);
        let free = loop {
            if mk.list(&k, STORAGE, None).is_ok() {
                break true;
            }
            if Instant::now() > until {
                break false;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let partial = mk.files(&k, STORAGE, "Music").len();
        c.resume();
        (free, partial)
    });
    let mut o = TransferOptions::new(t.path().join("j"));
    o.chunk_size = 4096;
    let rep = TransferEngine::new()
        .run_from(&p, &LocalSource, &fs, &o, &control, &NullSink)
        .unwrap();
    let (free, partial) = checker.join().unwrap();
    assert!(free, "the phone stayed busy while paused");
    assert_eq!(partial, 0);
    assert_eq!(rep.copied, 2);
    let on_phone = m.files(&key, STORAGE, "Music");
    assert_eq!(on_phone.len(), 2);
    for (f, pf) in on_phone.iter().zip(&p.files) {
        assert_eq!(f.data, std::fs::read(&pf.source).unwrap());
    }
}

/// R-M2: a file on a phone whose size the phone gives only as MTP's
/// 32-bit "4 GB or more" is refused, never copied cut at 4 GB (and then
/// "verified" against the same cut read).
#[test]
fn a_phone_file_of_unknown_size_is_refused() {
    let (m, key) = phone();
    let mut head = TINY_MP3.to_vec();
    head.extend_from_slice(&[0; 64]);
    m.put_sized(&key, STORAGE, "Music", "long mix.mp3", &head, 5 << 30);
    m.put(&key, STORAGE, "Music", "short.mp3", &mp3("short", 10));
    m.set_faults(
        &key,
        MockFaults {
            sizes_capped: true,
            ..MockFaults::default()
        },
    );
    let pfs = PhoneFs::new(Arc::clone(&m) as Arc<dyn PhoneBackend>);
    let r = scan_phone(
        &pfs,
        &[folder(&key, &["Music"])],
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(r.files.len(), 1);
    assert!(r.files[0].path.ends_with("short.mp3"));
    assert!(r
        .issues
        .iter()
        .any(|i| i.detail.as_deref().unwrap_or("").contains("how big")));
    let src = MixedSource { phone: Some(pfs) };
    let big = folder(&key, &["Music", "long mix.mp3"]);
    assert!(qfo_core::srcfile::SourceFs::open(&src, &big, None).is_err());
}
