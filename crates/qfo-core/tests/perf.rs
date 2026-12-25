//! Large-queue stress test: 100,000 tracks through sort, multi-select moves,
//! removal, undo/redo and saving. Runs in a few seconds in the default test
//! profile; the timing printed with `--nocapture`:
//!
//! ```sh
//! cargo test -p qfo-core --test perf -- --nocapture
//! ```

use qfo_core::queue::{NewTrack, Queue, TrackId, HISTORY_STEPS};
use qfo_core::sort::{SortBy, SortOptions};
use qfo_core::tags::TrackTags;
use std::path::PathBuf;
use std::time::Instant;

const N: usize = 100_000;

fn big_queue() -> Queue {
    let artists = [
        "The Beatles",
        "Émile",
        "東京事変",
        "فيروز",
        "ABBA",
        "Zed",
        "björk",
        "🎵 Band",
    ];
    let tracks = (0..N)
        .map(|i| {
            let album = i / 12;
            let root = if cfg!(windows) { "C:\\m" } else { "/m" };
            NewTrack {
                path: PathBuf::from(format!("{root}/{album}/{:02} - track {i}.mp3", i % 12 + 1)),
                size: 1_000 + i as u64,
                tags: TrackTags {
                    title: Some(format!("Title {i}")),
                    artist: Some(artists[(i * 7) % artists.len()].to_string()),
                    album: Some(format!("Album {}", album % 997)),
                    track: if i % 5 == 0 {
                        None
                    } else {
                        Some((i % 12) as u32 + 1)
                    },
                    disc: Some((i % 3) as u32 + 1),
                    ..TrackTags::default()
                },
                source_id: None,
            }
        })
        .rev()
        .collect();
    let mut q = Queue::new();
    q.push(tracks);
    q
}

#[test]
fn hundred_thousand_tracks() {
    let start = Instant::now();
    let mut q = big_queue();
    let original = q.ids();
    let t = Instant::now();
    assert!(q.sort(SortOptions::default()));
    println!("auto-sort: {:?}", t.elapsed());
    let sorted = q.ids();

    // 150 multi-select moves of 100 scattered tracks each.
    let t = Instant::now();
    for k in 0..150usize {
        let ids: Vec<TrackId> = (0..100).map(|j| sorted[(k * 613 + j * 997) % N]).collect();
        q.move_items(&ids, (k * 7919) % N);
    }
    println!("150 moves: {:?}", t.elapsed());
    let moved = q.ids();
    assert_ne!(moved, sorted);

    let t = Instant::now();
    let doomed: Vec<TrackId> = sorted.iter().step_by(10).copied().collect();
    assert_eq!(q.remove(&doomed), N / 10);
    q.sort(SortOptions {
        by: SortBy::Title,
        ignore_the: true,
    });
    println!("remove + title sort: {:?}", t.elapsed());

    // Undo everything back to the sorted order, then redo it all.
    let t = Instant::now();
    assert!(q.undo() && q.undo());
    assert_eq!(q.ids(), moved);
    for _ in 0..150 {
        assert!(q.undo());
    }
    assert_eq!(q.ids(), sorted);
    assert!(q.undo());
    assert_eq!(q.ids(), original);
    let mut redone = 0;
    while q.redo() {
        redone += 1;
    }
    assert!(redone <= HISTORY_STEPS);
    println!("undo/redo {redone} steps: {:?}", t.elapsed());
    assert_eq!(q.len(), N - N / 10);

    let t = Instant::now();
    let json = q.to_json();
    let back = Queue::from_json(json.as_bytes()).unwrap();
    assert_eq!(back.tracks(), q.tracks());
    println!(
        "save + load ({} MB): {:?}",
        json.len() / 1_000_000,
        t.elapsed()
    );
    println!("total: {:?}", start.elapsed());
}

