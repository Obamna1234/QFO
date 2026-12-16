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

/// P-L3: 100,000 remembered names that share a first word cost no more
/// than one when free text is scrubbed (a trie, not a bucket per word).
#[test]
fn names_sharing_a_first_word_stay_fast() {
    use std::time::{Duration, Instant};
    let log = Log::new(ScrubContext::default());
    for i in 0..100_000u32 {
        log.record(Entry::info().folder(format!("The Band {i:x}q")));
    }
    let text = "the ".repeat(500);
    let t = Instant::now();
    for _ in 0..20 {
        log.record(Entry::error().text(text.clone()));
    }
    let _ = log.export(ExportOptions::default());
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    // Still matched: a remembered name in free text is hidden.
    log.record(Entry::error().text("copy of The Band 1fq failed"));
    let v = log.view(0, false);
    assert_eq!(v.lines.last().unwrap().text, "copy of <folder-32> failed");
}

/// Text full of quotes or separators takes linear time.
#[test]
fn hostile_free_text_stays_fast() {
    use std::time::{Duration, Instant};
    for p in [
        "'".repeat(2048),
        "/a".to_string() + &" b/c".repeat(700),
        "C:\\ ".repeat(500),
        "~/ ".repeat(700),
        "\"".repeat(2048),
    ] {
        let log = Log::new(ScrubContext::default());
        let t = Instant::now();
        for _ in 0..100 {
            log.record(Entry::error().text(p.clone()).fix_text(p.clone()));
        }
        let _ = log.export(ExportOptions::default());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }
}

/// P-L3, R11: a view or a copy scrubs without holding the entries, so a
/// crash entry from the panic hook is never dropped while one runs.
#[test]
fn recording_never_waits_for_a_copy() {
    use std::sync::Arc;
    let log = Arc::new(Log::new(ScrubContext::new(&["/home/bob"], &["bob"])));
    for i in 0..5_000u32 {
        log.record(Entry::error().text(format!(
            "{i} cannot open /home/bob/Music/Some Album {i}/Track {i}.mp3: {}",
            "Permission denied (os error 13) ".repeat(40)
        )));
    }
    let l2 = Arc::clone(&log);
    let copier = std::thread::spawn(move || {
        for _ in 0..3 {
            let _ = l2.export(ExportOptions::default());
        }
    });
    for _ in 0..20 {
        assert!(log.try_record(Entry::error().t("crash")));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    copier.join().unwrap();
    assert!(log.view(0, false).lines.iter().any(|l| l.text == "crash"));
}

/// R5, P-L2: what the scrubber remembers is capped; once full, file and
/// folder names are hidden even with "Include full file names", instead
/// of being forgotten.
#[test]
fn remembered_names_are_capped() {
    let log = Log::new(ScrubContext::new(&["/home/zq7user"], &["zq7user"]));
    for i in 0..20_000u32 {
        let name = format!("{i:08}{}", "Wq".repeat(500));
        log.record(
            Entry::info()
                .t("File: copied ")
                .file(format!("{name}.mp3"))
                .t(" in ")
                .folder(format!("F{name}")),
        );
    }
    assert!(
        log.learnt_bytes() < qfo_log::MAX_LEARNT_BYTES + 64 * 1024,
        "{}",
        log.learnt_bytes()
    );
    log.record(Entry::info().t("copied ").file("Late Name.mp3"));
    let e = log.export(ExportOptions {
        include_names: true,
        ..Default::default()
    });
    assert!(!e.text.contains("WqWq"));
    assert!(!e.text.contains("Late Name"));
    assert!(e.text.contains("too many names"), "{}", &e.text[..300]);
    assert!(e.text.contains("copied <file-*>.mp3"));
    // Clearing starts afresh.
    log.clear();
    log.record(Entry::info().t("copied ").file("Late Name.mp3"));
    let e = log.export(ExportOptions {
        include_names: true,
        ..Default::default()
    });
    assert!(e.text.contains("copied Late Name.mp3"));
}
