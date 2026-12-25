//! The privacy scrubber: turns log entries into text with personal data
//! replaced by placeholders.
//!
//! - user names and home folders: `<USER>`, `<HOME>` (also `~alice`,
//!   `$HOME`, `%USERPROFILE%`, relative `Users\Leo`); this computer's
//!   name: `<host>`
//! - file and folder names: `<file-1>.mp3` (the extension is kept),
//!   `<folder-1>`; the same name always gets the same number
//! - music metadata: `<tag-1>`
//! - volume labels and phone names: `<device-1>`; serial numbers and
//!   device keys: `<device-serial>`; drive letters are kept (`C:`)
//! - in free text also: paths of every kind, links, e-mail addresses,
//!   secrets, GUIDs, IP and MAC addresses, long hex strings and
//!   serial-like numbers
//!
//! Every name the scrubber has replaced is remembered, and hidden again
//! wherever it turns up later in free text (an error message that quotes
//! a file name, say), however its apostrophes and quote marks are written.
//! Names with fewer than 3 letters or digits, or only digits (a tag `Go`,
//! a year `1999`), are not hidden elsewhere: that would hide ordinary
//! words and numbers. They are still hidden in their own fields, and free
//! text hides unknown words anyway.
//!
//! With "Include full file names", file and folder names are kept; user
//! names, home folders, device names, serials and metadata are still
//! hidden.

use crate::entry::{Entry, Field, Fix, Part};
use crate::find::{find_ext_names, find_file_urls, find_paths, find_quoted_names};
use crate::redact::{self, neutralize, normalize, Segs};
use crate::vocab;
use std::collections::{HashMap, HashSet};

/// The longest text one rendered entry keeps (characters).
pub const MAX_LINE_CHARS: usize = 4000;
const MAX_TEXT_CHARS: usize = 2048;
const MAX_PATH_CHARS: usize = 4096;
const MAX_NAME_CHARS: usize = 1024;
/// The most names numbered per kind; later ones show as `<file-*>`.
const MAX_NAMES: usize = 100_000;
/// The most remembered secrets.
const MAX_SECRETS: usize = 400_000;

/// Folder names that identify nobody, kept so the log stays useful.
const GENERIC_NAMES: &[&str] = &[
    "music",
    "musik",
    "musique",
    "música",
    "musica",
    "muziek",
    "audio",
    "downloads",
    "download",
    "documents",
    "desktop",
    "podcasts",
    "audiobooks",
    "ringtones",
    "notifications",
    "alarms",
    "android",
    "dcim",
    "internal storage",
    "internal shared storage",
    "phone",
    "card",
    "sd card",
    "sdcard",
    "storage",
    "emulated",
    "0",
    "users",
    "home",
    "volumes",
    "media",
    "mnt",
    "run",
    "tmp",
    "temp",
    "private",
    "var",
    "folders",
    "library",
    "appdata",
    "local",
    "roaming",
    "program files",
    "program files (x86)",
    "itunes",
    "itunes media",
    "playlists",
    "public",
    "shared",
    ".local",
    "share",
    "qfo",
    "journals",
    "session",
    "io.github.obamna1234.qfo",
    "application support",
    ".",
    "..",
];

/// Folders under `Users` that are not anyone's home.
const NOT_HOMES: &[&str] = &[
    "public",
    "shared",
    "default",
    "default user",
    "all users",
    ".localized",
];

/// File extensions that mark the end of a file name in free text.
/// Only these are ever shown after a placeholder (`<file-1>.mp3`): any
/// other "extension" may be part of a name (`St.Vincent`, `Mixtape.Sarah`).
const NAME_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "m4b", "m4p", "aac", "alac", "mp4", "mp2", "mpc", "ogg", "oga", "opus",
    "spx", "wav", "aif", "aiff", "aifc", "caf", "wma", "wv", "ape", "tta", "dsf", "dff", "mka",
    "webm", "amr", "3gp", "mid", "midi", "m3u", "m3u8", "pls", "xspf", "wpl", "zpl", "cue", "json",
    "txt", "log", "nfo", "jpg", "jpeg", "png", "gif", "bmp", "webp", "part", "qfo-part", "tmp",
    "lnk",
];

/// The user's home folders and user names, from the environment.
#[derive(Debug, Clone, Default)]
pub struct ScrubContext {
    homes: Vec<(Root, Vec<String>)>,
    users: Vec<String>,
    /// This computer's names, shown as `<host>` (finding R7).
    hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Root {
    /// `/`
    Unix,
    /// `c:` (lower case)
    Drive(String),
    Relative,
}

impl ScrubContext {
    /// A context for the given home folders and user names. The last part
    /// of each home folder is a user name too.
    pub fn new<H: AsRef<str>, U: AsRef<str>>(homes: &[H], users: &[U]) -> Self {
        let mut ctx = ScrubContext::default();
        for h in homes {
            let parts = split(&normalize(h.as_ref()));
            let (root, start) = root_of(&parts);
            let comps: Vec<String> = parts[start..].iter().map(|(_, c)| lower(c)).collect();
            if comps.is_empty() || root == Root::Relative {
                continue;
            }
            if let Some(u) = parts.last() {
                ctx.add_user(&u.1);
            }
            ctx.homes.push((root, comps));
        }
        for u in users {
            ctx.add_user(u.as_ref());
        }
        ctx
    }

