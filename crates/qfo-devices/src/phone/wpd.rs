//! Phones on Windows, through Windows Portable Devices (WPD).
//!
//! Windows reaches every MTP phone through WPD (it is what Explorer
//! uses), so QFO does too: no driver, no extra library, and the phone can
//! stay open in Explorer at the same time.
//!
//! WPD objects are COM objects that may only be used from the thread that
//! made them, so one worker thread owns all of them; [`WpdBackend`] sends
//! it jobs and waits for the answer. Phones are found by asking WPD for
//! its device list (polled, like USB drives); devices that are not MTP
//! (USB drives also appear in WPD) are skipped, and Apple devices are
//! listed as not supported.
//!
//! A file is sent with `CreateObjectWithPropertiesAndData` (its name,
//! size and modification date go with it) and written through the stream
//! WPD returns; abandoning it calls `Revert`, which makes WPD drop the
//! object. Reading uses the object's default resource stream.

use super::{
    local_offset_secs, not_connected, ObjectId, ObjectInfo, PhoneBackend, PhoneCaps, PhoneInfo,
    PhoneState, StorageInfo, Upload,
};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::{Interface, GUID, HSTRING, PWSTR};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, IStream, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{VT_DATE, VT_LPWSTR};

/// The most objects QFO lists in one folder.
const MAX_OBJECTS: usize = 500_000;
/// The largest piece read at once.
const MAX_READ: usize = 1024 * 1024;
/// Days between 1899-12-30 (OLE dates) and 1970-01-01.
const OLE_UNIX_DAYS: f64 = 25_569.0;

// ------------------------------------------------------------- errors

fn werr(e: windows::core::Error) -> io::Error {
    use io::ErrorKind as K;
    let hr = e.code().0 as u32;
    let kind = match hr {
        // E_WPD_DEVICE_IS_HUNG, ERROR_SEM_TIMEOUT
        0x802A_0006 | 0x8007_0079 => K::TimedOut,
        // E_NOTIMPL
        0x8000_4001 => K::Unsupported,
        h if h & 0xFFFF_0000 == 0x8007_0000 => match h & 0xFFFF {
            2 | 3 | 1168 => K::NotFound,
            5 | 19 => K::PermissionDenied,
            // ERROR_GEN_FAILURE (what an unplugged phone answers),
            // ERROR_NOT_READY, ERROR_DEVICE_NOT_CONNECTED, ERROR_NO_SUCH_DEVICE
            31 | 21 | 1167 | 433 => K::NotConnected,
            112 | 39 => K::StorageFull,
            170 | 4317 => K::ResourceBusy,
            50 => K::Unsupported,
            _ => K::Other,
        },
        _ => K::Other,
    };
    io::Error::new(kind, format!("Windows Portable Devices: 0x{hr:08X}"))
}

trait Wpd<T> {
    fn w(self) -> io::Result<T>;
}

impl<T> Wpd<T> for windows::core::Result<T> {
    fn w(self) -> io::Result<T> {
        self.map_err(werr)
    }
}

// ------------------------------------------------------------- helpers

/// Converts a string WPD allocated with `CoTaskMemAlloc`, and frees it.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is a NUL-terminated UTF-16 string WPD handed over; it
    // is read once, then freed with the allocator that made it.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn values() -> io::Result<IPortableDeviceValues> {
    // SAFETY: plain COM object creation on a COM-initialised thread.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER).w() }
}

fn keys(list: &[PROPERTYKEY]) -> io::Result<IPortableDeviceKeyCollection> {
    // SAFETY: plain COM object creation; the keys are copied in.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let k: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER).w()?;
        for key in list {
            k.Add(key).w()?;
        }
        Ok(k)
    }
}

fn get_string(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: `v` is a live values object; the result is freed by take_pwstr.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { v.GetStringValue(key).ok().map(take_pwstr) }
}

