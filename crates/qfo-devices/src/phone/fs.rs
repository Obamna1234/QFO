//! A phone as a transfer destination and source.
//!
//! [`PhoneFs`] turns a [`PhoneBackend`] into the `qfo-core` traits the
//! transfer engine uses ([`DestFs`] and [`SourceFs`]), addressing files with
//! phone paths ([`PhonePath`]). Folder listings are cached for the life of a
//! `PhoneFs` (one plan or one transfer) and updated as QFO writes, because
//! listing a big folder over MTP takes one request per file.
//!
//! Names are matched the way phone storage matches them: exactly first,
//! then ignoring case (Android's shared storage is case-insensitive).
//!
//! [`MixedSource`] reads phone paths from a phone and every other path from
//! this computer, so one queue can hold both. [`scan_phone`] finds the
//! audio files in phone folders the user picked in QFO's phone browser.

use super::{ObjectId, ObjectInfo, PhoneBackend, PhoneCaps, Upload};
use qfo_core::audio::{has_audio_extension, sniff_reader};
use qfo_core::destfs::{DestCaps, DestFile, DestFs, ListedFile, ReadBack, Times, VerifyRead};
use qfo_core::events::{Event, EventSink, ScanIssueKind};
use qfo_core::fsinfo::{FsInfo, FsKind};
use qfo_core::naming::{fold_key, natural_cmp};
use qfo_core::phonepath::{is_path_part, PhonePath};
use qfo_core::scan::{ScanIssue, ScanOptions, ScanReport, ScannedFile};
use qfo_core::srcfile::{LocalSource, SourceError, SourceFs, SourceId, SourceRead, SourceStamp};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What a file being replaced on a phone is called while the new file
/// takes its name.
pub const OLD_SUFFIX: &str = ".qfo-old";

/// The size of one read request to a phone.
pub const READ_CHUNK: usize = 1024 * 1024;
/// Pieces of a file a [`PhoneReader`] keeps, so that a tag reader seeking
/// back and forth does not fetch the same piece again.
const CACHED_CHUNKS: usize = 4;
/// The most QFO reads of one phone file to find out what it is and read
/// its tags. A file that asks for more (a hostile file can make a tag
/// reader search backwards through all of it) is named from its file name
/// instead (finding SM1).
pub const TAG_READ_BUDGET: u64 = 16 * 1024 * 1024;

type FolderKey = (String, String, Vec<String>);

struct Inner {
    backend: Arc<dyn PhoneBackend>,
    /// Folder listings, by folder.
    cache: Mutex<HashMap<FolderKey, Vec<ObjectInfo>>>,
    /// Object ids of folders, by folder.
    folders: Mutex<HashMap<FolderKey, Option<ObjectId>>>,
    caps: Option<PhoneCaps>,
}

/// A phone (or several) seen as files and folders. Cheap to clone.
#[derive(Clone)]
pub struct PhoneFs {
    inner: Arc<Inner>,
}

fn bad_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a phone path")
}

fn not_found() -> io::Error {
    io::Error::from(io::ErrorKind::NotFound)
}

fn key_of(p: &PhonePath) -> FolderKey {
    (p.device.clone(), p.storage.clone(), p.parts.clone())
}

/// The entry named `name` in a listing: an exact match, else one that
/// differs only in case.
fn find<'a>(list: &'a [ObjectInfo], name: &str) -> Option<&'a ObjectInfo> {
    list.iter().find(|o| o.name == name).or_else(|| {
        let k = fold_key(name);
        list.iter().find(|o| fold_key(&o.name) == k)
    })
}

