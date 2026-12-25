//! Log entries. Text written by QFO's own code is a `&'static str`, so it
//! can never carry anything from the user's files; everything else is a
//! typed [`Field`], so the scrubber knows what each value is instead of
//! guessing.

use serde::{Deserialize, Serialize};

/// How serious a log entry is. `Debug` entries are only recorded while
/// "Debug logging" is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Debug,
    Info,
    Warning,
    Error,
}

impl Severity {
    /// The short tag shown in the log view and in copied text.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Debug => "DEBUG",
            Severity::Info => "INFO",
            Severity::Warning => "WARN",
            Severity::Error => "ERROR",
        }
    }

    /// Index into per-severity arrays (`[debug, info, warning, error]`).
    pub fn index(self) -> usize {
        self as usize
    }

    pub const ALL: [Severity; 4] = [
        Severity::Debug,
        Severity::Info,
        Severity::Warning,
        Severity::Error,
    ];
}

/// The longest free text kept in one field (bytes).
pub const MAX_TEXT_BYTES: usize = 2048;
/// The longest name, tag or device name kept in one field (bytes).
pub const MAX_NAME_BYTES: usize = 1024;
/// The longest path kept in one field (bytes).
pub const MAX_PATH_BYTES: usize = 4096;
/// The most parts one entry keeps.
pub const MAX_PARTS: usize = 32;

/// A value in a log entry, typed so the scrubber knows what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    /// A count: shown as is.
    Count(u64),
    /// A size in bytes: shown as "212 MB".
    Bytes(u64),
    /// Free text from elsewhere (an error message from the system, a
    /// reason): neutralised, then every path, link, address, serial-like
    /// token and known name in it is hidden.
    Text(String),
    /// A path whose last part is a file.
    FilePath(String),
    /// A path to a folder.
    FolderPath(String),
    /// A file name.
    FileName(String),
    /// A folder name.
    FolderName(String),
    /// Music metadata (title, artist, album, any tag text).
    Tag(String),
    /// A device's display name: a volume label or a phone's name.
    Device(String),
    /// A device serial number or device key.
    Serial(String),
    /// A user name.
    User(String),
    /// A place in QFO's source code (a crash's location): shown as the
    /// source file's name and the line, never the folders it was built in.
    Source(String, u32),
}

/// One piece of an entry's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Text from QFO's own code.
    Lit(&'static str),
    Field(Field),
}

/// A suggested fix: QFO's own text, or text that came with an error
/// (scrubbed like [`Field::Text`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    Static(&'static str),
    Text(String),
}

/// One log entry, built with the methods below:
///
/// ```
/// use qfo_log::{Entry, Severity};
/// let e = Entry::new(Severity::Info)
///     .t("Added ")
///     .n(48)
///     .t(" files from ")
///     .folder_path("/home/bob/Music/Mix");
/// assert_eq!(e.parts.len(), 4);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub severity: Severity,
    /// A short code such as `QFO-E104`. Anything that is not of the form
    /// `QFO-` + letter + three digits is dropped.
    pub code: Option<&'static str>,
    pub parts: Vec<Part>,
    pub fix: Option<Fix>,
    /// Milliseconds since 1970 (UTC); set when recorded if not given.
    pub time_ms: Option<i64>,
}

/// Whether `code` is a well-formed QFO code (`QFO-E104`, `QFO-W211`).
pub fn valid_code(code: &str) -> bool {
    let b = code.as_bytes();
    b.len() == 8
        && code.starts_with("QFO-")
        && b[4].is_ascii_uppercase()
        && b[5..].iter().all(u8::is_ascii_digit)
}

/// Cuts `s` to at most `max` bytes, at a character boundary.
pub(crate) fn cap(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    s
}

impl Entry {
    pub fn new(severity: Severity) -> Self {
        Entry {
            severity,
            code: None,
            parts: Vec::new(),
            fix: None,
            time_ms: None,
        }
    }

    pub fn debug() -> Self {
        Self::new(Severity::Debug)
    }
    pub fn info() -> Self {
        Self::new(Severity::Info)
    }
    pub fn warning() -> Self {
        Self::new(Severity::Warning)
    }
    pub fn error() -> Self {
        Self::new(Severity::Error)
    }

    /// Sets the code (ignored unless [`valid_code`]).
    pub fn code(mut self, code: &'static str) -> Self {
        self.code = valid_code(code).then_some(code);
        self
    }