fn get_u64(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<u64> {
    // SAFETY: `v` is a live values object.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { v.GetUnsignedLargeIntegerValue(key).ok() }
}

fn get_u32(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<u32> {
    // SAFETY: `v` is a live values object.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { v.GetUnsignedIntegerValue(key).ok() }
}

fn get_guid(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<GUID> {
    // SAFETY: `v` is a live values object.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { v.GetGuidValue(key).ok() }
}

/// A date property (VT_DATE, local time) as a moment.
fn get_date(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<SystemTime> {
    // SAFETY: the variant is read according to its type tag, then cleared.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ole = unsafe {
        let mut pv = v.GetValue(key).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let d = (inner.vt == VT_DATE).then_some(inner.Anonymous.date);
        let _ = PropVariantClear(&mut pv);
        d?
    };
    from_ole_date(ole)
}

/// An OLE date (days since 1899-12-30, phone's local time) as a moment.
pub(crate) fn from_ole_date(ole: f64) -> Option<SystemTime> {
    if !ole.is_finite() {
        return None;
    }
    let local = ((ole - OLE_UNIX_DAYS) * 86_400.0).round();
    if !(-1e11..=1e11).contains(&local) {
        return None;
    }
    let local = local as i64;
    let utc = local - local_offset_secs(local);
    if utc >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(utc as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(utc.unsigned_abs()))
    }
}

/// A moment as an OLE date in local time (whole seconds).
pub(crate) fn to_ole_date(t: SystemTime) -> f64 {
    let utc = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let local = utc + local_offset_secs(utc);
    local as f64 / 86_400.0 + OLE_UNIX_DAYS
}

fn set_date(v: &IPortableDeviceValues, key: &PROPERTYKEY, t: SystemTime) -> io::Result<()> {
    let mut pv = PROPVARIANT::default();
    // SAFETY: a VT_DATE variant owns no memory; the union field written
    // matches the type tag.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let inner = &mut pv.Anonymous.Anonymous;
        inner.vt = VT_DATE;
        inner.Anonymous.date = to_ole_date(t);
        v.SetValue(key, &pv).w()
    }
}

/// A VT_LPWSTR variant (freed by `PropVariantClear`).
fn string_variant(s: &str) -> io::Result<PROPVARIANT> {
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    let mut pv = PROPVARIANT::default();
    // SAFETY: the buffer is allocated with CoTaskMemAlloc for exactly
    // `wide`, filled, and owned by the variant from then on.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let p = CoTaskMemAlloc(bytes) as *mut u16;
        if p.is_null() {
            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let inner = &mut pv.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = PWSTR(p);
    }
    Ok(pv)
}

/// The WPD format for a file name, from its MTP format code (WPD format
/// GUIDs carry the MTP code in their first 16 bits).
fn format_guid(name: &str) -> GUID {
    let code = super::ptp::format_for(name);
    GUID::from_u128((u128::from(code) << 112) | 0x0000_0000_ae6c_4804_98ba_c57b_4696_5fe7)
}

fn is_audio_name(name: &str) -> bool {
    let ext = super::kind_name(name)
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "mp3" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wav" | "wma" | "aif" | "aiff"
    )
}

// ------------------------------------------------------------- worker

struct Device {
    pnp_id: HSTRING,
    device: IPortableDevice,
    content: IPortableDeviceContent,
    props: IPortableDeviceProperties,
    info: PhoneInfo,
    /// Storage key -> WPD object id.
    storages: HashMap<String, String>,
}

struct Upload1 {
    dev: String,
    stream: IStream,
    left: u64,
}

struct ReadStream {
    dev: String,
    id: String,
    stream: IStream,
    pos: u64,
}

#[derive(Default)]
struct Worker {
    manager: Option<IPortableDeviceManager>,
    devices: HashMap<String, Device>,
    uploads: HashMap<u64, Upload1>,
    next_upload: u64,
    reading: Option<ReadStream>,
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

const CAPS: PhoneCaps = PhoneCaps {
    // The date goes with a new file; QFO checks after every file.
    mtime_on_create: true,
    can_set_mtime: false,
    arrival_order: true,
    max_file_size: Some(u32::MAX as u64 - 1),
    // WPD maps the original file name to MTP's ObjectFileName, which
    // Android lets a computer change.
    can_rename: true,
};

const OBJECT_KEYS: [PROPERTYKEY; 6] = [
    WPD_OBJECT_NAME,
    WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_CONTENT_TYPE,
    WPD_OBJECT_SIZE,
    WPD_OBJECT_DATE_MODIFIED,
    WPD_OBJECT_ID,
];

impl Worker {
    fn manager(&mut self) -> io::Result<IPortableDeviceManager> {
        if let Some(m) = &self.manager {
            return Ok(m.clone());
        }
        let m: IPortableDeviceManager =
            // SAFETY: plain COM object creation on this COM-initialised thread.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER).w()? };
        self.manager = Some(m.clone());
        Ok(m)
    }