/// FNV-1a, for small stable ids.
fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in *p {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn mtime_ns(t: Option<SystemTime>) -> i64 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The identity QFO records for a file on a phone when it is added to the
/// queue: its size and date. (Phones renumber their objects for every
/// connection, so ids cannot be kept.)
pub fn phone_source_id(info: &ObjectInfo) -> SourceId {
    SourceId {
        dev: 0,
        ino: 0,
        stamp: Some(SourceStamp {
            size: info.size,
            mtime_ns: mtime_ns(info.modified),
        }),
    }
}

impl PhoneFs {
    /// A `PhoneFs` for reading (sources, browsing).
    pub fn new(backend: Arc<dyn PhoneBackend>) -> PhoneFs {
        PhoneFs {
            inner: Arc::new(Inner {
                backend,
                cache: Mutex::default(),
                folders: Mutex::default(),
                caps: None,
            }),
        }
    }

    /// A `PhoneFs` for writing to the phone `dev`: asks it what it can do.
    pub fn for_destination(backend: Arc<dyn PhoneBackend>, dev: &str) -> io::Result<PhoneFs> {
        let caps = backend.caps(dev)?;
        Ok(PhoneFs {
            inner: Arc::new(Inner {
                backend,
                cache: Mutex::default(),
                folders: Mutex::default(),
                caps: Some(caps),
            }),
        })
    }

    pub fn backend(&self) -> &Arc<dyn PhoneBackend> {
        &self.inner.backend
    }

    /// Forgets every cached listing.
    pub fn forget(&self) {
        if let Ok(mut c) = self.inner.cache.lock() {
            c.clear();
        }
        if let Ok(mut f) = self.inner.folders.lock() {
            f.clear();
        }
    }

    /// The object id of a folder (`None`: the storage's top folder).
    fn folder_id(&self, p: &PhonePath) -> io::Result<Option<ObjectId>> {
        if p.parts.is_empty() {
            return Ok(None);
        }
        if let Some(id) = self
            .inner
            .folders
            .lock()
            .ok()
            .and_then(|f| f.get(&key_of(p)).cloned())
        {
            return Ok(id);
        }
        let parent = p.parent().ok_or_else(not_found)?;
        let list = self.listing(&parent)?;
        let name = p.name().ok_or_else(not_found)?;
        let o = find(&list, name).ok_or_else(not_found)?;
        if !o.is_folder {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder"));
        }
        let id = Some(o.id.clone());
        if let Ok(mut f) = self.inner.folders.lock() {
            f.insert(key_of(p), id.clone());
        }
        Ok(id)
    }

    /// What is directly inside a folder (cached).
    pub fn listing(&self, folder: &PhonePath) -> io::Result<Vec<ObjectInfo>> {
        if let Some(l) = self
            .inner
            .cache
            .lock()
            .ok()
            .and_then(|c| c.get(&key_of(folder)).cloned())
        {
            return Ok(l);
        }
        let id = self.folder_id(folder)?;
        let list = self
            .inner
            .backend
            .list(&folder.device, &folder.storage, id.as_deref())?;
        if let Ok(mut c) = self.inner.cache.lock() {
            c.insert(key_of(folder), list.clone());
        }
        Ok(list)
    }

    fn update_listing(&self, folder: &PhonePath, f: impl FnOnce(&mut Vec<ObjectInfo>)) {
        if let Ok(mut c) = self.inner.cache.lock() {
            if let Some(l) = c.get_mut(&key_of(folder)) {
                f(l);
            }
        }
    }

    /// The file or folder at `p` (not a storage's top folder).
    pub fn lookup(&self, p: &PhonePath) -> io::Result<ObjectInfo> {
        let parent = p.parent().ok_or_else(not_found)?;
        let name = p.name().ok_or_else(not_found)?;
        let list = self.listing(&parent)?;
        find(&list, name).cloned().ok_or_else(not_found)
    }

    fn parse(path: &Path) -> io::Result<PhonePath> {
        PhonePath::parse(path).ok_or_else(bad_path)
    }

    /// Creates a folder named `name` in `parent` (or finds the one that is
    /// there); returns its path.
    pub fn create_dir(&self, parent: &PhonePath, name: &str) -> io::Result<PhonePath> {
        let path = parent
            .join(name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a usable name"))?;
        let list = self.listing(parent)?;
        if let Some(o) = find(&list, name) {
            return if o.is_folder {
                Ok(path)
            } else {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            };
        }
        let pid = self.folder_id(parent)?;
        let id = self.inner.backend.create_folder(
            &parent.device,
            &parent.storage,
            pid.as_deref(),
            name,
        )?;
        let info = self.inner.backend.info(&parent.device, &id)?;
        self.update_listing(parent, |l| l.push(info));
        Ok(path)
    }

    fn reader(&self, p: &PhonePath, info: ObjectInfo) -> PhoneReader {
        PhoneReader {
            backend: Arc::clone(&self.inner.backend),
            dev: p.device.clone(),
            info,
            pos: 0,
            chunks: Vec::new(),
            budget: None,
            cancel: None,
        }
    }

    fn open_file(&self, path: &Path) -> io::Result<PhoneReader> {
        let p = Self::parse(path)?;
        let info = self.lookup(&p)?;
        if info.is_folder {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
        }
        check_size(&info)?;
        Ok(self.reader(&p, info))
    }

    fn dest_caps(&self) -> PhoneCaps {
        self.inner.caps.unwrap_or(PhoneCaps {
            mtime_on_create: false,
            can_set_mtime: false,
            arrival_order: true,
            max_file_size: Some(u64::from(u32::MAX) - 1),
            can_rename: false,
        })
    }
}

/// A file whose size the phone did not tell is never read: a copy cut at
/// the 4 GB that MTP's size field can hold would verify against itself
/// (R-M2).
fn check_size(info: &ObjectInfo) -> io::Result<()> {
    if super::size_unknown(info.size) {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the phone did not say how big this file is (4 GB or more)",
        ));
    }
    Ok(())
}

