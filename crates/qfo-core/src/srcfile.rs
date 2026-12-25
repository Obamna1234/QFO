//! Opening source files safely.
//!
//! A source path is checked when it is scanned and used again much later
//! (when planning and copying). In between, someone with write access to the
//! source folder could swap the file for a link to a private file (such as
//! an SSH key) or for a named pipe that blocks `open()` forever. So every
//! source file is opened through [`open_source`], which:
//!
//! - never follows a link in the last path component
//!   (Unix `O_NOFOLLOW`; Windows `FILE_FLAG_OPEN_REPARSE_POINT`, then refuses
//!   symbolic links and junctions);
//! - never blocks on a FIFO or device (Unix `O_NONBLOCK`, cleared again once
//!   the handle is known to be a regular file);
//! - checks the *open handle* (`fstat` / `GetFileInformationByHandle`), not
//!   the path, so nothing can change between the check and the read;
//! - requires a regular file;
//! - when the scan recorded the file's [`SourceId`] (device and inode, or
//!   volume serial and file index on Windows), requires the same file. This
//!   also catches a swapped parent folder: the file reached is a different one.
//!
//! The identity is the file itself, not its contents: a file edited in place
//! (say, its tags changed) keeps its identity and is copied as it is now.
//! Size and modification time are checked while copying instead (QFO-E102).

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// Which file a path pointed to when it was scanned: device and inode on
/// Unix, volume serial number and file index on Windows.
///
/// On Unix the device number of a removable drive can change when it is
/// plugged in again (finding N5), so the file's size and modification time
/// at the scan are kept too ([`SourceStamp`]): a file whose device number
/// changed is still accepted as the same file if its inode, size and
/// modification time are all unchanged. Equality and hashing look at
/// `dev` and `ino` only.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceId {
    pub dev: u64,
    pub ino: u64,
    /// Size and modification time when the identity was taken (Unix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<SourceStamp>,
}

impl SourceId {
    /// An identity without a stamp.
    pub fn new(dev: u64, ino: u64) -> SourceId {
        SourceId {
            dev,
            ino,
            stamp: None,
        }
    }

    /// Whether `now` (the identity of the file opened now) is the file this
    /// identity was taken from: same device and inode, or, on Unix, the
    /// same inode, size and modification time on a device whose number
    /// changed (a drive plugged in again). Windows volume serial numbers do
    /// not change, so there both must match.
    pub fn same_file(&self, now: &SourceId) -> bool {
        if self == now {
            return true;
        }
        cfg!(unix) && self.ino == now.ino && self.stamp.is_some() && self.stamp == now.stamp
    }
}

impl PartialEq for SourceId {
    fn eq(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
}

impl Eq for SourceId {}

impl std::hash::Hash for SourceId {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.dev.hash(h);
        self.ino.hash(h);
    }
}

/// A file's size and modification time (nanoseconds since 1970).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceStamp {
    pub size: u64,
    pub mtime_ns: i64,
}

/// Why a source file was refused.
#[derive(Debug)]
pub enum SourceError {
    /// The file could not be opened or examined.
    Io(io::Error),
    /// The path is a link (or a Windows junction / reparse-point link).
    Link,
    /// The path is not a regular file (a folder, FIFO, device or socket).
    NotRegular,
    /// The path now leads to a different file than the one scanned.
    Replaced,
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::Io(e) => write!(f, "{e}"),
            SourceError::Link => f.write_str("the source is now a link"),
            SourceError::NotRegular => f.write_str("the source is not a regular file"),
            SourceError::Replaced => {
                f.write_str("the source was replaced by a different file after it was added")
            }
        }
    }
}

impl SourceError {
    /// The error as a typed message (system text only for I/O errors).
    pub fn message(&self) -> crate::error::Msg {
        use crate::error::Msg;
        match self {
            SourceError::Io(e) => Msg::new().io(e),
            SourceError::Link => "the source is now a link".into(),
            SourceError::NotRegular => "the source is not a regular file".into(),
            SourceError::Replaced => {
                "the source was replaced by a different file after it was added".into()
            }
        }
    }

    /// What the user can do about it, for errors where the error code's
    /// general fix ("reconnect the drive ...") does not fit.
    pub fn fix(&self) -> Option<&'static str> {
        match self {
            SourceError::Io(_) => None,
            SourceError::Link => Some(
                "QFO never follows links in the music folders. Add the file itself again \
                 (not a link to it), or remove it from the list.",
            ),
            SourceError::NotRegular => {
                Some("Only ordinary audio files can be copied. Remove this item from the list.")
            }
            SourceError::Replaced => Some(
                "The file was swapped for another one after it was added. If you did that, \
                 add it again; otherwise check who can change your music folders.",
            ),
        }
    }
}

