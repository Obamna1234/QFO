//! End-to-end tests: scan -> sort -> plan -> transfer -> read back, on real
//! temporary folders with real (tiny) audio files. These lock in behaviour so
//! later hardening cannot quietly break a feature.

mod common;

use common::*;
use qfo_core::destfs::{Faults, FaultyFs, ReadBack, StdFs};
use qfo_core::error::ErrorCode;
use qfo_core::events::{Event, NullSink, ScanIssueKind, VecSink};
use qfo_core::fsinfo::{FsInfo, FsKind};
use qfo_core::journal::{EntryStatus, Journal};
use qfo_core::plan::{plan, OrderMethod, PlanOptions, Severity};
use qfo_core::queue::Queue;
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::sort::SortOptions;
use qfo_core::transfer::{
    ConflictPolicy, TransferControl, TransferCounts, TransferEngine, TransferOptions,
};
use qfo_core::verify::{verify_destination, VerifyProblem};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Builds a messy little library and returns its root.
fn library(root: &Path) -> PathBuf {
    let lib = root.join("Music");
    let a = lib.join("Artist A").join("Album One");
    write_track(
        &a,
        "03 - c.mp3",
        &spec("Artist A", "Album One", None, Some(3), "C"),
    );
    write_track(
        &a,
        "01 - a.flac",
        &spec("Artist A", "Album One", None, Some(1), "A"),
    );
    write_track(
        &a,
        "10 - j.ogg",
        &spec("Artist A", "Album One", None, Some(10), "J"),
    );
    let b = lib.join("Artist B").join("Twin");
    write_track(
        &b.join("Disc 2"),
        "01 x.m4a",
        &spec("Artist B", "Twin", Some(2), Some(1), "X"),
    );
    write_track(
        &b.join("Disc 1"),
        "02 y.opus",
        &spec("Artist B", "Twin", Some(1), Some(2), "Y"),
    );
    write_track(
        &b.join("Disc 1"),
        "01 z.wav",
        &spec("Artist B", "Twin", Some(1), Some(1), "Z"),
    );
    let m = lib.join("Mixed");
    write_plain(&m, "05 - no tags.mp3");
    write_plain(&m, "02 - also plain.aiff");
    let c = lib.join("Comp");
    let mut c1 = spec("Z Singer", "Hits", None, Some(1), "Hit 1");
    c1.compilation = true;
    let mut c2 = spec("A2 Band", "Hits", None, Some(2), "Hit 2");
    c2.compilation = true;
    write_track(&c, "c1.mp3", &c1);
    write_track(&c, "c2.flac", &c2);
    let i = lib.join("Intl");
    write_track(
        &i,
        "أغنية.mp3",
        &spec("فيروز", "حب", None, Some(1), "أغنية"),
    );
    write_track(
        &i,
        "東京.flac",
        &spec("東京事変", "教育", None, Some(1), "群青日和"),
    );
    write_track(
        &i,
        "🎵 été.ogg",
        &spec("Émile", "Été", None, Some(1), "Ça va"),
    );
    // Things that are not music.
    fs::write(lib.join("notes.txt"), "hello").unwrap();
    fs::write(lib.join("cover.jpg"), [0xFF, 0xD8, 0xFF, 0xE0]).unwrap();
    fs::write(lib.join("fake.mp3"), b"<html>not audio</html>").unwrap();
    lib
}

const SORTED: &[&str] = &[
    "01 - a.flac",
    "03 - c.mp3",
    "10 - j.ogg",
    "01 z.wav",
    "02 y.opus",
    "01 x.m4a",
    "🎵 été.ogg",
    "c1.mp3",
    "c2.flac",
    "أغنية.mp3",
    "東京.flac",
    "02 - also plain.aiff",
    "05 - no tags.mp3",
];

fn scanned_sorted_queue(root: &Path) -> Queue {
    let lib = library(root);
    let report = scan(&[lib], &ScanOptions::default(), &NullSink);
    assert_eq!(report.files.len(), SORTED.len(), "{:?}", report.issues);
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::NotAudio && i.path.ends_with("fake.mp3")));
    let mut q = queue_from(report.files);
    q.sort(SortOptions::default());
    q
}

fn opts(journal: &Path) -> TransferOptions {
    TransferOptions::new(journal)
}

#[test]
fn tags_are_read_from_every_format() {
    let t = tempfile::tempdir().unwrap();
    for ext in ["mp3", "flac", "ogg", "opus", "m4a", "wav", "aiff"] {
        let mut s = spec("Art", "Alb", Some(2), Some(7), "Ti");
        s.album_artist = Some("AlbArt");
        s.year = Some(1999);
        let p = write_track(t.path(), &format!("x.{ext}"), &s);
        let (tags, err) = qfo_core::tags::read_tags(&p);
        assert!(err.is_none(), "{ext}: {err:?}");
        assert_eq!(tags.title.as_deref(), Some("Ti"), "{ext}");
        assert_eq!(tags.artist.as_deref(), Some("Art"), "{ext}");
        assert_eq!(tags.album.as_deref(), Some("Alb"), "{ext}");
        assert_eq!(tags.album_artist.as_deref(), Some("AlbArt"), "{ext}");
        assert_eq!(tags.track, Some(7), "{ext}");
        assert_eq!(tags.disc, Some(2), "{ext}");
        assert_eq!(tags.year, Some(1999), "{ext}");
        assert!(tags.duration_ms.unwrap_or(0) > 0, "{ext}: duration");
    }
}

#[test]
fn scan_and_auto_sort() {
    let t = tempfile::tempdir().unwrap();
    let q = scanned_sorted_queue(t.path());
    assert_eq!(file_names(&q), SORTED);
    // Untagged files fall back to their file names.
    let last = q.tracks().last().unwrap();
    assert_eq!(last.tags.title.as_deref(), Some("no tags"));
}

