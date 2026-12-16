//! The parts of PTP/MTP (Picture/Media Transfer Protocol) QFO uses: USB
//! containers, operation and response codes, and the datasets a phone
//! sends (device, storage and object information), with an encoder for
//! the one dataset QFO sends (object information for a new file).
//!
//! Everything a phone sends is untrusted. The decoders here never panic and
//! never allocate more than the data they were given: every count and
//! length is checked against the bytes that are actually left, strings are
//! at most 255 UTF-16 units (the format's own limit), and invalid UTF-16 is
//! replaced, never trusted. `fuzz/fuzz_targets/mtp_dataset.rs` fuzzes them.
//!
//! References: USB Still Image Capture Device Definition (PTP, ISO 15740)
//! and the MTP 1.1 specification (USB-IF).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ------------------------------------------------------------------ codes

/// Container types.
pub const CT_COMMAND: u16 = 1;
pub const CT_DATA: u16 = 2;
pub const CT_RESPONSE: u16 = 3;
pub const CT_EVENT: u16 = 4;

/// Operations.
pub const OP_GET_DEVICE_INFO: u16 = 0x1001;
pub const OP_OPEN_SESSION: u16 = 0x1002;
pub const OP_CLOSE_SESSION: u16 = 0x1003;
pub const OP_GET_STORAGE_IDS: u16 = 0x1004;
pub const OP_GET_STORAGE_INFO: u16 = 0x1005;
pub const OP_GET_OBJECT_HANDLES: u16 = 0x1007;
pub const OP_GET_OBJECT_INFO: u16 = 0x1008;
pub const OP_DELETE_OBJECT: u16 = 0x100B;
pub const OP_SEND_OBJECT_INFO: u16 = 0x100C;
pub const OP_SEND_OBJECT: u16 = 0x100D;
pub const OP_GET_DEVICE_PROP_VALUE: u16 = 0x1015;
pub const OP_GET_PARTIAL_OBJECT: u16 = 0x101B;
pub const OP_GET_OBJECT_PROP_DESC: u16 = 0x9802;
pub const OP_GET_OBJECT_PROP_VALUE: u16 = 0x9803;
pub const OP_SET_OBJECT_PROP_VALUE: u16 = 0x9804;

/// Responses.
pub const RC_OK: u16 = 0x2001;
pub const RC_GENERAL_ERROR: u16 = 0x2002;
pub const RC_SESSION_NOT_OPEN: u16 = 0x2003;
pub const RC_OPERATION_NOT_SUPPORTED: u16 = 0x2005;
pub const RC_INVALID_STORAGE_ID: u16 = 0x2008;
pub const RC_INVALID_OBJECT_HANDLE: u16 = 0x2009;
pub const RC_DEVICE_PROP_NOT_SUPPORTED: u16 = 0x200A;
pub const RC_STORE_FULL: u16 = 0x200C;
pub const RC_OBJECT_WRITE_PROTECTED: u16 = 0x200D;
pub const RC_STORE_READ_ONLY: u16 = 0x200E;
pub const RC_ACCESS_DENIED: u16 = 0x200F;
pub const RC_STORE_NOT_AVAILABLE: u16 = 0x2013;
pub const RC_DEVICE_BUSY: u16 = 0x2019;
pub const RC_INVALID_PARENT_OBJECT: u16 = 0x201A;
pub const RC_SESSION_ALREADY_OPEN: u16 = 0x201E;
pub const RC_TRANSACTION_CANCELLED: u16 = 0x201F;
pub const RC_INVALID_OBJECT_PROP_CODE: u16 = 0xA801;
pub const RC_OBJECT_PROP_NOT_SUPPORTED: u16 = 0xA80A;
pub const RC_OBJECT_TOO_LARGE: u16 = 0xA809;

