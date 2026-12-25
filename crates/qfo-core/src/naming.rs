//! Safe file naming for destinations.
//!
//! Every name QFO writes goes through [`sanitize_name`] (or
//! [`sanitize_name_with_limit`]). The result is a single path component that is
//! safe on FAT32, exFAT, NTFS, ext4, APFS and HFS+, and on the players that read
//! those drives:
//!
//! - no path separators, no `<>:"/\|?*`, no control characters;
//! - no bidirectional-override or zero-width characters (they can disguise a
//!   name, such as `song\u{202E}3pm.exe`);
//! - no trailing dots or spaces, no leading dots (hidden files), never `.` or `..`;
//! - never a Windows reserved device name (`CON`, `nul.mp3`, `com1.txt.mp3`, ...);
//! - never empty;
//! - Unicode-normalised to NFC, and truncated to the destination's length limit
//!   on a character boundary, keeping the file extension.

use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};

/// How a file system measures the length of a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameLimit {
    /// At most this many UTF-16 code units (FAT32, exFAT, NTFS, HFS+).
    Utf16Units(usize),
    /// At most this many UTF-8 bytes (ext4, APFS).
    Utf8Bytes(usize),
    /// Both limits at once (unknown file systems).
    Both(usize),
}

impl NameLimit {
    /// The length of `s` in this limit's unit (the larger one for `Both`).
    pub fn measure(self, s: &str) -> usize {
        match self {
            NameLimit::Utf16Units(_) => s.encode_utf16().count(),
            NameLimit::Utf8Bytes(_) => s.len(),
            NameLimit::Both(_) => s.len().max(s.encode_utf16().count()),
        }
    }

    /// The maximum length.
    pub fn max(self) -> usize {
        match self {
            NameLimit::Utf16Units(n) | NameLimit::Utf8Bytes(n) | NameLimit::Both(n) => n,
        }
    }

    /// The same kind of limit, `by` units shorter (never below [`MIN_NAME_LIMIT`]).
    pub fn shorter_by(self, by: usize) -> Self {
        let f = |n: usize| n.saturating_sub(by).max(MIN_NAME_LIMIT);
        match self {
            NameLimit::Utf16Units(n) => NameLimit::Utf16Units(f(n)),
            NameLimit::Utf8Bytes(n) => NameLimit::Utf8Bytes(f(n)),
            NameLimit::Both(n) => NameLimit::Both(f(n)),
        }
    }

    /// Whether `s` fits.
    pub fn fits(self, s: &str) -> bool {
        self.measure(s) <= self.max()
    }
}

/// The smallest name limit QFO will truncate to.
pub const MIN_NAME_LIMIT: usize = 16;

/// The default limit: 255 in both units, safe on every supported file system.
pub const DEFAULT_LIMIT: NameLimit = NameLimit::Both(255);

/// The name used when nothing usable is left.
pub const FALLBACK_NAME: &str = "untitled";

/// Characters Windows does not allow in names (plus both separators).
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Whether `c` is invisible or reorders text: bidi controls, zero-width
/// characters and similar format characters that can disguise a name.
pub fn is_deceptive_char(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'              // Arabic letter mark
            | '\u{200B}'..='\u{200F}' // zero-width space/non-joiner/joiner, LRM, RLM
            | '\u{202A}'..='\u{202E}' // bidi embeddings and overrides
            | '\u{2060}'..='\u{2064}' // word joiner, invisible operators
            | '\u{2066}'..='\u{2069}' // bidi isolates
            | '\u{206A}'..='\u{206F}' // deprecated format characters
            | '\u{FEFF}'              // zero-width no-break space / BOM
            | '\u{FFF9}'..='\u{FFFB}' // interlinear annotation
    )
}

/// Whether `c` is a control character (C0, DEL or C1).
fn is_control(c: char) -> bool {
    c.is_control()
}