impl From<io::Error> for SourceError {
    fn from(e: io::Error) -> Self {
        SourceError::Io(e)
    }
}

/// Opens `path` for reading as described in the module documentation and
/// returns the open file with its identity. If `expected` is given, the file
/// must be that one.
pub fn open_source(
    path: &Path,
    expected: Option<&SourceId>,
) -> Result<(File, SourceId), SourceError> {
    let (file, id) = platform::open(path)?;
    if let Some(want) = expected {
        if !want.same_file(&id) {
            return Err(SourceError::Replaced);
        }
    }
    Ok((file, id))
}

// ------------------------------------------------------- source readers

/// An open source file, as the transfer engine reads it: from a drive on
/// this computer ([`LocalSource`]) or from a phone (`qfo-devices`).
pub trait SourceRead: Read + Send {
    /// The file's size when it was opened.
    fn size(&self) -> u64;
    /// Starts reading from the beginning again.
    fn rewind(&mut self) -> io::Result<()>;
    /// Whether the file's size or modification time differ from when it
    /// was opened (checked on the open handle where the platform allows).
    fn changed(&self) -> io::Result<bool>;
}

/// Where source files are read from. Implemented for this computer's
/// drives by [`LocalSource`]; the app routes phone paths to a phone.
pub trait SourceFs: Send + Sync {
    /// Opens `path` for reading, refusing links, non-regular files and,
    /// if `expected` is given, any other file than that one.
    fn open(
        &self,
        path: &Path,
        expected: Option<&SourceId>,
    ) -> Result<Box<dyn SourceRead>, SourceError>;

    /// Whether `a` and `b` are the same place (for "copied onto itself").
    fn same_place(&self, a: &Path, b: &Path) -> bool {
        crate::phonepath::same_location(a, b)
    }
}

/// Source files on this computer's drives, opened with [`open_source`].
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalSource;

struct LocalFile {
    file: File,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl Read for LocalFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl SourceRead for LocalFile {
    fn size(&self) -> u64 {
        self.len
    }

    fn rewind(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(0)).map(|_| ())
    }

    fn changed(&self) -> io::Result<bool> {
        let m = self.file.metadata()?;
        Ok(m.len() != self.len || m.modified().ok() != self.modified)
    }
}

impl SourceFs for LocalSource {
    fn open(
        &self,
        path: &Path,
        expected: Option<&SourceId>,
    ) -> Result<Box<dyn SourceRead>, SourceError> {
        let (file, _) = open_source(path, expected)?;
        let meta = file.metadata()?;
        Ok(Box::new(LocalFile {
            len: meta.len(),
            modified: meta.modified().ok(),
            file,
        }))
    }
}

/// The identity of an open file (volume serial and file index) and whether
/// it is a reparse point.
#[cfg(windows)]
pub(crate) fn handle_id(file: &File) -> io::Result<(SourceId, bool)> {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    platform::info(file).map(|i| {
        (
            platform::id_of(&i),
            i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        )
    })
}

#[cfg(unix)]
mod platform {
    use super::{SourceError, SourceId, SourceStamp};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    pub fn open(path: &Path) -> Result<(File, SourceId), SourceError> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
        {
            Ok(f) => f,
            // O_NOFOLLOW on a link: ELOOP (Linux, macOS), EMLINK (FreeBSD),
            // EFTYPE (some BSDs).
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(SourceError::Link),
            Err(e) => {
                if std::fs::symlink_metadata(path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    return Err(SourceError::Link);
                }
                return Err(SourceError::Io(e));
            }
        };
        // fstat: the handle, not the path.
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(SourceError::NotRegular);
        }
        // A regular file: blocking reads again.
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open descriptor owned by `file` for the
        // duration of these calls; F_GETFL/F_SETFL take and return ints.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
                return Err(SourceError::Io(io::Error::last_os_error()));
            }
        }
        #[allow(clippy::unnecessary_cast)]
        let id = SourceId {
            dev: meta.dev() as u64,
            ino: meta.ino() as u64,
            stamp: meta
                .mtime()
                .checked_mul(1_000_000_000)
                .and_then(|s| s.checked_add(meta.mtime_nsec()))
                .map(|mtime_ns| SourceStamp {
                    size: meta.len(),
                    mtime_ns,
                }),
        };
        Ok((file, id))
    }
}

