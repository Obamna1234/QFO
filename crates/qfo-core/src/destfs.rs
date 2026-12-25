//! Every write to a destination goes through the small [`DestFs`] trait, so
//! tests can simulate a full disk, a pulled-out drive, slow writes and
//! corrupted read-back ([`FaultyFs`]). The real implementation is [`StdFs`].
//!
//! # Reading back from the device, not from memory
//!
//! Verification is only worth something if the bytes compared come from the
//! drive, not from the operating system's cache of what QFO just wrote
//! (finding R-H2). [`DestFs::open_verify`] does what each platform allows
//! and reports what it achieved as a [`ReadBack`]:
//!
//! - **Linux** (and Android): the file has been flushed (`fsync`) before;
//!   `posix_fadvise(POSIX_FADV_DONTNEED)` then drops its clean pages from
//!   the page cache. QFO then *checks* with `mmap` + `mincore` that no page
//!   of the file is still cached. Only if none is does it report
//!   [`ReadBack::Device`]; otherwise (tmpfs, pages pinned by another
//!   program) [`ReadBack::MaybeCached`].
//! - **macOS**: files are written with `F_NOCACHE` (so their pages are not
//!   kept) and flushed with `F_FULLFSYNC` (Rust's `sync_all`); before the
//!   read-back the file's cached pages are invalidated with
//!   `msync(MS_INVALIDATE)` and the read handle gets `F_NOCACHE`. The same
//!   `mincore` check decides between `Device` and `MaybeCached`.
//! - **Windows**: the read-back handle is opened with
//!   `FILE_FLAG_NO_BUFFERING`, which bypasses the system cache for every
//!   read (the file was flushed with `FlushFileBuffers` first); reads use a
//!   buffer, offset and length aligned to the volume's sector size (from
//!   `GetDiskFreeSpaceW`, at least 4096 bytes). If the volume refuses
//!   unbuffered reads, QFO falls back to normal reads: `MaybeCached`.
//! - **Other Unix**: no cache control; the `mincore` check still runs.
//!
//! What no platform can promise: the drive's own internal cache. `sync_all`
//! asks the drive to flush it (`FlushFileBuffers`, `F_FULLFSYNC`, `fsync`),
//! but a drive that ignores flushes, or a USB bridge that lies, can still
//! return bytes from its RAM. File systems in user space (FUSE: exfat-fuse,
//! ntfs-3g) may keep their own cache below the kernel's.

use crate::srcfile::{open_source, SourceError, SourceId};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// An open file being written on the destination.
pub trait DestFile: Write + Send {
    /// Flushes the file's data and metadata to the device.
    fn sync_all(&mut self) -> io::Result<()>;
}

/// Timestamps to set on a copied file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    pub modified: SystemTime,
    pub accessed: SystemTime,
    /// Creation time, set where the platform allows it (Windows, macOS).
    pub created: Option<SystemTime>,
}

/// A file found when listing a destination folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Where read-back bytes came from (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadBack {
    /// From the device: the OS cache was bypassed (Windows) or was checked
    /// to hold none of the file (Linux, macOS).
    Device,
    /// Possibly from the OS cache: it could not be bypassed or emptied.
    MaybeCached,
}

/// A file opened for verification.
pub struct VerifyRead {
    pub reader: Box<dyn Read + Send>,
    pub read_back: ReadBack,
}

/// What a destination can do. Drives on this computer can do everything;
/// phones (MTP) cannot rename a file being written into place, and some do
/// not keep the dates QFO sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestCaps {
    /// A folder on this computer: the plan checks for network paths,
    /// resolves links and detects the file system.
    pub local: bool,
    /// Files can be written under a temporary name and renamed into place.
    /// Without it, files are written under their final name (after every
    /// check), and a partial file is deleted if writing fails; an existing
    /// file is then never replaced (Replace keeps both).
    pub rename: bool,
    /// New files are written under their final name even though files
    /// can be renamed (phones: a rename costs a request); only a file that
    /// replaces another is written under a temporary name first.
    pub write_in_place: bool,
    /// Modification times can be set (and are kept).
    pub set_times: bool,
    /// The device records when each file arrived (a phone's media index,
    /// "date added", counts in seconds): files are written at least a
    /// second apart so that order is kept too.
    pub arrival_order: bool,
    /// The largest file the connection can send, if limited.
    pub max_file_size: Option<u64>,
}

