//! The resume journal: a JSON file in the app's data folder (passed in,
//! never hard-coded) that records which files of a transfer are verified on
//! the destination.
//!
//! It has two parts (finding Q2: rewriting the whole journal several times
//! per file made large transfers quadratic):
//!
//! - the **snapshot** `qfo-transfer-<key>.json`, the whole journal, written
//!   atomically (temporary file, flush, rename) when a transfer starts, when
//!   it ends, and whenever the log has grown as large as the snapshot
//!   (compaction, so the cost per file stays constant);
//! - the **log** `qfo-transfer-<key>.json.log`, one JSON line per change of
//!   one entry, appended and flushed to disk before QFO acts on it. Its
//!   first line names the snapshot it belongs to (`log_id`), so a log left
//!   over from an older snapshot is never replayed onto a newer one.
//!
//! Loading reads the snapshot and replays the log. A crash can only leave
//! the last log line unfinished (no line end): it is ignored, as the change
//! it described had not been acted on. Any other damage, an entry that does
//! not fit the snapshot, or an unsafe name makes the journal "damaged"
//! (QFO-E113), as before.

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
pub const JOURNAL_VERSION: u32 = 2;
/// The extension added to a journal's file name for its log.
pub const LOG_SUFFIX: &str = ".log";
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
    /// The file is being written under its final name (`part_name` is
    /// that name), because the destination cannot rename files (phones).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_place: bool,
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
    /// The log that continues this snapshot, if any (see the module
    /// documentation). Set only by [`JournalLog`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
    pub entries: Vec<JournalEntry>,
}