fn transfer_with(method: OrderMethod) {
    let t = tempfile::tempdir().unwrap();
    let q = scanned_sorted_queue(t.path());
    let dest = t.path().join("USB");
    fs::create_dir(&dest).unwrap();
    let journal = t.path().join("appdata");
    let mut po = PlanOptions::new(method);
    po.playlist = Some("My Mix".into());
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert!(!p.is_blocked(), "{:?}", p.issues);
    let sink = VecSink::new();
    let report = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&journal),
            &TransferControl::default(),
            &sink,
        )
        .unwrap();
    assert_eq!(report.copied, SORTED.len());
    assert_eq!(report.skipped, 0);
    assert!(part_files(&dest).is_empty());

    // Contents and order read back from the destination.
    let v = verify_destination(&report.journal, &StdFs);
    assert!(v.ok(), "{method:?}: {:?}", v.problems);
    assert_eq!(v.hashes_matched, SORTED.len());
    // R-H2: every file was verified, and on Linux disks the bytes came from
    // the device, not the page cache.
    for f in &report.files {
        assert!(f.read_back.is_some(), "{}", f.name);
    }
    if cfg!(target_os = "linux") && FsKind::from_name(&p.fs.name) == FsKind::Ext4 {
        assert!(
            report
                .files
                .iter()
                .all(|f| f.read_back == Some(ReadBack::Device)),
            "{:?}",
            report.files
        );
        assert_eq!(v.read_from_device, SORTED.len());
    }

    // Names.
    let names: Vec<String> = report.files.iter().map(|f| f.name.clone()).collect();
    for (i, (name, orig)) in names.iter().zip(SORTED).enumerate() {
        if method.renames() {
            assert_eq!(name, &format!("{:03} - {orig}", i + 1));
        } else {
            assert_eq!(name, orig);
        }
        // Every byte is identical to the source.
        let src = &q.tracks()[i].path;
        assert_eq!(fs::read(src).unwrap(), fs::read(dest.join(name)).unwrap());
    }
    // Modification times.
    if method.sets_times() {
        let times: Vec<SystemTime> = names
            .iter()
            .map(|n| fs::metadata(dest.join(n)).unwrap().modified().unwrap())
            .collect();
        for w in times.windows(2) {
            let gap = w[1].duration_since(w[0]).expect("ascending");
            assert!(gap >= Duration::from_secs(1));
        }
        assert!(*times.last().unwrap() <= SystemTime::now());
    }
    // Playlist: relative names in queue order.
    let m3u = fs::read_to_string(dest.join("My Mix.m3u8")).unwrap();
    let lines: Vec<&str> = m3u.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines, names.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(m3u.starts_with("#EXTM3U\n#EXTINF:"));
    // Events tell the story in order.
    let ev = sink.events();
    assert!(matches!(ev.first(), Some(Event::TransferStarted { .. })));
    assert!(matches!(ev.last(), Some(Event::TransferFinished { .. })));
    let done: Vec<usize> = ev
        .iter()
        .filter_map(|e| match e {
            Event::FileDone { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(done, (0..SORTED.len()).collect::<Vec<_>>());
    // The journal is complete and the source folder is untouched.
    assert!(Journal::load(&journal).unwrap().unwrap().completed);
}

#[test]
fn transfer_numbered_prefix() {
    transfer_with(OrderMethod::NumberedPrefix);
}

#[test]
fn transfer_sequential_timestamps() {
    transfer_with(OrderMethod::SequentialTimestamps);
}

#[test]
fn transfer_both() {
    transfer_with(OrderMethod::Both);
}

#[test]
fn sources_are_never_modified() {
    let t = tempfile::tempdir().unwrap();
    let q = scanned_sorted_queue(t.path());
    let before: Vec<(Vec<u8>, SystemTime)> = q
        .tracks()
        .iter()
        .map(|t| {
            (
                fs::read(&t.path).unwrap(),
                fs::metadata(&t.path).unwrap().modified().unwrap(),
            )
        })
        .collect();
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    for (t, (bytes, mtime)) in q.tracks().iter().zip(before) {
        assert_eq!(fs::read(&t.path).unwrap(), bytes);
        assert_eq!(fs::metadata(&t.path).unwrap().modified().unwrap(), mtime);
    }
}

/// A queue of `n` small distinct files (WAV, ~3 KB each).
fn simple_queue(dir: &Path, n: usize) -> Queue {
    let src = dir.join("src");
    for i in 0..n {
        write_plain(&src, &format!("{:02} - song {i}.wav", i + 1));
    }
    let report = scan(&[src], &ScanOptions::default(), &NullSink);
    let mut q = queue_from(report.files);
    q.sort(SortOptions::default());
    q
}

#[test]
fn resume_after_disconnect() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 6);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("journal");
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let size = p.files[0].size;
    // The drive vanishes in the middle of the 4th file.
    let faulty = FaultyFs::new(Faults {
        disconnect_after_bytes: Some(size * 3 + size / 2),
        ..Faults::default()
    });
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    let err = TransferEngine::new()
        .run(&p, &faulty, &o, &TransferControl::default(), &NullSink)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E103);
    assert_eq!(err.file_index, Some(3));
    // The drive was gone, so the partial file could not be removed.
    assert_eq!(part_files(&dest).len(), 1);
    let j = Journal::load(&jdir).unwrap().unwrap();
    assert_eq!(j.first_unfinished(), Some(3));
    assert_eq!(j.entries[3].status, EntryStatus::InProgress);
    // N4: verifying the unfinished transfer checks the 3 files copied but
    // is not ok, and says how many are still to come.
    let v = verify_destination(&j, &StdFs);
    assert_eq!(v.checked, 3);
    assert!(!v.ok());
    assert_eq!(v.problems, vec![VerifyProblem::Unfinished { pending: 3 }]);

    // "Plug it back in" and run the same plan again: it resumes at file 4,
    // removes only its own partial file, and finishes.
    let p2 = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    assert_eq!(p.id(), p2.id());
    let sink = VecSink::new();
    let r = TransferEngine::new()
        .run(&p2, &StdFs, &o, &TransferControl::default(), &sink)
        .unwrap();
    assert_eq!(r.resumed_from, 3);
    assert_eq!(r.copied, 6);
    // C2-L4: the 3 files finished before the stop are not "skipped".
    assert_eq!(
        r.counts,
        TransferCounts {
            copied_now: 3,
            already_there: 0,
            done_before: 3,
            skipped: 0
        }
    );
    assert_eq!(r.counts.on_destination(), 6);
    assert!(part_files(&dest).is_empty());
    let ev = sink.events();
    assert!(ev.iter().any(|e| matches!(e, Event::PartCleanedUp { .. })));
    let started: Vec<usize> = ev
        .iter()
        .filter_map(|e| match e {
            Event::FileStarted { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(started, vec![3, 4, 5]);
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok(), "{:?}", v.problems);
}

/// A drive that is really pulled out: unlike [`FaultyFs`], whose calls
/// fail, the destination's files then simply "do not exist" (the mount point
/// is empty), and removing them fails with "not found".
struct Unplugged(FaultyFs);

impl qfo_core::destfs::DestFs for Unplugged {
    fn create_new(&self, p: &Path) -> std::io::Result<Box<dyn qfo_core::destfs::DestFile>> {
        self.0.create_new(p)
    }
    fn open_read(&self, p: &Path) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        self.0.open_read(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.0.rename(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        if self.0.is_disconnected() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.0.remove_file(p)
    }
    fn exists(&self, p: &Path) -> std::io::Result<bool> {
        if self.0.is_disconnected() {
            return Ok(false);
        }
        self.0.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        !self.0.is_disconnected() && self.0.is_dir(p)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.0.sync_dir(p)
    }
    fn set_times(&self, p: &Path, t: &qfo_core::destfs::Times) -> std::io::Result<()> {
        self.0.set_times(p, t)
    }
    fn list(&self, p: &Path) -> std::io::Result<Vec<qfo_core::destfs::ListedFile>> {
        self.0.list(p)
    }
    fn free_bytes(&self, p: &Path) -> std::io::Result<u64> {
        self.0.free_bytes(p)
    }
}

/// Deletes the destination folder when the third file is created.
struct RemovesFolder {
    dest: PathBuf,
    created: std::sync::atomic::AtomicUsize,
}

impl qfo_core::destfs::DestFs for RemovesFolder {
    fn create_new(&self, p: &Path) -> std::io::Result<Box<dyn qfo_core::destfs::DestFile>> {
        if self
            .created
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 2
        {
            fs::remove_dir_all(&self.dest).unwrap();
        }
        StdFs.create_new(p)
    }
    fn open_read(&self, p: &Path) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        StdFs.open_read(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        StdFs.rename(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        StdFs.remove_file(p)
    }
    fn exists(&self, p: &Path) -> std::io::Result<bool> {
        StdFs.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        StdFs.is_dir(p)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        StdFs.sync_dir(p)
    }
    fn set_times(&self, p: &Path, t: &qfo_core::destfs::Times) -> std::io::Result<()> {
        StdFs.set_times(p, t)
    }
    fn list(&self, p: &Path) -> std::io::Result<Vec<qfo_core::destfs::ListedFile>> {
        StdFs.list(p)
    }
    fn free_bytes(&self, p: &Path) -> std::io::Result<u64> {
        StdFs.free_bytes(p)
    }
    fn volume_id(&self, p: &Path) -> Option<u64> {
        StdFs.volume_id(p)
    }
}

/// Q11: a destination folder deleted mid-transfer is reported as removed
/// (QFO-E119), not as a disconnected drive; an unplugged drive still says
/// QFO-E103 (see `resume_after_unplug_and_replug`).
#[test]
fn a_removed_destination_folder_is_not_a_disconnect() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    let jdir = t.path().join("journal");
    let removes = RemovesFolder {
        dest: p.dest_dir.clone(),
        created: Default::default(),
    };
    let err = TransferEngine::new()
        .run(
            &p,
            &removes,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E119, "{err}");
    assert!(err.message.contains("deleted or moved"), "{}", err.message);
    // Starting again while it is still gone says the same.
    let again = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(again.code, ErrorCode::E119);
}

/// Q1: after a real unplug and replug, resume removes QFO's own partial
/// file even though the drive said it was gone when the copy failed, and
/// even though the file now has another identity (a new device number, or
/// FAT's unstable inode numbers) and its unflushed tail reads as zeros.
/// A same-named file with other contents is still never removed.
#[test]
fn resume_after_unplug_and_replug() {
    for foreign in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let q = simple_queue(t.path(), 4);
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let jdir = t.path().join("journal");
        let p = plan(
            q.tracks(),
            &dest,
            &PlanOptions::new(OrderMethod::NumberedPrefix),
            &StdFs,
        )
        .unwrap();
        let size = p.files[0].size;
        let unplugged = Unplugged(FaultyFs::new(Faults {
            disconnect_after_bytes: Some(size * 2 + size / 2),
            ..Faults::default()
        }));
        let mut o = opts(&jdir);
        o.chunk_size = 4096;
        let err = TransferEngine::new()
            .run(&p, &unplugged, &o, &TransferControl::default(), &NullSink)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::E103);
        let parts = part_files(&dest);
        assert_eq!(parts.len(), 1);
        // The journal still knows the partial file is QFO's.
        let j = Journal::load(&jdir).unwrap().unwrap();
        assert_eq!(j.entries[2].part_name.as_deref(), Some(parts[0].as_str()));
        assert!(j.entries[2].part_id.is_some());

        // Replugged: the same file comes back as another inode, its last
        // chunk never reached the flash and reads as zeros.
        let part = dest.join(&parts[0]);
        let mut bytes = fs::read(&part).unwrap();
        if foreign {
            bytes[0] ^= 0xFF;
        }
        let n = bytes.len();
        bytes[n - 100..].fill(0);
        let moved = dest.join("moved");
        fs::write(&moved, &bytes).unwrap();
        fs::remove_file(&part).unwrap();
        fs::rename(&moved, &part).unwrap();

        let sink = VecSink::new();
        let r = TransferEngine::new().run(&p, &StdFs, &o, &TransferControl::default(), &sink);
        if foreign {
            assert_eq!(r.unwrap_err().code, ErrorCode::E112);
            assert_eq!(fs::read(&part).unwrap(), bytes);
        } else {
            let r = r.unwrap();
            assert_eq!(r.resumed_from, 2);
            assert_eq!(r.copied, 4);
            assert!(part_files(&dest).is_empty());
            assert!(sink
                .events()
                .iter()
                .any(|e| matches!(e, Event::PartCleanedUp { .. })));
            assert!(verify_destination(&r.journal, &StdFs).ok());
            // Q8: progress counts on from the two files already there.
            let ev = sink.events();
            let started = ev.iter().find_map(|e| match e {
                Event::TransferStarted { bytes_done, .. } => Some(*bytes_done),
                _ => None,
            });
            assert_eq!(started, Some(size * 2));
            let done: Vec<u64> = ev
                .iter()
                .filter_map(|e| match e {
                    Event::Progress { bytes_done, .. } => Some(*bytes_done),
                    _ => None,
                })
                .collect();
            assert!(done.first().is_some_and(|&b| b > size * 2), "{done:?}");
            assert!(done.windows(2).all(|w| w[0] <= w[1]));
            assert_eq!(done.last(), Some(&p.total_bytes));
        }
    }
}