/// Object formats.
pub const OF_UNDEFINED: u16 = 0x3000;
pub const OF_ASSOCIATION: u16 = 0x3001;
pub const OF_AIFF: u16 = 0x3007;
pub const OF_WAV: u16 = 0x3008;
pub const OF_MP3: u16 = 0x3009;
pub const OF_WMA: u16 = 0xB901;
pub const OF_OGG: u16 = 0xB902;
pub const OF_AAC: u16 = 0xB903;
pub const OF_FLAC: u16 = 0xB906;

/// Association type "generic folder".
pub const AT_GENERIC_FOLDER: u16 = 0x0001;

/// Properties.
pub const OPC_DATE_MODIFIED: u16 = 0xDC09;
pub const OPC_OBJECT_FILE_NAME: u16 = 0xDC07;
pub const OPC_OBJECT_SIZE: u16 = 0xDC04;
pub const DPC_DEVICE_FRIENDLY_NAME: u16 = 0xD402;
/// Data type "string" in property descriptions.
pub const DT_STR: u16 = 0xFFFF;

/// "All storages" / "the storage's top folder" in GetObjectHandles.
pub const ALL: u32 = 0xFFFF_FFFF;
pub const ROOT_PARENT: u32 = 0xFFFF_FFFF;

/// The USB class request that asks for the device status.
pub const USB_GET_DEVICE_STATUS: u8 = 0x67;
/// The USB class request that cancels a transaction.
pub const USB_CANCEL_REQUEST: u8 = 0x64;
/// The cancellation code sent with [`USB_CANCEL_REQUEST`].
pub const CANCEL_CODE: u16 = 0x4001;

/// The data of a Cancel Request for transaction `tid`.
pub fn cancel_request(tid: u32) -> [u8; 6] {
    let mut d = [0u8; 6];
    d[0..2].copy_from_slice(&CANCEL_CODE.to_le_bytes());
    d[2..6].copy_from_slice(&tid.to_le_bytes());
    d
}

/// The response code in a GetDeviceStatus answer (length u16, code u16,
/// endpoint numbers).
pub fn device_status_code(b: &[u8]) -> Result<u16, DecodeError> {
    let mut r = Reader::new(b);
    let len = r.u16()?;
    if len < 4 {
        return Err(DecodeError::Invalid);
    }
    r.u16()
}

/// The header of every container.
pub const HEADER_LEN: usize = 12;
/// The largest container QFO accepts for a dataset (object lists of a
/// folder with a million files fit; anything bigger is refused).
pub const MAX_DATASET_BYTES: usize = 16 * 1024 * 1024;

// ------------------------------------------------------------- containers

/// A container header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Total length, header included (0xFFFFFFFF: "longer than 4 GB").
    pub length: u32,
    pub kind: u16,
    pub code: u16,
    pub transaction: u32,
}

/// Why a phone's data could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Fewer bytes than the data claims.
    Short,
    /// A value that cannot be right (a length beyond the data, a header
    /// that is not a container).
    Invalid,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Short => f.write_str("the phone sent incomplete data"),
            DecodeError::Invalid => f.write_str("the phone sent data QFO cannot read"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<DecodeError> for std::io::Error {
    fn from(e: DecodeError) -> Self {
        std::io::Error::new(std::io::ErrorKind::InvalidData, e)
    }
}

/// Reads a container header.
pub fn parse_header(b: &[u8]) -> Result<Header, DecodeError> {
    let mut r = Reader::new(b);
    let h = Header {
        length: r.u32()?,
        kind: r.u16()?,
        code: r.u16()?,
        transaction: r.u32()?,
    };
    if !(CT_COMMAND..=CT_EVENT).contains(&h.kind) || (h.length as usize) < HEADER_LEN {
        return Err(DecodeError::Invalid);
    }
    Ok(h)
}

/// A response: its code and parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub code: u16,
    pub transaction: u32,
    pub params: Vec<u32>,
}

/// Reads a whole response container (header and up to five parameters).
pub fn parse_response(b: &[u8]) -> Result<Response, DecodeError> {
    let h = parse_header(b)?;
    if h.kind != CT_RESPONSE {
        return Err(DecodeError::Invalid);
    }
    let len = (h.length as usize).min(b.len());
    let body = &b[HEADER_LEN..len];
    let params = body
        .as_chunks::<4>()
        .0
        .iter()
        .take(5)
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    Ok(Response {
        code: h.code,
        transaction: h.transaction,
        params,
    })
}

