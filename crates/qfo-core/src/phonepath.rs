//! Places on a phone (MTP), written as paths.
//!
//! The transfer engine, the queue, the plan and the resume journal all work
//! with `Path`s. A folder or file on a phone is given a *virtual* path of
//! the form
//!
//! ```text
//! qfo-phone:/<device>/<storage>/<folder>/<folder>/<name>
//! ```
//!
//! - `<device>` is 32 lower-case hex digits: a keyed hash of the phone's
//!   USB serial number, model and maker, keyed with a random salt of this
//!   installation ([`device_key`]), so the same phone has another key on
//!   another computer. The serial number itself is never stored or logged.
//! - `<storage>` names one storage of the phone (internal storage, SD card):
//!   1 to 32 ASCII letters and digits, as the phone backend gives it.
//! - each further part is one object name as the phone reports it. Names
//!   that cannot be written safely in such a path (empty, `.`, `..`, or
//!   containing `/`, `\` or NUL) are never put into one: the phone browser
//!   shows such objects but does not let them be chosen.
//!
//! Such a path is never absolute and never a valid local path on any
//! platform (`qfo-phone:` is not a drive letter), so local file functions
//! cannot be confused into using one: everything that accepts a path from
//! a file (queue, journal, manifest) checks explicitly that a path is
//! either an absolute local path or a well-formed phone path.

use std::path::{Path, PathBuf};

/// The scheme every phone path starts with.
pub const SCHEME: &str = "qfo-phone:";

/// The longest object name (in bytes) accepted in a phone path.
pub const MAX_PART_BYTES: usize = 2048;
/// The deepest folder nesting accepted in a phone path.
pub const MAX_DEPTH: usize = 64;

/// A parsed phone path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PhonePath {
    /// The device key ([`device_key`]).
    pub device: String,
    /// The storage key.
    pub storage: String,
    /// Object names below the storage's root, outermost first.
    pub parts: Vec<String>,
}