    /// The same context, also hiding these computer names (and their
    /// first part, `bobs-mac` of `bobs-mac.local`) as `<host>`.
    pub fn with_hosts<H: AsRef<str>>(mut self, hosts: &[H]) -> Self {
        for h in hosts {
            let h = lower(normalize(h.as_ref()).trim());
            let short = h.split('.').next().unwrap_or_default().to_string();
            for name in [h, short] {
                if !name.is_empty() && name != "localhost" && !self.hosts.contains(&name) {
                    self.hosts.push(name);
                }
            }
        }
        self
    }

    fn add_user(&mut self, u: &str) {
        let u = lower(normalize(u).trim());
        if !u.is_empty() && !self.users.contains(&u) {
            self.users.push(u);
        }
    }

    /// This computer's home folder and user name.
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let mut homes = Vec::new();
        for k in ["HOME", "USERPROFILE"] {
            homes.extend(var(k));
        }
        if let (Some(d), Some(p)) = (var("HOMEDRIVE"), var("HOMEPATH")) {
            homes.push(format!("{d}{p}"));
        }
        let users: Vec<String> = ["USER", "USERNAME", "LOGNAME"]
            .iter()
            .filter_map(|k| var(k))
            .collect();
        let mut hosts: Vec<String> = ["COMPUTERNAME", "HOSTNAME"]
            .iter()
            .filter_map(|k| var(k))
            .collect();
        hosts.extend(qfo_core::fsinfo::host_name());
        Self::new(&homes, &users).with_hosts(&hosts)
    }
}

/// Simple lower case, one character for one (so positions stay put).
fn lower1(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(a), None) => a,
        _ => c,
    }
}

/// [`lower1`], with the other ways to write an apostrophe or a quote mark
/// made plain, so remembered names match however they are typed (`Bob’s`
/// is `Bob's`; finding R8). One character for one.
fn fold1(c: char) -> char {
    match lower1(c) {
        '\u{2019}' | '\u{2018}' | '\u{201B}' | '\u{02BC}' | '\u{02B9}' | '\u{2032}' | '`'
        | '\u{00B4}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201F}' | '\u{2033}' => '"',
        l => l,
    }
}

fn lower(s: &str) -> String {
    s.chars().map(lower1).collect()
}

/// `(separator before, part)` pairs; the second value is the trailing
/// separator.
type Parts = Vec<(String, String)>;

fn split_full(s: &str) -> (Parts, String) {
    let mut parts = Vec::new();
    let mut sep = String::new();
    let mut comp = String::new();
    for c in s.chars() {
        if c == '/' || c == '\\' {
            if !comp.is_empty() {
                parts.push((std::mem::take(&mut sep), std::mem::take(&mut comp)));
            }
            sep.push(c);
        } else {
            comp.push(c);
        }
    }
    if !comp.is_empty() {
        parts.push((std::mem::take(&mut sep), comp));
    }
    (parts, sep)
}

fn split(s: &str) -> Parts {
    split_full(s).0
}

fn is_drive(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// The root of a split path, and the index of its first ordinary part.
fn root_of(parts: &Parts) -> (Root, usize) {
    let Some((sep, first)) = parts.first() else {
        return (Root::Relative, 0);
    };
    let mut k = 0;
    if sep.len() >= 2 && (first == "?" || first == ".") {
        k = 1;
    }
    match parts.get(k) {
        Some((s, c)) if is_drive(c) && (k == 1 || s.is_empty()) => {
            (Root::Drive(c.to_ascii_lowercase()), k + 1)
        }
        _ if !sep.is_empty() && k == 0 => (Root::Unix, 0),
        _ => (Root::Relative, k),
    }
}

/// The name of a variable written as `$NAME`, `${NAME}` or `%NAME%`.
fn variable(s: &str) -> Option<&str> {
    let v = s
        .strip_prefix("${")
        .and_then(|v| v.strip_suffix('}'))
        .or_else(|| s.strip_prefix('%').and_then(|v| v.strip_suffix('%')))
        .or_else(|| s.strip_prefix('$'))?;
    let ok = v.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    ok.then_some(v)
}

/// Common names of removable drives mounted as `/media/<name>`.
fn is_label_name(l: &str) -> bool {
    let base = l.trim_end_matches(|c: char| c.is_ascii_digit());
    matches!(
        base,
        "usb"
            | "cdrom"
            | "cdrw"
            | "cd"
            | "dvd"
            | "floppy"
            | "sd"
            | "sdcard"
            | "disk"
            | "card"
            | "usbdisk"
            | "usbstick"
            | "external"
    )
}

/// Splits `name` into stem and extension, if the extension is one of
/// [`NAME_EXTENSIONS`] (finding P-M2: anything else stays part of the
/// hidden name).
pub(crate) fn split_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(stem) = name.strip_suffix(".qfo-part") {
        if !stem.is_empty() {
            return (stem, Some("qfo-part"));
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => {
            let ext = &name[i + 1..];
            if NAME_EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                (&name[..i], Some(ext))
            } else {
                (name, None)
            }
        }
        _ => (name, None),
    }
}

