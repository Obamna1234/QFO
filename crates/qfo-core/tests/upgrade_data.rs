//! Upgrade data test (Sevbify's "load a file from an older version"): queue
//! files and resume journals written in the earliest formats QFO ever saved
//! (`tests/fixtures/upgrade/`) still load with today's code, lose nothing,
//! and still work: the old queue transfers, the old journal verifies, and a
//! format-2 journal with its log resumes where it stopped.
//!
//! The fixtures are written the way the first versions wrote them (pretty
//! JSON, every empty field spelled out as `null`, file identities without a
//! size and date stamp, no journal log). `@ROOT@` stands for the test's own
//! temporary folder, so the paths are real and absolute on every system.
//! Never edit a fixture to make this test pass: a failure means today's code
//! would lose a user's saved data.

mod common;

use qfo_core::destfs::{ReadBack, StdFs};
use qfo_core::events::NullSink;
use qfo_core::journal::{EntryStatus, Journal, JournalEntry};
use qfo_core::plan::{plan, OrderMethod, PlanOptions};
use qfo_core::queue::Queue;
use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const QUEUE_V1: &str = include_str!("fixtures/upgrade/queue-v1-earliest.json");
const JOURNAL_V1: &str = include_str!("fixtures/upgrade/journal-v1-earliest.json");
const JOURNAL_V2: &str = include_str!("fixtures/upgrade/journal-v2.json");
const JOURNAL_V2_LOG: &str = include_str!("fixtures/upgrade/journal-v2-log.jsonl");

/// The two copied files the old journals describe (their BLAKE3 hashes are
/// in the fixtures).
const FIRST: &[u8] = b"QFO upgrade fixture: first track\n";
const SECOND: &[u8] = b"QFO upgrade fixture: second track\n";

/// A fixture with `@ROOT@` replaced by `root`, escaped for JSON (and the
/// line ends a Windows checkout may have changed put back).
fn fixture(text: &str, root: &Path) -> String {
    let root = root
        .to_str()
        .expect("UTF-8 temp path")
        .replace('\\', "\\\\");
    text.replace("\r\n", "\n").replace("@ROOT@", &root)
}

#[test]
fn earliest_queue_file_loads_with_every_field() {
    let t = tempfile::tempdir().unwrap();
    let q = Queue::from_json(fixture(QUEUE_V1, t.path()).as_bytes()).unwrap();
    assert_eq!(q.len(), 3);
    let ids: Vec<u64> = q.ids().iter().map(|i| i.0).collect();
    assert_eq!(ids, [1, 3, 2], "saved order kept");
    let first = &q.tracks()[0];
    assert!(first.path.ends_with("music/Night Drive/CD1/track 1.mp3"));
    assert_eq!(first.size, 1234);
    assert_eq!(first.tags.title.as_deref(), Some("Ignition"));
    assert_eq!(first.tags.artist.as_deref(), Some("The Lanterns"));
    assert_eq!(first.tags.album.as_deref(), Some("Night Drive"));
    assert_eq!(first.tags.album_artist, None);
    assert_eq!((first.tags.disc, first.tags.disc_total), (Some(1), Some(2)));
    assert_eq!(
        (first.tags.track, first.tags.track_total),
        (Some(1), Some(10))
    );
    assert_eq!(first.tags.year, Some(2019));
    assert_eq!(first.tags.duration_ms, Some(200));
    // A file identity from before identities had a size and date stamp.
    let id = first.source_id.as_ref().expect("source id kept");
    assert_eq!((id.dev, id.ino), (2049, 1311));
    assert!(id.stamp.is_none());
    assert_eq!(q.tracks()[1].tags.track, Some(10));
    let memo = &q.tracks()[2];
    assert!(memo.tags.from_file_name);
    assert_eq!(memo.tags.title.as_deref(), Some("Voice memo 12"));
    assert_eq!(memo.tags.artist, None);
    // Saving it again writes today's format, which loads to the same queue.
    let again = Queue::from_json(q.to_json().as_bytes()).unwrap();
    assert_eq!(again.tracks(), q.tracks());
}

