//! The M5 privacy pen test's seeded harness, as a regression test: 6,000
//! sessions, each with one error message QFO does not control (a path to
//! a planted file in 28 shapes: Windows, Unix, quoted, encoded, `file:`
//! links, decomposed Unicode, zero-width characters, bare names, tag and
//! phone text...) as the message and as the fix, half of them after typed
//! entries that name the same things. No export or view may show a planted
//! user, tag, device, host or serial; without "Include full file names",
//! no file or folder name either.
//!
//! The seed is fixed; set `QFO_SEED` (decimal or 0x hex) to try others.

use qfo_log::{Entry, ExportOptions, Log, ScrubContext};
use std::collections::BTreeMap;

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
}

const DEFAULT_SEED: u64 = 0x00c0_ffee_5eed;

/// The seed from `QFO_SEED` (decimal or 0x hex; unset or empty: the fixed
/// one). One that cannot be read is an error, not silently the default: a
/// run asked to try another seed must not quietly test the usual one.
fn parse_seed(value: Option<&str>) -> Result<u64, String> {
    let s = value.unwrap_or_default().trim();
    if s.is_empty() {
        return Ok(DEFAULT_SEED);
    }
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(&h.replace('_', ""), 16).ok(),
        None => s.replace('_', "").parse().ok(),
    };
    parsed
        .map(|n| n.max(1))
        .ok_or_else(|| format!("QFO_SEED={s:?} is not a number (decimal or 0x hex)"))
}

fn seed() -> u64 {
    let value = std::env::var("QFO_SEED").ok();
    parse_seed(value.as_deref()).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn an_unreadable_seed_fails_loudly() {
    assert_eq!(parse_seed(None), Ok(DEFAULT_SEED));
    assert_eq!(parse_seed(Some(" ")), Ok(DEFAULT_SEED));
    assert_eq!(parse_seed(Some("42")), Ok(42));
    assert_eq!(parse_seed(Some("0x2a")), Ok(42));
    assert_eq!(parse_seed(Some("0")), Ok(1));
    for bad in ["seed", "12abc", "0xzz", "-5", "1.5"] {
        let e = parse_seed(Some(bad)).unwrap_err();
        assert!(e.contains("QFO_SEED"), "{e}");
    }
}

const USERS: &[&str] = &["zq7user", "Zoë Ñandú", "Bob Smith"];

fn homes() -> Vec<String> {
    vec![
        "/home/zq7user".into(),
        "C:\\Users\\Zoë Ñandú".into(),
        "/Users/Bob Smith".into(),
    ]
}

fn nfd(s: &str) -> String {
    s.replace('ë', "e\u{308}")
        .replace('Ñ', "N\u{303}")
        .replace('ú', "u\u{301}")
}

fn pct(s: &str) -> String {
    s.replace(' ', "%20")
        .replace('/', "%2F")
        .replace('ë', "%C3%AB")
}

const KINDS: usize = 28;

/// Shape `k` of a message naming the planted file under user `u`'s home.
fn mutate(r: &mut Rng, k: usize, u: usize) -> (&'static str, String) {
    let user = USERS[u];
    let album = [
        "Kanaryalbum",
        "Kanaryalbum Live",
        "Kanaryalbum Live At The Big Hall Deluxe",
    ][r.below(3)];
    let file = [
        "Kanaryfilez.mp3",
        "Kanaryfilez (Remix).flac",
        "Kanaryfilez",
        "Rock 'n' Kanaryfilez.mp3",
    ][r.below(4)];
    let unix = |user: &str| {
        if u == 2 {
            format!("/Users/{user}/Music/{album}/{file}")
        } else {
            format!("/home/{user}/Music/{album}/{file}")
        }
    };
    let win = |user: &str| format!("C:\\Users\\{user}\\Music\\{album}\\{file}");
    let os = [
        "Permission denied (os error 13)",
        "No such file or directory (os error 2)",
        "Access is denied. (os error 5)",
    ][r.below(3)];
    let zero_width = user
        .replacen('7', "7\u{200b}", 1)
        .replacen('o', "o\u{200b}", 1)
        .replacen('S', "\u{200d}S", 1);
    let (label, p) = match k {
        0 => ("unix", unix(user)),
        1 => ("win", win(user)),
        2 => ("mixed-sep", win(user).replacen('\\', "/", 2)),
        3 => ("verbatim", format!("\\\\?\\{}", win(user))),
        4 => ("file-url", format!("file://{}", unix(user))),
        5 => ("pct-encoded", pct(&unix(user))),
        6 => ("json-escaped", win(user).replace('\\', "\\\\")),
        7 => ("upper", unix(&user.to_uppercase())),
        8 => ("nfd", nfd(&win(user))),
        9 => ("zero-width", unix(&zero_width)),
        10 => ("single-quoted", format!("'{}'", win(user))),
        11 => ("double-quoted", format!("\"{}\"", unix(user))),
        12 => ("parens", format!("({})", unix(user))),
        13 => ("trailing-punct", format!("{}.!?;", win(user))),
        14 => ("tilde", format!("~/Music/{album}/{file}")),
        15 => ("wsl", format!("/mnt/c/Users/{user}/Music/{album}/{file}")),
        16 => ("key=value", format!("path={}", unix(user))),
        17 => ("bare-name", format!("{file} in {album}")),
        18 => ("quoted-name", format!("'{file}'")),
        19 => (
            "folder-only",
            format!("/media/{user}/CANARYUSB/Music/{album}/"),
        ),
        20 => (
            "unc",
            format!("\\\\CANARYHOST\\share\\{user}\\{album}\\{file}"),
        ),
        21 => ("relative", format!("Music/{album}/{file}")),
        22 => ("nfd-bare-user", format!("user {} has no access", nfd(user))),
        23 => ("bare-user", format!("user {user} has no access")),
        24 => (
            "tag-text",
            "tag 'Kanarytagz' artist Kanarytagz unreadable".to_string(),
        ),
        25 => (
            "phone-err",
            "MTP device CANARYPHONE's Galaxy (CANARYDEV9X8Y7Z) not responding".to_string(),
        ),
        26 => ("colon-path", format!("error:{}", unix(user))),
        27 => (
            "lower-drive-fwd",
            format!("c:/users/{}/music/{album}/{file}", user.to_lowercase()),
        ),
        _ => unreachable!(),
    };
    let text = match r.below(3) {
        0 => format!("{p}: {os}"),
        1 => format!("{os}: {p}"),
        _ => format!("cannot open {p} ({os})"),
    };
    (label, text)
}

/// The planted secrets found in `out` (lower case).
fn canaries_in(out: &str, include_names: bool) -> Vec<&'static str> {
    let low = out.to_lowercase();
    let mut c = vec![
        "zq7user",
        "zoë",
        "ñandú",
        "zoe\u{308}",
        "n\u{303}andu\u{301}",
        "bob smith",
        "smith",
        "kanarytagz",
        "canaryphone",
        "canarydev",
        "canaryusb",
        "canaryhost",
        "zq7\\u{200b}user",
    ];
    if !include_names {
        c.extend(["kanaryfilez", "kanaryalbum", "remix", "big hall", "deluxe"]);
    }
    c.into_iter().filter(|k| low.contains(k)).collect()
}