/// Whether `word` (trailing punctuation removed) ends in a known extension.
pub(crate) fn has_known_ext(word: &str) -> bool {
    let w = word.trim_end_matches(['.', ',', ':', ';', '!', '?', ')', ']', '}']);
    split_ext(w).1.is_some()
}

/// The kinds of remembered secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    File,
    Folder,
    Tag,
    Device,
    Serial,
    User,
    Host,
}

/// The longest remembered name matched in free text, in tokens (words and
/// the characters between them). Longer names are rare, and are hidden by
/// the other rules (paths, unknown words) anyway.
const MAX_MATCH_TOKENS: usize = 128;

/// The end of the token at `i`: a run of letters and digits, or one other
/// character.
fn token_end(low: &[char], i: usize) -> usize {
    if low[i].is_alphanumeric() {
        let mut j = i + 1;
        while j < low.len() && low[j].is_alphanumeric() {
            j += 1;
        }
        j
    } else {
        i + 1
    }
}

fn token_hash(t: &[char]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// Names already hidden somewhere, so they are hidden in free text too.
///
/// A trie of tokens (finding P-L3): matching at a word walks one edge per
/// token, however many names share a first word, so 100,000 names that
/// start with "The" cost no more than one.
#[derive(Debug)]
struct Sweep {
    /// (parent node, token hash) to child node. Node 0 is the root.
    edges: HashMap<(u32, u64), u32>,
    /// Each node's token, to check a hash match.
    tokens: Vec<Box<[char]>>,
    /// The names that end at a node: their kind and placeholder.
    ends: HashMap<u32, Vec<(Kind, Box<str>)>>,
    count: usize,
}

impl Default for Sweep {
    fn default() -> Self {
        Sweep {
            edges: HashMap::new(),
            tokens: vec![Box::new([])],
            ends: HashMap::new(),
            count: 0,
        }
    }
}

impl Sweep {
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn child(&self, node: u32, tok: &[char]) -> Option<u32> {
        let c = *self.edges.get(&(node, token_hash(tok)))?;
        (*self.tokens[c as usize] == *tok).then_some(c)
    }

    /// Remembers a name; returns roughly how many bytes that took.
    fn add(&mut self, raw: &str, kind: Kind, placeholder: &str) -> usize {
        if self.count >= MAX_SECRETS {
            return 0;
        }
        let key: Vec<char> = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .chars()
            .map(fold1)
            .collect();
        let alnum = key.iter().filter(|c| c.is_alphanumeric()).count();
        let digits = key
            .iter()
            .all(|c| c.is_ascii_digit() || !c.is_alphanumeric());
        if key.is_empty() || (kind != Kind::User && (alnum < 3 || digits)) {
            return 0;
        }
        let s: String = key.iter().collect();
        if kind != Kind::User && GENERIC_NAMES.contains(&s.as_str()) {
            return 0;
        }
        let mut bytes = 0;
        let mut node = 0u32;
        let mut i = 0;
        while i < key.len() {
            let e = token_end(&key, i);
            let tok = &key[i..e];
            node = match self.child(node, tok) {
                Some(c) => c,
                None => {
                    bytes += tok.len() * 4 + 64;
                    let c = self.tokens.len() as u32;
                    self.tokens.push(tok.into());
                    self.edges.insert((node, token_hash(tok)), c);
                    c
                }
            };
            i = e;
        }
        let at = self.ends.entry(node).or_default();
        if at.iter().all(|(k, _)| *k != kind) {
            at.push((kind, placeholder.into()));
            self.count += 1;
            bytes += placeholder.len() + 48;
        }
        bytes
    }

    /// The longest remembered name that starts at `i` (a word start), as
    /// (end, kind, placeholder): hidden kinds before kept ones.
    fn longest_at<'a>(
        &'a self,
        low: &[char],
        i: usize,
        skip: &dyn Fn(Kind) -> bool,
        keep: &dyn Fn(Kind) -> bool,
    ) -> Option<(usize, Kind, &'a str)> {
        let mut node = 0u32;
        let mut pos = i;
        let mut best = None;
        for _ in 0..MAX_MATCH_TOKENS {
            if pos >= low.len() {
                break;
            }
            let e = token_end(low, pos);
            match self.child(node, &low[pos..e]) {
                Some(c) => node = c,
                None => break,
            }
            pos = e;
            if let Some(v) = self.ends.get(&node) {
                let pick = v
                    .iter()
                    .filter(|(k, _)| !skip(*k))
                    .min_by_key(|(k, _)| keep(*k));
                if let Some((k, p)) = pick {
                    best = Some((pos, *k, &**p));
                }
            }
        }
        best
    }

    /// A name kept with "Include full file names": still without links,
    /// addresses, serials, user names, device names and metadata.
    fn kept(&self, name: &str) -> String {
        let mut segs = Segs::new(name.to_string());
        redact::links(&mut segs);
        self.apply(
            &mut segs,
            &|k| matches!(k, Kind::File | Kind::Folder | Kind::Tag),
            &|_| false,
        );
        redact::tokens(&mut segs);
        segs.finish().0
    }

    /// Hides remembered secrets in the unprotected pieces. Secrets of the
    /// kinds `skip` names are left alone. Those of the kinds `keep` names
    /// are shown as [`Sweep::kept`] names, protected so later steps leave
    /// them; when a kept and a hidden secret match the same text, it is
    /// hidden.
    fn apply(&self, segs: &mut Segs, skip: &dyn Fn(Kind) -> bool, keep: &dyn Fn(Kind) -> bool) {
        if self.is_empty() {
            return;
        }
        segs.replace(|s| {
            let idx: Vec<(usize, char)> = s.char_indices().collect();
            let low: Vec<char> = idx.iter().map(|&(_, c)| fold1(c)).collect();
            let n = low.len();
            let byte = |i: usize| if i < n { idx[i].0 } else { s.len() };
            let mut out = Vec::new();
            let mut last = 0;
            let mut i = 0;
            while i < n {
                if !low[i].is_alphanumeric() || (i > 0 && low[i - 1].is_alphanumeric()) {
                    i += 1;
                    continue;
                }
                match self.longest_at(&low, i, skip, keep) {
                    Some((end, kind, placeholder)) => {
                        out.push((s[last..byte(i)].to_string(), false));
                        if keep(kind) {
                            out.push((self.kept(&s[byte(i)..byte(end)]), true));
                        } else {
                            out.push((placeholder.to_string(), true));
                        }
                        i = end;
                        last = byte(end);
                    }
                    None => i = token_end(&low, i),
                }
            }
            if out.is_empty() {
                return None;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        });
    }
}

/// Numbers names in the order they are first seen.
#[derive(Debug, Default)]
struct Namer {
    map: HashMap<String, usize>,
}

impl Namer {
    /// The name's number, numbering it if it is new and `room` allows;
    /// and the bytes that took.
    fn number(&mut self, name: &str, room: bool) -> (Option<usize>, usize) {
        let key = lower(name);
        if let Some(&n) = self.map.get(&key) {
            return (Some(n), 0);
        }
        if !room || self.map.len() >= MAX_NAMES {
            return (None, 0);
        }
        let n = self.map.len() + 1;
        let bytes = key.len() + 64;
        self.map.insert(key, n);
        (Some(n), bytes)
    }
}

fn numbered(prefix: &str, n: Option<usize>) -> String {
    match n {
        Some(n) => format!("<{prefix}-{n}>"),
        None => format!("<{prefix}-*>"),
    }
}

/// What the scrubber has learnt so far: the numbering of names, and the
/// names to hide wherever they appear. Kept for the life of the log (until
/// it is cleared), so placeholders stay the same in every view and copy.
///
/// Its memory is capped ([`MAX_LEARNT_BYTES`], finding R5): once full, no
/// more names are remembered, and file and folder names are hidden even
/// with "Include full file names" (a name that could not be remembered
/// might otherwise show where it should be hidden).
#[derive(Debug, Default)]
pub struct ScrubState {
    files: Namer,
    folders: Namer,
    tags: Namer,
    devices: Namer,
    /// User names found in home folder paths (lower case).
    users: HashSet<String>,
    sweep: Sweep,
    /// Roughly how much memory the remembered names take.
    bytes: usize,
    full: bool,
}

/// The most memory the remembered names may take (bytes, roughly).
pub const MAX_LEARNT_BYTES: usize = 8 * 1024 * 1024;

impl ScrubState {
    /// A fresh state that already knows the context's user names.
    pub fn new(ctx: &ScrubContext) -> Self {
        let mut st = ScrubState::default();
        for u in &ctx.users {
            st.bytes += st.sweep.add(u, Kind::User, "<USER>");
        }
        for h in &ctx.hosts {
            st.bytes += st.sweep.add(h, Kind::Host, "<host>");
        }
        st
    }

    /// Whether the memory cap was reached: names are no longer
    /// remembered, and all are hidden.
    pub fn is_full(&self) -> bool {
        self.full
    }

    /// Roughly how much memory the remembered names take.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn room(&self) -> bool {
        !self.full
    }

    fn took(&mut self, bytes: usize) {
        self.bytes += bytes;
        if self.bytes >= MAX_LEARNT_BYTES {
            self.full = true;
        }
    }

    fn remember(&mut self, raw: &str, kind: Kind, placeholder: &str) {
        if self.room() {
            let b = self.sweep.add(raw, kind, placeholder);
            self.took(b);
        }
    }

    fn number(&mut self, which: Kind, name: &str) -> Option<usize> {
        let room = self.room();
        let namer = match which {
            Kind::File => &mut self.files,
            Kind::Folder => &mut self.folders,
            Kind::Tag => &mut self.tags,
            _ => &mut self.devices,
        };
        let (n, b) = namer.number(name, room);
        self.took(b);
        n
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathKind {
    File,
    Folder,
    Unknown,
}

/// One entry, scrubbed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scrubbed {
    pub text: String,
    pub fix: Option<String>,
    /// How many placeholders the entry holds.
    pub hidden: usize,
}

/// Scrubs with a context and state.
pub struct Scrubber<'a> {
    pub(crate) ctx: &'a ScrubContext,
    pub(crate) st: &'a mut ScrubState,
    pub(crate) include_names: bool,
}

