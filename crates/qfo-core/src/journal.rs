//! The resume journal: a small JSON file in the app's data folder (passed in,
//! never hard-coded) that records which files of a transfer are verified on
//! the destination. It is rewritten (temporary file + rename) after every
//! file, so a crash, a pulled-out drive or a full disk never loses it.

use crate::destfs::ReadBack;
use crate::error::{ErrorCode, QfoError};
use crate::plan::{OrderMethod, Plan};
use crate::srcfile::SourceId;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Journal file names inside the journal folder: one journal per
/// destination folder, `qfo-transfer-<key>.json`, where the key is derived
/// from the destination path (finding R-M5: one slot was shared by all
/// destinations, so a second transfer overwrote the first one's journal).
pub const JOURNAL_PREFIX: &str = "qfo-transfer-";
/// The extension of journal files.
pub const JOURNAL_SUFFIX: &str = ".json";
/// The current journal format.
pub const JOURNAL_VERSION: u32 = 1;
/// The largest journal QFO will load (compact JSON, about 200 bytes per
/// file: room for the scan limit of 200,000 files).
pub const MAX_JOURNAL_BYTES: u64 = 128 * 1024 * 1024;

/// Where one file of the transfer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Pending,
    /// Being written: `part_name` may exist on the destination.
    InProgress,
    /// Copied and verified.
    Done,
    /// Left alone because a file of that name already existed.
    Skipped,
}

/// One file in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalEntry {
    pub index: usize,
    pub planned_name: String,
    /// The name actually written (differs with the keep-both policy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_name: Option<String>,
    /// The temporary file QFO is about to create, or created, for this
    /// entry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_name: Option<String>,
    /// The identity of that file once QFO created it. Clean-up removes a
    /// recorded part only if it is this very file (or, if QFO stopped
    /// before recording it, only if the file is empty; finding R-L7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<SourceId>,
    pub status: EntryStatus,
    pub size: u64,
    /// BLAKE3 of the source, hex, once copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Where the verifying read-back came from (absent if not verified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_back: Option<ReadBack>,
}

/// The resume journal of one transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub version: u32,
    pub plan_id: String,
    pub dest_dir: PathBuf,
    pub method: OrderMethod,
    /// Sequential timestamps: base time (seconds since 1970) and step.
    pub base_time_secs: u64,
    pub step_secs: u64,
    pub completed: bool,
    pub entries: Vec<JournalEntry>,
}

impl Journal {
    /// A fresh journal for `plan`.
    pub fn new(plan: &Plan, base_time_secs: u64) -> Journal {
        Journal {
            version: JOURNAL_VERSION,
            plan_id: plan.id(),
            dest_dir: plan.dest_dir.clone(),
            method: plan.method,
            base_time_secs,
            step_secs: plan.time_step().as_secs(),
            completed: false,
            entries: plan
                .files
                .iter()
                .map(|f| JournalEntry {
                    index: f.index,
                    planned_name: f.dest_name.clone(),
                    final_name: None,
                    part_name: None,
                    part_id: None,
                    status: EntryStatus::Pending,
                    size: f.size,
                    hash: None,
                    read_back: None,
                })
                .collect(),
        }
    }

    /// The first entry that is not done or skipped.
    pub fn first_unfinished(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| !matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
    }

    /// The journal file in `dir` for transfers into `dest_dir`.
    pub fn path_for(dir: &Path, dest_dir: &Path) -> PathBuf {
        let key = blake3::hash(dest_dir.as_os_str().as_encoded_bytes());
        dir.join(format!(
            "{JOURNAL_PREFIX}{}{JOURNAL_SUFFIX}",
            &key.to_hex()[..16]
        ))
    }

