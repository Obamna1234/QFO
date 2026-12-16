//! The tag reader must never panic on any bytes, and must keep text bounded.
#![no_main]

use libfuzzer_sys::fuzz_target;
use qfo_core::tags::{read_tags_from_bytes, MAX_TEXT_BYTES};

fuzz_target!(|data: &[u8]| {
    let (tags, _) = read_tags_from_bytes(data, "fuzz.mp3");
    for s in [&tags.title, &tags.artist, &tags.album, &tags.album_artist]
        .into_iter()
        .flatten()
    {
        assert!(s.len() <= MAX_TEXT_BYTES);
        assert!(!s.chars().any(char::is_control));
    }
    let _ = qfo_core::audio::sniff_bytes(data);
});
