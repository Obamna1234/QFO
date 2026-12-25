//! Phones and players reached over MTP (Media Transfer Protocol).
//!
//! Everything QFO does with a phone goes through the small [`PhoneBackend`]
//! trait:
//!
//! - Windows: the Windows Portable Devices API ([`wpd`]), which Windows uses
//!   for every MTP device (Explorer shows phones through it).
//! - macOS and Linux: QFO's own minimal MTP client ([`ptp`] for the
//!   protocol, `usb` for the transport) on top of `nusb`, a pure-Rust USB
//!   library. No libmtp, no libusb, no C code. See `docs/DEVICES.md` for why.
//! - Tests: [`mock::MockPhone`], an in-memory phone with fault injection.
//!
//! On top of a backend, [`fs::PhoneFs`] makes a phone a transfer
//! destination (`qfo_core::destfs::DestFs`) and source
//! (`qfo_core::srcfile::SourceFs`), using phone paths
//! (`qfo_core::phonepath`).
//!
//! Nothing here opens a network socket: device lists come from the
//! operating system's USB device list (sysfs, IOKit, WPD), polled every
//! couple of seconds. (nusb's hot-plug watcher is not used: on Linux it
//! opens a netlink socket.)

pub mod fs;
pub mod mock;
pub mod ptp;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod usb;
#[cfg(windows)]
pub mod wpd;

use serde::Serialize;
use std::io;
use std::time::SystemTime;

/// A backend's id for an object (file or folder) on a phone: an MTP object
/// handle (in hex) or a WPD object id. Opaque outside the backend.
pub type ObjectId = String;

/// Whether a phone can be used, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneState {
    /// Connected, unlocked, in file transfer mode: storages are visible.
    Ready,
    /// Another program holds the phone (a file manager, gvfs, KIO,
    /// Android File Transfer, Smart Switch...).
    Busy,
    /// No storage is visible: the phone is locked, or not set to
    /// "File transfer".
    Locked,
    /// The operating system did not let QFO open the phone.
    NoAccess,
    /// A device QFO cannot use (an iPhone or iPad).
    Unsupported,
    /// Something else went wrong talking to the phone.
    Failed,
}

impl PhoneState {
    /// The error code shown with this state (none when ready).
    pub fn code(self) -> Option<&'static str> {
        match self {
            PhoneState::Ready => None,
            PhoneState::Busy => Some("QFO-E120"),
            PhoneState::Locked => Some("QFO-E121"),
            PhoneState::NoAccess => Some("QFO-E107"),
            PhoneState::Unsupported => Some("QFO-E123"),
            PhoneState::Failed => Some("QFO-E199"),
        }
    }

    /// What is wrong, in plain words, for this platform.
    pub fn message(self) -> &'static str {
        match self {
            PhoneState::Ready => "Ready",
            PhoneState::Busy => {
                if cfg!(target_os = "macos") {
                    "Another program is using the phone (Android File Transfer, Smart Switch or Image Capture)."
                } else {
                    "Another program is using the phone."
                }
            }
            PhoneState::Locked => "The phone is locked or not set to File transfer.",
            PhoneState::NoAccess => "QFO is not allowed to open the phone.",
            PhoneState::Unsupported => "iPhone isn't supported.",
            PhoneState::Failed => "The phone did not answer.",
        }
    }

    /// What the user can do about it.
    pub fn fix(self) -> &'static str {
        match self {
            PhoneState::Ready => "",
            PhoneState::Busy => {
                if cfg!(target_os = "macos") {
                    "Quit Android File Transfer, Smart Switch or Image Capture, then try again."
                } else if cfg!(windows) {
                    "Close any program showing the phone (a photo importer, the phone maker's app), then try again."
                } else {
                    "Close the file manager window showing it, or unmount it, then try again."
                }
            }
            PhoneState::Locked => {
                "Unlock the phone, pull down its notifications, tap the USB notification and choose \"File transfer\"."
            }
            PhoneState::NoAccess => {
                if cfg!(target_os = "linux") {
                    "Your system needs the MTP device rules (the libmtp or gvfs package installs them). See docs/DEVICES.md."
                } else {
                    "Unplug the phone and plug it in again, then allow access on the phone if it asks."
                }
            }
            PhoneState::Unsupported => {
                "iPhones and iPads do not let other programs copy music onto them over USB: only Apple's Music app or Finder can."
            }
            PhoneState::Failed => "Unplug the phone and plug it in again.",
        }
    }
}