/// A command container.
pub fn command(code: u16, transaction: u32, params: &[u32]) -> Vec<u8> {
    let params = &params[..params.len().min(5)];
    let len = HEADER_LEN + 4 * params.len();
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&(len as u32).to_le_bytes());
    v.extend_from_slice(&CT_COMMAND.to_le_bytes());
    v.extend_from_slice(&code.to_le_bytes());
    v.extend_from_slice(&transaction.to_le_bytes());
    for p in params {
        v.extend_from_slice(&p.to_le_bytes());
    }
    v
}

/// The header of a data container carrying `payload_len` bytes.
pub fn data_header(code: u16, transaction: u32, payload_len: u64) -> [u8; HEADER_LEN] {
    let total = payload_len.saturating_add(HEADER_LEN as u64);
    let len = u32::try_from(total).unwrap_or(u32::MAX);
    let mut h = [0u8; HEADER_LEN];
    h[0..4].copy_from_slice(&len.to_le_bytes());
    h[4..6].copy_from_slice(&CT_DATA.to_le_bytes());
    h[6..8].copy_from_slice(&code.to_le_bytes());
    h[8..12].copy_from_slice(&transaction.to_le_bytes());
    h
}

// ---------------------------------------------------------------- reading

/// A bounds-checked little-endian reader over untrusted bytes.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if n > self.remaining() {
            return Err(DecodeError::Short);
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    /// A PTP string: a count of UTF-16 units (terminating NUL included,
    /// at most 255), then the units. NULs end the text.
    pub fn string(&mut self) -> Result<String, DecodeError> {
        let n = usize::from(self.u8()?);
        let raw = self.take(n * 2)?;
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        Ok(String::from_utf16_lossy(&units))
    }

    /// An array: a 32-bit count, then the elements. The count is checked
    /// against the bytes left before anything is allocated.
    fn array<T>(
        &mut self,
        size: usize,
        mut get: impl FnMut(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Vec<T>, DecodeError> {
        let n = self.u32()? as usize;
        if n.checked_mul(size).is_none_or(|b| b > self.remaining()) {
            return Err(DecodeError::Short);
        }
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(get(self)?);
        }
        Ok(v)
    }

    pub fn array_u16(&mut self) -> Result<Vec<u16>, DecodeError> {
        self.array(2, Self::u16)
    }

    pub fn array_u32(&mut self) -> Result<Vec<u32>, DecodeError> {
        self.array(4, Self::u32)
    }
}

/// The device information dataset (the parts QFO uses).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceInfo {
    pub vendor_extension_id: u32,
    pub vendor_extension: String,
    pub operations: Vec<u16>,
    pub device_props: Vec<u16>,
    pub manufacturer: String,
    pub model: String,
    pub version: String,
    pub serial: String,
}

impl DeviceInfo {
    pub fn supports(&self, op: u16) -> bool {
        self.operations.contains(&op)
    }
}

pub fn parse_device_info(b: &[u8]) -> Result<DeviceInfo, DecodeError> {
    let mut r = Reader::new(b);
    let _standard = r.u16()?;
    let vendor_extension_id = r.u32()?;
    let _ext_version = r.u16()?;
    let vendor_extension = r.string()?;
    let _mode = r.u16()?;
    let operations = r.array_u16()?;
    let _events = r.array_u16()?;
    let device_props = r.array_u16()?;
    let _capture = r.array_u16()?;
    let _playback = r.array_u16()?;
    Ok(DeviceInfo {
        vendor_extension_id,
        vendor_extension,
        operations,
        device_props,
        manufacturer: r.string()?,
        model: r.string()?,
        version: r.string()?,
        // Some devices end the dataset early: a missing serial is empty.
        serial: r.string().unwrap_or_default(),
    })
}

