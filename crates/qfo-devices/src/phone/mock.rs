//! An in-memory phone for tests, with fault injection.
//!
//! [`MockPhone`] implements [`PhoneBackend`] the way an Android phone
//! behaves over MTP, as far as QFO relies on it:
//!
//! - a new file is visible (empty) as soon as it is started, and is
//!   deleted when an upload is abandoned while the phone is connected;
//! - the date sent with a new file becomes its modification date, unless
//!   [`MockFaults::ignore_mtime`] (then the phone dates it itself, with the
//!   real clock, like phones whose MTP stack ignores the date);
//! - every finished file gets an arrival number ("date added");
//! - after a reconnect, object ids change (Android numbers objects per
//!   session) unless [`MockFaults::stable_ids`].
//!
//! Faults ([`MockFaults`]): disconnect after N bytes, storage full (a small
//! capacity), slow writes, ignored dates, listing order by name, arrival or
//! reversed, corrupted read-back, busy or locked phone, hostile names.

use super::{
    not_connected, ObjectId, ObjectInfo, PhoneBackend, PhoneCaps, PhoneInfo, PhoneState,
    StorageInfo, Upload,
};
use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

/// The order a mock phone lists a folder in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListingOrder {
    /// In object id order (creation order).
    #[default]
    Id,
    /// By name, byte order.
    Name,
    /// Newest first (by arrival).
    NewestFirst,
    /// Reversed id order.
    Reversed,
}

/// Faults a mock phone simulates.
#[derive(Debug, Clone, Default)]
pub struct MockFaults {
    /// The phone disappears once this many bytes have been uploaded (in
    /// total, across files).
    pub disconnect_after_bytes: Option<u64>,
    /// A partial file stays on the phone when it disappears mid-file.
    pub keep_partial_on_disconnect: bool,
    /// The storage is full once this many bytes have been uploaded (in
    /// total, across files).
    pub full_after_bytes: Option<u64>,
    /// Every upload write sleeps this long.
    pub write_delay: Option<Duration>,
    /// The phone does not keep dates QFO sends or sets.
    pub ignore_mtime: bool,
    /// The phone accepts "set date" but silently keeps its own.
    pub lie_about_mtime: bool,
    pub listing: ListingOrder,
    /// Files whose name contains this read back with a flipped byte.
    pub corrupt_reads_of: Option<String>,
    /// Object ids stay the same across reconnects.
    pub stable_ids: bool,
}

#[derive(Debug, Clone)]
struct Obj {
    storage: String,
    parent: Option<u32>,
    name: String,
    folder: bool,
    data: Vec<u8>,
    modified: SystemTime,
    /// Arrival number (date added), once complete.
    added: u64,
    complete: bool,
}

#[derive(Debug, Clone)]
struct Storage {
    key: String,
    description: String,
    capacity: u64,
    removable: bool,
}

#[derive(Debug)]
struct Device {
    key: String,
    name: String,
    manufacturer: String,
    model: String,
    state: PhoneState,
    connected: bool,
    storages: Vec<Storage>,
    objects: BTreeMap<u32, Obj>,
    next_id: u32,
    arrivals: u64,
    uploaded: u64,
    faults: MockFaults,
}

impl Device {
    fn used(&self, storage: &str) -> u64 {
        self.objects
            .values()
            .filter(|o| o.storage == storage)
            .map(|o| o.data.len() as u64)
            .sum()
    }

    fn check(&self) -> io::Result<()> {
        if !self.connected {
            return Err(not_connected());
        }
        if self.state != PhoneState::Ready {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                self.state.message(),
            ));
        }
        Ok(())
    }

    fn storage(&self, key: &str) -> io::Result<&Storage> {
        self.storages
            .iter()
            .find(|s| s.key == key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such storage"))
    }

    fn obj(&self, id: &str) -> io::Result<(u32, &Obj)> {
        let h = parse_id(id)?;
        self.objects
            .get(&h)
            .map(|o| (h, o))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such object"))
    }

    fn info(&self, h: u32, o: &Obj) -> ObjectInfo {
        ObjectInfo {
            id: format!("{h:08x}"),
            name: o.name.clone(),
            is_folder: o.folder,
            size: o.data.len() as u64,
            modified: Some(o.modified),
        }
    }

    fn parent_ok(&self, storage: &str, parent: Option<&str>) -> io::Result<Option<u32>> {
        self.storage(storage)?;
        match parent {
            None => Ok(None),
            Some(p) => {
                let (h, o) = self.obj(p)?;
                if !o.folder || o.storage != storage {
                    return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder"));
                }
                Ok(Some(h))
            }
        }
    }

    fn new_object(&mut self, obj: Obj) -> u32 {
        let h = self.next_id;
        self.next_id += 1;
        self.objects.insert(h, obj);
        h
    }
}