/// Whether `stem` (the part of a name before its first dot, trailing spaces
/// removed) is a Windows reserved device name.
pub fn is_reserved_stem(stem: &str) -> bool {
    let s = stem.trim_end_matches([' ', '.']).to_ascii_uppercase();
    match s.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$" => true,
        _ => {
            let (head, tail) = match (s.get(..3), s.get(3..)) {
                (Some(h), Some(t)) => (h, t),
                _ => return false,
            };
            (head == "COM" || head == "LPT")
                && matches!(
                    tail,
                    "0" | "1"
                        | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "\u{B9}"
                        | "\u{B2}"
                        | "\u{B3}"
                )
        }
    }
}

/// Whether `name` (a whole file name) would be a Windows reserved device name.
pub fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    is_reserved_stem(stem)
}

/// Cleans every character and fixes the ends, without truncating.
/// When characters were removed, it repeats until nothing changes, so the
/// result is stable (removing a character can let Unicode normalisation
/// combine its neighbours).
fn clean(input: &str) -> String {
    let (mut cur, mut removed) = clean_once(input);
    let mut rounds = 0;
    while removed && rounds < 4 {
        let (next, r) = clean_once(&cur);
        if next == cur {
            break;
        }
        cur = next;
        removed = r;
        rounds += 1;
    }
    cur
}

/// One cleaning pass; also says whether any character was dropped.
fn clean_once(input: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut removed = false;
    for c in input.chars() {
        if c.is_whitespace() {
            // Tabs, line breaks, no-break and ideographic spaces become plain spaces.
            out.push(' ');
        } else if is_control(c) || is_deceptive_char(c) {
            removed = true;
        } else if FORBIDDEN.contains(&c) {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    let nfc = if is_nfc_quick(out.chars()) == IsNormalized::Yes {
        out
    } else {
        out.nfc().collect()
    };
    let fixed = fix_ends(&nfc);
    removed |= fixed.len() < nfc.len();
    (fixed, removed)
}

/// Removes leading spaces, trailing spaces and dots; replaces leading dots;
/// guards reserved names; falls back when empty.
fn fix_ends(s: &str) -> String {
    let trimmed = s.trim_start_matches(' ').trim_end_matches([' ', '.']);
    let mut out = String::with_capacity(trimmed.len() + 1);
    let mut leading = true;
    for c in trimmed.chars() {
        if leading && c == '.' {
            out.push('_');
        } else {
            leading = false;
            out.push(c);
        }
    }
    if out.is_empty() {
        return FALLBACK_NAME.to_string();
    }
    if is_reserved_name(&out) {
        out.insert(0, '_');
    }
    out
}

/// Splits `name` into stem and extension (with its dot) when the extension
/// looks like a real one: 1 to 10 ASCII letters or digits.
pub fn split_extension(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.') {
        let ext = &name[dot + 1..];
        if dot > 0
            && (1..=10).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return (&name[..dot], &name[dot..]);
        }
    }
    (name, "")
}

/// Truncates `s` to at most `max` units of `limit`, on a character boundary.
fn truncate_to(s: &str, max: usize, limit: NameLimit) -> &str {
    let mut used = 0usize;
    let mut end = 0usize;
    for (i, c) in s.char_indices() {
        let w = match limit {
            NameLimit::Utf16Units(_) => c.len_utf16(),
            NameLimit::Utf8Bytes(_) => c.len_utf8(),
            NameLimit::Both(_) => c.len_utf8().max(c.len_utf16()),
        };
        if used + w > max {
            break;
        }
        used += w;
        end = i + c.len_utf8();
    }
    &s[..end]
}

/// Whether `name` is already a safe single file name (what the sanitiser
/// would return unchanged, ignoring length).
pub fn is_safe_name(name: &str) -> bool {
    clean(name) == name
}

/// [`sanitize_name_with_limit`] with the default 255-unit limit.
pub fn sanitize_name(input: &str) -> String {
    sanitize_name_with_limit(input, DEFAULT_LIMIT)
}