/// The storage information dataset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageInfoSet {
    pub storage_type: u16,
    pub filesystem_type: u16,
    /// 0: read-write; 1: read-only without deletion; 2: read-only with deletion.
    pub access: u16,
    pub max_capacity: u64,
    pub free_bytes: u64,
    pub description: String,
    pub label: String,
}

impl StorageInfoSet {
    pub fn read_only(&self) -> bool {
        self.access != 0
    }

    /// Removable RAM (SD cards) is storage type 4; fixed RAM is 3.
    pub fn removable(&self) -> bool {
        self.storage_type == 2 || self.storage_type == 4
    }
}

pub fn parse_storage_info(b: &[u8]) -> Result<StorageInfoSet, DecodeError> {
    let mut r = Reader::new(b);
    let storage_type = r.u16()?;
    let filesystem_type = r.u16()?;
    let access = r.u16()?;
    let max_capacity = r.u64()?;
    let free_bytes = r.u64()?;
    let _free_objects = r.u32()?;
    let description = r.string()?;
    let label = r.string().unwrap_or_default();
    Ok(StorageInfoSet {
        storage_type,
        filesystem_type,
        access,
        max_capacity,
        // A phone claiming more free than total is not believed.
        free_bytes: free_bytes.min(max_capacity),
        description,
        label,
    })
}

/// The object information dataset (the parts QFO uses).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectInfoSet {
    pub storage: u32,
    pub format: u16,
    pub protection: u16,
    /// The size, or 0xFFFFFFFF for 4 GB or more.
    pub compressed_size: u32,
    pub parent: u32,
    pub association_type: u16,
    pub file_name: String,
    pub date_created: String,
    pub date_modified: String,
}

impl ObjectInfoSet {
    pub fn is_folder(&self) -> bool {
        self.format == OF_ASSOCIATION
    }
}

pub fn parse_object_info(b: &[u8]) -> Result<ObjectInfoSet, DecodeError> {
    let mut r = Reader::new(b);
    let storage = r.u32()?;
    let format = r.u16()?;
    let protection = r.u16()?;
    let compressed_size = r.u32()?;
    let _thumb_format = r.u16()?;
    for _ in 0..5 {
        // thumb size, thumb width/height, image width/height
        r.u32()?;
    }
    let _bit_depth = r.u32()?;
    let parent = r.u32()?;
    let association_type = r.u16()?;
    let _association_desc = r.u32()?;
    let _sequence = r.u32()?;
    let file_name = r.string()?;
    let date_created = r.string().unwrap_or_default();
    let date_modified = r.string().unwrap_or_default();
    Ok(ObjectInfoSet {
        storage,
        format,
        protection,
        compressed_size,
        parent,
        association_type,
        file_name,
        date_created,
        date_modified,
    })
}

/// Whether a property description says the property can be set
/// (GetObjectPropDesc: code u16, data type u16, get/set u8, ...).
pub fn prop_desc_settable(b: &[u8], code: u16) -> Result<bool, DecodeError> {
    let mut r = Reader::new(b);
    if r.u16()? != code {
        return Err(DecodeError::Invalid);
    }
    let _ty = r.u16()?;
    Ok(r.u8()? == 1)
}

// ---------------------------------------------------------------- writing

/// Appends a PTP string: at most 254 UTF-16 units of text, then a NUL.
/// Longer text is cut at a character boundary.
pub fn put_string(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.push(0);
        return;
    }
    let mut units: Vec<u16> = Vec::new();
    for c in s.chars() {
        let mut b = [0u16; 2];
        let enc = c.encode_utf16(&mut b);
        if units.len() + enc.len() > 254 {
            break;
        }
        units.extend_from_slice(enc);
    }
    units.push(0);
    out.push(units.len() as u8);
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

/// The object format for a file name (by extension); unknown kinds are
/// "undefined", which phones accept.
pub fn format_for(name: &str) -> u16 {
    let ext = super::kind_name(name)
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp3" => OF_MP3,
        "wav" => OF_WAV,
        "aif" | "aiff" => OF_AIFF,
        "flac" => OF_FLAC,
        "ogg" | "oga" | "opus" => OF_OGG,
        "aac" => OF_AAC,
        "wma" => OF_WMA,
        _ => OF_UNDEFINED,
    }
}

