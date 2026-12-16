//! What crosses the bridge to the interface. Rows carry display text only;
//! the interface refers to tracks and volumes by id and never sends paths.

use qfo_core::plan::{OrderMethod, Severity};
use qfo_core::sort::SortBy;
use qfo_core::transfer::ConflictPolicy;
use qfo_core::{Msg, QfoError};
use qfo_devices::VolumeKind;
use serde::{Deserialize, Serialize};

/// An error shown to the user: a short code, a message and a fix. The
/// message is typed ([`Msg`]): the interface gets it as plain text, the
/// activity log as QFO's words with names and paths as fields. The fix is
/// always QFO's own text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CmdError {
    pub code: String,
    pub message: Msg,
    pub fix: &'static str,
    /// The queue position (0-based) of the file the error is about, in the
    /// transfer that failed or was refused, if it is about one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

impl CmdError {
    pub fn new(code: &str, message: impl Into<Msg>, fix: &'static str) -> Self {
        CmdError {
            code: code.to_string(),
            message: message.into(),
            fix,
            index: None,
        }
    }

    /// About the file at queue position `index`.
    pub fn at(mut self, index: Option<usize>) -> Self {
        self.index = index;
        self
    }

    /// A path the user did not choose.
    pub fn not_granted() -> Self {
        CmdError::new(
            "QFO-E107",
            "QFO only uses files and folders you chose, and this one was not chosen",
            "Add it with Add files or Add folder, or drop it onto the window.",
        )
    }

    pub fn no_destination() -> Self {
        CmdError::new(
            "QFO-E116",
            "no destination folder is chosen",
            "Choose where to send the music first.",
        )
    }
}

impl From<QfoError> for CmdError {
    fn from(e: QfoError) -> Self {
        CmdError {
            code: e.code.to_string(),
            message: e.message,
            fix: e.fix,
            index: e.file_index,
        }
    }
}

/// One queue row, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub duration_ms: Option<u64>,
    pub size: u64,
    pub file: String,
    /// The name of the drive the file is on.
    pub source: Option<String>,
    pub source_kind: Option<VolumeKind>,
}

/// The queue's order and totals (rows are fetched by id, once).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueState {
    pub name: String,
    pub order: Vec<u64>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub total_bytes: u64,
    pub total_ms: u64,
}

/// The result of taking unavailable files out of the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovedResult {
    pub state: QueueState,
    pub removed: usize,
}

/// The result of adding files or folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddResult {
    pub state: QueueState,
    pub added: usize,
    /// Paths that were not added (links outside, unreadable, not audio...).
    pub skipped: usize,
    /// The user stopped adding: nothing was added.
    pub stopped: bool,
}

/// How a volume is used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Ready,
    Source,
    Destination,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VolumeDto {
    pub id: String,
    pub name: String,
    pub kind: VolumeKind,
    pub fs: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub role: Role,
    /// Why the device cannot be used now (a phone that is locked, busy or
    /// not supported); `None` when it is ready.
    pub problem: Option<CmdError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DestinationDto {
    pub volume_id: Option<String>,
    /// The drive's name, or the folder's own name if no drive matched.
    pub volume_name: String,
    pub volume_kind: Option<VolumeKind>,
    /// The folder inside the drive, '/'-separated ("Music/Road Trip").
    pub folder: String,
}

/// What the user chose in the transfer dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRequest {
    pub method: OrderMethod,
    pub playlist: bool,
    pub verify: bool,
    pub conflict: ConflictPolicy,
    pub replace_earlier: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueDto {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub fix: String,
}

/// The preflight check, for the transfer dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanSummary {
    pub tracks: usize,
    pub total_bytes: u64,
    pub destination: DestinationDto,
    pub fs_name: String,
    pub fat32: bool,
    pub free_bytes: Option<u64>,
    pub fits: bool,
    /// Files of 4 GB or more (FAT32 only).
    pub too_large: usize,
    pub earlier_files: usize,
    /// Other audio files already in the folder (not QFO's): players mix
    /// them into the order.
    pub other_audio_files: usize,
    pub recommended: OrderMethod,
    pub playlist_name: Option<String>,
    /// The first planned names, as examples.
    pub examples: Vec<String>,
    /// Seconds between file times on this destination.
    pub step_secs: u64,
    /// The first file's date if the transfer starts now (seconds since
    /// 1970), as the transfer computes it.
    pub first_date_secs: u64,
    pub blocked: bool,
    /// Set when starting resumes an unfinished run of this transfer.
    pub resume: Option<ResumeDto>,
    pub issues: Vec<IssueDto>,
}

/// An unfinished transfer: how far it got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ResumeDto {
    pub done: usize,
    pub total: usize,
    /// Bytes of the files already done.
    pub bytes: u64,
}

/// What the last session left (finding Q4), offered when QFO starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionDto {
    pub state: QueueState,
    pub destination: Option<DestinationDto>,
    /// An unfinished transfer to that destination, if any.
    pub unfinished: Option<ResumeDto>,
    /// The options of the last transfer.
    pub request: Option<TransferRequest>,
}

/// Sort key choice from the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    Auto,
    Title,
    Artist,
    FileName,
}

impl From<SortKey> for SortBy {
    fn from(k: SortKey) -> Self {
        match k {
            SortKey::Auto => SortBy::Auto,
            SortKey::Title => SortBy::Title,
            SortKey::Artist => SortBy::Artist,
            SortKey::FileName => SortBy::FileName,
        }
    }
}