impl DestCaps {
    /// A drive or folder on this computer.
    pub const LOCAL: DestCaps = DestCaps {
        local: true,
        rename: true,
        write_in_place: false,
        set_times: true,
        arrival_order: false,
        max_file_size: None,
    };
}

/// The destination operations QFO needs.
pub trait DestFs: Send + Sync {
    /// What this destination can do.
    fn caps(&self) -> DestCaps {
        DestCaps::LOCAL
    }
    /// What kind of storage `dir` is on, for destinations that are not on
    /// this computer (`None`: detect it from the file system).
    fn fs_info(&self, _dir: &Path) -> Option<crate::fsinfo::FsInfo> {
        None
    }
    /// Creates a new file; fails if it already exists.
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn DestFile>>;
    /// Creates a new file that will hold exactly `size` bytes, dated
    /// `modified` where the device takes a date when a file is created
    /// (phones need the size first). Fails if the file already exists.
    fn create_sized(
        &self,
        path: &Path,
        _size: u64,
        _modified: Option<SystemTime>,
    ) -> io::Result<Box<dyn DestFile>> {
        self.create_new(path)
    }
    /// Opens a file for reading back.
    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>>;
    /// Opens a flushed file for verification, bypassing or emptying the OS
    /// cache where the platform allows (see the module documentation).
    fn open_verify(&self, path: &Path) -> io::Result<VerifyRead> {
        Ok(VerifyRead {
            reader: self.open_read(path)?,
            read_back: ReadBack::MaybeCached,
        })
    }
    /// Renames `from` to `to`, replacing `to` if it exists.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// Whether something exists at `path` (links are not followed).
    fn exists(&self, path: &Path) -> io::Result<bool>;
    /// Whether `path` is a folder.
    fn is_dir(&self, path: &Path) -> bool;
    /// Flushes a folder's entries (after a rename), where supported.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
    fn set_times(&self, path: &Path, times: &Times) -> io::Result<()>;
    /// The regular files directly inside `dir`.
    fn list(&self, dir: &Path) -> io::Result<Vec<ListedFile>>;
    /// Free bytes on the file system holding `dir`.
    fn free_bytes(&self, dir: &Path) -> io::Result<u64>;
    /// The identity and length of the regular file at `path` (links are
    /// not followed), used to recognise QFO's own partial files.
    fn file_info(&self, path: &Path) -> io::Result<(SourceId, u64)> {
        let (f, id) = open_regular(path)?;
        Ok((id, f.metadata()?.len()))
    }
    /// Which mounted volume holds the folder `dir` (Unix: its device
    /// number), if known. Tells a removed destination folder from an
    /// unplugged drive (finding Q11).
    fn volume_id(&self, _dir: &Path) -> Option<u64> {
        None
    }
    /// Takes the "one transfer at a time into this folder" lock (finding
    /// C2-L5), without waiting: `Ok(None)` if another transfer holds it.
    /// The journal lock only covers transfers that share a journal folder;
    /// this one covers the destination folder itself. The default, for
    /// devices that are not file systems on this computer (phones over
    /// MTP), is a lock within this process keyed by the destination path
    /// (which names the device); together with the journal lock that is
    /// enough, since only one program at a time can hold an MTP session.
    fn lock_folder(&self, dir: &Path) -> io::Result<Option<FolderLock>> {
        Ok(FolderLock::in_process(dir))
    }
}

/// The name of the lock file [`StdFs`] keeps in a destination folder while a
/// transfer runs into it. Hidden (a dot name; the hidden attribute on
/// Windows), never audio, so it is never planned, listed in a playlist or
/// counted as one of the folder's tracks, and removed when the transfer ends.
pub const FOLDER_LOCK_NAME: &str = ".qfo-lock";