/// Turns any text into a single safe file name that fits `limit`.
///
/// The extension (such as `.mp3`) is kept when the name has to be shortened.
pub fn sanitize_name_with_limit(input: &str, limit: NameLimit) -> String {
    let limit = if limit.max() < MIN_NAME_LIMIT {
        limit.shorter_by(0)
    } else {
        limit
    };
    let cleaned = clean(input);
    if limit.fits(&cleaned) {
        return cleaned;
    }
    let (stem, ext) = split_extension(&cleaned);
    let ext_len = limit.measure(ext);
    let (stem_budget, ext) = if ext_len < limit.max() / 2 {
        (limit.max() - ext_len, ext)
    } else {
        (limit.max(), "")
    };
    let short_stem = truncate_to(
        if ext.is_empty() { &cleaned } else { stem },
        stem_budget,
        limit,
    );
    let mut joined = String::with_capacity(short_stem.len() + ext.len());
    joined.push_str(short_stem.trim_end_matches([' ', '.']));
    joined.push_str(ext);
    let mut out = fix_ends(&joined);
    // `fix_ends` may add a `_` before a reserved name; with the minimum limit
    // reserved names (at most 7 characters) always still fit, but be certain.
    while !limit.fits(&out) {
        out.pop();
    }
    if out.is_empty() {
        out.push_str(FALLBACK_NAME);
    }
    out
}

/// Cleans text for a single line of a playlist or log: no control,
/// line-break or deceptive characters, at most `max_chars` characters.
pub fn clean_line(input: &str, max_chars: usize) -> String {
    input
        .chars()
        .filter(|c| !is_control(*c) && !is_deceptive_char(*c))
        .take(max_chars)
        .collect()
}

/// A key for comparing names the way a case-insensitive file system does:
/// NFKC-normalised and lower-cased.
pub fn fold_key(name: &str) -> String {
    name.nfkc().flat_map(char::to_lowercase).collect()
}

/// A key for comparing names the way NTFS, FAT and exFAT do: every
/// character through a simple one-to-one upper-case mapping (their up-case
/// tables), without normalisation. It catches clashes [`fold_key`] misses,
/// such as final sigma `ς` / `σ` or dotless `ı` / `i` (finding R-L11).
pub fn upcase_key(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

/// Whether two names are the same file on a case-insensitive destination
/// (by either [`fold_key`] or [`upcase_key`]).
pub fn names_clash(a: &str, b: &str) -> bool {
    fold_key(a) == fold_key(b) || upcase_key(a) == upcase_key(b)
}

/// A set of names that treats clashing names (see [`names_clash`]) as equal.
#[derive(Debug, Clone, Default)]
pub struct NameSet {
    fold: std::collections::HashSet<String>,
    up: std::collections::HashSet<String>,
}

impl NameSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a name clashing with `name` is in the set.
    pub fn contains(&self, name: &str) -> bool {
        self.fold.contains(&fold_key(name)) || self.up.contains(&upcase_key(name))
    }

    /// Adds `name`; returns false (and adds nothing) if a clashing name is
    /// already in the set.
    pub fn insert(&mut self, name: &str) -> bool {
        if self.contains(name) {
            return false;
        }
        self.fold.insert(fold_key(name));
        self.up.insert(upcase_key(name));
        true
    }
}

/// The zero-padded position prefix for item `position` (1-based) in a list of
/// `total` items, at least three digits wide and growing with the list:
/// `numbered_prefix(3, 120)` is `"003"`, `numbered_prefix(7, 1500)` is `"0007"`.
pub fn numbered_prefix(position: usize, total: usize) -> String {
    let width = total.max(position).to_string().len().max(3);
    format!("{position:0width$}")
}

/// Adds ` (n)` before the extension: `song.mp3` -> `song (2).mp3`, shortening
/// the stem if needed so the result still fits `limit`.
pub fn with_counter(name: &str, n: usize, limit: NameLimit) -> String {
    let (stem, ext) = split_extension(name);
    let suffix = format!(" ({n}){ext}");
    let budget = limit.max().saturating_sub(limit.measure(&suffix));
    let short = truncate_to(stem, budget, limit).trim_end_matches([' ', '.']);
    sanitize_name_with_limit(&format!("{short}{suffix}"), limit)
}

/// A file name's leading track (and maybe disc) number, as found in names like
/// `03 - Song.mp3`, `3. Song.mp3`, `Disc 2 - 05 Song.mp3`, `CD1 07 Song.flac`
/// or `2-05 Song.mp3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadingNumber {
    pub disc: Option<u32>,
    pub track: u32,
}