/// The object information for a new file or folder (SendObjectInfo).
/// `modified` is written as a local date and time.
pub fn object_info_for_new(name: &str, size: u64, folder: bool, modified: Option<&str>) -> Vec<u8> {
    let mut v = Vec::with_capacity(128);
    v.extend_from_slice(&0u32.to_le_bytes()); // storage: chosen by the command
    let format = if folder {
        OF_ASSOCIATION
    } else {
        format_for(name)
    };
    v.extend_from_slice(&format.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes()); // protection
    let size = u32::try_from(size).unwrap_or(u32::MAX);
    v.extend_from_slice(&size.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes()); // thumb format
    for _ in 0..5 {
        v.extend_from_slice(&0u32.to_le_bytes());
    }
    v.extend_from_slice(&0u32.to_le_bytes()); // bit depth
    v.extend_from_slice(&0u32.to_le_bytes()); // parent: chosen by the command
    let assoc = if folder { AT_GENERIC_FOLDER } else { 0 };
    v.extend_from_slice(&assoc.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // association description
    v.extend_from_slice(&0u32.to_le_bytes()); // sequence
    put_string(&mut v, name);
    put_string(&mut v, ""); // date created
    put_string(&mut v, modified.unwrap_or(""));
    put_string(&mut v, ""); // keywords
    v
}

// ------------------------------------------------------------ date times

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Formats `t` as an MTP date time (`YYYYMMDDThhmmss`) in a time zone
/// `offset_secs` east of UTC.
pub fn format_datetime(t: SystemTime, offset_secs: i64) -> String {
    let secs = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX / 2),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX / 2),
    } + offset_secs;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Parses an MTP date time: `YYYYMMDDThhmmss`, optionally followed by