/// A held destination-folder lock ([`DestFs::lock_folder`]); released when
/// dropped.
#[derive(Debug)]
pub struct FolderLock {
    kind: FolderLockKind,
}

#[derive(Debug)]
enum FolderLockKind {
    InProcess(PathBuf),
    /// The open lock file. Unix: locked with `flock`, and removed (still
    /// locked) when released. Windows: opened exclusively with
    /// delete-on-close, so the system removes it when it is closed, also
    /// when QFO dies.
    File {
        #[cfg_attr(windows, allow(dead_code))]
        path: PathBuf,
        _file: File,
    },
}

fn in_process_locks() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    LOCKS.get_or_init(Default::default)
}

impl FolderLock {
    /// The lock within this process for `dir` (`None`: already held).
    pub fn in_process(dir: &Path) -> Option<FolderLock> {
        let mut held = in_process_locks().lock().unwrap_or_else(|p| p.into_inner());
        held.insert(dir.to_path_buf()).then(|| FolderLock {
            kind: FolderLockKind::InProcess(dir.to_path_buf()),
        })
    }

    /// The lock file in `dir`, locked by the operating system: whether a
    /// lock is held is decided by the lock itself, never by the file
    /// existing (a file left by a crash does not block anyone).
    pub fn file_in(dir: &Path) -> io::Result<Option<FolderLock>> {
        let path = dir.join(FOLDER_LOCK_NAME);
        let Some(file) = lock_file(&path)? else {
            return Ok(None);
        };
        Ok(Some(FolderLock {
            kind: FolderLockKind::File { path, _file: file },
        }))
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        match &self.kind {
            FolderLockKind::InProcess(dir) => {
                in_process_locks()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(dir);
            }
            // Removed while still locked; whoever opened the old file in
            // the meantime sees it is no longer the one at the path.
            #[cfg(not(windows))]
            FolderLockKind::File { path, .. } => {
                let _ = fs::remove_file(path);
            }
            // Delete-on-close removes it as the handle closes.
            #[cfg(windows)]
            FolderLockKind::File { .. } => {}
        }
    }
}