/// Q12: a partial file left by a run that was stopped mid-file does not
/// count against the free space, and files already copied need none.
#[test]
fn leftover_parts_and_done_files_do_not_count_against_free_space() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("journal");
    let mut po = PlanOptions::new(OrderMethod::NumberedPrefix);
    po.journal_dir = Some(jdir.clone());
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    let size = p.files[0].size;
    let unplugged = Unplugged(FaultyFs::new(Faults {
        disconnect_after_bytes: Some(size * 2 + size / 2),
        ..Faults::default()
    }));
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    TransferEngine::new()
        .run(&p, &unplugged, &o, &TransferControl::default(), &NullSink)
        .unwrap_err();
    let parts = part_files(&dest);
    assert_eq!(parts.len(), 1);
    let part = fs::metadata(dest.join(&parts[0])).unwrap().len();
    assert!(part > 0);

    // What the drive reports as free already lacks the partial file.
    let need = size * 2 + p.margin_bytes;
    let with_free = |free: u64| {
        let fs = FaultyFs::new(Faults {
            free_bytes: Some(free),
            ..Faults::default()
        });
        plan(q.tracks(), &dest, &po, &fs).unwrap()
    };
    let p2 = with_free(need - part);
    assert_eq!(p2.resume.map(|r| r.done), Some(2));
    assert_eq!(p2.reclaim_bytes, part);
    assert_eq!(p2.fits(), Some(true));
    assert!(
        !p2.issues.iter().any(|i| i.code == ErrorCode::E104),
        "{:?}",
        p2.issues
    );
    let p3 = with_free(need - part - 1);
    assert_eq!(p3.fits(), Some(false));
    assert!(p3.issues.iter().any(|i| i.code == ErrorCode::E104));
    // The transfer removes the part before it checks the space again.
    let r = TransferEngine::new()
        .run(&p2, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.copied, 4);
    assert!(part_files(&dest).is_empty());
}

#[test]
fn disconnect_before_a_file_starts() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    let faulty = FaultyFs::new(Faults {
        disconnect_at_file: Some(2),
        ..Faults::default()
    });
    let jdir = t.path().join("j");
    let err = TransferEngine::new()
        .run(
            &p,
            &faulty,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E103);
    assert!(part_files(&dest).is_empty());
    assert_eq!(dir_names(&dest).len(), 2);
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.resumed_from, 2);
    assert!(verify_destination(&r.journal, &StdFs).ok());
}

#[test]
fn disk_full_mid_transfer_leaves_no_partial_files() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 5);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let size = p.files[0].size;
    let faulty = FaultyFs::new(Faults {
        full_after_bytes: Some(size * 2 + 100),
        ..Faults::default()
    });
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    let sink = VecSink::new();
    let err = TransferEngine::new()
        .run(&p, &faulty, &o, &TransferControl::default(), &sink)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E104);
    assert_eq!(err.file_index, Some(2));
    assert!(!err.fix.is_empty());
    assert!(part_files(&dest).is_empty(), "{:?}", dir_names(&dest));
    assert_eq!(dir_names(&dest).len(), 2);
    assert!(sink.events().iter().any(|e| matches!(
        e,
        Event::TransferFailed {
            code: ErrorCode::E104,
            ..
        }
    )));
    let j = Journal::load(&jdir).unwrap().unwrap();
    assert_eq!(j.first_unfinished(), Some(2));
    assert_eq!(j.entries[2].status, EntryStatus::Pending);
    // After freeing space the transfer resumes and completes.
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.resumed_from, 2);
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok(), "{:?}", v.problems);
}

#[test]
fn not_enough_space_is_caught_before_writing() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let small = FaultyFs::new(Faults {
        free_bytes: Some(1000),
        ..Faults::default()
    });
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &small,
    )
    .unwrap();
    assert!(p.errors().any(|i| i.code == ErrorCode::E104));
    let err = TransferEngine::new()
        .run(
            &p,
            &small,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E104);
    assert!(dir_names(&dest).is_empty());
}

#[test]
fn corrupted_read_back_is_caught() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    let faulty = FaultyFs::new(Faults {
        corrupt_reads_of: Some("002 - ".into()),
        ..Faults::default()
    });
    let err = TransferEngine::new()
        .run(
            &p,
            &faulty,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E108);
    assert_eq!(err.file_index, Some(1));
    assert_eq!(dir_names(&dest), vec![p.files[0].dest_name.clone()]);
}

#[test]
fn verify_detects_tampering_and_order_problems() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert!(verify_destination(&r.journal, &StdFs).ok());
    // Tamper: change a byte, delete a file, reset a time.
    let n1 = dest.join(&r.files[1].name);
    let mut b = fs::read(&n1).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    fs::write(&n1, b).unwrap();
    fs::remove_file(dest.join(&r.files[3].name)).unwrap();
    let f0 = fs::File::options()
        .write(true)
        .open(dest.join(&r.files[0].name))
        .unwrap();
    f0.set_modified(SystemTime::now()).unwrap();
    drop(f0);
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.problems.contains(&VerifyProblem::HashMismatch {
        index: 1,
        name: r.files[1].name.clone()
    }));
    assert!(v.problems.contains(&VerifyProblem::Missing {
        index: 3,
        name: r.files[3].name.clone()
    }));
    assert!(v
        .problems
        .iter()
        .any(|p| matches!(p, VerifyProblem::TimeOrder { .. })));
}

fn conflict_setup(t: &Path) -> (Queue, PathBuf, qfo_core::plan::Plan) {
    let q = simple_queue(t, 2);
    let dest = t.join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::SequentialTimestamps),
        &StdFs,
    )
    .unwrap();
    fs::write(dest.join(&p.files[0].dest_name), b"old file").unwrap();
    // Re-plan so the "already exists" warning is visible.
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::SequentialTimestamps),
        &StdFs,
    )
    .unwrap();
    assert!(p
        .issues
        .iter()
        .any(|i| i.severity == Severity::Warning && i.message.contains("already exist")));
    (q, dest, p)
}

#[test]
fn conflict_skip() {
    let t = tempfile::tempdir().unwrap();
    let (_, dest, p) = conflict_setup(t.path());
    let mut o = opts(&t.path().join("j"));
    o.conflict = ConflictPolicy::Skip;
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!((r.copied, r.skipped), (1, 1));
    // C2-L4: a different file with the name was left alone: really skipped.
    assert_eq!(
        (
            r.counts.copied_now,
            r.counts.already_there,
            r.counts.skipped
        ),
        (1, 0, 1)
    );
    assert_eq!(
        fs::read(dest.join(&p.files[0].dest_name)).unwrap(),
        b"old file"
    );
    // R-M3 / R-L12: the skipped file (written "now") gets its position's
    // time, so the timestamp order still holds.
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok(), "{:?}", v.problems);
    let time = |n: &str| fs::metadata(dest.join(n)).unwrap().modified().unwrap();
    assert!(time(&p.files[0].dest_name) < time(&p.files[1].dest_name));
}

#[test]
fn conflict_keep_both() {
    let t = tempfile::tempdir().unwrap();
    let (q, dest, p) = conflict_setup(t.path());
    let mut o = opts(&t.path().join("j"));
    o.conflict = ConflictPolicy::KeepBoth;
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.copied, 2);
    assert_eq!(
        fs::read(dest.join(&p.files[0].dest_name)).unwrap(),
        b"old file"
    );
    assert_eq!(r.files[0].name, "01 - song 0 (2).wav");
    assert_eq!(
        fs::read(dest.join(&r.files[0].name)).unwrap(),
        fs::read(&q.tracks()[0].path).unwrap()
    );
    assert!(verify_destination(&r.journal, &StdFs).ok());
}

