//! Helpers shared by the integration tests: tiny real audio files with tags.
//!
//! The fixtures in `tests/fixtures/` are 0.2 s of silence made with ffmpeg
//! (no tags, bit-exact flags); tests copy them and write tags with lofty.

#![allow(dead_code)]

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::{Accessor, ItemKey, Tag};
use qfo_core::queue::{NewTrack, Queue};
use qfo_core::scan::ScannedFile;
use std::fs;
use std::path::{Path, PathBuf};

pub fn fixture(ext: &str) -> &'static [u8] {
    match ext {
        "mp3" => include_bytes!("../fixtures/tiny.mp3"),
        "flac" => include_bytes!("../fixtures/tiny.flac"),
        "ogg" => include_bytes!("../fixtures/tiny.ogg"),
        "opus" => include_bytes!("../fixtures/tiny.opus"),
        "m4a" => include_bytes!("../fixtures/tiny.m4a"),
        "wav" => include_bytes!("../fixtures/tiny.wav"),
        "aiff" => include_bytes!("../fixtures/tiny.aiff"),
        other => panic!("no fixture for {other}"),
    }
}

/// Tags to write onto a test file.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    pub title: Option<&'static str>,
    pub artist: Option<&'static str>,
    pub album_artist: Option<&'static str>,
    pub album: Option<&'static str>,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub year: Option<u32>,
    pub compilation: bool,
}

pub fn spec(
    artist: &'static str,
    album: &'static str,
    disc: Option<u32>,
    track: Option<u32>,
    title: &'static str,
) -> Spec {
    Spec {
        title: Some(title),
        artist: Some(artist),
        album: Some(album),
        disc,
        track,
        ..Spec::default()
    }
}

/// Writes a small valid audio file of type `ext` at `dir/name` with tags.
pub fn write_track(dir: &Path, name: &str, s: &Spec) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let ext = Path::new(name)
        .extension()
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    fs::write(&path, fixture(&ext)).unwrap();
    let mut tagged = lofty::read_from_path(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut tag = Tag::new(tagged.primary_tag_type());
    if let Some(v) = s.title {
        tag.set_title(v.to_string());
    }
    if let Some(v) = s.artist {
        tag.set_artist(v.to_string());
    }
    if let Some(v) = s.album {
        tag.set_album(v.to_string());
    }
    if let Some(v) = s.album_artist {
        tag.insert_text(ItemKey::AlbumArtist, v.to_string());
    }
    if let Some(v) = s.track {
        tag.set_track(v);
    }
    if let Some(v) = s.disc {
        tag.set_disk(v);
    }
    if let Some(v) = s.year {
        tag.set_date(lofty::tag::items::Timestamp {
            year: v as u16,
            ..Default::default()
        });
    }
    if s.compilation {
        tag.insert_text(ItemKey::FlagCompilation, "1".to_string());
    }
    tagged.insert_tag(tag);
    tagged
        .save_to_path(&path, WriteOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    path
}

/// Writes an untagged copy of a fixture.
pub fn write_plain(dir: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let ext = Path::new(name)
        .extension()
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    let mut bytes = fixture(&ext).to_vec();
    // Make every file's contents unique so hashes tell them apart.
    if ext == "wav" || ext == "aiff" {
        let n = bytes.len();
        for (i, b) in name.bytes().enumerate() {
            bytes[n - 1 - (i % 64)] ^= b;
        }
    }
    fs::write(&path, bytes).unwrap();
    path
}

pub fn queue_from(files: Vec<ScannedFile>) -> Queue {
    let mut q = Queue::new();
    q.push(files.into_iter().map(NewTrack::from).collect());
    q
}

pub fn file_names(q: &Queue) -> Vec<String> {
    q.tracks().iter().map(|t| t.file_name()).collect()
}

/// Names of files in `dir`, sorted.
pub fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

pub fn part_files(dir: &Path) -> Vec<String> {
    dir_names(dir)
        .into_iter()
        .filter(|n| n.ends_with(".qfo-part"))
        .collect()
}