/// Whether `s` can be a device key: 32 lower-case hex digits.
pub fn is_device_key(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `s` can be a storage key: 1 to 32 ASCII letters and digits.
pub fn is_storage_key(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Whether an object name from a phone can be part of a phone path.
pub fn is_path_part(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.len() <= MAX_PART_BYTES
        && !s.contains(['/', '\\', '\0'])
}

static INSTALL_SALT: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();

/// A fresh random salt from the operating system.
fn random_salt() -> [u8; 32] {
    let mut salt = [0u8; 32];
    // The OS random source does not fail on supported systems; if it ever
    // did, a time-derived salt is still better than a fixed one.
    if getrandom::fill(&mut salt).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        salt = *blake3::hash(&now.to_le_bytes()).as_bytes();
    }
    salt
}

/// Sets this installation's random salt for device keys (once, before any
/// phone is seen; later calls are ignored). Without one (tests and the
/// command-line tool), a random salt is made for this process, so keys are
/// never unsalted; they then only match within that one run.
pub fn set_install_salt(salt: [u8; 32]) {
    let _ = INSTALL_SALT.set(salt);
}

/// A stable, non-reversible key for a phone on this installation: 128
/// bits of BLAKE3 keyed with the installation's salt
/// ([`set_install_salt`]) over its maker, model and serial number. The
/// same phone has another key on another installation (S-L3).
pub fn device_key(manufacturer: &str, model: &str, serial: &str) -> String {
    device_key_with(
        INSTALL_SALT.get_or_init(random_salt),
        manufacturer,
        model,
        serial,
    )
}

/// [`device_key`] with a given salt.
pub fn device_key_with(salt: &[u8; 32], manufacturer: &str, model: &str, serial: &str) -> String {
    let mut h = blake3::Hasher::new_keyed(salt);
    h.update(b"qfo-phone-key-v2\0");
    for s in [manufacturer, model, serial] {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.finalize().to_hex()[..32].to_string()
}

impl PhonePath {
    /// The root of a storage.
    pub fn storage_root(device: &str, storage: &str) -> Option<PhonePath> {
        (is_device_key(device) && is_storage_key(storage)).then(|| PhonePath {
            device: device.to_string(),
            storage: storage.to_string(),
            parts: Vec::new(),
        })
    }

    /// Parses a phone path; `None` if `path` is not a well-formed one.
    pub fn parse(path: &Path) -> Option<PhonePath> {
        let s = path.to_str()?;
        let rest = s.strip_prefix(SCHEME)?;
        // `Path::join` uses `\` on Windows, so both separators are accepted.
        let rest = rest.strip_prefix(['/', '\\'])?;
        let mut it = rest.split(['/', '\\']);
        let device = it.next()?;
        let storage = it.next()?;
        if !is_device_key(device) || !is_storage_key(storage) {
            return None;
        }
        let mut parts = Vec::new();
        for p in it {
            if !is_path_part(p) || parts.len() >= MAX_DEPTH {
                return None;
            }
            parts.push(p.to_string());
        }
        Some(PhonePath {
            device: device.to_string(),
            storage: storage.to_string(),
            parts,
        })
    }

    /// This path as a `PathBuf`.
    pub fn to_path(&self) -> PathBuf {
        let mut s = format!("{SCHEME}/{}/{}", self.device, self.storage);
        for p in &self.parts {
            s.push('/');
            s.push_str(p);
        }
        PathBuf::from(s)
    }

    /// The path of `name` inside this folder; `None` if `name` cannot be a
    /// path part or the path would be too deep.
    pub fn join(&self, name: &str) -> Option<PhonePath> {
        if !is_path_part(name) || self.parts.len() >= MAX_DEPTH {
            return None;
        }
        let mut p = self.clone();
        p.parts.push(name.to_string());
        Some(p)
    }

    /// The containing folder (`None` for a storage root).
    pub fn parent(&self) -> Option<PhonePath> {
        let mut p = self.clone();
        p.parts.pop()?;
        Some(p)
    }

    /// The last name, if this is not a storage root.
    pub fn name(&self) -> Option<&str> {
        self.parts.last().map(String::as_str)
    }

    /// Whether this is the same place as `other`, comparing names the way
    /// phone storage does (case-insensitively: Android's shared storage is).
    pub fn same_place(&self, other: &PhonePath) -> bool {
        self.device == other.device
            && self.storage == other.storage
            && self.parts.len() == other.parts.len()
            && self
                .parts
                .iter()
                .zip(&other.parts)
                .all(|(a, b)| crate::naming::fold_key(a) == crate::naming::fold_key(b))
    }

    /// Whether `self` is `other` or inside it.
    pub fn starts_with(&self, other: &PhonePath) -> bool {
        self.device == other.device
            && self.storage == other.storage
            && self.parts.len() >= other.parts.len()
            && self.parts.iter().zip(&other.parts).all(|(a, b)| a == b)
    }

    /// The folders below the storage, '/'-separated, for display.
    pub fn folder_text(&self) -> String {
        self.parts.join("/")
    }
}

/// Whether `path` is a well-formed phone path.
pub fn is_phone_path(path: &Path) -> bool {
    PhonePath::parse(path).is_some()
}

/// Whether `path` looks like it was meant to be a phone path (starts with
/// the scheme), well-formed or not.
pub fn has_phone_scheme(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.starts_with(SCHEME))
        || path
            .as_os_str()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(SCHEME)
}

/// Whether `path` is acceptable as a stored location (queue entry,
/// journal or manifest destination): an absolute path on this computer or
/// a well-formed phone path.
pub fn is_valid_location(path: &Path) -> bool {
    if has_phone_scheme(path) {
        return is_phone_path(path);
    }
    path.is_absolute() && crate::fsinfo::is_local_path(path)
}

/// Whether two locations are the same place: phone paths compared as
/// [`PhonePath::same_place`], local paths after resolving links (where
/// they exist).
pub fn same_location(a: &Path, b: &Path) -> bool {
    match (PhonePath::parse(a), PhonePath::parse(b)) {
        (Some(x), Some(y)) => x.same_place(&y),
        (None, None) => match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn round_trips_and_joins() {
        let root = PhonePath::storage_root(DEV, "s10001").unwrap();
        let p = root.join("Music").unwrap().join("Road Trip").unwrap();
        let path = p.to_path();
        assert_eq!(
            path.to_str().unwrap(),
            "qfo-phone:/0123456789abcdef0123456789abcdef/s10001/Music/Road Trip"
        );
        assert_eq!(PhonePath::parse(&path).unwrap(), p);
        // Path::join (with '\' on Windows) still parses.
        let file = path.join("001 - a.mp3");
        let f = PhonePath::parse(&file).unwrap();
        assert_eq!(f.name(), Some("001 - a.mp3"));
        assert_eq!(f.parent().unwrap(), p);
        assert!(f.starts_with(&root));
        assert!(!root.starts_with(&f));
        assert_eq!(PhonePath::parse(&root.to_path()).unwrap(), root);
        assert!(root.parent().is_none());
        let mixed = PathBuf::from(format!("qfo-phone:/{DEV}/s1\\Music\\x.mp3"));
        assert_eq!(PhonePath::parse(&mixed).unwrap().parts, ["Music", "x.mp3"]);
    }

    #[test]
    fn refuses_malformed_paths() {
        for bad in [
            "",
            "/music/x.mp3",
            "qfo-phone:",
            "qfo-phone:/",
            "qfo-phone:0123456789abcdef0123456789abcdef/s1",
            "qfo-phone:/0123456789ABCDEF0123456789ABCDEF/s1",
            "qfo-phone:/0123456789abcdef0123456789abcde/s1",
            "qfo-phone:/0123456789abcdef/s1",
            "qfo-phone:/0123456789abcdef0123456789abcdef",
            "qfo-phone:/0123456789abcdef0123456789abcdef/",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s-1",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s1/../etc",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s1/./x",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s1//x",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s1/x/",
            "qfo-phone:/0123456789abcdef0123456789abcdef/s1/a\0b",
            "QFO-PHONE:/0123456789abcdef0123456789abcdef/s1",
        ] {
            assert!(PhonePath::parse(Path::new(bad)).is_none(), "{bad:?}");
        }
        let root = PhonePath::storage_root(DEV, "s1").unwrap();
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(root.join(bad).is_none(), "{bad:?}");
        }
        assert!(root.join(&"x".repeat(MAX_PART_BYTES + 1)).is_none());
        let mut deep = root.clone();
        for _ in 0..MAX_DEPTH {
            deep = deep.join("d").unwrap();
        }
        assert!(deep.join("d").is_none());
        assert!(PhonePath::storage_root("nothex", "s1").is_none());
    }

    #[test]
    fn locations() {
        let p = PathBuf::from(format!("qfo-phone:/{DEV}/s1/Music"));
        assert!(is_valid_location(&p));
        assert!(!is_valid_location(Path::new("qfo-phone:/zz/s1")));
        assert!(!is_valid_location(Path::new("QFO-PHONE:/zz/s1")));
        assert!(!is_valid_location(Path::new("relative/x.mp3")));
        let a = PathBuf::from(format!("qfo-phone:/{DEV}/s1/Music/A.mp3"));
        let b = PathBuf::from(format!("qfo-phone:/{DEV}/s1/music/a.MP3"));
        assert!(same_location(&a, &b));
        assert!(!same_location(&a, &p));
    }

    #[test]
    fn device_keys_are_stable_and_hide_the_serial() {
        let k = device_key("samsung", "SM-S921B", "R5CW1234567");
        assert!(is_device_key(&k));
        assert_eq!(k, device_key("samsung", "SM-S921B", "R5CW1234567"));
        assert_ne!(k, device_key("samsung", "SM-S921B", "R5CW1234568"));
        assert!(!k.contains("1234567"));
        // Field boundaries matter.
        assert_ne!(device_key("ab", "c", ""), device_key("a", "bc", ""));
        // Another installation (another salt): another key.
        let (salt_a, salt_b) = (random_salt(), random_salt());
        let a = device_key_with(&salt_a, "samsung", "SM-S921B", "R5CW1234567");
        let b = device_key_with(&salt_b, "samsung", "SM-S921B", "R5CW1234567");
        assert!(is_device_key(&a) && is_device_key(&b));
        assert_ne!(a, b);
        // 16 hex digits (the old, unsalted keys) are not keys any more.
        assert!(!is_device_key("0123456789abcdef"));
    }
}