fn parse_id(id: &str) -> io::Result<u32> {
    u32::from_str_radix(id, 16).map_err(|_| io::Error::new(io::ErrorKind::NotFound, "bad id"))
}

/// What a test sees of a file on the mock phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockFile {
    pub name: String,
    pub data: Vec<u8>,
    pub modified: SystemTime,
    /// Arrival number (date added order); 0 while incomplete.
    pub added: u64,
    pub complete: bool,
}

/// An in-memory phone backend (any number of phones).
#[derive(Debug, Clone, Default)]
pub struct MockPhone {
    devices: Arc<Mutex<Vec<Device>>>,
}

/// A phone to add to a [`MockPhone`].
#[derive(Debug, Clone)]
pub struct MockSpec {
    pub key: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    /// Storages: key, description, capacity in bytes.
    pub storages: Vec<(String, String, u64)>,
}

impl MockSpec {
    /// A Galaxy-like phone with one 32 GB internal storage.
    pub fn galaxy() -> MockSpec {
        MockSpec {
            key: qfo_core::phonepath::device_key("samsung", "SM-S921B", "MOCKSERIAL01"),
            name: "Galaxy S24".into(),
            manufacturer: "samsung".into(),
            model: "SM-S921B".into(),
            storages: vec![(
                "00010001".into(),
                "Internal storage".into(),
                32 * 1_000_000_000,
            )],
        }
    }
}