/// Parses a leading number from a file name (see [`LeadingNumber`]).
/// Numbers with four or more digits (often years) are ignored.
pub fn leading_number(file_name: &str) -> Option<LeadingNumber> {
    let (stem, _) = split_extension(file_name);
    let s = stem.trim_start();
    let lower = s.to_lowercase();
    let mut rest: &str = &lower;
    let mut disc = None;
    for word in ["disc", "disk", "cd"] {
        if let Some(r) = rest.strip_prefix(word) {
            let r = r.trim_start_matches([' ', '_', '.', '-']);
            let (num, after) = take_digits(r);
            if let Some(d) = small_number(num) {
                disc = Some(d);
                rest = after.trim_start_matches([' ', '_', '.', '-', ')', ']']);
            }
            break;
        }
    }
    let (num, after) = take_digits(rest);
    let first = small_number(num)?;
    if disc.is_none() {
        // `2-05 Song` / `1.03 Song`: disc then track.
        if let Some(r) = after.strip_prefix(['-', '.']) {
            let (num2, after2) = take_digits(r);
            if num2.len() >= 2 {
                if let Some(t) = small_number(num2) {
                    if after2.is_empty() || after2.starts_with([' ', '_', '-', '.']) {
                        return Some(LeadingNumber {
                            disc: Some(first),
                            track: t,
                        });
                    }
                }
            }
        }
    }
    // The number must be followed by a separator or the end, not by letters
    // ("3rd Planet" is not track 3).
    if !(after.is_empty() || after.starts_with([' ', '_', '-', '.', ')', ']'])) {
        return None;
    }
    Some(LeadingNumber { disc, track: first })
}

fn take_digits(s: &str) -> (&str, &str) {
    let end = s
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit())
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

fn small_number(digits: &str) -> Option<u32> {
    if digits.is_empty() || digits.len() > 3 {
        return None;
    }
    digits.parse().ok()
}

/// Compares two names in "natural" order: digit runs by value, the rest
/// case-insensitively (`track 2` < `track 10`).
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    natural_key(a).cmp(&natural_key(b))
}

/// A sortable key for natural order (see [`natural_cmp`]).
pub fn natural_key(s: &str) -> Vec<NaturalChunk> {
    let folded = fold_key(s);
    let mut out = Vec::new();
    let mut chars = folded.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        let digit = c.is_ascii_digit();
        let mut end = start;
        while let Some(&(i, c2)) = chars.peek() {
            if c2.is_ascii_digit() != digit {
                break;
            }
            end = i + c2.len_utf8();
            chars.next();
        }
        let run = &folded[start..end];
        if digit {
            let trimmed = run.trim_start_matches('0');
            out.push(NaturalChunk::Number(
                trimmed.len(),
                trimmed.to_string(),
                run.len(),
            ));
        } else {
            out.push(NaturalChunk::Text(run.to_string()));
        }
    }
    out
}