/// Whether two dates are the same to the second (MTP dates have seconds).
fn same_second(a: SystemTime, b: SystemTime) -> bool {
    let d = match a.duration_since(b) {
        Ok(d) => d,
        Err(e) => e.duration(),
    };
    d < Duration::from_secs(1)
}

// ------------------------------------------------------------- reading

/// Reads a file on a phone in pieces (one request per [`READ_CHUNK`],
/// at offsets that are multiples of it; the last few pieces are kept).
pub struct PhoneReader {
    backend: Arc<dyn PhoneBackend>,
    dev: String,
    info: ObjectInfo,
    pos: u64,
    /// Recently read pieces: file offset and bytes, most recent last.
    chunks: Vec<(u64, Vec<u8>)>,
    /// Bytes this reader may still ask the phone for (None: no limit).
    budget: Option<u64>,
    /// Set to stop reading.
    cancel: Option<Arc<AtomicBool>>,
}

impl PhoneReader {
    /// The piece holding `pos`, fetched if it is not kept.
    fn chunk(&mut self, start: u64) -> io::Result<usize> {
        if let Some(i) = self.chunks.iter().position(|(at, _)| *at == start) {
            let c = self.chunks.remove(i);
            self.chunks.push(c);
            return Ok(self.chunks.len() - 1);
        }
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(io::Error::other("stopped"));
        }
        let want = READ_CHUNK.min((self.info.size - start) as usize);
        if let Some(left) = self.budget.as_mut() {
            if *left < want as u64 {
                return Err(io::Error::other(
                    "QFO stopped reading this file: it asked for too much of it",
                ));
            }
            *left -= want as u64;
        }
        let mut buf = vec![0u8; want];
        let mut filled = 0;
        while filled < want {
            let n = self.backend.read_at(
                &self.dev,
                &self.info.id,
                start + filled as u64,
                &mut buf[filled..],
            )?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        if self.chunks.len() >= CACHED_CHUNKS {
            self.chunks.remove(0);
        }
        self.chunks.push((start, buf));
        Ok(self.chunks.len() - 1)
    }
}

impl Read for PhoneReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.info.size {
            return Ok(0);
        }
        let start = self.pos - self.pos % READ_CHUNK as u64;
        let i = self.chunk(start)?;
        let data = &self.chunks[i].1;
        let off = (self.pos - start) as usize;
        if off >= data.len() {
            // Shorter than it said: the reader stops here.
            return Ok(0);
        }
        let k = out.len().min(data.len() - off);
        out[..k].copy_from_slice(&data[off..off + k]);
        self.pos += k as u64;
        Ok(k)
    }
}

impl Seek for PhoneReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let size = self.info.size as i128;
        let new = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => size + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = u64::try_from(new).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

impl SourceRead for PhoneReader {
    fn size(&self) -> u64 {
        self.info.size
    }

    fn rewind(&mut self) -> io::Result<()> {
        self.pos = 0;
        Ok(())
    }

