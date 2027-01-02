//! Reading music tags safely.
//!
//! Tags come from untrusted files, so reading is bounded:
//! - cover art and other pictures are never loaded or decoded;
//! - lofty's per-item allocation limit is lowered to [`TAG_ALLOCATION_LIMIT`];
//! - lofty reads a whole ID3v2 tag or Ogg comment packet into memory before
//!   that limit applies, so their declared sizes are checked first and tags
//!   larger than [`MAX_TAG_BYTES`] are not read (finding M1);
//! - compressed ID3v2 frames are never inflated (lofty's
//!   `id3v2_compression_support` feature is off; finding H1);
//! - the reading done for one file's tags is limited by [`TAG_READ_BUDGET`];
//! - every text field is cleaned of control characters and capped at
//!   [`MAX_TEXT_BYTES`] bytes of UTF-8, and all text fields of one track
//!   together at [`MAX_TRACK_TEXT_BYTES`] (finding N2: bytes, not
//!   characters, so 4-byte emoji cannot make tags four times larger);
//! - a file that cannot be parsed (or that makes the parser panic) falls back
//!   to information taken from its file name.

use crate::naming::{leading_number, split_extension};
use lofty::config::{apply_global_options, GlobalOptions, ParseOptions, ParsingMode};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

/// The longest text field QFO keeps, in bytes of UTF-8 (cut at a character
/// boundary).
pub const MAX_TEXT_BYTES: usize = 512;

/// The most bytes of text (title, artist, album artist, album together)
/// QFO keeps for one track. With [`MAX_TEXT_BYTES`] this bounds the memory
/// a scan and the size a saved queue need per track (finding N2).
pub const MAX_TRACK_TEXT_BYTES: usize = 2048;

/// The most memory lofty may allocate for any one tag item.
pub const TAG_ALLOCATION_LIMIT: usize = 8 * 1024 * 1024;

/// The largest ID3v2 tag or Ogg comment packet QFO reads. Bigger ones (in
/// practice only huge embedded pictures, or hostile files) fall back to the
/// file name.
pub const MAX_TAG_BYTES: u64 = 16 * 1024 * 1024;

/// How much reading one file on this computer may cost while its tags and
/// duration are looked for (phones have their own, smaller budget). Bytes
/// given to the tag reader count, and so does a full buffer for every jump
/// to another part of the file. That is several times what the largest
/// accepted tag needs, and enough for the duration of ordinary files of many
/// hours; past it a file keeps its tags but may show no duration.
pub const TAG_READ_BUDGET: u64 = 64 * 1024 * 1024;

/// The buffer used to read tags from a file on this computer.
const READ_BUFFER: usize = 8 * 1024;

/// Track and disc numbers above this are treated as missing.
const MAX_NUMBER: u32 = 9999;

/// The metadata QFO uses for sorting and display.
/// Missing values are left out when saved (finding L4: smaller queue files).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrackTags {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_total: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_total: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(skip_serializing_if = "is_false")]
    pub compilation: bool,
    /// True when the tags could not be read and the title came from the file name.
    #[serde(skip_serializing_if = "is_false")]
    pub from_file_name: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The longest prefix of `s` of at most `max` bytes that ends at a