/// One storage of a phone (internal storage, SD card).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageInfo {
    /// The key used in phone paths (`qfo_core::phonepath`).
    pub key: String,
    /// The phone's own name for it ("Internal storage", "SD card").
    pub description: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub read_only: bool,
    pub removable: bool,
}

/// A phone as the backend sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneInfo {
    /// The device key (`qfo_core::phonepath::device_key`): never the
    /// serial number itself.
    pub key: String,
    /// A display name ("Galaxy S24").
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub state: PhoneState,
    /// Empty unless the phone is ready.
    pub storages: Vec<StorageInfo>,
}

/// The size of a file whose size the phone did not say.
pub const UNKNOWN_SIZE: u64 = u64::MAX;

/// Whether a reported size cannot be trusted: unknown, or 0xFFFFFFFF,
/// which MTP's 32-bit size field uses for "4 GB or more" (R-M2).
pub fn size_unknown(size: u64) -> bool {
    size == UNKNOWN_SIZE || size == u64::from(u32::MAX)
}

/// A file or folder on a phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub id: ObjectId,
    /// The name as the phone reports it (untrusted: may be anything).
    pub name: String,
    pub is_folder: bool,
    /// The size in bytes ([`UNKNOWN_SIZE`] if the phone did not say).
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// What a phone can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneCaps {
    /// A date sent with a new file becomes its modification date.
    pub mtime_on_create: bool,
    /// The modification date of an existing file can be changed.
    pub can_set_mtime: bool,
    /// The phone records when each file arrived (its media index):
    /// files are written at least a second apart.
    pub arrival_order: bool,
    /// The largest file that can be sent, if limited.
    pub max_file_size: Option<u64>,
    /// A file can be renamed (MTP's ObjectFileName property; WPD's
    /// original file name). Without it a file on the phone is never
    /// replaced: Replace keeps both.
    pub can_rename: bool,
}

/// A file being sent. Dropping it without [`Upload::finish`] abandons the
/// file: the backend deletes what was sent (if the phone is still there).
pub trait Upload: Send {
    /// Sends the next piece. The pieces must add up to the size given
    /// when the upload began.
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Completes the file once every byte is sent.
    fn finish(self: Box<Self>) -> io::Result<ObjectId>;
    /// The new object's id, once the phone has assigned one.
    fn id(&self) -> Option<ObjectId>;
}