#[cfg(windows)]
mod platform {
    use super::{SourceError, SourceId};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_TYPE_DISK,
    };

    pub(super) fn info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is valid; the handle
        // is open for the duration of the call; the call fills `info`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub(super) fn id_of(i: &BY_HANDLE_FILE_INFORMATION) -> SourceId {
        SourceId::new(
            u64::from(i.dwVolumeSerialNumber),
            (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
        )
    }

    pub fn open(path: &Path) -> Result<(File, SourceId), SourceError> {
        // Open the reparse point itself, never what it points to.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        // SAFETY: the handle is open for the duration of the call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { GetFileType(file.as_raw_handle() as _) } != FILE_TYPE_DISK {
            return Err(SourceError::NotRegular);
        }
        let first = info(&file)?;
        if first.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err(SourceError::NotRegular);
        }
        if first.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Ok((file, id_of(&first)));
        }
        // A reparse point. Links (symbolic links, junctions) are refused.
        if file.metadata()?.file_type().is_symlink() {
            return Err(SourceError::Link);
        }
        // Other reparse points (OneDrive placeholders, deduplicated files)
        // need their file system filter to read the data, so open the file
        // normally and require that it is still the very same file.
        drop(file);
        let file = OpenOptions::new().read(true).open(path)?;
        let second = info(&file)?;
        if id_of(&second) != id_of(&first) {
            return Err(SourceError::Replaced);
        }
        if second.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err(SourceError::NotRegular);
        }
        Ok((file, id_of(&second)))
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{SourceError, SourceId};
    use std::fs::File;
    use std::path::Path;

    pub fn open(path: &Path) -> Result<(File, SourceId), SourceError> {
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(SourceError::Link);
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(SourceError::NotRegular);
        }
        Ok((file, SourceId::new(0, 0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_regular_files_and_checks_identity() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.mp3");
        let b = t.path().join("b.mp3");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let (_, ida) = open_source(&a, None).unwrap();
        let (_, idb) = open_source(&b, None).unwrap();
        assert_ne!(ida, idb);
        assert!(open_source(&a, Some(&ida)).is_ok());
        assert!(matches!(
            open_source(&a, Some(&idb)),
            Err(SourceError::Replaced)
        ));
        // Replacing the file (rename over it) changes its identity.
        std::fs::rename(&b, &a).unwrap();
        assert!(matches!(
            open_source(&a, Some(&ida)),
            Err(SourceError::Replaced)
        ));
        // Editing in place keeps it.
        std::fs::write(&a, b"edited").unwrap();
        assert!(open_source(&a, Some(&idb)).is_ok());
        // Identities without a stamp (older queue files) still load.
        let old: SourceId = serde_json::from_str(r#"{"dev":1,"ino":2}"#).unwrap();
        assert_eq!(old, SourceId::new(1, 2));
        assert!(old.stamp.is_none());
        assert!(matches!(
            open_source(t.path(), None),
            Err(SourceError::NotRegular | SourceError::Io(_))
        ));
    }
}

/// N5: a drive plugged in again may get a new device number. The same
/// inode with the same size and modification time is accepted as the same
/// file on Unix; on Windows (stable volume serial numbers) it is not.
#[cfg(test)]
mod replug_tests {
    use super::*;

    #[test]
    fn a_changed_device_number_alone_is_accepted_on_unix() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.mp3");
        std::fs::write(&a, b"a").unwrap();
        let (_, now) = open_source(&a, None).unwrap();
        let replugged = SourceId {
            dev: now.dev.wrapping_add(1),
            ..now
        };
        assert_eq!(open_source(&a, Some(&replugged)).is_ok(), cfg!(unix));
        assert_eq!(replugged.same_file(&now), cfg!(unix));
        // A different inode, size or time on another device is refused.
        if let Some(st) = now.stamp {
            for other in [
                SourceId {
                    ino: now.ino.wrapping_add(1),
                    ..replugged
                },
                SourceId {
                    stamp: Some(SourceStamp {
                        size: st.size + 1,
                        ..st
                    }),
                    ..replugged
                },
                SourceId {
                    stamp: Some(SourceStamp {
                        mtime_ns: st.mtime_ns + 1,
                        ..st
                    }),
                    ..replugged
                },
                SourceId {
                    stamp: None,
                    ..replugged
                },
            ] {
                assert!(!other.same_file(&now), "{other:?}");
                assert!(matches!(
                    open_source(&a, Some(&other)),
                    Err(SourceError::Replaced)
                ));
            }
        }
        // The same device: edits in place are fine whatever the stamp.
        std::fs::write(&a, b"edited").unwrap();
        assert!(open_source(&a, Some(&now)).is_ok());
    }
}