/// character boundary.
fn prefix_within(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Cleans a text field: drops control characters, caps it at
/// [`MAX_TEXT_BYTES`] bytes (at a character boundary) and trims it.
pub fn clean_text(s: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(s.len().min(MAX_TEXT_BYTES));
    for c in s.chars().filter(|c| !c.is_control()) {
        if cleaned.len() + c.len_utf8() > MAX_TEXT_BYTES {
            break;
        }
        cleaned.push(c);
    }
    let t = cleaned.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Cleans every text field of `t` (see [`clean_text`]) and caps them
/// together at [`MAX_TRACK_TEXT_BYTES`]: fields are kept in the order
/// title, artist, album artist, album; one that does not fit in what is
/// left is shortened (at a character boundary) or dropped.
pub fn clean_tags(t: &mut TrackTags) {
    let mut left = MAX_TRACK_TEXT_BYTES;
    for slot in [
        &mut t.title,
        &mut t.artist,
        &mut t.album_artist,
        &mut t.album,
    ] {
        *slot = slot
            .as_deref()
            .and_then(clean_text)
            .and_then(|s| clean_text(prefix_within(&s, left)));
        left -= slot.as_ref().map_or(0, String::len);
    }
}

fn number(n: Option<u32>) -> Option<u32> {
    n.filter(|&v| v > 0 && v <= MAX_NUMBER)
}

fn parse_options() -> ParseOptions {
    ParseOptions::new()
        .read_cover_art(false)
        .read_properties(true)
        .read_tags(true)
        .parsing_mode(ParsingMode::BestAttempt)
}

fn apply_limits() {
    apply_global_options(
        GlobalOptions::new()
            .allocation_limit(TAG_ALLOCATION_LIMIT)
            .use_custom_resolvers(false)
            .preserve_format_specific_items(false),
    );
}

fn year_from(tag: &Tag) -> Option<u16> {
    if let Some(d) = tag.date() {
        if (1..=9999).contains(&d.year) {
            return Some(d.year);
        }
    }
    for key in [ItemKey::Year, ItemKey::RecordingDate, ItemKey::ReleaseDate] {
        if let Some(s) = tag.get_string(key) {
            let digits: String = s.trim().chars().take(4).collect();
            if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(y) = digits.parse::<u16>() {
                    if y > 0 {
                        return Some(y);
                    }
                }
            }
        }
    }
    None
}

fn is_true(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

/// Fills empty fields of `out` from `tag`.
fn merge_tag(out: &mut TrackTags, tag: &Tag) {
    fn fill(slot: &mut Option<String>, v: Option<std::borrow::Cow<'_, str>>) {
        if slot.is_none() {
            *slot = v.and_then(|s| clean_text(&s));
        }
    }
    fill(&mut out.title, tag.title());
    fill(&mut out.artist, tag.artist());
    fill(&mut out.album, tag.album());
    if out.album_artist.is_none() {
        out.album_artist = tag.get_string(ItemKey::AlbumArtist).and_then(clean_text);
    }
    out.track = out.track.or(number(tag.track()));
    out.track_total = out.track_total.or(number(tag.track_total()));
    out.disc = out.disc.or(number(tag.disk()));
    out.disc_total = out.disc_total.or(number(tag.disk_total()));
    out.year = out.year.or_else(|| year_from(tag));
    if !out.compilation {
        out.compilation = tag
            .get_string(ItemKey::FlagCompilation)
            .map(is_true)
            .unwrap_or(false);
    }
}

/// Information taken from a file name when tags are missing or unreadable:
/// the title is the name without its extension and leading track number.
pub fn tags_from_file_name(file_name: &str) -> TrackTags {
    let (stem, _) = split_extension(file_name);
    let mut title = stem;
    if leading_number(file_name).is_some() {
        // Drop "Disc 2 - 05", "03 - ", "3. " and similar from the front.
        let lower = stem.to_lowercase();
        let mut cut = 0;
        for word in ["disc", "disk", "cd"] {
            if lower.starts_with(word) {
                cut = word.len();
                break;
            }
        }
        let bytes = stem.as_bytes();
        while cut < bytes.len() && (bytes[cut].is_ascii_digit() || b" _.-)]".contains(&bytes[cut]))
        {
            cut += 1;
        }
        if cut < stem.len() && stem.is_char_boundary(cut) {
            title = &stem[cut..];
        }
    }
    TrackTags {
        title: clean_text(title).or_else(|| clean_text(stem)),
        from_file_name: true,
        ..TrackTags::default()
    }
}

/// Reads exactly `buf.len()` bytes, or returns false at the end of the data.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => return Ok(false),
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// The size of the ID3v2 tag at the start of the data, if there is a valid one.
fn id3v2_size(head: &[u8; 10]) -> Option<u64> {
    if &head[..3] != b"ID3" || head[6..10].iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    let body = head[6..10]
        .iter()
        .fold(0u64, |acc, &b| (acc << 7) | u64::from(b));
    let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + body + footer)
}

/// The length of the second packet (the comment header) of the first
/// logical Ogg stream, summed from page headers without reading page data.
/// Stops as soon as it exceeds [`MAX_TAG_BYTES`]. `None` if the data is not
/// Ogg or ends first.
fn ogg_comment_len<R: Read + Seek>(r: &mut R) -> std::io::Result<Option<u64>> {
    const MAX_PAGES: usize = 100_000;
    let mut serial = None;
    let mut packet = 0usize;
    let mut len = 0u64;
    for _ in 0..MAX_PAGES {
        let mut h = [0u8; 27];
        if !read_full(r, &mut h)? || &h[..4] != b"OggS" {
            return Ok(None);
        }
        let s = u32::from_le_bytes([h[14], h[15], h[16], h[17]]);
        let mut lacing = vec![0u8; usize::from(h[26])];
        if !read_full(r, &mut lacing)? {
            return Ok(None);
        }
        let data: u64 = lacing.iter().map(|&l| u64::from(l)).sum();
        if *serial.get_or_insert(s) == s {
            for &l in &lacing {
                if packet == 1 {
                    len += u64::from(l);
                    if len > MAX_TAG_BYTES {
                        return Ok(Some(len));
                    }
                }
                if l < 255 {
                    if packet == 1 {
                        return Ok(Some(len));
                    }
                    packet += 1;
                }
            }
        }
        r.seek(std::io::SeekFrom::Current(data as i64))?;
    }
    Ok(None)
}

/// Refuses tags whose declared size is over [`MAX_TAG_BYTES`], before lofty
/// would read them into memory whole. Leaves the reader at the start.
fn check_tag_sizes<R: Read + Seek>(r: &mut R) -> Result<(), String> {
    let too_big = || format!("the tags are larger than {MAX_TAG_BYTES} bytes and were not read");
    let io = |e: std::io::Error| e.to_string();
    r.seek(std::io::SeekFrom::Start(0)).map_err(io)?;
    let mut head = [0u8; 10];
    if read_full(r, &mut head).map_err(io)? {
        if id3v2_size(&head).is_some_and(|n| n > MAX_TAG_BYTES) {
            return Err(too_big());
        }
        if &head[..4] == b"OggS" {
            r.seek(std::io::SeekFrom::Start(0)).map_err(io)?;
            if ogg_comment_len(r)
                .map_err(io)?
                .is_some_and(|n| n > MAX_TAG_BYTES)
            {
                return Err(too_big());
            }
        }
    }
    r.seek(std::io::SeekFrom::Start(0)).map_err(io)?;
    Ok(())
}

fn read_with<R: Read + Seek>(mut reader: R, duration: bool) -> Result<TrackTags, String> {
    check_tag_sizes(&mut reader)?;
    apply_limits();
    let tagged = Probe::new(reader)
        .options(parse_options().read_properties(duration))
        .guess_file_type()
        .map_err(|e| e.to_string())?
        .read()
        .map_err(|e| e.to_string())?;
    let mut out = TrackTags::default();
    if let Some(primary) = tagged.primary_tag() {
        merge_tag(&mut out, primary);
    }
    for tag in tagged.tags() {
        merge_tag(&mut out, tag);
    }
    let ms = tagged.properties().duration().as_millis();
    if ms > 0 {
        out.duration_ms = u64::try_from(ms).ok();
    }
    clean_tags(&mut out);
    Ok(out)
}

fn guarded<R: Read + Seek>(reader: R, duration: bool) -> Result<TrackTags, String> {
    match catch_unwind(AssertUnwindSafe(|| read_with(reader, duration))) {
        Ok(r) => r,
        Err(_) => Err("the tag reader failed on this file".to_string()),
    }
}

/// A file that stops giving bytes, with an error, once `left` is used up.
/// Short seeks stay inside the buffer instead of emptying it, because some
/// formats are read by hopping from frame to frame.
struct Budgeted<'a> {
    inner: BufReader<&'a File>,
    pos: u64,
    left: u64,
}

