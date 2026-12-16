//! The resume journal: a small JSON file in the app's data folder (passed in,
//! never hard-coded) that records which files of a transfer are verified on
//! the destination. It is rewritten (temporary file + rename) after every
//! file, so a crash, a pulled-out drive or a full disk never loses it.

use crate::destfs::ReadBack;
use crate::error::{ErrorCode, QfoError};
use crate::plan::{OrderMethod, Plan};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The journal's file name inside the journal folder.
pub const JOURNAL_FILE: &str = "qfo-transfer-journal.json";
/// The current journal format.
pub const JOURNAL_VERSION: u32 = 1;
/// The largest journal QFO will load.
pub const MAX_JOURNAL_BYTES: u64 = 50 * 1024 * 1024;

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
    pub final_name: Option<String>,
    /// The temporary file QFO created for this entry, if any.
    pub part_name: Option<String>,
    pub status: EntryStatus,
    pub size: u64,
    /// BLAKE3 of the source, hex, once copied.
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

    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join(JOURNAL_FILE)
    }

    /// Loads the journal in `dir`. `Ok(None)` when there is none.
    pub fn load(dir: &Path) -> Result<Option<Journal>, QfoError> {
        let path = Self::path_in(dir);
        let f = match fs::File::open(&path) {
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
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        write_atomic(&Self::path_in(dir), &json)
    }

    /// Deletes the journal in `dir`, if any.
    pub fn remove(dir: &Path) -> io::Result<()> {
        match fs::remove_file(Self::path_in(dir)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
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