#[test]
fn conflict_replace_only_after_verification() {
    let t = tempfile::tempdir().unwrap();
    let (q, dest, p) = conflict_setup(t.path());
    // A failing verification must leave the old file in place.
    let faulty = FaultyFs::new(Faults {
        corrupt_reads_of: Some("song 0".into()),
        ..Faults::default()
    });
    let mut o = opts(&t.path().join("j"));
    o.conflict = ConflictPolicy::Replace;
    let err = TransferEngine::new()
        .run(&p, &faulty, &o, &TransferControl::default(), &NullSink)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E108);
    assert_eq!(
        fs::read(dest.join(&p.files[0].dest_name)).unwrap(),
        b"old file"
    );
    assert!(part_files(&dest).is_empty());
    // With a healthy drive it is replaced.
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.copied, 2);
    assert_eq!(
        fs::read(dest.join(&p.files[0].dest_name)).unwrap(),
        fs::read(&q.tracks()[0].path).unwrap()
    );
    assert_eq!(dir_names(&dest).len(), 2);
}

#[test]
fn identical_names_from_different_folders() {
    let t = tempfile::tempdir().unwrap();
    let a = write_track(
        &t.path().join("a"),
        "Intro.mp3",
        &spec("A", "X", None, Some(1), "Intro"),
    );
    let b = write_track(
        &t.path().join("b"),
        "intro.MP3",
        &spec("B", "Y", None, Some(1), "Intro"),
    );
    let report = scan(
        &[t.path().join("a"), t.path().join("b")],
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(report.files.len(), 2);
    assert_eq!(report.same_names.len(), 1);
    let q = queue_from(report.files);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::SequentialTimestamps),
        &StdFs,
    )
    .unwrap();
    assert_eq!(p.files[0].dest_name, "Intro.mp3");
    assert_eq!(p.files[1].dest_name, "intro (2).MP3");
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.copied, 2);
    assert_eq!(
        fs::read(dest.join("Intro.mp3")).unwrap(),
        fs::read(a).unwrap()
    );
    assert_eq!(
        fs::read(dest.join("intro (2).MP3")).unwrap(),
        fs::read(b).unwrap()
    );
}

#[test]
fn same_device_and_destination_inside_source() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("music");
    for i in 0..3 {
        write_plain(&src, &format!("{i} - s.wav"));
    }
    // Destination inside the source folder.
    let dest = src.join("copied");
    fs::create_dir(&dest).unwrap();
    let report = scan(
        std::slice::from_ref(&src),
        &ScanOptions::default(),
        &NullSink,
    );
    let q = queue_from(report.files);
    assert_eq!(q.len(), 3);
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.copied, 3);
    // Scanning the source again finds the copies once, and ends.
    let again = scan(
        std::slice::from_ref(&src),
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(again.files.len(), 6);

    // Copying files into their own folder with their own names is refused.
    let p = plan(
        q.tracks(),
        &src,
        &PlanOptions::new(OrderMethod::SequentialTimestamps),
        &StdFs,
    )
    .unwrap();
    assert!(p.errors().any(|i| i.code == ErrorCode::E109));
    let err = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j2")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E115);
    // Sources are intact.
    for tr in q.tracks() {
        assert!(fs::metadata(&tr.path).unwrap().len() > 100);
    }
}

#[test]
fn cancel_pause_and_single_transfer() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = Arc::new(
        plan(
            q.tracks(),
            &dest,
            &PlanOptions::new(OrderMethod::Both),
            &StdFs,
        )
        .unwrap(),
    );
    let slow = Arc::new(FaultyFs::new(Faults {
        write_delay: Some(Duration::from_millis(50)),
        ..Faults::default()
    }));
    let engine = TransferEngine::new();
    let control = TransferControl::new();
    let jdir = t.path().join("j");
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    let o = Arc::new(o);
    control.pause();
    let handle = {
        let (engine, control, p, slow, o) = (
            engine.clone(),
            Arc::clone(&control),
            Arc::clone(&p),
            Arc::clone(&slow),
            Arc::clone(&o),
        );
        std::thread::spawn(move || engine.run(&p, &*slow, &o, &control, &NullSink))
    };
    // Wait until the first transfer holds the running flag.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !engine.is_running() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    // A second transfer at the same time is refused.
    let second = engine.run(&p, &StdFs, &o, &TransferControl::default(), &NullSink);
    assert_eq!(second.unwrap_err().code, ErrorCode::E110);
    // Paused: nothing is written.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(slow.bytes_written(), 0);
    control.resume();
    std::thread::sleep(Duration::from_millis(30));
    control.cancel();
    let err = handle.join().unwrap().unwrap_err();
    assert_eq!(err.code, ErrorCode::E111);
    assert!(part_files(&dest).is_empty());
    assert!(!engine.is_running());
    // A cancelled transfer resumes and finishes.
    let r = engine
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.copied, 4);
    assert!(verify_destination(&r.journal, &StdFs).ok());
}

/// R-M5: the single-transfer rule holds across engines (and processes):
/// a second transfer into the same destination with the same journal folder
/// is refused by an OS lock, so it can neither overwrite the first one's
/// journal nor delete its live `.qfo-part` file. Another destination can use
/// the same journal folder at the same time.
#[test]
fn second_engine_cannot_disturb_a_running_transfer() {
    let t = tempfile::tempdir().unwrap();
    // Files of 16 chunks each, so the first transfer is easy to hold mid-file.
    let src = t.path().join("src");
    for i in 0..3 {
        let p = write_plain(&src, &format!("{i} - long.wav"));
        let mut b = fs::read(&p).unwrap();
        b.resize(16 * 4096, i as u8);
        fs::write(&p, b).unwrap();
    }
    let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    let dest = t.path().join("dest");
    let other = t.path().join("other");
    fs::create_dir(&dest).unwrap();
    fs::create_dir(&other).unwrap();
    let po = PlanOptions::new(OrderMethod::Both);
    let p = Arc::new(plan(q.tracks(), &dest, &po, &StdFs).unwrap());
    let p_other = plan(q.tracks(), &other, &po, &StdFs).unwrap();
    let slow = Arc::new(FaultyFs::new(Faults {
        write_delay: Some(Duration::from_millis(10)),
        ..Faults::default()
    }));
    let jdir = t.path().join("j");
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    let o = Arc::new(o);
    let control = TransferControl::new();
    let first = {
        let (control, p, slow, o) = (
            Arc::clone(&control),
            Arc::clone(&p),
            Arc::clone(&slow),
            Arc::clone(&o),
        );
        std::thread::spawn(move || TransferEngine::new().run(&p, &*slow, &o, &control, &NullSink))
    };
    // Let it write part of a file, then hold it there (if the pause lands
    // between two files, let it go on and try again).
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let live = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "never paused mid-file"
        );
        if slow.bytes_written() == 0 {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        control.pause();
        std::thread::sleep(Duration::from_millis(150));
        let live = part_files(&dest);
        if live.len() == 1 {
            break live;
        }
        control.resume();
        std::thread::sleep(Duration::from_millis(5));
    };

    // A second engine (as another process would) is refused, touches nothing.
    let second = TransferEngine::new().run(&p, &StdFs, &o, &TransferControl::default(), &NullSink);
    assert_eq!(second.unwrap_err().code, ErrorCode::E110);
    assert_eq!(part_files(&dest), live);

    // Another destination with the same journal folder is fine.
    let r = TransferEngine::new()
        .run(&p_other, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.copied, 3);
    assert_eq!(Journal::list(&jdir).unwrap().len(), 2);

    control.resume();
    let r = first.join().unwrap().unwrap();
    assert_eq!(r.copied, 3);
    assert!(verify_destination(&r.journal, &StdFs).ok());
    let j = Journal::load_for(&jdir, &p.dest_dir).unwrap().unwrap();
    assert!(j.completed);
    assert!(
        Journal::load_for(&jdir, &p_other.dest_dir)
            .unwrap()
            .unwrap()
            .completed
    );
    // With two journals, a tool that does not name the destination must.
    assert!(Journal::load(&jdir).is_err());
}

/// C2-L5: two transfers into one folder with different journal folders
/// (two CLI runs with different --journal-dir): the second is refused by
/// the lock in the destination folder itself and touches nothing. The lock
/// file is hidden, never in the playlist, and gone afterwards; one left by
/// a crash blocks no one.
#[test]
fn one_transfer_per_destination_folder_whatever_the_journal_folder() {
    use qfo_core::destfs::FOLDER_LOCK_NAME;
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    for i in 0..3 {
        let p = write_plain(&src, &format!("{i} - long.wav"));
        let mut b = fs::read(&p).unwrap();
        b.resize(16 * 4096, i as u8);
        fs::write(&p, b).unwrap();
    }
    let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    // A lock file left behind by a crash: not held, so it blocks no one.
    fs::write(dest.join(FOLDER_LOCK_NAME), b"").unwrap();
    let mut po = PlanOptions::new(OrderMethod::Both);
    po.playlist = Some("Mix".into());
    let p = Arc::new(plan(q.tracks(), &dest, &po, &StdFs).unwrap());
    let jdir = t.path().join("journal-1");
    let o = Arc::new(opts(&jdir));
    // Paused before its first file: it holds its locks and waits.
    let control = TransferControl::new();
    control.pause();
    let first = {
        let (control, p, o) = (Arc::clone(&control), Arc::clone(&p), Arc::clone(&o));
        std::thread::spawn(move || TransferEngine::new().run(&p, &StdFs, &o, &control, &NullSink))
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while Journal::list(&jdir).map_or(true, |l| l.is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the first run never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let before: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        dest.join(FOLDER_LOCK_NAME).exists(),
        "held while the transfer runs"
    );

    let mut o2 = opts(&t.path().join("journal-2"));
    o2.conflict = ConflictPolicy::Replace;
    let second = TransferEngine::new().run(&p, &StdFs, &o2, &TransferControl::default(), &NullSink);
    assert_eq!(second.unwrap_err().code, ErrorCode::E110);
    let after: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after, "the refused run touched nothing");

    control.resume();
    let r = first.join().unwrap().unwrap();
    assert_eq!(r.counts.copied_now, 3);
    assert!(verify_destination(&r.journal, &StdFs).ok());
    assert!(!dest.join(FOLDER_LOCK_NAME).exists(), "removed at the end");
    let playlist = fs::read_to_string(dest.join(r.playlist.unwrap())).unwrap();
    assert!(!playlist.contains(FOLDER_LOCK_NAME), "{playlist}");
    // Now the other journal folder may send there.
    TransferEngine::new()
        .run(&p, &StdFs, &o2, &TransferControl::default(), &NullSink)
        .unwrap();
    assert!(!dest.join(FOLDER_LOCK_NAME).exists());
}