/// The phone operations QFO needs. `dev` is a device key, `storage` a
/// storage key; `parent: None` means the storage's top folder.
pub trait PhoneBackend: Send + Sync {
    /// The phones connected now (also those that cannot be used, with
    /// their [`PhoneState`]).
    fn devices(&self) -> Vec<PhoneInfo>;
    fn caps(&self, dev: &str) -> io::Result<PhoneCaps>;
    /// One storage, with its current free space.
    fn storage(&self, dev: &str, storage: &str) -> io::Result<StorageInfo>;
    /// The files and folders directly inside a folder.
    fn list(&self, dev: &str, storage: &str, parent: Option<&str>) -> io::Result<Vec<ObjectInfo>>;
    fn info(&self, dev: &str, id: &str) -> io::Result<ObjectInfo>;
    fn create_folder(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
    ) -> io::Result<ObjectId>;
    /// Starts sending a file of exactly `size` bytes.
    fn upload(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<Box<dyn Upload>>;
    /// Reads up to `buf.len()` bytes of a file from `offset`; 0 at the end.
    fn read_at(&self, dev: &str, id: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
    fn delete(&self, dev: &str, id: &str) -> io::Result<()>;
    /// Changes a file's modification date (if [`PhoneCaps::can_set_mtime`]).
    fn set_modified(&self, dev: &str, id: &str, modified: SystemTime) -> io::Result<()>;
    /// Renames a file in its folder (if [`PhoneCaps::can_rename`]).
    fn rename(&self, dev: &str, id: &str, name: &str) -> io::Result<()>;
    /// Keeps the phone open until the returned value is dropped (a
    /// transfer). Backends that close an unused phone (QFO's own MTP client)
    /// honour it.
    fn hold(&self, _dev: &str) -> Box<dyn std::any::Any + Send + Sync> {
        Box::new(())
    }
}

/// The name that says what kind of file a new file is: a temporary
/// `x.mp3.qfo-part` is an MP3, so the phone files it as music.
pub fn kind_name(name: &str) -> &str {
    name.strip_suffix(qfo_core::plan::PART_SUFFIX)
        .unwrap_or(name)
}

/// The offset of local time from UTC (seconds east) at the instant
/// `utc_secs` (seconds since 1970): phones exchange dates in local time.
pub fn local_offset_secs(utc_secs: i64) -> i64 {
    #[cfg(unix)]
    {
        let t = utc_secs as libc::time_t;
        // SAFETY: localtime_r writes only into `tm`, a zeroed local.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: valid pointers to a time_t and a tm.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
        if ok {
            return tm.tm_gmtoff as i64;
        }
        0
    }
    #[cfg(windows)]
    {
        windows_offset_secs(utc_secs).unwrap_or(0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = utc_secs;
        0
    }
}

/// Seconds between 1601-01-01 (Windows file times) and 1970-01-01.
const FILETIME_EPOCH_SECS: i64 = 11_644_473_600;

/// `utc_secs` (seconds since 1970) as a Windows file time (100 ns ticks
/// since 1601), if it fits.
#[cfg_attr(not(windows), allow(dead_code))]
fn to_filetime(utc_secs: i64) -> Option<u64> {
    u64::try_from(utc_secs.checked_add(FILETIME_EPOCH_SECS)?)
        .ok()?
        .checked_mul(10_000_000)
}

/// The seconds since 1970 of a Windows file time.
#[cfg_attr(not(windows), allow(dead_code))]
fn from_filetime(ticks: u64) -> i64 {
    (ticks / 10_000_000) as i64 - FILETIME_EPOCH_SECS
}

/// The offset of local time at `utc_secs`, by the time zone's rules for
/// that date and year (R-L2: summer and winter dates differ, whatever the
/// date today).
#[cfg(windows)]
fn windows_offset_secs(utc_secs: i64) -> Option<i64> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, GetDynamicTimeZoneInformation, SystemTimeToFileTime,
        SystemTimeToTzSpecificLocalTimeEx, DYNAMIC_TIME_ZONE_INFORMATION,
    };
    let ticks = to_filetime(utc_secs)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut tz = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: valid pointers to owned structures for the duration of the
    // calls; each call only writes its out structure.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc) != 0
            && GetDynamicTimeZoneInformation(&mut tz) != u32::MAX
            && SystemTimeToTzSpecificLocalTimeEx(&tz, &utc, &mut local) != 0
    };
    if !ok {
        return None;
    }
    let mut lft = FILETIME::default();
    // SAFETY: valid pointers to owned structures; writes only `lft`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { SystemTimeToFileTime(&local, &mut lft) } == 0 {
        return None;
    }
    let lticks = (u64::from(lft.dwHighDateTime) << 32) | u64::from(lft.dwLowDateTime);
    // Whole seconds: SYSTEMTIME keeps milliseconds, the input has none.
    Some(from_filetime(lticks) - utc_secs)
}

/// "The phone is not connected (any more)".
pub fn not_connected() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the phone is not connected")
}

/// USB vendor id of Apple.
pub const APPLE_VENDOR_ID: u16 = 0x05AC;

/// Whether a USB device is an iPhone, iPad or iPod touch: an Apple device
/// with a still-image (PTP) interface, which Apple's keyboards, mice,
/// displays and adapters do not have.
pub fn is_apple_mobile(vendor_id: u16, interface_classes: &[u8]) -> bool {
    vendor_id == APPLE_VENDOR_ID && interface_classes.contains(&6)
}

/// Whether a USB interface is MTP: the still-image class (6/1/1, PTP,
/// which MTP extends) or a vendor-specific interface the device names
/// "MTP" (what Android uses).
pub fn is_mtp_interface(class: u8, subclass: u8, protocol: u8, name: Option<&str>) -> bool {
    (class == 6 && subclass == 1 && protocol == 1)
        || (class == 0xFF && name.is_some_and(|n| n.trim().eq_ignore_ascii_case("MTP")))
}