impl Read for Budgeted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Err(std::io::Error::other(
                "QFO stopped reading this file: it asked for too much of it",
            ));
        }
        let most = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..most])?;
        self.pos += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

impl Seek for Budgeted<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let hop = match to {
            SeekFrom::Current(by) => Some(by),
            SeekFrom::Start(at) => i64::try_from(i128::from(at) - i128::from(self.pos)).ok(),
            SeekFrom::End(_) => None,
        };
        self.pos = match hop.and_then(|by| Some((by, self.pos.checked_add_signed(by)?))) {
            Some((by, at)) => {
                self.inner.seek_relative(by)?;
                at
            }
            None => self.inner.seek(to)?,
        };
        // A jump makes the next read fetch a new buffer. Steps to the next
        // frame and small steps back are ordinary reading.
        if !hop.is_some_and(|by| (-1024..=READ_BUFFER as i64).contains(&by)) {
            self.left = self.left.saturating_sub(READ_BUFFER as u64);
        }
        Ok(self.pos)
    }
}

/// The tags of `file`, spending at most `budget` on tags and duration. If
/// that is used up and nothing could be read, the tags alone are tried once
/// more with a small budget of their own.
fn tags_of(file: &File, budget: u64) -> Result<TrackTags, String> {
    let open = |left| {
        let mut inner = BufReader::with_capacity(READ_BUFFER, file);
        inner.rewind().map_err(|e| e.to_string())?;
        Ok::<_, String>(Budgeted {
            inner,
            pos: 0,
            left,
        })
    };
    let mut first = open(budget)?;
    let result = guarded(&mut first, true);
    if result.is_err() && first.left == 0 {
        return guarded(open(2 * MAX_TAG_BYTES)?, false);
    }
    result
}