/// R-M4: files from an earlier QFO transfer are recognised from the
/// per-destination manifest, and the "replace the earlier set" option removes
/// only those (still unchanged) after the new set is written and verified.
#[test]
fn earlier_transfer_files_can_be_replaced() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    for n in ["a", "b", "c", "d"] {
        write_plain(&src, &format!("{n}.wav"));
    }
    let all = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    let pick = |names: &[&str]| {
        let mut q = all.clone();
        let order: Vec<_> = names
            .iter()
            .map(|n| {
                q.tracks()
                    .iter()
                    .find(|t| t.file_name() == format!("{n}.wav"))
                    .unwrap()
                    .id
            })
            .collect();
        let others: Vec<_> = q.ids().into_iter().filter(|i| !order.contains(i)).collect();
        q.remove(&others);
        q.reorder(&order);
        q
    };
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let mut po = PlanOptions::new(OrderMethod::NumberedPrefix);
    po.journal_dir = Some(jdir.clone());
    let run = |q: &Queue, replace: bool| {
        let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
        let mut o = opts(&jdir);
        o.replace_earlier = replace;
        let r = TransferEngine::new()
            .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
            .unwrap();
        (p, r)
    };

    // Week 1: a, b, c.
    let (p, _) = run(&pick(&["a", "b", "c"]), false);
    assert!(p.earlier_files.is_empty());
    // The user's own files, and an earlier file they changed.
    fs::write(dest.join("notes.txt"), b"mine").unwrap();
    fs::write(dest.join("001 - mine.wav"), b"mine").unwrap();
    let mut c = fs::read(dest.join("003 - c.wav")).unwrap();
    c[0] ^= 1;
    fs::write(dest.join("003 - c.wav"), &c).unwrap();

    // Week 2: d, a. The plan names the earlier files and warns.
    let q2 = pick(&["d", "a"]);
    let p2 = plan(q2.tracks(), &dest, &po, &StdFs).unwrap();
    assert_eq!(
        p2.earlier_files,
        vec!["001 - a.wav", "002 - b.wav", "003 - c.wav"]
    );
    assert!(p2.issues.iter().any(|i| i.code == ErrorCode::E117
        && i.message
            .to_string()
            .starts_with("3 file(s) from an earlier")));
    assert!(p2
        .issues
        .iter()
        .any(|i| i.code == ErrorCode::E117
            && i.message.to_string().starts_with("1 other audio file(s)")));

    let (_, r) = run(&q2, true);
    assert_eq!(r.copied, 2);
    // Removed: the unchanged earlier files not in the new set. Kept: the
    // user's files and the earlier file that changed since.
    assert_eq!(r.removed_earlier, vec!["001 - a.wav", "002 - b.wav"]);
    assert_eq!(
        dir_names(&dest),
        vec![
            "001 - d.wav",
            "001 - mine.wav",
            "002 - a.wav",
            "003 - c.wav",
            "notes.txt"
        ]
    );
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok());
    // The user's "001 - mine.wav" and the changed earlier "003 - c.wav".
    assert_eq!(v.other_audio, 2);
    assert!(!v.folder_in_order());

    // Running week 2 again: the files QFO already copied, unchanged, are
    // skipped, never copied again as "(2)", with or without the option
    // (R11).
    for replace in [true, false] {
        let (_, r) = run(&q2, replace);
        assert_eq!((r.copied, r.skipped), (0, 2));
        assert!(!dir_names(&dest).iter().any(|n| n.contains("(2)")));
        assert!(verify_destination(&r.journal, &StdFs).ok());
    }
    // The manifest only lists files QFO wrote.
    let m = qfo_core::manifest::Manifest::load_for(&jdir, &p2.dest_dir);
    assert!(m
        .files
        .iter()
        .all(|f| !f.name.contains("mine") && f.name != "notes.txt"));
}

/// R-L7: clean-up of a recorded `.qfo-part` only removes QFO's own file:
/// the one whose identity was recorded when it was created, or, if QFO
/// stopped before recording it, an empty one. Someone else's file with the
/// same name is never deleted.
#[test]
fn only_our_own_partial_files_are_cleaned_up() {
    use qfo_core::destfs::DestFs;
    let cases: [(&[u8], u8); 4] = [
        (b"someone else's", 0), // name recorded, no identity: not empty, kept
        (b"someone else's", 1), // identity of another file: kept
        (b"", 0),               // stopped before recording identity: empty, ours
        (b"half written", 2),   // its own recorded identity: ours
    ];
    for (i, (content, id)) in cases.into_iter().enumerate() {
        let t = tempfile::tempdir().unwrap();
        let q = simple_queue(t.path(), 2);
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let p = plan(
            q.tracks(),
            &dest,
            &PlanOptions::new(OrderMethod::NumberedPrefix),
            &StdFs,
        )
        .unwrap();
        let part_name = format!("{}.qfo-part", p.files[0].dest_name);
        let part = dest.join(&part_name);
        fs::write(&part, content).unwrap();
        let other = t.path().join("other");
        fs::write(&other, b"x").unwrap();
        let jdir = t.path().join("j");
        let mut j = Journal::new(&p, 1_000_000_000);
        j.entries[0].status = EntryStatus::InProgress;
        j.entries[0].part_name = Some(part_name);
        j.entries[0].part_id = match id {
            1 => Some(StdFs.file_info(&other).unwrap().0),
            2 => Some(StdFs.file_info(&part).unwrap().0),
            _ => None,
        };
        j.save(&jdir).unwrap();
        let r = TransferEngine::new().run(
            &p,
            &StdFs,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        );
        let ours = i >= 2;
        if ours {
            assert_eq!(r.unwrap().copied, 2, "case {i}");
            assert!(part_files(&dest).is_empty(), "case {i}");
        } else {
            assert_eq!(r.unwrap_err().code, ErrorCode::E112, "case {i}");
            assert_eq!(fs::read(&part).unwrap(), content, "case {i}");
        }
    }
}

/// R-L8: a damaged journal is reported and kept as `.bak`, not silently
/// dropped; the transfer starts afresh.
#[test]
fn damaged_journal_is_reported_and_kept() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 2);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let jdir = t.path().join("j");
    fs::create_dir(&jdir).unwrap();
    let jpath = Journal::path_for(&jdir, &p.dest_dir);
    fs::write(&jpath, b"{ this is not a journal").unwrap();
    let sink = VecSink::new();
    let r = TransferEngine::new()
        .run(&p, &StdFs, &opts(&jdir), &TransferControl::default(), &sink)
        .unwrap();
    assert_eq!(r.copied, 2);
    let problem = r.journal_problem.expect("reported");
    assert!(
        problem.contains("damaged") && problem.contains(".bak"),
        "{problem}"
    );
    assert!(sink.events().iter().any(|e| matches!(
        e,
        Event::JournalDamaged {
            backup: Some(_),
            ..
        }
    )));
    let mut bak = jpath.into_os_string();
    bak.push(".bak");
    assert_eq!(fs::read(bak).unwrap(), b"{ this is not a journal");
    // The new journal is good again.
    assert!(
        Journal::load_for(&jdir, &p.dest_dir)
            .unwrap()
            .unwrap()
            .completed
    );
}

/// R-L9 / R-L12: on resume, files the journal says are done must still be
/// there with their size; a deleted or truncated one is copied again.
#[test]
fn resume_recopies_files_removed_since() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 5);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("journal");
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    // Stop before the 4th file.
    let faulty = FaultyFs::new(Faults {
        disconnect_at_file: Some(3),
        ..Faults::default()
    });
    let err = TransferEngine::new()
        .run(
            &p,
            &faulty,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.file_index, Some(3));
    // Meanwhile: file 2 is deleted, file 3 is cut short.
    fs::remove_file(dest.join(&p.files[1].dest_name)).unwrap();
    let f3 = dest.join(&p.files[2].dest_name);
    let len = fs::metadata(&f3).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&f3)
        .unwrap()
        .set_len(len / 2)
        .unwrap();

    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.resumed_from, 1);
    assert_eq!(r.copied, 5);
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok(), "{:?}", v.problems);
    assert_eq!(v.hashes_matched, 5);
    assert_eq!(r.files[1].name, p.files[1].dest_name);
    // The changed file may be someone's own now: the conflict policy
    // (keep both, by default) applies, so it is not overwritten.
    assert!(r.files[2].name.ends_with("(2).wav"), "{}", r.files[2].name);
    assert_eq!(fs::metadata(&f3).unwrap().len(), len / 2);
}

