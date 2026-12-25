//! Planning a transfer to a plain drive or folder: destination names, the
//! order method, and a preflight check of everything that would fail later
//! (space, FAT32's 4 GiB limit, name and path lengths, name clashes, copying
//! a file onto itself).

use crate::audio::{has_audio_extension, sniff_reader};
use crate::destfs::DestFs;
use crate::error::{ErrorCode, Msg, QfoError};
use crate::fsinfo::{self, FsInfo, FsKind};
use crate::journal::{EntryStatus, Journal};
use crate::manifest::Manifest;
use crate::naming::{
    clean_line, fold_key, names_clash, numbered_prefix, sanitize_name_with_limit, with_counter,
    NameLimit, NameSet,
};
use crate::queue::{Track, TrackId};
use crate::srcfile::{LocalSource, SourceError, SourceFs, SourceId};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The suffix of a file while it is being written.
pub const PART_SUFFIX: &str = ".qfo-part";

/// How QFO makes the destination show the chosen order. Files are always
/// copied one at a time in queue order as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderMethod {
    /// Rename to `001 - name.ext` (the width grows with the list).
    NumberedPrefix,
    /// Keep names; give files modification times one step apart, in order.
    SequentialTimestamps,
    /// Both of the above (most reliable across players).
    Both,
}

impl OrderMethod {
    pub fn renames(self) -> bool {
        matches!(self, OrderMethod::NumberedPrefix | OrderMethod::Both)
    }

    pub fn sets_times(self) -> bool {
        matches!(self, OrderMethod::SequentialTimestamps | OrderMethod::Both)
    }

    /// Parses `numbered-prefix`, `timestamps` / `sequential-timestamps` or `both`.
    pub fn parse(s: &str) -> Option<OrderMethod> {
        match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "numbered-prefix" | "prefix" | "numbered" => Some(OrderMethod::NumberedPrefix),
            "sequential-timestamps" | "timestamps" => Some(OrderMethod::SequentialTimestamps),
            "both" => Some(OrderMethod::Both),
            _ => None,
        }
    }
}

/// The order method QFO suggests for a destination. Numbered names plus
/// ordered dates works whichever way a player sorts (by name or by date),
/// and costs nothing extra on any file system, so it is the suggestion for
/// every plain drive. Phones (milestone 4) may differ.
pub fn recommended_method(_kind: FsKind) -> OrderMethod {
    OrderMethod::Both
}

/// How bad a preflight issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The transfer cannot start until this is fixed.
    Error,
    /// The transfer can go ahead; the user should know.
    Warning,
}

/// One preflight finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanIssue {
    pub severity: Severity,
    pub code: ErrorCode,
    /// Queue position (0-based), if about one file.
    pub index: Option<usize>,
    pub message: Msg,
    /// A fix for this finding, where the code's general one would mislead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<&'static str>,
}

impl PlanIssue {
    /// What the user can do about it.
    pub fn fix(&self) -> &'static str {
        self.fix.unwrap_or_else(|| self.code.suggested_fix())
    }
}

/// An unfinished earlier run of the same transfer, found in the journal:
/// starting this plan resumes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ResumeInfo {
    /// Files already copied (or skipped) by the earlier run.
    pub done: usize,
    pub total: usize,
    /// Bytes of those files.
    pub bytes: u64,
    /// The first file's date in that run (seconds since 1970): resuming
    /// keeps it, so the dates stay in one sequence.
    pub base_time_secs: u64,
}

/// One file of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedFile {
    pub index: usize,
    pub track_id: TrackId,
    pub source: PathBuf,
    /// The source's identity from the scan, if known.
    #[serde(default)]
    pub source_id: Option<SourceId>,
    pub size: u64,
    /// The planned name in the destination folder.
    pub dest_name: String,
    /// `artist - title` for the playlist (cleaned, single line).
    pub display: String,
    pub duration_secs: Option<u64>,
}

/// Options for [`plan`].
#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub method: OrderMethod,
    /// Use this file system information instead of detecting it.
    pub fs_override: Option<FsInfo>,
    /// Also write a `.m3u8` playlist with this name (without extension).
    pub playlist: Option<String>,
    /// The app's journal folder, where the per-destination manifests of
    /// files QFO wrote are kept (see [`crate::manifest`]). Without it,
    /// earlier QFO files cannot be recognised.
    pub journal_dir: Option<PathBuf>,
}