#[cfg(not(windows))]
fn lock_file(path: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::MetadataExt;
    // A holder that just released removed the file: try again with the
    // new one (a few times; more means someone is busy with it).
    for _ in 0..8 {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
        let held = file.metadata()?;
        match fs::symlink_metadata(path) {
            Ok(now) if now.dev() == held.dev() && now.ino() == held.ino() => {
                return Ok(Some(file));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn lock_file(path: &Path) -> io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    // No sharing: while it is open, no one else can open it.
    match OpenOptions::new()
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(0)
        .create(true)
        .truncate(false)
        .attributes(FILE_ATTRIBUTE_HIDDEN)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
    {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Opens an existing destination file for reading the way source files are
/// opened ([`open_source`]): never following a link, never blocking on a
/// FIFO or device, and only if it is a regular file (finding N3: a FIFO or a
/// link to `/dev/zero` planted in the destination must not hang
/// verification).
pub(crate) fn open_regular(path: &Path) -> io::Result<(File, SourceId)> {
    open_source(path, None).map_err(|e| match e {
        SourceError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidInput, other.to_string()),
    })
}

/// The real file system.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdFs;

struct StdFile(File);

impl Write for StdFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl DestFile for StdFile {
    fn sync_all(&mut self) -> io::Result<()> {
        self.0.sync_all()
    }
}

impl DestFs for StdFs {
    fn lock_folder(&self, dir: &Path) -> io::Result<Option<FolderLock>> {
        FolderLock::file_in(dir)
    }
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn DestFile>> {
        let f = OpenOptions::new().write(true).create_new(true).open(path)?;
        #[cfg(target_os = "macos")]
        uncached::no_cache(&f);
        Ok(Box::new(StdFile(f)))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(open_regular(path)?.0))
    }

    fn open_verify(&self, path: &Path) -> io::Result<VerifyRead> {
        uncached::open(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
    }

    fn volume_id(&self, dir: &Path) -> Option<u64> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(dir).ok().map(|m| m.dev())
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            None
        }
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            match File::open(dir).and_then(|d| d.sync_all()) {
                Ok(()) => Ok(()),
                // Some file systems (FAT on some kernels) refuse to sync folders.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                    ) =>
                {
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(unix))]
        {
            // Windows cannot open a folder as a file without extra flags, and
            // NTFS/exFAT/FAT commit the rename with the file's own flush.
            let _ = dir;
            Ok(())
        }
    }

    fn set_times(&self, path: &Path, times: &Times) -> io::Result<()> {
        let f = OpenOptions::new().write(true).open(path)?;
        #[allow(unused_mut)]
        let mut ft = FileTimes::new()
            .set_modified(times.modified)
            .set_accessed(times.accessed);
        if let Some(_created) = times.created {
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileTimesExt;
                ft = ft.set_created(_created);
            }
            #[cfg(target_os = "macos")]
            {
                use std::os::macos::fs::FileTimesExt;
                ft = ft.set_created(_created);
            }
        }
        f.set_times(ft)?;
        f.sync_all()
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<ListedFile>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if !ft.is_file() {
                continue;
            }
            let meta = entry.metadata()?;
            out.push(ListedFile {
                name: entry.file_name().to_string_lossy().into_owned(),
                size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
        Ok(out)
    }

    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        crate::fsinfo::free_bytes(dir)
    }
}

// ------------------------------------------------------- uncached reading

#[cfg(unix)]
mod uncached {
    use super::{ReadBack, VerifyRead};
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    /// macOS: stop the kernel from keeping this file's pages in its cache.
    #[cfg(target_os = "macos")]
    pub fn no_cache(f: &File) {
        // SAFETY: valid descriptor; F_NOCACHE takes an int argument.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }

    /// A read-only shared mapping of a whole file, unmapped on drop.
    struct Mapping {
        addr: *mut libc::c_void,
        len: usize,
    }

    impl Mapping {
        fn new(f: &File, len: usize) -> io::Result<Mapping> {
            // SAFETY: mapping a valid descriptor read-only; the result is
            // checked and only used for msync/mincore (never dereferenced).
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let addr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    f.as_raw_fd(),
                    0,
                )
            };
            if addr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Mapping { addr, len })
        }

        /// How many of the file's pages are in the page cache.
        fn resident_pages(&self) -> io::Result<usize> {
            // SAFETY: sysconf has no memory effects.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page = usize::try_from(page).unwrap_or(4096).max(1);
            let mut vec = vec![0u8; self.len.div_ceil(page)];
            // SAFETY: `addr..addr+len` is our mapping; `vec` has one byte
            // per page of it, as mincore requires.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let rc = unsafe { libc::mincore(self.addr as _, self.len, vec.as_mut_ptr() as _) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(vec.iter().filter(|&&b| b & 1 != 0).count())
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: unmapping exactly the mapping made in `new`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::munmap(self.addr, self.len);
            }
        }
    }

    /// Drops the (clean) cached pages of a flushed file.
    fn drop_cache(f: &File, _map: &Mapping) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: valid descriptor; offset 0 and length 0 mean the
            // whole file.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            }
        }
        #[cfg(target_os = "macos")]
        {
            no_cache(f);
            // SAFETY: `_map` is a live mapping of the whole file.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::msync(_map.addr, _map.len, libc::MS_INVALIDATE);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        let _ = f;
    }

    pub fn open(path: &Path) -> io::Result<VerifyRead> {
        let (f, _) = super::open_regular(path)?;
        let len = f.metadata()?.len();
        let read_back = if len == 0 {
            ReadBack::Device
        } else {
            match usize::try_from(len).map(|len| Mapping::new(&f, len)) {
                Ok(Ok(map)) => {
                    drop_cache(&f, &map);
                    match map.resident_pages() {
                        Ok(0) => ReadBack::Device,
                        _ => ReadBack::MaybeCached,
                    }
                }
                _ => ReadBack::MaybeCached,
            }
        };
        Ok(VerifyRead {
            reader: Box::new(f),
            read_back,
        })
    }

    /// R-H2: after writing and flushing, the file's pages are in the page
    /// cache; `open` empties it, proves that with mincore, and the bytes
    /// read are right.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::destfs::{DestFs, StdFs};
        use std::io::Read;

        #[test]
        fn read_back_comes_from_the_device() {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("x.bin");
            let data: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i * 7) as u8).collect();
            let mut f = StdFs.create_new(&p).unwrap();
            f.write_all(&data).unwrap();
            f.sync_all().unwrap();
            drop(f);
            let fs_name = crate::fsinfo::detect(t.path()).unwrap().name;
            if fs_name == "0x1021994" || fs_name == "0x1021997" {
                // tmpfs / 9p keep no separate device copy: nothing to prove.
                return;
            }
            let file = File::open(&p).unwrap();
            let map = Mapping::new(&file, data.len()).unwrap();
            assert!(
                map.resident_pages().unwrap() > 0,
                "written pages are cached"
            );
            drop(map);
            let mut v = StdFs.open_verify(&p).unwrap();
            assert_eq!(v.read_back, ReadBack::Device);
            let mut back = Vec::new();
            v.reader.read_to_end(&mut back).unwrap();
            assert_eq!(back, data);
            // Empty files are trivially read from the device.
            std::fs::write(t.path().join("e"), b"").unwrap();
            assert_eq!(
                StdFs.open_verify(&t.path().join("e")).unwrap().read_back,
                ReadBack::Device
            );
        }
    }
}