/// A destination like Windows FAT: times are stored in local time, converted
/// with the UTC offset in force when they are set. Here the offset moves
/// back one hour (daylight saving time ends) after the first file.
struct DstFat {
    calls: std::sync::atomic::AtomicUsize,
}

impl qfo_core::destfs::DestFs for DstFat {
    fn create_new(&self, p: &Path) -> std::io::Result<Box<dyn qfo_core::destfs::DestFile>> {
        StdFs.create_new(p)
    }
    fn open_read(&self, p: &Path) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        StdFs.open_read(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        StdFs.rename(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        StdFs.remove_file(p)
    }
    fn exists(&self, p: &Path) -> std::io::Result<bool> {
        StdFs.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        StdFs.is_dir(p)
    }
    fn sync_dir(&self, d: &Path) -> std::io::Result<()> {
        StdFs.sync_dir(d)
    }
    fn set_times(&self, p: &Path, t: &qfo_core::destfs::Times) -> std::io::Result<()> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let shift = if n == 0 { 0 } else { 3600 };
        let s = |x: SystemTime| x - Duration::from_secs(shift);
        StdFs.set_times(
            p,
            &qfo_core::destfs::Times {
                modified: s(t.modified),
                accessed: s(t.accessed),
                created: t.created.map(s),
            },
        )
    }
    fn list(&self, d: &Path) -> std::io::Result<Vec<qfo_core::destfs::ListedFile>> {
        StdFs.list(d)
    }
    fn free_bytes(&self, d: &Path) -> std::io::Result<u64> {
        StdFs.free_bytes(d)
    }
}

/// R-L10: a daylight-saving change during a transfer to FAT cannot break
/// the time order: a final pass sets every time again with one offset.
#[test]
fn dst_change_during_a_fat_transfer_keeps_the_order() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut po = PlanOptions::new(OrderMethod::SequentialTimestamps);
    po.fs_override = Some(FsInfo {
        kind: FsKind::Fat32,
        name: "vfat".into(),
        free_bytes: None,
    });
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    let fat = DstFat {
        calls: Default::default(),
    };
    let r = TransferEngine::new()
        .run(
            &p,
            &fat,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    let v = verify_destination(&r.journal, &StdFs);
    assert!(v.ok(), "{:?}", v.problems);
}

/// R-L11: two sources whose names differ only by final sigma (one file on
/// NTFS/FAT/exFAT) get distinct destination names.
#[test]
fn names_that_clash_on_ntfs_get_distinct_names() {
    let t = tempfile::tempdir().unwrap();
    write_plain(&t.path().join("a"), "λόγος.wav");
    write_plain(&t.path().join("b"), "λόγοσ.wav");
    let q = queue_from(
        scan(
            &[t.path().join("a"), t.path().join("b")],
            &ScanOptions::default(),
            &NullSink,
        )
        .files,
    );
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut po = PlanOptions::new(OrderMethod::SequentialTimestamps);
    po.fs_override = Some(FsInfo {
        kind: FsKind::Ntfs,
        name: "ntfs".into(),
        free_bytes: None,
    });
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert_eq!(p.files[0].dest_name, "λόγος.wav");
    assert_eq!(p.files[1].dest_name, "λόγοσ (2).wav");
}

/// R-L12: a stop between renaming a file into place and saving the journal
/// (the journal still says "in progress") does not copy that file again:
/// the file in place is hashed against the source and accepted.
#[test]
fn stop_between_rename_and_journal_save() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    // Rewind the journal to the moment after the rename of file 2.
    let mut j = Journal::load_for(&jdir, &p.dest_dir).unwrap().unwrap();
    j.completed = false;
    let e = &mut j.entries[1];
    e.status = EntryStatus::InProgress;
    e.part_name = Some(format!("{}.qfo-part", p.files[1].dest_name));
    e.hash = None;
    j.save(&jdir).unwrap();
    let before = dir_names(&dest);

    let sink = VecSink::new();
    let r = TransferEngine::new()
        .run(&p, &StdFs, &opts(&jdir), &TransferControl::default(), &sink)
        .unwrap();
    assert_eq!(r.resumed_from, 1);
    assert_eq!(r.copied, 3);
    assert_eq!(dir_names(&dest), before, "nothing copied twice");
    let ev = sink.events();
    assert!(!ev
        .iter()
        .any(|e| matches!(e, Event::FileStarted { index: 1, .. })));
    assert!(ev.iter().any(|e| matches!(
        e,
        Event::FileDone {
            index: 1,
            verified: true,
            ..
        }
    )));
    assert!(verify_destination(&r.journal, &StdFs).ok());
}

/// R-L12: after a stopped transfer, the queue changes. The old journal no
/// longer matches: its partial file is cleaned up, its finished files are
/// recorded as earlier QFO files (R-M4), and the new plan runs from the
/// start without mixing in the old numbering.
#[test]
fn resume_after_the_queue_changed() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 4);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let mut po = PlanOptions::new(OrderMethod::NumberedPrefix);
    po.journal_dir = Some(jdir.clone());
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    let size = p.files[0].size;
    let faulty = FaultyFs::new(Faults {
        disconnect_after_bytes: Some(size * 2 + size / 2),
        ..Faults::default()
    });
    let mut o = opts(&jdir);
    o.chunk_size = 4096;
    let err = TransferEngine::new()
        .run(&p, &faulty, &o, &TransferControl::default(), &NullSink)
        .unwrap_err();
    assert_eq!(err.file_index, Some(2));
    assert_eq!(part_files(&dest).len(), 1);

    // The user removes the first track and moves the last to the front.
    let mut q2 = q.clone();
    let ids = q2.ids();
    q2.remove(&[ids[0]]);
    q2.move_items(&[ids[3]], 0);
    let p2 = plan(q2.tracks(), &dest, &po, &StdFs).unwrap();
    assert_ne!(p.id(), p2.id());
    o.replace_earlier = true;
    let r = TransferEngine::new()
        .run(&p2, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(r.resumed_from, 0);
    // "002 - b" is already there, exactly as the stopped run copied it.
    assert_eq!((r.copied, r.skipped), (2, 1));
    assert!(part_files(&dest).is_empty());
    // Only the new set, in the new numbering, is left.
    let names: Vec<String> = r.files.iter().map(|f| f.name.clone()).collect();
    assert_eq!(dir_names(&dest), names);
    assert!(verify_destination(&r.journal, &StdFs).ok());
}

#[test]
fn missing_source_stops_cleanly() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    fs::remove_file(&q.tracks()[1].path).unwrap();
    let err = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::E101);
    assert_eq!(err.file_index, Some(1));
    assert_eq!(dir_names(&dest).len(), 1);
    // Planning again reports the missing file up front.
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let missing = p
        .errors()
        .find(|i| i.code == ErrorCode::E101 && i.index == Some(1))
        .unwrap();
    let name = q.tracks()[1].file_name();
    assert_name_is_typed(&missing.message, &name);
}

/// `name` appears in `m` only as a typed file name (finding S0).
fn assert_name_is_typed(m: &qfo_core::Msg, name: &str) {
    use qfo_core::Detail;
    assert!(m
        .parts()
        .iter()
        .any(|p| matches!(p, Detail::File(f) if f == name)));
    for p in m.parts() {
        let t: &str = match p {
            Detail::Lit(t) => t,
            Detail::System(t) => t,
            _ => continue,
        };
        assert!(!t.contains(name), "{name} in {t:?}");
    }
}

#[test]
fn source_changed_during_copy() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let big = src.join("01 - big.wav");
    let mut bytes = fixture("wav").to_vec();
    bytes.resize(256 * 1024, 0);
    fs::write(&big, &bytes).unwrap();
    let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let slow = FaultyFs::new(Faults {
        write_delay: Some(Duration::from_millis(20)),
        ..Faults::default()
    });
    let mut o = opts(&t.path().join("j"));
    o.chunk_size = 4096;
    let writer = {
        let big = big.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let mut f = fs::OpenOptions::new().append(true).open(big).unwrap();
            std::io::Write::write_all(&mut f, b"edited").unwrap();
        })
    };
    let err = TransferEngine::new()
        .run(&p, &slow, &o, &TransferControl::default(), &NullSink)
        .unwrap_err();
    writer.join().unwrap();
    assert_eq!(err.code, ErrorCode::E102);
    assert!(dir_names(&dest).is_empty());
}

