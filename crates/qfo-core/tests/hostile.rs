//! Penetration-style tests (RomCrate pattern): feed QFO hostile and malformed
//! input and check it never crashes, never escapes the chosen folders, never
//! writes an unsafe name and never allocates huge amounts of memory.
//!
//! The random cases come from a tiny PRNG with fixed seeds, so every failure
//! is reproducible.

mod common;

use common::*;
use qfo_core::destfs::StdFs;
use qfo_core::events::{NullSink, ScanIssueKind};
use qfo_core::journal::Journal;
use qfo_core::naming::{
    clean_line, fold_key, is_deceptive_char, is_reserved_name, leading_number, natural_key,
    sanitize_name, sanitize_name_with_limit, with_counter, NameLimit,
};
use qfo_core::plan::{m3u8, plan, OrderMethod, PlanOptions, PlaylistEntry};
use qfo_core::queue::Queue;
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::tags::{read_tags, read_tags_from_bytes, tags_from_file_name, MAX_TEXT_BYTES};
use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::{Component, Path};

// ------------------------------------------------------------ memory meter

/// Counts this thread's live heap bytes and their peak, so a test can prove
/// that parsing a hostile file did not allocate a huge buffer.
struct Meter;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn track(delta: isize) {
    let _ = LIVE.try_with(|l| {
        let v = l.get() + delta;
        l.set(v);
        let _ = PEAK.try_with(|p| {
            if v > p.get() {
                p.set(v)
            }
        });
    });
}