/// Sector-aligned reading for Windows unbuffered I/O. Platform-neutral so
/// its rules are tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod aligned {
    use std::io::{self, Read};

    /// Bytes read per request (a multiple of every sector size used).
    const CHUNK: usize = 1024 * 1024;

    /// Alignment that satisfies both the logical sector size and 4 KiB
    /// physical sectors behind 512-byte emulation.
    pub fn alignment(bps: usize) -> Option<usize> {
        if bps == 0 || !bps.is_power_of_two() || bps > CHUNK {
            return None;
        }
        Some(bps.max(4096))
    }

    /// Unbuffered, sector-aligned sequential reader.
    pub struct Unbuffered<R> {
        file: R,
        buf: Vec<u8>,
        /// Start of the aligned region inside `buf`.
        start: usize,
        /// Valid bytes after `start`, and how many have been handed out.
        filled: usize,
        taken: usize,
        eof: bool,
        align: usize,
    }

    impl<R: Read> Unbuffered<R> {
        pub fn new(file: R, align: usize) -> Unbuffered<R> {
            let buf = vec![0u8; CHUNK + align];
            let addr = buf.as_ptr() as usize;
            let start = (align - addr % align) % align;
            Unbuffered {
                file,
                buf,
                start,
                filled: 0,
                taken: 0,
                eof: false,
                align,
            }
        }
    }

    impl<R: Read> Read for Unbuffered<R> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.taken == self.filled {
                if self.eof || out.is_empty() {
                    return Ok(0);
                }
                // Aligned buffer address, length CHUNK (a multiple of the
                // alignment) and file offset (every earlier read returned a
                // multiple of the alignment, or ended the file).
                let region = &mut self.buf[self.start..self.start + CHUNK];
                let n = loop {
                    match self.file.read(region) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        r => break r?,
                    }
                };
                if n == 0 || !n.is_multiple_of(self.align) {
                    // A short, unaligned read only happens at the end of
                    // the file; reading on would use an unaligned offset.
                    self.eof = true;
                }
                self.filled = n;
                self.taken = 0;
                if n == 0 {
                    return Ok(0);
                }
            }
            let avail = &self.buf[self.start + self.taken..self.start + self.filled];
            let k = avail.len().min(out.len());
            out[..k].copy_from_slice(&avail[..k]);
            self.taken += k;
            Ok(k)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn alignment_rules() {
            assert_eq!(alignment(512), Some(4096));
            assert_eq!(alignment(4096), Some(4096));
            assert_eq!(alignment(8192), Some(8192));
            assert_eq!(alignment(0), None);
            assert_eq!(alignment(520), None);
        }

        /// A file that, like Windows with FILE_FLAG_NO_BUFFERING, refuses
        /// reads whose buffer address, length or file offset is not
        /// sector-aligned, and returns a short read at the end.
        struct Strict {
            data: Vec<u8>,
            pos: usize,
            align: usize,
        }

        impl Read for Strict {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let bad = !(buf.as_ptr() as usize).is_multiple_of(self.align)
                    || !buf.len().is_multiple_of(self.align)
                    || !self.pos.is_multiple_of(self.align);
                if bad {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
                let n = buf.len().min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        #[test]
        fn reads_whole_files_with_aligned_requests() {
            for len in [
                0,
                1,
                4095,
                4096,
                4097,
                CHUNK - 1,
                CHUNK,
                CHUNK + 1,
                3 * CHUNK + 777,
            ] {
                let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
                let mut r = Unbuffered::new(
                    Strict {
                        data: data.clone(),
                        pos: 0,
                        align: 4096,
                    },
                    4096,
                );
                let mut out = Vec::new();
                // Odd-sized reads from the caller must not matter.
                let mut small = [0u8; 1000];
                loop {
                    let n = r.read(&mut small).unwrap();
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&small[..n]);
                }
                assert_eq!(out, data, "length {len}");
            }
        }
    }
}