#[test]
fn fat32_limits_are_checked() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let long_name = format!("{}.mp3", "ä".repeat(250));
    write_plain(&src, "ok.mp3");
    let q = queue_from(
        scan(
            std::slice::from_ref(&src),
            &ScanOptions::default(),
            &NullSink,
        )
        .files,
    );
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut po = PlanOptions::new(OrderMethod::NumberedPrefix);
    po.fs_override = Some(FsInfo {
        kind: FsKind::Fat32,
        name: "vfat".into(),
        free_bytes: None,
    });
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert!(!p.is_blocked());
    assert_eq!(p.time_step(), Duration::from_secs(2));
    // A long name is shortened to fit 255 UTF-16 units including ".qfo-part".
    let mut q2 = q.clone();
    q2.push(vec![qfo_core::queue::NewTrack {
        path: src.join(&long_name),
        size: 10,
        tags: Default::default(),
        source_id: None,
    }]);
    let p = plan(q2.tracks(), &dest, &po, &StdFs).unwrap();
    let n = &p.files[1].dest_name;
    assert!(n.encode_utf16().count() + ".qfo-part".len() <= 255);
    assert!(n.starts_with("002 - ") && n.ends_with(".mp3"));
}

/// R-H1 / R-L12: with FAT and exFAT destinations, the times QFO sets still
/// rise strictly in queue order after the 2-second rounding of the DOS time
/// field (what many players read), simulated on the real times written.
#[test]
fn timestamps_survive_fat_and_exfat_rounding() {
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        for i in 0..7 {
            write_plain(&src, &format!("t{i}.wav"));
        }
        let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let mut po = PlanOptions::new(OrderMethod::SequentialTimestamps);
        po.fs_override = Some(FsInfo {
            kind,
            name: format!("{kind:?}"),
            free_bytes: None,
        });
        let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
        assert_eq!(p.time_step(), Duration::from_secs(2), "{kind:?}");
        let report = TransferEngine::new()
            .run(
                &p,
                &StdFs,
                &opts(&t.path().join("j")),
                &TransferControl::default(),
                &NullSink,
            )
            .unwrap();
        let dos: Vec<u64> = report
            .files
            .iter()
            .map(|f| {
                let m = fs::metadata(dest.join(&f.name))
                    .unwrap()
                    .modified()
                    .unwrap();
                m.duration_since(UNIX_EPOCH).unwrap().as_secs() & !1
            })
            .collect();
        assert!(
            dos.windows(2).all(|w| w[0] < w[1]),
            "{kind:?}: {dos:?} tie after 2-second rounding"
        );
    }
}

#[cfg(unix)]
#[test]
fn fat32_rejects_files_of_4_gib() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let big = write_plain(&src, "huge.wav");
    // Sparse: no real disk space is used.
    fs::OpenOptions::new()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(4 * 1024 * 1024 * 1024)
        .unwrap();
    let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut po = PlanOptions::new(OrderMethod::Both);
    po.fs_override = Some(FsInfo {
        kind: FsKind::Fat32,
        name: "vfat".into(),
        free_bytes: Some(u64::MAX),
    });
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    let e105 = p.errors().find(|i| i.code == ErrorCode::E105).unwrap();
    // The name is a typed field, never part of QFO's words (finding S0).
    assert_eq!(
        e105.message.to_string(),
        "'huge.wav' is larger than 4 GB, which FAT32 cannot store"
    );
    assert_name_is_typed(&e105.message, "huge.wav");
    po.fs_override.as_mut().unwrap().kind = FsKind::ExFat;
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert!(!p.errors().any(|i| i.code == ErrorCode::E105));
}

#[test]
fn destination_must_be_a_folder() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 1);
    let err = plan(
        q.tracks(),
        &t.path().join("nope"),
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::E116);
}

#[test]
fn queue_file_round_trip_and_v1_upgrade() {
    let t = tempfile::tempdir().unwrap();
    let q = scanned_sorted_queue(t.path());
    let path = t.path().join("queue.json");
    q.save(&path).unwrap();
    let back = Queue::load(&path).unwrap();
    assert_eq!(back.tracks(), q.tracks());

    // A queue saved by format version 1 still opens with nothing lost.
    let mut text = include_str!("fixtures/queue-v1.json").to_string();
    if cfg!(windows) {
        text = text.replace("\"/music/", "\"C:\\\\music\\\\");
    }
    let v1 = Queue::from_json(text.as_bytes()).unwrap();
    assert_eq!(v1.len(), 3);
    let t0 = &v1.tracks()[0];
    assert_eq!(t0.id.0, 7);
    assert_eq!(t0.tags.title.as_deref(), Some("Intro"));
    assert_eq!(t0.tags.album_artist.as_deref(), Some("The Band"));
    assert_eq!(t0.tags.disc, Some(1));
    assert_eq!(t0.tags.track, Some(1));
    assert!(v1.tracks()[2].tags.compilation);
    assert_eq!(v1.tracks()[1].tags, Default::default());
    let mut v1 = v1;
    let new = v1.push(vec![qfo_core::queue::NewTrack {
        path: q.tracks()[0].path.clone(),
        size: 1,
        tags: Default::default(),
        source_id: None,
    }]);
    assert!(new[0].0 > 9, "new ids must not reuse saved ones");
}

#[test]
fn completed_journal_starts_a_new_transfer() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 2);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    let mut o = opts(&jdir);
    o.now = Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    o.conflict = ConflictPolicy::Skip;
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!((r.copied, r.skipped, r.resumed_from), (0, 2, 0));
}

/// Q2: the journal is a snapshot plus an append-only log. Loading replays
/// the log; an unfinished last line (a crash mid-append) is ignored; a log
/// left from an older snapshot is never replayed; a log that does not fit
/// the snapshot, or names an unsafe file, is "damaged" (E113); the log is
/// compacted into the snapshot once it grows as large as the snapshot.
#[test]
fn journal_log_replay_and_crash_points() {
    use qfo_core::journal::{log_path, JournalLog};
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    // Journals are keyed by the canonical destination, as the planner and
    // the app give it (`/private/var/...` for a macOS temp folder).
    let dest = p.dest_dir.clone();
    let jdir = t.path().join("j");
    let jpath = Journal::path_for(&jdir, &dest);
    let lpath = log_path(&jpath);
    let mut j = Journal::new(&p, 1_000_000_000);
    let mut log = JournalLog::create(&jdir, &mut j).unwrap();
    let snapshot = fs::read(&jpath).unwrap();
    j.entries[0].status = EntryStatus::Done;
    j.entries[0].final_name = Some(j.entries[0].planned_name.clone());
    j.entries[0].hash = Some("ab".repeat(32));
    log.record(&mut j, 0).unwrap();
    j.entries[1].status = EntryStatus::InProgress;
    j.entries[1].part_name = Some(format!("{}.qfo-part", j.entries[1].planned_name));
    log.record(&mut j, 1).unwrap();
    // The snapshot was not rewritten; the changes are in the log.
    assert_eq!(fs::read(&jpath).unwrap(), snapshot);
    let back = Journal::load_for(&jdir, &dest).unwrap().unwrap();
    assert_eq!(back.entries, j.entries);

    let good_log = fs::read(&lpath).unwrap();
    // A crash in the middle of appending: the cut-off line is ignored.
    let mut torn = good_log.clone();
    torn.extend_from_slice(br#"{"index":2,"planned_name":"003"#);
    fs::write(&lpath, &torn).unwrap();
    assert_eq!(
        Journal::load_for(&jdir, &dest).unwrap().unwrap().entries,
        j.entries
    );
    // Garbage in a finished line: damaged.
    let mut bad = good_log.clone();
    bad.extend_from_slice(b"{not json}\n");
    fs::write(&lpath, &bad).unwrap();
    assert_eq!(
        Journal::load_for(&jdir, &dest).unwrap_err().code,
        ErrorCode::E113
    );
    // A line for a file the journal does not have, or with an unsafe name.
    for (index, name, part) in [
        (7, j.entries[0].planned_name.clone(), None),
        (0, "other.wav".to_string(), None),
        (
            0,
            j.entries[0].planned_name.clone(),
            Some("../../x.qfo-part"),
        ),
    ] {
        let mut e = j.entries[0].clone();
        e.index = index;
        e.planned_name = name;
        e.part_name = part.map(String::from);
        let mut bad = good_log.clone();
        bad.extend_from_slice(&serde_json::to_vec(&e).unwrap());
        bad.push(b'\n');
        fs::write(&lpath, &bad).unwrap();
        assert_eq!(
            Journal::load_for(&jdir, &dest).unwrap_err().code,
            ErrorCode::E113,
            "{index}"
        );
    }
    fs::write(&lpath, &good_log).unwrap();

    // Compaction: the log never grows much beyond the snapshot.
    for k in 0..2_000 {
        j.entries[2].size = k;
        log.record(&mut j, 2).unwrap();
        let (s, l) = (
            fs::metadata(&jpath).unwrap().len(),
            fs::metadata(&lpath).unwrap().len(),
        );
        assert!(l <= s.max(64 * 1024) + 1024, "log {l} snapshot {s}");
    }
    let back = Journal::load_for(&jdir, &dest).unwrap().unwrap();
    assert_eq!(back.entries, j.entries);
    assert_ne!(fs::read(&jpath).unwrap(), snapshot);

    // A crash between writing a new snapshot and starting its log: the old
    // log (another id) is not replayed onto the new snapshot.
    let old_log = fs::read(&lpath).unwrap();
    j.entries[2].size = 42;
    log.snapshot(&mut j).unwrap();
    fs::write(&lpath, &old_log).unwrap();
    let back = Journal::load_for(&jdir, &dest).unwrap().unwrap();
    assert_eq!(back.entries[2].size, 42);
    // Journal::save writes a snapshot without a log: a stale log is ignored.
    j.entries[2].size = 7;
    j.save(&jdir).unwrap();
    assert_eq!(
        Journal::load_for(&jdir, &dest).unwrap().unwrap().entries[2].size,
        7
    );
    // Removing the journal removes its log.
    Journal::remove(&jdir, &dest).unwrap();
    assert!(!jpath.exists() && !lpath.exists());
}

/// C1-M4: sending to a folder with numbered names, then again with "keep
/// names", leaves two sets that players interleave. The plan says so, and
/// the read-back reports the other files instead of an unqualified "in
/// order"; replacing the earlier set leaves a folder that is in order as a
/// whole.
#[test]
fn a_second_set_in_the_same_folder_is_not_reported_as_in_order() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 6);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let run = |method: OrderMethod, replace: bool| {
        let mut po = PlanOptions::new(method);
        po.journal_dir = Some(jdir.clone());
        let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
        let mut o = opts(&jdir);
        o.replace_earlier = replace;
        let r = TransferEngine::new()
            .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
            .unwrap();
        (p, verify_destination(&r.journal, &StdFs))
    };
    let (p, v) = run(OrderMethod::Both, false);
    assert!(p.earlier_files.is_empty() && p.other_audio_files == 0);
    assert!(v.folder_in_order(), "{v:?}");

    // Again, keeping names: the numbered set is still there.
    let (p, v) = run(OrderMethod::SequentialTimestamps, false);
    assert_eq!(p.earlier_files.len(), 6);
    assert!(p
        .issues
        .iter()
        .any(|i| i.code == ErrorCode::E117
            && i.message.to_string().contains("players will mix them")));
    assert!(v.ok(), "the new files themselves are in order: {v:?}");
    assert_eq!(v.other_audio, 6);
    assert!(!v.folder_in_order());

    // A third run that replaces the earlier set: only one set is left, and
    // the folder as a whole is in order.
    let (p, v) = run(OrderMethod::Both, true);
    assert_eq!(p.earlier_files.len(), 12, "both earlier sets");
    assert!(v.folder_in_order(), "{v:?}");
    let audio: Vec<String> = dir_names(&dest)
        .into_iter()
        .filter(|n| n.ends_with(".wav"))
        .collect();
    assert_eq!(audio.len(), 6, "{audio:?}");

    // Someone else's audio file in the folder is counted too.
    fs::write(dest.join("zz other.mp3"), b"x").unwrap();
    let mut po = PlanOptions::new(OrderMethod::Both);
    po.journal_dir = Some(jdir.clone());
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert_eq!(p.other_audio_files, 1);
    assert!(p
        .issues
        .iter()
        .any(|i| i.code == ErrorCode::E117
            && i.message.to_string().starts_with("1 other audio file(s)")));
}