impl PlanOptions {
    pub fn new(method: OrderMethod) -> Self {
        PlanOptions {
            method,
            fs_override: None,
            playlist: None,
            journal_dir: None,
        }
    }
}

/// A checked transfer plan.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub dest_dir: PathBuf,
    pub method: OrderMethod,
    pub fs: FsInfo,
    pub files: Vec<PlannedFile>,
    pub total_bytes: u64,
    /// Bytes kept free on top of the files (a small margin for the file system).
    pub margin_bytes: u64,
    /// Bytes of QFO's own leftover partial files (`.qfo-part`) that the
    /// transfer removes before copying: free for this transfer (Q12).
    pub reclaim_bytes: u64,
    pub playlist_name: Option<String>,
    /// Files in the destination folder that an earlier QFO transfer wrote
    /// (listed in its manifest, same size). The transfer option
    /// `replace_earlier` removes those not part of this transfer, after it
    /// has verified every new file.
    pub earlier_files: Vec<String>,
    /// Other audio files in the destination folder: not from an earlier QFO
    /// transfer and not named like a file of this plan. A player that plays
    /// the folder mixes them into the order (finding C1-M4).
    pub other_audio_files: usize,
    /// Set when this plan continues an unfinished transfer (finding Q4).
    pub resume: Option<ResumeInfo>,
    pub issues: Vec<PlanIssue>,
}

impl Plan {
    /// Whether what is left to copy fits in the free space (counting QFO's
    /// leftover partial files as free), with the margin; `None` if the free
    /// space is not known.
    pub fn fits(&self) -> Option<bool> {
        let free = self.fs.free_bytes?.saturating_add(self.reclaim_bytes);
        let left = self
            .total_bytes
            .saturating_sub(self.resume.map(|r| r.bytes).unwrap_or(0));
        Some(free >= left.saturating_add(self.margin_bytes))
    }

    /// Whether any issue blocks the transfer.
    pub fn is_blocked(&self) -> bool {
        self.issues.iter().any(|i| i.severity == Severity::Error)
    }

    /// The issues that block the transfer.
    pub fn errors(&self) -> impl Iterator<Item = &PlanIssue> {
        self.issues.iter().filter(|i| i.severity == Severity::Error)
    }

    /// A fingerprint of what this plan writes where, used to match a resume
    /// journal to the transfer it belongs to.
    pub fn id(&self) -> String {
        plan_id(&self.dest_dir, self.method, &self.files)
    }

    /// The modification-time step between files on this destination.
    pub fn time_step(&self) -> Duration {
        Duration::from_secs(self.fs.kind.mtime_step_secs())
    }

    /// The date the first file gets if this plan starts at `now` (seconds
    /// since 1970): the same base the transfer uses, or the unfinished
    /// run's when resuming (finding C1-L8: the dialog's preview did not
    /// match the real dates).
    pub fn first_date_secs(&self, now: SystemTime) -> u64 {
        match self.resume {
            Some(r) => r.base_time_secs,
            None => timestamp_base(now, self.files.len(), self.time_step())
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        }
    }

    /// The name limit used for planned names (room is left for [`PART_SUFFIX`]).
    pub fn name_limit(&self) -> NameLimit {
        self.fs.kind.name_limit().shorter_by(PART_SUFFIX.len())
    }
}

/// The base time for sequential timestamps: far enough in the past that the
/// last file is not in the future, on an even second (for FAT).
pub fn timestamp_base(now: SystemTime, files: usize, step: Duration) -> SystemTime {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let back = step.as_secs().saturating_mul(files as u64 + 1);
    let base = secs.saturating_sub(back) & !1;
    UNIX_EPOCH + Duration::from_secs(base)
}

/// The modification time of the file at queue position `index`.
pub fn timestamp_for(base: SystemTime, index: usize, step: Duration) -> SystemTime {
    base + step * u32::try_from(index).unwrap_or(u32::MAX)
}

