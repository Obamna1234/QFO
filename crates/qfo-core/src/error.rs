//! Typed errors with short codes (`QFO-E1xx`) and a suggested fix.

use serde::Serialize;
use std::fmt;
use std::io;

/// A short, stable error code shown to the user and in the log.
/// Serialised as its display form, such as `"QFO-E101"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// A source file is missing (deleted, moved, or its drive was removed).
    E101,
    /// A source file changed while it was being copied.
    E102,
    /// The destination drive was disconnected.
    E103,
    /// The destination is full (or does not have enough free space).
    E104,
    /// A file is too large for the destination's file system.
    E105,
    /// A name is not allowed on the destination.
    E106,
    /// Permission denied.
    E107,
    /// A copied file did not match the original when read back.
    E108,
    /// The transfer would overwrite one of its own source files.
    E109,
    /// Another transfer is already running.
    E110,
    /// The transfer was cancelled.
    E111,
    /// A temporary file QFO did not create is in the way.
    E112,
    /// The resume journal is damaged or from another transfer.
    E113,
    /// The queue file is damaged, too large or from a newer version.
    E114,
    /// The plan has problems that must be fixed first.
    E115,
    /// The destination is not a folder or cannot be read.
    E116,
    /// Files from an earlier transfer are in the destination folder.
    E117,
    /// The path is on a network drive or share.
    E118,
    /// The destination folder was deleted or moved during the transfer.
    E119,
    /// Another program on this computer is using the phone.
    E120,
    /// The phone shows no storage: it is locked or not in "File transfer" mode.
    E121,
    /// The phone does not keep the file dates QFO sets.
    E122,
    /// This kind of device cannot be used (for example an iPhone).
    E123,
    /// Another input/output error.
    E199,
}

impl ErrorCode {
    /// Every code, in order.
    pub const ALL: [ErrorCode; 24] = [
        ErrorCode::E101,
        ErrorCode::E102,
        ErrorCode::E103,
        ErrorCode::E104,
        ErrorCode::E105,
        ErrorCode::E106,
        ErrorCode::E107,
        ErrorCode::E108,
        ErrorCode::E109,
        ErrorCode::E110,
        ErrorCode::E111,
        ErrorCode::E112,
        ErrorCode::E113,
        ErrorCode::E114,
        ErrorCode::E115,
        ErrorCode::E116,
        ErrorCode::E117,
        ErrorCode::E118,
        ErrorCode::E119,
        ErrorCode::E120,
        ErrorCode::E121,
        ErrorCode::E122,
        ErrorCode::E123,
        ErrorCode::E199,
    ];