    fn device_ids(&mut self) -> io::Result<Vec<HSTRING>> {
        let m = self.manager()?;
        // SAFETY: the two-call pattern of GetDevices: count, then fill a
        // buffer of that many; each returned string is freed.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let _ = m.RefreshDeviceList();
            let mut n = 0u32;
            m.GetDevices(std::ptr::null_mut(), &mut n).w()?;
            let mut ids = vec![PWSTR::null(); n.min(256) as usize];
            let mut got = ids.len() as u32;
            if got == 0 {
                return Ok(Vec::new());
            }
            m.GetDevices(ids.as_mut_ptr(), &mut got).w()?;
            Ok(ids
                .into_iter()
                .take(got as usize)
                .map(|p| HSTRING::from(take_pwstr(p)))
                .collect())
        }
    }

    fn open(pnp_id: &HSTRING) -> io::Result<(IPortableDevice, IPortableDeviceContent)> {
        let client = values()?;
        // SAFETY: COM calls on objects created here, with valid keys.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            client
                .SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("QFO"))
                .w()?;
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)
                .w()?;
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)
                .w()?;
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)
                .w()?;
            // GENERIC_READ | GENERIC_WRITE
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, 0xC000_0000)
                .w()?;
            // SECURITY_IMPERSONATION
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, 0x0002_0000)
                .w()?;
            let device: IPortableDevice =
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER).w()?;
            device.Open(pnp_id, &client).w()?;
            let content = device.Content().w()?;
            Ok((device, content))
        }
    }

    /// Reads a newly found device; `Err` carries a not-usable entry.
    fn connect(pnp_id: &HSTRING) -> Result<Option<Device>, Box<PhoneInfo>> {
        let fallback = |state| {
            Box::new(PhoneInfo {
                key: qfo_core::phonepath::device_key("", "", &pnp_id.to_string_lossy()),
                name: "Phone".into(),
                manufacturer: String::new(),
                model: String::new(),
                state,
                storages: Vec::new(),
            })
        };
        let (device, content) = match Self::open(pnp_id) {
            Ok(d) => d,
            Err(e) => {
                return Err(fallback(match e.kind() {
                    io::ErrorKind::PermissionDenied => PhoneState::NoAccess,
                    io::ErrorKind::ResourceBusy => PhoneState::Busy,
                    _ => PhoneState::Failed,
                }))
            }
        };
        // SAFETY: COM call on a live object.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let props = unsafe { content.Properties() }.map_err(|_| fallback(PhoneState::Failed))?;
        let wanted = keys(&[
            WPD_DEVICE_PROTOCOL,
            WPD_DEVICE_MANUFACTURER,
            WPD_DEVICE_MODEL,
            WPD_DEVICE_SERIAL_NUMBER,
            WPD_DEVICE_FRIENDLY_NAME,
        ])
        .map_err(|_| fallback(PhoneState::Failed))?;
        // SAFETY: COM call on live objects.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let v = unsafe { props.GetValues(WPD_DEVICE_OBJECT_ID, &wanted) }
            .map_err(|_| fallback(PhoneState::Failed))?;
        let protocol = get_string(&v, &WPD_DEVICE_PROTOCOL).unwrap_or_default();
        let maker = get_string(&v, &WPD_DEVICE_MANUFACTURER).unwrap_or_default();
        let model = get_string(&v, &WPD_DEVICE_MODEL).unwrap_or_default();
        let serial = get_string(&v, &WPD_DEVICE_SERIAL_NUMBER)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| pnp_id.to_string_lossy());
        let friendly = get_string(&v, &WPD_DEVICE_FRIENDLY_NAME);
        let proto = protocol.trim().to_ascii_uppercase();
        let is_mtp = proto.starts_with("MTP");
        let is_ptp = proto.starts_with("PTP");
        if !is_mtp && !is_ptp {
            // USB drives and other non-MTP devices.
            return Ok(None);
        }
        let key = qfo_core::phonepath::device_key(&maker, &model, &serial);
        let mut info = PhoneInfo {
            key,
            name: super::display_name(friendly.as_deref(), &maker, &model),
            manufacturer: qfo_core::naming::clean_line(&maker, 60),
            model: qfo_core::naming::clean_line(&model, 60),
            state: PhoneState::Locked,
            storages: Vec::new(),
        };
        if maker.to_ascii_lowercase().starts_with("apple") {
            info.state = PhoneState::Unsupported;
        } else if !is_mtp {
            // A camera.
            return Ok(None);
        }
        Ok(Some(Device {
            pnp_id: pnp_id.clone(),
            device,
            content,
            props,
            info,
            storages: HashMap::new(),
        }))
    }

    fn children(content: &IPortableDeviceContent, parent: &str) -> io::Result<Vec<String>> {
        let parent = HSTRING::from(parent);
        let mut out = Vec::new();
        // SAFETY: the enumerator fills at most `batch.len()` strings,
        // each freed by take_pwstr.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let e = content
                .EnumObjects(0, &parent, None::<&IPortableDeviceValues>)
                .w()?;
            loop {
                let mut batch = [PWSTR::null(); 64];
                let mut got = 0u32;
                let hr = e.Next(&mut batch, &mut got);
                let got = (got as usize).min(batch.len());
                for p in batch.iter().take(got) {
                    out.push(take_pwstr(*p));
                }
                hr.ok().w()?;
                if got < batch.len() || out.len() >= MAX_OBJECTS {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn storage_info(
        props: &IPortableDeviceProperties,
        id: &str,
    ) -> io::Result<Option<StorageInfo>> {
        let wanted = keys(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_FUNCTIONAL_OBJECT_CATEGORY,
            WPD_STORAGE_DESCRIPTION,
            WPD_OBJECT_NAME,
            WPD_STORAGE_CAPACITY,
            WPD_STORAGE_FREE_SPACE_IN_BYTES,
            WPD_STORAGE_ACCESS_CAPABILITY,
            WPD_STORAGE_TYPE,
        ])?;
        // SAFETY: COM call on live objects.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let v = unsafe { props.GetValues(&HSTRING::from(id), &wanted).w()? };
        if get_guid(&v, &WPD_OBJECT_CONTENT_TYPE) != Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT)
            || get_guid(&v, &WPD_FUNCTIONAL_OBJECT_CATEGORY)
                != Some(WPD_FUNCTIONAL_CATEGORY_STORAGE)
        {
            return Ok(None);
        }
        let description = get_string(&v, &WPD_STORAGE_DESCRIPTION)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| get_string(&v, &WPD_OBJECT_NAME))
            .unwrap_or_default();
        let total = get_u64(&v, &WPD_STORAGE_CAPACITY).unwrap_or(0);
        let free = get_u64(&v, &WPD_STORAGE_FREE_SPACE_IN_BYTES)
            .unwrap_or(0)
            .min(total);
        Ok(Some(StorageInfo {
            key: super::storage_key(id),
            description: qfo_core::naming::clean_line(description.trim(), 60),
            free_bytes: free,
            total_bytes: total,
            // WPD_STORAGE_ACCESS_CAPABILITY_READWRITE is 0.
            read_only: get_u32(&v, &WPD_STORAGE_ACCESS_CAPABILITY).is_some_and(|a| a != 0),
            // WPD_STORAGE_TYPE_REMOVABLE_RAM is 4 (an SD card).
            removable: get_u32(&v, &WPD_STORAGE_TYPE) == Some(4),
        }))
    }

    fn refresh(dev: &mut Device) -> io::Result<()> {
        if dev.info.state == PhoneState::Unsupported {
            return Ok(());
        }
        let ids = Self::children(&dev.content, "DEVICE")?;
        let mut storages = Vec::new();
        let mut map = HashMap::new();
        for id in ids.into_iter().take(16) {
            if let Ok(Some(s)) = Self::storage_info(&dev.props, &id) {
                map.insert(s.key.clone(), id);
                storages.push(s);
            }
        }
        dev.info.state = if storages.is_empty() {
            PhoneState::Locked
        } else {
            PhoneState::Ready
        };
        dev.info.storages = storages;
        dev.storages = map;
        Ok(())
    }

    fn devices(&mut self) -> Vec<PhoneInfo> {
        let Ok(ids) = self.device_ids() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut present = Vec::new();
        for pnp in ids {
            let known = self
                .devices
                .iter()
                .find(|(_, d)| d.pnp_id == pnp)
                .map(|(k, _)| k.clone());
            let key = match known {
                Some(k) => k,
                None => match Self::connect(&pnp) {
                    Ok(Some(d)) => {
                        let k = d.info.key.clone();
                        self.devices.insert(k.clone(), d);
                        k
                    }
                    Ok(None) => continue,
                    Err(info) => {
                        present.push(info.key.clone());
                        out.push(*info);
                        continue;
                    }
                },
            };
            if let Some(d) = self.devices.get_mut(&key) {
                if Self::refresh(d).is_err() {
                    d.info.state = PhoneState::Failed;
                    d.info.storages.clear();
                }
                out.push(d.info.clone());
            }
            present.push(key);
        }
        // Unplugged: close.
        let gone: Vec<String> = self
            .devices
            .keys()
            .filter(|k| !present.contains(k))
            .cloned()
            .collect();
        for k in gone {
            self.forget(&k);
        }
        out
    }

    fn forget(&mut self, key: &str) {
        if let Some(d) = self.devices.remove(key) {
            self.uploads.retain(|_, u| u.dev != key);
            if self.reading.as_ref().is_some_and(|r| r.dev == key) {
                self.reading = None;
            }
            // SAFETY: closing a device this worker opened.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let _ = unsafe { d.device.Close() };
        }
    }

    fn dev(&self, key: &str) -> io::Result<&Device> {
        self.devices.get(key).ok_or_else(not_connected)
    }

    /// The WPD object id of a storage's top folder.
    fn storage_object(&self, key: &str, storage: &str) -> io::Result<String> {
        self.dev(key)?
            .storages
            .get(storage)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "storage not available"))
    }

    fn object(props: &IPortableDeviceProperties, id: &str) -> io::Result<ObjectInfo> {
        let wanted = keys(&OBJECT_KEYS)?;
        // SAFETY: COM call on live objects.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let v = unsafe { props.GetValues(&HSTRING::from(id), &wanted).w()? };
        let name = get_string(&v, &WPD_OBJECT_ORIGINAL_FILE_NAME)
            .filter(|n| !n.is_empty())
            .or_else(|| get_string(&v, &WPD_OBJECT_NAME))
            .unwrap_or_default();
        let kind = get_guid(&v, &WPD_OBJECT_CONTENT_TYPE);
        let is_folder = kind == Some(WPD_CONTENT_TYPE_FOLDER)
            || kind == Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT);
        Ok(ObjectInfo {
            id: id.to_string(),
            name,
            is_folder,
            size: if is_folder {
                0
            } else {
                get_u64(&v, &WPD_OBJECT_SIZE).unwrap_or(0)
            },
            modified: get_date(&v, &WPD_OBJECT_DATE_MODIFIED),
        })
    }

    fn fail(&mut self, key: &str, e: io::Error) -> io::Error {
        if matches!(
            e.kind(),
            io::ErrorKind::NotConnected | io::ErrorKind::TimedOut
        ) {
            self.forget(key);
        }
        e
    }

    fn upload(
        &mut self,
        key: &str,
        parent: &str,
        name: &str,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<u64> {
        let d = self.dev(key)?;
        let v = values()?;
        // SAFETY: COM calls on live objects with valid keys and strings;
        // the out pointers are locals.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let stream = unsafe {
            v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))
                .w()?;
            v.SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from(name))
                .w()?;
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name))
                .w()?;
            v.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size).w()?;
            let kind = if is_audio_name(name) {
                WPD_CONTENT_TYPE_AUDIO
            } else {
                WPD_CONTENT_TYPE_GENERIC_FILE
            };
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &kind).w()?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &format_guid(name)).w()?;
            if let Some(t) = modified {
                set_date(&v, &WPD_OBJECT_DATE_MODIFIED, t)?;
            }
            let mut stream: Option<IStream> = None;
            let mut optimal = 0u32;
            let mut cookie = PWSTR::null();
            d.content
                .CreateObjectWithPropertiesAndData(&v, &mut stream, &mut optimal, &mut cookie)
                .w()?;
            let _ = take_pwstr(cookie);
            stream.ok_or_else(|| io::Error::other("no stream for the new file"))?
        };
        self.next_upload += 1;
        let n = self.next_upload;
        self.uploads.insert(
            n,
            Upload1 {
                dev: key.to_string(),
                stream,
                left: size,
            },
        );
        Ok(n)
    }

    fn write(&mut self, n: u64, data: &[u8]) -> io::Result<()> {
        let up = self.uploads.get_mut(&n).ok_or_else(not_connected)?;
        if data.len() as u64 > up.left {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more data than announced",
            ));
        }
        let mut done = 0usize;
        while done < data.len() {
            let chunk = &data[done..];
            let len = chunk.len().min(u32::MAX as usize) as u32;
            let mut wrote = 0u32;
            // SAFETY: `chunk` is valid for `len` bytes; `wrote` is a local.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let hr = unsafe {
                up.stream
                    .Write(chunk.as_ptr().cast(), len, Some(&mut wrote))
            };
            if let Err(e) = hr.ok() {
                let dev = up.dev.clone();
                self.abandon(n);
                return Err(self.fail(&dev, werr(e)));
            }
            if wrote == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero));
            }
            done += wrote as usize;
        }
        up.left -= data.len() as u64;
        Ok(())
    }

    fn finish(&mut self, n: u64) -> io::Result<ObjectId> {
        let up = self.uploads.remove(&n).ok_or_else(not_connected)?;
        if up.left != 0 {
            // SAFETY: reverting a stream this worker owns.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let _ = unsafe { up.stream.Revert() };
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "less data than announced",
            ));
        }
        // SAFETY: committing a stream this worker owns, then asking the
        // WPD data stream for the new object's id (freed by take_pwstr).
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let r = unsafe {
            up.stream.Commit(STGC_DEFAULT).w().and_then(|()| {
                let ds: IPortableDeviceDataStream = up.stream.cast().w()?;
                Ok(take_pwstr(ds.GetObjectID().w()?))
            })
        };
        r.map_err(|e| self.fail(&up.dev, e))
    }

    fn abandon(&mut self, n: u64) {
        if let Some(up) = self.uploads.remove(&n) {
            // SAFETY: reverting a stream this worker owns; WPD then drops
            // the object being created.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let _ = unsafe { up.stream.Revert() };
        }
    }

    fn read_at(&mut self, key: &str, id: &str, offset: u64, want: usize) -> io::Result<Vec<u8>> {
        let reuse = self
            .reading
            .as_ref()
            .is_some_and(|r| r.dev == key && r.id == id && r.pos <= offset);
        if !reuse {
            self.reading = None;
            let d = self.dev(key)?;
            // SAFETY: COM call on a live object.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let res = unsafe { d.content.Transfer() }.w();
            let res = match res {
                Ok(r) => r,
                Err(e) => return Err(self.fail(key, e)),
            };
            let mut stream: Option<IStream> = None;
            let mut optimal = 0u32;
            // SAFETY: COM call on a live object; out pointers are locals.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let r = unsafe {
                res.GetStream(
                    &HSTRING::from(id),
                    &WPD_RESOURCE_DEFAULT,
                    STGM_READ.0,
                    &mut optimal,
                    &mut stream,
                )
            };
            if let Err(e) = r {
                return Err(self.fail(key, werr(e)));
            }
            let stream = stream.ok_or_else(|| io::Error::other("no stream"))?;
            self.reading = Some(ReadStream {
                dev: key.to_string(),
                id: id.to_string(),
                stream,
                pos: 0,
            });
        }
        let want = want.min(MAX_READ);
        let mut buf = vec![0u8; want.max(64 * 1024)];
        let Some(r) = self.reading.as_mut() else {
            return Err(not_connected());
        };
        // MTP streams cannot seek: skip forward by reading.
        while r.pos < offset {
            let n = ((offset - r.pos) as usize).min(buf.len());
            let got = Self::read_some(&r.stream, &mut buf[..n])?;
            if got == 0 {
                return Ok(Vec::new());
            }
            r.pos += got as u64;
        }
        let mut filled = 0usize;
        while filled < want {
            let got = match Self::read_some(&r.stream, &mut buf[filled..want]) {
                Ok(g) => g,
                Err(e) => {
                    self.reading = None;
                    return Err(self.fail(key, e));
                }
            };
            if got == 0 {
                break;
            }
            filled += got;
        }
        r.pos += filled as u64;
        buf.truncate(filled);
        Ok(buf)
    }

    fn read_some(stream: &IStream, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0u32;
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: `buf` is valid for `len` bytes; `got` is a local.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), len, Some(&mut got)) };
        hr.ok().w()?;
        Ok((got as usize).min(buf.len()))
    }

    fn delete(&mut self, key: &str, id: &str) -> io::Result<()> {
        if self.reading.as_ref().is_some_and(|r| r.id == id) {
            self.reading = None;
        }
        let d = self.dev(key)?;
        let mut pv = string_variant(id)?;
        // SAFETY: COM calls on live objects; the variant is copied in by
        // Add and cleared here.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let r = unsafe {
            let list: io::Result<IPortableDevicePropVariantCollection> = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .w();
            let r = list.and_then(|l| {
                l.Add(&pv).w()?;
                d.content
                    .Delete(
                        PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32,
                        &l,
                        std::ptr::null_mut(),
                    )
                    .w()
            });
            let _ = PropVariantClear(&mut pv);
            r
        };
        r.map_err(|e| self.fail(key, e))
    }

    fn create_folder(&mut self, key: &str, parent: &str, name: &str) -> io::Result<ObjectId> {
        let d = self.dev(key)?;
        let v = values()?;
        // SAFETY: COM calls on live objects; the new id is freed by
        // take_pwstr.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let r = unsafe {
            v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))
                .w()?;
            v.SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from(name))
                .w()?;
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name))
                .w()?;
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)
                .w()?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY)
                .w()?;
            let mut id = PWSTR::null();
            d.content
                .CreateObjectWithPropertiesOnly(&v, &mut id)
                .w()
                .map(|()| take_pwstr(id))
        };
        r.map_err(|e| self.fail(key, e))
    }

    fn rename(&mut self, key: &str, id: &str, name: &str) -> io::Result<()> {
        let d = self.dev(key)?;
        let v = values()?;
        // SAFETY: COM calls on live objects with a valid key and string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let results = unsafe {
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name))
                .w()?;
            d.props.SetValues(&HSTRING::from(id), &v).w()?
        };
        // SAFETY: reading a result from a live values object.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let hr = unsafe { results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) };
        match hr {
            Ok(h) if h.is_err() => Err(io::Error::other("the phone refused the new name")),
            _ => Ok(()),
        }
    }

    fn set_modified(&mut self, key: &str, id: &str, t: SystemTime) -> io::Result<()> {
        let d = self.dev(key)?;
        let v = values()?;
        set_date(&v, &WPD_OBJECT_DATE_MODIFIED, t)?;
        // SAFETY: COM calls on live objects.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let results = unsafe { d.props.SetValues(&HSTRING::from(id), &v).w()? };
        // Each property carries its own result.
        // SAFETY: reading a result from a live values object.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let hr = unsafe { results.GetErrorValue(&WPD_OBJECT_DATE_MODIFIED) };
        match hr {
            Ok(h) if h.is_err() => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the phone does not change file dates",
            )),
            _ => Ok(()),
        }
    }
}