#[cfg(windows)]
mod uncached {
    use super::aligned::{alignment, Unbuffered};
    use super::{ReadBack, VerifyRead};
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceW, GetVolumePathNameW, FILE_FLAG_NO_BUFFERING,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    };

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// The volume's sector size: unbuffered reads must use buffers, offsets
    /// and lengths that are multiples of it.
    fn sector_size(path: &Path) -> io::Result<usize> {
        let w = wide(path);
        let mut root = [0u16; 1024];
        // SAFETY: `w` is NUL-terminated; `root` holds `root.len()` u16s.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { GetVolumePathNameW(w.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let (mut spc, mut bps, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
        let (s, b, f, t) = (&mut spc, &mut bps, &mut free, &mut total);
        // SAFETY: `root` is NUL-terminated by the call above; the out
        // pointers are valid u32s.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe { GetDiskFreeSpaceW(root.as_ptr(), s, b, f, t) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(bps as usize)
    }

    pub fn open(path: &Path) -> io::Result<VerifyRead> {
        // First the safe open (no links, regular files only), then an
        // unbuffered handle that must reach the very same file.
        let (f, id) = super::open_regular(path)?;
        if let Some(align) = sector_size(path).ok().and_then(alignment) {
            if let Ok(u) = OpenOptions::new()
                .read(true)
                .custom_flags(
                    FILE_FLAG_NO_BUFFERING
                        | FILE_FLAG_SEQUENTIAL_SCAN
                        | FILE_FLAG_OPEN_REPARSE_POINT,
                )
                .open(path)
            {
                // A reparse point (say a cloud placeholder) is read through
                // the safe handle instead, which its filter serves.
                if crate::srcfile::handle_id(&u).ok() == Some((id, false)) {
                    return Ok(VerifyRead {
                        reader: Box::new(Unbuffered::new(u, align)),
                        read_back: ReadBack::Device,
                    });
                }
            }
        }
        Ok(VerifyRead {
            reader: Box::new(f),
            read_back: ReadBack::MaybeCached,
        })
    }
}

#[cfg(not(any(unix, windows)))]
mod uncached {
    use super::{ReadBack, VerifyRead};
    use std::io;
    use std::path::Path;

    pub fn open(path: &Path) -> io::Result<VerifyRead> {
        Ok(VerifyRead {
            reader: Box::new(super::open_regular(path)?.0),
            read_back: ReadBack::MaybeCached,
        })
    }
}