    /// The code with this display form (`"QFO-E104"`).
    pub fn parse(s: &str) -> Option<ErrorCode> {
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// `"QFO-E101"` etc.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::E101 => "QFO-E101",
            ErrorCode::E102 => "QFO-E102",
            ErrorCode::E103 => "QFO-E103",
            ErrorCode::E104 => "QFO-E104",
            ErrorCode::E105 => "QFO-E105",
            ErrorCode::E106 => "QFO-E106",
            ErrorCode::E107 => "QFO-E107",
            ErrorCode::E108 => "QFO-E108",
            ErrorCode::E109 => "QFO-E109",
            ErrorCode::E110 => "QFO-E110",
            ErrorCode::E111 => "QFO-E111",
            ErrorCode::E112 => "QFO-E112",
            ErrorCode::E113 => "QFO-E113",
            ErrorCode::E114 => "QFO-E114",
            ErrorCode::E115 => "QFO-E115",
            ErrorCode::E116 => "QFO-E116",
            ErrorCode::E117 => "QFO-E117",
            ErrorCode::E118 => "QFO-E118",
            ErrorCode::E119 => "QFO-E119",
            ErrorCode::E120 => "QFO-E120",
            ErrorCode::E121 => "QFO-E121",
            ErrorCode::E122 => "QFO-E122",
            ErrorCode::E123 => "QFO-E123",
            ErrorCode::E199 => "QFO-E199",
        }
    }

    /// A one-line suggestion the user can act on.
    pub fn suggested_fix(self) -> &'static str {
        match self {
            ErrorCode::E101 => "Reconnect the drive the music came from, or remove the missing file from the list, then resume.",
            ErrorCode::E102 => "Close any program that is editing the file, then resume the transfer.",
            ErrorCode::E103 => "Reconnect the destination drive, then resume. Files already copied are kept.",
            ErrorCode::E104 => "Free up space on the destination or remove some files from the list, then resume.",
            ErrorCode::E105 => "This drive is FAT32, which cannot hold files of 4 GB or more. Reformat it as exFAT or leave this file out.",
            ErrorCode::E106 => "Rename the file, or choose the numbered-prefix method so QFO picks a safe name.",
            ErrorCode::E107 => "Check the destination is not read-only or write-protected, and that you can write to the folder.",
            ErrorCode::E108 => "The drive may be failing or was removed too early. Try again, or try another drive or USB port.",
            ErrorCode::E109 => "Choose a destination folder that is not the folder the music comes from.",
            ErrorCode::E110 => "Wait for the current transfer to finish, or cancel it first.",
            ErrorCode::E111 => "Start the transfer again to resume where it stopped.",
            ErrorCode::E112 => "Delete the leftover '.qfo-part' file in the destination folder, then resume.",
            ErrorCode::E113 => "Start the transfer from the beginning; files already copied are detected.",
            ErrorCode::E114 => "Rebuild the list by adding the music again.",
            ErrorCode::E115 => "Fix the problems listed in the check before transferring.",
            ErrorCode::E116 => "Choose a folder on a connected drive as the destination.",
            ErrorCode::E117 => "Choose to replace the earlier QFO files (they are removed only after the new ones are verified), or pick an empty folder.",
            ErrorCode::E118 => "QFO works only with drives on this computer. Copy the music onto this computer first, or choose a drive that is plugged into it.",
            ErrorCode::E119 => "The drive is still connected, but the folder QFO was copying into is gone. Choose a folder again and start the transfer.",
            ErrorCode::E120 => "Another program is using the phone. Close the file manager window showing it (or Android File Transfer, Smart Switch, or a photo importer), or unmount it, then try again.",
            ErrorCode::E121 => "Unlock the phone, pull down its notifications, tap the USB notification and choose \"File transfer\", then try again.",
            ErrorCode::E122 => "Choose the numbered-prefix method (or Both): file names keep the order on every player. QFO also writes the files one at a time, a few seconds apart.",
            ErrorCode::E123 => "QFO cannot send music to this device over USB. iPhones only take music through Apple's own Music app or Finder.",
            ErrorCode::E199 => "Try again. If it keeps happening, copy the log and ask for help.",
        }
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A size as people read it: "218 MB", "31.2 GB", "512 B" (decimal units,
/// three significant digits at most, as the interface shows sizes).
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

/// One piece of a [`Msg`], typed so the activity log knows what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detail {
    /// QFO's own words.
    Lit(&'static str),
    /// A number.
    Count(u64),
    /// A size in bytes, shown as "218 MB" (finding C1-L9).
    Bytes(u64),
    /// A file name.
    File(String),
    /// A folder name.
    Folder(String),
    /// A path whose last part is a file.
    FilePath(String),
    /// A path to a folder.
    FolderPath(String),
    /// Text from the system or a device (an OS error message), which QFO
    /// does not control: the activity log scrubs it conservatively.
    System(String),
}

/// A message for the user: QFO's own words with names, paths and system
/// text as typed pieces. The interface shows it as plain text (names and
/// all); the activity log keeps the pieces, so names never reach it as
/// free text. Serialised as the plain text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Msg {
    parts: Vec<Detail>,
}

impl Msg {
    pub fn new() -> Self {
        Msg::default()
    }

    /// Text from the system or a device (see [`Detail::System`]).
    pub fn system(s: impl fmt::Display) -> Self {
        Msg::new().sys(s)
    }

    pub fn parts(&self) -> &[Detail] {
        &self.parts
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    fn push(mut self, d: Detail) -> Self {
        self.parts.push(d);
        self
    }

    /// QFO's own words.
    pub fn t(self, s: &'static str) -> Self {
        self.push(Detail::Lit(s))
    }
    pub fn n(self, n: impl TryInto<u64>) -> Self {
        self.push(Detail::Count(n.try_into().unwrap_or(u64::MAX)))
    }
    /// A size in bytes, shown readably ("218 MB").
    pub fn bytes(self, n: u64) -> Self {
        self.push(Detail::Bytes(n))
    }
    pub fn file(self, s: impl Into<String>) -> Self {
        self.push(Detail::File(s.into()))
    }
    pub fn folder(self, s: impl Into<String>) -> Self {
        self.push(Detail::Folder(s.into()))
    }
    pub fn file_path(self, p: impl AsRef<std::path::Path>) -> Self {
        self.push(Detail::FilePath(p.as_ref().to_string_lossy().into_owned()))
    }
    pub fn folder_path(self, p: impl AsRef<std::path::Path>) -> Self {
        self.push(Detail::FolderPath(
            p.as_ref().to_string_lossy().into_owned(),
        ))
    }
    /// Text from the system or a device, such as an I/O error.
    pub fn sys(self, s: impl fmt::Display) -> Self {
        self.push(Detail::System(s.to_string()))
    }
    /// An I/O error: its typed message if QFO made it ([`io_error`]),
    /// otherwise its text, as system text.
    pub fn io(self, e: &io::Error) -> Self {
        match e.get_ref().and_then(|i| i.downcast_ref::<MsgError>()) {
            Some(m) => self.then(m.0.clone()),
            None => self.sys(e),
        }
    }

    /// Whether the message, as shown, contains `pat`.
    pub fn contains(&self, pat: &str) -> bool {
        self.to_string().contains(pat)
    }

    /// This message, then `other`.
    pub fn then(mut self, other: Msg) -> Self {
        self.parts.extend(other.parts);
        self
    }
}

impl From<&'static str> for Msg {
    fn from(s: &'static str) -> Self {
        Msg::new().t(s)
    }
}