    fn changed(&self) -> io::Result<bool> {
        let now = self.backend.info(&self.dev, &self.info.id)?;
        Ok(now.size != self.info.size || now.modified != self.info.modified)
    }
}

// ------------------------------------------------------------- writing

struct PhoneFile {
    fs: PhoneFs,
    folder: PhonePath,
    name: String,
    upload: Option<Box<dyn Upload>>,
}

impl Write for PhoneFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let up = self
            .upload
            .as_mut()
            .ok_or_else(|| io::Error::other("the file is already finished"))?;
        up.write(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl DestFile for PhoneFile {
    fn sync_all(&mut self) -> io::Result<()> {
        let Some(up) = self.upload.take() else {
            return Ok(());
        };
        let id = up.finish()?;
        let info = self.fs.inner.backend.info(&self.folder.device, &id)?;
        let name = self.name.clone();
        self.fs.update_listing(&self.folder, |l| {
            l.retain(|o| o.name != name);
            l.push(info);
        });
        Ok(())
    }
}

impl Drop for PhoneFile {
    fn drop(&mut self) {
        if self.upload.take().is_some() {
            // The backend deleted (or could not delete) the partial file.
            let name = self.name.clone();
            self.fs
                .update_listing(&self.folder, |l| l.retain(|o| o.name != name));
        }
    }
}

impl DestFs for PhoneFs {
    fn caps(&self) -> DestCaps {
        let c = self.dest_caps();
        DestCaps {
            local: false,
            rename: c.can_rename,
            write_in_place: true,
            set_times: c.mtime_on_create || c.can_set_mtime,
            arrival_order: c.arrival_order,
            max_file_size: c.max_file_size,
        }
    }

    fn fs_info(&self, dir: &Path) -> Option<FsInfo> {
        Some(FsInfo {
            kind: FsKind::Mtp,
            name: "MTP".to_string(),
            free_bytes: self.free_bytes(dir).ok(),
        })
    }

    fn create_new(&self, _path: &Path) -> io::Result<Box<dyn DestFile>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a phone needs the file size first",
        ))
    }

    fn create_sized(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<Box<dyn DestFile>> {
        let p = Self::parse(path)?;
        let folder = p.parent().ok_or_else(bad_path)?;
        let name = p.name().ok_or_else(bad_path)?.to_string();
        let list = self.listing(&folder)?;
        if find(&list, &name).is_some() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let pid = self.folder_id(&folder)?;
        let modified = modified.filter(|_| self.dest_caps().mtime_on_create);
        let up = self.inner.backend.upload(
            &folder.device,
            &folder.storage,
            pid.as_deref(),
            &name,
            size,
            modified,
        )?;
        // The phone shows the new file at once (empty until finished).
        if let Some(id) = up.id() {
            let entry = ObjectInfo {
                id,
                name: name.clone(),
                is_folder: false,
                size: 0,
                modified,
            };
            self.update_listing(&folder, |l| l.push(entry));
        }
        Ok(Box::new(PhoneFile {
            fs: self.clone(),
            folder,
            name,
            upload: Some(up),
        }))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(self.open_file(path)?))
    }

    fn open_verify(&self, path: &Path) -> io::Result<VerifyRead> {
        // Read straight from the phone: no cache on this computer.
        let mut r = self.open_file(path)?;
        // The listing may predate the last write: ask for the real size.
        r.info = self.inner.backend.info(&r.dev, &r.info.id)?;
        check_size(&r.info)?;
        Ok(VerifyRead {
            reader: Box::new(r),
            read_back: ReadBack::Device,
        })
    }

    /// Renames a file within its folder. If a file of the new name is
    /// there (Replace), it is first renamed out of the way and deleted
    /// only once the new file holds the name; if that fails it gets its
    /// name back (R-M4: the old file is never deleted before the new one,
    /// fully sent and verified, takes its place).
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if !self.dest_caps().can_rename {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the phone does not rename files",
            ));
        }
        let (from, to) = (Self::parse(from)?, Self::parse(to)?);
        let folder = from.parent().ok_or_else(bad_path)?;
        if to.parent().as_ref() != Some(&folder) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "files on a phone are renamed only within their folder",
            ));
        }
        let name = to.name().ok_or_else(bad_path)?.to_string();
        let new = self.lookup(&from)?;
        let list = self.listing(&folder)?;
        let old = find(&list, &name).filter(|o| o.id != new.id).cloned();
        let backend = &self.inner.backend;
        let dev = &folder.device;
        let set_name = |id: &str, n: &str| -> io::Result<()> {
            backend.rename(dev, id, n)?;
            let (id, n) = (id.to_string(), n.to_string());
            self.update_listing(&folder, |l| {
                if let Some(o) = l.iter_mut().find(|o| o.id == id) {
                    o.name = n;
                }
            });
            Ok(())
        };
        let Some(old) = old else {
            return set_name(&new.id, &name);
        };
        if old.is_folder {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
        }
        let aside = format!("{name}{OLD_SUFFIX}");
        if find(&list, &aside).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("a file '{aside}' is in the way"),
            ));
        }
        set_name(&old.id, &aside)?;
        if let Err(e) = set_name(&new.id, &name) {
            let _ = set_name(&old.id, &old.name);
            return Err(e);
        }
        // The new file has the name: the old one can go. If the phone
        // will not delete it, it stays (under the aside name).
        if backend.delete(dev, &old.id).is_ok() {
            self.update_listing(&folder, |l| l.retain(|o| o.id != old.id));
        }
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let p = Self::parse(path)?;
        let info = self.lookup(&p)?;
        if info.is_folder {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
        }
        self.inner.backend.delete(&p.device, &info.id)?;
        if let Some(folder) = p.parent() {
            self.update_listing(&folder, |l| l.retain(|o| o.id != info.id));
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        let p = Self::parse(path)?;
        let Some(folder) = p.parent() else {
            return Ok(self.is_dir(path));
        };
        match self.listing(&folder) {
            Ok(l) => Ok(find(&l, p.name().unwrap_or_default()).is_some()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        let Ok(p) = Self::parse(path) else {
            return false;
        };
        // Always asks the phone: a cached answer would hide an unplug.
        match self.folder_id(&p) {
            Ok(None) => self.inner.backend.storage(&p.device, &p.storage).is_ok(),
            Ok(Some(id)) => self
                .inner
                .backend
                .info(&p.device, &id)
                .is_ok_and(|o| o.is_folder),
            Err(_) => false,
        }
    }

    fn sync_dir(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }

    fn set_times(&self, path: &Path, times: &Times) -> io::Result<()> {
        let p = Self::parse(path)?;
        let info = self.lookup(&p)?;
        let info = self.inner.backend.info(&p.device, &info.id)?;
        if info
            .modified
            .is_some_and(|m| same_second(m, times.modified))
        {
            return Ok(());
        }
        let unsupported = || {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "the phone does not keep file dates",
            )
        };
        if !self.dest_caps().can_set_mtime {
            return Err(unsupported());
        }
        match self
            .inner
            .backend
            .set_modified(&p.device, &info.id, times.modified)
        {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return Err(unsupported()),
            Err(e) => return Err(e),
        }
        // Did it keep it?
        let now = self.inner.backend.info(&p.device, &info.id)?;
        if let Some(folder) = p.parent() {
            let n = now.clone();
            self.update_listing(&folder, |l| {
                if let Some(o) = l.iter_mut().find(|o| o.id == n.id) {
                    *o = n;
                }
            });
        }
        if now.modified.is_some_and(|m| same_second(m, times.modified)) {
            Ok(())
        } else {
            Err(unsupported())
        }
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<ListedFile>> {
        let p = Self::parse(dir)?;
        Ok(self
            .listing(&p)?
            .into_iter()
            .filter(|o| !o.is_folder)
            .map(|o| ListedFile {
                name: o.name,
                size: o.size,
                modified: o.modified,
            })
            .collect())
    }

    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        let p = Self::parse(dir)?;
        Ok(self
            .inner
            .backend
            .storage(&p.device, &p.storage)?
            .free_bytes)
    }

    fn file_info(&self, path: &Path) -> io::Result<(SourceId, u64)> {
        let p = Self::parse(path)?;
        let info = self.lookup(&p)?;
        if info.is_folder {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
        }
        // The id and the path together: a phone reuses ids for other
        // files after a reconnect, so an id alone never proves a file is
        // QFO's own.
        let ino = fnv(&[info.id.as_bytes(), path.to_string_lossy().as_bytes()]);
        let dev = fnv(&[p.device.as_bytes(), p.storage.as_bytes()]);
        Ok((SourceId::new(dev, ino), info.size))
    }

    fn volume_id(&self, dir: &Path) -> Option<u64> {
        let p = PhonePath::parse(dir)?;
        Some(fnv(&[p.device.as_bytes(), p.storage.as_bytes()]))
    }
}