/// A short display name for a phone: its own friendly name if it has one,
/// else maker and model. Cleaned for display (no control or bidi
/// characters, at most 60 characters).
pub fn display_name(friendly: Option<&str>, manufacturer: &str, model: &str) -> String {
    let clean = |s: &str| {
        qfo_core::naming::clean_line(s.trim(), 60)
            .trim()
            .to_string()
    };
    if let Some(f) = friendly.map(clean).filter(|f| !f.is_empty()) {
        return f;
    }
    let model = clean(model);
    let maker = clean(manufacturer);
    let name = if model.to_lowercase().starts_with(&maker.to_lowercase()) || maker.is_empty() {
        model
    } else {
        format!("{} {model}", capitalise(&maker))
    };
    if name.trim().is_empty() {
        "Phone".to_string()
    } else {
        qfo_core::naming::clean_line(name.trim(), 60)
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A storage key from a backend's own storage id: kept if it is already a
/// valid key, otherwise hashed into one.
pub fn storage_key(raw: &str) -> String {
    if qfo_core::phonepath::is_storage_key(raw) {
        raw.to_string()
    } else {
        format!("h{}", &blake3::hash(raw.as_bytes()).to_hex()[..16])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-L2: Windows works out the offset from a file time of the date
    /// itself; the conversions are exact.
    #[test]
    fn file_times_convert_both_ways() {
        assert_eq!(to_filetime(0), Some(116_444_736_000_000_000));
        assert_eq!(from_filetime(116_444_736_000_000_000), 0);
        for secs in [0, 1_700_000_000, 1_720_000_000, -FILETIME_EPOCH_SECS] {
            assert_eq!(from_filetime(to_filetime(secs).unwrap()), secs);
        }
        assert_eq!(to_filetime(-FILETIME_EPOCH_SECS - 1), None);
        assert_eq!(to_filetime(i64::MAX), None);
    }

    /// R-L2: the offset is the one for the date asked about (winter and
    /// summer), whole quarter hours within a day.
    #[test]
    fn local_offsets_are_for_the_date() {
        // 15 January and 15 July 2024, noon UTC.
        for secs in [1_705_320_000, 1_721_044_800] {
            let o = local_offset_secs(secs);
            assert!(o.abs() <= 14 * 3600 && o % 900 == 0, "{o}");
        }
    }

    #[test]
    fn apple_mobile_devices_are_recognised() {
        assert!(is_apple_mobile(0x05AC, &[6, 0xFF]));
        assert!(!is_apple_mobile(0x05AC, &[3])); // a keyboard
        assert!(!is_apple_mobile(0x04E8, &[6]));
    }

    #[test]
    fn mtp_interfaces_are_recognised() {
        assert!(is_mtp_interface(6, 1, 1, None));
        assert!(is_mtp_interface(0xFF, 0xFF, 0, Some("MTP")));
        assert!(is_mtp_interface(0xFF, 0xFF, 0, Some(" mtp ")));
        assert!(!is_mtp_interface(0xFF, 0x42, 1, Some("ADB Interface")));
        assert!(!is_mtp_interface(8, 6, 0x50, None)); // mass storage
    }

    #[test]
    fn display_names() {
        assert_eq!(
            display_name(Some("Galaxy S24"), "samsung", "SM-S921B"),
            "Galaxy S24"
        );
        assert_eq!(display_name(None, "Google", "Pixel 8"), "Google Pixel 8");
        assert_eq!(
            display_name(Some("  "), "samsung", "samsung SM-S921B"),
            "samsung SM-S921B"
        );
        assert_eq!(display_name(None, "", ""), "Phone");
        let hostile = format!("Evil\u{202E}gnp.exe\n{}", "x".repeat(500));
        let n = display_name(Some(&hostile), "", "");
        assert!(!n.contains('\u{202E}') && !n.contains('\n'));
        assert!(n.chars().count() <= 60);
    }

    #[test]
    fn storage_keys() {
        assert_eq!(storage_key("00010001"), "00010001");
        assert_eq!(storage_key("s10001"), "s10001");
        let k = storage_key("{weird id}/with/slashes");
        assert!(qfo_core::phonepath::is_storage_key(&k));
        assert_eq!(k, storage_key("{weird id}/with/slashes"));
    }

    #[test]
    fn every_problem_state_has_a_code_and_fix() {
        for s in [
            PhoneState::Busy,
            PhoneState::Locked,
            PhoneState::NoAccess,
            PhoneState::Unsupported,
            PhoneState::Failed,
        ] {
            assert!(s.code().is_some());
            assert!(!s.fix().is_empty());
            assert!(!s.message().is_empty());
        }
        assert!(PhoneState::Ready.code().is_none());
    }
}