// ------------------------------------------------------------ fault injection

/// Faults for [`FaultyFs`] to simulate.
#[derive(Debug, Clone, Default)]
pub struct Faults {
    /// The disk is full once this many bytes have been written (in total).
    pub full_after_bytes: Option<u64>,
    /// The drive disappears when the Nth file (0-based count of files
    /// created) is about to be created.
    pub disconnect_at_file: Option<usize>,
    /// The drive disappears once this many bytes have been written in total.
    pub disconnect_after_bytes: Option<u64>,
    /// Every write sleeps this long first.
    pub write_delay: Option<Duration>,
    /// Files whose name contains this text read back with a flipped byte.
    pub corrupt_reads_of: Option<String>,
    /// Report this much free space instead of the real value.
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Default)]
struct FaultState {
    bytes_written: u64,
    files_created: usize,
    disconnected: bool,
}

/// A [`DestFs`] that injects [`Faults`] on top of the real file system.
#[derive(Debug, Clone)]
pub struct FaultyFs {
    faults: Faults,
    state: Arc<Mutex<FaultState>>,
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "simulated: device disconnected")
}

fn full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        "simulated: no space left on device",
    )
}

impl FaultyFs {
    pub fn new(faults: Faults) -> Self {
        FaultyFs {
            faults,
            state: Arc::new(Mutex::new(FaultState::default())),
        }
    }

    /// Whether the simulated drive has been disconnected.
    pub fn is_disconnected(&self) -> bool {
        self.state.lock().map(|s| s.disconnected).unwrap_or(true)
    }

    /// Total bytes written so far.
    pub fn bytes_written(&self) -> u64 {
        self.state.lock().map(|s| s.bytes_written).unwrap_or(0)
    }

    fn corrupts(&self, path: &Path) -> bool {
        match &self.faults.corrupt_reads_of {
            Some(pat) => path
                .file_name()
                .map(|n| n.to_string_lossy().contains(pat.as_str()))
                .unwrap_or(false),
            None => false,
        }
    }

    fn check(&self) -> io::Result<()> {
        if self.is_disconnected() {
            Err(gone())
        } else {
            Ok(())
        }
    }
}

struct FaultyFile {
    inner: Box<dyn DestFile>,
    faults: Faults,
    state: Arc<Mutex<FaultState>>,
}

impl Write for FaultyFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(d) = self.faults.write_delay {
            std::thread::sleep(d);
        }
        let mut st = self.state.lock().map_err(|_| gone())?;
        if st.disconnected {
            return Err(gone());
        }
        let mut allowed = buf.len() as u64;
        if let Some(limit) = self.faults.disconnect_after_bytes {
            let left = limit.saturating_sub(st.bytes_written);
            if left == 0 {
                st.disconnected = true;
                return Err(gone());
            }
            allowed = allowed.min(left);
        }
        if let Some(limit) = self.faults.full_after_bytes {
            let left = limit.saturating_sub(st.bytes_written);
            if left == 0 {
                return Err(full());
            }
            allowed = allowed.min(left);
        }
        let n = self.inner.write(&buf[..allowed as usize])?;
        st.bytes_written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.state.lock().map(|s| s.disconnected).unwrap_or(true) {
            return Err(gone());
        }
        self.inner.flush()
    }
}

impl DestFile for FaultyFile {
    fn sync_all(&mut self) -> io::Result<()> {
        if self.state.lock().map(|s| s.disconnected).unwrap_or(true) {
            return Err(gone());
        }
        self.inner.sync_all()
    }
}

struct CorruptReader<R> {
    inner: R,
    flipped: bool,
}

impl<R: Read> Read for CorruptReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if !self.flipped && n > 0 {
            buf[n / 2] ^= 0x5A;
            self.flipped = true;
        }
        Ok(n)
    }
}

