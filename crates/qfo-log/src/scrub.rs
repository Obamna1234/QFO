//! The privacy scrubber: turns log entries into text with personal data
//! replaced by placeholders.
//!
//! - user names and home folders: `<USER>`, `<HOME>`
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
//! a file name, say).
//!
//! With "Include full file names", file and folder names are kept; user
//! names, home folders, device names, serials and metadata are still
//! hidden.

use crate::entry::{Entry, Field, Fix, Part};
use crate::redact::{self, neutralize, Segs};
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
const NAME_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "alac", "mp4", "ogg", "oga", "opus", "wav", "aif", "aiff", "aifc",
    "wma", "m3u", "m3u8", "pls", "cue", "json", "txt", "log", "jpg", "jpeg", "png", "part",
    "qfo-part", "tmp", "lnk", "wv", "ape", "dsf", "mka", "webm",
];

/// The user's home folders and user names, from the environment.
#[derive(Debug, Clone, Default)]
pub struct ScrubContext {
    homes: Vec<(Root, Vec<String>)>,
    users: Vec<String>,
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
            let parts = split(h.as_ref());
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

    fn add_user(&mut self, u: &str) {
        let u = lower(u.trim());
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
        Self::new(&homes, &users)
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

/// Splits `name` into stem and extension (1 to 8 ASCII letters/digits,
/// with at least one letter, or `qfo-part`).
fn split_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(stem) = name.strip_suffix(".qfo-part") {
        if !stem.is_empty() {
            return (stem, Some("qfo-part"));
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => {
            let ext = &name[i + 1..];
            let ok = (1..=8).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                && ext.bytes().any(|b| b.is_ascii_alphabetic());
            if ok {
                (&name[..i], Some(ext))
            } else {
                (name, None)
            }
        }
        _ => (name, None),
    }
}

/// Whether `word` (trailing punctuation removed) ends in a known extension.
fn has_known_ext(word: &str) -> bool {
    let w = word.trim_end_matches(['.', ',', ':', ';', '!', '?', ')', ']', '}']);
    match split_ext(w) {
        (_, Some(ext)) => NAME_EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext)),
        _ => false,
    }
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
}

#[derive(Debug)]
struct Secret {
    chars: Vec<char>,
    kind: Kind,
    placeholder: String,
}

/// Names already hidden somewhere, so they are hidden in free text too.
#[derive(Debug, Default)]
struct Sweep {
    secrets: Vec<Secret>,
    by_first_word: HashMap<String, Vec<u32>>,
    seen: HashSet<(Kind, String)>,
}

impl Sweep {
    fn add(&mut self, raw: &str, kind: Kind, placeholder: &str) {
        if self.secrets.len() >= MAX_SECRETS {
            return;
        }
        let key: Vec<char> = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .chars()
            .map(lower1)
            .collect();
        let alnum = key.iter().filter(|c| c.is_alphanumeric()).count();
        let digits = key
            .iter()
            .all(|c| c.is_ascii_digit() || !c.is_alphanumeric());
        if key.is_empty() || (kind != Kind::User && (alnum < 3 || digits)) {
            return;
        }
        let s: String = key.iter().collect();
        if kind != Kind::User && GENERIC_NAMES.contains(&s.as_str()) {
            return;
        }
        if !self.seen.insert((kind, s)) {
            return;
        }
        let first: String = key.iter().take_while(|c| c.is_alphanumeric()).collect();
        self.by_first_word
            .entry(first)
            .or_default()
            .push(self.secrets.len() as u32);
        self.secrets.push(Secret {
            chars: key,
            kind,
            placeholder: placeholder.to_string(),
        });
    }