/// L4: queue files are compact and leave out empty fields, so a queue of
/// the scan limit (200,000 tracks) with long, realistic paths and full
/// tags stays well inside the size QFO will load back.
#[test]
fn queue_file_of_the_scan_limit_loads() {
    use qfo_core::queue::MAX_QUEUE_FILE_BYTES;
    use qfo_core::scan::ScanOptions;
    use qfo_core::srcfile::SourceId;
    const SAMPLE: usize = 2_000;
    let root = if cfg!(windows) {
        "C:\\Users\\someone\\Music"
    } else {
        "/home/someone/Music"
    };
    let tracks = (0..SAMPLE)
        .map(|i| NewTrack {
            path: PathBuf::from(format!(
                "{root}/Some Artist Name {i}/An Album Title (Deluxe Edition) {i}/{:02} - A Fairly Long Song Title (feat. Someone Else) {i}.flac",
                i % 20 + 1
            )),
            size: 40_000_000 + i as u64,
            tags: TrackTags {
                title: Some(format!("A Fairly Long Song Title (feat. Someone Else) {i}")),
                artist: Some(format!("Some Artist Name {i} & Friends")),
                album_artist: Some(format!("Some Artist Name {i}")),
                album: Some(format!("An Album Title (Deluxe Edition) {i}")),
                disc: Some(1),
                disc_total: Some(2),
                track: Some(i as u32 % 20 + 1),
                track_total: Some(20),
                duration_ms: Some(245_000),
                year: Some(2024),
                ..TrackTags::default()
            },
            source_id: Some(SourceId::new(2049, 1_000_000_000 + i as u64)),
        })
        .collect();
    let mut q = Queue::new();
    q.push(tracks);
    let json = q.to_json();
    assert!(
        !json.contains("null") && !json.contains("\n  "),
        "compact, no nulls"
    );
    let per_track = json.len() / SAMPLE + 1;
    let at_limit = per_track as u64 * ScanOptions::default().max_files as u64;
    assert!(
        at_limit < MAX_QUEUE_FILE_BYTES,
        "{per_track} bytes per track: {at_limit} bytes at the scan limit"
    );
    assert_eq!(
        Queue::from_json(json.as_bytes()).unwrap().tracks(),
        q.tracks()
    );
}

/// Q2: recording a 100,000-file transfer in the manifest is linear (it was
/// quadratic: minutes at the end of a large transfer).
#[test]
fn manifest_of_a_hundred_thousand_files() {
    use qfo_core::manifest::{Manifest, ManifestEntry};
    let dest = PathBuf::from(if cfg!(windows) { "C:\\d" } else { "/d" });
    let mut m = Manifest::new(&dest);
    let t = Instant::now();
    m.record_all((0..N).map(|i| ManifestEntry {
        name: format!("{:06} - Track {i}.mp3", i + 1),
        size: i as u64,
        hash: "00".repeat(32),
    }));
    // Again, half of them renamed only in case: replaced, not added.
    m.record_all((0..N / 2).map(|i| ManifestEntry {
        name: format!("{:06} - TRACK {i}.MP3", i + 1),
        size: 1,
        hash: "11".repeat(32),
    }));
    assert_eq!(m.files.len(), N);
    println!("manifest record 150,000: {:?}", t.elapsed());
    assert!(t.elapsed().as_secs() < 30);
}

/// Q2: transfer speed must not fall with the length of the queue (the
/// journal was rewritten in full several times per file: 100,000 tiny
/// files ran at about 20 files/s). Copies 2,000 and then 20,000 tiny files
/// into a temporary folder and compares files per second. Slow in debug
/// builds, so ignored by default:
///
/// ```sh
/// cargo test --release -p qfo-core --test perf -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn transfer_rate_does_not_fall_with_queue_length() {
    use qfo_core::destfs::StdFs;
    use qfo_core::events::NullSink;
    use qfo_core::plan::{plan, OrderMethod, PlanOptions};
    use qfo_core::scan::{scan, ScanOptions};
    use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions};
    let wav = include_bytes!("fixtures/tiny.wav");
    let rate = |n: usize| {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        for i in 0..n {
            let dir = src.join(format!("{:03}", i / 1000));
            std::fs::create_dir_all(&dir).unwrap();
            let mut b = wav.to_vec();
            let tag = i.to_string();
            let l = b.len();
            b[l - tag.len()..].copy_from_slice(tag.as_bytes());
            std::fs::write(dir.join(format!("{:04} - t{i}.wav", i % 1000)), b).unwrap();
        }
        let report = scan(&[src], &ScanOptions::default(), &NullSink);
        let mut q = Queue::new();
        q.push(report.files.into_iter().map(Into::into).collect());
        let dest = t.path().join("dest");
        std::fs::create_dir(&dest).unwrap();
        let p = plan(
            q.tracks(),
            &dest,
            &PlanOptions::new(OrderMethod::NumberedPrefix),
            &StdFs,
        )
        .unwrap();
        let o = TransferOptions::new(t.path().join("j"));
        let start = Instant::now();
        let r = TransferEngine::new()
            .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
            .unwrap();
        assert_eq!(r.copied, n);
        let per_sec = n as f64 / start.elapsed().as_secs_f64();
        println!("{n} files: {per_sec:.0} files/s");
        per_sec
    };
    let small = rate(2_000);
    let large = rate(20_000);
    assert!(
        large * 2.0 >= small,
        "20,000 files at {large:.0}/s, 2,000 at {small:.0}/s"
    );
}