impl SourceFs for PhoneFs {
    fn open(
        &self,
        path: &Path,
        expected: Option<&SourceId>,
    ) -> Result<Box<dyn SourceRead>, SourceError> {
        let r = self.open_file(path)?;
        if let Some(stamp) = expected.and_then(|e| e.stamp) {
            let now = phone_source_id(&r.info).stamp;
            let same = now.is_some_and(|n| {
                n.size == stamp.size && (stamp.mtime_ns == 0 || n.mtime_ns == stamp.mtime_ns)
            });
            if !same {
                return Err(SourceError::Replaced);
            }
        }
        Ok(Box::new(r))
    }
}

/// Reads phone paths from a phone and every other path from this computer.
pub struct MixedSource {
    pub phone: Option<PhoneFs>,
}

impl SourceFs for MixedSource {
    fn open(
        &self,
        path: &Path,
        expected: Option<&SourceId>,
    ) -> Result<Box<dyn SourceRead>, SourceError> {
        if qfo_core::phonepath::has_phone_scheme(path) {
            match &self.phone {
                Some(p) => p.open(path, expected),
                None => Err(SourceError::Io(super::not_connected())),
            }
        } else {
            LocalSource.open(path, expected)
        }
    }
}

// ------------------------------------------------------------- scanning

/// A scan of phone folders. Tags are read through [`PhoneReader`], which
/// fetches only the pieces the tag reader asks for, at most
/// [`TAG_READ_BUDGET`] per file.
struct Scan<'a> {
    fs: &'a PhoneFs,
    opts: &'a ScanOptions,
    sink: &'a dyn EventSink,
    cancel: Arc<AtomicBool>,
    progress: &'a dyn Fn(usize),
    report: ScanReport,
    seen: HashSet<PhonePath>,
    entries: usize,
    stopped: bool,
}

