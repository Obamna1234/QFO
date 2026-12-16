//! Property test with a fixed seed (RomCrate `hostile.rs` pattern): random
//! log entries with planted secrets (user names, file and folder names,
//! tags, device names, serial numbers) in typed fields, in paths and in
//! free text. The scrubbed copy must never contain any planted secret,
//! except file and folder names when "Include full file names" is on.
//!
//! Set `QFO_SEED` to try other seeds.

use qfo_log::{Entry, ExportOptions, Log, ScrubContext, Severity};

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
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const DEFAULT_SEED: u64 = 0x5eed_2026_0f9f;

/// The seed from `QFO_SEED` (unset or empty: the fixed one); one that
/// cannot be read fails the run instead of quietly using the default.
fn parse_seed(value: Option<&str>) -> Result<u64, String> {
    let s = value.unwrap_or_default().trim();
    if s.is_empty() {
        return Ok(DEFAULT_SEED);
    }
    s.parse::<u64>()
        .map(|n| n.max(1))
        .map_err(|_| format!("QFO_SEED={s:?} is not a whole number"))
}

fn seed() -> u64 {
    let value = std::env::var("QFO_SEED").ok();
    parse_seed(value.as_deref()).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn an_unreadable_seed_fails_loudly() {
    assert_eq!(parse_seed(None), Ok(DEFAULT_SEED));
    assert_eq!(parse_seed(Some("7")), Ok(7));
    assert!(parse_seed(Some("seven")).unwrap_err().contains("QFO_SEED"));
}

const LOWER: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'k', 'm', 'n', 'p', 'q', 'r', 's', 't', 'v', 'w', 'x',
    'z', 'é', 'ü', 'ß', 'ж', 'λ',
];
const UPPER: &[char] = &['B', 'D', 'F', 'G', 'K', 'Q', 'X', 'Z', 'Ö', 'Ж'];
const DIGITS: &[char] = &['2', '3', '4', '5', '6', '7', '8', '9'];

/// A random word that cannot be English (mixed case and a digit).
fn word(r: &mut Rng) -> String {
    let len = 6 + r.below(6);
    let mut s = String::new();
    s.push(*r.pick(UPPER));
    for _ in 1..len - 1 {
        s.push(*r.pick(LOWER));
    }
    s.push(*r.pick(DIGITS));
    s
}

/// A secret of one or two words.
fn secret(r: &mut Rng) -> String {
    if r.below(3) == 0 {
        format!("{} {}", word(r), word(r))
    } else {
        word(r)
    }
}

const EXTS: &[&str] = &["mp3", "flac", "m4a", "ogg", "wav", "opus"];
const FILLER: &[&str] = &[
    "copy failed",
    "access denied",
    "os error 5",
    "the device stopped answering",
    "retrying",
    "timed out after 30 s",
    "(read only)",
];

#[derive(Default)]
struct Planted {
    user: String,
    files: Vec<String>,
    folders: Vec<String>,
    tags: Vec<String>,
    devices: Vec<String>,
    serials: Vec<String>,
}

fn home(r: &mut Rng, user: &str) -> String {
    match r.below(4) {
        0 => format!("/home/{user}"),
        1 => format!("C:\\Users\\{user}"),
        2 => format!("/Users/{user}"),
        _ => format!("C:\\USERS\\{}", user.to_uppercase()),
    }
}

/// A random path under the home folder or on a drive, through planted folders.
fn path(r: &mut Rng, p: &Planted) -> String {
    let win = r.below(2) == 0;
    let sep = if win { "\\" } else { "/" };
    let mut s = match r.below(4) {
        0 if win => format!("C:\\Users\\{}", p.user),
        0 => format!("/home/{}", p.user),
        1 if win => "E:".to_string(),
        1 => format!("/media/{}/{}", p.user, r.pick(&p.devices)),
        2 if !win => format!("/Volumes/{}", r.pick(&p.devices)),
        _ if win => format!("C:\\Users\\{}\\Music", p.user.to_uppercase()),
        _ => format!("/Users/{}/Music", p.user),
    };
    for _ in 0..r.below(3) {
        s.push_str(sep);
        s.push_str(r.pick(&p.folders));
    }
    s.push_str(sep);
    s.push_str(r.pick(&p.files));
    s
}