impl Scrubber<'_> {
    fn is_user(&self, comp: &str) -> bool {
        let l = lower(comp);
        self.ctx.users.contains(&l) || self.st.users.contains(&l)
    }

    fn learn_user(&mut self, name: &str) {
        let l = lower(name);
        if self.st.room() && self.st.users.len() < MAX_NAMES && !self.ctx.users.contains(&l) {
            let b = l.len() + 48;
            if self.st.users.insert(l) {
                self.st.took(b);
            }
        }
        self.st.remember(name, Kind::User, "<USER>");
    }

    /// Whether file and folder names are shown: asked for, and the state
    /// is not full (R5).
    fn names(&self) -> bool {
        self.include_names && !self.st.full
    }

    fn file_placeholder(&mut self, name: &str) -> String {
        let (stem, ext) = split_ext(name);
        let n = self.st.number(Kind::File, name);
        let base = numbered("file", n);
        let full = match ext {
            Some(e) => format!("{base}.{e}"),
            None => base.clone(),
        };
        self.st.remember(name, Kind::File, &full);
        // A stem that is one everyday word (`error.log`, `Backup.zip`) is
        // not hidden in other text: that would hide the word in every
        // message (finding R9). Names are only ever matched as whole words.
        if ext.is_some() && !vocab::is_listed_word(stem) {
            self.st.remember(stem, Kind::File, &base);
        }
        full
    }

    fn folder_placeholder(&mut self, name: &str) -> String {
        let p = numbered("folder", self.st.number(Kind::Folder, name));
        if !vocab::is_listed_word(name) {
            self.st.remember(name, Kind::Folder, &p);
        }
        p
    }

    fn device_placeholder(&mut self, name: &str) -> String {
        let p = numbered("device", self.st.number(Kind::Device, name));
        // A generic drive name (`usb`, `cdrom`) is not hidden in other text.
        if !is_label_name(&lower(name)) {
            self.st.remember(name, Kind::Device, &p);
        }
        p
    }

    /// A name kept with "Include full file names".
    fn kept_name(&mut self, name: &str) -> String {
        self.st.sweep.kept(name)
    }

    /// One part of a path, after its root and home folder.
    fn path_part(&mut self, comp: &str, last: bool, kind: PathKind) -> String {
        if self.is_user(comp) {
            return "<USER>".into();
        }
        if GENERIC_NAMES.contains(&lower(comp).as_str()) {
            return comp.to_string();
        }
        let file = last
            && match kind {
                PathKind::File => true,
                PathKind::Folder => false,
                PathKind::Unknown => split_ext(comp).1.is_some(),
            };
        if self.names() {
            // Still remembered, so it is hidden when names are left out.
            if file {
                self.file_placeholder(comp);
            } else {
                self.folder_placeholder(comp);
            }
            return self.kept_name(comp);
        }
        if file {
            self.file_placeholder(comp)
        } else {
            self.folder_placeholder(comp)
        }
    }

    /// The number of parts from `k` that are a home folder.
    fn home_at(&mut self, parts: &Parts, k: usize, root: &Root) -> Option<usize> {
        let low: Vec<String> = parts[k..].iter().map(|(_, c)| lower(c)).collect();
        for (hroot, comps) in &self.ctx.homes {
            if hroot == root && low.len() >= comps.len() && low[..comps.len()] == comps[..] {
                return Some(comps.len());
            }
        }
        let c = |i: usize| low.get(i).map(String::as_str);
        // Relative too (`Users\Leo\x`, `..\..\Users\Mia`; finding R7).
        if matches!(c(0), Some("users" | "documents and settings"))
            && c(1).is_some_and(|u| !NOT_HOMES.contains(&u))
        {
            self.learn_user(&parts[k + 1].1);
            return Some(2);
        }
        if *root == Root::Unix && k == 0 {
            if c(0) == Some("home") && c(1).is_some() {
                self.learn_user(&parts[k + 1].1);
                return Some(2);
            }
            if c(0) == Some("var") && c(1) == Some("home") && c(2).is_some() {
                self.learn_user(&parts[k + 2].1);
                return Some(3);
            }
            if c(0) == Some("root") {
                return Some(1);
            }
        }
        None
    }

    /// Scrubs a path (already neutralised).
    fn path(&mut self, s: &str, kind: PathKind) -> String {
        let (mut parts, trailing) = split_full(s);
        // `C:Users\Kim`: a drive, then a path relative to its current folder.
        if let Some((sep, first)) = parts.first() {
            if sep.is_empty() && first.len() > 2 && first.is_char_boundary(2) {
                let (d, rest) = first.split_at(2);
                if is_drive(d) && !rest.starts_with(':') {
                    let (d, rest) = (d.to_string(), rest.to_string());
                    parts[0].1 = d;
                    parts.insert(1, (String::new(), rest));
                }
            }
        }
        let n = parts.len();
        let mut out: Vec<(String, String)> = Vec::new();
        let first_sep = parts.first().map(|p| p.0.len()).unwrap_or(0);
        let mut k = 0;
        let mut root = Root::Relative;
        let mut unc = false;
        if n > 0 && first_sep >= 2 && (parts[0].1 == "?" || parts[0].1 == ".") {
            out.push(parts[0].clone());
            k = 1;
            if k < n && parts[k].1.eq_ignore_ascii_case("UNC") {
                out.push(parts[k].clone());
                k += 1;
                unc = true;
            }
        } else if n > 0 && first_sep >= 2 {
            unc = true;
        }
        let mut homed = false;
        if unc {
            for ph in ["<host>", "<share>"] {
                if k < n {
                    out.push((parts[k].0.clone(), ph.into()));
                    k += 1;
                }
            }
            root = Root::Drive("unc".into());
        } else if k < n && is_drive(&parts[k].1) && (k == 1 || parts[k].0.is_empty()) {
            root = Root::Drive(parts[k].1.to_ascii_lowercase());
            out.push(parts[k].clone());
            k += 1;
        } else if k == 0 && n > 0 && parts[0].0.is_empty() && parts[0].1 == "qfo-phone:" {
            out.push((String::new(), "<phone>".into()));
            k = n.min(3);
        } else if k == 0 && n > 0 && parts[0].0.is_empty() && parts[0].1.starts_with('~') {
            // `~`, and `~alice` (another user's home folder).
            if let Some(u) = parts[0].1.strip_prefix('~').filter(|u| !u.is_empty()) {
                self.learn_user(u);
            }
            out.push((String::new(), "<HOME>".into()));
            k = 1;
            homed = true;
        } else if let Some(v) = (k == 0 && n > 0 && parts[0].0.is_empty())
            .then(|| variable(&parts[0].1))
            .flatten()
        {
            // `$HOME/x`, `%USERPROFILE%\x`; other variables (`$XDG_DATA_HOME`)
            // are kept when they look like one (upper case), else hidden.
            let upper = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
            if ["HOME", "USERPROFILE", "HOMEPATH"].contains(&v.to_ascii_uppercase().as_str()) {
                out.push((String::new(), "<HOME>".into()));
                k = 1;
                homed = true;
            } else if v.bytes().all(upper) {
                out.push(parts[0].clone());
                k = 1;
                homed = true;
            }
        } else if k == 0 && first_sep >= 1 {
            root = Root::Unix;
        }
        if !homed && k < n {
            // Mount points: /media/<user>/<label>, /run/media/<user>/<label>,
            // /Volumes/<label>, /mnt/<label>.
            if root == Root::Unix && k == 0 {
                let low: Vec<String> = parts.iter().take(4).map(|(_, c)| lower(c)).collect();
                let c = |i: usize| low.get(i).map(String::as_str);
                let (user_at, label_at) = match (c(0), c(1)) {
                    // `/media/usb/x.mp3`: a label, not a user (R7).
                    (Some("media"), Some(l))
                        if n > 2
                            && !is_label_name(l)
                            && !(n == 3 && split_ext(&parts[2].1).1.is_some()) =>
                    {
                        (Some(1), Some(2))
                    }
                    (Some("media"), Some(_)) => (None, Some(1)),
                    (Some("run"), Some("media")) if n > 3 => (Some(2), Some(3)),
                    (Some("volumes"), Some(_)) => (None, Some(1)),
                    (Some("mnt"), Some(l)) if l.chars().count() > 1 => (None, Some(1)),
                    _ => (None, None),
                };
                if let Some(l) = label_at {
                    for (sep, comp) in &parts[..l] {
                        out.push((sep.clone(), comp.clone()));
                    }
                    if let Some(u) = user_at {
                        self.learn_user(&parts[u].1);
                        out[u].1 = "<USER>".into();
                    }
                    let dev = self.device_placeholder(&parts[l].1);
                    out.push((parts[l].0.clone(), dev));
                    k = l + 1;
                } else if c(0) == Some("mnt") && n > 1 {
                    // WSL: /mnt/c/Users/<name>
                    out.push(parts[0].clone());
                    out.push(parts[1].clone());
                    k = 2;
                }
            }
            if root == Root::Relative {
                // `..\..\Users\Mia`
                while k < n && (parts[k].1 == "." || parts[k].1 == "..") {
                    out.push(parts[k].clone());
                    k += 1;
                }
            }
            if k < n {
                if let Some(m) = self.home_at(&parts, k, &root) {
                    // "/home/bob" is "<HOME>", not "/<HOME>"; a drive stays.
                    let sep = if k == 0 {
                        String::new()
                    } else {
                        parts[k].0.clone()
                    };
                    out.push((sep, "<HOME>".into()));
                    k += m;
                }
            }
        }
        for (j, (sep, comp)) in parts.iter().enumerate().skip(k) {
            let last = j + 1 == n && trailing.is_empty();
            let p = self.path_part(comp, last, kind);
            out.push((sep.clone(), p));
        }
        let mut s = String::new();
        for (sep, c) in out {
            s.push_str(&sep);
            s.push_str(&c);
        }
        s.push_str(&trailing);
        s
    }

    /// Finds paths in free text and scrubs them.
    fn free_paths(&mut self, segs: &mut Segs) {
        segs.replace(|s| {
            let found = find_paths(s);
            if found.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            let mut last = 0;
            for (a, b) in found {
                out.push((s[last..a].to_string(), false));
                out.push((self.path(&s[a..b], PathKind::Unknown), true));
                last = b;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        });
    }

    /// A file name found in free text: a placeholder, or the name itself
    /// (still without user names, devices, serials and the like) when
    /// names are included.
    fn found_name(&mut self, name: &str) -> String {
        let p = self.file_placeholder(name);
        if self.names() {
            self.kept_name(name)
        } else {
            p
        }
    }

    /// Hides the names found by `find` in the unprotected pieces.
    fn names_in(&mut self, segs: &mut Segs, find: impl Fn(&str) -> Vec<(usize, usize)>) {
        segs.replace(|s| {
            let found = find(s);
            if found.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            let mut last = 0;
            for (a, b) in found {
                out.push((s[last..a].to_string(), false));
                out.push((self.found_name(&s[a..b]), true));
                last = b;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        });
    }

    /// Scrubs `file:` links as paths (`file:///home/bob/x` is
    /// `file://<HOME>/x`); a host other than this computer is hidden.
    fn file_urls(&mut self, segs: &mut Segs) {
        segs.replace(|s| {
            let found = find_file_urls(s);
            if found.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            let mut last = 0;
            for ((pa, pb), (a, b)) in found {
                out.push((s[last..pa].to_string(), false));
                let rest = &s[pa + 5..pb];
                let mut shown = match rest.strip_prefix("//") {
                    Some(h) if h.is_empty() || h.eq_ignore_ascii_case("localhost") => {
                        "file://".to_string()
                    }
                    Some(_) => "file://<host>".to_string(),
                    None => "file:".to_string(),
                };
                let mut path = &s[a..b];
                // file:///C:/Users/x
                let b2 = path.as_bytes();
                if b2.len() >= 3 && b2[0] == b'/' && b2[1].is_ascii_alphabetic() && b2[2] == b':' {
                    shown.push('/');
                    path = &path[1..];
                }
                shown.push_str(&self.path(path, PathKind::Unknown));
                out.push((shown, true));
                last = b;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        });
    }

    /// Scrubs free text: text from the system or from a device, which QFO
    /// does not control. Paths (to the end of their clause), quoted and
    /// bare file names, links, addresses, serial-like tokens and every name
    /// the log has seen are hidden, and then every word that is not a
    /// common word or part of a system message.
    pub fn text(&mut self, raw: &str) -> (String, usize) {
        let decoded = crate::find::percent_decode(raw);
        let mut segs = Segs::new(neutralize(&normalize(&decoded), MAX_TEXT_CHARS));
        self.file_urls(&mut segs);
        redact::links(&mut segs);
        self.free_paths(&mut segs);
        self.names_in(&mut segs, find_quoted_names);
        let absorb = !self.names();
        self.names_in(&mut segs, |s| find_ext_names(s, absorb));
        let names = self.names();
        self.st.sweep.apply(&mut segs, &|_| false, &|k| {
            names && matches!(k, Kind::File | Kind::Folder)
        });
        redact::tokens(&mut segs);
        vocab::hide_unknown(&mut segs);
        segs.finish()
    }

    fn name(&mut self, raw: &str, file: bool) -> String {
        let s = neutralize(&normalize(raw), MAX_NAME_CHARS);
        if self.is_user(&s) {
            return "<USER>".into();
        }
        if GENERIC_NAMES.contains(&lower(&s).as_str()) {
            return s;
        }
        let p = if file {
            self.file_placeholder(&s)
        } else {
            self.folder_placeholder(&s)
        };
        if self.names() {
            self.kept_name(&s)
        } else {
            p
        }
    }

    /// Scrubs one field.
    pub fn field(&mut self, f: &Field) -> (String, usize) {
        let count = |s: String| {
            let n = s.matches('<').count();
            (s, n)
        };
        match f {
            Field::Count(n) => (n.to_string(), 0),
            Field::Source(file, line) => {
                // Only a plain source file name ("app.rs"); anything else
                // is not QFO's code and is hidden.
                let plain = file.len() <= 64
                    && file.ends_with(".rs")
                    && file
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
                if plain {
                    (format!("{file}:{line}"), 0)
                } else {
                    (format!("<source>:{line}"), 1)
                }
            }
            Field::Bytes(n) => (format_bytes(*n), 0),
            Field::Text(t) => self.text(t),
            Field::FilePath(p) => {
                let s = neutralize(&normalize(p), MAX_PATH_CHARS);
                count(self.path(&s, PathKind::File))
            }
            Field::FolderPath(p) => {
                let s = neutralize(&normalize(p), MAX_PATH_CHARS);
                count(self.path(&s, PathKind::Folder))
            }
            Field::FileName(n) => count(self.name(n, true)),
            Field::FolderName(n) => count(self.name(n, false)),
            Field::Tag(t) => {
                let s = neutralize(&normalize(t), MAX_NAME_CHARS);
                let p = numbered("tag", self.st.number(Kind::Tag, &s));
                self.st.remember(&s, Kind::Tag, &p);
                (p, 1)
            }
            Field::Device(d) => {
                let s = neutralize(&normalize(d), MAX_NAME_CHARS);
                (self.device_placeholder(&s), 1)
            }
            Field::Serial(d) => {
                let s = neutralize(&normalize(d), MAX_NAME_CHARS);
                self.st.remember(&s, Kind::Serial, "<device-serial>");
                ("<device-serial>".into(), 1)
            }
            Field::User(u) => {
                let s = neutralize(&normalize(u), MAX_NAME_CHARS);
                self.learn_user(&s);
                ("<USER>".into(), 1)
            }
        }
    }

    /// Learns an entry's names without keeping the text (when it is
    /// recorded, so numbering follows the order of events, and names in
    /// paths in free text are hidden in every entry, earlier ones too).
    pub fn learn(&mut self, e: &Entry) {
        for p in &e.parts {
            if let Part::Field(f) = p {
                self.field(f);
            }
        }
        if let Some(Fix::Text(t)) = &e.fix {
            self.text(t);
        }
    }

    /// Scrubs one entry.
    pub fn entry(&mut self, e: &Entry) -> Scrubbed {
        let mut text = String::new();
        let mut hidden = 0;
        for p in &e.parts {
            #[cfg(test)]
            if matches!(p, Part::Lit(s) if *s == TEST_PANIC) {
                panic!("scrubber test panic");
            }
            match p {
                Part::Lit(s) => text.push_str(&neutralize(s, MAX_LINE_CHARS)),
                Part::Field(f) => {
                    let (s, h) = self.field(f);
                    text.push_str(&s);
                    hidden += h;
                }
            }
        }
        if text.chars().count() > MAX_LINE_CHARS {
            text = text.chars().take(MAX_LINE_CHARS).collect::<String>() + "…";
        }
        let fix = match &e.fix {
            None => None,
            Some(Fix::Static(s)) => Some(neutralize(s, MAX_TEXT_CHARS)),
            Some(Fix::Text(s)) => {
                let (t, h) = self.text(s);
                hidden += h;
                Some(t)
            }
        };
        Scrubbed { text, fix, hidden }
    }
}

/// An entry with this text makes the scrubber panic (unit tests only).
#[cfg(test)]
pub(crate) const TEST_PANIC: &str = "\u{0}scrubber-test-panic";

/// "212 MB": decimal units, three significant digits at most.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        return format!("{n} B");
    }
    let s = if v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    format!("{} {}", s.trim_end_matches(".0"), UNITS[i])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_formatted_like_the_interface() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(212_000_000), "212 MB");
        assert_eq!(format_bytes(31_200_000_000), "31.2 GB");
        assert_eq!(format_bytes(32_000_000_000), "32 GB");
    }
}