// SAFETY: every call is passed straight to the system allocator; only
// counters are added around it.
// nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` is passed on unchanged.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            track(layout.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with `layout` (see `alloc`).
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { System.dealloc(ptr, layout) };
        track(-(layout.size() as isize));
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` came from `System` with `layout` (see `alloc`).
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            track(new_size as isize - layout.size() as isize);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: Meter = Meter;

/// Runs `f` and returns its result and the peak extra heap it used.
fn peak_heap<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    let peak = PEAK.with(Cell::get) - base;
    (r, peak.max(0) as usize)
}

/// No single hostile file may make QFO use more than this.
const HEAP_BUDGET: usize = 48 * 1024 * 1024;

// ------------------------------------------------------------------- PRNG

/// Tiny deterministic PRNG (xorshift64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
    /// Random text biased toward characters that matter to names and paths.
    fn text(&mut self, n: usize) -> String {
        const ALPH: &[char] = &[
            '/', '\\', '.', '.', ' ', ':', '*', '?', '"', '<', '>', '|', '\0', '\n', '\r', '\t',
            '\u{7f}', '\u{85}', '\u{202E}', '\u{202D}', '\u{2066}', '\u{200B}', '\u{200D}',
            '\u{FEFF}', '\u{0301}', 'a', 'Z', '0', '9', '-', '_', '(', ')', '#', '%', '{', '}',
            'é', 'ß', 'İ', 'ﬃ', '漢', 'の', 'ア', 'ع', 'א', '😀', '🎵', '\u{FFFD}', '\u{3000}',
            '\u{A0}', '¹', '$',
        ];
        const WORDS: &[&str] = &[
            "CON", "con", "NUL", "nul", "PRN", "AUX", "COM1", "LPT9", "COM¹", "CONIN$", "..",
            ".mp3", ".", "..\\", "../", "C:", "\\\\?\\", "%s", "{}",
        ];
        let mut s = String::new();
        let mut len = 0;
        while len < n {
            if self.below(6) == 0 {
                let w = WORDS[self.below(WORDS.len())];
                s.push_str(w);
                len += w.chars().count();
            } else {
                s.push(ALPH[self.below(ALPH.len())]);
                len += 1;
            }
        }
        s
    }
}

const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Everything a produced file name must satisfy.
fn assert_safe_name(n: &str, input: &str) {
    assert!(!n.is_empty(), "empty for {input:?}");
    assert!(!n.contains(FORBIDDEN), "{n:?} from {input:?}");
    assert!(n != "." && n != "..", "{n:?} from {input:?}");
    assert!(!n.starts_with('.'), "{n:?} from {input:?}");
    assert!(!n.ends_with(['.', ' ']), "{n:?} from {input:?}");
    assert!(
        !n.chars().any(|c| c.is_control() || is_deceptive_char(c)),
        "{n:?} from {input:?}"
    );
    assert!(!is_reserved_name(n), "{n:?} from {input:?}");
    let p = Path::new("root").join(n);
    let comps: Vec<_> = p.components().collect();
    assert_eq!(comps.len(), 2, "{n:?} is not one component");
    assert!(matches!(comps[1], Component::Normal(_)), "{n:?}");
}

// ------------------------------------------------------------ names

#[test]
fn sanitizer_survives_20000_garbage_names() {
    let mut r = Rng(0x5EED_F00D);
    let limits = [
        NameLimit::Utf16Units(255),
        NameLimit::Utf8Bytes(255),
        NameLimit::Both(255),
        NameLimit::Utf8Bytes(40),
        NameLimit::Utf16Units(16),
    ];
    for _ in 0..20_000 {
        let n = r.below(600);
        let s = r.text(n);
        let out = sanitize_name(&s);
        assert_safe_name(&out, &s);
        assert!(NameLimit::Both(255).fits(&out));
        assert_eq!(sanitize_name(&out), out, "not idempotent for {s:?}");
        let limit = limits[r.below(limits.len())];
        let short = sanitize_name_with_limit(&s, limit);
        assert_safe_name(&short, &s);
        assert!(limit.fits(&short), "{short:?} does not fit {limit:?}");
        let counted = with_counter(&short, 2 + r.below(500), limit);
        assert_safe_name(&counted, &s);
        assert!(limit.fits(&counted));
        // Other text handling must not panic either.
        let _ = leading_number(&s);
        let _ = natural_key(&s);
        let _ = fold_key(&s);
        let _ = tags_from_file_name(&s);
        let line = clean_line(&s, 300);
        assert!(!line.contains(['\n', '\r']));
    }
}

/// The junk list used for every text field (Sevbify pattern), plus traversal.
const JUNK: &[&str] = &[
    "",
    " ",
    "../../etc/passwd",
    "..\\..\\Windows\\System32",
    "C:\\x",
    "C:x.mp3",
    "/abs",
    "/etc/passwd.mp3",
    "\\\\server\\share\\x.mp3",
    "\\\\?\\C:\\x.mp3",
    "a/../../b",
    "....//....//x",
    ".",
    "..",
    "...",
    "CON",
    "nul.mp3",
    "con.txt.mp3",
    "COM1.flac",
    "lpt9",
    "x\u{0}y.mp3",
    "\u{0}",
    "evil\u{202E}3pm.mp3",
    "\u{2066}isolate\u{2069}.mp3",
    "zero\u{200B}width.mp3",
    "%s%s%s",
    "{}",
    "null",
    "<b>bold</b>",
    "' OR 1=1 --",
    "😀🎵🔥.mp3",
    "日本語のファイル名.flac",
    "العربية.mp3",
    "trailing dots....",
    "trailing spaces   ",
    "\n\r\t",
    "#EXTM3U",
    "#EXTINF:1,x",
];

#[test]
fn path_traversal_names_stay_inside_the_folder() {
    let root = Path::new("safe").join("root");
    let long = "x".repeat(600);
    let long_mp3 = format!("{}.mp3", "y".repeat(600));
    let mut all: Vec<&str> = JUNK.to_vec();
    all.push(&long);
    all.push(&long_mp3);
    for evil in all {
        for name in [
            sanitize_name(evil),
            sanitize_name_with_limit(evil, NameLimit::Utf8Bytes(255)),
            sanitize_name_with_limit(&format!("001 - {evil}"), NameLimit::Utf16Units(246)),
        ] {
            assert_safe_name(&name, evil);
            let p = root.join(&name);
            assert!(p.starts_with(&root));
            assert_eq!(p.parent(), Some(root.as_path()), "{evil:?} -> {name:?}");
        }
    }
    let n = sanitize_name(&long_mp3);
    assert!(n.ends_with(".mp3") && n.len() <= 255);
}

/// Real files with hostile names (where the OS allows them) go through the
/// whole pipeline and land as safe names inside the destination.
#[test]
fn hostile_file_names_end_to_end() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let mut made = 0;
    for (i, evil) in JUNK.iter().enumerate() {
        let name = format!("{evil}.wav");
        // Skip names this OS cannot store (separators, NUL, reserved...).
        let unstorable = name.contains(['/', '\0'])
            || Path::new(&name)
                .file_name()
                .map(|f| f.to_string_lossy() != name)
                .unwrap_or(true)
            || Path::new(&name).extension().is_none()
            || (cfg!(windows)
                && (name.contains(FORBIDDEN)
                    || name.chars().any(char::is_control)
                    || is_reserved_name(&name)));
        if unstorable {
            continue;
        }
        let p = src.join(&name);
        let mut bytes = fixture("wav").to_vec();
        let last = bytes.len() - 1;
        bytes[last] = i as u8;
        if fs::write(&p, bytes).is_ok() && p.exists() && p.parent() == Some(src.as_path()) {
            made += 1;
        }
    }
    assert!(made >= 10, "only {made} hostile files could be created");
    let report = scan(
        std::slice::from_ref(&src),
        &ScanOptions::default(),
        &NullSink,
    );
    let mut q = Queue::new();
    q.push(report.files.into_iter().map(Into::into).collect());
    assert_eq!(q.len(), made);
    for method in [
        OrderMethod::NumberedPrefix,
        OrderMethod::SequentialTimestamps,
        OrderMethod::Both,
    ] {
        let dest = t.path().join(format!("dest-{method:?}"));
        fs::create_dir(&dest).unwrap();
        let mut po = PlanOptions::new(method);
        po.playlist = Some("../../evil\u{202E}".into());
        let p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
        assert!(!p.is_blocked(), "{:?}", p.issues);
        let r = TransferEngine::new()
            .run(
                &p,
                &StdFs,
                &TransferOptions::new(t.path().join(format!("j-{method:?}"))),
                &TransferControl::default(),
                &NullSink,
            )
            .unwrap();
        assert_eq!(r.copied, made);
        assert!(verify_destination(&r.journal, &StdFs).ok());
        // Everything is directly inside the destination, nothing elsewhere.
        let names = dir_names(&dest);
        assert_eq!(names.len(), made + 1);
        for n in &names {
            assert_safe_name(n, n);
        }
        let m3u = fs::read_to_string(dest.join(r.playlist.as_ref().unwrap())).unwrap();
        assert_m3u_safe(&m3u);
    }
    // Nothing was written outside the temp folder's own subfolders.
    let top = dir_names(t.path());
    assert!(
        top.iter()
            .all(|n| n == "src" || n.starts_with("dest-") || n.starts_with("j-")),
        "{top:?}"
    );
}

fn assert_m3u_safe(m3u: &str) {
    assert!(m3u.starts_with("#EXTM3U\n"));
    for line in m3u.lines() {
        if line.starts_with('#') {
            continue;
        }
        let rel = line.strip_prefix("./").unwrap_or(line);
        assert!(!rel.is_empty());
        assert!(!Path::new(rel).is_absolute(), "{line:?}");
        assert!(!rel.contains(['/', '\\', ':']), "{line:?}");
        assert!(rel != ".." && rel != ".", "{line:?}");
        assert!(!line.starts_with('/'));
    }
    assert!(!m3u.contains('\r'));
}

#[test]
fn playlists_never_contain_paths() {
    let mut r = Rng(0xACE);
    for _ in 0..2_000 {
        let n = 1 + r.below(8);
        let names: Vec<String> = (0..n)
            .map(|_| {
                let k = r.below(300);
                r.text(k)
            })
            .collect();
        let displays: Vec<String> = (0..n)
            .map(|_| {
                let k = r.below(300);
                r.text(k)
            })
            .collect();
        let entries: Vec<PlaylistEntry<'_>> = names
            .iter()
            .zip(&displays)
            .map(|(name, display)| PlaylistEntry {
                name,
                display,
                duration_secs: Some(r.next() % 10_000),
            })
            .collect();
        let m = m3u8(&entries);
        assert_m3u_safe(&m);
        // One EXTINF and one path line per entry: nothing injected.
        assert_eq!(m.lines().count(), 1 + 2 * n);
    }
}

// --------------------------------------------------------- malformed audio

fn syncsafe(n: u32) -> [u8; 4] {
    [
        ((n >> 21) & 0x7F) as u8,
        ((n >> 14) & 0x7F) as u8,
        ((n >> 7) & 0x7F) as u8,
        (n & 0x7F) as u8,
    ]
}

fn id3_frame(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut f = id.to_vec();
    f.extend_from_slice(&syncsafe(body.len() as u32));
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(body);
    f
}

fn id3_tag(frames: &[Vec<u8>], claimed: Option<[u8; 4]>) -> Vec<u8> {
    let body: Vec<u8> = frames.concat();
    let mut t = b"ID3\x04\x00\x00".to_vec();
    t.extend_from_slice(&claimed.unwrap_or_else(|| syncsafe(body.len() as u32)));
    t.extend_from_slice(&body);
    t.extend_from_slice(fixture("mp3"));
    t
}

/// A zlib stream that inflates to `out_len` zero bytes, built by hand (fixed
/// Huffman codes: one literal, then 258-byte back-references), so the test
/// needs no compression crate. About 160:1.
fn zlib_bomb(out_len: usize) -> Vec<u8> {
    struct Bits {
        out: Vec<u8>,
        acc: u64,
        n: u32,
    }
    impl Bits {
        // Deflate packs values LSB-first.
        fn put(&mut self, value: u32, bits: u32) {
            self.acc |= u64::from(value) << self.n;
            self.n += bits;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
        }
        // Huffman codes are sent most significant bit first.
        fn code(&mut self, code: u32, bits: u32) {
            let rev = code.reverse_bits() >> (32 - bits);
            self.put(rev, bits);
        }
    }
    let mut b = Bits {
        out: vec![0x78, 0x9C],
        acc: 0,
        n: 0,
    };
    b.put(1, 1); // final block
    b.put(1, 2); // fixed Huffman
    b.code(0x30, 8); // literal 0
    let mut left = out_len - 1;
    while left >= 258 {
        b.code(0xC5, 8); // length 258
        b.code(0, 5); // distance 1
        left -= 258;
    }
    for _ in 0..left {
        b.code(0x30, 8);
    }
    b.code(0, 7); // end of block
    if b.n > 0 {
        b.put(0, 8 - b.n);
    }
    // Adler-32 of `out_len` zero bytes.
    let a: u64 = 1;
    let s2: u64 = (out_len as u64) % 65521;
    let adler = ((s2 << 16) | a) as u32;
    b.out.extend_from_slice(&adler.to_be_bytes());
    b.out
}

/// An MP3 whose ID3v2.4 tag holds `frames` zlib-compressed frames that each
/// claim and inflate to `inflated` bytes (the pen test's bomb3.mp3, smaller).
fn id3_zlib_bomb(frames: usize, inflated: usize) -> Vec<u8> {
    let comp = zlib_bomb(inflated);
    let mut all = Vec::new();
    for i in 0..frames {
        let mut body = syncsafe(inflated as u32 & 0x0FFF_FFFF).to_vec();
        body.extend_from_slice(&comp);
        let id: &[u8; 4] = [b"XYZW", b"TIT2", b"COMM"][i % 3];
        let mut f = id.to_vec();
        f.extend_from_slice(&syncsafe(body.len() as u32));
        f.extend_from_slice(&[0x00, 0x09]); // compressed + data length indicator
        f.extend_from_slice(&body);
        all.push(f);
    }
    id3_tag(&all, None)
}

/// Hostile files: (name, bytes).
fn hostile_files() -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = Vec::new();
    v.push(("zero.mp3".into(), Vec::new()));
    v.push(("one.flac".into(), vec![b'f']));
    // Truncations of every real fixture.
    for ext in ["mp3", "flac", "ogg", "opus", "m4a", "wav", "aiff"] {
        let f = fixture(ext);
        for cut in [1, 4, 8, 12, 33, 100, f.len() / 2, f.len() - 1] {
            if cut < f.len() {
                v.push((format!("trunc{cut}.{ext}"), f[..cut].to_vec()));
            }
        }
    }
    // Random bytes with audio extensions.
    let mut r = Rng(0xBAD);
    for i in 0..30 {
        let n = r.below(70_000);
        v.push((format!("random{i}.mp3"), r.bytes(n)));
    }
    // Forged headers followed by garbage.
    for (i, head) in [
        &b"ID3\x04\x00\x00"[..],
        b"fLaC",
        b"OggS\x00\x02",
        b"RIFF\xff\xff\xff\xffWAVE",
        b"FORM\xff\xff\xff\xffAIFF",
        b"\x00\x00\x00\x20ftypM4A ",
        b"\xff\xfb\x90\x00",
    ]
    .iter()
    .enumerate()
    {
        let mut b = head.to_vec();
        b.extend(r.bytes(5_000));
        v.push((format!("forged{i}.m4a"), b));
    }
    // ID3 tags claiming 2 GB (invalid syncsafe) and 256 MB, with tiny content.
    v.push((
        "id3-2gb.mp3".into(),
        id3_tag(&[], Some([0xFF, 0xFF, 0xFF, 0xFF])),
    ));
    v.push((
        "id3-256mb.mp3".into(),
        id3_tag(&[], Some([0x7F, 0x7F, 0x7F, 0x7F])),
    ));
    // A frame whose size field claims far more than the tag holds.
    let mut lying = b"TIT2".to_vec();
    lying.extend_from_slice(&[0x7F, 0x7F, 0x7F, 0x7F, 0, 0, 3]);
    lying.extend_from_slice(b"short");
    v.push(("frame-lies.mp3".into(), id3_tag(&[lying], None)));
    // A 3 MB title.
    let mut big = vec![3u8];
    big.extend(std::iter::repeat_n(b'A', 3 * 1024 * 1024));
    v.push((
        "huge-title.mp3".into(),
        id3_tag(&[id3_frame(b"TIT2", &big)], None),
    ));
    // Invalid UTF-16: unpaired surrogates, odd length, no BOM.
    v.push((
        "bad-utf16.mp3".into(),
        id3_tag(
            &[
                id3_frame(
                    b"TIT2",
                    &[1, 0xFF, 0xFE, 0x00, 0xD8, 0x41, 0x00, 0x00, 0xDC],
                ),
                id3_frame(b"TPE1", &[1, 0x41]),
                id3_frame(b"TALB", &[2, 0xD8, 0x00]),
                id3_frame(
                    b"TRCK",
                    &[
                        0, b'9', b'9', b'9', b'9', b'9', b'9', b'9', b'9', b'9', b'/', b'x',
                    ],
                ),
            ],
            None,
        ),
    ));
    // A picture frame holding a PNG that claims 60000 x 60000 pixels.
    let mut apic = vec![0u8];
    apic.extend_from_slice(b"image/png\0\x03\0");
    apic.extend_from_slice(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR");
    apic.extend_from_slice(&60_000u32.to_be_bytes());
    apic.extend_from_slice(&60_000u32.to_be_bytes());
    apic.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v.push((
        "png-bomb.mp3".into(),
        id3_tag(&[id3_frame(b"APIC", &apic)], None),
    ));
    // An APIC frame claiming an enormous size.
    let mut huge_apic = b"APIC".to_vec();
    huge_apic.extend_from_slice(&[0x7F, 0x7F, 0x7F, 0x7F, 0, 0]);
    huge_apic.extend_from_slice(&apic);
    v.push(("apic-lies.mp3".into(), id3_tag(&[huge_apic], None)));
    // FLAC picture block claiming 16 MB, with a MIME length of 4 GB.
    let mut flac = b"fLaC".to_vec();
    flac.extend_from_slice(&fixture("flac")[4..42]); // STREAMINFO block
    flac[4] &= 0x7F; // not the last block
    flac.extend_from_slice(&[0x86, 0xFF, 0xFF, 0xFF]); // last, PICTURE, 16 MB
    flac.extend_from_slice(&3u32.to_be_bytes());
    flac.extend_from_slice(&u32::MAX.to_be_bytes());
    flac.extend(r.bytes(200));
    v.push(("flac-picture.flac".into(), flac));
    // MP4 boxes with absurd sizes.
    let mut mp4 = b"\x00\x00\x00\x20ftypM4A \x00\x00\x00\x00M4A mp42isom\x00\x00\x00\x00".to_vec();
    mp4.extend_from_slice(b"\x00\x00\x00\x01moov\xff\xff\xff\xff\xff\xff\xff\xff");
    mp4.extend_from_slice(b"\xff\xff\xff\xffudta\xff\xff\xff\xffmeta");
    v.push(("mp4-sizes.m4a".into(), mp4));
    // WAV with a LIST chunk claiming 4 GB.
    let mut wav = fixture("wav")[..44].to_vec();
    wav.extend_from_slice(b"LIST\xf0\xff\xff\xffINFOINAM\xff\xff\xff\x7fx");
    v.push(("wav-list.wav".into(), wav));
    v
}

#[test]
fn malformed_audio_never_panics_or_balloons() {
    for (name, bytes) in hostile_files() {
        let ((tags, _err), peak) = peak_heap(|| read_tags_from_bytes(&bytes, &name));
        assert!(
            peak < HEAP_BUDGET + bytes.len(),
            "{name}: used {peak} bytes of heap"
        );
        for s in [&tags.title, &tags.artist, &tags.album, &tags.album_artist]
            .into_iter()
            .flatten()
        {
            assert!(s.len() <= MAX_TEXT_BYTES, "{name}");
            assert!(!s.chars().any(char::is_control), "{name}");
        }
        if let Some(t) = tags.track {
            assert!(t <= 9999, "{name}");
        }
    }
}

#[test]
fn malformed_audio_on_disk_is_scanned_safely() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("lib");
    fs::create_dir(&dir).unwrap();
    let files = hostile_files();
    for (name, bytes) in &files {
        fs::write(dir.join(name), bytes).unwrap();
        let ((tags, _), peak) = peak_heap(|| read_tags(&dir.join(name)));
        assert!(peak < HEAP_BUDGET, "{name}: used {peak} bytes of heap");
        assert!(tags.title.is_some() || name.starts_with('.'), "{name}");
    }
    let (report, peak) = peak_heap(|| {
        scan(
            std::slice::from_ref(&dir),
            &ScanOptions::default(),
            &NullSink,
        )
    });
    assert!(peak < HEAP_BUDGET * 2, "scan used {peak} bytes");
    // Files that are not audio at all are reported, not added.
    for i in report
        .issues
        .iter()
        .filter(|i| i.kind == ScanIssueKind::NotAudio)
    {
        assert!(!report
            .files
            .iter()
            .any(|f| f.path.file_name() == i.path.file_name()));
    }
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::NotAudio));
    let n = report.files.len()
        + report
            .issues
            .iter()
            .filter(|i| matches!(i.kind, ScanIssueKind::NotAudio | ScanIssueKind::Unreadable))
            .count();
    assert_eq!(n, files.len());
}

/// H1: compressed ID3v2 frames are never inflated (lofty's
/// `id3v2_compression_support` feature is off), so a zlib bomb cannot use
/// memory. Each frame here inflates to 64 MiB; three of them used 3.2 GB
/// with 1 GiB frames in the pen test.
#[test]
fn id3_compressed_frame_bomb_is_not_inflated() {
    const INFLATED: usize = 64 * 1024 * 1024;
    let bomb = id3_zlib_bomb(3, INFLATED);
    assert!(bomb.len() < 2 * 1024 * 1024, "bomb is {} bytes", bomb.len());
    let ((tags, _), peak) = peak_heap(|| read_tags_from_bytes(&bomb, "01 - bomb3.mp3"));
    assert!(peak < INFLATED / 4, "in memory: used {peak} bytes of heap");
    assert!(tags.title.is_some());

    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("lib");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("bomb3.mp3"), &bomb).unwrap();
    let (report, peak) = peak_heap(|| {
        scan(
            std::slice::from_ref(&dir),
            &ScanOptions::default(),
            &NullSink,
        )
    });
    assert!(peak < INFLATED / 4, "scan: used {peak} bytes of heap");
    assert_eq!(report.files.len(), 1);
}

/// An Ogg Vorbis file whose comment packet is `comment_len` bytes long,
/// spread over full pages (CRCs left at zero, as in the pen test).
fn ogg_big_comment(comment_len: usize) -> Vec<u8> {
    fn page(out: &mut Vec<u8>, seq: u32, flags: u8, lacing: &[u8], data: &[u8]) {
        out.extend_from_slice(b"OggS\0");
        out.push(flags);
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.push(lacing.len() as u8);
        out.extend_from_slice(lacing);
        out.extend_from_slice(data);
    }
    let mut id = b"\x01vorbis".to_vec();
    id.extend_from_slice(&0u32.to_le_bytes());
    id.push(2);
    id.extend_from_slice(&44_100u32.to_le_bytes());
    id.extend_from_slice(&[0; 4]);
    id.extend_from_slice(&128_000u32.to_le_bytes());
    id.extend_from_slice(&[0; 4]);
    id.extend_from_slice(&[0xB8, 0x01]);
    let mut out = Vec::new();
    page(&mut out, 0, 2, &[id.len() as u8], &id);
    let mut com = b"\x03vorbis".to_vec();
    com.extend_from_slice(&3u32.to_le_bytes());
    com.extend_from_slice(b"qfo");
    com.extend_from_slice(&1u32.to_le_bytes());
    let field = comment_len - com.len() - 4;
    com.extend_from_slice(&(field as u32).to_le_bytes());
    com.extend_from_slice(b"TITLE=");
    com.resize(comment_len, b'A');
    let per_page = 255 * 255;
    for (i, chunk) in com.chunks(per_page).enumerate() {
        let seq = i as u32 + 1;
        let mut lacing = vec![255u8; chunk.len() / 255];
        if chunk.len() < per_page {
            lacing.push((chunk.len() % 255) as u8);
        }
        page(&mut out, seq, if i == 0 { 0 } else { 1 }, &lacing, chunk);
    }
    out
}

/// M1: an ID3v2 tag or an Ogg comment packet declared larger than
/// MAX_TAG_BYTES is not read at all (lofty would read it into memory whole:
/// 256 MB used 499 MB and a 1 GB packet 957 MB in the pen test). Here 24 MiB
/// each; the file-name fallback is used.
#[test]
fn oversized_tags_are_not_read() {
    const BIG: usize = 24 * 1024 * 1024;
    let mut title = vec![3u8];
    title.resize(BIG, b'T');
    let files = [
        ("big-comment.ogg", ogg_big_comment(BIG)),
        ("big-id3.mp3", id3_tag(&[id3_frame(b"TIT2", &title)], None)),
    ];
    let t = tempfile::tempdir().unwrap();
    for (name, bytes) in &files {
        let ((tags, err), peak) = peak_heap(|| read_tags_from_bytes(bytes, name));
        assert!(
            peak < BIG / 4,
            "{name} in memory: used {peak} bytes of heap"
        );
        assert!(err.unwrap().contains("larger than"), "{name}");
        assert!(tags.from_file_name, "{name}");
        let path = t.path().join(name);
        fs::write(&path, bytes).unwrap();
        let ((tags, _), peak) = peak_heap(|| read_tags(&path));
        assert!(peak < BIG / 4, "{name} on disk: used {peak} bytes of heap");
        assert!(tags.from_file_name, "{name}");
    }
    // Normal files are unaffected.
    for ext in ["mp3", "ogg", "opus", "flac"] {
        let dir = t.path().join("ok");
        let p = write_track(
            &dir,
            &format!("x.{ext}"),
            &spec("A", "B", None, Some(3), "T"),
        );
        let (tags, err) = read_tags(&p);
        assert!(err.is_none(), "{ext}: {err:?}");
        assert_eq!(tags.title.as_deref(), Some("T"), "{ext}");
    }
}

/// N2: tags full of 4-byte characters are capped in bytes, per field and
/// per track, so 9000 such tracks fit easily in a queue file QFO can load
/// (in the pen test 6 x 1024 emoji per track gave a 149 MB queue).
#[test]
fn emoji_tags_are_capped_in_bytes() {
    use qfo_core::tags::MAX_TRACK_TEXT_BYTES;
    let emoji = "\u{1F600}".repeat(1024);
    let text = |s: &str| {
        let mut b = vec![3u8];
        b.extend_from_slice(s.as_bytes());
        b
    };
    let frames: Vec<Vec<u8>> = [b"TIT2", b"TPE1", b"TPE2", b"TALB"]
        .iter()
        .map(|id| id3_frame(id, &text(&emoji)))
        .collect();
    let mut bytes = id3_tag(&frames, None);
    bytes.extend_from_slice(fixture("mp3"));
    let (tags, err) = read_tags_from_bytes(&bytes, "x.mp3");
    assert!(err.is_none(), "{err:?}");
    let fields = [&tags.title, &tags.artist, &tags.album_artist, &tags.album];
    let mut total = 0;
    for s in fields.into_iter().flatten() {
        assert!(s.len() <= MAX_TEXT_BYTES, "{}", s.len());
        total += s.len();
    }
    assert!(tags.title.as_deref().unwrap().starts_with('\u{1F600}'));
    assert!(total <= MAX_TRACK_TEXT_BYTES, "{total}");

    // On disk, through a scan, into a saved queue.
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("x.mp3"), &bytes).unwrap();
    let q = queue_from(scan(&[src], &ScanOptions::default(), &NullSink).files);
    assert_eq!(q.len(), 1);
    let per_track = q.to_json().len();
    assert!(per_track < 4096, "{per_track} bytes for one track");
    assert!(
        (per_track * 9000) as u64 <= qfo_core::queue::MAX_QUEUE_FILE_BYTES,
        "{per_track}"
    );
}

#[test]
fn random_bytes_into_the_tag_reader() {
    let mut r = Rng(0xF00D);
    let heads: &[&[u8]] = &[
        b"ID3\x03\x00\x00",
        b"ID3\x04\x00\x40",
        b"fLaC",
        b"OggS",
        b"RIFF",
        b"FORM",
        b"\x00\x00\x00\x18ftyp",
        b"\xff\xfb",
    ];
    for i in 0..600 {
        let n = r.below(20_000);
        let mut b = r.bytes(n);
        let h = heads[i % heads.len()];
        if b.len() > h.len() {
            b[..h.len()].copy_from_slice(h);
        }
        let (_, peak) = peak_heap(|| read_tags_from_bytes(&b, "x.mp3"));
        assert!(peak < HEAP_BUDGET + n, "case {i}: {peak}");
    }
}

// ------------------------------------------- sources swapped after the scan

/// Scans `src`, plans a transfer to `dest` and returns the plan (made before
/// the attacker acts).
fn scanned_plan(src: &Path, dest: &Path) -> (qfo_core::queue::Queue, qfo_core::plan::Plan) {
    let report = scan(&[src.to_path_buf()], &ScanOptions::default(), &NullSink);
    let q = queue_from(report.files);
    let p = plan(
        q.tracks(),
        dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    assert!(!p.is_blocked(), "{:?}", p.issues);
    (q, p)
}

fn run_transfer(p: &qfo_core::plan::Plan, journal: &Path) -> Result<(), qfo_core::QfoError> {
    TransferEngine::new()
        .run(
            p,
            &StdFs,
            &TransferOptions::new(journal),
            &TransferControl::default(),
            &NullSink,
        )
        .map(|_| ())
}

/// N1: `--replace-earlier` only ever deletes kinds of file QFO writes
/// (audio, `.m3u8`), only regular files reached without following a link,
/// and only with the recorded size and hash. A planted manifest entry for
/// the user's `notes.txt` (or for a link to a file elsewhere) deletes
/// nothing.
#[test]
fn planted_manifest_entries_delete_nothing() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    let jdir = t.path().join("j");
    fs::create_dir_all(&dest).unwrap();
    write_plain(&src, "a.wav");
    let (_, p) = scanned_plan(&src, &dest);

    let hash = |b: &[u8]| blake3::hash(b).to_hex().to_string();
    let notes = b"my private notes";
    fs::write(dest.join("notes.txt"), notes).unwrap();
    let mut m = qfo_core::manifest::Manifest::new(&p.dest_dir);
    m.record("notes.txt", notes.len() as u64, &hash(notes));
    // An audio-named file whose size differs from the record is left alone
    // even if the hash were right.
    fs::write(dest.join("077 - z.wav"), b"zz").unwrap();
    m.record("077 - z.wav", 3, &hash(b"zz"));
    #[cfg(unix)]
    {
        let victim = t.path().join("victim.wav");
        fs::write(&victim, b"elsewhere").unwrap();
        std::os::unix::fs::symlink(&victim, dest.join("099 - link.wav")).unwrap();
        m.record("099 - link.wav", 9, &hash(b"elsewhere"));
        // The planned name itself is a link to the victim.
        std::os::unix::fs::symlink(&victim, dest.join("001 - a.wav")).unwrap();
        m.record("001 - a.wav", 9, &hash(b"elsewhere"));
    }
    m.save(&jdir).unwrap();

    let mut o = TransferOptions::new(&jdir);
    o.replace_earlier = true;
    let r = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
        .unwrap();
    assert!(r.removed_earlier.is_empty(), "{:?}", r.removed_earlier);
    assert_eq!(fs::read(dest.join("notes.txt")).unwrap(), notes);
    assert_eq!(fs::read(dest.join("077 - z.wav")).unwrap(), b"zz");
    #[cfg(unix)]
    {
        assert_eq!(fs::read(t.path().join("victim.wav")).unwrap(), b"elsewhere");
        for n in ["099 - link.wav", "001 - a.wav"] {
            assert!(fs::symlink_metadata(dest.join(n))
                .unwrap()
                .file_type()
                .is_symlink());
        }
    }
    // The plan does not count the planted file as QFO's either.
    let again = plan(
        &[],
        &dest,
        &{
            let mut po = PlanOptions::new(OrderMethod::NumberedPrefix);
            po.journal_dir = Some(jdir.clone());
            po
        },
        &StdFs,
    );
    if let Ok(again) = again {
        assert!(!again.earlier_files.iter().any(|n| n == "notes.txt"));
    }
}

/// M2: a file renamed over a scanned source (here a hard link to a private
/// file) is a different file; planning and copying refuse it.
#[test]
fn source_replaced_after_scan_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write_plain(&src, "a.wav");
    let secret = t.path().join("secret.wav");
    fs::write(&secret, b"PRIVATE KEY").unwrap();
    let (q, p) = scanned_plan(&src, &dest);
    assert!(q.tracks()[0].source_id.is_some());

    fs::remove_file(src.join("a.wav")).unwrap();
    fs::hard_link(&secret, src.join("a.wav")).unwrap();

    let e = run_transfer(&p, &t.path().join("j")).unwrap_err();
    assert_eq!(e.code, qfo_core::ErrorCode::E101, "{e}");
    assert!(e.message.contains("replaced"), "{e}");
    assert!(dir_names(&dest).is_empty(), "{:?}", dir_names(&dest));

    let again = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    assert!(again.is_blocked());
}

/// Runs `f` on another thread and fails the test if it takes longer than
/// 20 seconds (instead of hanging the test run).
#[cfg(unix)]
fn within_20s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(20))
        .expect("hung for 20 seconds")
}

/// N3: a FIFO, or a link to `/dev/zero`, planted in the destination never
/// hangs reading back, verification or `--replace-earlier`: destination
/// files are opened without following links, without blocking, and only
/// if they are regular files.
#[cfg(unix)]
#[test]
fn destination_fifos_and_device_links_do_not_hang() {
    use qfo_core::destfs::DestFs;
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    let jdir = t.path().join("j");
    fs::create_dir_all(&dest).unwrap();
    write_plain(&src, "a.wav");
    let (_, p) = scanned_plan(&src, &dest);
    let fifo = dest.join("050 - fifo.wav");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    let zero = dest.join("051 - zero.wav");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();

    for path in [&fifo, &zero] {
        let path = path.clone();
        let (v, r) = within_20s(move || {
            (
                StdFs.open_verify(&path).map(|_| ()),
                StdFs.open_read(&path).map(|_| ()),
            )
        });
        assert!(v.is_err() && r.is_err());
    }

    let hash = blake3::hash(b"").to_hex().to_string();
    let mut m = qfo_core::manifest::Manifest::new(&p.dest_dir);
    m.record("050 - fifo.wav", 0, &hash);
    m.record("051 - zero.wav", 0, &hash);
    m.save(&jdir).unwrap();
    let r = within_20s(move || {
        let mut o = TransferOptions::new(&jdir);
        o.replace_earlier = true;
        TransferEngine::new()
            .run(&p, &StdFs, &o, &TransferControl::default(), &NullSink)
            .map(|r| (r.removed_earlier, verify_destination(&r.journal, &StdFs)))
    });
    let (removed, report) = r.unwrap();
    assert!(removed.is_empty());
    assert!(report.ok(), "{:?}", report.problems);
    assert!(fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());
    assert!(fs::symlink_metadata(&zero)
        .unwrap()
        .file_type()
        .is_symlink());
}

/// N3: hashing stops as soon as it is told to (a cancelled transfer never
/// reads a huge file to the end first).
#[test]
fn hashing_stops_when_cancelled() {
    let calls = std::cell::Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() > 3
    };
    let mut endless = std::io::repeat(0);
    let mut buf = vec![0u8; 4096];
    assert!(qfo_core::transfer::hash_reader_until(&mut endless, &mut buf, &stop).is_err());
    assert_eq!(calls.get(), 4);
}

/// UNC: on Windows, network and device paths are refused as queue
/// entries, scan roots, destinations and journal/manifest destinations,
/// before anything is opened (a `\\host\share` path would connect to that
/// host and send the user's NTLM credentials).
#[cfg(windows)]
#[test]
fn network_and_device_paths_are_refused_on_windows() {
    for bad in [
        r"\\host\share\x.mp3",
        "//host/share/x.mp3",
        r"\\?\UNC\host\share\x.mp3",
        r"\\.\pipe\x.mp3",
        r"\\?\GLOBALROOT\Device\Mup\host\share\x.mp3",
    ] {
        let json = serde_json::json!({
            "version": 1, "next_id": 1, "tracks": [{"id": 1, "path": bad}]
        })
        .to_string();
        let e = Queue::from_json(json.as_bytes()).unwrap_err();
        assert!(e.message.contains("network"), "{bad}: {e}");

        let root = Path::new(bad).parent().unwrap().to_path_buf();
        let report = scan(&[root], &ScanOptions::default(), &NullSink);
        assert!(report.files.is_empty(), "{bad}");
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == ScanIssueKind::NotLocal),
            "{bad}: {:?}",
            report.issues
        );

        let dest = Path::new(bad).parent().unwrap();
        let e = plan(&[], dest, &PlanOptions::new(OrderMethod::Both), &StdFs).unwrap_err();
        assert_eq!(e.code, qfo_core::ErrorCode::E116, "{bad}: {e}");
        assert!(e.message.contains("network"), "{bad}: {e}");
    }
    // A verbatim path to a drive letter (what canonicalising gives) is fine.
    let t = tempfile::tempdir().unwrap();
    let canon = fs::canonicalize(t.path()).unwrap();
    assert!(canon.to_string_lossy().starts_with(r"\\?\"));
    assert!(plan(&[], &canon, &PlanOptions::new(OrderMethod::Both), &StdFs).is_ok());
}

/// write_atomic: a link planted at the old, predictable temporary name
/// (`.<name>.<pid>.tmp`) in the journal folder is never followed; the
/// temporary file has an unpredictable name and is created exclusively.
/// Old leftover temporary files are removed, links and fresh ones are not.
#[cfg(unix)]
#[test]
fn planted_temp_links_are_not_followed() {
    use qfo_core::journal::write_atomic;
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("j");
    fs::create_dir_all(&dir).unwrap();
    let victim = t.path().join("victim");
    fs::write(&victim, b"precious").unwrap();
    let target = dir.join("queue.json");
    let planted = dir.join(format!(".queue.json.{}.tmp", std::process::id()));
    std::os::unix::fs::symlink(&victim, &planted).unwrap();
    let stale = dir.join(".queue.json.0123456789abcdef.tmp");
    fs::write(&stale, b"left over").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let fresh = dir.join(".queue.json.fedcba9876543210.tmp");
    fs::write(&fresh, b"in progress").unwrap();

    for round in 0..3 {
        let body = format!("round {round}");
        write_atomic(&target, body.as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), body);
    }
    assert_eq!(fs::read(&victim).unwrap(), b"precious");
    assert!(fs::symlink_metadata(&planted)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!stale.exists());
    assert!(fresh.exists());
    // Nothing else is left behind.
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
}

/// M2: a link swapped in after the scan is never followed (the pen test
/// copied ~/.ssh/id_rsa this way), even without a recorded identity.
#[cfg(unix)]
#[test]
fn source_swapped_for_a_link_is_not_followed() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write_plain(&src, "a.wav");
    let secret = t.path().join("id_rsa");
    fs::write(&secret, b"PRIVATE KEY").unwrap();
    let (q, mut p) = scanned_plan(&src, &dest);

    fs::remove_file(src.join("a.wav")).unwrap();
    std::os::unix::fs::symlink(&secret, src.join("a.wav")).unwrap();

    for with_id in [true, false] {
        if !with_id {
            p.files[0].source_id = None;
        }
        let e = run_transfer(&p, &t.path().join("j")).unwrap_err();
        assert_eq!(e.code, qfo_core::ErrorCode::E101, "{e}");
        assert!(dir_names(&dest).is_empty(), "{:?}", dir_names(&dest));
        // The advice fits: not "reconnect the drive".
        assert!(e.message.contains("link"), "{e}");
        assert!(!e.fix.contains("Reconnect"), "{e}");
        assert!(e.fix.contains("never follows links"), "{e}");
    }
    // Planning again says the same.
    let again = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::NumberedPrefix),
        &StdFs,
    )
    .unwrap();
    assert!(
        again
            .issues
            .iter()
            .any(|i| i.message.contains("is now a link") && i.message.contains("never follows")),
        "{:?}",
        again.issues
    );
    // Reading tags and sniffing refuse the link too.
    let (_, problem) = read_tags(&src.join("a.wav"));
    assert!(problem.is_some());
}

/// M2: a FIFO swapped in after the scan does not hang the transfer (open()
/// on a FIFO blocks until a writer appears; QFO opens with O_NONBLOCK).
#[cfg(unix)]
#[test]
fn source_swapped_for_a_fifo_does_not_hang() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write_plain(&src, "a.wav");
    let (_, mut p) = scanned_plan(&src, &dest);
    p.files[0].source_id = None;

    let a = src.join("a.wav");
    fs::remove_file(&a).unwrap();
    let c = std::ffi::CString::new(a.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

    let journal = t.path().join("j");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run_transfer(&p, &journal));
    });
    let res = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the transfer hung on a FIFO");
    let e = res.unwrap_err();
    assert_eq!(e.code, qfo_core::ErrorCode::E101, "{e}");

    // The tag reader and the scan do not hang on it either.
    let (tx, rx) = std::sync::mpsc::channel();
    let src2 = src.clone();
    std::thread::spawn(move || {
        let _ = tx.send(read_tags(&src2.join("a.wav")).1.is_some());
    });
    assert!(rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("read_tags hung on a FIFO"));
}

// ------------------------------------------------- tampered queue files

/// M3: a queue file edited to list private files cannot make QFO copy them.
#[test]
fn tampered_queue_cannot_send_private_files() {
    let t = tempfile::tempdir().unwrap();
    let music = t.path().join("music");
    write_plain(&music, "song.wav");
    let private = t.path().join("private");
    fs::create_dir_all(&private).unwrap();
    // A fake key header, built at run time so no secret scanner mistakes
    // this test for a leaked key.
    let fake_key = ["-----BEGIN OPENSSH ", "PRIVATE ", "KEY-----"].concat();
    fs::write(private.join("id_rsa"), &fake_key).unwrap();
    fs::write(private.join("key.mp3"), &fake_key).unwrap();
    let qpath = t.path().join("q.json");
    let queue_with = |p: &Path| {
        let json = serde_json::json!({
            "version": 1, "next_id": 1,
            "tracks": [{ "id": 1, "path": p }],
        });
        fs::write(&qpath, json.to_string()).unwrap();
        Queue::load(&qpath)
    };
    // No audio extension: refused while parsing.
    let e = queue_with(&private.join("id_rsa")).unwrap_err();
    assert_eq!(e.code, qfo_core::ErrorCode::E114);
    // Audio extension, but the contents are not audio.
    let e = queue_with(&private.join("key.mp3")).unwrap_err();
    assert!(e.message.contains("not an audio file"), "{e}");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(private.join("id_rsa"), music.join("link.mp3")).unwrap();
        assert!(queue_with(&music.join("link.mp3")).is_err());
    }
    // A missing file is kept (its drive may be unplugged)...
    let q = queue_with(&music.join("unplugged.mp3")).unwrap();
    assert_eq!(q.len(), 1);
    // ...and a real one loads, flagged when outside the chosen folders.
    let q = queue_with(&fs::canonicalize(music.join("song.wav")).unwrap()).unwrap();
    assert!(q.outside_roots(std::slice::from_ref(&music)).is_empty());
    assert_eq!(q.outside_roots(std::slice::from_ref(&private)), q.ids());

    // Even if a queue bypasses loading (built in memory), planning and
    // copying refuse non-audio contents.
    let dest = t.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    let mut fake = q.clone();
    fake.push(vec![qfo_core::queue::NewTrack {
        path: private.join("key.mp3"),
        size: 10,
        tags: Default::default(),
        source_id: None,
    }]);
    let po = PlanOptions::new(OrderMethod::NumberedPrefix);
    let p = plan(fake.tracks(), &dest, &po, &StdFs).unwrap();
    assert!(p.is_blocked(), "{:?}", p.issues);
    let mut p = plan(q.tracks(), &dest, &po, &StdFs).unwrap();
    assert!(!p.is_blocked());
    p.files[0].source = private.join("key.mp3");
    p.files[0].source_id = None;
    let e = run_transfer(&p, &t.path().join("j")).unwrap_err();
    assert_eq!(e.code, qfo_core::ErrorCode::E101, "{e}");
    assert!(dir_names(&dest).is_empty(), "{:?}", dir_names(&dest));
}

// ----------------------------------------------------------- links

#[cfg(unix)]
#[test]
fn links_outside_the_roots_are_refused() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let outside = t.path().join("outside");
    write_plain(&outside, "secret.wav");
    let root = t.path().join("root");
    write_plain(&root, "ok.wav");
    write_plain(&root.join("sub"), "inner.wav");
    symlink(outside.join("secret.wav"), root.join("leak.wav")).unwrap();
    symlink(&outside, root.join("leakdir")).unwrap();
    symlink(&root, root.join("sub").join("loop")).unwrap();
    symlink(root.join("sub"), root.join("again")).unwrap();
    symlink(root.join("nope.wav"), root.join("broken.wav")).unwrap();
    symlink("/etc/passwd", root.join("passwd.mp3")).unwrap();
    symlink("../../../../../../../../etc", root.join("etc")).unwrap();

    let report = scan(
        std::slice::from_ref(&root),
        &ScanOptions::default(),
        &NullSink,
    );
    let names: Vec<String> = report
        .files
        .iter()
        .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&"ok.wav".to_string()));
    assert!(names.contains(&"inner.wav".to_string()));
    let canon_root = fs::canonicalize(&root).unwrap();
    for f in &report.files {
        assert!(f.path.starts_with(&canon_root), "{}", f.path.display());
    }
    let kinds: Vec<ScanIssueKind> = report.issues.iter().map(|i| i.kind).collect();
    let count = |k| kinds.iter().filter(|&&x| x == k).count();
    assert_eq!(
        count(ScanIssueKind::LinkOutsideRoots),
        4,
        "{:?}",
        report.issues
    );
    assert_eq!(count(ScanIssueKind::BrokenLink), 1);
    assert!(count(ScanIssueKind::LinkLoop) >= 1);

    // A link chosen directly as a root is the user's choice and is followed.
    let direct = scan(&[root.join("leakdir")], &ScanOptions::default(), &NullSink);
    assert_eq!(direct.files.len(), 1);
}

#[cfg(windows)]
#[test]
fn links_outside_the_roots_are_refused() {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let t = tempfile::tempdir().unwrap();
    let outside = t.path().join("outside");
    write_plain(&outside, "secret.wav");
    let root = t.path().join("root");
    write_plain(&root, "ok.wav");
    // Creating symlinks needs Developer Mode or admin rights on Windows.
    if symlink_file(outside.join("secret.wav"), root.join("leak.wav")).is_err()
        || symlink_dir(&outside, root.join("leakdir")).is_err()
    {
        eprintln!("skipped: this Windows account cannot create symlinks");
        return;
    }
    let report = scan(
        std::slice::from_ref(&root),
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(report.files.len(), 1);
    assert_eq!(
        report
            .issues
            .iter()
            .filter(|i| i.kind == ScanIssueKind::LinkOutsideRoots)
            .count(),
        2
    );
}

#[test]
fn deep_folders_are_capped() {
    let t = tempfile::tempdir().unwrap();
    let mut d = t.path().join("r");
    for _ in 0..70 {
        d = d.join("d");
    }
    fs::create_dir_all(&d).unwrap();
    write_plain(&d, "deep.wav");
    write_plain(&t.path().join("r"), "top.wav");
    let report = scan(&[t.path().join("r")], &ScanOptions::default(), &NullSink);
    assert_eq!(report.files.len(), 1);
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::TooDeep));
    let limited = scan(
        &[t.path().join("r")],
        &ScanOptions {
            max_files: 0,
            ..ScanOptions::default()
        },
        &NullSink,
    );
    assert!(limited.files.is_empty());
    assert!(limited
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::TooManyFiles));
}

#[test]
fn missing_and_odd_roots() {
    let t = tempfile::tempdir().unwrap();
    let f = write_plain(t.path(), "a.wav");
    let report = scan(
        &[
            t.path().join("does-not-exist"),
            f.clone(),
            f.clone(),
            t.path().to_path_buf(),
            t.path().join("."),
        ],
        &ScanOptions::default(),
        &NullSink,
    );
    assert_eq!(report.files.len(), 1);
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::Missing));
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == ScanIssueKind::Duplicate));
}

// --------------------------------------------------- queue and journal files

#[test]
fn damaged_queue_files_never_panic() {
    let t = tempfile::tempdir().unwrap();
    let lib = t.path().join("lib");
    for i in 0..5 {
        write_track(
            &lib,
            &format!("{i}.mp3"),
            &spec("Ä", "日本", Some(1), Some(i), "\u{202E}x"),
        );
    }
    let mut q = Queue::new();
    q.push(
        scan(&[lib], &ScanOptions::default(), &NullSink)
            .files
            .into_iter()
            .map(Into::into)
            .collect(),
    );
    let json = q.to_json().into_bytes();
    assert!(Queue::from_json(&json).is_ok());
    let mut r = Rng(0x0DD);
    for _ in 0..3_000 {
        let cut = r.below(json.len());
        let _ = Queue::from_json(&json[..cut]);
        let mut flipped = json.clone();
        for _ in 0..1 + r.below(4) {
            let i = r.below(flipped.len());
            flipped[i] = r.next() as u8;
        }
        if let Ok(q2) = Queue::from_json(&flipped) {
            for t in q2.tracks() {
                assert!(t.path.is_absolute());
            }
        }
    }
    // Deeply nested JSON must not overflow the stack.
    let deep = "[".repeat(100_000);
    assert!(Queue::from_json(deep.as_bytes()).is_err());
    let deep = format!(
        "{{\"version\":1,\"next_id\":0,\"tracks\":{}",
        "[".repeat(100_000)
    );
    assert!(Queue::from_json(deep.as_bytes()).is_err());
}

#[test]
fn damaged_journals_never_panic() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("s");
    write_plain(&src, "1.wav");
    write_plain(&src, "2.wav");
    let mut q = Queue::new();
    q.push(
        scan(&[src], &ScanOptions::default(), &NullSink)
            .files
            .into_iter()
            .map(Into::into)
            .collect(),
    );
    let dest = t.path().join("d");
    fs::create_dir(&dest).unwrap();
    let p = plan(
        q.tracks(),
        &dest,
        &PlanOptions::new(OrderMethod::Both),
        &StdFs,
    )
    .unwrap();
    let json = serde_json::to_vec(&Journal::new(&p, 0)).unwrap();
    assert!(Journal::from_json(&json).is_ok());
    let mut r = Rng(0x10AD);
    for _ in 0..3_000 {
        let cut = r.below(json.len());
        let _ = Journal::from_json(&json[..cut]);
        let mut flipped = json.clone();
        let i = r.below(flipped.len());
        flipped[i] = r.next() as u8;
        let _ = Journal::from_json(&flipped);
    }
    // A journal naming a file outside the destination is refused.
    let mut j = Journal::new(&p, 0);
    j.entries[0].part_name = Some("../../victim.qfo-part".into());
    let bad = serde_json::to_vec(&j).unwrap();
    assert!(Journal::from_json(&bad).is_err());
    // A tampered journal in the journal folder cannot make the engine delete
    // anything: it is ignored and a fresh transfer runs.
    let victim = t.path().join("victim.qfo-part");
    fs::write(&victim, b"keep me").unwrap();
    let jdir = t.path().join("jd");
    fs::create_dir(&jdir).unwrap();
    fs::write(Journal::path_for(&jdir, &p.dest_dir), &bad).unwrap();
    let r = TransferEngine::new()
        .run(
            &p,
            &StdFs,
            &TransferOptions::new(&jdir),
            &TransferControl::default(),
            &NullSink,
        )
        .unwrap();
    assert_eq!(r.copied, 2);
    assert_eq!(fs::read(&victim).unwrap(), b"keep me");

    // L2: a journal with the right plan id but another destination folder
    // cannot make the engine delete a partial file in that folder.
    let elsewhere = t.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let victim = elsewhere.join("001 - x.mp3.qfo-part");
    fs::write(&victim, b"someone else's").unwrap();
    let mut j = Journal::new(&p, 0);
    j.dest_dir = elsewhere.clone();
    j.entries[0].part_name = Some("001 - x.mp3.qfo-part".into());
    let jdir = t.path().join("jd2");
    fs::create_dir(&jdir).unwrap();
    fs::write(
        Journal::path_for(&jdir, &p.dest_dir),
        serde_json::to_vec(&j).unwrap(),
    )
    .unwrap();
    let _ = TransferEngine::new().run(
        &p,
        &StdFs,
        &TransferOptions::new(&jdir),
        &TransferControl::default(),
        &NullSink,
    );
    assert_eq!(fs::read(&victim).unwrap(), b"someone else's");
}

/// SS2: a folder full of unusable files keeps only the first
/// MAX_SCAN_ISSUES issues; the rest are counted.
#[test]
fn scan_issues_are_capped_and_counted() {
    use qfo_core::scan::MAX_SCAN_ISSUES;
    let t = tempfile::tempdir().unwrap();
    let n = MAX_SCAN_ISSUES + 250;
    for i in 0..n {
        fs::write(t.path().join(format!("junk{i}.mp3")), b"not audio").unwrap();
    }
    let r = scan(
        &[t.path().to_path_buf()],
        &ScanOptions::default(),
        &NullSink,
    );
    assert!(r.files.is_empty());
    assert_eq!(r.issues.len(), MAX_SCAN_ISSUES);
    assert_eq!(r.more_issues, 250);
    assert_eq!(r.issue_count(), n);
    assert!(r.issues.iter().all(|i| i.kind == ScanIssueKind::NotAudio));
}