impl Scan<'_> {
    fn issue(&mut self, kind: ScanIssueKind, path: PathBuf, detail: Option<String>) {
        self.sink.emit(Event::ScanIssue {
            kind,
            path: path.to_string_lossy().into_owned(),
        });
        self.report.issues.push(ScanIssue { kind, path, detail });
    }

    fn cancelled(&mut self) -> bool {
        if self.cancel.load(Ordering::Relaxed) {
            self.stopped = true;
        }
        self.stopped
    }

    fn file(&mut self, p: PhonePath, info: ObjectInfo) {
        let path = p.to_path();
        if !has_audio_extension(&path) || self.cancelled() {
            return;
        }
        if self.report.files.len() >= self.opts.max_files {
            if !self.stopped {
                self.stopped = true;
                self.issue(ScanIssueKind::TooManyFiles, path, None);
            }
            return;
        }
        if !self.seen.insert(p.clone()) {
            self.issue(ScanIssueKind::Duplicate, path, None);
            return;
        }
        if let Err(e) = check_size(&info) {
            return self.issue(ScanIssueKind::Unreadable, path, Some(e.to_string()));
        }
        let mut r = self.fs.reader(&p, info.clone());
        r.budget = Some(TAG_READ_BUDGET);
        r.cancel = Some(Arc::clone(&self.cancel));
        match sniff_reader(&mut r) {
            Ok(Some(_)) => {}
            Ok(None) => return self.issue(ScanIssueKind::NotAudio, path, None),
            Err(e) => return self.issue(ScanIssueKind::Unreadable, path, Some(e.to_string())),
        }
        let name = p.name().unwrap_or_default().to_string();
        let tags = if self.opts.read_tags {
            r.pos = 0;
            let (tags, problem) = qfo_core::tags::read_tags_from_reader(r, &name);
            if let Some(problem) = problem {
                self.issue(ScanIssueKind::TagsUnreadable, path.clone(), Some(problem));
            }
            tags
        } else {
            qfo_core::tags::tags_from_file_name(&name)
        };
        self.report.files.push(ScannedFile {
            path,
            size: info.size,
            tags,
            source_id: Some(phone_source_id(&info)),
        });
        (self.progress)(self.report.files.len());
    }

    fn folder(&mut self, p: &PhonePath, depth: usize) {
        if self.cancelled() {
            return;
        }
        if depth > self.opts.max_depth {
            return self.issue(ScanIssueKind::TooDeep, p.to_path(), None);
        }
        let mut list = match self.fs.listing(p) {
            Ok(l) => l,
            Err(e) => {
                return self.issue(ScanIssueKind::Unreadable, p.to_path(), Some(e.to_string()))
            }
        };
        // Phones list in any order: QFO's order is by name.
        list.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        let mut subfolders = Vec::new();
        for o in list {
            self.entries += 1;
            if self.entries > self.opts.max_entries {
                if !self.stopped {
                    self.stopped = true;
                    self.issue(ScanIssueKind::TooManyFiles, p.to_path(), None);
                }
                return;
            }
            let Some(child) = p.join(&o.name).filter(|_| is_path_part(&o.name)) else {
                // A name with a separator, "..", or similar: shown in the
                // phone browser, never copied.
                let shown = qfo_core::naming::clean_line(&o.name, 120);
                self.issue(
                    ScanIssueKind::Unreadable,
                    p.to_path(),
                    Some(format!("'{shown}' has a name QFO cannot use")),
                );
                continue;
            };
            if o.is_folder {
                subfolders.push(child);
            } else {
                self.file(child, o);
            }
        }
        for c in subfolders {
            self.folder(&c, depth + 1);
        }
    }
}

