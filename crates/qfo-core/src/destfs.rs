//! Every write to a destination goes through the small [`DestFs`] trait, so
//! tests can simulate a full disk, a pulled-out drive, slow writes and
//! corrupted read-back ([`FaultyFs`]). The real implementation is [`StdFs`].

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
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

/// The destination operations QFO needs.
pub trait DestFs: Send + Sync {
    /// Creates a new file; fails if it already exists.
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn DestFile>>;
    /// Opens a file for reading back.
    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>>;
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
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn DestFile>> {
        let f = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Box::new(StdFile(f)))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(File::open(path)?))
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
        let corrupt = match &self.faults.corrupt_reads_of {
            Some(pat) => path
                .file_name()
                .map(|n| n.to_string_lossy().contains(pat.as_str()))
                .unwrap_or(false),
            None => false,
        };
        if corrupt {
            Ok(Box::new(CorruptReader {
                inner: r,
                flipped: false,
            }))
        } else {
            Ok(r)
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

    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        self.check()?;
        match self.faults.free_bytes {
            Some(n) => Ok(n),
            None => StdFs.free_bytes(dir),
        }
    }
}