/// One run of a [`natural_key`]: numbers sort before text, and by value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NaturalChunk {
    /// (significant digits, digits without leading zeros, original length).
    Number(usize, String, usize),
    Text(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-L11: names NTFS/FAT/exFAT treat as the same file (one-to-one
    /// upper-casing) clash even where NFKC + lower-casing differs.
    #[test]
    fn upcase_clashes_are_caught() {
        assert!(names_clash("Σοφίας.mp3", "ΣΟΦΊΑΣ.mp3"));
        assert!(names_clash("λόγος.mp3", "λόγοσ.mp3")); // final sigma
        assert!(names_clash("ıx.mp3", "ix.mp3")); // dotless i
        assert!(names_clash("ABC.mp3", "abc.MP3"));
        assert!(!names_clash("a.mp3", "b.mp3"));
        assert_ne!(fold_key("λόγος"), fold_key("λόγοσ"));
        let mut set = NameSet::new();
        assert!(set.insert("λόγος.mp3"));
        assert!(!set.insert("ΛΌΓΟΣ.MP3"));
        assert!(!set.insert("λόγοσ.mp3"));
        assert!(set.contains("ΛΌΓΟς.mp3"));
        assert!(set.insert("other.mp3"));
    }

    fn safe(n: &str) {
        assert!(!n.is_empty());
        assert!(!n.contains(['/', '\\']), "{n:?}");
        assert!(n != "." && n != "..");
        assert!(!n.starts_with('.'), "{n:?}");
        assert!(!n.ends_with(['.', ' ']), "{n:?}");
        assert!(!n.chars().any(|c| c.is_control() || is_deceptive_char(c)));
        assert!(!n.contains(FORBIDDEN));
        assert!(!is_reserved_name(n), "{n:?}");
    }

    #[test]
    fn plain_names_are_unchanged() {
        for n in [
            "Song.mp3",
            "01 - Intro.flac",
            "Ünïcödé — ‘quotes’.ogg",
            "أغنية.mp3",
            "歌曲.mp3",
            "曲名テスト.m4a",
            "🎵 party.opus",
        ] {
            assert_eq!(sanitize_name(n), n);
        }
    }

    #[test]
    fn forbidden_characters_are_replaced() {
        assert_eq!(sanitize_name("AC/DC: Back?.mp3"), "AC_DC_ Back_.mp3");
        assert_eq!(sanitize_name("a<b>c\"d|e*f\\g.mp3"), "a_b_c_d_e_f_g.mp3");
        safe(&sanitize_name("a<b>c\"d|e*f\\g.mp3"));
    }

    #[test]
    fn control_bidi_and_zero_width_are_removed() {
        assert_eq!(sanitize_name("a\u{0}b\nc\td.mp3"), "ab c d.mp3");
        assert_eq!(sanitize_name("evil\u{202E}3pm.exe"), "evil3pm.exe");
        assert_eq!(sanitize_name("x\u{200B}y\u{2066}z\u{FEFF}.mp3"), "xyz.mp3");
    }

    #[test]
    fn ends_are_fixed() {
        assert_eq!(sanitize_name("  song.mp3. . "), "song.mp3");
        assert_eq!(sanitize_name(".hidden.mp3"), "_hidden.mp3");
        assert_eq!(sanitize_name(".."), FALLBACK_NAME);
        assert_eq!(sanitize_name("."), FALLBACK_NAME);
        assert_eq!(sanitize_name(""), FALLBACK_NAME);
        assert_eq!(sanitize_name("   "), FALLBACK_NAME);
        assert_eq!(sanitize_name("\u{202E}\u{0}"), FALLBACK_NAME);
        assert_eq!(sanitize_name("../../etc/passwd"), "___.._etc_passwd");
    }

    #[test]
    fn reserved_names_are_guarded() {
        for n in [
            "CON",
            "con",
            "PRN",
            "aux",
            "NUL",
            "nul.mp3",
            "COM1",
            "com9.mp3",
            "LPT1",
            "lpt9.txt",
            "con.txt.mp3",
            "CON .mp3",
            "COM¹.mp3",
            "conin$",
            "CONOUT$.mp3",
        ] {
            let s = sanitize_name(n);
            assert!(s.starts_with('_'), "{n} -> {s}");
            safe(&s);
        }
        for n in [
            "CONSOLE.mp3",
            "COM10.mp3",
            "NULL",
            "Contact.mp3",
            "LPT.mp3",
            "COMA",
        ] {
            assert_eq!(sanitize_name(n), n);
        }
    }

    #[test]
    fn truncation_keeps_extension_and_boundaries() {
        let long = "é".repeat(300) + ".flac";
        let s = sanitize_name_with_limit(&long, NameLimit::Utf8Bytes(255));
        assert!(s.len() <= 255 && s.ends_with(".flac"), "{}", s.len());
        let s = sanitize_name_with_limit(&long, NameLimit::Utf16Units(255));
        assert_eq!(s.encode_utf16().count(), 255);
        assert!(s.ends_with(".flac"));
        let emoji = "🎵".repeat(200) + ".mp3";
        let s = sanitize_name_with_limit(&emoji, NameLimit::Utf16Units(255));
        assert!(s.encode_utf16().count() <= 255 && s.ends_with(".mp3"));
        let s = sanitize_name_with_limit(&emoji, NameLimit::Both(100));
        assert!(s.len() <= 100 && s.ends_with(".mp3"));
        // Truncation that would leave a trailing space or dot.
        let tricky = format!("{} .mp3", "a".repeat(250));
        let s = sanitize_name_with_limit(&format!("{}x.mp3", tricky), NameLimit::Utf8Bytes(255));
        safe(&s);
        // A tiny limit is raised to the minimum.
        let s = sanitize_name_with_limit("abcdefghijklmnopqrstuvwxyz.mp3", NameLimit::Utf8Bytes(1));
        assert_eq!(s.len(), MIN_NAME_LIMIT);
    }

    #[test]
    fn counters_fit_and_keep_extension() {
        assert_eq!(with_counter("song.mp3", 2, DEFAULT_LIMIT), "song (2).mp3");
        assert_eq!(with_counter("song", 3, DEFAULT_LIMIT), "song (3)");
        let long = "a".repeat(255);
        let c = with_counter(
            &format!("{}.mp3", &long[..251]),
            12,
            NameLimit::Utf8Bytes(255),
        );
        assert!(c.len() <= 255 && c.ends_with(" (12).mp3"), "{c}");
    }

    #[test]
    fn prefixes_grow_with_the_list() {
        assert_eq!(numbered_prefix(1, 9), "001");
        assert_eq!(numbered_prefix(3, 120), "003");
        assert_eq!(numbered_prefix(7, 1500), "0007");
        assert_eq!(numbered_prefix(1000, 1000), "1000");
        let total = 1200;
        let p: Vec<String> = (1..=total).map(|i| numbered_prefix(i, total)).collect();
        let mut s = p.clone();
        s.sort();
        assert_eq!(p, s);
    }

    #[test]
    fn leading_numbers() {
        let ln = |s| leading_number(s);
        assert_eq!(
            ln("03 - x.mp3"),
            Some(LeadingNumber {
                disc: None,
                track: 3
            })
        );
        assert_eq!(
            ln("3. x.mp3"),
            Some(LeadingNumber {
                disc: None,
                track: 3
            })
        );
        assert_eq!(
            ln("12_x.mp3"),
            Some(LeadingNumber {
                disc: None,
                track: 12
            })
        );
        assert_eq!(
            ln("7.mp3"),
            Some(LeadingNumber {
                disc: None,
                track: 7
            })
        );
        assert_eq!(
            ln("Disc 2 - 05 x.mp3"),
            Some(LeadingNumber {
                disc: Some(2),
                track: 5
            })
        );
        assert_eq!(
            ln("CD1 07 x.flac"),
            Some(LeadingNumber {
                disc: Some(1),
                track: 7
            })
        );
        assert_eq!(
            ln("2-05 x.mp3"),
            Some(LeadingNumber {
                disc: Some(2),
                track: 5
            })
        );
        assert_eq!(ln("1999 - x.mp3"), None);
        assert_eq!(ln("3rd Planet.mp3"), None);
        assert_eq!(ln("Song.mp3"), None);
        assert_eq!(ln(""), None);
        assert_eq!(ln("٣ - arabic digits.mp3"), None);
    }

    #[test]
    fn natural_order() {
        use std::cmp::Ordering::*;
        assert_eq!(natural_cmp("track 2", "track 10"), Less);
        assert_eq!(natural_cmp("Track 2", "track 2"), Equal);
        assert_eq!(natural_cmp("a", "B"), Less);
        assert_eq!(natural_cmp("2", "02"), Less);
        assert_eq!(
            natural_cmp("x99999999999999999999999", "x100000000000000000000000"),
            Less
        );
    }

    #[test]
    fn fold_key_is_case_and_width_insensitive() {
        assert_eq!(fold_key("SONG.MP3"), fold_key("song.mp3"));
        assert_eq!(fold_key("ｓｏｎｇ"), fold_key("song"));
        assert_eq!(fold_key("e\u{301}"), fold_key("é"));
    }

    #[test]
    fn clean_line_strips_breaks() {
        assert_eq!(clean_line("a\r\nb\u{202E}c", 100), "abc");
        assert_eq!(clean_line("abcdef", 3), "abc");
    }
}