/// Finds the audio files in `roots` (phone paths of folders or files the
/// user picked in QFO's phone browser), in the order a scan of a drive
/// gives: roots in the order given, folder contents in natural name
/// order, files before subfolders.
pub fn scan_phone(
    fs: &PhoneFs,
    roots: &[PathBuf],
    opts: &ScanOptions,
    sink: &dyn EventSink,
) -> ScanReport {
    scan_phone_with(fs, roots, opts, sink, Arc::default(), &|_| {})
}

/// [`scan_phone`] that stops (with what it found so far) once `cancel` is
/// set, and calls `progress` with the number of audio files found so far.
pub fn scan_phone_with(
    fs: &PhoneFs,
    roots: &[PathBuf],
    opts: &ScanOptions,
    sink: &dyn EventSink,
    cancel: Arc<AtomicBool>,
    progress: &dyn Fn(usize),
) -> ScanReport {
    sink.emit(Event::ScanStarted { roots: roots.len() });
    let mut s = Scan {
        fs,
        opts,
        sink,
        cancel,
        progress,
        report: ScanReport::default(),
        seen: HashSet::new(),
        entries: 0,
        stopped: false,
    };
    for r in roots {
        if s.cancelled() {
            break;
        }
        let Some(p) = PhonePath::parse(r) else {
            s.issue(
                ScanIssueKind::Missing,
                r.clone(),
                Some("not a phone path".into()),
            );
            continue;
        };
        if p.parts.is_empty() {
            s.folder(&p, 0);
            continue;
        }
        match fs.lookup(&p) {
            Ok(o) if o.is_folder => s.folder(&p, 0),
            Ok(o) => s.file(p, o),
            Err(e) => s.issue(ScanIssueKind::Missing, r.clone(), Some(e.to_string())),
        }
    }
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();
    for f in &s.report.files {
        if let Some(n) = f.path.file_name() {
            let shown = n.to_string_lossy().into_owned();
            counts.entry(fold_key(&shown)).or_insert((0, shown)).0 += 1;
        }
    }
    let mut same: Vec<String> = counts
        .into_values()
        .filter(|(c, _)| *c > 1)
        .map(|(_, n)| n)
        .collect();
    same.sort();
    s.report.same_names = same;
    sink.emit(Event::ScanFinished {
        files: s.report.files.len(),
        issues: s.report.issues.len(),
    });
    s.report
}