impl MockPhone {
    pub fn new() -> MockPhone {
        MockPhone::default()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Device>> {
        self.devices.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn with<T>(&self, key: &str, f: impl FnOnce(&mut Device) -> io::Result<T>) -> io::Result<T> {
        let mut devs = self.lock();
        let d = devs
            .iter_mut()
            .find(|d| d.key == key)
            .ok_or_else(not_connected)?;
        f(d)
    }

    /// Plugs in a phone; returns its key.
    pub fn add(&self, spec: MockSpec) -> String {
        let key = spec.key.clone();
        self.lock().push(Device {
            key: spec.key,
            name: spec.name,
            manufacturer: spec.manufacturer,
            model: spec.model,
            state: PhoneState::Ready,
            connected: true,
            storages: spec
                .storages
                .into_iter()
                .map(|(key, description, capacity)| Storage {
                    removable: description.to_lowercase().contains("sd"),
                    key,
                    description,
                    capacity,
                })
                .collect(),
            objects: BTreeMap::new(),
            next_id: 1,
            arrivals: 0,
            uploaded: 0,
            faults: MockFaults::default(),
        });
        key
    }

    /// Plugs in a Galaxy-like phone ([`MockSpec::galaxy`]).
    pub fn add_galaxy(&self) -> String {
        self.add(MockSpec::galaxy())
    }

    /// Unplugs a phone (it disappears from the list).
    pub fn unplug(&self, key: &str) {
        self.lock().retain(|d| d.key != key);
    }

    pub fn set_faults(&self, key: &str, faults: MockFaults) {
        let _ = self.with(key, |d| {
            d.faults = faults;
            Ok(())
        });
    }

    pub fn set_state(&self, key: &str, state: PhoneState) {
        let _ = self.with(key, |d| {
            d.state = state;
            Ok(())
        });
    }

    /// Whether the phone is connected (a disconnect fault may have fired).
    pub fn is_connected(&self, key: &str) -> bool {
        self.with(key, |d| Ok(d.connected)).unwrap_or(false)
    }

    /// Disconnects a phone without removing it (it can be reconnected).
    pub fn disconnect(&self, key: &str) {
        let _ = self.with(key, |d| {
            d.connected = false;
            Ok(())
        });
    }

    /// Connects a phone again (a new session: ids change unless the
    /// faults keep them), and clears the disconnect fault.
    pub fn reconnect(&self, key: &str) {
        let _ = self.with(key, |d| {
            d.connected = true;
            d.faults.disconnect_after_bytes = None;
            if !d.faults.stable_ids {
                // Renumber every object, keeping parents linked.
                let old = std::mem::take(&mut d.objects);
                let offset = d.next_id + 1000;
                let map = |h: u32| h + offset;
                for (h, mut o) in old {
                    o.parent = o.parent.map(map);
                    d.objects.insert(map(h), o);
                }
                d.next_id = d.objects.keys().max().copied().unwrap_or(0) + offset + 1;
            }
            Ok(())
        });
    }

    fn find_folder(d: &Device, storage: &str, path: &str) -> Option<Option<u32>> {
        let mut parent: Option<u32> = None;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let (h, _) = d.objects.iter().find(|(_, o)| {
                o.storage == storage && o.parent == parent && o.name == part && o.folder
            })?;
            parent = Some(*h);
        }
        Some(parent)
    }

    /// Creates the folders of `path` ('/'-separated) as needed.
    pub fn mkdirs(&self, key: &str, storage: &str, path: &str) {
        let _ = self.with(key, |d| {
            let mut parent: Option<u32> = None;
            for part in path.split('/').filter(|p| !p.is_empty()) {
                let found = d
                    .objects
                    .iter()
                    .find(|(_, o)| {
                        o.storage == storage && o.parent == parent && o.name == part && o.folder
                    })
                    .map(|(h, _)| *h);
                parent = Some(match found {
                    Some(h) => h,
                    None => d.new_object(Obj {
                        storage: storage.to_string(),
                        parent,
                        name: part.to_string(),
                        folder: true,
                        data: Vec::new(),
                        modified: SystemTime::now(),
                        added: 0,
                        complete: true,
                    }),
                });
            }
            Ok(())
        });
    }

    /// Puts a file on the phone (any name, even ones no phone path can
    /// hold), creating its folder.
    pub fn put(&self, key: &str, storage: &str, folder: &str, name: &str, data: &[u8]) {
        self.mkdirs(key, storage, folder);
        let _ = self.with(key, |d| {
            let parent = Self::find_folder(d, storage, folder).flatten();
            d.arrivals += 1;
            let added = d.arrivals;
            d.new_object(Obj {
                storage: storage.to_string(),
                parent,
                name: name.to_string(),
                folder: false,
                data: data.to_vec(),
                modified: SystemTime::now(),
                added,
                complete: true,
            });
            Ok(())
        });
    }

    /// The files directly in `folder`, in id order.
    pub fn files(&self, key: &str, storage: &str, folder: &str) -> Vec<MockFile> {
        self.with(key, |d| {
            let Some(parent) = Self::find_folder(d, storage, folder) else {
                return Ok(Vec::new());
            };
            Ok(d.objects
                .values()
                .filter(|o| o.storage == storage && o.parent == parent && !o.folder)
                .map(|o| MockFile {
                    name: o.name.clone(),
                    data: o.data.clone(),
                    modified: o.modified,
                    added: o.added,
                    complete: o.complete,
                })
                .collect())
        })
        .unwrap_or_default()
    }

    /// Deletes a file by name (for tests that simulate the user).
    pub fn remove(&self, key: &str, storage: &str, folder: &str, name: &str) {
        let _ = self.with(key, |d| {
            let parent = Self::find_folder(d, storage, folder).flatten();
            d.objects
                .retain(|_, o| !(o.storage == storage && o.parent == parent && o.name == name));
            Ok(())
        });
    }

    /// Total bytes uploaded to a phone so far.
    pub fn uploaded(&self, key: &str) -> u64 {
        self.with(key, |d| Ok(d.uploaded)).unwrap_or(0)
    }
}

struct MockUpload {
    phone: MockPhone,
    dev: String,
    handle: u32,
    size: u64,
    written: u64,
    done: bool,
}

impl Upload for MockUpload {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let delay = self.phone.with(&self.dev, |d| Ok(d.faults.write_delay))?;
        if let Some(t) = delay {
            std::thread::sleep(t);
        }
        let (dev, handle, size, written) = (self.dev.clone(), self.handle, self.size, self.written);
        let res = self.phone.with(&dev, |d| {
            d.check()?;
            if written + data.len() as u64 > size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "more data than announced",
                ));
            }
            let storage = d.objects.get(&handle).map(|o| o.storage.clone());
            let Some(storage) = storage else {
                return Err(io::Error::new(io::ErrorKind::NotFound, "object gone"));
            };
            let cap = d.storage(&storage)?.capacity;
            if d.used(&storage) + data.len() as u64 > cap {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "the phone's storage is full",
                ));
            }
            if let Some(limit) = d.faults.full_after_bytes {
                if d.uploaded + data.len() as u64 > limit {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "the phone's storage is full",
                    ));
                }
            }
            let mut take = data.len();
            let mut drop_now = false;
            if let Some(limit) = d.faults.disconnect_after_bytes {
                let left = limit.saturating_sub(d.uploaded) as usize;
                if left < take {
                    take = left;
                    drop_now = true;
                }
            }
            d.uploaded += take as u64;
            if let Some(o) = d.objects.get_mut(&handle) {
                o.data.extend_from_slice(&data[..take]);
            }
            if drop_now {
                d.connected = false;
                if !d.faults.keep_partial_on_disconnect {
                    d.objects.remove(&handle);
                }
                return Err(not_connected());
            }
            Ok(take)
        });
        match res {
            Ok(n) => {
                self.written += n as u64;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn finish(mut self: Box<Self>) -> io::Result<ObjectId> {
        let (dev, handle, size, written) = (self.dev.clone(), self.handle, self.size, self.written);
        self.phone.with(&dev, |d| {
            d.check()?;
            if written != size {
                d.objects.remove(&handle);
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "fewer bytes than announced",
                ));
            }
            d.arrivals += 1;
            let added = d.arrivals;
            let ignore = d.faults.ignore_mtime || d.faults.lie_about_mtime;
            if let Some(o) = d.objects.get_mut(&handle) {
                o.complete = true;
                o.added = added;
                if ignore {
                    o.modified = SystemTime::now();
                }
            }
            Ok(())
        })?;
        self.done = true;
        Ok(format!("{handle:08x}"))
    }

    fn id(&self) -> Option<ObjectId> {
        Some(format!("{:08x}", self.handle))
    }
}