// ------------------------------------------------------------- backend

/// How long QFO waits for one WPD call before it treats the phone as
/// hung (R-M5).
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The way to the worker thread.
#[derive(Clone)]
struct Link {
    jobs: mpsc::Sender<Job>,
    /// Set while the worker is stuck in a call that timed out: calls fail
    /// at once instead of queueing behind it.
    hung: Arc<AtomicBool>,
}

impl Link {
    /// Runs `f` on the worker thread and waits for its answer, at most
    /// [`CALL_TIMEOUT`].
    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Worker) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        if self.hung.load(Ordering::SeqCst) {
            return Err(stopped_answering());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.jobs
            .send(Box::new(move |w| {
                let _ = tx.send(f(w));
            }))
            .map_err(|_| not_connected())?;
        match rx.recv_timeout(CALL_TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Once the stuck call returns, the worker reaches this
                // job and calls go through again.
                if !self.hung.swap(true, Ordering::SeqCst) {
                    let hung = Arc::clone(&self.hung);
                    let _ = self.jobs.send(Box::new(move |_| {
                        hung.store(false, Ordering::SeqCst);
                    }));
                }
                Err(stopped_answering())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(not_connected()),
        }
    }
}

fn stopped_answering() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the phone stopped answering")
}

/// The WPD backend for Windows.
pub struct WpdBackend {
    link: Link,
}