    /// The journal files in `dir`, sorted by name.
    pub fn list(dir: &Path) -> io::Result<Vec<PathBuf>> {
        let mut v = Vec::new();
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(v),
            Err(e) => return Err(e),
        };
        for entry in rd {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(JOURNAL_PREFIX) && name.ends_with(JOURNAL_SUFFIX) {
                v.push(dir.join(&*name));
            }
        }
        v.sort();
        Ok(v)
    }

    /// Loads the journal for transfers into `dest_dir`. `Ok(None)` when
    /// there is none. A journal that names another destination is refused.
    pub fn load_for(dir: &Path, dest_dir: &Path) -> Result<Option<Journal>, QfoError> {
        let j = Self::load_file(&Self::path_for(dir, dest_dir))?;
        if let Some(j) = &j {
            if j.dest_dir != dest_dir {
                return Err(QfoError::new(
                    ErrorCode::E113,
                    "the resume journal belongs to another destination",
                ));
            }
        }
        Ok(j)
    }

    /// Loads the only journal in `dir` (for tools that do not know the
    /// destination). `Ok(None)` when there is none; an error when there are
    /// several.
    pub fn load(dir: &Path) -> Result<Option<Journal>, QfoError> {
        let files = Self::list(dir).map_err(|e| {
            QfoError::new(
                ErrorCode::E113,
                format!("cannot read the journal folder: {e}"),
            )
        })?;
        match files.as_slice() {
            [] => Ok(None),
            [one] => Self::load_file(one),
            _ => Err(QfoError::new(
                ErrorCode::E113,
                "the journal folder holds journals for several destinations",
            )),
        }
    }

    /// Loads one journal file. `Ok(None)` when it does not exist.
    pub fn load_file(path: &Path) -> Result<Option<Journal>, QfoError> {
        let f = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(QfoError::new(
                    ErrorCode::E113,
                    format!("cannot read the resume journal: {e}"),
                ))
            }
        };
        let mut bytes = Vec::new();
        f.take(MAX_JOURNAL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                QfoError::new(
                    ErrorCode::E113,
                    format!("cannot read the resume journal: {e}"),
                )
            })?;
        Self::from_json(&bytes).map(Some)
    }

    /// Parses and checks a journal.
    pub fn from_json(bytes: &[u8]) -> Result<Journal, QfoError> {
        let bad = |m: String| QfoError::new(ErrorCode::E113, m);
        if bytes.len() as u64 > MAX_JOURNAL_BYTES {
            return Err(bad("the resume journal is too large".into()));
        }
        let j: Journal = serde_json::from_slice(bytes)
            .map_err(|e| bad(format!("the resume journal is damaged: {e}")))?;
        if j.version != JOURNAL_VERSION {
            return Err(bad(format!("unsupported journal format {}", j.version)));
        }
        if !j.dest_dir.is_absolute() {
            return Err(bad("the resume journal has a relative destination".into()));
        }
        if !crate::fsinfo::is_local_path(&j.dest_dir) {
            return Err(bad(
                "the resume journal names a network or device path as its destination".into(),
            ));
        }
        // Names in the journal are joined to the destination folder, so they
        // must be single, safe components.
        for e in &j.entries {
            for n in [
                Some(&e.planned_name),
                e.final_name.as_ref(),
                e.part_name.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                if !crate::naming::is_safe_name(n) {
                    return Err(bad("the resume journal contains an unsafe name".into()));
                }
            }
        }
        Ok(j)
    }

    /// Saves to `dir` atomically.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        write_atomic(&Self::path_for(dir, &self.dest_dir), &json)
    }

    /// Deletes the journal in `dir` for `dest_dir`, if any.
    pub fn remove(dir: &Path, dest_dir: &Path) -> io::Result<()> {
        match fs::remove_file(Self::path_for(dir, dest_dir)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// An exclusive operating-system lock on the journal of one destination,
/// held while a transfer runs, so two QFO processes (or two engines) can
/// never run transfers into the same destination with the same journal
/// folder at once (finding R-M5). Released when dropped, or by the OS if
/// the process dies. The small `.lock` file itself is left in place:
/// deleting lock files reintroduces races.
#[derive(Debug)]
pub struct JournalLock {
    _file: fs::File,
}

impl JournalLock {
    /// Takes the lock without waiting. `Ok(None)` if someone else holds it.
    pub fn try_acquire(dir: &Path, dest_dir: &Path) -> io::Result<Option<JournalLock>> {
        fs::create_dir_all(dir)?;
        let mut path = Journal::path_for(dir, dest_dir).into_os_string();
        path.push(".lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(JournalLock { _file: file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// Writes `bytes` to `path` through a temporary file in the same folder,
/// flushed to disk, then renamed over `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "qfo".into());
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(unix)]
    {
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}