impl fmt::Display for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for p in &self.parts {
            match p {
                Detail::Lit(s) => f.write_str(s)?,
                Detail::Count(n) => write!(f, "{n}")?,
                Detail::Bytes(n) => f.write_str(&format_bytes(*n))?,
                Detail::File(s)
                | Detail::Folder(s)
                | Detail::FilePath(s)
                | Detail::FolderPath(s)
                | Detail::System(s) => f.write_str(s)?,
            }
        }
        Ok(())
    }
}

impl PartialEq<str> for Msg {
    fn eq(&self, other: &str) -> bool {
        self.to_string().as_str() == other
    }
}

impl PartialEq<&str> for Msg {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl Serialize for Msg {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// The inner error of an I/O error QFO makes itself, so its message stays
/// typed (see [`Msg::io`]).
#[derive(Debug)]
pub struct MsgError(pub Msg);

impl fmt::Display for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for MsgError {}

/// An I/O error with a typed message, for errors that name a file.
pub fn io_error(kind: io::ErrorKind, m: Msg) -> io::Error {
    io::Error::new(kind, MsgError(m))
}

/// An error from QFO's core, with its code, a message and a suggested fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QfoError {
    pub code: ErrorCode,
    pub message: Msg,
    pub fix: &'static str,
    /// The queue position (0-based) of the file involved, if any.
    pub file_index: Option<usize>,
}

impl QfoError {
    pub fn new(code: ErrorCode, message: impl Into<Msg>) -> Self {
        QfoError {
            code,
            message: message.into(),
            fix: code.suggested_fix(),
            file_index: None,
        }
    }

    pub fn at(mut self, index: usize) -> Self {
        self.file_index = Some(index);
        self
    }
}

impl fmt::Display for QfoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.code, self.message, self.fix)
    }
}

impl std::error::Error for QfoError {}

/// What an I/O error on the destination means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoClass {
    Full,
    Disconnected,
    TooLarge,
    BadName,
    Permission,
    NotFound,
    Other,
}