impl Drop for MockUpload {
    fn drop(&mut self) {
        if !self.done {
            let h = self.handle;
            let _ = self.phone.with(&self.dev, |d| {
                if d.connected {
                    d.objects.remove(&h);
                }
                Ok(())
            });
        }
    }
}

impl PhoneBackend for MockPhone {
    fn devices(&self) -> Vec<PhoneInfo> {
        self.lock()
            .iter()
            .filter(|d| d.connected)
            .map(|d| PhoneInfo {
                key: d.key.clone(),
                name: d.name.clone(),
                manufacturer: d.manufacturer.clone(),
                model: d.model.clone(),
                state: d.state,
                storages: if d.state == PhoneState::Ready {
                    d.storages
                        .iter()
                        .map(|s| {
                            let used = d.used(&s.key);
                            StorageInfo {
                                key: s.key.clone(),
                                description: s.description.clone(),
                                free_bytes: s.capacity.saturating_sub(used),
                                total_bytes: s.capacity,
                                read_only: false,
                                removable: s.removable,
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                },
            })
            .collect()
    }

    fn caps(&self, dev: &str) -> io::Result<PhoneCaps> {
        self.with(dev, |d| {
            d.check()?;
            Ok(PhoneCaps {
                mtime_on_create: !d.faults.ignore_mtime,
                can_set_mtime: !d.faults.ignore_mtime,
                arrival_order: false,
                max_file_size: Some(u64::from(u32::MAX) - 1),
            })
        })
    }

    fn storage(&self, dev: &str, storage: &str) -> io::Result<StorageInfo> {
        self.devices()
            .into_iter()
            .find(|d| d.key == dev)
            .ok_or_else(not_connected)?
            .storages
            .into_iter()
            .find(|s| s.key == storage)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such storage"))
    }

    fn list(&self, dev: &str, storage: &str, parent: Option<&str>) -> io::Result<Vec<ObjectInfo>> {
        self.with(dev, |d| {
            d.check()?;
            let parent = d.parent_ok(storage, parent)?;
            let mut v: Vec<(u32, &Obj)> = d
                .objects
                .iter()
                .filter(|(_, o)| o.storage == storage && o.parent == parent)
                .map(|(h, o)| (*h, o))
                .collect();
            match d.faults.listing {
                ListingOrder::Id => {}
                ListingOrder::Name => v.sort_by(|a, b| a.1.name.cmp(&b.1.name)),
                ListingOrder::NewestFirst => v.sort_by_key(|b| std::cmp::Reverse(b.1.added)),
                ListingOrder::Reversed => v.reverse(),
            }
            Ok(v.into_iter().map(|(h, o)| d.info(h, o)).collect())
        })
    }

    fn info(&self, dev: &str, id: &str) -> io::Result<ObjectInfo> {
        self.with(dev, |d| {
            d.check()?;
            let (h, o) = d.obj(id)?;
            Ok(d.info(h, o))
        })
    }

    fn create_folder(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
    ) -> io::Result<ObjectId> {
        self.with(dev, |d| {
            d.check()?;
            let parent = d.parent_ok(storage, parent)?;
            if d.objects.values().any(|o| {
                o.storage == storage && o.parent == parent && o.name.eq_ignore_ascii_case(name)
            }) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let h = d.new_object(Obj {
                storage: storage.to_string(),
                parent,
                name: name.to_string(),
                folder: true,
                data: Vec::new(),
                modified: SystemTime::now(),
                added: 0,
                complete: true,
            });
            Ok(format!("{h:08x}"))
        })
    }

    fn upload(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<Box<dyn Upload>> {
        let handle = self.with(dev, |d| {
            d.check()?;
            let parent = d.parent_ok(storage, parent)?;
            if d.objects.values().any(|o| {
                o.storage == storage && o.parent == parent && o.name.eq_ignore_ascii_case(name)
            }) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let cap = d.storage(storage)?.capacity;
            if d.used(storage) + size > cap {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "the phone's storage is full",
                ));
            }
            let modified = match modified {
                Some(t) if !d.faults.ignore_mtime && !d.faults.lie_about_mtime => t,
                _ => SystemTime::now(),
            };
            Ok(d.new_object(Obj {
                storage: storage.to_string(),
                parent,
                name: name.to_string(),
                folder: false,
                data: Vec::new(),
                modified,
                added: 0,
                complete: false,
            }))
        })?;
        Ok(Box::new(MockUpload {
            phone: self.clone(),
            dev: dev.to_string(),
            handle,
            size,
            written: 0,
            done: false,
        }))
    }

    fn read_at(&self, dev: &str, id: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.with(dev, |d| {
            d.check()?;
            let (_, o) = d.obj(id)?;
            if o.folder {
                return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
            }
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(o.data.len());
            let n = buf.len().min(o.data.len() - start);
            buf[..n].copy_from_slice(&o.data[start..start + n]);
            if let Some(pat) = &d.faults.corrupt_reads_of {
                // Flip the file's middle byte when it is read.
                let mid = o.data.len() / 2;
                if o.name.contains(pat.as_str()) && n > 0 && (start..start + n).contains(&mid) {
                    buf[mid - start] ^= 0x5A;
                }
            }
            Ok(n)
        })
    }

    fn delete(&self, dev: &str, id: &str) -> io::Result<()> {
        self.with(dev, |d| {
            d.check()?;
            let (h, o) = d.obj(id)?;
            if o.folder && d.objects.values().any(|c| c.parent == Some(h)) {
                return Err(io::Error::new(
                    io::ErrorKind::DirectoryNotEmpty,
                    "folder not empty",
                ));
            }
            d.objects.remove(&h);
            Ok(())
        })
    }

    fn set_modified(&self, dev: &str, id: &str, modified: SystemTime) -> io::Result<()> {
        self.with(dev, |d| {
            d.check()?;
            if d.faults.ignore_mtime {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the phone does not set dates",
                ));
            }
            let lie = d.faults.lie_about_mtime;
            let h = parse_id(id)?;
            let o = d
                .objects
                .get_mut(&h)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            if !lie {
                o.modified = modified;
            }
            Ok(())
        })
    }
}