/// Reads tags from `path`. Never fails: on any problem it returns tags taken
/// from the file name and the reason the real tags could not be read.
pub fn read_tags(path: &Path) -> (TrackTags, Option<String>) {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let result = crate::srcfile::open_source(path, None)
        .map_err(|e| e.to_string())
        .and_then(|(f, _)| tags_of(&f, TAG_READ_BUDGET));
    finish(result, &file_name)
}

/// Reads tags from a file that is already open (at any position; it is
/// rewound first). Never fails, like [`read_tags`].
pub fn read_tags_from_file(file: File, file_name: &str) -> (TrackTags, Option<String>) {
    finish(tags_of(&file, TAG_READ_BUDGET), file_name)
}

/// Reads tags through any seekable reader (a file on a phone, read in
/// pieces). Never fails, like [`read_tags`].
pub fn read_tags_from_reader<R: Read + Seek>(
    reader: R,
    file_name: &str,
) -> (TrackTags, Option<String>) {
    finish(guarded(reader, true), file_name)
}

/// Reads tags from bytes already in memory (used by tests and fuzzing).
pub fn read_tags_from_bytes(bytes: &[u8], file_name: &str) -> (TrackTags, Option<String>) {
    finish(guarded(Cursor::new(bytes), true), file_name)
}