fn entry(r: &mut Rng, p: &Planted) -> Entry {
    let sev = *r.pick(&[
        Severity::Info,
        Severity::Warning,
        Severity::Error,
        Severity::Debug,
    ]);
    let e = Entry::new(sev);
    match r.below(12) {
        0 => e
            .t("Added ")
            .n(r.below(500))
            .t(" files from ")
            .folder_path(path(r, p)),
        1 => e
            .code("QFO-W211")
            .t("No track number: ")
            .file_path(path(r, p)),
        2 => e
            .t("Phone connected: ")
            .device(r.pick(&p.devices).clone())
            .t(" ")
            .serial(r.pick(&p.serials).clone()),
        3 => e
            .t("Sorted ")
            .tag(r.pick(&p.tags).clone())
            .t(" by ")
            .tag(r.pick(&p.tags).clone()),
        4 => e
            .t("File ")
            .n(r.below(99))
            .t(": ")
            .file(r.pick(&p.files).clone())
            .t(" in ")
            .folder(r.pick(&p.folders).clone()),
        5 => {
            let f = r.pick(FILLER);
            e.code("QFO-E101")
                .text(format!("cannot open {}: {f}", path(r, p)))
        }
        6 => e.text(format!(
            "cannot open \"{}\": {}",
            path(r, p),
            r.pick(FILLER)
        )),
        7 => e.text(format!("'{}' {}", r.pick(&p.files), r.pick(FILLER))),
        8 => e.text(format!(
            "{} {} on {} (serial {}) {}",
            r.pick(FILLER),
            r.pick(&p.tags),
            r.pick(&p.devices),
            r.pick(&p.serials),
            p.user
        )),
        9 => e.t("Signed in as ").user(p.user.clone()),
        10 => e.text(format!(
            "{} / {} - {}",
            r.pick(&p.folders),
            r.pick(&p.tags),
            r.pick(&p.devices)
        )),
        _ => e
            .text(format!("home is {}", home(r, &p.user)))
            .fix_text(format!("ask {}", p.user)),
    }
}

fn leaks(text: &str, secrets: &[&String]) -> Vec<String> {
    let low = text.to_lowercase();
    secrets
        .iter()
        .filter(|s| low.contains(&s.to_lowercase()))
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn planted_secrets_never_leak() {
    let mut r = Rng(seed());
    for round in 0..300 {
        let mut p = Planted {
            user: word(&mut r),
            ..Planted::default()
        };
        for _ in 0..3 {
            p.files.push(format!("{}.{}", secret(&mut r), r.pick(EXTS)));
            p.folders.push(secret(&mut r));
            p.tags.push(secret(&mut r));
            p.devices.push(secret(&mut r));
            p.serials.push(format!(
                "{}{}",
                word(&mut r).to_uppercase(),
                r.below(1_000_000)
            ));
        }
        let ctx = ScrubContext::new(&[home(&mut r, &p.user)], &[p.user.clone()]);
        let log = Log::new(ctx);
        log.set_debug(true);
        for _ in 0..(5 + r.below(20)) {
            log.record(entry(&mut r, &p));
        }
        // A name can only be recognised in free text once QFO has logged
        // it as what it is somewhere (any entry, before or after).
        log.record(
            Entry::debug()
                .t("Devices: ")
                .device(p.devices[0].clone())
                .t(", ")
                .device(p.devices[1].clone())
                .t(", ")
                .device(p.devices[2].clone()),
        );
        for i in 0..3 {
            log.record(
                Entry::debug()
                    .serial(p.serials[i].clone())
                    .tag(p.tags[i].clone())
                    .folder(p.folders[i].clone())
                    .file(p.files[i].clone()),
            );
        }
        let stems: Vec<String> = p
            .files
            .iter()
            .map(|f| {
                f.rsplit_once('.')
                    .map(|(s, _)| s.to_string())
                    .unwrap_or_default()
            })
            .collect();
        let always: Vec<&String> = std::iter::once(&p.user)
            .chain(&p.tags)
            .chain(&p.devices)
            .chain(&p.serials)
            .collect();
        let names: Vec<&String> = stems.iter().chain(&p.folders).collect();

        let hidden = log.export(ExportOptions::default()).text;
        let all: Vec<&String> = always
            .iter()
            .copied()
            .chain(names.iter().copied())
            .collect();
        let bad = leaks(&hidden, &all);
        assert!(
            bad.is_empty(),
            "seed {} round {round}: {bad:?} in\n{hidden}",
            seed()
        );
        let view: String = log
            .view(0, false)
            .lines
            .iter()
            .map(|l| format!("{} {}\n", l.text, l.fix.clone().unwrap_or_default()))
            .collect();
        let bad = leaks(&view, &all);
        assert!(bad.is_empty(), "view, round {round}: {bad:?} in\n{view}");

        let full = log
            .export(ExportOptions {
                include_names: true,
                ..ExportOptions::default()
            })
            .text;
        let bad = leaks(&full, &always);
        assert!(
            bad.is_empty(),
            "full names, round {round}: {bad:?} in\n{full}"
        );
    }
}
