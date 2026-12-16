//! Playlists built from any names and titles contain only relative,
//! single-component file names, one per entry.
#![no_main]

use libfuzzer_sys::fuzz_target;
use qfo_core::plan::{m3u8, PlaylistEntry};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let parts: Vec<&str> = text.split('\u{1}').collect();
    let entries: Vec<PlaylistEntry<'_>> = parts
        .chunks(2)
        .map(|c| PlaylistEntry {
            name: c[0],
            display: c.get(1).copied().unwrap_or(""),
            duration_secs: Some(c[0].len() as u64),
        })
        .collect();
    let m = m3u8(&entries);
    assert!(m.starts_with("#EXTM3U\n"));
    assert_eq!(m.lines().count(), 1 + 2 * entries.len());
    for line in m.lines().filter(|l| !l.starts_with('#')) {
        let rel = line.strip_prefix("./").unwrap_or(line);
        assert!(!rel.is_empty() && rel != "." && rel != "..");
        assert!(!rel.contains(['/', '\\', ':']));
        assert!(!std::path::Path::new(rel).is_absolute());
    }
});