fn plan_id(dest_dir: &Path, method: OrderMethod, files: &[PlannedFile]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(dest_dir.to_string_lossy().as_bytes());
    h.update(&[0]);
    h.update(format!("{method:?}").as_bytes());
    for f in files {
        h.update(&[0]);
        h.update(f.source.to_string_lossy().as_bytes());
        h.update(&[0]);
        h.update(&f.size.to_le_bytes());
        h.update(f.dest_name.as_bytes());
    }
    h.finalize().to_hex()[..32].to_string()
}

fn issue(
    severity: Severity,
    code: ErrorCode,
    index: Option<usize>,
    message: impl Into<Msg>,
) -> PlanIssue {
    PlanIssue {
        severity,
        code,
        index,
        message: message.into(),
        fix: None,
    }
}

/// `'name` as the start of a message about one file.
fn quoted(name: &str) -> Msg {
    Msg::new().t("'").file(name)
}

/// Longest whole path (destination folder + name) that is safe everywhere on
/// this platform, in the platform's own units.
fn path_too_long(dir: &Path, name: &str) -> Option<(Severity, usize)> {
    let full = dir.join(format!("{name}{PART_SUFFIX}"));
    let s = full.to_string_lossy();
    if cfg!(windows) {
        // MAX_PATH. QFO itself can write longer paths, but many programs cannot.
        let len = s.trim_start_matches(r"\\?\").encode_utf16().count();
        (len > 259).then_some((Severity::Warning, len))
    } else if cfg!(target_os = "macos") {
        (s.len() > 1023).then_some((Severity::Error, s.len()))
    } else {
        (s.len() > 4095).then_some((Severity::Error, s.len()))
    }
}

/// Whether `path` is a file on the phone whose device key is `device`.
pub fn same_phone(path: &Path, device: Option<&str>) -> bool {
    match (crate::phonepath::PhonePath::parse(path), device) {
        (Some(p), Some(d)) => p.device == d,
        _ => false,
    }
}

/// Plans copying `tracks` (in this order, from this computer's drives)
/// into `dest_dir`.
pub fn plan(
    tracks: &[Track],
    dest_dir: &Path,
    opts: &PlanOptions,
    fs: &dyn DestFs,
) -> Result<Plan, QfoError> {
    plan_from(tracks, dest_dir, opts, &LocalSource, fs)
}

/// The destination folder to plan with: on this computer, checked and
/// with links resolved; on a phone, a well-formed phone path.
fn checked_dest(dest_dir: &Path, fs: &dyn DestFs) -> Result<PathBuf, QfoError> {
    if !fs.caps().local {
        if crate::phonepath::PhonePath::parse(dest_dir).is_none() {
            return Err(QfoError::new(
                ErrorCode::E116,
                "the destination is not a folder on a phone",
            ));
        }
        if !fs.is_dir(dest_dir) {
            return Err(QfoError::new(
                ErrorCode::E103,
                "the phone folder is not there or the phone is not connected",
            ));
        }
        return Ok(dest_dir.to_path_buf());
    }
    // Checked before touching the path: a network path would connect to
    // another computer.
    if !fsinfo::is_local_path(dest_dir) || crate::phonepath::has_phone_scheme(dest_dir) {
        return Err(QfoError::new(
            ErrorCode::E116,
            "the destination is a network or device path; QFO only copies to drives on this computer",
        ));
    }
    let places = fsinfo::Places::read();
    places.check(dest_dir, "The destination")?;
    if !fs.is_dir(dest_dir) {
        return Err(QfoError::new(
            ErrorCode::E116,
            "the destination is not a folder or is not connected",
        ));
    }
    let dest_dir = std::fs::canonicalize(dest_dir).map_err(|e| {
        QfoError::new(
            ErrorCode::E116,
            crate::error::Msg::new()
                .t("cannot open the destination: ")
                .io(&e),
        )
    })?;
    places.check(&dest_dir, "The destination")?;
    Ok(dest_dir)
}

/// [`plan`], reading the sources through `src` (which may route phone
/// paths to a phone), into a destination on a drive or a phone.
pub fn plan_from(
    tracks: &[Track],
    dest_dir: &Path,
    opts: &PlanOptions,
    src: &dyn SourceFs,
    fs: &dyn DestFs,
) -> Result<Plan, QfoError> {
    let caps = fs.caps();
    let dest_dir = checked_dest(dest_dir, fs)?;
    let mut info = match &opts.fs_override {
        Some(i) => i.clone(),
        None => match fs.fs_info(&dest_dir) {
            Some(i) => i,
            None if caps.local => fsinfo::detect(&dest_dir).unwrap_or_else(|_| FsInfo::unknown()),
            None => FsInfo {
                kind: FsKind::Mtp,
                name: "MTP".to_string(),
                free_bytes: None,
            },
        },
    };
    if let Ok(free) = fs.free_bytes(&dest_dir) {
        info.free_bytes = Some(free);
    }
    let limit = info.kind.name_limit().shorter_by(PART_SUFFIX.len());
    let mut issues = Vec::new();
    let mut used = NameSet::new();
    let mut files = Vec::with_capacity(tracks.len());
    let total = tracks.len();
    let mut total_bytes: u64 = 0;
    let mut renamed_for_safety = 0usize;
    let mut existing: Vec<String> = Vec::new();
    let dest_phone = crate::phonepath::PhonePath::parse(&dest_dir).map(|p| p.device);

    for (i, t) in tracks.iter().enumerate() {
        let original = t.file_name();
        let raw = if opts.method.renames() {
            format!("{} - {}", numbered_prefix(i + 1, total), original)
        } else {
            original.clone()
        };
        let mut name = sanitize_name_with_limit(&raw, limit);
        if name != raw {
            renamed_for_safety += 1;
        }
        let mut n = 2;
        while !used.insert(&name) {
            name = with_counter(&sanitize_name_with_limit(&raw, limit), n, limit);
            n += 1;
        }
        // Opened the same safe way the transfer opens it: no links, no
        // FIFOs, and the very file that was scanned. It must look like audio,
        // so a tampered queue cannot send any readable file (finding M3).
        let opened = src.open(&t.path, t.source_id.as_ref()).and_then(|mut f| {
            let len = f.size();
            Ok((len, sniff_reader(&mut *f)?.is_some()))
        });
        let size = match opened {
            Ok((len, true)) if has_audio_extension(&t.path) => len,
            Ok((len, _)) => {
                issues.push(issue(
                    Severity::Error,
                    ErrorCode::E101,
                    Some(i),
                    quoted(&original).t("' is not an audio file"),
                ));
                len
            }
            Err(SourceError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                issues.push(issue(
                    Severity::Error,
                    ErrorCode::E101,
                    Some(i),
                    quoted(&original).t("' cannot be found"),
                ));
                t.size
            }
            Err(e) => {
                let mut m = quoted(&original).t("' cannot be used: ").then(e.message());
                if let Some(f) = e.fix() {
                    m = m.t(". ").t(f);
                }
                issues.push(issue(Severity::Error, ErrorCode::E101, Some(i), m));
                t.size
            }
        };
        total_bytes = total_bytes.saturating_add(size);

        if let Some(max) = info.kind.max_file_size() {
            if size > max {
                issues.push(issue(
                    Severity::Error,
                    ErrorCode::E105,
                    Some(i),
                    quoted(&original).t("' is larger than 4 GB, which FAT32 cannot store"),
                ));
            }
        } else if let Some(max) = caps.max_file_size {
            if size > max {
                let mut it = issue(
                    Severity::Error,
                    ErrorCode::E105,
                    Some(i),
                    quoted(&original).t("' is too large to send to this device"),
                );
                it.fix = Some("Leave this file out, or copy it with the phone maker's own tool.");
                issues.push(it);
            }
        }
        if caps.local {
            if let Some((sev, len)) = path_too_long(&dest_dir, &name) {
                issues.push(issue(
                    sev,
                    ErrorCode::E106,
                    Some(i),
                    Msg::new()
                        .t("the full path of '")
                        .file(name.clone())
                        .t("' is ")
                        .n(len)
                        .t(" characters long"),
                ));
            }
        }
        let target = dest_dir.join(&name);
        let same_name = t
            .path
            .file_name()
            .map(|n| {
                let n = n.to_string_lossy();
                if info.kind.case_insensitive() {
                    names_clash(&n, &name)
                } else {
                    n == name
                }
            })
            .unwrap_or(false);
        let same_dir = || {
            t.path
                .parent()
                .is_some_and(|p| src.same_place(p, &dest_dir))
        };
        if src.same_place(&t.path, &target) || (same_name && same_dir()) {
            issues.push(issue(
                Severity::Error,
                ErrorCode::E109,
                Some(i),
                quoted(&original).t("' would be copied onto itself"),
            ));
        }
        if dest_phone.is_some() && same_phone(&t.path, dest_phone.as_deref()) {
            // MTP has one connection per phone: a file being sent holds
            // it, so the phone cannot be read at the same time (R-H1).
            let mut it = issue(
                Severity::Error,
                ErrorCode::E109,
                Some(i),
                quoted(&original).t("' is on the phone it would be copied to"),
            );
            it.fix = Some(
                "A phone cannot send and receive a file at the same time. Copy the music to this computer first, then from there to the phone.",
            );
            issues.push(it);
        }
        if fs.exists(&target).unwrap_or(false) {
            existing.push(name.clone());
        }
        let display = {
            let title = t.tags.title.clone().unwrap_or_else(|| original.clone());
            match &t.tags.artist {
                Some(a) => format!("{a} - {title}"),
                None => title,
            }
        };
        files.push(PlannedFile {
            index: i,
            track_id: t.id,
            source: t.path.clone(),
            source_id: t.source_id,
            size,
            dest_name: name,
            display: clean_line(&display, 300),
            duration_secs: t.tags.duration_ms.map(|ms| ms.div_ceil(1000)),
        });
    }

    // A device that does not keep the dates QFO sets (some phones): QFO spaces the files in time so the device's own dates follow the
    // order, but timestamps alone are not trusted to keep it.
    if opts.method.sets_times() && !caps.set_times {
        let step = info.kind.mtime_step_secs().max(1);
        if opts.method.renames() {
            let mut it = issue(
                Severity::Warning,
                ErrorCode::E122,
                None,
                Msg::new()
                    .t("this device does not keep the file dates QFO sets; the numbered names keep the order, and QFO writes the files one at a time, ")
                    .n(step)
                    .t(" s apart, so their dates follow it too"),
            );
            it.fix = Some("Nothing to do: the numbered names keep the order.");
            issues.push(it);
        } else {
            issues.push(issue(
                Severity::Error,
                ErrorCode::E122,
                None,
                "this device does not keep the file dates QFO sets, so sequential timestamps alone cannot keep the order",
            ));
        }
    }
    // A drive whose file system QFO cannot tell may refuse characters such
    // as emoji, with a misleading error (finding C1-L10): said up front.
    if caps.local && info.kind == FsKind::Other {
        let unusual = files.iter().filter(|f| !f.dest_name.is_ascii()).count();
        if unusual > 0 {
            let mut it = issue(
                Severity::Warning,
                ErrorCode::E106,
                None,
                Msg::new().t("QFO cannot tell which file system this drive uses; ").n(unusual).t(
                    " file name(s) have characters (such as emoji or accents) that some drives refuse",
                ),
            );
            it.fix = Some("If the transfer stops on such a name, rename that file or leave it out. Drives formatted as exFAT or NTFS take such names.");
            issues.push(it);
        }
    }
    if renamed_for_safety > 0 && !opts.method.renames() {
        issues.push(issue(
            Severity::Warning,
            ErrorCode::E106,
            None,
            Msg::new()
                .n(renamed_for_safety)
                .t(" file name(s) will be changed to be safe on the destination"),
        ));
    }
    // QFO's own files are not "already there" (finding Q4): those an
    // unfinished run of this very transfer wrote are resumed, and those an
    // earlier transfer wrote are reported as such (E117) below.
    let journal = opts
        .journal_dir
        .as_ref()
        .and_then(|d| Journal::load_for(d, &dest_dir).ok().flatten());
    let mut manifest = opts
        .journal_dir
        .as_ref()
        .map(|d| Manifest::load_for(d, &dest_dir))
        .unwrap_or_else(|| Manifest::new(&dest_dir));
    // An unfinished run of another transfer: what it wrote is QFO's too
    // (the transfer records it in the manifest when it starts).
    let (journal, other) = match journal {
        Some(j) if !j.completed && j.plan_id == plan_id(&dest_dir, opts.method, &files) => {
            (Some(j), None)
        }
        j => (None, j),
    };
    if let Some(o) = &other {
        manifest.record_journal(o);
    }
    let recorded = manifest.by_name();
    let mut ours: HashSet<String> = HashSet::new();
    let resume = journal.as_ref().map(|j| {
        for e in &j.entries {
            if let Some(n) = &e.final_name {
                ours.insert(fold_key(n));
            }
        }
        let finished = || {
            j.entries
                .iter()
                .filter(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
        };
        ResumeInfo {
            done: finished().count(),
            total: j.entries.len(),
            bytes: finished().map(|e| e.size).sum(),
            base_time_secs: j.base_time_secs,
        }
    });
    let existing = existing
        .iter()
        .filter(|n| {
            let k = fold_key(n);
            !ours.contains(&k) && !recorded.contains_key(&k)
        })
        .count();
    if existing > 0 {
        let mut i = issue(
            Severity::Warning,
            ErrorCode::E106,
            None,
            Msg::new()
                .n(existing)
                .t(" file(s) with the same name already exist in the destination folder"),
        );
        i.fix = Some(if caps.rename {
            "Choose below whether to keep both, skip or replace them, or pick an empty folder."
        } else {
            "This device cannot rename files, so QFO never replaces one there: Replace keeps both (the new file gets a number). Choose keep both or skip, or pick an empty folder."
        });
        issues.push(i);
    }

    // Space (finding Q12): files an unfinished run already copied need
    // none, and QFO's partial files from a run that was stopped (or
    // killed) are removed before copying, so their space counts as free.
    let margin_bytes = (16 * 1024 * 1024u64).max(total_bytes / 100);
    let parts: HashSet<&str> = journal
        .iter()
        .chain(other.iter())
        .flat_map(|j| j.entries.iter().filter_map(|e| e.part_name.as_deref()))
        .collect();
    let reclaim_bytes: u64 = if parts.is_empty() {
        0
    } else {
        fs.list(&dest_dir)
            .map(|l| {
                l.iter()
                    .filter(|f| parts.contains(f.name.as_str()))
                    .map(|f| f.size)
                    .sum()
            })
            .unwrap_or(0)
    };
    let needed = total_bytes
        .saturating_sub(resume.map(|r| r.bytes).unwrap_or(0))
        .saturating_add(margin_bytes);
    if let Some(free) = info.free_bytes {
        let free = free.saturating_add(reclaim_bytes);
        if needed > free {
            issues.push(issue(
                Severity::Error,
                ErrorCode::E104,
                None,
                Msg::new()
                    .t("not enough free space: ")
                    .bytes(needed)
                    .t(" needed (with a small margin), ")
                    .bytes(free)
                    .t(" free"),
            ));
        }
    }

    // Files from earlier transfers (finding R-M4).
    // Players play a folder as a whole: any other audio file in it is
    // mixed into the order (finding C1-M4).
    let mut earlier_files = Vec::new();
    let mut other_audio_files = 0usize;
    if let Ok(listing) = fs.list(&dest_dir) {
        for f in &listing {
            let key = fold_key(&f.name);
            if ours.contains(&key) {
                continue;
            }
            match recorded.get(&key) {
                Some(e) if e.size == f.size && crate::transfer::is_qfo_written_kind(&f.name) => {
                    earlier_files.push(f.name.clone())
                }
                _ => {
                    if !used.contains(&f.name) && has_audio_extension(Path::new(&f.name)) {
                        other_audio_files += 1;
                    }
                }
            }
        }
    }
    earlier_files.sort();
    if !earlier_files.is_empty() {
        issues.push(issue(
            Severity::Warning,
            ErrorCode::E117,
            None,
            Msg::new().n(earlier_files.len()).t(
                " file(s) from an earlier QFO transfer are in this folder; unless they are replaced, players will mix them into the new order",
            ),
        ));
    }
    if other_audio_files > 0 {
        let mut it = issue(
            Severity::Warning,
            ErrorCode::E117,
            None,
            Msg::new().n(other_audio_files).t(
                " other audio file(s) are in this folder; players will mix them into your order",
            ),
        );
        it.fix = Some("To keep the order exact, choose an empty folder or make a new one.");
        issues.push(it);
    }

    let playlist_name = opts.playlist.as_ref().map(|p| {
        let mut name = sanitize_name_with_limit(&format!("{p}.m3u8"), limit);
        let mut n = 2;
        while used.contains(&name) {
            name = with_counter(
                &sanitize_name_with_limit(&format!("{p}.m3u8"), limit),
                n,
                limit,
            );
            n += 1;
        }
        name
    });

    Ok(Plan {
        dest_dir,
        method: opts.method,
        fs: info,
        files,
        total_bytes,
        margin_bytes,
        reclaim_bytes,
        playlist_name,
        earlier_files,
        other_audio_files,
        resume,
        issues,
    })
}

/// One playlist entry.
#[derive(Debug, Clone)]
pub struct PlaylistEntry<'a> {
    /// The file's name in the playlist's folder.
    pub name: &'a str,
    pub display: &'a str,
    pub duration_secs: Option<u64>,
}

/// Builds an extended M3U playlist (UTF-8, for `.m3u8`) whose entries are
/// relative to the playlist's own folder. Names are sanitised again here, so
/// the output never contains absolute paths, `..`, separators or line breaks.
pub fn m3u8(entries: &[PlaylistEntry<'_>]) -> String {
    let mut out = String::from("#EXTM3U\n");
    for e in entries {
        let name = crate::naming::sanitize_name(e.name);
        let secs = e.duration_secs.map(|s| s as i64).unwrap_or(-1);
        out.push_str(&format!("#EXTINF:{secs},{}\n", clean_line(e.display, 300)));
        if name.starts_with('#') {
            out.push_str("./");
        }
        out.push_str(&name);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_parse() {
        assert_eq!(OrderMethod::parse("both"), Some(OrderMethod::Both));
        assert_eq!(
            OrderMethod::parse("Numbered_Prefix"),
            Some(OrderMethod::NumberedPrefix)
        );
        assert_eq!(
            OrderMethod::parse("timestamps"),
            Some(OrderMethod::SequentialTimestamps)
        );
        assert_eq!(OrderMethod::parse("x"), None);
        assert!(OrderMethod::Both.renames() && OrderMethod::Both.sets_times());
        assert!(!OrderMethod::NumberedPrefix.sets_times());
        assert!(!OrderMethod::SequentialTimestamps.renames());
    }

    #[test]
    fn timestamps_ascend_and_are_not_in_the_future() {
        let now = SystemTime::now();
        let step = Duration::from_secs(2);
        let base = timestamp_base(now, 100, step);
        let last = timestamp_for(base, 99, step);
        assert!(last <= now);
        assert!(timestamp_for(base, 0, step) < timestamp_for(base, 1, step));
        let secs = base.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs % 2, 0);
    }

    #[test]
    fn playlist_is_relative_and_clean() {
        let entries = [
            PlaylistEntry {
                name: "001 - a.mp3",
                display: "Artist - Title",
                duration_secs: Some(61),
            },
            PlaylistEntry {
                name: "../../etc/passwd",
                display: "evil\r\n#EXTINF:0,x\r\n/etc/shadow",
                duration_secs: None,
            },
            PlaylistEntry {
                name: "#hash.mp3",
                display: "",
                duration_secs: None,
            },
        ];
        let m = m3u8(&entries);
        assert!(m.starts_with("#EXTM3U\n#EXTINF:61,Artist - Title\n001 - a.mp3\n"));
        for line in m.lines() {
            assert!(!line.starts_with('/') && !line.contains('\\'));
            if !line.starts_with('#') {
                let rel = line.trim_start_matches("./");
                assert!(!rel.contains('/'), "{line}");
                assert!(rel != ".." && rel != "." && !rel.is_empty(), "{line}");
            }
        }
        assert_eq!(m.lines().count(), 7);
        assert!(m.contains("./#hash.mp3"));
    }
}