/// The end of a transfer run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferEnd {
    /// The run this ends ([`StartInfo::run`]).
    pub run: u64,
    /// "finished", "failed" or "cancelled".
    pub outcome: &'static str,
    pub error: Option<CmdError>,
    /// Copied (and verified) by this run (C2-L4: each file is counted once).
    pub copied: usize,
    /// Already there, identical, from an earlier transfer.
    pub already_there: usize,
    /// Finished before a stop, by the run this one resumed.
    pub done_before: usize,
    /// Not on the destination as planned: left alone because a different
    /// file has the name, or skipped by the user after a problem.
    pub skipped: usize,
    pub bytes: u64,
    pub verify: Option<VerifyDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyDto {
    pub ok: bool,
    pub checked: usize,
    pub hashes_matched: usize,
    pub problems: usize,
    /// Other audio files in the destination folder, which players mix in
    /// with the transferred ones (finding C1-M4).
    pub other_audio: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferStatus {
    pub running: bool,
    pub paused: bool,
}

/// One file of a started transfer, for "Up next".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedRow {
    pub name: String,
    pub size: u64,
    pub source: Option<String>,
}

/// What a started transfer will do, for the progress screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartInfo {
    /// This run's number. Its end event carries it, so the interface can
    /// tell an end that arrives before the start's reply (C1-M1).
    pub run: u64,
    pub files: Vec<PlannedRow>,
    pub total_bytes: u64,
    pub destination: DestinationDto,
    pub method: OrderMethod,
    pub verify: bool,
    pub playlist_name: Option<String>,
    /// Set when this run continues an unfinished transfer: progress starts
    /// from here, not from 0 (finding Q8).
    pub resume: Option<ResumeDto>,
}

/// Where the last transfer is: what a reloaded interface shows again (after
/// its web process stopped, finding C1-M3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferSnapshot {
    pub info: StartInfo,
    pub request: TransferRequest,
    pub running: bool,
    pub paused: bool,
    /// The file being copied (or last copied), if any.
    pub index: Option<usize>,
    /// Files done or skipped, counted like the interface does.
    pub copied: usize,
    pub verified: usize,
    /// Left alone because a different file has the name.
    pub skipped: usize,
    /// Already there, identical (not a problem, C2-L4).
    pub already_there: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub playlist_done: bool,
    pub read_back_started: bool,
    /// Set once the run has ended.
    pub end: Option<TransferEnd>,
}

impl TransferSnapshot {
    pub fn new(info: StartInfo, request: TransferRequest) -> Self {
        let done = info.resume.as_ref().map(|r| r.done).unwrap_or(0);
        TransferSnapshot {
            bytes_total: info.total_bytes,
            bytes_done: info.resume.as_ref().map(|r| r.bytes).unwrap_or(0),
            copied: done,
            verified: if request.verify { done } else { 0 },
            info,
            request,
            running: true,
            paused: false,
            index: None,
            skipped: 0,
            already_there: 0,
            playlist_done: false,
            read_back_started: false,
            end: None,
        }
    }

    /// Follows one event of the run (as the interface's own state does).
    pub fn follow(&mut self, e: &qfo_core::events::Event) {
        use qfo_core::events::Event as E;
        match e {
            E::TransferStarted {
                total_bytes,
                resume_from,
                bytes_done,
                ..
            } => {
                self.bytes_total = *total_bytes;
                self.bytes_done = *bytes_done;
                self.copied = *resume_from;
                self.verified = if self.request.verify { *resume_from } else { 0 };
            }
            E::FileStarted { index, .. } => self.index = Some(*index),
            E::Progress {
                index,
                bytes_done,
                bytes_total,
                ..
            } => {
                self.index = Some(*index);
                self.bytes_done = *bytes_done;
                self.bytes_total = *bytes_total;
            }
            E::FileDone {
                index, verified, ..
            } => {
                self.copied = self.copied.max(index + 1);
                if *verified {
                    self.verified = self.verified.max(index + 1);
                }
            }
            E::FileSkipped {
                index, identical, ..
            } => {
                if *identical {
                    self.already_there += 1;
                } else {
                    self.skipped += 1;
                }
                self.copied = self.copied.max(index + 1);
            }
            E::Paused => self.paused = true,
            E::Resumed => self.paused = false,
            E::PlaylistWritten { .. } => self.playlist_done = true,
            _ => {}
        }
    }
}

/// One level of QFO's phone browser. The interface gets opaque tokens for
/// folders and files, never phone paths, and sends tokens back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneFolderDto {
    pub volume_id: String,
    pub phone_name: String,
    /// This folder's token; `None` for the list of the phone's storages.
    pub folder: Option<String>,
    /// From the phone down to this folder.
    pub crumbs: Vec<CrumbDto>,
    pub entries: Vec<PhoneEntryDto>,
    /// Whether a folder can be made here (not in the list of storages).
    pub can_create: bool,
    /// Entries left out: names QFO cannot use, hidden files, or more than
    /// QFO lists at once.
    pub hidden: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CrumbDto {
    pub token: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneEntryDto {
    pub token: String,
    pub name: String,
    pub folder: bool,
    pub size: u64,
    /// A file QFO can add (by its extension).
    pub audio: bool,
}

/// A log copied to the clipboard or saved to a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedLog {
    pub lines: usize,
    pub bytes: usize,
}