/// tenths of a second (`.s`) and a zone (`Z` or `+hhmm` / `-hhmm`). A time
/// without a zone is local: `local_offset` gives the offset (seconds east
/// of UTC) for a local time. Anything else is `None`.
pub fn parse_datetime(s: &str, local_offset: impl Fn(i64) -> i64) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() < 15 || b[8] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        if !t.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()
    };
    let (y, mo, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
    let (h, mi, sec) = (num(9..11)?, num(11..13)?, num(13..15)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[15..];
    if let Some(r) = rest.strip_prefix('.') {
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &r[digits..];
    }
    let wall = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec.min(59);
    let utc = match rest {
        "" => wall - local_offset(wall),
        "Z" => wall,
        z if z.len() == 5 && (z.starts_with('+') || z.starts_with('-')) => {
            let hh: i64 = z.get(1..3)?.parse().ok()?;
            let mm: i64 = z.get(3..5)?.parse().ok()?;
            if hh > 14 || mm > 59 {
                return None;
            }
            let off = hh * 3600 + mm * 60;
            if z.starts_with('+') {
                wall - off
            } else {
                wall + off
            }
        }
        _ => return None,
    };
    if utc >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(utc as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(utc.unsigned_abs()))
    }
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Vec<u8> {
        let mut v = Vec::new();
        put_string(&mut v, text);
        v
    }

    #[test]
    fn strings_round_trip_and_are_capped() {
        for t in ["", "a", "Galaxy S24", "Ünïcödé ✓ 🎵", "日本語"] {
            let b = s(t);
            assert_eq!(Reader::new(&b).string().unwrap(), t);
        }
        let long = "x".repeat(600);
        let b = s(&long);
        assert_eq!(b[0], 255);
        assert_eq!(Reader::new(&b).string().unwrap().len(), 254);
        // A surrogate pair is never split by the cap.
        let emoji = "🎵".repeat(200);
        let back = Reader::new(&s(&emoji)).string().unwrap();
        assert!(back.chars().all(|c| c == '🎵'));
        // Lone surrogates from a phone are replaced, not trusted.
        let bad = [2u8, 0x00, 0xD8, 0, 0];
        assert_eq!(Reader::new(&bad).string().unwrap(), "\u{FFFD}");
        // A length beyond the data.
        assert_eq!(
            Reader::new(&[200, 0x41, 0]).string(),
            Err(DecodeError::Short)
        );
    }

    #[test]
    fn arrays_check_counts_before_allocating() {
        let huge = 0xFFFF_FFFFu32.to_le_bytes();
        assert_eq!(Reader::new(&huge).array_u32(), Err(DecodeError::Short));
        let mut ok = 2u32.to_le_bytes().to_vec();
        ok.extend_from_slice(&7u32.to_le_bytes());
        ok.extend_from_slice(&9u32.to_le_bytes());
        assert_eq!(Reader::new(&ok).array_u32().unwrap(), vec![7, 9]);
        assert_eq!(Reader::new(&ok[..10]).array_u32(), Err(DecodeError::Short));
    }

    #[test]
    fn containers() {
        let c = command(OP_OPEN_SESSION, 1, &[1]);
        assert_eq!(c.len(), 16);
        let h = parse_header(&c).unwrap();
        assert_eq!(
            (h.length, h.kind, h.code, h.transaction),
            (16, CT_COMMAND, OP_OPEN_SESSION, 1)
        );
        let mut r = vec![0u8; 20];
        r[0..4].copy_from_slice(&20u32.to_le_bytes());
        r[4..6].copy_from_slice(&CT_RESPONSE.to_le_bytes());
        r[6..8].copy_from_slice(&RC_OK.to_le_bytes());
        r[8..12].copy_from_slice(&5u32.to_le_bytes());
        r[12..16].copy_from_slice(&0x10001u32.to_le_bytes());
        r[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let resp = parse_response(&r).unwrap();
        assert_eq!(resp.code, RC_OK);
        assert_eq!(resp.params, vec![0x10001, 0xFFFF_FFFF]);
        // Not a container / wrong kind / bogus length.
        assert!(parse_header(&[0; 11]).is_err());
        assert!(parse_response(&c).is_err());
        let mut bogus = r.clone();
        bogus[0..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(parse_response(&bogus).is_err());
        // A response that claims more than it has is cut to what it has.
        let mut long = r.clone();
        long[0..4].copy_from_slice(&4000u32.to_le_bytes());
        assert_eq!(parse_response(&long).unwrap().params.len(), 2);
        let dh = data_header(OP_SEND_OBJECT, 9, u64::from(u32::MAX));
        assert_eq!(u32::from_le_bytes([dh[0], dh[1], dh[2], dh[3]]), u32::MAX);
    }

    fn object_info(name: &str, folder: bool) -> Vec<u8> {
        object_info_for_new(name, 1234, folder, Some("20240102T030405"))
    }

    #[test]
    fn object_info_round_trips() {
        let b = object_info("01 - Song.flac", false);
        let o = parse_object_info(&b).unwrap();
        assert_eq!(o.file_name, "01 - Song.flac");
        assert_eq!(o.compressed_size, 1234);
        assert_eq!(o.format, OF_FLAC);
        assert_eq!(o.date_modified, "20240102T030405");
        assert!(!o.is_folder());
        let f = parse_object_info(&object_info("Music", true)).unwrap();
        assert!(f.is_folder());
        assert_eq!(f.association_type, AT_GENERIC_FOLDER);
        // Cut anywhere before the name: an error, never a panic.
        for cut in 0..b.len() {
            let _ = parse_object_info(&b[..cut]);
        }
        assert!(parse_object_info(&b[..20]).is_err());
    }

    #[test]
    fn device_and_storage_info() {
        let mut d = Vec::new();
        d.extend_from_slice(&100u16.to_le_bytes());
        d.extend_from_slice(&6u32.to_le_bytes());
        d.extend_from_slice(&100u16.to_le_bytes());
        put_string(&mut d, "microsoft.com: 1.0; android.com: 1.0;");
        d.extend_from_slice(&0u16.to_le_bytes());
        for arr in [&[0x1001u16, 0x101B][..], &[], &[0xD402], &[], &[]] {
            d.extend_from_slice(&(arr.len() as u32).to_le_bytes());
            for x in arr {
                d.extend_from_slice(&x.to_le_bytes());
            }
        }
        for t in ["samsung", "SM-S921B", "1.0", "R5CW1234567"] {
            put_string(&mut d, t);
        }
        let i = parse_device_info(&d).unwrap();
        assert_eq!(i.model, "SM-S921B");
        assert!(i.supports(OP_GET_PARTIAL_OBJECT));
        assert_eq!(i.device_props, vec![DPC_DEVICE_FRIENDLY_NAME]);
        for cut in 0..d.len() {
            let _ = parse_device_info(&d[..cut]);
        }

        let mut s = Vec::new();
        s.extend_from_slice(&3u16.to_le_bytes());
        s.extend_from_slice(&2u16.to_le_bytes());
        s.extend_from_slice(&0u16.to_le_bytes());
        s.extend_from_slice(&64_000_000_000u64.to_le_bytes());
        s.extend_from_slice(&99_000_000_000u64.to_le_bytes()); // more than total
        s.extend_from_slice(&0u32.to_le_bytes());
        put_string(&mut s, "Internal storage");
        let st = parse_storage_info(&s).unwrap();
        assert_eq!(st.description, "Internal storage");
        assert_eq!(st.free_bytes, 64_000_000_000);
        assert!(!st.read_only() && !st.removable());
    }

    #[test]
    fn datetimes() {
        let utc = |_| 0;
        let t = parse_datetime("20240102T030405", utc).unwrap();
        assert_eq!(format_datetime(t, 0), "20240102T030405");
        assert_eq!(
            parse_datetime("20240102T030405.5Z", |_| 3600).unwrap(),
            t,
            "a zone overrides the local offset"
        );
        assert_eq!(parse_datetime("20240102T040405+0100", utc).unwrap(), t);
        assert_eq!(parse_datetime("20240102T020405-0100", utc).unwrap(), t);
        // Local time one hour east of UTC.
        let local = parse_datetime("20240102T040405", |_| 3600).unwrap();
        assert_eq!(local, t);
        assert_eq!(format_datetime(t, 3600), "20240102T040405");
        for bad in [
            "",
            "2024",
            "20241302T030405",
            "20240102X030405",
            "20240102T250405",
            "2024010aT030405",
            "20240102T030405.",
            "20240102T030405+99",
            "20240102T030405junk",
            "−0240102T030405",
        ] {
            assert!(parse_datetime(bad, utc).is_none(), "{bad:?}");
        }
        // Before 1970 and far future do not panic.
        let old = parse_datetime("19000101T000000", utc).unwrap();
        assert_eq!(format_datetime(old, 0), "19000101T000000");
        assert!(parse_datetime("99991231T235959", utc).is_some());
        assert_eq!(format_datetime(UNIX_EPOCH, 0), "19700101T000000");
    }

    #[test]
    fn cancel_and_status() {
        assert_eq!(cancel_request(0x0102_0304), [0x01, 0x40, 4, 3, 2, 1]);
        assert_eq!(device_status_code(&[4, 0, 0x01, 0x20]), Ok(RC_OK));
        assert_eq!(
            device_status_code(&[8, 0, 0x19, 0x20, 1, 0, 0, 0]),
            Ok(RC_DEVICE_BUSY)
        );
        assert!(device_status_code(&[2, 0]).is_err());
        assert!(device_status_code(&[]).is_err());
    }

    #[test]
    fn formats() {
        assert_eq!(format_for("a.MP3"), OF_MP3);
        assert_eq!(format_for("a.opus"), OF_OGG);
        assert_eq!(format_for("a.m4a"), OF_UNDEFINED);
        assert_eq!(format_for("noext"), OF_UNDEFINED);
        assert_eq!(format_for("a.flac.qfo-part"), OF_FLAC);
    }
}
