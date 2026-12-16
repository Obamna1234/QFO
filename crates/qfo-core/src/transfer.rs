//! The transfer engine.
//!
//! One file at a time, in queue order:
//! 1. stream the source in chunks into `<name>.qfo-part` in the destination
//!    folder, hashing it (BLAKE3) while reading;
//! 2. flush the file to the device, read it back and compare hashes;
//! 3. set its timestamps (for the timestamp methods);
//! 4. rename it to its final name (only now is an existing file replaced) and
//!    flush the folder;
//! 5. record it in the resume journal.
//!
//! The source is only ever opened for reading. A cancelled or failed transfer
//! removes its partial file, keeps the journal, and resumes from the first
//! unfinished file next time.
//!
//! # Phones
//!
//! A phone (MTP) cannot rename a file into place ([`DestCaps::rename`]), so
//! there each file is written straight under its final name, only after
//! every check has passed (the name is free, or the file it replaces has
//! been dealt with), and the journal marks it as being written
//! (`in_place`). If writing fails, the partial file is deleted; if QFO
//! stops before that, the next run deletes it once it has made sure the
//! file is QFO's own (the same rules as for `.qfo-part` files). Dates are
//! sent with each file; a phone that does not keep them gets its files at
//! least a time step apart instead, so its own dates follow the order
//! ([`DestCaps::set_times`], [`DestCaps::arrival_order`]).

use crate::audio::has_audio_extension;
use crate::destfs::{DestCaps, DestFs, ReadBack, Times};
use crate::error::{classify_io, ErrorCode, IoClass, Msg, QfoError};
use crate::events::{Event, EventSink};
use crate::fsinfo::FsKind;
use crate::journal::{EntryStatus, Journal, JournalLock, JournalLog};
use crate::manifest::{Manifest, ManifestEntry};
use crate::naming::{fold_key, with_counter, NameSet};
use crate::plan::{m3u8, timestamp_base, timestamp_for, Plan, PlaylistEntry, PART_SUFFIX};
use crate::srcfile::{LocalSource, SourceError, SourceFs, SourceRead};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

/// What to do when a file with the planned name already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Leave the existing file alone.
    Skip,
    /// Write the new file as `name (2).ext`.
    #[default]
    KeepBoth,
    /// Replace the existing file, but only once the new one is fully verified.
    Replace,
}

impl ConflictPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "skip" => Some(Self::Skip),
            "keep-both" | "keepboth" => Some(Self::KeepBoth),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// Default copy chunk size.
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// Options for a transfer.
#[derive(Debug, Clone)]
pub struct TransferOptions {
    pub conflict: ConflictPolicy,
    /// Read each file back and compare hashes (on by default).
    pub verify: bool,
    pub chunk_size: usize,
    /// The folder holding the resume journal (the app's data folder).
    pub journal_dir: PathBuf,
    /// "Now", for the timestamp base (tests set it).
    pub now: Option<SystemTime>,
    /// Replace the set of files an earlier QFO transfer wrote into this
    /// folder (finding R-M4; see [`crate::manifest`]): a same-named earlier
    /// file is replaced instead of kept beside the new one, and once every
    /// new file is written and verified, earlier files that are not part of
    /// this transfer are removed. Only files in the manifest whose contents
    /// still match the recorded hash are touched. Needs `verify`.
    pub replace_earlier: bool,
}

impl TransferOptions {
    pub fn new(journal_dir: impl Into<PathBuf>) -> Self {
        TransferOptions {
            conflict: ConflictPolicy::default(),
            verify: true,
            chunk_size: CHUNK_SIZE,
            journal_dir: journal_dir.into(),
            now: None,
            replace_earlier: false,
        }
    }
}

/// Cancel and pause switches, shared with the user interface.
#[derive(Debug, Default)]
pub struct TransferControl {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    wake: Condvar,
}

impl TransferControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Cancels; a cancelled transfer is no longer paused (finding C1-L7).
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.paused.lock() {
            *p = false;
        }
        self.wake.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn pause(&self) {
        if let Ok(mut p) = self.paused.lock() {
            *p = true;
        }
    }

    pub fn resume(&self) {
        if let Ok(mut p) = self.paused.lock() {
            *p = false;
        }
        self.wake.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.lock().map(|p| *p).unwrap_or(false)
    }

    /// Blocks while paused. Returns false if cancelled.
    fn wait_while_paused(&self, sink: &dyn EventSink) -> bool {
        let Ok(mut paused) = self.paused.lock() else {
            return !self.is_cancelled();
        };
        if *paused && !self.is_cancelled() {
            sink.emit(Event::Paused);
            while *paused && !self.is_cancelled() {
                match self.wake.wait_timeout(paused, Duration::from_millis(100)) {
                    Ok((g, _)) => paused = g,
                    Err(_) => return false,
                }
            }
            if !self.is_cancelled() {
                sink.emit(Event::Resumed);
            }
        }
        !self.is_cancelled()
    }
}

/// What happened to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileOutcome {
    pub index: usize,
    pub name: String,
    pub status: EntryStatus,
    pub hash: Option<String>,
    /// Where the verifying read-back came from (see [`ReadBack`]).
    pub read_back: Option<ReadBack>,
}

/// What happened to each of a plan's files, each counted once (finding
/// C2-L4: "skipped" used to mix identical files already there, files a
/// stopped run had finished, and files really left alone).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TransferCounts {
    /// Copied (and verified) by this run.
    pub copied_now: usize,
    /// Already on the destination, identical, from an earlier transfer:
    /// nothing written.
    pub already_there: usize,
    /// Finished by the run that stopped before this one resumed it.
    pub done_before: usize,
    /// Left alone because a different file has the name (conflict "skip").
    pub skipped: usize,
}

impl TransferCounts {
    /// Files that are on the destination as planned.
    pub fn on_destination(&self) -> usize {
        self.copied_now + self.already_there + self.done_before
    }
}

/// How one file ended up (see [`TransferCounts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placed {
    Copied,
    CopiedBefore,
    Identical,
    Skipped,
}

/// The result of a finished transfer.
#[derive(Debug, Clone, Serialize)]
pub struct TransferReport {
    /// Files in the journal that are done (copied by this run or an earlier
    /// one it resumed).
    pub copied: usize,
    /// Files in the journal that were left alone (identical or a name
    /// taken). [`TransferReport::counts`] tells them apart.
    pub skipped: usize,
    /// What happened to each file, counted once.
    pub counts: TransferCounts,
    pub bytes_copied: u64,
    /// Queue position the run started from (non-zero when resuming).
    pub resumed_from: usize,
    pub files: Vec<FileOutcome>,
    pub playlist: Option<String>,
    /// Earlier QFO files removed (with `replace_earlier`).
    pub removed_earlier: Vec<String>,
    /// Set when the resume journal was damaged and set aside (R-L8).
    pub journal_problem: Option<Msg>,
    pub journal: Journal,
}