/// The first line of a journal log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogHeader {
    log_id: String,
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
            log_id: None,
            entries: plan
                .files
                .iter()
                .map(|f| JournalEntry {
                    index: f.index,
                    planned_name: f.dest_name.clone(),
                    final_name: None,
                    part_name: None,
                    part_id: None,
                    in_place: false,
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
                crate::error::Msg::new()
                    .t("cannot read the journal folder: ")
                    .io(&e),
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
                    crate::error::Msg::new()
                        .t("cannot read the resume journal: ")
                        .io(&e),
                ))
            }
        };
        let mut bytes = Vec::new();
        f.take(MAX_JOURNAL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                QfoError::new(
                    ErrorCode::E113,
                    crate::error::Msg::new()
                        .t("cannot read the resume journal: ")
                        .io(&e),
                )
            })?;
        let mut j = Self::from_json(&bytes)?;
        if j.log_id.is_some() {
            match fs::File::open(log_path(path)) {
                Ok(f) => {
                    let mut log = Vec::new();
                    f.take(MAX_JOURNAL_BYTES + 1)
                        .read_to_end(&mut log)
                        .map_err(|e| {
                            QfoError::new(
                                ErrorCode::E113,
                                crate::error::Msg::new()
                                    .t("cannot read the resume journal: ")
                                    .io(&e),
                            )
                        })?;
                    j.replay(&log)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(QfoError::new(
                        ErrorCode::E113,
                        crate::error::Msg::new()
                            .t("cannot read the resume journal: ")
                            .io(&e),
                    ))
                }
            }
        }
        Ok(Some(j))
    }

    /// Applies the changes in `log` (the bytes of a journal log) to this
    /// snapshot. A log that belongs to another snapshot changes nothing.
    pub fn replay(&mut self, log: &[u8]) -> Result<(), QfoError> {
        let bad = |m: &'static str| {
            QfoError::new(
                ErrorCode::E113,
                crate::error::Msg::new()
                    .t("the resume journal is damaged: ")
                    .t(m),
            )
        };
        if log.len() as u64 > MAX_JOURNAL_BYTES {
            return Err(bad("the log is too large"));
        }
        // Only complete lines count: a crash can leave the last one cut off.
        let complete = match log.iter().rposition(|&b| b == b'\n') {
            Some(end) => &log[..end],
            None => return Ok(()),
        };
        let mut lines = complete.split(|&b| b == b'\n');
        let header: LogHeader = match lines.next() {
            Some(h) => serde_json::from_slice(h).map_err(|_| bad("bad log header"))?,
            None => return Ok(()),
        };
        if self.log_id.as_deref() != Some(header.log_id.as_str()) {
            return Ok(());
        }
        for line in lines {
            let e: JournalEntry = serde_json::from_slice(line).map_err(|_| bad("bad log line"))?;
            let Some(slot) = self.entries.get_mut(e.index) else {
                return Err(bad("the log names an unknown file"));
            };
            if slot.planned_name != e.planned_name {
                return Err(bad("the log does not match the journal"));
            }
            *slot = e;
        }
        self.check()
    }

    /// Parses and checks a journal.
    pub fn from_json(bytes: &[u8]) -> Result<Journal, QfoError> {
        let bad = |m: crate::error::Msg| QfoError::new(ErrorCode::E113, m);
        if bytes.len() as u64 > MAX_JOURNAL_BYTES {
            return Err(bad("the resume journal is too large".into()));
        }
        let j: Journal = serde_json::from_slice(bytes).map_err(|e| {
            bad(crate::error::Msg::new()
                .t("the resume journal is damaged: ")
                .sys(e))
        })?;
        if !(1..=JOURNAL_VERSION).contains(&j.version) {
            return Err(bad(crate::error::Msg::new()
                .t("unsupported journal format ")
                .n(j.version)));
        }
        j.check()?;
        Ok(j)
    }

    /// The checks every loaded journal must pass.
    fn check(&self) -> Result<(), QfoError> {
        let bad = |m: crate::error::Msg| QfoError::new(ErrorCode::E113, m);
        let j = self;
        if j.entries.iter().enumerate().any(|(i, e)| e.index != i) {
            return Err(bad(
                "the resume journal is damaged: entries out of order".into()
            ));
        }
        let phone = crate::phonepath::is_phone_path(&j.dest_dir);
        if !phone && !j.dest_dir.is_absolute() {
            return Err(bad("the resume journal has a relative destination".into()));
        }
        if !crate::phonepath::is_valid_location(&j.dest_dir) {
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
        Ok(())
    }

    /// Saves a whole snapshot to `dir` atomically, without a log (any log
    /// left beside it is ignored from now on). Transfers use [`JournalLog`].
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let mut j = self.clone();
        j.log_id = None;
        j.version = JOURNAL_VERSION;
        j.write_snapshot(dir).map(|_| ())
    }

    /// Writes this journal as the snapshot; returns its size in bytes.
    fn write_snapshot(&self, dir: &Path) -> io::Result<u64> {
        fs::create_dir_all(dir)?;
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        write_atomic(&Self::path_for(dir, &self.dest_dir), &json)?;
        Ok(json.len() as u64)
    }

    /// Deletes the journal in `dir` for `dest_dir`, and its log, if any.
    pub fn remove(dir: &Path, dest_dir: &Path) -> io::Result<()> {
        let path = Self::path_for(dir, dest_dir);
        for p in [log_path(&path), path] {
            match fs::remove_file(p) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The log beside the journal snapshot at `path`.
pub fn log_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(LOG_SUFFIX);
    PathBuf::from(p)
}

/// Writes a transfer's journal: snapshots plus an append-only log of
/// changed entries (see the module documentation). Held by the transfer,
/// under its [`JournalLock`].
#[derive(Debug)]
pub struct JournalLog {
    dir: PathBuf,
    log: Option<fs::File>,
    log_bytes: u64,
    snapshot_bytes: u64,
}

impl JournalLog {
    /// Starts writing `journal` into `dir`: a fresh snapshot and log.
    pub fn create(dir: &Path, journal: &mut Journal) -> io::Result<JournalLog> {
        let (log, log_bytes, snapshot_bytes) = Self::start(dir, journal)?;
        Ok(JournalLog {
            dir: dir.to_path_buf(),
            log: Some(log),
            log_bytes,
            snapshot_bytes,
        })
    }

    /// Writes a snapshot with a new log id, then starts its log. A crash in
    /// between leaves the old log, whose id no longer matches: it is
    /// ignored, and everything in it is in the new snapshot.
    fn start(dir: &Path, journal: &mut Journal) -> io::Result<(fs::File, u64, u64)> {
        let id = unpredictable_suffix();
        journal.version = JOURNAL_VERSION;
        journal.log_id = Some(id.clone());
        let snapshot_bytes = journal.write_snapshot(dir)?;
        let path = log_path(&Journal::path_for(dir, &journal.dest_dir));
        // A fresh file replaces whatever was there: never written through a
        // planted link (`create_new`), then renamed into place.
        let mut header = serde_json::to_vec(&LogHeader { log_id: id }).map_err(io::Error::other)?;
        header.push(b'\n');
        write_atomic(&path, &header)?;
        let log = fs::OpenOptions::new().append(true).open(&path)?;
        Ok((log, header.len() as u64, snapshot_bytes))
    }

    /// Records the current state of entry `index`, flushed to disk before
    /// returning. Compacts the journal once the log is as large as the
    /// snapshot.
    pub fn record(&mut self, journal: &mut Journal, index: usize) -> io::Result<()> {
        if self.log_bytes > self.snapshot_bytes.max(64 * 1024) {
            return self.snapshot(journal);
        }
        let Some(e) = journal.entries.get(index) else {
            return Ok(());
        };
        let Some(log) = self.log.as_mut() else {
            return self.snapshot(journal);
        };
        let mut line = serde_json::to_vec(e).map_err(io::Error::other)?;
        line.push(b'\n');
        log.write_all(&line)?;
        log.sync_data()?;
        self.log_bytes += line.len() as u64;
        Ok(())
    }

    /// Writes the whole journal as a new snapshot and starts a new log.
    pub fn snapshot(&mut self, journal: &mut Journal) -> io::Result<()> {
        // Closed first: Windows may refuse to replace an open file.
        self.log = None;
        let (log, log_bytes, snapshot_bytes) = Self::start(&self.dir, journal)?;
        self.log = Some(log);
        self.log_bytes = log_bytes;
        self.snapshot_bytes = snapshot_bytes;
        Ok(())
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

/// How old a leftover temporary file of [`write_atomic`] must be before it
/// is removed (younger ones may belong to a save in progress).
const STALE_TEMP_SECS: u64 = 60 * 60;

/// A name part that no one can predict: process id, a counter and the time,
/// hashed.
fn unpredictable_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = blake3::Hasher::new();
    h.update(&std::process::id().to_le_bytes());
    h.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    h.update(&now.as_nanos().to_le_bytes());
    let local = 0u8;
    h.update(&(std::ptr::addr_of!(local) as usize).to_le_bytes());
    h.finalize().to_hex()[..16].to_string()
}

/// Writes `bytes` to `path` through a temporary file in the same folder,
/// flushed to disk, then renamed over `path`.
///
/// The temporary file gets an unpredictable name and is created with
/// `create_new` (`O_EXCL`), which never opens an existing file or follows a
/// link: a link planted at a predictable temporary name could otherwise
/// make QFO overwrite the file it points to. Leftover temporary files of
/// this kind for `path` (from a crash) are removed once they are an hour
/// old, but only regular files, never links.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "qfo".into());
    let prefix = format!(".{name}.");
    let mut attempt = 0;
    let (tmp, mut f) = loop {
        let tmp = dir.join(format!("{prefix}{}.tmp", unpredictable_suffix()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => attempt += 1,
            Err(e) => return Err(e),
        }
    };
    let written = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = written.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(unix)]
    {
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    remove_stale_temps(dir, &prefix);
    Ok(())
}

/// Removes leftover temporary files `<prefix>*.tmp` of [`write_atomic`] in
/// `dir` that are regular files at least [`STALE_TEMP_SECS`] old.
fn remove_stale_temps(dir: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let n = entry.file_name();
        let n = n.to_string_lossy();
        if !(n.starts_with(prefix) && n.ends_with(".tmp")) {
            continue;
        }
        // DirEntry::metadata does not follow links.
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age.as_secs() >= STALE_TEMP_SECS);
        if meta.file_type().is_file() && old {
            let _ = fs::remove_file(entry.path());
        }
    }
}