/// Classifies an I/O error from any supported platform.
pub fn classify_io(e: &io::Error) -> IoClass {
    use io::ErrorKind as K;
    match e.kind() {
        K::StorageFull | K::QuotaExceeded => return IoClass::Full,
        K::FileTooLarge => return IoClass::TooLarge,
        K::InvalidFilename => return IoClass::BadName,
        K::PermissionDenied | K::ReadOnlyFilesystem => return IoClass::Permission,
        K::NotFound => return IoClass::NotFound,
        K::NotConnected => return IoClass::Disconnected,
        _ => {}
    }
    if let Some(code) = e.raw_os_error() {
        #[cfg(unix)]
        {
            // ENOSPC 28, EDQUOT (122 Linux, 69 macOS), EFBIG 27, EIO 5,
            // ENXIO 6, ENODEV 19, ENAMETOOLONG (36 Linux, 63 macOS), EILSEQ.
            #[cfg(target_os = "linux")]
            const EDQUOT: i32 = 122;
            #[cfg(not(target_os = "linux"))]
            const EDQUOT: i32 = 69;
            #[cfg(target_os = "linux")]
            const ENAMETOOLONG: i32 = 36;
            #[cfg(not(target_os = "linux"))]
            const ENAMETOOLONG: i32 = 63;
            #[cfg(target_os = "linux")]
            const EILSEQ: i32 = 84;
            #[cfg(not(target_os = "linux"))]
            const EILSEQ: i32 = 92;
            return match code {
                28 => IoClass::Full,
                c if c == EDQUOT => IoClass::Full,
                27 => IoClass::TooLarge,
                5 | 6 | 19 => IoClass::Disconnected,
                c if c == ENAMETOOLONG || c == EILSEQ => IoClass::BadName,
                1 | 13 | 30 => IoClass::Permission,
                2 => IoClass::NotFound,
                _ => IoClass::Other,
            };
        }
        #[cfg(windows)]
        {
            // ERROR_HANDLE_DISK_FULL 39, ERROR_DISK_FULL 112,
            // ERROR_NOT_READY 21, ERROR_DEV_NOT_EXIST 55, ERROR_DEVICE_NOT_CONNECTED 1167,
            // ERROR_NO_MEDIA_IN_DRIVE 1112, ERROR_FILE_TOO_LARGE 223,
            // ERROR_INVALID_NAME 123, ERROR_FILENAME_EXCED_RANGE 206,
            // ERROR_ACCESS_DENIED 5, ERROR_WRITE_PROTECT 19,
            // ERROR_FILE_NOT_FOUND 2, ERROR_PATH_NOT_FOUND 3.
            return match code {
                39 | 112 => IoClass::Full,
                21 | 55 | 1167 | 1112 => IoClass::Disconnected,
                223 => IoClass::TooLarge,
                123 | 206 => IoClass::BadName,
                5 | 19 => IoClass::Permission,
                2 | 3 => IoClass::NotFound,
                _ => IoClass::Other,
            };
        }
        #[allow(unreachable_code)]
        {
            let _ = code;
        }
    }
    IoClass::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_have_fixes() {
        let all = [
            ErrorCode::E101,
            ErrorCode::E102,
            ErrorCode::E103,
            ErrorCode::E104,
            ErrorCode::E105,
            ErrorCode::E106,
            ErrorCode::E107,
            ErrorCode::E108,
            ErrorCode::E109,
            ErrorCode::E110,
            ErrorCode::E111,
            ErrorCode::E112,
            ErrorCode::E113,
            ErrorCode::E114,
            ErrorCode::E115,
            ErrorCode::E116,
            ErrorCode::E117,
            ErrorCode::E118,
            ErrorCode::E119,
            ErrorCode::E120,
            ErrorCode::E121,
            ErrorCode::E122,
            ErrorCode::E123,
            ErrorCode::E199,
        ];
        let mut seen = std::collections::HashSet::new();
        for c in all {
            assert!(seen.insert(c.as_str()));
            assert!(c.as_str().starts_with("QFO-E1"));
            assert!(!c.suggested_fix().is_empty());
        }
        // ALL lists every code once, and parse reads them back.
        assert_eq!(ErrorCode::ALL, all);
        for c in all {
            assert_eq!(ErrorCode::parse(c.as_str()), Some(c));
        }
        assert_eq!(ErrorCode::parse("QFO-E999"), None);
    }

    #[test]
    fn messages_keep_names_typed() {
        let m = Msg::new()
            .t("'")
            .file("Rock 'n' Roll.mp3")
            .t("' is larger than ")
            .n(4)
            .t(" GB");
        assert_eq!(m.to_string(), "'Rock 'n' Roll.mp3' is larger than 4 GB");
        assert_eq!(m, "'Rock 'n' Roll.mp3' is larger than 4 GB");
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            "\"'Rock 'n' Roll.mp3' is larger than 4 GB\""
        );
        // An I/O error QFO made keeps its typed message; another one is
        // the system's text.
        let e = io_error(
            io::ErrorKind::AlreadyExists,
            Msg::new().t("a file '").file("x.mp3").t("' is in the way"),
        );
        let m = Msg::new().t("renaming: ").io(&e);
        assert_eq!(m.to_string(), "renaming: a file 'x.mp3' is in the way");
        assert!(matches!(&m.parts()[2], Detail::File(f) if f == "x.mp3"));
        let m = Msg::new().io(&io::Error::other("boom"));
        assert_eq!(m.parts(), [Detail::System("boom".into())]);
    }

    #[test]
    fn io_errors_are_classified() {
        use io::ErrorKind as K;
        assert_eq!(classify_io(&io::Error::from(K::StorageFull)), IoClass::Full);
        assert_eq!(
            classify_io(&io::Error::from(K::FileTooLarge)),
            IoClass::TooLarge
        );
        assert_eq!(
            classify_io(&io::Error::from(K::PermissionDenied)),
            IoClass::Permission
        );
        assert_eq!(
            classify_io(&io::Error::from(K::NotFound)),
            IoClass::NotFound
        );
        assert_eq!(classify_io(&io::Error::other("x")), IoClass::Other);
        #[cfg(unix)]
        {
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(28)),
                IoClass::Full
            );
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(5)),
                IoClass::Disconnected
            );
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(19)),
                IoClass::Disconnected
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(112)),
                IoClass::Full
            );
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(21)),
                IoClass::Disconnected
            );
            assert_eq!(
                classify_io(&io::Error::from_raw_os_error(1167)),
                IoClass::Disconnected
            );
        }
    }
}