/// Runs transfers, one at a time.
#[derive(Debug, Default, Clone)]
pub struct TransferEngine {
    running: Arc<AtomicBool>,
}

struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Maps a destination I/O error to a QFO error, checking whether the drive
/// is still there. `removed` says the destination folder is gone while its
/// drive is still there (finding Q11).
/// What to do when a drive refuses a file name (finding C1-L10).
pub const NAME_REFUSED_FIX: &str = "This drive cannot store some characters of this name (such as emoji). Rename the file, or leave it out, then resume. A drive formatted as exFAT takes such names.";

fn dest_error(e: &io::Error, gone: bool, removed: bool, what: &'static str) -> QfoError {
    let code = match classify_io(e) {
        _ if removed => ErrorCode::E119,
        _ if gone => ErrorCode::E103,
        IoClass::Disconnected => ErrorCode::E103,
        IoClass::Full => ErrorCode::E104,
        IoClass::TooLarge => ErrorCode::E105,
        IoClass::BadName => ErrorCode::E106,
        IoClass::Permission => ErrorCode::E107,
        IoClass::NotFound | IoClass::Other => ErrorCode::E199,
    };
    let m = Msg::new();
    let msg = match code {
        ErrorCode::E119 => m
            .t("the destination folder was deleted or moved while ")
            .t(what),
        ErrorCode::E103 => m.t("the destination was disconnected while ").t(what),
        ErrorCode::E104 => m.t("the destination is full (").t(what).t(")"),
        _ => m.t(what).t(": ").io(e),
    };
    QfoError::new(code, msg)
}

fn journal_save_error(e: io::Error) -> QfoError {
    QfoError::new(
        ErrorCode::E113,
        Msg::new().t("cannot save the resume journal: ").io(&e),
    )
}

fn source_open_error(e: SourceError, what: &'static str) -> QfoError {
    match e {
        SourceError::Io(e) => source_error(&e, what),
        other => {
            let mut err = QfoError::new(ErrorCode::E101, other.message());
            if let Some(fix) = other.fix() {
                err.fix = fix;
            }
            err
        }
    }
}

fn source_error(e: &io::Error, what: &'static str) -> QfoError {
    let code = match classify_io(e) {
        IoClass::Permission => ErrorCode::E107,
        _ => ErrorCode::E101,
    };
    QfoError::new(code, Msg::new().t(what).t(": ").io(e))
}

impl TransferEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Runs (or resumes) `plan` with sources on this computer's drives.
    /// Only one transfer runs per engine at a time; a second call while one
    /// is running fails with `QFO-E110`.
    pub fn run(
        &self,
        plan: &Plan,
        fs: &dyn DestFs,
        opts: &TransferOptions,
        control: &TransferControl,
        sink: &dyn EventSink,
    ) -> Result<TransferReport, QfoError> {
        self.run_from(plan, &LocalSource, fs, opts, control, sink)
    }

    /// [`TransferEngine::run`], reading the sources through `src` (which
    /// may route phone paths to a phone).
    pub fn run_from(
        &self,
        plan: &Plan,
        src: &dyn SourceFs,
        fs: &dyn DestFs,
        opts: &TransferOptions,
        control: &TransferControl,
        sink: &dyn EventSink,
    ) -> Result<TransferReport, QfoError> {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(QfoError::new(
                ErrorCode::E110,
                "a transfer is already running",
            ));
        }
        let _guard = RunningGuard(Arc::clone(&self.running));
        let result = Run {
            plan,
            src,
            fs,
            caps: fs.caps(),
            times_kept: std::cell::Cell::new(true),
            last_done: std::cell::Cell::new(None),
            opts,
            control,
            sink,
            log: RefCell::new(None),
            bytes_before: std::cell::Cell::new(0),
            dest_volume: fs.volume_id(&plan.dest_dir),
        }
        .go();
        if let Err(e) = &result {
            sink.emit(Event::TransferFailed {
                code: e.code,
                message: e.message.clone(),
            });
        }
        result
    }
}

struct Run<'a> {
    plan: &'a Plan,
    src: &'a dyn SourceFs,
    fs: &'a dyn DestFs,
    caps: DestCaps,
    /// Whether the destination still keeps the dates QFO sets (a phone may
    /// turn out not to: then files are spaced in time instead).
    times_kept: std::cell::Cell<bool>,
    /// When the last file was finished (for spacing files on phones).
    last_done: std::cell::Cell<Option<Instant>>,
    opts: &'a TransferOptions,
    control: &'a TransferControl,
    sink: &'a dyn EventSink,
    log: RefCell<Option<JournalLog>>,
    /// Bytes of the plan's files that are already in place (copied by an
    /// earlier run, or skipped), so progress continues where it stopped
    /// instead of starting at 0 again (finding Q8).
    bytes_before: std::cell::Cell<u64>,
    /// The volume holding the destination when the run started.
    dest_volume: Option<u64>,
}