    /// Hides remembered secrets in the unprotected pieces. `skip` says
    /// which kinds are left alone.
    fn apply(&self, segs: &mut Segs, skip: &dyn Fn(Kind) -> bool) {
        if self.secrets.is_empty() {
            return;
        }
        segs.replace(|s| {
            let idx: Vec<(usize, char)> = s.char_indices().collect();
            let low: Vec<char> = idx.iter().map(|&(_, c)| lower1(c)).collect();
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
                let mut j = i;
                while j < n && low[j].is_alphanumeric() {
                    j += 1;
                }
                let word: String = low[i..j].iter().collect();
                let mut best: Option<&Secret> = None;
                for &k in self.by_first_word.get(&word).into_iter().flatten() {
                    let sec = &self.secrets[k as usize];
                    let l = sec.chars.len();
                    if skip(sec.kind)
                        || i + l > n
                        || low[i..i + l] != sec.chars[..]
                        || (i + l < n && low[i + l].is_alphanumeric())
                        || best.is_some_and(|b| b.chars.len() >= l)
                    {
                        continue;
                    }
                    best = Some(sec);
                }
                match best {
                    Some(sec) => {
                        out.push((s[last..byte(i)].to_string(), false));
                        out.push((sec.placeholder.clone(), true));
                        i += sec.chars.len();
                        last = byte(i);
                    }
                    None => i = j,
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
    fn number(&mut self, name: &str) -> Option<usize> {
        let key = lower(name);
        if let Some(&n) = self.map.get(&key) {
            return Some(n);
        }
        if self.map.len() >= MAX_NAMES {
            return None;
        }
        let n = self.map.len() + 1;
        self.map.insert(key, n);
        Some(n)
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
#[derive(Debug, Default)]
pub struct ScrubState {
    files: Namer,
    folders: Namer,
    tags: Namer,
    devices: Namer,
    /// User names found in home folder paths (lower case).
    users: HashSet<String>,
    sweep: Sweep,
}

impl ScrubState {
    /// A fresh state that already knows the context's user names.
    pub fn new(ctx: &ScrubContext) -> Self {
        let mut st = ScrubState::default();
        for u in &ctx.users {
            st.sweep.add(u, Kind::User, "<USER>");
        }
        st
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
        if self.st.users.len() < MAX_NAMES && !self.ctx.users.contains(&l) {
            self.st.users.insert(l);
        }
        self.st.sweep.add(name, Kind::User, "<USER>");
    }

    fn file_placeholder(&mut self, name: &str) -> String {
        let (stem, ext) = split_ext(name);
        let n = self.st.files.number(name);
        let base = numbered("file", n);
        let full = match ext {
            Some(e) => format!("{base}.{e}"),
            None => base.clone(),
        };
        self.st.sweep.add(name, Kind::File, &full);
        if ext.is_some() {
            self.st.sweep.add(stem, Kind::File, &base);
        }
        full
    }

    fn folder_placeholder(&mut self, name: &str) -> String {
        let p = numbered("folder", self.st.folders.number(name));
        self.st.sweep.add(name, Kind::Folder, &p);
        p
    }

    fn device_placeholder(&mut self, name: &str) -> String {
        let p = numbered("device", self.st.devices.number(name));
        self.st.sweep.add(name, Kind::Device, &p);
        p
    }

    /// A name kept with "Include full file names": still without links,
    /// addresses, serials, user names, device names and metadata.
    fn kept_name(&mut self, name: &str) -> String {
        let mut segs = Segs::new(name.to_string());
        redact::links(&mut segs);
        self.st.sweep.apply(&mut segs, &|k| {
            matches!(k, Kind::File | Kind::Folder | Kind::Tag)
        });
        redact::tokens(&mut segs);
        segs.finish().0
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
        if self.include_names {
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
        let rooted = *root != Root::Relative;
        if rooted
            && matches!(c(0), Some("users" | "documents and settings"))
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
        let (parts, trailing) = split_full(s);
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
        } else if k == 0 && n > 0 && parts[0].0.is_empty() && parts[0].1 == "~" {
            out.push((String::new(), "<HOME>".into()));
            k = 1;
            homed = true;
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
                    (Some("media"), Some(_)) if n > 2 => (Some(1), Some(2)),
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

    /// Hides quoted file names in free text ('Song.mp3', "Song.mp3").
    fn quoted_names(&mut self, segs: &mut Segs) {
        segs.replace(|s| {
            let found = find_quoted_names(s);
            if found.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            let mut last = 0;
            for (a, b) in found {
                out.push((s[last..a].to_string(), false));
                let name = &s[a..b];
                let p = if self.include_names {
                    self.file_placeholder(name);
                    self.kept_name(name)
                } else {
                    self.file_placeholder(name)
                };
                out.push((p, true));
                last = b;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        });
    }

    /// Scrubs free text.
    pub fn text(&mut self, raw: &str) -> (String, usize) {
        let mut segs = Segs::new(neutralize(raw, MAX_TEXT_CHARS));
        redact::links(&mut segs);
        self.free_paths(&mut segs);
        self.quoted_names(&mut segs);
        let names = self.include_names;
        self.st.sweep.apply(&mut segs, &|k| {
            names && matches!(k, Kind::File | Kind::Folder)
        });
        redact::tokens(&mut segs);
        segs.finish()
    }

    fn name(&mut self, raw: &str, file: bool) -> String {
        let s = neutralize(raw, MAX_NAME_CHARS);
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
        if self.include_names {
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
                let s = neutralize(p, MAX_PATH_CHARS);
                count(self.path(&s, PathKind::File))
            }
            Field::FolderPath(p) => {
                let s = neutralize(p, MAX_PATH_CHARS);
                count(self.path(&s, PathKind::Folder))
            }
            Field::FileName(n) => count(self.name(n, true)),
            Field::FolderName(n) => count(self.name(n, false)),
            Field::Tag(t) => {
                let s = neutralize(t, MAX_NAME_CHARS);
                let p = numbered("tag", self.st.tags.number(&s));
                self.st.sweep.add(&s, Kind::Tag, &p);
                (p, 1)
            }
            Field::Device(d) => {
                let s = neutralize(d, MAX_NAME_CHARS);
                (self.device_placeholder(&s), 1)
            }
            Field::Serial(d) => {
                let s = neutralize(d, MAX_NAME_CHARS);
                self.st.sweep.add(&s, Kind::Serial, "<device-serial>");
                ("<device-serial>".into(), 1)
            }
            Field::User(u) => {
                let s = neutralize(u, MAX_NAME_CHARS);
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

const QUOTES: &[(char, char)] = &[
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
    ('“', '”'),
    ('‘', '’'),
    ('«', '»'),
];

fn closing_quote(c: char) -> Option<char> {
    QUOTES.iter().find(|(o, _)| *o == c).map(|&(_, cl)| cl)
}

/// Byte ranges of the paths in `s`.
pub(crate) fn find_paths(s: &str) -> Vec<(usize, usize)> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let n = cs.len();
    let ch = |i: usize| cs.get(i).map(|&(_, c)| c);
    let byte = |i: usize| if i < n { cs[i].0 } else { s.len() };
    let starts_at = |i: usize| -> bool {
        let prev = if i == 0 { None } else { ch(i - 1) };
        let soft = prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == '-' || p == '.'));
        let c = ch(i).unwrap_or(' ');
        let next = ch(i + 1);
        if c.is_ascii_alphabetic() && next == Some(':') && matches!(ch(i + 2), Some('/' | '\\')) {
            return soft;
        }
        if c == '\\' && next == Some('\\') {
            return soft && ch(i + 2).is_some_and(|c| !c.is_whitespace());
        }
        if c == '/' {
            let hard = prev.is_none_or(|p| p.is_whitespace() || "\"'`([{=:,;«“‘".contains(p));
            return hard && next.is_some_and(|c| !c.is_whitespace());
        }
        if c == '~' && matches!(next, Some('/' | '\\')) {
            return soft;
        }
        if c == 'q' && s[byte(i)..].starts_with("qfo-phone:/") {
            return soft;
        }
        false
    };
    let stop = |c: char| c.is_whitespace() || "\"`|‹›<>*".contains(c);
    let mut found = Vec::new();
    let mut i = 0;
    while i < n {
        if !starts_at(i) {
            i += 1;
            continue;
        }
        let quote = if i == 0 {
            None
        } else {
            ch(i - 1).and_then(closing_quote)
        };
        let mut j = i;
        if let Some(q) = quote {
            while j < n && ch(j) != Some(q) && ch(j) != Some('\n') {
                j += 1;
            }
        } else {
            loop {
                while j < n && !stop(ch(j).unwrap_or(' ')) {
                    j += 1;
                }
                // A space inside the path? Look at the next words.
                if ch(j) != Some(' ') {
                    break;
                }
                let word_end = |from: usize| {
                    let mut e = from;
                    while e < n && !stop(ch(e).unwrap_or(' ')) {
                        e += 1;
                    }
                    e
                };
                let w0 = j + 1;
                if w0 >= n || starts_at(w0) {
                    break;
                }
                let e0 = word_end(w0);
                let word: String = cs[w0..e0].iter().map(|&(_, c)| c).collect();
                if word.is_empty() {
                    break;
                }
                if word.contains(['/', '\\']) {
                    j = e0;
                    continue;
                }
                let so_far: String = cs[i..j].iter().map(|&(_, c)| c).collect();
                let last_part = so_far.rsplit(['/', '\\']).next().unwrap_or("");
                if has_known_ext(last_part) {
                    break;
                }
                // Up to four more words, the last ending in a known extension.
                let mut w = w0;
                let mut extend_to = None;
                for _ in 0..4 {
                    if w >= n {
                        break;
                    }
                    let e = word_end(w);
                    let word: String = cs[w..e].iter().map(|&(_, c)| c).collect();
                    if word.is_empty() || starts_at(w) {
                        break;
                    }
                    if has_known_ext(&word) {
                        extend_to = Some(e);
                        break;
                    }
                    if word.contains([':', '=']) {
                        break;
                    }
                    if ch(e) != Some(' ') {
                        break;
                    }
                    w = e + 1;
                }
                match extend_to {
                    Some(e) => j = e,
                    None => break,
                }
            }
            // Trailing punctuation is not part of the path.
            while j > i {
                let c = ch(j - 1).unwrap_or(' ');
                let opened = |o: char| cs[i..j].iter().any(|&(_, x)| x == o);
                let strip = matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '\'')
                    || (c == ')' && !opened('('))
                    || (c == ']' && !opened('['))
                    || (c == '}' && !opened('{'));
                if !strip {
                    break;
                }
                j -= 1;
            }
        }
        if j > i + 1 || (j == i + 1 && ch(i) != Some('/')) {
            found.push((byte(i), byte(j)));
        }
        i = j.max(i + 1);
    }
    found
}

/// Byte ranges of quoted file names (the text between the quotes).
fn find_quoted_names(s: &str) -> Vec<(usize, usize)> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let n = cs.len();
    let byte = |i: usize| if i < n { cs[i].0 } else { s.len() };
    let mut found = Vec::new();
    let mut i = 0;
    while i < n {
        let (_, c) = cs[i];
        let opens =
            closing_quote(c).is_some() && (i == 0 || !cs[i - 1].1.is_alphanumeric()) && i + 1 < n;
        if !opens {
            i += 1;
            continue;
        }
        let close = closing_quote(c).unwrap_or(c);
        let mut j = i + 1;
        let mut end = None;
        while j < n && j - i <= 256 {
            if cs[j].1 == close && (j + 1 == n || !cs[j + 1].1.is_alphanumeric()) {
                end = Some(j);
                break;
            }
            if cs[j].1 == '\n' {
                break;
            }
            j += 1;
        }
        match end {
            Some(j) if j > i + 1 => {
                let inner = &s[byte(i + 1)..byte(j)];
                if !inner.contains(['/', '\\']) && split_ext(inner).1.is_some() {
                    found.push((byte(i + 1), byte(j)));
                }
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(s: &str) -> Vec<&str> {
        find_paths(s).into_iter().map(|(a, b)| &s[a..b]).collect()
    }

    #[test]
    fn finds_paths_in_text() {
        assert_eq!(paths("open /home/bob/a.mp3 now"), ["/home/bob/a.mp3"]);
        assert_eq!(
            paths("open C:\\Users\\Bob\\My Song.mp3: denied"),
            ["C:\\Users\\Bob\\My Song.mp3"]
        );
        assert_eq!(
            paths("in \"C:\\Program Files\\x y\\z\" ok"),
            ["C:\\Program Files\\x y\\z"]
        );
        assert_eq!(
            paths("C:\\Program Files\\QFO\\qfo.exe"),
            ["C:\\Program Files\\QFO\\qfo.exe"]
        );
        assert_eq!(paths("speed 12 MB/s and 1/2"), Vec::<&str>::new());
        assert_eq!(paths("copy /a/b /c/d."), ["/a/b", "/c/d"]);
        assert_eq!(
            paths("share \\\\server\\music\\x"),
            ["\\\\server\\music\\x"]
        );
        assert_eq!(paths("(/Users/bob/Music)"), ["/Users/bob/Music"]);
        assert_eq!(paths("a / b"), Vec::<&str>::new());
        assert_eq!(
            paths("at qfo-phone:/0123/s1/Music/x.mp3"),
            ["qfo-phone:/0123/s1/Music/x.mp3"]
        );
    }

    #[test]
    fn finds_quoted_names() {
        let s = "can't open 'Don't Stop.mp3' or \"a.flac\" or 'File transfer'";
        let got: Vec<&str> = find_quoted_names(s)
            .into_iter()
            .map(|(a, b)| &s[a..b])
            .collect();
        assert_eq!(got, ["Don't Stop.mp3", "a.flac"]);
    }

    #[test]
    fn bytes_are_formatted_like_the_interface() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(212_000_000), "212 MB");
        assert_eq!(format_bytes(31_200_000_000), "31.2 GB");
        assert_eq!(format_bytes(32_000_000_000), "32 GB");
    }
}
