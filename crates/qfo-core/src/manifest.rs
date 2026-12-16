//! The per-destination manifest: which files QFO itself wrote into a
//! destination folder, with their size and BLAKE3 hash.
//!
//! Earlier transfers can leave files that mix into a new one (finding R-M4):
//! `001 - a.mp3` from last week next to `001 - b.mp3` from today, `001 - x`
//! next to `0001 - x` once the list passes 999 tracks, or `x (2).mp3`
//! re-copies. The manifest lets the plan say "N files from an earlier QFO
//! transfer are in this folder", and lets the transfer offer to replace that
//! set: after the new files are all written and verified, it removes only
//! files listed here whose contents still match the recorded hash. Nothing
//! else in the folder is ever deleted.
//!
//! Manifests live in the app's data folder (the journal folder), one per
//! destination folder, like the resume journals, so nothing extra is
//! written to the music device.

use crate::journal::{write_atomic, EntryStatus, Journal};
use crate::naming::{fold_key, is_safe_name};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The current manifest format.
pub const MANIFEST_VERSION: u32 = 1;
/// The largest manifest QFO will load.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

/// One file QFO wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestEntry {
    /// The file's name in the destination folder.
    pub name: String,
    pub size: u64,
    /// BLAKE3 of its contents, hex.
    pub hash: String,
}

/// The files QFO wrote into one destination folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub dest_dir: PathBuf,
    pub files: Vec<ManifestEntry>,
}

impl Manifest {
    /// An empty manifest for `dest_dir`.
    pub fn new(dest_dir: &Path) -> Manifest {
        Manifest {
            version: MANIFEST_VERSION,
            dest_dir: dest_dir.to_path_buf(),
            files: Vec::new(),
        }
    }

    /// The manifest file in `dir` for `dest_dir`.
    pub fn path_for(dir: &Path, dest_dir: &Path) -> PathBuf {
        let key = blake3::hash(dest_dir.as_os_str().as_encoded_bytes());
        dir.join(format!("qfo-manifest-{}.json", &key.to_hex()[..16]))
    }

    /// Loads the manifest for `dest_dir` from `dir`; empty if there is none.
    /// A damaged manifest, or one for another folder, is treated as empty:
    /// the only effect is that QFO will not offer to remove those files.
    pub fn load_for(dir: &Path, dest_dir: &Path) -> Manifest {
        Self::try_load(&Self::path_for(dir, dest_dir))
            .ok()
            .flatten()
            .filter(|m| m.dest_dir == dest_dir)
            .unwrap_or_else(|| Manifest::new(dest_dir))
    }

    fn try_load(path: &Path) -> io::Result<Option<Manifest>> {
        let f = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        f.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
        Self::from_json(&bytes).map(Some)
    }

    /// Parses and checks a manifest.
    pub fn from_json(bytes: &[u8]) -> io::Result<Manifest> {
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(bad("the manifest is too large"));
        }
        let m: Manifest = serde_json::from_slice(bytes).map_err(|e| bad(&e.to_string()))?;
        if m.version != MANIFEST_VERSION
            || !m.dest_dir.is_absolute()
            || !crate::fsinfo::is_local_path(&m.dest_dir)
        {
            return Err(bad("unsupported manifest"));
        }
        // Names are joined to the destination folder and may be deleted:
        // single safe components only.
        if m.files.iter().any(|f| !is_safe_name(&f.name)) {
            return Err(bad("the manifest contains an unsafe name"));
        }
        Ok(m)
    }

    /// Saves to `dir` atomically.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        write_atomic(&Self::path_for(dir, &self.dest_dir), &json)
    }

    /// The entries by folded name (how the destination compares names).
    pub fn by_name(&self) -> HashMap<String, &ManifestEntry> {
        self.files.iter().map(|f| (fold_key(&f.name), f)).collect()
    }

    /// Records a file QFO wrote (replacing any entry with the same name).
    pub fn record(&mut self, name: &str, size: u64, hash: &str) {
        self.record_all(std::iter::once(ManifestEntry {
            name: name.to_string(),
            size,
            hash: hash.to_string(),
        }));
    }

    /// Records files QFO wrote, replacing entries with the same names (a
    /// later one of `entries` wins over an earlier one). Linear in the
    /// number of files: calling [`Manifest::record`] once per file was
    /// quadratic, and took minutes at the end of a 100,000-file transfer
    /// (finding Q2).
    pub fn record_all(&mut self, entries: impl IntoIterator<Item = ManifestEntry>) {
        let mut new: Vec<ManifestEntry> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for e in entries {
            match at.entry(fold_key(&e.name)) {
                std::collections::hash_map::Entry::Occupied(o) => new[*o.get()] = e,
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(new.len());
                    new.push(e);
                }
            }
        }
        if new.is_empty() {
            return;
        }
        self.files.retain(|f| !at.contains_key(&fold_key(&f.name)));
        self.files.extend(new);
    }

    /// Forgets the entry for `name`, if any.
    pub fn forget(&mut self, name: &str) {
        self.forget_all(std::iter::once(fold_key(name)));
    }

    /// Forgets the entries with these folded names ([`fold_key`]).
    pub fn forget_all(&mut self, keys: impl IntoIterator<Item = String>) {
        let keys: std::collections::HashSet<String> = keys.into_iter().collect();
        if !keys.is_empty() {
            self.files.retain(|f| !keys.contains(&fold_key(&f.name)));
        }
    }

    /// Records every file a journal says QFO copied and verified.
    pub fn record_journal(&mut self, j: &Journal) {
        if j.dest_dir != self.dest_dir {
            return;
        }
        self.record_all(j.entries.iter().filter_map(|e| {
            match (e.status, &e.final_name, &e.hash) {
                (EntryStatus::Done, Some(name), Some(hash)) => Some(ManifestEntry {
                    name: name.clone(),
                    size: e.size,
                    hash: hash.clone(),
                }),
                _ => None,
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_forget_and_round_trip() {
        let dest = if cfg!(windows) {
            PathBuf::from("C:\\d")
        } else {
            PathBuf::from("/d")
        };
        let mut m = Manifest::new(&dest);
        m.record("001 - a.mp3", 3, "aa");
        m.record("001 - A.MP3", 4, "bb");
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files[0].size, 4);
        m.record("002 - b.mp3", 5, "cc");
        m.forget("002 - B.mp3");
        assert_eq!(m.files.len(), 1);
        let json = serde_json::to_vec(&m).unwrap();
        assert_eq!(Manifest::from_json(&json).unwrap(), m);
        // Unsafe names are refused.
        m.files[0].name = "../x.mp3".into();
        let json = serde_json::to_vec(&m).unwrap();
        assert!(Manifest::from_json(&json).is_err());
    }
}
