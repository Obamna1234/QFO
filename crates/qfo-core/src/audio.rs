//! Recognising audio files by extension and by their first bytes.

use std::io::{self, Read};
use std::path::Path;

/// File extensions QFO treats as audio (lower case, without the dot).
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "alac", "mp4", "ogg", "oga", "opus", "wav", "aif", "aiff", "aifc",
    "wma",
];

/// Whether `path` has an audio extension (case-insensitive).
pub fn has_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// The container a file's first bytes point to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniffed {
    Id3,
    MpegFrame,
    Flac,
    Ogg,
    Riff,
    Aiff,
    Mp4,
    Asf,
}

/// How many bytes [`sniff_bytes`] looks at.
pub const SNIFF_LEN: usize = 16;

/// Identifies an audio container from the start of a file.
pub fn sniff_bytes(b: &[u8]) -> Option<Sniffed> {
    const ASF_GUID: [u8; 8] = [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11];
    if b.len() >= 3 && &b[..3] == b"ID3" {
        return Some(Sniffed::Id3);
    }
    if b.len() >= 4 && &b[..4] == b"fLaC" {
        return Some(Sniffed::Flac);
    }
    if b.len() >= 4 && &b[..4] == b"OggS" {
        return Some(Sniffed::Ogg);
    }
    if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE" {
        return Some(Sniffed::Riff);
    }
    if b.len() >= 12 && &b[..4] == b"FORM" && (&b[8..12] == b"AIFF" || &b[8..12] == b"AIFC") {
        return Some(Sniffed::Aiff);
    }
    if b.len() >= 8 && &b[4..8] == b"ftyp" {
        return Some(Sniffed::Mp4);
    }
    if b.len() >= 8 && b[..8] == ASF_GUID {
        return Some(Sniffed::Asf);
    }
    // MPEG audio / ADTS frame sync: 11 set bits, a valid layer/version.
    if b.len() >= 2 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0 && b[1] & 0x18 != 0x08 {
        return Some(Sniffed::MpegFrame);
    }
    None
}

/// Reads the first bytes of `path` and identifies its container. The file
/// is opened with [`crate::srcfile::open_source`] (no links, no FIFOs).
pub fn sniff_file(path: &Path) -> io::Result<Option<Sniffed>> {
    let (mut f, _) = crate::srcfile::open_source(path, None).map_err(|e| match e {
        crate::srcfile::SourceError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidInput, other.to_string()),
    })?;
    sniff_reader(&mut f)
}

/// Reads the first bytes from `f` and identifies its container.
pub fn sniff_reader(f: &mut dyn Read) -> io::Result<Option<Sniffed>> {
    let mut buf = [0u8; SNIFF_LEN];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(sniff_bytes(&buf[..n]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert!(has_audio_extension(Path::new("a/B.MP3")));
        assert!(has_audio_extension(Path::new("x.Flac")));
        assert!(!has_audio_extension(Path::new("x.lnk")));
        assert!(!has_audio_extension(Path::new("mp3")));
        assert!(!has_audio_extension(Path::new("x.mp3.txt")));
    }

    #[test]
    fn sniffing() {
        assert_eq!(sniff_bytes(b"ID3\x04\0"), Some(Sniffed::Id3));
        assert_eq!(
            sniff_bytes(&[0xFF, 0xFB, 0x90, 0]),
            Some(Sniffed::MpegFrame)
        );
        assert_eq!(sniff_bytes(b"fLaC\0\0\0\x22"), Some(Sniffed::Flac));
        assert_eq!(sniff_bytes(b"OggS\0\x02"), Some(Sniffed::Ogg));
        assert_eq!(sniff_bytes(b"RIFF\0\0\0\0WAVEfmt "), Some(Sniffed::Riff));
        assert_eq!(sniff_bytes(b"FORM\0\0\0\0AIFF"), Some(Sniffed::Aiff));
        assert_eq!(sniff_bytes(b"\0\0\0\x20ftypM4A "), Some(Sniffed::Mp4));
        assert_eq!(sniff_bytes(b""), None);
        assert_eq!(sniff_bytes(b"<html>"), None);
        assert_eq!(sniff_bytes(b"RIFF\0\0\0\0AVI "), None);
    }
}