fn session(r: &mut Rng, warm: bool, k: usize, u: usize) -> (&'static str, String, Log) {
    let log = Log::new(ScrubContext::new(&homes(), &USERS[..1]));
    if warm {
        log.record(
            Entry::info()
                .t("Phone connected: ")
                .device("CANARYPHONE's Galaxy")
                .t(" (MTP) ")
                .serial("CANARYDEV9X8Y7Z"),
        );
        log.record(Entry::info().t("Drive connected: ").device("CANARYUSB"));
        log.record(
            Entry::info()
                .t("Added ")
                .n(3)
                .t(" files from ")
                .folder_path(format!("{}/Music/Kanaryalbum", homes()[u])),
        );
        log.record(Entry::info().t("File 1: copied ").file("Kanaryfilez.mp3"));
    }
    let (label, text) = mutate(r, k, u);
    log.record(
        Entry::error()
            .code("QFO-E107")
            .text(text.clone())
            .fix_text(text.clone()),
    );
    (label, text, log)
}

#[test]
fn seeded_sessions_never_leak() {
    let seed = seed();
    let mut r = Rng(seed);
    let mut stats: BTreeMap<(&str, bool, bool), (usize, usize)> = BTreeMap::new();
    let mut examples: BTreeMap<String, String> = BTreeMap::new();
    let sessions = 6000;
    let (mut total, mut leaks) = (0, 0);
    for i in 0..sessions {
        let k = i % KINDS;
        let u = r.below(3);
        let warm = r.below(2) == 0;
        let (label, input, log) = session(&mut r, warm, k, u);
        for inc in [false, true] {
            let out = log
                .export(ExportOptions {
                    include_names: inc,
                    ..Default::default()
                })
                .text;
            let view = log
                .view(0, inc)
                .lines
                .iter()
                .map(|l| format!("{} {}", l.text, l.fix.clone().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n");
            let mut hit = canaries_in(&out, inc);
            hit.extend(canaries_in(&view, inc));
            let e = stats.entry((label, warm, inc)).or_default();
            e.0 += 1;
            total += 1;
            if !hit.is_empty() {
                e.1 += 1;
                leaks += 1;
                examples
                    .entry(format!("{label} warm={warm} names={inc}"))
                    .or_insert_with(|| {
                        format!(
                            "{hit:?}\n   in : {input}\n   out: {}",
                            out.lines().last().unwrap_or("")
                        )
                    });
            }
        }
    }
    let mut report = format!("seed {seed:#x}: {leaks} of {total} exports leaked\n");
    for ((label, warm, inc), (c, l)) in &stats {
        if *l > 0 {
            report.push_str(&format!(
                "{label:16} warm={warm:5} names={inc:5}: {l}/{c}\n"
            ));
        }
    }
    for (k, v) in &examples {
        report.push_str(&format!("--- {k}: {v}\n"));
    }
    assert_eq!(leaks, 0, "{report}");
}
