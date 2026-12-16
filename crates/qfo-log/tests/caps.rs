//! The log's size limits hold however much is recorded.

use qfo_log::{Entry, ExportOptions, Log, ScrubContext, MAX_BYTES, MAX_ENTRIES, MAX_EXPORT_BYTES};

#[test]
fn caps_hold_under_a_million_entries() {
    let log = Log::new(ScrubContext::new(&["/home/bob"], &["bob"]));
    log.set_debug(true);
    let big = "x".repeat(4000);
    for i in 0..1_000_000u64 {
        let e = match i % 100 {
            0 => Entry::error().code("QFO-E104").text(big.clone()),
            1 => Entry::info()
                .t("File ")
                .n(i)
                .t(": ")
                .file(format!("track {}.mp3", i % 5000)),
            2 => Entry::warning().file_path(format!("/home/bob/Music/{}/a.mp3", i % 300)),
            _ => Entry::debug().t("tick ").n(i),
        };
        log.record(e);
        if i % 100_000 == 0 {
            assert!(log.len() <= MAX_ENTRIES);
            assert!(log.bytes() <= MAX_BYTES);
        }
    }
    let v = log.view(0, false);
    assert_eq!(v.entries, MAX_ENTRIES);
    assert!(v.bytes <= MAX_BYTES);
    assert_eq!(v.next_seq, 1_000_000);
    assert_eq!(v.first_seq, 1_000_000 - MAX_ENTRIES as u64);
    assert_eq!(v.lines.len(), MAX_ENTRIES);
    let c = v.counts;
    assert_eq!(c.debug + c.info + c.warning + c.error, MAX_ENTRIES);
    assert_eq!(v.lines.last().unwrap().text, "tick 999999");
    let e = log.export(ExportOptions::default());
    assert!(e.bytes <= MAX_EXPORT_BYTES);
}

#[test]
fn only_big_entries_still_fit_the_byte_cap() {
    let log = Log::new(ScrubContext::default());
    for _ in 0..5_000 {
        log.record(Entry::info().text("y".repeat(3000)).file("z".repeat(3000)));
    }
    assert!(log.bytes() <= MAX_BYTES);
    assert!(log.len() < MAX_ENTRIES);
    assert!(!log.is_empty());
}