    /// Sets the code from a string such as a `CmdError`'s: only QFO's own
    /// codes are kept (they are matched against `known`).
    pub fn code_from(mut self, code: &str, known: &[&'static str]) -> Self {
        self.code = known.iter().copied().find(|k| *k == code);
        self
    }

    pub fn at(mut self, time_ms: i64) -> Self {
        self.time_ms = Some(time_ms);
        self
    }

    fn push(mut self, p: Part) -> Self {
        if self.parts.len() < MAX_PARTS {
            self.parts.push(p);
        }
        self
    }

    fn field(self, f: Field) -> Self {
        self.push(Part::Field(f))
    }

    /// QFO's own text.
    pub fn t(self, s: &'static str) -> Self {
        self.push(Part::Lit(s))
    }
    pub fn n(self, n: impl TryInto<u64>) -> Self {
        let n = n.try_into().unwrap_or(u64::MAX);
        self.field(Field::Count(n))
    }
    pub fn bytes(self, n: u64) -> Self {
        self.field(Field::Bytes(n))
    }
    pub fn text(self, s: impl Into<String>) -> Self {
        self.field(Field::Text(cap(s.into(), MAX_TEXT_BYTES)))
    }
    pub fn file_path(self, s: impl AsRef<std::path::Path>) -> Self {
        let s = s.as_ref().to_string_lossy().into_owned();
        self.field(Field::FilePath(cap(s, MAX_PATH_BYTES)))
    }
    pub fn folder_path(self, s: impl AsRef<std::path::Path>) -> Self {
        let s = s.as_ref().to_string_lossy().into_owned();
        self.field(Field::FolderPath(cap(s, MAX_PATH_BYTES)))
    }
    pub fn file(self, s: impl Into<String>) -> Self {
        self.field(Field::FileName(cap(s.into(), MAX_NAME_BYTES)))
    }
    pub fn folder(self, s: impl Into<String>) -> Self {
        self.field(Field::FolderName(cap(s.into(), MAX_NAME_BYTES)))
    }
    pub fn tag(self, s: impl Into<String>) -> Self {
        self.field(Field::Tag(cap(s.into(), MAX_NAME_BYTES)))
    }
    pub fn device(self, s: impl Into<String>) -> Self {
        self.field(Field::Device(cap(s.into(), MAX_NAME_BYTES)))
    }
    pub fn serial(self, s: impl Into<String>) -> Self {
        self.field(Field::Serial(cap(s.into(), MAX_NAME_BYTES)))
    }
    pub fn user(self, s: impl Into<String>) -> Self {
        self.field(Field::User(cap(s.into(), MAX_NAME_BYTES)))
    }
    /// A place in the source code (`file!()`, `line!()`).
    pub fn source(self, file: &str, line: u32) -> Self {
        let name = file.rsplit(['/', '\\']).next().unwrap_or("");
        self.field(Field::Source(cap(name.to_string(), MAX_NAME_BYTES), line))
    }

    /// A typed message from QFO's core or app: its words stay, its names,
    /// paths and system text become fields of their kind.
    pub fn msg(mut self, m: &qfo_core::Msg) -> Self {
        use qfo_core::Detail as D;
        for p in m.parts() {
            self = match p {
                D::Lit(s) => self.t(s),
                D::Count(n) => self.n(*n),
                D::Bytes(n) => self.bytes(*n),
                D::File(s) => self.file(s.clone()),
                D::Folder(s) => self.folder(s.clone()),
                D::FilePath(s) => self.file_path(s),
                D::FolderPath(s) => self.folder_path(s),
                D::System(s) => self.text(s.clone()),
            };
        }
        self
    }

    /// QFO's own suggested fix.
    pub fn fix(mut self, s: &'static str) -> Self {
        self.fix = Some(Fix::Static(s));
        self
    }

    /// A suggested fix that came with an error (scrubbed).
    pub fn fix_text(mut self, s: impl Into<String>) -> Self {
        let s = s.into();
        self.fix = (!s.is_empty()).then(|| Fix::Text(cap(s, MAX_TEXT_BYTES)));
        self
    }

    /// Roughly how much memory the entry holds (for the size limit).
    pub(crate) fn weight(&self) -> usize {
        let parts: usize = self
            .parts
            .iter()
            .map(|p| {
                32 + match p {
                    Part::Lit(_) => 0,
                    Part::Field(f) => match f {
                        Field::Count(_) | Field::Bytes(_) => 0,
                        Field::Source(s, _) => s.len(),
                        Field::Text(s)
                        | Field::FilePath(s)
                        | Field::FolderPath(s)
                        | Field::FileName(s)
                        | Field::FolderName(s)
                        | Field::Tag(s)
                        | Field::Device(s)
                        | Field::Serial(s)
                        | Field::User(s) => s.len(),
                    },
                }
            })
            .sum();
        let fix = match &self.fix {
            Some(Fix::Text(s)) => s.len(),
            _ => 0,
        };
        96 + parts + fix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severities_are_ordered() {
        assert!(Severity::Debug < Severity::Info);
        assert!(Severity::Info < Severity::Warning);
        assert!(Severity::Warning < Severity::Error);
        assert_eq!(Severity::Error.as_str(), "ERROR");
        assert_eq!(Severity::Warning.index(), 2);
    }

    #[test]
    fn only_qfo_codes_are_kept() {
        assert_eq!(Entry::error().code("QFO-E104").code, Some("QFO-E104"));
        assert_eq!(Entry::error().code("QFO-W211").code, Some("QFO-W211"));
        for bad in [
            "QFO-E10",
            "QFO-e104",
            "QFO-E1044",
            "XFO-E104",
            "QFO-E10\n",
            "",
        ] {
            assert!(!valid_code(bad), "{bad:?}");
        }
        let e = Entry::error().code_from("QFO-E104", &["QFO-E101", "QFO-E104"]);
        assert_eq!(e.code, Some("QFO-E104"));
        let e = Entry::error().code_from("QFO-E104\n12:00:00 INFO forged", &["QFO-E104"]);
        assert_eq!(e.code, None);
    }

    #[test]
    fn fields_are_capped() {
        let e = Entry::info()
            .text("x".repeat(10_000))
            .file("é".repeat(5_000));
        match &e.parts[0] {
            Part::Field(Field::Text(s)) => assert!(s.len() <= MAX_TEXT_BYTES + 3),
            _ => unreachable!(),
        }
        match &e.parts[1] {
            Part::Field(Field::FileName(s)) => assert!(s.len() <= MAX_NAME_BYTES + 3),
            _ => unreachable!(),
        }
        let mut e = Entry::info();
        for _ in 0..100 {
            e = e.t("a");
        }
        assert_eq!(e.parts.len(), MAX_PARTS);
    }
}