impl Default for WpdBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WpdBackend {
    pub fn new() -> WpdBackend {
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("qfo-wpd".into())
            .spawn(move || {
                // SAFETY: initialises COM for this thread only.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if hr.is_err() {
                    return;
                }
                let mut w = Worker::default();
                while let Ok(job) = rx.recv() {
                    job(&mut w);
                }
            });
        WpdBackend {
            link: Link {
                jobs: tx,
                hung: Arc::default(),
            },
        }
    }

    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Worker) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        self.link.call(f)
    }
}

struct WpdUpload {
    link: Link,
    n: u64,
    done: bool,
}

impl WpdUpload {
    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Worker) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        self.link.call(f)
    }
}

impl Upload for WpdUpload {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let n = self.n;
        let data = data.to_vec();
        self.call(move |w| w.write(n, &data))
    }

    fn finish(mut self: Box<Self>) -> io::Result<ObjectId> {
        let n = self.n;
        self.done = true;
        self.call(move |w| w.finish(n))
    }

    fn id(&self) -> Option<ObjectId> {
        None
    }
}

impl Drop for WpdUpload {
    fn drop(&mut self) {
        if !self.done {
            let n = self.n;
            let _ = self.call(move |w| {
                w.abandon(n);
                Ok(())
            });
        }
    }
}