impl DestFs for FaultyFs {
    /// The real lock file, as [`StdFs`] (the folder is a real one).
    fn lock_folder(&self, dir: &Path) -> io::Result<Option<FolderLock>> {
        FolderLock::file_in(dir)
    }
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn DestFile>> {
        {
            let mut st = self.state.lock().map_err(|_| gone())?;
            if st.disconnected {
                return Err(gone());
            }
            if self.faults.disconnect_at_file == Some(st.files_created) {
                st.disconnected = true;
                return Err(gone());
            }
            st.files_created += 1;
        }
        let inner = StdFs.create_new(path)?;
        Ok(Box::new(FaultyFile {
            inner,
            faults: self.faults.clone(),
            state: Arc::clone(&self.state),
        }))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        self.check()?;
        let r = StdFs.open_read(path)?;
        if self.corrupts(path) {
            Ok(Box::new(CorruptReader {
                inner: r,
                flipped: false,
            }))
        } else {
            Ok(r)
        }
    }

    fn open_verify(&self, path: &Path) -> io::Result<VerifyRead> {
        self.check()?;
        let v = StdFs.open_verify(path)?;
        if self.corrupts(path) {
            Ok(VerifyRead {
                reader: Box::new(CorruptReader {
                    inner: v.reader,
                    flipped: false,
                }),
                read_back: v.read_back,
            })
        } else {
            Ok(v)
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check()?;
        StdFs.rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check()?;
        StdFs.remove_file(path)
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        self.check()?;
        StdFs.exists(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        !self.is_disconnected() && StdFs.is_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        self.check()?;
        StdFs.sync_dir(dir)
    }

    fn set_times(&self, path: &Path, times: &Times) -> io::Result<()> {
        self.check()?;
        StdFs.set_times(path, times)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<ListedFile>> {
        self.check()?;
        StdFs.list(dir)
    }

    fn file_info(&self, path: &Path) -> io::Result<(SourceId, u64)> {
        self.check()?;
        StdFs.file_info(path)
    }

    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        self.check()?;
        match self.faults.free_bytes {
            Some(n) => Ok(n),
            None => StdFs.free_bytes(dir),
        }
    }
}

#[cfg(test)]
mod folder_lock_tests {
    use super::*;

    /// C2-L5: the folder lock is exclusive, released on drop (its file
    /// removed), and a file left behind without a holder blocks no one.
    #[test]
    fn the_folder_lock_is_exclusive_and_leaves_nothing_behind() {
        let t = tempfile::tempdir().unwrap();
        let lock_path = t.path().join(FOLDER_LOCK_NAME);
        let held = StdFs.lock_folder(t.path()).unwrap().expect("free");
        assert!(lock_path.exists());
        assert!(StdFs.lock_folder(t.path()).unwrap().is_none(), "held");
        drop(held);
        assert!(!lock_path.exists(), "removed when released");
        // Left behind by a crash: not locked, so it is taken.
        #[cfg(not(windows))]
        {
            fs::write(&lock_path, b"").unwrap();
            let again = StdFs
                .lock_folder(t.path())
                .unwrap()
                .expect("a stale file blocks no one");
            drop(again);
            assert!(!lock_path.exists());
        }
        // In-process locks (phones) are exclusive too.
        let a = FolderLock::in_process(Path::new("qfo-phone://dev/1/Music")).unwrap();
        assert!(FolderLock::in_process(Path::new("qfo-phone://dev/1/Music")).is_none());
        drop(a);
        assert!(FolderLock::in_process(Path::new("qfo-phone://dev/1/Music")).is_some());
    }

    /// On Windows the lock file is hidden while it exists.
    #[cfg(windows)]
    #[test]
    fn the_lock_file_is_hidden_on_windows() {
        use std::os::windows::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let _held = StdFs.lock_folder(t.path()).unwrap().expect("free");
        let found = fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap())
            .find(|e| e.file_name() == FOLDER_LOCK_NAME)
            .expect("the lock file");
        assert_ne!(
            found.metadata().unwrap().file_attributes() & 0x2,
            0,
            "hidden"
        );
    }
}