/// C1-L7: cancelling a paused transfer leaves it not paused.
#[test]
fn cancelling_clears_pause() {
    let c = TransferControl::new();
    c.pause();
    assert!(c.is_paused());
    c.cancel();
    assert!(c.is_cancelled() && !c.is_paused());
}

/// C1-L8: the plan's first date is the one the transfer gives the first
/// file (the dialog previews it), and a resumed transfer keeps its own.
#[test]
fn the_planned_first_date_is_the_real_one() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 5);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let jdir = t.path().join("j");
    let mut po = PlanOptions::new(OrderMethod::Both);
    po.journal_dir = Some(jdir.clone());
    let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_001);
    let mut o = opts(&jdir);
    o.now = Some(now);
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert_eq!(p.first_date_secs(now), r.journal.base_time_secs);
    let first = dest.join(&r.journal.entries[0].planned_name);
    let mtime = fs::metadata(first)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(mtime, p.first_date_secs(now));
}

/// C1-L9: "not enough space" says how much in MB/GB, not in raw bytes.
#[test]
fn not_enough_space_is_said_in_readable_sizes() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 3);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let small = FaultyFs::new(Faults {
        free_bytes: Some(1_500_000),
        ..Faults::default()
    });
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &small,
    )
    .unwrap();
    let e = p.errors().find(|i| i.code == ErrorCode::E104).unwrap();
    let text = e.message.to_string();
    assert!(
        text.starts_with("not enough free space: 16.8 MB needed")
            && text.ends_with(", 1.5 MB free"),
        "{text}"
    );
    assert_eq!(qfo_core::error::format_bytes(218_114_229), "218 MB");
    assert_eq!(qfo_core::error::format_bytes(512), "512 B");
}

/// A drive that refuses names with emoji the way FAT through FUSE does:
/// "permission denied", although the folder is writable.
struct RefusesEmoji;

impl qfo_core::destfs::DestFs for RefusesEmoji {
    fn create_new(&self, p: &Path) -> std::io::Result<Box<dyn qfo_core::destfs::DestFile>> {
        let name = p.file_name().unwrap().to_string_lossy();
        if name.chars().any(|c| c as u32 > 0xFFFF) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        StdFs.create_new(p)
    }
    fn open_read(&self, p: &Path) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        StdFs.open_read(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        StdFs.rename(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        StdFs.remove_file(p)
    }
    fn exists(&self, p: &Path) -> std::io::Result<bool> {
        StdFs.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        StdFs.is_dir(p)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        StdFs.sync_dir(p)
    }
    fn set_times(&self, p: &Path, t: &qfo_core::destfs::Times) -> std::io::Result<()> {
        StdFs.set_times(p, t)
    }
    fn list(&self, p: &Path) -> std::io::Result<Vec<qfo_core::destfs::ListedFile>> {
        StdFs.list(p)
    }
    fn free_bytes(&self, p: &Path) -> std::io::Result<u64> {
        StdFs.free_bytes(p)
    }
}

/// C1-L10: a drive refusing an emoji name says so (E106, the name), not
/// "read-only or write-protected"; leaves no check file behind; and a drive
/// of unknown kind gets a warning up front.
#[test]
fn a_refused_file_name_is_called_that() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    write_plain(&src, "01 plain.wav");
    write_plain(&src, "02 party \u{1F389}.wav");
    let mut q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    q.sort(SortOptions::default());
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut po = PlanOptions::new(OrderMethod::SequentialTimestamps);
    po.fs_override = Some(FsInfo {
        kind: FsKind::Other,
        name: "fuseblk".into(),
        free_bytes: None,
    });
    let p = plan(q.tracks(), &dest, &po, &RefusesEmoji).unwrap();
    assert!(p.issues.iter().any(|i| i.code == ErrorCode::E106
        && i.message
            .to_string()
            .contains("cannot tell which file system")));
    let e = TransferEngine::new()
        .run(
            &p,
            &RefusesEmoji,
            &opts(&t.path().join("j")),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::E106, "{e:?}");
    assert_eq!(e.file_index, Some(1));
    assert!(
        e.message
            .to_string()
            .starts_with("the drive refused the file name '02 party"),
        "{}",
        e.message
    );
    assert_eq!(e.fix, qfo_core::transfer::NAME_REFUSED_FIX);
    assert_eq!(dir_names(&dest), vec!["01 plain.wav"]);
}

/// C2-L4: sending the same files again writes nothing, and says so: they
/// are "already there", not "skipped", and each file is counted once.
#[test]
fn sending_the_same_files_again_counts_them_as_already_there() {
    let t = tempfile::tempdir().unwrap();
    let q = simple_queue(t.path(), 5);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let o = opts(&t.path().join("journal"));
    let run = || {
        let p = plan(
            q.tracks(),
            &dest,
            &PlanOptions::new(OrderMethod::Both),
            &StdFs,
        )
        .unwrap();
        let sink = VecSink::new();
        let r = TransferEngine::new()
            .run(&p, &StdFs, &o, &TransferControl::default(), &sink)
            .unwrap();
        (r, sink.events())
    };
    let (first, _) = run();
    assert_eq!(first.counts.copied_now, 5);
    let (again, ev) = run();
    assert_eq!(
        again.counts,
        TransferCounts {
            copied_now: 0,
            already_there: 5,
            done_before: 0,
            skipped: 0
        }
    );
    assert_eq!(again.bytes_copied, 0);
    let identical = ev
        .iter()
        .filter(|e| {
            matches!(
                e,
                Event::FileSkipped {
                    identical: true,
                    ..
                }
            )
        })
        .count();
    assert_eq!(identical, 5);
    assert!(ev.iter().any(|e| matches!(
        e,
        Event::TransferFinished {
            copied: 0,
            already_there: 5,
            done_before: 0,
            skipped: 0,
            ..
        }
    )));
}