#[test]
fn earliest_queue_file_still_transfers_in_order() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let q = Queue::from_json(fixture(QUEUE_V1, root).as_bytes()).unwrap();
    // The music the old queue names, at the same paths.
    let mut tracks = q.tracks().to_vec();
    for (i, tr) in tracks.iter_mut().enumerate() {
        let ext = tr.path.extension().unwrap().to_str().unwrap().to_string();
        fs::create_dir_all(tr.path.parent().unwrap()).unwrap();
        let mut bytes = common::fixture(&ext).to_vec();
        bytes.extend_from_slice(format!("unique {i}").as_bytes());
        fs::write(&tr.path, &bytes).unwrap();
        tr.size = bytes.len() as u64;
        // The fixture's file identity came from another computer: on this
        // one it names a different file, which QFO rightly refuses to copy.
        tr.source_id = None;
    }
    let dest = root.join("out");
    fs::create_dir_all(&dest).unwrap();
    let p = plan(&tracks, &dest, &PlanOptions::new(OrderMethod::Both), &StdFs).unwrap();
    let journal_dir = root.join("journal");
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &TransferOptions::new(&journal_dir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.copied, 3);
    let j = Journal::load(&journal_dir).unwrap().unwrap();
    let report = verify_destination(&j, &StdFs);
    assert!(report.ok(), "{:?}", report.problems);
    assert_eq!(report.hashes_matched, 3);
    // Byte-identical, in the saved order (disc 1 track 1, track 10, memo).
    let mut names: Vec<String> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".m3u8"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 3, "{names:?}");
    for (name, tr) in names.iter().zip(&tracks) {
        assert_eq!(
            fs::read(dest.join(name)).unwrap(),
            fs::read(&tr.path).unwrap(),
            "{name}"
        );
    }
}

/// Writes the two files the old journals recorded, with the dates the
/// "both" method gives them.
fn copied_files(dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for (i, (name, bytes)) in [("1 - Ignition.mp3", FIRST), ("2 - Tunnel.mp3", SECOND)]
        .into_iter()
        .enumerate()
    {
        let p = dest.join(name);
        fs::write(&p, bytes).unwrap();
        let when = UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 2 * i as u64);
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }
}

#[test]
fn earliest_journal_loads_and_its_transfer_still_verifies() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("journals");
    let dest = t.path().join("dest");
    copied_files(&dest);
    fs::create_dir_all(&dir).unwrap();
    // Saved where today's QFO looks for the journal of that destination.
    fs::write(
        Journal::path_for(&dir, &dest),
        fixture(JOURNAL_V1, t.path()),
    )
    .unwrap();
    let j = Journal::load_for(&dir, &dest)
        .unwrap()
        .expect("journal found");
    assert_eq!(j.version, 1);
    assert_eq!(j.method, OrderMethod::Both);
    assert_eq!((j.base_time_secs, j.step_secs), (1_700_000_000, 2));
    assert!(j.completed);
    assert_eq!(j.log_id, None);
    assert_eq!(j.entries.len(), 2);
    let e0: &JournalEntry = &j.entries[0];
    assert_eq!(e0.status, EntryStatus::Done);
    assert_eq!(e0.final_name.as_deref(), Some("1 - Ignition.mp3"));
    assert_eq!(e0.part_name, None);
    assert_eq!(e0.part_id, None);
    assert!(!e0.in_place);
    assert_eq!(e0.read_back, Some(ReadBack::Device));
    assert_eq!(j.entries[1].read_back, None);
    assert_eq!(j.first_unfinished(), None);
    // Today's verifier reads the old transfer back: sizes, BLAKE3, order.
    let report = verify_destination(&j, &StdFs);
    assert!(report.ok(), "{:?}", report.problems);
    assert_eq!((report.checked, report.hashes_matched), (2, 2));
    // A changed file is still caught with the old journal.
    fs::write(
        dest.join("2 - Tunnel.mp3"),
        b"QFO upgrade fixture: changed track\n",
    )
    .unwrap();
    assert!(!verify_destination(&j, &StdFs).ok());
}

#[test]
fn format_2_journal_with_its_log_resumes_where_it_stopped() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("journals");
    let dest = t.path().join("dest2");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&dest).unwrap();
    let path = Journal::path_for(&dir, &dest);
    fs::write(&path, fixture(JOURNAL_V2, t.path())).unwrap();
    fs::write(
        qfo_core::journal::log_path(&path),
        fixture(JOURNAL_V2_LOG, t.path()),
    )
    .unwrap();
    let j = Journal::load_for(&dir, &dest)
        .unwrap()
        .expect("journal found");
    assert_eq!(j.version, 2);
    assert_eq!(j.method, OrderMethod::NumberedPrefix);
    assert!(!j.completed);
    // The log's complete lines are replayed; its cut-off last line (a crash
    // mid-write) is ignored.
    assert_eq!(j.entries[0].status, EntryStatus::Done);
    assert_eq!(j.entries[1].status, EntryStatus::Done);
    assert_eq!(j.entries[1].read_back, Some(ReadBack::MaybeCached));
    assert_eq!(j.entries[2].status, EntryStatus::InProgress);
    assert_eq!(
        j.entries[2].part_name.as_deref(),
        Some("3 - Voice memo 12.wav.qfo-part")
    );
    assert_eq!(j.first_unfinished(), Some(2));
}