fn finish(result: Result<TrackTags, String>, file_name: &str) -> (TrackTags, Option<String>) {
    match result {
        Ok(mut t) => {
            if t.title.is_none() {
                t.title = tags_from_file_name(file_name).title;
                clean_tags(&mut t);
            }
            (t, None)
        }
        Err(e) => (
            tags_from_file_name(file_name),
            Some(e.chars().take(200).collect()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cleaned_and_capped() {
        assert_eq!(clean_text("  a\u{0}b\r\n "), Some("ab".to_string()));
        assert_eq!(clean_text(" \u{0} "), None);
        let long = "x".repeat(5000);
        assert_eq!(clean_text(&long).unwrap().len(), MAX_TEXT_BYTES);
        // N2: the cap is in bytes and never splits a character.
        let emoji = "\u{1F600}".repeat(1024);
        let c = clean_text(&emoji).unwrap();
        assert_eq!(c.len(), MAX_TEXT_BYTES);
        assert_eq!(c.chars().count(), MAX_TEXT_BYTES / 4);
        let mixed = format!("a{emoji}");
        let c = clean_text(&mixed).unwrap();
        assert!(c.len() <= MAX_TEXT_BYTES && c.len() > MAX_TEXT_BYTES - 4);
    }

    #[test]
    fn all_text_of_a_track_is_capped_together() {
        let big = "\u{1F600}".repeat(1024);
        let mut t = TrackTags {
            title: Some(big.clone()),
            artist: Some(big.clone()),
            album_artist: Some(big.clone()),
            album: Some(big.clone()),
            ..TrackTags::default()
        };
        clean_tags(&mut t);
        let total: usize = [&t.title, &t.artist, &t.album_artist, &t.album]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum();
        assert!(total <= MAX_TRACK_TEXT_BYTES, "{total}");
        assert_eq!(t.title.as_ref().unwrap().len(), MAX_TEXT_BYTES);
        // Five fields of 512 bytes do not fit in 2 KiB: the fourth is the
        // first to be cut (here exactly to nothing left).
        let mut t = TrackTags {
            title: Some("t".repeat(600)),
            artist: Some("a".repeat(600)),
            album_artist: Some("b".repeat(600)),
            album: Some("c".repeat(600)),
            ..TrackTags::default()
        };
        clean_tags(&mut t);
        assert_eq!(
            t.album.as_ref().unwrap().len(),
            MAX_TRACK_TEXT_BYTES - 3 * MAX_TEXT_BYTES
        );
    }

    #[test]
    fn file_name_fallback() {
        let t = tags_from_file_name("03 - Song Name.mp3");
        assert_eq!(t.title.as_deref(), Some("Song Name"));
        assert!(t.from_file_name);
        let t = tags_from_file_name("Disc 2 - 05 Other.flac");
        assert_eq!(t.title.as_deref(), Some("Other"));
        let t = tags_from_file_name("Plain.ogg");
        assert_eq!(t.title.as_deref(), Some("Plain"));
        let t = tags_from_file_name("07.mp3");
        assert_eq!(t.title.as_deref(), Some("07"));
        let t = tags_from_file_name("");
        assert_eq!(t.title, None);
    }

    /// A file too long for the budget loses its duration, not its tags.
    #[test]
    fn tags_survive_a_used_up_budget() {
        let mut bytes = b"ID3\x04\0\0\0\0\0\x10TIT2\0\0\0\x06\0\0\x03Title".to_vec();
        for i in 0..20_000usize {
            let len = 200 + (i % 6) * 8;
            let mut frame = vec![0x21u8; len];
            frame[..7].copy_from_slice(&[
                0xFF,
                0xF1,
                0x50,
                0x80,
                (len >> 3) as u8,
                ((len & 7) as u8) << 5 | 0x1F,
                0xFC,
            ]);
            bytes.extend(frame);
        }
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("long.aac");
        std::fs::write(&path, bytes).unwrap();
        let file = File::open(&path).unwrap();
        let full = tags_of(&file, TAG_READ_BUDGET).unwrap();
        assert_eq!(full.title.as_deref(), Some("Title"));
        assert!(full.duration_ms.is_some());
        // Budgets that run out at every point of a frame header.
        for budget in 100_000..100_020 {
            let short = tags_of(&file, budget).unwrap();
            assert_eq!(short.title.as_deref(), Some("Title"), "{budget}");
        }
    }

    #[test]
    fn garbage_bytes_fall_back() {
        let (t, err) = read_tags_from_bytes(b"not audio at all", "01 - x.mp3");
        assert!(err.is_some());
        assert_eq!(t.title.as_deref(), Some("x"));
        let (_, err) = read_tags_from_bytes(b"", "a.mp3");
        assert!(err.is_some());
    }
}