impl Run<'_> {
    /// A destination I/O error, telling an unplugged drive from a removed
    /// folder.
    /// Whether creating `name` failed because of the name itself: some
    /// drives (FAT through FUSE, some players) refuse characters such as
    /// emoji with a misleading error ("read-only", "input/output error",
    /// "invalid argument"). Then a plain name can be created in the same
    /// folder (it is removed again at once). Finding C1-L10.
    fn name_refused(&self, e: &io::Error, name: &str) -> bool {
        if name.is_ascii() || !self.caps.local {
            return false;
        }
        if !matches!(
            classify_io(e),
            IoClass::Permission | IoClass::Disconnected | IoClass::Other | IoClass::BadName
        ) {
            return false;
        }
        let dest = &self.plan.dest_dir;
        if !self.fs.is_dir(dest) {
            return false;
        }
        let probe = dest.join(format!(
            ".qfo-name-check-{}{PART_SUFFIX}",
            std::process::id()
        ));
        match self.fs.create_new(&probe) {
            Ok(f) => {
                drop(f);
                let _ = self.fs.remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }

    fn dest_err(&self, e: &io::Error, what: &'static str) -> QfoError {
        let gone = !self.fs.is_dir(&self.plan.dest_dir);
        dest_error(e, gone, gone && self.folder_removed(), what)
    }

    /// Whether the destination folder is gone while its drive is still
    /// there: its parent folder exists on the same volume as the
    /// destination was (finding Q11). Without volume ids (Windows), a
    /// parent that is still there means the same: drive letters vanish
    /// with the drive. A drive's own root folder is never "removed".
    fn folder_removed(&self) -> bool {
        let Some(parent) = self.plan.dest_dir.parent() else {
            return false;
        };
        if parent.as_os_str().is_empty() || !self.fs.is_dir(parent) {
            return false;
        }
        match (self.dest_volume, self.fs.volume_id(parent)) {
            (Some(was), Some(now)) => was == now,
            (Some(_), None) => false,
            // Gone before this run started: the parent's file system is
            // the kind the plan found for the destination.
            (None, Some(_)) => crate::fsinfo::detect(parent)
                .map(|i| i.name == self.plan.fs.name)
                .unwrap_or(false),
            (None, None) => cfg!(windows),
        }
    }
    /// Saves the whole journal (a new snapshot; the first call starts the
    /// journal's log).
    fn save(&self, journal: &mut Journal) -> Result<(), QfoError> {
        let mut log = self.log.borrow_mut();
        let res = match log.as_mut() {
            Some(l) => l.snapshot(journal),
            None => JournalLog::create(&self.opts.journal_dir, journal).map(|l| {
                *log = Some(l);
            }),
        };
        res.map_err(journal_save_error)
    }

    /// Records a change of entry `i` (one line appended to the log).
    fn record(&self, journal: &mut Journal, i: usize) -> Result<(), QfoError> {
        let mut log = self.log.borrow_mut();
        if let Some(l) = log.as_mut() {
            return l.record(journal, i).map_err(journal_save_error);
        }
        drop(log);
        self.save(journal)
    }

    /// Loads a matching unfinished journal, or starts a new one. Leftover
    /// partial files recorded in any old journal for this folder are removed.
    fn open_journal(&self, manifest: &mut Manifest) -> Result<(Journal, Option<Msg>), QfoError> {
        let plan = self.plan;
        let id = plan.id();
        // A damaged journal is not silently dropped (finding R-L8): it is
        // kept as `<journal>.bak` for inspection, the problem is reported,
        // and the transfer starts afresh (files already there are detected).
        let mut problem = None;
        let old = match Journal::load_for(&self.opts.journal_dir, &plan.dest_dir) {
            Ok(j) => j,
            Err(e) => {
                let path = Journal::path_for(&self.opts.journal_dir, &plan.dest_dir);
                let mut bak = path.clone().into_os_string();
                bak.push(".bak");
                let bak = PathBuf::from(bak);
                // Its log goes with it, beside the backup.
                let _ = std::fs::rename(
                    crate::journal::log_path(&path),
                    crate::journal::log_path(&bak),
                );
                let backup = std::fs::rename(&path, &bak)
                    .ok()
                    .and_then(|_| bak.file_name())
                    .map(|n| n.to_string_lossy().into_owned());
                self.sink.emit(Event::JournalDamaged {
                    message: e.message.clone(),
                    backup: backup.clone(),
                });
                problem = Some(match backup {
                    Some(b) => e.message.t(" (kept as ").file(b).t(")"),
                    None => e.message,
                });
                None
            }
        };
        let mut journal = match old {
            Some(j) if j.plan_id == id && !j.completed && j.entries.len() == plan.files.len() => j,
            other => {
                if let Some(o) = other {
                    if o.dest_dir == plan.dest_dir {
                        self.clean_parts(&o);
                        // What the old transfer wrote stays known.
                        manifest.record_journal(&o);
                        let _ = manifest.save(&self.opts.journal_dir);
                    }
                }
                let now = self.opts.now.unwrap_or_else(SystemTime::now);
                let base = timestamp_base(now, plan.files.len(), plan.time_step());
                Journal::new(plan, secs(base))
            }
        };
        self.clean_parts(&journal);
        // Files an earlier run finished must still be there, whole: a file
        // deleted or truncated since is copied again (finding R-L9).
        if journal
            .entries
            .iter()
            .any(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
        {
            let present: HashMap<String, u64> = self
                .fs
                .list(&plan.dest_dir)
                .map_err(|e| self.dest_err(&e, "listing the destination"))?
                .into_iter()
                .map(|f| (f.name.nfc().collect::<String>(), f.size))
                .collect();
            for e in &mut journal.entries {
                let Some(name) = e.final_name.as_deref() else {
                    continue;
                };
                let size = present.get(&name.nfc().collect::<String>()).copied();
                let still_there = match e.status {
                    EntryStatus::Done => size == Some(e.size),
                    EntryStatus::Skipped => size.is_some(),
                    _ => true,
                };
                if !still_there {
                    e.status = EntryStatus::Pending;
                    e.final_name = None;
                    e.hash = None;
                    e.read_back = None;
                }
            }
        }
        for e in &mut journal.entries {
            if e.status == EntryStatus::InProgress {
                e.status = EntryStatus::Pending;
                e.part_name = None;
                e.part_id = None;
                e.in_place = false;
            }
        }
        Ok((journal, problem))
    }

    /// Removes `.qfo-part` files this journal says QFO created. Nothing else
    /// is ever deleted, and only in this plan's destination folder: never in
    /// a folder a (possibly tampered) journal names (finding L2).
    fn clean_parts(&self, journal: &Journal) {
        if journal.dest_dir != self.plan.dest_dir {
            return;
        }
        let same_plan = journal.plan_id == self.plan.id();
        for e in &journal.entries {
            if let Some(part) = &e.part_name {
                // A `.qfo-part` file, or a file written in place (phones)
                // that was never finished.
                let in_place = e.in_place && e.status == EntryStatus::InProgress;
                if !part.ends_with(PART_SUFFIX) && !in_place {
                    continue;
                }
                let p = self.plan.dest_dir.join(part);
                // Only QFO's own file: the one whose identity was recorded
                // when it was created. If QFO stopped between recording the
                // name and recording the identity, it had written nothing
                // yet, so only an empty file can be its own.
                let ours = match (self.fs.file_info(&p), e.part_id) {
                    (Ok((id, _)), Some(want)) if id == want => true,
                    (Ok((_, 0)), _) => true,
                    // A drive that was unplugged and plugged in again can
                    // give the same file another identity (a new device
                    // number; FAT has no stable inode numbers at all), so
                    // QA's resume after a real unplug failed with E112
                    // (finding Q1). Such a file is still ours if all it
                    // holds is a partial copy of this entry's source: then
                    // removing it loses nothing.
                    (Ok((_, len)), _) => {
                        same_plan
                            && self
                                .plan
                                .files
                                .get(e.index)
                                .is_some_and(|f| self.is_partial_copy(&p, len, f))
                    }
                    (Err(_), _) => false,
                };
                if ours && self.fs.remove_file(&p).is_ok() {
                    self.sink.emit(Event::PartCleanedUp { name: part.clone() });
                }
            }
        }
    }

    /// Whether the regular file at `part` (`len` bytes) holds nothing but
    /// a partial copy of `file`'s source: no longer than the source, and
    /// every byte either the source's byte at that position or zero (data a
    /// drive pulled out mid-write had not stored yet reads back as zeros).
    fn is_partial_copy(&self, part: &Path, len: u64, file: &crate::plan::PlannedFile) -> bool {
        if len > file.size {
            return false;
        }
        let Ok(mut src) = self.src.open(&file.source, file.source_id.as_ref()) else {
            return false;
        };
        let Ok(mut dst) = self.fs.open_read(part) else {
            return false;
        };
        let mut a = vec![0u8; 64 * 1024];
        let mut b = vec![0u8; 64 * 1024];
        let mut left = len;
        while left > 0 {
            let n = (left as usize).min(a.len());
            if dst.read_exact(&mut a[..n]).is_err() || src.read_exact(&mut b[..n]).is_err() {
                return false;
            }
            if a[..n].iter().zip(&b[..n]).any(|(x, y)| *x != *y && *x != 0) {
                return false;
            }
            left -= n as u64;
        }
        // Nothing beyond the length looked at.
        matches!(dst.read(&mut a[..1]), Ok(0))
    }

    fn go(self) -> Result<TransferReport, QfoError> {
        let plan = self.plan;
        if let Some(e) = plan.errors().find(|i| i.code != ErrorCode::E104) {
            return Err(QfoError::new(
                ErrorCode::E115,
                Msg::new()
                    .t("the plan has problems: ")
                    .then(e.message.clone()),
            ));
        }
        if !self.fs.is_dir(&plan.dest_dir) {
            if self.folder_removed() {
                return Err(QfoError::new(
                    ErrorCode::E119,
                    "the destination folder is gone",
                ));
            }
            return Err(QfoError::new(
                ErrorCode::E103,
                "the destination is not connected",
            ));
        }
        // One transfer per destination and journal folder, across processes.
        let _lock = JournalLock::try_acquire(&self.opts.journal_dir, &plan.dest_dir)
            .map_err(|e| {
                QfoError::new(
                    ErrorCode::E113,
                    Msg::new().t("cannot lock the resume journal: ").io(&e),
                )
            })?
            .ok_or_else(|| {
                QfoError::new(
                    ErrorCode::E110,
                    "another transfer to this destination is already running",
                )
            })?;
        // ...and one transfer per destination folder, whatever journal
        // folder the other one uses (finding C2-L5: two CLI runs with
        // different --journal-dir overwrote each other's files).
        let _folder_lock = self
            .fs
            .lock_folder(&plan.dest_dir)
            .map_err(|e| self.dest_err(&e, "locking the destination folder"))?
            .ok_or_else(|| {
                QfoError::new(
                    ErrorCode::E110,
                    "another transfer into this folder is already running",
                )
            })?;
        let mut manifest = Manifest::load_for(&self.opts.journal_dir, &plan.dest_dir);
        let (mut journal, journal_problem) = self.open_journal(&mut manifest)?;
        let start = journal.first_unfinished().unwrap_or(journal.entries.len());

        // Space for what is left, now (some files may already be there).
        let remaining: u64 = journal.entries[start..]
            .iter()
            .filter(|e| e.status == EntryStatus::Pending)
            .map(|e| e.size)
            .sum();
        if let Ok(free) = self.fs.free_bytes(&plan.dest_dir) {
            let margin = (16 * 1024 * 1024u64).max(remaining / 100);
            if remaining > 0 && remaining.saturating_add(margin) > free {
                return Err(QfoError::new(
                    ErrorCode::E104,
                    Msg::new()
                        .t("not enough free space: ")
                        .bytes(remaining)
                        .t(" to copy, ")
                        .bytes(free)
                        .t(" free"),
                ));
            }
        }
        self.save(&mut journal)?;
        self.bytes_before.set(
            journal
                .entries
                .iter()
                .filter(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
                .map(|e| e.size)
                .sum(),
        );
        self.sink.emit(Event::TransferStarted {
            files: plan.files.len(),
            total_bytes: plan.total_bytes,
            resume_from: start,
            bytes_done: self.bytes_before.get(),
        });

        // Earlier QFO files by folded name, looked up once per file.
        let earlier: HashMap<String, ManifestEntry> = manifest
            .by_name()
            .into_iter()
            .map(|(k, e)| (k, e.clone()))
            .collect();
        let mut planned = NameSet::new();
        for f in &plan.files {
            planned.insert(&f.dest_name);
        }
        let base = UNIX_EPOCH + Duration::from_secs(journal.base_time_secs);
        let step = Duration::from_secs(journal.step_secs.max(1));
        let mut done_bytes: u64 = 0;
        let started = Instant::now();
        let mut buf = vec![0u8; self.opts.chunk_size.clamp(4096, 64 * 1024 * 1024)];
        // What a stopped run already did, when this one resumes it: its
        // copies, and the files it found there (identical ones carry the
        // earlier transfer's hash) or left alone.
        let mut counts = TransferCounts::default();
        for e in &journal.entries {
            match e.status {
                EntryStatus::Done => counts.done_before += 1,
                EntryStatus::Skipped if e.hash.is_some() => counts.already_there += 1,
                EntryStatus::Skipped => counts.skipped += 1,
                EntryStatus::Pending | EntryStatus::InProgress => {}
            }
        }

        for i in start..journal.entries.len() {
            if matches!(
                journal.entries[i].status,
                EntryStatus::Done | EntryStatus::Skipped
            ) {
                continue;
            }
            if !self.control.wait_while_paused(self.sink) {
                self.save(&mut journal)?;
                return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled").at(i));
            }
            let times = plan.method.sets_times().then(|| {
                let t = timestamp_for(base, i, step);
                Times {
                    modified: t,
                    accessed: t,
                    created: Some(t),
                }
            });
            match self.copy_one(
                i,
                &mut journal,
                &earlier,
                &planned,
                times,
                &mut buf,
                &mut done_bytes,
                started,
            ) {
                Ok(placed) => {
                    match placed {
                        Placed::Copied => counts.copied_now += 1,
                        Placed::CopiedBefore => counts.done_before += 1,
                        Placed::Identical => counts.already_there += 1,
                        Placed::Skipped => counts.skipped += 1,
                    }
                    if journal.entries[i].status == EntryStatus::Skipped {
                        let before = self.bytes_before.get();
                        self.bytes_before.set(before + journal.entries[i].size);
                    }
                }
                Err(e) => {
                    let e = e.at(i);
                    // Remove our partial file if the drive still lets us.
                    // Only a removal that worked forgets it: a file that
                    // "does not exist" because the drive is gone is still
                    // there when it comes back, and the journal must keep
                    // saying it is ours so a resume cleans it up (Q1).
                    if let Some(part) = journal.entries[i].part_name.clone() {
                        let p = plan.dest_dir.join(&part);
                        if self.fs.remove_file(&p).is_ok() {
                            journal.entries[i].part_name = None;
                            journal.entries[i].part_id = None;
                            journal.entries[i].in_place = false;
                            journal.entries[i].status = EntryStatus::Pending;
                        }
                    }
                    self.record(&mut journal, i)?;
                    return Err(e);
                }
            }
        }

        // FAT stores local time. Windows converts with the UTC offset in
        // force when each time is set, so if daylight saving time starts or
        // ends during a transfer, later files shift by an hour against
        // earlier ones (and can sort before them). One final pass sets every
        // time again with the same offset (finding R-L10).
        if self.caps.local
            && plan.method.sets_times()
            && matches!(plan.fs.kind, FsKind::Fat32 | FsKind::Other)
        {
            for (i, e) in journal.entries.iter().enumerate() {
                if !matches!(e.status, EntryStatus::Done | EntryStatus::Skipped) {
                    continue;
                }
                let Some(name) = e.final_name.as_deref() else {
                    continue;
                };
                let t = timestamp_for(base, i, step);
                let times = Times {
                    modified: t,
                    accessed: t,
                    created: Some(t),
                };
                let res = self.fs.set_times(&plan.dest_dir.join(name), &times);
                // A skipped file that refuses new times was reported already.
                if e.status == EntryStatus::Done {
                    res.map_err(|e| self.dest_err(&e, "setting the file time").at(i))?;
                }
            }
        }

        let playlist = match &plan.playlist_name {
            Some(name) => Some(self.write_playlist(name, &journal)?),
            None => None,
        };
        journal.completed = true;
        self.save(&mut journal)?;

        // Every new file is in place and verified: now, and only now, the
        // earlier set may go. Then the manifest records the new set.
        let removed_earlier = if self.opts.replace_earlier && self.opts.verify {
            self.remove_earlier(&journal, playlist.as_ref(), &mut manifest, &mut buf)
        } else {
            Vec::new()
        };
        manifest.record_journal(&journal);
        if let Some((name, size, hash)) = &playlist {
            manifest.record(name, *size, hash);
        }
        let _ = manifest.save(&self.opts.journal_dir);
        let playlist = playlist.map(|(name, _, _)| name);

        let files: Vec<FileOutcome> = journal
            .entries
            .iter()
            .map(|e| FileOutcome {
                index: e.index,
                name: e
                    .final_name
                    .clone()
                    .unwrap_or_else(|| e.planned_name.clone()),
                status: e.status,
                hash: e.hash.clone(),
                read_back: e.read_back,
            })
            .collect();
        let copied = files
            .iter()
            .filter(|f| f.status == EntryStatus::Done)
            .count();
        let skipped = files
            .iter()
            .filter(|f| f.status == EntryStatus::Skipped)
            .count();
        self.sink.emit(Event::TransferFinished {
            copied: counts.copied_now,
            already_there: counts.already_there,
            done_before: counts.done_before,
            skipped: counts.skipped,
            bytes: done_bytes,
        });
        Ok(TransferReport {
            copied,
            skipped,
            counts,
            bytes_copied: done_bytes,
            resumed_from: start,
            files,
            playlist,
            removed_earlier,
            journal_problem,
            journal,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_one(
        &self,
        i: usize,
        journal: &mut Journal,
        manifest: &HashMap<String, ManifestEntry>,
        planned: &NameSet,
        times: Option<Times>,
        buf: &mut [u8],
        done_bytes: &mut u64,
        started: Instant,
    ) -> Result<Placed, QfoError> {
        let plan = self.plan;
        let pf = &plan.files[i];
        let dest = &plan.dest_dir;
        let limit = plan.name_limit();
        // Phones write new files under their final name; a file that
        // replaces another is written under a temporary name, verified,
        // then renamed over it (R-M4).
        let writes_in_place = self.caps.write_in_place || !self.caps.rename;
        if crate::plan::same_phone(
            &pf.source,
            crate::phonepath::PhonePath::parse(dest)
                .map(|p| p.device)
                .as_deref(),
        ) {
            // Never attempted: the file being sent would hold the phone's
            // only connection while its source is read from it (R-H1).
            return Err(QfoError::new(
                ErrorCode::E109,
                "the file is on the phone it would be copied to",
            ));
        }

        // The source is opened once, read-only, without following links or
        // blocking on FIFOs, and must be the file that was scanned (M2).
        let mut src = self
            .src
            .open(&pf.source, pf.source_id.as_ref())
            .map_err(|e| source_open_error(e, "the source file is missing"))?;
        let src_len = src.size();
        // Only audio is ever copied (finding M3), whatever the queue says.
        let audio = crate::audio::has_audio_extension(&pf.source)
            && crate::audio::sniff_reader(&mut *src)
                .map_err(|e| source_error(&e, "reading the source failed"))?
                .is_some();
        if !audio {
            return Err(QfoError::new(
                ErrorCode::E101,
                "the source is not an audio file",
            ));
        }
        src.rewind()
            .map_err(|e| source_error(&e, "reading the source failed"))?;

        // Conflicts.
        let mut name = pf.dest_name.clone();
        let exists = |n: &str| {
            self.fs
                .exists(&dest.join(n))
                .map_err(|e| self.dest_err(&e, "checking the destination"))
        };
        if let Some(prev) = journal.entries[i].final_name.clone() {
            // An earlier run may have renamed this file into place just before
            // it stopped. If it matches the source, it is done.
            if crate::naming::is_safe_name(&prev) && exists(&prev)? {
                let src_hash = self.hash(&mut *src, buf).map_err(|e| {
                    self.or_cancelled(source_error(&e, "reading the source failed"))
                })?;
                src.rewind()
                    .map_err(|e| source_error(&e, "reading the source failed"))?;
                let back = self.fs.open_verify(&dest.join(&prev)).and_then(|mut v| {
                    self.hash(&mut v.reader, buf)
                        .map(|h| (h == src_hash, v.read_back))
                });
                if self.control.is_cancelled() {
                    return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled"));
                }
                if let Ok((true, read_back)) = back {
                    if let Some(t) = &times {
                        self.set_times(&dest.join(&prev), t)?;
                    }
                    let e = &mut journal.entries[i];
                    e.status = EntryStatus::Done;
                    e.part_name = None;
                    e.part_id = None;
                    e.in_place = false;
                    e.hash = Some(src_hash.to_hex().to_string());
                    e.read_back = Some(read_back);
                    self.record(journal, i)?;
                    self.sink.emit(Event::FileDone {
                        index: i,
                        name: prev,
                        verified: true,
                        read_back: Some(read_back),
                    });
                    return Ok(Placed::CopiedBefore);
                }
            }
        }
        if exists(&name)? && self.already_copied(&name, &mut *src, src_len, manifest, buf)? {
            // QFO copied exactly this file here before, and it is unchanged:
            // it is skipped whatever the conflict choice, never copied
            // again as "name (2)" (finding R11).
            let mut reason = Msg::from("already copied by an earlier transfer");
            if let Some(t) = &times {
                if self.set_times(&dest.join(&name), t).is_err() {
                    reason = reason
                        .t("; its time could not be changed, so players may show it out of order");
                }
            }
            let hash = manifest.get(&fold_key(&name)).map(|m| m.hash.clone());
            let e = &mut journal.entries[i];
            e.status = EntryStatus::Skipped;
            e.final_name = Some(name.clone());
            e.hash = hash;
            self.record(journal, i)?;
            self.sink.emit(Event::FileSkipped {
                index: i,
                name,
                reason,
                identical: true,
            });
            return Ok(Placed::Identical);
        }
        // Set when an existing file is to be replaced by the new one.
        let mut replacing = false;
        if exists(&name)? {
            // A file an earlier QFO transfer wrote, unchanged since: with
            // `replace_earlier` it is replaced (after verification).
            let policy = if self.replaceable_earlier(&name, manifest, buf) {
                ConflictPolicy::Replace
            } else {
                self.opts.conflict
            };
            // A device that cannot rename could only replace a file by
            // deleting it before the new one is safely there: it keeps
            // both instead (the plan says so).
            let policy = match policy {
                ConflictPolicy::Replace if !self.caps.rename => ConflictPolicy::KeepBoth,
                p => p,
            };
            match policy {
                ConflictPolicy::Skip => {
                    // The existing file takes this position in the order, so
                    // under the timestamp methods it gets this position's
                    // time (only its times change, never its contents);
                    // otherwise its old time would break the order (R-M3).
                    let mut reason = Msg::from("a file with this name already exists");
                    if let Some(t) = &times {
                        if self.set_times(&dest.join(&name), t).is_err() {
                            reason = reason.t(
                                "; its time could not be changed, so players may show it out of order",
                            );
                        }
                    }
                    let e = &mut journal.entries[i];
                    e.status = EntryStatus::Skipped;
                    e.final_name = Some(name.clone());
                    self.record(journal, i)?;
                    self.sink.emit(Event::FileSkipped {
                        index: i,
                        name,
                        reason,
                        identical: false,
                    });
                    return Ok(Placed::Skipped);
                }
                ConflictPolicy::KeepBoth => {
                    let mut n = 2;
                    loop {
                        let candidate = with_counter(&pf.dest_name, n, limit);
                        if !planned.contains(&candidate) && !exists(&candidate)? {
                            name = candidate;
                            break;
                        }
                        n += 1;
                        if n > 10_000 {
                            return Err(QfoError::new(ErrorCode::E106, "no free name found"));
                        }
                    }
                }
                ConflictPolicy::Replace => replacing = true,
            }
        }
        let target = dest.join(&name);
        if self.src.same_place(&pf.source, &target) {
            return Err(QfoError::new(
                ErrorCode::E109,
                "the destination file is the source file",
            ));
        }
        // The file being replaced is only ever renamed over, once the new
        // one is complete and verified.
        let in_place = writes_in_place && !replacing;
        // Phones: files written too close together would share a date.
        self.wait_for_spacing()?;

        // Write the temporary file (on phones: the file itself, under its
        // final name), recording it first so it can be cleaned up.
        let part_name = if in_place {
            name.clone()
        } else {
            format!("{name}{PART_SUFFIX}")
        };
        let part = dest.join(&part_name);
        {
            let e = &mut journal.entries[i];
            e.status = EntryStatus::InProgress;
            e.part_name = Some(part_name.clone());
            e.part_id = None;
            e.in_place = in_place;
            e.final_name = Some(name.clone());
        }
        self.record(journal, i)?;
        self.sink.emit(Event::FileStarted {
            index: i,
            name: name.clone(),
            size: src_len,
        });
        let modified = times
            .as_ref()
            .filter(|_| self.times_kept.get())
            .map(|t| t.modified);
        let mut out = match self.fs.create_sized(&part, src_len, modified) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Not ours: never delete it.
                journal.entries[i].part_name = None;
                journal.entries[i].part_id = None;
                journal.entries[i].in_place = false;
                return Err(QfoError::new(
                    ErrorCode::E112,
                    Msg::new()
                        .t("a file '")
                        .file(part_name)
                        .t("' is in the way"),
                ));
            }
            Err(e) => {
                journal.entries[i].part_name = None;
                journal.entries[i].part_id = None;
                journal.entries[i].in_place = false;
                if self.name_refused(&e, &part_name) {
                    let mut err = QfoError::new(
                        ErrorCode::E106,
                        Msg::new()
                            .t("the drive refused the file name '")
                            .file(name.clone())
                            .t("'"),
                    )
                    .at(i);
                    err.fix = NAME_REFUSED_FIX;
                    return Err(err);
                }
                return Err(self.dest_err(&e, "creating a file"));
            }
        };
        // Record which file is ours before writing anything into it.
        if let Ok((id, _)) = self.fs.file_info(&part) {
            journal.entries[i].part_id = Some(id);
            self.record(journal, i)?;
        }
        let mut hasher = blake3::Hasher::new();
        let mut copied: u64 = 0;
        loop {
            if self.control.is_paused() && !self.caps.local {
                // A phone: the file being sent holds its only connection,
                // so a pause would hold the phone for as long as it lasts.
                // The file is abandoned (cancelled and deleted) and sent
                // again from the start on resume (R-M5).
                drop(out);
                drop(src);
                *done_bytes -= copied;
                if !self.control.wait_while_paused(self.sink) {
                    return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled"));
                }
                return self.copy_one(
                    i, journal, manifest, planned, times, buf, done_bytes, started,
                );
            }
            if !self.control.wait_while_paused(self.sink) {
                return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled"));
            }
            let n = match src.read(buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(source_error(&e, "reading the source failed")),
            };
            if copied.saturating_add(n as u64) > src_len {
                // Growing while it is read; a phone takes only the size
                // it was told.
                return Err(QfoError::new(
                    ErrorCode::E102,
                    "the source file changed while it was being copied",
                ));
            }
            hasher.update(&buf[..n]);
            if let Err(e) = out.write_all(&buf[..n]) {
                // Abandon the file first: on a phone it holds the only
                // connection, which the checks below need.
                drop(out);
                return Err(self.dest_err(&e, "writing"));
            }
            copied += n as u64;
            *done_bytes += n as u64;
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            self.sink.emit(Event::Progress {
                index: i,
                file_bytes: copied,
                file_size: src_len,
                bytes_done: self.bytes_before.get() + *done_bytes,
                bytes_total: plan.total_bytes,
                bytes_per_sec: (*done_bytes as f64 / elapsed) as u64,
            });
        }
        // The source must not have changed while it was read (checked on
        // the open handle, so a swapped path cannot fool it).
        let changed = match src.changed() {
            Ok(c) => c,
            Err(e) => return Err(source_error(&e, "the source file disappeared")),
        };
        if changed || copied != src_len {
            return Err(QfoError::new(
                ErrorCode::E102,
                "the source file changed while it was being copied",
            ));
        }
        out.flush()
            .and_then(|_| out.sync_all())
            .map_err(|e| self.dest_err(&e, "saving"))?;
        drop(out);
        let hash = hasher.finalize();

        // Read back from the device, not the OS cache, where possible (R-H2).
        let mut read_back = None;
        if self.opts.verify {
            let mut v = self
                .fs
                .open_verify(&part)
                .map_err(|e| self.dest_err(&e, "reading back"))?;
            let back = self
                .hash(&mut v.reader, buf)
                .map_err(|e| self.or_cancelled(self.dest_err(&e, "reading back")))?;
            if back != hash {
                return Err(QfoError::new(
                    ErrorCode::E108,
                    "the copy does not match the original",
                ));
            }
            read_back = Some(v.read_back);
        }
        if let Some(t) = &times {
            self.set_times(&part, t)?;
        }
        if !in_place {
            self.fs
                .rename(&part, &target)
                .map_err(|e| self.dest_err(&e, "renaming"))?;
            self.fs
                .sync_dir(dest)
                .map_err(|e| self.dest_err(&e, "saving the folder"))?;
        }
        self.last_done.set(Some(Instant::now()));

        let e = &mut journal.entries[i];
        e.status = EntryStatus::Done;
        e.part_name = None;
        e.part_id = None;
        e.in_place = false;
        e.hash = Some(hash.to_hex().to_string());
        e.size = copied;
        e.read_back = read_back;
        self.record(journal, i)?;
        self.sink.emit(Event::FileDone {
            index: i,
            name,
            verified: self.opts.verify,
            read_back,
        });
        Ok(Placed::Copied)
    }

    /// Sets a file's times. A phone that turns out not to keep them is
    /// not an error: from then on files are spaced in time instead (the
    /// user is told once).
    fn set_times(&self, path: &Path, t: &Times) -> Result<(), QfoError> {
        if !self.caps.set_times || !self.times_kept.get() {
            return Ok(());
        }
        match self.fs.set_times(path, t) {
            Ok(()) => Ok(()),
            Err(e) if !self.caps.local && e.kind() == io::ErrorKind::Unsupported => {
                self.times_kept.set(false);
                self.sink.emit(Event::Notice {
                    code: ErrorCode::E122,
                    message: "the phone did not keep the file date QFO set; the next files \
                              are written a few seconds apart instead"
                        .into(),
                });
                Ok(())
            }
            Err(e) => Err(self.dest_err(&e, "setting the file time")),
        }
    }

    /// The least time between two files finishing, on destinations where
    /// the device dates files itself (phones).
    fn spacing(&self) -> Option<Duration> {
        if self.caps.local {
            return None;
        }
        let dated_by_device =
            self.plan.method.sets_times() && !(self.caps.set_times && self.times_kept.get());
        if dated_by_device {
            Some(self.plan.time_step().max(Duration::from_secs(1)))
        } else if self.caps.arrival_order {
            Some(Duration::from_secs(1))
        } else {
            None
        }
    }

    /// Waits until the next file may start (see [`Run::spacing`]), giving
    /// up when the transfer is cancelled.
    fn wait_for_spacing(&self) -> Result<(), QfoError> {
        let (Some(gap), Some(last)) = (self.spacing(), self.last_done.get()) else {
            return Ok(());
        };
        // A little extra, so two files never share a second.
        let until = last + gap + Duration::from_millis(50);
        while Instant::now() < until {
            if self.control.is_cancelled() {
                return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled"));
            }
            let left = until.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
        Ok(())
    }

    /// BLAKE3 of `r`, giving up once the transfer is cancelled.
    fn hash(&self, r: &mut dyn Read, buf: &mut [u8]) -> io::Result<blake3::Hash> {
        hash_reader_until(r, buf, &|| self.control.is_cancelled())
    }

    /// `err`, or "cancelled" if the transfer was cancelled meanwhile (the
    /// error then only says that reading stopped).
    fn or_cancelled(&self, err: QfoError) -> QfoError {
        if self.control.is_cancelled() {
            QfoError::new(ErrorCode::E111, "the transfer was cancelled")
        } else {
            err
        }
    }

    /// Whether `name` in the destination is a file an earlier QFO transfer
    /// wrote, unchanged since (same BLAKE3 as recorded), and the user asked
    /// to replace the earlier set.
    /// Whether the file at `name` is one an earlier QFO transfer wrote
    /// (the manifest knows it), unchanged since, with the same contents as
    /// the source. Leaves `src` at its start.
    fn already_copied(
        &self,
        name: &str,
        src: &mut dyn SourceRead,
        src_len: u64,
        manifest: &HashMap<String, ManifestEntry>,
        buf: &mut [u8],
    ) -> Result<bool, QfoError> {
        let Some(entry) = manifest.get(&fold_key(name)) else {
            return Ok(false);
        };
        if entry.size != src_len {
            return Ok(false);
        }
        let src_hash = self
            .hash(&mut *src, buf)
            .map_err(|e| self.or_cancelled(source_error(&e, "reading the source failed")))?;
        src.rewind()
            .map_err(|e| source_error(&e, "reading the source failed"))?;
        if src_hash.to_hex().as_str() != entry.hash {
            return Ok(false);
        }
        let unchanged = self.earlier_unchanged(entry, &self.plan.dest_dir.join(name), buf);
        if self.control.is_cancelled() {
            return Err(QfoError::new(ErrorCode::E111, "the transfer was cancelled"));
        }
        Ok(matches!(unchanged, Ok(true)))
    }

    fn replaceable_earlier(
        &self,
        name: &str,
        manifest: &HashMap<String, ManifestEntry>,
        buf: &mut [u8],
    ) -> bool {
        if !self.opts.replace_earlier || !self.opts.verify {
            return false;
        }
        let Some(entry) = manifest.get(&fold_key(name)).cloned() else {
            return false;
        };
        matches!(
            self.earlier_unchanged(&entry, &self.plan.dest_dir.join(name), buf),
            Ok(true)
        )
    }

    /// Whether the destination file at `path` is still exactly the earlier
    /// QFO file `entry` describes, so it may be deleted (finding N1). Only
    /// kinds of file QFO writes are ever considered: an audio file or an
    /// `.m3u8` playlist. The file must be a regular file (never a link,
    /// folder, FIFO or device), opened without following links, of the
    /// recorded size and with the recorded BLAKE3. `Ok(false)` means "not
    /// QFO's (any more)"; an error means "could not tell".
    fn earlier_unchanged(
        &self,
        entry: &ManifestEntry,
        path: &Path,
        buf: &mut [u8],
    ) -> io::Result<bool> {
        if !is_qfo_written_kind(&entry.name) {
            return Ok(false);
        }
        let (_, len) = self.fs.file_info(path)?;
        if len != entry.size {
            return Ok(false);
        }
        let mut v = self.fs.open_verify(path)?;
        let h = self.hash(&mut v.reader, buf)?;
        Ok(h.to_hex().as_str() == entry.hash)
    }

    /// Removes the earlier QFO files that are not part of this transfer and
    /// still match their recorded hash. Files that changed are forgotten
    /// (never touched again); files that cannot be removed stay listed.
    fn remove_earlier(
        &self,
        journal: &Journal,
        playlist: Option<&(String, u64, String)>,
        manifest: &mut Manifest,
        buf: &mut [u8],
    ) -> Vec<String> {
        let dest = &self.plan.dest_dir;
        let mut current: HashSet<String> = journal
            .entries
            .iter()
            .filter(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
            .map(|e| fold_key(e.final_name.as_deref().unwrap_or(&e.planned_name)))
            .collect();
        if let Some((name, _, _)) = playlist {
            current.insert(fold_key(name));
        }
        let mut removed = Vec::new();
        let mut forget = Vec::new();
        for entry in manifest.files.clone() {
            if self.control.is_cancelled() {
                break;
            }
            let key = fold_key(&entry.name);
            if current.contains(&key) {
                continue;
            }
            let path = dest.join(&entry.name);
            if !self.fs.exists(&path).unwrap_or(true) {
                forget.push(key);
                continue;
            }
            match self.earlier_unchanged(&entry, &path, buf) {
                Ok(true) => {
                    if self.fs.remove_file(&path).is_ok() {
                        forget.push(key);
                        self.sink.emit(Event::EarlierFileRemoved {
                            name: entry.name.clone(),
                        });
                        removed.push(entry.name);
                    }
                }
                // Changed since QFO wrote it: not QFO's any more.
                Ok(false) => forget.push(key),
                Err(_) => {}
            }
        }
        manifest.forget_all(forget);
        if !removed.is_empty() {
            let _ = self.fs.sync_dir(dest);
        }
        removed
    }

    /// Writes the playlist; returns its name, size and BLAKE3 hash.
    fn write_playlist(
        &self,
        name: &str,
        journal: &Journal,
    ) -> Result<(String, u64, String), QfoError> {
        let dest = &self.plan.dest_dir;
        let entries: Vec<PlaylistEntry<'_>> = journal
            .entries
            .iter()
            .zip(&self.plan.files)
            .filter(|(e, _)| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
            .map(|(e, f)| PlaylistEntry {
                name: e.final_name.as_deref().unwrap_or(&e.planned_name),
                display: &f.display,
                duration_secs: f.duration_secs,
            })
            .collect();
        let text = m3u8(&entries);
        let err = |e: io::Error| self.dest_err(&e, "writing the playlist");
        if !self.caps.rename {
            // A device that cannot rename: written in place, replacing an
            // earlier playlist of that name (as the rename below does).
            let target = dest.join(name);
            if self.fs.exists(&target).unwrap_or(false) {
                self.fs.remove_file(&target).map_err(err)?;
            }
            let mut f = self
                .fs
                .create_sized(&target, text.len() as u64, None)
                .map_err(err)?;
            let res = f
                .write_all(text.as_bytes())
                .and_then(|_| f.flush())
                .and_then(|_| f.sync_all());
            drop(f);
            if let Err(e) = res {
                let _ = self.fs.remove_file(&target);
                return Err(err(e));
            }
        } else {
            self.write_playlist_renamed(name, &text)?;
        }
        self.sink.emit(Event::PlaylistWritten {
            name: name.to_string(),
        });
        Ok((
            name.to_string(),
            text.len() as u64,
            blake3::hash(text.as_bytes()).to_hex().to_string(),
        ))
    }

    /// Writes the playlist as `<name>.qfo-part` and renames it into place.
    fn write_playlist_renamed(&self, name: &str, text: &str) -> Result<(), QfoError> {
        let dest = &self.plan.dest_dir;
        let part = dest.join(format!("{name}{PART_SUFFIX}"));
        let err = |e: io::Error| self.dest_err(&e, "writing the playlist");
        if self.fs.exists(&part).unwrap_or(false) {
            return Err(QfoError::new(
                ErrorCode::E112,
                Msg::new()
                    .t("a temporary file '")
                    .file(format!("{name}{PART_SUFFIX}"))
                    .t("' is in the way"),
            ));
        }
        let mut f = self
            .fs
            .create_sized(&part, text.len() as u64, None)
            .map_err(err)?;
        let res = f
            .write_all(text.as_bytes())
            .and_then(|_| f.flush())
            .and_then(|_| f.sync_all());
        drop(f);
        if let Err(e) = res {
            let _ = self.fs.remove_file(&part);
            return Err(err(e));
        }
        if let Err(e) = self.fs.rename(&part, &dest.join(name)) {
            let _ = self.fs.remove_file(&part);
            return Err(err(e));
        }
        let _ = self.fs.sync_dir(dest);
        Ok(())
    }
}

/// Whether `name` is a kind of file QFO writes into a destination: an audio
/// file or an `.m3u8` playlist. Only such files are ever replaced or removed
/// as "earlier QFO files", whatever a manifest says (finding N1).
pub fn is_qfo_written_kind(name: &str) -> bool {
    let p = Path::new(name);
    has_audio_extension(p)
        || p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("m3u8"))
}

/// BLAKE3 of everything `r` yields.
pub fn hash_reader(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<blake3::Hash> {
    hash_reader_until(r, buf, &|| false)
}

/// Like [`hash_reader`], but checks `stop` before every read and gives up
/// (with an error) once it returns true, so a cancelled transfer never waits
/// for a whole large file to be read (finding N3).
pub fn hash_reader_until(
    r: &mut dyn Read,
    buf: &mut [u8],
    stop: &dyn Fn() -> bool,
) -> io::Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    loop {
        if stop() {
            return Err(io::Error::other("cancelled"));
        }
        match r.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                h.update(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(h.finalize())
}