fn parent_object(w: &Worker, dev: &str, storage: &str, parent: Option<&str>) -> io::Result<String> {
    match parent {
        Some(p) => Ok(p.to_string()),
        None => w.storage_object(dev, storage),
    }
}

impl PhoneBackend for WpdBackend {
    fn devices(&self) -> Vec<PhoneInfo> {
        self.call(|w| Ok(w.devices())).unwrap_or_default()
    }

    fn caps(&self, dev: &str) -> io::Result<PhoneCaps> {
        let dev = dev.to_string();
        self.call(move |w| w.dev(&dev).map(|_| CAPS))
    }

    fn storage(&self, dev: &str, storage: &str) -> io::Result<StorageInfo> {
        let (dev, storage) = (dev.to_string(), storage.to_string());
        self.call(move |w| {
            let id = w.storage_object(&dev, &storage)?;
            let d = w.dev(&dev)?;
            match Worker::storage_info(&d.props, &id) {
                Ok(Some(s)) => Ok(s),
                Ok(None) => Err(io::Error::from(io::ErrorKind::NotFound)),
                Err(e) => Err(w.fail(&dev, e)),
            }
        })
    }

    fn list(&self, dev: &str, storage: &str, parent: Option<&str>) -> io::Result<Vec<ObjectInfo>> {
        let (dev, storage) = (dev.to_string(), storage.to_string());
        let parent = parent.map(str::to_string);
        self.call(move |w| {
            let p = parent_object(w, &dev, &storage, parent.as_deref())?;
            let d = w.dev(&dev)?;
            let r = Worker::children(&d.content, &p).and_then(|ids| {
                let mut out = Vec::with_capacity(ids.len());
                for id in ids {
                    match Worker::object(&d.props, &id) {
                        Ok(o) => out.push(o),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(out)
            });
            r.map_err(|e| w.fail(&dev, e))
        })
    }

    fn info(&self, dev: &str, id: &str) -> io::Result<ObjectInfo> {
        let (dev, id) = (dev.to_string(), id.to_string());
        self.call(move |w| {
            let d = w.dev(&dev)?;
            Worker::object(&d.props, &id).map_err(|e| w.fail(&dev, e))
        })
    }

    fn create_folder(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
    ) -> io::Result<ObjectId> {
        let (dev, storage, name) = (dev.to_string(), storage.to_string(), name.to_string());
        let parent = parent.map(str::to_string);
        self.call(move |w| {
            let p = parent_object(w, &dev, &storage, parent.as_deref())?;
            w.create_folder(&dev, &p, &name)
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
        if size > CAPS.max_file_size.unwrap_or(u64::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file too large",
            ));
        }
        let (dev, storage, name) = (dev.to_string(), storage.to_string(), name.to_string());
        let parent = parent.map(str::to_string);
        let n = self.call(move |w| {
            let p = parent_object(w, &dev, &storage, parent.as_deref())?;
            w.upload(&dev, &p, &name, size, modified)
                .map_err(|e| w.fail(&dev, e))
        })?;
        Ok(Box::new(WpdUpload {
            link: self.link.clone(),
            n,
            done: false,
        }))
    }

    fn read_at(&self, dev: &str, id: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let (dev, id) = (dev.to_string(), id.to_string());
        let want = buf.len();
        let data = self.call(move |w| w.read_at(&dev, &id, offset, want))?;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }

    fn delete(&self, dev: &str, id: &str) -> io::Result<()> {
        let (dev, id) = (dev.to_string(), id.to_string());
        self.call(move |w| w.delete(&dev, &id))
    }

    fn set_modified(&self, dev: &str, id: &str, modified: SystemTime) -> io::Result<()> {
        let (dev, id) = (dev.to_string(), id.to_string());
        self.call(move |w| w.set_modified(&dev, &id, modified))
    }

    fn rename(&self, dev: &str, id: &str, name: &str) -> io::Result<()> {
        let (dev, id, name) = (dev.to_string(), id.to_string(), name.to_string());
        self.call(move |w| w.rename(&dev, &id, &name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_guids_carry_the_mtp_code() {
        assert_eq!(format_guid("a.mp3"), WPD_OBJECT_FORMAT_MP3);
        assert_eq!(format_guid("a.flac"), WPD_OBJECT_FORMAT_FLAC);
    }

    #[test]
    fn ole_dates_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(from_ole_date(to_ole_date(t)), Some(t));
        assert_eq!(from_ole_date(f64::NAN), None);
        assert_eq!(from_ole_date(1e300), None);
    }
}
